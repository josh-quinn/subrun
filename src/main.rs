use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use subrun::bridge_transport::{
    BridgeListenOptions, BridgeTarget, BridgeTransportError, DEFAULT_MAX_CONNECTIONS, UnixTarget,
    parse_exec_command, parse_unix_mode, run_bridge_listen, run_bridge_stdio,
};
use subrun::config::parse_pool_arg;
use subrun::container::{ContainerOptions, DEFAULT_SIDECAR_IMAGE, run_container};
use subrun::domain::{BackendId, ToolBridgeMode};
use subrun::launcher::{ExecOptions, ServeOptions, run_exec, run_serve};
use subrun::macos_tier5::{
    DEFAULT_PF_ANCHOR, DEFAULT_TRANSPARENT_PORT, PfAnchorConfig, PfIpv6Mode,
    render_pf_anchor_rules, render_pf_flush_command, resolve_allowlisted_ai_ips,
};

#[derive(Debug, Parser)]
#[command(
    name = "subrun",
    version,
    about = "Zero-fork AI subscription proxy runner"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run a target command behind the ephemeral Tier 1-3 proxy (base URLs, TLS MITM, hooks).
    Exec {
        #[arg(long, value_enum, conflicts_with = "pool")]
        backend: Option<BackendId>,
        /// Comma-separated pool order (e.g. claude,copilot,agy,codex-acp,gemini,vscode-lm).
        #[arg(long, value_name = "BACKENDS", conflicts_with = "backend")]
        pool: Option<String>,
        /// Optional JSON config path (defaults to ~/.config/subrun/config.json when present).
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = ToolBridgeMode::Auto)]
        tool_bridge: ToolBridgeMode,
        #[arg(long)]
        vscode_lm_url: Option<String>,
        /// Bearer token for the VS Code LM bridge (falls back to SUBRUN_VSCODE_LM_TOKEN env var).
        #[arg(long)]
        vscode_lm_token: Option<String>,
        /// Omit OPENAI_BASE_URL and ANTHROPIC_BASE_URL to force selective TLS MITM interception.
        #[arg(long)]
        mitm_only: bool,
        /// Inject Chromium proxy and ephemeral CA SPKI pin flags for Electron apps.
        #[arg(long)]
        electron: bool,
        /// Disable ephemeral Node.js preload and Python sitecustomize.py Tier 3 hooks.
        #[arg(long)]
        no_tier3_hooks: bool,
        #[arg(long)]
        verbose: bool,
        #[arg(required = true, last = true)]
        command: Vec<String>,
    },
    /// Run an unmodified container behind ephemeral host listeners and a netns sidecar.
    Container {
        #[arg(long, value_enum, conflicts_with = "pool")]
        backend: Option<BackendId>,
        /// Comma-separated pool order (e.g. claude,copilot,agy,codex-acp,gemini,vscode-lm).
        #[arg(long, value_name = "BACKENDS", conflicts_with = "backend")]
        pool: Option<String>,
        /// Optional JSON config path (defaults to ~/.config/subrun/config.json when present).
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = ToolBridgeMode::Auto)]
        tool_bridge: ToolBridgeMode,
        #[arg(long)]
        vscode_lm_url: Option<String>,
        /// Bearer token for the VS Code LM bridge (falls back to SUBRUN_VSCODE_LM_TOKEN env var).
        #[arg(long)]
        vscode_lm_token: Option<String>,
        #[arg(long, default_value = DEFAULT_SIDECAR_IMAGE)]
        sidecar_image: String,
        #[arg(long, default_value = "0.0.0.0")]
        bind_host: String,
        /// Run target directly with --cap-drop=ALL and zero CAP_NET_ADMIN sidecar (Tier 1+2).
        #[arg(long)]
        rootless: bool,
        #[arg(long)]
        verbose: bool,
        #[arg(required = true, last = true)]
        docker_args: Vec<String>,
    },
    /// Run the HTTP facade and selective MITM proxy until Ctrl-C.
    Serve {
        #[arg(long, value_enum, conflicts_with = "pool")]
        backend: Option<BackendId>,
        /// Comma-separated pool order (e.g. claude,copilot,agy,codex-acp,gemini,vscode-lm).
        #[arg(long, value_name = "BACKENDS", conflicts_with = "backend")]
        pool: Option<String>,
        /// Optional JSON config path (defaults to ~/.config/subrun/config.json when present).
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = ToolBridgeMode::Auto)]
        tool_bridge: ToolBridgeMode,
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        #[arg(long, default_value = "127.0.0.1:8788")]
        mitm_bind: String,
        /// Optional bind address for direct transparent TLS SNI interception (e.g. 0.0.0.0:8443).
        #[arg(long)]
        transparent_bind: Option<String>,
        /// Optional Unix domain socket path for host-to-VM boundary transport.
        #[arg(long, value_name = "PATH")]
        unix_bind: Option<PathBuf>,
        /// Octal permissions for --unix-bind (default 0600; rejects 0000 and world-writable modes).
        #[arg(long, default_value = "0600", value_name = "OCTAL", value_parser = parse_unix_mode)]
        unix_mode: u32,
        /// Handler exposed on --unix-bind.
        #[arg(long, value_enum, default_value_t = UnixTarget::Mitm)]
        unix_target: UnixTarget,
        #[arg(long)]
        ca_dir: Option<PathBuf>,
        #[arg(long)]
        vscode_lm_url: Option<String>,
        /// Bearer token for the VS Code LM bridge (falls back to SUBRUN_VSCODE_LM_TOKEN env var).
        #[arg(long)]
        vscode_lm_token: Option<String>,
        /// Optional loopback-only bind address for the embedded web control-plane dashboard (e.g. 127.0.0.1:8789).
        #[arg(long, value_name = "LOOPBACK_ADDR")]
        ui: Option<String>,
        #[arg(long)]
        verbose: bool,
    },
    /// Bridge stdin/stdout to a local TCP or Unix-socket subrun endpoint.
    BridgeStdio {
        /// Target TCP host:port or Unix domain socket path (e.g. 127.0.0.1:8788 or /path/subrun.sock).
        #[arg(long, value_name = "ENDPOINT")]
        connect: String,
        #[arg(long)]
        verbose: bool,
    },
    /// Listen locally on TCP and forward connections to a Unix socket or stdio command.
    BridgeListen {
        /// Local TCP bind address (e.g. 127.0.0.1:8788).
        #[arg(long, value_name = "ADDR")]
        bind: String,
        /// Unix domain socket path to forward each accepted TCP connection to.
        #[arg(long, value_name = "PATH", conflicts_with = "exec")]
        unix_connect: Option<PathBuf>,
        /// Single quoted stdio command string to spawn per connection (no shell expansion).
        #[arg(long, value_name = "CMD", conflicts_with = "unix_connect")]
        exec: Option<String>,
        /// Maximum concurrent forwarded connections or spawned child processes.
        #[arg(long, default_value_t = DEFAULT_MAX_CONNECTIONS)]
        max_connections: usize,
        #[arg(long)]
        verbose: bool,
    },
    /// Generate or preview scoped macOS Tier 5 pf anchor rules for allowlisted AI hosts.
    MacosPf {
        /// macOS pf anchor name.
        #[arg(long, default_value = DEFAULT_PF_ANCHOR)]
        anchor: String,
        /// Localhost port where `subrun serve --transparent-bind` listens.
        #[arg(long, default_value_t = DEFAULT_TRANSPARENT_PORT)]
        port: u16,
        /// UID running `subrun serve` (excluded from pf redirection to prevent self-loops).
        #[arg(long)]
        exclude_uid: u32,
        /// IPv6 handling for allowlisted AI host IPs.
        #[arg(long, value_enum, default_value_t = PfIpv6Mode::Drop)]
        ipv6_mode: PfIpv6Mode,
        /// Explicit public IPv4 targets (overrides live DNS lookup for deterministic dry-runs).
        #[arg(long = "ipv4")]
        ipv4_targets: Vec<Ipv4Addr>,
        /// Explicit public IPv6 targets (overrides live DNS lookup when --ipv4 is supplied).
        #[arg(long = "ipv6")]
        ipv6_targets: Vec<Ipv6Addr>,
        /// Print the generated pf ruleset or flush command without mutating pf state.
        #[arg(long)]
        dry_run: bool,
        /// Print the idempotent pfctl anchor flush command instead of redirect rules.
        #[arg(long)]
        flush: bool,
        #[arg(long)]
        verbose: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cli = Cli::parse();
    let verbose = match &cli.command {
        Commands::Exec { verbose, .. }
        | Commands::Container { verbose, .. }
        | Commands::Serve { verbose, .. }
        | Commands::BridgeStdio { verbose, .. }
        | Commands::BridgeListen { verbose, .. }
        | Commands::MacosPf { verbose, .. } => *verbose,
    };
    init_tracing(verbose);

    let result: Result<i32, String> = match cli.command {
        Commands::Exec {
            backend,
            pool,
            config,
            tool_bridge,
            vscode_lm_url,
            vscode_lm_token,
            mitm_only,
            electron,
            no_tier3_hooks,
            command,
            ..
        } => match pool.as_deref().map(parse_pool_arg).transpose() {
            Ok(parsed_pool) => run_exec(ExecOptions {
                backend,
                pool: parsed_pool,
                config_path: config,
                tool_bridge,
                vscode_lm_url,
                vscode_lm_token,
                mitm_only,
                tier3_hooks: !no_tier3_hooks,
                electron,
                command,
            })
            .await
            .map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        },
        Commands::Container {
            backend,
            pool,
            config,
            tool_bridge,
            vscode_lm_url,
            vscode_lm_token,
            sidecar_image,
            bind_host,
            rootless,
            docker_args,
            ..
        } => match pool.as_deref().map(parse_pool_arg).transpose() {
            Ok(parsed_pool) => run_container(ContainerOptions {
                backend,
                pool: parsed_pool,
                config_path: config,
                tool_bridge,
                vscode_lm_url,
                vscode_lm_token,
                sidecar_image,
                bind_host,
                rootless,
                docker_args,
            })
            .await
            .map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        },
        Commands::Serve {
            backend,
            pool,
            config,
            tool_bridge,
            bind,
            mitm_bind,
            transparent_bind,
            unix_bind,
            unix_mode,
            unix_target,
            ca_dir,
            vscode_lm_url,
            vscode_lm_token,
            ui,
            ..
        } => match pool.as_deref().map(parse_pool_arg).transpose() {
            Ok(parsed_pool) => run_serve(ServeOptions {
                backend,
                pool: parsed_pool,
                config_path: config,
                tool_bridge,
                bind,
                mitm_bind,
                transparent_bind,
                unix_bind,
                unix_mode,
                unix_target,
                ca_dir,
                vscode_lm_url,
                vscode_lm_token,
                ui_bind: ui,
            })
            .await
            .map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        },
        Commands::BridgeStdio { connect, .. } => {
            let outcome = run_bridge_stdio(&connect).await;
            let exit_code = match outcome {
                Ok(code) => code,
                Err(err) => {
                    eprintln!("subrun: {err}");
                    1
                }
            };
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            // Exit immediately so Tokio teardown cannot hang on a blocked spawn_blocking stdin read.
            std::process::exit(exit_code);
        }
        Commands::BridgeListen {
            bind,
            unix_connect,
            exec,
            max_connections,
            ..
        } => {
            let target = match (unix_connect, exec) {
                (Some(path), None) => Ok(BridgeTarget::Unix(path)),
                (None, Some(cmd)) => parse_exec_command(&cmd)
                    .map(BridgeTarget::Exec)
                    .map_err(|err| err.to_string()),
                (None, None) => Err(BridgeTransportError::MissingBridgeTarget.to_string()),
                (Some(_), Some(_)) => {
                    Err("specify either --unix-connect or --exec, not both".to_owned())
                }
            };
            match target {
                Ok(target) => run_bridge_listen(BridgeListenOptions {
                    bind,
                    target,
                    max_connections,
                })
                .await
                .map_err(|err| err.to_string()),
                Err(err) => Err(err),
            }
        }
        Commands::MacosPf {
            anchor,
            port,
            exclude_uid,
            ipv6_mode,
            ipv4_targets,
            ipv6_targets,
            dry_run,
            flush,
            ..
        } => {
            if flush {
                render_pf_flush_command(&anchor)
                    .map(|cmd| {
                        println!("{}", cmd.join(" "));
                        0
                    })
                    .map_err(|err| err.to_string())
            } else {
                let (v4, v6) = if ipv4_targets.is_empty() {
                    resolve_allowlisted_ai_ips().await
                } else {
                    (ipv4_targets, ipv6_targets)
                };
                let cfg = PfAnchorConfig {
                    anchor_name: anchor.clone(),
                    transparent_port: port,
                    exclude_uid,
                    ipv4_targets: v4,
                    ipv6_targets: v6,
                    ipv6_mode,
                };
                render_pf_anchor_rules(&cfg)
                    .map(|rules| {
                        print!("{rules}");
                        if !dry_run {
                            let mode_flag = match ipv6_mode {
                                PfIpv6Mode::Drop => "drop",
                                PfIpv6Mode::Ignore => "ignore",
                            };
                            eprintln!(
                                "# Review the rules above and apply with: sudo ./deploy/macos/subrun-pf-redirect.sh --anchor {anchor} --port {port} --exclude-uid {exclude_uid} --ipv6-mode {mode_flag}"
                            );
                        }
                        0
                    })
                    .map_err(|err| err.to_string())
            }
        }
    };

    match result {
        Ok(code) => ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(1)),
        Err(err) => {
            eprintln!("subrun: {err}");
            ExitCode::FAILURE
        }
    }
}

fn init_tracing(verbose: bool) {
    let default_level = if verbose { "debug" } else { "info" };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
