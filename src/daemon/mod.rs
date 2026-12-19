use std::{
    future::Future,
    io::{self, Write},
};

pub mod channel;
pub mod commands;
pub mod handlers;
pub mod input;
pub mod notifications;
pub mod protocol;
pub mod requests;
pub mod responses;

use crate::app::{
    processing::{ansi::Ansi, text::ProcessorOutputReceiverFactory},
    LockableState,
};

use self::{
    channel::{Channel, ChannelSource},
    commands::{ClientNotification, ClientRequest},
    protocol::{Request, RequestIdGenerator},
};

fn launch<T>(handler: T)
where
    T: Future<Output = io::Result<()>> + Send + 'static,
{
    tokio::spawn(async {
        if let Err(e) = handler.await {
            panic!("ERR: {e}");
        }
    });
}

pub trait DaemonRequestSource {
    async fn next(&mut self) -> io::Result<Option<Request>>;
}

pub async fn daemon<
    TUI: ProcessorOutputReceiverFactory + 'static,
    TInput: DaemonRequestSource,
    TResponse: 'static + Write + Send,
>(
    ui: TUI,
    mut input: TInput,
    response: TResponse,
) -> io::Result<()> {
    let shared_state = LockableState::default();
    let (to_listeners, _) = tokio::sync::broadcast::channel(1);
    let request_ids = RequestIdGenerator::default();
    let channels = ChannelSource::new(Box::new(response), request_ids, to_listeners.clone());

    while let Some(request) = input.next().await? {
        let state = shared_state.clone();

        match request {
            Request::ForResponse {
                id: request_id,
                payload,
            } => {
                let channel = channels.create_with_request_id(request_id);
                dispatch_request(ui.clone(), state, channel, payload).await;
            }

            Request::Response(response) => {
                // NOTE: We ignore errors here; there may be no listeners, and that's okay
                to_listeners.send(response).ok();
            }

            Request::Notification(ClientNotification::Identify(data)) => {
                handlers::identify::handle(state, data).await;
            }

            Request::Notification(ClientNotification::Clear { connection_id }) => {
                tokio::spawn(handlers::clear::handle(state, connection_id));
            }

            Request::Notification(ClientNotification::WindowSize {
                connection_id,
                width,
                height,
            }) => {
                tokio::spawn(handlers::window_size::handle(
                    state,
                    connection_id,
                    width,
                    height,
                ));
            }

            Request::Notification(ClientNotification::Quit) => break,
        };
    }

    Ok(())
}

async fn dispatch_request<TUI: ProcessorOutputReceiverFactory + 'static>(
    ui: TUI,
    state: LockableState,
    channel: Channel,
    payload: ClientRequest,
) {
    match payload {
        ClientRequest::Connect(data) => {
            launch(handlers::connect::handle(ui, channel, state, data));
        }

        ClientRequest::ConfigureConnection {
            connection_id,
            config,
        } => {
            launch(handlers::configure_connection::handle(
                channel,
                state,
                connection_id,
                config,
            ));
        }

        ClientRequest::Disconnect {
            connection_id: connection,
        } => {
            tokio::spawn(handlers::disconnect::handle(channel, state, connection));
        }

        ClientRequest::Send {
            connection_id: connection,
            text,
            persist,
        } => {
            tokio::spawn(handlers::send::handle(
                channel,
                state,
                connection,
                text,
                persist.unwrap_or(true),
            ));
        }

        ClientRequest::CompleteComposer {
            connection_id: connection,
            params,
        } => {
            tokio::spawn(handlers::complete_composer::handle(
                channel, state, connection, params,
            ));
        }

        ClientRequest::GetHistory {
            connection_id,
            limit,
            cursor,
        } => {
            tokio::spawn(handlers::get_history::handle(
                channel,
                state,
                connection_id,
                limit,
                cursor,
            ));
        }

        ClientRequest::GetPersistedOutput {
            key,
            start_line,
            end_line,
        } => {
            // Not ideal that we can't spawn this...
            handlers::get_persisted_output::handle(channel, state, key, start_line, end_line).await;
        }

        ClientRequest::RegisterAlias {
            connection_id,
            matcher,
            replacement,
        } => {
            tokio::spawn(handlers::register_alias::handle(
                channel,
                state,
                connection_id,
                matcher,
                replacement,
            ));
        }

        ClientRequest::RegisterPrompt {
            connection_id: connection,
            matcher,
            group_id,
            prompt_index,
        } => {
            tokio::spawn(handlers::register_prompt::handle(
                channel,
                state,
                connection,
                matcher,
                group_id,
                prompt_index,
            ));
        }

        ClientRequest::RegisterTrigger {
            connection_id: connection,
            matcher,
            handler_id,
        } => {
            tokio::spawn(handlers::register_trigger::handle(
                channel, state, connection, matcher, handler_id,
            ));
        }

        ClientRequest::ScrollHistory {
            connection_id,
            direction,
            content,
            cursor,
        } => {
            tokio::spawn(handlers::scroll_history::handle(
                channel,
                state,
                connection_id,
                direction,
                content,
                cursor,
            ));
        }

        ClientRequest::SetHistory {
            connection_id,
            entries,
        } => {
            tokio::spawn(handlers::set_history::handle(
                channel,
                state,
                connection_id,
                entries,
            ));
        }

        ClientRequest::SetPromptContent {
            connection_id,
            group_id,
            prompt_index,
            content,
            set_group_active,
        } => {
            tokio::spawn(handlers::set_prompt_content::handle(
                channel,
                state,
                connection_id,
                group_id,
                prompt_index,
                Ansi::from(content),
                set_group_active.unwrap_or(true),
            ));
        }

        ClientRequest::SetActivePromptGroup {
            connection_id,
            group_id,
        } => {
            tokio::spawn(handlers::set_active_prompt_group::handle(
                channel,
                state,
                connection_id,
                group_id,
            ));
        }
    }
}
