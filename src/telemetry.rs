use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::broadcast;

use crate::backend::pool::PoolSnapshot;
use crate::domain::{BackendId, ProviderProtocol, StopReason};
use crate::proxy::diagnostics::TlsDiagnosticEvent;

const MAX_REQUEST_HISTORY: usize = 200;
const BROADCAST_CAPACITY: usize = 256;

/// Strictly metadata-only telemetry record for one proxied AI request.
///
/// Never stores raw prompt text, message bodies, tool arguments, or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestTelemetryRecord {
    pub id: String,
    pub timestamp_unix_secs: u64,
    pub protocol: String,
    pub model: String,
    pub backend: String,
    pub stream: bool,
    pub status_code: u16,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub tool_names: Vec<String>,
    pub stop_reason: Option<String>,
    pub error_summary: Option<String>,
}

/// Live events pushed to authenticated localhost control-plane SSE clients.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlPlaneEvent {
    RequestStarted {
        id: String,
        timestamp_unix_secs: u64,
        protocol: String,
        model: String,
        backend: String,
        stream: bool,
    },
    RequestCompleted(RequestTelemetryRecord),
    TlsFailure(TlsDiagnosticEvent),
    PoolUpdated(PoolSnapshot),
}

/// Point-in-time telemetry snapshot served on `GET /api/ui/state`.
#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySnapshot {
    pub started_at_unix_secs: u64,
    pub total_requests: u64,
    pub active_requests: u64,
    pub total_errors: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub recent: Vec<RequestTelemetryRecord>,
}

/// Thread-safe bounded store and broadcast hub for metadata-only proxy telemetry.
pub struct TelemetryHub {
    started_at_unix_secs: u64,
    total_requests: AtomicU64,
    active_requests: AtomicU64,
    total_errors: AtomicU64,
    total_input_tokens: AtomicU64,
    total_output_tokens: AtomicU64,
    recent: Mutex<VecDeque<RequestTelemetryRecord>>,
    tx: broadcast::Sender<ControlPlaneEvent>,
}

impl Default for TelemetryHub {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            started_at_unix_secs: unix_timestamp_secs(),
            total_requests: AtomicU64::new(0),
            active_requests: AtomicU64::new(0),
            total_errors: AtomicU64::new(0),
            total_input_tokens: AtomicU64::new(0),
            total_output_tokens: AtomicU64::new(0),
            recent: Mutex::new(VecDeque::with_capacity(MAX_REQUEST_HISTORY)),
            tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ControlPlaneEvent> {
        self.tx.subscribe()
    }

    pub fn record_request_started(
        &self,
        id: &str,
        protocol: ProviderProtocol,
        model: &str,
        backend: BackendId,
        stream: bool,
    ) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        self.active_requests.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(ControlPlaneEvent::RequestStarted {
            id: id.to_owned(),
            timestamp_unix_secs: unix_timestamp_secs(),
            protocol: protocol_label(protocol).to_owned(),
            model: sanitize_label(model),
            backend: backend.as_str().to_owned(),
            stream,
        });
    }

    pub fn record_request_completed(&self, mut record: RequestTelemetryRecord) {
        // Decrement saturating at 0 in case a test records completion directly.
        let mut cur = self.active_requests.load(Ordering::Relaxed);
        while cur > 0 {
            match self.active_requests.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        if record.status_code >= 400 || record.error_summary.is_some() {
            self.total_errors.fetch_add(1, Ordering::Relaxed);
        }
        self.total_input_tokens
            .fetch_add(record.input_tokens, Ordering::Relaxed);
        self.total_output_tokens
            .fetch_add(record.output_tokens, Ordering::Relaxed);

        record.model = sanitize_label(&record.model);
        record.tool_names = record
            .tool_names
            .into_iter()
            .take(32)
            .map(|name| sanitize_label(&name))
            .collect();
        record.error_summary = record.error_summary.map(|err| sanitize_error_summary(&err));

        {
            let mut recent = self
                .recent
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if recent.len() >= MAX_REQUEST_HISTORY {
                recent.pop_front();
            }
            recent.push_back(record.clone());
        }

        let _ = self.tx.send(ControlPlaneEvent::RequestCompleted(record));
    }

    pub fn publish_tls_failure(&self, event: TlsDiagnosticEvent) {
        let _ = self.tx.send(ControlPlaneEvent::TlsFailure(event));
    }

    pub fn publish_pool_updated(&self, snapshot: PoolSnapshot) {
        let _ = self.tx.send(ControlPlaneEvent::PoolUpdated(snapshot));
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let recent = self
            .recent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        TelemetrySnapshot {
            started_at_unix_secs: self.started_at_unix_secs,
            total_requests: self.total_requests.load(Ordering::Relaxed),
            active_requests: self.active_requests.load(Ordering::Relaxed),
            total_errors: self.total_errors.load(Ordering::Relaxed),
            total_input_tokens: self.total_input_tokens.load(Ordering::Relaxed),
            total_output_tokens: self.total_output_tokens.load(Ordering::Relaxed),
            recent: recent.iter().cloned().collect(),
        }
    }
}

pub fn protocol_label(protocol: ProviderProtocol) -> &'static str {
    match protocol {
        ProviderProtocol::OpenAiChat => "openai_chat",
        ProviderProtocol::OpenAiResponses => "openai_responses",
        ProviderProtocol::AnthropicMessages => "anthropic_messages",
        ProviderProtocol::GeminiGenerate => "gemini_generate",
    }
}

pub fn stop_reason_label(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
    }
}

fn sanitize_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect::<String>()
}

fn sanitize_error_summary(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(160)
        .collect();
    cleaned.trim().to_owned()
}

pub fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
