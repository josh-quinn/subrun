use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use serde_json::json;
use uuid::Uuid;

use crate::backend::Backend;
use crate::domain::{BackendError, BackendId, ProviderProtocol};
use crate::protocol::anthropic::{self, AnthropicStreamEncoder};
use crate::protocol::openai::{self, OpenAiStreamEncoder};
use crate::protocol::sse::{collect_non_streaming, event_stream_to_sse};
use crate::protocol::{healthz_response, models_response};

const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;

struct AppState<B> {
    backend: Arc<B>,
    backend_id: BackendId,
}

impl<B> Clone for AppState<B> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            backend_id: self.backend_id,
        }
    }
}

/// Builds the unified Axum router shared by both Tier 1 plaintext HTTP and Tier 2 TLS MITM.
pub fn build_router<B: Backend + 'static>(backend: Arc<B>, backend_id: BackendId) -> Router {
    let state = AppState {
        backend,
        backend_id,
    };

    Router::new()
        .route("/v1/chat/completions", post(handle_openai_chat::<B>))
        .route("/openai/v1/chat/completions", post(handle_openai_chat::<B>))
        .route("/v1/messages", post(handle_anthropic_messages::<B>))
        .route(
            "/anthropic/v1/messages",
            post(handle_anthropic_messages::<B>),
        )
        .route("/v1/models", get(handle_models))
        .route("/openai/v1/models", get(handle_models))
        .route("/healthz", get(handle_healthz::<B>))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .with_state(state)
}

async fn handle_openai_chat<B: Backend + 'static>(
    State(state): State<AppState<B>>,
    body: Bytes,
) -> Response {
    let req = match openai::parse_chat_completion_request(&body) {
        Ok(req) => req,
        Err(err) => {
            return error_response(
                ProviderProtocol::OpenAiChat,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &err.to_string(),
            );
        }
    };

    let model = req.model.clone();
    let stream = req.stream;
    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => return backend_error_response(ProviderProtocol::OpenAiChat, err),
    };

    let id = format!("chatcmpl-{}", Uuid::new_v4().simple());
    let created = unix_timestamp_secs();

    if stream {
        let encoder = OpenAiStreamEncoder::new(id, model, created);
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(collected) => Json(openai::encode_non_streaming_response(
                &id,
                &model,
                created,
                collected.text,
                collected.tool_calls,
                collected.usage,
                collected.stop_reason,
            ))
            .into_response(),
            Err(err) => backend_error_response(ProviderProtocol::OpenAiChat, err),
        }
    }
}

async fn handle_anthropic_messages<B: Backend + 'static>(
    State(state): State<AppState<B>>,
    body: Bytes,
) -> Response {
    let req = match anthropic::parse_messages_request(&body) {
        Ok(req) => req,
        Err(err) => {
            return error_response(
                ProviderProtocol::AnthropicMessages,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &err.to_string(),
            );
        }
    };

    let model = req.model.clone();
    let stream = req.stream;
    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => return backend_error_response(ProviderProtocol::AnthropicMessages, err),
    };

    let id = format!("msg_{}", Uuid::new_v4().simple());

    if stream {
        let encoder = AnthropicStreamEncoder::new(id, model);
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(collected) => Json(anthropic::encode_non_streaming_response(
                &id,
                &model,
                collected.text,
                collected.tool_calls,
                collected.usage,
                collected.stop_reason,
            ))
            .into_response(),
            Err(err) => backend_error_response(ProviderProtocol::AnthropicMessages, err),
        }
    }
}

async fn handle_models() -> Response {
    Json(models_response()).into_response()
}

async fn handle_healthz<B: Backend + 'static>(State(state): State<AppState<B>>) -> Response {
    Json(healthz_response(state.backend_id)).into_response()
}

fn sse_response<S>(stream: S) -> Response
where
    S: futures_util::Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static,
{
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

fn backend_error_response(protocol: ProviderProtocol, err: BackendError) -> Response {
    let (status, err_type) = match &err {
        BackendError::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "invalid_request_error"),
        BackendError::UpstreamStatus { status, .. } => (
            StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY),
            "api_error",
        ),
        _ => (StatusCode::BAD_GATEWAY, "api_error"),
    };
    error_response(protocol, status, err_type, &err.to_string())
}

fn error_response(
    protocol: ProviderProtocol,
    status: StatusCode,
    err_type: &str,
    message: &str,
) -> Response {
    let payload = match protocol {
        ProviderProtocol::OpenAiChat => json!({
            "error": {
                "message": message,
                "type": err_type,
            }
        }),
        ProviderProtocol::AnthropicMessages => json!({
            "type": "error",
            "error": {
                "type": err_type,
                "message": message,
            }
        }),
    };
    (status, Json(payload)).into_response()
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
