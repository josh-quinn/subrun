use serde_json::json;
use subrun::backend::acp::{AcpLineAction, parse_acp_line};
use subrun::backend::claude_cli::ClaudeStreamParser;
use subrun::backend::render_prompt;
use subrun::backend::vscode_lm::parse_openai_sse_line;
use subrun::domain::{
    BackendError, BlockKind, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    OutputFormat, StopReason, StreamPhase, StreamTransitionError, TargetHost, ToolCall, ToolChoice,
    Usage,
};
use subrun::hooks::{build_electron_args, spki_pin_sha256_base64, write_tier3_hooks};
use subrun::launcher::{
    DEFAULT_VSCODE_LM_URL, ExecOptions, LauncherError, ServeOptions, build_child_env,
    build_configured_backend, build_tier3_env, resolve_vscode_lm_token,
};
use subrun::protocol::ProtocolError;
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
    assert_eq!(
        TargetHost::parse("api.openai.com"),
        Some(TargetHost::OpenAi)
    );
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
    assert_eq!(
        phase.advance_block(),
        Err(StreamTransitionError::CannotAdvance(StreamPhase::Pending))
    );
    assert_eq!(phase.start_streaming(), Ok(0));
    assert_eq!(phase.active_block(), Some(0));
    assert_eq!(
        phase.start_streaming(),
        Err(StreamTransitionError::CannotStart(StreamPhase::Streaming {
            block_idx: 0,
            kind: BlockKind::Text,
        }))
    );
    assert_eq!(phase.advance_block(), Ok(1));
    assert_eq!(phase.close(), Ok(Some(1)));
    assert!(phase.is_closed());
    assert_eq!(
        phase.ensure_streaming(),
        Err(StreamTransitionError::CannotEmitDelta(StreamPhase::Closed))
    );
    assert_eq!(phase.close(), Err(StreamTransitionError::AlreadyClosed));

    let mut empty = StreamPhase::Pending;
    assert_eq!(empty.close(), Ok(None));
    assert!(empty.is_closed());
}

#[test]
fn stream_phase_enforces_multi_block_tool_transitions() {
    let mut phase = StreamPhase::Pending;
    assert_eq!(phase.ensure_text_block(), Ok((0, true)));
    assert_eq!(
        phase.start_tool_call_block(),
        Err(StreamTransitionError::CannotStart(StreamPhase::Streaming {
            block_idx: 0,
            kind: BlockKind::Text,
        }))
    );
    assert_eq!(
        phase.ensure_tool_call_block(),
        Err(StreamTransitionError::InvalidBlockKind {
            expected: BlockKind::ToolCall,
            phase: StreamPhase::Streaming {
                block_idx: 0,
                kind: BlockKind::Text,
            },
        })
    );
    assert_eq!(phase.close_active_block(), Ok(0));
    assert_eq!(phase, StreamPhase::BetweenBlocks { next_block_idx: 1 });
    assert_eq!(phase.start_tool_call_block(), Ok(1));
    assert_eq!(
        phase.ensure_text_block(),
        Err(StreamTransitionError::InvalidBlockKind {
            expected: BlockKind::Text,
            phase: StreamPhase::Streaming {
                block_idx: 1,
                kind: BlockKind::ToolCall,
            },
        })
    );
    assert_eq!(phase.ensure_tool_call_block(), Ok(1));
    assert_eq!(phase.close_active_block(), Ok(1));
    assert_eq!(phase.start_tool_call_block(), Ok(2));
    assert_eq!(phase.close_active_block(), Ok(2));
    assert_eq!(phase.close(), Ok(None));
    assert!(phase.is_closed());
    assert_eq!(
        phase.close_active_block(),
        Err(StreamTransitionError::NoActiveBlock(StreamPhase::Closed))
    );
}

#[test]
fn parse_openai_request_merges_system_and_text_parts() {
    let body = br#"{
        "model": "gpt-4o",
        "stream": true,
        "max_tokens": 128,
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": [{"type": "text", "text": "Hello"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}}, {"type": "text", "text": "world"}]},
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
    assert_eq!(req.messages[0].images.len(), 1);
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
        Vec::new(),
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
        Vec::new(),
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
    let assistant_dup =
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello"}]}}"#;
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
    assert!(
        full.iter()
            .any(|(k, v)| k == "OPENAI_BASE_URL" && v == "http://127.0.0.1:8787/v1")
    );
    assert!(
        full.iter()
            .any(|(k, v)| k == "ANTHROPIC_BASE_URL" && v == "http://127.0.0.1:8787")
    );
    assert!(
        full.iter()
            .any(|(k, v)| k == "NODE_USE_ENV_PROXY" && v == "1")
    );
    assert!(
        full.iter()
            .any(|(k, v)| k == "NO_PROXY" && v == "127.0.0.1,localhost")
    );

    let mitm_only = build_child_env(8787, 8788, &bundle, true);
    assert!(!mitm_only.iter().any(|(k, _)| k == "OPENAI_BASE_URL"));
    assert!(!mitm_only.iter().any(|(k, _)| k == "ANTHROPIC_BASE_URL"));
    assert!(
        mitm_only
            .iter()
            .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://127.0.0.1:8788")
    );

    let single = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "Hello")],
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    assert_eq!(render_prompt(&single), "Hello");
}

#[test]
fn openai_parses_tools_choices_tool_messages_and_response_format() {
    let body = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Lookup weather",
                    "parameters": {
                        "type": "object",
                        "properties": { "city": { "type": "string" } },
                        "required": ["city"]
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "add_numbers",
                    "parameters": {
                        "type": "object",
                        "properties": { "a": { "type": "number" }, "b": { "type": "number" } }
                    }
                }
            }
        ],
        "tool_choice": {
            "type": "function",
            "function": { "name": "get_weather" }
        },
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "weather_report",
                "strict": true,
                "schema": { "type": "object", "required": ["city"] }
            }
        },
        "messages": [
            { "role": "user", "content": "Weather in Dublin?" },
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "arguments": "{\"city\":\"Dublin\"}"
                    }
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "call_abc",
                "content": "15C rainy"
            }
        ]
    }))
    .unwrap();

    let req = parse_chat_completion_request(&body).unwrap();
    assert_eq!(req.tools.len(), 2);
    assert_eq!(req.tool_choice, ToolChoice::Tool("get_weather".to_owned()));
    assert_eq!(
        req.effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        vec!["get_weather"]
    );
    assert_eq!(
        req.output_format,
        OutputFormat::JsonSchema {
            name: "weather_report".to_owned(),
            schema: json!({ "type": "object", "required": ["city"] }),
            strict: true,
        }
    );
    assert_eq!(req.messages[1].tool_calls.len(), 1);
    assert_eq!(req.messages[1].tool_calls[0].id, "call_abc");
    assert_eq!(req.messages[1].tool_calls[0].name, "get_weather");
    assert_eq!(
        req.messages[1].tool_calls[0].arguments,
        json!({ "city": "Dublin" })
    );
    let tr = req.messages[2].tool_result.as_ref().unwrap();
    assert_eq!(tr.tool_call_id, "call_abc");
    assert_eq!(tr.content, "15C rainy");
    assert!(!tr.is_error);

    let mut none_req = req.clone();
    none_req.tool_choice = ToolChoice::None;
    assert!(none_req.effective_tools().is_empty());

    let mut req_choice = req;
    req_choice.tool_choice = ToolChoice::Required;
    assert_eq!(req_choice.effective_tools().len(), 2);

    let json_obj_body = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "tool_choice": "auto",
        "response_format": { "type": "json_object" },
        "messages": [{ "role": "user", "content": "Return JSON" }]
    }))
    .unwrap();
    let json_obj_req = parse_chat_completion_request(&json_obj_body).unwrap();
    assert_eq!(json_obj_req.output_format, OutputFormat::JsonObject);
    assert!(json_obj_req.effective_tools().is_empty());
}

#[test]
fn openai_rejects_invalid_tool_definitions_and_choices() {
    let missing_name = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "type": "function", "function": {} }]
    }))
    .unwrap();
    assert!(matches!(
        parse_chat_completion_request(&missing_name),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let bad_forced_choice = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "type": "function", "function": { "name": "ping" } }],
        "tool_choice": { "type": "function", "function": {} }
    }))
    .unwrap();
    assert!(matches!(
        parse_chat_completion_request(&bad_forced_choice),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let unknown_forced_choice = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "type": "function", "function": { "name": "ping" } }],
        "tool_choice": { "type": "function", "function": { "name": "missing_tool" } }
    }))
    .unwrap();
    assert!(matches!(
        parse_chat_completion_request(&unknown_forced_choice),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let bad_assistant_args = serde_json::to_vec(&json!({
        "messages": [
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "ping", "arguments": "{not-json" }
                }]
            }
        ]
    }))
    .unwrap();
    assert!(matches!(
        parse_chat_completion_request(&bad_assistant_args),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let missing_tool_call_id = serde_json::to_vec(&json!({
        "messages": [{ "role": "tool", "content": "ok" }]
    }))
    .unwrap();
    assert!(matches!(
        parse_chat_completion_request(&missing_tool_call_id),
        Err(ProtocolError::InvalidRequest(_))
    ));
}

#[tokio::test]
async fn openai_stream_and_collected_response_encode_parallel_tool_calls() {
    let mut enc = OpenAiStreamEncoder::new("chatcmpl-t".to_owned(), "gpt-4o".to_owned(), 7);
    let intro = enc
        .encode_event(CanonicalEvent::TextDelta("Checking ".to_owned()))
        .unwrap();
    assert!(intro[0].contains("\"role\":\"assistant\""));

    let tc0_start = enc
        .encode_event(CanonicalEvent::ToolCallStart {
            index: 0,
            id: "call_0".to_owned(),
            name: "get_weather".to_owned(),
        })
        .unwrap();
    assert_eq!(tc0_start.len(), 1);
    let tc0_val: serde_json::Value =
        serde_json::from_str(tc0_start[0].strip_prefix("data: ").unwrap().trim()).unwrap();
    assert!(tc0_val["choices"][0]["delta"].get("role").is_none());
    assert_eq!(
        tc0_val["choices"][0]["delta"]["tool_calls"][0],
        json!({
            "index": 0,
            "id": "call_0",
            "type": "function",
            "function": { "name": "get_weather", "arguments": "" }
        })
    );

    let tc0_delta = enc
        .encode_event(CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{\"city\":\"Dublin\"}".to_owned(),
        })
        .unwrap();
    let tc0_dval: serde_json::Value =
        serde_json::from_str(tc0_delta[0].strip_prefix("data: ").unwrap().trim()).unwrap();
    assert_eq!(tc0_dval["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
    assert_eq!(
        tc0_dval["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
        "{\"city\":\"Dublin\"}"
    );
    assert!(
        enc.encode_event(CanonicalEvent::ToolCallEnd { index: 0 })
            .unwrap()
            .is_empty()
    );

    let tc1_start = enc
        .encode_event(CanonicalEvent::ToolCallStart {
            index: 1,
            id: "call_1".to_owned(),
            name: "add_numbers".to_owned(),
        })
        .unwrap();
    let tc1_val: serde_json::Value =
        serde_json::from_str(tc1_start[0].strip_prefix("data: ").unwrap().trim()).unwrap();
    assert_eq!(tc1_val["choices"][0]["delta"]["tool_calls"][0]["index"], 1);
    assert_eq!(
        tc1_val["choices"][0]["delta"]["tool_calls"][0]["id"],
        "call_1"
    );
    let _ = enc
        .encode_event(CanonicalEvent::ToolCallEnd { index: 1 })
        .unwrap();
    let done = enc
        .encode_event(CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse,
        })
        .unwrap();
    assert!(done[0].contains("\"finish_reason\":\"tool_calls\""));
    assert_eq!(done[1], "data: [DONE]\n\n");

    // Verify tool-only stream emits role: "assistant" on first ToolCallStart with index 0.
    let mut tool_only_enc =
        OpenAiStreamEncoder::new("chatcmpl-only".to_owned(), "gpt-4o".to_owned(), 8);
    let first_call = tool_only_enc
        .encode_event(CanonicalEvent::ToolCallStart {
            index: 0,
            id: "call_x".to_owned(),
            name: "ping".to_owned(),
        })
        .unwrap();
    let first_val: serde_json::Value =
        serde_json::from_str(first_call[0].strip_prefix("data: ").unwrap().trim()).unwrap();
    assert_eq!(first_val["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(first_val["choices"][0]["delta"]["content"], json!(null));
    assert_eq!(
        first_val["choices"][0]["delta"]["tool_calls"][0]["index"],
        0
    );

    // Verify collect_non_streaming aggregates parallel calls and defaults empty args to {}.
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tx.send(Ok(CanonicalEvent::ToolCallStart {
        index: 0,
        id: "call_0".to_owned(),
        name: "get_weather".to_owned(),
    }))
    .await
    .unwrap();
    tx.send(Ok(CanonicalEvent::ToolCallDelta {
        index: 0,
        arguments_json: "{\"city\":".to_owned(),
    }))
    .await
    .unwrap();
    tx.send(Ok(CanonicalEvent::ToolCallDelta {
        index: 0,
        arguments_json: "\"Cork\"}".to_owned(),
    }))
    .await
    .unwrap();
    tx.send(Ok(CanonicalEvent::ToolCallEnd { index: 0 }))
        .await
        .unwrap();
    tx.send(Ok(CanonicalEvent::ToolCallStart {
        index: 1,
        id: "call_1".to_owned(),
        name: "noop".to_owned(),
    }))
    .await
    .unwrap();
    tx.send(Ok(CanonicalEvent::ToolCallEnd { index: 1 }))
        .await
        .unwrap();
    tx.send(Ok(CanonicalEvent::Usage(Usage {
        input_tokens: 11,
        output_tokens: 6,
    })))
    .await
    .unwrap();
    tx.send(Ok(CanonicalEvent::Done {
        stop_reason: StopReason::ToolUse,
    }))
    .await
    .unwrap();
    drop(tx);

    let collected = subrun::protocol::sse::collect_non_streaming(rx)
        .await
        .unwrap();
    assert_eq!(
        collected.tool_calls,
        vec![
            ToolCall {
                id: "call_0".to_owned(),
                name: "get_weather".to_owned(),
                arguments: json!({ "city": "Cork" }),
            },
            ToolCall {
                id: "call_1".to_owned(),
                name: "noop".to_owned(),
                arguments: json!({}),
            },
        ]
    );

    let resp = openai_non_streaming(
        "chatcmpl-t",
        "gpt-4o",
        7,
        collected.text,
        collected.tool_calls,
        collected.usage,
        collected.stop_reason,
    );
    assert_eq!(resp["choices"][0]["message"]["content"], json!(null));
    assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        "{\"city\":\"Cork\"}"
    );
    assert_eq!(
        resp["choices"][0]["message"]["tool_calls"][1]["function"]["arguments"],
        "{}"
    );
}

#[test]
fn anthropic_parses_tools_choices_tool_blocks_and_output_config() {
    let body = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "tools": [
            {
                "name": "get_weather",
                "description": "Lookup weather",
                "input_schema": {
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"]
                }
            },
            {
                "name": "add_numbers",
                "input_schema": { "type": "object" }
            }
        ],
        "tool_choice": { "type": "tool", "name": "get_weather" },
        "output_config": {
            "format": {
                "type": "json_schema",
                "name": "weather_out",
                "schema": { "type": "object", "required": ["temp"] }
            }
        },
        "messages": [
            { "role": "user", "content": "Weather?" },
            {
                "role": "assistant",
                "content": [
                    { "type": "text", "text": "Checking." },
                    {
                        "type": "tool_use",
                        "id": "toolu_1",
                        "name": "get_weather",
                        "input": { "city": "Dublin" }
                    }
                ]
            },
            {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_1",
                        "content": [{ "type": "text", "text": "15C" }],
                        "is_error": true
                    },
                    { "type": "text", "text": "Now summarize." }
                ]
            }
        ]
    }))
    .unwrap();

    let req = parse_messages_request(&body).unwrap();
    assert_eq!(req.tools.len(), 2);
    assert_eq!(req.tool_choice, ToolChoice::Tool("get_weather".to_owned()));
    assert_eq!(
        req.output_format,
        OutputFormat::JsonSchema {
            name: "weather_out".to_owned(),
            schema: json!({ "type": "object", "required": ["temp"] }),
            strict: true,
        }
    );
    assert_eq!(req.messages.len(), 4);
    assert_eq!(req.messages[1].content, "Checking.");
    assert_eq!(req.messages[1].tool_calls.len(), 1);
    assert_eq!(req.messages[1].tool_calls[0].id, "toolu_1");
    assert_eq!(
        req.messages[1].tool_calls[0].arguments,
        json!({ "city": "Dublin" })
    );
    assert_eq!(req.messages[2].role, CanonicalRole::Tool);
    let tr = req.messages[2].tool_result.as_ref().unwrap();
    assert_eq!(tr.tool_call_id, "toolu_1");
    assert_eq!(tr.content, "15C");
    assert!(tr.is_error);
    assert_eq!(req.messages[3].role, CanonicalRole::User);
    assert_eq!(req.messages[3].content, "Now summarize.");

    let any_body = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "tools": [{ "name": "ping", "input_schema": { "type": "object" } }],
        "tool_choice": { "type": "any" },
        "output_config": { "format": { "type": "json_object" } },
        "messages": [{ "role": "user", "content": "hi" }]
    }))
    .unwrap();
    let any_req = parse_messages_request(&any_body).unwrap();
    assert_eq!(any_req.tool_choice, ToolChoice::Required);
    assert_eq!(any_req.output_format, OutputFormat::JsonObject);

    let none_body = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "tools": [{ "name": "ping", "input_schema": { "type": "object" } }],
        "tool_choice": { "type": "none" },
        "messages": [{ "role": "user", "content": "hi" }]
    }))
    .unwrap();
    let none_req = parse_messages_request(&none_body).unwrap();
    assert_eq!(none_req.tool_choice, ToolChoice::None);
    assert!(none_req.effective_tools().is_empty());
}

#[test]
fn anthropic_rejects_invalid_tools_and_unknown_tool_choice() {
    let missing_name = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "input_schema": { "type": "object" } }]
    }))
    .unwrap();
    assert!(matches!(
        parse_messages_request(&missing_name),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let non_object_schema = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "name": "ping", "input_schema": "bad" }]
    }))
    .unwrap();
    assert!(matches!(
        parse_messages_request(&non_object_schema),
        Err(ProtocolError::InvalidRequest(_))
    ));

    let unknown_choice = serde_json::to_vec(&json!({
        "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "name": "ping", "input_schema": { "type": "object" } }],
        "tool_choice": { "type": "tool", "name": "nope" }
    }))
    .unwrap();
    assert!(matches!(
        parse_messages_request(&unknown_choice),
        Err(ProtocolError::InvalidRequest(_))
    ));
}

#[test]
fn anthropic_stream_and_json_encode_parallel_tool_use_with_exact_ordering() {
    let mut enc = AnthropicStreamEncoder::new("msg_p".to_owned(), "claude-sonnet-4-5".to_owned());
    let mut frames = enc.start_events();
    frames.extend(
        enc.encode_event(CanonicalEvent::TextDelta("Working.".to_owned()))
            .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::ToolCallStart {
            index: 0,
            id: "toolu_0".to_owned(),
            name: "get_weather".to_owned(),
        })
        .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{\"city\":\"Dublin\"}".to_owned(),
        })
        .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::ToolCallEnd { index: 0 })
            .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::ToolCallStart {
            index: 1,
            id: "toolu_1".to_owned(),
            name: "add_numbers".to_owned(),
        })
        .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::ToolCallDelta {
            index: 1,
            arguments_json: "{\"a\":2,\"b\":3}".to_owned(),
        })
        .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::ToolCallEnd { index: 1 })
            .unwrap(),
    );
    frames.extend(
        enc.encode_event(CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse,
        })
        .unwrap(),
    );

    let event_names: Vec<&str> = frames
        .iter()
        .map(|f| f.lines().next().unwrap().strip_prefix("event: ").unwrap())
        .collect();
    assert_eq!(
        event_names,
        vec![
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    let stop_count = event_names
        .iter()
        .filter(|&&name| name == "content_block_stop")
        .count();
    assert_eq!(stop_count, 3);
    assert!(frames[1].contains("\"index\":0") && frames[1].contains("\"type\":\"text\""));
    assert!(frames[4].contains("\"index\":1") && frames[4].contains("\"type\":\"tool_use\""));
    assert!(frames[5].contains("\"type\":\"input_json_delta\""));
    assert!(frames[7].contains("\"index\":2") && frames[7].contains("\"id\":\"toolu_1\""));
    assert!(frames[10].contains("\"stop_reason\":\"tool_use\""));

    let json = anthropic_non_streaming(
        "msg_p",
        "claude-sonnet-4-5",
        String::new(),
        vec![
            ToolCall {
                id: "toolu_0".to_owned(),
                name: "get_weather".to_owned(),
                arguments: json!({ "city": "Dublin" }),
            },
            ToolCall {
                id: "toolu_1".to_owned(),
                name: "add_numbers".to_owned(),
                arguments: json!({ "a": 2, "b": 3 }),
            },
        ],
        Usage {
            input_tokens: 10,
            output_tokens: 8,
        },
        StopReason::ToolUse,
    );
    assert_eq!(json["content"].as_array().unwrap().len(), 2);
    assert_eq!(json["content"][0]["type"], "tool_use");
    assert_eq!(json["content"][0]["input"], json!({ "city": "Dublin" }));
    assert_eq!(json["content"][1]["name"], "add_numbers");
    assert_eq!(json["stop_reason"], "tool_use");
}

#[test]
fn serve_options_and_cli_expose_optional_transparent_and_bridge_flags() {
    let default_opts = ServeOptions {
        backend: Some(subrun::domain::BackendId::Claude),
        pool: None,
        config_path: None,
        tool_bridge: subrun::domain::ToolBridgeMode::Auto,
        bind: "127.0.0.1:0".to_owned(),
        mitm_bind: "127.0.0.1:0".to_owned(),
        transparent_bind: None,
        unix_bind: None,
        unix_mode: subrun::bridge_transport::DEFAULT_UNIX_MODE,
        unix_target: subrun::bridge_transport::UnixTarget::Mitm,
        ca_dir: None,
        vscode_lm_url: Some(DEFAULT_VSCODE_LM_URL.to_owned()),
        vscode_lm_token: None,
        ui_bind: None,
    };
    assert!(default_opts.transparent_bind.is_none());
    assert!(default_opts.unix_bind.is_none());
    assert_eq!(default_opts.unix_mode, 0o600);
    assert_eq!(
        default_opts.unix_target,
        subrun::bridge_transport::UnixTarget::Mitm
    );

    let explicit_opts = ServeOptions {
        transparent_bind: Some("127.0.0.1:0".to_owned()),
        unix_bind: Some("/tmp/subrun.sock".into()),
        unix_mode: 0o660,
        unix_target: subrun::bridge_transport::UnixTarget::Http,
        ..default_opts
    };
    assert_eq!(
        explicit_opts.transparent_bind.as_deref(),
        Some("127.0.0.1:0")
    );
    assert_eq!(
        explicit_opts.unix_bind.as_deref(),
        Some(std::path::Path::new("/tmp/subrun.sock"))
    );
    assert_eq!(explicit_opts.unix_mode, 0o660);
    assert_eq!(
        explicit_opts.unix_target,
        subrun::bridge_transport::UnixTarget::Http
    );

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .args(["serve", "--help"])
        .output()
        .expect("run subrun serve --help");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for flag in [
        "--transparent-bind",
        "--unix-bind",
        "--unix-mode",
        "--unix-target",
    ] {
        assert!(
            stdout.contains(flag),
            "missing {flag} in serve --help: {stdout}"
        );
    }

    let stdio_help = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .args(["bridge-stdio", "--help"])
        .output()
        .expect("run subrun bridge-stdio --help");
    assert!(stdio_help.status.success());
    let stdio_stdout = String::from_utf8(stdio_help.stdout).unwrap();
    assert!(
        stdio_stdout.contains("--connect"),
        "missing --connect in bridge-stdio --help: {stdio_stdout}"
    );

    let listen_help = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .args(["bridge-listen", "--help"])
        .output()
        .expect("run subrun bridge-listen --help");
    assert!(listen_help.status.success());
    let listen_stdout = String::from_utf8(listen_help.stdout).unwrap();
    for flag in ["--bind", "--unix-connect", "--exec", "--max-connections"] {
        assert!(
            listen_stdout.contains(flag),
            "missing {flag} in bridge-listen --help: {listen_stdout}"
        );
    }
}

#[test]
fn ca_bundle_writes_public_certs_only_with_world_readable_permissions() {
    let td = tempfile::TempDir::new().expect("tempdir");
    let ca_dir = td.path().join("ca");
    let ca = subrun::proxy::ca::CertificateAuthority::generate().expect("generate CA");
    let bundle = ca.write_bundle(&ca_dir).expect("write CA bundle");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&ca_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            dir_mode, 0o755,
            "CA dir must be traversable by non-root container uids"
        );
        for path in [&bundle.ca_pem_path, &bundle.merged_bundle_path] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644, "{} must be world-readable", path.display());
        }
    }

    for path in [&bundle.ca_pem_path, &bundle.merged_bundle_path] {
        let contents = std::fs::read_to_string(path).expect("read public PEM");
        assert!(contents.contains("BEGIN CERTIFICATE"));
        assert!(
            !contents.contains("PRIVATE KEY"),
            "CA private key marker leaked to disk in {}",
            path.display()
        );
    }
}

#[test]
fn exec_options_tier3_wiring_and_cli_help_flags() {
    let td = tempfile::TempDir::new().expect("tempdir");
    let ca = subrun::proxy::ca::CertificateAuthority::generate().expect("generate CA");
    let bundle = ca.write_bundle(td.path()).expect("write CA bundle");

    let disabled = ExecOptions {
        backend: Some(subrun::domain::BackendId::Claude),
        pool: None,
        config_path: None,
        tool_bridge: subrun::domain::ToolBridgeMode::Auto,
        vscode_lm_url: Some(DEFAULT_VSCODE_LM_URL.to_owned()),
        vscode_lm_token: None,
        mitm_only: false,
        tier3_hooks: false,
        electron: false,
        command: vec!["true".to_owned()],
    };
    assert!(!disabled.tier3_hooks);
    assert!(!disabled.electron);

    let enabled = ExecOptions {
        tier3_hooks: true,
        electron: true,
        ..disabled
    };
    assert!(enabled.tier3_hooks);
    assert!(enabled.electron);

    let artifacts = write_tier3_hooks(td.path(), &bundle.merged_bundle_path).expect("write hooks");
    let env = build_tier3_env(
        Some("--max-old-space-size=128"),
        Some("/opt/existing"),
        &artifacts,
    );
    assert_eq!(env.len(), 2);
    assert_eq!(env[0].0, "NODE_OPTIONS");
    assert!(env[0].1.starts_with("--max-old-space-size=128 --require "));
    assert_eq!(env[1].0, "PYTHONPATH");
    assert_eq!(
        env[1].1,
        format!("{}:/opt/existing", artifacts.python_hook_dir.display())
    );

    let pin = spki_pin_sha256_base64(ca.ca_cert_der()).expect("SPKI pin");
    let electron_flags = build_electron_args(8788, &pin, &[]);
    assert_eq!(electron_flags.len(), 3);
    assert!(electron_flags[2].ends_with(&pin));

    let exec_help = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .args(["exec", "--help"])
        .output()
        .expect("run subrun exec --help");
    assert!(exec_help.status.success());
    let exec_stdout = String::from_utf8(exec_help.stdout).unwrap();
    for flag in ["--electron", "--no-tier3-hooks"] {
        assert!(
            exec_stdout.contains(flag),
            "missing {flag} in exec --help: {exec_stdout}"
        );
    }

    let container_help = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .args(["container", "--help"])
        .output()
        .expect("run subrun container --help");
    assert!(container_help.status.success());
    let container_stdout = String::from_utf8(container_help.stdout).unwrap();
    for flag in [
        "--backend",
        "--pool",
        "--config",
        "--tool-bridge",
        "--sidecar-image",
        "--bind-host",
    ] {
        assert!(
            container_stdout.contains(flag),
            "missing {flag} in container --help: {container_stdout}"
        );
    }
}

#[tokio::test]
async fn cli_exposes_config_and_pool_and_build_configured_backend_enforces_precedence() {
    use subrun::backend::AnyBackend;
    use subrun::config::ConfigError;
    use subrun::domain::{BackendId, ToolBridgeMode};

    for subcmd in ["exec", "serve", "container"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
            .args([subcmd, "--help"])
            .output()
            .expect("run subrun --help");
        assert!(output.status.success(), "{subcmd} --help failed");
        let stdout = String::from_utf8(output.stdout).unwrap();
        for flag in ["--config", "--pool", "--backend"] {
            assert!(
                stdout.contains(flag),
                "missing {flag} in {subcmd} --help: {stdout}"
            );
        }
    }

    // Passing --backend and --pool together is rejected by clap.
    let conflict = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .args([
            "exec",
            "--backend",
            "claude",
            "--pool",
            "claude,copilot",
            "--",
            "true",
        ])
        .output()
        .expect("run conflict check");
    assert!(!conflict.status.success());

    // Omitting --backend, --pool, and config fails closed (isolated HOME).
    let td = tempfile::TempDir::new().expect("tempdir");
    let missing = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
        .env("HOME", td.path())
        .args(["exec", "--", "true"])
        .output()
        .expect("run missing backend check");
    assert!(!missing.status.success());

    let missing_err =
        build_configured_backend(None, None, None, None, None, None, ToolBridgeMode::Auto);
    assert!(matches!(
        missing_err,
        Err(LauncherError::Config(ConfigError::MissingBackendOrPool))
    ));

    // --pool without a config file constructs an ordered PooledBackend.
    let (pooled, primary) = build_configured_backend(
        None,
        Some(&[BackendId::Claude, BackendId::Copilot]),
        None,
        None,
        None,
        None,
        ToolBridgeMode::Auto,
    )
    .expect("pool builds");
    assert_eq!(primary, BackendId::Claude);
    match pooled.as_ref() {
        AnyBackend::Pool(p) => {
            assert_eq!(p.member_ids(), vec![BackendId::Claude, BackendId::Copilot])
        }
        _ => panic!("expected AnyBackend::Pool"),
    }

    // Single backend without aliases/quotas returns direct variant.
    let (direct, direct_id) = build_configured_backend(
        Some(BackendId::Claude),
        None,
        None,
        None,
        None,
        None,
        ToolBridgeMode::Auto,
    )
    .expect("direct builds");
    assert_eq!(direct_id, BackendId::Claude);
    assert!(matches!(direct.as_ref(), AnyBackend::Claude(_)));

    // Single-backend config with non-empty quotas wraps in AnyBackend::Pool.
    let quota_cfg = td.path().join("quota-config.json");
    std::fs::write(
        &quota_cfg,
        r#"{
            "pool": ["claude"],
            "quotas": {
                "claude": { "window_5h": { "limit_requests": 10, "limit_tokens": 0 } }
            },
            "vscode_lm": { "url": "http://127.0.0.1:4123/v1/chat/completions" }
        }"#,
    )
    .unwrap();
    let (quota_backend, quota_primary) = build_configured_backend(
        None,
        None,
        Some(&quota_cfg),
        None,
        None,
        None,
        ToolBridgeMode::Auto,
    )
    .expect("quota config builds");
    assert_eq!(quota_primary, BackendId::Claude);
    assert!(matches!(quota_backend.as_ref(), AnyBackend::Pool(_)));

    // CLI --pool overrides config pool while preserving config quotas.
    let (override_backend, override_primary) = build_configured_backend(
        None,
        Some(&[BackendId::Agy, BackendId::Copilot]),
        Some(&quota_cfg),
        None,
        None,
        None,
        ToolBridgeMode::Auto,
    )
    .expect("override builds");
    assert_eq!(override_primary, BackendId::Agy);
    match override_backend.as_ref() {
        AnyBackend::Pool(p) => assert_eq!(p.member_ids(), vec![BackendId::Agy, BackendId::Copilot]),
        _ => panic!("expected AnyBackend::Pool"),
    }

    // CLI --backend overrides config pool while keeping config quotas (still wrapped in Pool).
    let (single_override, single_override_id) = build_configured_backend(
        Some(BackendId::VscodeLm),
        None,
        Some(&quota_cfg),
        None,
        None,
        None,
        ToolBridgeMode::Auto,
    )
    .expect("single override builds");
    assert_eq!(single_override_id, BackendId::VscodeLm);
    match single_override.as_ref() {
        AnyBackend::Pool(p) => assert_eq!(p.member_ids(), vec![BackendId::VscodeLm]),
        _ => panic!("expected AnyBackend::Pool when config has quotas"),
    }
}

#[tokio::test]
async fn vscode_lm_token_cli_help_precedence_and_backend_wiring() {
    use subrun::backend::Backend;
    use subrun::domain::{BackendId, ToolBridgeMode};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    for subcmd in ["exec", "serve", "container"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_subrun"))
            .args([subcmd, "--help"])
            .output()
            .expect("run subrun --help");
        assert!(output.status.success(), "{subcmd} --help failed");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.contains("--vscode-lm-token"),
            "missing --vscode-lm-token in {subcmd} --help: {stdout}"
        );
        assert!(
            stdout.contains("SUBRUN_VSCODE_LM_TOKEN"),
            "missing SUBRUN_VSCODE_LM_TOKEN doc in {subcmd} --help: {stdout}"
        );
    }

    assert_eq!(
        resolve_vscode_lm_token(
            Some("cli-tok".to_owned()),
            Some("env-tok".to_owned()),
            Some("cfg-tok".to_owned()),
        ),
        Some("cli-tok".to_owned())
    );
    assert_eq!(
        resolve_vscode_lm_token(
            Some(String::new()),
            Some("env-tok".to_owned()),
            Some("cfg-tok".to_owned()),
        ),
        Some("env-tok".to_owned())
    );
    assert_eq!(
        resolve_vscode_lm_token(None, Some(String::new()), Some("cfg-tok".to_owned()),),
        Some("cfg-tok".to_owned())
    );
    assert_eq!(
        resolve_vscode_lm_token(None, None, Some(String::new())),
        None
    );
    assert_eq!(resolve_vscode_lm_token(None, None, None), None);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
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
            tx.send(auth_line).await.expect("send");
            let body = r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
    });

    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
    let req = CanonicalRequest {
        model: "gpt-4o".to_owned(),
        system: None,
        messages: vec![CanonicalMessage::text(CanonicalRole::User, "ping")],
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };

    let (single, _) = build_configured_backend(
        Some(BackendId::VscodeLm),
        None,
        None,
        None,
        Some(&url),
        Some("single-tok"),
        ToolBridgeMode::Auto,
    )
    .expect("single backend");
    let mut single_rx = single.complete(req.clone()).await.expect("single ok");
    while single_rx.recv().await.is_some() {}
    assert_eq!(
        rx.recv().await.expect("single header"),
        Some("authorization: Bearer single-tok".to_owned())
    );

    let td = tempfile::TempDir::new().expect("tempdir");
    let cfg_path = td.path().join("cfg.json");
    std::fs::write(
        &cfg_path,
        format!(
            r#"{{
                "pool": ["vscode-lm"],
                "aliases": {{ "gpt-4o": {{ "backend": "vscode-lm", "model": "gpt-4o" }} }},
                "vscode_lm": {{ "url": "{url}", "token": "cfg-pool-tok" }}
            }}"#
        ),
    )
    .unwrap();
    let (pooled, _) = build_configured_backend(
        None,
        None,
        Some(&cfg_path),
        None,
        None,
        None,
        ToolBridgeMode::Auto,
    )
    .expect("pooled backend");
    let mut pooled_rx = pooled.complete(req).await.expect("pooled ok");
    while pooled_rx.recv().await.is_some() {}
    assert_eq!(
        rx.recv().await.expect("pooled header"),
        Some("authorization: Bearer cfg-pool-tok".to_owned())
    );

    server.await.expect("server join");
}
