use std::process::Stdio;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::debug;

use crate::backend::{
    Backend, append_section, build_tool_history_prompt, render_prompt, spawn_command_with_retry,
};
use crate::bridge::xml::{
    XmlToolCallParser, build_json_output_prompt, build_xml_tool_prompt, normalize_json_output,
};
use crate::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, OutputFormat, StopReason,
    ToolBridgeMode, Usage,
};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Subscription adapter for the unmodified Google `gemini` CLI (`WIRE-04`).
#[derive(Debug, Clone)]
pub struct GeminiCliBackend {
    program: String,
    tool_bridge: ToolBridgeMode,
}

impl Default for GeminiCliBackend {
    fn default() -> Self {
        Self {
            program: "gemini".to_owned(),
            tool_bridge: ToolBridgeMode::Auto,
        }
    }
}

impl GeminiCliBackend {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            tool_bridge: ToolBridgeMode::Auto,
        }
    }

    pub fn with_tool_bridge(mut self, tool_bridge: ToolBridgeMode) -> Self {
        self.tool_bridge = tool_bridge;
        self
    }

    pub fn build_args(req: &CanonicalRequest) -> Vec<String> {
        let mut args = vec![
            "-p".to_owned(),
            String::new(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--approval-mode".to_owned(),
            "plan".to_owned(),
            "--extensions".to_owned(),
            String::new(),
            "--allowed-mcp-server-names".to_owned(),
            String::new(),
        ];
        if req.model.starts_with("gemini-") {
            args.push("--model".to_owned());
            args.push(req.model.clone());
        }
        args
    }
}

impl Backend for GeminiCliBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let active_tools = req.effective_tools();
        let use_xml_tools = !active_tools.is_empty();
        let mut prompt = render_prompt(&req);
        if use_xml_tools {
            let xml_prompt = build_xml_tool_prompt(&active_tools, &req.tool_choice);
            append_section(&mut prompt, &xml_prompt);
            if let Some(history_prompt) = build_tool_history_prompt(&req) {
                append_section(&mut prompt, &history_prompt);
            }
        } else if let Some(json_prompt) = build_json_output_prompt(&req.output_format) {
            append_section(&mut prompt, &json_prompt);
        }

        let allowed_tool_names: Vec<String> = active_tools.iter().map(|t| t.name.clone()).collect();
        let args = Self::build_args(&req);
        let isolated_cwd = tempfile::TempDir::new().map_err(BackendError::Io)?;
        let mut cmd = Command::new(&self.program);
        cmd.args(&args)
            .current_dir(isolated_cwd.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = spawn_command_with_retry(&mut cmd, BackendId::Gemini).await?;

        if let Some(mut stdin) = child.stdin.take() {
            let prompt_bytes = prompt.into_bytes();
            tokio::spawn(async move {
                let _ = stdin.write_all(&prompt_bytes).await;
                let _ = stdin.shutdown().await;
            });
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BackendError::Protocol("gemini stdout pipe unavailable".to_owned()))?;
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let output_format = req.output_format.clone();

        tokio::spawn(async move {
            let _isolated_cwd_guard = isolated_cwd;
            let stderr_task = tokio::spawn(async move {
                let mut collected = String::new();
                if let Some(err_stream) = stderr {
                    let mut lines = BufReader::new(err_stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if collected.len() < 2048 {
                            if !collected.is_empty() {
                                collected.push('\n');
                            }
                            let remaining = 2048 - collected.len();
                            if line.len() <= remaining {
                                collected.push_str(&line);
                            } else {
                                let mut end = remaining;
                                while end > 0 && !line.is_char_boundary(end) {
                                    end -= 1;
                                }
                                collected.push_str(&line[..end]);
                            }
                        }
                    }
                }
                collected
            });

            let mut lines = BufReader::new(stdout).lines();
            let mut xml_parser = use_xml_tools
                .then(|| XmlToolCallParser::new().with_allowed_tools(allowed_tool_names));
            let mut emitted_text = String::new();
            let mut usage = Usage::default();
            let mut saw_done = false;
            let mut saw_tool_call = false;

            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed_events = match parse_gemini_cli_line_checked(trimmed) {
                    Ok(evs) => evs,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };
                for ev in parsed_events {
                    match ev {
                        CanonicalEvent::TextDelta(text) => {
                            emitted_text.push_str(&text);
                            if let Some(xp) = xml_parser.as_mut() {
                                match xp.push(&text) {
                                    Ok(out) => {
                                        for item in out {
                                            if matches!(item, CanonicalEvent::ToolCallStart { .. })
                                            {
                                                saw_tool_call = true;
                                            }
                                            if tx.send(Ok(item)).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        let _ = tx
                                            .send(Err(BackendError::Protocol(err.to_string())))
                                            .await;
                                        return;
                                    }
                                }
                            } else if tx.send(Ok(CanonicalEvent::TextDelta(text))).await.is_err() {
                                return;
                            }
                        }
                        CanonicalEvent::Usage(u) => {
                            usage = u;
                        }
                        CanonicalEvent::Done { stop_reason } => {
                            saw_done = true;
                            if let Some(xp) = xml_parser.as_mut() {
                                match xp.finish() {
                                    Ok(rest) => {
                                        for item in rest {
                                            if matches!(item, CanonicalEvent::ToolCallStart { .. })
                                            {
                                                saw_tool_call = true;
                                            }
                                            if tx.send(Ok(item)).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        let _ = tx
                                            .send(Err(BackendError::Protocol(err.to_string())))
                                            .await;
                                        return;
                                    }
                                }
                            }
                            if usage.input_tokens > 0 || usage.output_tokens > 0 {
                                let _ = tx.send(Ok(CanonicalEvent::Usage(usage))).await;
                            }
                            let final_reason = if saw_tool_call {
                                StopReason::ToolUse
                            } else {
                                stop_reason
                            };
                            let _ = tx
                                .send(Ok(CanonicalEvent::Done {
                                    stop_reason: final_reason,
                                }))
                                .await;
                        }
                        other => {
                            if tx.send(Ok(other)).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }

            let status = child.wait().await;
            let stderr_text = stderr_task.await.unwrap_or_default();

            if !saw_done {
                if let Some(xp) = xml_parser.as_mut() {
                    match xp.finish() {
                        Ok(rest) => {
                            for item in rest {
                                if matches!(item, CanonicalEvent::ToolCallStart { .. }) {
                                    saw_tool_call = true;
                                }
                                if tx.send(Ok(item)).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(BackendError::Protocol(err.to_string()))).await;
                            return;
                        }
                    }
                }
                match status {
                    Ok(st) if st.success() => {
                        if output_format != OutputFormat::Text && !saw_tool_call {
                            let normalized = normalize_json_output(&emitted_text);
                            if serde_json::from_str::<Value>(&normalized).is_err() {
                                debug!("gemini returned non-JSON for structured request");
                            }
                        }
                        if usage.input_tokens > 0 || usage.output_tokens > 0 {
                            let _ = tx.send(Ok(CanonicalEvent::Usage(usage))).await;
                        }
                        let _ = tx
                            .send(Ok(CanonicalEvent::Done {
                                stop_reason: if saw_tool_call {
                                    StopReason::ToolUse
                                } else {
                                    StopReason::EndTurn
                                },
                            }))
                            .await;
                    }
                    Ok(st) => {
                        let _ = tx
                            .send(Err(BackendError::ProcessExited {
                                backend: BackendId::Gemini,
                                status: st.code(),
                                stderr: stderr_text,
                            }))
                            .await;
                    }
                    Err(err) => {
                        let _ = tx.send(Err(BackendError::Io(err))).await;
                    }
                }
            }
        });

        Ok(rx)
    }
}

/// Parses one NDJSON line emitted by `gemini --output-format stream-json` (or plain-text fallback).
pub fn parse_gemini_cli_line(line: &str) -> Vec<CanonicalEvent> {
    parse_gemini_cli_line_checked(line).unwrap_or_default()
}

/// Parses one NDJSON line emitted by `gemini --output-format stream-json`, surfacing error events.
pub fn parse_gemini_cli_line_checked(line: &str) -> Result<Vec<CanonicalEvent>, BackendError> {
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return Ok(vec![CanonicalEvent::TextDelta(format!("{line}\n"))]);
    };
    let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "message" => {
            let role = val.get("role").and_then(Value::as_str).unwrap_or("");
            if (role == "assistant" || role == "model")
                && let Some(content) = val.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                return Ok(vec![CanonicalEvent::TextDelta(content.to_owned())]);
            }
            Ok(Vec::new())
        }
        "error" => {
            let msg = val
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| val.get("error").and_then(Value::as_str))
                .map(str::to_owned)
                .unwrap_or_else(|| val.to_string());
            Err(BackendError::Protocol(format!("gemini CLI error: {msg}")))
        }
        "result" => {
            let is_error = val
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("error"))
                || val.get("error").is_some_and(|v| !v.is_null());
            if is_error {
                let msg = val
                    .get("error")
                    .and_then(|e| {
                        e.get("message")
                            .and_then(Value::as_str)
                            .or_else(|| e.as_str())
                    })
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .map(str::to_owned)
                    .unwrap_or_else(|| val.to_string());
                return Err(BackendError::Protocol(format!(
                    "gemini CLI returned error result: {msg}"
                )));
            }
            let mut out = Vec::new();
            if let Some(stats) = val.get("stats") {
                let input_tokens = stats
                    .get("input_tokens")
                    .or_else(|| stats.get("prompt_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output_tokens = stats
                    .get("output_tokens")
                    .or_else(|| stats.get("candidates_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if input_tokens > 0 || output_tokens > 0 {
                    out.push(CanonicalEvent::Usage(Usage {
                        input_tokens,
                        output_tokens,
                    }));
                }
            }
            out.push(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            });
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}
