use std::collections::VecDeque;
use std::fmt;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::backend::pool::classify_rate_limit;
use crate::backend::{
    Backend, append_system_section, build_mcp_tool_choice_prompt, build_tool_history_prompt,
    emit_tool_calls, render_prompt_with_system,
};
use crate::bridge::mcp::{DEFAULT_MCP_CAPTURE_GRACE, MCP_SERVER_NAME, McpBridge};
use crate::bridge::xml::{XmlToolCallParser, build_json_output_prompt, build_xml_tool_prompt};
use crate::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, ImageAttachment, OutputFormat,
    ReasoningSignature, ReasoningSignatureKind, StopReason, ToolBridgeMode, ToolDefinition, Usage,
};
use crate::session::{DEFAULT_SESSION_TTL, SessionCache, render_delta_prompt};

const EVENT_CHANNEL_CAPACITY: usize = 64;
const MAX_STDERR_LINES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptMode {
    Plain,
    Mcp,
    Xml,
}

enum AttemptOutcome {
    Completed {
        deferred_end: Option<(Usage, StopReason)>,
        saw_structured_output: bool,
    },
    Disconnected,
}

/// Builds exact CLI arguments for `claude -p`.
///
/// Keeps `-p <prompt>` ahead of variadic flags (`--tools`, `--allowedTools`) so the prompt is
/// never consumed as a tool name, disables built-in host tools, and attaches MCP flags only when
/// `mcp_config_path` is provided and `effective_tools` is non-empty (D-03, D-04, D-05).
pub fn build_claude_args(
    req: &CanonicalRequest,
    prompt: &str,
    mcp_config_path: Option<&Path>,
    allowed_mcp_tools: &[String],
) -> Vec<String> {
    let leading_dash_prompt = prompt.starts_with('-');
    let mut args = if leading_dash_prompt {
        vec!["-p".to_owned()]
    } else {
        vec!["-p".to_owned(), prompt.to_owned()]
    };
    args.extend([
        "--setting-sources".to_owned(),
        String::new(),
        "--no-session-persistence".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--include-partial-messages".to_owned(),
        "--verbose".to_owned(),
        "--tools".to_owned(),
        String::new(),
        "--disable-slash-commands".to_owned(),
        "--permission-mode".to_owned(),
        "dontAsk".to_owned(),
    ]);

    if req.model.starts_with("claude-") {
        args.push("--model".to_owned());
        args.push(req.model.clone());
    }

    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        args.push("--system-prompt".to_owned());
        args.push(sys.to_owned());
    }

    if let OutputFormat::JsonSchema { schema, .. } = &req.output_format {
        args.push("--json-schema".to_owned());
        args.push(serde_json::to_string(schema).unwrap_or_else(|_| "{}".to_owned()));
    }

    if let Some(config_path) = mcp_config_path
        && !req.effective_tools().is_empty()
    {
        args.push("--strict-mcp-config".to_owned());
        args.push("--mcp-config".to_owned());
        args.push(config_path.to_string_lossy().into_owned());
        if !allowed_mcp_tools.is_empty() {
            args.push("--allowedTools".to_owned());
            args.push(allowed_mcp_tools.join(","));
        }
    }

    if leading_dash_prompt {
        args.push("--".to_owned());
        args.push(prompt.to_owned());
    }

    args
}

/// Builds CLI arguments for persistent `claude -p --input-format stream-json` warm workers.
pub fn build_claude_stream_json_args(req: &CanonicalRequest) -> Vec<String> {
    let mut args = vec![
        "-p".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--include-partial-messages".to_owned(),
        "--verbose".to_owned(),
        "--setting-sources".to_owned(),
        String::new(),
        "--no-session-persistence".to_owned(),
        "--tools".to_owned(),
        String::new(),
        "--disable-slash-commands".to_owned(),
        "--permission-mode".to_owned(),
        "dontAsk".to_owned(),
    ];

    if req.model.starts_with("claude-") {
        args.push("--model".to_owned());
        args.push(req.model.clone());
    }

    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        args.push("--system-prompt".to_owned());
        args.push(sys.to_owned());
    }

    args
}

fn can_use_warm_stream_json(req: &CanonicalRequest, tool_bridge: ToolBridgeMode) -> bool {
    if matches!(req.output_format, OutputFormat::JsonSchema { .. }) {
        return false;
    }
    if !req.effective_tools().is_empty() && tool_bridge != ToolBridgeMode::Xml {
        return false;
    }
    true
}

enum WarmTurnOutcome {
    Completed { assistant_text: String },
    Disconnected,
}

struct WarmClaudeSlot {
    process: WarmClaudeProcess,
    session_cache: SessionCache<()>,
}

struct WarmClaudeProcess {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl WarmClaudeProcess {
    async fn spawn(program: &str, req: &CanonicalRequest) -> Result<Self, BackendError> {
        let args = build_claude_stream_json_args(req);
        let mut cmd = Command::new(program);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child =
            crate::backend::spawn_command_with_retry(&mut cmd, BackendId::Claude).await?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| BackendError::Protocol("claude stdin pipe unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BackendError::Protocol("claude stdout pipe unavailable".to_owned()))?;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));

        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!(backend = "claude", stderr = %line, "warm claude stderr");
                    if let Ok(mut guard) = tail.lock() {
                        if guard.len() == MAX_STDERR_LINES {
                            guard.pop_front();
                        }
                        guard.push_back(line);
                    }
                }
            });
        }

        Ok(Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            stderr_tail,
        })
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn stderr_summary(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|guard| guard.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }

    fn exited_error(&mut self) -> BackendError {
        let status = self.child.try_wait().ok().flatten().and_then(|s| s.code());
        BackendError::ProcessExited {
            backend: BackendId::Claude,
            status,
            stderr: self.stderr_summary(),
        }
    }

    async fn send_user_message(
        &mut self,
        content: &str,
        images: &[ImageAttachment],
    ) -> Result<(), BackendError> {
        let message_content = if images.is_empty() {
            json!(content)
        } else {
            let mut blocks = Vec::with_capacity(images.len() + 1);
            if !content.is_empty() {
                blocks.push(json!({ "type": "text", "text": content }));
            }
            for img in images {
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": img.media_type,
                        "data": img.data_base64,
                    }
                }));
            }
            Value::Array(blocks)
        };
        let frame = json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": message_content,
            }
        });
        let mut line = serde_json::to_string(&frame)
            .map_err(|e| BackendError::Protocol(format!("failed serializing claude frame: {e}")))?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn run_turn(
        &mut self,
        prompt: &str,
        images: &[ImageAttachment],
        mut xml_parser: Option<&mut XmlToolCallParser>,
        tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
        emitted_output: &mut bool,
    ) -> Result<WarmTurnOutcome, BackendError> {
        self.send_user_message(prompt, images).await?;

        let mut parser = ClaudeStreamParser::default();
        let mut assistant_text = String::new();

        loop {
            let Some(line) = self.lines.next_line().await? else {
                return Err(self.exited_error());
            };

            let events = parser.parse_line(&line)?;
            for event in events {
                match event {
                    CanonicalEvent::TextDelta(text) => {
                        if let Some(xp) = xml_parser.as_deref_mut() {
                            for ev in xp.push(&text)? {
                                if let CanonicalEvent::TextDelta(ref chunk) = ev {
                                    assistant_text.push_str(chunk);
                                }
                                if matches!(
                                    ev,
                                    CanonicalEvent::TextDelta(_)
                                        | CanonicalEvent::ToolCallStart { .. }
                                ) {
                                    *emitted_output = true;
                                }
                                if tx.send(Ok(ev)).await.is_err() {
                                    return Ok(WarmTurnOutcome::Disconnected);
                                }
                            }
                        } else {
                            assistant_text.push_str(&text);
                            *emitted_output = true;
                            if tx.send(Ok(CanonicalEvent::TextDelta(text))).await.is_err() {
                                return Ok(WarmTurnOutcome::Disconnected);
                            }
                        }
                    }
                    CanonicalEvent::Done { mut stop_reason } => {
                        if let Some(xp) = xml_parser.as_deref_mut() {
                            for ev in xp.finish()? {
                                if let CanonicalEvent::TextDelta(ref chunk) = ev {
                                    assistant_text.push_str(chunk);
                                }
                                if matches!(
                                    ev,
                                    CanonicalEvent::TextDelta(_)
                                        | CanonicalEvent::ToolCallStart { .. }
                                ) {
                                    *emitted_output = true;
                                }
                                if tx.send(Ok(ev)).await.is_err() {
                                    return Ok(WarmTurnOutcome::Disconnected);
                                }
                            }
                            if xp.emitted_tool_calls() > 0 && stop_reason == StopReason::EndTurn {
                                stop_reason = StopReason::ToolUse;
                            }
                        }
                        if tx
                            .send(Ok(CanonicalEvent::Done { stop_reason }))
                            .await
                            .is_err()
                        {
                            return Ok(WarmTurnOutcome::Disconnected);
                        }
                    }
                    other => {
                        if matches!(other, CanonicalEvent::ToolCallStart { .. }) {
                            *emitted_output = true;
                        }
                        if tx.send(Ok(other)).await.is_err() {
                            return Ok(WarmTurnOutcome::Disconnected);
                        }
                    }
                }
            }

            if parser.saw_result() {
                return Ok(WarmTurnOutcome::Completed { assistant_text });
            }
        }
    }
}

/// Spawns the official `claude` CLI in subscription-authenticated streaming print mode.
#[derive(Clone)]
pub struct ClaudeCliBackend {
    program: String,
    tool_bridge: ToolBridgeMode,
    capture_grace: Duration,
    warm_slot: Arc<tokio::sync::Mutex<Option<WarmClaudeSlot>>>,
}

impl fmt::Debug for ClaudeCliBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeCliBackend")
            .field("program", &self.program)
            .field("tool_bridge", &self.tool_bridge)
            .field("capture_grace", &self.capture_grace)
            .finish_non_exhaustive()
    }
}

impl Default for ClaudeCliBackend {
    fn default() -> Self {
        Self {
            program: "claude".to_owned(),
            tool_bridge: ToolBridgeMode::Auto,
            capture_grace: DEFAULT_MCP_CAPTURE_GRACE,
            warm_slot: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }
}

impl ClaudeCliBackend {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            tool_bridge: ToolBridgeMode::Auto,
            capture_grace: DEFAULT_MCP_CAPTURE_GRACE,
            warm_slot: Arc::new(tokio::sync::Mutex::new(None)),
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

impl Backend for ClaudeCliBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let program = self.program.clone();
        let tool_bridge = self.tool_bridge;
        let capture_grace = self.capture_grace;
        let warm_slot = Arc::clone(&self.warm_slot);
        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            let effective_tools: Vec<ToolDefinition> =
                req.effective_tools().into_iter().cloned().collect();
            let mut emitted_output = false;

            if can_use_warm_stream_json(&req, tool_bridge) {
                run_claude_warm_turn(
                    &program,
                    &warm_slot,
                    &req,
                    &effective_tools,
                    &tx,
                    &mut emitted_output,
                )
                .await;
                return;
            }

            let orig_output_format = req.output_format.clone();
            let modes: &[AttemptMode] = if effective_tools.is_empty() {
                &[AttemptMode::Plain]
            } else {
                match tool_bridge {
                    ToolBridgeMode::Mcp => &[AttemptMode::Mcp],
                    ToolBridgeMode::Xml => &[AttemptMode::Xml],
                    ToolBridgeMode::Auto => &[AttemptMode::Mcp, AttemptMode::Xml],
                }
            };

            for (idx, &mode) in modes.iter().enumerate() {
                let has_fallback = idx + 1 < modes.len();
                let attempt_res = run_claude_attempt(
                    &program,
                    &req,
                    &effective_tools,
                    mode,
                    true,
                    capture_grace,
                    &tx,
                    &mut emitted_output,
                )
                .await;

                match attempt_res {
                    Ok(AttemptOutcome::Disconnected) => return,
                    Ok(AttemptOutcome::Completed {
                        deferred_end,
                        saw_structured_output,
                    }) => {
                        if matches!(orig_output_format, OutputFormat::JsonSchema { .. })
                            && !emitted_output
                            && !saw_structured_output
                        {
                            debug!(
                                backend = "claude",
                                "claude --json-schema returned no structured output; retrying with prompt guidance"
                            );
                            match run_claude_attempt(
                                &program,
                                &req,
                                &effective_tools,
                                mode,
                                false,
                                capture_grace,
                                &tx,
                                &mut emitted_output,
                            )
                            .await
                            {
                                Ok(AttemptOutcome::Disconnected) => return,
                                Ok(AttemptOutcome::Completed { deferred_end, .. }) => {
                                    if let Some((usage, stop_reason)) = deferred_end {
                                        let _ = tx.send(Ok(CanonicalEvent::Usage(usage))).await;
                                        let _ =
                                            tx.send(Ok(CanonicalEvent::Done { stop_reason })).await;
                                    }
                                    return;
                                }
                                Err(err) => {
                                    let _ = tx.send(Err(err)).await;
                                    return;
                                }
                            }
                        }

                        if let Some((usage, stop_reason)) = deferred_end {
                            let _ = tx.send(Ok(CanonicalEvent::Usage(usage))).await;
                            let _ = tx.send(Ok(CanonicalEvent::Done { stop_reason })).await;
                        }
                        return;
                    }
                    Err(err) => {
                        if has_fallback && !emitted_output {
                            warn!(
                                backend = "claude",
                                error = %err,
                                "MCP bridge attempt failed pre-flush; falling back to XML mode"
                            );
                            continue;
                        }
                        if matches!(orig_output_format, OutputFormat::JsonSchema { .. })
                            && !emitted_output
                        {
                            debug!(
                                backend = "claude",
                                error = %err,
                                "claude --json-schema attempt failed pre-flush; retrying with prompt guidance"
                            );
                            match run_claude_attempt(
                                &program,
                                &req,
                                &effective_tools,
                                mode,
                                false,
                                capture_grace,
                                &tx,
                                &mut emitted_output,
                            )
                            .await
                            {
                                Ok(AttemptOutcome::Disconnected) => return,
                                Ok(AttemptOutcome::Completed { deferred_end, .. }) => {
                                    if let Some((usage, stop_reason)) = deferred_end {
                                        let _ = tx.send(Ok(CanonicalEvent::Usage(usage))).await;
                                        let _ =
                                            tx.send(Ok(CanonicalEvent::Done { stop_reason })).await;
                                    }
                                    return;
                                }
                                Err(retry_err) => {
                                    let _ = tx.send(Err(retry_err)).await;
                                    return;
                                }
                            }
                        }
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                }
            }
        });

        Ok(rx)
    }
}

async fn run_claude_warm_turn(
    program: &str,
    warm_slot: &tokio::sync::Mutex<Option<WarmClaudeSlot>>,
    req: &CanonicalRequest,
    effective_tools: &[ToolDefinition],
    tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
    emitted_output: &mut bool,
) {
    let mut guard = warm_slot.lock().await;

    let mut effective_req = req.clone();
    if matches!(req.output_format, OutputFormat::JsonObject)
        && let Some(guide) = build_json_output_prompt(&req.output_format)
    {
        effective_req.system = Some(append_system_section(
            effective_req.system.as_deref(),
            &guide,
        ));
    }
    if !effective_tools.is_empty() {
        let refs: Vec<&ToolDefinition> = effective_tools.iter().collect();
        let xml_prompt = build_xml_tool_prompt(&refs, &effective_req.tool_choice);
        if !xml_prompt.is_empty() {
            effective_req.system = Some(append_system_section(
                effective_req.system.as_deref(),
                &xml_prompt,
            ));
        }
        if let Some(history_guide) = build_tool_history_prompt(&effective_req) {
            effective_req.system = Some(append_system_section(
                effective_req.system.as_deref(),
                &history_guide,
            ));
        }
    }

    let slot_alive = guard.as_mut().is_some_and(|slot| slot.process.is_alive());
    if !slot_alive {
        *guard = None;
    }

    // Prefix mismatch drops `slot`, killing the old child PID via `kill_on_drop(true)`.
    if let Some(mut slot) = guard.take()
        && let Some(matched) = slot.session_cache.take_match(req, Instant::now())
    {
        debug!(
            backend = "claude",
            delta_start = matched.delta_start,
            "reusing warm claude stream-json worker"
        );
        let delta_prompt = render_delta_prompt(&req.messages[matched.delta_start..]);
        let delta_images: Vec<ImageAttachment> = req.messages[matched.delta_start..]
            .iter()
            .flat_map(|m| m.images.iter().cloned())
            .collect();
        let mut xml_parser = (!effective_tools.is_empty()).then(|| {
            XmlToolCallParser::new()
                .with_allowed_tools(effective_tools.iter().map(|t| t.name.clone()))
        });
        let outcome = slot
            .process
            .run_turn(
                &delta_prompt,
                &delta_images,
                xml_parser.as_mut(),
                tx,
                emitted_output,
            )
            .await;

        match outcome {
            Ok(WarmTurnOutcome::Completed { assistant_text }) => {
                let emitted_tool_calls = xml_parser
                    .as_ref()
                    .is_some_and(|xp| xp.emitted_tool_calls() > 0);
                if !emitted_tool_calls {
                    slot.session_cache
                        .insert(req, &assistant_text, (), Instant::now());
                }
                *guard = Some(slot);
                return;
            }
            Ok(WarmTurnOutcome::Disconnected) => return,
            Err(err) => {
                // Drop the dead/errored warm child before checking retry eligibility.
                drop(slot);
                if *emitted_output || classify_rate_limit(&err, Duration::from_secs(60)).is_some() {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
                debug!(
                    backend = "claude",
                    error = %err,
                    "warm claude worker failed pre-flush; retrying with fresh process"
                );
            }
        }
    }

    let mut process = match WarmClaudeProcess::spawn(program, &effective_req).await {
        Ok(proc) => proc,
        Err(err) => {
            let _ = tx.send(Err(err)).await;
            return;
        }
    };

    let full_prompt = render_prompt_with_system(&effective_req, false);
    let full_images: Vec<ImageAttachment> = effective_req
        .messages
        .iter()
        .flat_map(|m| m.images.iter().cloned())
        .collect();
    let mut xml_parser = (!effective_tools.is_empty()).then(XmlToolCallParser::new);
    match process
        .run_turn(
            &full_prompt,
            &full_images,
            xml_parser.as_mut(),
            tx,
            emitted_output,
        )
        .await
    {
        Ok(WarmTurnOutcome::Completed { assistant_text }) => {
            let mut session_cache = SessionCache::new(1, DEFAULT_SESSION_TTL);
            let emitted_tool_calls = xml_parser
                .as_ref()
                .is_some_and(|xp| xp.emitted_tool_calls() > 0);
            if !emitted_tool_calls {
                session_cache.insert(req, &assistant_text, (), Instant::now());
            }
            *guard = Some(WarmClaudeSlot {
                process,
                session_cache,
            });
        }
        Ok(WarmTurnOutcome::Disconnected) => {}
        Err(err) => {
            let _ = tx.send(Err(err)).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_claude_attempt(
    program: &str,
    base_req: &CanonicalRequest,
    effective_tools: &[ToolDefinition],
    mode: AttemptMode,
    use_json_schema_flag: bool,
    capture_grace: Duration,
    tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
    emitted_output: &mut bool,
) -> Result<AttemptOutcome, BackendError> {
    let mut req = base_req.clone();
    let defer_end =
        matches!(base_req.output_format, OutputFormat::JsonSchema { .. }) && use_json_schema_flag;

    match &base_req.output_format {
        OutputFormat::Text => {}
        OutputFormat::JsonObject => {
            if let Some(guide) = build_json_output_prompt(&base_req.output_format) {
                req.system = Some(append_system_section(req.system.as_deref(), &guide));
            }
        }
        OutputFormat::JsonSchema { .. } if !use_json_schema_flag => {
            req.output_format = OutputFormat::Text;
            if let Some(guide) = build_json_output_prompt(&base_req.output_format) {
                req.system = Some(append_system_section(req.system.as_deref(), &guide));
            }
        }
        OutputFormat::JsonSchema { .. } => {}
    }

    let mut mcp_bridge: Option<McpBridge> = None;
    let mut mcp_config_path = None;
    let mut allowed_mcp_tools = Vec::new();
    let mut xml_parser = if mode == AttemptMode::Xml {
        let refs: Vec<&ToolDefinition> = effective_tools.iter().collect();
        let xml_prompt = build_xml_tool_prompt(&refs, &req.tool_choice);
        if !xml_prompt.is_empty() {
            req.system = Some(append_system_section(req.system.as_deref(), &xml_prompt));
        }
        if let Some(history_guide) = build_tool_history_prompt(&req) {
            req.system = Some(append_system_section(req.system.as_deref(), &history_guide));
        }
        Some(
            XmlToolCallParser::new()
                .with_allowed_tools(effective_tools.iter().map(|t| t.name.clone())),
        )
    } else {
        None
    };

    if mode == AttemptMode::Mcp {
        if let Some(directive) = build_mcp_tool_choice_prompt(&req.tool_choice) {
            req.system = Some(append_system_section(req.system.as_deref(), &directive));
        }
        if let Some(history_guide) = build_tool_history_prompt(&req) {
            req.system = Some(append_system_section(req.system.as_deref(), &history_guide));
        }
        let mut bridge = McpBridge::start(effective_tools.to_vec(), capture_grace).await?;
        let path = bridge.write_claude_mcp_config()?;
        allowed_mcp_tools = effective_tools
            .iter()
            .map(|t| format!("mcp__{MCP_SERVER_NAME}__{}", t.name))
            .collect();
        mcp_config_path = Some(path);
        mcp_bridge = Some(bridge);
    }

    let prompt = render_prompt_with_system(&req, false);
    let args = build_claude_args(
        &req,
        &prompt,
        mcp_config_path.as_deref(),
        &allowed_mcp_tools,
    );

    let mut cmd = Command::new(program);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = crate::backend::spawn_command_with_retry(&mut cmd, BackendId::Claude).await?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BackendError::Protocol("claude stdout pipe unavailable".to_owned()))?;
    let stderr = child.stderr.take();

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
    let mut deferred_end: Option<(Usage, StopReason)> = None;

    let read_res: Result<Option<AttemptOutcome>, BackendError> = async {
        loop {
            let maybe_line = if let Some(bridge) = mcp_bridge.as_ref() {
                tokio::select! {
                    calls = bridge.wait_for_calls() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        let drained = bridge.take_captured();
                        let final_calls = if drained.is_empty() { calls } else { drained };
                        if !emit_tool_calls(tx, &final_calls, parser.usage()).await {
                            return Ok(Some(AttemptOutcome::Disconnected));
                        }
                        *emitted_output = true;
                        return Ok(Some(AttemptOutcome::Completed {
                            deferred_end: None,
                            saw_structured_output: false,
                        }));
                    }
                    line_res = lines.next_line() => line_res?,
                }
            } else {
                lines.next_line().await?
            };

            let Some(line) = maybe_line else {
                break;
            };

            let events = parser.parse_line(&line)?;
            for event in events {
                match event {
                    CanonicalEvent::TextDelta(text) => {
                        if let Some(xp) = xml_parser.as_mut() {
                            for ev in xp.push(&text)? {
                                if matches!(
                                    ev,
                                    CanonicalEvent::TextDelta(_)
                                        | CanonicalEvent::ToolCallStart { .. }
                                ) {
                                    *emitted_output = true;
                                }
                                if tx.send(Ok(ev)).await.is_err() {
                                    let _ = child.kill().await;
                                    return Ok(Some(AttemptOutcome::Disconnected));
                                }
                            }
                        } else {
                            *emitted_output = true;
                            if tx.send(Ok(CanonicalEvent::TextDelta(text))).await.is_err() {
                                let _ = child.kill().await;
                                return Ok(Some(AttemptOutcome::Disconnected));
                            }
                        }
                    }
                    CanonicalEvent::Usage(u) => {
                        if !defer_end && tx.send(Ok(CanonicalEvent::Usage(u))).await.is_err() {
                            let _ = child.kill().await;
                            return Ok(Some(AttemptOutcome::Disconnected));
                        }
                    }
                    CanonicalEvent::Done { mut stop_reason } => {
                        if let Some(bridge) = mcp_bridge.as_ref() {
                            let captured = bridge.take_captured();
                            if !captured.is_empty() {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                if !emit_tool_calls(tx, &captured, parser.usage()).await {
                                    return Ok(Some(AttemptOutcome::Disconnected));
                                }
                                *emitted_output = true;
                                return Ok(Some(AttemptOutcome::Completed {
                                    deferred_end: None,
                                    saw_structured_output: false,
                                }));
                            }
                        }
                        if let Some(xp) = xml_parser.as_mut() {
                            for ev in xp.finish()? {
                                if matches!(
                                    ev,
                                    CanonicalEvent::TextDelta(_)
                                        | CanonicalEvent::ToolCallStart { .. }
                                ) {
                                    *emitted_output = true;
                                }
                                if tx.send(Ok(ev)).await.is_err() {
                                    let _ = child.kill().await;
                                    return Ok(Some(AttemptOutcome::Disconnected));
                                }
                            }
                            if xp.emitted_tool_calls() > 0 && stop_reason == StopReason::EndTurn {
                                stop_reason = StopReason::ToolUse;
                            }
                        }
                        if defer_end {
                            deferred_end = Some((parser.usage(), stop_reason));
                        } else if tx
                            .send(Ok(CanonicalEvent::Done { stop_reason }))
                            .await
                            .is_err()
                        {
                            let _ = child.kill().await;
                            return Ok(Some(AttemptOutcome::Disconnected));
                        }
                    }
                    other => {
                        if matches!(other, CanonicalEvent::ToolCallStart { .. }) {
                            *emitted_output = true;
                        }
                        if tx.send(Ok(other)).await.is_err() {
                            let _ = child.kill().await;
                            return Ok(Some(AttemptOutcome::Disconnected));
                        }
                    }
                }
            }
        }
        Ok(None)
    }
    .await;

    match read_res {
        Ok(Some(outcome)) => return Ok(outcome),
        Ok(None) => {}
        Err(err) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }
    }

    if let Some(bridge) = mcp_bridge.as_ref() {
        let captured = bridge.take_captured();
        if !captured.is_empty() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if !emit_tool_calls(tx, &captured, parser.usage()).await {
                return Ok(AttemptOutcome::Disconnected);
            }
            *emitted_output = true;
            return Ok(AttemptOutcome::Completed {
                deferred_end: None,
                saw_structured_output: false,
            });
        }
    }

    let status = child.wait().await.ok().and_then(|s| s.code());
    let stderr_text = stderr_task.await.unwrap_or_default();

    if !parser.saw_result() {
        if status != Some(0) {
            return Err(BackendError::ProcessExited {
                backend: BackendId::Claude,
                status,
                stderr: stderr_text,
            });
        }

        let mut stop_reason = StopReason::EndTurn;
        if let Some(xp) = xml_parser.as_mut() {
            for ev in xp.finish()? {
                if matches!(
                    ev,
                    CanonicalEvent::TextDelta(_) | CanonicalEvent::ToolCallStart { .. }
                ) {
                    *emitted_output = true;
                }
                if tx.send(Ok(ev)).await.is_err() {
                    return Ok(AttemptOutcome::Disconnected);
                }
            }
            if xp.emitted_tool_calls() > 0 {
                stop_reason = StopReason::ToolUse;
            }
        }

        if defer_end {
            deferred_end = Some((parser.usage(), stop_reason));
        } else {
            let _ = tx.send(Ok(CanonicalEvent::Usage(parser.usage()))).await;
            let _ = tx.send(Ok(CanonicalEvent::Done { stop_reason })).await;
        }
    }

    Ok(AttemptOutcome::Completed {
        deferred_end,
        saw_structured_output: parser.saw_structured_output(),
    })
}

/// Stateful parser for `claude --output-format stream-json --include-partial-messages` NDJSON.
#[derive(Debug, Default)]
pub struct ClaudeStreamParser {
    saw_stream_delta: bool,
    saw_assistant_text: bool,
    saw_structured_output: bool,
    saw_result: bool,
    structured_output_fallback: Option<Value>,
    usage: Usage,
}

impl ClaudeStreamParser {
    pub fn saw_result(&self) -> bool {
        self.saw_result
    }

    pub fn saw_structured_output(&self) -> bool {
        self.saw_structured_output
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
        if let Some(u) = event
            .get("usage")
            .or_else(|| event.get("message").and_then(|m| m.get("usage")))
        {
            self.merge_usage(u);
        }
        match event.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                if let Some(block) = event.get("content_block")
                    && block.get("type").and_then(Value::as_str) == Some("redacted_thinking")
                    && let Some(data) = block.get("data").and_then(Value::as_str)
                    && !data.is_empty()
                {
                    return vec![CanonicalEvent::ReasoningSignature(ReasoningSignature {
                        kind: ReasoningSignatureKind::AnthropicRedactedThinking,
                        data: data.to_owned(),
                    })];
                }
            }
            Some("content_block_delta") => {
                if let Some(delta) = event.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str)
                                && !text.is_empty()
                            {
                                self.saw_stream_delta = true;
                                return vec![CanonicalEvent::TextDelta(text.to_owned())];
                            }
                        }
                        Some("signature_delta") => {
                            if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                                && !sig.is_empty()
                            {
                                return vec![CanonicalEvent::ReasoningSignature(
                                    ReasoningSignature {
                                        kind: ReasoningSignatureKind::AnthropicSignatureDelta,
                                        data: sig.to_owned(),
                                    },
                                )];
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn parse_assistant_fallback(&mut self, val: &Value) -> Vec<CanonicalEvent> {
        if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
            self.merge_usage(u);
        }
        let mut events = Vec::new();
        if let Some(blocks) = val
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use")
                        if block.get("name").and_then(Value::as_str)
                            == Some("StructuredOutput") =>
                    {
                        if let Some(input) = block.get("input") {
                            self.structured_output_fallback = Some(input.clone());
                        }
                    }
                    Some("text") if !self.saw_stream_delta => {
                        if let Some(text) = block.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            self.saw_assistant_text = true;
                            events.push(CanonicalEvent::TextDelta(text.to_owned()));
                        }
                    }
                    _ => {}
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

        let mut events = Vec::new();
        let structured_value = val
            .get("structured_output")
            .filter(|v| !v.is_null())
            .or(self.structured_output_fallback.as_ref());
        let has_structured = structured_value.is_some();

        if let Some(so) = structured_value
            && !self.saw_stream_delta
            && !self.saw_assistant_text
            && !self.saw_structured_output
        {
            let serialized = serde_json::to_string(so).map_err(|e| {
                BackendError::Protocol(format!("failed serializing structured_output: {e}"))
            })?;
            self.saw_structured_output = true;
            events.push(CanonicalEvent::TextDelta(serialized));
        }

        let stop_reason = match val.get("stop_reason").and_then(Value::as_str) {
            Some("max_tokens") => StopReason::MaxTokens,
            Some("stop_sequence") => StopReason::StopSequence,
            Some("tool_use") if has_structured => StopReason::EndTurn,
            Some("tool_use") => StopReason::ToolUse,
            _ => StopReason::EndTurn,
        };
        events.push(CanonicalEvent::Usage(self.usage));
        events.push(CanonicalEvent::Done { stop_reason });
        Ok(events)
    }

    fn merge_usage(&mut self, u: &Value) {
        let base_in = u.get("input_tokens").and_then(Value::as_u64);
        let cache_create = u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = u
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(input) = base_in {
            self.usage.input_tokens = input
                .saturating_add(cache_create)
                .saturating_add(cache_read);
        }
        if let Some(output) = u.get("output_tokens").and_then(Value::as_u64) {
            self.usage.output_tokens = output;
        }
    }
}
