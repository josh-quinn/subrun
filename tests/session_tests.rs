use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use subrun::backend::Backend;
use subrun::backend::acp::{AcpBackend, AcpConfig};
use subrun::backend::claude_cli::{ClaudeCliBackend, build_claude_stream_json_args};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    OutputFormat, ToolBridgeMode, ToolChoice, ToolDefinition,
};
use subrun::hash::{sha256, sha256_hex};
use subrun::hooks::sha256 as hooks_sha256;
use subrun::session::{
    SessionCache, compute_header_hash, compute_prefix_hashes, render_delta_prompt,
};
use tempfile::TempDir;
use tokio::sync::mpsc;

fn base_req(messages: Vec<CanonicalMessage>) -> CanonicalRequest {
    CanonicalRequest {
        model: "claude-sonnet-4-5".to_owned(),
        system: Some("You are concise.".to_owned()),
        messages,
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    }
}

#[test]
fn shared_sha256_and_hooks_reexport_match_fips_180_4_vectors() {
    let empty_hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let abc_hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    assert_eq!(sha256(b""), hooks_sha256(b""));
    assert_eq!(sha256(b"abc"), hooks_sha256(b"abc"));
    assert_eq!(sha256_hex(b""), empty_hex);
    assert_eq!(sha256_hex(b"abc"), abc_hex);
}

#[test]
fn session_cache_matches_extending_prefix_and_renders_exact_user_delta() {
    let now = Instant::now();
    let mut cache = SessionCache::new(4, Duration::from_secs(60));

    let turn1 = base_req(vec![CanonicalMessage::text(
        CanonicalRole::User,
        "Remember COBALT",
    )]);
    assert!(cache.take_match(&turn1, now).is_none());

    cache.insert(&turn1, "Understood.", "sess-1".to_owned(), now);
    assert_eq!(cache.len(), 1);

    let turn2 = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "Remember COBALT"),
        CanonicalMessage::text(CanonicalRole::Assistant, "Understood."),
        CanonicalMessage::text(CanonicalRole::User, "What word?"),
    ]);
    let matched = cache
        .take_match(&turn2, now + Duration::from_secs(5))
        .expect("turn2 extends turn1");
    assert_eq!(matched.value, "sess-1");
    assert_eq!(matched.delta_start, 2);
    assert_eq!(
        render_delta_prompt(&turn2.messages[matched.delta_start..]),
        "What word?"
    );
    // Entry is removed while in flight so a forked caller cannot share it.
    assert!(
        cache
            .take_match(&turn2, now + Duration::from_secs(5))
            .is_none()
    );
    assert!(cache.is_empty());
}

#[test]
fn session_cache_invalidates_on_empty_single_edit_truncation_fork_and_header_changes() {
    let now = Instant::now();
    let mut cache = SessionCache::new(4, Duration::from_secs(60));

    let empty = base_req(Vec::new());
    let turn1 = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "u1")]);
    cache.insert(&turn1, "a1", "s1".to_owned(), now);
    assert!(cache.take_match(&empty, now).is_none());
    assert!(cache.take_match(&turn1, now).is_none());

    let edited_user = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1-edited"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    assert!(cache.take_match(&edited_user, now).is_none());

    let edited_assistant = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1-edited"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    assert!(cache.take_match(&edited_assistant, now).is_none());

    let truncated = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
    ]);
    assert!(cache.take_match(&truncated, now).is_none());

    let mut changed_model = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    changed_model.model = "claude-opus-4".to_owned();
    assert!(cache.take_match(&changed_model, now).is_none());

    let mut changed_system = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    changed_system.system = Some("Different system.".to_owned());
    assert!(cache.take_match(&changed_system, now).is_none());

    let mut changed_tools = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    changed_tools.tools.push(ToolDefinition {
        name: "ping".to_owned(),
        description: None,
        input_schema: json!({"type": "object"}),
    });
    assert!(cache.take_match(&changed_tools, now).is_none());

    let mut changed_choice = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    changed_choice.tool_choice = ToolChoice::Required;
    assert!(cache.take_match(&changed_choice, now).is_none());

    let mut changed_format = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    changed_format.output_format = OutputFormat::JsonObject;
    assert!(cache.take_match(&changed_format, now).is_none());

    // Forking: first turn2 consumes the session, second identical fork misses.
    let turn2 = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "u1"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "u2"),
    ]);
    assert!(cache.take_match(&turn2, now).is_some());
    assert!(cache.take_match(&turn2, now).is_none());
}

#[test]
fn prefix_hashes_preserve_utf8_and_whitespace_but_canonicalize_json_key_order() {
    let utf8_a = base_req(vec![CanonicalMessage::text(
        CanonicalRole::User,
        "café 日本語",
    )]);
    let utf8_b = base_req(vec![CanonicalMessage::text(
        CanonicalRole::User,
        "café 日本語 ",
    )]);
    let utf8_c = base_req(vec![CanonicalMessage::text(
        CanonicalRole::User,
        " café 日本語",
    )]);
    let h_a = compute_prefix_hashes(&utf8_a);
    let h_b = compute_prefix_hashes(&utf8_b);
    let h_c = compute_prefix_hashes(&utf8_c);
    assert_eq!(h_a[0], h_b[0]);
    assert_ne!(h_a[1], h_b[1]);
    assert_ne!(h_a[1], h_c[1]);
    assert_ne!(h_b[1], h_c[1]);

    let mut req_k1 = base_req(Vec::new());
    req_k1.tools.push(ToolDefinition {
        name: "lookup".to_owned(),
        description: Some("Lookup".to_owned()),
        input_schema: json!({
            "type": "object",
            "properties": {
                "b": {"type": "string", "minLength": 1},
                "a": {"type": "integer", "minimum": 0}
            }
        }),
    });
    let mut req_k2 = base_req(Vec::new());
    req_k2.tools.push(ToolDefinition {
        name: "lookup".to_owned(),
        description: Some("Lookup".to_owned()),
        input_schema: json!({
            "properties": {
                "a": {"minimum": 0, "type": "integer"},
                "b": {"minLength": 1, "type": "string"}
            },
            "type": "object"
        }),
    });
    assert_eq!(compute_header_hash(&req_k1), compute_header_hash(&req_k2));
}

#[test]
fn session_cache_enforces_lru_eviction_and_ttl_expiry() {
    let t0 = Instant::now();
    let mut cache = SessionCache::new(2, Duration::from_secs(30));

    let r1 = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "one")]);
    let r2 = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "two")]);
    let r3 = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "three")]);

    cache.insert(&r1, "a1", "s1".to_owned(), t0);
    cache.insert(&r2, "a2", "s2".to_owned(), t0 + Duration::from_secs(1));

    // Touch r1 by taking and reinserting so r2 becomes the LRU entry.
    let r1_next = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "one"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a1"),
        CanonicalMessage::text(CanonicalRole::User, "one-again"),
    ]);
    let m1 = cache
        .take_match(&r1_next, t0 + Duration::from_secs(2))
        .expect("r1 still cached");
    assert_eq!(m1.value, "s1");
    cache.insert(
        &r1_next,
        "a1b",
        "s1".to_owned(),
        t0 + Duration::from_secs(2),
    );

    // Inserting r3 evicts r2 (oldest), keeping r1 and r3.
    cache.insert(&r3, "a3", "s3".to_owned(), t0 + Duration::from_secs(3));
    assert_eq!(cache.len(), 2);

    let r2_next = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "two"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a2"),
        CanonicalMessage::text(CanonicalRole::User, "two-again"),
    ]);
    assert!(
        cache
            .take_match(&r2_next, t0 + Duration::from_secs(4))
            .is_none()
    );

    let r3_next = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "three"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a3"),
        CanonicalMessage::text(CanonicalRole::User, "three-again"),
    ]);
    // At t0 + 33, r3 has reached its 30s TTL (expires_at == t0 + 33) and must be evicted.
    assert!(
        cache
            .take_match(&r3_next, t0 + Duration::from_secs(33))
            .is_none()
    );
    assert!(cache.is_empty());
}

fn write_executable_script(dir: &TempDir, name: &str, contents: &str) -> String {
    let path = dir.path().join(name);
    fs::write(&path, contents).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    }
    path.to_string_lossy().into_owned()
}

async fn drain_events(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> Result<String, BackendError> {
    let mut text = String::new();
    while let Some(item) = rx.recv().await {
        if let CanonicalEvent::TextDelta(chunk) = item? {
            text.push_str(&chunk);
        }
    }
    Ok(text)
}

fn read_json_lines(path: &Path) -> Vec<Value> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid log JSON line"))
        .collect()
}

fn fake_acp_script(log_path: &Path, pid_path: &Path, fail_once_file: Option<&Path>) -> String {
    let fail_once = fail_once_file
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        r#"#!/usr/bin/env python3
import json, os, sys

log_path = {log_path:?}
pid_path = {pid_path:?}
fail_once_file = {fail_once:?}
session_counter = 0

with open(pid_path, "a", encoding="utf-8") as f:
    f.write(f"{{os.getpid()}}\n")

def log(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        session_counter += 1
        sid = f"s-{{os.getpid()}}-{{session_counter}}"
        log({{"event": "session/new", "pid": os.getpid(), "sessionId": sid}})
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": sid}}}})
    elif method == "session/prompt":
        params = msg.get("params", {{}})
        sid = params.get("sessionId")
        prompt_text = params.get("prompt", [{{}}])[0].get("text", "")
        log({{"event": "session/prompt", "pid": os.getpid(), "sessionId": sid, "text": prompt_text}})
        if fail_once_file and os.path.exists(fail_once_file):
            os.remove(fail_once_file)
            emit({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "stale session"}}}})
            continue
        reply = f"reply:{{prompt_text}}"
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": reply}}
                }}
            }}
        }})
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#,
        log_path = log_path.to_string_lossy(),
        pid_path = pid_path.to_string_lossy(),
    )
}

fn acp_test_backend(program: String, cwd: &Path) -> AcpBackend {
    AcpBackend::new(AcpConfig {
        backend: BackendId::Copilot,
        program,
        args: Vec::new(),
        env: Vec::new(),
        isolate_copilot_home: false,
        cwd: cwd.to_path_buf(),
        tool_bridge: ToolBridgeMode::Xml,
        capture_grace: Duration::from_millis(50),
    })
}

#[tokio::test]
async fn acp_backend_reuses_warm_session_on_delta_and_resets_on_edited_prefix() {
    let dir = TempDir::new().expect("tempdir");
    let log_path = dir.path().join("acp.log");
    let pid_path = dir.path().join("acp.pids");
    let script = write_executable_script(
        &dir,
        "fake-acp.py",
        &fake_acp_script(&log_path, &pid_path, None),
    );
    let backend = acp_test_backend(script, dir.path());

    let turn1 = base_req(vec![CanonicalMessage::text(
        CanonicalRole::User,
        "Remember COBALT",
    )]);
    let reply1 = drain_events(backend.complete(turn1).await.expect("turn1 spawn"))
        .await
        .expect("turn1 ok");
    assert_eq!(
        reply1,
        "reply:System:\nYou are concise.\n\nUser:\nRemember COBALT"
    );

    let turn2 = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "Remember COBALT"),
        CanonicalMessage::text(CanonicalRole::Assistant, &reply1),
        CanonicalMessage::text(CanonicalRole::User, "What word?"),
    ]);
    let reply2 = drain_events(backend.complete(turn2).await.expect("turn2 send"))
        .await
        .expect("turn2 ok");
    assert_eq!(reply2, "reply:What word?");

    let turn3_edited = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "Remember AMBER"),
        CanonicalMessage::text(CanonicalRole::Assistant, &reply1),
        CanonicalMessage::text(CanonicalRole::User, "What word?"),
    ]);
    let reply3 = drain_events(backend.complete(turn3_edited).await.expect("turn3 send"))
        .await
        .expect("turn3 ok");
    assert!(reply3.contains("Remember AMBER"));

    let entries = read_json_lines(&log_path);
    let news: Vec<&Value> = entries
        .iter()
        .filter(|e| e["event"] == "session/new")
        .collect();
    let prompts: Vec<&Value> = entries
        .iter()
        .filter(|e| e["event"] == "session/prompt")
        .collect();
    assert_eq!(
        news.len(),
        2,
        "turn2 must skip session/new, turn3 must allocate fresh session"
    );
    assert_eq!(prompts.len(), 3);
    assert_eq!(prompts[0]["sessionId"], news[0]["sessionId"]);
    assert_eq!(prompts[1]["sessionId"], news[0]["sessionId"]);
    assert_eq!(prompts[1]["text"], "What word?");
    assert_eq!(prompts[2]["sessionId"], news[1]["sessionId"]);
    assert_ne!(prompts[2]["sessionId"], prompts[0]["sessionId"]);
    assert!(
        prompts[2]["text"]
            .as_str()
            .unwrap()
            .contains("Remember AMBER")
    );
}

#[tokio::test]
async fn acp_backend_clears_cached_sessions_when_child_dies_and_retries_pre_flush_error() {
    let dir = TempDir::new().expect("tempdir");
    let log_path = dir.path().join("acp.log");
    let pid_path = dir.path().join("acp.pids");
    let fail_once_path = dir.path().join("fail_once");
    let script = write_executable_script(
        &dir,
        "fake-acp.py",
        &fake_acp_script(&log_path, &pid_path, Some(&fail_once_path)),
    );
    let backend = acp_test_backend(script, dir.path());

    // Turn 1 establishes warm session on PID 1.
    let turn1 = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "hello")]);
    let reply1 = drain_events(backend.complete(turn1).await.expect("turn1"))
        .await
        .expect("turn1 ok");

    // Kill PID 1 externally and wait until it exits before Turn 2.
    let pid1 = fs::read_to_string(&pid_path)
        .expect("pidfile exists")
        .lines()
        .next()
        .expect("pid1 recorded")
        .trim()
        .to_owned();
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid1])
        .status()
        .expect("kill pid1");
    for _ in 0..50 {
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid1])
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let turn2 = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "hello"),
        CanonicalMessage::text(CanonicalRole::Assistant, &reply1),
        CanonicalMessage::text(CanonicalRole::User, "after-crash"),
    ]);
    let reply2 = drain_events(backend.complete(turn2.clone()).await.expect("turn2"))
        .await
        .expect("turn2 ok");
    assert!(reply2.contains("System:\nYou are concise."));
    assert!(reply2.contains("after-crash"));

    // Arm a single pre-flush JSON-RPC error on the next reused warm session prompt.
    fs::write(&fail_once_path, "1").expect("arm fail_once");
    let mut turn3_msgs = turn2.messages;
    turn3_msgs.push(CanonicalMessage::text(CanonicalRole::Assistant, &reply2));
    turn3_msgs.push(CanonicalMessage::text(
        CanonicalRole::User,
        "after-stale-error",
    ));
    let turn3 = base_req(turn3_msgs);
    let reply3 = drain_events(backend.complete(turn3).await.expect("turn3"))
        .await
        .expect("turn3 retries with fresh session and succeeds");
    assert!(reply3.contains("System:\nYou are concise."));
    assert!(reply3.contains("after-stale-error"));

    let entries = read_json_lines(&log_path);
    let prompts: Vec<&Value> = entries
        .iter()
        .filter(|e| e["event"] == "session/prompt")
        .collect();
    // 1 (turn1) + 1 (turn2 fresh after crash) + 1 (turn3 failed warm attempt) + 1 (turn3 fresh retry)
    assert_eq!(prompts.len(), 4);
    assert_ne!(prompts[0]["pid"], prompts[1]["pid"]);
    assert_ne!(prompts[0]["sessionId"], prompts[1]["sessionId"]);
    // Failed warm attempt reused turn2's sessionId, then retry allocated a brand-new sessionId.
    assert_eq!(prompts[2]["sessionId"], prompts[1]["sessionId"]);
    assert_eq!(prompts[2]["text"], "after-stale-error");
    assert_ne!(prompts[3]["sessionId"], prompts[2]["sessionId"]);
    assert!(
        prompts[3]["text"]
            .as_str()
            .unwrap()
            .contains("System:\nYou are concise.")
    );
}

fn fake_claude_script(log_path: &Path, pid_path: &Path, rate_limit_file: Option<&Path>) -> String {
    let rate_limit = rate_limit_file
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        r#"#!/usr/bin/env python3
import json, os, sys

log_path = {log_path:?}
pid_path = {pid_path:?}
rate_limit_file = {rate_limit:?}
argv = sys.argv[1:]

with open(pid_path, "a", encoding="utf-8") as f:
    f.write(f"{{os.getpid()}}\n")

def log(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

if "--input-format" not in argv:
    log({{"mode": "per_request", "pid": os.getpid(), "argv": argv}})
    emit({{
        "type": "stream_event",
        "event": {{
            "type": "content_block_delta",
            "delta": {{"type": "text_delta", "text": "fallback-ok"}}
        }}
    }})
    emit({{"type": "result", "stop_reason": "end_turn", "usage": {{"input_tokens": 1, "output_tokens": 1}}}})
    sys.exit(0)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    frame = json.loads(line)
    content = frame.get("message", {{}}).get("content", "")
    log({{"mode": "stream_json", "pid": os.getpid(), "argv": argv, "content": content}})
    if rate_limit_file and os.path.exists(rate_limit_file):
        os.remove(rate_limit_file)
        emit({{"type": "result", "is_error": True, "result": "429 rate limit exceeded"}})
        sys.exit(1)
    reply = f"claude:{{content}}"
    emit({{
        "type": "stream_event",
        "event": {{
            "type": "content_block_delta",
            "delta": {{"type": "text_delta", "text": reply}}
        }}
    }})
    emit({{"type": "result", "stop_reason": "end_turn", "usage": {{"input_tokens": 2, "output_tokens": 2}}}})
"#,
        log_path = log_path.to_string_lossy(),
        pid_path = pid_path.to_string_lossy(),
    )
}

#[test]
fn build_claude_stream_json_args_emits_required_flags_and_optional_system_prompt() {
    let args = build_claude_stream_json_args(&base_req(Vec::new()));
    let expected = vec![
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--setting-sources",
        "",
        "--no-session-persistence",
        "--tools",
        "",
        "--disable-slash-commands",
        "--permission-mode",
        "dontAsk",
        "--model",
        "claude-sonnet-4-5",
        "--system-prompt",
        "You are concise.",
    ];
    assert_eq!(args, expected);

    let mut non_claude = base_req(Vec::new());
    non_claude.model = "gpt-4o".to_owned();
    assert!(!build_claude_stream_json_args(&non_claude).contains(&"--model".to_owned()));

    let mut no_sys = base_req(Vec::new());
    no_sys.system = Some("   ".to_owned());
    assert!(!build_claude_stream_json_args(&no_sys).contains(&"--system-prompt".to_owned()));
}

#[tokio::test]
async fn claude_cli_reuses_same_pid_across_extending_turns_and_respawns_on_mismatch() {
    let dir = TempDir::new().expect("tempdir");
    let log_path = dir.path().join("claude.log");
    let pid_path = dir.path().join("claude.pids");
    let script = write_executable_script(
        &dir,
        "fake-claude.py",
        &fake_claude_script(&log_path, &pid_path, None),
    );
    let backend = ClaudeCliBackend::new(script).with_tool_bridge(ToolBridgeMode::Xml);

    let turn1 = base_req(vec![CanonicalMessage::text(
        CanonicalRole::User,
        "Remember COBALT",
    )]);
    let reply1 = drain_events(backend.complete(turn1).await.expect("turn1"))
        .await
        .expect("turn1 ok");
    assert_eq!(reply1, "claude:Remember COBALT");

    let turn2 = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "Remember COBALT"),
        CanonicalMessage::text(CanonicalRole::Assistant, &reply1),
        CanonicalMessage::text(CanonicalRole::User, "What word?"),
    ]);
    let reply2 = drain_events(backend.complete(turn2).await.expect("turn2"))
        .await
        .expect("turn2 ok");
    assert_eq!(reply2, "claude:What word?");

    let turn3_edited = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "Remember AMBER"),
        CanonicalMessage::text(CanonicalRole::Assistant, &reply1),
        CanonicalMessage::text(CanonicalRole::User, "What word?"),
    ]);
    let reply3 = drain_events(backend.complete(turn3_edited).await.expect("turn3"))
        .await
        .expect("turn3 ok");
    assert!(reply3.contains("Remember AMBER"));

    let entries = read_json_lines(&log_path);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["mode"], "stream_json");
    assert_eq!(entries[1]["mode"], "stream_json");
    assert_eq!(entries[2]["mode"], "stream_json");
    assert_eq!(entries[0]["pid"], entries[1]["pid"], "turn2 must reuse PID");
    assert_eq!(entries[1]["content"], "What word?");
    assert_ne!(
        entries[2]["pid"], entries[0]["pid"],
        "edited prefix must kill old PID and respawn"
    );
    assert!(
        entries[2]["content"]
            .as_str()
            .unwrap()
            .contains("Remember AMBER")
    );
}

#[tokio::test]
async fn claude_cli_respawns_after_kill_skips_retry_on_429_and_falls_back_for_schema_and_mcp() {
    let dir = TempDir::new().expect("tempdir");
    let log_path = dir.path().join("claude.log");
    let pid_path = dir.path().join("claude.pids");
    let rate_limit_path = dir.path().join("rate_limit_once");
    let script = write_executable_script(
        &dir,
        "fake-claude.py",
        &fake_claude_script(&log_path, &pid_path, Some(&rate_limit_path)),
    );
    let backend = ClaudeCliBackend::new(script).with_tool_bridge(ToolBridgeMode::Mcp);

    let turn1 = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "alpha")]);
    let reply1 = drain_events(backend.complete(turn1).await.expect("turn1"))
        .await
        .expect("turn1 ok");

    // Kill persistent child between turns.
    let pid1 = fs::read_to_string(&pid_path)
        .expect("pidfile exists")
        .lines()
        .next()
        .expect("pid1")
        .trim()
        .to_owned();
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid1])
        .status()
        .expect("kill pid1");
    for _ in 0..50 {
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid1])
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let turn2 = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "alpha"),
        CanonicalMessage::text(CanonicalRole::Assistant, &reply1),
        CanonicalMessage::text(CanonicalRole::User, "beta"),
    ]);
    let reply2 = drain_events(backend.complete(turn2.clone()).await.expect("turn2"))
        .await
        .expect("turn2 respawns cleanly");
    assert!(reply2.contains("alpha"));
    assert!(reply2.contains("beta"));

    // Arm 429 rate-limit error on reused warm child: must NOT spawn a second claude process.
    fs::write(&rate_limit_path, "1").expect("arm rate limit");
    let mut turn3_msgs = turn2.messages;
    turn3_msgs.push(CanonicalMessage::text(CanonicalRole::Assistant, &reply2));
    turn3_msgs.push(CanonicalMessage::text(CanonicalRole::User, "gamma"));
    let turn3 = base_req(turn3_msgs);
    let err = drain_events(backend.complete(turn3).await.expect("turn3"))
        .await
        .expect_err("rate-limit error must propagate");
    assert!(err.to_string().contains("429"), "unexpected error: {err}");

    let after_429 = read_json_lines(&log_path);
    assert_eq!(after_429.len(), 3, "429 must not retry with a second spawn");
    assert_ne!(after_429[0]["pid"], after_429[1]["pid"]);
    assert_eq!(after_429[2]["pid"], after_429[1]["pid"]);
    assert_eq!(after_429[2]["content"], "gamma");

    // OutputFormat::JsonSchema falls back to per-request spawn with --json-schema.
    let mut schema_req = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "json")]);
    schema_req.output_format = OutputFormat::JsonSchema {
        name: "out".to_owned(),
        schema: json!({"type": "object"}),
        strict: true,
    };
    let schema_reply = drain_events(backend.complete(schema_req).await.expect("schema"))
        .await
        .expect("schema ok");
    assert_eq!(schema_reply, "fallback-ok");

    // MCP tool turns fall back to per-request spawn with --mcp-config.
    let mut mcp_req = base_req(vec![CanonicalMessage::text(CanonicalRole::User, "tool")]);
    mcp_req.tools.push(ToolDefinition {
        name: "ping".to_owned(),
        description: Some("Ping".to_owned()),
        input_schema: json!({"type": "object"}),
    });
    let mcp_reply = drain_events(backend.complete(mcp_req).await.expect("mcp"))
        .await
        .expect("mcp ok");
    assert_eq!(mcp_reply, "fallback-ok");

    let all_entries = read_json_lines(&log_path);
    assert_eq!(all_entries.len(), 5);
    assert_eq!(all_entries[3]["mode"], "per_request");
    assert!(
        all_entries[3]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "--json-schema")
    );
    assert_eq!(all_entries[4]["mode"], "per_request");
    assert!(
        all_entries[4]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "--mcp-config")
    );
}
