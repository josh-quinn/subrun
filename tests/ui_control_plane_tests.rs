use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::to_bytes;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use rustls::AlertDescription;
use serde_json::{Value, json};
use subrun::backend::pool::{PoolConfig, PoolMember, PooledBackend};
use subrun::backend::{AnyBackend, Backend};
use subrun::config::{
    BackendQuotaConfig, QuotaWindowConfig, SubrunConfig, VscodeLmConfig, save_config_atomic,
};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, StopReason, TargetHost,
    ToolBridgeMode, Usage,
};
use subrun::proxy::diagnostics::TlsDiagnostics;
use subrun::proxy::router::build_router_with_telemetry;
use subrun::telemetry::{ControlPlaneEvent, TelemetryHub};
use subrun::ui::{
    ListenerSummary, UiState, build_ui_router, generate_session_token, parse_loopback_socket_addr,
    spawn_tls_telemetry_forwarder,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tower::ServiceExt;

#[derive(Clone)]
struct MockBackend {
    id: BackendId,
    hits: Arc<AtomicUsize>,
    reply: String,
    emit_tool: bool,
}

impl Backend for MockBackend {
    async fn complete(
        &self,
        _req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel(16);
        let reply = self.reply.clone();
        let emit_tool = self.emit_tool;
        tokio::spawn(async move {
            if emit_tool {
                let _ = tx
                    .send(Ok(CanonicalEvent::ToolCallStart {
                        index: 0,
                        id: "call_ui_1".to_owned(),
                        name: "lookup_weather".to_owned(),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(CanonicalEvent::ToolCallDelta {
                        index: 0,
                        arguments_json: "{\"city\":\"Dublin\"}".to_owned(),
                    }))
                    .await;
                let _ = tx.send(Ok(CanonicalEvent::ToolCallEnd { index: 0 })).await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Usage(Usage {
                        input_tokens: 12,
                        output_tokens: 8,
                    })))
                    .await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Done {
                        stop_reason: StopReason::ToolUse,
                    }))
                    .await;
            } else {
                let _ = tx.send(Ok(CanonicalEvent::TextDelta(reply))).await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Usage(Usage {
                        input_tokens: 7,
                        output_tokens: 5,
                    })))
                    .await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Done {
                        stop_reason: StopReason::EndTurn,
                    }))
                    .await;
            }
        });
        let _ = self.id;
        Ok(rx)
    }
}

fn make_ui_state(
    temp: &TempDir,
    vscode_lm_url: String,
    vscode_lm_token: Option<String>,
) -> (UiState, Arc<TelemetryHub>, Arc<TlsDiagnostics>) {
    let mut quotas = BTreeMap::new();
    quotas.insert(
        BackendId::Claude,
        BackendQuotaConfig {
            window_5h: Some(QuotaWindowConfig {
                limit_requests: 100,
                limit_tokens: 50_000,
            }),
            window_7d: Some(QuotaWindowConfig {
                limit_requests: 1_000,
                limit_tokens: 500_000,
            }),
        },
    );
    let pool = PooledBackend::new(
        vec![
            PoolMember {
                id: BackendId::Claude,
                backend: Arc::new(
                    AnyBackend::new(
                        BackendId::Claude,
                        vscode_lm_url.clone(),
                        ToolBridgeMode::Auto,
                    )
                    .unwrap(),
                ),
            },
            PoolMember {
                id: BackendId::Copilot,
                backend: Arc::new(
                    AnyBackend::new(
                        BackendId::Copilot,
                        vscode_lm_url.clone(),
                        ToolBridgeMode::Auto,
                    )
                    .unwrap(),
                ),
            },
        ],
        PoolConfig {
            quotas,
            ..PoolConfig::default()
        },
    );

    let telemetry = Arc::new(TelemetryHub::new());
    let diagnostics = Arc::new(TlsDiagnostics::default());
    let state = UiState {
        backend: Arc::new(AnyBackend::Pool(Box::new(pool))),
        primary_backend: BackendId::Claude,
        diagnostics: Arc::clone(&diagnostics),
        telemetry: Arc::clone(&telemetry),
        listeners: ListenerSummary {
            http_port: 8787,
            mitm_port: 8788,
            transparent_addr: None,
            unix_bind: None,
            ui_addr: "127.0.0.1:8789".to_owned(),
        },
        config_path: temp.path().join("config.json"),
        vscode_lm_url,
        vscode_lm_token,
        session_token: generate_session_token(),
    };
    (state, telemetry, diagnostics)
}

#[test]
fn parse_loopback_socket_addr_accepts_loopback_and_rejects_wildcard_or_lan() {
    assert_eq!(
        parse_loopback_socket_addr("127.0.0.1:8789").unwrap().port(),
        8789
    );
    assert_eq!(
        parse_loopback_socket_addr("[::1]:8790").unwrap().port(),
        8790
    );
    assert_eq!(
        parse_loopback_socket_addr("localhost:8791").unwrap().port(),
        8791
    );

    for bad in [
        "0.0.0.0:8789",
        "[::]:8789",
        "192.168.1.50:8789",
        "10.0.0.2:8789",
        "example.com:8789",
        "not-an-addr",
    ] {
        assert!(
            parse_loopback_socket_addr(bad).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
}

#[tokio::test]
async fn ui_auth_csrf_headers_and_proxy_isolation_are_enforced() {
    let temp = TempDir::new().unwrap();
    let (state, telemetry, diagnostics) = make_ui_state(
        &temp,
        "http://127.0.0.1:4000/v1/chat/completions".to_owned(),
        None,
    );
    let token = state.session_token.clone();
    assert_eq!(token.len(), 64);
    let ui_router = build_ui_router(state.clone());

    // Dashboard HTML loads on `/` with strict security headers.
    let home = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(home.status(), StatusCode::OK);
    assert_eq!(home.headers().get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    assert_eq!(
        home.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert!(home.headers().contains_key(header::CONTENT_SECURITY_POLICY));

    // Unauthenticated API calls get 401.
    let unauth = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ui/state")
                .header(header::HOST, "127.0.0.1:8789")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Non-loopback Host header (DNS rebinding) gets 403 even with valid token.
    let rebind = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ui/state")
                .header(header::HOST, "attacker.example:8789")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rebind.status(), StatusCode::FORBIDDEN);

    // Cross-origin POST mutation gets 403 even with valid token.
    let csrf = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/ui/pool/pin")
                .header(header::HOST, "127.0.0.1:8789")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"backend":"claude"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf.status(), StatusCode::FORBIDDEN);

    // Untrusted proxy router NEVER exposes `/api/ui/state` or `/`.
    let proxy_router = build_router_with_telemetry(
        Arc::clone(&state.backend),
        BackendId::Claude,
        Some(diagnostics),
        Some(telemetry),
    );
    let leak_check = proxy_router
        .oneshot(
            Request::builder()
                .uri("/api/ui/state")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(leak_check.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn proxy_telemetry_inspector_emits_metadata_only_and_never_leaks_prompts() {
    let canary_prompt = "TOP_SECRET_PROMPT_CANARY_991122";
    let canary_reply = "TOP_SECRET_REPLY_CANARY_884433";
    let backend = Arc::new(MockBackend {
        id: BackendId::Claude,
        hits: Arc::new(AtomicUsize::new(0)),
        reply: canary_reply.to_owned(),
        emit_tool: true,
    });
    let telemetry = Arc::new(TelemetryHub::new());
    let mut rx = telemetry.subscribe();
    let proxy = build_router_with_telemetry(
        backend,
        BackendId::Claude,
        None,
        Some(Arc::clone(&telemetry)),
    );

    let body = json!({
        "model": "gpt-4o",
        "stream": true,
        "messages": [{"role": "user", "content": canary_prompt}]
    });
    let resp = proxy
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();

    let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev1, ControlPlaneEvent::RequestStarted { .. }));

    let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let serialized = serde_json::to_string(&ev2).unwrap();
    assert!(!serialized.contains(canary_prompt));
    assert!(!serialized.contains(canary_reply));
    assert!(serialized.contains("lookup_weather"));
    assert!(serialized.contains("tool_use"));

    let snap = telemetry.snapshot();
    assert_eq!(snap.total_requests, 1);
    assert_eq!(snap.active_requests, 0);
    assert_eq!(snap.total_input_tokens, 12);
    assert_eq!(snap.total_output_tokens, 8);
    assert_eq!(snap.recent.len(), 1);
    assert_eq!(snap.recent[0].tool_names, vec!["lookup_weather"]);
}

#[tokio::test]
async fn pool_pin_and_drain_alter_live_routing_and_tls_events_stream() {
    let claude_hits = Arc::new(AtomicUsize::new(0));
    let copilot_hits = Arc::new(AtomicUsize::new(0));

    let pool = PooledBackend::new(
        vec![
            PoolMember {
                id: BackendId::Claude,
                backend: Arc::new(MockBackend {
                    id: BackendId::Claude,
                    hits: Arc::clone(&claude_hits),
                    reply: "from-claude".to_owned(),
                    emit_tool: false,
                }),
            },
            PoolMember {
                id: BackendId::Copilot,
                backend: Arc::new(MockBackend {
                    id: BackendId::Copilot,
                    hits: Arc::clone(&copilot_hits),
                    reply: "from-copilot".to_owned(),
                    emit_tool: false,
                }),
            },
        ],
        PoolConfig::default(),
    );

    // Pin copilot -> request routes to copilot instead of primary claude.
    let snap = pool.set_pinned_backend(Some(BackendId::Copilot)).unwrap();
    assert_eq!(snap.pinned_backend, Some(BackendId::Copilot));
    let req = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![subrun::domain::CanonicalMessage::text(
            subrun::domain::CanonicalRole::User,
            "hi",
        )],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: subrun::domain::ToolChoice::Auto,
        output_format: subrun::domain::OutputFormat::Text,
    };
    let mut rx = pool.complete(req.clone()).await.unwrap();
    while rx.recv().await.is_some() {}
    assert_eq!(copilot_hits.load(Ordering::SeqCst), 1);
    assert_eq!(claude_hits.load(Ordering::SeqCst), 0);

    // Drain copilot -> clears pin and falls back to claude.
    let snap2 = pool.set_backend_drained(BackendId::Copilot, true).unwrap();
    assert_eq!(snap2.pinned_backend, None);
    assert!(snap2.members[1].drained);
    let mut rx2 = pool.complete(req).await.unwrap();
    while rx2.recv().await.is_some() {}
    assert_eq!(claude_hits.load(Ordering::SeqCst), 1);

    // TLS diagnostics failure forwards into TelemetryHub.
    let diagnostics = Arc::new(TlsDiagnostics::default());
    let telemetry = Arc::new(TelemetryHub::new());
    let mut sub = telemetry.subscribe();
    let (tx_shut, rx_shut) = watch::channel(false);
    let fwd = spawn_tls_telemetry_forwarder(Arc::clone(&diagnostics), telemetry, rx_shut);
    tokio::task::yield_now().await;

    let io_err = io::Error::other(rustls::Error::AlertReceived(AlertDescription::UnknownCA));
    diagnostics.record_failure(TargetHost::OpenAi, &io_err);
    let ev = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, ControlPlaneEvent::TlsFailure(_)));
    let _ = tx_shut.send(true);
    let _ = fwd.await;
}

#[tokio::test]
async fn ui_config_editor_masks_token_validates_loopback_and_pings_vscode_lm() {
    // Mock loopback VS Code LM bridge server for live ping verification.
    let mock_token = "vscode-secret-token-7788";
    let mock_app = Router::new().route(
        "/v1/models",
        get({
            let expected = format!("Bearer {mock_token}");
            move |headers: axum::http::HeaderMap| {
                let expected = expected.clone();
                async move {
                    let ok = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        == Some(expected.as_str());
                    if ok {
                        (
                            StatusCode::OK,
                            Json(json!({ "object": "list", "data": [{ "id": "gpt-4o-mini" }] })),
                        )
                    } else {
                        (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauth" })))
                    }
                }
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let temp = TempDir::new().unwrap();
    let cfg_path = temp.path().join("config.json");
    let initial_cfg = SubrunConfig {
        pool: vec![BackendId::Claude, BackendId::Copilot],
        vscode_lm: VscodeLmConfig {
            url: Some(format!("http://{mock_addr}/v1/chat/completions")),
            token: Some(mock_token.to_owned()),
        },
        ..SubrunConfig::default()
    };
    save_config_atomic(&cfg_path, &initial_cfg).unwrap();

    let (state, _, _) = make_ui_state(
        &temp,
        format!("http://{mock_addr}/v1/chat/completions"),
        Some(mock_token.to_owned()),
    );
    let token = state.session_token.clone();
    let ui_router = build_ui_router(state);

    // GET /api/ui/config never leaks the raw vscode_lm.token.
    let get_resp = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ui/config")
                .header(header::HOST, "127.0.0.1:8789")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_body = String::from_utf8(
        to_bytes(get_resp.into_body(), 256 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!get_body.contains(mock_token));
    let get_json: Value = serde_json::from_str(&get_body).unwrap();
    assert_eq!(get_json["vscode_lm"]["token_configured"], true);

    // PUT /api/ui/config rejects non-loopback vscode_lm.url with 400.
    let bad_put = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/ui/config")
                .header(header::HOST, "127.0.0.1:8789")
                .header(header::ORIGIN, "http://127.0.0.1:8789")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "pool": ["claude"],
                        "sticky_ttl_secs": 300,
                        "default_cooldown_secs": 60,
                        "quotas": {},
                        "aliases": {},
                        "vscode_lm": { "url": "https://evil.example/v1/chat/completions" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_put.status(), StatusCode::BAD_REQUEST);

    // Valid PUT preserves masked token when omitted and saves atomically.
    let good_put = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/ui/config")
                .header(header::HOST, "127.0.0.1:8789")
                .header(header::ORIGIN, "http://127.0.0.1:8789")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "pool": ["claude", "copilot"],
                        "sticky_ttl_secs": 600,
                        "default_cooldown_secs": 90,
                        "quotas": {},
                        "aliases": {
                            "fast": { "backend": "copilot", "model": "gpt-4o-mini" }
                        },
                        "vscode_lm": { "url": format!("http://{mock_addr}/v1/chat/completions") }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(good_put.status(), StatusCode::OK);
    let persisted = subrun::config::load_config(Some(&cfg_path))
        .unwrap()
        .unwrap();
    assert_eq!(persisted.sticky_ttl_secs, 600);
    assert_eq!(persisted.vscode_lm.token.as_deref(), Some(mock_token));
    assert!(persisted.aliases.contains_key("fast"));

    // POST /api/ui/ping reaches the mock loopback vscode-lm server with bearer auth.
    let ping_resp = ui_router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/ui/ping")
                .header(header::HOST, "127.0.0.1:8789")
                .header(header::ORIGIN, "http://127.0.0.1:8789")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"backend":"vscode-lm"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ping_resp.status(), StatusCode::OK);
    let ping_json: Value =
        serde_json::from_slice(&to_bytes(ping_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(ping_json["ok"], true);
    assert!(ping_json["detail"].as_str().unwrap().contains("1 model(s)"));
}

#[tokio::test]
async fn ui_stitch_assets_preserve_strict_csp_airgap_and_accessibility_landmarks() {
    let temp = TempDir::new().unwrap();
    let (state, _, _) = make_ui_state(
        &temp,
        "http://127.0.0.1:4000/v1/chat/completions".to_owned(),
        None,
    );
    let ui_router = build_ui_router(state);

    let html_resp = ui_router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::HOST, "127.0.0.1:8789")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(html_resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(html_resp.into_body(), 256 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();

    // Air-gapped CSP invariants: zero external CDN fetches, zero inline handlers, zero inline styles.
    assert!(!html.contains("https://"));
    assert!(!html.contains("href=\"http://"));
    assert!(!html.contains("src=\"http://"));
    assert!(!html.contains("onclick="));
    assert!(!html.contains("style=\""));

    // Option 2 Left Rail + Master-Detail landmarks & 5 workspace panels present.
    for required in [
        "class=\"skip-link\"",
        "role=\"tablist\"",
        "id=\"view-traffic\"",
        "id=\"view-pool\"",
        "id=\"view-tls\"",
        "id=\"view-config\"",
        "id=\"view-hybrid\"",
        "id=\"inspectorBody\"",
        "id=\"cfgFormPane\"",
    ] {
        assert!(html.contains(required), "dashboard.html missing {required}");
    }

    let js_resp = ui_router
        .oneshot(
            Request::builder()
                .uri("/assets/app.js")
                .header(header::HOST, "127.0.0.1:8789")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(js_resp.status(), StatusCode::OK);
    let js = String::from_utf8(
        to_bytes(js_resp.into_body(), 256 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    // Never regress to query-string token auth or EventSource URL token exposure.
    assert!(!js.contains("EventSource"));
    assert!(!js.contains("?token="));
    assert!(js.contains("Authorization: `Bearer ${token}`"));
}
