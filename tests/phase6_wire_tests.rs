use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::to_bytes;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use subrun::backend::Backend;
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalRequest, ReasoningSignature,
    ReasoningSignatureKind, StopReason, Usage,
};
use subrun::protocol::reasoning_vault::{MAX_SIGNATURE_BYTES, ReasoningVault};
use subrun::protocol::responses::ResponseStateStore;
use subrun::proxy::router::build_router_with_telemetry;
use subrun::telemetry::TelemetryHub;
use tokio::sync::mpsc;
use tower::ServiceExt;

#[derive(Clone)]
struct RecordingBackend {
    seen: Arc<Mutex<Vec<CanonicalRequest>>>,
    reply_text: String,
    emit_tool: bool,
    emit_sig: Option<ReasoningSignature>,
}

impl Backend for RecordingBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.seen.lock().unwrap().push(req);
        let (tx, rx) = mpsc::channel(16);
        let reply_text = self.reply_text.clone();
        let emit_tool = self.emit_tool;
        let emit_sig = self.emit_sig.clone();
        tokio::spawn(async move {
            if let Some(sig) = emit_sig {
                let _ = tx.send(Ok(CanonicalEvent::ReasoningSignature(sig))).await;
            }
            if emit_tool {
                let _ = tx
                    .send(Ok(CanonicalEvent::ToolCallStart {
                        index: 0,
                        id: "call_w6_1".to_owned(),
                        name: "get_temp".to_owned(),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(CanonicalEvent::ToolCallDelta {
                        index: 0,
                        arguments_json: r#"{"city":"Galway"}"#.to_owned(),
                    }))
                    .await;
                let _ = tx.send(Ok(CanonicalEvent::ToolCallEnd { index: 0 })).await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Usage(Usage {
                        input_tokens: 10,
                        output_tokens: 6,
                    })))
                    .await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Done {
                        stop_reason: StopReason::ToolUse,
                    }))
                    .await;
            } else {
                let _ = tx.send(Ok(CanonicalEvent::TextDelta(reply_text))).await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Usage(Usage {
                        input_tokens: 9,
                        output_tokens: 4,
                    })))
                    .await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Done {
                        stop_reason: StopReason::EndTurn,
                    }))
                    .await;
            }
        });
        Ok(rx)
    }
}

#[tokio::test]
async fn openai_responses_chains_previous_response_id_for_json_and_streaming() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(RecordingBackend {
        seen: Arc::clone(&seen),
        reply_text: "Hello from Responses".to_owned(),
        emit_tool: false,
        emit_sig: Some(ReasoningSignature {
            kind: ReasoningSignatureKind::OpenAiEncryptedReasoning,
            data: "opaque_provider_reasoning_blob_1".to_owned(),
        }),
    });
    let telemetry = Arc::new(TelemetryHub::new());
    let app = build_router_with_telemetry(
        backend,
        BackendId::Claude,
        None,
        Some(Arc::clone(&telemetry)),
    );

    // Turn 1: non-streaming `/v1/responses`.
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "gpt-4o",
                        "instructions": "Be terse.",
                        "input": "First question"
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
    let resp_id = body1["id"].as_str().unwrap().to_owned();
    assert!(resp_id.starts_with("resp_"));
    assert_eq!(body1["output_text"], "Hello from Responses");
    let reasoning_item = body1["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "reasoning")
        .expect("sealed reasoning item");
    assert!(
        reasoning_item["encrypted_content"]
            .as_str()
            .unwrap()
            .starts_with("sigv_")
    );

    // Turn 2: streaming `/v1/responses` chaining `previous_response_id`.
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "gpt-4o",
                        "previous_response_id": resp_id,
                        "stream": true,
                        "input": "Follow-up question"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let sse = String::from_utf8(
        to_bytes(resp2.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(sse.contains("event: response.created"));
    assert!(sse.contains("event: response.output_text.delta"));
    assert!(sse.contains("event: response.completed"));

    // Verify Turn 2 reconstructed Turn 1's user + assistant history + system instructions.
    {
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1].system.as_deref(), Some("Be terse."));
        assert_eq!(recorded[1].messages.len(), 3);
        assert_eq!(recorded[1].messages[0].content, "First question");
        assert_eq!(recorded[1].messages[1].content, "Hello from Responses");
        assert_eq!(recorded[1].messages[2].content, "Follow-up question");
    }

    // Unknown `previous_response_id` returns 400.
    let bad = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "gpt-4o",
                        "previous_response_id": "resp_missing",
                        "input": "hi"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let snap = telemetry.snapshot();
    assert_eq!(snap.total_requests, 3);
    assert_eq!(snap.recent[0].protocol, "openai_responses");
}

#[tokio::test]
async fn gemini_generate_and_stream_support_tools_json_schema_and_thought_signature() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(RecordingBackend {
        seen: Arc::clone(&seen),
        reply_text: String::new(),
        emit_tool: true,
        emit_sig: Some(ReasoningSignature {
            kind: ReasoningSignatureKind::GeminiThoughtSignature,
            data: "gemini_opaque_thought_sig_xyz".to_owned(),
        }),
    });
    let telemetry = Arc::new(TelemetryHub::new());
    let app =
        build_router_with_telemetry(backend, BackendId::Agy, None, Some(Arc::clone(&telemetry)));

    // Non-streaming Gemini tool call + sealed thoughtSignature.
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/gemini-2.5-pro:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "systemInstruction": { "parts": [{ "text": "Use tools carefully." }] },
                        "contents": [{ "role": "user", "parts": [{ "text": "Temp in Galway?" }] }],
                        "tools": [{
                            "functionDeclarations": [{
                                "name": "get_temp",
                                "description": "Get temperature",
                                "parameters": { "type": "object", "properties": { "city": { "type": "string" } } }
                            }]
                        }],
                        "toolConfig": {
                            "functionCallingConfig": { "mode": "ANY", "allowedFunctionNames": ["get_temp"] }
                        }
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
    let part0 = &body1["candidates"][0]["content"]["parts"][0];
    assert_eq!(part0["functionCall"]["name"], "get_temp");
    assert_eq!(part0["functionCall"]["args"]["city"], "Galway");
    let sealed_sig = part0["thoughtSignature"].as_str().unwrap().to_owned();
    assert!(sealed_sig.starts_with("sigv_"));

    // Streaming Gemini SSE with functionResponse + echoed sealed thoughtSignature unsealing.
    let resp2 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "contents": [
                            { "role": "user", "parts": [{ "text": "Temp in Galway?" }] },
                            { "role": "model", "parts": [{ "functionCall": { "name": "get_temp", "args": { "city": "Galway" } }, "thoughtSignature": sealed_sig }] },
                            { "role": "user", "parts": [{ "functionResponse": { "name": "get_temp", "response": { "c": 14 } } }] }
                        ],
                        "generationConfig": {
                            "maxOutputTokens": 128,
                            "responseMimeType": "application/json"
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let sse = String::from_utf8(
        to_bytes(resp2.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(sse.contains("data: "));
    assert!(sse.contains("\"functionCall\""));
    assert!(sse.contains("\"finishReason\":\"STOP\""));

    let recorded = seen.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].max_tokens, Some(128));
    // Verify the vaulted handle was unsealed back to the original opaque thoughtSignature.
    assert_eq!(recorded[1].messages[1].reasoning_signatures.len(), 1);
    assert_eq!(
        recorded[1].messages[1].reasoning_signatures[0].data,
        "gemini_opaque_thought_sig_xyz"
    );

    let snap = telemetry.snapshot();
    assert_eq!(snap.recent[0].protocol, "gemini_generate");
}

#[test]
fn reasoning_vault_and_response_store_enforce_bounds_ttl_and_lru() {
    let base = Instant::now();
    let vault = ReasoningVault::new(2, Duration::from_secs(60));
    assert!(
        vault
            .seal_at(
                ReasoningSignature {
                    kind: ReasoningSignatureKind::AnthropicSignatureDelta,
                    data: "a".repeat(MAX_SIGNATURE_BYTES + 1),
                },
                base
            )
            .is_none()
    );

    let h1 = vault
        .seal_at(
            ReasoningSignature {
                kind: ReasoningSignatureKind::AnthropicSignatureDelta,
                data: "sig_1".to_owned(),
            },
            base,
        )
        .unwrap();
    let h2 = vault
        .seal_at(
            ReasoningSignature {
                kind: ReasoningSignatureKind::AnthropicRedactedThinking,
                data: "sig_2".to_owned(),
            },
            base + Duration::from_secs(1),
        )
        .unwrap();
    // Touch h1 so h2 becomes LRU, then insert h3 -> h2 evicted.
    assert!(
        vault
            .unseal_at(&h1, base + Duration::from_secs(2))
            .is_some()
    );
    let h3 = vault
        .seal_at(
            ReasoningSignature {
                kind: ReasoningSignatureKind::GeminiThoughtSignature,
                data: "sig_3".to_owned(),
            },
            base + Duration::from_secs(3),
        )
        .unwrap();
    assert_eq!(vault.len(), 2);
    assert!(
        vault
            .unseal_at(&h2, base + Duration::from_secs(4))
            .is_none()
    );
    assert!(
        vault
            .unseal_at(&h3, base + Duration::from_secs(4))
            .is_some()
    );
    // TTL expiration.
    assert!(
        vault
            .unseal_at(&h1, base + Duration::from_secs(65))
            .is_none()
    );

    let store = ResponseStateStore::new(2, Duration::from_secs(60));
    store.save_at("r1".into(), "gpt-4o".into(), None, vec![], base);
    store.save_at(
        "r2".into(),
        "gpt-4o".into(),
        None,
        vec![],
        base + Duration::from_secs(1),
    );
    assert!(store.get_at("r1", base + Duration::from_secs(2)).is_some());
    store.save_at(
        "r3".into(),
        "gpt-4o".into(),
        None,
        vec![],
        base + Duration::from_secs(3),
    );
    assert_eq!(store.len(), 2);
    assert!(store.get_at("r2", base + Duration::from_secs(4)).is_none());
    assert!(store.get_at("r1", base + Duration::from_secs(65)).is_none());
}

#[tokio::test]
async fn openai_responses_ignores_unknown_input_item_types_like_additional_tools() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(RecordingBackend {
        seen: Arc::clone(&seen),
        reply_text: "CODEX_OK".to_owned(),
        emit_tool: false,
        emit_sig: None,
    });
    let app = build_router_with_telemetry(backend, BackendId::Claude, None, None);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "gpt-4o",
                        "input": [
                            { "type": "additional_tools", "tools": [] },
                            { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Reply CODEX_OK" }] }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "CODEX_OK");

    {
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].messages.len(), 1);
        assert_eq!(recorded[0].messages[0].content, "Reply CODEX_OK");
    }

    // Non-object entries in `input` remain rejected with 400.
    let bad = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "model": "gpt-4o",
                        "input": ["not-an-object"]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}
