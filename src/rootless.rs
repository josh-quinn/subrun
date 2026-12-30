use std::path::Path;

use clap::ValueEnum;
use thiserror::Error;

use crate::container::{has_docker_name_flag, validate_target_docker_args};
use crate::launcher::DUMMY_API_KEY;
use crate::proxy::ca::CaBundlePaths;

/// Default unprivileged slirp4netns host gateway IP inside a rootless user+net namespace.
pub const SLIRP_HOST_GATEWAY: &str = "10.0.2.2";

/// Supported rootless Linux interception engines requiring zero host root or `CAP_NET_ADMIN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RootlessEngine {
    /// Detect available tooling in order: `slirp4netns`, `gvisor-tap-vsock`, `graftcp`.
    Auto,
    /// `unshare -Urn` + `slirp4netns` userspace TAP with namespace-local TCP/443 DNAT.
    #[value(name = "slirp4netns")]
    Slirp4netns,
    /// `unshare -Urn` + `gvproxy` (`gvisor-tap-vsock`) userspace netstack.
    #[value(name = "gvisor-tap-vsock")]
    GvisorTapVsock,
    /// `graftcp` ptrace-based connect() redirector (no namespaces required).
    #[value(name = "graftcp")]
    Graftcp,
}

impl RootlessEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Slirp4netns => "slirp4netns",
            Self::GvisorTapVsock => "gvisor-tap-vsock",
            Self::Graftcp => "graftcp",
        }
    }
}

#[derive(Debug, Error)]
pub enum RootlessError {
    #[error("no command provided for rootless interception")]
    EmptyCommand,
    #[error("invalid proxy port {0}: expected 1..=65535")]
    InvalidPort(u16),
    #[error("rootless engine '{0}' is not available on this host")]
    EngineUnavailable(String),
    #[error("container validation failed: {0}")]
    Container(#[from] crate::container::ContainerError),
}

/// Deterministic command plan for running a Linux target without host root or `CAP_NET_ADMIN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootlessPlan {
    pub engine: RootlessEngine,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Builds a deterministic rootless Linux launch plan targeting `subrun` host listeners.
///
/// The generated command runs strictly without host root or container `CAP_NET_ADMIN`:
/// - `slirp4netns` / `gvisor-tap-vsock`: invokes `deploy/linux/rootless-netns.sh` (or `unshare -Urn`)
///   so any `iptables` rule lives solely inside an unprivileged user namespace.
/// - `graftcp`: wraps the target binary under `graftcp` with ptrace syscall redirection.
pub fn build_rootless_exec_plan(
    engine: RootlessEngine,
    mitm_port: u16,
    transparent_port: u16,
    bundle: &CaBundlePaths,
    command: &[String],
) -> Result<RootlessPlan, RootlessError> {
    if command.is_empty() {
        return Err(RootlessError::EmptyCommand);
    }
    if mitm_port == 0 {
        return Err(RootlessError::InvalidPort(mitm_port));
    }
    if transparent_port == 0 {
        return Err(RootlessError::InvalidPort(transparent_port));
    }

    let ca_pem = bundle.ca_pem_path.to_string_lossy().into_owned();
    let merged = bundle.merged_bundle_path.to_string_lossy().into_owned();
    let proxy_host = match engine {
        RootlessEngine::Graftcp => "127.0.0.1",
        RootlessEngine::Auto | RootlessEngine::Slirp4netns | RootlessEngine::GvisorTapVsock => {
            SLIRP_HOST_GATEWAY
        }
    };
    let proxy_url = format!("http://{proxy_host}:{mitm_port}");

    let env = vec![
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
        ("CURL_CA_BUNDLE".to_owned(), merged.clone()),
        ("NODE_EXTRA_CA_CERTS".to_owned(), ca_pem),
        ("NODE_USE_ENV_PROXY".to_owned(), "1".to_owned()),
    ];

    match engine {
        RootlessEngine::Graftcp => {
            let mut args = vec![
                "-s".to_owned(),
                "127.0.0.1".to_owned(),
                "-p".to_owned(),
                mitm_port.to_string(),
                "--".to_owned(),
            ];
            args.extend(command.iter().cloned());
            Ok(RootlessPlan {
                engine,
                program: "graftcp".to_owned(),
                args,
                env,
            })
        }
        RootlessEngine::Auto | RootlessEngine::Slirp4netns | RootlessEngine::GvisorTapVsock => {
            let mut args = vec![
                "--engine".to_owned(),
                engine.as_str().to_owned(),
                "--mitm-port".to_owned(),
                mitm_port.to_string(),
                "--transparent-port".to_owned(),
                transparent_port.to_string(),
                "--ca-bundle".to_owned(),
                merged,
                "--".to_owned(),
            ];
            args.extend(command.iter().cloned());
            Ok(RootlessPlan {
                engine,
                program: "deploy/linux/rootless-netns.sh".to_owned(),
                args,
                env,
            })
        }
    }
}

/// Builds `docker run` arguments for rootless container mode (`subrun container --rootless`).
///
/// Unlike the default netns-sidecar mode, `--rootless` spawns **zero** `CAP_NET_ADMIN` sidecars,
/// explicitly applies `--cap-drop=ALL` and `--security-opt=no-new-privileges:true`, enforces all
/// container flag/mount/API-key validations fail-closed, mounts only public ephemeral CA certs,
/// and injects Tier 1 + Tier 2 proxy environment variables pointing at `host.docker.internal`.
pub fn build_rootless_container_docker_args(
    target_name: &str,
    bundle: &CaBundlePaths,
    http_port: u16,
    mitm_port: u16,
    user_docker_args: &[String],
    home_dir: Option<&Path>,
) -> Result<Vec<String>, RootlessError> {
    if http_port == 0 {
        return Err(RootlessError::InvalidPort(http_port));
    }
    if mitm_port == 0 {
        return Err(RootlessError::InvalidPort(mitm_port));
    }
    validate_target_docker_args(user_docker_args, home_dir)?;

    let ca_pem = bundle.ca_pem_path.to_string_lossy();
    let merged = bundle.merged_bundle_path.to_string_lossy();
    let proxy_url = format!("http://host.docker.internal:{mitm_port}");

    let mut args = vec![
        "run".to_owned(),
        "--cap-drop=ALL".to_owned(),
        "--security-opt=no-new-privileges:true".to_owned(),
        "--add-host=host.docker.internal:host-gateway".to_owned(),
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
        format!("CODEX_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("ANTHROPIC_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("GEMINI_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("GOOGLE_API_KEY={DUMMY_API_KEY}"),
        "-e".to_owned(),
        format!("OPENAI_BASE_URL=http://host.docker.internal:{http_port}/v1"),
        "-e".to_owned(),
        format!("ANTHROPIC_BASE_URL=http://host.docker.internal:{http_port}"),
        "-e".to_owned(),
        format!("GOOGLE_GEMINI_BASE_URL=http://host.docker.internal:{http_port}"),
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
    Ok(args)
}
