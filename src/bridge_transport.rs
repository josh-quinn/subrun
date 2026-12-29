use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use clap::ValueEnum;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tracing::debug;

#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

use crate::proxy::ca::CertificateAuthority;
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::proxy::mitm::{handle_mitm_stream, serve_http_stream};
use crate::proxy::transparent::{TransparentConfig, handle_transparent_stream};

/// Default permissions applied to `--unix-bind` sockets (owner read/write only).
pub const DEFAULT_UNIX_MODE: u32 = 0o600;

/// Default maximum concurrent connections/children allowed by `subrun bridge-listen`.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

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
    let mode = u32::from_str_radix(digits, 8).map_err(|_| BridgeTransportError::InvalidUnixMode {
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
                let (stream, _) = accepted?;
                let ca = Arc::clone(&ca);
                let router = router.clone();
                let diagnostics = diagnostics.clone();
                tokio::spawn(async move {
                    let res = match target {
                        UnixTarget::Mitm => {
                            handle_mitm_stream(stream, ca, router, diagnostics).await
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
                return Err(BridgeTransportError::UnsupportedPlatform("unix socket bridge"));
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

        for bad in ["", "0000", "0o0", "0666", "0602", "0777", "01000", "0888", "rwx"] {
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
        assert!(std::fs::symlink_metadata(&symlink).unwrap().file_type().is_symlink());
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
            assert_eq!(parsed.unwrap(), ConnectEndpoint::Unix(PathBuf::from("noext")));
        }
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
