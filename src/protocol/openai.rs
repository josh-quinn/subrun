use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::domain::{
    CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, ImageAttachment,
    MAX_IMAGES_PER_REQUEST, OutputFormat, StopReason, StreamPhase, StreamTransitionError, ToolCall,
    ToolChoice, ToolDefinition, ToolResult, Usage, parse_image_data_uri, validate_tool_name,
};
use crate::protocol::ProtocolError;
use crate::protocol::sse::{SseEncoder, format_sse_data, format_sse_done};

const DEFAULT_MODEL: &str = "subrun-default";
const MAX_MESSAGES_PER_REQUEST: usize = 512;
const MAX_TOOLS_PER_REQUEST: usize = 256;

#[derive(Debug, Default, Deserialize)]
struct RawStreamOptions {
    #[serde(default)]
    include_usage: bool,
}

#[derive(Debug, Deserialize)]
struct RawOpenAiRequest {
    model: Option<String>,
    messages: Vec<RawOpenAiMessage>,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    stream_options: Option<RawStreamOptions>,
    max_tokens: Option<u32>,
    max_completion_tokens: Option<u32>,
    #[serde(default)]
    tools: Option<Vec<Value>>,
    #[serde(default)]
    tool_choice: Option<Value>,
    #[serde(default)]
    response_format: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RawOpenAiMessage {
    role: String,
    #[serde(default)]
    content: Value,
    #[serde(default)]
    tool_calls: Option<Value>,
    #[serde(default)]
    tool_call_id: Option<String>,
}

/// Parses an OpenAI `/v1/chat/completions` JSON body into a [`CanonicalRequest`].
pub fn parse_chat_completion_request(body: &[u8]) -> Result<CanonicalRequest, ProtocolError> {
    parse_chat_completion_request_with_options(body).map(|(req, _)| req)
}

/// Parses an OpenAI `/v1/chat/completions` JSON body and returns `(CanonicalRequest, include_usage)`.
pub fn parse_chat_completion_request_with_options(
    body: &[u8],
) -> Result<(CanonicalRequest, bool), ProtocolError> {
    let raw: RawOpenAiRequest = serde_json::from_slice(body)?;
    let include_usage = raw
        .stream_options
        .as_ref()
        .is_some_and(|opts| opts.include_usage);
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

    let tools = parse_openai_tools(raw.tools)?;
    let tool_choice = parse_openai_tool_choice(raw.tool_choice.as_ref(), &tools)?;
    let output_format = parse_openai_response_format(raw.response_format.as_ref())?;

    let mut system_parts = Vec::new();
    let mut messages = Vec::new();
    let mut total_images = 0usize;

    for msg in raw.messages {
        let (text, images) = extract_openai_content(&msg.content)?;
        total_images += images.len();
        if total_images > MAX_IMAGES_PER_REQUEST {
            return Err(ProtocolError::InvalidRequest(format!(
                "request exceeds maximum of {MAX_IMAGES_PER_REQUEST} images"
            )));
        }
        match msg.role.as_str() {
            "system" | "developer" => {
                if !images.is_empty() {
                    return Err(ProtocolError::InvalidRequest(
                        "system/developer messages cannot include image attachments".to_owned(),
                    ));
                }
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            "user" => messages.push(CanonicalMessage {
                role: CanonicalRole::User,
                content: text,
                tool_calls: Vec::new(),
                tool_result: None,
                reasoning_signatures: Vec::new(),
                images,
            }),
            "assistant" => {
                let tool_calls = parse_openai_assistant_tool_calls(msg.tool_calls.as_ref())?;
                messages.push(CanonicalMessage {
                    role: CanonicalRole::Assistant,
                    content: text,
                    tool_calls,
                    tool_result: None,
                    reasoning_signatures: Vec::new(),
                    images,
                });
            }
            "tool" => {
                let tool_call_id = msg
                    .tool_call_id
                    .filter(|id| !id.trim().is_empty())
                    .ok_or_else(|| {
                        ProtocolError::InvalidRequest(
                            "tool message missing non-empty tool_call_id".to_owned(),
                        )
                    })?;
                messages.push(CanonicalMessage {
                    role: CanonicalRole::Tool,
                    content: text.clone(),
                    tool_calls: Vec::new(),
                    tool_result: Some(ToolResult {
                        tool_call_id,
                        content: text,
                        is_error: false,
                    }),
                    reasoning_signatures: Vec::new(),
                    images,
                });
            }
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

    Ok((
        CanonicalRequest {
            model,
            system,
            messages,
            stream: raw.stream,
            max_tokens: raw.max_tokens.or(raw.max_completion_tokens),
            tools,
            tool_choice,
            output_format,
        },
        include_usage,
    ))
}

fn parse_openai_tools(raw_tools: Option<Vec<Value>>) -> Result<Vec<ToolDefinition>, ProtocolError> {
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
            ProtocolError::InvalidRequest("OpenAI tool entry must be an object".to_owned())
        })?;
        if let Some(kind) = obj.get("type").and_then(Value::as_str)
            && kind != "function"
        {
            return Err(ProtocolError::InvalidRequest(format!(
                "unsupported OpenAI tool type: {kind}"
            )));
        }
        let function = obj
            .get("function")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ProtocolError::InvalidRequest(
                    "OpenAI tool entry missing function object".to_owned(),
                )
            })?;
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| {
                ProtocolError::InvalidRequest(
                    "OpenAI tool definition missing non-empty function.name".to_owned(),
                )
            })?
            .to_owned();
        validate_tool_name(&name).map_err(ProtocolError::InvalidRequest)?;
        let description = match function.get("description") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "OpenAI tool '{name}' description must be a string"
                )));
            }
        };
        let input_schema = match function.get("parameters") {
            None | Some(Value::Null) => json!({ "type": "object", "properties": {} }),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "OpenAI tool '{name}' parameters must be a JSON object"
                )));
            }
        };
        tools.push(ToolDefinition {
            name,
            description,
            input_schema,
        });
    }
    Ok(tools)
}

fn parse_openai_tool_choice(
    raw: Option<&Value>,
    tools: &[ToolDefinition],
) -> Result<ToolChoice, ProtocolError> {
    let choice = match raw {
        None | Some(Value::Null) => ToolChoice::Auto,
        Some(Value::String(s)) => match s.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Required,
            other => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported OpenAI tool_choice: {other}"
                )));
            }
        },
        Some(Value::Object(obj)) => {
            if obj.get("type").and_then(Value::as_str) != Some("function") {
                return Err(ProtocolError::InvalidRequest(
                    "forced OpenAI tool_choice must have type \"function\"".to_owned(),
                ));
            }
            let name = obj
                .get("function")
                .and_then(Value::as_object)
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "forced OpenAI tool_choice missing non-empty function.name".to_owned(),
                    )
                })?;
            ToolChoice::Tool(name.to_owned())
        }
        Some(_) => {
            return Err(ProtocolError::InvalidRequest(
                "unsupported OpenAI tool_choice type".to_owned(),
            ));
        }
    };

    if matches!(choice, ToolChoice::Required) && tools.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "tool_choice 'required' requires at least one tool".to_owned(),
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

fn parse_openai_assistant_tool_calls(raw: Option<&Value>) -> Result<Vec<ToolCall>, ProtocolError> {
    let items = match raw {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(ProtocolError::InvalidRequest(
                "assistant tool_calls must be an array".to_owned(),
            ));
        }
    };

    let mut calls = Vec::with_capacity(items.len());
    for item in items {
        let obj = item.as_object().ok_or_else(|| {
            ProtocolError::InvalidRequest("assistant tool_call entry must be an object".to_owned())
        })?;
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ProtocolError::InvalidRequest("assistant tool_call missing non-empty id".to_owned())
            })?
            .to_owned();
        if let Some(kind) = obj.get("type").and_then(Value::as_str)
            && kind != "function"
        {
            return Err(ProtocolError::InvalidRequest(format!(
                "unsupported OpenAI tool_call type: {kind}"
            )));
        }
        let function = obj
            .get("function")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ProtocolError::InvalidRequest(
                    "assistant tool_call missing function object".to_owned(),
                )
            })?;
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| {
                ProtocolError::InvalidRequest(
                    "assistant tool_call missing non-empty function.name".to_owned(),
                )
            })?
            .to_owned();
        let arguments = match function.get("arguments") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    Value::Object(Map::new())
                } else {
                    serde_json::from_str::<Value>(trimmed).map_err(|e| {
                        ProtocolError::InvalidRequest(format!(
                            "assistant tool_call '{name}' arguments must be valid JSON: {e}"
                        ))
                    })?
                }
            }
            Some(_) => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "assistant tool_call '{name}' arguments must be a JSON string"
                )));
            }
        };
        calls.push(ToolCall {
            id,
            name,
            arguments,
        });
    }
    Ok(calls)
}

fn parse_openai_response_format(raw: Option<&Value>) -> Result<OutputFormat, ProtocolError> {
    let Some(val) = raw else {
        return Ok(OutputFormat::Text);
    };
    if val.is_null() {
        return Ok(OutputFormat::Text);
    }
    let obj = val.as_object().ok_or_else(|| {
        ProtocolError::InvalidRequest("response_format must be an object".to_owned())
    })?;
    match obj.get("type").and_then(Value::as_str) {
        Some("text") => Ok(OutputFormat::Text),
        Some("json_object") => Ok(OutputFormat::JsonObject),
        Some("json_schema") => {
            let schema_obj = obj
                .get("json_schema")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "response_format json_schema missing json_schema object".to_owned(),
                    )
                })?;
            let name = schema_obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "response_format.json_schema missing non-empty name".to_owned(),
                    )
                })?
                .to_owned();
            let schema = schema_obj
                .get("schema")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "response_format.json_schema missing object schema".to_owned(),
                    )
                })?;
            let strict = schema_obj
                .get("strict")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(OutputFormat::JsonSchema {
                name,
                schema,
                strict,
            })
        }
        Some(other) => Err(ProtocolError::InvalidRequest(format!(
            "unsupported OpenAI response_format type: {other}"
        ))),
        None => Err(ProtocolError::InvalidRequest(
            "response_format missing type".to_owned(),
        )),
    }
}

fn extract_openai_content(
    content: &Value,
) -> Result<(String, Vec<ImageAttachment>), ProtocolError> {
    match content {
        Value::Null => Ok((String::new(), Vec::new())),
        Value::String(s) => Ok((s.clone(), Vec::new())),
        Value::Array(parts) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            texts.push(text);
                        }
                    }
                    Some("image_url") => {
                        let url = match part.get("image_url") {
                            Some(Value::String(s)) => s.as_str(),
                            Some(Value::Object(obj)) => {
                                obj.get("url").and_then(Value::as_str).ok_or_else(|| {
                                    ProtocolError::InvalidRequest(
                                        "OpenAI image_url object missing string url".to_owned(),
                                    )
                                })?
                            }
                            _ => {
                                return Err(ProtocolError::InvalidRequest(
                                    "OpenAI image_url part missing url".to_owned(),
                                ));
                            }
                        };
                        let attachment =
                            parse_image_data_uri(url).map_err(ProtocolError::InvalidRequest)?;
                        images.push(attachment);
                    }
                    _ => {}
                }
            }
            Ok((texts.join("\n"), images))
        }
        _ => Err(ProtocolError::InvalidRequest(
            "unsupported OpenAI message content type".to_owned(),
        )),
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
    tool_calls: Vec<ToolCall>,
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    let message = if tool_calls.is_empty() {
        json!({
            "role": "assistant",
            "content": text,
        })
    } else {
        let content = if text.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        };
        let encoded_calls: Vec<Value> = tool_calls
            .into_iter()
            .map(|tc| {
                let args = serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_owned());
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": args,
                    }
                })
            })
            .collect();
        json!({
            "role": "assistant",
            "content": content,
            "tool_calls": encoded_calls,
        })
    };

    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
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
    emit_trailing_usage_chunk: bool,
}

impl OpenAiStreamEncoder {
    pub fn new(id: String, model: String, created: u64) -> Self {
        Self {
            id,
            model,
            created,
            phase: StreamPhase::Pending,
            usage: Usage::default(),
            emit_trailing_usage_chunk: false,
        }
    }

    pub fn with_include_usage(mut self, include_usage: bool) -> Self {
        self.emit_trailing_usage_chunk = include_usage;
        self
    }

    pub fn phase(&self) -> StreamPhase {
        self.phase
    }

    fn trailing_usage_chunk(&self) -> String {
        format_sse_data(&json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [],
            "usage": {
                "prompt_tokens": self.usage.input_tokens,
                "completion_tokens": self.usage.output_tokens,
                "total_tokens": self.usage.input_tokens + self.usage.output_tokens,
            }
        }))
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

    pub fn encode_event(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError> {
        match event {
            CanonicalEvent::TextDelta(text) => {
                let is_first = matches!(self.phase, StreamPhase::Pending);
                let _ = self.phase.ensure_text_block()?;
                let mut out = Vec::with_capacity(if is_first { 2 } else { 1 });
                if is_first {
                    out.push(self.chunk(
                        json!({ "role": "assistant", "content": "" }),
                        Value::Null,
                        false,
                    ));
                }
                if !text.is_empty() {
                    out.push(self.chunk(json!({ "content": text }), Value::Null, false));
                }
                Ok(out)
            }
            CanonicalEvent::BackendSelected(_) => Ok(Vec::new()),
            CanonicalEvent::ReasoningSignature(_) => Ok(Vec::new()),
            CanonicalEvent::ToolCallStart { index, id, name } => {
                let is_first = matches!(self.phase, StreamPhase::Pending);
                if self.phase.is_streaming() {
                    let _ = self.phase.close_active_block()?;
                }
                let _ = self.phase.start_tool_call_block()?;
                let mut delta = json!({
                    "tool_calls": [{
                        "index": index,
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": "",
                        }
                    }]
                });
                if is_first {
                    delta["role"] = json!("assistant");
                    delta["content"] = Value::Null;
                }
                Ok(vec![self.chunk(delta, Value::Null, false)])
            }
            CanonicalEvent::ToolCallDelta {
                index,
                arguments_json,
            } => {
                let _ = self.phase.ensure_tool_call_block()?;
                if arguments_json.is_empty() {
                    return Ok(Vec::new());
                }
                Ok(vec![self.chunk(
                    json!({
                        "tool_calls": [{
                            "index": index,
                            "function": {
                                "arguments": arguments_json,
                            }
                        }]
                    }),
                    Value::Null,
                    false,
                )])
            }
            CanonicalEvent::ToolCallEnd { index: _ } => {
                let _ = self.phase.ensure_tool_call_block()?;
                let _ = self.phase.close_active_block()?;
                Ok(Vec::new())
            }
            CanonicalEvent::Usage(usage) => {
                self.usage = usage;
                Ok(Vec::new())
            }
            CanonicalEvent::Done { stop_reason } => {
                let _ = self.phase.close()?;
                if self.emit_trailing_usage_chunk {
                    Ok(vec![
                        self.chunk(json!({}), json!(stop_reason_str(stop_reason)), false),
                        self.trailing_usage_chunk(),
                        format_sse_done(),
                    ])
                } else {
                    Ok(vec![
                        self.chunk(json!({}), json!(stop_reason_str(stop_reason)), true),
                        format_sse_done(),
                    ])
                }
            }
        }
    }
}

impl SseEncoder for OpenAiStreamEncoder {
    fn start_frames(&mut self) -> Vec<String> {
        Vec::new()
    }

    fn encode_frame(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError> {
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
        if self.emit_trailing_usage_chunk {
            vec![
                self.chunk(
                    json!({}),
                    json!(stop_reason_str(StopReason::EndTurn)),
                    false,
                ),
                self.trailing_usage_chunk(),
                format_sse_done(),
            ]
        } else {
            vec![
                self.chunk(json!({}), json!(stop_reason_str(StopReason::EndTurn)), true),
                format_sse_done(),
            ]
        }
    }
}
