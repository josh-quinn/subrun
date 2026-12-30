use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::backend::{
    Backend, append_section, build_mcp_tool_choice_prompt, build_tool_history_prompt,
    emit_tool_calls, render_prompt,
};
use crate::bridge::mcp::{DEFAULT_MCP_CAPTURE_GRACE, MCP_SERVER_NAME, McpBridge};
use crate::bridge::xml::{XmlToolCallParser, build_json_output_prompt, build_xml_tool_prompt};
use crate::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, ImageAttachment,
    StopReason, ToolBridgeMode, ToolDefinition, Usage,
};
use crate::session::{
    DEFAULT_SESSION_CACHE_CAPACITY, DEFAULT_SESSION_TTL, SessionCache, render_delta_prompt,
};

const EVENT_CHANNEL_CAPACITY: usize = 64;
const COMMAND_CHANNEL_CAPACITY: usize = 32;
const MAX_STDERR_LINES: usize = 16;

#[derive(Debug, Clone)]
pub struct AcpConfig {
    pub backend: BackendId,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub isolate_copilot_home: bool,
    pub cwd: PathBuf,
    pub tool_bridge: ToolBridgeMode,
    pub capture_grace: Duration,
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
                "--disallow-temp-dir".to_owned(),
                "--deny-tool=shell".to_owned(),
                "--deny-tool=write".to_owned(),
                "--deny-tool=read".to_owned(),
                "--deny-tool=url".to_owned(),
                "--deny-tool=memory".to_owned(),
                format!("--allow-tool={MCP_SERVER_NAME}"),
            ],
            env: vec![
                ("COPILOT_PLUGIN_DIR_ONLY".to_owned(), "true".to_owned()),
                ("COPILOT_AUTO_UPDATE".to_owned(), "false".to_owned()),
            ],
            isolate_copilot_home: true,
            cwd: PathBuf::from("/tmp"),
            tool_bridge: ToolBridgeMode::Auto,
            capture_grace: DEFAULT_MCP_CAPTURE_GRACE,
        }
    }

    pub fn agy() -> Self {
        Self {
            backend: BackendId::Agy,
            program: "agy".to_owned(),
            args: vec![
                "acp".to_owned(),
                "--sandbox".to_owned(),
                "--include-default-customizations=false".to_owned(),
            ],
            env: Vec::new(),
            isolate_copilot_home: false,
            cwd: PathBuf::from("/tmp"),
            tool_bridge: ToolBridgeMode::Auto,
            capture_grace: DEFAULT_MCP_CAPTURE_GRACE,
        }
    }

    pub fn codex() -> Self {
        Self {
            backend: BackendId::CodexAcp,
            program: "codex-acp".to_owned(),
            args: vec![
                "-c".to_owned(),
                "approval_policy=\"untrusted\"".to_owned(),
                "-c".to_owned(),
                "sandbox_mode=\"read-only\"".to_owned(),
            ],
            env: Vec::new(),
            isolate_copilot_home: false,
            cwd: PathBuf::from("/tmp"),
            tool_bridge: ToolBridgeMode::Auto,
            capture_grace: DEFAULT_MCP_CAPTURE_GRACE,
        }
    }

    pub fn with_tool_bridge(mut self, tool_bridge: ToolBridgeMode) -> Self {
        self.tool_bridge = tool_bridge;
        self
    }

    pub fn with_capture_grace(mut self, capture_grace: Duration) -> Self {
        self.capture_grace = capture_grace;
        self
    }
}

/// Builds ACP `session/prompt` content blocks with text plus any validated inline images.
pub fn build_acp_prompt_blocks(prompt: &str, images: &[ImageAttachment]) -> Vec<Value> {
    let mut blocks = Vec::with_capacity(1 + images.len());
    blocks.push(json!({
        "type": "text",
        "text": prompt,
    }));
    for img in images {
        blocks.push(json!({
            "type": "image",
            "mimeType": img.media_type,
            "data": img.data_base64,
        }));
    }
    blocks
}

fn collect_message_images(messages: &[CanonicalMessage]) -> Vec<ImageAttachment> {
    messages.iter().flat_map(|m| m.images.clone()).collect()
}

/// Builds `params` for ACP `session/new`, attaching `mcp_server` when MCP bridging is active.
pub fn build_acp_session_new_params(cwd: &Path, mcp_server: Option<Value>) -> Value {
    let mcp_servers = mcp_server.into_iter().collect::<Vec<_>>();
    json!({
        "cwd": cwd.to_string_lossy(),
        "mcpServers": mcp_servers,
    })
}

/// Returns `true` only when MCP bridging is active and exact structured identifiers match
/// [`MCP_SERVER_NAME`]. Never trusts free-text `title` (D-03, prohibition P1).
pub fn is_allowed_mcp_permission(
    mcp_active: bool,
    mcp_server: Option<&str>,
    tool_name: Option<&str>,
) -> bool {
    if !mcp_active {
        return false;
    }
    if let Some(server) = mcp_server {
        return server == MCP_SERVER_NAME;
    }
    if let Some(name) = tool_name {
        let mcp_prefix = format!("mcp__{MCP_SERVER_NAME}__");
        let slash_prefix = format!("{MCP_SERVER_NAME}/");
        let call_prefix = format!("{MCP_SERVER_NAME}(");
        return name.starts_with(&mcp_prefix)
            || name.starts_with(&slash_prefix)
            || name.starts_with(&call_prefix);
    }
    false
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
    PermissionRequest {
        id: u64,
        tool_name: Option<String>,
        mcp_server: Option<String>,
        options: Value,
    },
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<String>,
    },
    Ignore,
}

/// Parses one NDJSON line from an ACP server.
///
/// Server-initiated `session/request_permission` calls are classified before the generic `id`
/// response branch so they are never misclassified as `Response` or `PromptComplete`.
/// Pre-prompt `session/update` notifications are ignored whenever `active_prompt_id` is `None`.
pub fn parse_acp_line(line: &str, active_prompt_id: Option<u64>) -> AcpLineAction {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return AcpLineAction::Ignore;
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return AcpLineAction::Ignore;
    };

    if val.get("method").and_then(Value::as_str) == Some("session/request_permission")
        && let Some(id) = val.get("id").and_then(Value::as_u64)
    {
        let params = val.get("params");
        let tool_call = params.and_then(|p| p.get("toolCall"));
        let mcp_server = params
            .and_then(|p| {
                p.get("mcpServer")
                    .or_else(|| p.get("serverName"))
                    .or_else(|| {
                        tool_call.and_then(|tc| {
                            tc.get("mcpServer")
                                .or_else(|| tc.get("serverName"))
                                .or_else(|| {
                                    tc.get("_meta").and_then(|m| {
                                        m.get("mcpServer").or_else(|| m.get("server"))
                                    })
                                })
                        })
                    })
            })
            .and_then(Value::as_str)
            .map(str::to_owned);
        let tool_name = params
            .and_then(|p| {
                p.get("toolName").or_else(|| p.get("name")).or_else(|| {
                    tool_call.and_then(|tc| {
                        tc.get("toolName").or_else(|| tc.get("name")).or_else(|| {
                            tc.get("_meta")
                                .and_then(|m| m.get("toolName").or_else(|| m.get("tool")))
                        })
                    })
                })
            })
            .and_then(Value::as_str)
            .map(str::to_owned);
        let options = params
            .and_then(|p| p.get("options"))
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        return AcpLineAction::PermissionRequest {
            id,
            tool_name,
            mcp_server,
            options,
        };
    }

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

fn permission_reply(id: u64, options: &Value, allow: bool) -> Value {
    let selected = options.as_array().and_then(|opts| {
        let preferred_kinds: &[&str] = if allow {
            &["allow_once", "allow_always"]
        } else {
            &["reject_once", "reject_always"]
        };
        for kind in preferred_kinds {
            if let Some(opt_id) = opts
                .iter()
                .find(|o| o.get("kind").and_then(Value::as_str) == Some(*kind))
                .and_then(|o| o.get("optionId").and_then(Value::as_str))
            {
                return Some(opt_id.to_owned());
            }
        }
        let fallback_prefixes: &[&str] = if allow {
            &["allow"]
        } else {
            &["reject", "deny"]
        };
        opts.iter()
            .find(|o| {
                o.get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| fallback_prefixes.iter().any(|p| k.starts_with(p)))
            })
            .and_then(|o| o.get("optionId").and_then(Value::as_str))
            .map(str::to_owned)
    });

    let outcome = match selected {
        Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
        None => json!({ "outcome": "cancelled" }),
    };

    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "outcome": outcome }
    })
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
    req: CanonicalRequest,
    tool_bridge: ToolBridgeMode,
    tx: mpsc::Sender<Result<CanonicalEvent, BackendError>>,
}

/// Persistent warm JSON-RPC 2.0 ACP backend driving `copilot --acp` or `agy acp`.
#[derive(Clone)]
pub struct AcpBackend {
    cmd_tx: mpsc::Sender<AcpCommand>,
    tool_bridge: ToolBridgeMode,
}

impl AcpBackend {
    pub fn new(config: AcpConfig) -> Self {
        let tool_bridge = config.tool_bridge;
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        tokio::spawn(actor_loop(config, cmd_rx));
        Self {
            cmd_tx,
            tool_bridge,
        }
    }
}

impl Backend for AcpBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        self.cmd_tx
            .send(AcpCommand {
                req,
                tool_bridge: self.tool_bridge,
                tx,
            })
            .await
            .map_err(|_| BackendError::ChannelClosed)?;
        Ok(rx)
    }
}

enum PromptBridge<'a> {
    None,
    Mcp(&'a McpBridge),
    Xml(&'a mut XmlToolCallParser),
}

struct AcpProcess {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    _isolated_home: Option<TempDir>,
    next_id: u64,
}

impl AcpProcess {
    async fn spawn(config: &AcpConfig) -> Result<Self, BackendError> {
        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args)
            .envs(config.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let isolated_home = if config.isolate_copilot_home {
            let temp_dir = TempDir::new()?;
            cmd.env("COPILOT_HOME", temp_dir.path());
            Some(temp_dir)
        } else {
            None
        };
        let mut child = crate::backend::spawn_command_with_retry(&mut cmd, config.backend).await?;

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
            _isolated_home: isolated_home,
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

        tokio::time::timeout(Duration::from_secs(15), self.await_response(backend, id))
            .await
            .map_err(|_| BackendError::Protocol(format!("{backend} initialize timed out")))?
            .map(|_| ())
    }

    async fn new_session(
        &mut self,
        config: &AcpConfig,
        mcp_server: Option<Value>,
    ) -> Result<String, BackendError> {
        let id = self.alloc_id();
        let params = build_acp_session_new_params(&config.cwd, mcp_server);
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/new",
            "params": params,
        }))
        .await?;

        let result = tokio::time::timeout(
            Duration::from_secs(15),
            self.await_response(config.backend, id),
        )
        .await
        .map_err(|_| {
            BackendError::Protocol(format!("{} session/new timed out", config.backend))
        })??;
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
                AcpLineAction::PermissionRequest { id, options, .. } => {
                    let reply = permission_reply(id, &options, false);
                    let _ = self.send_json(&reply).await;
                }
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

    async fn send_cancel(&mut self, session_id: &str) {
        let _ = self
            .send_json(&json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session_id }
            }))
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_prompt(
        &mut self,
        backend: BackendId,
        session_id: &str,
        prompt: &str,
        images: &[ImageAttachment],
        mut bridge: PromptBridge<'_>,
        tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
        emitted_output: &mut bool,
        mut captured_text: Option<&mut String>,
    ) -> Result<bool, BackendError> {
        let prompt_id = self.alloc_id();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": build_acp_prompt_blocks(prompt, images),
            }
        }))
        .await?;

        loop {
            let maybe_line = if let PromptBridge::Mcp(mcp) = &bridge {
                tokio::select! {
                    calls = mcp.wait_for_calls() => {
                        self.send_cancel(session_id).await;
                        let drained = mcp.take_captured();
                        let final_calls = if drained.is_empty() { calls } else { drained };
                        emit_tool_calls(tx, &final_calls, Usage::default()).await;
                        *emitted_output = true;
                        // Unread frames from the cancelled turn must not bleed into the next request.
                        return Ok(false);
                    }
                    line_res = self.lines.next_line() => line_res?,
                }
            } else {
                self.lines.next_line().await?
            };

            let Some(line) = maybe_line else {
                if let PromptBridge::Mcp(mcp) = &bridge {
                    let captured = mcp.take_captured();
                    if !captured.is_empty() {
                        emit_tool_calls(tx, &captured, Usage::default()).await;
                        *emitted_output = true;
                        return Ok(false);
                    }
                }
                return Err(self.exited_error(backend).await);
            };

            match parse_acp_line(&line, Some(prompt_id)) {
                AcpLineAction::PermissionRequest {
                    id,
                    tool_name,
                    mcp_server,
                    options,
                } => {
                    let allow = is_allowed_mcp_permission(
                        matches!(bridge, PromptBridge::Mcp(_)),
                        mcp_server.as_deref(),
                        tool_name.as_deref(),
                    );
                    let reply = permission_reply(id, &options, allow);
                    self.send_json(&reply).await?;
                }
                AcpLineAction::TextDelta(text) => {
                    if let PromptBridge::Xml(xp) = &mut bridge {
                        for ev in xp.push(&text)? {
                            if let CanonicalEvent::TextDelta(ref chunk) = ev
                                && let Some(buf) = captured_text.as_deref_mut()
                            {
                                buf.push_str(chunk);
                            }
                            if matches!(
                                ev,
                                CanonicalEvent::TextDelta(_) | CanonicalEvent::ToolCallStart { .. }
                            ) {
                                *emitted_output = true;
                            }
                            if tx.send(Ok(ev)).await.is_err() {
                                return Ok(false);
                            }
                        }
                    } else {
                        if let Some(buf) = captured_text.as_deref_mut() {
                            buf.push_str(&text);
                        }
                        *emitted_output = true;
                        if tx.send(Ok(CanonicalEvent::TextDelta(text))).await.is_err() {
                            return Ok(false);
                        }
                    }
                }
                AcpLineAction::PromptComplete {
                    usage,
                    mut stop_reason,
                } => {
                    match &mut bridge {
                        PromptBridge::Mcp(mcp) => {
                            let captured = mcp.take_captured();
                            if !captured.is_empty() {
                                emit_tool_calls(tx, &captured, usage.unwrap_or_default()).await;
                                *emitted_output = true;
                                return Ok(true);
                            }
                        }
                        PromptBridge::Xml(xp) => {
                            for ev in xp.finish()? {
                                if let CanonicalEvent::TextDelta(ref chunk) = ev
                                    && let Some(buf) = captured_text.as_deref_mut()
                                {
                                    buf.push_str(chunk);
                                }
                                if matches!(
                                    ev,
                                    CanonicalEvent::TextDelta(_)
                                        | CanonicalEvent::ToolCallStart { .. }
                                ) {
                                    *emitted_output = true;
                                }
                                if tx.send(Ok(ev)).await.is_err() {
                                    return Ok(false);
                                }
                            }
                            if xp.emitted_tool_calls() > 0 && stop_reason == StopReason::EndTurn {
                                stop_reason = StopReason::ToolUse;
                            }
                        }
                        PromptBridge::None => {}
                    }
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

    async fn shutdown_gracefully(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_millis(100), self.child.wait()).await;
    }
}

fn clear_worker(process: &mut Option<AcpProcess>, session_cache: &mut SessionCache<String>) {
    *process = None;
    session_cache.clear();
}

async fn actor_loop(config: AcpConfig, mut cmd_rx: mpsc::Receiver<AcpCommand>) {
    let mut process: Option<AcpProcess> = None;
    let mut session_cache = SessionCache::new(DEFAULT_SESSION_CACHE_CAPACITY, DEFAULT_SESSION_TTL);

    while let Some(cmd) = cmd_rx.recv().await {
        let result = handle_command(&config, &mut process, &mut session_cache, &cmd).await;
        if let Err(err) = result {
            warn!(backend = %config.backend, error = %err, "ACP request failed; resetting worker");
            clear_worker(&mut process, &mut session_cache);
            let _ = cmd.tx.send(Err(err)).await;
        }
    }
}

async fn ensure_session(
    config: &AcpConfig,
    process: &mut Option<AcpProcess>,
    session_cache: &mut SessionCache<String>,
    mcp_server: Option<Value>,
    respawn_on_session_error: bool,
) -> Result<String, BackendError> {
    let reused = match process.as_mut() {
        Some(proc) => proc.is_alive(),
        None => false,
    };
    if !reused {
        clear_worker(process, session_cache);
    }

    if reused {
        match process
            .as_mut()
            .expect("checked Some")
            .new_session(config, mcp_server.clone())
            .await
        {
            Ok(id) => Ok(id),
            Err(err) if respawn_on_session_error => {
                debug!(
                    backend = %config.backend,
                    error = %err,
                    "session/new failed on warm worker; respawning"
                );
                clear_worker(process, session_cache);
                *process = Some(AcpProcess::spawn(config).await?);
                process
                    .as_mut()
                    .expect("just spawned")
                    .new_session(config, mcp_server)
                    .await
            }
            Err(err) => Err(err),
        }
    } else {
        session_cache.clear();
        *process = Some(AcpProcess::spawn(config).await?);
        process
            .as_mut()
            .expect("just spawned")
            .new_session(config, mcp_server)
            .await
    }
}

async fn handle_command(
    config: &AcpConfig,
    process: &mut Option<AcpProcess>,
    session_cache: &mut SessionCache<String>,
    cmd: &AcpCommand,
) -> Result<(), BackendError> {
    let effective_tools: Vec<ToolDefinition> =
        cmd.req.effective_tools().into_iter().cloned().collect();
    let mut base_prompt = render_prompt(&cmd.req);
    if let Some(json_prompt) = build_json_output_prompt(&cmd.req.output_format) {
        append_section(&mut base_prompt, &json_prompt);
    }

    let mut emitted_output = false;

    if effective_tools.is_empty() {
        return run_cached_acp_turn(
            config,
            process,
            session_cache,
            cmd,
            &base_prompt,
            false,
            &mut emitted_output,
        )
        .await;
    }

    match cmd.tool_bridge {
        ToolBridgeMode::Mcp => {
            run_mcp_turn(
                config,
                process,
                session_cache,
                cmd,
                &effective_tools,
                &base_prompt,
                &mut emitted_output,
            )
            .await
        }
        ToolBridgeMode::Xml => {
            run_xml_turn(
                config,
                process,
                session_cache,
                cmd,
                &effective_tools,
                &base_prompt,
                &mut emitted_output,
            )
            .await
        }
        ToolBridgeMode::Auto => {
            if let Err(err) = run_mcp_turn(
                config,
                process,
                session_cache,
                cmd,
                &effective_tools,
                &base_prompt,
                &mut emitted_output,
            )
            .await
            {
                if emitted_output {
                    return Err(err);
                }
                warn!(
                    backend = %config.backend,
                    error = %err,
                    "ACP MCP turn failed pre-flush; falling back to XML mode"
                );
                if let Some(proc) = process.as_mut()
                    && !proc.is_alive()
                {
                    clear_worker(process, session_cache);
                }
                run_xml_turn(
                    config,
                    process,
                    session_cache,
                    cmd,
                    &effective_tools,
                    &base_prompt,
                    &mut emitted_output,
                )
                .await
            } else {
                Ok(())
            }
        }
    }
}

async fn run_cached_acp_turn(
    config: &AcpConfig,
    process: &mut Option<AcpProcess>,
    session_cache: &mut SessionCache<String>,
    cmd: &AcpCommand,
    full_prompt: &str,
    use_xml: bool,
    emitted_output: &mut bool,
) -> Result<(), BackendError> {
    if !process.as_mut().is_some_and(AcpProcess::is_alive) {
        clear_worker(process, session_cache);
    }

    let warm_match = if process.is_some() {
        session_cache.take_match(&cmd.req, Instant::now())
    } else {
        None
    };

    if let Some(matched) = warm_match {
        debug!(
            backend = %config.backend,
            session_id = %matched.value,
            delta_start = matched.delta_start,
            "reusing warm ACP session"
        );
        let delta_prompt = render_delta_prompt(&cmd.req.messages[matched.delta_start..]);
        let delta_images = collect_message_images(&cmd.req.messages[matched.delta_start..]);
        let mut assistant_text = String::new();
        let mut xml_parser = use_xml.then(|| {
            XmlToolCallParser::new().with_allowed_tools(
                cmd.req
                    .effective_tools()
                    .into_iter()
                    .map(|t| t.name.clone()),
            )
        });
        let bridge = match xml_parser.as_mut() {
            Some(xp) => PromptBridge::Xml(xp),
            None => PromptBridge::None,
        };
        let run_res = process
            .as_mut()
            .expect("process alive")
            .run_prompt(
                config.backend,
                &matched.value,
                &delta_prompt,
                &delta_images,
                bridge,
                &cmd.tx,
                emitted_output,
                Some(&mut assistant_text),
            )
            .await;

        match run_res {
            Ok(true) => {
                let emitted_tool_calls = xml_parser
                    .as_ref()
                    .is_some_and(|xp| xp.emitted_tool_calls() > 0);
                if !emitted_tool_calls {
                    session_cache.insert(&cmd.req, &assistant_text, matched.value, Instant::now());
                }
                return Ok(());
            }
            Ok(false) => {
                clear_worker(process, session_cache);
                return Ok(());
            }
            Err(err) if !*emitted_output => {
                debug!(
                    backend = %config.backend,
                    session_id = %matched.value,
                    error = %err,
                    "warm ACP session failed pre-flush; retrying with fresh session"
                );
                if matches!(
                    err,
                    BackendError::Io(_) | BackendError::ProcessExited { .. }
                ) || !process.as_mut().is_some_and(AcpProcess::is_alive)
                {
                    clear_worker(process, session_cache);
                }
            }
            Err(err) => return Err(err),
        }
    }

    let session_id = ensure_session(config, process, session_cache, None, true).await?;
    let all_images = collect_message_images(&cmd.req.messages);
    let mut assistant_text = String::new();
    let mut xml_parser = use_xml.then(|| {
        XmlToolCallParser::new().with_allowed_tools(
            cmd.req
                .effective_tools()
                .into_iter()
                .map(|t| t.name.clone()),
        )
    });
    let bridge = match xml_parser.as_mut() {
        Some(xp) => PromptBridge::Xml(xp),
        None => PromptBridge::None,
    };
    let keep_warm = process
        .as_mut()
        .expect("process alive")
        .run_prompt(
            config.backend,
            &session_id,
            full_prompt,
            &all_images,
            bridge,
            &cmd.tx,
            emitted_output,
            Some(&mut assistant_text),
        )
        .await?;

    if keep_warm {
        let emitted_tool_calls = xml_parser
            .as_ref()
            .is_some_and(|xp| xp.emitted_tool_calls() > 0);
        if !emitted_tool_calls {
            session_cache.insert(&cmd.req, &assistant_text, session_id, Instant::now());
        }
    } else {
        clear_worker(process, session_cache);
    }
    Ok(())
}

async fn run_mcp_turn(
    config: &AcpConfig,
    process: &mut Option<AcpProcess>,
    session_cache: &mut SessionCache<String>,
    cmd: &AcpCommand,
    effective_tools: &[ToolDefinition],
    base_prompt: &str,
    emitted_output: &mut bool,
) -> Result<(), BackendError> {
    let bridge = McpBridge::start(effective_tools.to_vec(), config.capture_grace).await?;
    let mut prompt = base_prompt.to_owned();
    if let Some(directive) = build_mcp_tool_choice_prompt(&cmd.req.tool_choice) {
        append_section(&mut prompt, &directive);
    }
    if let Some(history_guide) = build_tool_history_prompt(&cmd.req) {
        append_section(&mut prompt, &history_guide);
    }

    let respawn_on_err = cmd.tool_bridge != ToolBridgeMode::Auto;
    let session_id = ensure_session(
        config,
        process,
        session_cache,
        Some(bridge.acp_mcp_server_entry()),
        respawn_on_err,
    )
    .await?;

    let all_images = collect_message_images(&cmd.req.messages);
    let run_res = process
        .as_mut()
        .expect("process alive")
        .run_prompt(
            config.backend,
            &session_id,
            &prompt,
            &all_images,
            PromptBridge::Mcp(&bridge),
            &cmd.tx,
            emitted_output,
            None,
        )
        .await;

    match run_res {
        Ok(keep_warm) => {
            if !keep_warm {
                session_cache.clear();
                if let Some(proc) = process.take() {
                    tokio::spawn(proc.shutdown_gracefully());
                }
            }
            Ok(())
        }
        Err(err) => {
            clear_worker(process, session_cache);
            Err(err)
        }
    }
}

async fn run_xml_turn(
    config: &AcpConfig,
    process: &mut Option<AcpProcess>,
    session_cache: &mut SessionCache<String>,
    cmd: &AcpCommand,
    effective_tools: &[ToolDefinition],
    base_prompt: &str,
    emitted_output: &mut bool,
) -> Result<(), BackendError> {
    let mut prompt = base_prompt.to_owned();
    let refs: Vec<&ToolDefinition> = effective_tools.iter().collect();
    let xml_prompt = build_xml_tool_prompt(&refs, &cmd.req.tool_choice);
    append_section(&mut prompt, &xml_prompt);
    if let Some(history_guide) = build_tool_history_prompt(&cmd.req) {
        append_section(&mut prompt, &history_guide);
    }

    run_cached_acp_turn(
        config,
        process,
        session_cache,
        cmd,
        &prompt,
        true,
        emitted_output,
    )
    .await
}
