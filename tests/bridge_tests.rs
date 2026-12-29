use std::collections::HashSet;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use subrun::bridge::mcp::{MCP_SERVER_NAME, McpBridge};
use subrun::bridge::xml::{
    CLOSE_TAG, MAX_TOOL_CALL_BYTES, OPEN_TAG, XmlToolCallParser, build_json_output_prompt,
    build_xml_tool_prompt, normalize_json_output,
};
use subrun::domain::{BackendError, CanonicalEvent, OutputFormat, ToolChoice, ToolDefinition};

fn sample_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "get_weather".to_owned(),
            description: Some("Lookup weather for a city".to_owned()),
            input_schema: json!({
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"]
            }),
        },
        ToolDefinition {
            name: "add_numbers".to_owned(),
            description: Some("Add two integers".to_owned()),
            input_schema: json!({
                "type": "object",
                "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } },
                "required": ["a", "b"]
            }),
        },
    ]
}

fn collect_text(events: &[CanonicalEvent]) -> String {
    let mut text = String::new();
    for event in events {
        if let CanonicalEvent::TextDelta(chunk) = event {
            assert!(
                !chunk.contains(OPEN_TAG) && !chunk.contains(CLOSE_TAG),
                "leaked XML bridge tag in TextDelta: {chunk:?}"
            );
            text.push_str(chunk);
        }
    }
    text
}

#[test]
fn xml_parser_handles_one_byte_and_multibyte_utf8_splits_with_parallel_calls() {
    let input = "Café ☕ intro <tool_call>{\"name\":\"get_weather\",\"arguments\":{\"city\":\"München\"}}</tool_call> middle — <tool_call>{\"name\":\"add_numbers\",\"arguments\":{\"a\":2,\"b\":3}}</tool_call> done!";

    // Feed character-by-character so every single ASCII byte and multi-byte UTF-8 boundary is split.
    let mut parser = XmlToolCallParser::new();
    let mut events = Vec::new();
    for ch in input.chars() {
        let mut buf = [0u8; 4];
        let slice = ch.encode_utf8(&mut buf);
        events.extend(parser.push(slice).unwrap());
    }
    events.extend(parser.finish().unwrap());

    assert_eq!(parser.emitted_tool_calls(), 2);
    assert_eq!(collect_text(&events), "Café ☕ intro  middle —  done!");

    let tool_events: Vec<&CanonicalEvent> = events
        .iter()
        .filter(|e| !matches!(e, CanonicalEvent::TextDelta(_)))
        .collect();
    assert_eq!(tool_events.len(), 6);

    match tool_events[0] {
        CanonicalEvent::ToolCallStart { index, id, name } => {
            assert_eq!(*index, 0);
            assert!(id.starts_with("call_") && id.len() > 5);
            assert_eq!(name, "get_weather");
        }
        other => panic!("expected ToolCallStart(0), got {other:?}"),
    }
    assert_eq!(
        tool_events[1],
        &CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{\"city\":\"München\"}".to_owned(),
        }
    );
    assert_eq!(tool_events[2], &CanonicalEvent::ToolCallEnd { index: 0 });

    match tool_events[3] {
        CanonicalEvent::ToolCallStart { index, id, name } => {
            assert_eq!(*index, 1);
            assert!(id.starts_with("call_") && id.len() > 5);
            assert_eq!(name, "add_numbers");
        }
        other => panic!("expected ToolCallStart(1), got {other:?}"),
    }
    assert_eq!(
        tool_events[4],
        &CanonicalEvent::ToolCallDelta {
            index: 1,
            arguments_json: "{\"a\":2,\"b\":3}".to_owned(),
        }
    );
    assert_eq!(tool_events[5], &CanonicalEvent::ToolCallEnd { index: 1 });
}

#[test]
fn xml_parser_flushes_false_alarm_angle_brackets_and_overlapping_prefixes() {
    let input = "a < b and <div>hi</div> and <tool_other>x</tool_other> and <tool<tool_call>{\"name\":\"ping\",\"arguments\":{\"expr\":\"1 < 2 </tool_other>\"}}</tool_call>";
    let mut parser = XmlToolCallParser::new();
    let mut events = Vec::new();
    for b in input.bytes() {
        let s = std::str::from_utf8(std::slice::from_ref(&b)).unwrap();
        events.extend(parser.push(s).unwrap());
    }
    events.extend(parser.finish().unwrap());

    assert_eq!(
        collect_text(&events),
        "a < b and <div>hi</div> and <tool_other>x</tool_other> and <tool"
    );
    assert_eq!(parser.emitted_tool_calls(), 1);
    assert!(events.iter().any(|e| matches!(
        e,
        CanonicalEvent::ToolCallDelta { index: 0, arguments_json }
        if serde_json::from_str::<Value>(arguments_json).unwrap() == json!({ "expr": "1 < 2 </tool_other>" })
    )));
}

#[test]
fn xml_parser_drops_truncated_open_tag_prefix_preserves_lone_lt_and_rejects_unterminated_body() {
    let mut truncated = XmlToolCallParser::new();
    let mut events = truncated.push("hello <tool_ca").unwrap();
    events.extend(truncated.finish().unwrap());
    let text = collect_text(&events);
    assert_eq!(text, "hello ");
    assert!(!text.contains("<tool"));

    let mut lone_lt = XmlToolCallParser::new();
    let mut lt_events = lone_lt.push("x <").unwrap();
    lt_events.extend(lone_lt.finish().unwrap());
    assert_eq!(collect_text(&lt_events), "x <");

    let mut unterminated = XmlToolCallParser::new();
    let _ = unterminated
        .push("before <tool_call>{\"name\":\"ping\"")
        .unwrap();
    assert!(matches!(
        unterminated.finish(),
        Err(BackendError::Protocol(_))
    ));
}

#[test]
fn xml_parser_normalizes_omitted_null_args_and_rejects_malformed_or_oversized_payloads() {
    let mut omitted = XmlToolCallParser::new();
    let ev1 = omitted
        .push("<tool_call>{\"name\":\"noop\"}</tool_call>")
        .unwrap();
    assert_eq!(
        ev1[1],
        CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{}".to_owned(),
        }
    );

    let mut null_args = XmlToolCallParser::new();
    let ev2 = null_args
        .push("<tool_call>{\"name\":\"noop\",\"arguments\":null}</tool_call>")
        .unwrap();
    assert_eq!(
        ev2[1],
        CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{}".to_owned(),
        }
    );

    for bad in [
        "<tool_call>{bad json}</tool_call>",
        "<tool_call>{\"arguments\":{}}</tool_call>",
        "<tool_call>{\"name\":\"bad\",\"arguments\":[1,2]}</tool_call>",
        "<tool_call>\"just-a-string\"</tool_call>",
    ] {
        let mut p = XmlToolCallParser::new();
        assert!(
            matches!(p.push(bad), Err(BackendError::Protocol(_))),
            "expected Protocol error for {bad}"
        );
    }

    let mut oversized = XmlToolCallParser::new();
    let _ = oversized.push("<tool_call>").unwrap();
    let blob = "a".repeat(MAX_TOOL_CALL_BYTES + 1);
    assert!(matches!(
        oversized.push(&blob),
        Err(BackendError::Protocol(_))
    ));
}

#[test]
fn xml_tool_prompt_and_json_prompt_respect_tool_choice_and_format() {
    let owned = sample_tools();
    let refs: Vec<&ToolDefinition> = owned.iter().collect();

    assert_eq!(build_xml_tool_prompt(&[], &ToolChoice::Auto), "");
    assert_eq!(build_xml_tool_prompt(&refs, &ToolChoice::None), "");

    let auto_prompt = build_xml_tool_prompt(&refs, &ToolChoice::Auto);
    assert!(auto_prompt.contains("get_weather") && auto_prompt.contains("add_numbers"));
    assert!(auto_prompt.contains("<tool_call>"));

    let required_prompt = build_xml_tool_prompt(&refs, &ToolChoice::Required);
    assert!(required_prompt.contains("MUST emit at least one <tool_call>"));
    assert!(required_prompt.contains("Do NOT respond with prose alone"));

    let forced_prompt =
        build_xml_tool_prompt(&refs, &ToolChoice::Tool("get_weather".to_owned()));
    assert!(forced_prompt.contains("get_weather"));
    assert!(!forced_prompt.contains("add_numbers"));
    assert!(forced_prompt.contains("MUST emit a <tool_call>"));

    assert_eq!(build_json_output_prompt(&OutputFormat::Text), None);
    assert!(
        build_json_output_prompt(&OutputFormat::JsonObject)
            .unwrap()
            .contains("valid JSON object")
    );
    let schema_prompt = build_json_output_prompt(&OutputFormat::JsonSchema {
        name: "report".to_owned(),
        schema: json!({ "type": "object", "required": ["ok"] }),
        strict: true,
    })
    .unwrap();
    assert!(schema_prompt.contains("report") && schema_prompt.contains("required"));
}

#[test]
fn normalize_json_output_strips_only_valid_json_fences() {
    assert_eq!(
        normalize_json_output("```json\n{\"ok\":true,\"n\":1}\n```"),
        "{\"ok\":true,\"n\":1}"
    );
    assert_eq!(
        normalize_json_output("  ```JSON\n[1, 2, 3]\n```  "),
        "[1, 2, 3]"
    );
    assert_eq!(normalize_json_output("```\n{\"a\":1}\n```"), "{\"a\":1}");

    let invalid_fenced = "```json\n{not json}\n```";
    assert_eq!(normalize_json_output(invalid_fenced), invalid_fenced);

    let other_lang = "```python\n{\"a\":1}\n```";
    assert_eq!(normalize_json_output(other_lang), other_lang);

    let prose = "Here is plain prose without JSON.";
    assert_eq!(normalize_json_output(prose), prose);
}

#[tokio::test]
async fn mcp_bridge_rejects_missing_or_wrong_bearer_token_with_401() {
    let bridge = McpBridge::start(sample_tools(), Duration::from_millis(20))
        .await
        .unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "get_weather", "arguments": { "city": "Dublin" } }
    });

    let missing_auth = client.post(bridge.url()).json(&body).send().await.unwrap();
    assert_eq!(missing_auth.status(), StatusCode::UNAUTHORIZED);

    let wrong_auth = client
        .post(bridge.url())
        .bearer_auth("wrong-token")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_auth.status(), StatusCode::UNAUTHORIZED);

    assert!(bridge.take_captured().is_empty());
}

#[tokio::test]
async fn mcp_bridge_negotiates_protocol_handles_notifications_ping_and_forced_tools_list() {
    let forced = vec![sample_tools()[0].clone()];
    let bridge = McpBridge::start(forced, Duration::from_millis(20))
        .await
        .unwrap();
    let client = Client::builder().no_proxy().build().unwrap();

    for (requested, expected) in [
        ("2024-11-05", "2024-11-05"),
        ("2025-03-26", "2025-03-26"),
        ("2025-06-18", "2025-06-18"),
        ("2099-01-01", "2025-03-26"),
    ] {
        let resp: Value = client
            .post(bridge.url())
            .bearer_auth(bridge.auth_token())
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": requested }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["result"]["protocolVersion"], expected);
        assert_eq!(resp["result"]["capabilities"], json!({ "tools": {} }));
        assert_eq!(resp["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
    }

    let notif = client
        .post(bridge.url())
        .bearer_auth(bridge.auth_token())
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(notif.status(), StatusCode::ACCEPTED);

    let ping: Value = client
        .post(bridge.url())
        .bearer_auth(bridge.auth_token())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ping["result"], json!({}));

    let list: Value = client
        .post(bridge.url())
        .bearer_auth(bridge.auth_token())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "get_weather");
    assert_eq!(tools[0]["description"], "Lookup weather for a city");
    assert_eq!(tools[0]["inputSchema"]["required"], json!(["city"]));
}

#[tokio::test]
async fn mcp_bridge_batches_parallel_calls_validates_params_and_releases_on_drop() {
    let bridge = McpBridge::start(sample_tools(), Duration::from_millis(120))
        .await
        .unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let url = bridge.url().to_owned();
    let token = bridge.auth_token().to_owned();

    let unknown: Value = client
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "does_not_exist", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unknown["error"]["code"], -32602);

    let bad_args: Value = client
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "get_weather", "arguments": ["not", "object"] }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad_args["error"]["code"], -32602);

    let c1 = client.clone();
    let u1 = url.clone();
    let t1 = token.clone();
    let call1 = tokio::spawn(async move {
        c1.post(&u1)
            .bearer_auth(&t1)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": { "name": "get_weather", "arguments": { "city": "Dublin" } }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let c2 = client.clone();
    let u2 = url.clone();
    let t2 = token.clone();
    let call2 = tokio::spawn(async move {
        c2.post(&u2)
            .bearer_auth(&t2)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": { "name": "add_numbers", "arguments": null }
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    let waited = bridge.wait_for_calls().await;
    assert_eq!(waited.len(), 2);
    assert_eq!(waited[0].name, "get_weather");
    assert_eq!(waited[0].arguments, json!({ "city": "Dublin" }));
    assert_eq!(waited[1].name, "add_numbers");
    assert_eq!(waited[1].arguments, json!({}));

    let taken = bridge.take_captured();
    assert_eq!(taken, waited);
    assert!(bridge.take_captured().is_empty());

    let ids: HashSet<&str> = taken.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().all(|id| id.starts_with("call_") && id.len() > 5));

    // Dropping the bridge unblocks held HTTP calls with a benign intercepted response.
    drop(bridge);
    let r1 = tokio::time::timeout(Duration::from_secs(2), call1)
        .await
        .unwrap()
        .unwrap();
    let r2 = tokio::time::timeout(Duration::from_secs(2), call2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r1["result"]["isError"], false);
    assert_eq!(r2["result"]["isError"], false);
}

#[tokio::test]
async fn mcp_bridge_writes_isolated_claude_config_and_cleans_up_on_drop() {
    let mut bridge = McpBridge::start(sample_tools(), Duration::from_millis(20))
        .await
        .unwrap();
    let url = bridge.url().to_owned();
    let token = bridge.auth_token().to_owned();
    assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/mcp"));
    assert!(token.starts_with("subrun-mcp-"));

    let config_path = bridge.write_claude_mcp_config().unwrap();
    assert!(config_path.exists());
    let contents = std::fs::read_to_string(&config_path).unwrap();
    let parsed: Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(
        parsed["mcpServers"][MCP_SERVER_NAME]["type"],
        json!("http")
    );
    assert_eq!(parsed["mcpServers"][MCP_SERVER_NAME]["url"], json!(url));
    assert_eq!(
        parsed["mcpServers"][MCP_SERVER_NAME]["headers"]["Authorization"],
        json!(format!("Bearer {token}"))
    );
    assert_eq!(
        bridge.acp_mcp_server_entry(),
        json!({
            "name": MCP_SERVER_NAME,
            "type": "http",
            "url": url,
            "headers": [{
                "name": "Authorization",
                "value": format!("Bearer {token}"),
            }]
        })
    );
    assert!(!contents.contains("sk-ant-"));
    assert!(!contents.contains("sk-proj-"));

    let addr = url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap()
        .to_owned();
    drop(bridge);
    assert!(!config_path.exists());

    let mut closed = false;
    for _ in 0..20 {
        if tokio::net::TcpStream::connect(&addr).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(closed, "MCP listener {addr} stayed open after drop");
}
