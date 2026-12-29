use serde::Deserialize;
use serde_json::{Value, json};

use crate::domain::{
    CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, StopReason, StreamPhase,
    StreamTransitionError, Usage,
};
use crate::protocol::ProtocolError;
use crate::protocol::sse::{SseEncoder, format_sse_data, format_sse_done};

const DEFAULT_MODEL: &str = "subrun-default";

#[derive(Debug, Deserialize)]
struct RawOpenAiRequest {
    model: Option<String>,
    messages: Vec<RawOpenAiMessage>,
    #[serde(default)]
    stream: bool,
    max_tokens: Option<u32>,
    max_completion_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawOpenAiMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

/// Parses an OpenAI `/v1/chat/completions` JSON body into a [`CanonicalRequest`].
pub fn parse_chat_completion_request(body: &[u8]) -> Result<CanonicalRequest, ProtocolError> {
    let raw: RawOpenAiRequest = serde_json::from_slice(body)?;
    if raw.messages.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "messages array must not be empty".to_owned(),
        ));
    }

    let mut system_parts = Vec::new();
    let mut messages = Vec::new();

    for msg in raw.messages {
        let text = extract_openai_content(&msg.content)?;
        match msg.role.as_str() {
            "system" | "developer" => {
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            "user" => messages.push(CanonicalMessage {
                role: CanonicalRole::User,
                content: text,
            }),
            "assistant" => messages.push(CanonicalMessage {
                role: CanonicalRole::Assistant,
                content: text,
            }),
            "tool" => messages.push(CanonicalMessage {
                role: CanonicalRole::Tool,
                content: text,
            }),
            other => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported OpenAI message role: {other}"
                )));
            }
        }
    }

    let system = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };

    let model = raw
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned());

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        stream: raw.stream,
        max_tokens: raw.max_tokens.or(raw.max_completion_tokens),
    })
}

fn extract_openai_content(content: &Value) -> Result<String, ProtocolError> {
    match content {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        Value::Array(parts) => {
            let mut texts = Vec::new();
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = part.get("text").and_then(Value::as_str)
                {
                    texts.push(text);
                }
            }
            Ok(texts.join("\n"))
        }
        other => Err(ProtocolError::InvalidRequest(format!(
            "unsupported OpenAI message content type: {other}"
        ))),
    }
}

pub const fn stop_reason_str(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn | StopReason::StopSequence => "stop",
        StopReason::MaxTokens => "length",
        StopReason::ToolUse => "tool_calls",
    }
}

/// Encodes a complete non-streaming OpenAI chat completion response.
pub fn encode_non_streaming_response(
    id: &str,
    model: &str,
    created: u64,
    text: String,
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": text,
            },
            "finish_reason": stop_reason_str(stop_reason),
        }],
        "usage": {
            "prompt_tokens": usage.input_tokens,
            "completion_tokens": usage.output_tokens,
            "total_tokens": usage.input_tokens + usage.output_tokens,
        }
    })
}

/// Stateful OpenAI Chat Completions SSE encoder governed by [`StreamPhase`].
pub struct OpenAiStreamEncoder {
    id: String,
    model: String,
    created: u64,
    phase: StreamPhase,
    usage: Usage,
}

impl OpenAiStreamEncoder {
    pub fn new(id: String, model: String, created: u64) -> Self {
        Self {
            id,
            model,
            created,
            phase: StreamPhase::Pending,
            usage: Usage::default(),
        }
    }

    pub fn phase(&self) -> StreamPhase {
        self.phase
    }

    fn chunk(&self, delta: Value, finish_reason: Value, include_usage: bool) -> String {
        let mut payload = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        if include_usage {
            payload["usage"] = json!({
                "prompt_tokens": self.usage.input_tokens,
                "completion_tokens": self.usage.output_tokens,
                "total_tokens": self.usage.input_tokens + self.usage.output_tokens,
            });
        }
        format_sse_data(&payload)
    }

    pub fn encode_event(&mut self, event: CanonicalEvent) -> Result<Vec<String>, StreamTransitionError> {
        match event {
            CanonicalEvent::TextDelta(text) => {
                let (_, started) = self.phase.ensure_streaming()?;
                let mut out = Vec::with_capacity(if started { 2 } else { 1 });
                if started {
                    out.push(self.chunk(json!({ "role": "assistant", "content": "" }), Value::Null, false));
                }
                if !text.is_empty() {
                    out.push(self.chunk(json!({ "content": text }), Value::Null, false));
                }
                Ok(out)
            }
            CanonicalEvent::Usage(usage) => {
                self.usage = usage;
                Ok(Vec::new())
            }
            CanonicalEvent::Done { stop_reason } => {
                let _ = self.phase.close()?;
                Ok(vec![
                    self.chunk(json!({}), json!(stop_reason_str(stop_reason)), true),
                    format_sse_done(),
                ])
            }
        }
    }
}

impl SseEncoder for OpenAiStreamEncoder {
    fn start_frames(&mut self) -> Vec<String> {
        Vec::new()
    }

    fn encode_frame(&mut self, event: CanonicalEvent) -> Result<Vec<String>, StreamTransitionError> {
        self.encode_event(event)
    }

    fn error_frames(&mut self, message: &str) -> Vec<String> {
        let mut frames = Vec::new();
        if !self.phase.is_closed() {
            let _ = self.phase.close();
            frames.push(format_sse_data(&json!({
                "error": {
                    "message": message,
                    "type": "server_error"
                }
            })));
            frames.push(format_sse_done());
        }
        frames
    }

    fn finish_frames(&mut self) -> Vec<String> {
        if self.phase.is_closed() {
            return Vec::new();
        }
        let _ = self.phase.close();
        vec![
            self.chunk(json!({}), json!(stop_reason_str(StopReason::EndTurn)), true),
            format_sse_done(),
        ]
    }
}
