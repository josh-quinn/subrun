use std::time::{Duration, Instant};

use serde_json::json;
use subrun::domain::{
    CanonicalMessage, CanonicalRequest, CanonicalRole, OutputFormat, ToolChoice, ToolDefinition,
};
use subrun::hash::{sha256, sha256_hex};
use subrun::hooks::sha256 as hooks_sha256;
use subrun::session::{
    SessionCache, compute_header_hash, compute_prefix_hashes, render_delta_prompt,
};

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
    assert_eq!(render_delta_prompt(&turn2.messages[matched.delta_start..]), "What word?");
    // Entry is removed while in flight so a forked caller cannot share it.
    assert!(cache.take_match(&turn2, now + Duration::from_secs(5)).is_none());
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
    cache.insert(&r1_next, "a1b", "s1".to_owned(), t0 + Duration::from_secs(2));

    // Inserting r3 evicts r2 (oldest), keeping r1 and r3.
    cache.insert(&r3, "a3", "s3".to_owned(), t0 + Duration::from_secs(3));
    assert_eq!(cache.len(), 2);

    let r2_next = base_req(vec![
        CanonicalMessage::text(CanonicalRole::User, "two"),
        CanonicalMessage::text(CanonicalRole::Assistant, "a2"),
        CanonicalMessage::text(CanonicalRole::User, "two-again"),
    ]);
    assert!(cache.take_match(&r2_next, t0 + Duration::from_secs(4)).is_none());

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
