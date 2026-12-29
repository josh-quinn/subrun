use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use subrun::domain::{BackendId, ToolBridgeMode};
use subrun::launcher::{DEFAULT_VSCODE_LM_URL, ExecOptions, ServeOptions, run_exec, run_serve};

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
        #[arg(long, value_enum)]
        backend: BackendId,
        #[arg(long, value_enum, default_value_t = ToolBridgeMode::Auto)]
        tool_bridge: ToolBridgeMode,
        #[arg(long, default_value = DEFAULT_VSCODE_LM_URL)]
        vscode_lm_url: String,
        /// Omit OPENAI_BASE_URL and ANTHROPIC_BASE_URL to force selective TLS MITM interception.
        #[arg(long)]
        mitm_only: bool,
        #[arg(long)]
        verbose: bool,
        #[arg(required = true, last = true)]
        command: Vec<String>,
    },
    /// Run the HTTP facade and selective MITM proxy until Ctrl-C.
    Serve {
        #[arg(long, value_enum)]
        backend: BackendId,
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
        #[arg(long, default_value = DEFAULT_VSCODE_LM_URL)]
        vscode_lm_url: String,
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
        Commands::Exec { verbose, .. } | Commands::Serve { verbose, .. } => *verbose,
    };
    init_tracing(verbose);

    let result = match cli.command {
        Commands::Exec {
            backend,
            tool_bridge,
            vscode_lm_url,
            mitm_only,
            command,
            ..
        } => {
            run_exec(ExecOptions {
                backend,
                tool_bridge,
                vscode_lm_url,
                mitm_only,
                command,
            })
            .await
        }
        Commands::Serve {
            backend,
            tool_bridge,
            bind,
            mitm_bind,
            transparent_bind,
            ca_dir,
            vscode_lm_url,
            ..
        } => {
            run_serve(ServeOptions {
                backend,
                tool_bridge,
                bind,
                mitm_bind,
                transparent_bind,
                ca_dir,
                vscode_lm_url,
            })
            .await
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
