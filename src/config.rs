use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::BackendId;

pub const DEFAULT_STICKY_TTL_SECS: u64 = 3600;
pub const DEFAULT_COOLDOWN_SECS: u64 = 60;

const fn default_sticky_ttl_secs() -> u64 {
    DEFAULT_STICKY_TTL_SECS
}

const fn default_cooldown_secs() -> u64 {
    DEFAULT_COOLDOWN_SECS
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid JSON config in {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid pool argument: {0}")]
    InvalidPoolArg(String),
    #[error("invalid configuration: {0}")]
    Validation(String),
}

/// Request and token ceiling for a single rolling quota window (`0` = unlimited).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaWindowConfig {
    #[serde(default)]
    pub limit_requests: u64,
    #[serde(default)]
    pub limit_tokens: u64,
}

/// Optional rolling `5h` and `7d` quota limits for one backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendQuotaConfig {
    #[serde(default)]
    pub window_5h: Option<QuotaWindowConfig>,
    #[serde(default)]
    pub window_7d: Option<QuotaWindowConfig>,
}

/// Optional connection settings for the local `vscode-lm` loopback bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VscodeLmConfig {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

/// Target backend and rewritten model identifier for an alias rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelAliasTarget {
    pub backend: BackendId,
    pub model: String,
}

/// Persistent JSON configuration loaded via `--config` or `~/.config/subrun/config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubrunConfig {
    #[serde(default)]
    pub pool: Vec<BackendId>,
    #[serde(default = "default_sticky_ttl_secs")]
    pub sticky_ttl_secs: u64,
    #[serde(default = "default_cooldown_secs")]
    pub default_cooldown_secs: u64,
    #[serde(default)]
    pub quotas: BTreeMap<BackendId, BackendQuotaConfig>,
    #[serde(default)]
    pub aliases: BTreeMap<String, ModelAliasTarget>,
    #[serde(default)]
    pub vscode_lm: VscodeLmConfig,
}

impl Default for SubrunConfig {
    fn default() -> Self {
        Self {
            pool: Vec::new(),
            sticky_ttl_secs: DEFAULT_STICKY_TTL_SECS,
            default_cooldown_secs: DEFAULT_COOLDOWN_SECS,
            quotas: BTreeMap::new(),
            aliases: BTreeMap::new(),
            vscode_lm: VscodeLmConfig::default(),
        }
    }
}

impl SubrunConfig {
    /// Resolves `requested_model` against exact alias keys first, then longest trailing-`*` prefix.
    pub fn resolve_model_alias(&self, requested_model: &str) -> Option<&ModelAliasTarget> {
        resolve_model_alias(&self.aliases, requested_model)
    }

    /// Validates structural invariants of the parsed configuration.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut seen = BTreeSet::new();
        for &backend in &self.pool {
            if !seen.insert(backend) {
                return Err(ConfigError::Validation(format!(
                    "duplicate backend '{backend}' in pool"
                )));
            }
        }
        for (pattern, target) in &self.aliases {
            if target.model.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "alias '{pattern}' has an empty target model"
                )));
            }
        }
        Ok(())
    }
}

/// Resolves an exact or longest trailing-`*` prefix alias in a single pass.
pub(crate) fn resolve_model_alias<'a>(
    aliases: &'a BTreeMap<String, ModelAliasTarget>,
    requested_model: &str,
) -> Option<&'a ModelAliasTarget> {
    if let Some(exact) = aliases.get(requested_model) {
        return Some(exact);
    }

    let mut best: Option<(usize, &'a ModelAliasTarget)> = None;
    for (pattern, target) in aliases {
        let Some(prefix) = pattern.strip_suffix('*') else {
            continue;
        };
        if requested_model.starts_with(prefix) {
            let prefix_len = prefix.len();
            if best.is_none_or(|(best_len, _)| prefix_len > best_len) {
                best = Some((prefix_len, target));
            }
        }
    }
    best.map(|(_, target)| target)
}

/// Returns `$HOME/.config/subrun/config.json` when `HOME` is set.
pub fn default_config_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .map(|home| home.join(".config").join("subrun").join("config.json"))
}

/// Loads config from `explicit_path` (failing closed if missing/invalid) or `default_config_path()`
/// (returning `Ok(None)` when absent, failing closed if present but unreadable or invalid).
pub fn load_config(explicit_path: Option<&Path>) -> Result<Option<SubrunConfig>, ConfigError> {
    let default_path = default_config_path();
    load_config_with_default(explicit_path, default_path.as_deref())
}

/// Loads config using an explicit optional default path for deterministic tests.
pub fn load_config_with_default(
    explicit_path: Option<&Path>,
    default_config_path: Option<&Path>,
) -> Result<Option<SubrunConfig>, ConfigError> {
    let (path, required) = match (explicit_path, default_config_path) {
        (Some(p), _) => (p, true),
        (None, Some(p)) => (p, false),
        (None, None) => return Ok(None),
    };

    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(source) if !required && source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let cfg: SubrunConfig = serde_json::from_str(&raw).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    cfg.validate()?;
    Ok(Some(cfg))
}

/// Parses a comma-separated `--pool` list (`claude,copilot,agy[,vscode-lm]`).
pub fn parse_pool_arg(raw: &str) -> Result<Vec<BackendId>, ConfigError> {
    if raw.trim().is_empty() {
        return Err(ConfigError::InvalidPoolArg(
            "pool list must not be empty".to_owned(),
        ));
    }

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for segment in raw.split(',') {
        let name = segment.trim();
        if name.is_empty() {
            return Err(ConfigError::InvalidPoolArg(format!(
                "empty backend segment in '{raw}'"
            )));
        }
        let backend = match name {
            "claude" => BackendId::Claude,
            "copilot" => BackendId::Copilot,
            "agy" => BackendId::Agy,
            "vscode-lm" => BackendId::VscodeLm,
            other => {
                return Err(ConfigError::InvalidPoolArg(format!(
                    "unknown backend '{other}' (expected claude, copilot, agy, or vscode-lm)"
                )));
            }
        };
        if !seen.insert(backend) {
            return Err(ConfigError::InvalidPoolArg(format!(
                "duplicate backend '{backend}' in pool list"
            )));
        }
        out.push(backend);
    }
    Ok(out)
}
