use std::{
    collections::HashSet,
    io,
    sync::{Arc, Mutex},
};

use bytes::{Buf, Bytes};
use serde::{Deserialize, Serialize};

use crate::{
    app::{
        clearable::Clearable,
        matchers::{MatchResult, MatchedResult, Matcher},
        processing::filtering::filter_non_color_ansi,
        Id,
    },
    cli::ui::UiState,
    daemon::{
        channel::RespondedChannel,
        commands::ConnectionFeature,
        notifications::{DaemonNotification, MatchContext},
    },
};

use super::ansi::{Ansi, AnsiMut};

const NEWLINE_BYTE: u8 = b'\n';

type MatchHandler = dyn FnMut(MatchContext) -> io::Result<()> + Send;
type LineHandler = dyn Fn(&mut Ansi) -> io::Result<()> + Send;

#[derive(Debug, PartialEq)]
pub enum MatcherId {
    Handler(Id),
    Prompt { group: Id, index: usize },
    NonColorAnsiFilter,
}

impl MatcherId {
    fn is_owned_by_features(&self) -> bool {
        match self {
            MatcherId::Handler(..) => false,
            MatcherId::Prompt { .. } => false,
            MatcherId::NonColorAnsiFilter => true,
        }
    }
}

struct ConfiguredMatcher {
    matcher: Matcher,
    mode: MatcherMode,
    on_match: Box<MatchHandler>,
}

enum TextMutator {
    Matcher(ConfiguredMatcher),
    Transform(Box<dyn Fn(Ansi) -> Ansi + Send>),
}

impl TextMutator {
    fn perform(&mut self, text: Ansi, mode: MatcherMode) -> PerformMutateResult<'_> {
        match self {
            TextMutator::Matcher(configured) => {
                if mode < configured.mode {
                    return PerformMutateResult::Ignored(text);
                }
                match configured.matcher.try_match(text, mode) {
                    MatchResult::Ignored(ansi) => PerformMutateResult::Ignored(ansi),
                    MatchResult::Matched(matched) => {
                        PerformMutateResult::Matched(configured, matched)
                    }
                }
            }

            TextMutator::Transform(transform) => PerformMutateResult::Ignored(transform(text)),
        }
    }
}

struct RegisteredMatcher {
    #[allow(dead_code)]
    id: MatcherId,
    mutator: TextMutator,
}

struct RegisteredLineProcessor {
    process: Box<LineHandler>,
}

#[derive(Default)]
pub struct TextProcessor {
    mutators: Vec<RegisteredMatcher>,
    processors: Vec<RegisteredLineProcessor>,
    auto_prompt_processor: Option<RegisteredLineProcessor>,
    pending_line: AnsiMut,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum SystemMessage {
    ConnectionStatus(String),
    LocalSend(String),
}

pub enum WindowSizeSource {
    Crossterm,
    External,
}

pub trait ProcessorOutputReceiver {
    fn window_size_source(&self) -> Option<WindowSizeSource>;

    fn begin_chunk(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn end_chunk(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn new_line(&mut self) -> io::Result<()>;
    fn finish_line(&mut self) -> io::Result<()>;

    /// If we haven't printed a complete line, clear whatever's pending
    fn clear_partial_line(&mut self) -> io::Result<()>;

    fn text(&mut self, text: Ansi) -> io::Result<()>;
    fn system(&mut self, text: SystemMessage) -> io::Result<()>;
    fn notification(&mut self, notification: DaemonNotification) -> io::Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatcherMode {
    PartialLine,
    FullLine,
}

enum PerformMutateResult<'a> {
    Matched(&'a mut ConfiguredMatcher, MatchedResult),
    Ignored(Ansi),
}

pub trait ProcessorOutputReceiverFactory: Clone + Send {
    type Implementation: ProcessorOutputReceiver + Send;

    fn create(
        &self,
        state: Arc<Mutex<UiState>>,
        connection_id: Id,
        notifier: RespondedChannel,
    ) -> Self::Implementation;
}

impl TextProcessor {
    pub fn set_features(&mut self, features: HashSet<ConnectionFeature>) {
        let is_stripping = self
            .mutators
            .iter()
            .any(|p| p.id == MatcherId::NonColorAnsiFilter);
        let strip_non_color = features.contains(&ConnectionFeature::FilterNonColorAnsi);
        match (strip_non_color, is_stripping) {
            (true, true) | (false, false) => {} // nop
            (false, true) => {
                self.mutators
                    .retain(|p| p.id != MatcherId::NonColorAnsiFilter);
            }
            (true, false) => {
                self.register_transform(MatcherId::NonColorAnsiFilter, filter_non_color_ansi);
            }
        }
    }

    pub fn process<R: ProcessorOutputReceiver>(
        &mut self,
        mut bytes: Bytes,
        receiver: &mut R,
    ) -> io::Result<()> {
        while bytes.has_remaining() {
            // Read up until a newline from text; push that onto pending_line...
            let (read, has_full_line) =
                if let Some(newline_pos) = bytes.iter().position(|ch| *ch == NEWLINE_BYTE) {
                    let end = newline_pos + 1;
                    self.pending_line.put_slice(&bytes[0..end]);
                    (end, true)
                } else {
                    self.pending_line.put_slice(&bytes);
                    (bytes.len(), false)
                };

            // ... Then process the line
            self.process_pending_line(has_full_line, receiver)?;

            bytes.advance(read);
        }

        Ok(())
    }

    pub fn on_end_of_prompt<R: ProcessorOutputReceiver>(
        &mut self,
        receiver: &mut R,
    ) -> io::Result<()> {
        self.clean_trailing_cr();
        if let Some(processor) = self.auto_prompt_processor.as_ref() {
            let mut prompt = self.pending_line.take();
            (processor.process)(&mut prompt)?;
            receiver.clear_partial_line()?;
            receiver.finish_line()?;
        }
        Ok(())
    }

    fn clean_trailing_cr(&mut self) {
        // Handle trailing carriage returns from previous lines:
        if self.pending_line.valid_utf8().starts_with('\r') {
            // This is particularly important for matchers of whole lines, such as prompts
            self.pending_line.drop_leading_bytes(1);
        }
    }

    fn process_pending_line<R: ProcessorOutputReceiver>(
        &mut self,
        has_full_line: bool,
        receiver: &mut R,
    ) -> io::Result<()> {
        self.clean_trailing_cr();

        if self.pending_line.has_incomplete_code() {
            // If there's some incomplete ANSI code, this becomes a no-op; we'll
            // wait for the next chunk to come in from the network to avoid breaking
            // that up.
            return Ok(());
        }

        receiver.clear_partial_line()?;

        let (match_mode, to_match) = if has_full_line {
            let mut full_line = self.pending_line.take();

            self.perform_processing(&mut full_line)?;

            (MatcherMode::FullLine, full_line)
        } else {
            (MatcherMode::PartialLine, self.pending_line.clone().take())
        };

        let to_print = self.perform_and_handle_mutate(to_match, match_mode)?;

        if let Some(to_print) = to_print {
            receiver.text(to_print)?;

            if has_full_line {
                receiver.new_line()?;
            }
        }

        receiver.finish_line()?;

        Ok(())
    }

    fn register_transform<R: 'static + Fn(Ansi) -> Ansi + Send>(
        &mut self,
        id: MatcherId,
        on_transform: R,
    ) {
        self.mutators.insert(
            0,
            RegisteredMatcher {
                id,
                mutator: TextMutator::Transform(Box::new(on_transform)),
            },
        )
    }

    pub fn register_matcher<R: 'static + FnMut(MatchContext) -> io::Result<()> + Send>(
        &mut self,
        id: MatcherId,
        matcher: Matcher,
        mode: MatcherMode,
        on_match: R,
    ) {
        self.mutators.push(RegisteredMatcher {
            id,
            mutator: TextMutator::Matcher(ConfiguredMatcher {
                matcher,
                mode,
                on_match: Box::new(on_match),
            }),
        })
    }

    pub fn register_processor<P: 'static + Fn(&mut Ansi) -> io::Result<()> + Send>(
        &mut self,
        processor: P,
    ) {
        self.processors.push(RegisteredLineProcessor {
            process: Box::new(processor),
        })
    }

    pub fn register_auto_prompt_processor<P: 'static + Fn(&mut Ansi) -> io::Result<()> + Send>(
        &mut self,
        processor: P,
    ) {
        self.auto_prompt_processor = Some(RegisteredLineProcessor {
            process: Box::new(processor),
        })
    }

    fn perform_processing(&self, line: &mut Ansi) -> io::Result<()> {
        for p in &self.processors {
            (p.process)(line)?;
        }
        Ok(())
    }

    fn perform_mutate(&mut self, mut to_match: Ansi, mode: MatcherMode) -> PerformMutateResult<'_> {
        for m in &mut self.mutators {
            to_match = match m.mutator.perform(to_match, mode) {
                // Keep looping over the (possibly mutated) Ansi
                PerformMutateResult::Ignored(ansi) => ansi,

                // If we Matched, that's an early stop signal
                matched @ PerformMutateResult::Matched(..) => return matched,
            }
        }

        PerformMutateResult::Ignored(to_match)
    }

    fn perform_and_handle_mutate(
        &mut self,
        to_match: Ansi,
        mode: MatcherMode,
    ) -> io::Result<Option<Ansi>> {
        match self.perform_mutate(to_match, mode) {
            PerformMutateResult::Matched(
                m,
                MatchedResult {
                    context, remaining, ..
                },
            ) => {
                (m.on_match)(context)?;
                Ok(remaining)
            }

            PerformMutateResult::Ignored(text) => Ok(Some(text)),
        }
    }

    /// To be called when sending text. More or less simulates
    /// receiving a newline, processing whatever pending line we
    /// had as if it were a full line
    pub fn consume_pending_line(&mut self) -> io::Result<()> {
        let mut full_line = self.pending_line.take();

        self.perform_processing(&mut full_line)?;
        self.perform_and_handle_mutate(full_line, MatcherMode::FullLine)?;

        Ok(())
    }
}

impl Clearable for TextProcessor {
    fn clear(&mut self) {
        // Retain any mutators owned by set_features so we don't lose 'em
        self.mutators.retain(|m| m.id.is_owned_by_features());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct TextReceiver {
        outputs: Vec<Ansi>,
    }

    impl ProcessorOutputReceiver for TextReceiver {
        fn window_size_source(&self) -> Option<WindowSizeSource> {
            None
        }

        fn clear_partial_line(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn new_line(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn finish_line(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn system(&mut self, _message: SystemMessage) -> io::Result<()> {
            Ok(())
        }

        fn text(&mut self, text: Ansi) -> io::Result<()> {
            self.outputs.push(text);
            Ok(())
        }

        fn notification(&mut self, _notification: DaemonNotification) -> io::Result<()> {
            Ok(())
        }
    }

    fn assert_text_eq(value: &Ansi, expected: &str) {
        assert_eq!(&value[..], expected)
    }

    #[test]
    fn text_processor_full_line() {
        let mut processor = TextProcessor::default();
        let mut receiver = TextReceiver::default();
        processor
            .process("Everything is fine\n".into(), &mut receiver)
            .unwrap();
        assert_text_eq(&receiver.outputs[0], "Everything is fine\n");
    }

    #[test]
    fn text_processor_multi_lines() {
        let mut processor = TextProcessor::default();
        let mut receiver = TextReceiver::default();
        processor
            .process("\nEverything\nIs".into(), &mut receiver)
            .unwrap();
        assert_eq!(receiver.outputs.len(), 3);
        assert_text_eq(&receiver.outputs[0], "\n");
        assert_text_eq(&receiver.outputs[1], "Everything\n");

        // NOTE: The third line of output should have a "save position" control + "Is"
    }

    #[test]
    fn text_processor_carriage_returns() {
        let mut processor = TextProcessor::default();
        let mut receiver = TextReceiver::default();
        processor
            .process("Everything\n\rIs\n".into(), &mut receiver)
            .unwrap();
        assert_eq!(receiver.outputs.len(), 2);
        assert_text_eq(&receiver.outputs[0], "Everything\n");
        assert_text_eq(&receiver.outputs[1], "Is\n");
    }

    #[test]
    fn text_processor_invalid_utf8() {
        let mut processor = TextProcessor::default();
        let mut receiver = TextReceiver::default();
        let bytes: &[u8] = b"You\xb4ve encountered latin1\r\n";
        processor.process(bytes.into(), &mut receiver).unwrap();

        assert_eq!(receiver.outputs.len(), 1);
        assert_text_eq(&receiver.outputs[0], "You\u{fffd}ve encountered latin1\r\n");
    }
}
