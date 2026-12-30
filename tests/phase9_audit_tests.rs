use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::to_bytes;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tower::ServiceExt;

use subrun::backend::claude_cli::{ClaudeStreamParser, build_claude_args};
use subrun::backend::gemini_cli::{GeminiCliBackend, parse_gemini_cli_line_checked};
use subrun::backend::hybrid::{HybridPreRouteBackend, is_eligible_for_local_preroute};
use subrun::backend::pool::{PoolConfig, PoolMember, PooledBackend};
use subrun::backend::vscode_lm::{OpenAiSseParser, build_request_body};
use subrun::backend::{AnyBackend, Backend, render_prompt_with_system};
use subrun::bridge::xml::XmlToolCallParser;
use subrun::config::{
    LocalPreRouteConfig, ModelAliasTarget, SubrunConfig, validate_loopback_url_for,
};
use subrun::container::{
    build_sidecar_docker_args, build_sidecar_script, build_target_docker_args,
};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    ImageAttachment, OutputFormat, ReasoningSignature, ReasoningSignatureKind, StopReason,
    ToolBridgeMode, ToolCall, ToolChoice, ToolDefinition, ToolResult, Usage, parse_image_data_uri,
};
use subrun::launcher::{DUMMY_API_KEY, build_child_env, resolve_vscode_lm_token};
use subrun::protocol::anthropic::parse_messages_request;
use subrun::protocol::gemini::parse_gemini_request;
use subrun::protocol::openai::parse_chat_completion_request;
use subrun::protocol::reasoning_vault::ReasoningVault;
use subrun::protocol::responses::{
    OpenAiResponsesStreamEncoder, ResponseStateStore, parse_responses_request,
};
use subrun::protocol::sse::SseEncoder;
use subrun::proxy::ca::CertificateAuthority;
use subrun::proxy::diagnostics::TlsDiagnostics;
use subrun::proxy::router::build_router_with_telemetry;
use subrun::rootless::build_rootless_container_docker_args;
use subrun::session::compute_prefix_hashes;
use subrun::telemetry::TelemetryHub;
use subrun::ui::{ListenerSummary, UiState, build_ui_router};

const TINY_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

type EventFactory = Arc<dyn Fn() -> Vec<Result<CanonicalEvent, BackendError>> + Send + Sync>;

#[derive(Clone)]
struct ScriptedEventBackend {
    seen: Arc<Mutex<Vec<CanonicalRequest>>>,
    factory: EventFactory,
}

impl ScriptedEventBackend {
    fn new<F>(factory: F) -> (Self, Arc<Mutex<Vec<CanonicalRequest>>>)
    where
        F: Fn() -> Vec<Result<CanonicalEvent, BackendError>> + Send + Sync + 'static,
    {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                seen: Arc::clone(&seen),
                factory: Arc::new(factory),
            },
            seen,
        )
    }
}

impl Backend for ScriptedEventBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.seen.lock().unwrap().push(req);
        let (tx, rx) = mpsc::channel(32);
        let events = (self.factory)();
        tokio::spawn(async move {
            for ev in events {
                if tx.send(ev).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

#[tokio::test]
async fn f01_f02_gemini_v1_json_array_stream_id_correlation_thought_filter_and_rpc_status() {
    let (backend, seen) = ScriptedEventBackend::new(|| {
        vec![
            Ok(CanonicalEvent::ReasoningSignature(ReasoningSignature {
                kind: ReasoningSignatureKind::GeminiThoughtSignature,
                data: "gem_secret_sig_1".to_owned(),
            })),
            Ok(CanonicalEvent::TextDelta("Hello ".to_owned())),
            Ok(CanonicalEvent::TextDelta("world".to_owned())),
            Ok(CanonicalEvent::Usage(Usage {
                input_tokens: 11,
                output_tokens: 5,
            })),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ]
    });
    let app = build_router_with_telemetry(Arc::new(backend), BackendId::Gemini, None, None);

    // Stable `/v1/models/...:streamGenerateContent` WITHOUT `?alt=sse` returns a valid JSON array.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/models/gemini-2.5-pro:streamGenerateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "contents": [
                            { "role": "user", "parts": [{ "text": "call tool" }] },
                            {
                                "role": "model",
                                "parts": [
                                    { "thought": true, "text": "internal thought should not leak" },
                                    { "functionCall": { "name": "lookup", "args": { "q": "rust" } } }
                                ]
                            },
                            {
                                "role": "function",
                                "parts": [
                                    { "functionResponse": { "name": "lookup", "response": { "ok": true } } }
                                ]
                            }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.starts_with("application/json"));

    let raw = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let chunks: Vec<Value> = serde_json::from_slice(&raw).expect("valid streaming JSON array");
    assert!(chunks.len() >= 3);
    // First chunk carries sealed thoughtSignature handle (not raw provider blob).
    let sig_handle = chunks[0]["candidates"][0]["content"]["parts"][0]["thoughtSignature"]
        .as_str()
        .unwrap();
    assert!(sig_handle.starts_with("sigv_"));
    assert_ne!(sig_handle, "gem_secret_sig_1");
    // Final chunk has usageMetadata.
    assert_eq!(
        chunks.last().unwrap()["usageMetadata"]["promptTokenCount"],
        11
    );

    // Verify input parsing correlated functionResponse ID to preceding functionCall ID and dropped thought text.
    {
        let recorded = seen.lock().unwrap();
        let req = &recorded[0];
        assert_eq!(req.messages[1].content, "");
        let fc_id = req.messages[1].tool_calls[0].id.clone();
        assert_eq!(
            req.messages[2].tool_result.as_ref().unwrap().tool_call_id,
            fc_id
        );
        assert_eq!(req.messages[2].content, r#"{"ok":true}"#);
    }

    // Verify Gemini rate-limit error maps to Google RPC status `RESOURCE_EXHAUSTED`.
    let (rl_backend, _) = ScriptedEventBackend::new(|| {
        vec![Err(BackendError::RateLimited {
            retry_after_secs: 5,
        })]
    });
    let rl_app = build_router_with_telemetry(Arc::new(rl_backend), BackendId::Gemini, None, None);
    let rl_resp = rl_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/models/gemini-2.5-pro:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rl_resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let rl_json: Value =
        serde_json::from_slice(&to_bytes(rl_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(rl_json["error"]["status"], "RESOURCE_EXHAUSTED");

    // Verify parse_gemini_request preserves signatures on non-tool-result turns.
    let vault = ReasoningVault::default();
    let parsed = parse_gemini_request(
        "gemini-2.5-pro",
        false,
        &serde_json::to_vec(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
        }))
        .unwrap(),
        &vault,
    )
    .unwrap();
    assert_eq!(parsed.messages.len(), 1);
}

#[tokio::test]
async fn f03_openai_responses_instructions_non_duplication_and_streaming_sequence() {
    // 1. Explicit instructions on turn 2 supersede turn 1 instead of duplicating.
    let store = ResponseStateStore::default();
    let vault = ReasoningVault::default();
    store.save(
        "resp_prev".to_owned(),
        "gpt-4o".to_owned(),
        Some("Old system".to_owned()),
        vec![CanonicalMessage::text(CanonicalRole::User, "hi")],
    );
    let turn2 = parse_responses_request(
        &serde_json::to_vec(&json!({
            "model": "gpt-4o",
            "previous_response_id": "resp_prev",
            "instructions": "New system",
            "tools": [{ "type": "function", "function": { "name": "ping", "parameters": { "type": "object" } } }],
            "input": [{ "type": "function_call_output", "call_id": "fc_1", "output": [{ "type": "input_text", "text": "pong" }] }]
        }))
        .unwrap(),
        &store,
        &vault,
    )
    .unwrap();
    assert_eq!(turn2.canonical.system.as_deref(), Some("New system"));
    assert_eq!(turn2.canonical.tools[0].name, "ping");
    assert_eq!(turn2.canonical.messages.last().unwrap().content, "pong");

    // 2. Streaming encoder: monotonic sequence_number, response.in_progress, tool-before-text
    //    dynamic output_index, sealed reasoning item, content_part.done, and response.incomplete.
    let vault_arc = Arc::new(ReasoningVault::default());
    let mut enc = OpenAiResponsesStreamEncoder::new("resp_s1".into(), "gpt-4o".into(), 100)
        .with_vault(Arc::clone(&vault_arc));
    let mut all_frames = enc.start_frames();
    all_frames.extend(
        enc.encode_frame(CanonicalEvent::ReasoningSignature(ReasoningSignature {
            kind: ReasoningSignatureKind::OpenAiEncryptedReasoning,
            data: "raw_reasoning_secret".into(),
        }))
        .unwrap(),
    );
    all_frames.extend(
        enc.encode_frame(CanonicalEvent::ToolCallStart {
            index: 0,
            id: "c1".into(),
            name: "ping".into(),
        })
        .unwrap(),
    );
    all_frames.extend(
        enc.encode_frame(CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{}".into(),
        })
        .unwrap(),
    );
    all_frames.extend(
        enc.encode_frame(CanonicalEvent::ToolCallEnd { index: 0 })
            .unwrap(),
    );
    all_frames.extend(
        enc.encode_frame(CanonicalEvent::TextDelta("after tool".into()))
            .unwrap(),
    );
    all_frames.extend(
        enc.encode_frame(CanonicalEvent::Done {
            stop_reason: StopReason::MaxTokens,
        })
        .unwrap(),
    );

    let joined = all_frames.join("");
    assert!(joined.contains("event: response.in_progress"));
    assert!(joined.contains("event: response.content_part.done"));
    assert!(joined.contains("event: response.incomplete"));
    assert!(!joined.contains("raw_reasoning_secret"));
    assert!(joined.contains("sigv_"));

    // Verify strictly increasing sequence_number across all events and distinct output_index values.
    let mut last_seq: Option<u64> = None;
    let mut tool_idx = None;
    let mut msg_idx = None;
    for frame in &all_frames {
        let data_line = frame
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .expect("data line");
        let v: Value = serde_json::from_str(data_line).unwrap();
        let seq = v["sequence_number"].as_u64().expect("sequence_number");
        if let Some(prev) = last_seq {
            assert_eq!(seq, prev + 1);
        }
        last_seq = Some(seq);
        if v["type"] == "response.output_item.added" {
            let idx = v["output_index"].as_u64().unwrap();
            if v["item"]["type"] == "function_call" {
                tool_idx = Some(idx);
            } else if v["item"]["type"] == "message" {
                msg_idx = Some(idx);
            }
        }
    }
    assert_eq!(tool_idx, Some(1));
    assert_eq!(msg_idx, Some(2));
}

#[tokio::test]
async fn f04_f09_anthropic_vault_roundtrip_openai_stream_options_and_cors() {
    let (backend, seen) = ScriptedEventBackend::new(|| {
        vec![
            Ok(CanonicalEvent::ReasoningSignature(ReasoningSignature {
                kind: ReasoningSignatureKind::AnthropicSignatureDelta,
                data: "anth_raw_secret_sig".into(),
            })),
            Ok(CanonicalEvent::TextDelta("Answer".into())),
            Ok(CanonicalEvent::Usage(Usage {
                input_tokens: 42,
                output_tokens: 9,
            })),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ]
    });
    let app = build_router_with_telemetry(Arc::new(backend), BackendId::Claude, None, None);

    // Non-streaming Anthropic seals reasoning signature into a `sigv_` handle.
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "claude-sonnet-4-5",
                        "messages": [{ "role": "user", "content": "think" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1: Value =
        serde_json::from_slice(&to_bytes(resp1.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let sealed_sig = body1["content"][0]["signature"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(sealed_sig.starts_with("sigv_"));
    assert_ne!(sealed_sig, "anth_raw_secret_sig");

    // Turn 2 streaming Anthropic unseals the handle back to raw signature & reports input_tokens in message_delta.
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "claude-sonnet-4-5",
                        "stream": true,
                        "messages": [
                            { "role": "user", "content": "think" },
                            {
                                "role": "assistant",
                                "content": [
                                    { "type": "thinking", "thinking": "", "signature": sealed_sig },
                                    { "type": "text", "text": "Answer" }
                                ]
                            },
                            { "role": "user", "content": "follow up" }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let sse = String::from_utf8(
        to_bytes(resp2.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!sse.contains("anth_raw_secret_sig"));
    assert!(sse.contains("sigv_"));
    assert!(sse.contains("\"input_tokens\":42"));
    assert_eq!(
        seen.lock().unwrap()[1].messages[1].reasoning_signatures[0].data,
        "anth_raw_secret_sig"
    );

    // OpenAI `stream_options.include_usage: true` emits trailing `choices: []` usage chunk.
    let oai_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "gpt-4o",
                        "stream": true,
                        "stream_options": { "include_usage": true },
                        "messages": [{ "role": "user", "content": "hi" }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let oai_sse = String::from_utf8(
        to_bytes(oai_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(oai_sse.contains("\"choices\":[]"));
    assert!(oai_sse.contains("\"total_tokens\":51"));

    // Empty tools with required/any rejected.
    assert!(
        parse_chat_completion_request(
            &serde_json::to_vec(&json!({
                "model": "gpt-4o",
                "tool_choice": "required",
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .unwrap()
        )
        .is_err()
    );
    assert!(
        parse_messages_request(
            &serde_json::to_vec(&json!({
                "model": "claude-sonnet-4-5",
                "tool_choice": { "type": "any" },
                "messages": [{ "role": "user", "content": "hi" }]
            }))
            .unwrap()
        )
        .is_err()
    );

    // `image/jpg` + uppercase `;BASE64` accepted and normalized to `image/jpeg`.
    let jpg = parse_image_data_uri(&format!("data:image/jpg;BASE64,{TINY_PNG_B64}")).unwrap();
    assert_eq!(jpg.media_type, "image/jpeg");

    // Electron CORS preflight includes Gemini & beta headers.
    let cors = app
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/v1/messages")
                .header(header::ORIGIN, "vscode-file://vscode-app")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let allow_headers = cors
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(allow_headers.contains("x-goog-api-key"));
    assert!(allow_headers.contains("anthropic-beta"));
}

#[test]
fn f05_f06_gemini_error_surfacing_claude_model_images_cache_usage_and_session_hash() {
    // Gemini CLI error results return Err instead of Done(EndTurn).
    let err_res = parse_gemini_cli_line_checked(
        r#"{"type":"result","status":"error","error":{"message":"429 quota exceeded"}}"#,
    );
    assert!(err_res.is_err());
    let err_ev = parse_gemini_cli_line_checked(r#"{"type":"error","message":"bad auth"}"#);
    assert!(err_ev.is_err());

    let req = CanonicalRequest {
        model: "gemini-2.5-pro".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "hi")],
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    let g_args = GeminiCliBackend::build_args(&req);
    assert!(g_args.contains(&"--approval-mode".to_owned()));
    assert!(g_args.contains(&"plan".to_owned()));

    // Claude args forward `--model` for `claude-*` models.
    let claude_req = CanonicalRequest {
        model: "claude-opus-4-1".to_owned(),
        ..req.clone()
    };
    let c_args = build_claude_args(&claude_req, "hi", None, &[]);
    assert!(
        c_args
            .windows(2)
            .any(|w| w == ["--model", "claude-opus-4-1"])
    );

    // Single-user-message `render_prompt_with_system` preserves image placeholder instead of dropping.
    let img_req = CanonicalRequest {
        model: "claude-sonnet-4-5".to_owned(),
        system: None,
        messages: vec![CanonicalMessage {
            role: CanonicalRole::User,
            content: "Describe".to_owned(),
            tool_calls: Vec::new(),
            tool_result: None,
            reasoning_signatures: Vec::new(),
            images: vec![ImageAttachment {
                media_type: "image/png".to_owned(),
                data_base64: TINY_PNG_B64.to_owned(),
            }],
        }],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    let rendered = render_prompt_with_system(&img_req, false);
    assert!(rendered.contains("Image attachment media_type=image/png"));

    // Session prefix hash differentiates images on identical text.
    let mut img_req_b = img_req.clone();
    img_req_b.messages[0].images[0].data_base64 = "AAAA".to_owned();
    assert_ne!(
        compute_prefix_hashes(&img_req),
        compute_prefix_hashes(&img_req_b)
    );

    // ClaudeStreamParser merges cache tokens and parses signature_delta / redacted_thinking.
    let mut parser = ClaudeStreamParser::default();
    let sig_evs = parser
        .parse_line(r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"signature_delta","signature":"sig_abc"}}}"#)
        .unwrap();
    assert!(matches!(
        &sig_evs[0],
        CanonicalEvent::ReasoningSignature(s)
            if s.kind == ReasoningSignatureKind::AnthropicSignatureDelta && s.data == "sig_abc"
    ));
    let _ = parser
        .parse_line(r#"{"type":"result","is_error":false,"usage":{"input_tokens":10,"cache_creation_input_tokens":5,"cache_read_input_tokens":20,"output_tokens":7}}"#)
        .unwrap();
    assert_eq!(parser.usage().input_tokens, 35);
    assert_eq!(parser.usage().output_tokens, 7);
}

#[tokio::test]
async fn f07_f10_f11_pool_errors_telemetry_attribution_vscode_sse_and_hybrid_guards() {
    // 1. Pool failover attributes telemetry to actual winning backend (`copilot`), not static primary (`claude`).
    let (fail_b, _) = ScriptedEventBackend::new(|| {
        vec![Err(BackendError::UpstreamStatus {
            status: 429,
            body: "rate limit".into(),
        })]
    });
    let (ok_b, _) = ScriptedEventBackend::new(|| {
        vec![
            Ok(CanonicalEvent::TextDelta("from copilot".into())),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ]
    });
    let pool = PooledBackend::new(
        vec![
            PoolMember {
                id: BackendId::Claude,
                backend: Arc::new(fail_b),
            },
            PoolMember {
                id: BackendId::Copilot,
                backend: Arc::new(ok_b),
            },
        ],
        PoolConfig::default(),
    );
    let hub = Arc::new(TelemetryHub::new());
    let app = build_router_with_telemetry(
        Arc::new(pool),
        BackendId::Claude,
        None,
        Some(Arc::clone(&hub)),
    );
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({ "model": "gpt-4o", "messages": [{ "role": "user", "content": "hi" }] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let snap = hub.snapshot();
    assert_eq!(snap.recent[0].backend, "copilot");

    // 2. Pool preserves real non-rate-limit error when all members fail with non-429 error.
    let (bad_b, _) =
        ScriptedEventBackend::new(|| vec![Err(BackendError::InvalidRequest("bad schema".into()))]);
    let err_pool = PooledBackend::new(
        vec![PoolMember {
            id: BackendId::Claude,
            backend: Arc::new(bad_b),
        }],
        PoolConfig::default(),
    );
    let err = err_pool
        .complete(CanonicalRequest {
            model: "gpt-4o".into(),
            system: None,
            messages: vec![CanonicalMessage::text(CanonicalRole::User, "hi")],
            stream: false,
            max_tokens: None,
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            output_format: OutputFormat::Text,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::InvalidRequest(_)));

    // 3. OpenAiSseParser preserves trailing usage-only chunk after finish_reason.
    let mut sse_p = OpenAiSseParser::new();
    let e1 = sse_p
        .parse_line(r#"data: {"choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#)
        .unwrap();
    assert_eq!(e1, vec![CanonicalEvent::TextDelta("hi".into())]);
    let e2 = sse_p
        .parse_line(r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#)
        .unwrap();
    assert!(e2.is_empty()); // deferred for trailing usage chunk
    let e3 = sse_p
        .parse_line(r#"data: {"choices":[],"usage":{"prompt_tokens":13,"completion_tokens":4}}"#)
        .unwrap();
    assert!(e3.contains(&CanonicalEvent::Usage(Usage {
        input_tokens: 13,
        output_tokens: 4
    })));
    assert!(e3.contains(&CanonicalEvent::Done {
        stop_reason: StopReason::EndTurn
    }));

    // 4. vscode_lm XML mode flattens historical tool_calls & tool_result without bare `tool_calls`.
    let xml_req = CanonicalRequest {
        model: "gpt-4o".into(),
        system: None,
        messages: vec![
            CanonicalMessage::text(CanonicalRole::User, "check"),
            CanonicalMessage {
                role: CanonicalRole::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "ping".into(),
                    arguments: json!({}),
                }],
                tool_result: None,
                reasoning_signatures: Vec::new(),
                images: Vec::new(),
            },
            CanonicalMessage {
                role: CanonicalRole::Tool,
                content: "ok".into(),
                tool_calls: Vec::new(),
                tool_result: Some(ToolResult {
                    tool_call_id: "c1".into(),
                    content: "ok".into(),
                    is_error: false,
                }),
                reasoning_signatures: Vec::new(),
                images: Vec::new(),
            },
        ],
        stream: true,
        max_tokens: None,
        tools: vec![ToolDefinition {
            name: "ping".into(),
            description: None,
            input_schema: json!({"type":"object"}),
        }],
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    let vsc_body = build_request_body(&xml_req, ToolBridgeMode::Xml);
    let msgs = vsc_body["messages"].as_array().unwrap();
    assert!(msgs.iter().all(|m| m.get("tool_calls").is_none()));
    assert!(msgs.iter().all(|m| m["role"] != "tool"));

    // 5. Hybrid char count includes tool payload chars, token precedence trims whitespace, URL errors cite field name.
    let pre_cfg = LocalPreRouteConfig {
        enabled: true,
        url: "http://127.0.0.1:11434/v1/chat/completions".into(),
        model: "qwen3:4b".into(),
        token: None,
        max_prompt_chars: 20,
        max_messages: 6,
        allow_tools: true,
        allow_structured: false,
        timeout_secs: 2,
    };
    let big_tool_req = CanonicalRequest {
        messages: vec![CanonicalMessage {
            role: CanonicalRole::Tool,
            content: String::new(),
            tool_calls: Vec::new(),
            tool_result: Some(ToolResult {
                tool_call_id: "c1".into(),
                content: "x".repeat(50),
                is_error: false,
            }),
            reasoning_signatures: Vec::new(),
            images: Vec::new(),
        }],
        ..xml_req
    };
    assert!(!is_eligible_for_local_preroute(&big_tool_req, &pre_cfg));
    assert_eq!(
        resolve_vscode_lm_token(Some("   ".into()), None, Some("real-tok".into())).as_deref(),
        Some("real-tok")
    );
    let url_err =
        validate_loopback_url_for("local_preroute.url", "https://example.com").unwrap_err();
    assert!(url_err.to_string().contains("local_preroute.url"));
}

#[tokio::test]
async fn f08_f12_xml_fences_string_closing_tag_and_ui_local_preroute_lifecycle() {
    // 1. XML parser ignores `<tool_call>` inside markdown code fences and `</tool_call>` inside JSON string values.
    let mut parser = XmlToolCallParser::new().with_allowed_tools(["write_file".to_owned()]);
    let sample = "Example:\n```xml\n<tool_call>not json</tool_call>\n```\nNow call:\n<tool_call>{\"name\":\"write_file\",\"arguments\":{\"content\":\"hello </tool_call> world\"}}</tool_call>";
    let mut events = parser.push(sample).unwrap();
    events.extend(parser.finish().unwrap());
    assert_eq!(parser.emitted_tool_calls(), 1);
    assert!(events.iter().any(|e| matches!(
        e,
        CanonicalEvent::ToolCallDelta { arguments_json, .. }
            if arguments_json.contains("</tool_call>")
    )));

    // Disallowed tool name rejected.
    let mut strict = XmlToolCallParser::new().with_allowed_tools(["allowed_only".to_owned()]);
    assert!(
        strict
            .push("<tool_call>{\"name\":\"hallucinated\",\"arguments\":{}}</tool_call>")
            .is_err()
    );

    // Stringified JSON arguments accepted.
    let mut str_args = XmlToolCallParser::new();
    let evs = str_args
        .push("<tool_call>{\"name\":\"ping\",\"arguments\":\"{\\\"k\\\":1}\"}</tool_call>")
        .unwrap();
    assert!(evs.iter().any(|e| matches!(
        e,
        CanonicalEvent::ToolCallDelta { arguments_json, .. } if arguments_json == r#"{"k":1}"#
    )));

    // 2. UI state exposes local_preroute; PUT /api/ui/config updates, masks token, rejects unknown fields, and clears with null.
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.json");
    let pre = LocalPreRouteConfig {
        enabled: true,
        url: "http://127.0.0.1:11434/v1/chat/completions".into(),
        model: "qwen3:4b".into(),
        token: Some("secret-local-tok".into()),
        max_prompt_chars: 600,
        max_messages: 4,
        allow_tools: false,
        allow_structured: false,
        timeout_secs: 5,
    };
    let mut aliases = BTreeMap::new();
    aliases.insert(
        "gpt-4o".to_owned(),
        ModelAliasTarget {
            backend: BackendId::Claude,
            model: "claude-sonnet-4-5".to_owned(),
        },
    );
    let inner = AnyBackend::new(
        BackendId::Claude,
        "http://127.0.0.1:4000/v1/chat/completions".into(),
        ToolBridgeMode::Auto,
    )
    .unwrap();
    let hybrid = AnyBackend::Hybrid(Box::new(HybridPreRouteBackend::new(pre, inner).unwrap()));
    let ui_state = UiState {
        session_token: "tok-phase9".into(),
        backend: Arc::new(hybrid),
        primary_backend: BackendId::Claude,
        telemetry: Arc::new(TelemetryHub::new()),
        diagnostics: Arc::new(TlsDiagnostics::default()),
        config_path: cfg_path.clone(),
        listeners: ListenerSummary {
            http_port: 8787,
            mitm_port: 8788,
            transparent_addr: None,
            unix_bind: None,
            ui_addr: "127.0.0.1:8790".into(),
        },
        vscode_lm_url: "http://127.0.0.1:4000/v1/chat/completions".into(),
        vscode_lm_token: None,
    };
    let ui_app = build_ui_router(ui_state);

    // GET /api/ui/state exposes sanitized local_preroute (no raw token).
    let st_resp = ui_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ui/state")
                .header(header::AUTHORIZATION, "Bearer tok-phase9")
                .header(header::HOST, "127.0.0.1:8790")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(st_resp.status(), StatusCode::OK);
    let st_json: Value =
        serde_json::from_slice(&to_bytes(st_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(st_json["local_preroute"]["enabled"], true);
    assert_eq!(st_json["local_preroute"]["token_configured"], true);
    assert!(st_json["local_preroute"].get("token").is_none());

    // PUT /api/ui/config rejects unknown fields.
    let bad_put = ui_app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/ui/config")
                .header(header::AUTHORIZATION, "Bearer tok-phase9")
                .header(header::HOST, "127.0.0.1:8790")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "pool": ["claude"],
                        "sticky_ttl_secs": 3600,
                        "default_cooldown_secs": 60,
                        "unknown_typo_field": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(bad_put.status().is_client_error());

    // PUT /api/ui/config saves local_preroute, then explicit null clears it.
    let save_put = ui_app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/ui/config")
                .header(header::AUTHORIZATION, "Bearer tok-phase9")
                .header(header::HOST, "127.0.0.1:8790")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "pool": ["claude"],
                        "sticky_ttl_secs": 3600,
                        "default_cooldown_secs": 60,
                        "local_preroute": {
                            "enabled": true,
                            "url": "http://127.0.0.1:11434/v1/chat/completions",
                            "model": "qwen3:4b",
                            "token": "saved-secret"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(save_put.status(), StatusCode::OK);
    let saved_json: Value =
        serde_json::from_slice(&to_bytes(save_put.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(
        saved_json["config"]["local_preroute"]["token_configured"],
        true
    );
    assert!(
        saved_json["config"]["local_preroute"]
            .get("token")
            .is_none()
    );

    let clear_put = ui_app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/ui/config")
                .header(header::AUTHORIZATION, "Bearer tok-phase9")
                .header(header::HOST, "127.0.0.1:8790")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "pool": ["claude"],
                        "sticky_ttl_secs": 3600,
                        "default_cooldown_secs": 60,
                        "local_preroute": null
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(clear_put.status(), StatusCode::OK);
    let cleared: SubrunConfig =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(cleared.local_preroute.is_none());
}

#[test]
fn f13_f14_tier1_gemini_env_container_host_gateway_and_ipv6_drop() {
    let dir = TempDir::new().unwrap();
    let ca = CertificateAuthority::generate().unwrap();
    let bundle = ca.write_bundle(dir.path()).unwrap();

    let full_env: BTreeMap<_, _> = build_child_env(8787, 8788, &bundle, false)
        .into_iter()
        .collect();
    assert_eq!(
        full_env.get("OPENAI_API_KEY").map(String::as_str),
        Some(DUMMY_API_KEY)
    );
    assert_eq!(
        full_env.get("CODEX_API_KEY").map(String::as_str),
        Some(DUMMY_API_KEY)
    );
    assert_eq!(
        full_env.get("GEMINI_API_KEY").map(String::as_str),
        Some(DUMMY_API_KEY)
    );
    assert_eq!(
        full_env.get("GOOGLE_API_KEY").map(String::as_str),
        Some(DUMMY_API_KEY)
    );
    assert_eq!(
        full_env.get("GOOGLE_GEMINI_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:8787")
    );

    let mitm_env: BTreeMap<_, _> = build_child_env(8787, 8788, &bundle, true)
        .into_iter()
        .collect();
    assert!(!mitm_env.contains_key("GOOGLE_GEMINI_BASE_URL"));
    assert_eq!(
        mitm_env.get("GOOGLE_API_KEY").map(String::as_str),
        Some(DUMMY_API_KEY)
    );
    assert_eq!(
        mitm_env.get("CODEX_API_KEY").map(String::as_str),
        Some(DUMMY_API_KEY)
    );

    let sidecar_args = build_sidecar_docker_args("subrun-net-1", "alpine:3.21", 8443);
    assert!(sidecar_args.contains(&"--add-host=host.docker.internal:host-gateway".to_owned()));
    assert!(build_sidecar_script(8443).contains("ip6tables"));

    let target_args = build_target_docker_args(
        "subrun-net-1",
        "subrun-target-1",
        &bundle,
        8788,
        &["alpine:3.21".to_owned()],
    );
    assert!(target_args.contains(&format!("GOOGLE_API_KEY={DUMMY_API_KEY}")));
    assert!(target_args.contains(&format!("CODEX_API_KEY={DUMMY_API_KEY}")));

    let rootless_args = build_rootless_container_docker_args(
        "subrun-target-2",
        &bundle,
        8787,
        8788,
        &["alpine:3.21".to_owned()],
        None,
    )
    .unwrap();
    assert!(rootless_args.contains(&"--add-host=host.docker.internal:host-gateway".to_owned()));
    assert!(rootless_args.contains(&format!("GOOGLE_API_KEY={DUMMY_API_KEY}")));
    assert!(rootless_args.contains(&format!("CODEX_API_KEY={DUMMY_API_KEY}")));
}
