use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::backend::Backend;
use crate::bridge::xml::normalize_json_output;
use crate::domain::{
    BackendError, BackendId, CanonicalEvent, OutputFormat, ProviderProtocol,
};
use crate::protocol::anthropic::{self, AnthropicStreamEncoder};
use crate::protocol::openai::{self, OpenAiStreamEncoder};
use crate::protocol::sse::{collect_non_streaming, event_stream_to_sse};
use crate::protocol::{
    healthz_response_with_diagnostics, models_response, models_response_for_aliases,
};
use crate::proxy::diagnostics::TlsDiagnostics;

const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;

struct AppState<B> {
    backend: Arc<B>,
    backend_id: BackendId,
    diagnostics: Option<Arc<TlsDiagnostics>>,
}

impl<B> Clone for AppState<B> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            backend_id: self.backend_id,
            diagnostics: self.diagnostics.as_ref().map(Arc::clone),
        }
    }
}

/// Builds the unified Axum router shared by both Tier 1 plaintext HTTP and Tier 2 TLS MITM.
pub fn build_router<B: Backend + 'static>(backend: Arc<B>, backend_id: BackendId) -> Router {
    build_router_with_diagnostics(backend, backend_id, None)
}

/// Builds the unified Axum router exposing live TLS handshake diagnostics on `GET /healthz`.
pub fn build_router_with_diagnostics<B: Backend + 'static>(
    backend: Arc<B>,
    backend_id: BackendId,
    diagnostics: Option<Arc<TlsDiagnostics>>,
) -> Router {
    let state = AppState {
        backend,
        backend_id,
        diagnostics,
    };

    let api_routes = Router::new()
        .route("/v1/chat/completions", post(handle_openai_chat::<B>))
        .route("/openai/v1/chat/completions", post(handle_openai_chat::<B>))
        .route("/v1/messages", post(handle_anthropic_messages::<B>))
        .route(
            "/anthropic/v1/messages",
            post(handle_anthropic_messages::<B>),
        )
        .route("/v1/models", get(handle_models::<B>))
        .route("/openai/v1/models", get(handle_models::<B>))
        .layer(middleware::from_fn(electron_origin_cors));

    api_routes
        .route("/healthz", get(handle_healthz::<B>))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .with_state(state)
}

fn is_allowed_electron_origin(origin: &str) -> bool {
    origin.starts_with("vscode-file://") || origin.starts_with("app://")
}

async fn electron_origin_cors(req: Request, next: Next) -> Response {
    let allowed_origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|origin| is_allowed_electron_origin(origin))
        .and_then(|origin| HeaderValue::from_str(origin).ok());

    if req.method() == Method::OPTIONS
        && let Some(origin) = allowed_origin
    {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        let headers = resp.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(
                "authorization, content-type, x-api-key, anthropic-version, anthropic-dangerous-direct-browser-access",
            ),
        );
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        return resp;
    }

    let mut resp = next.run(req).await;
    if let Some(origin) = allowed_origin {
        let headers = resp.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    resp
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
    let output_format = req.output_format.clone();
    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => return backend_error_response(ProviderProtocol::OpenAiChat, err),
    };

    let id = format!("chatcmpl-{}", Uuid::new_v4().simple());
    let created = unix_timestamp_secs();

    if stream {
        let rx = maybe_normalize_json_stream(rx, &output_format);
        let encoder = OpenAiStreamEncoder::new(id, model, created);
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(mut collected) => {
                if output_format != OutputFormat::Text {
                    collected.text = normalize_json_output(&collected.text);
                }
                Json(openai::encode_non_streaming_response(
                    &id,
                    &model,
                    created,
                    collected.text,
                    collected.tool_calls,
                    collected.usage,
                    collected.stop_reason,
                ))
                .into_response()
            }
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
    let output_format = req.output_format.clone();
    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => return backend_error_response(ProviderProtocol::AnthropicMessages, err),
    };

    let id = format!("msg_{}", Uuid::new_v4().simple());

    if stream {
        let rx = maybe_normalize_json_stream(rx, &output_format);
        let encoder = AnthropicStreamEncoder::new(id, model);
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(mut collected) => {
                if output_format != OutputFormat::Text {
                    collected.text = normalize_json_output(&collected.text);
                }
                Json(anthropic::encode_non_streaming_response(
                    &id,
                    &model,
                    collected.text,
                    collected.tool_calls,
                    collected.usage,
                    collected.stop_reason,
                ))
                .into_response()
            }
            Err(err) => backend_error_response(ProviderProtocol::AnthropicMessages, err),
        }
    }
}

fn maybe_normalize_json_stream(
    rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
    output_format: &OutputFormat,
) -> mpsc::Receiver<Result<CanonicalEvent, BackendError>> {
    if *output_format == OutputFormat::Text {
        return rx;
    }
    normalize_json_event_stream(rx)
}

fn normalize_json_event_stream(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> mpsc::Receiver<Result<CanonicalEvent, BackendError>> {
    let (tx, out_rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut text_buf = String::new();

        while let Some(item) = rx.recv().await {
            match item {
                Ok(CanonicalEvent::TextDelta(delta)) => {
                    text_buf.push_str(&delta);
                }
                Ok(event @ CanonicalEvent::ToolCallStart { .. }) => {
                    if !text_buf.is_empty() {
                        let normalized = normalize_json_output(&text_buf);
                        text_buf.clear();
                        if tx
                            .send(Ok(CanonicalEvent::TextDelta(normalized)))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    if tx.send(Ok(event)).await.is_err() {
                        return;
                    }
                }
                Ok(event @ CanonicalEvent::Done { .. }) => {
                    if !text_buf.is_empty() {
                        let normalized = normalize_json_output(&text_buf);
                        text_buf.clear();
                        if tx
                            .send(Ok(CanonicalEvent::TextDelta(normalized)))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    let _ = tx.send(Ok(event)).await;
                    return;
                }
                Ok(other) => {
                    if tx.send(Ok(other)).await.is_err() {
                        return;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            }
        }

        if !text_buf.is_empty() {
            let normalized = normalize_json_output(&text_buf);
            let _ = tx.send(Ok(CanonicalEvent::TextDelta(normalized))).await;
        }
    });
    out_rx
}

async fn handle_models<B: Backend + 'static>(State(state): State<AppState<B>>) -> Response {
    let payload = match state.backend.model_aliases() {
        Some(aliases) if !aliases.is_empty() => models_response_for_aliases(aliases),
        _ => models_response(),
    };
    Json(payload).into_response()
}

async fn handle_healthz<B: Backend + 'static>(State(state): State<AppState<B>>) -> Response {
    let snap = state.diagnostics.as_deref().map(TlsDiagnostics::snapshot);
    Json(healthz_response_with_diagnostics(
        state.backend_id,
        snap.as_ref(),
    ))
    .into_response()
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
    let (status, err_type, retry_after_secs) = match &err {
        BackendError::InvalidRequest(_) => {
            (StatusCode::BAD_REQUEST, "invalid_request_error", None)
        }
        BackendError::RateLimited { retry_after_secs } => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            Some((*retry_after_secs).max(1)),
        ),
        BackendError::UpstreamStatus { status, .. } => (
            StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY),
            "api_error",
            None,
        ),
        _ => (StatusCode::BAD_GATEWAY, "api_error", None),
    };
    let mut resp = error_response(protocol, status, err_type, &err.to_string());
    if let Some(secs) = retry_after_secs
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    resp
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
