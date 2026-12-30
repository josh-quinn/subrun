use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::domain::{ReasoningSignature, ReasoningSignatureKind};
use crate::hash::sha256_hex;

pub const MAX_VAULT_ENTRIES: usize = 512;
pub const MAX_SIGNATURE_BYTES: usize = 64 * 1024;
pub const MAX_SIGNATURES_PER_RESPONSE: usize = 32;
pub const DEFAULT_VAULT_TTL_SECS: u64 = 3_600;
const HANDLE_PREFIX: &str = "sigv_";

#[derive(Debug, Clone)]
struct VaultEntry {
    signature: ReasoningSignature,
    expires_at: Instant,
    last_used: Instant,
}

#[derive(Debug, Clone)]
struct ResponseSigEntry {
    handles: Vec<String>,
    expires_at: Instant,
    last_used: Instant,
}

#[derive(Default)]
struct VaultState {
    by_handle: HashMap<String, VaultEntry>,
    by_response: HashMap<String, ResponseSigEntry>,
}

/// Bounded in-memory vault sealing opaque provider reasoning signatures (`WIRE-03`).
///
/// Maps opaque reasoning blobs (`signature_delta`, `redacted_thinking`, `thoughtSignature`,
/// `encrypted_content`) to deterministic local handles (`sigv_<hex>`) with LRU eviction and TTL
/// expiry so multi-turn wire translations preserve signatures without unbounded memory growth
/// or leaking raw host backend internals.
pub struct ReasoningVault {
    max_entries: usize,
    ttl: Duration,
    salt: String,
    state: Mutex<VaultState>,
}

impl Default for ReasoningVault {
    fn default() -> Self {
        Self::new(
            MAX_VAULT_ENTRIES,
            Duration::from_secs(DEFAULT_VAULT_TTL_SECS),
        )
    }
}

impl ReasoningVault {
    pub fn new(max_entries: usize, ttl: Duration) -> Self {
        let salt = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        Self {
            max_entries: max_entries.max(1),
            ttl,
            salt,
            state: Mutex::new(VaultState::default()),
        }
    }

    /// Seals `signature` into a local opaque handle (`sigv_<32 hex chars>`).
    /// Returns `None` if `signature.data` is empty or exceeds `MAX_SIGNATURE_BYTES`.
    pub fn seal(&self, signature: ReasoningSignature) -> Option<String> {
        self.seal_at(signature, Instant::now())
    }

    pub fn seal_at(&self, signature: ReasoningSignature, now: Instant) -> Option<String> {
        if signature.data.is_empty() || signature.data.len() > MAX_SIGNATURE_BYTES {
            return None;
        }
        let kind_tag = match signature.kind {
            ReasoningSignatureKind::AnthropicSignatureDelta => "asd",
            ReasoningSignatureKind::AnthropicRedactedThinking => "art",
            ReasoningSignatureKind::GeminiThoughtSignature => "gts",
            ReasoningSignatureKind::OpenAiEncryptedReasoning => "oer",
        };
        let digest = sha256_hex(format!("{}:{kind_tag}:{}", self.salt, signature.data).as_bytes());
        let handle = format!("{HANDLE_PREFIX}{}", &digest[..32]);

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.by_handle.retain(|_, v| v.expires_at > now);

        if !state.by_handle.contains_key(&handle)
            && state.by_handle.len() >= self.max_entries
            && let Some(oldest) = state
                .by_handle
                .iter()
                .min_by_key(|(_, v)| (v.last_used, v.expires_at))
                .map(|(k, _)| k.clone())
        {
            state.by_handle.remove(&oldest);
        }

        state.by_handle.insert(
            handle.clone(),
            VaultEntry {
                signature,
                expires_at: now + self.ttl,
                last_used: now,
            },
        );
        Some(handle)
    }

    /// Resolves a `sigv_...` handle back to its stored signature, refreshing LRU recency.
    pub fn unseal(&self, handle: &str) -> Option<ReasoningSignature> {
        self.unseal_at(handle, Instant::now())
    }

    pub fn unseal_at(&self, handle: &str, now: Instant) -> Option<ReasoningSignature> {
        if !handle.starts_with(HANDLE_PREFIX) {
            return None;
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let expired = state
            .by_handle
            .get(handle)
            .is_some_and(|e| e.expires_at <= now);
        if expired {
            state.by_handle.remove(handle);
            return None;
        }
        let entry = state.by_handle.get_mut(handle)?;
        entry.last_used = now;
        Some(entry.signature.clone())
    }

    /// Associates sealed signature handles with a response identifier for follow-up turns.
    pub fn associate_response(
        &self,
        response_id: &str,
        signatures: &[ReasoningSignature],
    ) -> Vec<String> {
        let now = Instant::now();
        let handles: Vec<String> = signatures
            .iter()
            .take(MAX_SIGNATURES_PER_RESPONSE)
            .filter_map(|s| self.seal_at(s.clone(), now))
            .collect();
        if handles.is_empty() {
            return handles;
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.by_response.retain(|_, v| v.expires_at > now);
        if !state.by_response.contains_key(response_id)
            && state.by_response.len() >= self.max_entries
            && let Some(oldest) = state
                .by_response
                .iter()
                .min_by_key(|(_, v)| (v.last_used, v.expires_at))
                .map(|(k, _)| k.clone())
        {
            state.by_response.remove(&oldest);
        }
        state.by_response.insert(
            response_id.to_owned(),
            ResponseSigEntry {
                handles: handles.clone(),
                expires_at: now + self.ttl,
                last_used: now,
            },
        );
        handles
    }

    /// Retrieves unsealed reasoning signatures previously associated with `response_id`.
    pub fn signatures_for_response(&self, response_id: &str) -> Vec<ReasoningSignature> {
        let now = Instant::now();
        let handles = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let expired = state
                .by_response
                .get(response_id)
                .is_some_and(|e| e.expires_at <= now);
            if expired {
                state.by_response.remove(response_id);
                return Vec::new();
            }
            match state.by_response.get_mut(response_id) {
                Some(entry) => {
                    entry.last_used = now;
                    entry.handles.clone()
                }
                None => return Vec::new(),
            }
        };
        handles
            .iter()
            .filter_map(|h| self.unseal_at(h, now))
            .collect()
    }

    pub fn len(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.by_handle.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
