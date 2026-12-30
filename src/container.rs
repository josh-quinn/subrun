use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::watch;
use tracing::{info, warn};
use uuid::Uuid;

use crate::config;
use crate::domain::{BackendError, BackendId, ToolBridgeMode};
use crate::launcher::{DUMMY_API_KEY, LauncherError, build_configured_backend};
use crate::proxy::ca::{CaBundlePaths, CaError, CertificateAuthority};
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::proxy::mitm::serve_mitm_with_diagnostics;
use crate::proxy::router::build_router_with_diagnostics;
use crate::proxy::transparent::serve_transparent_with_diagnostics;

pub const DEFAULT_SIDECAR_IMAGE: &str = "nicolaka/netshoot:v0.14";
pub const SIDECAR_READY_MARKER: &str = "SUBRUN_SIDECAR_READY";

const PROTECTED_API_KEYS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

const SENSITIVE_HOME_SUBDIRS: &[&str] =
    &[".claude", ".copilot", ".gemini", ".aws", ".ssh", ".config"];

const VALUE_TAKING_LONG_FLAGS: &[&str] = &[
    "--env",
    "--volume",
    "--mount",
    "--env-file",
    "--network",
    "--net",
    "--cap-add",
    "--cap-drop",
    "--name",
    "--entrypoint",
    "--user",
    "--workdir",
    "--publish",
    "--label",
    "--hostname",
    "--add-host",
    "--platform",
    "--pull",
    "--restart",
    "--memory",
    "--cpus",
    "--dns",
    "--tmpfs",
    "--device",
    "--gpus",
    "--ipc",
    "--pid",
    "--uts",
    "--userns",
    "--security-opt",
    "--log-driver",
    "--log-opt",
    "--stop-signal",
    "--stop-timeout",
    "--health-cmd",
    "--ulimit",
    "--sysctl",
];

const VALUE_TAKING_SHORT_FLAGS: &[char] = &['e', 'v', 'u', 'w', 'p', 'l', 'h', 'm'];

const SIDECAR_READY_TIMEOUT: Duration = Duration::from_secs(15);
const SIDECAR_POLL_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Debug, Error)]
pub enum ContainerError {
    #[error("no docker run arguments provided for `subrun container`")]
    EmptyDockerArgs,
    #[error("missing container image argument in docker run arguments")]
    MissingImage,
    #[error("forbidden host credential mount rejected: {0}")]
    ForbiddenMount(String),
    #[error("forbidden docker run flag rejected: {0}")]
    ForbiddenArg(String),
    #[error("failed to start netns sidecar: {0}")]
    SidecarStart(String),
    #[error("timed out waiting for netns sidecar readiness marker")]
    SidecarTimeout,
    #[error(transparent)]
    Launcher(#[from] LauncherError),
    #[error("backend error: {0}")]
    Backend(#[from] BackendError),
    #[error("CA error: {0}")]
    Ca(#[from] CaError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct ContainerOptions {
    pub backend: Option<BackendId>,
    pub pool: Option<Vec<BackendId>>,
    pub config_path: Option<PathBuf>,
    pub tool_bridge: ToolBridgeMode,
    pub vscode_lm_url: Option<String>,
    pub vscode_lm_token: Option<String>,
    pub sidecar_image: String,
    pub bind_host: String,
    pub rootless: bool,
    pub docker_args: Vec<String>,
}

/// Owns ephemeral sidecar (and optional generated target) containers and removes them once.
pub struct SidecarGuard {
    sidecar_name: String,
    target_name: Option<String>,
    docker_bin: PathBuf,
    cleaned: bool,
}

impl SidecarGuard {
    pub fn new(sidecar_name: String, target_name: Option<String>) -> Self {
        Self {
            sidecar_name,
            target_name,
            docker_bin: PathBuf::from("docker"),
            cleaned: false,
        }
    }

    #[doc(hidden)]
    pub fn with_docker_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.docker_bin = bin.into();
        self
    }

    pub fn sidecar_name(&self) -> &str {
        &self.sidecar_name
    }

    pub fn target_name(&self) -> Option<&str> {
        self.target_name.as_deref()
    }

    pub fn is_cleaned(&self) -> bool {
        self.cleaned
    }

    /// Removes the generated target container (if any) and the sidecar container idempotently.
    pub async fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        let docker_bin = self.docker_bin.clone();
        let names = self.removal_names();
        for name in names {
            let result = Command::new(&docker_bin)
                .args(["rm", "-f", &name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            if let Err(err) = result {
                warn!(container = %name, error = %err, "failed invoking docker rm -f during cleanup");
            }
        }
    }

    fn removal_names(&self) -> Vec<String> {
        let mut names = Vec::with_capacity(2);
        if let Some(target) = &self.target_name {
            names.push(target.clone());
        }
        names.push(self.sidecar_name.clone());
        names
    }
}

impl Drop for SidecarGuard {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        for name in self.removal_names() {
            let _ = std::process::Command::new(&self.docker_bin)
                .args(["rm", "-f", &name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

pub fn generate_sidecar_name() -> String {
    format!("subrun-net-{}", Uuid::new_v4().simple())
}

pub fn generate_target_name() -> String {
    format!("subrun-target-{}", Uuid::new_v4().simple())
}

/// Builds the POSIX shell script run inside the `NET_ADMIN` sidecar container.
pub fn build_sidecar_script(transparent_port: u16) -> String {
    format!(
        "set -eu\n\
         command -v iptables >/dev/null 2>&1 || {{ echo \"iptables not found in sidecar image\" >&2; exit 1; }}\n\
         host_ip=\"$(getent ahostsv4 host.docker.internal | awk 'NR==1{{print $1}}')\"\n\
         if [ -z \"$host_ip\" ]; then\n\
           echo \"failed to resolve host.docker.internal\" >&2\n\
           exit 1\n\
         fi\n\
         iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT --to-destination \"${{host_ip}}:{transparent_port}\"\n\
         if command -v ip6tables >/dev/null 2>&1; then\n\
           ip6tables -A OUTPUT -p tcp --dport 443 -j REJECT --reject-with tcp-reset 2>/dev/null || ip6tables -A OUTPUT -p tcp --dport 443 -j DROP 2>/dev/null || true\n\
         fi\n\
         trap 'exit 0' INT TERM\n\
         echo \"{SIDECAR_READY_MARKER}\"\n\
         while :; do sleep 3600 & wait $!; done"
    )
}

/// Builds `docker run` arguments for the ephemeral network sidecar (only container with `NET_ADMIN`).
pub fn build_sidecar_docker_args(name: &str, image: &str, transparent_port: u16) -> Vec<String> {
    vec![
        "run".to_owned(),
        "-d".to_owned(),
        "--rm".to_owned(),
        "--name".to_owned(),
        name.to_owned(),
        "--add-host=host.docker.internal:host-gateway".to_owned(),
        "--cap-add=NET_ADMIN".to_owned(),
        "--entrypoint".to_owned(),
        "sh".to_owned(),
        image.to_owned(),
        "-c".to_owned(),
        build_sidecar_script(transparent_port),
    ]
}

/// Validates user-supplied `docker run` flags strictly before the positional image argument (or `--`).
pub fn validate_target_docker_args(
    docker_args: &[String],
    home_dir: Option<&Path>,
) -> Result<(), ContainerError> {
    if docker_args.is_empty() {
        return Err(ContainerError::EmptyDockerArgs);
    }

    let mut saw_image = false;
    for flag in scan_pre_image_flags(docker_args, &mut saw_image) {
        match flag {
            PreImageFlag::Env(spec) => validate_env_spec(&spec)?,
            PreImageFlag::EnvFile => {
                return Err(ContainerError::ForbiddenArg("--env-file".to_owned()));
            }
            PreImageFlag::Network => {
                return Err(ContainerError::ForbiddenArg("--network/--net".to_owned()));
            }
            PreImageFlag::Privileged => {
                return Err(ContainerError::ForbiddenArg("--privileged".to_owned()));
            }
            PreImageFlag::CapAdd(cap) => {
                let normalized = cap.trim().to_ascii_uppercase();
                let bare = normalized.strip_prefix("CAP_").unwrap_or(&normalized);
                if bare == "NET_ADMIN" || bare == "ALL" {
                    return Err(ContainerError::ForbiddenArg(format!("--cap-add={cap}")));
                }
            }
            PreImageFlag::Volume(spec) => {
                if let Some(source) = parse_volume_source(&spec) {
                    validate_mount_source(source, home_dir)?;
                }
            }
            PreImageFlag::Mount(spec) => {
                for pair in spec.split(',') {
                    if let Some((key, value)) = pair.split_once('=') {
                        let k = key.trim();
                        if k == "source" || k == "src" {
                            validate_mount_source(value.trim(), home_dir)?;
                        }
                    }
                }
            }
            PreImageFlag::Name | PreImageFlag::Other => {}
        }
    }

    if !saw_image {
        return Err(ContainerError::MissingImage);
    }
    Ok(())
}

/// Returns `true` when user `docker run` arguments supply `--name` before the positional image.
pub fn has_docker_name_flag(docker_args: &[String]) -> bool {
    let mut saw_image = false;
    scan_pre_image_flags(docker_args, &mut saw_image)
        .into_iter()
        .any(|f| matches!(f, PreImageFlag::Name))
}

/// Builds `docker run` arguments for the unprivileged target container sharing the sidecar netns.
///
/// Only public CA certificates (mode `0o644` inside a mode `0o755` directory) are mounted read-only,
/// only dummy API keys are injected, and neither `--cap-add` nor `--privileged` is ever added.
pub fn build_target_docker_args(
    sidecar_name: &str,
    target_name: &str,
    bundle: &CaBundlePaths,
    mitm_port: u16,
    user_docker_args: &[String],
) -> Vec<String> {
    let ca_pem = bundle.ca_pem_path.to_string_lossy();
    let merged = bundle.merged_bundle_path.to_string_lossy();
    let proxy_url = format!("http://host.docker.internal:{mitm_port}");

    let mut args = vec![
        "run".to_owned(),
        format!("--network=container:{sidecar_name}"),
    ];

    if !has_docker_name_flag(user_docker_args) {
        args.push("--name".to_owned());
        args.push(target_name.to_owned());
    }

    args.extend([
        "-v".to_owned(),
        format!("{ca_pem}:/etc/subrun-ca.pem:ro"),
        "-v".to_owned(),
        format!("{merged}:/etc/subrun-ca-bundle.pem:ro"),
        "-v".to_owned(),
        format!("{merged}:/etc/ssl/certs/ca-certificates.crt:ro"),
        "-e".to_owned(),
        format!("OPENAI_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("ANTHROPIC_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("GEMINI_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("GOOGLE_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        "SSL_CERT_FILE=/etc/subrun-ca-bundle.pem".to_owned(),
        "-e".to_owned(),
        "REQUESTS_CA_BUNDLE=/etc/subrun-ca-bundle.pem".to_owned(),
        "-e".to_owned(),
        "CURL_CA_BUNDLE=/etc/subrun-ca-bundle.pem".to_owned(),
        "-e".to_owned(),
        "NODE_EXTRA_CA_CERTS=/etc/subrun-ca.pem".to_owned(),
        "-e".to_owned(),
        "NODE_USE_ENV_PROXY=1".to_owned(),
        "-e".to_owned(),
        format!("HTTPS_PROXY={proxy_url}"),
        "-e".to_owned(),
        format!("HTTP_PROXY={proxy_url}"),
        "-e".to_owned(),
        "NO_PROXY=127.0.0.1,localhost".to_owned(),
        "-e".to_owned(),
        "no_proxy=127.0.0.1,localhost".to_owned(),
    ]);

    args.extend(user_docker_args.iter().cloned());
    args
}

/// Runs an unmodified target container behind ephemeral host listeners and a netns sidecar.
pub async fn run_container(opts: ContainerOptions) -> Result<i32, ContainerError> {
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    validate_target_docker_args(&opts.docker_args, home_dir.as_deref())?;

    let temp_dir = TempDir::new()?;
    let ca_dir = temp_dir.path().join("ca");
    let ca = Arc::new(CertificateAuthority::generate()?);
    let bundle = ca.write_bundle(&ca_dir)?;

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
    let router =
        build_router_with_diagnostics(backend, primary_backend, Some(Arc::clone(&diagnostics)));

    let bind_host = opts.bind_host.as_str();
    let http_listener = TcpListener::bind((bind_host, 0)).await?;
    let mitm_listener = TcpListener::bind((bind_host, 0)).await?;
    let transparent_listener = TcpListener::bind((bind_host, 0)).await?;
    let http_port = http_listener.local_addr()?.port();
    let mitm_port = mitm_listener.local_addr()?.port();
    let transparent_port = transparent_listener.local_addr()?.port();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let http_router = router.clone();
    let mut http_shutdown = shutdown_rx.clone();
    let http_task = tokio::spawn(async move {
        let server = axum::serve(http_listener, http_router).with_graceful_shutdown(async move {
            while !*http_shutdown.borrow() {
                if http_shutdown.changed().await.is_err() {
                    break;
                }
            }
        });
        if let Err(err) = server.await {
            warn!(error = %err, "container HTTP facade exited with error");
        }
    });
    let transparent_task = tokio::spawn(serve_transparent_with_diagnostics(
        transparent_listener,
        Arc::clone(&ca),
        router.clone(),
        shutdown_rx.clone(),
        Arc::clone(&diagnostics),
    ));
    let mitm_task = tokio::spawn(serve_mitm_with_diagnostics(
        mitm_listener,
        ca,
        router,
        shutdown_rx,
        diagnostics,
    ));

    let generated_target_name = generate_target_name();
    let guard_target_name = if has_docker_name_flag(&opts.docker_args) {
        None
    } else {
        Some(generated_target_name.clone())
    };

    let (target_args, mut sidecar_opt) = if opts.rootless {
        let args = crate::rootless::build_rootless_container_docker_args(
            &generated_target_name,
            &bundle,
            http_port,
            mitm_port,
            &opts.docker_args,
            home_dir.as_deref(),
        )
        .map_err(|err| ContainerError::SidecarStart(err.to_string()))?;
        info!(
            backend = %primary_backend,
            tool_bridge = %opts.tool_bridge,
            http_port,
            mitm_port,
            rootless = true,
            "subrun container rootless mode ready (zero CAP_NET_ADMIN sidecar)"
        );
        (args, None)
    } else {
        let sidecar_name = generate_sidecar_name();
        let sidecar_args =
            build_sidecar_docker_args(&sidecar_name, &opts.sidecar_image, transparent_port);
        let sidecar_out = Command::new("docker").args(&sidecar_args).output().await?;
        if !sidecar_out.status.success() {
            let stderr = String::from_utf8_lossy(&sidecar_out.stderr);
            let _ = shutdown_tx.send(true);
            return Err(ContainerError::SidecarStart(stderr.trim().to_owned()));
        }

        let mut sidecar = SidecarGuard::new(sidecar_name.clone(), guard_target_name.clone());
        if let Err(err) = wait_for_sidecar_ready(&sidecar_name).await {
            sidecar.cleanup().await;
            let _ = shutdown_tx.send(true);
            return Err(err);
        }

        info!(
            backend = %primary_backend,
            tool_bridge = %opts.tool_bridge,
            sidecar = %sidecar_name,
            http_port,
            mitm_port,
            transparent_port,
            "subrun container proxy and netns sidecar ready"
        );

        let args = build_target_docker_args(
            &sidecar_name,
            &generated_target_name,
            &bundle,
            mitm_port,
            &opts.docker_args,
        );
        (args, Some(sidecar))
    };

    let mut child = Command::new("docker")
        .args(&target_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;

    let exit_code = wait_for_target_or_signal(&mut child).await?;
    if let Some(sidecar) = sidecar_opt.as_mut() {
        sidecar.cleanup().await;
    } else if let Some(target_name) = guard_target_name {
        let _ = Command::new("docker")
            .args(["rm", "-f", &target_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        let _ = http_task.await;
        let _ = mitm_task.await;
        let _ = transparent_task.await;
    })
    .await;

    Ok(exit_code)
}

async fn wait_for_sidecar_ready(sidecar_name: &str) -> Result<(), ContainerError> {
    let deadline = Instant::now() + SIDECAR_READY_TIMEOUT;
    loop {
        let logs = Command::new("docker")
            .args(["logs", sidecar_name])
            .output()
            .await?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&logs.stdout),
            String::from_utf8_lossy(&logs.stderr)
        );
        if combined.contains(SIDECAR_READY_MARKER) {
            return Ok(());
        }

        let inspect = Command::new("docker")
            .args(["inspect", "-f", "{{.State.Running}}", sidecar_name])
            .output()
            .await?;
        let running = String::from_utf8_lossy(&inspect.stdout).trim().to_owned();
        if !inspect.status.success() || running == "false" {
            return Err(ContainerError::SidecarStart(combined.trim().to_owned()));
        }

        if Instant::now() >= deadline {
            return Err(ContainerError::SidecarTimeout);
        }
        tokio::time::sleep(SIDECAR_POLL_INTERVAL).await;
    }
}

async fn wait_for_target_or_signal(
    child: &mut tokio::process::Child,
) -> Result<i32, std::io::Error> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            status = child.wait() => Ok(exit_code_from_status(status?)),
            _ = tokio::signal::ctrl_c() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                Ok(130)
            }
            _ = sigterm.recv() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                Ok(143)
            }
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            status = child.wait() => Ok(exit_code_from_status(status?)),
            _ = tokio::signal::ctrl_c() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                Ok(130)
            }
        }
    }
}

enum PreImageFlag {
    Env(String),
    EnvFile,
    Network,
    Privileged,
    CapAdd(String),
    Volume(String),
    Mount(String),
    Name,
    Other,
}

fn scan_pre_image_flags(docker_args: &[String], saw_image: &mut bool) -> Vec<PreImageFlag> {
    let mut flags = Vec::new();
    let mut i = 0;

    while i < docker_args.len() {
        let arg = &docker_args[i];
        if arg == "--" {
            if i + 1 < docker_args.len() {
                *saw_image = true;
            }
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            *saw_image = true;
            break;
        }

        if arg.starts_with("--") {
            let (name, inline_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (arg.as_str(), None),
            };
            let take_value = |inline: Option<&str>, idx: &mut usize| -> String {
                if let Some(v) = inline {
                    v.to_owned()
                } else if *idx + 1 < docker_args.len() {
                    *idx += 1;
                    docker_args[*idx].clone()
                } else {
                    String::new()
                }
            };

            match name {
                "--env" => flags.push(PreImageFlag::Env(take_value(inline_val, &mut i))),
                "--env-file" => {
                    let _ = take_value(inline_val, &mut i);
                    flags.push(PreImageFlag::EnvFile);
                }
                "--network" | "--net" => {
                    let _ = take_value(inline_val, &mut i);
                    flags.push(PreImageFlag::Network);
                }
                "--privileged" => flags.push(PreImageFlag::Privileged),
                "--cap-add" => flags.push(PreImageFlag::CapAdd(take_value(inline_val, &mut i))),
                "--volume" => flags.push(PreImageFlag::Volume(take_value(inline_val, &mut i))),
                "--mount" => flags.push(PreImageFlag::Mount(take_value(inline_val, &mut i))),
                "--name" => {
                    let _ = take_value(inline_val, &mut i);
                    flags.push(PreImageFlag::Name);
                }
                _ => {
                    if inline_val.is_none() && VALUE_TAKING_LONG_FLAGS.contains(&name) {
                        i += 1;
                    }
                    flags.push(PreImageFlag::Other);
                }
            }
            i += 1;
            continue;
        }

        // Short flag or bundled short flags (e.g. `-it`, `-eFOO=bar`, `-v/a:/b`).
        let chars: Vec<(usize, char)> = arg[1..].char_indices().collect();
        for (pos, ch) in chars {
            if VALUE_TAKING_SHORT_FLAGS.contains(&ch) {
                let rest = &arg[1 + pos + ch.len_utf8()..];
                let val = if let Some(after_eq) = rest.strip_prefix('=') {
                    after_eq.to_owned()
                } else if !rest.is_empty() {
                    rest.to_owned()
                } else if i + 1 < docker_args.len() {
                    i += 1;
                    docker_args[i].clone()
                } else {
                    String::new()
                };
                match ch {
                    'e' => flags.push(PreImageFlag::Env(val)),
                    'v' => flags.push(PreImageFlag::Volume(val)),
                    _ => flags.push(PreImageFlag::Other),
                }
                break;
            }
            flags.push(PreImageFlag::Other);
        }
        i += 1;
    }

    flags
}

fn validate_env_spec(spec: &str) -> Result<(), ContainerError> {
    if let Some((key, val)) = spec.split_once('=') {
        if PROTECTED_API_KEYS.contains(&key) && val != DUMMY_API_KEY {
            return Err(ContainerError::ForbiddenArg(format!(
                "-e {key}=<non-dummy>"
            )));
        }
    } else if PROTECTED_API_KEYS.contains(&spec) {
        return Err(ContainerError::ForbiddenArg(format!("-e {spec}")));
    }
    Ok(())
}

fn parse_volume_source(spec: &str) -> Option<&str> {
    spec.split_once(':').map(|(src, _)| src)
}

fn validate_mount_source(raw_source: &str, home_dir: Option<&Path>) -> Result<(), ContainerError> {
    let trimmed = raw_source.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    // Handle unexpanded `~` / `$HOME` / `${HOME}` forms explicitly even when `home_dir` is `None`.
    if matches!(trimmed, "~" | "$HOME" | "${HOME}") {
        return Err(ContainerError::ForbiddenMount(trimmed.to_owned()));
    }
    for prefix in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Some(home) = home_dir {
                let expanded = format!("{}/{rest}", home.to_string_lossy());
                return validate_abs_mount_path(
                    &normalize_lexical_abs(&expanded),
                    raw_source,
                    home_dir,
                );
            }
            let first = rest.split('/').next().unwrap_or("");
            if SENSITIVE_HOME_SUBDIRS.contains(&first) {
                return Err(ContainerError::ForbiddenMount(trimmed.to_owned()));
            }
            return Ok(());
        }
    }

    if trimmed.starts_with('/') {
        let normalized = normalize_lexical_abs(trimmed);
        return validate_abs_mount_path(&normalized, raw_source, home_dir);
    }

    Ok(())
}

fn validate_abs_mount_path(
    normalized: &str,
    raw_source: &str,
    home_dir: Option<&Path>,
) -> Result<(), ContainerError> {
    if normalized == "/" {
        return Err(ContainerError::ForbiddenMount(raw_source.to_owned()));
    }

    if let Some(home) = home_dir {
        let home_norm = normalize_lexical_abs(&home.to_string_lossy());
        if normalized == home_norm || is_strict_ancestor(normalized, &home_norm) {
            return Err(ContainerError::ForbiddenMount(raw_source.to_owned()));
        }
        for sub in SENSITIVE_HOME_SUBDIRS {
            let cred = join_normalized(&home_norm, sub);
            if normalized == cred
                || is_strict_ancestor(normalized, &cred)
                || is_descendant(normalized, &cred)
            {
                return Err(ContainerError::ForbiddenMount(raw_source.to_owned()));
            }
        }
    }

    // Literal macOS `/Users` and `/Users/<user>` checks apply even without matching `HOME`.
    let segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    if segs.first() == Some(&"Users") {
        if segs.len() <= 2 {
            return Err(ContainerError::ForbiddenMount(raw_source.to_owned()));
        }
        if SENSITIVE_HOME_SUBDIRS.contains(&segs[2]) {
            return Err(ContainerError::ForbiddenMount(raw_source.to_owned()));
        }
    }

    Ok(())
}

fn normalize_lexical_abs(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn join_normalized(base: &str, child: &str) -> String {
    if base == "/" {
        format!("/{child}")
    } else {
        format!("{base}/{child}")
    }
}

fn is_strict_ancestor(candidate: &str, target: &str) -> bool {
    if candidate == "/" {
        return target != "/";
    }
    target
        .strip_prefix(candidate)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn is_descendant(candidate: &str, dir: &str) -> bool {
    candidate
        .strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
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
