use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
    copy_bidirectional,
};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::sync::{Semaphore, watch};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, warn};

use crate::domain::TargetHost;
use crate::proxy::ca::CertificateAuthority;
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::proxy::transparent::{is_blocked_passthrough_ip, is_self_listener_target};

/// Configuration for the selective HTTPS `CONNECT` proxy.
#[derive(Debug, Clone, Default)]
pub struct MitmConfig {
    /// Allows non-AI `CONNECT` passthrough to loopback/private/link-local IPs.
    ///
    /// Defaults to `false` so untrusted workloads cannot abuse `CONNECT` for SSRF
    /// against host loopback, container-host gateways, or private LAN services.
    /// Only enable in local offline integration tests.
    pub allow_private_passthrough: bool,
}

const MAX_CONNECT_HEAD_BYTES: usize = 16 * 1024;
const DEFAULT_HTTPS_PORT: u16 = 443;
const MAX_MITM_CONNECTIONS: usize = 256;
const MITM_STAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// Parsed HTTP `CONNECT` authority (`host`, `port`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectTarget {
    pub host: String,
    pub port: u16,
}

/// Parses the request line of an HTTP `CONNECT` tunnel request.
pub fn parse_connect_request_line(line: &str) -> Option<ConnectTarget> {
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    let authority = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if method != "CONNECT" || !version.starts_with("HTTP/1.") {
        return None;
    }
    parse_authority(authority)
}

fn parse_authority(authority: &str) -> Option<ConnectTarget> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        if host.is_empty() {
            return None;
        }
        let port = if after.is_empty() {
            DEFAULT_HTTPS_PORT
        } else {
            let port_str = after.strip_prefix(':')?;
            port_str.parse::<u16>().ok().filter(|&p| p > 0)?
        };
        return Some(ConnectTarget {
            host: host.to_owned(),
            port,
        });
    }

    match authority.rsplit_once(':') {
        Some((host, port_str)) if !host.is_empty() => Some(ConnectTarget {
            host: host.to_owned(),
            port: port_str.parse::<u16>().ok().filter(|&p| p > 0)?,
        }),
        Some(_) => None,
        None if !authority.is_empty() => Some(ConnectTarget {
            host: authority.to_owned(),
            port: DEFAULT_HTTPS_PORT,
        }),
        None => None,
    }
}

/// Serves the selective HTTPS `CONNECT` proxy until `shutdown` resolves.
///
/// Allowlisted AI hosts terminate TLS with an ephemeral leaf certificate and are served directly
/// by `router`. All other hosts are tunneled bidirectionally without inspection.
pub async fn serve_mitm(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_mitm_with_diagnostics(
        listener,
        ca,
        router,
        shutdown,
        Arc::new(TlsDiagnostics::default()),
    )
    .await
}

/// Serves the selective HTTPS `CONNECT` proxy while recording TLS handshake failures in `diagnostics`.
pub async fn serve_mitm_with_diagnostics(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    shutdown: watch::Receiver<bool>,
    diagnostics: Arc<TlsDiagnostics>,
) -> io::Result<()> {
    serve_mitm_with_config(
        listener,
        ca,
        router,
        shutdown,
        diagnostics,
        MitmConfig::default(),
    )
    .await
}

/// Serves the selective HTTPS `CONNECT` proxy with custom `MitmConfig` and TLS diagnostics.
pub async fn serve_mitm_with_config(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    mut shutdown: watch::Receiver<bool>,
    diagnostics: Arc<TlsDiagnostics>,
    config: MitmConfig,
) -> io::Result<()> {
    let local_addr = listener.local_addr().ok();
    let sem = Arc::new(Semaphore::new(MAX_MITM_CONNECTIONS));
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        warn!(error = %err, "MITM listener accept error; backing off briefly");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    warn!(peer = %peer, "MITM connection limit reached; dropping connection");
                    drop(stream);
                    continue;
                };
                let ca = Arc::clone(&ca);
                let router = router.clone();
                let diagnostics = Arc::clone(&diagnostics);
                let config = config.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) = handle_mitm_stream(
                        stream,
                        local_addr,
                        ca,
                        router,
                        config,
                        Some(diagnostics),
                    )
                    .await
                    {
                        debug!(peer = %peer, error = %err, "MITM connection closed with error");
                    }
                });
            }
        }
    }
}

/// Terminates TLS with an ephemeral leaf certificate for `target_host` and serves HTTP via `router`.
pub(crate) async fn serve_tls_with_router<S>(
    stream: S,
    ca: Arc<CertificateAuthority>,
    target_host: TargetHost,
    router: Router,
    diagnostics: Option<Arc<TlsDiagnostics>>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let server_config = ca
        .server_config_for(target_host)
        .map_err(|e| io::Error::other(e.to_string()))?;
    let tls_stream = match tokio::time::timeout(
        MITM_STAGE_TIMEOUT,
        TlsAcceptor::from(server_config).accept(stream),
    )
    .await
    {
        Ok(Ok(tls_stream)) => tls_stream,
        Ok(Err(err)) => {
            if let Some(diag) = &diagnostics {
                diag.record_failure(target_host, &err);
            }
            return Err(err);
        }
        Err(_) => {
            let err = io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out");
            if let Some(diag) = &diagnostics {
                diag.record_failure(target_host, &err);
            }
            return Err(err);
        }
    };
    let service = TowerToHyperService::new(router);
    let mut builder = AutoBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15));
    if let Err(err) = builder
        .serve_connection(TokioIo::new(tls_stream), service)
        .await
    {
        debug!(host = %target_host, error = %err, "hyper MITM connection ended");
    }
    Ok(())
}

/// Serves plaintext HTTP requests over any bidirectional async stream using `router`.
pub(crate) async fn serve_http_stream<S>(stream: S, router: Router) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = TowerToHyperService::new(router);
    let mut builder = AutoBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15));
    builder
        .serve_connection(TokioIo::new(stream), service)
        .await
        .map_err(|err| io::Error::other(err.to_string()))
}

/// Handles one HTTP `CONNECT` proxy session over any bidirectional async stream.
pub(crate) async fn handle_mitm_stream<S>(
    stream: S,
    local_addr: Option<SocketAddr>,
    ca: Arc<CertificateAuthority>,
    router: Router,
    config: MitmConfig,
    diagnostics: Option<Arc<TlsDiagnostics>>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(stream);
    let Some(request_line) =
        tokio::time::timeout(MITM_STAGE_TIMEOUT, read_connect_head(&mut reader))
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "CONNECT head read timed out")
            })??
    else {
        return Ok(());
    };

    let Some(target) = parse_connect_request_line(&request_line) else {
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await?;
        reader.get_mut().flush().await?;
        return Ok(());
    };

    if let Some(target_host) = TargetHost::parse(&target.host) {
        debug!(host = %target_host, port = target.port, "intercepting allowlisted AI host");
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
        reader.get_mut().flush().await?;

        return serve_tls_with_router(reader, ca, target_host, router, diagnostics).await;
    }

    let target_addr = match resolve_connect_target(&target.host, target.port, local_addr, &config)
        .await
    {
        Ok(addr) => addr,
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            warn!(
                host = %target.host,
                port = target.port,
                "blocked non-AI CONNECT passthrough by SSRF/loop guard"
            );
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await?;
            reader.get_mut().flush().await?;
            return Ok(());
        }
        Err(err) => {
            warn!(host = %target.host, port = target.port, error = %err, "tunnel upstream resolve failed");
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await?;
            reader.get_mut().flush().await?;
            return Ok(());
        }
    };

    debug!(host = %target.host, addr = %target_addr, "tunneling non-AI host untouched");
    let mut upstream = match tokio::time::timeout(
        MITM_STAGE_TIMEOUT,
        TcpStream::connect(target_addr),
    )
    .await
    {
        Ok(Ok(upstream)) => upstream,
        Ok(Err(err)) => {
            warn!(host = %target.host, addr = %target_addr, error = %err, "tunnel upstream connect failed");
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await?;
            reader.get_mut().flush().await?;
            return Ok(());
        }
        Err(_) => {
            warn!(host = %target.host, addr = %target_addr, "tunnel upstream connect timed out");
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\n\r\n")
                .await?;
            reader.get_mut().flush().await?;
            return Ok(());
        }
    };

    reader
        .get_mut()
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    reader.get_mut().flush().await?;

    let _ = copy_bidirectional(&mut reader, &mut upstream).await?;
    Ok(())
}

async fn resolve_connect_target(
    host: &str,
    port: u16,
    local_addr: Option<SocketAddr>,
    config: &MitmConfig,
) -> io::Result<SocketAddr> {
    if !config.allow_private_passthrough && !matches!(port, 443 | 8443) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "CONNECT destination port blocked (allowed: 443, 8443)",
        ));
    }

    let candidates: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::time::timeout(MITM_STAGE_TIMEOUT, lookup_host((host, port)))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "CONNECT DNS lookup timed out"))??
            .collect()
    };

    if candidates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no upstream addresses resolved for CONNECT host",
        ));
    }

    for addr in candidates {
        if !config.allow_private_passthrough && is_blocked_passthrough_ip(addr.ip()) {
            continue;
        }
        if local_addr.is_some_and(|la| is_self_listener_target(addr, la)) {
            continue;
        }
        return Ok(addr);
    }

    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "CONNECT destination blocked by SSRF/loop guard",
    ))
}

async fn read_connect_head<S: AsyncRead + Unpin>(
    reader: &mut BufReader<S>,
) -> io::Result<Option<String>> {
    let mut total = 0usize;
    let mut request_line = String::new();
    let n = {
        let mut limited = reader.take((MAX_CONNECT_HEAD_BYTES + 1) as u64);
        limited.read_line(&mut request_line).await?
    };
    if n == 0 {
        return Ok(None);
    }
    total += n;
    if total > MAX_CONNECT_HEAD_BYTES || !request_line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CONNECT request line exceeds limit",
        ));
    }

    let mut header_line = String::new();
    loop {
        header_line.clear();
        let remaining = (MAX_CONNECT_HEAD_BYTES + 1).saturating_sub(total);
        let read = {
            let mut limited = reader.take(remaining as u64);
            limited.read_line(&mut header_line).await?
        };
        if read == 0 {
            return Ok(None);
        }
        total += read;
        if total > MAX_CONNECT_HEAD_BYTES || !header_line.ends_with('\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "CONNECT headers exceed limit",
            ));
        }
        if header_line == "\r\n" || header_line == "\n" {
            break;
        }
    }

    Ok(Some(request_line))
}
