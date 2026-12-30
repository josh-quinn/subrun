use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use clap::ValueEnum;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

use crate::proxy::ca::CertificateAuthority;
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::proxy::mitm::{MitmConfig, handle_mitm_stream, serve_http_stream};
use crate::proxy::transparent::{TransparentConfig, handle_transparent_stream};

/// Default permissions applied to `--unix-bind` sockets (owner read/write only).
pub const DEFAULT_UNIX_MODE: u32 = 0o600;

/// Default maximum concurrent connections/children allowed by `subrun bridge-listen`.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

/// Maximum concurrent connections accepted on a `--unix-bind` proxy listener.
pub const MAX_UNIX_CONNECTIONS: usize = 256;

/// Proxy handler exposed on a `--unix-bind` Unix domain socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum UnixTarget {
    #[default]
    Mitm,
    Http,
    Transparent,
}

/// Parsed target for `subrun bridge-stdio --connect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectEndpoint {
    Tcp(String),
    Unix(PathBuf),
}

#[derive(Debug, Error)]
pub enum BridgeTransportError {
    #[error("invalid unix socket mode `{raw}`: {reason}")]
    InvalidUnixMode { raw: String, reason: String },
    #[error("unix socket path must not be empty")]
    EmptyUnixPath,
    #[error("refusing to remove non-socket path `{}`", path.display())]
    RefusedNonSocket { path: PathBuf },
    #[error("refusing to bind unix socket inside symlinked parent directory `{}`", path.display())]
    RefusedSymlinkParent { path: PathBuf },
    #[error("connect endpoint must not be empty")]
    EmptyConnectEndpoint,
    #[error("max-connections must be >= 1, got {0}")]
    InvalidMaxConnections(usize),
    #[error("exec command must not be empty")]
    EmptyExecCommand,
    #[error("exec command contains an unclosed quote or trailing escape")]
    UnclosedQuote,
    #[error("bridge-listen requires either --unix-connect or --exec")]
    MissingBridgeTarget,
    #[error("{0} is only supported on Unix platforms")]
    UnsupportedPlatform(&'static str),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// Parses and validates an octal Unix socket mode (default `0600`), rejecting `0o000`,
/// modes above `0o777`, and world-writable modes (`mode & 0o002 != 0`).
pub fn parse_unix_mode(raw: &str) -> Result<u32, BridgeTransportError> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
        .unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(BridgeTransportError::InvalidUnixMode {
            raw: raw.to_owned(),
            reason: "expected octal digits (e.g. 0600 or 0660)".to_owned(),
        });
    }
    let mode =
        u32::from_str_radix(digits, 8).map_err(|_| BridgeTransportError::InvalidUnixMode {
            raw: raw.to_owned(),
            reason: "mode overflows u32".to_owned(),
        })?;
    validate_unix_mode(mode, raw)
}

fn validate_unix_mode(mode: u32, raw: &str) -> Result<u32, BridgeTransportError> {
    if mode == 0 {
        return Err(BridgeTransportError::InvalidUnixMode {
            raw: raw.to_owned(),
            reason: "0o000 is not permitted".to_owned(),
        });
    }
    if mode > 0o777 {
        return Err(BridgeTransportError::InvalidUnixMode {
            raw: raw.to_owned(),
            reason: "mode must be <= 0o777".to_owned(),
        });
    }
    if (mode & 0o002) != 0 {
        return Err(BridgeTransportError::InvalidUnixMode {
            raw: raw.to_owned(),
            reason: "world-writable modes (bit 0o002) are rejected".to_owned(),
        });
    }
    Ok(mode)
}

/// Parses a `bridge-stdio --connect` endpoint into Unix-socket or TCP form.
///
/// Treats `unix:` prefixes, paths starting with `/`, `./`, or `../`, paths ending in `.sock`,
/// and existing Unix domain socket paths as Unix endpoints.
pub fn parse_connect_endpoint(raw: &str) -> Result<ConnectEndpoint, BridgeTransportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeTransportError::EmptyConnectEndpoint);
    }
    if let Some(path) = trimmed.strip_prefix("unix:") {
        if path.is_empty() {
            return Err(BridgeTransportError::EmptyConnectEndpoint);
        }
        return Ok(ConnectEndpoint::Unix(PathBuf::from(path)));
    }
    let as_path = Path::new(trimmed);
    if trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.ends_with(".sock")
        || is_existing_unix_socket(as_path)
    {
        return Ok(ConnectEndpoint::Unix(as_path.to_path_buf()));
    }
    Ok(ConnectEndpoint::Tcp(trimmed.to_owned()))
}

#[cfg(unix)]
fn is_existing_unix_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_existing_unix_socket(_path: &Path) -> bool {
    false
}

/// Guard that removes a bound Unix domain socket file on `cleanup()` or `Drop`, only if the path
/// still exists and is a Unix socket.
#[cfg(unix)]
pub struct UnixSocketGuard {
    path: PathBuf,
    active: bool,
}

#[cfg(unix)]
impl UnixSocketGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn cleanup(mut self) {
        self.active = false;
        remove_socket_if_socket_async(&self.path).await;
    }
}

#[cfg(unix)]
impl Drop for UnixSocketGuard {
    fn drop(&mut self) {
        if self.active {
            remove_socket_if_socket_sync(&self.path);
        }
    }
}

#[cfg(unix)]
fn remove_socket_if_socket_sync(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_socket()
    {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
async fn remove_socket_if_socket_async(path: &Path) {
    if let Ok(meta) = tokio::fs::symlink_metadata(path).await
        && meta.file_type().is_socket()
    {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Binds a Unix domain socket at `path` with validated permissions `mode`.
///
/// Refuses to unlink any pre-existing non-socket file, symlink, or directory (only stale entries
/// where `FileType::is_socket()` is `true` are removed). Operators should place `path` inside a
/// `0o700` parent directory to avoid any brief umask window between `bind` and `set_permissions`.
#[cfg(unix)]
pub fn bind_unix_listener_checked(
    path: &Path,
    mode: u32,
) -> Result<(UnixListener, UnixSocketGuard), BridgeTransportError> {
    if path.as_os_str().is_empty() {
        return Err(BridgeTransportError::EmptyUnixPath);
    }
    let mode = validate_unix_mode(mode, &format!("0o{mode:o}"))?;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Ok(parent_meta) = std::fs::symlink_metadata(parent)
        && parent_meta.file_type().is_symlink()
    {
        return Err(BridgeTransportError::RefusedSymlinkParent {
            path: parent.to_path_buf(),
        });
    }

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_socket() {
                std::fs::remove_file(path)?;
            } else {
                return Err(BridgeTransportError::RefusedNonSocket {
                    path: path.to_path_buf(),
                });
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }

    let listener = UnixListener::bind(path)?;
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        remove_socket_if_socket_sync(path);
        return Err(err.into());
    }

    Ok((
        listener,
        UnixSocketGuard {
            path: path.to_path_buf(),
            active: true,
        },
    ))
}

/// Serves the selected proxy handler over a bound Unix domain socket until `shutdown` resolves.
#[cfg(unix)]
pub async fn serve_unix_listener(
    listener: UnixListener,
    target: UnixTarget,
    ca: Arc<CertificateAuthority>,
    router: Router,
    diagnostics: Option<Arc<TlsDiagnostics>>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let semaphore = Arc::new(Semaphore::new(MAX_UNIX_CONNECTIONS));
    loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
            accepted = listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(conn) => conn,
                    Err(err) => {
                        warn!(target = ?target, error = %err, "unix listener accept error; backing off");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                    warn!(target = ?target, max = MAX_UNIX_CONNECTIONS, "unix listener concurrency cap reached; dropping connection");
                    drop(stream);
                    continue;
                };
                let ca = Arc::clone(&ca);
                let router = router.clone();
                let diagnostics = diagnostics.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let res = match target {
                        UnixTarget::Mitm => {
                            handle_mitm_stream(
                                stream,
                                None,
                                ca,
                                router,
                                MitmConfig::default(),
                                diagnostics,
                            )
                            .await
                        }
                        UnixTarget::Http => serve_http_stream(stream, router).await,
                        UnixTarget::Transparent => {
                            handle_transparent_stream(
                                stream,
                                "unix".to_owned(),
                                None,
                                ca,
                                router,
                                TransparentConfig::default(),
                                diagnostics,
                            )
                            .await
                        }
                    };
                    if let Err(err) = res {
                        debug!(target = ?target, error = %err, "unix listener connection closed with error");
                    }
                });
            }
        }
    }
}

/// Target destination for each TCP connection accepted by `subrun bridge-listen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeTarget {
    Unix(PathBuf),
    Exec(Vec<String>),
}

/// Configuration for `subrun bridge-listen`.
#[derive(Debug, Clone)]
pub struct BridgeListenOptions {
    pub bind: String,
    pub target: BridgeTarget,
    pub max_connections: usize,
}

/// Parses `--exec` command text into an argv vector without invoking a shell or expanding `$VAR`.
pub fn parse_exec_command(raw: &str) -> Result<Vec<String>, BridgeTransportError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }

        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    let next = chars.next().ok_or(BridgeTransportError::UnclosedQuote)?;
                    if matches!(next, '"' | '\\') {
                        current.push(next);
                    } else {
                        current.push('\\');
                        current.push(next);
                    }
                }
                other => current.push(other),
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            '\\' => {
                let next = chars.next().ok_or(BridgeTransportError::UnclosedQuote)?;
                current.push(next);
                in_token = true;
            }
            c if c.is_ascii_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            other => {
                current.push(other);
                in_token = true;
            }
        }
    }

    if in_single || in_double {
        return Err(BridgeTransportError::UnclosedQuote);
    }
    if in_token {
        args.push(current);
    }
    if args.is_empty() || args[0].is_empty() {
        return Err(BridgeTransportError::EmptyExecCommand);
    }
    Ok(args)
}

/// Combines separate read and write halves into a single `AsyncRead + AsyncWrite` stream.
pub(crate) struct IoPair<R, W> {
    reader: R,
    writer: W,
}

impl<R, W> IoPair<R, W> {
    pub(crate) fn new(reader: R, writer: W) -> Self {
        Self { reader, writer }
    }
}

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for IoPair<R, W> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().reader).poll_read(cx, buf)
    }
}

impl<R: Unpin, W: AsyncWrite + Unpin> AsyncWrite for IoPair<R, W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().writer).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().writer).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().writer).poll_shutdown(cx)
    }
}

/// Waits for `SIGINT` or (on Unix) `SIGTERM`.
pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    res = tokio::signal::ctrl_c() => {
                        if let Err(err) = res {
                            warn!(error = %err, "failed waiting for SIGINT");
                        }
                    }
                    _ = sigterm.recv() => {}
                }
            }
            Err(err) => {
                warn!(error = %err, "failed installing SIGTERM handler; falling back to SIGINT");
                if let Err(ctrl_err) = tokio::signal::ctrl_c().await {
                    warn!(error = %ctrl_err, "failed waiting for SIGINT");
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!(error = %err, "failed waiting for ctrl-c");
        }
    }
}

async fn wait_shutdown(shutdown: &mut watch::Receiver<bool>) {
    while !*shutdown.borrow() {
        if shutdown.changed().await.is_err() {
            break;
        }
    }
}

/// Runs `subrun bridge-listen` until `SIGINT` or `SIGTERM`.
pub async fn run_bridge_listen(opts: BridgeListenOptions) -> Result<i32, BridgeTransportError> {
    if opts.max_connections == 0 {
        return Err(BridgeTransportError::InvalidMaxConnections(0));
    }
    if let BridgeTarget::Exec(ref argv) = opts.target
        && (argv.is_empty() || argv[0].is_empty())
    {
        return Err(BridgeTransportError::EmptyExecCommand);
    }

    let listener = TcpListener::bind(&opts.bind).await?;
    let local_addr = listener.local_addr()?;
    let target_kind = match &opts.target {
        BridgeTarget::Unix(_) => "unix",
        BridgeTarget::Exec(_) => "exec",
    };
    info!(
        bind = %local_addr,
        target = target_kind,
        max_connections = opts.max_connections,
        "subrun bridge-listen ready"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let signal_task = tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });
    let res = serve_bridge_listen(listener, opts.target, opts.max_connections, shutdown_rx).await;
    signal_task.abort();
    res.map(|()| 0)
}

/// Serves bounded TCP forwarding to a Unix socket or spawned stdio child until `shutdown` resolves.
///
/// Tracks all active connection tasks in a `JoinSet` and deterministically kills and reaps spawned
/// children on disconnect or shutdown before releasing semaphore permits.
pub async fn serve_bridge_listen(
    listener: TcpListener,
    target: BridgeTarget,
    max_connections: usize,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), BridgeTransportError> {
    if max_connections == 0 {
        return Err(BridgeTransportError::InvalidMaxConnections(0));
    }
    if let BridgeTarget::Exec(ref argv) = target
        && (argv.is_empty() || argv[0].is_empty())
    {
        return Err(BridgeTransportError::EmptyExecCommand);
    }

    let semaphore = Arc::new(Semaphore::new(max_connections));
    let mut tasks = JoinSet::new();

    loop {
        while tasks.try_join_next().is_some() {}
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (tcp_stream, peer) = accepted?;
                let permit = match semaphore.clone().try_acquire_owned() {
                    Ok(permit) => permit,
                    Err(_) => {
                        warn!(peer = %peer, max_connections, "bridge-listen max-connections reached; dropping connection");
                        drop(tcp_stream);
                        continue;
                    }
                };
                let target = target.clone();
                let task_shutdown = shutdown.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    if let Err(err) = handle_bridge_connection(tcp_stream, target, task_shutdown).await {
                        debug!(peer = %peer, error = %err, "bridge-listen connection ended with error");
                    }
                });
            }
        }
    }

    let drained = tokio::time::timeout(Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }

    Ok(())
}

async fn handle_bridge_connection(
    mut tcp_stream: TcpStream,
    target: BridgeTarget,
    mut task_shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    match target {
        BridgeTarget::Unix(path) => {
            #[cfg(unix)]
            {
                let mut unix_stream = UnixStream::connect(&path).await?;
                tokio::select! {
                    res = copy_bidirectional(&mut tcp_stream, &mut unix_stream) => {
                        res.map(|_| ())
                    }
                    () = wait_shutdown(&mut task_shutdown) => Ok(()),
                }
            }
            #[cfg(not(unix))]
            {
                let _ = (path, &mut tcp_stream, &mut task_shutdown);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "unix socket bridge is only supported on Unix platforms",
                ))
            }
        }
        BridgeTarget::Exec(argv) => {
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true);
            scrub_sensitive_bridge_env(&mut cmd);
            let mut child = cmd.spawn()?;
            let child_stdin = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("child stdin unavailable"))?;
            let child_stdout = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("child stdout unavailable"))?;
            let mut child_io = IoPair::new(child_stdout, child_stdin);
            let copy_res = tokio::select! {
                res = copy_bidirectional(&mut tcp_stream, &mut child_io) => Some(res),
                () = wait_shutdown(&mut task_shutdown) => None,
            };
            drop(child_io);
            let _ = child.kill().await;
            let _ = child.wait().await;
            match copy_res {
                Some(Ok(_)) | None => Ok(()),
                Some(Err(err)) => Err(err),
            }
        }
    }
}

fn scrub_sensitive_bridge_env(cmd: &mut Command) {
    for (key, _) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("SUBRUN_")
            || upper.starts_with("AWS_")
            || upper.starts_with("ANTHROPIC_")
            || upper.starts_with("OPENAI_")
            || upper.starts_with("GEMINI_")
            || upper.starts_with("GOOGLE_")
            || upper.starts_with("CLAUDE_")
            || upper.starts_with("COPILOT_")
            || upper.ends_with("_API_KEY")
            || upper.ends_with("_TOKEN")
            || upper.ends_with("_SECRET")
            || matches!(upper.as_str(), "GH_TOKEN" | "GITHUB_TOKEN")
        {
            cmd.env_remove(&key);
        }
    }
}

/// Pumps bytes between stdin/stdout streams and a split upstream stream.
///
/// Spawns `client_read -> up_write` separately so stdin EOF half-closes `up_write` while draining
/// upstream output, and upstream-first EOF flushes `client_write` and returns promptly without
/// waiting on blocked stdin reads.
async fn pump_stdio_bridge<R, W, S>(
    mut client_read: R,
    mut client_write: W,
    upstream: S,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut up_read, mut up_write) = tokio::io::split(upstream);
    let stdin_task = tokio::spawn(async move {
        let copy_res = tokio::io::copy(&mut client_read, &mut up_write).await;
        let shutdown_res = up_write.shutdown().await;
        copy_res.map(|_| ()).and(shutdown_res)
    });

    let stdout_res = async {
        let copy_res = tokio::io::copy(&mut up_read, &mut client_write).await;
        let flush_res = client_write.flush().await;
        copy_res.map(|_| ()).and(flush_res)
    }
    .await;

    stdin_task.abort();
    stdout_res
}

/// Connects to a local TCP or Unix-socket `subrun serve` endpoint and bridges `stdin`/`stdout`.
///
/// Callers in `main` should flush stdout/stderr and exit via `std::process::exit(code)` so Tokio
/// teardown does not wait on an orphaned blocking stdin read after upstream closes first.
pub async fn run_bridge_stdio(connect: &str) -> Result<i32, BridgeTransportError> {
    let endpoint = parse_connect_endpoint(connect)?;
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    match endpoint {
        ConnectEndpoint::Tcp(addr) => {
            let upstream = TcpStream::connect(&addr).await?;
            pump_stdio_bridge(stdin, stdout, upstream).await?;
        }
        ConnectEndpoint::Unix(path) => {
            #[cfg(unix)]
            {
                let upstream = UnixStream::connect(&path).await?;
                pump_stdio_bridge(stdin, stdout, upstream).await?;
            }
            #[cfg(not(unix))]
            {
                let _ = (path, stdin, stdout);
                return Err(BridgeTransportError::UnsupportedPlatform(
                    "unix socket bridge",
                ));
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::io::AsyncReadExt;

    #[test]
    fn parse_unix_mode_enforces_octal_bounds_and_rejects_world_writable() {
        assert_eq!(DEFAULT_UNIX_MODE, 0o600);
        assert_eq!(parse_unix_mode("0600").unwrap(), 0o600);
        assert_eq!(parse_unix_mode("600").unwrap(), 0o600);
        assert_eq!(parse_unix_mode("0o660").unwrap(), 0o660);
        assert_eq!(parse_unix_mode("0640").unwrap(), 0o640);

        for bad in [
            "", "0000", "0o0", "0666", "0602", "0777", "01000", "0888", "rwx",
        ] {
            assert!(
                parse_unix_mode(bad).is_err(),
                "expected parse_unix_mode({bad:?}) to fail"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn bind_unix_listener_checked_refuses_non_sockets_replaces_stale_and_cleans_up() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let td = TempDir::new().unwrap();
        let dir = td.path().join("sockdir");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let regular = dir.join("regular");
        std::fs::write(&regular, b"keep-me").unwrap();
        assert!(matches!(
            bind_unix_listener_checked(&regular, 0o600),
            Err(BridgeTransportError::RefusedNonSocket { .. })
        ));
        assert_eq!(std::fs::read(&regular).unwrap(), b"keep-me");

        let subdir = dir.join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        assert!(matches!(
            bind_unix_listener_checked(&subdir, 0o600),
            Err(BridgeTransportError::RefusedNonSocket { .. })
        ));
        assert!(subdir.is_dir());

        let symlink = dir.join("link");
        std::os::unix::fs::symlink(&regular, &symlink).unwrap();
        assert!(matches!(
            bind_unix_listener_checked(&symlink, 0o600),
            Err(BridgeTransportError::RefusedNonSocket { .. })
        ));
        assert!(
            std::fs::symlink_metadata(&symlink)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&regular).unwrap(), b"keep-me");

        let sock = dir.join("subrun.sock");
        {
            let _stale = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        }
        assert!(sock.exists());

        rt.block_on(async {
            let (listener, guard) = bind_unix_listener_checked(&sock, 0o600).unwrap();
            let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            drop(listener);
            guard.cleanup().await;
            assert!(!sock.exists());
        });

        rt.block_on(async {
            let (_listener, guard) = bind_unix_listener_checked(&sock, 0o600).unwrap();
            assert!(sock.exists());
            drop(guard);
            assert!(!sock.exists());
        });
    }

    #[test]
    fn parse_connect_endpoint_handles_unix_and_tcp_forms() {
        assert!(matches!(
            parse_connect_endpoint(""),
            Err(BridgeTransportError::EmptyConnectEndpoint)
        ));
        assert!(matches!(
            parse_connect_endpoint("unix:"),
            Err(BridgeTransportError::EmptyConnectEndpoint)
        ));
        assert_eq!(
            parse_connect_endpoint("127.0.0.1:8788").unwrap(),
            ConnectEndpoint::Tcp("127.0.0.1:8788".to_owned())
        );
        assert_eq!(
            parse_connect_endpoint("/tmp/subrun").unwrap(),
            ConnectEndpoint::Unix(PathBuf::from("/tmp/subrun"))
        );
        assert_eq!(
            parse_connect_endpoint("./subrun").unwrap(),
            ConnectEndpoint::Unix(PathBuf::from("./subrun"))
        );
        assert_eq!(
            parse_connect_endpoint("../subrun").unwrap(),
            ConnectEndpoint::Unix(PathBuf::from("../subrun"))
        );
        assert_eq!(
            parse_connect_endpoint("subrun.sock").unwrap(),
            ConnectEndpoint::Unix(PathBuf::from("subrun.sock"))
        );
        assert_eq!(
            parse_connect_endpoint("unix:custom-name").unwrap(),
            ConnectEndpoint::Unix(PathBuf::from("custom-name"))
        );

        #[cfg(unix)]
        {
            let td = TempDir::new().unwrap();
            let sock = td.path().join("noext");
            let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            let prev = std::env::current_dir().unwrap();
            std::env::set_current_dir(td.path()).unwrap();
            let parsed = parse_connect_endpoint("noext");
            std::env::set_current_dir(prev).unwrap();
            assert_eq!(
                parsed.unwrap(),
                ConnectEndpoint::Unix(PathBuf::from("noext"))
            );
        }
    }

    #[test]
    fn parse_exec_command_splits_quotes_without_shell_expansion() {
        assert_eq!(
            parse_exec_command("/usr/local/bin/subrun bridge-stdio --connect 127.0.0.1:8788")
                .unwrap(),
            vec![
                "/usr/local/bin/subrun",
                "bridge-stdio",
                "--connect",
                "127.0.0.1:8788",
            ]
        );
        assert_eq!(
            parse_exec_command(r#""/path with spaces/subrun" 'arg $HOME; id' "a\"b\\c" d\ e"#)
                .unwrap(),
            vec![
                "/path with spaces/subrun",
                "arg $HOME; id",
                r#"a"b\c"#,
                "d e",
            ]
        );
        assert_eq!(
            parse_exec_command(r#"echo "$HOME" "C:\foo""#).unwrap(),
            vec!["echo", "$HOME", r#"C:\foo"#]
        );

        assert!(matches!(
            parse_exec_command(""),
            Err(BridgeTransportError::EmptyExecCommand)
        ));
        assert!(matches!(
            parse_exec_command("   \t "),
            Err(BridgeTransportError::EmptyExecCommand)
        ));
        assert!(matches!(
            parse_exec_command(r#""""#),
            Err(BridgeTransportError::EmptyExecCommand)
        ));
        assert!(matches!(
            parse_exec_command(r#"subrun "unterminated"#),
            Err(BridgeTransportError::UnclosedQuote)
        ));
        assert!(matches!(
            parse_exec_command("subrun 'unterminated"),
            Err(BridgeTransportError::UnclosedQuote)
        ));
        assert!(matches!(
            parse_exec_command(r"subrun trailing\"),
            Err(BridgeTransportError::UnclosedQuote)
        ));
    }

    #[tokio::test]
    async fn pump_stdio_bridge_half_closes_on_stdin_eof_and_drains_upstream() {
        let (mut client_in_tx, client_in_rx) = tokio::io::duplex(64);
        let (client_out_tx, mut client_out_rx) = tokio::io::duplex(64);
        let (up_a, mut up_b) = tokio::io::duplex(64);

        let server = tokio::spawn(async move {
            let mut req = Vec::new();
            up_b.read_to_end(&mut req).await.unwrap();
            assert_eq!(req, b"ping");
            up_b.write_all(b"pong").await.unwrap();
            up_b.shutdown().await.unwrap();
        });

        client_in_tx.write_all(b"ping").await.unwrap();
        client_in_tx.shutdown().await.unwrap();
        drop(client_in_tx);

        pump_stdio_bridge(client_in_rx, client_out_tx, up_a)
            .await
            .unwrap();
        let mut resp = Vec::new();
        client_out_rx.read_to_end(&mut resp).await.unwrap();
        assert_eq!(resp, b"pong");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn pump_stdio_bridge_exits_promptly_on_upstream_first_eof() {
        let (_held_stdin_tx, client_in_rx) = tokio::io::duplex(64);
        let (client_out_tx, mut client_out_rx) = tokio::io::duplex(64);
        let (up_a, mut up_b) = tokio::io::duplex(64);

        let server = tokio::spawn(async move {
            up_b.write_all(b"405-nope").await.unwrap();
            up_b.shutdown().await.unwrap();
            drop(up_b);
        });

        tokio::time::timeout(
            Duration::from_secs(1),
            pump_stdio_bridge(client_in_rx, client_out_tx, up_a),
        )
        .await
        .expect("bridge hung waiting on open stdin")
        .unwrap();

        let mut resp = Vec::new();
        client_out_rx.read_to_end(&mut resp).await.unwrap();
        assert_eq!(resp, b"405-nope");
        server.await.unwrap();
    }
}
