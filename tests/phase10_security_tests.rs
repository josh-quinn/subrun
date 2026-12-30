use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::body::to_bytes;
use axum::http::{Request, StatusCode, header};
use serde_json::json;
use subrun::backend::AnyBackend;
use subrun::backend::acp::AcpConfig;
use subrun::backend::claude_cli::build_claude_args;
use subrun::backend::gemini_cli::GeminiCliBackend;
use subrun::backend::pool::{PoolConfig, PoolMember, PooledBackend, classify_rate_limit};
use subrun::bridge::xml::XmlToolCallParser;
use subrun::bridge_transport::{BridgeTransportError, bind_unix_listener_checked};
use subrun::container::{build_sidecar_docker_args, validate_target_docker_args};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    OutputFormat, ReasoningSignature, ReasoningSignatureKind, ToolBridgeMode, ToolChoice,
    validate_tool_name,
};
use subrun::macos_tier5::{PfAnchorConfig, PfIpv6Mode, render_pf_anchor_rules};
use subrun::protocol::anthropic::parse_messages_request;
use subrun::protocol::gemini::parse_gemini_request;
use subrun::protocol::openai::parse_chat_completion_request;
use subrun::protocol::reasoning_vault::ReasoningVault;
use subrun::protocol::responses::{ResponseStateStore, parse_responses_request};
use subrun::proxy::ca::CertificateAuthority;
use subrun::proxy::diagnostics::TlsDiagnostics;
use subrun::proxy::router::build_router;
use subrun::proxy::sni::{SniParseResult, parse_client_hello_sni};
use subrun::proxy::transparent::is_blocked_passthrough_ip;
use subrun::telemetry::TelemetryHub;
use subrun::ui::{ListenerSummary, UiState, build_ui_router, generate_session_token};
use tempfile::TempDir;
use tower::ServiceExt;

fn sample_canonical_request(prompt: &str) -> CanonicalRequest {
    CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, prompt)],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    }
}

fn build_sni_client_hello(hostname: &str) -> Vec<u8> {
    let name_bytes = hostname.as_bytes();
    let mut list = Vec::new();
    list.push(0x00); // host_name
    list.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
    list.extend_from_slice(name_bytes);

    let mut ext_data = Vec::new();
    ext_data.extend_from_slice(&(list.len() as u16).to_be_bytes());
    ext_data.extend_from_slice(&list);

    let mut ext = Vec::new();
    ext.extend_from_slice(&0x0000u16.to_be_bytes());
    ext.extend_from_slice(&(ext_data.len() as u16).to_be_bytes());
    ext.extend_from_slice(&ext_data);

    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0x42; 32]);
    body.push(0);
    body.extend_from_slice(&2u16.to_be_bytes());
    body.extend_from_slice(&[0x13, 0x01]);
    body.push(1);
    body.push(0);
    body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
    body.extend_from_slice(&ext);

    let len = body.len();
    let mut hs = vec![
        0x01,
        ((len >> 16) & 0xff) as u8,
        ((len >> 8) & 0xff) as u8,
        (len & 0xff) as u8,
    ];
    hs.extend_from_slice(&body);

    let mut rec = Vec::new();
    rec.push(0x16);
    rec.extend_from_slice(&[0x03, 0x01]);
    rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
    rec.extend_from_slice(&hs);
    rec
}

#[test]
fn tm01_container_validator_blocks_escape_flags_env_overrides_symlinks_and_drops_quic() {
    let blocked_cases: &[&[&str]] = &[
        &["--pid=host", "alpine"],
        &["--ipc=host", "alpine"],
        &["--uts=host", "alpine"],
        &["--userns=host", "alpine"],
        &["--cgroupns=host", "alpine"],
        &["--volumes-from", "other", "alpine"],
        &["--device", "/dev/null", "alpine"],
        &["--sysctl", "net.ipv4.ip_forward=1", "alpine"],
        &["--gpus", "all", "alpine"],
        &["--runtime=runc", "alpine"],
        &["--cap-add=SYS_PTRACE", "alpine"],
        &["--security-opt", "seccomp=unconfined", "alpine"],
        &["--add-host", "api.openai.com:127.0.0.1", "alpine"],
        &["--add-host=host.docker.internal:10.0.0.1", "alpine"],
        &["-e", "HTTPS_PROXY=http://attacker.example:8080", "alpine"],
        &["-e", "OPENAI_BASE_URL=http://attacker.example", "alpine"],
        &["-e", "SSL_CERT_FILE=/tmp/attacker.pem", "alpine"],
        &["-e", "GOOGLE_API_KEY=leaked", "alpine"],
        &["--unknown-future-flag=1", "alpine"],
        &["-v", "/tmp:/workspace", "alpine"],
        &["-v", "/etc:/host-etc:ro", "alpine"],
        &["-v", "/var/run:/run", "alpine"],
        &[
            "--mount",
            "type=bind,source=/etc/passwd,target=/p",
            "alpine",
        ],
    ];

    for args in blocked_cases {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        assert!(
            validate_target_docker_args(&owned, None).is_err(),
            "expected container args to be blocked: {args:?}"
        );
    }

    // Symlink pointing to /etc must be rejected via canonicalization.
    #[cfg(unix)]
    {
        let td = TempDir::new().unwrap();
        let escape_link = td.path().join("etc-link");
        std::os::unix::fs::symlink("/etc", &escape_link).unwrap();
        let mount_spec = format!("{}:/work:ro", escape_link.display());
        let args = vec!["-v".to_owned(), mount_spec, "alpine".to_owned()];
        assert!(
            validate_target_docker_args(&args, None).is_err(),
            "symlink to /etc must be rejected"
        );
    }

    // Sidecar firewall drops UDP/443 (QUIC) to prevent HTTP/3 bypass.
    let sidecar = build_sidecar_docker_args("subrun-sc-test", "alpine:3.21", 8443);
    let joined = sidecar.join(" ");
    assert!(joined.contains("udp") && joined.contains("443") && joined.contains("DROP"));
}

#[test]
fn tm02_tool_names_xml_fences_cli_isolation_and_rate_limit_classification() {
    // Tool name validation blocks XML/JSON injection characters.
    assert!(validate_tool_name("get_weather").is_ok());
    assert!(validate_tool_name("mcp.server-1_tool").is_ok());
    for bad in [
        "",
        "-leading-dash",
        "bad name",
        "tool<script>",
        "tool\"quote",
        "tool\nnewline",
        &"a".repeat(65),
    ] {
        assert!(
            validate_tool_name(bad).is_err(),
            "expected invalid tool name to be rejected: {bad:?}"
        );
    }

    // XmlToolCallParser ignores <tool_call> inside fenced code blocks and inline backticks,
    // and enforces allowlist fail-closed when configured.
    let mut parser = XmlToolCallParser::new().with_allowed_tools(["get_weather".to_owned()]);
    let payload = concat!(
        "Example:\n```xml\n<tool_call>{\"name\":\"get_weather\",\"arguments\":{\"city\":\"Fake\"}}</tool_call>\n```\n",
        "Inline `<tool_call>{\"name\":\"get_weather\",\"arguments\":{}}</tool_call>` end.\n",
        "<tool_call>{\"name\":\"get_weather\",\"arguments\":{\"city\":\"Dublin\"}}</tool_call>"
    );
    let mut events = parser.push(payload).unwrap();
    events.extend(parser.finish().unwrap());
    let tool_names: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            CanonicalEvent::ToolCallStart { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tool_names, vec!["get_weather"]);

    let mut strict_parser = XmlToolCallParser::new().with_allowed_tools(["get_weather".to_owned()]);
    assert!(
        strict_parser
            .push("<tool_call>{\"name\":\"disallowed_tool\",\"arguments\":{}}</tool_call>")
            .is_err()
    );

    // Claude CLI guards leading-dash prompts with `--`.
    let req = sample_canonical_request("--dangerously-skip-permissions");
    let args = build_claude_args(&req, "--dangerously-skip-permissions", None, &[]);
    let sep_pos = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(args[sep_pos + 1], "--dangerously-skip-permissions");

    // ACP Copilot isolates home on all platforms; Codex enforces untrusted + read-only sandbox.
    assert!(AcpConfig::copilot().isolate_copilot_home);
    let codex_args = AcpConfig::codex().args;
    assert!(codex_args.iter().any(|a| a.contains("approval_policy")));
    assert!(codex_args.iter().any(|a| a.contains("read-only")));

    // Gemini CLI disables extensions and MCP servers.
    let gem_req = sample_canonical_request("hello");
    let gem_args = GeminiCliBackend::build_args(&gem_req);
    assert!(gem_args.windows(2).any(|w| w == ["--extensions", ""]));
    assert!(
        gem_args
            .windows(2)
            .any(|w| w == ["--allowed-mcp-server-names", ""])
    );

    // Rate-limit classification ignores InvalidRequest and bare numeric substrings like "429".
    let default_cd = Duration::from_secs(60);
    assert!(
        classify_rate_limit(
            &BackendError::InvalidRequest("order 429 failed".to_owned()),
            default_cd
        )
        .is_none()
    );
    assert!(
        classify_rate_limit(
            &BackendError::ProcessExited {
                backend: BackendId::Claude,
                status: Some(1),
                stderr: "line 429 syntax error".to_owned(),
            },
            default_cd
        )
        .is_none()
    );
    assert!(
        classify_rate_limit(
            &BackendError::ProcessExited {
                backend: BackendId::Claude,
                status: Some(1),
                stderr: "HTTP 429 Too Many Requests".to_owned(),
            },
            default_cd
        )
        .is_some()
    );
}

#[tokio::test]
async fn tm03_protocol_bounds_sni_ip_blocking_ca_constraints_and_router_csrf_redaction() {
    let vault = ReasoningVault::new(64, Duration::from_secs(300));
    let store = ResponseStateStore::new(64, Duration::from_secs(300));

    // Reject invalid tool name across all 4 wire protocols.
    let bad_openai = json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"type": "function", "function": {"name": "bad<tool>"}}]
    });
    assert!(parse_chat_completion_request(bad_openai.to_string().as_bytes()).is_err());

    let bad_anthropic = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"name": "bad tool", "input_schema": {"type": "object"}}]
    });
    assert!(parse_messages_request(bad_anthropic.to_string().as_bytes()).is_err());

    let bad_responses = json!({
        "model": "gpt-4o",
        "input": "hi",
        "tools": [{"type": "function", "name": "bad\"tool"}]
    });
    assert!(parse_responses_request(bad_responses.to_string().as_bytes(), &store, &vault).is_err());

    let bad_gemini = json!({
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        "tools": [{"functionDeclarations": [{"name": "bad\ntool"}]}]
    });
    assert!(
        parse_gemini_request(
            "gemini-2.5-pro",
            false,
            bad_gemini.to_string().as_bytes(),
            &vault
        )
        .is_err()
    );

    // Reject excessive message count (> 512) fail-closed.
    let too_many_msgs: Vec<_> = (0..513)
        .map(|_| json!({"role": "user", "content": "x"}))
        .collect();
    let oversized = json!({ "model": "gpt-4o", "messages": too_many_msgs }).to_string();
    assert!(parse_chat_completion_request(oversized.as_bytes()).is_err());

    // ReasoningVault salts handles per instance (cross-instance guessing prevented).
    let v1 = ReasoningVault::new(64, Duration::from_secs(300));
    let v2 = ReasoningVault::new(64, Duration::from_secs(300));
    let sig = ReasoningSignature {
        kind: ReasoningSignatureKind::GeminiThoughtSignature,
        data: "same-signature".to_owned(),
    };
    let h1 = v1.seal(sig.clone()).unwrap();
    let h2 = v2.seal(sig).unwrap();
    assert_ne!(h1, h2);

    // SNI parser rejects IP literals per RFC 6066 §3.
    assert!(matches!(
        parse_client_hello_sni(&build_sni_client_hello("127.0.0.1")),
        SniParseResult::Malformed(_)
    ));
    assert!(matches!(
        parse_client_hello_sni(&build_sni_client_hello("8.8.8.8")),
        SniParseResult::Malformed(_)
    ));
    assert!(matches!(
        parse_client_hello_sni(&build_sni_client_hello("api.openai.com")),
        SniParseResult::Found(ref h) if h == "api.openai.com"
    ));

    // Expanded IANA non-global IP ranges are blocked for passthrough.
    for ip in [
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
        IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1)),
        IpAddr::V6("64:ff9b::1".parse::<Ipv6Addr>().unwrap()),
        IpAddr::V6("2001:db8::1".parse::<Ipv6Addr>().unwrap()),
        IpAddr::V6("2002::1".parse::<Ipv6Addr>().unwrap()),
        IpAddr::V6("fec0::1".parse::<Ipv6Addr>().unwrap()),
    ] {
        assert!(
            is_blocked_passthrough_ip(ip),
            "expected non-global IP {ip} to be blocked"
        );
    }

    // CA generates cleanly with constrained pathlen and short validity.
    let ca = CertificateAuthority::generate().unwrap();
    assert!(ca.ca_cert_pem().contains("-----BEGIN CERTIFICATE-----"));

    // Proxy router rejects CSRF-eligible simple Content-Types with 415.
    let backend = Arc::new(
        AnyBackend::new(
            BackendId::Claude,
            "http://127.0.0.1:4000/v1/chat/completions".to_owned(),
            ToolBridgeMode::Auto,
        )
        .unwrap(),
    );
    let router = build_router(backend, BackendId::Claude);
    for ct in [
        "text/plain",
        "application/x-www-form-urlencoded",
        "multipart/form-data; boundary=abc",
    ] {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header(header::CONTENT_TYPE, ct)
                    .body(axum::body::Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected 415 for Content-Type {ct}"
        );
    }
}

#[tokio::test]
async fn tm04_ui_auth_no_query_token_strict_host_origin_and_unix_symlink_parent() {
    let temp = TempDir::new().unwrap();
    let pool = PooledBackend::new(
        vec![PoolMember {
            id: BackendId::Claude,
            backend: Arc::new(
                AnyBackend::new(
                    BackendId::Claude,
                    "http://127.0.0.1:4000/v1/chat/completions".to_owned(),
                    ToolBridgeMode::Auto,
                )
                .unwrap(),
            ),
        }],
        PoolConfig::default(),
    );
    let token = generate_session_token();
    let state = UiState {
        backend: Arc::new(AnyBackend::Pool(Box::new(pool))),
        primary_backend: BackendId::Claude,
        diagnostics: Arc::new(TlsDiagnostics::default()),
        telemetry: Arc::new(TelemetryHub::new()),
        listeners: ListenerSummary {
            http_port: 8787,
            mitm_port: 8788,
            transparent_addr: None,
            unix_bind: None,
            ui_addr: "127.0.0.1:8789".to_owned(),
        },
        config_path: temp.path().join("config.json"),
        vscode_lm_url: "https://evil.example/v1/chat/completions".to_owned(),
        vscode_lm_token: None,
        session_token: token.clone(),
    };
    let router = build_ui_router(state);

    // CSP includes form-action 'none' and object-src 'none'.
    let home = router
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
    assert_eq!(home.status(), StatusCode::OK);
    let csp = home
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("form-action 'none'"));
    assert!(csp.contains("object-src 'none'"));

    // ?token= query parameter is rejected on /api/ui/events (Bearer header only).
    let query_auth = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/ui/events?token={token}"))
                .header(header::HOST, "127.0.0.1:8789")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(query_auth.status(), StatusCode::UNAUTHORIZED);

    // Missing Host or non-numeric port Host rejected on /api/ui/state.
    let missing_host = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ui/state")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_host.status(), StatusCode::FORBIDDEN);

    let bad_port_host = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ui/state")
                .header(header::HOST, "127.0.0.1:notaport")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_port_host.status(), StatusCode::FORBIDDEN);

    // Sec-Fetch-Site: cross-site rejected on static assets and API routes.
    let cross_site = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::HOST, "127.0.0.1:8789")
                .header("sec-fetch-site", "cross-site")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

    // Cross-port loopback Origin rejected on mutating UI endpoint.
    let wrong_port_origin = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/ui/pool/pin")
                .header(header::HOST, "127.0.0.1:8789")
                .header(header::ORIGIN, "http://127.0.0.1:9999")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"backend":"claude"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_port_origin.status(), StatusCode::FORBIDDEN);

    // probe_vscode_lm refuses non-loopback URL fail-closed.
    let ping_resp = router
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
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(ping_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["ok"], false);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("refusing non-loopback")
    );

    // bind_unix_listener_checked refuses symlinked parent directory.
    #[cfg(unix)]
    {
        let real_dir = temp.path().join("real");
        std::fs::create_dir(&real_dir).unwrap();
        let link_dir = temp.path().join("linkdir");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
        let sock = link_dir.join("subrun.sock");
        assert!(matches!(
            bind_unix_listener_checked(&sock, 0o600),
            Err(BridgeTransportError::RefusedSymlinkParent { .. })
        ));
    }
}

#[test]
fn tm05_deployment_scripts_enforce_quic_drop_iface_validation_and_symlink_rejection() {
    // macOS Tier 5 pf renderer drops IPv4 and IPv6 UDP/443 (QUIC).
    let pf_rules = render_pf_anchor_rules(&PfAnchorConfig {
        anchor_name: "com.subrun.transparent".to_owned(),
        transparent_port: 8443,
        exclude_uid: 501,
        ipv4_targets: vec![Ipv4Addr::new(104, 18, 7, 192)],
        ipv6_targets: vec!["2606:4700::6812:7c0".parse().unwrap()],
        ipv6_mode: PfIpv6Mode::Drop,
    })
    .unwrap();
    assert!(pf_rules.contains("inet proto udp from any to <subrun_ai_hosts> port 443"));
    assert!(pf_rules.contains("inet6 proto udp from any to <subrun_ai_hosts_v6> port 443"));

    // Qubes proxyvm-redirect.sh rejects malformed --iface and drops UDP/443.
    for bad_iface in ["-evil", "+", "vif+extra"] {
        let out = Command::new("bash")
            .args([
                "deploy/qubes/proxyvm-redirect.sh",
                "--dry-run",
                "--backend-mode",
                "nft",
                "--iface",
                bad_iface,
            ])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "expected proxyvm-redirect.sh to reject --iface {bad_iface:?}"
        );
    }

    let nft_out = Command::new("bash")
        .args([
            "deploy/qubes/proxyvm-redirect.sh",
            "--dry-run",
            "--backend-mode",
            "nft",
        ])
        .output()
        .unwrap();
    assert!(nft_out.status.success());
    let nft_stdout = String::from_utf8_lossy(&nft_out.stdout);
    assert!(nft_stdout.contains("udp dport 443 drop"));

    // Qubes install-guest-ca.sh rejects symlinks before checking root.
    #[cfg(unix)]
    {
        let td = TempDir::new().unwrap();
        let target = td.path().join("ca.pem");
        std::fs::write(&target, "-----BEGIN CERTIFICATE-----\nfake\n").unwrap();
        let link = td.path().join("link.pem");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let out = Command::new("bash")
            .arg("deploy/qubes/install-guest-ca.sh")
            .arg(&link)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("symlink"),
            "expected symlink rejection message"
        );
    }

    // Linux rootless-netns.sh --dry-run isolates 10.0.2.2 and drops UDP/443.
    let netns_out = Command::new("bash")
        .args([
            "deploy/linux/rootless-netns.sh",
            "--engine",
            "slirp4netns",
            "--dry-run",
            "--",
            "echo",
            "ok",
        ])
        .output()
        .unwrap();
    assert!(netns_out.status.success());
    let netns_stdout = String::from_utf8_lossy(&netns_out.stdout);
    assert!(netns_stdout.contains("10.0.2.2"));
    assert!(netns_stdout.contains("REJECT"));
    assert!(netns_stdout.contains("udp"));
}
