use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::domain::{
    CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, ImageAttachment,
    MAX_IMAGES_PER_REQUEST, OutputFormat, ReasoningSignature, ReasoningSignatureKind, StopReason,
    StreamTransitionError, ToolCall, ToolChoice, ToolDefinition, ToolResult, Usage,
    parse_image_data_uri, validate_tool_name,
};
use crate::protocol::ProtocolError;
use crate::protocol::reasoning_vault::{MAX_SIGNATURE_BYTES, ReasoningVault};
use crate::protocol::sse::{SseEncoder, format_sse_event};

pub const MAX_STORED_RESPONSES: usize = 512;
pub const MAX_MESSAGES_PER_STORED_RESPONSE: usize = 256;
pub const MAX_BYTES_PER_STORED_RESPONSE: usize = 2 * 1024 * 1024;
pub const MAX_TOTAL_RESPONSE_STORE_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_RESPONSE_TTL_SECS: u64 = 3_600;
const MAX_TOOLS_PER_REQUEST: usize = 256;
const MAX_TOOL_CALLS_PER_TURN: usize = 128;

#[derive(Debug, Clone)]
pub struct StoredResponseTurn {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<CanonicalMessage>,
    approx_bytes: usize,
    expires_at: Instant,
    last_used: Instant,
}

fn estimate_turn_bytes(model: &str, system: Option<&str>, messages: &[CanonicalMessage]) -> usize {
    let mut bytes = model.len() + system.map_or(0, str::len);
    for msg in messages {
        bytes = bytes.saturating_add(msg.content.len());
        for tc in &msg.tool_calls {
            bytes = bytes.saturating_add(tc.id.len() + tc.name.len() + 64);
        }
        if let Some(tr) = &msg.tool_result {
            bytes = bytes.saturating_add(tr.tool_call_id.len() + tr.content.len());
        }
        for sig in &msg.reasoning_signatures {
            bytes = bytes.saturating_add(sig.data.len());
        }
    }
    bytes
}

/// Bounded LRU+TTL in-memory store enabling OpenAI `/v1/responses` `previous_response_id` chains.
pub struct ResponseStateStore {
    max_entries: usize,
    ttl: Duration,
    entries: Mutex<HashMap<String, StoredResponseTurn>>,
}

impl Default for ResponseStateStore {
    fn default() -> Self {
        Self::new(
            MAX_STORED_RESPONSES,
            Duration::from_secs(DEFAULT_RESPONSE_TTL_SECS),
        )
    }
}

impl ResponseStateStore {
    pub fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            max_entries: max_entries.max(1),
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, response_id: &str) -> Option<StoredResponseTurn> {
        self.get_at(response_id, Instant::now())
    }

    pub fn get_at(&self, response_id: &str, now: Instant) -> Option<StoredResponseTurn> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expired = map.get(response_id).is_some_and(|e| e.expires_at <= now);
        if expired {
            map.remove(response_id);
            return None;
        }
        let entry = map.get_mut(response_id)?;
        entry.last_used = now;
        Some(entry.clone())
    }

    pub fn save(
        &self,
        response_id: String,
        model: String,
        system: Option<String>,
        messages: Vec<CanonicalMessage>,
    ) {
        self.save_at(response_id, model, system, messages, Instant::now());
    }

    pub fn save_at(
        &self,
        response_id: String,
        model: String,
        system: Option<String>,
        mut messages: Vec<CanonicalMessage>,
        now: Instant,
    ) {
        // Strip raw base64 images from cached history and bound message count/bytes to prevent
        // quadratic OOM amplification across `previous_response_id` chains.
        for msg in &mut messages {
            msg.images.clear();
        }
        if messages.len() > MAX_MESSAGES_PER_STORED_RESPONSE {
            let drop_count = messages.len() - MAX_MESSAGES_PER_STORED_RESPONSE;
            messages.drain(..drop_count);
        }
        let approx_bytes = estimate_turn_bytes(&model, system.as_deref(), &messages);
        if approx_bytes > MAX_BYTES_PER_STORED_RESPONSE {
            return;
        }

        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, v| v.expires_at > now);
        map.remove(&response_id);

        let mut total_bytes: usize = map.values().map(|v| v.approx_bytes).sum();
        while (map.len() >= self.max_entries
            || total_bytes.saturating_add(approx_bytes) > MAX_TOTAL_RESPONSE_STORE_BYTES)
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, v)| (v.last_used, v.expires_at))
                .map(|(k, _)| k.clone())
        {
            if let Some(evicted) = map.remove(&oldest) {
                total_bytes = total_bytes.saturating_sub(evicted.approx_bytes);
            }
        }
        map.insert(
            response_id,
            StoredResponseTurn {
                model,
                system,
                messages,
                approx_bytes,
                expires_at: now + self.ttl,
                last_used: now,
            },
        );
    }

    pub fn len(&self) -> usize {
        let map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Deserialize)]
struct RawResponsesRequest {
    model: String,
    #[serde(default)]
    instructions: Option<String>,
    input: Value,
    #[serde(default)]
    previous_response_id: Option<String>,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    #[serde(default)]
    tools: Option<Vec<Value>>,
    #[serde(default)]
    tool_choice: Option<Value>,
    #[serde(default)]
    text: Option<Value>,
    #[serde(default = "default_store")]
    store: bool,
}

fn default_store() -> bool {
    true
}

pub struct ParsedResponsesRequest {
    pub canonical: CanonicalRequest,
    pub store: bool,
}

/// Parses an OpenAI `/v1/responses` JSON payload, reconstructing history when `previous_response_id` is set.
pub fn parse_responses_request(
    body: &[u8],
    store: &ResponseStateStore,
    vault: &ReasoningVault,
) -> Result<ParsedResponsesRequest, ProtocolError> {
    let raw: RawResponsesRequest = serde_json::from_slice(body)?;
    if raw.model.trim().is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "model must not be empty".to_owned(),
        ));
    }

    let mut system_parts = Vec::new();
    let mut messages = Vec::new();
    let mut prior_system: Option<String> = None;

    if let Some(prev_id) = raw
        .previous_response_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let prior = store.get(prev_id).ok_or_else(|| {
            ProtocolError::InvalidRequest(format!(
                "unknown or expired previous_response_id '{prev_id}'"
            ))
        })?;
        prior_system = prior.system;
        messages.extend(prior.messages);
    }

    if let Some(instr) = raw
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Per OpenAI Responses spec, explicit `instructions` on a turn supersede any prior turn's
        // `instructions` rather than accumulating/duplicating across chains.
        system_parts.push(instr.to_owned());
    } else if let Some(prev_sys) = prior_system {
        system_parts.push(prev_sys);
    }

    parse_responses_input(&raw.input, vault, &mut system_parts, &mut messages)?;
    let total_images: usize = messages.iter().map(|m| m.images.len()).sum();
    if total_images > MAX_IMAGES_PER_REQUEST {
        return Err(ProtocolError::InvalidRequest(format!(
            "request exceeds maximum of {MAX_IMAGES_PER_REQUEST} images"
        )));
    }
    if messages.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "input produced no conversation messages".to_owned(),
        ));
    }

    let tools = parse_responses_tools(raw.tools)?;
    let tool_choice = parse_responses_tool_choice(raw.tool_choice.as_ref(), &tools)?;
    let output_format = parse_responses_text_format(raw.text.as_ref())?;
    let system = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };

    Ok(ParsedResponsesRequest {
        canonical: CanonicalRequest {
            model: raw.model,
            system,
            messages,
            stream: raw.stream,
            max_tokens: raw.max_output_tokens,
            tools,
            tool_choice,
            output_format,
        },
        store: raw.store,
    })
}

fn parse_responses_input(
    input: &Value,
    vault: &ReasoningVault,
    system_parts: &mut Vec<String>,
    messages: &mut Vec<CanonicalMessage>,
) -> Result<(), ProtocolError> {
    match input {
        Value::String(text) => {
            if text.trim().is_empty() {
                return Err(ProtocolError::InvalidRequest(
                    "input string must not be empty".to_owned(),
                ));
            }
            messages.push(CanonicalMessage::text(CanonicalRole::User, text.clone()));
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                parse_input_item(item, vault, system_parts, messages)?;
            }
            Ok(())
        }
        _ => Err(ProtocolError::InvalidRequest(
            "input must be a string or an array of input items".to_owned(),
        )),
    }
}

fn parse_input_item(
    item: &Value,
    vault: &ReasoningVault,
    system_parts: &mut Vec<String>,
    messages: &mut Vec<CanonicalMessage>,
) -> Result<(), ProtocolError> {
    let Some(obj) = item.as_object() else {
        return Err(ProtocolError::InvalidRequest(
            "input array entries must be JSON objects".to_owned(),
        ));
    };
    let item_type = obj.get("type").and_then(Value::as_str).unwrap_or("message");

    match item_type {
        "message" => {
            let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
            let (text, images) = extract_input_content(obj.get("content"))?;
            match role {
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
                "assistant" => messages.push(CanonicalMessage {
                    role: CanonicalRole::Assistant,
                    content: text,
                    tool_calls: Vec::new(),
                    tool_result: None,
                    reasoning_signatures: Vec::new(),
                    images,
                }),
                other => {
                    return Err(ProtocolError::InvalidRequest(format!(
                        "unsupported Responses message role '{other}'"
                    )));
                }
            }
        }
        "function_call" => {
            let id = obj
                .get("call_id")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "function_call requires non-empty call_id".to_owned(),
                    )
                })?;
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "function_call requires non-empty name".to_owned(),
                    )
                })?;
            let arguments = match obj.get("arguments") {
                Some(Value::String(s)) if !s.trim().is_empty() => {
                    serde_json::from_str(s).unwrap_or_else(|_| Value::Object(Map::new()))
                }
                Some(v @ Value::Object(_)) => v.clone(),
                _ => Value::Object(Map::new()),
            };
            messages.push(CanonicalMessage {
                role: CanonicalRole::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    arguments,
                }],
                tool_result: None,
                reasoning_signatures: Vec::new(),
                images: Vec::new(),
            });
        }
        "function_call_output" => {
            let call_id = obj
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "function_call_output requires non-empty call_id".to_owned(),
                    )
                })?;
            let output = match obj.get("output") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"),
                Some(v) => v.to_string(),
                None => String::new(),
            };
            messages.push(CanonicalMessage {
                role: CanonicalRole::Tool,
                content: output.clone(),
                tool_calls: Vec::new(),
                tool_result: Some(ToolResult {
                    tool_call_id: call_id.to_owned(),
                    content: output,
                    is_error: false,
                }),
                reasoning_signatures: Vec::new(),
                images: Vec::new(),
            });
        }
        "reasoning" => {
            if let Some(enc) = obj.get("encrypted_content").and_then(Value::as_str) {
                if enc.len() > MAX_SIGNATURE_BYTES {
                    return Err(ProtocolError::InvalidRequest(format!(
                        "reasoning encrypted_content exceeds {MAX_SIGNATURE_BYTES} byte limit"
                    )));
                }
                let sig = vault.unseal(enc).unwrap_or(ReasoningSignature {
                    kind: ReasoningSignatureKind::OpenAiEncryptedReasoning,
                    data: enc.to_owned(),
                });
                if let Some(last) = messages.last_mut()
                    && last.role == CanonicalRole::Assistant
                {
                    last.reasoning_signatures.push(sig);
                } else {
                    messages.push(CanonicalMessage {
                        role: CanonicalRole::Assistant,
                        content: String::new(),
                        tool_calls: Vec::new(),
                        tool_result: None,
                        reasoning_signatures: vec![sig],
                        images: Vec::new(),
                    });
                }
            }
        }
        other => {
            return Err(ProtocolError::InvalidRequest(format!(
                "unsupported Responses input item type '{other}'"
            )));
        }
    }
    Ok(())
}

fn extract_input_content(
    raw: Option<&Value>,
) -> Result<(String, Vec<ImageAttachment>), ProtocolError> {
    match raw {
        None | Some(Value::Null) => Ok((String::new(), Vec::new())),
        Some(Value::String(s)) => Ok((s.clone(), Vec::new())),
        Some(Value::Array(parts)) => {
            let mut out = Vec::new();
            let mut images = Vec::new();
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("input_image") | Some("image_url") => {
                        let url = match part.get("image_url") {
                            Some(Value::String(s)) => s.as_str(),
                            Some(Value::Object(obj)) => {
                                obj.get("url").and_then(Value::as_str).ok_or_else(|| {
                                    ProtocolError::InvalidRequest(
                                        "Responses input_image object missing string url"
                                            .to_owned(),
                                    )
                                })?
                            }
                            _ => {
                                return Err(ProtocolError::InvalidRequest(
                                    "Responses input_image part missing image_url".to_owned(),
                                ));
                            }
                        };
                        images.push(
                            parse_image_data_uri(url).map_err(ProtocolError::InvalidRequest)?,
                        );
                    }
                    _ => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            out.push(text);
                        }
                    }
                }
            }
            Ok((out.join(""), images))
        }
        _ => Err(ProtocolError::InvalidRequest(
            "Responses message content must be a string or array of parts".to_owned(),
        )),
    }
}

fn parse_responses_tools(raw: Option<Vec<Value>>) -> Result<Vec<ToolDefinition>, ProtocolError> {
    let Some(items) = raw else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_TOOLS_PER_REQUEST {
        return Err(ProtocolError::InvalidRequest(format!(
            "Responses tools exceeds maximum of {MAX_TOOLS_PER_REQUEST}"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(ProtocolError::InvalidRequest(
                "Responses tools entries must be objects".to_owned(),
            ));
        };
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "function" {
            return Err(ProtocolError::InvalidRequest(format!(
                "unsupported Responses tool type '{kind}'"
            )));
        }
        let fn_source = obj
            .get("function")
            .and_then(Value::as_object)
            .unwrap_or(obj);
        let name = fn_source
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProtocolError::InvalidRequest("Responses function tool requires name".to_owned())
            })?;
        validate_tool_name(name).map_err(ProtocolError::InvalidRequest)?;
        let description = fn_source
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let input_schema = match fn_source.get("parameters") {
            None | Some(Value::Null) => json!({"type": "object", "properties": {}}),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "Responses function tool '{name}' parameters must be a JSON object"
                )));
            }
        };
        out.push(ToolDefinition {
            name: name.to_owned(),
            description,
            input_schema,
        });
    }
    Ok(out)
}

fn parse_responses_tool_choice(
    raw: Option<&Value>,
    tools: &[ToolDefinition],
) -> Result<ToolChoice, ProtocolError> {
    match raw {
        None | Some(Value::Null) => Ok(ToolChoice::Auto),
        Some(Value::String(s)) => match s.as_str() {
            "auto" => Ok(ToolChoice::Auto),
            "none" => Ok(ToolChoice::None),
            "required" => {
                if tools.is_empty() {
                    return Err(ProtocolError::InvalidRequest(
                        "tool_choice 'required' requires at least one tool".to_owned(),
                    ));
                }
                Ok(ToolChoice::Required)
            }
            other => Err(ProtocolError::InvalidRequest(format!(
                "unsupported Responses tool_choice '{other}'"
            ))),
        },
        Some(Value::Object(map)) => {
            if let Some(kind) = map.get("type").and_then(Value::as_str)
                && kind != "function"
            {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported Responses object tool_choice type '{kind}'"
                )));
            }
            let name = map
                .get("name")
                .or_else(|| {
                    map.get("function")
                        .and_then(Value::as_object)
                        .and_then(|f| f.get("name"))
                })
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "object tool_choice requires non-empty name".to_owned(),
                    )
                })?;
            if !tools.iter().any(|t| t.name == name) {
                return Err(ProtocolError::InvalidRequest(format!(
                    "tool_choice references unknown tool '{name}'"
                )));
            }
            Ok(ToolChoice::Tool(name.to_owned()))
        }
        _ => Err(ProtocolError::InvalidRequest(
            "invalid Responses tool_choice".to_owned(),
        )),
    }
}

fn parse_responses_text_format(raw_text: Option<&Value>) -> Result<OutputFormat, ProtocolError> {
    let Some(format) = raw_text.and_then(|t| t.get("format")) else {
        return Ok(OutputFormat::Text);
    };
    let kind = format.get("type").and_then(Value::as_str).unwrap_or("text");
    match kind {
        "text" => Ok(OutputFormat::Text),
        "json_object" => Ok(OutputFormat::JsonObject),
        "json_schema" => {
            let name = format
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("response")
                .to_owned();
            let schema = format
                .get("schema")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "text.format json_schema requires object schema".to_owned(),
                    )
                })?;
            let strict = format
                .get("strict")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(OutputFormat::JsonSchema {
                name,
                schema,
                strict,
            })
        }
        other => Err(ProtocolError::InvalidRequest(format!(
            "unsupported Responses text.format type '{other}'"
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn encode_responses_non_streaming(
    id: &str,
    model: &str,
    created_at: u64,
    text: String,
    tool_calls: Vec<ToolCall>,
    sealed_signatures: &[String],
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    let mut output = Vec::new();
    for (idx, handle) in sealed_signatures.iter().enumerate() {
        output.push(json!({
            "id": format!("rs_{idx}_{id}"),
            "type": "reasoning",
            "summary": [],
            "encrypted_content": handle,
            "status": "completed",
        }));
    }
    if !text.is_empty() || tool_calls.is_empty() {
        output.push(json!({
            "id": format!("msg_{id}"),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": text,
                "annotations": [],
            }],
        }));
    }
    for call in tool_calls {
        let args = serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".to_owned());
        output.push(json!({
            "id": format!("fc_{}", call.id),
            "type": "function_call",
            "status": "completed",
            "call_id": call.id,
            "name": call.name,
            "arguments": args,
        }));
    }

    let status = match stop_reason {
        StopReason::MaxTokens => "incomplete",
        _ => "completed",
    };

    json!({
        "id": id,
        "object": "response",
        "created_at": created_at,
        "status": status,
        "model": model,
        "output": output,
        "output_text": text,
        "usage": {
            "input_tokens": usage.input_tokens,
            "output_tokens": usage.output_tokens,
            "total_tokens": usage.input_tokens.saturating_add(usage.output_tokens),
        }
    })
}

/// SSE encoder for OpenAI `/v1/responses` (`event: response.*` framing).
pub struct OpenAiResponsesStreamEncoder {
    id: String,
    model: String,
    created_at: u64,
    text_buf: String,
    message_output_index: Option<usize>,
    next_output_index: usize,
    active_calls: BTreeMap<usize, (String, String, String, usize)>,
    sealed_signatures: Vec<String>,
    vault: Option<Arc<ReasoningVault>>,
    seq: u64,
    usage: Usage,
    finished: bool,
}

impl OpenAiResponsesStreamEncoder {
    pub fn new(id: String, model: String, created_at: u64) -> Self {
        Self {
            id,
            model,
            created_at,
            text_buf: String::new(),
            message_output_index: None,
            next_output_index: 0,
            active_calls: BTreeMap::new(),
            sealed_signatures: Vec::new(),
            vault: None,
            seq: 0,
            usage: Usage::default(),
            finished: false,
        }
    }

    pub fn with_vault(mut self, vault: Arc<ReasoningVault>) -> Self {
        self.vault = Some(vault);
        self
    }

    fn next_seq(&mut self) -> u64 {
        let current = self.seq;
        self.seq = self.seq.saturating_add(1);
        current
    }
}

impl SseEncoder for OpenAiResponsesStreamEncoder {
    fn start_frames(&mut self) -> Vec<String> {
        let base_resp = json!({
            "id": self.id,
            "object": "response",
            "created_at": self.created_at,
            "status": "in_progress",
            "model": self.model,
            "output": [],
        });
        let seq0 = self.next_seq();
        let seq1 = self.next_seq();
        vec![
            format_sse_event(
                "response.created",
                &json!({
                    "type": "response.created",
                    "sequence_number": seq0,
                    "response": base_resp,
                }),
            ),
            format_sse_event(
                "response.in_progress",
                &json!({
                    "type": "response.in_progress",
                    "sequence_number": seq1,
                    "response": base_resp,
                }),
            ),
        ]
    }

    fn encode_frame(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError> {
        if self.finished {
            return Ok(Vec::new());
        }
        let mut frames = Vec::new();
        match event {
            CanonicalEvent::BackendSelected(_) => {}
            CanonicalEvent::TextDelta(delta) => {
                let msg_out_idx = match self.message_output_index {
                    Some(idx) => idx,
                    None => {
                        let idx = self.next_output_index;
                        self.next_output_index += 1;
                        self.message_output_index = Some(idx);
                        let seq_item = self.next_seq();
                        frames.push(format_sse_event(
                            "response.output_item.added",
                            &json!({
                                "type": "response.output_item.added",
                                "sequence_number": seq_item,
                                "output_index": idx,
                                "item": {
                                    "id": format!("msg_{}", self.id),
                                    "type": "message",
                                    "status": "in_progress",
                                    "role": "assistant",
                                    "content": [],
                                }
                            }),
                        ));
                        let seq_part = self.next_seq();
                        frames.push(format_sse_event(
                            "response.content_part.added",
                            &json!({
                                "type": "response.content_part.added",
                                "sequence_number": seq_part,
                                "item_id": format!("msg_{}", self.id),
                                "output_index": idx,
                                "content_index": 0,
                                "part": { "type": "output_text", "text": "", "annotations": [] }
                            }),
                        ));
                        idx
                    }
                };
                self.text_buf.push_str(&delta);
                let seq_delta = self.next_seq();
                frames.push(format_sse_event(
                    "response.output_text.delta",
                    &json!({
                        "type": "response.output_text.delta",
                        "sequence_number": seq_delta,
                        "item_id": format!("msg_{}", self.id),
                        "output_index": msg_out_idx,
                        "content_index": 0,
                        "delta": delta,
                    }),
                ));
            }
            CanonicalEvent::ReasoningSignature(sig) => {
                let handle = match &self.vault {
                    Some(vault) => vault.seal(sig),
                    None => (!sig.data.is_empty()).then_some(sig.data),
                };
                if let Some(h) = handle {
                    let sig_idx = self.sealed_signatures.len();
                    self.sealed_signatures.push(h.clone());
                    let out_idx = self.next_output_index;
                    self.next_output_index += 1;
                    let item = json!({
                        "id": format!("rs_{sig_idx}_{}", self.id),
                        "type": "reasoning",
                        "summary": [],
                        "encrypted_content": h,
                        "status": "completed",
                    });
                    let seq_add = self.next_seq();
                    frames.push(format_sse_event(
                        "response.output_item.added",
                        &json!({
                            "type": "response.output_item.added",
                            "sequence_number": seq_add,
                            "output_index": out_idx,
                            "item": item,
                        }),
                    ));
                    let seq_done = self.next_seq();
                    frames.push(format_sse_event(
                        "response.output_item.done",
                        &json!({
                            "type": "response.output_item.done",
                            "sequence_number": seq_done,
                            "output_index": out_idx,
                            "item": item,
                        }),
                    ));
                }
            }
            CanonicalEvent::ToolCallStart { index, id, name } => {
                if !self.active_calls.contains_key(&index)
                    && self.active_calls.len() >= MAX_TOOL_CALLS_PER_TURN
                {
                    return Ok(Vec::new());
                }
                let out_idx = self.next_output_index;
                self.next_output_index += 1;
                self.active_calls
                    .insert(index, (id.clone(), name.clone(), String::new(), out_idx));
                let seq_add = self.next_seq();
                frames.push(format_sse_event(
                    "response.output_item.added",
                    &json!({
                        "type": "response.output_item.added",
                        "sequence_number": seq_add,
                        "output_index": out_idx,
                        "item": {
                            "id": format!("fc_{id}"),
                            "type": "function_call",
                            "status": "in_progress",
                            "call_id": id,
                            "name": name,
                            "arguments": "",
                        }
                    }),
                ));
            }
            CanonicalEvent::ToolCallDelta {
                index,
                arguments_json,
            } => {
                if let Some((call_id, _, buf, out_idx)) = self.active_calls.get_mut(&index) {
                    buf.push_str(&arguments_json);
                    let call_id = call_id.clone();
                    let out_idx = *out_idx;
                    let seq_delta = self.next_seq();
                    frames.push(format_sse_event(
                        "response.function_call_arguments.delta",
                        &json!({
                            "type": "response.function_call_arguments.delta",
                            "sequence_number": seq_delta,
                            "item_id": format!("fc_{call_id}"),
                            "output_index": out_idx,
                            "delta": arguments_json,
                        }),
                    ));
                }
            }
            CanonicalEvent::ToolCallEnd { index } => {
                if let Some((call_id, name, args, out_idx)) = self.active_calls.get(&index).cloned()
                {
                    let seq_args = self.next_seq();
                    frames.push(format_sse_event(
                        "response.function_call_arguments.done",
                        &json!({
                            "type": "response.function_call_arguments.done",
                            "sequence_number": seq_args,
                            "item_id": format!("fc_{call_id}"),
                            "output_index": out_idx,
                            "arguments": args,
                        }),
                    ));
                    let seq_done = self.next_seq();
                    frames.push(format_sse_event(
                        "response.output_item.done",
                        &json!({
                            "type": "response.output_item.done",
                            "sequence_number": seq_done,
                            "output_index": out_idx,
                            "item": {
                                "id": format!("fc_{call_id}"),
                                "type": "function_call",
                                "status": "completed",
                                "call_id": call_id,
                                "name": name,
                                "arguments": args,
                            }
                        }),
                    ));
                }
            }
            CanonicalEvent::Usage(u) => {
                self.usage = u;
            }
            CanonicalEvent::Done { stop_reason } => {
                frames.extend(self.build_completion_frames(stop_reason));
            }
        }
        Ok(frames)
    }

    fn error_frames(&mut self, message: &str) -> Vec<String> {
        self.finished = true;
        let seq = self.next_seq();
        vec![format_sse_event(
            "response.failed",
            &json!({
                "type": "response.failed",
                "sequence_number": seq,
                "response": {
                    "id": self.id,
                    "object": "response",
                    "status": "failed",
                    "error": { "message": message },
                }
            }),
        )]
    }

    fn finish_frames(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.build_completion_frames(StopReason::EndTurn)
    }
}

impl OpenAiResponsesStreamEncoder {
    fn build_completion_frames(&mut self, stop_reason: StopReason) -> Vec<String> {
        self.finished = true;
        let mut frames = Vec::new();
        if let Some(msg_out_idx) = self.message_output_index {
            let seq_text = self.next_seq();
            frames.push(format_sse_event(
                "response.output_text.done",
                &json!({
                    "type": "response.output_text.done",
                    "sequence_number": seq_text,
                    "item_id": format!("msg_{}", self.id),
                    "output_index": msg_out_idx,
                    "content_index": 0,
                    "text": self.text_buf,
                }),
            ));
            let seq_part = self.next_seq();
            frames.push(format_sse_event(
                "response.content_part.done",
                &json!({
                    "type": "response.content_part.done",
                    "sequence_number": seq_part,
                    "item_id": format!("msg_{}", self.id),
                    "output_index": msg_out_idx,
                    "content_index": 0,
                    "part": {
                        "type": "output_text",
                        "text": self.text_buf,
                        "annotations": [],
                    }
                }),
            ));
            let seq_item = self.next_seq();
            frames.push(format_sse_event(
                "response.output_item.done",
                &json!({
                    "type": "response.output_item.done",
                    "sequence_number": seq_item,
                    "output_index": msg_out_idx,
                    "item": {
                        "id": format!("msg_{}", self.id),
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": self.text_buf,
                            "annotations": [],
                        }],
                    }
                }),
            ));
        }
        let tool_calls: Vec<ToolCall> = self
            .active_calls
            .values()
            .filter(|(id, name, _, _)| !id.is_empty() && !name.is_empty())
            .map(|(id, name, args, _)| ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: serde_json::from_str(args).unwrap_or_else(|_| Value::Object(Map::new())),
            })
            .collect();
        let response_obj = encode_responses_non_streaming(
            &self.id,
            &self.model,
            self.created_at,
            self.text_buf.clone(),
            tool_calls,
            &self.sealed_signatures,
            self.usage,
            stop_reason,
        );
        let terminal_event = if stop_reason == StopReason::MaxTokens {
            "response.incomplete"
        } else {
            "response.completed"
        };
        let seq_done = self.next_seq();
        frames.push(format_sse_event(
            terminal_event,
            &json!({
                "type": terminal_event,
                "sequence_number": seq_done,
                "response": response_obj,
            }),
        ));
        frames
    }
}
