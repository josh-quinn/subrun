use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

const MAX_TRANSPARENT_CONNECTIONS: usize = 256;

use crate::domain::TargetHost;
use crate::proxy::ca::CertificateAuthority;
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::proxy::mitm::serve_tls_with_router;
use crate::proxy::sni::{MAX_CLIENT_HELLO_WIRE_BYTES, SniParseResult, parse_client_hello_sni};

/// Wrapper stream that replays buffered initial bytes before polling `inner`.
pub struct PrefixedStream<S> {
    prefix: Vec<u8>,
    offset: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.offset < this.prefix.len() {
            let remaining = &this.prefix[this.offset..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            this.offset += to_copy;
            if this.offset == this.prefix.len() {
                this.prefix = Vec::new();
                this.offset = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Runtime options governing the direct transparent TLS SNI listener.
#[derive(Debug, Clone)]
pub struct TransparentConfig {
    pub passthrough_port: u16,
    pub allow_private_passthrough: bool,
    pub read_timeout: Duration,
    /// Optional upstream override honored only when `allow_private_passthrough` is `true` (tests).
    pub passthrough_connect_override: Option<SocketAddr>,
}

impl Default for TransparentConfig {
    fn default() -> Self {
        Self {
            passthrough_port: 443,
            allow_private_passthrough: false,
            read_timeout: Duration::from_secs(10),
            passthrough_connect_override: None,
        }
    }
}

/// Returns `true` for non-public destination IPs blocked on transparent non-AI passthrough.
///
/// Rejects all IANA non-globally-reachable IPv4/IPv6 ranges: `0.0.0.0/8` (including OrbStack
/// `0.250.250.254`), loopback, RFC1918, CGNAT `100.64.0.0/10` (Tailscale/Alibaba IMDS),
/// link-local `169.254.0.0/16`, IETF `192.0.0.0/24`, TEST-NETs, benchmarking `198.18.0.0/15`,
/// multicast, reserved `240.0.0.0/4`, broadcast, IPv6 unspecified/loopback/multicast/ULA/
/// link-local/site-local/NAT64/6to4/Teredo/documentation/discard, and IPv4-mapped/compatible IPv6.
pub fn is_blocked_passthrough_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
            let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
            let is_ietf = o[0] == 192 && o[1] == 0 && o[2] == 0;
            let is_testnet = (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113);
            let is_reserved = o[0] >= 240;
            o[0] == 0
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || is_cgnat
                || is_benchmark
                || is_ietf
                || is_testnet
                || is_reserved
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_passthrough_ip(IpAddr::V4(mapped));
            }
            let s = v6.segments();
            // Deprecated IPv4-compatible `::/96`
            if s[0..6] == [0, 0, 0, 0, 0, 0] {
                return true;
            }
            // IPv4-translated `::ffff:0:0:0/96`
            if s[0..5] == [0, 0, 0, 0, 0xffff] && s[5] == 0 {
                return true;
            }
            // NAT64 well-known `64:ff9b::/96` and local-use `64:ff9b:1::/48`
            if s[0] == 0x0064 && s[1] == 0xff9b {
                return true;
            }
            // Discard `100::/64`, Teredo `2001::/32`, benchmarking `2001:2::/48`, doc `2001:db8::/32`
            if (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)
                || (s[0] == 0x2001 && (s[1] == 0 || (s[1] == 2 && s[2] == 0) || s[1] == 0x0db8))
            {
                return true;
            }
            // 6to4 `2002::/16` (embeds arbitrary IPv4)
            if s[0] == 0x2002 {
                return true;
            }
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
        }
    }
}

/// Serves direct port-443-style TLS connections with default transparent SNI settings.
pub async fn serve_transparent(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_transparent_with_config(listener, ca, router, shutdown, TransparentConfig::default())
        .await
}

/// Serves direct port-443-style TLS connections with default config and shared TLS diagnostics.
pub async fn serve_transparent_with_diagnostics(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    shutdown: watch::Receiver<bool>,
    diagnostics: Arc<TlsDiagnostics>,
) -> io::Result<()> {
    serve_transparent_with_config_and_diagnostics(
        listener,
        ca,
        router,
        shutdown,
        TransparentConfig::default(),
        diagnostics,
    )
    .await
}

/// Serves direct port-443-style TLS connections using explicit `config` until `shutdown` resolves.
///
/// Allowlisted AI SNI domains terminate TLS with ephemeral leaf certs and route to `router`.
/// Non-allowlisted SNI domains tunnel raw TCP untouched with replayed ClientHello bytes.
pub async fn serve_transparent_with_config(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    shutdown: watch::Receiver<bool>,
    config: TransparentConfig,
) -> io::Result<()> {
    serve_transparent_with_config_and_diagnostics(
        listener,
        ca,
        router,
        shutdown,
        config,
        Arc::new(TlsDiagnostics::default()),
    )
    .await
}

/// Serves direct port-443-style TLS connections with explicit `config` and shared TLS diagnostics.
pub async fn serve_transparent_with_config_and_diagnostics(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    mut shutdown: watch::Receiver<bool>,
    config: TransparentConfig,
    diagnostics: Arc<TlsDiagnostics>,
) -> io::Result<()> {
    let local_addr = listener.local_addr()?;
    let sem = Arc::new(Semaphore::new(MAX_TRANSPARENT_CONNECTIONS));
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
                        warn!(error = %err, "transparent listener accept error; backing off briefly");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                    warn!(peer = %peer, "transparent connection limit reached; dropping connection");
                    drop(stream);
                    continue;
                };
                let ca = Arc::clone(&ca);
                let router = router.clone();
                let config = config.clone();
                let diagnostics = Arc::clone(&diagnostics);
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) = handle_transparent_stream(
                        stream,
                        peer.to_string(),
                        Some(local_addr),
                        ca,
                        router,
                        config,
                        Some(diagnostics),
                    )
                    .await
                    {
                        debug!(peer = %peer, error = %err, "transparent SNI connection closed with error");
                    }
                });
            }
        }
    }
}

/// Handles one transparent TLS SNI session over any bidirectional async stream.
///
/// Passing `local_addr: None` (for Unix sockets) skips only the self-listener port check while
/// keeping `is_blocked_passthrough_ip` SSRF filtering active.
pub(crate) async fn handle_transparent_stream<S>(
    mut stream: S,
    peer_label: String,
    local_addr: Option<SocketAddr>,
    ca: Arc<CertificateAuthority>,
    router: Router,
    config: TransparentConfig,
    diagnostics: Option<Arc<TlsDiagnostics>>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let deadline = Instant::now() + config.read_timeout;
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];

    let sni = loop {
        let remaining_cap = MAX_CLIENT_HELLO_WIRE_BYTES.saturating_sub(buf.len());
        if remaining_cap == 0 {
            debug!(peer = %peer_label, "transparent ClientHello exceeded wire buffer cap");
            return Ok(());
        }
        let max_read = chunk.len().min(remaining_cap);
        let read_res = tokio::time::timeout_at(deadline, stream.read(&mut chunk[..max_read])).await;
        let n = match read_res {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(n)) => n,
            Ok(Err(err)) => return Err(err),
            Err(_) => {
                debug!(peer = %peer_label, "transparent ClientHello read timed out");
                return Ok(());
            }
        };
        buf.extend_from_slice(&chunk[..n]);

        match parse_client_hello_sni(&buf) {
            SniParseResult::Found(host) => break host,
            SniParseResult::NeedMoreBytes => continue,
            SniParseResult::NotTls => {
                debug!(peer = %peer_label, "closing non-TLS transparent connection");
                return Ok(());
            }
            SniParseResult::MissingSni => {
                debug!(peer = %peer_label, "closing transparent connection without SNI");
                return Ok(());
            }
            SniParseResult::Malformed(reason) => {
                debug!(peer = %peer_label, reason, "closing malformed transparent ClientHello");
                return Ok(());
            }
        }
    };

    if let Some(target_host) = TargetHost::parse(&sni) {
        debug!(peer = %peer_label, host = %target_host, "transparently intercepting allowlisted AI host");
        let prefixed = PrefixedStream::new(buf, stream);
        return serve_tls_with_router(prefixed, ca, target_host, router, diagnostics).await;
    }

    debug!(peer = %peer_label, host = %sni, "tunneling non-AI transparent SNI host untouched");
    passthrough_tcp(stream, buf, &sni, local_addr, &config).await
}

async fn passthrough_tcp<S>(
    stream: S,
    prefix: Vec<u8>,
    sni: &str,
    local_addr: Option<SocketAddr>,
    config: &TransparentConfig,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let target_addr = resolve_passthrough_target(sni, local_addr, config).await?;
    let mut upstream = tokio::time::timeout(config.read_timeout, TcpStream::connect(target_addr))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "passthrough connect timed out"))??;

    let mut prefixed = PrefixedStream::new(prefix, stream);
    let _ = copy_bidirectional(&mut prefixed, &mut upstream).await?;
    Ok(())
}

async fn resolve_passthrough_target(
    sni: &str,
    local_addr: Option<SocketAddr>,
    config: &TransparentConfig,
) -> io::Result<SocketAddr> {
    let candidates: Vec<SocketAddr> = if config.allow_private_passthrough
        && let Some(override_addr) = config.passthrough_connect_override
    {
        vec![override_addr]
    } else {
        tokio::time::timeout(
            config.read_timeout,
            lookup_host((sni, config.passthrough_port)),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "passthrough DNS lookup timed out"))??
        .collect()
    };

    if candidates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no upstream addresses resolved for passthrough SNI",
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
        "passthrough destination blocked by SSRF/loop guard",
    ))
}

pub(crate) fn is_self_listener_target(addr: SocketAddr, local_addr: SocketAddr) -> bool {
    addr.port() == local_addr.port()
        && (local_addr.ip().is_unspecified()
            || addr.ip().is_loopback()
            || addr.ip().is_unspecified()
            || addr.ip() == local_addr.ip())
}
