pub mod anthropic;
pub mod openai;
pub mod sse;

use serde_json::{Value, json};
use thiserror::Error;

use crate::domain::BackendId;
use crate::proxy::diagnostics::TlsDiagnosticsSnapshot;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid JSON payload: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

pub fn models_response() -> Value {
    json!({
        "object": "list",
        "data": [
            {
                "id": "subrun-default",
                "object": "model",
                "created": 0,
                "owned_by": "subrun"
            },
            {
                "id": "gpt-4o",
                "object": "model",
                "created": 0,
                "owned_by": "subrun"
            },
            {
                "id": "claude-sonnet-4-5",
                "object": "model",
                "created": 0,
                "owned_by": "subrun"
            }
        ]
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
