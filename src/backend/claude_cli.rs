use std::process::Stdio;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::debug;

use crate::backend::{Backend, render_prompt_with_system};
use crate::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, Usage};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Spawns the official `claude` CLI in subscription-authenticated streaming print mode.
#[derive(Clone, Debug)]
pub struct ClaudeCliBackend {
    program: String,
}

impl Default for ClaudeCliBackend {
    fn default() -> Self {
        Self {
            program: "claude".to_owned(),
        }
    }
}

impl ClaudeCliBackend {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

impl Backend for ClaudeCliBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let prompt = render_prompt_with_system(&req, false);
        let mut cmd = Command::new(&self.program);
        cmd.arg("-p")
            .arg(&prompt)
            .args([
                "--setting-sources",
                "",
                "--no-session-persistence",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--verbose",
                "--tools",
                "",
                "--disable-slash-commands",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            cmd.arg("--system-prompt").arg(sys);
        }

        let mut child = cmd.spawn().map_err(|source| BackendError::SpawnFailed {
            backend: BackendId::Claude,
            source,
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            BackendError::Protocol("claude stdout pipe unavailable".to_owned())
        })?;
        let stderr = child.stderr.take();

        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            let stderr_task = tokio::spawn(async move {
                let mut buf = String::new();
                if let Some(err_stream) = stderr {
                    let mut lines = BufReader::new(err_stream).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        debug!(backend = "claude", stderr = %line, "claude stderr");
                        if buf.len() < 4096 {
                            if !buf.is_empty() {
                                buf.push('\n');
                            }
                            buf.push_str(&line);
                        }
                    }
                }
                buf
            });

            let mut parser = ClaudeStreamParser::default();
            let mut lines = BufReader::new(stdout).lines();

            while let Ok(Some(line)) = lines.next_line().await {
                match parser.parse_line(&line) {
                    Ok(events) => {
                        for event in events {
                            if tx.send(Ok(event)).await.is_err() {
                                let _ = child.kill().await;
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        let _ = child.kill().await;
                        return;
                    }
                }
            }

            let status = child.wait().await.ok().and_then(|s| s.code());
            let stderr_text = stderr_task.await.unwrap_or_default();

            if !parser.saw_result() {
                if status != Some(0) {
                    let _ = tx
                        .send(Err(BackendError::ProcessExited {
                            backend: BackendId::Claude,
                            status,
                            stderr: stderr_text,
                        }))
                        .await;
                } else {
                    let _ = tx.send(Ok(CanonicalEvent::Usage(parser.usage()))).await;
                    let _ = tx
                        .send(Ok(CanonicalEvent::Done {
                            stop_reason: StopReason::EndTurn,
                        }))
                        .await;
                }
            }
        });

        Ok(rx)
    }
}

/// Stateful parser for `claude --output-format stream-json --include-partial-messages` NDJSON.
#[derive(Debug, Default)]
pub struct ClaudeStreamParser {
    saw_stream_delta: bool,
    saw_result: bool,
    usage: Usage,
}

impl ClaudeStreamParser {
    pub fn saw_result(&self) -> bool {
        self.saw_result
    }

    pub fn usage(&self) -> Usage {
        self.usage
    }

    pub fn parse_line(&mut self, line: &str) -> Result<Vec<CanonicalEvent>, BackendError> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }

        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Ok(Vec::new());
        };

        match val.get("type").and_then(Value::as_str) {
            Some("stream_event") => Ok(self.parse_stream_event(&val)),
            Some("assistant") => Ok(self.parse_assistant_fallback(&val)),
            Some("result") => self.parse_result(&val),
            _ => Ok(Vec::new()),
        }
    }

    fn parse_stream_event(&mut self, val: &Value) -> Vec<CanonicalEvent> {
        let Some(event) = val.get("event") else {
            return Vec::new();
        };
        if let Some(u) = event.get("usage").or_else(|| event.get("message").and_then(|m| m.get("usage"))) {
            self.merge_usage(u);
        }
        if event.get("type").and_then(Value::as_str) == Some("content_block_delta")
            && let Some(delta) = event.get("delta")
            && delta.get("type").and_then(Value::as_str) == Some("text_delta")
            && let Some(text) = delta.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            self.saw_stream_delta = true;
            return vec![CanonicalEvent::TextDelta(text.to_owned())];
        }
        Vec::new()
    }

    fn parse_assistant_fallback(&mut self, val: &Value) -> Vec<CanonicalEvent> {
        if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
            self.merge_usage(u);
        }
        if self.saw_stream_delta {
            return Vec::new();
        }
        let mut events = Vec::new();
        if let Some(blocks) = val
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        {
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    events.push(CanonicalEvent::TextDelta(text.to_owned()));
                }
            }
        }
        events
    }

    fn parse_result(&mut self, val: &Value) -> Result<Vec<CanonicalEvent>, BackendError> {
        self.saw_result = true;
        if let Some(u) = val.get("usage") {
            self.merge_usage(u);
        }
        if val.get("is_error").and_then(Value::as_bool) == Some(true) {
            let msg = val
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| val.get("errors").map(Value::to_string))
                .unwrap_or_else(|| "claude CLI reported an error".to_owned());
            return Err(BackendError::Protocol(msg));
        }
        let stop_reason = match val.get("stop_reason").and_then(Value::as_str) {
            Some("max_tokens") => StopReason::MaxTokens,
            Some("stop_sequence") => StopReason::StopSequence,
            Some("tool_use") => StopReason::ToolUse,
            _ => StopReason::EndTurn,
        };
        Ok(vec![
            CanonicalEvent::Usage(self.usage),
            CanonicalEvent::Done { stop_reason },
        ])
    }

    fn merge_usage(&mut self, u: &Value) {
        if let Some(input) = u.get("input_tokens").and_then(Value::as_u64) {
            self.usage.input_tokens = input;
        }
        if let Some(output) = u.get("output_tokens").and_then(Value::as_u64) {
            self.usage.output_tokens = output;
        }
    }
}
