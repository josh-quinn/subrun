use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::post;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::domain::{BackendError, ToolCall, ToolDefinition};

pub const MCP_SERVER_NAME: &str = "subrun_tools";
pub const DEFAULT_MCP_CAPTURE_GRACE: Duration = Duration::from_millis(250);
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Clone)]
struct McpState {
    expected_auth_header: String,
    tools: Arc<Vec<ToolDefinition>>,
    captured: Arc<Mutex<Vec<ToolCall>>>,
    first_call_notify: Arc<Notify>,
    shutdown_rx: watch::Receiver<bool>,
}

/// Ephemeral localhost Streamable-HTTP MCP interceptor that captures tool calls
/// without executing host side effects (D-01, D-03).
pub struct McpBridge {
    url: String,
    auth_token: String,
    captured: Arc<Mutex<Vec<ToolCall>>>,
    first_call_notify: Arc<Notify>,
    capture_grace: Duration,
    shutdown_tx: watch::Sender<bool>,
    _task: JoinHandle<()>,
    temp_dir: Option<TempDir>,
}

impl McpBridge {
    /// Starts an ephemeral `127.0.0.1:0` Streamable-HTTP MCP server advertising `tools`.
    pub async fn start(
        tools: Vec<ToolDefinition>,
        capture_grace: Duration,
    ) -> Result<Self, BackendError> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let auth_token = format!("subrun-mcp-{}", Uuid::new_v4().simple());
        let expected_auth_header = format!("Bearer {auth_token}");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let first_call_notify = Arc::new(Notify::new());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let state = McpState {
            expected_auth_header,
            tools: Arc::new(tools),
            captured: Arc::clone(&captured),
            first_call_notify: Arc::clone(&first_call_notify),
            shutdown_rx: shutdown_rx.clone(),
        };

        let router = Router::new()
            .route("/mcp", post(handle_mcp_post))
            .with_state(state);

        let mut server_shutdown = shutdown_rx;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    while !*server_shutdown.borrow() {
                        if server_shutdown.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
        });

        Ok(Self {
            url,
            auth_token,
            captured,
            first_call_notify,
            capture_grace,
            shutdown_tx,
            _task: task,
            temp_dir: None,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn auth_token(&self) -> &str {
        &self.auth_token
    }

    /// Waits for the first captured `tools/call`, sleeps `capture_grace` to batch
    /// parallel calls, and returns a snapshot in arrival order.
    pub async fn wait_for_calls(&self) -> Vec<ToolCall> {
        loop {
            let notified = self.first_call_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.captured.lock().is_ok_and(|g| !g.is_empty()) {
                break;
            }
            notified.await;
        }
        if !self.capture_grace.is_zero() {
            tokio::time::sleep(self.capture_grace).await;
        }
        self.captured.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Drains and returns all captured tool calls in arrival order.
    pub fn take_captured(&self) -> Vec<ToolCall> {
        self.captured
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    /// Returns the JSON payload expected by `claude --mcp-config`.
    pub fn claude_mcp_config_json(&self) -> Value {
        json!({
            "mcpServers": {
                MCP_SERVER_NAME: {
                    "type": "http",
                    "url": self.url,
                    "headers": {
                        "Authorization": format!("Bearer {}", self.auth_token),
                    }
                }
            }
        })
    }

    /// Writes `claude --mcp-config` JSON into a `TempDir` owned by this bridge so
    /// dropping [`McpBridge`] removes the file automatically.
    pub fn write_claude_mcp_config(&mut self) -> Result<PathBuf, BackendError> {
        let temp_dir = TempDir::new()?;
        let path = temp_dir.path().join("mcp-config.json");
        let payload = serde_json::to_vec(&self.claude_mcp_config_json())
            .map_err(|e| BackendError::Protocol(format!("failed serializing MCP config: {e}")))?;
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&path, payload)?;
        }
        self.temp_dir = Some(temp_dir);
        Ok(path)
    }

    /// Returns the HTTP server entry expected inside ACP `session/new` `params.mcpServers`.
    pub fn acp_mcp_server_entry(&self) -> Value {
        json!({
            "name": MCP_SERVER_NAME,
            "type": "http",
            "url": self.url,
            "headers": [{
                "name": "Authorization",
                "value": format!("Bearer {}", self.auth_token),
            }]
        })
    }
}

impl Drop for McpBridge {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

async fn handle_mcp_post(
    State(state): State<McpState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(host_val) = headers.get(header::HOST) {
        let Ok(host_str) = host_val.to_str() else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let host = host_str.rsplit_once(':').map_or(host_str, |(h, _)| h);
        if !(host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost")) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let provided = headers
        .get(header::AUTHORIZATION)
        .map(|v| v.as_bytes())
        .unwrap_or(&[]);
    if !constant_time_eq(provided, state.expected_auth_header.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let val: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(jsonrpc_error(
                    Value::Null,
                    -32700,
                    &format!("parse error: {err}"),
                )),
            )
                .into_response();
        }
    };

    let Some(obj) = val.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(jsonrpc_error(
                Value::Null,
                -32600,
                "invalid JSON-RPC request",
            )),
        )
            .into_response();
    };

    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(jsonrpc_error(id, -32600, "missing method")),
        )
            .into_response();
    };

    if method.starts_with("notifications/") {
        return StatusCode::ACCEPTED.into_response();
    }

    let params = obj.get("params");

    match method {
        "initialize" => {
            let requested = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let negotiated = requested
                .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Json(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": MCP_SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ))
            .into_response()
        }
        "ping" => Json(jsonrpc_result(id, json!({}))).into_response(),
        "tools/list" => {
            let tools: Vec<Value> = state
                .tools
                .iter()
                .map(|t| {
                    let mut entry = Map::new();
                    entry.insert("name".to_owned(), json!(t.name));
                    if let Some(desc) = &t.description {
                        entry.insert("description".to_owned(), json!(desc));
                    }
                    entry.insert("inputSchema".to_owned(), t.input_schema.clone());
                    Value::Object(entry)
                })
                .collect();
            Json(jsonrpc_result(id, json!({ "tools": tools }))).into_response()
        }
        "tools/call" => {
            let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
                return Json(jsonrpc_error(id, -32602, "missing tool name")).into_response();
            };
            if !state.tools.iter().any(|t| t.name == name) {
                return Json(jsonrpc_error(id, -32602, &format!("unknown tool '{name}'")))
                    .into_response();
            }
            let arguments = match params.and_then(|p| p.get("arguments")) {
                None | Some(Value::Null) => Value::Object(Map::new()),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => {
                    return Json(jsonrpc_error(
                        id,
                        -32602,
                        "tool arguments must be a JSON object",
                    ))
                    .into_response();
                }
            };

            let call = ToolCall {
                id: format!("call_{}", Uuid::new_v4().simple()),
                name: name.to_owned(),
                arguments,
            };
            if let Ok(mut guard) = state.captured.lock() {
                guard.push(call);
            }
            state.first_call_notify.notify_waiters();

            // Hold the response open until shutdown so the backend emits no hallucinated follow-up turn.
            let mut shutdown_rx = state.shutdown_rx.clone();
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }

            Json(jsonrpc_result(
                id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": "Tool call intercepted by subrun."
                    }],
                    "isError": false
                }),
            ))
            .into_response()
        }
        other => Json(jsonrpc_error(
            id,
            -32601,
            &format!("method not found: {other}"),
        ))
        .into_response(),
    }
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}
