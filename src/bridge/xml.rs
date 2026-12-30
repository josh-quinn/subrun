use std::collections::BTreeSet;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::domain::{BackendError, CanonicalEvent, OutputFormat, ToolChoice, ToolDefinition};

pub const OPEN_TAG: &str = "<tool_call>";
pub const CLOSE_TAG: &str = "</tool_call>";
pub const MAX_TOOL_CALL_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum XmlParserState {
    Normal {
        pending_prefix: String,
    },
    InToolCall {
        body: String,
        pending_close: String,
        in_json_string: bool,
        json_escaped: bool,
    },
}

impl Default for XmlParserState {
    fn default() -> Self {
        Self::Normal {
            pending_prefix: String::new(),
        }
    }
}

/// Pure, zero-IO streaming lookahead parser that extracts XML `<tool_call>` blocks
/// without leaking partial or complete bridge tags into emitted `TextDelta` events.
///
/// Tracks markdown fenced code blocks (`` ``` `` / `~~~` with exact opening length) and inline
/// backtick code spans so `<tool_call>` inside code examples passes through as text, and tracks
/// JSON string literals inside `<tool_call>...</tool_call>` so literal `</tool_call>` substrings
/// inside JSON string arguments do not terminate early.
///
/// Callers reading raw byte streams must decode valid UTF-8 chunks before calling [`Self::push`].
#[derive(Debug)]
pub struct XmlToolCallParser {
    state: XmlParserState,
    next_index: usize,
    allowed_tools: Option<BTreeSet<String>>,
    at_line_start: bool,
    line_fence_char: Option<char>,
    line_fence_run: usize,
    active_fence: Option<(char, usize)>,
    fence_opened_this_line: bool,
    in_inline_code: bool,
}

impl Default for XmlToolCallParser {
    fn default() -> Self {
        Self {
            state: XmlParserState::default(),
            next_index: 0,
            allowed_tools: None,
            at_line_start: true,
            line_fence_char: None,
            line_fence_run: 0,
            active_fence: None,
            fence_opened_this_line: false,
            in_inline_code: false,
        }
    }
}

impl XmlToolCallParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_allowed_tools(mut self, names: impl IntoIterator<Item = String>) -> Self {
        let set: BTreeSet<String> = names.into_iter().collect();
        if !set.is_empty() {
            self.allowed_tools = Some(set);
        }
        self
    }

    pub fn emitted_tool_calls(&self) -> usize {
        self.next_index
    }

    /// Processes the next UTF-8 text chunk and emits ready canonical events.
    pub fn push(&mut self, chunk: &str) -> Result<Vec<CanonicalEvent>, BackendError> {
        let mut events = Vec::new();
        let mut normal_out = String::new();

        for ch in chunk.chars() {
            match &mut self.state {
                XmlParserState::Normal { pending_prefix } => {
                    let was_protected = self.active_fence.is_some() || self.in_inline_code;
                    update_markdown_code_state(
                        &mut self.at_line_start,
                        &mut self.line_fence_char,
                        &mut self.line_fence_run,
                        &mut self.active_fence,
                        &mut self.fence_opened_this_line,
                        &mut self.in_inline_code,
                        ch,
                    );
                    let is_protected = self.active_fence.is_some() || self.in_inline_code;
                    if was_protected || is_protected {
                        if !pending_prefix.is_empty() {
                            normal_out.push_str(pending_prefix);
                            pending_prefix.clear();
                        }
                        normal_out.push(ch);
                        continue;
                    }
                    pending_prefix.push(ch);
                    if pending_prefix == OPEN_TAG {
                        flush_text(&mut normal_out, &mut events);
                        self.state = XmlParserState::InToolCall {
                            body: String::new(),
                            pending_close: String::new(),
                            in_json_string: false,
                            json_escaped: false,
                        };
                    } else if !OPEN_TAG.starts_with(pending_prefix.as_str()) {
                        flush_diverged_prefix(pending_prefix, OPEN_TAG, &mut normal_out);
                    }
                }
                XmlParserState::InToolCall {
                    body,
                    pending_close,
                    in_json_string,
                    json_escaped,
                } => {
                    if *in_json_string {
                        if !pending_close.is_empty() {
                            body.push_str(pending_close);
                            pending_close.clear();
                        }
                        body.push(ch);
                        if *json_escaped {
                            *json_escaped = false;
                        } else if ch == '\\' {
                            *json_escaped = true;
                        } else if ch == '"' {
                            *in_json_string = false;
                        }
                        if body.len() > MAX_TOOL_CALL_BYTES {
                            self.state = XmlParserState::default();
                            return Err(BackendError::Protocol(format!(
                                "XML tool_call payload exceeded {MAX_TOOL_CALL_BYTES} bytes"
                            )));
                        }
                        continue;
                    }

                    pending_close.push(ch);
                    if pending_close == CLOSE_TAG {
                        let raw_body = std::mem::take(body);
                        self.state = XmlParserState::default();
                        let index = self.next_index;
                        let tool_events =
                            parse_tool_call_body(&raw_body, index, self.allowed_tools.as_ref())?;
                        self.next_index += 1;
                        events.extend(tool_events);
                    } else {
                        if body.len() + pending_close.len() > MAX_TOOL_CALL_BYTES {
                            self.state = XmlParserState::default();
                            return Err(BackendError::Protocol(format!(
                                "XML tool_call payload exceeded {MAX_TOOL_CALL_BYTES} bytes"
                            )));
                        }
                        if !CLOSE_TAG.starts_with(pending_close.as_str()) {
                            let prev_len = body.len();
                            flush_diverged_prefix(pending_close, CLOSE_TAG, body);
                            for flushed_ch in body[prev_len..].chars() {
                                if flushed_ch == '"' {
                                    *in_json_string = !*in_json_string;
                                    *json_escaped = false;
                                }
                            }
                        }
                    }
                }
            }
        }

        flush_text(&mut normal_out, &mut events);
        Ok(events)
    }

    /// Finalizes the stream at EOF.
    ///
    /// A lone trailing `"<"` is preserved as text, longer truncated prefixes of `<tool_call>`
    /// are dropped so bridge markup never leaks, and an unterminated block returns
    /// [`BackendError::Protocol`].
    pub fn finish(&mut self) -> Result<Vec<CanonicalEvent>, BackendError> {
        let state = std::mem::take(&mut self.state);
        match state {
            XmlParserState::Normal { pending_prefix } => {
                if pending_prefix == "<" {
                    Ok(vec![CanonicalEvent::TextDelta(pending_prefix)])
                } else {
                    Ok(Vec::new())
                }
            }
            XmlParserState::InToolCall { .. } => Err(BackendError::Protocol(
                "unterminated <tool_call> block at end of stream".to_owned(),
            )),
        }
    }
}

fn update_markdown_code_state(
    at_line_start: &mut bool,
    line_fence_char: &mut Option<char>,
    line_fence_run: &mut usize,
    active_fence: &mut Option<(char, usize)>,
    fence_opened_this_line: &mut bool,
    in_inline_code: &mut bool,
    ch: char,
) {
    if ch == '\n' {
        if !*fence_opened_this_line
            && let Some(fc) = *line_fence_char
            && *line_fence_run >= 3
            && let Some((open_ch, open_len)) = *active_fence
            && open_ch == fc
            && *line_fence_run >= open_len
        {
            *active_fence = None;
        }
        *at_line_start = true;
        *line_fence_char = None;
        *line_fence_run = 0;
        *fence_opened_this_line = false;
        return;
    }

    if *at_line_start {
        if (ch == ' ' || ch == '\t' || ch == '\r') && *line_fence_run == 0 {
            return;
        }
        if (ch == '`' || ch == '~') && (*line_fence_char.as_ref().unwrap_or(&ch) == ch) {
            *line_fence_char = Some(ch);
            *line_fence_run += 1;
            if active_fence.is_none() && *line_fence_run >= 3 {
                *active_fence = Some((ch, *line_fence_run));
                *fence_opened_this_line = true;
                *in_inline_code = false;
            } else if *fence_opened_this_line
                && let Some((open_ch, open_len)) = active_fence
                && *open_ch == ch
                && *line_fence_run > *open_len
            {
                *open_len = *line_fence_run;
            }
            return;
        }
        if !*fence_opened_this_line
            && let Some((open_ch, open_len)) = *active_fence
            && *line_fence_char == Some(open_ch)
            && *line_fence_run >= open_len
            && (ch == ' ' || ch == '\t' || ch == '\r')
        {
            return;
        }
        if *line_fence_char == Some('`')
            && *line_fence_run > 0
            && *line_fence_run < 3
            && active_fence.is_none()
        {
            *in_inline_code = !*in_inline_code;
        }
        *at_line_start = false;
        *line_fence_char = None;
        *line_fence_run = 0;
    }

    if active_fence.is_none() && ch == '`' {
        *in_inline_code = !*in_inline_code;
    }
}

fn flush_text(buf: &mut String, events: &mut Vec<CanonicalEvent>) {
    if !buf.is_empty() {
        events.push(CanonicalEvent::TextDelta(std::mem::take(buf)));
    }
}

fn flush_diverged_prefix(buf: &mut String, tag: &str, out: &mut String) {
    let keep_from = buf
        .char_indices()
        .skip(1)
        .find(|(idx, _)| tag.starts_with(&buf[*idx..]))
        .map(|(idx, _)| idx)
        .unwrap_or(buf.len());
    out.push_str(&buf[..keep_from]);
    buf.drain(..keep_from);
}

fn parse_tool_call_body(
    raw: &str,
    index: usize,
    allowed_tools: Option<&BTreeSet<String>>,
) -> Result<Vec<CanonicalEvent>, BackendError> {
    let normalized = normalize_json_output(raw);
    let trimmed = normalized.trim();
    let val: Value = serde_json::from_str(trimmed)
        .map_err(|e| BackendError::Protocol(format!("malformed JSON inside <tool_call>: {e}")))?;
    let obj = val.as_object().ok_or_else(|| {
        BackendError::Protocol("<tool_call> payload must be a JSON object".to_owned())
    })?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty())
        .ok_or_else(|| {
            BackendError::Protocol("<tool_call> payload missing non-empty name".to_owned())
        })?
        .to_owned();
    if let Some(allowed) = allowed_tools
        && !allowed.contains(&name)
    {
        return Err(BackendError::Protocol(format!(
            "<tool_call> invoked unknown or disallowed tool '{name}'"
        )));
    }
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(Value::String(s)) => {
            let trimmed_args = s.trim();
            if trimmed_args.is_empty() {
                Value::Object(Map::new())
            } else {
                match serde_json::from_str::<Value>(trimmed_args) {
                    Ok(v @ Value::Object(_)) => v,
                    _ => {
                        return Err(BackendError::Protocol(format!(
                            "<tool_call> '{name}' arguments must be a JSON object"
                        )));
                    }
                }
            }
        }
        Some(_) => {
            return Err(BackendError::Protocol(format!(
                "<tool_call> '{name}' arguments must be a JSON object"
            )));
        }
    };
    let arguments_json = serde_json::to_string(&arguments).map_err(|e| {
        BackendError::Protocol(format!("failed serializing <tool_call> arguments: {e}"))
    })?;
    let id = format!("call_{}", Uuid::new_v4().simple());

    Ok(vec![
        CanonicalEvent::ToolCallStart { index, id, name },
        CanonicalEvent::ToolCallDelta {
            index,
            arguments_json,
        },
        CanonicalEvent::ToolCallEnd { index },
    ])
}

/// Builds strict XML `<tool_call>` instructions for prompt-injected tool bridging.
///
/// Returns an empty string when `tools` is empty or `choice` is [`ToolChoice::None`] (D-04).
pub fn build_xml_tool_prompt(tools: &[&ToolDefinition], choice: &ToolChoice) -> String {
    if tools.is_empty() || matches!(choice, ToolChoice::None) {
        return String::new();
    }

    let (selected, directive): (Vec<&ToolDefinition>, String) = match choice {
        ToolChoice::None => return String::new(),
        ToolChoice::Auto => (
            tools.to_vec(),
            "You may answer directly with text, or call one or more listed tools when needed."
                .to_owned(),
        ),
        ToolChoice::Required => (
            tools.to_vec(),
            "You MUST emit at least one <tool_call>...</tool_call> block invoking one of the \
             listed tools. Do NOT respond with prose alone."
                .to_owned(),
        ),
        ToolChoice::Tool(name) => {
            let matching: Vec<&ToolDefinition> =
                tools.iter().copied().filter(|t| &t.name == name).collect();
            if matching.is_empty() {
                return String::new();
            }
            (
                matching,
                format!(
                    "You MUST emit a <tool_call>...</tool_call> block invoking the tool \"{name}\". \
                     Do NOT respond with prose alone."
                ),
            )
        }
    };

    let mut out = String::new();
    out.push_str("# Tool Calling Protocol\n");
    out.push_str(&directive);
    out.push_str(
        "\nTo invoke a tool, output:\n\
         <tool_call>{\"name\":\"<tool_name>\",\"arguments\":{...}}</tool_call>\n\
         Rules:\n\
         - These tools are dispatched by an external proxy that parses literal <tool_call>...</tool_call> text tags from your reply, not through native tool calling. When you decide to call a tool, emit the tag even when it is absent from your built-in tools.\n\
         - If the conversation already contains the tool result needed to answer the user, reply directly with the final answer instead of calling the tool again.\n\
         - The body inside <tool_call>...</tool_call> must be a single valid JSON object.\n\
         - \"arguments\" must be a JSON object matching the tool's parameter schema.\n\
         - Do not wrap the JSON payload in markdown code fences.\n\
         - Available tools:\n",
    );

    for tool in selected {
        let desc = tool
            .description
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or("No description.");
        let schema = serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".to_owned());
        out.push_str(&format!(
            "- {}: {} | parameters: {}\n",
            tool.name, desc, schema
        ));
    }

    out.trim_end().to_owned()
}

/// Builds strict JSON output instructions for [`OutputFormat::JsonObject`] and
/// [`OutputFormat::JsonSchema`]. Returns `None` for [`OutputFormat::Text`].
pub fn build_json_output_prompt(format: &OutputFormat) -> Option<String> {
    match format {
        OutputFormat::Text => None,
        OutputFormat::JsonObject => Some(
            "Respond with a single valid JSON object only. Do not include markdown code fences \
             or extra prose."
                .to_owned(),
        ),
        OutputFormat::JsonSchema {
            name,
            schema,
            strict,
        } => {
            let schema_json = serde_json::to_string(schema).unwrap_or_else(|_| "{}".to_owned());
            Some(format!(
                "Respond with a single valid JSON value matching the \"{name}\" JSON Schema \
                 (strict={strict}):\n{schema_json}\nReturn raw JSON only, with no markdown code \
                 fences or extra prose."
            ))
        }
    }
}

/// Strips outer triple-backtick markdown fences (with optional `json`/`JSON` info string)
/// only when the enclosed text parses as valid JSON (D-05).
pub fn normalize_json_output(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```")
        && let Some(newline_idx) = after_open.find('\n')
    {
        let info = after_open[..newline_idx].trim();
        if (info.is_empty() || info.eq_ignore_ascii_case("json"))
            && let Some(inner) = after_open[newline_idx + 1..].strip_suffix("```")
        {
            let candidate = inner.trim();
            if serde_json::from_str::<Value>(candidate).is_ok() {
                return candidate.to_owned();
            }
        }
    }
    raw.to_owned()
}
