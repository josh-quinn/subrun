use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::process::Command;
use tokio::sync::{Mutex, Semaphore, broadcast};
use tracing::warn;
use uuid::Uuid;

use crate::backend::AnyBackend;
use crate::config::{
    BackendQuotaConfig, LocalPreRouteConfig, ModelAliasTarget, SubrunConfig, VscodeLmConfig,
    load_config, save_config_atomic,
};
use crate::domain::BackendId;
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::telemetry::TelemetryHub;

const DASHBOARD_HTML: &str = include_str!("dashboard.html");
const DASHBOARD_CSS: &str = include_str!("app.css");
const DASHBOARD_JS: &str = include_str!("app.js");
const MAX_UI_BODY_BYTES: usize = 256 * 1024;
const PING_TIMEOUT_SECS: u64 = 4;
const MAX_CONCURRENT_SSE_STREAMS: usize = 16;
const MAX_CONCURRENT_PINGS: usize = 4;

static CONFIG_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SSE_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static PING_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();

#[derive(Debug, Error)]
pub enum UiError {
    #[error(
        "invalid --ui bind address '{addr}': must be a loopback address (127.0.0.1:<port>, [::1]:<port>, or localhost:<port>)"
    )]
    NonLoopbackBind { addr: String },
    #[error("failed to bind --ui listener on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

/// Parses and validates `--ui <ADDR>` strictly to loopback IP addresses.
///
/// Refuses wildcard (`0.0.0.0`, `[::]`), LAN, and arbitrary hostnames fail-closed so the
/// host control plane can never be exposed to untrusted containers or VMs.
pub fn parse_loopback_socket_addr(raw: &str) -> Result<SocketAddr, UiError> {
    let trimmed = raw.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        if sock.ip().is_loopback() {
            return Ok(sock);
        }
        return Err(UiError::NonLoopbackBind {
            addr: raw.to_owned(),
        });
    }

    if let Some(port_str) = trimmed
        .strip_prefix("localhost:")
        .or_else(|| trimmed.strip_prefix("LOCALHOST:"))
        && let Ok(port) = port_str.parse::<u16>()
    {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }

    Err(UiError::NonLoopbackBind {
        addr: raw.to_owned(),
    })
}

/// Generates a 256-bit CSPRNG hex session token for authenticating the localhost UI.
pub fn generate_session_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Read-only metadata about active proxy listeners displayed in the dashboard header.
#[derive(Debug, Clone, Serialize)]
pub struct ListenerSummary {
    pub http_port: u16,
    pub mitm_port: u16,
    pub transparent_addr: Option<String>,
    pub unix_bind: Option<String>,
    pub ui_addr: String,
}

/// Shared state for the dedicated localhost control-plane Axum server.
#[derive(Clone)]
pub struct UiState {
    pub backend: Arc<AnyBackend>,
    pub primary_backend: BackendId,
    pub diagnostics: Arc<TlsDiagnostics>,
    pub telemetry: Arc<TelemetryHub>,
    pub listeners: ListenerSummary,
    pub config_path: PathBuf,
    pub vscode_lm_url: String,
    pub vscode_lm_token: Option<String>,
    pub session_token: String,
}

/// Builds the dedicated localhost control-plane router (never mounted on untrusted proxy ports).
pub fn build_ui_router(state: UiState) -> Router {
    let api = Router::new()
        .route("/api/ui/state", get(handle_ui_state))
        .route("/api/ui/events", get(handle_ui_events))
        .route("/api/ui/pool/pin", post(handle_pool_pin))
        .route("/api/ui/pool/drain", post(handle_pool_drain))
        .route(
            "/api/ui/pool/clear-cooldown",
            post(handle_pool_clear_cooldown),
        )
        .route(
            "/api/ui/config",
            get(handle_get_config).put(handle_put_config),
        )
        .route("/api/ui/ping", post(handle_ping_backend))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_ui_auth_and_csrf,
        ));

    Router::new()
        .route("/", get(handle_dashboard_html))
        .route("/assets/app.css", get(handle_dashboard_css))
        .route("/assets/app.js", get(handle_dashboard_js))
        .merge(api)
        .layer(middleware::from_fn(apply_security_headers))
        .layer(DefaultBodyLimit::max(MAX_UI_BODY_BYTES))
        .with_state(state)
}

async fn apply_security_headers(req: Request, next: Next) -> Response {
    let headers = req.headers();
    if headers.contains_key(header::HOST) && !host_header_is_valid_loopback(headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "non-loopback Host header rejected" })),
        )
            .into_response();
    }
    if is_cross_site_fetch(headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "cross-site request rejected" })),
        )
            .into_response();
    }

    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'",
        ),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

async fn require_ui_auth_and_csrf(
    State(state): State<UiState>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    if !host_header_is_valid_loopback(headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "non-loopback Host header rejected" })),
        )
            .into_response();
    }
    if is_cross_site_fetch(headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "cross-site request rejected" })),
        )
            .into_response();
    }

    let is_mutating = matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if is_mutating && !origin_header_matches_ui_or_absent(headers, &state.listeners.ui_addr) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "cross-origin mutation rejected" })),
        )
            .into_response();
    }

    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.strip_prefix("Bearer ")
                .or_else(|| raw.strip_prefix("bearer "))
        })
        .map(str::trim);

    let authorized = bearer.is_some_and(|tok| {
        !tok.is_empty() && constant_time_eq(tok.as_bytes(), state.session_token.as_bytes())
    });
    if !authorized {
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid control-plane session token" })),
        )
            .into_response();
        resp.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return resp;
    }

    next.run(req).await
}

async fn handle_dashboard_html() -> Html<&'static str> {
    Html(DASHBOARD_HTML)
}

async fn handle_dashboard_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        DASHBOARD_CSS,
    )
        .into_response()
}

async fn handle_dashboard_js() -> Response {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        DASHBOARD_JS,
    )
        .into_response()
}

async fn handle_ui_state(State(state): State<UiState>) -> Json<Value> {
    let pool = state.backend.snapshot_for_ui(state.primary_backend);
    let telemetry = state.telemetry.snapshot();
    let tls_diagnostics = state.diagnostics.snapshot();
    let local_preroute = state
        .backend
        .local_preroute_config()
        .map(sanitize_local_preroute);
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "primary_backend": state.primary_backend.as_str(),
        "listeners": state.listeners,
        "config_path": state.config_path.display().to_string(),
        "pool": pool,
        "local_preroute": local_preroute,
        "telemetry": telemetry,
        "tls_diagnostics": tls_diagnostics,
    }))
}

async fn handle_ui_events(State(state): State<UiState>) -> Response {
    let sem = SSE_SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_SSE_STREAMS)))
        .clone();
    let Ok(permit) = sem.try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too many concurrent event streams" })),
        )
            .into_response();
    };

    let rx = state.telemetry.subscribe();
    let event_stream = stream::unfold((rx, permit), |(mut rx, permit)| async move {
        loop {
            match tokio::time::timeout(Duration::from_secs(15), rx.recv()).await {
                Ok(Ok(event)) => {
                    if let Ok(payload) = serde_json::to_string(&event) {
                        let frame = format!("data: {payload}\n\n");
                        return Some((Ok::<Bytes, Infallible>(Bytes::from(frame)), (rx, permit)));
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    let frame = format!(
                        "data: {}\n\n",
                        json!({ "type": "lagged", "skipped": skipped })
                    );
                    return Some((Ok(Bytes::from(frame)), (rx, permit)));
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                Err(_) => {
                    return Some((Ok(Bytes::from(": keepalive\n\n")), (rx, permit)));
                }
            }
        }
    });

    let mut resp = Response::new(Body::from_stream(event_stream));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

#[derive(Debug, Deserialize)]
struct PinRequest {
    backend: Option<BackendId>,
}

async fn handle_pool_pin(State(state): State<UiState>, Json(req): Json<PinRequest>) -> Response {
    match state.backend.set_pinned_backend(req.backend) {
        Ok(snapshot) => {
            state.telemetry.publish_pool_updated(snapshot.clone());
            Json(json!({ "ok": true, "pool": snapshot })).into_response()
        }
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct DrainRequest {
    backend: BackendId,
    drained: bool,
}

async fn handle_pool_drain(
    State(state): State<UiState>,
    Json(req): Json<DrainRequest>,
) -> Response {
    match state.backend.set_backend_drained(req.backend, req.drained) {
        Ok(snapshot) => {
            state.telemetry.publish_pool_updated(snapshot.clone());
            Json(json!({ "ok": true, "pool": snapshot })).into_response()
        }
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct ClearCooldownRequest {
    backend: BackendId,
}

async fn handle_pool_clear_cooldown(
    State(state): State<UiState>,
    Json(req): Json<ClearCooldownRequest>,
) -> Response {
    match state.backend.clear_backend_cooldown(req.backend) {
        Ok(snapshot) => {
            state.telemetry.publish_pool_updated(snapshot.clone());
            Json(json!({ "ok": true, "pool": snapshot })).into_response()
        }
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response(),
    }
}

#[derive(Debug, Serialize)]
struct SanitizedVscodeLmView {
    url: Option<String>,
    token_configured: bool,
}

#[derive(Debug, Serialize)]
struct SanitizedLocalPreRouteView {
    enabled: bool,
    url: String,
    model: String,
    token_configured: bool,
    max_prompt_chars: usize,
    max_messages: usize,
    allow_tools: bool,
    allow_structured: bool,
    timeout_secs: u64,
}

fn sanitize_local_preroute(cfg: &LocalPreRouteConfig) -> SanitizedLocalPreRouteView {
    SanitizedLocalPreRouteView {
        enabled: cfg.enabled,
        url: cfg.url.clone(),
        model: cfg.model.clone(),
        token_configured: cfg.token.as_deref().is_some_and(|t| !t.trim().is_empty()),
        max_prompt_chars: cfg.max_prompt_chars,
        max_messages: cfg.max_messages,
        allow_tools: cfg.allow_tools,
        allow_structured: cfg.allow_structured,
        timeout_secs: cfg.timeout_secs,
    }
}

#[derive(Debug, Serialize)]
struct SanitizedConfigView {
    config_path: String,
    exists: bool,
    pool: Vec<BackendId>,
    sticky_ttl_secs: u64,
    default_cooldown_secs: u64,
    quotas: BTreeMap<BackendId, BackendQuotaConfig>,
    aliases: BTreeMap<String, ModelAliasTarget>,
    vscode_lm: SanitizedVscodeLmView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_preroute: Option<SanitizedLocalPreRouteView>,
}

fn sanitize_config(
    path: &std::path::Path,
    exists: bool,
    cfg: &SubrunConfig,
) -> SanitizedConfigView {
    let token_configured = cfg
        .vscode_lm
        .token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    SanitizedConfigView {
        config_path: path.display().to_string(),
        exists,
        pool: cfg.pool.clone(),
        sticky_ttl_secs: cfg.sticky_ttl_secs,
        default_cooldown_secs: cfg.default_cooldown_secs,
        quotas: cfg.quotas.clone(),
        aliases: cfg.aliases.clone(),
        vscode_lm: SanitizedVscodeLmView {
            url: cfg.vscode_lm.url.clone(),
            token_configured,
        },
        local_preroute: cfg.local_preroute.as_ref().map(sanitize_local_preroute),
    }
}

async fn handle_get_config(State(state): State<UiState>) -> Response {
    let exists = state.config_path.exists();
    match load_config(exists.then_some(state.config_path.as_path())) {
        Ok(Some(cfg)) => Json(sanitize_config(&state.config_path, true, &cfg)).into_response(),
        Ok(None) => Json(sanitize_config(
            &state.config_path,
            false,
            &SubrunConfig::default(),
        ))
        .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VscodeLmUpdateInput {
    #[serde(default)]
    url: Option<String>,
    /// Optional replacement token; omit to preserve existing stored token.
    #[serde(default)]
    token: Option<String>,
    /// Set `true` to explicitly clear any stored token.
    #[serde(default)]
    clear_token: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPreRouteUpdateInput {
    #[serde(default)]
    enabled: bool,
    url: String,
    model: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    clear_token: bool,
    #[serde(default = "default_ui_preroute_max_prompt_chars")]
    max_prompt_chars: usize,
    #[serde(default = "default_ui_preroute_max_messages")]
    max_messages: usize,
    #[serde(default)]
    allow_tools: bool,
    #[serde(default)]
    allow_structured: bool,
    #[serde(default = "default_ui_preroute_timeout_secs")]
    timeout_secs: u64,
}

fn default_ui_preroute_max_prompt_chars() -> usize {
    600
}

fn default_ui_preroute_max_messages() -> usize {
    4
}

fn default_ui_preroute_timeout_secs() -> u64 {
    10
}

/// Distinguishes omitted `local_preroute` (`None`, preserve existing) from explicit `null`
/// (`Some(None)`, clear existing) and object updates (`Some(Some(val))`).
fn deserialize_optional_nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigUpdatePayload {
    #[serde(default)]
    pool: Vec<BackendId>,
    sticky_ttl_secs: u64,
    default_cooldown_secs: u64,
    #[serde(default)]
    quotas: BTreeMap<BackendId, BackendQuotaConfig>,
    #[serde(default)]
    aliases: BTreeMap<String, ModelAliasTarget>,
    #[serde(default)]
    vscode_lm: Option<VscodeLmUpdateInput>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    local_preroute: Option<Option<LocalPreRouteUpdateInput>>,
}

async fn handle_put_config(
    State(state): State<UiState>,
    Json(payload): Json<ConfigUpdatePayload>,
) -> Response {
    let _write_guard = CONFIG_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .await;

    let existing = if state.config_path.exists() {
        match load_config(Some(&state.config_path)) {
            Ok(Some(cfg)) => cfg,
            Ok(None) => SubrunConfig::default(),
            Err(err) => {
                warn!(error = %err, "UI PUT /api/ui/config refused to overwrite unreadable config");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "error": "refusing to overwrite unreadable existing config.json"
                    })),
                )
                    .into_response();
            }
        }
    } else {
        SubrunConfig::default()
    };

    let vscode_lm = match payload.vscode_lm {
        Some(update) => {
            let token = if update.clear_token {
                None
            } else if let Some(new_tok) = update.token.filter(|t| !t.trim().is_empty()) {
                Some(new_tok)
            } else {
                existing.vscode_lm.token
            };
            VscodeLmConfig {
                url: update.url.filter(|u| !u.trim().is_empty()),
                token,
            }
        }
        None => existing.vscode_lm,
    };

    let local_preroute = match payload.local_preroute {
        None => existing.local_preroute,
        Some(None) => None,
        Some(Some(update)) => {
            let prev_tok = existing.local_preroute.and_then(|p| p.token);
            let token = if update.clear_token {
                None
            } else if let Some(new_tok) = update.token.filter(|t| !t.trim().is_empty()) {
                Some(new_tok)
            } else {
                prev_tok
            };
            Some(LocalPreRouteConfig {
                enabled: update.enabled,
                url: update.url,
                model: update.model,
                token,
                max_prompt_chars: update.max_prompt_chars,
                max_messages: update.max_messages,
                allow_tools: update.allow_tools,
                allow_structured: update.allow_structured,
                timeout_secs: update.timeout_secs,
            })
        }
    };

    let updated = SubrunConfig {
        pool: payload.pool,
        sticky_ttl_secs: payload.sticky_ttl_secs,
        default_cooldown_secs: payload.default_cooldown_secs,
        quotas: payload.quotas,
        aliases: payload.aliases,
        vscode_lm,
        local_preroute,
    };

    if let Err(err) = save_config_atomic(&state.config_path, &updated) {
        let (status, msg) = match err {
            crate::config::ConfigError::Validation(_)
            | crate::config::ConfigError::InvalidPoolArg(_) => {
                (StatusCode::BAD_REQUEST, err.to_string())
            }
            _ => {
                warn!(error = %err, "UI PUT /api/ui/config failed to persist config.json");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to save config.json".to_owned(),
                )
            }
        };
        return (status, Json(json!({ "error": msg }))).into_response();
    }

    Json(json!({
        "ok": true,
        "restart_note": "Saved atomically. Restart `subrun serve` to reload pool, aliases, quotas, vscode_lm, or local_preroute.",
        "config": sanitize_config(&state.config_path, true, &updated),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct PingRequest {
    backend: BackendId,
}

#[derive(Debug, Serialize)]
struct PingResult {
    backend: BackendId,
    ok: bool,
    latency_ms: u64,
    detail: String,
}

async fn handle_ping_backend(
    State(state): State<UiState>,
    Json(req): Json<PingRequest>,
) -> Response {
    let sem = PING_SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_PINGS)))
        .clone();
    let Ok(_permit) = sem.try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too many concurrent backend pings" })),
        )
            .into_response();
    };

    let started = Instant::now();
    let (ok, detail) = match req.backend {
        BackendId::Claude => probe_cli_version("claude", &["--version"]).await,
        BackendId::Copilot => probe_cli_version("copilot", &["--version"]).await,
        BackendId::Agy => probe_cli_version("agy", &["--version"]).await,
        BackendId::CodexAcp => probe_cli_version("codex-acp", &["--version"]).await,
        BackendId::Gemini => probe_cli_version("gemini", &["--version"]).await,
        BackendId::VscodeLm => {
            probe_vscode_lm(&state.vscode_lm_url, state.vscode_lm_token.as_deref()).await
        }
    };
    Json(PingResult {
        backend: req.backend,
        ok,
        latency_ms: started.elapsed().as_millis() as u64,
        detail,
    })
    .into_response()
}

async fn probe_cli_version(program: &str, args: &[&str]) -> (bool, String) {
    let fut = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();

    match tokio::time::timeout(Duration::from_secs(PING_TIMEOUT_SECS), fut).await {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let first = stdout
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("ok")
                .trim();
            (true, first.chars().take(120).collect())
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg = stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("non-zero exit status");
            (
                false,
                format!(
                    "exit {:?}: {}",
                    output.status.code(),
                    msg.chars().take(120).collect::<String>()
                ),
            )
        }
        Ok(Err(err)) => (false, format!("spawn failed: {err}")),
        Err(_) => (false, format!("probe timed out after {PING_TIMEOUT_SECS}s")),
    }
}

async fn probe_vscode_lm(completions_url: &str, token: Option<&str>) -> (bool, String) {
    if crate::config::validate_loopback_url(completions_url).is_err() {
        return (false, "refusing non-loopback vscode-lm URL".to_owned());
    }
    let models_url = derive_models_url(completions_url);
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(PING_TIMEOUT_SECS))
        .timeout(Duration::from_secs(PING_TIMEOUT_SECS));
    if let Some(port) = extract_localhost_port(&models_url) {
        builder = builder.resolve(
            "localhost",
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        );
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(_) => return (false, "client build failed".to_owned()),
    };

    let mut req = client.get(&models_url);
    if let Some(tok) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(tok);
    }

    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            let count = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("data")?.as_array().map(Vec::len));
            match count {
                Some(n) => (true, format!("reachable ({n} model(s) exposed)")),
                None => (true, "reachable (HTTP 200)".to_owned()),
            }
        }
        Ok(resp) => (false, format!("HTTP {}", resp.status().as_u16())),
        Err(_) => (false, "unreachable".to_owned()),
    }
}

fn extract_localhost_port(url: &str) -> Option<u16> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let (host, port_str) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    match port_str {
        Some(p) => p.parse::<u16>().ok().filter(|&port| port > 0),
        None => Some(if url.starts_with("https://") { 443 } else { 80 }),
    }
}

fn derive_models_url(completions_url: &str) -> String {
    if let Some(prefix) = completions_url.strip_suffix("/v1/chat/completions") {
        format!("{prefix}/v1/models")
    } else if let Some(prefix) = completions_url.strip_suffix("/chat/completions") {
        format!("{prefix}/models")
    } else {
        let trimmed = completions_url.trim_end_matches('/');
        format!("{trimmed}/v1/models")
    }
}

/// Forwards live `TlsDiagnostics` events into `TelemetryHub` until `shutdown` fires.
pub fn spawn_tls_telemetry_forwarder(
    diagnostics: Arc<TlsDiagnostics>,
    telemetry: Arc<TelemetryHub>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = diagnostics.subscribe();
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                ev = rx.recv() => {
                    match ev {
                        Ok(event) => telemetry.publish_tls_failure(event),
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
}

fn is_cross_site_fetch(headers: &HeaderMap) -> bool {
    for val in headers.get_all("sec-fetch-site") {
        let Ok(s) = val.to_str() else {
            return true;
        };
        if s.trim().eq_ignore_ascii_case("cross-site") {
            return true;
        }
    }
    false
}

fn host_header_is_valid_loopback(headers: &HeaderMap) -> bool {
    let mut iter = headers.get_all(header::HOST).iter();
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(host) = first.to_str() else {
        return false;
    };
    parse_loopback_authority(host).is_some()
}

fn origin_header_matches_ui_or_absent(headers: &HeaderMap, ui_addr: &str) -> bool {
    let mut iter = headers.get_all(header::ORIGIN).iter();
    let Some(first) = iter.next() else {
        return true;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(origin) = first.to_str() else {
        return false;
    };
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    let Some(authority) = rest else {
        return false;
    };
    if authority.contains('/') {
        return false;
    }
    let Some(origin_port) = parse_loopback_authority(authority) else {
        return false;
    };
    if let Ok(ui_sock) = parse_loopback_socket_addr(ui_addr)
        && ui_sock.port() != 0
    {
        return origin_port == Some(ui_sock.port());
    }
    true
}

/// Validates a loopback authority (`127.0.0.1[:port]`, `[::1][:port]`, `localhost[:port]`),
/// enforcing strict numeric ports (`1..=65535`) when a port is present.
fn parse_loopback_authority(raw: &str) -> Option<Option<u16>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let (host, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        let (h, port_part) = rest.split_once(']')?;
        let port = if port_part.is_empty() {
            None
        } else {
            let p = port_part.strip_prefix(':')?;
            let parsed = p.parse::<u16>().ok().filter(|&v| v > 0)?;
            Some(parsed)
        };
        (h, port)
    } else if let Some((h, port_str)) = trimmed.rsplit_once(':') {
        let parsed = port_str.parse::<u16>().ok().filter(|&v| v > 0)?;
        (h, Some(parsed))
    } else {
        (trimmed, None)
    };

    if host.eq_ignore_ascii_case("localhost") {
        return Some(port);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let is_loopback = match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => v6 == Ipv6Addr::LOCALHOST,
        };
        if is_loopback {
            return Some(port);
        }
    }
    None
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let da = crate::hash::sha256(a);
    let db = crate::hash::sha256(b);
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= da[i] ^ db[i];
    }
    diff == 0
}
