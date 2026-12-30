use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use subrun::backend::Backend;
use subrun::backend::acp::{AcpConfig, build_acp_prompt_blocks};
use subrun::backend::gemini_cli::GeminiCliBackend;
use subrun::backend::hybrid::{HybridPreRouteBackend, is_eligible_for_local_preroute};
use subrun::backend::vscode_lm;
use subrun::config::{LocalPreRouteConfig, SubrunConfig};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    ImageAttachment, MAX_IMAGES_PER_REQUEST, OutputFormat, StopReason, ToolBridgeMode, ToolChoice,
    ToolDefinition, Usage,
};
use subrun::protocol::anthropic::parse_messages_request;
use subrun::protocol::gemini::parse_gemini_request;
use subrun::protocol::openai::parse_chat_completion_request;
use subrun::protocol::reasoning_vault::ReasoningVault;
use subrun::protocol::responses::{ResponseStateStore, parse_responses_request};

// Minimal valid 1x1 PNG base64 payload.
const TINY_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

struct CountingFallbackBackend {
    calls: Arc<AtomicUsize>,
    reply: String,
}

impl Backend for CountingFallbackBackend {
    async fn complete(
        &self,
        _req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel(8);
        let reply = self.reply.clone();
        tokio::spawn(async move {
            let _ = tx.send(Ok(CanonicalEvent::TextDelta(reply))).await;
            let _ = tx
                .send(Ok(CanonicalEvent::Done {
                    stop_reason: StopReason::EndTurn,
                }))
                .await;
        });
        Ok(rx)
    }
}

#[test]
fn multimodal_parsing_accepts_valid_data_uris_and_rejects_ssrf_and_overflow() {
    let data_uri = format!("data:image/png;base64,{TINY_PNG_B64}");

    // 1. OpenAI Chat Completions
    let openai_ok = json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [
                { "type": "text", "text": "Describe this pixel." },
                { "type": "image_url", "image_url": { "url": data_uri } }
            ]
        }]
    });
    let parsed = parse_chat_completion_request(&serde_json::to_vec(&openai_ok).unwrap()).unwrap();
    assert_eq!(parsed.messages[0].images.len(), 1);
    assert_eq!(parsed.messages[0].images[0].media_type, "image/png");

    // Reject remote URL (SSRF prevention)
    let openai_ssrf = json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [
                { "type": "image_url", "image_url": { "url": "http://169.254.169.254/latest/meta-data" } }
            ]
        }]
    });
    assert!(parse_chat_completion_request(&serde_json::to_vec(&openai_ssrf).unwrap()).is_err());

    // Reject unsupported MIME (image/svg+xml)
    let openai_svg = json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [
                { "type": "image_url", "image_url": { "url": "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=" } }
            ]
        }]
    });
    assert!(parse_chat_completion_request(&serde_json::to_vec(&openai_svg).unwrap()).is_err());

    // Reject > MAX_IMAGES_PER_REQUEST
    let too_many: Vec<Value> = (0..=MAX_IMAGES_PER_REQUEST)
        .map(|_| json!({ "type": "image_url", "image_url": { "url": data_uri } }))
        .collect();
    let openai_overflow = json!({
        "model": "gpt-4o",
        "messages": [{ "role": "user", "content": too_many }]
    });
    assert!(parse_chat_completion_request(&serde_json::to_vec(&openai_overflow).unwrap()).is_err());

    // 2. OpenAI Responses API
    let store = ResponseStateStore::default();
    let vault = ReasoningVault::default();
    let resp_ok = json!({
        "model": "gpt-4o",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [
                { "type": "input_text", "text": "Inspect" },
                { "type": "input_image", "image_url": data_uri }
            ]
        }]
    });
    let parsed_resp =
        parse_responses_request(&serde_json::to_vec(&resp_ok).unwrap(), &store, &vault).unwrap();
    assert_eq!(parsed_resp.canonical.messages[0].images.len(), 1);

    let resp_ssrf = json!({
        "model": "gpt-4o",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_image", "image_url": "https://evil.example/x.png" }]
        }]
    });
    assert!(
        parse_responses_request(&serde_json::to_vec(&resp_ssrf).unwrap(), &store, &vault).is_err()
    );

    // 3. Anthropic Messages API
    let anth_ok = json!({
        "model": "claude-sonnet-4-5",
        "messages": [{
            "role": "user",
            "content": [
                { "type": "text", "text": "What is this?" },
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": TINY_PNG_B64
                    }
                }
            ]
        }]
    });
    let parsed_anth = parse_messages_request(&serde_json::to_vec(&anth_ok).unwrap()).unwrap();
    assert_eq!(parsed_anth.messages[0].images.len(), 1);

    let anth_url = json!({
        "model": "claude-sonnet-4-5",
        "messages": [{
            "role": "user",
            "content": [{
                "type": "image",
                "source": { "type": "url", "url": "https://evil.example/img.png" }
            }]
        }]
    });
    assert!(parse_messages_request(&serde_json::to_vec(&anth_url).unwrap()).is_err());

    // 4. Gemini generateContent API
    let gem_ok = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": "Check pixel" },
                { "inlineData": { "mimeType": "image/png", "data": TINY_PNG_B64 } }
            ]
        }]
    });
    let parsed_gem = parse_gemini_request(
        "gemini-2.5-pro",
        false,
        &serde_json::to_vec(&gem_ok).unwrap(),
        &vault,
    )
    .unwrap();
    assert_eq!(parsed_gem.messages[0].images.len(), 1);

    let gem_remote = json!({
        "contents": [{
            "role": "user",
            "parts": [{ "fileData": { "mimeType": "image/png", "fileUri": "https://evil.example/a.png" } }]
        }]
    });
    assert!(
        parse_gemini_request(
            "gemini-2.5-pro",
            false,
            &serde_json::to_vec(&gem_remote).unwrap(),
            &vault
        )
        .is_err()
    );
}

#[test]
fn multimodal_forwarding_shapes_acp_and_vscode_lm() {
    let img = ImageAttachment {
        media_type: "image/png".to_owned(),
        data_base64: TINY_PNG_B64.to_owned(),
    };
    let blocks = build_acp_prompt_blocks("Look at this", std::slice::from_ref(&img));
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert_eq!(blocks[1]["data"], TINY_PNG_B64);

    let req = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage {
            role: CanonicalRole::User,
            content: "Look at this".to_owned(),
            tool_calls: Vec::new(),
            tool_result: None,
            reasoning_signatures: Vec::new(),
            images: vec![img],
        }],
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    let body = vscode_lm::build_request_body(&req, ToolBridgeMode::Auto);
    let content_arr = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content_arr.len(), 2);
    assert_eq!(content_arr[0]["type"], "text");
    assert_eq!(content_arr[1]["type"], "image_url");
    assert!(
        content_arr[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_acp_config_and_gemini_cli_stream_and_xml_tool_bridge() {
    use std::os::unix::fs::PermissionsExt;

    let codex_cfg = AcpConfig::codex();
    assert_eq!(codex_cfg.backend, BackendId::CodexAcp);
    assert_eq!(codex_cfg.program, "codex-acp");

    let dir = TempDir::new().unwrap();
    let fake_gemini = dir.path().join("fake-gemini.sh");
    let script = r#"#!/bin/sh
printf '%s\n' '{"type":"message","role":"assistant","content":"<tool_call>{\"name\":\"add\",\"arguments\":{\"a\":17,\"b\":25}}</tool_call>","delta":true}'
printf '%s\n' '{"type":"result","status":"success","stats":{"input_tokens":12,"output_tokens":7}}'
"#;
    fs::write(&fake_gemini, script).unwrap();
    let mut perms = fs::metadata(&fake_gemini).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_gemini, perms).unwrap();

    let backend = GeminiCliBackend::new(fake_gemini.to_string_lossy().into_owned());
    let req = CanonicalRequest {
        model: "gemini-2.5-pro".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "Add 17 + 25")],
        stream: true,
        max_tokens: None,
        tools: vec![ToolDefinition {
            name: "add".to_owned(),
            description: Some("Add two integers".to_owned()),
            input_schema: json!({
                "type": "object",
                "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } },
                "required": ["a", "b"]
            }),
        }],
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };

    let mut rx = backend.complete(req).await.unwrap();
    let mut tool_name = None;
    let mut tool_args = String::new();
    let mut usage = Usage::default();
    let mut stop_reason = None;

    while let Some(ev) = rx.recv().await {
        match ev.unwrap() {
            CanonicalEvent::ToolCallStart { name, .. } => tool_name = Some(name),
            CanonicalEvent::ToolCallDelta { arguments_json, .. } => {
                tool_args.push_str(&arguments_json)
            }
            CanonicalEvent::Usage(u) => usage = u,
            CanonicalEvent::Done { stop_reason: sr } => stop_reason = Some(sr),
            _ => {}
        }
    }

    assert_eq!(tool_name.as_deref(), Some("add"));
    let parsed_args: Value = serde_json::from_str(&tool_args).unwrap();
    assert_eq!(parsed_args["a"], 17);
    assert_eq!(parsed_args["b"], 25);
    assert_eq!(usage.input_tokens, 12);
    assert_eq!(usage.output_tokens, 7);
    assert_eq!(stop_reason, Some(StopReason::ToolUse));
}

#[tokio::test]
async fn hybrid_preroute_routes_short_turns_locally_and_falls_back_pre_stream() {
    let local_hits = Arc::new(AtomicUsize::new(0));
    let local_hits_srv = Arc::clone(&local_hits);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_body: Json<Value>| {
            let hits = Arc::clone(&local_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": "chatcmpl-local",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "local-ok" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 5, "completion_tokens": 2 }
                }))
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = LocalPreRouteConfig {
        enabled: true,
        url: format!("http://{addr}/v1/chat/completions"),
        model: "qwen2.5-coder:3b".to_owned(),
        token: None,
        max_prompt_chars: 120,
        max_messages: 4,
        allow_tools: false,
        allow_structured: false,
        timeout_secs: 2,
    };

    // Validate config rejects non-loopback hybrid URLs
    let bad_cfg = SubrunConfig {
        local_preroute: Some(LocalPreRouteConfig {
            url: "http://192.168.1.50:11434/v1/chat/completions".to_owned(),
            ..cfg.clone()
        }),
        ..Default::default()
    };
    assert!(bad_cfg.validate().is_err());

    let fallback_hits = Arc::new(AtomicUsize::new(0));
    let hybrid = HybridPreRouteBackend::new(
        cfg.clone(),
        CountingFallbackBackend {
            calls: Arc::clone(&fallback_hits),
            reply: "subscription-ok".to_owned(),
        },
    )
    .unwrap();

    // Case 1: Short plain turn -> routed locally
    let short_req = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "Ping?")],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    assert!(is_eligible_for_local_preroute(&short_req, &cfg));
    let mut rx = hybrid.complete(short_req).await.unwrap();
    let mut text = String::new();
    while let Some(ev) = rx.recv().await {
        if let CanonicalEvent::TextDelta(d) = ev.unwrap() {
            text.push_str(&d);
        }
    }
    assert_eq!(text, "local-ok");
    assert_eq!(local_hits.load(Ordering::SeqCst), 1);
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 0);

    // Case 2: Long prompt -> bypasses local and hits subscription fallback
    let long_req = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "x".repeat(200))],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    assert!(!is_eligible_for_local_preroute(&long_req, &cfg));
    let mut rx2 = hybrid.complete(long_req).await.unwrap();
    let mut text2 = String::new();
    while let Some(ev) = rx2.recv().await {
        if let CanonicalEvent::TextDelta(d) = ev.unwrap() {
            text2.push_str(&d);
        }
    }
    assert_eq!(text2, "subscription-ok");
    assert_eq!(local_hits.load(Ordering::SeqCst), 1);
    assert_eq!(fallback_hits.load(Ordering::SeqCst), 1);

    // Case 3: Vision image -> ineligible, goes to subscription fallback
    let vision_req = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage {
            role: CanonicalRole::User,
            content: "Look".to_owned(),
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
    assert!(!is_eligible_for_local_preroute(&vision_req, &cfg));

    srv.abort();

    // Case 4: Unreachable local server -> graceful pre-stream fallback
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);

    let fallback_hits2 = Arc::new(AtomicUsize::new(0));
    let hybrid_dead = HybridPreRouteBackend::new(
        LocalPreRouteConfig {
            url: format!("http://{dead_addr}/v1/chat/completions"),
            ..cfg
        },
        CountingFallbackBackend {
            calls: Arc::clone(&fallback_hits2),
            reply: "fallback-after-dead-local".to_owned(),
        },
    )
    .unwrap();
    let short_req2 = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "Still alive?")],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    let mut rx3 = hybrid_dead.complete(short_req2).await.unwrap();
    let mut text3 = String::new();
    while let Some(ev) = rx3.recv().await {
        if let CanonicalEvent::TextDelta(d) = ev.unwrap() {
            text3.push_str(&d);
        }
    }
    assert_eq!(text3, "fallback-after-dead-local");
    assert_eq!(fallback_hits2.load(Ordering::SeqCst), 1);
}
