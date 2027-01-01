use fs4::FileExt;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const SCHEMA_VERSION: i64 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MessageStatus {
    Streaming,
    Complete,
    Stopped,
    Error,
    Interrupted,
}

impl MessageStatus {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Streaming => "streaming",
            Self::Complete => "complete",
            Self::Stopped => "stopped",
            Self::Error => "error",
            Self::Interrupted => "interrupted",
        }
    }

    fn from_str(value: &str) -> Result<Self, String> {
        match value {
            "streaming" => Ok(Self::Streaming),
            "complete" => Ok(Self::Complete),
            "stopped" => Ok(Self::Stopped),
            "error" => Ok(Self::Error),
            "interrupted" => Ok(Self::Interrupted),
            _ => Err(format!("unknown chat message status: {value}")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StoredMessage {
    pub id: i64,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub status: MessageStatus,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub gen_tok_s: Option<f64>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub model_id: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub model_id: Option<String>,
    pub system_prompt: String,
    pub params_json: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub messages: Vec<StoredMessage>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatStats {
    pub conversation_count: u64,
    pub file_size_bytes: u64,
}

#[derive(Serialize)]
struct ChatExport<'a> {
    schema_version: u32,
    conversation: &'a Conversation,
}

pub struct ChatStore {
    connection: Mutex<Connection>,
    path: PathBuf,
    _process_lock: File,
}

impl ChatStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)
                .map_err(|error| format!("could not create chat storage folder: {error}"))?;
        }
        let process_lock_path = suffix_path(path, ".lock");
        let process_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&process_lock_path)
            .map_err(|error| format!("could not open chat storage lock: {error}"))?;
        match FileExt::try_lock(&process_lock) {
            Ok(()) => {}
            Err(fs4::TryLockError::WouldBlock) => {
                return Err("chat storage is already open in another Aangan instance".into());
            }
            Err(fs4::TryLockError::Error(error)) => {
                return Err(format!("could not lock chat storage: {error}"));
            }
        }
        Self::open_locked(path, process_lock)
    }

    pub fn reset(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)
                .map_err(|error| format!("could not create chat storage folder: {error}"))?;
        }
        let process_lock_path = suffix_path(path, ".lock");
        let process_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&process_lock_path)
            .map_err(|error| format!("could not open chat storage lock: {error}"))?;
        match FileExt::try_lock(&process_lock) {
            Ok(()) => {}
            Err(fs4::TryLockError::WouldBlock) => {
                return Err("chat storage is already open in another Aangan instance".into());
            }
            Err(fs4::TryLockError::Error(error)) => {
                return Err(format!("could not lock chat storage: {error}"));
            }
        }
        for suffix in ["", "-wal", "-shm"] {
            let file = if suffix.is_empty() {
                path.to_path_buf()
            } else {
                suffix_path(path, suffix)
            };
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!("could not reset chat storage: {error}"));
                }
            }
        }
        Self::open_locked(path, process_lock)
    }

    fn open_locked(path: &Path, process_lock: File) -> Result<Self, String> {
        let mut connection = Connection::open(path)
            .map_err(|error| format!("could not open chat database: {error}"))?;
        connection
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))
            .map_err(|error| format!("could not enable chat database WAL mode: {error}"))?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")
            .map_err(|error| format!("could not configure chat database: {error}"))?;
        migrate(&mut connection)?;

        let store = Self {
            connection: Mutex::new(connection),
            path: path.to_path_buf(),
            _process_lock: process_lock,
        };
        store.mark_interrupted_on_startup()?;
        Ok(store)
    }

    pub fn create_conversation(
        &self,
        model_id: Option<&str>,
    ) -> Result<ConversationSummary, String> {
        let connection = self.lock()?;
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_unix_seconds()?;
        connection
            .execute(
                "INSERT INTO conversations (id, title, model_id, created_at, updated_at)
                 VALUES (?1, 'New chat', ?2, ?3, ?3)",
                rusqlite::params![id, model_id, now],
            )
            .map_err(database_error)?;
        Ok(ConversationSummary {
            id,
            title: "New chat".into(),
            model_id: model_id.map(str::to_owned),
            updated_at: now,
        })
    }

    pub fn list_conversations(&self) -> Result<Vec<ConversationSummary>, String> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT id, title, model_id, updated_at
                 FROM conversations ORDER BY updated_at DESC, id DESC",
            )
            .map_err(database_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok(ConversationSummary {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    model_id: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            })
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        Ok(rows)
    }

    pub fn get_conversation(&self, id: &str) -> Result<Conversation, String> {
        let connection = self.lock()?;
        let conversation = connection
            .query_row(
                "SELECT id, title, model_id, system_prompt, params_json, created_at, updated_at
                 FROM conversations WHERE id = ?1",
                [id],
                |row| {
                    Ok(Conversation {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        model_id: row.get(2)?,
                        system_prompt: row.get(3)?,
                        params_json: row.get(4)?,
                        created_at: row.get(5)?,
                        updated_at: row.get(6)?,
                        messages: Vec::new(),
                    })
                },
            )
            .optional()
            .map_err(database_error)?
            .ok_or_else(|| "conversation not found".to_string())?;
        let mut conversation = conversation;
        let mut statement = connection
            .prepare(
                "SELECT id, conversation_id, role, content, status, prompt_tokens,
                        completion_tokens, gen_tok_s, created_at
                 FROM messages WHERE conversation_id = ?1 ORDER BY id",
            )
            .map_err(database_error)?;
        conversation.messages = statement
            .query_map([id], |row| {
                let status: String = row.get(4)?;
                Ok(StoredMessage {
                    id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    role: row.get(2)?,
                    content: row.get(3)?,
                    status: MessageStatus::from_str(&status).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            status.len(),
                            rusqlite::types::Type::Text,
                            Box::new(std::io::Error::other(error)),
                        )
                    })?,
                    prompt_tokens: row.get(5)?,
                    completion_tokens: row.get(6)?,
                    gen_tok_s: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        Ok(conversation)
    }

    pub fn rename(&self, id: &str, title: &str) -> Result<(), String> {
        self.update_conversation(id, "title", title)
    }

    pub fn set_system_prompt(&self, id: &str, prompt: &str) -> Result<(), String> {
        self.update_conversation(id, "system_prompt", prompt)
    }

    pub fn set_params(&self, id: &str, params: &Value) -> Result<(), String> {
        let encoded = serde_json::to_string(params)
            .map_err(|error| format!("could not encode chat parameters: {error}"))?;
        self.update_conversation(id, "params_json", &encoded)
    }

    fn update_conversation(&self, id: &str, column: &str, value: &str) -> Result<(), String> {
        let query = match column {
            "title" => "UPDATE conversations SET title = ?2, updated_at = ?3 WHERE id = ?1",
            "system_prompt" => {
                "UPDATE conversations SET system_prompt = ?2, updated_at = ?3 WHERE id = ?1"
            }
            "params_json" => {
                "UPDATE conversations SET params_json = ?2, updated_at = ?3 WHERE id = ?1"
            }
            _ => return Err("unsupported conversation field".into()),
        };
        let connection = self.lock()?;
        let changed = connection
            .execute(query, rusqlite::params![id, value, now_unix_seconds()?])
            .map_err(database_error)?;
        require_updated(changed)
    }

    pub fn delete_conversation(&self, id: &str) -> Result<(), String> {
        self.lock()?
            .execute("DELETE FROM conversations WHERE id = ?1", [id])
            .map_err(database_error)?;
        Ok(())
    }

    pub fn delete_all(&self) -> Result<(), String> {
        let connection = self.lock()?;
        connection
            .execute("DELETE FROM conversations", [])
            .map_err(database_error)?;
        connection
            .execute_batch(
                "PRAGMA wal_checkpoint(TRUNCATE); VACUUM; PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .map_err(database_error)
    }

    pub fn append_user_message(&self, id: &str, content: &str) -> Result<i64, String> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let user_count = transaction
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND role = 'user'",
                [id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(database_error)?;
        let now = now_unix_seconds()?;
        if user_count == 0 {
            transaction
                .execute(
                    "UPDATE conversations SET title = ?2, updated_at = ?3 WHERE id = ?1",
                    rusqlite::params![id, title_from_message(content), now],
                )
                .map_err(database_error)?;
        } else {
            transaction
                .execute(
                    "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
                    rusqlite::params![id, now],
                )
                .map_err(database_error)?;
        }
        transaction
            .execute(
                "INSERT INTO messages (conversation_id, role, content, status, created_at)
                 VALUES (?1, 'user', ?2, 'complete', ?3)",
                rusqlite::params![id, content, now],
            )
            .map_err(database_error)?;
        let id = transaction.last_insert_rowid();
        transaction.commit().map_err(database_error)?;
        Ok(id)
    }

    pub fn begin_assistant_message(&self, id: &str) -> Result<i64, String> {
        let connection = self.lock()?;
        let now = now_unix_seconds()?;
        connection
            .execute(
                "INSERT INTO messages (conversation_id, role, content, status, created_at)
                 VALUES (?1, 'assistant', '', 'streaming', ?2)",
                rusqlite::params![id, now],
            )
            .map_err(database_error)?;
        Ok(connection.last_insert_rowid())
    }

    pub fn begin_exchange(
        &self,
        conversation_id: Option<&str>,
        model_id: Option<&str>,
        system_prompt: Option<&str>,
        params: &Value,
        user_content: &str,
    ) -> Result<(String, i64), String> {
        let encoded_params = serde_json::to_string(params)
            .map_err(|error| format!("could not encode chat parameters: {error}"))?;
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let now = now_unix_seconds()?;
        let id = match conversation_id {
            Some(id) => {
                let changed = transaction
                    .execute(
                        "UPDATE conversations
                         SET model_id = COALESCE(?2, model_id),
                             system_prompt = COALESCE(?3, system_prompt),
                             params_json = ?4, updated_at = ?5
                         WHERE id = ?1",
                        rusqlite::params![id, model_id, system_prompt, encoded_params, now],
                    )
                    .map_err(database_error)?;
                if changed == 0 {
                    return Err("conversation not found".into());
                }
                id.to_owned()
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                transaction
                    .execute(
                        "INSERT INTO conversations
                         (id, title, model_id, system_prompt, params_json, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                        rusqlite::params![
                            id,
                            title_from_message(user_content),
                            model_id,
                            system_prompt.unwrap_or_default(),
                            encoded_params,
                            now
                        ],
                    )
                    .map_err(database_error)?;
                id
            }
        };

        let user_count = transaction
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND role = 'user'",
                [&id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(database_error)?;
        if user_count == 0 {
            transaction
                .execute(
                    "UPDATE conversations SET title = ?2 WHERE id = ?1",
                    rusqlite::params![id, title_from_message(user_content)],
                )
                .map_err(database_error)?;
        }
        transaction
            .execute(
                "INSERT INTO messages (conversation_id, role, content, status, created_at)
                 VALUES (?1, 'user', ?2, 'complete', ?3)",
                rusqlite::params![id, user_content, now],
            )
            .map_err(database_error)?;
        transaction
            .execute(
                "INSERT INTO messages (conversation_id, role, content, status, created_at)
                 VALUES (?1, 'assistant', '', 'streaming', ?2)",
                rusqlite::params![id, now],
            )
            .map_err(database_error)?;
        let message_id = transaction.last_insert_rowid();
        transaction.commit().map_err(database_error)?;
        Ok((id, message_id))
    }

    pub fn retry_exchange(
        &self,
        conversation_id: &str,
        user_message_id: i64,
        model_id: Option<&str>,
        system_prompt: Option<&str>,
        params: &Value,
        user_content: &str,
    ) -> Result<(String, i64), String> {
        let encoded_params = serde_json::to_string(params)
            .map_err(|error| format!("could not encode chat parameters: {error}"))?;
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let stored_content = transaction
            .query_row(
                "SELECT content FROM messages
                 WHERE id = ?1 AND conversation_id = ?2 AND role = 'user'",
                rusqlite::params![user_message_id, conversation_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(database_error)?
            .ok_or_else(|| "retry target message was not found".to_string())?;
        if stored_content != user_content {
            return Err("retry content does not match the stored user message".into());
        }
        let now = now_unix_seconds()?;
        let changed = transaction
            .execute(
                "UPDATE conversations
                 SET model_id = COALESCE(?2, model_id),
                     system_prompt = COALESCE(?3, system_prompt),
                     params_json = ?4, updated_at = ?5
                 WHERE id = ?1",
                rusqlite::params![
                    conversation_id,
                    model_id,
                    system_prompt,
                    encoded_params,
                    now
                ],
            )
            .map_err(database_error)?;
        if changed == 0 {
            return Err("conversation not found".into());
        }
        transaction
            .execute(
                "DELETE FROM messages WHERE conversation_id = ?1 AND id > ?2",
                rusqlite::params![conversation_id, user_message_id],
            )
            .map_err(database_error)?;
        transaction
            .execute(
                "INSERT INTO messages (conversation_id, role, content, status, created_at)
                 VALUES (?1, 'assistant', '', 'streaming', ?2)",
                rusqlite::params![conversation_id, now],
            )
            .map_err(database_error)?;
        let assistant_id = transaction.last_insert_rowid();
        transaction.commit().map_err(database_error)?;
        Ok((conversation_id.to_owned(), assistant_id))
    }

    pub fn flush_assistant_partial(&self, message_id: i64, content: &str) -> Result<(), String> {
        let connection = self.lock()?;
        let changed = connection
            .execute(
                "UPDATE messages SET content = ?2
                 WHERE id = ?1 AND role = 'assistant' AND status = 'streaming'",
                rusqlite::params![message_id, content],
            )
            .map_err(database_error)?;
        require_updated(changed)
    }

    pub fn finalize_assistant_message(
        &self,
        message_id: i64,
        status: MessageStatus,
        content: &str,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        gen_tok_s: Option<f64>,
    ) -> Result<(), String> {
        if matches!(
            status,
            MessageStatus::Streaming | MessageStatus::Interrupted
        ) {
            return Err("assistant messages must be finalized with a terminal status".into());
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let changed = transaction
            .execute(
                "UPDATE messages SET content = ?2, status = ?3, prompt_tokens = ?4,
                     completion_tokens = ?5, gen_tok_s = ?6
                 WHERE id = ?1 AND role = 'assistant' AND status = 'streaming'",
                rusqlite::params![
                    message_id,
                    content,
                    status.as_str(),
                    prompt_tokens,
                    completion_tokens,
                    gen_tok_s
                ],
            )
            .map_err(database_error)?;
        require_updated(changed)?;
        transaction
            .execute(
                "UPDATE conversations SET updated_at = ?2
                 WHERE id = (SELECT conversation_id FROM messages WHERE id = ?1)",
                rusqlite::params![message_id, now_unix_seconds()?],
            )
            .map_err(database_error)?;
        transaction.commit().map_err(database_error)
    }

    pub fn mark_interrupted_on_startup(&self) -> Result<usize, String> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction().map_err(database_error)?;
        let mut statement = transaction
            .prepare("SELECT DISTINCT conversation_id FROM messages WHERE status = 'streaming'")
            .map_err(database_error)?;
        let conversation_ids = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        drop(statement);
        let now = now_unix_seconds()?;
        let changed = transaction
            .execute(
                "UPDATE messages SET status = 'interrupted'
                 WHERE status = 'streaming'",
                [],
            )
            .map_err(database_error)?;
        for id in conversation_ids {
            transaction
                .execute(
                    "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
                    rusqlite::params![id, now],
                )
                .map_err(database_error)?;
        }
        transaction.commit().map_err(database_error)?;
        Ok(changed)
    }

    pub fn stats(&self) -> Result<ChatStats, String> {
        let connection = self.lock()?;
        let conversation_count = connection
            .query_row("SELECT COUNT(*) FROM conversations", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(database_error)?
            .try_into()
            .map_err(|_| "chat conversation count is out of range".to_string())?;
        let file_size_bytes =
            file_size(&self.path)?.saturating_add(file_size(&suffix_path(&self.path, "-wal"))?);
        Ok(ChatStats {
            conversation_count,
            file_size_bytes,
        })
    }

    pub fn export_markdown(&self, id: &str) -> Result<String, String> {
        let conversation = self.get_conversation(id)?;
        let mut output = format!(
            "# {}\n\nModel: {}\nDate: {}\n\nSystem prompt:\n{}\n",
            conversation.title,
            conversation.model_id.as_deref().unwrap_or("Not specified"),
            format_unix_date(conversation.created_at),
            conversation.system_prompt
        );
        for message in &conversation.messages {
            output.push_str(&format!(
                "\n## {}\n\n{}\n",
                if message.role == "user" {
                    "User"
                } else {
                    "Assistant"
                },
                message.content
            ));
        }
        Ok(output)
    }

    pub fn export_json(&self, id: &str) -> Result<String, String> {
        let conversation = self.get_conversation(id)?;
        serde_json::to_string_pretty(&ChatExport {
            schema_version: 1,
            conversation: &conversation,
        })
        .map_err(|error| format!("could not encode chat export: {error}"))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.connection
            .lock()
            .map_err(|_| "chat database is unavailable".to_string())
    }
}

fn migrate(connection: &mut Connection) -> Result<(), String> {
    let version = connection
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map_err(database_error)?;
    if version > SCHEMA_VERSION {
        return Err(format!(
            "chat database schema version {version} is newer than supported version {SCHEMA_VERSION}"
        ));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let transaction = connection.transaction().map_err(database_error)?;
    transaction
        .execute_batch(
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                model_id TEXT,
                system_prompt TEXT NOT NULL DEFAULT '',
                params_json TEXT NOT NULL DEFAULT '{}',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
                role TEXT NOT NULL CHECK (role IN ('user','assistant')),
                content TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('streaming','complete','stopped','error','interrupted')),
                prompt_tokens INTEGER,
                completion_tokens INTEGER,
                gen_tok_s REAL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX idx_messages_conv ON messages(conversation_id, id);
            CREATE INDEX idx_conv_updated ON conversations(updated_at DESC);
            PRAGMA user_version=1;",
        )
        .map_err(database_error)?;
    transaction.commit().map_err(database_error)
}

fn title_from_message(content: &str) -> String {
    content
        .trim()
        .chars()
        .take(48)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn now_unix_seconds() -> Result<i64, String> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock is before the Unix epoch: {error}"))?
        .as_secs();
    i64::try_from(seconds).map_err(|_| "system clock is out of range".into())
}

fn format_unix_date(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let shifted_days = days + 719_468;
    let era = shifted_days.div_euclid(146_097);
    let day_of_era = shifted_days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}")
}

fn file_size(path: &Path) -> Result<u64, String> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(metadata.len()),
        Ok(_) => Err(format!(
            "chat storage path is not a file: {}",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(format!("could not inspect chat storage: {error}")),
    }
}

fn suffix_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    PathBuf::from(value)
}

fn require_updated(changed: usize) -> Result<(), String> {
    if changed == 0 {
        Err("conversation or streaming assistant message not found".into())
    } else {
        Ok(())
    }
}

fn database_error(error: rusqlite::Error) -> String {
    format!("chat database operation failed: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ChatStore) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("chats").join("chats.db");
        let store = ChatStore::open(path).expect("open chat store");
        (directory, store)
    }

    #[test]
    fn fresh_migration_and_reopen_are_idempotent() {
        let (directory, store) = store();
        let created = store
            .create_conversation(Some("model-a"))
            .expect("create conversation");
        let connection = store.lock().expect("lock database");
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .expect("schema version"),
            SCHEMA_VERSION
        );
        assert_eq!(
            connection
                .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .expect("foreign keys"),
            1
        );
        assert_eq!(
            connection
                .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                .expect("busy timeout"),
            5_000
        );
        assert_eq!(
            connection
                .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
                .expect("journal mode"),
            "wal"
        );
        drop(connection);
        drop(store);

        let reopened =
            ChatStore::open(directory.path().join("chats").join("chats.db")).expect("reopen");
        let conversation = reopened
            .get_conversation(&created.id)
            .expect("read existing conversation");
        assert_eq!(conversation.model_id.as_deref(), Some("model-a"));
        assert_eq!(conversation.title, "New chat");
    }

    #[test]
    fn another_process_cannot_recover_a_live_store() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("chats").join("chats.db");
        let first = ChatStore::open(&path).expect("open first store");
        assert!(ChatStore::open(&path).is_err());
        drop(first);
        assert!(ChatStore::open(&path).is_ok());
    }

    #[test]
    fn deleting_a_conversation_cascades_to_messages() {
        let (_directory, store) = store();
        let conversation = store.create_conversation(None).expect("create");
        store
            .append_user_message(&conversation.id, "hello")
            .expect("append message");
        store
            .delete_conversation(&conversation.id)
            .expect("delete conversation");
        assert_eq!(store.list_conversations().expect("list").len(), 0);
        assert_eq!(
            store
                .lock()
                .expect("lock database")
                .query_row("SELECT COUNT(*) FROM messages", [], |row| row
                    .get::<_, i64>(0))
                .expect("message count"),
            0
        );
        assert!(store.get_conversation(&conversation.id).is_err());
    }

    #[test]
    fn delete_all_clears_conversations_and_messages() {
        let (_directory, store) = store();
        let conversation = store.create_conversation(None).expect("create");
        store
            .append_user_message(&conversation.id, "hello")
            .expect("append message");
        let size_before = store.stats().expect("stats before delete").file_size_bytes;
        store.delete_all().expect("delete all");
        assert!(store.list_conversations().expect("list").is_empty());
        let stats = store.stats().expect("stats after delete");
        assert_eq!(stats.conversation_count, 0);
        assert!(stats.file_size_bytes < size_before);
    }

    #[test]
    fn startup_marks_only_streaming_messages_interrupted() {
        let (directory, store) = store();
        let (conversation_id, assistant_id) = store
            .begin_exchange(None, None, None, &Value::Null, "hello")
            .expect("begin exchange");
        store
            .finalize_assistant_message(
                assistant_id,
                MessageStatus::Complete,
                "done",
                None,
                None,
                None,
            )
            .expect("finalize");
        let (_, streaming_id) = store
            .begin_exchange(Some(&conversation_id), None, None, &Value::Null, "again")
            .expect("second exchange");
        drop(store);

        let reopened =
            ChatStore::open(directory.path().join("chats").join("chats.db")).expect("reopen");
        let messages = reopened
            .get_conversation(&conversation_id)
            .expect("conversation")
            .messages;
        assert_eq!(
            messages
                .iter()
                .find(|message| message.id == assistant_id)
                .unwrap()
                .status,
            MessageStatus::Complete
        );
        assert_eq!(
            messages
                .iter()
                .find(|message| message.id == streaming_id)
                .unwrap()
                .status,
            MessageStatus::Interrupted
        );
    }

    #[test]
    fn startup_updates_only_conversations_interrupted_in_that_recovery() {
        let (_directory, store) = store();
        let old = store.create_conversation(None).expect("old conversation");
        let streaming = store
            .create_conversation(None)
            .expect("streaming conversation");
        let recent = store
            .create_conversation(None)
            .expect("recent conversation");
        let (_, assistant_id) = store
            .begin_exchange(Some(&streaming.id), None, None, &Value::Null, "pending")
            .expect("begin streaming exchange");
        let connection = store.lock().expect("lock database");
        connection
            .execute(
                "UPDATE conversations SET updated_at = CASE id
                    WHEN ?1 THEN 100 WHEN ?2 THEN 150 WHEN ?3 THEN 200 END",
                rusqlite::params![old.id, streaming.id, recent.id],
            )
            .expect("set deterministic timestamps");
        connection
            .execute(
                "UPDATE messages SET status = 'interrupted'
                 WHERE conversation_id = ?1",
                [&old.id],
            )
            .expect("make old interrupted message");
        drop(connection);

        assert_eq!(store.mark_interrupted_on_startup().expect("recover"), 1);
        let updated_streaming = store
            .get_conversation(&streaming.id)
            .expect("streaming conversation")
            .updated_at;
        assert!(updated_streaming > 150);
        assert_eq!(
            store
                .get_conversation(&old.id)
                .expect("old conversation")
                .updated_at,
            100
        );
        assert_eq!(
            store
                .get_conversation(&recent.id)
                .expect("recent conversation")
                .updated_at,
            200
        );

        store
            .mark_interrupted_on_startup()
            .expect("repeat recovery");
        assert_eq!(
            store
                .get_conversation(&old.id)
                .expect("old conversation")
                .updated_at,
            100
        );
        assert_eq!(
            store
                .get_conversation(&streaming.id)
                .expect("streaming conversation")
                .updated_at,
            updated_streaming
        );
        assert_eq!(
            store
                .get_conversation(&streaming.id)
                .expect("streaming conversation")
                .messages
                .iter()
                .find(|message| message.id == assistant_id)
                .expect("recovered assistant")
                .status,
            MessageStatus::Interrupted
        );
    }

    #[test]
    fn partial_assistant_text_can_be_finalized_as_stopped() {
        let (_directory, store) = store();
        let (conversation_id, assistant_id) = store
            .begin_exchange(None, None, None, &Value::Null, "hello")
            .expect("begin exchange");
        store
            .flush_assistant_partial(assistant_id, "partial")
            .expect("flush partial");
        store
            .finalize_assistant_message(
                assistant_id,
                MessageStatus::Stopped,
                "partial response",
                Some(4),
                Some(2),
                Some(10.0),
            )
            .expect("finalize stopped response");
        let message = store
            .get_conversation(&conversation_id)
            .expect("conversation")
            .messages
            .pop()
            .expect("assistant message");
        assert_eq!(message.status, MessageStatus::Stopped);
        assert_eq!(message.content, "partial response");
        assert_eq!(message.prompt_tokens, Some(4));
    }

    #[test]
    fn retry_replaces_the_target_exchange_and_truncates_later_turns() {
        let (_directory, store) = store();
        let (conversation_id, first_assistant_id) = store
            .begin_exchange(None, None, None, &Value::Null, "first question")
            .expect("first exchange");
        store
            .finalize_assistant_message(
                first_assistant_id,
                MessageStatus::Stopped,
                "partial first reply",
                None,
                None,
                None,
            )
            .expect("stop first reply");
        let (_, second_assistant_id) = store
            .begin_exchange(
                Some(&conversation_id),
                None,
                None,
                &Value::Null,
                "second question",
            )
            .expect("second exchange");
        store
            .finalize_assistant_message(
                second_assistant_id,
                MessageStatus::Complete,
                "second reply",
                None,
                None,
                None,
            )
            .expect("complete second reply");
        let first_user_id = store
            .get_conversation(&conversation_id)
            .expect("get conversation")
            .messages[0]
            .id;

        let (retried_conversation_id, retried_assistant_id) = store
            .retry_exchange(
                &conversation_id,
                first_user_id,
                None,
                None,
                &Value::Null,
                "first question",
            )
            .expect("retry first exchange");

        let messages = store
            .get_conversation(&retried_conversation_id)
            .expect("get retried conversation")
            .messages;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].id, first_user_id);
        assert_eq!(messages[0].content, "first question");
        assert_eq!(messages[1].id, retried_assistant_id);
        assert_eq!(messages[1].status, MessageStatus::Streaming);
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.role == "user")
                .count(),
            1
        );
    }

    #[test]
    fn failed_retries_preserve_messages_and_conversation_settings() {
        let (_directory, store) = store();
        let params = serde_json::json!({ "temperature": 0.3, "max_tokens": 96 });
        let (conversation_id, first_assistant_id) = store
            .begin_exchange(
                None,
                Some("model-a"),
                Some("stored prompt"),
                &params,
                "first question",
            )
            .expect("first exchange");
        store
            .finalize_assistant_message(
                first_assistant_id,
                MessageStatus::Stopped,
                "partial first reply",
                None,
                None,
                None,
            )
            .expect("stop first reply");
        let (_, second_assistant_id) = store
            .begin_exchange(
                Some(&conversation_id),
                None,
                None,
                &params,
                "second question",
            )
            .expect("second exchange");
        store
            .finalize_assistant_message(
                second_assistant_id,
                MessageStatus::Complete,
                "second reply",
                None,
                None,
                None,
            )
            .expect("complete second reply");
        store
            .set_system_prompt(&conversation_id, "saved prompt")
            .expect("set prompt");
        store
            .set_params(&conversation_id, &params)
            .expect("set params");
        let original = store
            .get_conversation(&conversation_id)
            .expect("snapshot conversation");
        let first_user_id = original.messages[0].id;

        assert!(store
            .retry_exchange(
                &conversation_id,
                i64::MAX,
                Some("model-b"),
                Some("changed prompt"),
                &serde_json::json!({ "temperature": 1.0 }),
                "first question",
            )
            .is_err());
        assert_eq!(
            store
                .get_conversation(&conversation_id)
                .expect("conversation after rejected target"),
            original
        );

        store
            .lock()
            .expect("lock")
            .execute_batch(
                "CREATE TRIGGER reject_retry_assistant BEFORE INSERT ON messages
                 WHEN NEW.role = 'assistant' AND NEW.status = 'streaming'
                 BEGIN SELECT RAISE(ABORT, 'retry insert rejected'); END;",
            )
            .expect("create failure trigger");
        assert!(store
            .retry_exchange(
                &conversation_id,
                first_user_id,
                Some("model-b"),
                Some("changed prompt"),
                &serde_json::json!({ "temperature": 1.0 }),
                "first question",
            )
            .is_err());
        assert_eq!(
            store
                .get_conversation(&conversation_id)
                .expect("conversation after rollback"),
            original
        );
    }

    #[test]
    fn exchange_errors_leave_no_partial_rows_or_invalid_final_states() {
        let (_directory, store) = store();
        assert!(store
            .begin_exchange(Some("missing"), None, None, &Value::Null, "hello")
            .is_err());
        assert!(store.list_conversations().expect("list").is_empty());

        let connection = store.lock().expect("lock");
        connection
            .execute_batch(
                "CREATE TRIGGER reject_assistant BEFORE INSERT ON messages
                 WHEN NEW.role = 'assistant'
                 BEGIN SELECT RAISE(ABORT, 'assistant insert rejected'); END;",
            )
            .expect("create failure trigger");
        drop(connection);
        assert!(store
            .begin_exchange(None, None, None, &Value::Null, "rollback")
            .is_err());
        assert!(store
            .list_conversations()
            .expect("list after rollback")
            .is_empty());
        store
            .lock()
            .expect("lock")
            .execute_batch("DROP TRIGGER reject_assistant")
            .expect("remove failure trigger");

        let conversation = store
            .create_conversation(None)
            .expect("create conversation");
        let assistant_id = store
            .begin_assistant_message(&conversation.id)
            .expect("begin assistant");
        for invalid in [MessageStatus::Streaming, MessageStatus::Interrupted] {
            assert!(store
                .finalize_assistant_message(assistant_id, invalid, "bad", None, None, None)
                .is_err());
        }
        assert!(store
            .flush_assistant_partial(assistant_id, "still streaming")
            .is_ok());
        store
            .finalize_assistant_message(
                assistant_id,
                MessageStatus::Complete,
                "complete",
                None,
                None,
                None,
            )
            .expect("finalize");
        assert!(store
            .flush_assistant_partial(assistant_id, "too late")
            .is_err());
    }

    #[test]
    fn rename_and_params_are_persisted() {
        let (_directory, store) = store();
        let conversation = store
            .create_conversation(None)
            .expect("create conversation");
        store
            .rename(&conversation.id, "Renamed")
            .expect("rename conversation");
        store
            .set_params(
                &conversation.id,
                &serde_json::json!({
                    "temperature": 0.4,
                    "max_tokens": 128
                }),
            )
            .expect("set params");
        let persisted = store
            .get_conversation(&conversation.id)
            .expect("read conversation");
        assert_eq!(persisted.title, "Renamed");
        assert_eq!(
            serde_json::from_str::<Value>(&persisted.params_json).expect("decode params"),
            serde_json::json!({ "temperature": 0.4, "max_tokens": 128 })
        );
    }

    #[test]
    fn first_user_message_title_is_trimmed_without_splitting_multibyte_chars() {
        let (_directory, store) = store();
        let conversation = store.create_conversation(None).expect("create");
        let content = format!("  {}  ", "🙂".repeat(52));
        store
            .append_user_message(&conversation.id, &content)
            .expect("append");
        let title = store.get_conversation(&conversation.id).expect("get").title;
        assert_eq!(title.chars().count(), 48);
        assert_eq!(title, "🙂".repeat(48));
    }

    #[test]
    fn markdown_and_json_exports_match_the_expected_shape() {
        let (_directory, store) = store();
        let conversation = store.create_conversation(Some("model-a")).expect("create");
        store
            .set_system_prompt(&conversation.id, "Be concise.")
            .expect("set prompt");
        store
            .append_user_message(&conversation.id, "Hello")
            .expect("append user");
        let assistant_id = store
            .begin_assistant_message(&conversation.id)
            .expect("begin assistant");
        store
            .finalize_assistant_message(
                assistant_id,
                MessageStatus::Complete,
                "Hi there.",
                Some(4),
                Some(2),
                Some(12.5),
            )
            .expect("finalize assistant");
        store
            .lock()
            .expect("lock")
            .execute(
                "UPDATE conversations SET created_at = 0, updated_at = 0 WHERE id = ?1",
                [&conversation.id],
            )
            .expect("set fixture date");
        store
            .lock()
            .expect("lock")
            .execute(
                "UPDATE messages SET created_at = 0 WHERE conversation_id = ?1",
                [&conversation.id],
            )
            .expect("set message fixture dates");

        let markdown = store
            .export_markdown(&conversation.id)
            .expect("markdown export");
        assert_eq!(
            markdown,
            "# Hello\n\nModel: model-a\nDate: 1970-01-01\n\nSystem prompt:\nBe concise.\n\
             \n## User\n\nHello\n\n## Assistant\n\nHi there.\n"
        );

        let json = store.export_json(&conversation.id).expect("JSON export");
        let json_golden = format!(
            r#"{{
  "schema_version": 1,
  "conversation": {{
    "id": "{}",
    "title": "Hello",
    "model_id": "model-a",
    "system_prompt": "Be concise.",
    "params_json": "{{}}",
    "created_at": 0,
    "updated_at": 0,
    "messages": [
      {{
        "id": 1,
        "conversation_id": "{}",
        "role": "user",
        "content": "Hello",
        "status": "complete",
        "prompt_tokens": null,
        "completion_tokens": null,
        "gen_tok_s": null,
        "created_at": 0
      }},
      {{
        "id": 2,
        "conversation_id": "{}",
        "role": "assistant",
        "content": "Hi there.",
        "status": "complete",
        "prompt_tokens": 4,
        "completion_tokens": 2,
        "gen_tok_s": 12.5,
        "created_at": 0
      }}
    ]
  }}
}}"#,
            conversation.id, conversation.id, conversation.id
        );
        assert_eq!(json, json_golden);
    }
}
