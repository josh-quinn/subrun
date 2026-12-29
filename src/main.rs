use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use subrun::config::parse_pool_arg;
use subrun::container::{ContainerOptions, DEFAULT_SIDECAR_IMAGE, run_container};
use subrun::domain::{BackendId, ToolBridgeMode};
use subrun::launcher::{ExecOptions, ServeOptions, run_exec, run_serve};

#[derive(Debug, Parser)]
#[command(name = "subrun", version, about = "Zero-fork AI subscription proxy runner")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run a target command behind the ephemeral Tier 1 + Tier 2 proxy.
    Exec {
        #[arg(long, value_enum, conflicts_with = "pool")]
        backend: Option<BackendId>,
        /// Comma-separated pool order (e.g. claude,copilot,agy,vscode-lm).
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
        /// Comma-separated pool order (e.g. claude,copilot,agy,vscode-lm).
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
        #[arg(long)]
        verbose: bool,
        #[arg(required = true, last = true)]
        docker_args: Vec<String>,
    },
    /// Run the HTTP facade and selective MITM proxy until Ctrl-C.
    Serve {
        #[arg(long, value_enum, conflicts_with = "pool")]
        backend: Option<BackendId>,
        /// Comma-separated pool order (e.g. claude,copilot,agy,vscode-lm).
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
        #[arg(long)]
        ca_dir: Option<PathBuf>,
        #[arg(long)]
        vscode_lm_url: Option<String>,
        /// Bearer token for the VS Code LM bridge (falls back to SUBRUN_VSCODE_LM_TOKEN env var).
        #[arg(long)]
        vscode_lm_token: Option<String>,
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
        | Commands::Serve { verbose, .. } => *verbose,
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
            ca_dir,
            vscode_lm_url,
            vscode_lm_token,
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
                ca_dir,
                vscode_lm_url,
                vscode_lm_token,
            })
            .await
            .map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        },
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
