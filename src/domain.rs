use std::fmt;

use clap::ValueEnum;
use serde_json::Value;
use thiserror::Error;

/// Subscription runtime backend identifier.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    ValueEnum,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum BackendId {
    Claude,
    Copilot,
    Agy,
    #[value(name = "codex-acp")]
    CodexAcp,
    Gemini,
    #[value(name = "vscode-lm")]
    VscodeLm,
}

impl BackendId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Copilot => "copilot",
            Self::Agy => "agy",
            Self::CodexAcp => "codex-acp",
            Self::Gemini => "gemini",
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
    OpenAiResponses,
    AnthropicMessages,
    GeminiGenerate,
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

/// Tool-bridging strategy for backends serving tool-calling requests (D-01).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, ValueEnum)]
pub enum ToolBridgeMode {
    #[default]
    Auto,
    Mcp,
    Xml,
}

impl ToolBridgeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Mcp => "mcp",
            Self::Xml => "xml",
        }
    }
}

impl fmt::Display for ToolBridgeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Maximum length of a canonical tool name.
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// Validates that a caller-supplied tool name matches `^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$`,
/// preventing CLI option or `--allowedTools` comma-list injection across host backends.
pub fn validate_tool_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_TOOL_NAME_LEN {
        return Err(format!(
            "tool name must be 1..={MAX_TOOL_NAME_LEN} ASCII identifier characters"
        ));
    }
    let bytes = name.as_bytes();
    if !(bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_') {
        return Err(format!(
            "tool name '{name}' must start with an ASCII letter, digit, or underscore"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "tool name '{name}' contains disallowed characters (allowed: A-Z, a-z, 0-9, '_', '-', '.')"
        ));
    }
    Ok(())
}

/// Canonical definition of a caller-supplied tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

/// Canonical tool-selection directive for a single turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Required,
    Tool(String),
}

/// Canonical structured tool invocation emitted by a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Canonical result returned by the caller for a prior tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    pub is_error: bool,
}

/// Canonical structured output requirement for a turn (TOOL-03).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OutputFormat {
    #[default]
    Text,
    JsonObject,
    JsonSchema {
        name: String,
        schema: Value,
        strict: bool,
    },
}

/// Opaque provider reasoning signature preserved across multi-turn conversations (WIRE-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSignatureKind {
    AnthropicSignatureDelta,
    AnthropicRedactedThinking,
    GeminiThoughtSignature,
    OpenAiEncryptedReasoning,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReasoningSignature {
    pub kind: ReasoningSignatureKind,
    pub data: String,
}

pub const MAX_IMAGE_BASE64_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGES_PER_REQUEST: usize = 8;

/// Bounded inline image attachment forwarded across multimodal wire protocols and backends (WIRE-04).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImageAttachment {
    pub media_type: String,
    pub data_base64: String,
}

/// Validates an inline base64 image payload against allowlisted MIME types and size limits.
pub fn validate_image_attachment(
    media_type: &str,
    data_base64: &str,
) -> Result<ImageAttachment, String> {
    let raw_mime = media_type.trim().to_ascii_lowercase();
    let mime = if raw_mime == "image/jpg" {
        "image/jpeg".to_owned()
    } else {
        raw_mime
    };
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        return Err(format!(
            "unsupported image media_type '{media_type}' (allowed: image/png, image/jpeg, image/webp, image/gif)"
        ));
    }
    let cleaned: String = data_base64.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err("image base64 payload must not be empty".to_owned());
    }
    if cleaned.len() > MAX_IMAGE_BASE64_BYTES {
        return Err(format!(
            "image base64 payload exceeds {} byte limit",
            MAX_IMAGE_BASE64_BYTES
        ));
    }
    if !cleaned
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
    {
        return Err("image base64 payload contains invalid characters".to_owned());
    }
    Ok(ImageAttachment {
        media_type: mime,
        data_base64: cleaned,
    })
}

/// Parses a `data:image/<type>;base64,<payload>` URI fail-closed, rejecting remote URLs (SSRF).
pub fn parse_image_data_uri(raw: &str) -> Result<ImageAttachment, String> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("data:") else {
        return Err(
            "only inline data:image/*;base64,... URIs are permitted (remote image URLs are blocked)"
                .to_owned(),
        );
    };
    let Some((meta, data)) = rest.split_once(',') else {
        return Err("malformed data URI: missing comma separator".to_owned());
    };
    let meta_lower = meta.trim().to_ascii_lowercase();
    let Some(mime) = meta_lower.strip_suffix(";base64") else {
        return Err("image data URI must specify ;base64 encoding".to_owned());
    };
    validate_image_attachment(mime, data)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalMessage {
    pub role: CanonicalRole,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_result: Option<ToolResult>,
    pub reasoning_signatures: Vec<ReasoningSignature>,
    pub images: Vec<ImageAttachment>,
}

impl CanonicalMessage {
    pub fn text(role: CanonicalRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_result: None,
            reasoning_signatures: Vec::new(),
            images: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalRequest {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<CanonicalMessage>,
    pub stream: bool,
    pub max_tokens: Option<u32>,
    pub tools: Vec<ToolDefinition>,
    pub tool_choice: ToolChoice,
    pub output_format: OutputFormat,
}

impl CanonicalRequest {
    /// Returns active tool definitions for this turn after applying `tool_choice`.
    ///
    /// Empty `tools` or `ToolChoice::None` yields an empty slice so text-only turns
    /// incur zero bridging overhead (D-04).
    pub fn effective_tools(&self) -> Vec<&ToolDefinition> {
        match &self.tool_choice {
            ToolChoice::None => Vec::new(),
            ToolChoice::Tool(name) => self.tools.iter().filter(|t| &t.name == name).collect(),
            ToolChoice::Auto | ToolChoice::Required => self.tools.iter().collect(),
        }
    }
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
    /// Emitted by routing wrappers (`PooledBackend`, `HybridPreRouteBackend`) to report
    /// the concrete backend serving this stream for live telemetry attribution.
    BackendSelected(String),
    TextDelta(String),
    ReasoningSignature(ReasoningSignature),
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallDelta {
        index: usize,
        arguments_json: String,
    },
    ToolCallEnd {
        index: usize,
    },
    Usage(Usage),
    Done {
        stop_reason: StopReason,
    },
}

/// Content block kind currently active in a multi-block response stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Text,
    ToolCall,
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
    #[error("expected active {expected:?} block while in phase {phase:?}")]
    InvalidBlockKind {
        expected: BlockKind,
        phase: StreamPhase,
    },
    #[error("no active block to close while in phase {0:?}")]
    NoActiveBlock(StreamPhase),
    #[error("stream is already closed")]
    AlreadyClosed,
}

/// Explicit state machine governing multi-block response stream lifecycle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StreamPhase {
    #[default]
    Pending,
    Streaming {
        block_idx: usize,
        kind: BlockKind,
    },
    BetweenBlocks {
        next_block_idx: usize,
    },
    Closed,
}

impl StreamPhase {
    /// Transitions `Pending` -> `Streaming { block_idx: 0, kind: BlockKind::Text }`.
    pub fn start_streaming(&mut self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Pending => {
                *self = Self::Streaming {
                    block_idx: 0,
                    kind: BlockKind::Text,
                };
                Ok(0)
            }
            other => Err(StreamTransitionError::CannotStart(other)),
        }
    }

    /// Transitions `Streaming { block_idx, .. }` -> `Streaming { block_idx: block_idx + 1, kind: BlockKind::Text }`,
    /// or `BetweenBlocks { next_block_idx }` -> `Streaming { block_idx: next_block_idx, kind: BlockKind::Text }`.
    pub fn advance_block(&mut self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Streaming { block_idx, .. } => {
                let next = block_idx + 1;
                *self = Self::Streaming {
                    block_idx: next,
                    kind: BlockKind::Text,
                };
                Ok(next)
            }
            Self::BetweenBlocks { next_block_idx } => {
                *self = Self::Streaming {
                    block_idx: next_block_idx,
                    kind: BlockKind::Text,
                };
                Ok(next_block_idx)
            }
            other => Err(StreamTransitionError::CannotAdvance(other)),
        }
    }

    /// Validates that a text delta may be emitted, starting the first block if `Pending`.
    pub fn ensure_streaming(&mut self) -> Result<(usize, bool), StreamTransitionError> {
        self.ensure_text_block()
    }

    /// Validates that a text delta may be emitted, opening a new `Text` block from `Pending`
    /// or `BetweenBlocks`. Rejects active `ToolCall` blocks and `Closed` streams.
    pub fn ensure_text_block(&mut self) -> Result<(usize, bool), StreamTransitionError> {
        match *self {
            Self::Pending => {
                *self = Self::Streaming {
                    block_idx: 0,
                    kind: BlockKind::Text,
                };
                Ok((0, true))
            }
            Self::BetweenBlocks { next_block_idx } => {
                *self = Self::Streaming {
                    block_idx: next_block_idx,
                    kind: BlockKind::Text,
                };
                Ok((next_block_idx, true))
            }
            Self::Streaming {
                block_idx,
                kind: BlockKind::Text,
            } => Ok((block_idx, false)),
            Self::Streaming {
                kind: BlockKind::ToolCall,
                ..
            } => Err(StreamTransitionError::InvalidBlockKind {
                expected: BlockKind::Text,
                phase: *self,
            }),
            Self::Closed => Err(StreamTransitionError::CannotEmitDelta(Self::Closed)),
        }
    }

    /// Opens a new `ToolCall` block from `Pending` or `BetweenBlocks`.
    pub fn start_tool_call_block(&mut self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Pending => {
                *self = Self::Streaming {
                    block_idx: 0,
                    kind: BlockKind::ToolCall,
                };
                Ok(0)
            }
            Self::BetweenBlocks { next_block_idx } => {
                *self = Self::Streaming {
                    block_idx: next_block_idx,
                    kind: BlockKind::ToolCall,
                };
                Ok(next_block_idx)
            }
            other => Err(StreamTransitionError::CannotStart(other)),
        }
    }

    /// Validates that a `ToolCall` block is currently active and returns its block index.
    pub fn ensure_tool_call_block(&self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Streaming {
                block_idx,
                kind: BlockKind::ToolCall,
            } => Ok(block_idx),
            Self::Streaming {
                kind: BlockKind::Text,
                ..
            } => Err(StreamTransitionError::InvalidBlockKind {
                expected: BlockKind::ToolCall,
                phase: *self,
            }),
            other => Err(StreamTransitionError::CannotEmitDelta(other)),
        }
    }

    /// Closes the currently streaming block and advances to `BetweenBlocks`.
    pub fn close_active_block(&mut self) -> Result<usize, StreamTransitionError> {
        match *self {
            Self::Streaming { block_idx, .. } => {
                *self = Self::BetweenBlocks {
                    next_block_idx: block_idx + 1,
                };
                Ok(block_idx)
            }
            other => Err(StreamTransitionError::NoActiveBlock(other)),
        }
    }

    /// Transitions `Pending`, `BetweenBlocks`, or `Streaming` -> `Closed`.
    /// Returns the open block index if a block was active.
    pub fn close(&mut self) -> Result<Option<usize>, StreamTransitionError> {
        match *self {
            Self::Pending | Self::BetweenBlocks { .. } => {
                *self = Self::Closed;
                Ok(None)
            }
            Self::Streaming { block_idx, .. } => {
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
            Self::Streaming { block_idx, .. } => Some(block_idx),
            Self::Pending | Self::BetweenBlocks { .. } | Self::Closed => None,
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
    #[error("all backends are rate-limited or in cooldown; retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
    #[error("invalid request for backend: {0}")]
    InvalidRequest(String),
    #[error("{0}")]
    Other(String),
}
