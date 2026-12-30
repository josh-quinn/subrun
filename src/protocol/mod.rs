pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod reasoning_vault;
pub mod responses;
pub mod sse;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use thiserror::Error;

use crate::config::ModelAliasTarget;
use crate::domain::BackendId;
use crate::proxy::diagnostics::TlsDiagnosticsSnapshot;

const BASELINE_MODELS: &[&str] = &["subrun-default", "gpt-4o", "claude-sonnet-4-5"];

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid JSON payload: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

pub fn models_response() -> Value {
    models_response_for_aliases(&BTreeMap::new())
}

/// Builds the OpenAI-compatible `GET /v1/models` payload combining baseline defaults with
/// configured `config.aliases` (exact aliases advertise their key; wildcard `*` prefix aliases
/// advertise their concrete target `model` rather than a literal `*` pattern).
pub fn models_response_for_aliases(aliases: &BTreeMap<String, ModelAliasTarget>) -> Value {
    let mut entries: Vec<(String, String)> = BASELINE_MODELS
        .iter()
        .map(|id| ((*id).to_owned(), "subrun".to_owned()))
        .collect();
    let mut exact_ids = BTreeSet::new();

    // First pass: exact alias keys take precedence and update matching baseline `owned_by`.
    for (pattern, target) in aliases {
        if pattern.ends_with('*') || pattern.trim().is_empty() {
            continue;
        }
        exact_ids.insert(pattern.as_str());
        let owner = target.backend.as_str().to_owned();
        if let Some(existing) = entries.iter_mut().find(|(id, _)| id == pattern) {
            existing.1 = owner;
        } else {
            entries.push((pattern.clone(), owner));
        }
    }

    // Second pass: wildcard prefix aliases advertise their concrete target model without duplicates.
    for (pattern, target) in aliases {
        if !pattern.ends_with('*') {
            continue;
        }
        let model = target.model.trim();
        if model.is_empty() || exact_ids.contains(model) {
            continue;
        }
        let owner = target.backend.as_str().to_owned();
        if let Some(existing) = entries.iter_mut().find(|(id, _)| id == model) {
            if existing.1 == "subrun" {
                existing.1 = owner;
            }
        } else {
            entries.push((model.to_owned(), owner));
        }
    }

    let data: Vec<Value> = entries
        .into_iter()
        .map(|(id, owned_by)| {
            json!({
                "id": id,
                "object": "model",
                "created": 0,
                "owned_by": owned_by
            })
        })
        .collect();

    json!({
        "object": "list",
        "data": data
    })
}

pub fn healthz_response(backend: BackendId) -> Value {
    json!({
        "status": "ok",
        "backend": backend.as_str()
    })
}

pub fn healthz_response_with_diagnostics(
    backend: BackendId,
    diagnostics: Option<&TlsDiagnosticsSnapshot>,
) -> Value {
    let mut body = healthz_response(backend);
    if let Some(snapshot) = diagnostics
        && let Ok(val) = serde_json::to_value(snapshot)
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("tls_diagnostics".to_owned(), val);
    }
    body
}
