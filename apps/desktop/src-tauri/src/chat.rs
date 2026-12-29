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
    events: Arc<ChatEventSink>,
}

struct ChatEventSink {
    state: Mutex<bool>,
    send: Box<dyn Fn(ChatEvent) + Send + Sync>,
}

impl ChatEventSink {
    fn new(send: impl Fn(ChatEvent) + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::new(false),
            send: Box::new(send),
        }
    }

    fn emit(&self, event: ChatEvent) -> bool {
        let Ok(mut terminal) = self.state.lock() else {
            return false;
        };
        if *terminal {
            return false;
        }
        let is_terminal = matches!(
            event,
            ChatEvent::Finished { .. } | ChatEvent::Stopped | ChatEvent::Error { .. }
        );
        (self.send)(event);
        *terminal = is_terminal;
        true
    }
}

struct ActiveChatGuard {
    request_id: String,
    manager: Arc<ChatManager>,
}

struct ChatRun {
    request_id: String,
    body: serde_json::Value,
    base_url: String,
    api_key: String,
    events: Arc<ChatEventSink>,
    supervisor: Arc<RuntimeSupervisor>,
    chat_manager: Arc<ChatManager>,
    start_rx: tokio::sync::oneshot::Receiver<()>,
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
        let supervisor = Arc::clone(supervisor);
        let chat_manager = Arc::clone(self);
        let events = Arc::new(ChatEventSink::new(move |event| {
            let _ = on_event.send(event);
        }));
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();

        let task = tokio::spawn(run_chat(ChatRun {
            request_id: request_id.clone(),
            body,
            base_url: endpoint.base_url,
            api_key: endpoint.key,
            events: Arc::clone(&events),
            supervisor: Arc::clone(&supervisor),
            chat_manager,
            start_rx,
        }));
        if let Err(event) = self.begin(request_id.clone(), task.abort_handle(), Arc::clone(&events))
        {
            task.abort();
            events.emit(event.clone());
            return Err(event);
        }
        events.emit(ChatEvent::Started {
            request_id: request_id.clone(),
        });
        let _ = start_tx.send(());
        Ok(request_id)
    }

    fn begin(
        &self,
        request_id: String,
        abort_handle: AbortHandle,
        events: Arc<ChatEventSink>,
    ) -> Result<(), ChatEvent> {
        let mut active = self.active.lock().map_err(|_| ChatEvent::Error {
            kind: ChatErrorKind::Other,
            message: "Chat state is unavailable.".into(),
        })?;
        if active.is_some() {
            return Err(ChatEvent::Error {
                kind: ChatErrorKind::Busy,
                message: "A chat request is already in progress.".into(),
            });
        }
        *active = Some(ActiveChat {
            request_id,
            abort_handle,
            events,
        });
        Ok(())
    }

    pub fn stop(&self, request_id: &str) -> Result<(), String> {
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
        chat.events.emit(ChatEvent::Stopped);
        chat.abort_handle.abort();
        *active = None;
        Ok(())
    }
}

async fn run_chat(chat: ChatRun) {
    if chat.start_rx.await.is_err() {
        return;
    }
    let _guard = ActiveChatGuard {
        request_id: chat.request_id,
        manager: chat.chat_manager,
    };
    let client = match LoopbackClient::new(&chat.base_url) {
        Ok(client) => client,
        Err(error) => {
            chat.events.emit(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                message: format!("Invalid loopback endpoint: {error:?}"),
            });
            return;
        }
    };

    let response = match client
        .post_json("chat/completions", &chat.api_key, &chat.body)
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let crashed = !matches!(chat.supervisor.state().state, RuntimeState::Ready);
            chat.events.emit(ChatEvent::Error {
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
        chat.events.emit(ChatEvent::Error {
            kind,
            message: format!("llama-server returned HTTP {status}: {body}"),
        });
        return;
    }

    let mut response = response;
    let mut parser = SseParser::default();
    let mut progress = StreamProgress::default();
    let started_at = Instant::now();

    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                for frame in parser.push(&chunk) {
                    if process_frame(frame, &mut progress, &chat.events, started_at) {
                        return;
                    }
                }
            }
            Ok(None) => {
                for frame in parser.finish() {
                    if process_frame(frame, &mut progress, &chat.events, started_at) {
                        return;
                    }
                }
                if let Some(reason) = progress.finish_reason.take() {
                    finish_stream(reason, &progress, &chat.events, started_at);
                } else {
                    report_premature_eof(&chat.events);
                }
                break;
            }
            Err(error) => {
                let crashed = !matches!(chat.supervisor.state().state, RuntimeState::Ready);
                chat.events.emit(ChatEvent::Error {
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

#[derive(Default)]
struct StreamProgress {
    finish_reason: Option<String>,
    server_timings: bool,
    completion_tokens: Option<u32>,
}

fn process_frame(
    frame: aangan_chat::SseFrame,
    progress: &mut StreamProgress,
    events: &ChatEventSink,
    started_at: Instant,
) -> bool {
    match frame {
        aangan_chat::SseFrame::Data(data) => match parse_openai_chunk(&data) {
            Ok(parsed) => {
                for event in parsed {
                    match event {
                        ChatEvent::Finished { reason } => {
                            progress.finish_reason = Some(reason);
                        }
                        ChatEvent::Usage {
                            prompt_tokens,
                            completion_tokens,
                        } => {
                            progress.completion_tokens = Some(completion_tokens);
                            events.emit(ChatEvent::Usage {
                                prompt_tokens,
                                completion_tokens,
                            });
                        }
                        ChatEvent::Timings {
                            prompt_tok_s,
                            gen_tok_s,
                        } => {
                            progress.server_timings = true;
                            events.emit(ChatEvent::Timings {
                                prompt_tok_s,
                                gen_tok_s,
                            });
                        }
                        other => {
                            events.emit(other);
                        }
                    }
                }
                false
            }
            Err(kind) => {
                events.emit(ChatEvent::Error {
                    kind,
                    message: "llama-server returned malformed chat JSON.".into(),
                });
                true
            }
        },
        aangan_chat::SseFrame::Done => {
            let reason = progress
                .finish_reason
                .take()
                .unwrap_or_else(|| "stop".into());
            finish_stream(reason, progress, events, started_at);
            true
        }
        aangan_chat::SseFrame::Malformed(message) => {
            events.emit(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                message,
            });
            true
        }
    }
}

fn finish_stream(
    reason: String,
    progress: &StreamProgress,
    events: &ChatEventSink,
    started_at: Instant,
) {
    if !progress.server_timings
        && let Some(completion_tokens) = progress.completion_tokens
    {
        let elapsed = started_at.elapsed().as_secs_f64();
        if elapsed > 0.0 {
            events.emit(ChatEvent::Timings {
                prompt_tok_s: 0.0,
                gen_tok_s: f64::from(completion_tokens) / elapsed,
            });
        }
    }
    events.emit(ChatEvent::Finished { reason });
}

fn report_premature_eof(events: &ChatEventSink) {
    events.emit(ChatEvent::Error {
        kind: ChatErrorKind::BadResponse,
        message: "llama-server closed the chat stream before completion.".into(),
    });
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
pub fn chat_stop(request_id: String, chat: State<'_, Arc<ChatManager>>) -> Result<(), String> {
    chat.stop(&request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event_sink(events: Arc<Mutex<Vec<ChatEvent>>>) -> Arc<ChatEventSink> {
        Arc::new(ChatEventSink::new(move |event| {
            if let Ok(mut events) = events.lock() {
                events.push(event);
            }
        }))
    }

    fn task_abort_handle() -> AbortHandle {
        let task = tokio::spawn(std::future::pending::<()>());
        let handle = task.abort_handle();
        task.abort();
        handle
    }

    #[tokio::test]
    async fn manager_rejects_busy_and_stop_suppresses_later_events() {
        let manager = ChatManager::new();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));
        manager
            .begin("first".into(), task_abort_handle(), Arc::clone(&events))
            .unwrap();
        events.emit(ChatEvent::Started {
            request_id: "first".into(),
        });

        let busy = manager.begin(
            "second".into(),
            task_abort_handle(),
            event_sink(Arc::new(Mutex::new(Vec::new()))),
        );
        assert!(matches!(
            busy,
            Err(ChatEvent::Error {
                kind: ChatErrorKind::Busy,
                ..
            })
        ));

        manager.stop("first").unwrap();
        assert!(!events.emit(ChatEvent::Delta {
            text: "late".into()
        }));
        let recorded = recorded.lock().unwrap();
        assert!(matches!(
            recorded.as_slice(),
            [ChatEvent::Started { .. }, ChatEvent::Stopped]
        ));
    }

    #[tokio::test]
    async fn completion_releases_its_owned_active_slot() {
        let manager = Arc::new(ChatManager::new());
        manager
            .begin(
                "finished".into(),
                task_abort_handle(),
                event_sink(Arc::new(Mutex::new(Vec::new()))),
            )
            .unwrap();
        let guard = ActiveChatGuard {
            request_id: "finished".into(),
            manager: Arc::clone(&manager),
        };
        assert_eq!(
            manager.active.lock().unwrap().as_ref().unwrap().request_id,
            "finished"
        );
        drop(guard);
        assert!(manager.active.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn old_request_guard_does_not_clear_replacement() {
        let manager = Arc::new(ChatManager::new());
        manager
            .begin(
                "old".into(),
                task_abort_handle(),
                event_sink(Arc::new(Mutex::new(Vec::new()))),
            )
            .unwrap();
        let old_guard = ActiveChatGuard {
            request_id: "old".into(),
            manager: Arc::clone(&manager),
        };
        manager.active.lock().unwrap().take();
        manager
            .begin(
                "replacement".into(),
                task_abort_handle(),
                event_sink(Arc::new(Mutex::new(Vec::new()))),
            )
            .unwrap();

        drop(old_guard);
        assert_eq!(
            manager.active.lock().unwrap().as_ref().unwrap().request_id,
            "replacement"
        );
    }

    #[test]
    fn frame_handler_completes_on_done_and_reports_premature_eof() {
        let done_events = Arc::new(Mutex::new(Vec::new()));
        let done_sink = event_sink(Arc::clone(&done_events));
        let mut progress = StreamProgress::default();
        assert!(process_frame(
            aangan_chat::SseFrame::Done,
            &mut progress,
            &done_sink,
            Instant::now()
        ));
        assert!(matches!(
            done_events.lock().unwrap().as_slice(),
            [ChatEvent::Finished { reason }] if reason == "stop"
        ));

        let eof_events = Arc::new(Mutex::new(Vec::new()));
        let eof_sink = event_sink(Arc::clone(&eof_events));
        report_premature_eof(&eof_sink);
        assert!(matches!(
            eof_events.lock().unwrap().as_slice(),
            [ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                ..
            }]
        ));
    }

    #[test]
    fn eof_processes_trailing_frames_and_requires_completion_marker() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));
        let mut parser = SseParser::default();
        assert!(
            parser
                .push(b"data: {\"choices\":[{\"delta\":{\"content\":\"tail\"}}]}")
                .is_empty()
        );
        let mut progress = StreamProgress::default();
        for frame in parser.finish() {
            assert!(!process_frame(
                frame,
                &mut progress,
                &events,
                Instant::now()
            ));
        }
        report_premature_eof(&events);
        assert!(matches!(
            recorded.lock().unwrap().as_slice(),
            [
                ChatEvent::Delta { text },
                ChatEvent::Error {
                    kind: ChatErrorKind::BadResponse,
                    ..
                }
            ] if text == "tail"
        ));

        let completed = Arc::new(Mutex::new(Vec::new()));
        let completed_events = event_sink(Arc::clone(&completed));
        let mut parser = SseParser::default();
        assert!(
            parser
                .push(b"data: {\"choices\":[{\"finish_reason\":\"stop\"}]}")
                .is_empty()
        );
        let mut progress = StreamProgress::default();
        for frame in parser.finish() {
            assert!(!process_frame(
                frame,
                &mut progress,
                &completed_events,
                Instant::now()
            ));
        }
        finish_stream(
            progress.finish_reason.clone().unwrap(),
            &progress,
            &completed_events,
            Instant::now(),
        );
        assert!(matches!(
            completed.lock().unwrap().as_slice(),
            [ChatEvent::Finished { reason }] if reason == "stop"
        ));
    }

    #[test]
    fn finish_reason_at_eof_completes_and_uses_usage_for_fallback_rate() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));
        let progress = StreamProgress {
            finish_reason: Some("stop".into()),
            server_timings: false,
            completion_tokens: Some(5),
        };
        finish_stream("stop".into(), &progress, &events, Instant::now());
        let recorded = recorded.lock().unwrap();
        assert!(matches!(recorded.last(), Some(ChatEvent::Finished { .. })));
        assert!(recorded.iter().any(
            |event| matches!(event, ChatEvent::Timings { gen_tok_s, .. } if *gen_tok_s > 0.0)
        ));
    }

    #[test]
    fn event_sink_does_not_emit_after_terminal_event() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));
        assert!(events.emit(ChatEvent::Finished {
            reason: "stop".into(),
        }));
        assert!(!events.emit(ChatEvent::Delta {
            text: "late".into()
        }));
        assert_eq!(recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn completion_rate_is_not_inferred_from_delta_word_boundaries() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));
        let mut progress = StreamProgress::default();
        assert!(!process_frame(
            aangan_chat::SseFrame::Data(r#"{"choices":[{"delta":{"content":"hel"}}]}"#.into()),
            &mut progress,
            &events,
            Instant::now()
        ));
        assert!(!process_frame(
            aangan_chat::SseFrame::Data(r#"{"choices":[{"delta":{"content":"lo world"}}]}"#.into()),
            &mut progress,
            &events,
            Instant::now()
        ));
        assert!(
            recorded
                .lock()
                .unwrap()
                .iter()
                .all(|event| !matches!(event, ChatEvent::Timings { .. }))
        );
    }
}
