use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::domain::{
    BlockKind, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, ImageAttachment,
    MAX_IMAGES_PER_REQUEST, OutputFormat, ReasoningSignature, ReasoningSignatureKind, StopReason,
    StreamPhase, StreamTransitionError, ToolCall, ToolChoice, ToolDefinition, ToolResult, Usage,
    validate_image_attachment, validate_tool_name,
};
use crate::protocol::ProtocolError;
use crate::protocol::reasoning_vault::{MAX_SIGNATURE_BYTES, ReasoningVault};
use crate::protocol::sse::{SseEncoder, format_sse_event};

const DEFAULT_MODEL: &str = "claude-sonnet-4-5";
const MAX_MESSAGES_PER_REQUEST: usize = 512;
const MAX_TOOLS_PER_REQUEST: usize = 256;

#[derive(Debug, Deserialize)]
struct RawAnthropicRequest {
    model: Option<String>,
    #[serde(default)]
    system: Value,
    messages: Vec<RawAnthropicMessage>,
    #[serde(default)]
    stream: bool,
    max_tokens: Option<u32>,
    #[serde(default)]
    tools: Option<Vec<Value>>,
    #[serde(default)]
    tool_choice: Option<Value>,
    #[serde(default)]
    output_config: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RawAnthropicMessage {
    role: String,
    #[serde(default)]
    content: Value,
}

/// Parses an Anthropic `/v1/messages` JSON body into a [`CanonicalRequest`].
pub fn parse_messages_request(body: &[u8]) -> Result<CanonicalRequest, ProtocolError> {
    parse_messages_request_with_vault(body, None)
}

/// Parses an Anthropic `/v1/messages` JSON body, unsealing vaulted reasoning handles when present.
pub fn parse_messages_request_with_vault(
    body: &[u8],
    vault: Option<&ReasoningVault>,
) -> Result<CanonicalRequest, ProtocolError> {
    let raw: RawAnthropicRequest = serde_json::from_slice(body)?;
    if raw.messages.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "messages array must not be empty".to_owned(),
        ));
    }
    if raw.messages.len() > MAX_MESSAGES_PER_REQUEST {
        return Err(ProtocolError::InvalidRequest(format!(
            "messages array exceeds maximum of {MAX_MESSAGES_PER_REQUEST}"
        )));
    }

    let system = extract_system_prompt(&raw.system)?;
    let tools = parse_anthropic_tools(raw.tools)?;
    let tool_choice = parse_anthropic_tool_choice(raw.tool_choice.as_ref(), &tools)?;
    let output_format = parse_anthropic_output_config(raw.output_config.as_ref())?;
    let mut messages = Vec::new();

    let mut total_images = 0usize;
    for msg in raw.messages {
        match msg.role.as_str() {
            "user" => parse_user_message(&msg.content, &mut messages, &mut total_images)?,
            "assistant" => messages.push(parse_assistant_message(&msg.content, vault)?),
            other => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported Anthropic message role: {other}"
                )));
            }
        }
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
        tools,
        tool_choice,
        output_format,
    })
}

fn parse_anthropic_tools(
    raw_tools: Option<Vec<Value>>,
) -> Result<Vec<ToolDefinition>, ProtocolError> {
    let Some(items) = raw_tools else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_TOOLS_PER_REQUEST {
        return Err(ProtocolError::InvalidRequest(format!(
            "tools array exceeds maximum of {MAX_TOOLS_PER_REQUEST}"
        )));
    }
    let mut tools = Vec::with_capacity(items.len());
    for item in items {
        let obj = item.as_object().ok_or_else(|| {
            ProtocolError::InvalidRequest("Anthropic tool entry must be an object".to_owned())
        })?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| {
                ProtocolError::InvalidRequest(
                    "Anthropic tool definition missing non-empty name".to_owned(),
                )
            })?
            .to_owned();
        validate_tool_name(&name).map_err(ProtocolError::InvalidRequest)?;
        let description = match obj.get("description") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "Anthropic tool '{name}' description must be a string"
                )));
            }
        };
        let input_schema = obj
            .get("input_schema")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| {
                ProtocolError::InvalidRequest(format!(
                    "Anthropic tool '{name}' input_schema must be a JSON object"
                ))
            })?;
        tools.push(ToolDefinition {
            name,
            description,
            input_schema,
        });
    }
    Ok(tools)
}

fn parse_anthropic_tool_choice(
    raw: Option<&Value>,
    tools: &[ToolDefinition],
) -> Result<ToolChoice, ProtocolError> {
    let choice = match raw {
        None | Some(Value::Null) => ToolChoice::Auto,
        Some(Value::Object(obj)) => match obj.get("type").and_then(Value::as_str) {
            Some("auto") => ToolChoice::Auto,
            Some("any") => ToolChoice::Required,
            Some("none") => ToolChoice::None,
            Some("tool") => {
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.trim().is_empty())
                    .ok_or_else(|| {
                        ProtocolError::InvalidRequest(
                            "forced Anthropic tool_choice missing non-empty name".to_owned(),
                        )
                    })?;
                ToolChoice::Tool(name.to_owned())
            }
            Some(other) => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported Anthropic tool_choice type: {other}"
                )));
            }
            None => {
                return Err(ProtocolError::InvalidRequest(
                    "Anthropic tool_choice missing type".to_owned(),
                ));
            }
        },
        Some(_) => {
            return Err(ProtocolError::InvalidRequest(
                "unsupported Anthropic tool_choice value".to_owned(),
            ));
        }
    };

    if matches!(choice, ToolChoice::Required) && tools.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "Anthropic tool_choice 'any' requires at least one tool".to_owned(),
        ));
    }
    if let ToolChoice::Tool(ref name) = choice
        && !tools.iter().any(|t| &t.name == name)
    {
        return Err(ProtocolError::InvalidRequest(format!(
            "tool_choice references unknown tool: {name}"
        )));
    }
    Ok(choice)
}

fn parse_anthropic_output_config(raw: Option<&Value>) -> Result<OutputFormat, ProtocolError> {
    let Some(val) = raw else {
        return Ok(OutputFormat::Text);
    };
    if val.is_null() {
        return Ok(OutputFormat::Text);
    }
    let obj = val.as_object().ok_or_else(|| {
        ProtocolError::InvalidRequest("output_config must be an object".to_owned())
    })?;
    let Some(format_val) = obj.get("format") else {
        return Ok(OutputFormat::Text);
    };
    if format_val.is_null() {
        return Ok(OutputFormat::Text);
    }
    let fmt_obj = format_val.as_object().ok_or_else(|| {
        ProtocolError::InvalidRequest("output_config.format must be an object".to_owned())
    })?;
    match fmt_obj.get("type").and_then(Value::as_str) {
        Some("text") => Ok(OutputFormat::Text),
        Some("json_object") => Ok(OutputFormat::JsonObject),
        Some("json_schema") => {
            let name = fmt_obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or("output")
                .to_owned();
            let schema = fmt_obj
                .get("schema")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "output_config.format json_schema missing object schema".to_owned(),
                    )
                })?;
            let strict = fmt_obj
                .get("strict")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Ok(OutputFormat::JsonSchema {
                name,
                schema,
                strict,
            })
        }
        Some(other) => Err(ProtocolError::InvalidRequest(format!(
            "unsupported Anthropic output_config.format type: {other}"
        ))),
        None => Err(ProtocolError::InvalidRequest(
            "output_config.format missing type".to_owned(),
        )),
    }
}

fn parse_user_message(
    value: &Value,
    out: &mut Vec<CanonicalMessage>,
    total_images: &mut usize,
) -> Result<(), ProtocolError> {
    match value {
        Value::Null => {
            out.push(CanonicalMessage::text(CanonicalRole::User, String::new()));
            Ok(())
        }
        Value::String(s) => {
            out.push(CanonicalMessage::text(CanonicalRole::User, s.clone()));
            Ok(())
        }
        Value::Array(blocks) => {
            let mut text_parts: Vec<String> = Vec::new();
            let mut images: Vec<ImageAttachment> = Vec::new();
            let mut emitted_any = false;
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            text_parts.push(text.to_owned());
                        }
                    }
                    Some("image") => {
                        let source =
                            block
                                .get("source")
                                .and_then(Value::as_object)
                                .ok_or_else(|| {
                                    ProtocolError::InvalidRequest(
                                        "Anthropic image block missing source object".to_owned(),
                                    )
                                })?;
                        let src_type = source.get("type").and_then(Value::as_str).unwrap_or("");
                        if src_type != "base64" {
                            return Err(ProtocolError::InvalidRequest(format!(
                                "Anthropic image source type '{src_type}' is not allowed; only inline base64 images are accepted"
                            )));
                        }
                        let media_type = source
                            .get("media_type")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                ProtocolError::InvalidRequest(
                                    "Anthropic image source missing media_type".to_owned(),
                                )
                            })?;
                        let data = source.get("data").and_then(Value::as_str).ok_or_else(|| {
                            ProtocolError::InvalidRequest(
                                "Anthropic image source missing base64 data".to_owned(),
                            )
                        })?;
                        let img = validate_image_attachment(media_type, data)
                            .map_err(ProtocolError::InvalidRequest)?;
                        *total_images += 1;
                        if *total_images > MAX_IMAGES_PER_REQUEST {
                            return Err(ProtocolError::InvalidRequest(format!(
                                "request exceeds maximum of {MAX_IMAGES_PER_REQUEST} images"
                            )));
                        }
                        images.push(img);
                    }
                    Some("tool_result") => {
                        if !text_parts.is_empty() || !images.is_empty() {
                            out.push(CanonicalMessage {
                                role: CanonicalRole::User,
                                content: text_parts.join("\n"),
                                tool_calls: Vec::new(),
                                tool_result: None,
                                reasoning_signatures: Vec::new(),
                                images: std::mem::take(&mut images),
                            });
                            text_parts.clear();
                        }
                        let tool_call_id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                ProtocolError::InvalidRequest(
                                    "tool_result block missing non-empty tool_use_id".to_owned(),
                                )
                            })?
                            .to_owned();
                        let result_text = match block.get("content") {
                            None | Some(Value::Null) => String::new(),
                            Some(inner) => extract_anthropic_text(inner)?,
                        };
                        let is_error = block
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        out.push(CanonicalMessage {
                            role: CanonicalRole::Tool,
                            content: result_text.clone(),
                            tool_calls: Vec::new(),
                            tool_result: Some(ToolResult {
                                tool_call_id,
                                content: result_text,
                                is_error,
                            }),
                            reasoning_signatures: Vec::new(),
                            images: Vec::new(),
                        });
                        emitted_any = true;
                    }
                    _ => {}
                }
            }
            if !text_parts.is_empty() || !images.is_empty() || !emitted_any {
                out.push(CanonicalMessage {
                    role: CanonicalRole::User,
                    content: text_parts.join("\n"),
                    tool_calls: Vec::new(),
                    tool_result: None,
                    reasoning_signatures: Vec::new(),
                    images,
                });
            }
            Ok(())
        }
        _ => Err(ProtocolError::InvalidRequest(
            "unsupported Anthropic content type".to_owned(),
        )),
    }
}

fn parse_assistant_message(
    value: &Value,
    vault: Option<&ReasoningVault>,
) -> Result<CanonicalMessage, ProtocolError> {
    match value {
        Value::Null => Ok(CanonicalMessage::text(
            CanonicalRole::Assistant,
            String::new(),
        )),
        Value::String(s) => Ok(CanonicalMessage::text(CanonicalRole::Assistant, s.clone())),
        Value::Array(blocks) => {
            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();
            let mut reasoning_signatures = Vec::new();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            text_parts.push(text.to_owned());
                        }
                    }
                    Some("thinking") => {
                        if let Some(sig) = block.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            if sig.len() > MAX_SIGNATURE_BYTES {
                                return Err(ProtocolError::InvalidRequest(format!(
                                    "thinking signature exceeds {MAX_SIGNATURE_BYTES} byte limit"
                                )));
                            }
                            let unsealed = vault.and_then(|v| v.unseal(sig)).unwrap_or_else(|| {
                                ReasoningSignature {
                                    kind: ReasoningSignatureKind::AnthropicSignatureDelta,
                                    data: sig.to_owned(),
                                }
                            });
                            reasoning_signatures.push(unsealed);
                        }
                    }
                    Some("redacted_thinking") => {
                        if let Some(data) = block.get("data").and_then(Value::as_str)
                            && !data.is_empty()
                        {
                            if data.len() > MAX_SIGNATURE_BYTES {
                                return Err(ProtocolError::InvalidRequest(format!(
                                    "redacted_thinking data exceeds {MAX_SIGNATURE_BYTES} byte limit"
                                )));
                            }
                            let unsealed =
                                vault.and_then(|v| v.unseal(data)).unwrap_or_else(|| {
                                    ReasoningSignature {
                                        kind: ReasoningSignatureKind::AnthropicRedactedThinking,
                                        data: data.to_owned(),
                                    }
                                });
                            reasoning_signatures.push(unsealed);
                        }
                    }
                    Some("tool_use") => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                ProtocolError::InvalidRequest(
                                    "tool_use block missing non-empty id".to_owned(),
                                )
                            })?
                            .to_owned();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                ProtocolError::InvalidRequest(
                                    "tool_use block missing non-empty name".to_owned(),
                                )
                            })?
                            .to_owned();
                        let arguments = match block.get("input") {
                            None | Some(Value::Null) => Value::Object(Map::new()),
                            Some(v @ Value::Object(_)) => v.clone(),
                            Some(_) => {
                                return Err(ProtocolError::InvalidRequest(format!(
                                    "tool_use block '{name}' input must be a JSON object"
                                )));
                            }
                        };
                        tool_calls.push(ToolCall {
                            id,
                            name,
                            arguments,
                        });
                    }
                    _ => {}
                }
            }
            Ok(CanonicalMessage {
                role: CanonicalRole::Assistant,
                content: text_parts.join("\n"),
                tool_calls,
                tool_result: None,
                reasoning_signatures,
                images: Vec::new(),
            })
        }
        _ => Err(ProtocolError::InvalidRequest(
            "unsupported Anthropic content type".to_owned(),
        )),
    }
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
        _ => Err(ProtocolError::InvalidRequest(
            "unsupported Anthropic system prompt type".to_owned(),
        )),
    }
}

fn extract_anthropic_text(value: &Value) -> Result<String, ProtocolError> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                {
                    parts.push(text.to_owned());
                }
            }
            Ok(parts.join("\n"))
        }
        _ => Err(ProtocolError::InvalidRequest(
            "unsupported Anthropic content type".to_owned(),
        )),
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
    tool_calls: Vec<ToolCall>,
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    encode_non_streaming_response_with_signatures(
        id,
        model,
        text,
        tool_calls,
        &[],
        usage,
        stop_reason,
    )
}

/// Encodes a non-streaming Anthropic Messages response including vaulted reasoning blocks.
pub fn encode_non_streaming_response_with_signatures(
    id: &str,
    model: &str,
    text: String,
    tool_calls: Vec<ToolCall>,
    sealed_signatures: &[(ReasoningSignatureKind, String)],
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    let mut content = Vec::with_capacity(sealed_signatures.len() + tool_calls.len() + 1);
    for (kind, handle) in sealed_signatures {
        match kind {
            ReasoningSignatureKind::AnthropicRedactedThinking => {
                content.push(json!({
                    "type": "redacted_thinking",
                    "data": handle,
                }));
            }
            _ => {
                content.push(json!({
                    "type": "thinking",
                    "thinking": "",
                    "signature": handle,
                }));
            }
        }
    }
    if !text.is_empty() || (tool_calls.is_empty() && sealed_signatures.is_empty()) {
        content.push(json!({
            "type": "text",
            "text": text,
        }));
    }
    for tc in tool_calls {
        content.push(json!({
            "type": "tool_use",
            "id": tc.id,
            "name": tc.name,
            "input": tc.arguments,
        }));
    }

    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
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
    vault: Option<Arc<ReasoningVault>>,
}

impl AnthropicStreamEncoder {
    pub fn new(id: String, model: String) -> Self {
        Self {
            id,
            model,
            phase: StreamPhase::Pending,
            usage: Usage::default(),
            vault: None,
        }
    }

    pub fn with_vault(mut self, vault: Arc<ReasoningVault>) -> Self {
        self.vault = Some(vault);
        self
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
            CanonicalEvent::BackendSelected(_) => Ok(Vec::new()),
            CanonicalEvent::ReasoningSignature(sig) => {
                let kind = sig.kind;
                let sealed_data = match &self.vault {
                    Some(vault) => match vault.seal(sig) {
                        Some(handle) => handle,
                        None => return Ok(Vec::new()),
                    },
                    None => sig.data,
                };
                let mut out = Vec::new();
                if self.phase.is_streaming() {
                    let closed_idx = self.phase.close_active_block()?;
                    out.push(self.block_stop_event(closed_idx));
                }
                let (block_idx, _) = self.phase.ensure_text_block()?;
                match kind {
                    ReasoningSignatureKind::AnthropicRedactedThinking => {
                        out.push(format_sse_event(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": block_idx,
                                "content_block": {
                                    "type": "redacted_thinking",
                                    "data": sealed_data,
                                }
                            }),
                        ));
                    }
                    _ => {
                        out.push(format_sse_event(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": block_idx,
                                "content_block": {
                                    "type": "thinking",
                                    "thinking": "",
                                }
                            }),
                        ));
                        out.push(format_sse_event(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": block_idx,
                                "delta": {
                                    "type": "signature_delta",
                                    "signature": sealed_data,
                                }
                            }),
                        ));
                    }
                }
                let closed_idx = self.phase.close_active_block()?;
                out.push(self.block_stop_event(closed_idx));
                Ok(out)
            }
            CanonicalEvent::TextDelta(text) => {
                let mut out = Vec::with_capacity(3);
                if matches!(
                    self.phase,
                    StreamPhase::Streaming {
                        kind: BlockKind::ToolCall,
                        ..
                    }
                ) {
                    let closed_idx = self.phase.close_active_block()?;
                    out.push(self.block_stop_event(closed_idx));
                }
                let (block_idx, started) = self.phase.ensure_text_block()?;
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
            CanonicalEvent::ToolCallStart { index: _, id, name } => {
                let mut out = Vec::with_capacity(2);
                if self.phase.is_streaming() {
                    let closed_idx = self.phase.close_active_block()?;
                    out.push(self.block_stop_event(closed_idx));
                }
                let block_idx = self.phase.start_tool_call_block()?;
                out.push(format_sse_event(
                    "content_block_start",
                    &json!({
                        "type": "content_block_start",
                        "index": block_idx,
                        "content_block": {
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": {}
                        }
                    }),
                ));
                Ok(out)
            }
            CanonicalEvent::ToolCallDelta {
                index: _,
                arguments_json,
            } => {
                let block_idx = self.phase.ensure_tool_call_block()?;
                if arguments_json.is_empty() {
                    return Ok(Vec::new());
                }
                Ok(vec![format_sse_event(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": block_idx,
                        "delta": {
                            "type": "input_json_delta",
                            "partial_json": arguments_json,
                        }
                    }),
                )])
            }
            CanonicalEvent::ToolCallEnd { index: _ } => {
                let _ = self.phase.ensure_tool_call_block()?;
                let closed_idx = self.phase.close_active_block()?;
                Ok(vec![self.block_stop_event(closed_idx)])
            }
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

    fn block_stop_event(&self, block_idx: usize) -> String {
        format_sse_event(
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": block_idx,
            }),
        )
    }

    fn closing_events(&self, open_block: Option<usize>, stop_reason: StopReason) -> Vec<String> {
        let mut out = Vec::with_capacity(3);
        if let Some(block_idx) = open_block {
            out.push(self.block_stop_event(block_idx));
        }
        let mut usage_obj = json!({
            "output_tokens": self.usage.output_tokens,
        });
        if self.usage.input_tokens > 0 {
            usage_obj["input_tokens"] = json!(self.usage.input_tokens);
        }
        out.push(format_sse_event(
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason_str(stop_reason),
                    "stop_sequence": Value::Null,
                },
                "usage": usage_obj,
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
