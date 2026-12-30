use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use rustls::pki_types::ServerName;
use rustls::{AlertDescription, ClientConfig, RootCertStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;

use subrun::backend::Backend;
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, TargetHost, Usage,
};
use subrun::proxy::ca::CertificateAuthority;
use subrun::proxy::diagnostics::{MAX_RECENT_DIAGNOSTICS, TlsDiagnostics};
use subrun::proxy::mitm::{MitmConfig, serve_mitm_with_config};
use subrun::proxy::router::build_router_with_diagnostics;
use subrun::proxy::transparent::{
    TransparentConfig, serve_transparent_with_config_and_diagnostics,
};

#[derive(Clone, Default)]
struct MockBackend;

impl Backend for MockBackend {
    async fn complete(
        &self,
        _req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(CanonicalEvent::TextDelta("ok".to_owned())))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::Usage(Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                })))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }))
                .await;
        });
        Ok(rx)
    }
}

struct TestHarness {
    http_port: u16,
    mitm_port: u16,
    transparent_port: u16,
    diagnostics: Arc<TlsDiagnostics>,
    shutdown: watch::Sender<bool>,
}

async fn start_harness(transparent_config: TransparentConfig) -> TestHarness {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let ca = Arc::new(CertificateAuthority::generate().unwrap());
    let diagnostics = Arc::new(TlsDiagnostics::default());
    let backend = Arc::new(MockBackend);
    let router =
        build_router_with_diagnostics(backend, BackendId::Claude, Some(Arc::clone(&diagnostics)));

    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mitm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transparent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    let mitm_port = mitm_listener.local_addr().unwrap().port();
    let transparent_port = transparent_listener.local_addr().unwrap().port();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut http_rx = shutdown_rx.clone();
    let http_router = router.clone();
    tokio::spawn(async move {
        let _ = axum::serve(http_listener, http_router)
            .with_graceful_shutdown(async move {
                while !*http_rx.borrow() {
                    if http_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
    });
    let mitm_config = MitmConfig {
        allow_private_passthrough: transparent_config.allow_private_passthrough,
    };
    tokio::spawn(serve_mitm_with_config(
        mitm_listener,
        Arc::clone(&ca),
        router.clone(),
        shutdown_rx.clone(),
        Arc::clone(&diagnostics),
        mitm_config,
    ));
    tokio::spawn(serve_transparent_with_config_and_diagnostics(
        transparent_listener,
        ca,
        router,
        shutdown_rx,
        transparent_config,
        Arc::clone(&diagnostics),
    ));

    TestHarness {
        http_port,
        mitm_port,
        transparent_port,
        diagnostics,
        shutdown: shutdown_tx,
    }
}

fn untrusting_tls_connector() -> TlsConnector {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(RootCertStore::empty())
        .with_no_client_auth();
    TlsConnector::from(Arc::new(client_cfg))
}

async fn poll_healthz_until_failures(client: &Client, http_port: u16, expected: u64) -> Value {
    let url = format!("http://127.0.0.1:{http_port}/healthz");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let health: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
        if health["tls_diagnostics"]["total_failures"].as_u64() == Some(expected) {
            return health;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for total_failures == {expected}, last healthz: {health}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn send_connect_and_read_200(stream: &mut TcpStream, authority: &str) {
    let req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    let mut hdr = Vec::new();
    let mut byte = [0u8; 1];
    while !hdr.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte).await.unwrap();
        assert!(n > 0, "CONNECT proxy closed before response headers");
        hdr.push(byte[0]);
    }
    let resp = String::from_utf8_lossy(&hdr);
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "expected 200 Connection Established, got: {resp}"
    );
}

fn build_raw_client_hello_for_test(hostname: &str) -> Vec<u8> {
    let name = hostname.as_bytes();
    let mut list = Vec::with_capacity(3 + name.len());
    list.push(0x00);
    list.extend_from_slice(&(name.len() as u16).to_be_bytes());
    list.extend_from_slice(name);

    let mut ext = Vec::with_capacity(6 + list.len());
    ext.extend_from_slice(&0x0000u16.to_be_bytes());
    ext.extend_from_slice(&((2 + list.len()) as u16).to_be_bytes());
    ext.extend_from_slice(&(list.len() as u16).to_be_bytes());
    ext.extend_from_slice(&list);

    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0x77; 32]);
    body.push(0);
    body.extend_from_slice(&2u16.to_be_bytes());
    body.extend_from_slice(&[0x13, 0x01]);
    body.push(1);
    body.push(0);
    body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
    body.extend_from_slice(&ext);

    let mut hs = Vec::with_capacity(4 + body.len());
    hs.push(0x01);
    let len = body.len();
    hs.push(((len >> 16) & 0xff) as u8);
    hs.push(((len >> 8) & 0xff) as u8);
    hs.push((len & 0xff) as u8);
    hs.extend_from_slice(&body);

    let mut rec = Vec::with_capacity(5 + hs.len());
    rec.push(0x16);
    rec.extend_from_slice(&[0x03, 0x01]);
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

#[tokio::test]
async fn connect_mitm_records_untrusting_rustls_client_failure_on_healthz() {
    let harness = start_harness(TransparentConfig::default()).await;
    let client = Client::builder().no_proxy().build().unwrap();

    let mut tcp = TcpStream::connect(("127.0.0.1", harness.mitm_port))
        .await
        .unwrap();
    send_connect_and_read_200(&mut tcp, "api.openai.com:443").await;

    let server_name = ServerName::try_from("api.openai.com".to_owned()).unwrap();
    let tls_err = untrusting_tls_connector().connect(server_name, tcp).await;
    assert!(
        tls_err.is_err(),
        "expected empty RootCertStore handshake to fail"
    );

    let health = poll_healthz_until_failures(&client, harness.http_port, 1).await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["backend"], "claude");
    assert_eq!(health["tls_diagnostics"]["total_failures"], 1);

    let event = &health["tls_diagnostics"]["recent"][0];
    assert_eq!(event["host"], "api.openai.com");
    let category = event["category"].as_str().unwrap();
    assert!(
        matches!(category, "unknown_ca" | "certificate_unknown"),
        "unexpected category: {category}"
    );
    assert_eq!(health["tls_diagnostics"]["by_category"][category], 1);

    let remediation = event["remediation"].as_str().unwrap();
    assert!(remediation.contains("subrun-ca.pem"));
    assert!(remediation.contains("OPENAI_BASE_URL") || remediation.contains("ANTHROPIC_BASE_URL"));
    assert!(remediation.contains("rustls-tls-webpki-roots"));

    let _ = harness.shutdown.send(true);
}

#[tokio::test]
async fn transparent_sni_records_untrusting_rustls_client_failure_on_healthz() {
    let harness = start_harness(TransparentConfig::default()).await;
    let client = Client::builder().no_proxy().build().unwrap();

    let tcp = TcpStream::connect(("127.0.0.1", harness.transparent_port))
        .await
        .unwrap();
    let server_name = ServerName::try_from("api.anthropic.com".to_owned()).unwrap();
    let tls_err = untrusting_tls_connector().connect(server_name, tcp).await;
    assert!(
        tls_err.is_err(),
        "expected empty RootCertStore handshake to fail"
    );

    let health = poll_healthz_until_failures(&client, harness.http_port, 1).await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["backend"], "claude");
    assert_eq!(health["tls_diagnostics"]["total_failures"], 1);

    let event = &health["tls_diagnostics"]["recent"][0];
    assert_eq!(event["host"], "api.anthropic.com");
    let category = event["category"].as_str().unwrap();
    assert!(
        matches!(category, "unknown_ca" | "certificate_unknown"),
        "unexpected category: {category}"
    );
    assert_eq!(health["tls_diagnostics"]["by_category"][category], 1);

    let _ = harness.shutdown.send(true);
}

#[tokio::test]
async fn ring_buffer_bounds_recent_at_32_and_excludes_all_canary_secrets() {
    let harness = start_harness(TransparentConfig::default()).await;
    let client = Client::builder().no_proxy().build().unwrap();

    // Send a request carrying canary secrets and ensure they never leak into diagnostics.
    let resp = client
        .post(format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            harness.http_port
        ))
        .bearer_auth("sk-canary-secret-123")
        .header("x-api-key", "sk-canary-secret-123")
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{"role": "user", "content": "prompt-canary-xyz"}]
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());

    let hosts = [
        TargetHost::OpenAi,
        TargetHost::Anthropic,
        TargetHost::Gemini,
    ];
    for idx in 0..40usize {
        let host = hosts[idx % hosts.len()];
        let err = if idx == 39 {
            io::Error::new(
                io::ErrorKind::ConnectionReset,
                "sk-canary-secret-123 prompt-canary-xyz -----BEGIN PRIVATE KEY-----",
            )
        } else {
            io::Error::new(
                io::ErrorKind::InvalidData,
                rustls::Error::AlertReceived(AlertDescription::UnknownCA),
            )
        };
        harness.diagnostics.record_failure(host, &err);
    }

    let raw_health = client
        .get(format!("http://127.0.0.1:{}/healthz", harness.http_port))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let snap_json = serde_json::to_string(&harness.diagnostics.snapshot()).unwrap();

    for canary in ["sk-canary-secret-123", "prompt-canary-xyz", "PRIVATE KEY"] {
        assert!(
            !raw_health.contains(canary),
            "canary leaked in /healthz: {canary}"
        );
        assert!(
            !snap_json.contains(canary),
            "canary leaked in snapshot: {canary}"
        );
    }

    let health: Value = serde_json::from_str(&raw_health).unwrap();
    let td = &health["tls_diagnostics"];
    assert_eq!(td["total_failures"], 40);
    let recent = td["recent"].as_array().unwrap();
    assert_eq!(recent.len(), MAX_RECENT_DIAGNOSTICS);

    let by_cat_sum: u64 = td["by_category"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_u64().unwrap())
        .sum();
    assert_eq!(by_cat_sum, 40);

    // Oldest 8 entries (indices 0..8) were dropped, so first retained is index 8 (Gemini)
    // and last retained is index 39 (OpenAi / other_tls_error).
    assert_eq!(recent[0]["host"], hosts[8 % hosts.len()].as_str());
    assert_eq!(recent[31]["host"], hosts[39 % hosts.len()].as_str());
    assert_eq!(recent[31]["category"], "other_tls_error");

    let _ = harness.shutdown.send(true);
}

#[tokio::test]
async fn handshake_eof_records_category_and_non_ai_passthrough_stays_silent() {
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    tokio::spawn(async move {
        for _ in 0..2 {
            if let Ok((mut sock, _)) = echo_listener.accept().await {
                let mut buf = [0u8; 256];
                if let Ok(n) = sock.read(&mut buf).await
                    && n > 0
                {
                    let _ = sock.write_all(&buf[..n]).await;
                    let _ = sock.flush().await;
                }
            }
        }
    });

    let config = TransparentConfig {
        passthrough_port: echo_addr.port(),
        allow_private_passthrough: true,
        read_timeout: Duration::from_secs(5),
        passthrough_connect_override: Some(echo_addr),
    };
    let harness = start_harness(config).await;
    let client = Client::builder().no_proxy().build().unwrap();

    // Non-AI CONNECT tunnel leaves diagnostics silent.
    let mut mitm_tunnel = TcpStream::connect(("127.0.0.1", harness.mitm_port))
        .await
        .unwrap();
    send_connect_and_read_200(&mut mitm_tunnel, &format!("127.0.0.1:{}", echo_addr.port())).await;
    mitm_tunnel.write_all(b"ping").await.unwrap();
    let mut pong = [0u8; 4];
    mitm_tunnel.read_exact(&mut pong).await.unwrap();
    assert_eq!(&pong, b"ping");
    drop(mitm_tunnel);

    // Non-AI transparent SNI passthrough leaves diagnostics silent.
    let non_ai_hello = build_raw_client_hello_for_test("example.invalid");
    let mut trans_tunnel = TcpStream::connect(("127.0.0.1", harness.transparent_port))
        .await
        .unwrap();
    trans_tunnel.write_all(&non_ai_hello).await.unwrap();
    trans_tunnel.flush().await.unwrap();
    let mut echoed = vec![0u8; non_ai_hello.len()];
    trans_tunnel.read_exact(&mut echoed).await.unwrap();
    assert_eq!(echoed, non_ai_hello);
    drop(trans_tunnel);

    tokio::time::sleep(Duration::from_millis(50)).await;
    let before: Value = client
        .get(format!("http://127.0.0.1:{}/healthz", harness.http_port))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["tls_diagnostics"]["total_failures"], 0);

    // Abrupt EOF after HTTP CONNECT 200 enters serve_tls_with_router and records handshake_eof.
    let mut eof_sock = TcpStream::connect(("127.0.0.1", harness.mitm_port))
        .await
        .unwrap();
    send_connect_and_read_200(&mut eof_sock, "api.openai.com:443").await;
    eof_sock.shutdown().await.unwrap();
    drop(eof_sock);

    let after = poll_healthz_until_failures(&client, harness.http_port, 1).await;
    assert_eq!(after["tls_diagnostics"]["total_failures"], 1);
    assert_eq!(after["tls_diagnostics"]["by_category"]["handshake_eof"], 1);
    assert_eq!(
        after["tls_diagnostics"]["recent"][0]["host"],
        "api.openai.com"
    );
    assert_eq!(
        after["tls_diagnostics"]["recent"][0]["category"],
        "handshake_eof"
    );

    let _ = harness.shutdown.send(true);
}
