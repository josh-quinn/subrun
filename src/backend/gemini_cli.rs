use std::process::Stdio;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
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

    pub fn build_args(req: &CanonicalRequest, prompt: &str) -> Vec<String> {
        let mut args = vec![
            "-p".to_owned(),
            prompt.to_owned(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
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

        let args = Self::build_args(&req, &prompt);
        let mut cmd = Command::new(&self.program);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = spawn_command_with_retry(&mut cmd, BackendId::Gemini).await?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BackendError::Protocol("gemini stdout pipe unavailable".to_owned()))?;
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let output_format = req.output_format.clone();

        tokio::spawn(async move {
            let stderr_task = tokio::spawn(async move {
                let mut collected = String::new();
                if let Some(err_stream) = stderr {
                    let mut lines = BufReader::new(err_stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if !collected.is_empty() {
                            collected.push('\n');
                        }
                        collected.push_str(&line);
                        if collected.len() > 2048 {
                            break;
                        }
                    }
                }
                collected
            });

            let mut lines = BufReader::new(stdout).lines();
            let mut xml_parser = use_xml_tools.then(XmlToolCallParser::new);
            let mut emitted_text = String::new();
            let mut usage = Usage::default();
            let mut saw_done = false;
            let mut saw_tool_call = false;

            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed_events = parse_gemini_cli_line(trimmed);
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
                if let Some(xp) = xml_parser.as_mut()
                    && let Ok(rest) = xp.finish()
                {
                    for item in rest {
                        if matches!(item, CanonicalEvent::ToolCallStart { .. }) {
                            saw_tool_call = true;
                        }
                        if tx.send(Ok(item)).await.is_err() {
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
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return vec![CanonicalEvent::TextDelta(format!("{line}\n"))];
    };
    let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "message" => {
            let role = val.get("role").and_then(Value::as_str).unwrap_or("");
            if (role == "assistant" || role == "model")
                && let Some(content) = val.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                return vec![CanonicalEvent::TextDelta(content.to_owned())];
            }
            Vec::new()
        }
        "result" => {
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
            out
        }
        _ => Vec::new(),
    }
}
