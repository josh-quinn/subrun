use std::fmt;

use clap::ValueEnum;
use thiserror::Error;

/// Subscription runtime backend identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum BackendId {
    Claude,
    Copilot,
    Agy,
    #[value(name = "vscode-lm")]
    VscodeLm,
}

impl BackendId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Copilot => "copilot",
            Self::Agy => "agy",
            Self::VscodeLm => "vscode-lm",
        }
    }
}

impl fmt::Display for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire protocol exposed by the unified proxy router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderProtocol {
    OpenAiChat,
    AnthropicMessages,
}

/// Allowlisted upstream AI API hosts eligible for selective MITM interception.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetHost {
    OpenAi,
    Anthropic,
    Gemini,
}

impl TargetHost {
    pub const ALL: &'static [Self] = &[Self::OpenAi, Self::Anthropic, Self::Gemini];

    /// Parses a host or `host:port` authority into an allowlisted target host.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let host = if let Some(stripped) = trimmed.strip_prefix('[') {
            stripped.split(']').next()?
        } else {
            trimmed.split(':').next()?
        };
        let normalized = host.trim_end_matches('.');
        if normalized.eq_ignore_ascii_case("api.openai.com") {
            Some(Self::OpenAi)
        } else if normalized.eq_ignore_ascii_case("api.anthropic.com") {
            Some(Self::Anthropic)
        } else if normalized.eq_ignore_ascii_case("generativelanguage.googleapis.com") {
            Some(Self::Gemini)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "api.openai.com",
            Self::Anthropic => "api.anthropic.com",
            Self::Gemini => "generativelanguage.googleapis.com",
        }
    }
}

impl fmt::Display for TargetHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalRole {
    System,
    User,
    Assistant,
    Tool,
}

impl CanonicalRole {
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::User => "User",
            Self::Assistant => "Assistant",
            Self::Tool => "Tool",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalMessage {
    pub role: CanonicalRole,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalRequest {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<CanonicalMessage>,
    pub stream: bool,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StopReason {
    #[default]
    EndTurn,
    MaxTokens,
    StopSequence,
    ToolUse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalEvent {
    TextDelta(String),
    Usage(Usage),
    Done { stop_reason: StopReason },
}

/// Invalid state transition attempted on [`StreamPhase`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StreamTransitionError {
    #[error("cannot start streaming from phase {0:?}")]
    CannotStart(StreamPhase),
    #[error("cannot advance block from phase {0:?}")]
    CannotAdvance(StreamPhase),
    #[error("cannot emit delta while in phase {0:?}")]
    CannotEmitDelta(StreamPhase),
    #[error("stream is already closed")]
    AlreadyClosed,
}

/// Explicit state machine governing response stream lifecycle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StreamPhase {
    #[default]
    Pending,
    Streaming {
        block_idx: usize,
    },
    Closed,
}

impl StreamPhase {
    /// Transitions `Pending` -> `Streaming { block_idx: 0 }`.
    pub fn start_streaming(&mut self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Pending => {
                *self = Self::Streaming { block_idx: 0 };
                Ok(0)
            }
            other => Err(StreamTransitionError::CannotStart(other)),
        }
    }

    /// Transitions `Streaming { block_idx }` -> `Streaming { block_idx: block_idx + 1 }`.
    pub fn advance_block(&mut self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Streaming { block_idx } => {
                let next = block_idx + 1;
                *self = Self::Streaming { block_idx: next };
                Ok(next)
            }
            other => Err(StreamTransitionError::CannotAdvance(other)),
        }
    }

    /// Validates that a text delta may be emitted, starting the first block if `Pending`.
    pub fn ensure_streaming(&mut self) -> Result<(usize, bool), StreamTransitionError> {
        match *self {
            Self::Pending => {
                *self = Self::Streaming { block_idx: 0 };
                Ok((0, true))
            }
            Self::Streaming { block_idx } => Ok((block_idx, false)),
            Self::Closed => Err(StreamTransitionError::CannotEmitDelta(Self::Closed)),
        }
    }

    /// Transitions `Pending` or `Streaming` -> `Closed`.
    /// Returns the open block index if a block was active.
    pub fn close(&mut self) -> Result<Option<usize>, StreamTransitionError> {
        match *self {
            Self::Pending => {
                *self = Self::Closed;
                Ok(None)
            }
            Self::Streaming { block_idx } => {
                *self = Self::Closed;
                Ok(Some(block_idx))
            }
            Self::Closed => Err(StreamTransitionError::AlreadyClosed),
        }
    }

    pub const fn is_streaming(self) -> bool {
        matches!(self, Self::Streaming { .. })
    }

    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }

    pub const fn active_block(self) -> Option<usize> {
        match self {
            Self::Streaming { block_idx } => Some(block_idx),
            Self::Pending | Self::Closed => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("failed to spawn {backend} backend: {source}")]
    SpawnFailed {
        backend: BackendId,
        #[source]
        source: std::io::Error,
    },
    #[error("io error communicating with backend: {0}")]
    Io(#[from] std::io::Error),
    #[error("backend protocol error: {0}")]
    Protocol(String),
    #[error("upstream returned HTTP {status}: {body}")]
    UpstreamStatus { status: u16, body: String },
    #[error("{backend} exited unexpectedly (status {status:?}): {stderr}")]
    ProcessExited {
        backend: BackendId,
        status: Option<i32>,
        stderr: String,
    },
    #[error("backend event channel closed")]
    ChannelClosed,
    #[error("invalid request for backend: {0}")]
    InvalidRequest(String),
    #[error("{0}")]
    Other(String),
}
