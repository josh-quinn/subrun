use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::backend::{Backend, render_prompt};
use crate::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, Usage};

const EVENT_CHANNEL_CAPACITY: usize = 64;
const COMMAND_CHANNEL_CAPACITY: usize = 32;
const MAX_STDERR_LINES: usize = 16;

#[derive(Debug, Clone)]
pub struct AcpConfig {
    pub backend: BackendId,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl AcpConfig {
    pub fn copilot() -> Self {
        Self {
            backend: BackendId::Copilot,
            program: "copilot".to_owned(),
            args: vec![
                "--acp".to_owned(),
                "--disable-builtin-mcps".to_owned(),
                "--no-custom-instructions".to_owned(),
            ],
            cwd: PathBuf::from("/tmp"),
        }
    }

    pub fn agy() -> Self {
        Self {
            backend: BackendId::Agy,
            program: "agy".to_owned(),
            args: vec!["acp".to_owned()],
            cwd: PathBuf::from("/tmp"),
        }
    }
}

/// Parsed action for one NDJSON line emitted by an ACP server.
#[derive(Debug, PartialEq, Eq)]
pub enum AcpLineAction {
    TextDelta(String),
    PromptComplete {
        usage: Option<Usage>,
        stop_reason: StopReason,
    },
    PromptError(String),
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<String>,
    },
    Ignore,
}

/// Parses one NDJSON line from an ACP server.
///
/// Pre-prompt `session/update` notifications are ignored whenever `active_prompt_id` is `None`.
pub fn parse_acp_line(line: &str, active_prompt_id: Option<u64>) -> AcpLineAction {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return AcpLineAction::Ignore;
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return AcpLineAction::Ignore;
    };

    if let Some(id) = val.get("id").and_then(Value::as_u64) {
        let error = val.get("error").map(format_jsonrpc_error);
        let result = val.get("result").cloned();

        if active_prompt_id == Some(id) {
            if let Some(message) = error {
                return AcpLineAction::PromptError(message);
            }
            let stop_reason = result
                .as_ref()
                .and_then(|r| r.get("stopReason"))
                .and_then(Value::as_str)
                .map(map_stop_reason)
                .unwrap_or(StopReason::EndTurn);
            let usage = result.as_ref().and_then(extract_usage);
            return AcpLineAction::PromptComplete { usage, stop_reason };
        }

        return AcpLineAction::Response { id, result, error };
    }

    let Some(_prompt_id) = active_prompt_id else {
        return AcpLineAction::Ignore;
    };

    if val.get("method").and_then(Value::as_str) != Some("session/update") {
        return AcpLineAction::Ignore;
    }

    let Some(update) = val.get("params").and_then(|p| p.get("update")) else {
        return AcpLineAction::Ignore;
    };

    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
        return AcpLineAction::Ignore;
    }

    let Some(content) = update.get("content") else {
        return AcpLineAction::Ignore;
    };

    if content.get("type").and_then(Value::as_str) != Some("text") {
        return AcpLineAction::Ignore;
    }

    match content.get("text").and_then(Value::as_str) {
        Some(text) if !text.is_empty() => AcpLineAction::TextDelta(text.to_owned()),
        _ => AcpLineAction::Ignore,
    }
}

fn format_jsonrpc_error(err: &Value) -> String {
    err.get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| err.to_string())
}

fn map_stop_reason(raw: &str) -> StopReason {
    match raw {
        "max_tokens" => StopReason::MaxTokens,
        "stop_sequence" => StopReason::StopSequence,
        "tool_use" => StopReason::ToolUse,
        _ => StopReason::EndTurn,
    }
}

fn extract_usage(result: &Value) -> Option<Usage> {
    let u = result.get("usage")?;
    let input_tokens = u
        .get("inputTokens")
        .or_else(|| u.get("promptTokens"))
        .or_else(|| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = u
        .get("outputTokens")
        .or_else(|| u.get("completionTokens"))
        .or_else(|| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(Usage {
        input_tokens,
        output_tokens,
    })
}

struct AcpCommand {
    prompt: String,
    tx: mpsc::Sender<Result<CanonicalEvent, BackendError>>,
}

/// Persistent warm JSON-RPC 2.0 ACP backend driving `copilot --acp` or `agy acp`.
#[derive(Clone)]
pub struct AcpBackend {
    cmd_tx: mpsc::Sender<AcpCommand>,
}

impl AcpBackend {
    pub fn new(config: AcpConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        tokio::spawn(actor_loop(config, cmd_rx));
        Self { cmd_tx }
    }
}

impl Backend for AcpBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let prompt = render_prompt(&req);
        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        self.cmd_tx
            .send(AcpCommand { prompt, tx })
            .await
            .map_err(|_| BackendError::ChannelClosed)?;
        Ok(rx)
    }
}

struct AcpProcess {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    next_id: u64,
}

impl AcpProcess {
    async fn spawn(config: &AcpConfig) -> Result<Self, BackendError> {
        let mut child = Command::new(&config.program)
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| BackendError::SpawnFailed {
                backend: config.backend,
                source,
            })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            BackendError::Protocol(format!("{} missing stdin pipe", config.backend))
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            BackendError::Protocol(format!("{} missing stdout pipe", config.backend))
        })?;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));

        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            let backend = config.backend;
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!(backend = %backend, stderr = %line, "acp stderr");
                    if let Ok(mut guard) = tail.lock() {
                        if guard.len() == MAX_STDERR_LINES {
                            guard.pop_front();
                        }
                        guard.push_back(line);
                    }
                }
            });
        }

        let mut proc = Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            stderr_tail,
            next_id: 1,
        };
        proc.initialize(config.backend).await?;
        Ok(proc)
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn stderr_summary(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|guard| guard.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }

    async fn send_json(&mut self, msg: &Value) -> Result<(), BackendError> {
        let mut line = serde_json::to_string(msg)
            .map_err(|e| BackendError::Protocol(format!("failed to serialize ACP frame: {e}")))?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn exited_error(&mut self, backend: BackendId) -> BackendError {
        let status = self.child.try_wait().ok().flatten().and_then(|s| s.code());
        BackendError::ProcessExited {
            backend,
            status,
            stderr: self.stderr_summary(),
        }
    }

    async fn initialize(&mut self, backend: BackendId) -> Result<(), BackendError> {
        let id = self.alloc_id();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {}
            }
        }))
        .await?;

        self.await_response(backend, id).await.map(|_| ())
    }

    async fn new_session(&mut self, config: &AcpConfig) -> Result<String, BackendError> {
        let id = self.alloc_id();
        let cwd = config.cwd.to_string_lossy();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/new",
            "params": {
                "cwd": cwd,
                "mcpServers": []
            }
        }))
        .await?;

        let result = self.await_response(config.backend, id).await?;
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                BackendError::Protocol(format!(
                    "{} session/new response missing result.sessionId",
                    config.backend
                ))
            })
    }

    async fn await_response(
        &mut self,
        backend: BackendId,
        expected_id: u64,
    ) -> Result<Value, BackendError> {
        loop {
            let Some(line) = self.lines.next_line().await? else {
                return Err(self.exited_error(backend).await);
            };
            match parse_acp_line(&line, None) {
                AcpLineAction::Response { id, result, error } if id == expected_id => {
                    if let Some(message) = error {
                        return Err(BackendError::Protocol(message));
                    }
                    return Ok(result.unwrap_or(Value::Null));
                }
                _ => {
                    debug!(backend = %backend, "ignoring pre-prompt ACP line");
                }
            }
        }
    }

    async fn run_prompt(
        &mut self,
        backend: BackendId,
        session_id: &str,
        prompt: &str,
        tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
    ) -> Result<bool, BackendError> {
        let prompt_id = self.alloc_id();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{
                    "type": "text",
                    "text": prompt
                }]
            }
        }))
        .await?;

        loop {
            let Some(line) = self.lines.next_line().await? else {
                return Err(self.exited_error(backend).await);
            };
            match parse_acp_line(&line, Some(prompt_id)) {
                AcpLineAction::TextDelta(text) => {
                    if tx.send(Ok(CanonicalEvent::TextDelta(text))).await.is_err() {
                        // Caller disconnected mid-turn; caller should drop process so unread
                        // frames from this turn cannot leak into the next request.
                        return Ok(false);
                    }
                }
                AcpLineAction::PromptComplete { usage, stop_reason } => {
                    let _ = tx
                        .send(Ok(CanonicalEvent::Usage(usage.unwrap_or_default())))
                        .await;
                    let _ = tx.send(Ok(CanonicalEvent::Done { stop_reason })).await;
                    return Ok(true);
                }
                AcpLineAction::PromptError(message) => {
                    return Err(BackendError::Protocol(message));
                }
                AcpLineAction::Response { .. } | AcpLineAction::Ignore => {}
            }
        }
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

async fn actor_loop(config: AcpConfig, mut cmd_rx: mpsc::Receiver<AcpCommand>) {
    let mut process: Option<AcpProcess> = None;

    while let Some(cmd) = cmd_rx.recv().await {
        let result = handle_command(&config, &mut process, &cmd).await;
        if let Err(err) = result {
            warn!(backend = %config.backend, error = %err, "ACP request failed; resetting worker");
            process = None;
            let _ = cmd.tx.send(Err(err)).await;
        }
    }
}

async fn handle_command(
    config: &AcpConfig,
    process: &mut Option<AcpProcess>,
    cmd: &AcpCommand,
) -> Result<(), BackendError> {
    let reused = match process.as_mut() {
        Some(proc) => proc.is_alive(),
        None => false,
    };
    if !reused {
        *process = None;
    }

    let session_id = if reused {
        match process.as_mut().expect("checked Some").new_session(config).await {
            Ok(id) => id,
            Err(err) => {
                debug!(backend = %config.backend, error = %err, "session/new failed on warm worker; respawning");
                *process = Some(AcpProcess::spawn(config).await?);
                process.as_mut().expect("just spawned").new_session(config).await?
            }
        }
    } else {
        *process = Some(AcpProcess::spawn(config).await?);
        process.as_mut().expect("just spawned").new_session(config).await?
    };

    let keep_warm = process
        .as_mut()
        .expect("process alive")
        .run_prompt(config.backend, &session_id, &cmd.prompt, &cmd.tx)
        .await?;

    if !keep_warm {
        *process = None;
    }

    Ok(())
}
