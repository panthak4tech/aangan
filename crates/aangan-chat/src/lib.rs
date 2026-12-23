use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ChatErrorKind {
    ServerNotReady,
    ContextFull,
    ServerCrashed,
    Busy,
    BadResponse,
    Other,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ChatEvent {
    Started {
        request_id: String,
    },
    Delta {
        text: String,
    },
    Usage {
        prompt_tokens: u32,
        completion_tokens: u32,
    },
    Timings {
        prompt_tok_s: f64,
        gen_tok_s: f64,
    },
    Finished {
        reason: String,
    },
    Stopped,
    Error {
        kind: ChatErrorKind,
        message: String,
    },
}

pub fn build_request_body(request: &ChatRequest) -> Value {
    json!({
        "model": "local",
        "messages": request.messages,
        "stream": true,
        "temperature": request.temperature,
        "max_tokens": request.max_tokens,
        "stream_options": { "include_usage": true }
    })
}

pub fn classify_http_error(status: u16, body: &str) -> ChatErrorKind {
    let lower = body.to_lowercase();
    if status == 400
        && (lower.contains("context")
            || lower.contains("too many")
            || lower.contains("max_context"))
    {
        ChatErrorKind::ContextFull
    } else {
        ChatErrorKind::Other
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseFrame {
    Data(String),
    Done,
    Malformed(String),
}

#[derive(Default)]
pub struct SseParser {
    buffer: Vec<u8>,
}

impl SseParser {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();

        while let Some(boundary) = find_event_boundary(&self.buffer) {
            let event = self.buffer[..boundary].to_vec();
            let separator_len = if self.buffer.get(boundary..boundary + 2) == Some(b"\r\n") {
                2
            } else if self.buffer.get(boundary..boundary + 1) == Some(b"\n") {
                1
            } else {
                2
            };
            self.buffer.drain(..boundary + separator_len);
            if let Some(frame) = parse_event(&event) {
                frames.push(frame);
            }
        }
        frames
    }

    pub fn finish(&mut self) -> Vec<SseFrame> {
        if self.buffer.is_empty() {
            return Vec::new();
        }
        let event = std::mem::take(&mut self.buffer);
        parse_event(&event).into_iter().collect()
    }
}

fn find_event_boundary(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(2)
        .position(|window| window == b"\r\n")
        .or_else(|| buffer.iter().position(|byte| *byte == b'\n'))
}

fn parse_event(event: &[u8]) -> Option<SseFrame> {
    let text = String::from_utf8_lossy(event);
    let mut data_lines = Vec::new();

    for line in text.split(['\r', '\n']) {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(value) = line.strip_prefix("data:") {
            data_lines.push(value.strip_prefix(' ').unwrap_or(value));
        } else if let Some(value) = line.strip_prefix("data") {
            if value.is_empty() {
                data_lines.push("");
            }
        }
    }

    if data_lines.is_empty() {
        return None;
    }

    let data = data_lines.join("\n");
    if data.trim() == "[DONE]" {
        Some(SseFrame::Done)
    } else {
        match serde_json::from_str::<Value>(&data) {
            Ok(_) => Some(SseFrame::Data(data)),
            Err(error) => Some(SseFrame::Malformed(format!("Malformed SSE JSON: {error}"))),
        }
    }
}

pub fn parse_openai_chunk(data: &str) -> Result<Vec<ChatEvent>, ChatErrorKind> {
    let value: Value = serde_json::from_str(data).map_err(|_| ChatErrorKind::BadResponse)?;
    let mut events = Vec::new();

    if let Some(usage) = value.get("usage") {
        let prompt = usage
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let completion = usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        events.push(ChatEvent::Usage {
            prompt_tokens: prompt as u32,
            completion_tokens: completion as u32,
        });
    }

    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        if let Some(choice) = choices.first() {
            if let Some(content) = choice
                .get("delta")
                .and_then(|delta| delta.get("content"))
                .and_then(Value::as_str)
            {
                if !content.is_empty() {
                    events.push(ChatEvent::Delta {
                        text: content.to_string(),
                    });
                }
            }
            if let Some(reason) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.is_empty())
            {
                events.push(ChatEvent::Finished {
                    reason: reason.to_string(),
                });
            }
        }
    }

    if let Some(timings) = value.get("timings") {
        let prompt_tok_s = timing_rate(timings, "prompt_n", "prompt_ms");
        let gen_tok_s = timing_rate(timings, "predicted_n", "predicted_ms");
        if prompt_tok_s >= 0.0 && gen_tok_s >= 0.0 {
            events.push(ChatEvent::Timings {
                prompt_tok_s,
                gen_tok_s,
            });
        }
    }

    Ok(events)
}

fn timing_rate(timings: &Value, count_key: &str, ms_key: &str) -> f64 {
    let count = timings
        .get(count_key)
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let ms = timings.get(ms_key).and_then(Value::as_f64).unwrap_or(0.0);
    if ms > 0.0 {
        count * 1000.0 / ms
    } else {
        -1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_context_full_http_errors() {
        assert_eq!(
            classify_http_error(400, "context size exceeds model capacity"),
            ChatErrorKind::ContextFull
        );
        assert_eq!(
            classify_http_error(400, "bad request"),
            ChatErrorKind::Other
        );
    }

    #[test]
    fn serializes_chat_events_with_a_type_and_error_kind() {
        let value = serde_json::to_value(ChatEvent::Error {
            kind: ChatErrorKind::ContextFull,
            message: "Context limit reached.".into(),
        })
        .unwrap();
        assert_eq!(value["type"], "error");
        assert_eq!(value["kind"], "contextFull");
        assert_eq!(value["message"], "Context limit reached.");
    }

    #[test]
    fn builds_request_body() {
        let body = build_request_body(&ChatRequest {
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: "Hello".into(),
            }],
            temperature: Some(0.7),
            max_tokens: Some(128),
        });
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["messages"][0]["content"], "Hello");
    }

    #[test]
    fn parser_handles_split_comment_done_and_usage() {
        let mut parser = SseParser::default();
        assert!(parser.push(b": keepalive\r\n\r\ndata: {").is_empty());
        let frames = parser.push(
            b"\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4}}\r\n\r\n",
        );
        assert_eq!(frames.len(), 1);
        assert!(matches!(&frames[0], SseFrame::Data(_)));

        let frames = parser.push(b"data: [DONE]\n\n");
        assert_eq!(frames, vec![SseFrame::Done]);
    }

    #[test]
    fn parser_handles_multiple_events_and_malformed_json() {
        let mut parser = SseParser::default();
        let frames = parser.push(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\n\n\
              data: {\"choices\":[{\"delta\":{\"content\":\"B\"}}]}\n\n\
              data: not-json\n\n",
        );
        assert_eq!(frames.len(), 3);
        assert!(matches!(frames[0], SseFrame::Data(_)));
        assert!(matches!(frames[1], SseFrame::Data(_)));
        assert!(matches!(frames[2], SseFrame::Malformed(_)));
    }

    #[test]
    fn parses_usage_delta_finish_and_timings() {
        let events = parse_openai_chunk(
            r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2},"timings":{"prompt_n":10,"prompt_ms":100,"predicted_n":2,"predicted_ms":100}}"#,
        ).unwrap();
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::Delta { text } if text == "Hi")));
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::Usage { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::Finished { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::Timings { .. })));
    }
}
