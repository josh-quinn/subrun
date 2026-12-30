use std::collections::VecDeque;
use std::io::Cursor as StdCursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::{Certificate, Client, Proxy};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;

use subrun::backend::Backend;
use subrun::bridge::xml::{CLOSE_TAG, OPEN_TAG};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, Usage,
};
use subrun::proxy::ca::CertificateAuthority;
use subrun::proxy::diagnostics::TlsDiagnostics;
use subrun::proxy::mitm::{MitmConfig, serve_mitm, serve_mitm_with_config};
use subrun::proxy::router::build_router;
use subrun::proxy::transparent::{TransparentConfig, serve_transparent_with_config};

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

async fn start_proxy(
    backend: Arc<MockBackend>,
) -> (u16, u16, TempDir, Certificate, watch::Sender<bool>) {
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
    assert_eq!(
        openai_json["choices"][0]["message"]["content"],
        "Hello subrun!"
    );
    assert_eq!(
        backend.last_request().unwrap().messages[0].content,
        "Say hi"
    );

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
    assert_eq!(
        openai_resp["choices"][0]["message"]["content"],
        "Hello subrun!"
    );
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
    let ca = Arc::new(CertificateAuthority::generate().unwrap());
    let router = build_router(backend, BackendId::Claude);
    let mitm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mitm_port = mitm_listener.local_addr().unwrap().port();
    let (shutdown, shutdown_rx) = watch::channel(false);
    tokio::spawn(serve_mitm_with_config(
        mitm_listener,
        ca,
        router,
        shutdown_rx,
        Arc::new(TlsDiagnostics::default()),
        MitmConfig {
            allow_private_passthrough: true,
        },
    ));

    let mut proxy_conn = tokio::net::TcpStream::connect(("127.0.0.1", mitm_port))
        .await
        .unwrap();
    let req =
        format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n");
    proxy_conn.write_all(req.as_bytes()).await.unwrap();

    let mut hdr = [0u8; 128];
    let n = proxy_conn.read(&mut hdr).await.unwrap();
    let resp = String::from_utf8_lossy(&hdr[..n]);
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "unexpected response: {resp}"
    );

    let payload = b"raw-non-ai-tunnel-bytes";
    proxy_conn.write_all(payload).await.unwrap();
    let mut echoed = vec![0u8; payload.len()];
    proxy_conn.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, payload);

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn tier2_connect_rejects_loopback_and_private_ssrf_by_default() {
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    let backend = Arc::new(MockBackend::default());
    let (_http_port, mitm_port, _td, _ca, shutdown) = start_proxy(backend).await;

    let blocked_authorities = [
        format!("127.0.0.1:{echo_port}"),
        "[::1]:443".to_owned(),
        "169.254.169.254:80".to_owned(),
        "0.250.250.254:443".to_owned(),
        "10.0.0.1:443".to_owned(),
    ];

    for authority in blocked_authorities {
        let mut proxy_conn = tokio::net::TcpStream::connect(("127.0.0.1", mitm_port))
            .await
            .unwrap();
        let req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
        proxy_conn.write_all(req.as_bytes()).await.unwrap();

        let mut hdr = [0u8; 128];
        let n = proxy_conn.read(&mut hdr).await.unwrap();
        let resp = String::from_utf8_lossy(&hdr[..n]);
        assert!(
            resp.starts_with("HTTP/1.1 403 Forbidden"),
            "expected 403 Forbidden for {authority}, got: {resp}"
        );
    }

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn electron_origin_cors_allows_desktop_schemes_and_blocks_web_origins() {
    let backend = Arc::new(MockBackend::default());
    let (http_port, _mitm_port, _td, _ca, shutdown) = start_proxy(backend).await;
    let client = Client::builder().no_proxy().build().unwrap();

    // Preflight from vscode-file:// succeeds with echoed ACAO.
    let preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://127.0.0.1:{http_port}/v1/chat/completions"),
        )
        .header("Origin", "vscode-file://vscode-app")
        .header("Access-Control-Request-Method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("vscode-file://vscode-app")
    );

    // POST from app:// receives echoed ACAO.
    let post_ok = client
        .post(format!("http://127.0.0.1:{http_port}/v1/chat/completions"))
        .header("Origin", "app://obsidian.md")
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(post_ok.status(), reqwest::StatusCode::OK);
    assert_eq!(
        post_ok
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("app://obsidian.md")
    );

    // Arbitrary web origins never receive ACAO (prevents drive-by website access).
    let web_preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://127.0.0.1:{http_port}/v1/chat/completions"),
        )
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert!(
        web_preflight
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );

    // /healthz never emits CORS headers even for Electron origins.
    let health = client
        .get(format!("http://127.0.0.1:{http_port}/healthz"))
        .header("Origin", "vscode-file://vscode-app")
        .send()
        .await
        .unwrap();
    assert!(
        health
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );

    let _ = shutdown.send(true);
}

type ScriptedTurn = Vec<Result<CanonicalEvent, String>>;

#[derive(Clone, Default)]
struct ScriptedBackend {
    seen: Arc<Mutex<Vec<CanonicalRequest>>>,
    queue: Arc<Mutex<VecDeque<ScriptedTurn>>>,
}

impl ScriptedBackend {
    fn push_turn(&self, events: ScriptedTurn) {
        self.queue.lock().unwrap().push_back(events);
    }

    fn take_seen(&self) -> Vec<CanonicalRequest> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Backend for ScriptedBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.seen.lock().unwrap().push(req);
        let turn = self.queue.lock().unwrap().pop_front().unwrap_or_else(|| {
            vec![Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            })]
        });
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            for item in turn {
                let mapped = item.map_err(BackendError::Protocol);
                if tx.send(mapped).await.is_err() {
                    return;
                }
            }
        });
        Ok(rx)
    }
}

async fn start_scripted_proxy(
    backend: Arc<ScriptedBackend>,
) -> (u16, u16, TempDir, Certificate, watch::Sender<bool>) {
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

fn assert_no_xml_bridge_tags(text: &str) {
    assert!(
        !text.contains(OPEN_TAG) && !text.contains(CLOSE_TAG),
        "raw XML bridge tag leaked in output: {text}"
    );
}

fn parallel_tool_turn() -> Vec<Result<CanonicalEvent, String>> {
    vec![
        Ok(CanonicalEvent::ToolCallStart {
            index: 0,
            id: "call_wx".to_owned(),
            name: "get_weather".to_owned(),
        }),
        Ok(CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{\"city\":\"Dublin\"}".to_owned(),
        }),
        Ok(CanonicalEvent::ToolCallEnd { index: 0 }),
        Ok(CanonicalEvent::ToolCallStart {
            index: 1,
            id: "call_add".to_owned(),
            name: "add_numbers".to_owned(),
        }),
        Ok(CanonicalEvent::ToolCallDelta {
            index: 1,
            arguments_json: "{\"a\":2,\"b\":3}".to_owned(),
        }),
        Ok(CanonicalEvent::ToolCallEnd { index: 1 }),
        Ok(CanonicalEvent::Usage(Usage {
            input_tokens: 10,
            output_tokens: 8,
        })),
        Ok(CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse,
        }),
    ]
}

fn final_text_turn(text: &str) -> Vec<Result<CanonicalEvent, String>> {
    vec![
        Ok(CanonicalEvent::TextDelta(text.to_owned())),
        Ok(CanonicalEvent::Usage(Usage {
            input_tokens: 15,
            output_tokens: 6,
        })),
        Ok(CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn,
        }),
    ]
}

fn parse_openai_sse_tool_indices(sse: &str) -> (Vec<u64>, bool) {
    let mut indices = Vec::new();
    let mut saw_tool_calls_finish = false;
    for line in sse.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        if data == "[DONE]" {
            continue;
        }
        let val: Value = serde_json::from_str(data).unwrap();
        let choice = &val["choices"][0];
        if choice["finish_reason"] == "tool_calls" {
            saw_tool_calls_finish = true;
        }
        if let Some(tcs) = choice["delta"]["tool_calls"].as_array() {
            for tc in tcs {
                if tc.get("id").is_some() {
                    indices.push(tc["index"].as_u64().unwrap());
                }
            }
        }
    }
    (indices, saw_tool_calls_finish)
}

fn assert_valid_anthropic_tool_sse_order(sse: &str) {
    let mut events = Vec::new();
    let mut current_event = None;
    for line in sse.lines() {
        if let Some(ev) = line.strip_prefix("event: ") {
            current_event = Some(ev.to_owned());
        } else if let Some(data) = line.strip_prefix("data: ")
            && let Some(ev) = current_event.take()
        {
            events.push((ev, serde_json::from_str::<Value>(data).unwrap()));
        }
    }

    let mut started_blocks = Vec::new();
    let mut saw_input_delta = Vec::new();
    let mut stopped_blocks = Vec::new();
    let mut saw_tool_use_stop = false;

    for (ev, val) in &events {
        match ev.as_str() {
            "content_block_start" if val["content_block"]["type"] == "tool_use" => {
                started_blocks.push(val["index"].as_u64().unwrap());
            }
            "content_block_delta" if val["delta"]["type"] == "input_json_delta" => {
                saw_input_delta.push(val["index"].as_u64().unwrap());
            }
            "content_block_stop" => {
                stopped_blocks.push(val["index"].as_u64().unwrap());
            }
            "message_delta" if val["delta"]["stop_reason"] == "tool_use" => {
                saw_tool_use_stop = true;
            }
            _ => {}
        }
    }
    assert_eq!(started_blocks, vec![0, 1]);
    assert_eq!(saw_input_delta, vec![0, 1]);
    assert_eq!(stopped_blocks, vec![0, 1]);
    assert!(saw_tool_use_stop);

    // Ensure start -> delta -> stop order per index.
    for idx in [0u64, 1u64] {
        let start_pos = events
            .iter()
            .position(|(e, v)| e == "content_block_start" && v["index"] == idx)
            .unwrap();
        let delta_pos = events
            .iter()
            .position(|(e, v)| e == "content_block_delta" && v["index"] == idx)
            .unwrap();
        let stop_pos = events
            .iter()
            .position(|(e, v)| e == "content_block_stop" && v["index"] == idx)
            .unwrap();
        assert!(start_pos < delta_pos && delta_pos < stop_pos);
    }
}

fn openai_tools_payload() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "get_weather",
                "parameters": { "type": "object", "properties": { "city": { "type": "string" } } }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "add_numbers",
                "parameters": { "type": "object", "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } } }
            }
        }
    ])
}

fn anthropic_tools_payload() -> Value {
    json!([
        {
            "name": "get_weather",
            "input_schema": { "type": "object", "properties": { "city": { "type": "string" } } }
        },
        {
            "name": "add_numbers",
            "input_schema": { "type": "object", "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } } }
        }
    ])
}

#[tokio::test]
async fn tier1_and_tier2_openai_two_turn_parallel_tool_loops_stream_and_json() {
    let backend = Arc::new(ScriptedBackend::default());
    let (http_port, mitm_port, _td, reqwest_ca, shutdown) =
        start_scripted_proxy(Arc::clone(&backend)).await;

    let http_client = Client::builder().no_proxy().build().unwrap();
    let mitm_client = Client::builder()
        .proxy(Proxy::https(format!("http://127.0.0.1:{mitm_port}")).unwrap())
        .add_root_certificate(reqwest_ca)
        .build()
        .unwrap();

    for (label, client, url) in [
        (
            "tier1",
            &http_client,
            format!("http://127.0.0.1:{http_port}/v1/chat/completions"),
        ),
        (
            "tier2",
            &mitm_client,
            "https://api.openai.com/v1/chat/completions".to_owned(),
        ),
    ] {
        // Non-streaming 2-turn loop
        backend.push_turn(parallel_tool_turn());
        backend.push_turn(final_text_turn("Dublin is 14C and 2+3=5."));
        let t1_raw = client
            .post(&url)
            .bearer_auth("sk-subrun-local")
            .json(&json!({
                "model": "gpt-4o",
                "stream": false,
                "tools": openai_tools_payload(),
                "messages": [{ "role": "user", "content": "Weather in Dublin and 2+3?" }]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_xml_bridge_tags(&t1_raw);
        let t1: Value = serde_json::from_str(&t1_raw).unwrap();
        assert_eq!(t1["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(
            t1["choices"][0]["message"]["tool_calls"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let t2: Value = client
            .post(&url)
            .bearer_auth("sk-subrun-local")
            .json(&json!({
                "model": "gpt-4o",
                "stream": false,
                "tools": openai_tools_payload(),
                "messages": [
                    { "role": "user", "content": "Weather in Dublin and 2+3?" },
                    t1["choices"][0]["message"].clone(),
                    { "role": "tool", "tool_call_id": "call_wx", "content": "14C" },
                    { "role": "tool", "tool_call_id": "call_add", "content": "5" }
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            t2["choices"][0]["message"]["content"], "Dublin is 14C and 2+3=5.",
            "{label} non-streaming turn 2 failed"
        );
        let seen = backend.take_seen();
        assert_eq!(
            seen[1].messages[2]
                .tool_result
                .as_ref()
                .unwrap()
                .tool_call_id,
            "call_wx"
        );

        // Streaming 2-turn loop
        backend.push_turn(parallel_tool_turn());
        backend.push_turn(final_text_turn("Streamed: 14C and 5."));
        let sse1 = client
            .post(&url)
            .bearer_auth("sk-subrun-local")
            .json(&json!({
                "model": "gpt-4o",
                "stream": true,
                "tools": openai_tools_payload(),
                "messages": [{ "role": "user", "content": "Weather and sum?" }]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_xml_bridge_tags(&sse1);
        let (indices, saw_finish) = parse_openai_sse_tool_indices(&sse1);
        assert_eq!(indices, vec![0, 1], "{label} parallel indices mismatch");
        assert!(saw_finish, "{label} missing finish_reason: tool_calls");
        assert!(sse1.contains("data: [DONE]"));

        let sse2 = client
            .post(&url)
            .bearer_auth("sk-subrun-local")
            .json(&json!({
                "model": "gpt-4o",
                "stream": true,
                "tools": openai_tools_payload(),
                "messages": [
                    { "role": "user", "content": "Weather and sum?" },
                    {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [
                            { "id": "call_wx", "type": "function", "function": { "name": "get_weather", "arguments": "{\"city\":\"Dublin\"}" } },
                            { "id": "call_add", "type": "function", "function": { "name": "add_numbers", "arguments": "{\"a\":2,\"b\":3}" } }
                        ]
                    },
                    { "role": "tool", "tool_call_id": "call_wx", "content": "14C" },
                    { "role": "tool", "tool_call_id": "call_add", "content": "5" }
                ]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_xml_bridge_tags(&sse2);
        assert!(sse2.contains("Streamed: 14C and 5."));
        assert!(sse2.contains("data: [DONE]"));
        backend.take_seen();
    }

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn tier1_and_tier2_anthropic_two_turn_tool_loops_stream_and_json() {
    let backend = Arc::new(ScriptedBackend::default());
    let (http_port, mitm_port, _td, reqwest_ca, shutdown) =
        start_scripted_proxy(Arc::clone(&backend)).await;

    let http_client = Client::builder().no_proxy().build().unwrap();
    let mitm_client = Client::builder()
        .proxy(Proxy::https(format!("http://127.0.0.1:{mitm_port}")).unwrap())
        .add_root_certificate(reqwest_ca)
        .build()
        .unwrap();

    for (label, client, url) in [
        (
            "tier1",
            &http_client,
            format!("http://127.0.0.1:{http_port}/v1/messages"),
        ),
        (
            "tier2",
            &mitm_client,
            "https://api.anthropic.com/v1/messages".to_owned(),
        ),
    ] {
        // Non-streaming 2-turn loop
        backend.push_turn(parallel_tool_turn());
        backend.push_turn(final_text_turn("Anthropic: 14C and 5."));
        let t1_raw = client
            .post(&url)
            .header("x-api-key", "sk-subrun-local")
            .json(&json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 256,
                "stream": false,
                "tools": anthropic_tools_payload(),
                "messages": [{ "role": "user", "content": "Weather and sum?" }]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_xml_bridge_tags(&t1_raw);
        let t1: Value = serde_json::from_str(&t1_raw).unwrap();
        assert_eq!(
            t1["stop_reason"], "tool_use",
            "{label} stop_reason mismatch"
        );
        assert_eq!(t1["content"].as_array().unwrap().len(), 2);

        let t2: Value = client
            .post(&url)
            .header("x-api-key", "sk-subrun-local")
            .json(&json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 256,
                "stream": false,
                "tools": anthropic_tools_payload(),
                "messages": [
                    { "role": "user", "content": "Weather and sum?" },
                    { "role": "assistant", "content": t1["content"].clone() },
                    {
                        "role": "user",
                        "content": [
                            { "type": "tool_result", "tool_use_id": "call_wx", "content": "14C" },
                            { "type": "tool_result", "tool_use_id": "call_add", "content": "5" }
                        ]
                    }
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(t2["content"][0]["text"], "Anthropic: 14C and 5.");

        // Streaming 2-turn loop
        backend.push_turn(parallel_tool_turn());
        backend.push_turn(final_text_turn("Anthropic stream ok."));
        let sse1 = client
            .post(&url)
            .header("x-api-key", "sk-subrun-local")
            .json(&json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 256,
                "stream": true,
                "tools": anthropic_tools_payload(),
                "messages": [{ "role": "user", "content": "Weather and sum?" }]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_xml_bridge_tags(&sse1);
        assert_valid_anthropic_tool_sse_order(&sse1);

        let sse2 = client
            .post(&url)
            .header("x-api-key", "sk-subrun-local")
            .json(&json!({
                "model": "claude-sonnet-4-5",
                "max_tokens": 256,
                "stream": true,
                "tools": anthropic_tools_payload(),
                "messages": [
                    { "role": "user", "content": "Weather and sum?" },
                    {
                        "role": "assistant",
                        "content": [
                            { "type": "tool_use", "id": "call_wx", "name": "get_weather", "input": { "city": "Dublin" } },
                            { "type": "tool_use", "id": "call_add", "name": "add_numbers", "input": { "a": 2, "b": 3 } }
                        ]
                    },
                    {
                        "role": "user",
                        "content": [
                            { "type": "tool_result", "tool_use_id": "call_wx", "content": "14C" },
                            { "type": "tool_result", "tool_use_id": "call_add", "content": "5" }
                        ]
                    }
                ]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_xml_bridge_tags(&sse2);
        assert!(sse2.contains("Anthropic stream ok."));
        assert!(sse2.contains("event: message_stop"));
    }

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn structured_json_strips_fences_and_handles_eof_pre_tool_and_mid_stream_error() {
    let backend = Arc::new(ScriptedBackend::default());
    let (http_port, _mitm_port, _td, _ca, shutdown) =
        start_scripted_proxy(Arc::clone(&backend)).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let openai_url = format!("http://127.0.0.1:{http_port}/v1/chat/completions");
    let anthropic_url = format!("http://127.0.0.1:{http_port}/v1/messages");

    // 1. OpenAI non-streaming json_object strips fences.
    backend.push_turn(final_text_turn(
        "```json\n{\"city\":\"Dublin\",\"ok\":true}\n```",
    ));
    let oai_obj: Value = client
        .post(&openai_url)
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "response_format": { "type": "json_object" },
            "messages": [{ "role": "user", "content": "Return JSON" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let parsed_obj: Value = serde_json::from_str(
        oai_obj["choices"][0]["message"]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_obj, json!({ "city": "Dublin", "ok": true }));

    // 2. OpenAI streaming json_schema splits fence across chunks and strips cleanly.
    backend.push_turn(vec![
        Ok(CanonicalEvent::TextDelta("```json\n{\"city\":".to_owned())),
        Ok(CanonicalEvent::TextDelta(
            "\"Cork\",\"temp\":13}\n```".to_owned(),
        )),
        Ok(CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn,
        }),
    ]);
    let oai_sse = client
        .post(&openai_url)
        .json(&json!({
            "model": "gpt-4o",
            "stream": true,
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "wx",
                    "strict": true,
                    "schema": { "type": "object", "required": ["city", "temp"] }
                }
            },
            "messages": [{ "role": "user", "content": "Weather JSON" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let mut joined = String::new();
    for line in oai_sse.lines() {
        if let Some(data) = line.strip_prefix("data: ")
            && data != "[DONE]"
        {
            let val: Value = serde_json::from_str(data).unwrap();
            if let Some(c) = val["choices"][0]["delta"]["content"].as_str() {
                joined.push_str(c);
            }
        }
    }
    assert_eq!(
        serde_json::from_str::<Value>(&joined).unwrap(),
        json!({ "city": "Cork", "temp": 13 })
    );

    // 3. Anthropic non-streaming & streaming output_config.format strip fences.
    backend.push_turn(final_text_turn("```json\n{\"ok\":true}\n```"));
    let ant_json: Value = client
        .post(&anthropic_url)
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 128,
            "stream": false,
            "output_config": { "format": { "type": "json_schema", "schema": { "type": "object", "required": ["ok"] } } },
            "messages": [{ "role": "user", "content": "Return ok" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(ant_json["content"][0]["text"].as_str().unwrap()).unwrap(),
        json!({ "ok": true })
    );

    // 4. EOF without Done still flushes normalized JSON.
    backend.push_turn(vec![Ok(CanonicalEvent::TextDelta(
        "```json\n{\"eof\":true}\n```".to_owned(),
    ))]);
    let eof_sse = client
        .post(&anthropic_url)
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 128,
            "stream": true,
            "output_config": { "format": { "type": "json_object" } },
            "messages": [{ "role": "user", "content": "EOF flush" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(eof_sse.contains("{\\\"eof\\\":true}"));
    assert!(!eof_sse.contains("```"));

    // 5. Text buffered before ToolCallStart is normalized and flushed before the tool call.
    backend.push_turn(vec![
        Ok(CanonicalEvent::TextDelta(
            "```json\n{\"step\":1}\n```".to_owned(),
        )),
        Ok(CanonicalEvent::ToolCallStart {
            index: 0,
            id: "call_1".to_owned(),
            name: "ping".to_owned(),
        }),
        Ok(CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{}".to_owned(),
        }),
        Ok(CanonicalEvent::ToolCallEnd { index: 0 }),
        Ok(CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse,
        }),
    ]);
    let pre_tool_sse = client
        .post(&openai_url)
        .json(&json!({
            "model": "gpt-4o",
            "stream": true,
            "response_format": { "type": "json_object" },
            "messages": [{ "role": "user", "content": "Pre-tool flush" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let text_pos = pre_tool_sse.find("{\\\"step\\\":1}").unwrap();
    let tool_pos = pre_tool_sse.find("\"tool_calls\"").unwrap();
    assert!(text_pos < tool_pos);
    assert!(!pre_tool_sse.contains("```"));

    // 6. Mid-stream error discards buffered partial text instead of flushing it with the error.
    backend.push_turn(vec![
        Ok(CanonicalEvent::TextDelta(
            "```json\n{\"partial\":".to_owned(),
        )),
        Err("boom".to_owned()),
    ]);
    let err_sse = client
        .post(&openai_url)
        .json(&json!({
            "model": "gpt-4o",
            "stream": true,
            "response_format": { "type": "json_object" },
            "messages": [{ "role": "user", "content": "Mid-stream error" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(err_sse.contains("boom"));
    assert!(!err_sse.contains("partial"));

    let _ = shutdown.send(true);
}

async fn start_transparent_proxy(
    backend: Arc<ScriptedBackend>,
    config: TransparentConfig,
) -> (u16, Arc<ClientConfig>, watch::Sender<bool>) {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let ca = Arc::new(CertificateAuthority::generate().unwrap());
    let mut roots = RootCertStore::empty();
    let mut pem_reader = StdCursor::new(ca.ca_cert_pem().as_bytes());
    let certs: Vec<_> = rustls_pemfile_certs(&mut pem_reader);
    for cert in certs {
        roots.add(cert).unwrap();
    }

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();

    let router = build_router(backend, BackendId::Claude);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(serve_transparent_with_config(
        listener,
        ca,
        router,
        shutdown_rx,
        config,
    ));

    (port, Arc::new(client_cfg), shutdown_tx)
}

fn rustls_pemfile_certs(
    reader: &mut StdCursor<&[u8]>,
) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    CertificateDer::pem_reader_iter(reader)
        .map(|r| r.unwrap())
        .collect()
}

async fn send_raw_tls_post(
    port: u16,
    client_cfg: Arc<ClientConfig>,
    sni_host: &str,
    path: &str,
    body: &str,
) -> String {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let connector = TlsConnector::from(client_cfg);
    let server_name = ServerName::try_from(sni_host.to_owned()).unwrap();
    let mut tls = connector.connect(server_name, tcp).await.unwrap();

    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {sni_host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    tls.flush().await.unwrap();

    let mut raw = Vec::new();
    tls.read_to_end(&mut raw).await.unwrap();
    String::from_utf8(raw).unwrap()
}

#[tokio::test]
async fn transparent_sni_intercepts_openai_tool_stream_and_anthropic_stream_without_connect() {
    let backend = Arc::new(ScriptedBackend::default());
    let (port, client_cfg, shutdown) =
        start_transparent_proxy(Arc::clone(&backend), TransparentConfig::default()).await;

    backend.push_turn(parallel_tool_turn());
    let openai_body = json!({
        "model": "gpt-4o",
        "stream": true,
        "tools": openai_tools_payload(),
        "messages": [{ "role": "user", "content": "Weather and sum via transparent SNI?" }]
    })
    .to_string();
    let openai_raw = send_raw_tls_post(
        port,
        Arc::clone(&client_cfg),
        "api.openai.com",
        "/v1/chat/completions",
        &openai_body,
    )
    .await;
    assert!(
        openai_raw.starts_with("HTTP/1.1 200 OK"),
        "unexpected OpenAI response: {openai_raw}"
    );
    let openai_sse = openai_raw.split("\r\n\r\n").nth(1).unwrap();
    assert_no_xml_bridge_tags(openai_sse);
    assert!(openai_sse.contains("\"tool_calls\""));
    assert!(openai_sse.contains("\"finish_reason\":\"tool_calls\""));
    assert!(openai_sse.contains("data: [DONE]"));

    backend.push_turn(final_text_turn("Transparent Anthropic OK."));
    let anthropic_body = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 128,
        "stream": true,
        "messages": [{ "role": "user", "content": "Stream Anthropic via transparent SNI" }]
    })
    .to_string();
    let anthropic_raw = send_raw_tls_post(
        port,
        client_cfg,
        "api.anthropic.com",
        "/v1/messages",
        &anthropic_body,
    )
    .await;
    assert!(
        anthropic_raw.starts_with("HTTP/1.1 200 OK"),
        "unexpected Anthropic response: {anthropic_raw}"
    );
    let anthropic_sse = anthropic_raw.split("\r\n\r\n").nth(1).unwrap();
    assert!(anthropic_sse.contains("event: message_start"));
    assert!(anthropic_sse.contains("event: content_block_delta"));
    assert!(anthropic_sse.contains("Transparent Anthropic OK."));
    assert!(anthropic_sse.contains("event: message_stop"));

    let _ = shutdown.send(true);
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
async fn transparent_sni_non_ai_passthrough_replays_raw_client_hello_verbatim() {
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    let expected_hello = build_raw_client_hello_for_test("example.invalid");
    let expected_len = expected_hello.len();

    let upstream_task = tokio::spawn(async move {
        let (mut sock, _) = upstream_listener.accept().await.unwrap();
        let mut received = vec![0u8; expected_len];
        sock.read_exact(&mut received).await.unwrap();
        sock.write_all(b"RAW-UPSTREAM-MARKER").await.unwrap();
        sock.flush().await.unwrap();
        received
    });

    let backend = Arc::new(ScriptedBackend::default());
    let config = TransparentConfig {
        passthrough_port: upstream_addr.port(),
        allow_private_passthrough: true,
        read_timeout: Duration::from_secs(5),
        passthrough_connect_override: Some(upstream_addr),
    };
    let (port, _client_cfg, shutdown) = start_transparent_proxy(backend, config).await;

    let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    client.write_all(&expected_hello).await.unwrap();
    client.flush().await.unwrap();

    let mut marker = [0u8; 19];
    client.read_exact(&mut marker).await.unwrap();
    assert_eq!(&marker, b"RAW-UPSTREAM-MARKER");

    let upstream_seen = upstream_task.await.unwrap();
    assert_eq!(upstream_seen, expected_hello);

    let _ = shutdown.send(true);
}

#[tokio::test]
async fn transparent_sni_default_blocks_loopback_passthrough_target() {
    let trap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_port = trap_listener.local_addr().unwrap().port();
    let trap_hit = Arc::new(AtomicBool::new(false));
    let trap_hit_clone = Arc::clone(&trap_hit);
    let trap_task = tokio::spawn(async move {
        if tokio::time::timeout(Duration::from_millis(300), trap_listener.accept())
            .await
            .is_ok()
        {
            trap_hit_clone.store(true, Ordering::SeqCst);
        }
    });

    let backend = Arc::new(ScriptedBackend::default());
    let config = TransparentConfig {
        passthrough_port: trap_port,
        allow_private_passthrough: false,
        read_timeout: Duration::from_secs(5),
        passthrough_connect_override: None,
    };
    let (port, _client_cfg, shutdown) = start_transparent_proxy(backend, config).await;

    let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let loopback_hello = build_raw_client_hello_for_test("127.0.0.1");
    client.write_all(&loopback_hello).await.unwrap();
    client.flush().await.unwrap();

    let mut buf = [0u8; 64];
    let n = client.read(&mut buf).await.unwrap();
    assert_eq!(
        n, 0,
        "expected blocked loopback passthrough to close cleanly"
    );

    trap_task.await.unwrap();
    assert!(
        !trap_hit.load(Ordering::SeqCst),
        "transparent passthrough must not connect to loopback target"
    );

    let _ = shutdown.send(true);
}
