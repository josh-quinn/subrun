use serde::Deserialize;
use serde_json::{Value, json};

use crate::domain::{
    CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, OutputFormat, StopReason,
    StreamPhase, StreamTransitionError, ToolChoice, Usage,
};
use crate::protocol::ProtocolError;
use crate::protocol::sse::{SseEncoder, format_sse_event};

const DEFAULT_MODEL: &str = "claude-sonnet-4-5";

#[derive(Debug, Deserialize)]
struct RawAnthropicRequest {
    model: Option<String>,
    #[serde(default)]
    system: Value,
    messages: Vec<RawAnthropicMessage>,
    #[serde(default)]
    stream: bool,
    max_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawAnthropicMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

/// Parses an Anthropic `/v1/messages` JSON body into a [`CanonicalRequest`].
pub fn parse_messages_request(body: &[u8]) -> Result<CanonicalRequest, ProtocolError> {
    let raw: RawAnthropicRequest = serde_json::from_slice(body)?;
    if raw.messages.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "messages array must not be empty".to_owned(),
        ));
    }

    let system = extract_system_prompt(&raw.system)?;
    let mut messages = Vec::new();

    for msg in raw.messages {
        let role = match msg.role.as_str() {
            "user" => CanonicalRole::User,
            "assistant" => CanonicalRole::Assistant,
            other => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported Anthropic message role: {other}"
                )));
            }
        };
        let content = extract_anthropic_content(&msg.content)?;
        messages.push(CanonicalMessage::text(role, content));
    }

    let model = raw
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_owned());

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        stream: raw.stream,
        max_tokens: raw.max_tokens,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    })
}

fn extract_system_prompt(value: &Value) -> Result<Option<String>, ProtocolError> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => {
            if s.is_empty() {
                Ok(None)
            } else {
                Ok(Some(s.clone()))
            }
        }
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    parts.push(text);
                }
            }
            if parts.is_empty() {
                Ok(None)
            } else {
                Ok(Some(parts.join("\n\n")))
            }
        }
        other => Err(ProtocolError::InvalidRequest(format!(
            "unsupported Anthropic system prompt type: {other}"
        ))),
    }
}

fn extract_anthropic_content(value: &Value) -> Result<String, ProtocolError> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            parts.push(text.to_owned());
                        }
                    }
                    Some("tool_result") => {
                        if let Some(inner) = block.get("content") {
                            let nested = extract_anthropic_content(inner)?;
                            if !nested.is_empty() {
                                parts.push(nested);
                            }
                        }
                    }
                    Some("tool_use") => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let input = block
                            .get("input")
                            .map(Value::to_string)
                            .unwrap_or_default();
                        parts.push(format!("[tool_use:{name} {input}]"));
                    }
                    _ => {}
                }
            }
            Ok(parts.join("\n"))
        }
        other => Err(ProtocolError::InvalidRequest(format!(
            "unsupported Anthropic content type: {other}"
        ))),
    }
}

pub const fn stop_reason_str(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
    }
}

/// Encodes a complete non-streaming Anthropic Messages response.
pub fn encode_non_streaming_response(
    id: &str,
    model: &str,
    text: String,
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{
            "type": "text",
            "text": text,
        }],
        "stop_reason": stop_reason_str(stop_reason),
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
        }
    })
}

/// Stateful Anthropic Messages SSE encoder governed by [`StreamPhase`].
pub struct AnthropicStreamEncoder {
    id: String,
    model: String,
    phase: StreamPhase,
    usage: Usage,
}

impl AnthropicStreamEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id,
            model,
            phase: StreamPhase::Pending,
            usage: Usage::default(),
        }
    }

    pub fn phase(&self) -> StreamPhase {
        self.phase
    }

    pub fn start_events(&self) -> Vec<String> {
        vec![format_sse_event(
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": self.model,
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {
                        "input_tokens": self.usage.input_tokens,
                        "output_tokens": 0,
                    }
                }
            }),
        )]
    }

    pub fn encode_event(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError> {
        match event {
            CanonicalEvent::TextDelta(text) => {
                let (block_idx, started) = self.phase.ensure_streaming()?;
                let mut out = Vec::with_capacity(if started { 2 } else { 1 });
                if started {
                    out.push(format_sse_event(
                        "content_block_start",
                        &json!({
                            "type": "content_block_start",
                            "index": block_idx,
                            "content_block": {
                                "type": "text",
                                "text": ""
                            }
                        }),
                    ));
                }
                if !text.is_empty() {
                    out.push(format_sse_event(
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": block_idx,
                            "delta": {
                                "type": "text_delta",
                                "text": text,
                            }
                        }),
                    ));
                }
                Ok(out)
            }
            CanonicalEvent::ToolCallStart { .. }
            | CanonicalEvent::ToolCallDelta { .. }
            | CanonicalEvent::ToolCallEnd { .. } => Ok(Vec::new()),
            CanonicalEvent::Usage(usage) => {
                self.usage = usage;
                Ok(Vec::new())
            }
            CanonicalEvent::Done { stop_reason } => {
                let open_block = self.phase.close()?;
                let mut out = self.closing_events(open_block, stop_reason);
                out.shrink_to_fit();
                Ok(out)
            }
        }
    }

    fn closing_events(&self, open_block: Option<usize>, stop_reason: StopReason) -> Vec<String> {
        let mut out = Vec::with_capacity(3);
        if let Some(block_idx) = open_block {
            out.push(format_sse_event(
                "content_block_stop",
                &json!({
                    "type": "content_block_stop",
                    "index": block_idx,
                }),
            ));
        }
        out.push(format_sse_event(
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason_str(stop_reason),
                    "stop_sequence": Value::Null,
                },
                "usage": {
                    "output_tokens": self.usage.output_tokens,
                }
            }),
        ));
        out.push(format_sse_event(
            "message_stop",
            &json!({ "type": "message_stop" }),
        ));
        out
    }
}

impl SseEncoder for AnthropicStreamEncoder {
    fn start_frames(&mut self) -> Vec<String> {
        self.start_events()
    }

    fn encode_frame(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError> {
        self.encode_event(event)
    }

    fn error_frames(&mut self, message: &str) -> Vec<String> {
        if self.phase.is_closed() {
            return Vec::new();
        }
        let _ = self.phase.close();
        vec![format_sse_event(
            "error",
            &json!({
                "type": "error",
                "error": {
                    "type": "api_error",
                    "message": message,
                }
            }),
        )]
    }

    fn finish_frames(&mut self) -> Vec<String> {
        if self.phase.is_closed() {
            return Vec::new();
        }
        let open_block = self.phase.close().ok().flatten();
        self.closing_events(open_block, StopReason::EndTurn)
    }
}
