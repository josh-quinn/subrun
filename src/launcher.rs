use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use tempfile::TempDir;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::backend::AnyBackend;
use crate::backend::hybrid::HybridPreRouteBackend;
use crate::backend::pool::{PoolConfig, PoolMember, PooledBackend};
use crate::bridge_transport::{BridgeTransportError, UnixTarget, wait_for_shutdown_signal};
#[cfg(unix)]
use crate::bridge_transport::{bind_unix_listener_checked, serve_unix_listener};
use crate::config::{self, ConfigError};
use crate::domain::{BackendError, BackendId, TargetHost, ToolBridgeMode};
use crate::hooks::{self, HookArtifacts, HookError};
use crate::proxy::ca::{CaBundlePaths, CaError, CertificateAuthority};
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::proxy::mitm::serve_mitm_with_diagnostics;
use crate::proxy::router::{build_router_with_diagnostics, build_router_with_telemetry};
use crate::proxy::transparent::serve_transparent_with_diagnostics;
use crate::telemetry::TelemetryHub;
use crate::ui::{
    ListenerSummary, UiError, UiState, build_ui_router, generate_session_token,
    parse_loopback_socket_addr, spawn_tls_telemetry_forwarder,
};

pub const DEFAULT_VSCODE_LM_URL: &str = "http://127.0.0.1:4000/v1/chat/completions";
pub const DUMMY_API_KEY: &str = "sk-subrun-local";

#[derive(Debug, Error)]
pub enum LauncherError {
    #[error("no command provided for `subrun exec`")]
    EmptyCommand,
    #[error("config error: {0}")]
    Config(#[from] ConfigError),
    #[error("backend error: {0}")]
    Backend(#[from] BackendError),
    #[error("CA error: {0}")]
    Ca(#[from] CaError),
    #[error("Tier 3 hook error: {0}")]
    Hook(#[from] HookError),
    #[error("bridge transport error: {0}")]
    BridgeTransport(#[from] BridgeTransportError),
    #[error("control-plane UI error: {0}")]
    Ui(#[from] UiError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub backend: Option<BackendId>,
    pub pool: Option<Vec<BackendId>>,
    pub config_path: Option<PathBuf>,
    pub tool_bridge: ToolBridgeMode,
    pub vscode_lm_url: Option<String>,
    pub vscode_lm_token: Option<String>,
    pub mitm_only: bool,
    pub tier3_hooks: bool,
    pub electron: bool,
    pub command: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub backend: Option<BackendId>,
    pub pool: Option<Vec<BackendId>>,
    pub config_path: Option<PathBuf>,
    pub tool_bridge: ToolBridgeMode,
    pub bind: String,
    pub mitm_bind: String,
    pub transparent_bind: Option<String>,
    pub unix_bind: Option<PathBuf>,
    pub unix_mode: u32,
    pub unix_target: UnixTarget,
    pub ca_dir: Option<PathBuf>,
    pub vscode_lm_url: Option<String>,
    pub vscode_lm_token: Option<String>,
    pub ui_bind: Option<String>,
}

/// Resolves the VS Code LM bridge bearer token with CLI > env > config precedence,
/// ignoring empty strings.
pub fn resolve_vscode_lm_token(
    cli_token: Option<String>,
    env_token: Option<String>,
    config_token: Option<String>,
) -> Option<String> {
    cli_token
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env_token.filter(|s| !s.trim().is_empty()))
        .or_else(|| config_token.filter(|s| !s.trim().is_empty()))
}

/// Builds a configured single backend or [`PooledBackend`] from CLI overrides and optional JSON config.
///
/// Wraps in [`AnyBackend::Pool`] whenever multiple backends, aliases, or quotas are configured so
/// single-backend configs with `quotas` or `aliases` still enforce policy.
pub fn build_configured_backend(
    backend: Option<BackendId>,
    pool: Option<&[BackendId]>,
    config_path: Option<&Path>,
    default_config_path: Option<&Path>,
    vscode_lm_url: Option<&str>,
    vscode_lm_token: Option<&str>,
    tool_bridge: ToolBridgeMode,
) -> Result<(Arc<AnyBackend>, BackendId), LauncherError> {
    let loaded = config::load_config_with_default(config_path, default_config_path)?;
    let resolved = config::merge_runtime_config(loaded, backend, pool.map(<[BackendId]>::to_vec))?;

    let effective_vscode_lm_url = vscode_lm_url
        .map(str::to_owned)
        .or(resolved.vscode_lm.url)
        .unwrap_or_else(|| DEFAULT_VSCODE_LM_URL.to_owned());
    let effective_vscode_lm_token = resolve_vscode_lm_token(
        vscode_lm_token.map(str::to_owned),
        std::env::var("SUBRUN_VSCODE_LM_TOKEN").ok(),
        resolved.vscode_lm.token,
    );
    let vscode_lm_auth_configured = effective_vscode_lm_token
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    debug!(vscode_lm_auth_configured, "resolved vscode-lm bridge auth");

    let primary_id = resolved.pool[0];
    let core_backend =
        if resolved.pool.len() == 1 && resolved.aliases.is_empty() && resolved.quotas.is_empty() {
            AnyBackend::new_with_vscode_token(
                primary_id,
                effective_vscode_lm_url,
                effective_vscode_lm_token,
                tool_bridge,
            )?
        } else {
            let mut members = Vec::with_capacity(resolved.pool.len());
            for member_id in resolved.pool {
                let inner = AnyBackend::new_with_vscode_token(
                    member_id,
                    effective_vscode_lm_url.clone(),
                    effective_vscode_lm_token.clone(),
                    tool_bridge,
                )?;
                members.push(PoolMember {
                    id: member_id,
                    backend: Arc::new(inner),
                });
            }

            let pool_cfg = PoolConfig {
                sticky_ttl: Duration::from_secs(resolved.sticky_ttl_secs),
                default_cooldown: Duration::from_secs(resolved.default_cooldown_secs),
                quotas: resolved.quotas,
                aliases: resolved.aliases,
            };
            AnyBackend::Pool(Box::new(PooledBackend::new(members, pool_cfg)))
        };

    let final_backend = match resolved.local_preroute {
        Some(pre) if pre.enabled => {
            info!(
                url = %pre.url,
                model = %pre.model,
                max_prompt_chars = pre.max_prompt_chars,
                "hybrid local pre-routing enabled"
            );
            AnyBackend::Hybrid(Box::new(HybridPreRouteBackend::new(pre, core_backend)?))
        }
        _ => core_backend,
    };

    Ok((Arc::new(final_backend), primary_id))
}

/// Computes environment variables injected into `subrun exec` child processes.
pub fn build_child_env(
    http_port: u16,
    mitm_port: u16,
    bundle: &CaBundlePaths,
    mitm_only: bool,
) -> Vec<(String, String)> {
    let proxy_url = format!("http://127.0.0.1:{mitm_port}");
    let merged = bundle.merged_bundle_path.to_string_lossy().into_owned();
    let ca_only = bundle.ca_pem_path.to_string_lossy().into_owned();

    let mut env = vec![
        ("OPENAI_API_KEY".to_owned(), DUMMY_API_KEY.to_owned()),
        ("CODEX_API_KEY".to_owned(), DUMMY_API_KEY.to_owned()),
        ("ANTHROPIC_API_KEY".to_owned(), DUMMY_API_KEY.to_owned()),
        ("GEMINI_API_KEY".to_owned(), DUMMY_API_KEY.to_owned()),
        ("GOOGLE_API_KEY".to_owned(), DUMMY_API_KEY.to_owned()),
        ("HTTPS_PROXY".to_owned(), proxy_url.clone()),
        ("HTTP_PROXY".to_owned(), proxy_url),
        ("NO_PROXY".to_owned(), "127.0.0.1,localhost".to_owned()),
        ("no_proxy".to_owned(), "127.0.0.1,localhost".to_owned()),
        ("SSL_CERT_FILE".to_owned(), merged.clone()),
        ("REQUESTS_CA_BUNDLE".to_owned(), merged.clone()),
        ("CURL_CA_BUNDLE".to_owned(), merged),
        ("NODE_EXTRA_CA_CERTS".to_owned(), ca_only),
        ("NODE_USE_ENV_PROXY".to_owned(), "1".to_owned()),
    ];

    if !mitm_only {
        env.push((
            "OPENAI_BASE_URL".to_owned(),
            format!("http://127.0.0.1:{http_port}/v1"),
        ));
        env.push((
            "ANTHROPIC_BASE_URL".to_owned(),
            format!("http://127.0.0.1:{http_port}"),
        ));
        env.push((
            "GOOGLE_GEMINI_BASE_URL".to_owned(),
            format!("http://127.0.0.1:{http_port}"),
        ));
    }

    env
}

/// Computes Tier 3 `NODE_OPTIONS` and `PYTHONPATH` overrides preserving any existing values.
pub fn build_tier3_env(
    existing_node_options: Option<&str>,
    existing_pythonpath: Option<&str>,
    artifacts: &HookArtifacts,
) -> Vec<(String, String)> {
    vec![
        (
            "NODE_OPTIONS".to_owned(),
            hooks::merge_node_options(existing_node_options, &artifacts.node_hook_path),
        ),
        (
            "PYTHONPATH".to_owned(),
            hooks::merge_pythonpath(existing_pythonpath, &artifacts.python_hook_dir),
        ),
    ]
}

pub async fn run_exec(opts: ExecOptions) -> Result<i32, LauncherError> {
    let (program, args) = opts
        .command
        .split_first()
        .ok_or(LauncherError::EmptyCommand)?;

    let temp_dir = TempDir::new()?;
    let ca = Arc::new(CertificateAuthority::generate()?);
    let bundle = ca.write_bundle(temp_dir.path())?;

    let default_cfg = config::default_config_path();
    let (backend, primary_backend) = build_configured_backend(
        opts.backend,
        opts.pool.as_deref(),
        opts.config_path.as_deref(),
        default_cfg.as_deref(),
        opts.vscode_lm_url.as_deref(),
        opts.vscode_lm_token.as_deref(),
        opts.tool_bridge,
    )?;
    let diagnostics = Arc::new(TlsDiagnostics::default());
    let router = build_router_with_diagnostics(
        Arc::clone(&backend),
        primary_backend,
        Some(Arc::clone(&diagnostics)),
    );

    let http_listener = TcpListener::bind("127.0.0.1:0").await?;
    let mitm_listener = TcpListener::bind("127.0.0.1:0").await?;
    let http_port = http_listener.local_addr()?.port();
    let mitm_port = mitm_listener.local_addr()?.port();

    let tier3_env = if opts.tier3_hooks {
        let artifacts = hooks::write_tier3_hooks(temp_dir.path(), &bundle.merged_bundle_path)?;
        let existing_node = std::env::var("NODE_OPTIONS").ok();
        let existing_python = std::env::var("PYTHONPATH").ok();
        build_tier3_env(
            existing_node.as_deref(),
            existing_python.as_deref(),
            &artifacts,
        )
    } else {
        Vec::new()
    };

    let electron_args = if opts.electron {
        let leaf_der = ca.leaf_cert_der(TargetHost::OpenAi)?;
        let pin = hooks::spki_pin_sha256_base64(&leaf_der)?;
        hooks::build_electron_args(mitm_port, &pin, args)
    } else {
        Vec::new()
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let http_task = spawn_http_server(http_listener, router.clone(), shutdown_rx.clone());
    let mitm_task = tokio::spawn(serve_mitm_with_diagnostics(
        mitm_listener,
        ca,
        router,
        shutdown_rx,
        diagnostics,
    ));

    info!(
        backend = %primary_backend,
        tool_bridge = %opts.tool_bridge,
        http_port,
        mitm_port,
        mitm_only = opts.mitm_only,
        tier3_hooks = opts.tier3_hooks,
        electron = opts.electron,
        "subrun exec proxy ready"
    );

    let mut cmd = Command::new(program);
    cmd.args(&electron_args)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    if opts.mitm_only {
        cmd.env_remove("OPENAI_BASE_URL");
        cmd.env_remove("ANTHROPIC_BASE_URL");
        cmd.env_remove("GOOGLE_GEMINI_BASE_URL");
    }

    for (k, v) in build_child_env(http_port, mitm_port, &bundle, opts.mitm_only) {
        cmd.env(k, v);
    }
    for (k, v) in tier3_env {
        cmd.env(k, v);
    }

    let status = cmd.status().await?;

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        let _ = http_task.await;
        let _ = mitm_task.await;
    })
    .await;

    Ok(exit_code_from_status(status))
}

pub async fn run_serve(opts: ServeOptions) -> Result<i32, LauncherError> {
    let _temp_guard;
    let ca_dir = match opts.ca_dir {
        Some(dir) => {
            _temp_guard = None;
            dir
        }
        None => {
            let td = TempDir::new()?;
            let path = td.path().to_path_buf();
            _temp_guard = Some(td);
            path
        }
    };

    let ca = Arc::new(CertificateAuthority::generate()?);
    let bundle = ca.write_bundle(&ca_dir)?;

    let default_cfg = config::default_config_path();
    let effective_config_path = opts
        .config_path
        .clone()
        .or_else(|| default_cfg.clone())
        .unwrap_or_else(|| PathBuf::from("config.json"));
    let loaded_cfg =
        config::load_config_with_default(opts.config_path.as_deref(), default_cfg.as_deref())?;
    let effective_vscode_lm_url = opts
        .vscode_lm_url
        .clone()
        .or_else(|| loaded_cfg.as_ref().and_then(|c| c.vscode_lm.url.clone()))
        .unwrap_or_else(|| DEFAULT_VSCODE_LM_URL.to_owned());
    config::validate_loopback_url(&effective_vscode_lm_url)?;
    let effective_vscode_lm_token = resolve_vscode_lm_token(
        opts.vscode_lm_token.clone(),
        std::env::var("SUBRUN_VSCODE_LM_TOKEN").ok(),
        loaded_cfg.as_ref().and_then(|c| c.vscode_lm.token.clone()),
    );
    let (backend, primary_backend) = build_configured_backend(
        opts.backend,
        opts.pool.as_deref(),
        opts.config_path.as_deref(),
        default_cfg.as_deref(),
        opts.vscode_lm_url.as_deref(),
        opts.vscode_lm_token.as_deref(),
        opts.tool_bridge,
    )?;
    let diagnostics = Arc::new(TlsDiagnostics::default());
    let telemetry = opts.ui_bind.as_ref().map(|_| Arc::new(TelemetryHub::new()));
    let router = build_router_with_telemetry(
        Arc::clone(&backend),
        primary_backend,
        Some(Arc::clone(&diagnostics)),
        telemetry.as_ref().map(Arc::clone),
    );

    let ui_listener_and_token = match opts.ui_bind.as_deref() {
        Some(raw) => {
            let ui_sock = parse_loopback_socket_addr(raw)?;
            let listener = TcpListener::bind(ui_sock)
                .await
                .map_err(|source| UiError::Bind {
                    addr: ui_sock,
                    source,
                })?;
            let bound = listener.local_addr()?;
            let token = generate_session_token();
            Some((listener, bound, token))
        }
        None => None,
    };

    let http_listener = TcpListener::bind(&opts.bind).await?;
    let mitm_listener = TcpListener::bind(&opts.mitm_bind).await?;
    let transparent_listener = match opts.transparent_bind.as_deref() {
        Some(addr) => Some(TcpListener::bind(addr).await?),
        None => None,
    };
    let http_addr = http_listener.local_addr()?;
    let mitm_addr = mitm_listener.local_addr()?;
    let transparent_addr = transparent_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()?;

    #[cfg(unix)]
    let (unix_listener, unix_guard) = match opts.unix_bind.as_deref() {
        Some(path) => {
            let (listener, guard) = bind_unix_listener_checked(path, opts.unix_mode)?;
            (Some(listener), Some(guard))
        }
        None => (None, None),
    };
    #[cfg(not(unix))]
    if opts.unix_bind.is_some() {
        return Err(BridgeTransportError::UnsupportedPlatform("--unix-bind").into());
    }

    let ui_url = ui_listener_and_token
        .as_ref()
        .map(|(_, addr, token)| format!("http://{addr}/#token={token}"));

    print_serve_instructions(
        &backend,
        primary_backend,
        opts.tool_bridge,
        http_addr.port(),
        mitm_addr.port(),
        transparent_addr,
        opts.unix_bind.as_deref(),
        opts.unix_mode,
        opts.unix_target,
        ui_url.as_deref(),
        &bundle,
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let http_task = spawn_http_server(http_listener, router.clone(), shutdown_rx.clone());
    let (ui_task, tls_forwarder_task) = match (ui_listener_and_token, telemetry) {
        (Some((ui_listener, ui_bound, session_token)), Some(hub)) => {
            let ui_router = build_ui_router(UiState {
                backend: Arc::clone(&backend),
                primary_backend,
                diagnostics: Arc::clone(&diagnostics),
                telemetry: Arc::clone(&hub),
                listeners: ListenerSummary {
                    http_port: http_addr.port(),
                    mitm_port: mitm_addr.port(),
                    transparent_addr: transparent_addr.map(|a| a.to_string()),
                    unix_bind: opts.unix_bind.as_ref().map(|p| p.display().to_string()),
                    ui_addr: ui_bound.to_string(),
                },
                config_path: effective_config_path,
                vscode_lm_url: effective_vscode_lm_url,
                vscode_lm_token: effective_vscode_lm_token,
                session_token,
            });
            let ui_srv = spawn_http_server(ui_listener, ui_router, shutdown_rx.clone());
            let fwd =
                spawn_tls_telemetry_forwarder(Arc::clone(&diagnostics), hub, shutdown_rx.clone());
            (Some(ui_srv), Some(fwd))
        }
        _ => (None, None),
    };
    let transparent_task = transparent_listener.map(|tl| {
        tokio::spawn(serve_transparent_with_diagnostics(
            tl,
            Arc::clone(&ca),
            router.clone(),
            shutdown_rx.clone(),
            Arc::clone(&diagnostics),
        ))
    });
    #[cfg(unix)]
    let unix_task = unix_listener.map(|ul| {
        tokio::spawn(serve_unix_listener(
            ul,
            opts.unix_target,
            Arc::clone(&ca),
            router.clone(),
            Some(Arc::clone(&diagnostics)),
            shutdown_rx.clone(),
        ))
    });
    let mitm_task = tokio::spawn(serve_mitm_with_diagnostics(
        mitm_listener,
        ca,
        router,
        shutdown_rx,
        diagnostics,
    ));

    wait_for_shutdown_signal().await;

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        let _ = http_task.await;
        let _ = mitm_task.await;
        if let Some(task) = ui_task {
            let _ = task.await;
        }
        if let Some(task) = tls_forwarder_task {
            let _ = task.await;
        }
        if let Some(task) = transparent_task {
            let _ = task.await;
        }
        #[cfg(unix)]
        if let Some(task) = unix_task {
            let _ = task.await;
        }
    })
    .await;

    #[cfg(unix)]
    if let Some(guard) = unix_guard {
        guard.cleanup().await;
    }

    Ok(0)
}

fn spawn_http_server(
    listener: TcpListener,
    router: Router,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async move {
            while !*shutdown.borrow() {
                if shutdown.changed().await.is_err() {
                    break;
                }
            }
        });
        if let Err(err) = server.await {
            warn!(error = %err, "HTTP facade server exited with error");
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn print_serve_instructions(
    backend: &AnyBackend,
    primary_backend: BackendId,
    tool_bridge: ToolBridgeMode,
    http_port: u16,
    mitm_port: u16,
    transparent_addr: Option<std::net::SocketAddr>,
    unix_bind: Option<&Path>,
    unix_mode: u32,
    unix_target: UnixTarget,
    ui_url: Option<&str>,
    bundle: &CaBundlePaths,
) {
    let ca_pem = bundle.ca_pem_path.display();
    let merged = bundle.merged_bundle_path.display();
    let backend_desc = match backend {
        AnyBackend::Pool(pool) => {
            let ids: Vec<&str> = pool
                .member_ids()
                .into_iter()
                .map(BackendId::as_str)
                .collect();
            format!("pool={}", ids.join(","))
        }
        AnyBackend::Hybrid(hybrid) => match hybrid.inner() {
            AnyBackend::Pool(pool) => {
                let ids: Vec<&str> = pool
                    .member_ids()
                    .into_iter()
                    .map(BackendId::as_str)
                    .collect();
                format!("hybrid+pool={}", ids.join(","))
            }
            _ => format!("hybrid+backend={primary_backend}"),
        },
        _ => format!("backend={primary_backend}"),
    };
    eprintln!("subrun serve listening ({backend_desc}, tool_bridge={tool_bridge})");
    eprintln!("  HTTP facade : http://127.0.0.1:{http_port}");
    eprintln!("  MITM proxy  : http://127.0.0.1:{mitm_port}");
    if let Some(url) = ui_url {
        eprintln!("  Control UI  : {url}");
    }
    if let Some(addr) = transparent_addr {
        eprintln!("  Transparent : tls://{addr}");
    }
    if let Some(path) = unix_bind {
        eprintln!(
            "  Unix socket : unix:{} (mode=0o{:03o}, target={unix_target:?})",
            path.display(),
            unix_mode
        );
        eprintln!(
            "                Place the socket inside a 0o700 parent directory to avoid umask races between bind and chmod."
        );
    }
    eprintln!("  CA cert     : {ca_pem}");
    eprintln!("  CA bundle   : {merged}");
    eprintln!();
    eprintln!("Host shell:");
    eprintln!(
        "  export OPENAI_API_KEY={DUMMY_API_KEY} CODEX_API_KEY={DUMMY_API_KEY} ANTHROPIC_API_KEY={DUMMY_API_KEY} GEMINI_API_KEY={DUMMY_API_KEY} GOOGLE_API_KEY={DUMMY_API_KEY}"
    );
    eprintln!(
        "  export OPENAI_BASE_URL=http://127.0.0.1:{http_port}/v1 ANTHROPIC_BASE_URL=http://127.0.0.1:{http_port} GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:{http_port}"
    );
    eprintln!(
        "  export HTTPS_PROXY=http://127.0.0.1:{mitm_port} HTTP_PROXY=http://127.0.0.1:{mitm_port} NO_PROXY=127.0.0.1,localhost"
    );
    eprintln!(
        "  export SSL_CERT_FILE={merged} REQUESTS_CA_BUNDLE={merged} CURL_CA_BUNDLE={merged} NODE_EXTRA_CA_CERTS={ca_pem} NODE_USE_ENV_PROXY=1"
    );
    eprintln!();
    eprintln!("Docker / OrbStack / Kali container (bind 0.0.0.0 if needed):");
    eprintln!("  docker run --rm \\");
    eprintln!("    -v {ca_pem}:/etc/subrun-ca.pem:ro \\");
    eprintln!("    -e OPENAI_API_KEY={DUMMY_API_KEY} -e ANTHROPIC_API_KEY={DUMMY_API_KEY} \\");
    eprintln!("    -e OPENAI_BASE_URL=http://host.docker.internal:{http_port}/v1 \\");
    eprintln!("    -e ANTHROPIC_BASE_URL=http://host.docker.internal:{http_port} \\");
    eprintln!("    -e HTTPS_PROXY=http://host.docker.internal:{mitm_port} \\");
    eprintln!("    -e NODE_EXTRA_CA_CERTS=/etc/subrun-ca.pem -e NODE_USE_ENV_PROXY=1 \\");
    eprintln!("    <image> [cmd...]");
    eprintln!();
    eprintln!("Qubes ProxyVM / detonation VM (see deploy/qubes/QUBES.md):");
    eprintln!(
        "  Copy {ca_pem} into the guest trust store, expose :{mitm_port} over `subrun bridge-stdio --connect 127.0.0.1:{mitm_port}` (or --unix-bind), and keep real credentials off the guest."
    );
}

fn exit_code_from_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}
