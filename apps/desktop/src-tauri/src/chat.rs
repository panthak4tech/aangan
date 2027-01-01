use aangan_chat::store::{ChatStore, Conversation, ConversationSummary, MessageStatus};
use aangan_chat::{
    ChatErrorKind, ChatEvent, ChatRequest, SseParser, build_request_body, classify_http_error,
    parse_openai_chunk,
};
use aangan_net::LoopbackClient;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tauri::{State, ipc::Channel};
use tokio::task::AbortHandle;

use crate::runtime::supervisor::{RuntimeState, RuntimeSupervisor};

pub struct ChatStorage {
    path: PathBuf,
    state: Mutex<ChatStorageState>,
}

struct ChatStorageState {
    store: Option<Arc<ChatStore>>,
    error: Option<String>,
}

impl ChatStorage {
    pub fn open(path: PathBuf) -> Self {
        let (store, error) = match ChatStore::open(&path) {
            Ok(store) => (Some(Arc::new(store)), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            path,
            state: Mutex::new(ChatStorageState { store, error }),
        }
    }

    pub(crate) fn store(&self) -> Result<Arc<ChatStore>, String> {
        let state = self
            .state
            .lock()
            .map_err(|_| "chat storage state is unavailable".to_string())?;
        state.store.clone().ok_or_else(|| {
            state
                .error
                .clone()
                .unwrap_or_else(|| "chat storage is unavailable".into())
        })
    }

    fn retry(&self) -> Result<(), String> {
        if self.store().is_ok() {
            return Ok(());
        }
        self.replace_store(false)
    }

    fn reset(&self) -> Result<(), String> {
        self.replace_store(true)
    }

    fn replace_store(&self, reset: bool) -> Result<(), String> {
        if reset {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "chat storage state is unavailable".to_string())?;
            if let Some(store) = state.store.take() {
                if Arc::strong_count(&store) > 1 {
                    state.store = Some(store);
                    return Err(
                        "chat storage is currently in use; try resetting again later".into(),
                    );
                }
                drop(store);
            }
        }
        let store = if reset {
            ChatStore::reset(&self.path)
        } else {
            ChatStore::open(&self.path)
        }
        .inspect_err(|error| {
            if let Ok(mut state) = self.state.lock() {
                state.error = Some(error.clone());
            }
        })?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| "chat storage state is unavailable".to_string())?;
        state.store = Some(Arc::new(store));
        state.error = None;
        Ok(())
    }
}

struct ActiveChat {
    request_id: String,
    abort_handle: AbortHandle,
    events: Arc<ChatEventSink>,
    pending: Arc<Mutex<Option<PendingAssistant>>>,
    cancelled: Arc<AtomicBool>,
}

struct StoppedAssistant {
    pending: Option<PendingAssistant>,
    events: Arc<ChatEventSink>,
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
    state: Mutex<TerminalEventState>,
    send: Box<dyn Fn(ChatEvent) + Send + Sync>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalEventState {
    Open,
    Reserved,
    Sent,
}

impl ChatEventSink {
    fn new(send: impl Fn(ChatEvent) + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::new(TerminalEventState::Open),
            send: Box::new(send),
        }
    }

    fn emit(&self, event: ChatEvent) -> bool {
        let is_terminal = matches!(
            event,
            ChatEvent::Finished { .. } | ChatEvent::Stopped | ChatEvent::Error { .. }
        );
        if is_terminal {
            self.claim_terminal() && self.emit_claimed(event)
        } else {
            let Ok(state) = self.state.lock() else {
                return false;
            };
            if *state != TerminalEventState::Open {
                return false;
            }
            (self.send)(event);
            true
        }
    }

    fn claim_terminal(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if *state != TerminalEventState::Open {
            return false;
        }
        *state = TerminalEventState::Reserved;
        true
    }

    fn emit_claimed(&self, event: ChatEvent) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if *state != TerminalEventState::Reserved {
            return false;
        }
        (self.send)(event);
        *state = TerminalEventState::Sent;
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
    retry_message_id: Option<i64>,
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
        let retry_message_id = request.retry_message_id;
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
            retry_message_id,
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

    fn stop(&self, request_id: &str) -> Result<Option<StoppedAssistant>, String> {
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
        if !chat.events.claim_terminal() {
            return Ok(None);
        }
        chat.cancelled.store(true, Ordering::Release);
        let pending = chat
            .pending
            .lock()
            .map_err(|_| "Chat state is unavailable.".to_string())?
            .clone();
        let events = Arc::clone(&chat.events);
        chat.abort_handle.abort();
        *active = None;
        Ok(Some(StoppedAssistant { pending, events }))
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
    let retry_message_id = chat.retry_message_id;
    let pending = Arc::clone(&chat.pending);
    let cancelled = Arc::clone(&chat.cancelled);
    let cancelled_for_exchange = Arc::clone(&cancelled);
    let exchange = tokio::task::spawn_blocking(move || {
        let exchange = match (conversation_id.as_deref(), retry_message_id) {
            (Some(conversation_id), Some(user_message_id)) => store.retry_exchange(
                conversation_id,
                user_message_id,
                model_id.as_deref(),
                system_prompt.as_deref(),
                &params,
                &user_content,
            )?,
            (None, Some(_)) => return Err("retry requires an existing conversation".into()),
            (conversation_id, None) => store.begin_exchange(
                conversation_id,
                model_id.as_deref(),
                system_prompt.as_deref(),
                &params,
                &user_content,
            )?,
        };
        let mut pending = pending
            .lock()
            .map_err(|_| "Chat state is unavailable.".to_string())?;
        if cancelled_for_exchange.load(Ordering::Acquire) {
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
    chat.events.emit(ChatEvent::Conversation {
        conversation_id: conversation_id.clone(),
    });
    if cancelled.load(Ordering::Acquire) {
        return;
    }
    let result = run_chat_stream(&chat, message_id).await;
    finalize_assistant_result(
        Arc::clone(&chat.store),
        Arc::clone(&chat.events),
        message_id,
        result,
    )
    .await;
}

async fn finalize_assistant_result(
    store: Arc<ChatStore>,
    events: Arc<ChatEventSink>,
    message_id: i64,
    result: AssistantResult,
) {
    if !events.claim_terminal() {
        return;
    }
    let status = result.status;
    let content = result.content;
    let prompt_tokens = result.prompt_tokens;
    let completion_tokens = result.completion_tokens;
    let gen_tok_s = result.gen_tok_s;
    let finish_reason = result.finish_reason;
    let stream_error = result.error;
    let persist_status = status.clone();
    let persist_content = content.clone();
    let finalize_store = Arc::clone(&store);
    let finalize_result = tokio::task::spawn_blocking(move || {
        finalize_store.finalize_assistant_message(
            message_id,
            persist_status,
            &persist_content,
            prompt_tokens,
            completion_tokens,
            gen_tok_s,
        )
    })
    .await
    .map_err(|error| error.to_string())
    .and_then(|result| result);
    if let Err(error) = finalize_result {
        let recovery_store = Arc::clone(&store);
        let recovery_result = tokio::task::spawn_blocking(move || {
            recovery_store.flush_assistant_partial(message_id, &content)
        })
        .await
        .map_err(|flush_error| flush_error.to_string())
        .and_then(|result| result);
        let message = match recovery_result {
            Ok(()) => format!(
                "Could not save the completed chat response: {error}. The response text was saved for recovery."
            ),
            Err(recovery_error) => format!(
                "Could not save the completed chat response: {error}. Could not save its recovery text: {recovery_error}."
            ),
        };
        events.emit_claimed(ChatEvent::Error {
            kind: ChatErrorKind::Other,
            message,
        });
        return;
    }
    if let Some(error) = stream_error {
        events.emit_claimed(error);
    } else if status == MessageStatus::Complete {
        events.emit_claimed(ChatEvent::Finished {
            reason: finish_reason.unwrap_or_else(|| "stop".into()),
        });
    } else {
        events.emit_claimed(ChatEvent::Stopped);
    }
}

struct AssistantResult {
    status: MessageStatus,
    content: String,
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    gen_tok_s: Option<f64>,
    finish_reason: Option<String>,
    error: Option<ChatEvent>,
}

fn empty_assistant_result(status: MessageStatus, error: ChatEvent) -> AssistantResult {
    AssistantResult {
        status,
        content: String::new(),
        prompt_tokens: None,
        completion_tokens: None,
        gen_tok_s: None,
        finish_reason: None,
        error: Some(error),
    }
}

async fn run_chat_stream(chat: &ChatRun, message_id: i64) -> AssistantResult {
    let client = match LoopbackClient::new(&chat.base_url) {
        Ok(client) => client,
        Err(error) => {
            return empty_assistant_result(
                MessageStatus::Error,
                ChatEvent::Error {
                    kind: ChatErrorKind::BadResponse,
                    message: format!("Invalid loopback endpoint: {error:?}"),
                },
            );
        }
    };

    let response = match client
        .post_json("chat/completions", &chat.api_key, &chat.body)
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let crashed = !matches!(chat.supervisor.state().state, RuntimeState::Ready);
            return empty_assistant_result(
                MessageStatus::Error,
                ChatEvent::Error {
                    kind: if crashed {
                        ChatErrorKind::ServerCrashed
                    } else {
                        ChatErrorKind::Other
                    },
                    message: format!("Could not connect to llama-server: {error:?}"),
                },
            );
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let kind = classify_http_error(status.as_u16(), &body);
        return empty_assistant_result(
            MessageStatus::Error,
            ChatEvent::Error {
                kind,
                message: format!("llama-server returned HTTP {status}: {body}"),
            },
        );
    }

    let mut response = response;
    let mut parser = SseParser::default();
    let mut progress = StreamProgress::default();
    let started_at = Instant::now();
    let mut last_flush = Instant::now();
    let mut last_flushed_length = 0;

    loop {
        let chunk = tokio::select! {
            chunk = response.chunk() => Some(chunk),
            _ = tokio::time::sleep_until(
                tokio::time::Instant::from_std(last_flush + Duration::from_secs(2))
            ) => None,
        };
        let Some(chunk) = chunk else {
            if progress.content.len() > last_flushed_length {
                if let Err(error) = flush_assistant_text(
                    Arc::clone(&chat.store),
                    message_id,
                    progress.content.clone(),
                )
                .await
                {
                    record_stream_error(
                        &mut progress,
                        ChatErrorKind::Other,
                        format!("Could not save the partial chat response: {error}"),
                    );
                    break;
                }
                last_flushed_length = progress.content.len();
            }
            last_flush = Instant::now();
            continue;
        };
        match chunk {
            Ok(Some(chunk)) => {
                for frame in parser.push(&chunk) {
                    if process_frame(
                        frame,
                        &mut progress,
                        &chat.events,
                        Some(chat.pending.as_ref()),
                        started_at,
                    ) {
                        break;
                    }
                }
                if update_pending(&chat.pending, &progress).is_err() {
                    record_stream_error(
                        &mut progress,
                        ChatErrorKind::Other,
                        "Chat state is unavailable.",
                    );
                }
                if last_flush.elapsed() >= Duration::from_secs(2)
                    && progress.content.len() > last_flushed_length
                {
                    if let Err(error) = flush_assistant_text(
                        Arc::clone(&chat.store),
                        message_id,
                        progress.content.clone(),
                    )
                    .await
                    {
                        record_stream_error(
                            &mut progress,
                            ChatErrorKind::Other,
                            format!("Could not save the partial chat response: {error}"),
                        );
                        break;
                    }
                    last_flushed_length = progress.content.len();
                    last_flush = Instant::now();
                }
                if progress.status.is_some() {
                    break;
                }
            }
            Ok(None) => {
                for frame in parser.finish() {
                    if process_frame(
                        frame,
                        &mut progress,
                        &chat.events,
                        Some(chat.pending.as_ref()),
                        started_at,
                    ) {
                        break;
                    }
                }
                if progress.status.is_some() {
                    break;
                } else if let Some(reason) = progress.finish_reason.take() {
                    finish_stream(reason, &mut progress, &chat.events, started_at);
                    progress.status = Some(MessageStatus::Complete);
                } else {
                    report_premature_eof(&mut progress);
                }
                break;
            }
            Err(error) => {
                let crashed = !matches!(chat.supervisor.state().state, RuntimeState::Ready);
                record_stream_error(
                    &mut progress,
                    if crashed {
                        ChatErrorKind::ServerCrashed
                    } else {
                        ChatErrorKind::Other
                    },
                    format!("Chat stream failed: {error}"),
                );
                break;
            }
        }
    }
    let _ = update_pending(&chat.pending, &progress);
    AssistantResult {
        status: progress.status.unwrap_or(MessageStatus::Error),
        content: progress.content,
        prompt_tokens: progress.prompt_tokens,
        completion_tokens: progress.completion_tokens,
        gen_tok_s: progress.gen_tok_s,
        finish_reason: progress.finish_reason,
        error: progress.error,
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
    error: Option<ChatEvent>,
}

fn process_frame(
    frame: aangan_chat::SseFrame,
    progress: &mut StreamProgress,
    events: &ChatEventSink,
    pending: Option<&Mutex<Option<PendingAssistant>>>,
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
                            if let Some(pending) = pending
                                && update_pending(pending, progress).is_err()
                            {
                                record_stream_error(
                                    progress,
                                    ChatErrorKind::Other,
                                    "Chat state is unavailable.",
                                );
                                return true;
                            }
                            events.emit(ChatEvent::Delta { text });
                        }
                        ChatEvent::Error { kind, message } => {
                            record_stream_error(progress, kind, message);
                            return true;
                        }
                        other => {
                            events.emit(other);
                        }
                    }
                }
                false
            }
            Err(kind) => {
                record_stream_error(progress, kind, "llama-server returned malformed chat JSON.");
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
            record_stream_error(progress, ChatErrorKind::BadResponse, message);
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
    progress.finish_reason = Some(reason);
}

fn report_premature_eof(progress: &mut StreamProgress) {
    record_stream_error(
        progress,
        ChatErrorKind::BadResponse,
        "llama-server closed the chat stream before completion.",
    );
}

fn record_stream_error(
    progress: &mut StreamProgress,
    kind: ChatErrorKind,
    message: impl Into<String>,
) {
    progress.error = Some(ChatEvent::Error {
        kind,
        message: message.into(),
    });
    progress.status = Some(MessageStatus::Error);
}

fn update_pending(
    pending: &Mutex<Option<PendingAssistant>>,
    progress: &StreamProgress,
) -> Result<(), String> {
    let mut pending = pending
        .lock()
        .map_err(|_| "chat state is unavailable".to_string())?;
    if let Some(pending) = pending.as_mut() {
        pending.content.clone_from(&progress.content);
        pending.prompt_tokens = progress.prompt_tokens;
        pending.completion_tokens = progress.completion_tokens;
        pending.gen_tok_s = progress.gen_tok_s;
    }
    Ok(())
}

async fn flush_assistant_text(
    store: Arc<ChatStore>,
    message_id: i64,
    content: String,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || store.flush_assistant_partial(message_id, &content))
        .await
        .map_err(|error| error.to_string())?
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
    store: State<'_, Arc<ChatStorage>>,
) -> Result<Vec<ConversationSummary>, String> {
    store_call(store.store()?, ChatStore::list_conversations).await
}

#[tauri::command]
pub async fn chat_get_conversation(
    id: String,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<Conversation, String> {
    store_call(store.store()?, move |store| store.get_conversation(&id)).await
}

#[tauri::command]
pub async fn chat_create_conversation(
    model_id: Option<String>,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<ConversationSummary, String> {
    store_call(store.store()?, move |store| {
        store.create_conversation(model_id.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn chat_rename(
    id: String,
    title: String,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<(), String> {
    store_call(store.store()?, move |store| store.rename(&id, &title)).await
}

#[tauri::command]
pub async fn chat_set_system_prompt(
    id: String,
    prompt: String,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<(), String> {
    store_call(store.store()?, move |store| {
        store.set_system_prompt(&id, &prompt)
    })
    .await
}

#[tauri::command]
pub async fn chat_set_params(
    id: String,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<(), String> {
    let params = json!({ "temperature": temperature, "max_tokens": max_tokens });
    store_call(store.store()?, move |store| store.set_params(&id, &params)).await
}

#[tauri::command]
pub async fn chat_delete_conversation(
    id: String,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<(), String> {
    store_call(store.store()?, move |store| store.delete_conversation(&id)).await
}

#[tauri::command]
pub async fn chat_delete_all(store: State<'_, Arc<ChatStorage>>) -> Result<(), String> {
    store_call(store.store()?, ChatStore::delete_all).await
}

#[tauri::command]
pub async fn chat_storage_retry(storage: State<'_, Arc<ChatStorage>>) -> Result<(), String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || storage.retry())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn chat_storage_reset(storage: State<'_, Arc<ChatStorage>>) -> Result<(), String> {
    let storage = Arc::clone(storage.inner());
    tauri::async_runtime::spawn_blocking(move || storage.reset())
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn chat_export(
    id: String,
    format: String,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<String, String> {
    store_call(store.store()?, move |store| match format.as_str() {
        "markdown" => store.export_markdown(&id),
        "json" => store.export_json(&id),
        _ => Err("chat export format must be markdown or json".into()),
    })
    .await
}

fn parse_tokenize_count(body: &Value) -> Option<usize> {
    if let Some(tokens) = body.get("tokens").and_then(Value::as_array) {
        return Some(tokens.len());
    }
    body.get("tokens")
        .and_then(Value::as_u64)
        .or_else(|| body.get("token_count").and_then(Value::as_u64))
        .and_then(|tokens| usize::try_from(tokens).ok())
}

#[tauri::command]
pub async fn chat_tokenize(
    text: String,
    supervisor: State<'_, Arc<RuntimeSupervisor>>,
) -> Result<usize, String> {
    let endpoint = supervisor
        .endpoint()
        .ok_or_else(|| "The llama-server runtime is not ready.".to_string())?;
    let loopback_url = endpoint
        .base_url
        .strip_suffix("/v1")
        .unwrap_or(&endpoint.base_url);
    let client = LoopbackClient::new(loopback_url)
        .map_err(|error| format!("Invalid loopback endpoint: {error:?}"))?;
    let response = client
        .post_json("tokenize", &endpoint.key, &json!({ "content": text }))
        .await
        .map_err(|error| format!("Could not tokenize text: {error:?}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("llama-server returned HTTP {status}: {body}"));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|error| format!("Could not read tokenize response: {error}"))?;
    parse_tokenize_count(&body)
        .ok_or_else(|| "The tokenize response did not contain a token count.".to_string())
}

#[tauri::command]
pub async fn chat_send(
    request: ChatRequest,
    on_event: Channel<ChatEvent>,
    chat: State<'_, Arc<ChatManager>>,
    supervisor: State<'_, Arc<RuntimeSupervisor>>,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<String, String> {
    let store = store.store()?;
    chat.send(request, on_event, supervisor.inner(), &store)
        .map_err(|event| match event {
            ChatEvent::Error { kind, message } => format!("{kind:?}: {message}"),
            _ => "Chat request failed.".into(),
        })
}

#[tauri::command]
pub async fn chat_stop(
    request_id: String,
    chat: State<'_, Arc<ChatManager>>,
    store: State<'_, Arc<ChatStorage>>,
) -> Result<(), String> {
    if let Some(stopped) = chat.stop(&request_id)? {
        if let Some(pending) = stopped.pending {
            let result = store_call(store.store()?, move |store| {
                store.finalize_assistant_message(
                    pending.message_id,
                    MessageStatus::Stopped,
                    &pending.content,
                    pending.prompt_tokens,
                    pending.completion_tokens,
                    pending.gen_tok_s,
                )
            })
            .await;
            if let Err(error) = result {
                stopped.events.emit_claimed(ChatEvent::Error {
                    kind: ChatErrorKind::Other,
                    message: format!("Could not save the stopped chat response: {error}"),
                });
                return Err(error);
            }
        }
        stopped.events.emit_claimed(ChatEvent::Stopped);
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

    #[test]
    fn corrupt_chat_storage_is_recoverable_only_after_explicit_reset() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("chats").join("chats.db");
        std::fs::create_dir_all(path.parent().unwrap()).expect("create chat directory");
        std::fs::write(&path, "not a sqlite database").expect("write corrupt database");
        let storage = ChatStorage::open(path);

        assert!(storage.store().is_err());
        assert!(storage.retry().is_err());
        assert!(storage.reset().is_ok());
        assert!(storage.store().is_ok());
    }

    #[test]
    fn reset_waits_for_active_chat_store_references() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("chats").join("chats.db");
        let storage = ChatStorage::open(path);

        let active_store = storage.store().expect("get active store");
        assert!(storage.reset().is_err());
        drop(active_store);
        assert!(storage.reset().is_ok());
        assert!(storage.store().is_ok());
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
        let pending = stopped.pending.as_ref().unwrap();
        assert_eq!(pending.message_id, 7);
        assert_eq!(pending.content, "partial reply");
        stopped.events.emit_claimed(ChatEvent::Stopped);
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
            None,
            Instant::now()
        ));
        assert_eq!(progress.status, Some(MessageStatus::Complete));
        assert_eq!(progress.finish_reason.as_deref(), Some("stop"));

        let mut eof_progress = StreamProgress::default();
        report_premature_eof(&mut eof_progress);
        assert!(matches!(
            eof_progress.error,
            Some(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                ..
            })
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
                None,
                Instant::now()
            ));
        }
        report_premature_eof(&mut progress);
        assert!(matches!(
            recorded.lock().unwrap().as_slice(),
            [ChatEvent::Delta { text }] if text == "tail"
        ));
        assert!(matches!(
            progress.error,
            Some(ChatEvent::Error {
                kind: ChatErrorKind::BadResponse,
                ..
            })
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
                None,
                Instant::now()
            ));
        }
        finish_stream(
            progress.finish_reason.clone().unwrap(),
            &mut progress,
            &completed_events,
            Instant::now(),
        );
        assert!(matches!(progress.finish_reason.as_deref(), Some("stop")));
        assert!(completed.lock().unwrap().is_empty());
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
        assert!(
            recorded
                .iter()
                .all(|event| !matches!(event, ChatEvent::Finished { .. }))
        );
        assert_eq!(progress.finish_reason.as_deref(), Some("stop"));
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
    fn pending_content_is_updated_before_a_delta_is_emitted() {
        let pending = Arc::new(Mutex::new(Some(PendingAssistant {
            message_id: 1,
            content: String::new(),
            prompt_tokens: None,
            completion_tokens: None,
            gen_tok_s: None,
        })));
        let event_pending = Arc::clone(&pending);
        let events = ChatEventSink::new(move |event| {
            if matches!(event, ChatEvent::Delta { .. }) {
                assert_eq!(
                    event_pending.lock().unwrap().as_ref().unwrap().content,
                    "visible"
                );
            }
        });
        let mut progress = StreamProgress::default();

        assert!(!process_frame(
            aangan_chat::SseFrame::Data(r#"{"choices":[{"delta":{"content":"visible"}}]}"#.into()),
            &mut progress,
            &events,
            Some(pending.as_ref()),
            Instant::now()
        ));
    }

    #[tokio::test]
    async fn finished_event_is_emitted_only_after_storage_finalization() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = Arc::new(
            ChatStore::open(directory.path().join("chats").join("chats.db")).expect("open store"),
        );
        let conversation = store
            .create_conversation(None)
            .expect("create conversation");
        let message_id = store
            .begin_assistant_message(&conversation.id)
            .expect("begin assistant");
        let event_store = Arc::clone(&store);
        let events = Arc::new(ChatEventSink::new(move |event| {
            if matches!(event, ChatEvent::Finished { .. }) {
                let conversation = event_store
                    .get_conversation(&conversation.id)
                    .expect("read finalized conversation");
                assert_eq!(
                    conversation.messages.last().unwrap().status,
                    MessageStatus::Complete
                );
            }
        }));

        finalize_assistant_result(
            store,
            events,
            message_id,
            AssistantResult {
                status: MessageStatus::Complete,
                content: "saved".into(),
                prompt_tokens: None,
                completion_tokens: Some(1),
                gen_tok_s: None,
                finish_reason: Some("stop".into()),
                error: None,
            },
        )
        .await;
    }

    #[tokio::test]
    async fn failed_finalization_reports_storage_error_and_saves_recovery_text() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("chats").join("chats.db");
        let store = Arc::new(ChatStore::open(&path).expect("open store"));
        let conversation = store
            .create_conversation(None)
            .expect("create conversation");
        let message_id = store
            .begin_assistant_message(&conversation.id)
            .expect("begin assistant");
        rusqlite::Connection::open(path)
            .expect("open test connection")
            .execute_batch(
                "CREATE TRIGGER reject_complete BEFORE UPDATE ON messages
                 WHEN NEW.status = 'complete'
                 BEGIN SELECT RAISE(ABORT, 'finalization rejected'); END;",
            )
            .expect("create finalization failure trigger");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));

        finalize_assistant_result(
            Arc::clone(&store),
            events,
            message_id,
            AssistantResult {
                status: MessageStatus::Complete,
                content: "recoverable answer".into(),
                prompt_tokens: None,
                completion_tokens: Some(2),
                gen_tok_s: Some(4.0),
                finish_reason: Some("stop".into()),
                error: None,
            },
        )
        .await;

        assert!(matches!(
            recorded.lock().unwrap().as_slice(),
            [ChatEvent::Error { message, .. }] if message.contains("saved for recovery")
        ));
        let assistant = store
            .get_conversation(&conversation.id)
            .expect("get conversation")
            .messages
            .pop()
            .expect("assistant message");
        assert_eq!(assistant.status, MessageStatus::Streaming);
        assert_eq!(assistant.content, "recoverable answer");
    }

    #[test]
    fn terminal_event_reservation_blocks_stop_after_completion_claims_it() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let events = event_sink(Arc::clone(&recorded));
        assert!(events.claim_terminal());
        assert!(!events.claim_terminal());
        assert!(!events.emit(ChatEvent::Delta {
            text: "late".into()
        }));
        assert!(events.emit_claimed(ChatEvent::Finished {
            reason: "stop".into(),
        }));
        assert!(!events.emit_claimed(ChatEvent::Stopped));
        assert!(matches!(
            recorded.lock().unwrap().as_slice(),
            [ChatEvent::Finished { reason }] if reason == "stop"
        ));
    }

    #[tokio::test]
    async fn stop_does_not_override_a_completion_already_claimed_for_persistence() {
        let manager = ChatManager::new();
        let events = event_sink(Arc::new(Mutex::new(Vec::new())));
        manager
            .begin(
                "request".into(),
                task_abort_handle(),
                Arc::clone(&events),
                empty_pending(),
                no_cancel(),
            )
            .unwrap();

        assert!(events.claim_terminal());
        assert!(manager.stop("request").unwrap().is_none());
        events.emit_claimed(ChatEvent::Finished {
            reason: "stop".into(),
        });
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
            None,
            Instant::now()
        ));
        assert!(!process_frame(
            aangan_chat::SseFrame::Data(r#"{"choices":[{"delta":{"content":"lo world"}}]}"#.into()),
            &mut progress,
            &events,
            None,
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

    #[test]
    fn tokenize_response_accepts_array_or_count() {
        assert_eq!(
            parse_tokenize_count(&json!({ "tokens": [1, 2, 3] })),
            Some(3)
        );
        assert_eq!(parse_tokenize_count(&json!({ "tokens": 17 })), Some(17));
        assert_eq!(
            parse_tokenize_count(&json!({ "token_count": 23 })),
            Some(23)
        );
        assert_eq!(parse_tokenize_count(&json!({ "tokens": "unknown" })), None);
    }
}
