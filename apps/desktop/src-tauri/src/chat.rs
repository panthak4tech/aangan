use aangan_chat::store::{ChatStore, Conversation, ConversationSummary, MessageStatus};
use aangan_chat::{
    ChatErrorKind, ChatEvent, ChatRequest, SseParser, build_request_body, classify_http_error,
    parse_openai_chunk,
};
use aangan_net::LoopbackClient;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tauri::{State, ipc::Channel};
use tokio::task::AbortHandle;

use crate::runtime::supervisor::{RuntimeState, RuntimeSupervisor};

struct ActiveChat {
    request_id: String,
    abort_handle: AbortHandle,
    events: Arc<ChatEventSink>,
    pending: Arc<Mutex<Option<PendingAssistant>>>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone)]
struct PendingAssistant {
    message_id: i64,
    content: String,
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    gen_tok_s: Option<f64>,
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
    conversation_id: Option<String>,
    model_id: Option<String>,
    system_prompt: Option<String>,
    params: Value,
    user_content: String,
    base_url: String,
    api_key: String,
    events: Arc<ChatEventSink>,
    supervisor: Arc<RuntimeSupervisor>,
    chat_manager: Arc<ChatManager>,
    store: Arc<ChatStore>,
    pending: Arc<Mutex<Option<PendingAssistant>>>,
    cancelled: Arc<AtomicBool>,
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
        store: &Arc<ChatStore>,
    ) -> Result<String, ChatEvent> {
        let Some(user_content) = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == aangan_chat::ChatRole::User)
            .map(|message| message.content.clone())
        else {
            let event = ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                message: "A chat request must contain a user message.".into(),
            };
            let _ = on_event.send(event.clone());
            return Err(event);
        };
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
        let conversation_id = request.conversation_id;
        let system_prompt = request
            .messages
            .iter()
            .find(|message| message.role == aangan_chat::ChatRole::System)
            .map(|message| message.content.clone());
        let model_id = supervisor.state().model_id;
        let params = json!({
            "temperature": request.temperature,
            "max_tokens": request.max_tokens,
        });
        let supervisor = Arc::clone(supervisor);
        let chat_manager = Arc::clone(self);
        let store = Arc::clone(store);
        let pending = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let events = Arc::new(ChatEventSink::new(move |event| {
            let _ = on_event.send(event);
        }));
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();

        let task = tokio::spawn(run_chat(ChatRun {
            request_id: request_id.clone(),
            body,
            conversation_id,
            model_id,
            system_prompt,
            params,
            user_content,
            base_url: endpoint.base_url,
            api_key: endpoint.key,
            events: Arc::clone(&events),
            supervisor: Arc::clone(&supervisor),
            chat_manager,
            store,
            pending: Arc::clone(&pending),
            cancelled: Arc::clone(&cancelled),
            start_rx,
        }));
        if let Err(event) = self.begin(
            request_id.clone(),
            task.abort_handle(),
            Arc::clone(&events),
            pending,
            cancelled,
        ) {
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
        pending: Arc<Mutex<Option<PendingAssistant>>>,
        cancelled: Arc<AtomicBool>,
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
            pending,
            cancelled,
        });
        Ok(())
    }

    fn stop(&self, request_id: &str) -> Result<Option<PendingAssistant>, String> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| "Chat state is unavailable.".to_string())?;
        let Some(chat) = active.as_ref() else {
            return Ok(None);
        };
        if chat.request_id != request_id {
            return Err("The chat request is no longer active.".into());
        }
        chat.cancelled.store(true, Ordering::Release);
        let pending = chat
            .pending
            .lock()
            .map_err(|_| "Chat state is unavailable.".to_string())?
            .clone();
        chat.events.emit(ChatEvent::Stopped);
        chat.abort_handle.abort();
        *active = None;
        Ok(pending)
    }
}

async fn run_chat(mut chat: ChatRun) {
    if (&mut chat.start_rx).await.is_err() {
        return;
    }
    let _guard = ActiveChatGuard {
        request_id: chat.request_id.clone(),
        manager: Arc::clone(&chat.chat_manager),
    };
    let store = Arc::clone(&chat.store);
    let conversation_id = chat.conversation_id.clone();
    let model_id = chat.model_id.clone();
    let system_prompt = chat.system_prompt.clone();
    let params = chat.params.clone();
    let user_content = chat.user_content.clone();
    let pending = Arc::clone(&chat.pending);
    let cancelled = Arc::clone(&chat.cancelled);
    let exchange = tokio::task::spawn_blocking(move || {
        let exchange = store.begin_exchange(
            conversation_id.as_deref(),
            model_id.as_deref(),
            system_prompt.as_deref(),
            &params,
            &user_content,
        )?;
        let mut pending = pending
            .lock()
            .map_err(|_| "Chat state is unavailable.".to_string())?;
        if cancelled.load(Ordering::Acquire) {
            store.finalize_assistant_message(
                exchange.1,
                MessageStatus::Stopped,
                "",
                None,
                None,
                None,
            )?;
        } else {
            *pending = Some(PendingAssistant {
                message_id: exchange.1,
                content: String::new(),
                prompt_tokens: None,
                completion_tokens: None,
                gen_tok_s: None,
            });
        }
        Ok::<_, String>(exchange)
    })
    .await;
    let (conversation_id, message_id) = match exchange {
        Ok(Ok(exchange)) => exchange,
        Ok(Err(error)) => {
            chat.events.emit(ChatEvent::Error {
                kind: ChatErrorKind::Other,
                message: format!("Could not save chat messages: {error}"),
            });
            return;
        }
        Err(error) => {
            chat.events.emit(ChatEvent::Error {
                kind: ChatErrorKind::Other,
                message: format!("Could not save chat messages: {error}"),
            });
            return;
        }
    };
    let result = run_chat_stream(&chat, message_id).await;
    let store = Arc::clone(&chat.store);
    if let Err(error) = tokio::task::spawn_blocking(move || {
        store.finalize_assistant_message(
            message_id,
            result.status,
            &result.content,
            result.prompt_tokens,
            result.completion_tokens,
            result.gen_tok_s,
        )
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|result| result)
    {
        eprintln!("could not finalize chat message for {conversation_id}: {error}");
    }
}

struct AssistantResult {
    status: MessageStatus,
    content: String,
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    gen_tok_s: Option<f64>,
}

fn empty_assistant_result(status: MessageStatus) -> AssistantResult {
    AssistantResult {
        status,
        content: String::new(),
        prompt_tokens: None,
        completion_tokens: None,
        gen_tok_s: None,
    }
}

async fn run_chat_stream(chat: &ChatRun, message_id: i64) -> AssistantResult {
    let client = match LoopbackClient::new(&chat.base_url) {
        Ok(client) => client,
        Err(error) => {
            chat.events.emit(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                message: format!("Invalid loopback endpoint: {error:?}"),
            });
            return empty_assistant_result(MessageStatus::Error);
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
            return empty_assistant_result(MessageStatus::Error);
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
        return empty_assistant_result(MessageStatus::Error);
    }

    let mut response = response;
    let mut parser = SseParser::default();
    let mut progress = StreamProgress::default();
    let started_at = Instant::now();
    let mut last_flush = Instant::now();

    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                for frame in parser.push(&chunk) {
                    if process_frame(frame, &mut progress, &chat.events, started_at) {
                        break;
                    }
                }
                if let Ok(mut pending) = chat.pending.lock()
                    && let Some(pending) = pending.as_mut()
                {
                    pending.content.clone_from(&progress.content);
                    pending.prompt_tokens = progress.prompt_tokens;
                    pending.completion_tokens = progress.completion_tokens;
                    pending.gen_tok_s = progress.gen_tok_s;
                }
                if last_flush.elapsed() >= Duration::from_secs(2) {
                    let store = Arc::clone(&chat.store);
                    let content = progress.content.clone();
                    let flush = tokio::task::spawn_blocking(move || {
                        store.flush_assistant_partial(message_id, &content)
                    })
                    .await;
                    if let Err(error) = flush
                        .map_err(|error| error.to_string())
                        .and_then(|result| result)
                    {
                        chat.events.emit(ChatEvent::Error {
                            kind: ChatErrorKind::Other,
                            message: format!("Could not save the partial chat response: {error}"),
                        });
                        progress.status = Some(MessageStatus::Error);
                        break;
                    }
                    last_flush = Instant::now();
                }
                if progress.status.is_some() {
                    break;
                }
            }
            Ok(None) => {
                for frame in parser.finish() {
                    if process_frame(frame, &mut progress, &chat.events, started_at) {
                        break;
                    }
                }
                if progress.status.is_some() {
                    break;
                } else if let Some(reason) = progress.finish_reason.take() {
                    finish_stream(reason, &mut progress, &chat.events, started_at);
                    progress.status = Some(MessageStatus::Complete);
                } else {
                    report_premature_eof(&chat.events);
                    progress.status = Some(MessageStatus::Error);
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
                progress.status = Some(MessageStatus::Error);
                break;
            }
        }
    }
    if let Ok(mut pending) = chat.pending.lock()
        && let Some(pending) = pending.as_mut()
    {
        pending.content.clone_from(&progress.content);
        pending.prompt_tokens = progress.prompt_tokens;
        pending.completion_tokens = progress.completion_tokens;
        pending.gen_tok_s = progress.gen_tok_s;
    }
    AssistantResult {
        status: progress.status.unwrap_or(MessageStatus::Error),
        content: progress.content,
        prompt_tokens: progress.prompt_tokens,
        completion_tokens: progress.completion_tokens,
        gen_tok_s: progress.gen_tok_s,
    }
}

#[derive(Default)]
struct StreamProgress {
    status: Option<MessageStatus>,
    finish_reason: Option<String>,
    server_timings: bool,
    completion_tokens: Option<u32>,
    prompt_tokens: Option<u32>,
    gen_tok_s: Option<f64>,
    content: String,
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
                            progress.prompt_tokens = Some(prompt_tokens);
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
                            progress.gen_tok_s = Some(gen_tok_s);
                            events.emit(ChatEvent::Timings {
                                prompt_tok_s,
                                gen_tok_s,
                            });
                        }
                        ChatEvent::Delta { text } => {
                            progress.content.push_str(&text);
                            events.emit(ChatEvent::Delta { text });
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
                progress.status = Some(MessageStatus::Error);
                true
            }
        },
        aangan_chat::SseFrame::Done => {
            let reason = progress
                .finish_reason
                .take()
                .unwrap_or_else(|| "stop".into());
            finish_stream(reason, progress, events, started_at);
            progress.status = Some(MessageStatus::Complete);
            true
        }
        aangan_chat::SseFrame::Malformed(message) => {
            events.emit(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                message,
            });
            progress.status = Some(MessageStatus::Error);
            true
        }
    }
}

fn finish_stream(
    reason: String,
    progress: &mut StreamProgress,
    events: &ChatEventSink,
    started_at: Instant,
) {
    if !progress.server_timings
        && let Some(completion_tokens) = progress.completion_tokens
    {
        let elapsed = started_at.elapsed().as_secs_f64();
        if elapsed > 0.0 {
            let gen_tok_s = f64::from(completion_tokens) / elapsed;
            progress.gen_tok_s = Some(gen_tok_s);
            events.emit(ChatEvent::Timings {
                prompt_tok_s: 0.0,
                gen_tok_s,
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

async fn store_call<T, F>(store: Arc<ChatStore>, operation: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&ChatStore) -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(move || operation(&store))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn chat_list_conversations(
    store: State<'_, Arc<ChatStore>>,
) -> Result<Vec<ConversationSummary>, String> {
    store_call(Arc::clone(store.inner()), ChatStore::list_conversations).await
}

#[tauri::command]
pub async fn chat_get_conversation(
    id: String,
    store: State<'_, Arc<ChatStore>>,
) -> Result<Conversation, String> {
    store_call(Arc::clone(store.inner()), move |store| {
        store.get_conversation(&id)
    })
    .await
}

#[tauri::command]
pub async fn chat_create_conversation(
    model_id: Option<String>,
    store: State<'_, Arc<ChatStore>>,
) -> Result<ConversationSummary, String> {
    store_call(Arc::clone(store.inner()), move |store| {
        store.create_conversation(model_id.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn chat_rename(
    id: String,
    title: String,
    store: State<'_, Arc<ChatStore>>,
) -> Result<(), String> {
    store_call(Arc::clone(store.inner()), move |store| {
        store.rename(&id, &title)
    })
    .await
}

#[tauri::command]
pub async fn chat_set_system_prompt(
    id: String,
    prompt: String,
    store: State<'_, Arc<ChatStore>>,
) -> Result<(), String> {
    store_call(Arc::clone(store.inner()), move |store| {
        store.set_system_prompt(&id, &prompt)
    })
    .await
}

#[tauri::command]
pub async fn chat_set_params(
    id: String,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    store: State<'_, Arc<ChatStore>>,
) -> Result<(), String> {
    let params = json!({ "temperature": temperature, "max_tokens": max_tokens });
    store_call(Arc::clone(store.inner()), move |store| {
        store.set_params(&id, &params)
    })
    .await
}

#[tauri::command]
pub async fn chat_delete_conversation(
    id: String,
    store: State<'_, Arc<ChatStore>>,
) -> Result<(), String> {
    store_call(Arc::clone(store.inner()), move |store| {
        store.delete_conversation(&id)
    })
    .await
}

#[tauri::command]
pub async fn chat_delete_all(store: State<'_, Arc<ChatStore>>) -> Result<(), String> {
    store_call(Arc::clone(store.inner()), ChatStore::delete_all).await
}

#[tauri::command]
pub async fn chat_export(
    id: String,
    format: String,
    store: State<'_, Arc<ChatStore>>,
) -> Result<String, String> {
    store_call(Arc::clone(store.inner()), move |store| {
        match format.as_str() {
            "markdown" => store.export_markdown(&id),
            "json" => store.export_json(&id),
            _ => Err("chat export format must be markdown or json".into()),
        }
    })
    .await
}

#[tauri::command]
pub async fn chat_send(
    request: ChatRequest,
    on_event: Channel<ChatEvent>,
    chat: State<'_, Arc<ChatManager>>,
    supervisor: State<'_, Arc<RuntimeSupervisor>>,
    store: State<'_, Arc<ChatStore>>,
) -> Result<String, String> {
    chat.send(request, on_event, supervisor.inner(), store.inner())
        .map_err(|event| match event {
            ChatEvent::Error { kind, message } => format!("{kind:?}: {message}"),
            _ => "Chat request failed.".into(),
        })
}

#[tauri::command]
pub async fn chat_stop(
    request_id: String,
    chat: State<'_, Arc<ChatManager>>,
    store: State<'_, Arc<ChatStore>>,
) -> Result<(), String> {
    if let Some(pending) = chat.stop(&request_id)? {
        store_call(Arc::clone(store.inner()), move |store| {
            store.finalize_assistant_message(
                pending.message_id,
                MessageStatus::Stopped,
                &pending.content,
                pending.prompt_tokens,
                pending.completion_tokens,
                pending.gen_tok_s,
            )
        })
        .await?;
    }
    Ok(())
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

    fn empty_pending() -> Arc<Mutex<Option<PendingAssistant>>> {
        Arc::new(Mutex::new(None))
    }

    fn no_cancel() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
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
        let pending = empty_pending();
        *pending.lock().unwrap() = Some(PendingAssistant {
            message_id: 7,
            content: "partial reply".into(),
            prompt_tokens: Some(3),
            completion_tokens: Some(2),
            gen_tok_s: Some(12.0),
        });
        manager
            .begin(
                "first".into(),
                task_abort_handle(),
                Arc::clone(&events),
                Arc::clone(&pending),
                no_cancel(),
            )
            .unwrap();
        events.emit(ChatEvent::Started {
            request_id: "first".into(),
        });

        let busy = manager.begin(
            "second".into(),
            task_abort_handle(),
            event_sink(Arc::new(Mutex::new(Vec::new()))),
            empty_pending(),
            no_cancel(),
        );
        assert!(matches!(
            busy,
            Err(ChatEvent::Error {
                kind: ChatErrorKind::Busy,
                ..
            })
        ));

        let stopped = manager.stop("first").unwrap().unwrap();
        assert_eq!(stopped.message_id, 7);
        assert_eq!(stopped.content, "partial reply");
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
                empty_pending(),
                no_cancel(),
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
                empty_pending(),
                no_cancel(),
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
                empty_pending(),
                no_cancel(),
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
            &mut progress,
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
        let mut progress = StreamProgress {
            finish_reason: Some("stop".into()),
            server_timings: false,
            completion_tokens: Some(5),
            ..StreamProgress::default()
        };
        finish_stream("stop".into(), &mut progress, &events, Instant::now());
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
