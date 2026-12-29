use subrun::backend::acp::{AcpLineAction, parse_acp_line};
use subrun::backend::claude_cli::ClaudeStreamParser;
use subrun::backend::render_prompt;
use subrun::backend::vscode_lm::parse_openai_sse_line;
use subrun::domain::{
    BackendError, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, StopReason,
    StreamPhase, StreamTransitionError, TargetHost, Usage,
};
use subrun::launcher::build_child_env;
use subrun::protocol::anthropic::{
    AnthropicStreamEncoder, encode_non_streaming_response as anthropic_non_streaming,
    parse_messages_request,
};
use subrun::protocol::openai::{
    OpenAiStreamEncoder, encode_non_streaming_response as openai_non_streaming,
    parse_chat_completion_request,
};
use subrun::proxy::ca::CaBundlePaths;
use subrun::proxy::mitm::{ConnectTarget, parse_connect_request_line};

#[test]
fn target_host_allowlist_accepts_known_ai_hosts_and_rejects_others() {
    assert_eq!(TargetHost::parse("api.openai.com"), Some(TargetHost::OpenAi));
    assert_eq!(
        TargetHost::parse("API.OPENAI.COM:443"),
        Some(TargetHost::OpenAi)
    );
    assert_eq!(
        TargetHost::parse("api.anthropic.com.:443"),
        Some(TargetHost::Anthropic)
    );
    assert_eq!(
        TargetHost::parse("generativelanguage.googleapis.com:443"),
        Some(TargetHost::Gemini)
    );

    assert_eq!(TargetHost::parse("example.com:443"), None);
    assert_eq!(TargetHost::parse("evil-api.openai.com:443"), None);
    assert_eq!(TargetHost::parse("api.openai.com.evil.com:443"), None);
    assert_eq!(TargetHost::parse("[::1]:443"), None);
}

#[test]
fn stream_phase_enforces_valid_transitions() {
    let mut phase = StreamPhase::Pending;
    assert_eq!(phase.advance_block(), Err(StreamTransitionError::CannotAdvance(StreamPhase::Pending)));
    assert_eq!(phase.start_streaming(), Ok(0));
    assert_eq!(phase.active_block(), Some(0));
    assert_eq!(phase.start_streaming(), Err(StreamTransitionError::CannotStart(StreamPhase::Streaming { block_idx: 0 })));
    assert_eq!(phase.advance_block(), Ok(1));
    assert_eq!(phase.close(), Ok(Some(1)));
    assert!(phase.is_closed());
    assert_eq!(phase.ensure_streaming(), Err(StreamTransitionError::CannotEmitDelta(StreamPhase::Closed)));
    assert_eq!(phase.close(), Err(StreamTransitionError::AlreadyClosed));

    let mut empty = StreamPhase::Pending;
    assert_eq!(empty.close(), Ok(None));
    assert!(empty.is_closed());
}

#[test]
fn parse_openai_request_merges_system_and_text_parts() {
    let body = br#"{
        "model": "gpt-4o",
        "stream": true,
        "max_tokens": 128,
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": [{"type": "text", "text": "Hello"}, {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}, {"type": "text", "text": "world"}]},
            {"role": "assistant", "content": "Hi"}
        ]
    }"#;

    let req = parse_chat_completion_request(body).unwrap();
    assert_eq!(req.model, "gpt-4o");
    assert!(req.stream);
    assert_eq!(req.max_tokens, Some(128));
    assert_eq!(req.system.as_deref(), Some("Be brief."));
    assert_eq!(req.messages.len(), 2);
    assert_eq!(req.messages[0].role, CanonicalRole::User);
    assert_eq!(req.messages[0].content, "Hello\nworld");
    assert_eq!(req.messages[1].role, CanonicalRole::Assistant);
}

#[test]
fn parse_anthropic_request_handles_string_and_block_array_system() {
    let string_sys = br#"{
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "system": "System string",
        "messages": [{"role": "user", "content": "Ping"}]
    }"#;
    let req1 = parse_messages_request(string_sys).unwrap();
    assert_eq!(req1.system.as_deref(), Some("System string"));
    assert_eq!(req1.messages[0].content, "Ping");

    let array_sys = br#"{
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "stream": true,
        "system": [
            {"type": "text", "text": "Rule 1"},
            {"type": "text", "text": "Rule 2"}
        ],
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "Question"}]}
        ]
    }"#;
    let req2 = parse_messages_request(array_sys).unwrap();
    assert!(req2.stream);
    assert_eq!(req2.system.as_deref(), Some("Rule 1\n\nRule 2"));
    assert_eq!(req2.messages[0].content, "Question");
}

#[test]
fn openai_stream_and_json_encoding() {
    let mut enc = OpenAiStreamEncoder::new("chatcmpl-1".to_owned(), "gpt-4o".to_owned(), 42);
    let first = enc
        .encode_event(CanonicalEvent::TextDelta("Hel".to_owned()))
        .unwrap();
    assert_eq!(first.len(), 2);
    assert!(first[0].contains("\"role\":\"assistant\""));
    assert!(first[1].contains("\"content\":\"Hel\""));

    let _ = enc
        .encode_event(CanonicalEvent::Usage(Usage {
            input_tokens: 10,
            output_tokens: 5,
        }))
        .unwrap();
    let done = enc
        .encode_event(CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn,
        })
        .unwrap();
    assert_eq!(done.len(), 2);
    assert!(done[0].contains("\"finish_reason\":\"stop\""));
    assert!(done[0].contains("\"total_tokens\":15"));
    assert_eq!(done[1], "data: [DONE]\n\n");
    assert!(enc.phase().is_closed());

    let json = openai_non_streaming(
        "chatcmpl-1",
        "gpt-4o",
        42,
        "Hello".to_owned(),
        Usage {
            input_tokens: 3,
            output_tokens: 2,
        },
        StopReason::MaxTokens,
    );
    assert_eq!(json["choices"][0]["message"]["content"], "Hello");
    assert_eq!(json["choices"][0]["finish_reason"], "length");
    assert_eq!(json["usage"]["total_tokens"], 5);
}

#[test]
fn anthropic_stream_and_json_encoding() {
    let mut enc = AnthropicStreamEncoder::new("msg_1".to_owned(), "claude-sonnet-4-5".to_owned());
    let start = enc.start_events();
    assert_eq!(start.len(), 1);
    assert!(start[0].starts_with("event: message_start\n"));

    let first = enc
        .encode_event(CanonicalEvent::TextDelta("Hi".to_owned()))
        .unwrap();
    assert_eq!(first.len(), 2);
    assert!(first[0].starts_with("event: content_block_start\n"));
    assert!(first[1].starts_with("event: content_block_delta\n"));
    assert!(first[1].contains("\"text\":\"Hi\""));

    let _ = enc
        .encode_event(CanonicalEvent::Usage(Usage {
            input_tokens: 4,
            output_tokens: 7,
        }))
        .unwrap();
    let done = enc
        .encode_event(CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn,
        })
        .unwrap();
    assert_eq!(done.len(), 3);
    assert!(done[0].starts_with("event: content_block_stop\n"));
    assert!(done[1].starts_with("event: message_delta\n"));
    assert!(done[1].contains("\"stop_reason\":\"end_turn\""));
    assert!(done[1].contains("\"output_tokens\":7"));
    assert!(done[2].starts_with("event: message_stop\n"));

    let json = anthropic_non_streaming(
        "msg_1",
        "claude-sonnet-4-5",
        "Hi there".to_owned(),
        Usage {
            input_tokens: 4,
            output_tokens: 7,
        },
        StopReason::EndTurn,
    );
    assert_eq!(json["content"][0]["text"], "Hi there");
    assert_eq!(json["stop_reason"], "end_turn");
    assert_eq!(json["usage"]["output_tokens"], 7);
}

#[test]
fn acp_parser_ignores_pre_prompt_warnings_and_emits_active_deltas() {
    let warning = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"skill budget warning"}}}}"#;
    assert_eq!(parse_acp_line(warning, None), AcpLineAction::Ignore);

    let active_delta = parse_acp_line(warning, Some(3));
    assert_eq!(
        active_delta,
        AcpLineAction::TextDelta("skill budget warning".to_owned())
    );

    let non_text = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"image","data":"abc"}}}}"#;
    assert_eq!(parse_acp_line(non_text, Some(3)), AcpLineAction::Ignore);

    let complete = r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","usage":{"inputTokens":9,"outputTokens":4}}}"#;
    assert_eq!(
        parse_acp_line(complete, Some(3)),
        AcpLineAction::PromptComplete {
            usage: Some(Usage {
                input_tokens: 9,
                output_tokens: 4
            }),
            stop_reason: StopReason::EndTurn
        }
    );

    let err_line = r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"boom"}}"#;
    assert_eq!(
        parse_acp_line(err_line, Some(3)),
        AcpLineAction::PromptError("boom".to_owned())
    );
}

#[test]
fn claude_parser_prefers_stream_events_falls_back_to_assistant_and_surfaces_errors() {
    let mut parser = ClaudeStreamParser::default();
    let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}}"#;
    let assistant_dup = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello"}]}}"#;
    let result = r#"{"type":"result","is_error":false,"usage":{"input_tokens":5,"output_tokens":2},"stop_reason":"end_turn"}"#;

    assert_eq!(
        parser.parse_line(delta).unwrap(),
        vec![CanonicalEvent::TextDelta("Hello".to_owned())]
    );
    assert!(parser.parse_line(assistant_dup).unwrap().is_empty());
    assert_eq!(
        parser.parse_line(result).unwrap(),
        vec![
            CanonicalEvent::Usage(Usage {
                input_tokens: 5,
                output_tokens: 2
            }),
            CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn
            }
        ]
    );

    let mut fallback = ClaudeStreamParser::default();
    assert_eq!(
        fallback.parse_line(assistant_dup).unwrap(),
        vec![CanonicalEvent::TextDelta("Hello".to_owned())]
    );

    let mut err_parser = ClaudeStreamParser::default();
    let err_result = r#"{"type":"result","is_error":true,"result":"auth expired"}"#;
    match err_parser.parse_line(err_result) {
        Err(BackendError::Protocol(msg)) => assert_eq!(msg, "auth expired"),
        other => panic!("expected Protocol error, got {other:?}"),
    }
}

#[test]
fn vscode_lm_sse_parser_extracts_deltas_and_finish() {
    let mut usage = Usage::default();
    let chunk = r#"data: {"choices":[{"delta":{"content":"ok"},"finish_reason":null}]}"#;
    assert_eq!(
        parse_openai_sse_line(chunk, &mut usage).unwrap(),
        vec![CanonicalEvent::TextDelta("ok".to_owned())]
    );
    let done = r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
    assert_eq!(
        parse_openai_sse_line(done, &mut usage).unwrap(),
        vec![
            CanonicalEvent::Usage(Usage {
                input_tokens: 3,
                output_tokens: 1
            }),
            CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn
            }
        ]
    );
}

#[test]
fn connect_parser_and_env_builder_and_prompt_renderer() {
    assert_eq!(
        parse_connect_request_line("CONNECT api.openai.com:443 HTTP/1.1\r\n"),
        Some(ConnectTarget {
            host: "api.openai.com".to_owned(),
            port: 443
        })
    );
    assert_eq!(
        parse_connect_request_line("CONNECT [::1]:8443 HTTP/1.1\r\n"),
        Some(ConnectTarget {
            host: "::1".to_owned(),
            port: 8443
        })
    );
    assert_eq!(
        parse_connect_request_line("GET http://api.openai.com/v1/models HTTP/1.1\r\n"),
        None
    );

    let bundle = CaBundlePaths {
        ca_pem_path: "/tmp/subrun-ca.pem".into(),
        merged_bundle_path: "/tmp/subrun-ca-bundle.pem".into(),
    };
    let full = build_child_env(8787, 8788, &bundle, false);
    assert!(full.iter().any(|(k, v)| k == "OPENAI_BASE_URL" && v == "http://127.0.0.1:8787/v1"));
    assert!(full.iter().any(|(k, v)| k == "ANTHROPIC_BASE_URL" && v == "http://127.0.0.1:8787"));
    assert!(full.iter().any(|(k, v)| k == "NODE_USE_ENV_PROXY" && v == "1"));
    assert!(full.iter().any(|(k, v)| k == "NO_PROXY" && v == "127.0.0.1,localhost"));

    let mitm_only = build_child_env(8787, 8788, &bundle, true);
    assert!(!mitm_only.iter().any(|(k, _)| k == "OPENAI_BASE_URL"));
    assert!(!mitm_only.iter().any(|(k, _)| k == "ANTHROPIC_BASE_URL"));
    assert!(mitm_only.iter().any(|(k, v)| k == "HTTPS_PROXY" && v == "http://127.0.0.1:8788"));

    let single = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage {
            role: CanonicalRole::User,
            content: "Hello".to_owned(),
        }],
        stream: false,
        max_tokens: None,
    };
    assert_eq!(render_prompt(&single), "Hello");
}
