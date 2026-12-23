use aangan_chat::{
    ChatErrorKind, ChatEvent, ChatRequest, SseParser, build_request_body, classify_http_error,
    parse_openai_chunk,
};
use aangan_net::LoopbackClient;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;
use tauri::{State, ipc::Channel};
use tokio::task::AbortHandle;

use crate::runtime::supervisor::{RuntimeState, RuntimeSupervisor};

struct ActiveChat {
    request_id: String,
    abort_handle: AbortHandle,
}

struct ActiveChatGuard {
    request_id: String,
    manager: Arc<ChatManager>,
}

impl Drop for ActiveChatGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.manager.active.lock()
            && let Some(chat) = active.as_ref()
            && chat.request_id == self.request_id
        {
            *active = None;
        }
    }
}

pub struct ChatManager {
    active: Mutex<Option<ActiveChat>>,
    next_request_id: AtomicU64,
}

impl ChatManager {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            next_request_id: AtomicU64::new(1),
        }
    }

    pub fn send(
        self: &Arc<Self>,
        request: ChatRequest,
        on_event: Channel<ChatEvent>,
        supervisor: &Arc<RuntimeSupervisor>,
    ) -> Result<String, ChatEvent> {
        let mut active = self.active.lock().map_err(|_| ChatEvent::Error {
            kind: ChatErrorKind::Other,
            message: "Chat state is unavailable.".into(),
        })?;
        if active.is_some() {
            let event = ChatEvent::Error {
                kind: ChatErrorKind::Busy,
                message: "A chat request is already in progress.".into(),
            };
            let _ = on_event.send(event.clone());
            return Err(event);
        }

        let endpoint = supervisor.endpoint();
        let Some(endpoint) = endpoint else {
            let event = ChatEvent::Error {
                kind: ChatErrorKind::ServerNotReady,
                message: "The llama-server runtime is not ready.".into(),
            };
            let _ = on_event.send(event.clone());
            return Err(event);
        };

        let request_id = format!(
            "chat-{}",
            self.next_request_id.fetch_add(1, Ordering::Relaxed)
        );
        let body = build_request_body(&request);
        let manager_request_id = request_id.clone();
        let supervisor = Arc::clone(supervisor);
        let chat_manager = Arc::clone(self);
        let _ = on_event.send(ChatEvent::Started {
            request_id: request_id.clone(),
        });

        let task = tokio::spawn(run_chat(
            request_id.clone(),
            body,
            endpoint.base_url,
            endpoint.key,
            on_event,
            Arc::clone(&supervisor),
            chat_manager,
        ));
        *active = Some(ActiveChat {
            request_id: manager_request_id,
            abort_handle: task.abort_handle(),
        });
        drop(active);
        Ok(request_id)
    }

    pub fn stop(
        &self,
        request_id: &str,
        on_event: Option<&Channel<ChatEvent>>,
    ) -> Result<(), String> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| "Chat state is unavailable.".to_string())?;
        let Some(chat) = active.as_ref() else {
            return Ok(());
        };
        if chat.request_id != request_id {
            return Err("The chat request is no longer active.".into());
        }
        chat.abort_handle.abort();
        *active = None;
        drop(active);
        if let Some(on_event) = on_event {
            let _ = on_event.send(ChatEvent::Stopped);
        }
        Ok(())
    }
}

async fn run_chat(
    request_id: String,
    body: serde_json::Value,
    base_url: String,
    api_key: String,
    on_event: Channel<ChatEvent>,
    supervisor: Arc<RuntimeSupervisor>,
    chat_manager: Arc<ChatManager>,
) {
    let _guard = ActiveChatGuard {
        request_id: request_id.clone(),
        manager: chat_manager,
    };
    let client = match LoopbackClient::new(&base_url) {
        Ok(client) => client,
        Err(error) => {
            let _ = on_event.send(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                message: format!("Invalid loopback endpoint: {error:?}"),
            });
            return;
        }
    };

    let response = match client.post_json("chat/completions", &api_key, &body).await {
        Ok(response) => response,
        Err(error) => {
            let crashed = !matches!(supervisor.state().state, RuntimeState::Ready);
            let _ = on_event.send(ChatEvent::Error {
                kind: if crashed {
                    ChatErrorKind::ServerCrashed
                } else {
                    ChatErrorKind::Other
                },
                message: format!("Could not connect to llama-server: {error:?}"),
            });
            return;
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let kind = classify_http_error(status.as_u16(), &body);
        let _ = on_event.send(ChatEvent::Error {
            kind,
            message: format!("llama-server returned HTTP {status}: {body}"),
        });
        return;
    }

    let mut response = response;
    let mut parser = SseParser::default();
    let mut saw_server_timings = false;
    let mut saw_finish = false;
    let started_at = Instant::now();
    let mut delta_token_estimate = 0.0;

    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                for frame in parser.push(&chunk) {
                    match frame {
                        aangan_chat::SseFrame::Data(data) => match parse_openai_chunk(&data) {
                            Ok(events) => {
                                for event in events {
                                    if let ChatEvent::Delta { text } = &event {
                                        delta_token_estimate +=
                                            (text.split_whitespace().count().max(1)) as f64;
                                    }
                                    if matches!(event, ChatEvent::Timings { .. }) {
                                        saw_server_timings = true;
                                    }
                                    if matches!(event, ChatEvent::Finished { .. }) {
                                        saw_finish = true;
                                    }
                                    let _ = on_event.send(event);
                                }
                            }
                            Err(kind) => {
                                let _ = on_event.send(ChatEvent::Error {
                                    kind,
                                    message: "llama-server returned malformed chat JSON.".into(),
                                });
                            }
                        },
                        aangan_chat::SseFrame::Done => {
                            if !saw_finish {
                                let _ = on_event.send(ChatEvent::Finished {
                                    reason: "stop".into(),
                                });
                            }
                            if !saw_server_timings {
                                let elapsed = started_at.elapsed().as_secs_f64();
                                if elapsed > 0.0 {
                                    let _ = on_event.send(ChatEvent::Timings {
                                        prompt_tok_s: 0.0,
                                        gen_tok_s: delta_token_estimate / elapsed,
                                    });
                                }
                            }
                        }
                        aangan_chat::SseFrame::Malformed(message) => {
                            let _ = on_event.send(ChatEvent::Error {
                                kind: ChatErrorKind::BadResponse,
                                message,
                            });
                        }
                    }
                }
            }
            Ok(None) => {
                for frame in parser.finish() {
                    if let aangan_chat::SseFrame::Malformed(message) = frame {
                        let _ = on_event.send(ChatEvent::Error {
                            kind: ChatErrorKind::BadResponse,
                            message,
                        });
                    }
                }
                break;
            }
            Err(error) => {
                let crashed = !matches!(supervisor.state().state, RuntimeState::Ready);
                let _ = on_event.send(ChatEvent::Error {
                    kind: if crashed {
                        ChatErrorKind::ServerCrashed
                    } else {
                        ChatErrorKind::Other
                    },
                    message: format!("Chat stream failed: {error}"),
                });
                break;
            }
        }
    }
}

#[tauri::command]
pub async fn chat_send(
    request: ChatRequest,
    on_event: Channel<ChatEvent>,
    chat: State<'_, Arc<ChatManager>>,
    supervisor: State<'_, Arc<RuntimeSupervisor>>,
) -> Result<String, String> {
    chat.send(request, on_event, supervisor.inner())
        .map_err(|event| match event {
            ChatEvent::Error { kind, message } => format!("{kind:?}: {message}"),
            _ => "Chat request failed.".into(),
        })
}

#[tauri::command]
pub fn chat_stop(
    request_id: String,
    on_event: Channel<ChatEvent>,
    chat: State<'_, Arc<ChatManager>>,
) -> Result<(), String> {
    chat.stop(&request_id, Some(&on_event))
}
