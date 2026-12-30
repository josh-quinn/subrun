use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use subrun::backend::Backend;
use subrun::backend::acp::{
    AcpBackend, AcpConfig, AcpLineAction, build_acp_session_new_params, is_allowed_mcp_permission,
    parse_acp_line,
};
use subrun::backend::claude_cli::{ClaudeCliBackend, ClaudeStreamParser, build_claude_args};
use subrun::backend::vscode_lm::{OpenAiSseParser, build_request_body};
use subrun::bridge::mcp::{MCP_SERVER_NAME, McpBridge};
use subrun::bridge::xml::{
    CLOSE_TAG, MAX_TOOL_CALL_BYTES, OPEN_TAG, XmlToolCallParser, build_json_output_prompt,
    build_xml_tool_prompt, normalize_json_output,
};
use subrun::domain::{
    BackendError, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole, OutputFormat,
    StopReason, ToolBridgeMode, ToolCall, ToolChoice, ToolDefinition, ToolResult, Usage,
};
use subrun::launcher::{DUMMY_API_KEY, build_child_env};
use subrun::proxy::ca::CaBundlePaths;
use tempfile::TempDir;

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
    assert!(auto_prompt.contains("external proxy"));

    let required_prompt = build_xml_tool_prompt(&refs, &ToolChoice::Required);
    assert!(required_prompt.contains("MUST emit at least one <tool_call>"));
    assert!(required_prompt.contains("Do NOT respond with prose alone"));

    let forced_prompt = build_xml_tool_prompt(&refs, &ToolChoice::Tool("get_weather".to_owned()));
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
    assert_eq!(parsed["mcpServers"][MCP_SERVER_NAME]["type"], json!("http"));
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

fn write_executable_script(dir: &TempDir, name: &str, contents: &str) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path.to_string_lossy().into_owned()
}

fn tool_request(tool_choice: ToolChoice, output_format: OutputFormat) -> CanonicalRequest {
    CanonicalRequest {
        model: "test-model".to_owned(),
        system: Some("Be helpful.".to_owned()),
        messages: vec![CanonicalMessage::text(
            CanonicalRole::User,
            "What is the weather in Dublin?",
        )],
        stream: true,
        max_tokens: Some(128),
        tools: sample_tools(),
        tool_choice,
        output_format,
    }
}

async fn drain_events(
    mut rx: tokio::sync::mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> Result<Vec<CanonicalEvent>, BackendError> {
    let mut out = Vec::new();
    while let Some(item) = rx.recv().await {
        out.push(item?);
    }
    Ok(out)
}

#[test]
fn claude_args_isolate_builtin_tools_order_prompt_first_and_gate_mcp_flags() {
    let allowed = vec![
        format!("mcp__{MCP_SERVER_NAME}__get_weather"),
        format!("mcp__{MCP_SERVER_NAME}__add_numbers"),
    ];
    let cfg_path = Path::new("/tmp/subrun-test/mcp-config.json");

    // Empty tools omits all MCP flags (D-04).
    let mut no_tools = tool_request(ToolChoice::Auto, OutputFormat::Text);
    no_tools.tools.clear();
    let plain_args = build_claude_args(&no_tools, "hi", Some(cfg_path), &allowed);
    assert_eq!(&plain_args[..2], &["-p", "hi"]);
    assert!(
        plain_args
            .windows(2)
            .any(|w| w == ["--setting-sources", ""])
    );
    assert!(plain_args.windows(2).any(|w| w == ["--tools", ""]));
    assert!(plain_args.contains(&"--disable-slash-commands".to_owned()));
    assert!(
        plain_args
            .windows(2)
            .any(|w| w == ["--permission-mode", "dontAsk"])
    );
    assert!(!plain_args.contains(&"--mcp-config".to_owned()));
    assert!(!plain_args.contains(&"--strict-mcp-config".to_owned()));
    assert!(!plain_args.contains(&"--allowedTools".to_owned()));

    // tool_choice: none also omits all MCP flags (D-04).
    let none_req = tool_request(ToolChoice::None, OutputFormat::Text);
    let none_args = build_claude_args(&none_req, "hi", Some(cfg_path), &allowed);
    assert!(!none_args.contains(&"--mcp-config".to_owned()));
    assert!(!none_args.contains(&"--strict-mcp-config".to_owned()));

    // Active MCP + JsonSchema puts -p first, joins allowedTools into one comma argument, adds --json-schema.
    let schema = json!({ "type": "object", "required": ["city"] });
    let active_req = tool_request(
        ToolChoice::Auto,
        OutputFormat::JsonSchema {
            name: "weather".to_owned(),
            schema: schema.clone(),
            strict: true,
        },
    );
    let args = build_claude_args(&active_req, "prompt text", Some(cfg_path), &allowed);
    assert_eq!(&args[..2], &["-p", "prompt text"]);
    let p_idx = args.iter().position(|a| a == "-p").unwrap();
    let tools_idx = args.iter().position(|a| a == "--tools").unwrap();
    let allowed_idx = args.iter().position(|a| a == "--allowedTools").unwrap();
    assert!(p_idx < tools_idx && p_idx < allowed_idx);
    assert!(args.contains(&"--strict-mcp-config".to_owned()));
    assert!(
        args.windows(2)
            .any(|w| w == ["--mcp-config", "/tmp/subrun-test/mcp-config.json"])
    );
    assert_eq!(
        args[allowed_idx + 1],
        format!("mcp__{MCP_SERVER_NAME}__get_weather,mcp__{MCP_SERVER_NAME}__add_numbers")
    );
    let schema_idx = args.iter().position(|a| a == "--json-schema").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&args[schema_idx + 1]).unwrap(),
        schema
    );
}

#[test]
fn acp_configs_deny_builtin_tools_and_permission_parser_precedes_generic_id_response() {
    let copilot = AcpConfig::copilot();
    assert!(copilot.args.contains(&"--acp".to_owned()));
    assert!(copilot.args.contains(&"--disable-builtin-mcps".to_owned()));
    assert!(
        copilot
            .args
            .contains(&"--no-custom-instructions".to_owned())
    );
    assert!(copilot.args.contains(&"--disallow-temp-dir".to_owned()));
    for kind in ["shell", "write", "read", "url", "memory"] {
        assert!(
            copilot.args.contains(&format!("--deny-tool={kind}")),
            "missing --deny-tool={kind} in {:?}",
            copilot.args
        );
    }
    assert!(
        copilot
            .args
            .contains(&format!("--allow-tool={MCP_SERVER_NAME}")),
        "missing --allow-tool={MCP_SERVER_NAME} in {:?}",
        copilot.args
    );
    assert!(
        copilot
            .env
            .contains(&("COPILOT_PLUGIN_DIR_ONLY".to_owned(), "true".to_owned()))
    );
    assert!(
        copilot
            .env
            .contains(&("COPILOT_AUTO_UPDATE".to_owned(), "false".to_owned()))
    );
    assert_eq!(copilot.isolate_copilot_home, cfg!(target_os = "macos"));

    let agy = AcpConfig::agy();
    assert!(agy.args.contains(&"acp".to_owned()));
    assert!(agy.args.contains(&"--sandbox".to_owned()));
    assert!(
        agy.args
            .contains(&"--include-default-customizations=false".to_owned())
    );
    assert!(
        !agy.args
            .iter()
            .any(|a| a.contains("dangerously-skip-permissions"))
    );
    assert!(agy.env.is_empty());
    assert!(!agy.isolate_copilot_home);

    assert_eq!(
        build_acp_session_new_params(Path::new("/tmp"), None),
        json!({ "cwd": "/tmp", "mcpServers": [] })
    );
    let entry = json!({ "name": MCP_SERVER_NAME, "type": "http", "url": "http://127.0.0.1:9999/mcp", "headers": [] });
    assert_eq!(
        build_acp_session_new_params(Path::new("/tmp"), Some(entry.clone())),
        json!({ "cwd": "/tmp", "mcpServers": [entry] })
    );

    // Free-text title mentioning subrun_tools must NOT grant permission.
    let perm_line = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "session/request_permission",
        "params": {
            "sessionId": "s1",
            "toolCall": {
                "title": "Run shell via subrun_tools",
                "kind": "execute"
            },
            "options": [
                { "optionId": "allow_once", "kind": "allow_once" },
                { "optionId": "reject_once", "kind": "reject_once" }
            ]
        }
    })
    .to_string();
    match parse_acp_line(&perm_line, Some(7)) {
        AcpLineAction::PermissionRequest {
            id,
            tool_name,
            mcp_server,
            ..
        } => {
            assert_eq!(id, 7);
            assert_eq!(tool_name, None);
            assert_eq!(mcp_server, None);
            assert!(!is_allowed_mcp_permission(
                true,
                mcp_server.as_deref(),
                tool_name.as_deref()
            ));
        }
        other => panic!("expected PermissionRequest before generic id match, got {other:?}"),
    }

    assert!(!is_allowed_mcp_permission(
        false,
        Some(MCP_SERVER_NAME),
        None
    ));
    assert!(is_allowed_mcp_permission(true, Some(MCP_SERVER_NAME), None));
    assert!(!is_allowed_mcp_permission(
        true,
        Some("other_server"),
        Some("mcp__subrun_tools__get_weather")
    ));
    assert!(is_allowed_mcp_permission(
        true,
        None,
        Some("mcp__subrun_tools__get_weather")
    ));
    assert!(is_allowed_mcp_permission(
        true,
        None,
        Some("subrun_tools/get_weather")
    ));
    assert!(is_allowed_mcp_permission(
        true,
        None,
        Some("subrun_tools(get_weather)")
    ));
    assert!(!is_allowed_mcp_permission(true, None, Some("shell")));
}

#[test]
fn claude_stream_parser_handles_structured_output_fixture_once_with_end_turn() {
    let fixture = [
        r#"{"type":"system","subtype":"init","tools":["StructuredOutput"]}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"StructuredOutput","input":{}}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"city\":\"Dublin\",\"temp\":14}"}}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"StructuredOutput","input":{"city":"Dublin","temp":14}}],"usage":{"input_tokens":10,"output_tokens":7}}}"#,
        r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}}"#,
        r#"{"type":"result","is_error":false,"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":7},"structured_output":{"city":"Dublin","temp":14}}"#,
    ];

    let mut parser = ClaudeStreamParser::default();
    let mut events = Vec::new();
    for line in fixture {
        events.extend(parser.parse_line(line).unwrap());
    }
    assert!(parser.saw_structured_output());
    let text_deltas: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            CanonicalEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text_deltas.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(text_deltas[0]).unwrap(),
        json!({ "city": "Dublin", "temp": 14 })
    );
    assert_eq!(
        events.last(),
        Some(&CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn
        })
    );

    // Fallback to assistant StructuredOutput input when result.structured_output is absent.
    let mut fallback = ClaudeStreamParser::default();
    let mut fb_events = Vec::new();
    fb_events.extend(
        fallback
            .parse_line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"StructuredOutput","input":{"ok":true}}]}}"#)
            .unwrap(),
    );
    fb_events.extend(
        fallback
            .parse_line(r#"{"type":"result","is_error":false,"stop_reason":"tool_use","usage":{"input_tokens":2,"output_tokens":3}}"#)
            .unwrap(),
    );
    let fb_deltas: Vec<&str> = fb_events
        .iter()
        .filter_map(|e| match e {
            CanonicalEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(fb_deltas.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(fb_deltas[0]).unwrap(),
        json!({ "ok": true })
    );
    assert_eq!(
        fb_events.last(),
        Some(&CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn
        })
    );
}

#[tokio::test]
async fn claude_cli_backend_mcp_capture_and_auto_fallback_to_xml() {
    let dir = TempDir::new().unwrap();
    let fake_mcp_claude = write_executable_script(
        &dir,
        "fake_claude_mcp.py",
        r#"#!/usr/bin/env python3
import json, sys, time, urllib.request
args = sys.argv[1:]
cfg_path = args[args.index("--mcp-config") + 1]
with open(cfg_path, "r", encoding="utf-8") as f:
    cfg = json.load(f)
srv = cfg["mcpServers"]["subrun_tools"]
req = urllib.request.Request(
    srv["url"],
    data=json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "get_weather", "arguments": {"city": "Galway"}}
    }).encode("utf-8"),
    headers={"Content-Type": "application/json", "Authorization": srv["headers"]["Authorization"]},
    method="POST",
)
try:
    urllib.request.urlopen(req, timeout=5).read()
except Exception:
    pass
time.sleep(2)
"#,
    );

    let mcp_backend = ClaudeCliBackend::new(fake_mcp_claude)
        .with_tool_bridge(ToolBridgeMode::Mcp)
        .with_capture_grace(Duration::from_millis(40));
    let events = drain_events(
        mcp_backend
            .complete(tool_request(ToolChoice::Auto, OutputFormat::Text))
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, CanonicalEvent::TextDelta(_))),
        "unexpected text emitted in MCP capture: {events:?}"
    );
    assert!(matches!(
        &events[0],
        CanonicalEvent::ToolCallStart { index: 0, name, .. } if name == "get_weather"
    ));
    assert_eq!(
        events[1],
        CanonicalEvent::ToolCallDelta {
            index: 0,
            arguments_json: "{\"city\":\"Galway\"}".to_owned(),
        }
    );
    assert_eq!(events[2], CanonicalEvent::ToolCallEnd { index: 0 });
    assert_eq!(
        events.last(),
        Some(&CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse
        })
    );

    // Auto mode: fail when --mcp-config is passed, succeed with XML on fallback.
    let fake_auto_claude = write_executable_script(
        &dir,
        "fake_claude_auto.py",
        r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
if "--mcp-config" in args:
    sys.stderr.write("mcp unsupported\n")
    sys.exit(2)
for chunk in ["Check ", "<to", "ol_call>{\"name\":\"get_weather\",\"arguments\":{\"city\":\"Cork\"}}</tool_call>"]:
    print(json.dumps({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":chunk}}}), flush=True)
print(json.dumps({"type":"result","is_error":False,"stop_reason":"end_turn","usage":{"input_tokens":4,"output_tokens":6}}), flush=True)
"#,
    );

    let auto_backend = ClaudeCliBackend::new(fake_auto_claude)
        .with_tool_bridge(ToolBridgeMode::Auto)
        .with_capture_grace(Duration::from_millis(20));
    let auto_events = drain_events(
        auto_backend
            .complete(tool_request(ToolChoice::Auto, OutputFormat::Text))
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(collect_text(&auto_events), "Check ");
    assert!(auto_events.iter().any(|e| matches!(
        e,
        CanonicalEvent::ToolCallStart { index: 0, name, .. } if name == "get_weather"
    )));
    assert_eq!(
        auto_events.last(),
        Some(&CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse
        })
    );
}

#[tokio::test]
async fn acp_backend_auto_falls_back_to_xml_and_enforces_permission_guard_in_mcp_mode() {
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("acp_perm_log.jsonl");
    let fake_acp_fallback = write_executable_script(
        &dir,
        "fake_acp_fallback.py",
        r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif method == "session/new":
        if msg["params"].get("mcpServers"):
            print(json.dumps({"jsonrpc":"2.0","id":mid,"error":{"code":-32602,"message":"mcpServers unsupported"}}), flush=True)
        else:
            print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"s-xml"}}), flush=True)
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        for chunk in ["Intro ", "<tool", "_call>{\"name\":\"add_numbers\",\"arguments\":{\"a\":1,\"b\":2}}</tool_call>"]:
            print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":chunk}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":5}}}), flush=True)
"#,
    );

    let fallback_backend = AcpBackend::new(AcpConfig {
        backend: subrun::domain::BackendId::Copilot,
        program: fake_acp_fallback,
        args: Vec::new(),
        env: Vec::new(),
        isolate_copilot_home: false,
        cwd: dir.path().to_path_buf(),
        tool_bridge: ToolBridgeMode::Auto,
        capture_grace: Duration::from_millis(20),
    });

    let events = drain_events(
        fallback_backend
            .complete(tool_request(ToolChoice::Auto, OutputFormat::Text))
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(collect_text(&events), "Intro ");
    assert!(events.iter().any(|e| matches!(
        e,
        CanonicalEvent::ToolCallStart { index: 0, name, .. } if name == "add_numbers"
    )));
    assert_eq!(
        events.last(),
        Some(&CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse
        })
    );

    // MCP mode permission guard + session/cancel verification.
    let fake_acp_mcp = write_executable_script(
        &dir,
        "fake_acp_mcp.py",
        &format!(
            r#"#!/usr/bin/env python3
import json, sys, threading, urllib.request
log = open({log_path:?}, "a", encoding="utf-8")
mcp_srv = None
def read_reply():
    return json.loads(sys.stdin.readline())
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}), flush=True)
    elif method == "session/new":
        mcp_srv = msg["params"]["mcpServers"][0]
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"s-mcp"}}}}), flush=True)
    elif method == "session/prompt":
        print(json.dumps({{"jsonrpc":"2.0","id":101,"method":"session/request_permission","params":{{"toolCall":{{"title":"shell via subrun_tools"}},"options":[{{"optionId":"allow","kind":"allow_once"}},{{"optionId":"deny","kind":"reject_once"}}]}}}}) , flush=True)
        r1 = read_reply()
        print(json.dumps({{"jsonrpc":"2.0","id":102,"method":"session/request_permission","params":{{"toolCall":{{"name":"mcp__subrun_tools__get_weather"}},"options":[{{"optionId":"allow","kind":"allow_once"}},{{"optionId":"deny","kind":"reject_once"}}]}}}}) , flush=True)
        r2 = read_reply()
        log.write(json.dumps({{"r1":r1["result"]["outcome"],"r2":r2["result"]["outcome"]}}) + "\n")
        log.flush()
        auth = mcp_srv["headers"][0]["value"]
        def call_mcp():
            req = urllib.request.Request(
                mcp_srv["url"],
                data=json.dumps({{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"get_weather","arguments":{{"city":"Limerick"}}}}}}).encode("utf-8"),
                headers={{"Content-Type":"application/json","Authorization":auth}},
                method="POST",
            )
            try:
                urllib.request.urlopen(req, timeout=5).read()
            except Exception:
                pass
        threading.Thread(target=call_mcp, daemon=True).start()
        cancel = read_reply()
        log.write(json.dumps({{"cancel_method":cancel.get("method")}}) + "\n")
        log.flush()
        break
"#,
            log_path = log_path.to_string_lossy()
        ),
    );

    let mcp_backend = AcpBackend::new(AcpConfig {
        backend: subrun::domain::BackendId::Agy,
        program: fake_acp_mcp,
        args: Vec::new(),
        env: Vec::new(),
        isolate_copilot_home: false,
        cwd: dir.path().to_path_buf(),
        tool_bridge: ToolBridgeMode::Mcp,
        capture_grace: Duration::from_millis(40),
    });

    let mcp_events = drain_events(
        mcp_backend
            .complete(tool_request(ToolChoice::Auto, OutputFormat::Text))
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(mcp_events.iter().any(|e| matches!(
        e,
        CanonicalEvent::ToolCallStart { index: 0, name, .. } if name == "get_weather"
    )));
    assert_eq!(
        mcp_events.last(),
        Some(&CanonicalEvent::Done {
            stop_reason: StopReason::ToolUse
        })
    );

    let mut logged = String::new();
    for _ in 0..40 {
        logged = std::fs::read_to_string(&log_path).unwrap_or_default();
        if logged.lines().count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut lines = logged
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap());
    let perms = lines.next().unwrap();
    assert_eq!(
        perms["r1"],
        json!({ "outcome": "selected", "optionId": "deny" })
    );
    assert_eq!(
        perms["r2"],
        json!({ "outcome": "selected", "optionId": "allow" })
    );
    let cancel = lines.next().unwrap();
    assert_eq!(cancel["cancel_method"], json!("session/cancel"));
}

#[tokio::test]
async fn acp_backend_isolates_copilot_home_and_cleans_up_on_drop() {
    let dir = TempDir::new().unwrap();
    let fake_acp = write_executable_script(
        &dir,
        "fake_copilot_env.py",
        r#"#!/usr/bin/env python3
import json, os, sys
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1}}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"s-env"}}), flush=True)
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        payload = json.dumps({
            "copilot_home": os.environ.get("COPILOT_HOME", ""),
            "plugin_dir_only": os.environ.get("COPILOT_PLUGIN_DIR_ONLY", ""),
            "exists": os.path.isdir(os.environ.get("COPILOT_HOME", "")),
        })
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":payload}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn","usage":{"inputTokens":1,"outputTokens":1}}}), flush=True)
"#,
    );

    let backend = AcpBackend::new(AcpConfig {
        backend: subrun::domain::BackendId::Copilot,
        program: fake_acp,
        args: Vec::new(),
        env: vec![("COPILOT_PLUGIN_DIR_ONLY".to_owned(), "true".to_owned())],
        isolate_copilot_home: true,
        cwd: dir.path().to_path_buf(),
        tool_bridge: ToolBridgeMode::Auto,
        capture_grace: Duration::from_millis(20),
    });

    let mut req = tool_request(ToolChoice::None, OutputFormat::Text);
    req.tools.clear();
    let events = drain_events(backend.complete(req).await.unwrap())
        .await
        .unwrap();
    let observed: Value = serde_json::from_str(&collect_text(&events)).unwrap();
    let copilot_home = observed["copilot_home"].as_str().unwrap();
    assert!(!copilot_home.is_empty());
    assert_eq!(observed["exists"], json!(true));
    assert_eq!(observed["plugin_dir_only"], json!("true"));
    if let Ok(home) = std::env::var("HOME") {
        assert_ne!(Path::new(copilot_home), Path::new(&home).join(".copilot"));
    }

    drop(backend);
    let mut removed = false;
    for _ in 0..40 {
        if !Path::new(copilot_home).exists() {
            removed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        removed,
        "isolated COPILOT_HOME {copilot_home} persisted after drop"
    );
}

#[test]
fn vscode_lm_forwards_tools_and_parses_streaming_delta_tool_calls() {
    let mut req = tool_request(
        ToolChoice::Tool("get_weather".to_owned()),
        OutputFormat::JsonSchema {
            name: "wx".to_owned(),
            schema: json!({ "type": "object" }),
            strict: true,
        },
    );
    req.messages.push(CanonicalMessage {
        role: CanonicalRole::Assistant,
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_prev".to_owned(),
            name: "get_weather".to_owned(),
            arguments: json!({ "city": "Dublin" }),
        }],
        tool_result: None,
        reasoning_signatures: Vec::new(),
        images: Vec::new(),
    });
    req.messages.push(CanonicalMessage {
        role: CanonicalRole::Tool,
        content: String::new(),
        tool_calls: Vec::new(),
        tool_result: Some(ToolResult {
            tool_call_id: "call_prev".to_owned(),
            content: "14C".to_owned(),
            is_error: false,
        }),
        reasoning_signatures: Vec::new(),
        images: Vec::new(),
    });

    let body = build_request_body(&req, ToolBridgeMode::Auto);
    assert_eq!(body["tools"].as_array().unwrap().len(), 2);
    assert_eq!(
        body["tool_choice"],
        json!({ "type": "function", "function": { "name": "get_weather" } })
    );
    assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "call_prev");
    assert_eq!(body["messages"][3]["role"], "tool");
    assert_eq!(body["messages"][3]["tool_call_id"], "call_prev");
    assert_eq!(body["messages"][3]["content"], "14C");
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["response_format"]["json_schema"]["name"], "wx");

    let xml_body = build_request_body(&req, ToolBridgeMode::Xml);
    assert!(xml_body.get("tools").is_none());
    assert!(xml_body.get("tool_choice").is_none());
    assert!(
        xml_body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("<tool_call>")
    );

    let mut parser = OpenAiSseParser::new();
    let mut events = Vec::new();
    for line in [
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"get_weather","arguments":"{\"city\":"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Dublin\"}"}},{"index":1,"id":"call_b","type":"function","function":{"name":"add_numbers","arguments":"{\"a\":1,\"b\":2}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":8,"completion_tokens":5}}"#,
    ] {
        events.extend(parser.parse_line(line).unwrap());
    }
    assert_eq!(
        events,
        vec![
            CanonicalEvent::ToolCallStart {
                index: 0,
                id: "call_a".to_owned(),
                name: "get_weather".to_owned(),
            },
            CanonicalEvent::ToolCallDelta {
                index: 0,
                arguments_json: "{\"city\":".to_owned(),
            },
            CanonicalEvent::ToolCallDelta {
                index: 0,
                arguments_json: "\"Dublin\"}".to_owned(),
            },
            CanonicalEvent::ToolCallStart {
                index: 1,
                id: "call_b".to_owned(),
                name: "add_numbers".to_owned(),
            },
            CanonicalEvent::ToolCallDelta {
                index: 1,
                arguments_json: "{\"a\":1,\"b\":2}".to_owned(),
            },
            CanonicalEvent::ToolCallEnd { index: 0 },
            CanonicalEvent::ToolCallEnd { index: 1 },
            CanonicalEvent::Usage(Usage {
                input_tokens: 8,
                output_tokens: 5,
            }),
            CanonicalEvent::Done {
                stop_reason: StopReason::ToolUse,
            },
        ]
    );
}

#[tokio::test]
async fn child_env_and_mcp_config_expose_only_dummy_and_ephemeral_tokens() {
    let bundle = CaBundlePaths {
        ca_pem_path: "/tmp/subrun-ca.pem".into(),
        merged_bundle_path: "/tmp/subrun-ca-bundle.pem".into(),
    };
    let env = build_child_env(8787, 8788, &bundle, false);
    for (k, v) in &env {
        if k == "OPENAI_API_KEY" || k == "ANTHROPIC_API_KEY" {
            assert_eq!(v, DUMMY_API_KEY);
        }
        assert!(!v.contains("sk-ant-"));
        assert!(!v.contains("sk-proj-"));
        assert!(!v.contains("ghp_"));
        assert!(!v.contains("gho_"));
    }

    let bridge = McpBridge::start(sample_tools(), Duration::from_millis(20))
        .await
        .unwrap();
    let config_str = serde_json::to_string(&bridge.claude_mcp_config_json()).unwrap();
    assert!(config_str.contains(bridge.auth_token()));
    for (k, v) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if v.len() >= 8
            && (upper.contains("TOKEN")
                || upper.contains("SECRET")
                || upper.contains("API_KEY")
                || upper.contains("AUTH"))
        {
            assert!(
                !config_str.contains(&v),
                "host env secret {k} leaked into MCP config"
            );
        }
    }
}
