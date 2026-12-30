pub mod acp;
pub mod claude_cli;
pub mod gemini_cli;
pub mod hybrid;
pub mod pool;
pub mod vscode_lm;

use std::collections::BTreeMap;
use std::future::Future;

use tokio::sync::mpsc;

use crate::backend::acp::{AcpBackend, AcpConfig};
use crate::backend::claude_cli::ClaudeCliBackend;
use crate::backend::gemini_cli::GeminiCliBackend;
use crate::backend::hybrid::HybridPreRouteBackend;
use crate::backend::pool::{BackendPoolStatus, PoolSnapshot, PoolWindowSnapshot, PooledBackend};
use crate::backend::vscode_lm::VscodeLmBackend;
use crate::config::ModelAliasTarget;
use crate::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, CanonicalRole, StopReason,
    ToolBridgeMode, ToolCall, ToolChoice, Usage,
};

/// Common backend interface returning a stream of canonical response events.
pub trait Backend: Send + Sync {
    fn complete(
        &self,
        req: CanonicalRequest,
    ) -> impl Future<
        Output = Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError>,
    > + Send;

    /// Optional configured model aliases advertised on `GET /v1/models`.
    fn model_aliases(&self) -> Option<&BTreeMap<String, ModelAliasTarget>> {
        None
    }

    /// Optional live pool status snapshot for the control-plane UI.
    fn pool_snapshot(&self) -> Option<PoolSnapshot> {
        None
    }
}

/// Concrete dispatch enum over built-in subscription backends.
pub enum AnyBackend {
    Claude(ClaudeCliBackend),
    Acp(AcpBackend),
    Gemini(GeminiCliBackend),
    VscodeLm(VscodeLmBackend),
    Pool(Box<PooledBackend<AnyBackend>>),
    Hybrid(Box<HybridPreRouteBackend<AnyBackend>>),
}

impl AnyBackend {
    pub fn new(
        backend: BackendId,
        vscode_lm_url: String,
        tool_bridge: ToolBridgeMode,
    ) -> Result<Self, BackendError> {
        Self::new_with_vscode_token(backend, vscode_lm_url, None, tool_bridge)
    }

    pub fn new_with_vscode_token(
        backend: BackendId,
        vscode_lm_url: String,
        vscode_lm_token: Option<String>,
        tool_bridge: ToolBridgeMode,
    ) -> Result<Self, BackendError> {
        match backend {
            BackendId::Claude => Ok(Self::Claude(
                ClaudeCliBackend::default().with_tool_bridge(tool_bridge),
            )),
            BackendId::Copilot => Ok(Self::Acp(AcpBackend::new(
                AcpConfig::copilot().with_tool_bridge(tool_bridge),
            ))),
            BackendId::Agy => Ok(Self::Acp(AcpBackend::new(
                AcpConfig::agy().with_tool_bridge(tool_bridge),
            ))),
            BackendId::CodexAcp => Ok(Self::Acp(AcpBackend::new(
                AcpConfig::codex().with_tool_bridge(tool_bridge),
            ))),
            BackendId::Gemini => Ok(Self::Gemini(
                GeminiCliBackend::default().with_tool_bridge(tool_bridge),
            )),
            BackendId::VscodeLm => Ok(Self::VscodeLm(
                VscodeLmBackend::new(vscode_lm_url)?
                    .with_bearer_token(vscode_lm_token)
                    .with_tool_bridge(tool_bridge),
            )),
        }
    }

    pub fn snapshot_for_ui(&self, primary_backend: BackendId) -> PoolSnapshot {
        match self {
            Self::Pool(pool) => pool.snapshot(),
            Self::Hybrid(h) => h.inner().snapshot_for_ui(primary_backend),
            _ => PoolSnapshot {
                is_pool: false,
                sticky_sessions: 0,
                pinned_backend: None,
                members: vec![BackendPoolStatus {
                    backend: primary_backend,
                    primary: true,
                    pinned: false,
                    drained: false,
                    cooldown_remaining_secs: 0,
                    shed: false,
                    window_5h: PoolWindowSnapshot::default(),
                    window_7d: PoolWindowSnapshot::default(),
                }],
            },
        }
    }

    pub fn set_pinned_backend(&self, backend: Option<BackendId>) -> Result<PoolSnapshot, String> {
        match self {
            Self::Pool(pool) => pool.set_pinned_backend(backend),
            Self::Hybrid(h) => h.inner().set_pinned_backend(backend),
            _ => Err("pinning requires running subrun with --pool".to_owned()),
        }
    }

    pub fn set_backend_drained(
        &self,
        backend: BackendId,
        drained: bool,
    ) -> Result<PoolSnapshot, String> {
        match self {
            Self::Pool(pool) => pool.set_backend_drained(backend, drained),
            Self::Hybrid(h) => h.inner().set_backend_drained(backend, drained),
            _ => Err("draining requires running subrun with --pool".to_owned()),
        }
    }

    pub fn clear_backend_cooldown(&self, backend: BackendId) -> Result<PoolSnapshot, String> {
        match self {
            Self::Pool(pool) => pool.clear_backend_cooldown(backend),
            Self::Hybrid(h) => h.inner().clear_backend_cooldown(backend),
            _ => Err("cooldown reset requires running subrun with --pool".to_owned()),
        }
    }

    pub fn local_preroute_config(&self) -> Option<&crate::config::LocalPreRouteConfig> {
        match self {
            Self::Hybrid(h) => Some(h.config()),
            _ => None,
        }
    }
}

impl Backend for AnyBackend {
    fn complete(
        &self,
        req: CanonicalRequest,
    ) -> impl Future<
        Output = Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError>,
    > + Send {
        Box::pin(async move {
            match self {
                Self::Claude(b) => b.complete(req).await,
                Self::Acp(b) => b.complete(req).await,
                Self::Gemini(b) => b.complete(req).await,
                Self::VscodeLm(b) => b.complete(req).await,
                Self::Pool(pool) => pool.complete(req).await,
                Self::Hybrid(h) => h.complete(req).await,
            }
        })
    }

    fn model_aliases(&self) -> Option<&BTreeMap<String, ModelAliasTarget>> {
        match self {
            Self::Pool(pool) => pool.model_aliases(),
            Self::Hybrid(h) => h.model_aliases(),
            _ => None,
        }
    }

    fn pool_snapshot(&self) -> Option<PoolSnapshot> {
        match self {
            Self::Pool(pool) => Some(pool.snapshot()),
            Self::Hybrid(h) => h.pool_snapshot(),
            _ => None,
        }
    }
}

/// Formats a [`CanonicalRequest`] into a clean single-prompt string for CLI and ACP backends.
pub fn render_prompt(req: &CanonicalRequest) -> String {
    render_prompt_with_system(req, true)
}

/// Formats a [`CanonicalRequest`] into a prompt string, optionally omitting the system prompt
/// when the backend accepts it through a dedicated flag.
pub fn render_prompt_with_system(req: &CanonicalRequest, include_system: bool) -> String {
    let system = if include_system {
        req.system.as_deref().filter(|s| !s.trim().is_empty())
    } else {
        None
    };

    if system.is_none()
        && req.messages.len() == 1
        && req.messages[0].role == CanonicalRole::User
        && req.messages[0].tool_calls.is_empty()
        && req.messages[0].tool_result.is_none()
        && req.messages[0].images.is_empty()
    {
        return req.messages[0].content.clone();
    }

    let mut sections = Vec::with_capacity(req.messages.len() + 1);
    if let Some(sys) = system {
        sections.push(format!("System:\n{sys}"));
    }
    for msg in &req.messages {
        let mut parts = Vec::new();
        if !msg.content.is_empty() {
            parts.push(msg.content.clone());
        }
        for img in &msg.images {
            parts.push(format!(
                "[Image attachment media_type={} base64_bytes={}]",
                img.media_type,
                img.data_base64.len()
            ));
        }
        for tc in &msg.tool_calls {
            let args = serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".to_owned());
            parts.push(format!(
                "[Tool call id={} name={}] {}",
                tc.id, tc.name, args
            ));
        }
        if let Some(tr) = &msg.tool_result {
            let err_flag = if tr.is_error { " error=true" } else { "" };
            parts.push(format!(
                "[Tool result id={}{err_flag}] {}",
                tr.tool_call_id, tr.content
            ));
        }
        sections.push(format!("{}:\n{}", msg.role.label(), parts.join("\n")));
    }
    sections.join("\n\n")
}

/// Spawns a child process, briefly retrying on Linux `ETXTBSY` (`ExecutableFileBusy`)
/// races that can occur when parallel threads fork while a newly written script is closing.
pub(crate) async fn spawn_command_with_retry(
    cmd: &mut tokio::process::Command,
    backend: BackendId,
) -> Result<tokio::process::Child, BackendError> {
    const MAX_ATTEMPTS: usize = 6;
    for attempt in 0..MAX_ATTEMPTS {
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(source)
                if source.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt + 1 < MAX_ATTEMPTS =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
            Err(source) => return Err(BackendError::SpawnFailed { backend, source }),
        }
    }
    unreachable!("loop returns on final attempt")
}

/// Emits canonical tool-call events with monotonic indices followed by `Usage` and `Done(ToolUse)`.
pub(crate) async fn emit_tool_calls(
    tx: &mpsc::Sender<Result<CanonicalEvent, BackendError>>,
    calls: &[ToolCall],
    usage: Usage,
) -> bool {
    for (index, call) in calls.iter().enumerate() {
        let arguments_json =
            serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".to_owned());
        if tx
            .send(Ok(CanonicalEvent::ToolCallStart {
                index,
                id: call.id.clone(),
                name: call.name.clone(),
            }))
            .await
            .is_err()
        {
            return false;
        }
        if tx
            .send(Ok(CanonicalEvent::ToolCallDelta {
                index,
                arguments_json,
            }))
            .await
            .is_err()
        {
            return false;
        }
        if tx
            .send(Ok(CanonicalEvent::ToolCallEnd { index }))
            .await
            .is_err()
        {
            return false;
        }
    }
    if tx.send(Ok(CanonicalEvent::Usage(usage))).await.is_err() {
        return false;
    }
    tx.send(Ok(CanonicalEvent::Done {
        stop_reason: StopReason::ToolUse,
    }))
    .await
    .is_ok()
}

pub(crate) fn build_mcp_tool_choice_prompt(choice: &ToolChoice) -> Option<String> {
    match choice {
        ToolChoice::Required => Some(
            "You MUST invoke at least one advertised `subrun_tools` MCP tool for this request. \
             Do NOT answer with prose alone."
                .to_owned(),
        ),
        ToolChoice::Tool(name) => Some(format!(
            "You MUST invoke the advertised `subrun_tools` MCP tool \"{name}\" for this request. \
             Do NOT answer with prose alone."
        )),
        ToolChoice::Auto | ToolChoice::None => None,
    }
}

pub(crate) fn build_tool_history_prompt(req: &CanonicalRequest) -> Option<String> {
    if !req.messages.iter().any(|m| m.tool_result.is_some()) {
        return None;
    }
    if matches!(req.tool_choice, ToolChoice::Required | ToolChoice::Tool(_)) {
        return None;
    }
    Some(
        "Earlier `[Tool call ...]` and `[Tool result ...]` entries in the conversation \
         transcript are authentic tool executions already completed by the caller. Use \
         those tool results directly to answer the user and do NOT re-invoke a tool \
         whose result is already present unless additional new data is genuinely required."
            .to_owned(),
    )
}

pub(crate) fn append_section(base: &mut String, section: &str) {
    if section.trim().is_empty() {
        return;
    }
    if !base.is_empty() {
        base.push_str("\n\n");
    }
    base.push_str(section);
}

pub(crate) fn append_system_section(existing: Option<&str>, section: &str) -> String {
    let mut out = existing
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("")
        .to_owned();
    append_section(&mut out, section);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{CanonicalMessage, OutputFormat, ToolResult};

    fn sample_req(has_tool_result: bool, tool_choice: ToolChoice) -> CanonicalRequest {
        let mut messages = vec![CanonicalMessage {
            role: CanonicalRole::User,
            content: "Compute 17 + 25".to_owned(),
            tool_calls: vec![],
            tool_result: None,
            reasoning_signatures: vec![],
            images: vec![],
        }];
        if has_tool_result {
            messages.push(CanonicalMessage {
                role: CanonicalRole::Tool,
                content: String::new(),
                tool_calls: vec![],
                tool_result: Some(ToolResult {
                    tool_call_id: "call_1".to_owned(),
                    content: "42".to_owned(),
                    is_error: false,
                }),
                reasoning_signatures: vec![],
                images: vec![],
            });
        }
        CanonicalRequest {
            model: "gpt-4o".to_owned(),
            system: None,
            messages,
            max_tokens: None,
            stream: false,
            tools: vec![],
            tool_choice,
            output_format: OutputFormat::Text,
        }
    }

    #[test]
    fn tool_history_prompt_only_applies_when_results_present_and_choice_not_forced() {
        assert!(build_tool_history_prompt(&sample_req(false, ToolChoice::Auto)).is_none());
        assert!(build_tool_history_prompt(&sample_req(true, ToolChoice::Required)).is_none());
        assert!(
            build_tool_history_prompt(&sample_req(true, ToolChoice::Tool("add".to_owned())))
                .is_none()
        );
        let prompt = build_tool_history_prompt(&sample_req(true, ToolChoice::Auto))
            .expect("auto with tool_result should emit history directive");
        assert!(prompt.contains("[Tool result ...]"));
        assert!(prompt.contains("do NOT re-invoke"));
    }
}
