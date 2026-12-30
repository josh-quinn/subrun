use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use uuid::Uuid;

use subrun::backend::Backend;
use subrun::backend::pool::{PoolConfig, PoolMember, PooledBackend};
use subrun::backend::vscode_lm::VscodeLmBackend;
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    OutputFormat, StopReason, ToolChoice, ToolDefinition,
};

struct BridgeProcess {
    child: Child,
    url: String,
    token: String,
}

impl BridgeProcess {
    async fn spawn() -> Self {
        let server_js = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("extensions")
            .join("subrun-lm-bridge")
            .join("server.js");
        let token = format!("tok-{}", Uuid::new_v4().simple());
        let script = r#"
const { createBridgeServer } = require(process.argv[1]);
const token = process.argv[2];
const lm = {
  async selectChatModels() {
    return [{
      id: "copilot-gpt-4o",
      vendor: "copilot",
      family: "gpt-4o",
      name: "GPT-4o",
      async sendRequest(messages, options) {
        const hasTools = Array.isArray(options && options.tools) && options.tools.length > 0;
        return {
          stream: (async function* () {
            if (hasTools) {
              yield { value: "Calling tool " };
              yield { callId: "call_contract_1", name: options.tools[0].name, input: { city: "Dublin" } };
            } else {
              yield { value: "hello " };
              yield { value: "from-bridge" };
            }
          })()
        };
      }
    }];
  }
};
const bridge = createBridgeServer({ host: "127.0.0.1", port: 0, token, lm });
bridge.start().then((addr) => {
  process.stdout.write(`READY ${addr.port}\n`);
}).catch((err) => {
  process.stderr.write(`${err.message}\n`);
  process.exit(1);
});
process.on("SIGTERM", () => bridge.stop().finally(() => process.exit(0)));
"#;

        let mut child = Command::new("node")
            .arg("-e")
            .arg(script)
            .arg(&server_js)
            .arg(&token)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn node bridge");

        let stdout = child.stdout.take().expect("node stdout");
        let mut lines = BufReader::new(stdout).lines();
        let ready = lines
            .next_line()
            .await
            .expect("read ready line")
            .expect("bridge emitted ready line");
        let port: u16 = ready
            .strip_prefix("READY ")
            .expect("READY prefix")
            .trim()
            .parse()
            .expect("numeric port");

        Self {
            child,
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            token,
        }
    }

    async fn shutdown(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

fn text_request() -> CanonicalRequest {
    CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "Ping")],
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    }
}

fn tool_request() -> CanonicalRequest {
    CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(
            CanonicalRole::User,
            "Weather in Dublin?",
        )],
        stream: true,
        max_tokens: None,
        tools: vec![ToolDefinition {
            name: "get_weather".to_owned(),
            description: Some("Lookup weather".to_owned()),
            input_schema: json!({
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"]
            }),
        }],
        tool_choice: ToolChoice::Required,
        output_format: OutputFormat::Text,
    }
}

async fn drain_events(
    mut rx: tokio::sync::mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> Vec<CanonicalEvent> {
    let mut events = Vec::new();
    while let Some(item) = rx.recv().await {
        events.push(item.expect("stream event ok"));
    }
    events
}

#[tokio::test]
async fn bearer_token_header_is_trimmed_and_blank_tokens_omit_header() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let port = listener.local_addr().expect("addr").port();
    let (hdr_tx, mut hdr_rx) = tokio::sync::mpsc::channel(4);

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.expect("read");
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let auth_line = req_text
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .map(str::to_owned);
            hdr_tx.send(auth_line).await.expect("send header");

            let body = r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
    });

    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
    let with_tok = VscodeLmBackend::new(&url)
        .expect("backend")
        .with_bearer_token(Some("  tok-abc  ".to_owned()));
    let _ = drain_events(with_tok.complete(text_request()).await.expect("ok")).await;
    assert_eq!(
        hdr_rx.recv().await.expect("first"),
        Some("authorization: Bearer tok-abc".to_owned())
    );

    let blank_tok = VscodeLmBackend::new(&url)
        .expect("backend")
        .with_bearer_token(Some("   \t  ".to_owned()));
    let _ = drain_events(blank_tok.complete(text_request()).await.expect("ok")).await;
    assert_eq!(hdr_rx.recv().await.expect("second"), None);

    server.await.expect("server join");
}

#[tokio::test]
async fn vscode_lm_backend_round_trips_auth_streaming_tool_calls_and_pool_failover() {
    let bridge = BridgeProcess::spawn().await;

    // Missing token -> 401
    let unauth = VscodeLmBackend::new(&bridge.url).expect("backend");
    match unauth.complete(text_request()).await {
        Err(BackendError::UpstreamStatus { status: 401, .. }) => {}
        other => panic!("expected 401 without token, got {other:?}"),
    }

    // Wrong token -> 401 without leaking token
    let wrong_secret = "wrong-token-value-check";
    let wrong = VscodeLmBackend::new(&bridge.url)
        .expect("backend")
        .with_bearer_token(Some(wrong_secret.to_owned()));
    match wrong.complete(text_request()).await {
        Err(BackendError::UpstreamStatus { status: 401, body }) => {
            assert!(!body.contains(&bridge.token));
            assert!(!body.contains(wrong_secret));
        }
        other => panic!("expected 401 with wrong token, got {other:?}"),
    }

    // Blank token normalizes to None -> 401
    let blank = VscodeLmBackend::new(&bridge.url)
        .expect("backend")
        .with_bearer_token(Some("   ".to_owned()));
    match blank.complete(text_request()).await {
        Err(BackendError::UpstreamStatus { status: 401, .. }) => {}
        other => panic!("expected 401 with blank token, got {other:?}"),
    }

    // Valid token -> streaming text round-trip
    let valid = VscodeLmBackend::new(&bridge.url)
        .expect("backend")
        .with_bearer_token(Some(bridge.token.clone()));
    let text_events = drain_events(valid.complete(text_request()).await.expect("text ok")).await;
    assert!(text_events.contains(&CanonicalEvent::TextDelta("hello ".to_owned())));
    assert!(text_events.contains(&CanonicalEvent::TextDelta("from-bridge".to_owned())));
    assert!(text_events.contains(&CanonicalEvent::Done {
        stop_reason: StopReason::EndTurn,
    }));

    // Valid token -> streaming tool_calls round-trip
    let tool_events = drain_events(valid.complete(tool_request()).await.expect("tool ok")).await;
    assert!(tool_events.contains(&CanonicalEvent::TextDelta("Calling tool ".to_owned())));
    assert!(tool_events.contains(&CanonicalEvent::ToolCallStart {
        index: 0,
        id: "call_contract_1".to_owned(),
        name: "get_weather".to_owned(),
    }));
    assert!(tool_events.contains(&CanonicalEvent::ToolCallDelta {
        index: 0,
        arguments_json: r#"{"city":"Dublin"}"#.to_owned(),
    }));
    assert!(tool_events.contains(&CanonicalEvent::ToolCallEnd { index: 0 }));
    assert!(tool_events.contains(&CanonicalEvent::Done {
        stop_reason: StopReason::ToolUse,
    }));

    // PooledBackend fails over pre-stream from unauthorized primary to authenticated secondary
    let pool = PooledBackend::new(
        vec![
            PoolMember {
                id: BackendId::Claude,
                backend: Arc::new(wrong),
            },
            PoolMember {
                id: BackendId::VscodeLm,
                backend: Arc::new(valid),
            },
        ],
        PoolConfig::default(),
    );
    let pool_events =
        drain_events(pool.complete(text_request()).await.expect("pool failover")).await;
    assert!(pool_events.contains(&CanonicalEvent::TextDelta("from-bridge".to_owned())));
    assert!(pool_events.contains(&CanonicalEvent::Done {
        stop_reason: StopReason::EndTurn,
    }));

    bridge.shutdown().await;
}
