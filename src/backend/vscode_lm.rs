use std::collections::BTreeSet;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::backend::{Backend, append_system_section};
use crate::bridge::xml::{XmlToolCallParser, build_xml_tool_prompt};
use crate::config::validate_loopback_url;
use crate::domain::{
    BackendError, CanonicalEvent, CanonicalRequest, CanonicalRole, OutputFormat, StopReason,
    ToolBridgeMode, ToolChoice, Usage,
};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Builds the OpenAI-compatible JSON request body sent to a local VS Code LM bridge.
pub fn build_request_body(req: &CanonicalRequest, tool_bridge: ToolBridgeMode) -> Value {
    let effective_tools = req.effective_tools();
    let use_xml_bridge = tool_bridge == ToolBridgeMode::Xml && !effective_tools.is_empty();

    let mut system_text = req.system.clone();
    if use_xml_bridge {
        let xml_prompt = build_xml_tool_prompt(&effective_tools, &req.tool_choice);
        if !xml_prompt.is_empty() {
            system_text = Some(append_system_section(system_text.as_deref(), &xml_prompt));
        }
    }

    let mut messages = Vec::with_capacity(req.messages.len() + 1);
    if let Some(sys) = system_text.as_deref().filter(|s| !s.trim().is_empty()) {
        messages.push(json!({ "role": "system", "content": sys }));
    }
    for msg in &req.messages {
        match msg.role {
            CanonicalRole::Assistant if !msg.tool_calls.is_empty() && !use_xml_bridge => {
                let tool_calls: Vec<Value> = msg
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        let args = serde_json::to_string(&tc.arguments)
                            .unwrap_or_else(|_| "{}".to_owned());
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
                let content = if msg.content.is_empty() {
                    Value::Null
                } else {
                    json!(msg.content)
                };
                messages.push(json!({
                    "role": "assistant",
                    "content": content,
                    "tool_calls": tool_calls,
                }));
            }
            CanonicalRole::Assistant if !msg.tool_calls.is_empty() && use_xml_bridge => {
                let mut parts = Vec::new();
                if !msg.content.is_empty() {
                    parts.push(msg.content.clone());
                }
                for tc in &msg.tool_calls {
                    let args =
                        serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_owned());
                    parts.push(format!(
                        "<tool_call>{{\"name\":{},\"arguments\":{}}}</tool_call>",
                        serde_json::to_string(&tc.name).unwrap_or_else(|_| "\"\"".to_owned()),
                        args
                    ));
                }
                messages.push(json!({
                    "role": "assistant",
                    "content": parts.join("\n"),
                }));
            }
            CanonicalRole::Tool if !use_xml_bridge => {
                if let Some(tr) = &msg.tool_result {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": tr.tool_call_id,
                        "content": tr.content,
                    }));
                } else {
                    messages.push(json!({ "role": "tool", "content": msg.content }));
                }
            }
            CanonicalRole::Tool => {
                let text = if let Some(tr) = &msg.tool_result {
                    let err_flag = if tr.is_error { " error=true" } else { "" };
                    format!(
                        "[Tool result id={}{err_flag}] {}",
                        tr.tool_call_id, tr.content
                    )
                } else {
                    format!("[Tool result] {}", msg.content)
                };
                messages.push(json!({ "role": "user", "content": text }));
            }
            role => {
                let role_str = match role {
                    CanonicalRole::System => "system",
                    CanonicalRole::User => "user",
                    CanonicalRole::Assistant => "assistant",
                    CanonicalRole::Tool => "tool",
                };
                if msg.images.is_empty() {
                    messages.push(json!({ "role": role_str, "content": msg.content }));
                } else {
                    let mut parts = Vec::with_capacity(msg.images.len() + 1);
                    if !msg.content.is_empty() {
                        parts.push(json!({ "type": "text", "text": msg.content }));
                    }
                    for img in &msg.images {
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:{};base64,{}", img.media_type, img.data_base64)
                            }
                        }));
                    }
                    messages.push(json!({ "role": role_str, "content": parts }));
                }
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
    });
    if let Some(max_tokens) = req.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }

    if !use_xml_bridge && !effective_tools.is_empty() {
        let tools_json: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut func = Map::new();
                func.insert("name".to_owned(), json!(t.name));
                if let Some(desc) = &t.description {
                    func.insert("description".to_owned(), json!(desc));
                }
                func.insert("parameters".to_owned(), t.input_schema.clone());
                json!({
                    "type": "function",
                    "function": Value::Object(func),
                })
            })
            .collect();
        body["tools"] = Value::Array(tools_json);
        body["tool_choice"] = match &req.tool_choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::Required => json!("required"),
            ToolChoice::Tool(name) => json!({
                "type": "function",
                "function": { "name": name }
            }),
            ToolChoice::None => json!("none"),
        };
    }

    match &req.output_format {
        OutputFormat::Text => {}
        OutputFormat::JsonObject => {
            body["response_format"] = json!({ "type": "json_object" });
        }
        OutputFormat::JsonSchema {
            name,
            schema,
            strict,
        } => {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {
                    "name": name,
                    "schema": schema,
                    "strict": strict,
                }
            });
        }
    }

    body
}

/// Forwards canonical requests to a local OpenAI-compatible VS Code LM bridge.
#[derive(Clone)]
pub struct VscodeLmBackend {
    endpoint_url: String,
    bearer_token: Option<String>,
    client: reqwest::Client,
    tool_bridge: ToolBridgeMode,
}

impl VscodeLmBackend {
    pub fn new(endpoint_url: impl Into<String>) -> Result<Self, BackendError> {
        let endpoint_url = endpoint_url.into();
        validate_loopback_url(&endpoint_url)
            .map_err(|e| BackendError::InvalidRequest(e.to_string()))?;
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(10));
        // Pin `localhost` directly to 127.0.0.1 to prevent DNS rebinding off-host.
        if let Some(port) = extract_localhost_port(&endpoint_url) {
            builder = builder.resolve(
                "localhost",
                std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            );
        }
        let client = builder
            .build()
            .map_err(|e| BackendError::Other(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            endpoint_url,
            bearer_token: None,
            client,
            tool_bridge: ToolBridgeMode::Auto,
        })
    }

    pub fn with_bearer_token(mut self, token: Option<String>) -> Self {
        self.bearer_token = token.and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });
        self
    }

    pub fn with_tool_bridge(mut self, tool_bridge: ToolBridgeMode) -> Self {
        self.tool_bridge = tool_bridge;
        self
    }

    pub fn tool_bridge(&self) -> ToolBridgeMode {
        self.tool_bridge
    }
}

impl Backend for VscodeLmBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let use_xml_bridge =
            self.tool_bridge == ToolBridgeMode::Xml && !req.effective_tools().is_empty();
        let allowed_tool_names: Vec<String> = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.clone())
            .collect();
        let body = build_request_body(&req, self.tool_bridge);
        let mut request = self.client.post(&self.endpoint_url).json(&body);
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token);
        }
        let resp = request
            .send()
            .await
            .map_err(|_| BackendError::Other("vscode-lm bridge request failed".to_owned()))?;

        let status = resp.status();
        if !status.is_success() {
            let mut err_bytes = Vec::new();
            let mut err_stream = resp.bytes_stream();
            while let Some(Ok(chunk)) = err_stream.next().await {
                let remaining = 4096usize.saturating_sub(err_bytes.len());
                if remaining == 0 {
                    break;
                }
                err_bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            }
            let body_text = String::from_utf8_lossy(&err_bytes).into_owned();
            return Err(BackendError::UpstreamStatus {
                status: status.as_u16(),
                body: body_text,
            });
        }

        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"));

        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        if !is_sse {
            let text_body = resp
                .text()
                .await
                .map_err(|e| BackendError::Other(format!("failed reading bridge body: {e}")))?;
            tokio::spawn(async move {
                let mut xml_parser = use_xml_bridge
                    .then(|| XmlToolCallParser::new().with_allowed_tools(allowed_tool_names));
                match parse_openai_json_body(&text_body) {
                    Ok(events) => {
                        for event in events {
                            if !forward_with_xml(&tx, event, xml_parser.as_mut()).await {
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                    }
                }
            });
            return Ok(rx);
        }

        let mut byte_stream = resp.bytes_stream();
        tokio::spawn(async move {
            let mut raw_buf: Vec<u8> = Vec::new();
            let mut saw_done = false;
            let mut parser = OpenAiSseParser::default();
            let mut xml_parser = use_xml_bridge
                .then(|| XmlToolCallParser::new().with_allowed_tools(allowed_tool_names));

            while let Some(chunk_res) = byte_stream.next().await {
                let chunk = match chunk_res {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx
                            .send(Err(BackendError::Other(format!(
                                "vscode-lm stream read error: {e}"
                            ))))
                            .await;
                        return;
                    }
                };
                raw_buf.extend_from_slice(&chunk);

                while let Some(newline_idx) = raw_buf.iter().position(|&b| b == b'\n') {
                    let mut line_bytes = raw_buf.drain(..=newline_idx).collect::<Vec<u8>>();
                    line_bytes.pop(); // drop '\n'
                    if line_bytes.last() == Some(&b'\r') {
                        line_bytes.pop();
                    }
                    let line = String::from_utf8_lossy(&line_bytes);

                    match parser.parse_line(&line) {
                        Ok(events) => {
                            for event in events {
                                if saw_done {
                                    continue;
                                }
                                if matches!(event, CanonicalEvent::Done { .. }) {
                                    saw_done = true;
                                }
                                if !forward_with_xml(&tx, event, xml_parser.as_mut()).await {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    }
                }
            }

            if !raw_buf.is_empty() && !saw_done {
                if raw_buf.last() == Some(&b'\r') {
                    raw_buf.pop();
                }
                let line = String::from_utf8_lossy(&raw_buf);
                match parser.parse_line(&line) {
                    Ok(events) => {
                        for event in events {
                            if saw_done {
                                continue;
                            }
                            if matches!(event, CanonicalEvent::Done { .. }) {
                                saw_done = true;
                            }
                            if !forward_with_xml(&tx, event, xml_parser.as_mut()).await {
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                }
            }

            if !saw_done {
                for event in parser.finish() {
                    if !forward_with_xml(&tx, event, xml_parser.as_mut()).await {
                        return;
                    }
                }
            }
        });

        Ok(rx)
    }
}

async fn forward_with_xml(
    tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
    event: CanonicalEvent,
    xml_parser: Option<&mut XmlToolCallParser>,
) -> bool {
    let Some(xp) = xml_parser else {
        return tx.send(Ok(event)).await.is_ok();
    };

    match event {
        CanonicalEvent::TextDelta(text) => match xp.push(&text) {
            Ok(events) => {
                for ev in events {
                    if tx.send(Ok(ev)).await.is_err() {
                        return false;
                    }
                }
                true
            }
            Err(err) => {
                let _ = tx.send(Err(err)).await;
                false
            }
        },
        CanonicalEvent::Done { mut stop_reason } => {
            match xp.finish() {
                Ok(events) => {
                    for ev in events {
                        if tx.send(Ok(ev)).await.is_err() {
                            return false;
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return false;
                }
            }
            if xp.emitted_tool_calls() > 0 && stop_reason == StopReason::EndTurn {
                stop_reason = StopReason::ToolUse;
            }
            tx.send(Ok(CanonicalEvent::Done { stop_reason }))
                .await
                .is_ok()
        }
        other => tx.send(Ok(other)).await.is_ok(),
    }
}

fn parse_openai_json_body(raw: &str) -> Result<Vec<CanonicalEvent>, BackendError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| BackendError::Protocol(format!("invalid vscode-lm JSON response: {e}")))?;
    let mut events = Vec::new();
    let message = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"));
    if let Some(text) = message
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        && !text.is_empty()
    {
        events.push(CanonicalEvent::TextDelta(text.to_owned()));
    }
    if let Some(tool_calls) = message
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
    {
        for (index, tc) in tool_calls.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
            let func = tc.get("function");
            let name = func
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let arguments_json = match func.and_then(|f| f.get("arguments")) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_owned()),
                None => "{}".to_owned(),
            };
            events.push(CanonicalEvent::ToolCallStart { index, id, name });
            events.push(CanonicalEvent::ToolCallDelta {
                index,
                arguments_json,
            });
            events.push(CanonicalEvent::ToolCallEnd { index });
        }
    }
    if let Some(u) = val.get("usage") {
        events.push(CanonicalEvent::Usage(parse_openai_usage(u)));
    }
    let stop_reason = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        .map(map_openai_finish_reason)
        .unwrap_or(StopReason::EndTurn);
    events.push(CanonicalEvent::Done { stop_reason });
    Ok(events)
}

/// Stateful parser for OpenAI SSE chunks including streaming `delta.tool_calls`.
#[derive(Debug, Default)]
pub struct OpenAiSseParser {
    usage: Usage,
    active_tools: BTreeSet<usize>,
    closed_tools: bool,
    pending_finish: Option<StopReason>,
    done_emitted: bool,
}

impl OpenAiSseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// Flushes any deferred finish/done events on stream EOF.
    pub fn finish(&mut self) -> Vec<CanonicalEvent> {
        if self.done_emitted {
            return Vec::new();
        }
        self.done_emitted = true;
        let mut events = self.close_open_tools();
        let stop_reason = self
            .pending_finish
            .take()
            .unwrap_or(if self.active_tools.is_empty() {
                StopReason::EndTurn
            } else {
                StopReason::ToolUse
            });
        events.push(CanonicalEvent::Usage(self.usage));
        events.push(CanonicalEvent::Done { stop_reason });
        events
    }

    pub fn parse_line(&mut self, line: &str) -> Result<Vec<CanonicalEvent>, BackendError> {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            return Ok(Vec::new());
        };
        let data = data.trim();
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if data == "[DONE]" {
            return Ok(self.finish());
        }

        let val: Value = serde_json::from_str(data)
            .map_err(|e| BackendError::Protocol(format!("invalid vscode-lm SSE JSON: {e}")))?;

        let has_usage = if let Some(u) = val.get("usage").filter(|u| !u.is_null()) {
            self.usage = parse_openai_usage(u);
            true
        } else {
            false
        };

        let mut events = Vec::new();
        if let Some(choice) = val.get("choices").and_then(|c| c.get(0)) {
            if let Some(delta) = choice.get("delta") {
                if let Some(text) = delta.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    events.push(CanonicalEvent::TextDelta(text.to_owned()));
                }
                if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in tool_calls {
                        let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        if self.active_tools.insert(index) {
                            let id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                            let name = tc
                                .get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            events.push(CanonicalEvent::ToolCallStart { index, id, name });
                        }
                        if let Some(args) = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(Value::as_str)
                            && !args.is_empty()
                        {
                            events.push(CanonicalEvent::ToolCallDelta {
                                index,
                                arguments_json: args.to_owned(),
                            });
                        }
                    }
                }
            }
            if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str)
                && !self.done_emitted
            {
                let stop_reason = map_openai_finish_reason(finish);
                events.extend(self.close_open_tools());
                if has_usage {
                    self.done_emitted = true;
                    events.push(CanonicalEvent::Usage(self.usage));
                    events.push(CanonicalEvent::Done { stop_reason });
                } else {
                    // Defer Done so a subsequent usage-only chunk (`choices: []`) is not lost.
                    self.pending_finish = Some(stop_reason);
                }
            }
        } else if has_usage && self.pending_finish.is_some() && !self.done_emitted {
            events.extend(self.finish());
        }
        Ok(events)
    }

    fn close_open_tools(&mut self) -> Vec<CanonicalEvent> {
        if self.closed_tools {
            return Vec::new();
        }
        self.closed_tools = true;
        self.active_tools
            .iter()
            .map(|&index| CanonicalEvent::ToolCallEnd { index })
            .collect()
    }
}

/// Parses one OpenAI SSE line from a `vscode-lm` bridge stream.
pub fn parse_openai_sse_line(
    line: &str,
    usage: &mut Usage,
) -> Result<Vec<CanonicalEvent>, BackendError> {
    let mut parser = OpenAiSseParser {
        usage: *usage,
        ..Default::default()
    };
    let events = parser.parse_line(line)?;
    *usage = parser.usage;
    Ok(events)
}

fn parse_openai_usage(u: &Value) -> Usage {
    Usage {
        input_tokens: u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: u
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    }
}

fn extract_localhost_port(url: &str) -> Option<u16> {
    let trimmed = url.trim();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else {
        let r = trimmed.strip_prefix("https://")?;
        (443u16, r)
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port_opt) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    match port_opt {
        Some(p) => p.parse::<u16>().ok().filter(|&v| v > 0),
        None => Some(default_port),
    }
}

fn map_openai_finish_reason(raw: &str) -> StopReason {
    match raw {
        "length" => StopReason::MaxTokens,
        "tool_calls" => StopReason::ToolUse,
        _ => StopReason::EndTurn,
    }
}
