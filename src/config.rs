use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr};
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
    #[error("no backend or pool configured (pass --backend, --pool, or set `pool` in config.json)")]
    MissingBackendOrPool,
    #[error("invalid configuration: {0}")]
    Validation(String),
}

/// Optional loopback-only local model (Ollama / LM Studio) pre-routing configuration (`HYBR-01`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalPreRouteConfig {
    #[serde(default)]
    pub enabled: bool,
    pub url: String,
    pub model: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default = "default_preroute_max_prompt_chars")]
    pub max_prompt_chars: usize,
    #[serde(default = "default_preroute_max_messages")]
    pub max_messages: usize,
    #[serde(default)]
    pub allow_tools: bool,
    #[serde(default)]
    pub allow_structured: bool,
    #[serde(default = "default_preroute_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_preroute_max_prompt_chars() -> usize {
    600
}

fn default_preroute_max_messages() -> usize {
    4
}

fn default_preroute_timeout_secs() -> u64 {
    10
}

/// Runtime configuration produced by merging an optional JSON config with CLI flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRuntimeConfig {
    pub pool: Vec<BackendId>,
    pub sticky_ttl_secs: u64,
    pub default_cooldown_secs: u64,
    pub quotas: BTreeMap<BackendId, BackendQuotaConfig>,
    pub aliases: BTreeMap<String, ModelAliasTarget>,
    pub vscode_lm: VscodeLmConfig,
    pub local_preroute: Option<LocalPreRouteConfig>,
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
    #[serde(default)]
    pub local_preroute: Option<LocalPreRouteConfig>,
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
            local_preroute: None,
        }
    }
}

impl SubrunConfig {
    /// Resolves `requested_model` against exact alias keys first, then longest trailing-`*` prefix.
    pub fn resolve_model_alias(&self, requested_model: &str) -> Option<&ModelAliasTarget> {
        resolve_model_alias(&self.aliases, requested_model)
    }

    /// Validates structural invariants of the parsed configuration fail-closed.
    ///
    /// An empty `pool` is permitted so alias/quota/vscode_lm-only config files can be paired with
    /// CLI `--backend` or `--pool`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.sticky_ttl_secs == 0 {
            return Err(ConfigError::Validation(
                "sticky_ttl_secs must be greater than 0".to_owned(),
            ));
        }
        if self.default_cooldown_secs == 0 {
            return Err(ConfigError::Validation(
                "default_cooldown_secs must be greater than 0".to_owned(),
            ));
        }

        let mut pool_set = BTreeSet::new();
        for &backend in &self.pool {
            if !pool_set.insert(backend) {
                return Err(ConfigError::Validation(format!(
                    "duplicate backend '{backend}' in pool"
                )));
            }
        }

        for (pattern, target) in &self.aliases {
            if pattern.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "alias key must not be empty".to_owned(),
                ));
            }
            let star_count = pattern.matches('*').count();
            if star_count > 1 || (star_count == 1 && !pattern.ends_with('*')) {
                return Err(ConfigError::Validation(format!(
                    "alias '{pattern}' may only use a single trailing '*' wildcard"
                )));
            }
            if target.model.trim().is_empty() {
                return Err(ConfigError::Validation(format!(
                    "alias '{pattern}' has an empty target model"
                )));
            }
            if !pool_set.is_empty() && !pool_set.contains(&target.backend) {
                return Err(ConfigError::Validation(format!(
                    "alias '{pattern}' targets backend '{}' which is absent from pool",
                    target.backend
                )));
            }
        }

        if let Some(url) = self.vscode_lm.url.as_deref() {
            validate_loopback_url_for("vscode_lm.url", url)?;
        }

        if let Some(pre) = &self.local_preroute {
            validate_loopback_url_for("local_preroute.url", &pre.url)?;
            if pre.enabled && pre.model.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "local_preroute.model must not be empty when enabled".to_owned(),
                ));
            }
            if pre.max_prompt_chars == 0 || pre.max_messages == 0 || pre.timeout_secs == 0 {
                return Err(ConfigError::Validation(
                    "local_preroute max_prompt_chars, max_messages, and timeout_secs must be > 0"
                        .to_owned(),
                ));
            }
        }

        // Reject multi-step alias cycles across distinct keys while allowing single-hop
        // self-pinning (e.g. `claude-sonnet-4-5 -> claude-sonnet-4-5`) and prefix rewrites
        // that resolve back to the same pattern key (e.g. `claude-sonnet-* -> claude-sonnet-4-5`).
        for (start_key, start_target) in &self.aliases {
            if start_target.model == *start_key {
                continue;
            }
            let mut visited = BTreeSet::new();
            visited.insert(start_key.as_str());
            let mut prev_key = start_key.as_str();
            let mut current_model = start_target.model.as_str();

            while let Some((next_key, next_target)) =
                resolve_model_alias_entry(&self.aliases, current_model)
            {
                if next_key == prev_key {
                    break;
                }
                if !visited.insert(next_key) {
                    return Err(ConfigError::Validation(format!(
                        "alias cycle detected involving '{start_key}' and '{next_key}'"
                    )));
                }
                prev_key = next_key;
                current_model = next_target.model.as_str();
            }
        }

        Ok(())
    }
}

/// Merges optional JSON configuration with CLI `--backend` / `--pool` overrides.
///
/// Precedence: `--pool` overrides config `pool`; `--backend` selects a single backend while
/// preserving config `aliases`, `quotas`, and `vscode_lm`; omitting both uses config `pool` if
/// non-empty, otherwise fails closed with [`ConfigError::MissingBackendOrPool`].
pub fn merge_runtime_config(
    config: Option<SubrunConfig>,
    cli_backend: Option<BackendId>,
    cli_pool: Option<Vec<BackendId>>,
) -> Result<ResolvedRuntimeConfig, ConfigError> {
    if cli_backend.is_some() && cli_pool.is_some() {
        return Err(ConfigError::Validation(
            "--backend and --pool cannot be used together".to_owned(),
        ));
    }

    let cfg = match config {
        Some(c) => {
            c.validate()?;
            c
        }
        None => SubrunConfig::default(),
    };

    let pool = if let Some(explicit_pool) = cli_pool {
        if explicit_pool.is_empty() {
            return Err(ConfigError::InvalidPoolArg(
                "pool list must not be empty".to_owned(),
            ));
        }
        let mut seen = BTreeSet::new();
        for &backend in &explicit_pool {
            if !seen.insert(backend) {
                return Err(ConfigError::InvalidPoolArg(format!(
                    "duplicate backend '{backend}' in pool list"
                )));
            }
        }
        explicit_pool
    } else if let Some(single) = cli_backend {
        vec![single]
    } else if !cfg.pool.is_empty() {
        cfg.pool
    } else {
        return Err(ConfigError::MissingBackendOrPool);
    };

    let resolved_pool_set: BTreeSet<BackendId> = pool.iter().copied().collect();
    for (pattern, target) in &cfg.aliases {
        if !resolved_pool_set.contains(&target.backend) {
            return Err(ConfigError::Validation(format!(
                "alias '{pattern}' targets backend '{}' which is absent from resolved pool",
                target.backend
            )));
        }
    }

    Ok(ResolvedRuntimeConfig {
        pool,
        sticky_ttl_secs: cfg.sticky_ttl_secs,
        default_cooldown_secs: cfg.default_cooldown_secs,
        quotas: cfg.quotas,
        aliases: cfg.aliases,
        vscode_lm: cfg.vscode_lm,
        local_preroute: cfg.local_preroute,
    })
}

/// Validates that a `vscode_lm.url` points strictly to a loopback HTTP(S) endpoint
/// (`127.0.0.0/8`, `[::1]`, or `localhost`), preventing bearer token exfiltration to remote hosts.
pub fn validate_loopback_url(raw: &str) -> Result<(), ConfigError> {
    validate_loopback_url_for("vscode_lm.url", raw)
}

/// Validates that `raw` (for config key `field_name`) points strictly to a loopback HTTP(S) endpoint.
pub fn validate_loopback_url_for(field_name: &str, raw: &str) -> Result<(), ConfigError> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .ok_or_else(|| {
            ConfigError::Validation(format!(
                "{field_name} '{raw}' must start with http:// or https://"
            ))
        })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(ConfigError::Validation(format!(
            "{field_name} '{raw}' has an invalid authority"
        )));
    }

    let (host, port_opt) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some(end) = bracketed.find(']') else {
            return Err(ConfigError::Validation(format!(
                "{field_name} '{raw}' has an unclosed IPv6 host"
            )));
        };
        let host = &bracketed[..end];
        let after = &bracketed[end + 1..];
        let port = if after.is_empty() {
            None
        } else {
            let Some(port_str) = after.strip_prefix(':') else {
                return Err(ConfigError::Validation(format!(
                    "{field_name} '{raw}' has trailing characters after IPv6 host"
                )));
            };
            Some(port_str)
        };
        (host, port)
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        (host, Some(port_str))
    } else {
        (authority, None)
    };

    if let Some(port_str) = port_opt
        && port_str.parse::<u16>().ok().filter(|&p| p > 0).is_none()
    {
        return Err(ConfigError::Validation(format!(
            "{field_name} '{raw}' has an invalid port"
        )));
    }

    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
        || host
            .parse::<Ipv6Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);

    if !is_loopback {
        return Err(ConfigError::Validation(format!(
            "{field_name} '{raw}' must target a loopback host (127.0.0.1, [::1], or localhost)"
        )));
    }

    Ok(())
}

/// Resolves an exact or longest trailing-`*` prefix alias in a single pass.
pub(crate) fn resolve_model_alias<'a>(
    aliases: &'a BTreeMap<String, ModelAliasTarget>,
    requested_model: &str,
) -> Option<&'a ModelAliasTarget> {
    resolve_model_alias_entry(aliases, requested_model).map(|(_, target)| target)
}

fn resolve_model_alias_entry<'a>(
    aliases: &'a BTreeMap<String, ModelAliasTarget>,
    requested_model: &str,
) -> Option<(&'a str, &'a ModelAliasTarget)> {
    if let Some((key, target)) = aliases.get_key_value(requested_model) {
        return Some((key.as_str(), target));
    }

    let mut best: Option<(usize, &'a str, &'a ModelAliasTarget)> = None;
    for (pattern, target) in aliases {
        let Some(prefix) = pattern.strip_suffix('*') else {
            continue;
        };
        if requested_model.starts_with(prefix) {
            let prefix_len = prefix.len();
            if best.is_none_or(|(best_len, _, _)| prefix_len > best_len) {
                best = Some((prefix_len, pattern.as_str(), target));
            }
        }
    }
    best.map(|(_, key, target)| (key, target))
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

/// Validates and atomically writes `cfg` as pretty-printed JSON (`0600` on Unix) to `path`.
pub fn save_config_atomic(path: &Path, cfg: &SubrunConfig) -> Result<(), ConfigError> {
    cfg.validate()?;
    let mut rendered = serde_json::to_string_pretty(cfg).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    rendered.push('\n');

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let existed = parent.exists();
        if existed
            && let Ok(meta) = fs::symlink_metadata(parent)
            && meta.file_type().is_symlink()
        {
            return Err(ConfigError::Io {
                path: parent.to_path_buf(),
                source: std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "refusing to write config inside symlinked parent directory",
                ),
            });
        }
        fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
        #[cfg(unix)]
        if !existed {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|source| {
                ConfigError::Io {
                    path: parent.to_path_buf(),
                    source,
                }
            })?;
        }
    }

    let tmp_name = format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.json"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(rendered.as_bytes())?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&tmp_path, rendered.as_bytes())?;
        }
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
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
            "codex-acp" => BackendId::CodexAcp,
            "gemini" => BackendId::Gemini,
            "vscode-lm" => BackendId::VscodeLm,
            other => {
                return Err(ConfigError::InvalidPoolArg(format!(
                    "unknown backend '{other}' (expected claude, copilot, agy, codex-acp, gemini, or vscode-lm)"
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
