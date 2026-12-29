use std::sync::{Arc, Mutex};

use reqwest::{Certificate, Client, Proxy};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

use subrun::backend::Backend;
use subrun::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, Usage};
use subrun::proxy::ca::CertificateAuthority;
use subrun::proxy::mitm::serve_mitm;
use subrun::proxy::router::build_router;

#[derive(Clone, Default)]
struct MockBackend {
    seen: Arc<Mutex<Vec<CanonicalRequest>>>,
}

impl MockBackend {
    fn last_request(&self) -> Option<CanonicalRequest> {
        self.seen.lock().ok()?.last().cloned()
    }
}

impl Backend for MockBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.seen.lock().unwrap().push(req);
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(CanonicalEvent::TextDelta("Hello ".to_owned())))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::TextDelta("subrun!".to_owned())))
                .await;
            let _ = tx
                .send(Ok(CanonicalEvent::Usage(Usage {
                    input_tokens: 12,
                    output_tokens: 4,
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

async fn start_proxy(backend: Arc<MockBackend>) -> (u16, u16, TempDir, Certificate, watch::Sender<bool>) {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let temp_dir = TempDir::new().unwrap();
    let ca = Arc::new(CertificateAuthority::generate().unwrap());
    let bundle = ca.write_bundle(temp_dir.path()).unwrap();
    let ca_bytes = std::fs::read(&bundle.ca_pem_path).unwrap();
    let reqwest_ca = Certificate::from_pem(&ca_bytes).unwrap();

    let router = build_router(backend, BackendId::Claude);
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mitm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    let mitm_port = mitm_listener.local_addr().unwrap().port();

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

    tokio::spawn(serve_mitm(mitm_listener, ca, router, shutdown_rx));

    (http_port, mitm_port, temp_dir, reqwest_ca, shutdown_tx)
}

#[tokio::test]
async fn tier1_plaintext_openai_and_anthropic_streaming_and_non_streaming() {
    let backend = Arc::new(MockBackend::default());
    let (http_port, _mitm_port, _td, _ca, shutdown) = start_proxy(Arc::clone(&backend)).await;
    let client = Client::builder().no_proxy().build().unwrap();

    let health: serde_json::Value = client
        .get(format!("http://127.0.0.1:{http_port}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["backend"], "claude");

    let openai_json: serde_json::Value = client
        .post(format!("http://127.0.0.1:{http_port}/v1/chat/completions"))
        .bearer_auth("sk-subrun-local")
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{"role": "user", "content": "Say hi"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openai_json["choices"][0]["message"]["content"], "Hello subrun!");
    assert_eq!(backend.last_request().unwrap().messages[0].content, "Say hi");

    let openai_sse = client
        .post(format!("http://127.0.0.1:{http_port}/v1/chat/completions"))
        .json(&json!({
            "model": "gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream hi"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(openai_sse.contains("\"content\":\"Hello \""));
    assert!(openai_sse.contains("\"content\":\"subrun!\""));
    assert!(openai_sse.contains("data: [DONE]"));

    let anthropic_json: serde_json::Value = client
        .post(format!("http://127.0.0.1:{http_port}/v1/messages"))
        .header("x-api-key", "sk-subrun-local")
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 128,
            "system": [{"type": "text", "text": "Be concise."}],
            "stream": false,
            "messages": [{"role": "user", "content": "Ping"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(anthropic_json["content"][0]["text"], "Hello subrun!");
    assert_eq!(
        backend.last_request().unwrap().system.as_deref(),
        Some("Be concise.")
    );

    let anthropic_sse = client
        .post(format!("http://127.0.0.1:{http_port}/v1/messages"))
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 128,
            "stream": true,
            "messages": [{"role": "user", "content": "Stream ping"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(anthropic_sse.contains("event: message_start"));
    assert!(anthropic_sse.contains("event: content_block_start"));
    assert!(anthropic_sse.contains("\"text\":\"Hello \""));
    assert!(anthropic_sse.contains("\"text\":\"subrun!\""));
    assert!(anthropic_sse.contains("event: content_block_stop"));
    assert!(anthropic_sse.contains("event: message_stop"));

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn tier2_mitm_intercepts_hardcoded_openai_and_anthropic_tls_endpoints() {
    let backend = Arc::new(MockBackend::default());
    let (_http_port, mitm_port, _td, reqwest_ca, shutdown) =
        start_proxy(Arc::clone(&backend)).await;

    let proxy = Proxy::https(format!("http://127.0.0.1:{mitm_port}")).unwrap();
    let client = Client::builder()
        .proxy(proxy)
        .add_root_certificate(reqwest_ca)
        .build()
        .unwrap();

    let openai_resp: serde_json::Value = client
        .post("https://api.openai.com/v1/chat/completions")
        .bearer_auth("sk-subrun-local")
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{"role": "user", "content": "Intercept OpenAI"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openai_resp["choices"][0]["message"]["content"], "Hello subrun!");
    assert_eq!(
        backend.last_request().unwrap().messages[0].content,
        "Intercept OpenAI"
    );

    let anthropic_sse = client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", "sk-subrun-local")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 128,
            "stream": true,
            "messages": [{"role": "user", "content": "Intercept Anthropic"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(anthropic_sse.contains("event: message_start"));
    assert!(anthropic_sse.contains("\"text\":\"subrun!\""));
    assert!(anthropic_sse.contains("event: message_stop"));

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn tier2_non_ai_host_tunnels_untouched_without_mitm() {
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = echo_listener.accept().await {
            let mut buf = [0u8; 64];
            if let Ok(n) = sock.read(&mut buf).await {
                let _ = sock.write_all(&buf[..n]).await;
            }
        }
    });

    let backend = Arc::new(MockBackend::default());
    let (_http_port, mitm_port, _td, _ca, shutdown) = start_proxy(backend).await;

    let mut proxy_conn = tokio::net::TcpStream::connect(("127.0.0.1", mitm_port))
        .await
        .unwrap();
    let req = format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n");
    proxy_conn.write_all(req.as_bytes()).await.unwrap();

    let mut hdr = [0u8; 128];
    let n = proxy_conn.read(&mut hdr).await.unwrap();
    let resp = String::from_utf8_lossy(&hdr[..n]);
    assert!(resp.starts_with("HTTP/1.1 200"), "unexpected response: {resp}");

    let payload = b"raw-non-ai-tunnel-bytes";
    proxy_conn.write_all(payload).await.unwrap();
    let mut echoed = vec![0u8; payload.len()];
    proxy_conn.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, payload);

    let _ = shutdown.send(true);
}
