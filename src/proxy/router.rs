use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::backend::Backend;
use crate::bridge::xml::normalize_json_output;
use crate::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRole, OutputFormat,
    ProviderProtocol, ToolCall,
};
use crate::protocol::anthropic::{self, AnthropicStreamEncoder};
use crate::protocol::gemini::{self, GeminiStreamEncoder};
use crate::protocol::openai::{self, OpenAiStreamEncoder};
use crate::protocol::reasoning_vault::ReasoningVault;
use crate::protocol::responses::{self, OpenAiResponsesStreamEncoder, ResponseStateStore};
use crate::protocol::sse::{collect_non_streaming, event_stream_to_sse};
use crate::protocol::{
    healthz_response_with_diagnostics, models_response, models_response_for_aliases,
};
use crate::proxy::diagnostics::TlsDiagnostics;
use crate::telemetry::{RequestTelemetryRecord, TelemetryHub, protocol_label, stop_reason_label};

const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_JSON_NORMALIZE_BUFFER_BYTES: usize = 16 * 1024 * 1024;

struct AppState<B> {
    backend: Arc<B>,
    backend_id: BackendId,
    diagnostics: Option<Arc<TlsDiagnostics>>,
    telemetry: Option<Arc<TelemetryHub>>,
    response_store: Arc<ResponseStateStore>,
    reasoning_vault: Arc<ReasoningVault>,
}

impl<B> Clone for AppState<B> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            backend_id: self.backend_id,
            diagnostics: self.diagnostics.as_ref().map(Arc::clone),
            telemetry: self.telemetry.as_ref().map(Arc::clone),
            response_store: Arc::clone(&self.response_store),
            reasoning_vault: Arc::clone(&self.reasoning_vault),
        }
    }
}

/// Builds the unified Axum router shared by both Tier 1 plaintext HTTP and Tier 2 TLS MITM.
pub fn build_router<B: Backend + 'static>(backend: Arc<B>, backend_id: BackendId) -> Router {
    build_router_with_telemetry(backend, backend_id, None, None)
}

/// Builds the unified Axum router exposing live TLS handshake diagnostics on `GET /healthz`.
pub fn build_router_with_diagnostics<B: Backend + 'static>(
    backend: Arc<B>,
    backend_id: BackendId,
    diagnostics: Option<Arc<TlsDiagnostics>>,
) -> Router {
    build_router_with_telemetry(backend, backend_id, diagnostics, None)
}

/// Builds the unified Axum router with live TLS diagnostics and optional control-plane telemetry.
pub fn build_router_with_telemetry<B: Backend + 'static>(
    backend: Arc<B>,
    backend_id: BackendId,
    diagnostics: Option<Arc<TlsDiagnostics>>,
    telemetry: Option<Arc<TelemetryHub>>,
) -> Router {
    let state = AppState {
        backend,
        backend_id,
        diagnostics,
        telemetry,
        response_store: Arc::new(ResponseStateStore::default()),
        reasoning_vault: Arc::new(ReasoningVault::default()),
    };

    let api_routes = Router::new()
        .route("/v1/chat/completions", post(handle_openai_chat::<B>))
        .route("/openai/v1/chat/completions", post(handle_openai_chat::<B>))
        .route("/v1/responses", post(handle_openai_responses::<B>))
        .route("/openai/v1/responses", post(handle_openai_responses::<B>))
        .route("/v1/messages", post(handle_anthropic_messages::<B>))
        .route(
            "/anthropic/v1/messages",
            post(handle_anthropic_messages::<B>),
        )
        .route(
            "/v1/models/{*model_action}",
            post(handle_gemini_generate::<B>),
        )
        .route(
            "/gemini/v1/models/{*model_action}",
            post(handle_gemini_generate::<B>),
        )
        .route(
            "/v1beta/models/{*model_action}",
            post(handle_gemini_generate::<B>),
        )
        .route(
            "/gemini/v1beta/models/{*model_action}",
            post(handle_gemini_generate::<B>),
        )
        .route("/v1/models", get(handle_models::<B>))
        .route("/openai/v1/models", get(handle_models::<B>))
        .layer(middleware::from_fn(reject_simple_csrf_content_types))
        .layer(middleware::from_fn(electron_origin_cors));

    api_routes
        .route("/healthz", get(handle_healthz::<B>))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .with_state(state)
}

fn is_allowed_electron_origin(origin: &str) -> bool {
    origin.starts_with("vscode-file://") || origin.starts_with("app://")
}

/// Blocks browser `no-cors` simple-POST CSRF (`text/plain`, `application/x-www-form-urlencoded`,
/// `multipart/form-data`) on JSON API routes while allowing `application/json` (and omitted CT for CLI clients).
async fn reject_simple_csrf_content_types(req: Request, next: Next) -> Response {
    if req.method() == Method::POST
        && let Some(ct_val) = req.headers().get(header::CONTENT_TYPE)
    {
        let Ok(ct) = ct_val.to_str() else {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(json!({ "error": { "message": "invalid Content-Type header", "type": "invalid_request_error" } })),
            )
                .into_response();
        };
        let mime = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !mime.is_empty() && mime != "application/json" && !mime.ends_with("+json") {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(json!({ "error": { "message": "Content-Type must be application/json", "type": "invalid_request_error" } })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

/// Redacts potential secret tokens and local home paths before returning or recording error summaries.
pub fn sanitize_client_error_message(err: &BackendError) -> String {
    match err {
        BackendError::InvalidRequest(msg) => redact_sensitive_fragments(msg),
        BackendError::RateLimited { retry_after_secs } => {
            format!("all backends are rate-limited or in cooldown; retry after {retry_after_secs}s")
        }
        BackendError::UpstreamStatus { status, .. } => {
            format!("upstream backend returned HTTP {status}")
        }
        BackendError::ProcessExited {
            backend, status, ..
        } => {
            format!("{backend} backend exited unexpectedly (status {status:?})")
        }
        BackendError::SpawnFailed { backend, .. } => {
            format!("failed to start {backend} backend")
        }
        BackendError::ChannelClosed => "backend event channel closed".to_owned(),
        BackendError::Protocol(msg) => redact_sensitive_fragments(msg),
        BackendError::Io(_) => "io error communicating with backend".to_owned(),
        BackendError::Other(msg) => redact_sensitive_fragments(msg),
    }
}

fn redact_sensitive_fragments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(256));
    for token in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("sk-")
            || lower.starts_with("aiza")
            || lower.starts_with("ghp_")
            || lower.starts_with("gho_")
            || lower.starts_with("ghu_")
            || lower.starts_with("ghs_")
            || lower.starts_with("subrun-mcp-")
            || lower.starts_with("bearer:")
            || token.starts_with("/Users/")
            || token.starts_with("/home/")
        {
            out.push_str("[redacted]");
        } else {
            out.push_str(token);
        }
        if out.len() >= 256 {
            break;
        }
    }
    out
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
                "authorization, content-type, x-api-key, anthropic-version, anthropic-beta, anthropic-dangerous-direct-browser-access, openai-beta, x-goog-api-key, x-goog-api-client",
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
    let started = Instant::now();
    let id = format!("chatcmpl-{}", Uuid::new_v4().simple());
    let (req, include_usage) = match openai::parse_chat_completion_request_with_options(&body) {
        Ok(parsed) => parsed,
        Err(err) => {
            if let Some(hub) = &state.telemetry {
                hub.record_request_started(
                    &id,
                    ProviderProtocol::OpenAiChat,
                    "unknown",
                    state.backend_id,
                    false,
                );
                hub.record_request_completed(RequestTelemetryRecord {
                    id: id.clone(),
                    timestamp_unix_secs: unix_timestamp_secs(),
                    protocol: protocol_label(ProviderProtocol::OpenAiChat).to_owned(),
                    model: "unknown".to_owned(),
                    backend: state.backend_id.as_str().to_owned(),
                    stream: false,
                    status_code: StatusCode::BAD_REQUEST.as_u16(),
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_names: Vec::new(),
                    stop_reason: None,
                    error_summary: Some(err.to_string()),
                });
            }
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
    if let Some(hub) = &state.telemetry {
        hub.record_request_started(
            &id,
            ProviderProtocol::OpenAiChat,
            &model,
            state.backend_id,
            stream,
        );
    }

    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => {
            let status = backend_error_status(&err);
            record_completion_error(
                &state,
                &id,
                ProviderProtocol::OpenAiChat,
                &model,
                stream,
                status,
                started,
                &err.to_string(),
            );
            return backend_error_response(ProviderProtocol::OpenAiChat, err);
        }
    };

    let created = unix_timestamp_secs();

    if stream {
        let rx = maybe_normalize_json_stream(rx, &output_format);
        let rx = tap_telemetry_stream(
            rx,
            state.clone(),
            id.clone(),
            ProviderProtocol::OpenAiChat,
            model.clone(),
            started,
        );
        let encoder =
            OpenAiStreamEncoder::new(id, model, created).with_include_usage(include_usage);
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(mut collected) => {
                if output_format != OutputFormat::Text {
                    collected.text = normalize_json_output(&collected.text);
                }
                if let Some(hub) = &state.telemetry {
                    let chosen_backend = collected
                        .selected_backend
                        .unwrap_or_else(|| state.backend_id.as_str().to_owned());
                    hub.record_request_completed(RequestTelemetryRecord {
                        id: id.clone(),
                        timestamp_unix_secs: unix_timestamp_secs(),
                        protocol: protocol_label(ProviderProtocol::OpenAiChat).to_owned(),
                        model: model.clone(),
                        backend: chosen_backend,
                        stream: false,
                        status_code: StatusCode::OK.as_u16(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: collected.usage.input_tokens,
                        output_tokens: collected.usage.output_tokens,
                        tool_names: collected
                            .tool_calls
                            .iter()
                            .map(|t| t.name.clone())
                            .collect(),
                        stop_reason: Some(stop_reason_label(collected.stop_reason).to_owned()),
                        error_summary: None,
                    });
                    if let Some(snap) = state.backend.pool_snapshot() {
                        hub.publish_pool_updated(snap);
                    }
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
            Err(err) => {
                let status = backend_error_status(&err);
                record_completion_error(
                    &state,
                    &id,
                    ProviderProtocol::OpenAiChat,
                    &model,
                    false,
                    status,
                    started,
                    &err.to_string(),
                );
                backend_error_response(ProviderProtocol::OpenAiChat, err)
            }
        }
    }
}

async fn handle_anthropic_messages<B: Backend + 'static>(
    State(state): State<AppState<B>>,
    body: Bytes,
) -> Response {
    let started = Instant::now();
    let id = format!("msg_{}", Uuid::new_v4().simple());
    let req =
        match anthropic::parse_messages_request_with_vault(&body, Some(&state.reasoning_vault)) {
            Ok(req) => req,
            Err(err) => {
                if let Some(hub) = &state.telemetry {
                    hub.record_request_started(
                        &id,
                        ProviderProtocol::AnthropicMessages,
                        "unknown",
                        state.backend_id,
                        false,
                    );
                    hub.record_request_completed(RequestTelemetryRecord {
                        id: id.clone(),
                        timestamp_unix_secs: unix_timestamp_secs(),
                        protocol: protocol_label(ProviderProtocol::AnthropicMessages).to_owned(),
                        model: "unknown".to_owned(),
                        backend: state.backend_id.as_str().to_owned(),
                        stream: false,
                        status_code: StatusCode::BAD_REQUEST.as_u16(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: 0,
                        output_tokens: 0,
                        tool_names: Vec::new(),
                        stop_reason: None,
                        error_summary: Some(err.to_string()),
                    });
                }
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
    if let Some(hub) = &state.telemetry {
        hub.record_request_started(
            &id,
            ProviderProtocol::AnthropicMessages,
            &model,
            state.backend_id,
            stream,
        );
    }

    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => {
            let status = backend_error_status(&err);
            record_completion_error(
                &state,
                &id,
                ProviderProtocol::AnthropicMessages,
                &model,
                stream,
                status,
                started,
                &err.to_string(),
            );
            return backend_error_response(ProviderProtocol::AnthropicMessages, err);
        }
    };

    if stream {
        let rx = maybe_normalize_json_stream(rx, &output_format);
        let rx = tap_telemetry_stream(
            rx,
            state.clone(),
            id.clone(),
            ProviderProtocol::AnthropicMessages,
            model.clone(),
            started,
        );
        let encoder =
            AnthropicStreamEncoder::new(id, model).with_vault(Arc::clone(&state.reasoning_vault));
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(mut collected) => {
                if output_format != OutputFormat::Text {
                    collected.text = normalize_json_output(&collected.text);
                }
                let sealed_handles = state
                    .reasoning_vault
                    .associate_response(&id, &collected.reasoning_signatures);
                let sealed_pairs: Vec<_> = collected
                    .reasoning_signatures
                    .iter()
                    .map(|s| s.kind)
                    .zip(sealed_handles)
                    .collect();
                if let Some(hub) = &state.telemetry {
                    let chosen_backend = collected
                        .selected_backend
                        .unwrap_or_else(|| state.backend_id.as_str().to_owned());
                    hub.record_request_completed(RequestTelemetryRecord {
                        id: id.clone(),
                        timestamp_unix_secs: unix_timestamp_secs(),
                        protocol: protocol_label(ProviderProtocol::AnthropicMessages).to_owned(),
                        model: model.clone(),
                        backend: chosen_backend,
                        stream: false,
                        status_code: StatusCode::OK.as_u16(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: collected.usage.input_tokens,
                        output_tokens: collected.usage.output_tokens,
                        tool_names: collected
                            .tool_calls
                            .iter()
                            .map(|t| t.name.clone())
                            .collect(),
                        stop_reason: Some(stop_reason_label(collected.stop_reason).to_owned()),
                        error_summary: None,
                    });
                    if let Some(snap) = state.backend.pool_snapshot() {
                        hub.publish_pool_updated(snap);
                    }
                }
                Json(anthropic::encode_non_streaming_response_with_signatures(
                    &id,
                    &model,
                    collected.text,
                    collected.tool_calls,
                    &sealed_pairs,
                    collected.usage,
                    collected.stop_reason,
                ))
                .into_response()
            }
            Err(err) => {
                let status = backend_error_status(&err);
                record_completion_error(
                    &state,
                    &id,
                    ProviderProtocol::AnthropicMessages,
                    &model,
                    false,
                    status,
                    started,
                    &err.to_string(),
                );
                backend_error_response(ProviderProtocol::AnthropicMessages, err)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_completion_error<B: Backend + 'static>(
    state: &AppState<B>,
    id: &str,
    protocol: ProviderProtocol,
    model: &str,
    stream: bool,
    status: StatusCode,
    started: Instant,
    error_summary: &str,
) {
    if let Some(hub) = &state.telemetry {
        hub.record_request_completed(RequestTelemetryRecord {
            id: id.to_owned(),
            timestamp_unix_secs: unix_timestamp_secs(),
            protocol: protocol_label(protocol).to_owned(),
            model: model.to_owned(),
            backend: state.backend_id.as_str().to_owned(),
            stream,
            status_code: status.as_u16(),
            latency_ms: started.elapsed().as_millis() as u64,
            input_tokens: 0,
            output_tokens: 0,
            tool_names: Vec::new(),
            stop_reason: None,
            error_summary: Some(error_summary.to_owned()),
        });
        if let Some(snap) = state.backend.pool_snapshot() {
            hub.publish_pool_updated(snap);
        }
    }
}

fn tap_telemetry_stream<B: Backend + 'static>(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
    state: AppState<B>,
    id: String,
    protocol: ProviderProtocol,
    model: String,
    started: Instant,
) -> mpsc::Receiver<Result<CanonicalEvent, BackendError>> {
    let Some(hub) = state.telemetry.clone() else {
        return rx;
    };
    let (tx, out_rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut actual_backend = state.backend_id.as_str().to_owned();
        let mut input_tokens = 0u64;
        let mut output_tokens = 0u64;
        let mut tool_names: Vec<String> = Vec::new();
        let mut stop_reason: Option<String> = None;
        let mut error_summary: Option<String> = None;
        let mut status_code = StatusCode::OK.as_u16();

        while let Some(item) = rx.recv().await {
            match &item {
                Ok(CanonicalEvent::BackendSelected(b)) => {
                    actual_backend = b.clone();
                }
                Ok(CanonicalEvent::ToolCallStart { name, .. }) => {
                    tool_names.push(name.clone());
                }
                Ok(CanonicalEvent::Usage(u)) => {
                    input_tokens = u.input_tokens;
                    output_tokens = u.output_tokens;
                }
                Ok(CanonicalEvent::Done { stop_reason: sr }) => {
                    stop_reason = Some(stop_reason_label(*sr).to_owned());
                }
                Err(err) => {
                    status_code = backend_error_status(err).as_u16();
                    error_summary = Some(err.to_string());
                }
                _ => {}
            }
            if tx.send(item).await.is_err() {
                break;
            }
        }

        hub.record_request_completed(RequestTelemetryRecord {
            id,
            timestamp_unix_secs: unix_timestamp_secs(),
            protocol: protocol_label(protocol).to_owned(),
            model,
            backend: actual_backend,
            stream: true,
            status_code,
            latency_ms: started.elapsed().as_millis() as u64,
            input_tokens,
            output_tokens,
            tool_names,
            stop_reason,
            error_summary,
        });
        if let Some(snap) = state.backend.pool_snapshot() {
            hub.publish_pool_updated(snap);
        }
    });
    out_rx
}

fn backend_error_status(err: &BackendError) -> StatusCode {
    match err {
        BackendError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
        BackendError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        BackendError::UpstreamStatus { status, .. } => {
            StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
        }
        _ => StatusCode::BAD_GATEWAY,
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
                    if text_buf.len().saturating_add(delta.len()) > MAX_JSON_NORMALIZE_BUFFER_BYTES
                    {
                        let _ = tx
                            .send(Err(BackendError::Protocol(format!(
                                "structured response exceeded {MAX_JSON_NORMALIZE_BUFFER_BYTES} byte buffer limit"
                            ))))
                            .await;
                        return;
                    }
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
        BackendError::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "invalid_request_error", None),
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
    let safe_message = sanitize_client_error_message(&err);
    let mut resp = error_response(protocol, status, err_type, &safe_message);
    if let Some(secs) = retry_after_secs
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    resp
}

fn json_array_stream_response<S>(stream: S) -> Response
where
    S: futures_util::Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static,
{
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

fn gemini_rpc_status(err_type: &str, status: StatusCode) -> &'static str {
    match err_type {
        "invalid_request_error" | "INVALID_ARGUMENT" => "INVALID_ARGUMENT",
        "rate_limit_error" | "RESOURCE_EXHAUSTED" => "RESOURCE_EXHAUSTED",
        _ => match status {
            StatusCode::BAD_REQUEST => "INVALID_ARGUMENT",
            StatusCode::TOO_MANY_REQUESTS => "RESOURCE_EXHAUSTED",
            StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
            StatusCode::FORBIDDEN => "PERMISSION_DENIED",
            StatusCode::NOT_FOUND => "NOT_FOUND",
            _ => "INTERNAL",
        },
    }
}

fn error_response(
    protocol: ProviderProtocol,
    status: StatusCode,
    err_type: &str,
    message: &str,
) -> Response {
    let payload = match protocol {
        ProviderProtocol::OpenAiChat | ProviderProtocol::OpenAiResponses => json!({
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
        ProviderProtocol::GeminiGenerate => json!({
            "error": {
                "code": status.as_u16(),
                "message": message,
                "status": gemini_rpc_status(err_type, status),
            }
        }),
    };
    (status, Json(payload)).into_response()
}

async fn handle_openai_responses<B: Backend + 'static>(
    State(state): State<AppState<B>>,
    body: Bytes,
) -> Response {
    let started = Instant::now();
    let id = format!("resp_{}", Uuid::new_v4().simple());
    let parsed = match responses::parse_responses_request(
        &body,
        &state.response_store,
        &state.reasoning_vault,
    ) {
        Ok(p) => p,
        Err(err) => {
            if let Some(hub) = &state.telemetry {
                hub.record_request_started(
                    &id,
                    ProviderProtocol::OpenAiResponses,
                    "unknown",
                    state.backend_id,
                    false,
                );
            }
            record_completion_error(
                &state,
                &id,
                ProviderProtocol::OpenAiResponses,
                "unknown",
                false,
                StatusCode::BAD_REQUEST,
                started,
                &err.to_string(),
            );
            return error_response(
                ProviderProtocol::OpenAiResponses,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &err.to_string(),
            );
        }
    };

    let req = parsed.canonical;
    let should_store = parsed.store;
    let model = req.model.clone();
    let stream = req.stream;
    let output_format = req.output_format.clone();
    let prior_system = req.system.clone();
    let prior_messages = req.messages.clone();

    if let Some(hub) = &state.telemetry {
        hub.record_request_started(
            &id,
            ProviderProtocol::OpenAiResponses,
            &model,
            state.backend_id,
            stream,
        );
    }

    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => {
            let status = backend_error_status(&err);
            record_completion_error(
                &state,
                &id,
                ProviderProtocol::OpenAiResponses,
                &model,
                stream,
                status,
                started,
                &err.to_string(),
            );
            return backend_error_response(ProviderProtocol::OpenAiResponses, err);
        }
    };

    let created_at = unix_timestamp_secs();

    if stream {
        let rx = maybe_normalize_json_stream(rx, &output_format);
        let rx = tap_responses_store_stream(
            rx,
            should_store.then(|| {
                (
                    Arc::clone(&state.response_store),
                    Arc::clone(&state.reasoning_vault),
                    id.clone(),
                    model.clone(),
                    prior_system,
                    prior_messages,
                )
            }),
        );
        let rx = tap_telemetry_stream(
            rx,
            state.clone(),
            id.clone(),
            ProviderProtocol::OpenAiResponses,
            model.clone(),
            started,
        );
        let encoder = OpenAiResponsesStreamEncoder::new(id, model, created_at)
            .with_vault(Arc::clone(&state.reasoning_vault));
        sse_response(event_stream_to_sse(rx, encoder))
    } else {
        match collect_non_streaming(rx).await {
            Ok(mut collected) => {
                if output_format != OutputFormat::Text {
                    collected.text = normalize_json_output(&collected.text);
                }
                let sealed = state
                    .reasoning_vault
                    .associate_response(&id, &collected.reasoning_signatures);
                if should_store {
                    let mut history = prior_messages;
                    history.push(CanonicalMessage {
                        role: CanonicalRole::Assistant,
                        content: collected.text.clone(),
                        tool_calls: collected.tool_calls.clone(),
                        tool_result: None,
                        reasoning_signatures: collected.reasoning_signatures.clone(),
                        images: Vec::new(),
                    });
                    state
                        .response_store
                        .save(id.clone(), model.clone(), prior_system, history);
                }
                if let Some(hub) = &state.telemetry {
                    let chosen_backend = collected
                        .selected_backend
                        .unwrap_or_else(|| state.backend_id.as_str().to_owned());
                    hub.record_request_completed(RequestTelemetryRecord {
                        id: id.clone(),
                        timestamp_unix_secs: unix_timestamp_secs(),
                        protocol: protocol_label(ProviderProtocol::OpenAiResponses).to_owned(),
                        model: model.clone(),
                        backend: chosen_backend,
                        stream: false,
                        status_code: StatusCode::OK.as_u16(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: collected.usage.input_tokens,
                        output_tokens: collected.usage.output_tokens,
                        tool_names: collected
                            .tool_calls
                            .iter()
                            .map(|t| t.name.clone())
                            .collect(),
                        stop_reason: Some(stop_reason_label(collected.stop_reason).to_owned()),
                        error_summary: None,
                    });
                    if let Some(snap) = state.backend.pool_snapshot() {
                        hub.publish_pool_updated(snap);
                    }
                }
                Json(responses::encode_responses_non_streaming(
                    &id,
                    &model,
                    created_at,
                    collected.text,
                    collected.tool_calls,
                    &sealed,
                    collected.usage,
                    collected.stop_reason,
                ))
                .into_response()
            }
            Err(err) => {
                let status = backend_error_status(&err);
                record_completion_error(
                    &state,
                    &id,
                    ProviderProtocol::OpenAiResponses,
                    &model,
                    false,
                    status,
                    started,
                    &err.to_string(),
                );
                backend_error_response(ProviderProtocol::OpenAiResponses, err)
            }
        }
    }
}

type ResponseStoreCapture = (
    Arc<ResponseStateStore>,
    Arc<ReasoningVault>,
    String,
    String,
    Option<String>,
    Vec<CanonicalMessage>,
);

fn tap_responses_store_stream(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
    capture: Option<ResponseStoreCapture>,
) -> mpsc::Receiver<Result<CanonicalEvent, BackendError>> {
    let Some((store, vault, response_id, model, system, mut history)) = capture else {
        return rx;
    };
    let (tx, out_rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut text = String::new();
        let mut partials: std::collections::BTreeMap<usize, (String, String, String)> =
            std::collections::BTreeMap::new();
        let mut sigs = Vec::new();
        let mut had_err = false;
        let mut client_disconnected = false;

        while let Some(item) = rx.recv().await {
            match &item {
                Ok(CanonicalEvent::TextDelta(d)) => text.push_str(d),
                Ok(CanonicalEvent::ReasoningSignature(s)) => sigs.push(s.clone()),
                Ok(CanonicalEvent::ToolCallStart { index, id, name }) => {
                    partials.insert(*index, (id.clone(), name.clone(), String::new()));
                }
                Ok(CanonicalEvent::ToolCallDelta {
                    index,
                    arguments_json,
                }) => {
                    if let Some((_, _, args)) = partials.get_mut(index) {
                        args.push_str(arguments_json);
                    }
                }
                Err(_) => had_err = true,
                _ => {}
            }
            if tx.send(item).await.is_err() {
                client_disconnected = true;
                break;
            }
        }

        if !had_err && !client_disconnected {
            let _ = vault.associate_response(&response_id, &sigs);
            let tool_calls = partials
                .into_values()
                .map(|(id, name, raw)| ToolCall {
                    id,
                    name,
                    arguments: serde_json::from_str::<Value>(&raw)
                        .unwrap_or_else(|_| Value::Object(Map::new())),
                })
                .collect();
            history.push(CanonicalMessage {
                role: CanonicalRole::Assistant,
                content: text,
                tool_calls,
                tool_result: None,
                reasoning_signatures: sigs,
                images: Vec::new(),
            });
            store.save(response_id, model, system, history);
        }
    });
    out_rx
}

#[derive(Debug, Default, Deserialize)]
struct GeminiQuery {
    #[serde(default)]
    alt: Option<String>,
}

async fn handle_gemini_generate<B: Backend + 'static>(
    State(state): State<AppState<B>>,
    AxumPath(model_action): AxumPath<String>,
    Query(query): Query<GeminiQuery>,
    body: Bytes,
) -> Response {
    let started = Instant::now();
    let id = format!("gem_{}", Uuid::new_v4().simple());
    let sse_mode = query
        .alt
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("sse"));
    let route = match gemini::parse_gemini_model_action(&model_action) {
        Ok(r) => r,
        Err(err) => {
            return error_response(
                ProviderProtocol::GeminiGenerate,
                StatusCode::BAD_REQUEST,
                "INVALID_ARGUMENT",
                &err.to_string(),
            );
        }
    };

    let req = match gemini::parse_gemini_request(
        &route.model,
        route.stream,
        &body,
        &state.reasoning_vault,
    ) {
        Ok(req) => req,
        Err(err) => {
            if let Some(hub) = &state.telemetry {
                hub.record_request_started(
                    &id,
                    ProviderProtocol::GeminiGenerate,
                    &route.model,
                    state.backend_id,
                    route.stream,
                );
            }
            record_completion_error(
                &state,
                &id,
                ProviderProtocol::GeminiGenerate,
                &route.model,
                route.stream,
                StatusCode::BAD_REQUEST,
                started,
                &err.to_string(),
            );
            return error_response(
                ProviderProtocol::GeminiGenerate,
                StatusCode::BAD_REQUEST,
                "INVALID_ARGUMENT",
                &err.to_string(),
            );
        }
    };

    let model = req.model.clone();
    let stream = req.stream;
    let output_format = req.output_format.clone();
    if let Some(hub) = &state.telemetry {
        hub.record_request_started(
            &id,
            ProviderProtocol::GeminiGenerate,
            &model,
            state.backend_id,
            stream,
        );
    }

    let rx = match state.backend.complete(req).await {
        Ok(rx) => rx,
        Err(err) => {
            let status = backend_error_status(&err);
            record_completion_error(
                &state,
                &id,
                ProviderProtocol::GeminiGenerate,
                &model,
                stream,
                status,
                started,
                &err.to_string(),
            );
            return backend_error_response(ProviderProtocol::GeminiGenerate, err);
        }
    };

    if stream {
        let rx = maybe_normalize_json_stream(rx, &output_format);
        let rx = tap_telemetry_stream(
            rx,
            state.clone(),
            id.clone(),
            ProviderProtocol::GeminiGenerate,
            model.clone(),
            started,
        );
        let encoder = GeminiStreamEncoder::new(model)
            .with_vault(Arc::clone(&state.reasoning_vault))
            .with_sse_mode(sse_mode);
        let byte_stream = event_stream_to_sse(rx, encoder);
        if sse_mode {
            sse_response(byte_stream)
        } else {
            json_array_stream_response(byte_stream)
        }
    } else {
        match collect_non_streaming(rx).await {
            Ok(mut collected) => {
                if output_format != OutputFormat::Text {
                    collected.text = normalize_json_output(&collected.text);
                }
                let sealed = state
                    .reasoning_vault
                    .associate_response(&id, &collected.reasoning_signatures);
                if let Some(hub) = &state.telemetry {
                    let chosen_backend = collected
                        .selected_backend
                        .unwrap_or_else(|| state.backend_id.as_str().to_owned());
                    hub.record_request_completed(RequestTelemetryRecord {
                        id: id.clone(),
                        timestamp_unix_secs: unix_timestamp_secs(),
                        protocol: protocol_label(ProviderProtocol::GeminiGenerate).to_owned(),
                        model: model.clone(),
                        backend: chosen_backend,
                        stream: false,
                        status_code: StatusCode::OK.as_u16(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: collected.usage.input_tokens,
                        output_tokens: collected.usage.output_tokens,
                        tool_names: collected
                            .tool_calls
                            .iter()
                            .map(|t| t.name.clone())
                            .collect(),
                        stop_reason: Some(stop_reason_label(collected.stop_reason).to_owned()),
                        error_summary: None,
                    });
                    if let Some(snap) = state.backend.pool_snapshot() {
                        hub.publish_pool_updated(snap);
                    }
                }
                Json(gemini::encode_gemini_non_streaming(
                    &model,
                    collected.text,
                    collected.tool_calls,
                    &sealed,
                    collected.usage,
                    collected.stop_reason,
                ))
                .into_response()
            }
            Err(err) => {
                let status = backend_error_status(&err);
                record_completion_error(
                    &state,
                    &id,
                    ProviderProtocol::GeminiGenerate,
                    &model,
                    false,
                    status,
                    started,
                    &err.to_string(),
                );
                backend_error_response(ProviderProtocol::GeminiGenerate, err)
            }
        }
    }
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
