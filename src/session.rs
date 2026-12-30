use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::backend::render_prompt_with_system;
use crate::domain::{CanonicalMessage, CanonicalRequest, CanonicalRole, OutputFormat, ToolChoice};
use crate::hash::sha256;

const SESSION_HASH_VERSION: &str = "subrun-session-v1";

pub const DEFAULT_SESSION_CACHE_CAPACITY: usize = 16;
pub const DEFAULT_SESSION_TTL: Duration = Duration::from_secs(3600);

/// Accumulates length-prefixed canonical UTF-8 bytes to eliminate delimiter collisions.
#[derive(Debug, Default)]
pub struct PrefixHasher {
    buf: Vec<u8>,
}

impl PrefixHasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn push_u8(&mut self, byte: u8) {
        self.buf.push(byte);
    }

    pub fn push_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    pub fn push_len(&mut self, len: usize) {
        self.buf.extend_from_slice(&(len as u64).to_le_bytes());
    }

    pub fn push_str(&mut self, s: &str) {
        self.push_len(s.len());
        self.buf.extend_from_slice(s.as_bytes());
    }

    pub fn push_opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(text) => {
                self.push_u8(1);
                self.push_str(text);
            }
            None => self.push_u8(0),
        }
    }

    pub fn push_json(&mut self, value: &Value) {
        let canonical = canonicalize_json(value);
        let serialized = serde_json::to_string(&canonical).expect("serializing canonical JSON");
        self.push_str(&serialized);
    }

    pub fn finish(self) -> [u8; 32] {
        sha256(&self.buf)
    }
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> =
                map.iter().map(|(k, v)| (k, canonicalize_json(v))).collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Computes the canonical SHA-256 digest of request metadata excluding messages.
pub fn compute_header_hash(req: &CanonicalRequest) -> [u8; 32] {
    let mut hasher = PrefixHasher::new();
    hasher.push_str(SESSION_HASH_VERSION);
    hasher.push_str(&req.model);
    hasher.push_opt_str(req.system.as_deref());

    let tools = req.effective_tools();
    hasher.push_len(tools.len());
    for tool in tools {
        hasher.push_str(&tool.name);
        hasher.push_opt_str(tool.description.as_deref());
        hasher.push_json(&tool.input_schema);
    }

    match &req.tool_choice {
        ToolChoice::Auto => hasher.push_u8(0),
        ToolChoice::None => hasher.push_u8(1),
        ToolChoice::Required => hasher.push_u8(2),
        ToolChoice::Tool(name) => {
            hasher.push_u8(3);
            hasher.push_str(name);
        }
    }

    match &req.output_format {
        OutputFormat::Text => hasher.push_u8(0),
        OutputFormat::JsonObject => hasher.push_u8(1),
        OutputFormat::JsonSchema {
            name,
            schema,
            strict,
        } => {
            hasher.push_u8(2);
            hasher.push_str(name);
            hasher.push_bool(*strict);
            hasher.push_json(schema);
        }
    }

    hasher.finish()
}

fn hash_message(prev: [u8; 32], msg: &CanonicalMessage) -> [u8; 32] {
    let mut hasher = PrefixHasher::new();
    hasher.push_raw(&prev);
    hasher.push_str(msg.role.label());
    hasher.push_str(&msg.content);

    hasher.push_len(msg.tool_calls.len());
    for tc in &msg.tool_calls {
        hasher.push_str(&tc.id);
        hasher.push_str(&tc.name);
        hasher.push_json(&tc.arguments);
    }

    match &msg.tool_result {
        Some(tr) => {
            hasher.push_u8(1);
            hasher.push_str(&tr.tool_call_id);
            hasher.push_bool(tr.is_error);
            hasher.push_str(&tr.content);
        }
        None => hasher.push_u8(0),
    }

    hasher.push_len(msg.images.len());
    for img in &msg.images {
        hasher.push_str(&img.media_type);
        hasher.push_str(&img.data_base64);
    }

    hasher.finish()
}

/// Computes rolling prefix hashes `[h_0, h_1, ..., h_n]` where `h_0` is the header hash.
pub fn compute_prefix_hashes(req: &CanonicalRequest) -> Vec<[u8; 32]> {
    let mut hashes = Vec::with_capacity(req.messages.len() + 1);
    let mut current = compute_header_hash(req);
    hashes.push(current);
    for msg in &req.messages {
        current = hash_message(current, msg);
        hashes.push(current);
    }
    hashes
}

/// Computes the expected prefix hash and message count after appending `assistant_text`.
pub fn compute_post_turn_hash(req: &CanonicalRequest, assistant_text: &str) -> (usize, [u8; 32]) {
    let mut current = compute_header_hash(req);
    for msg in &req.messages {
        current = hash_message(current, msg);
    }
    if assistant_text.is_empty() {
        (req.messages.len(), current)
    } else {
        let synthetic = CanonicalMessage::text(CanonicalRole::Assistant, assistant_text);
        (req.messages.len() + 1, hash_message(current, &synthetic))
    }
}

/// Warm session entry removed from [`SessionCache`] for exclusive use during one turn.
#[derive(Debug, PartialEq, Eq)]
pub struct MatchedSession<V> {
    pub value: V,
    pub delta_start: usize,
}

#[derive(Debug)]
struct CacheEntry<V> {
    consumed_len: usize,
    expected_prefix_hash: [u8; 32],
    last_used: Instant,
    last_used_seq: u64,
    expires_at: Instant,
    value: V,
}

/// Bounded LRU + TTL cache mapping rolling prefix hashes to exclusive warm session handles.
#[derive(Debug)]
pub struct SessionCache<V> {
    capacity: usize,
    ttl: Duration,
    next_seq: u64,
    entries: Vec<CacheEntry<V>>,
}

impl<V> SessionCache<V> {
    pub fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            capacity,
            ttl,
            next_seq: 0,
            entries: Vec::with_capacity(capacity.min(DEFAULT_SESSION_CACHE_CAPACITY)),
        }
    }

    pub fn take_match(
        &mut self,
        req: &CanonicalRequest,
        now: Instant,
    ) -> Option<MatchedSession<V>> {
        self.prune_expired(now);
        if req.messages.len() <= 1 || self.entries.is_empty() {
            return None;
        }

        let hashes = compute_prefix_hashes(req);
        let best_idx = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                req.messages.len() > entry.consumed_len
                    && hashes[entry.consumed_len] == entry.expected_prefix_hash
            })
            .max_by_key(|(_, entry)| (entry.consumed_len, entry.last_used, entry.last_used_seq))
            .map(|(idx, _)| idx)?;

        let entry = self.entries.swap_remove(best_idx);
        Some(MatchedSession {
            value: entry.value,
            delta_start: entry.consumed_len,
        })
    }

    pub fn insert(&mut self, req: &CanonicalRequest, assistant_text: &str, value: V, now: Instant) {
        if self.capacity == 0 || self.ttl.is_zero() {
            return;
        }
        self.prune_expired(now);

        let (consumed_len, expected_prefix_hash) = compute_post_turn_hash(req, assistant_text);
        self.entries.retain(|entry| {
            !(entry.consumed_len == consumed_len
                && entry.expected_prefix_hash == expected_prefix_hash)
        });

        while self.entries.len() >= self.capacity {
            let lru_idx = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| (entry.last_used, entry.last_used_seq))
                .map(|(idx, _)| idx)
                .expect("entries non-empty");
            self.entries.swap_remove(lru_idx);
        }

        self.next_seq = self.next_seq.wrapping_add(1);
        let expires_at = now.checked_add(self.ttl).unwrap_or(now);
        self.entries.push(CacheEntry {
            consumed_len,
            expected_prefix_hash,
            last_used: now,
            last_used_seq: self.next_seq,
            expires_at,
            value,
        });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|entry| now < entry.expires_at);
    }
}

/// Renders only the appended delta messages using the same formatting rules as full prompts.
pub fn render_delta_prompt(delta: &[CanonicalMessage]) -> String {
    let synthetic = CanonicalRequest {
        model: String::new(),
        system: None,
        messages: delta.to_vec(),
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    render_prompt_with_system(&synthetic, false)
}
