use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::debug;

use crate::domain::TargetHost;
use crate::proxy::ca::CertificateAuthority;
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

/// Serves direct port-443-style TLS connections with default transparent SNI settings.
pub async fn serve_transparent(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_transparent_with_config(listener, ca, router, shutdown, TransparentConfig::default()).await
}

/// Serves direct port-443-style TLS connections using explicit `config` until `shutdown` resolves.
///
/// Allowlisted AI SNI domains terminate TLS with ephemeral leaf certs and route to `router`.
pub async fn serve_transparent_with_config(
    listener: TcpListener,
    ca: Arc<CertificateAuthority>,
    router: Router,
    mut shutdown: watch::Receiver<bool>,
    config: TransparentConfig,
) -> io::Result<()> {
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
            accepted = listener.accept() => {
                let (stream, peer) = accepted?;
                let ca = Arc::clone(&ca);
                let router = router.clone();
                let config = config.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_transparent_connection(stream, peer, ca, router, config).await {
                        debug!(peer = %peer, error = %err, "transparent SNI connection closed with error");
                    }
                });
            }
        }
    }
}

async fn handle_transparent_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    ca: Arc<CertificateAuthority>,
    router: Router,
    config: TransparentConfig,
) -> io::Result<()> {
    let deadline = Instant::now() + config.read_timeout;
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];

    let sni = loop {
        let remaining_cap = MAX_CLIENT_HELLO_WIRE_BYTES.saturating_sub(buf.len());
        if remaining_cap == 0 {
            debug!(peer = %peer, "transparent ClientHello exceeded wire buffer cap");
            return Ok(());
        }
        let max_read = chunk.len().min(remaining_cap);
        let read_res = tokio::time::timeout_at(deadline, stream.read(&mut chunk[..max_read])).await;
        let n = match read_res {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(n)) => n,
            Ok(Err(err)) => return Err(err),
            Err(_) => {
                debug!(peer = %peer, "transparent ClientHello read timed out");
                return Ok(());
            }
        };
        buf.extend_from_slice(&chunk[..n]);

        match parse_client_hello_sni(&buf) {
            SniParseResult::Found(host) => break host,
            SniParseResult::NeedMoreBytes => continue,
            SniParseResult::NotTls => {
                debug!(peer = %peer, "closing non-TLS transparent connection");
                return Ok(());
            }
            SniParseResult::MissingSni => {
                debug!(peer = %peer, "closing transparent connection without SNI");
                return Ok(());
            }
            SniParseResult::Malformed(reason) => {
                debug!(peer = %peer, reason, "closing malformed transparent ClientHello");
                return Ok(());
            }
        }
    };

    if let Some(target_host) = TargetHost::parse(&sni) {
        debug!(peer = %peer, host = %target_host, "transparently intercepting allowlisted AI host");
        let prefixed = PrefixedStream::new(buf, stream);
        return serve_tls_with_router(prefixed, ca, target_host, router).await;
    }

    debug!(peer = %peer, host = %sni, "closing non-allowlisted transparent SNI connection (passthrough wired in Task 2)");
    Ok(())
}
