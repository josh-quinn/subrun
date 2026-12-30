use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::domain::{
    CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, ImageAttachment,
    MAX_IMAGES_PER_REQUEST, OutputFormat, ReasoningSignature, ReasoningSignatureKind, StopReason,
    StreamTransitionError, ToolCall, ToolChoice, ToolDefinition, ToolResult, Usage,
    validate_image_attachment, validate_tool_name,
};
use crate::protocol::ProtocolError;
use crate::protocol::reasoning_vault::{MAX_SIGNATURE_BYTES, ReasoningVault};
use crate::protocol::sse::{SseEncoder, format_sse_data};

const MAX_CONTENTS_PER_REQUEST: usize = 512;
const MAX_TOOLS_PER_REQUEST: usize = 256;
const MAX_TOOL_CALLS_PER_TURN: usize = 128;

/// Parsed Gemini model + streaming mode from `/v1beta/models/{model}:{action}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiActionRoute {
    pub model: String,
    pub stream: bool,
}

/// Parses `{model}:generateContent` or `{model}:streamGenerateContent`.
pub fn parse_gemini_model_action(raw: &str) -> Result<GeminiActionRoute, ProtocolError> {
    let trimmed = raw.trim().trim_start_matches('/');
    let (model, action) = trimmed.rsplit_once(':').ok_or_else(|| {
        ProtocolError::InvalidRequest(format!(
            "invalid Gemini model action '{raw}' (expected {{model}}:generateContent or :streamGenerateContent)"
        ))
    })?;
    if model.trim().is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "Gemini model name must not be empty".to_owned(),
        ));
    }
    let stream = match action {
        "generateContent" => false,
        "streamGenerateContent" => true,
        other => {
            return Err(ProtocolError::InvalidRequest(format!(
                "unsupported Gemini action ':{other}'"
            )));
        }
    };
    Ok(GeminiActionRoute {
        model: model.to_owned(),
        stream,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGeminiRequest {
    #[serde(default)]
    contents: Vec<Value>,
    #[serde(default, alias = "system_instruction")]
    system_instruction: Option<Value>,
    #[serde(default)]
    tools: Option<Vec<Value>>,
    #[serde(default, alias = "tool_config")]
    tool_config: Option<Value>,
    #[serde(default, alias = "generation_config")]
    generation_config: Option<Value>,
}

/// Parses a Google Gemini `generateContent` / `streamGenerateContent` JSON request into [`CanonicalRequest`].
pub fn parse_gemini_request(
    model: &str,
    stream: bool,
    body: &[u8],
    vault: &ReasoningVault,
) -> Result<CanonicalRequest, ProtocolError> {
    let raw: RawGeminiRequest = serde_json::from_slice(body)?;
    if raw.contents.is_empty() {
        return Err(ProtocolError::InvalidRequest(
            "Gemini contents array must not be empty".to_owned(),
        ));
    }
    if raw.contents.len() > MAX_CONTENTS_PER_REQUEST {
        return Err(ProtocolError::InvalidRequest(format!(
            "Gemini contents exceeds maximum of {MAX_CONTENTS_PER_REQUEST}"
        )));
    }

    let system = extract_gemini_system(raw.system_instruction.as_ref());
    let tools = parse_gemini_tools(raw.tools)?;
    let tool_choice = parse_gemini_tool_choice(raw.tool_config.as_ref(), &tools)?;
    let (max_tokens, output_format) =
        parse_gemini_generation_config(raw.generation_config.as_ref())?;

    let mut messages = Vec::new();
    let mut call_counter = 0usize;
    let mut pending_call_ids: VecDeque<(String, String)> = VecDeque::new();
    let mut total_images = 0usize;
    for content in &raw.contents {
        let Some(obj) = content.as_object() else {
            return Err(ProtocolError::InvalidRequest(
                "Gemini contents entries must be objects".to_owned(),
            ));
        };
        let role_raw = obj.get("role").and_then(Value::as_str).unwrap_or("user");
        let role = match role_raw {
            "user" | "function" => CanonicalRole::User,
            "model" | "assistant" => CanonicalRole::Assistant,
            other => {
                return Err(ProtocolError::InvalidRequest(format!(
                    "unsupported Gemini content role '{other}'"
                )));
            }
        };
        let parts = obj.get("parts").and_then(Value::as_array).ok_or_else(|| {
            ProtocolError::InvalidRequest("Gemini content entry requires parts array".to_owned())
        })?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        let mut tool_results = Vec::new();
        let mut signatures = Vec::new();
        let mut images: Vec<ImageAttachment> = Vec::new();

        for part in parts {
            let is_thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !is_thought && let Some(t) = part.get("text").and_then(Value::as_str) {
                text_parts.push(t.to_owned());
            }
            if part.get("fileData").is_some() || part.get("file_data").is_some() {
                return Err(ProtocolError::InvalidRequest(
                    "remote Gemini fileData URIs are not allowed; use inlineData base64 images"
                        .to_owned(),
                ));
            }
            if let Some(inline) = part
                .get("inlineData")
                .or_else(|| part.get("inline_data"))
                .and_then(Value::as_object)
            {
                let mime = inline
                    .get("mimeType")
                    .or_else(|| inline.get("mime_type"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::InvalidRequest(
                            "Gemini inlineData missing mimeType".to_owned(),
                        )
                    })?;
                let data = inline.get("data").and_then(Value::as_str).ok_or_else(|| {
                    ProtocolError::InvalidRequest("Gemini inlineData missing data".to_owned())
                })?;
                let img =
                    validate_image_attachment(mime, data).map_err(ProtocolError::InvalidRequest)?;
                total_images += 1;
                if total_images > MAX_IMAGES_PER_REQUEST {
                    return Err(ProtocolError::InvalidRequest(format!(
                        "request exceeds maximum of {MAX_IMAGES_PER_REQUEST} images"
                    )));
                }
                images.push(img);
            }
            if let Some(sig_raw) = part
                .get("thoughtSignature")
                .or_else(|| part.get("thought_signature"))
                .and_then(Value::as_str)
            {
                if sig_raw.len() > MAX_SIGNATURE_BYTES {
                    return Err(ProtocolError::InvalidRequest(format!(
                        "Gemini thoughtSignature exceeds {MAX_SIGNATURE_BYTES} byte limit"
                    )));
                }
                let sig = vault.unseal(sig_raw).unwrap_or(ReasoningSignature {
                    kind: ReasoningSignatureKind::GeminiThoughtSignature,
                    data: sig_raw.to_owned(),
                });
                signatures.push(sig);
            }
            if let Some(fc) = part
                .get("functionCall")
                .or_else(|| part.get("function_call"))
                .and_then(Value::as_object)
            {
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        ProtocolError::InvalidRequest(
                            "Gemini functionCall requires non-empty name".to_owned(),
                        )
                    })?;
                let id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        call_counter += 1;
                        format!("gemini_call_{call_counter}_{name}")
                    });
                let arguments = fc
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                pending_call_ids.push_back((name.to_owned(), id.clone()));
                tool_calls.push(ToolCall {
                    id,
                    name: name.to_owned(),
                    arguments,
                });
            }
            if let Some(fr) = part
                .get("functionResponse")
                .or_else(|| part.get("function_response"))
                .and_then(Value::as_object)
            {
                let name = fr.get("name").and_then(Value::as_str).unwrap_or("function");
                let call_id = fr
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        pending_call_ids
                            .iter()
                            .position(|(fn_name, _)| fn_name == name)
                            .and_then(|pos| pending_call_ids.remove(pos))
                            .map(|(_, id)| id)
                    })
                    .unwrap_or_else(|| name.to_owned());
                let resp_val = fr.get("response").cloned().unwrap_or(Value::Null);
                let content_str = match resp_val {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                tool_results.push(ToolResult {
                    tool_call_id: call_id,
                    content: content_str,
                    is_error: false,
                });
            }
        }

        if !tool_results.is_empty() {
            for tr in tool_results {
                messages.push(CanonicalMessage {
                    role: CanonicalRole::Tool,
                    content: tr.content.clone(),
                    tool_calls: Vec::new(),
                    tool_result: Some(tr),
                    reasoning_signatures: Vec::new(),
                    images: Vec::new(),
                });
            }
            if !text_parts.is_empty() || !images.is_empty() || !signatures.is_empty() {
                messages.push(CanonicalMessage {
                    role,
                    content: text_parts.join("\n"),
                    tool_calls: Vec::new(),
                    tool_result: None,
                    reasoning_signatures: signatures,
                    images,
                });
            }
        } else {
            messages.push(CanonicalMessage {
                role,
                content: text_parts.join(""),
                tool_calls,
                tool_result: None,
                reasoning_signatures: signatures,
                images,
            });
        }
    }

    Ok(CanonicalRequest {
        model: model.to_owned(),
        system,
        messages,
        stream,
        max_tokens,
        tools,
        tool_choice,
        output_format,
    })
}

fn extract_gemini_system(raw: Option<&Value>) -> Option<String> {
    let val = raw?;
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    let parts = val.get("parts")?.as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join("\n"))
    }
}

fn parse_gemini_tools(raw: Option<Vec<Value>>) -> Result<Vec<ToolDefinition>, ProtocolError> {
    let Some(items) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in items {
        let Some(decls) = item
            .get("functionDeclarations")
            .or_else(|| item.get("function_declarations"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for decl in decls {
            let name = decl
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidRequest(
                        "Gemini functionDeclaration requires non-empty name".to_owned(),
                    )
                })?;
            validate_tool_name(name).map_err(ProtocolError::InvalidRequest)?;
            if out.len() >= MAX_TOOLS_PER_REQUEST {
                return Err(ProtocolError::InvalidRequest(format!(
                    "Gemini tools exceeds maximum of {MAX_TOOLS_PER_REQUEST}"
                )));
            }
            let description = decl
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let input_schema = decl
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            out.push(ToolDefinition {
                name: name.to_owned(),
                description,
                input_schema,
            });
        }
    }
    Ok(out)
}

fn parse_gemini_tool_choice(
    raw: Option<&Value>,
    tools: &[ToolDefinition],
) -> Result<ToolChoice, ProtocolError> {
    let Some(cfg) = raw.and_then(|v| {
        v.get("functionCallingConfig")
            .or_else(|| v.get("function_calling_config"))
    }) else {
        return Ok(ToolChoice::Auto);
    };
    let mode = cfg.get("mode").and_then(Value::as_str).unwrap_or("AUTO");
    match mode.to_ascii_uppercase().as_str() {
        "AUTO" => Ok(ToolChoice::Auto),
        "NONE" => Ok(ToolChoice::None),
        "ANY" => {
            if let Some(allowed) = cfg
                .get("allowedFunctionNames")
                .or_else(|| cfg.get("allowed_function_names"))
                .and_then(Value::as_array)
                && allowed.len() == 1
                && let Some(name) = allowed[0].as_str()
            {
                if !tools.iter().any(|t| t.name == name) {
                    return Err(ProtocolError::InvalidRequest(format!(
                        "Gemini allowedFunctionNames references unknown tool '{name}'"
                    )));
                }
                return Ok(ToolChoice::Tool(name.to_owned()));
            }
            if tools.is_empty() {
                return Err(ProtocolError::InvalidRequest(
                    "Gemini functionCallingConfig mode ANY requires at least one tool".to_owned(),
                ));
            }
            Ok(ToolChoice::Required)
        }
        other => Err(ProtocolError::InvalidRequest(format!(
            "unsupported Gemini functionCallingConfig mode '{other}'"
        ))),
    }
}

fn parse_gemini_generation_config(
    raw: Option<&Value>,
) -> Result<(Option<u32>, OutputFormat), ProtocolError> {
    let Some(cfg) = raw else {
        return Ok((None, OutputFormat::Text));
    };
    let max_tokens = cfg
        .get("maxOutputTokens")
        .or_else(|| cfg.get("max_output_tokens"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let mime = cfg
        .get("responseMimeType")
        .or_else(|| cfg.get("response_mime_type"))
        .and_then(Value::as_str);
    let schema = cfg
        .get("responseSchema")
        .or_else(|| cfg.get("response_schema"))
        .cloned();

    let output_format = if let Some(schema_val) = schema {
        OutputFormat::JsonSchema {
            name: "gemini_response".to_owned(),
            schema: schema_val,
            strict: true,
        }
    } else if mime == Some("application/json") {
        OutputFormat::JsonObject
    } else {
        OutputFormat::Text
    };
    Ok((max_tokens, output_format))
}

pub fn encode_gemini_non_streaming(
    model: &str,
    text: String,
    tool_calls: Vec<ToolCall>,
    sealed_signatures: &[String],
    usage: Usage,
    stop_reason: StopReason,
) -> Value {
    let mut parts = Vec::new();
    let mut sig_iter = sealed_signatures.iter();
    if !text.is_empty() || (tool_calls.is_empty() && sealed_signatures.is_empty()) {
        let mut p = json!({ "text": text });
        if let Some(sig) = sig_iter.next()
            && let Some(obj) = p.as_object_mut()
        {
            obj.insert("thoughtSignature".to_owned(), Value::String(sig.clone()));
        }
        parts.push(p);
    }
    for call in tool_calls {
        let mut p = json!({
            "functionCall": {
                "name": call.name,
                "args": call.arguments,
            }
        });
        if let Some(sig) = sig_iter.next()
            && let Some(obj) = p.as_object_mut()
        {
            obj.insert("thoughtSignature".to_owned(), Value::String(sig.clone()));
        }
        parts.push(p);
    }
    for extra_sig in sig_iter {
        parts.push(json!({
            "text": "",
            "thoughtSignature": extra_sig,
        }));
    }

    let finish_reason = match stop_reason {
        StopReason::MaxTokens => "MAX_TOKENS",
        _ => "STOP",
    };

    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": finish_reason,
            "index": 0,
        }],
        "usageMetadata": {
            "promptTokenCount": usage.input_tokens,
            "candidatesTokenCount": usage.output_tokens,
            "totalTokenCount": usage.input_tokens.saturating_add(usage.output_tokens),
        },
        "modelVersion": model,
    })
}

/// Streaming encoder for Google Gemini `:streamGenerateContent` (both `?alt=sse` and JSON array).
pub struct GeminiStreamEncoder {
    model: String,
    pending_calls: BTreeMap<usize, (String, String, bool)>,
    pending_sig: Option<String>,
    vault: Option<Arc<ReasoningVault>>,
    sse_mode: bool,
    emitted_any_chunk: bool,
    usage: Usage,
    finished: bool,
}

impl GeminiStreamEncoder {
    pub fn new(model: String) -> Self {
        Self {
            model,
            pending_calls: BTreeMap::new(),
            pending_sig: None,
            vault: None,
            sse_mode: true,
            emitted_any_chunk: false,
            usage: Usage::default(),
            finished: false,
        }
    }

    pub fn with_vault(mut self, vault: Arc<ReasoningVault>) -> Self {
        self.vault = Some(vault);
        self
    }

    pub fn with_sse_mode(mut self, sse_mode: bool) -> Self {
        self.sse_mode = sse_mode;
        self
    }

    fn format_chunk(&mut self, payload: &Value) -> String {
        if self.sse_mode {
            format_sse_data(payload)
        } else {
            let prefix = if self.emitted_any_chunk { ",\n" } else { "\n" };
            self.emitted_any_chunk = true;
            format!("{prefix}{payload}")
        }
    }

    fn flush_pending_calls(&mut self) -> Vec<String> {
        let mut frames = Vec::new();
        let pending = std::mem::take(&mut self.pending_calls);
        for (_, (name, raw_args, emitted)) in pending {
            if emitted || name.is_empty() {
                continue;
            }
            let args: Value =
                serde_json::from_str(&raw_args).unwrap_or_else(|_| Value::Object(Map::new()));
            let mut part = json!({
                "functionCall": {
                    "name": name,
                    "args": args,
                }
            });
            if let Some(sig) = self.pending_sig.take()
                && let Some(obj) = part.as_object_mut()
            {
                obj.insert("thoughtSignature".to_owned(), Value::String(sig));
            }
            frames.push(self.format_chunk(&json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [part],
                    },
                    "index": 0,
                }],
                "modelVersion": self.model,
            })));
        }
        frames
    }

    fn emit_terminal(&mut self, finish_reason: &str) -> Vec<String> {
        self.finished = true;
        let mut frames = self.flush_pending_calls();
        let mut parts = Vec::new();
        if let Some(sig) = self.pending_sig.take() {
            parts.push(json!({
                "text": "",
                "thoughtSignature": sig,
            }));
        }
        frames.push(self.format_chunk(&json!({
            "candidates": [{
                "content": { "role": "model", "parts": parts },
                "finishReason": finish_reason,
                "index": 0,
            }],
            "usageMetadata": {
                "promptTokenCount": self.usage.input_tokens,
                "candidatesTokenCount": self.usage.output_tokens,
                "totalTokenCount": self.usage.input_tokens.saturating_add(self.usage.output_tokens),
            },
            "modelVersion": self.model,
        })));
        if !self.sse_mode {
            frames.push("\n]\n".to_owned());
        }
        frames
    }
}

impl SseEncoder for GeminiStreamEncoder {
    fn start_frames(&mut self) -> Vec<String> {
        if self.sse_mode {
            Vec::new()
        } else {
            vec!["[".to_owned()]
        }
    }

    fn encode_frame(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError> {
        if self.finished {
            return Ok(Vec::new());
        }
        match event {
            CanonicalEvent::BackendSelected(_) => Ok(Vec::new()),
            CanonicalEvent::TextDelta(delta) => {
                let mut part = json!({ "text": delta });
                if let Some(sig) = self.pending_sig.take()
                    && let Some(obj) = part.as_object_mut()
                {
                    obj.insert("thoughtSignature".to_owned(), Value::String(sig));
                }
                Ok(vec![self.format_chunk(&json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [part],
                        },
                        "index": 0,
                    }],
                    "modelVersion": self.model,
                }))])
            }
            CanonicalEvent::ReasoningSignature(sig) => {
                let handle = match &self.vault {
                    Some(vault) => vault.seal(sig),
                    None => (!sig.data.is_empty()).then_some(sig.data),
                };
                if let Some(h) = handle
                    && let Some(prev) = self.pending_sig.replace(h)
                {
                    return Ok(vec![self.format_chunk(&json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "text": "", "thoughtSignature": prev }],
                            },
                            "index": 0,
                        }],
                        "modelVersion": self.model,
                    }))]);
                }
                Ok(Vec::new())
            }
            CanonicalEvent::ToolCallStart { index, name, .. } => {
                if !self.pending_calls.contains_key(&index)
                    && self.pending_calls.len() >= MAX_TOOL_CALLS_PER_TURN
                {
                    return Ok(Vec::new());
                }
                self.pending_calls
                    .insert(index, (name, String::new(), false));
                Ok(Vec::new())
            }
            CanonicalEvent::ToolCallDelta {
                index,
                arguments_json,
            } => {
                if let Some((_, buf, _)) = self.pending_calls.get_mut(&index) {
                    buf.push_str(&arguments_json);
                }
                Ok(Vec::new())
            }
            CanonicalEvent::ToolCallEnd { index } => {
                if let Some((name, raw_args, emitted)) = self.pending_calls.get_mut(&index)
                    && !*emitted
                {
                    *emitted = true;
                    let name = name.clone();
                    let args: Value = serde_json::from_str(raw_args)
                        .unwrap_or_else(|_| Value::Object(Map::new()));
                    let mut part = json!({
                        "functionCall": {
                            "name": name,
                            "args": args,
                        }
                    });
                    if let Some(sig) = self.pending_sig.take()
                        && let Some(obj) = part.as_object_mut()
                    {
                        obj.insert("thoughtSignature".to_owned(), Value::String(sig));
                    }
                    return Ok(vec![self.format_chunk(&json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [part],
                            },
                            "index": 0,
                        }],
                        "modelVersion": self.model,
                    }))]);
                }
                Ok(Vec::new())
            }
            CanonicalEvent::Usage(u) => {
                self.usage = u;
                Ok(Vec::new())
            }
            CanonicalEvent::Done { stop_reason } => {
                let finish_reason = match stop_reason {
                    StopReason::MaxTokens => "MAX_TOKENS",
                    _ => "STOP",
                };
                Ok(self.emit_terminal(finish_reason))
            }
        }
    }

    fn error_frames(&mut self, message: &str) -> Vec<String> {
        self.finished = true;
        let mut frames = vec![self.format_chunk(&json!({
            "error": {
                "code": 502,
                "message": message,
                "status": "INTERNAL",
            }
        }))];
        if !self.sse_mode {
            frames.push("\n]\n".to_owned());
        }
        frames
    }

    fn finish_frames(&mut self) -> Vec<String> {
        if self.finished {
            return Vec::new();
        }
        self.emit_terminal("STOP")
    }
}
