pub mod acp;
pub mod claude_cli;
pub mod vscode_lm;

use std::future::Future;

use tokio::sync::mpsc;

use crate::backend::acp::{AcpBackend, AcpConfig};
use crate::backend::claude_cli::ClaudeCliBackend;
use crate::backend::vscode_lm::VscodeLmBackend;
use crate::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest, CanonicalRole};

/// Common backend interface returning a stream of canonical response events.
pub trait Backend: Send + Sync {
    fn complete(
        &self,
        req: CanonicalRequest,
    ) -> impl Future<Output = Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError>>
    + Send;
}

/// Concrete dispatch enum over built-in subscription backends.
pub enum AnyBackend {
    Claude(ClaudeCliBackend),
    Acp(AcpBackend),
    VscodeLm(VscodeLmBackend),
}

impl AnyBackend {
    pub fn new(backend: BackendId, vscode_lm_url: String) -> Result<Self, BackendError> {
        match backend {
            BackendId::Claude => Ok(Self::Claude(ClaudeCliBackend::default())),
            BackendId::Copilot => Ok(Self::Acp(AcpBackend::new(AcpConfig::copilot()))),
            BackendId::Agy => Ok(Self::Acp(AcpBackend::new(AcpConfig::agy()))),
            BackendId::VscodeLm => Ok(Self::VscodeLm(VscodeLmBackend::new(vscode_lm_url)?)),
        }
    }
}

impl Backend for AnyBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        match self {
            Self::Claude(b) => b.complete(req).await,
            Self::Acp(b) => b.complete(req).await,
            Self::VscodeLm(b) => b.complete(req).await,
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
    {
        return req.messages[0].content.clone();
    }

    let mut sections = Vec::with_capacity(req.messages.len() + 1);
    if let Some(sys) = system {
        sections.push(format!("System:\n{sys}"));
    }
    for msg in &req.messages {
        sections.push(format!("{}:\n{}", msg.role.label(), msg.content));
    }
    sections.join("\n\n")
}
