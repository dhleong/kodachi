use crate::{
    app::{
        matchers::{Matcher, MatcherSpec},
        processing::text::{MatcherId, MatcherMode},
        Id, LockableState,
    },
    daemon::{
        channel::{Channel, ConnectionNotifier},
        notifications::DaemonNotification,
        responses::DaemonResponse,
    },
};

pub async fn handle(
    channel: Channel,
    state: LockableState,
    connection_id: Id,
    matcher: MatcherSpec,
    handler_id: Id,
) {
    let processor_ref = if let Some(reference) = state
        .lock()
        .unwrap()
        .connections
        .get_processor(connection_id)
    {
        reference.clone()
    } else {
        channel.respond(DaemonResponse::OkResult);
        return;
    };

    let compiled: Matcher = match matcher.try_into() {
        Ok(compiled) => compiled,
        Err(e) => {
            channel.respond(DaemonResponse::ErrorResult {
                error: format!("{:?}", e).to_string(),
            });
            return;
        }
    };

    let allow_partial_lines = compiled.options.check_partial_lines;
    let mut receiver = channel.for_connection(connection_id);
    processor_ref.lock().unwrap().register_matcher(
        MatcherId::Handler(handler_id),
        compiled,
        if allow_partial_lines {
            MatcherMode::PartialLine
        } else {
            MatcherMode::FullLine
        },
        move |context| {
            receiver.notify(DaemonNotification::TriggerMatched {
                handler_id,
                context,
            });
            Ok(())
        },
    );

    channel.respond(DaemonResponse::OkResult);
}
