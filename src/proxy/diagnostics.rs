use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rustls::AlertDescription;
use serde::Serialize;
use tokio::sync::broadcast;
use tracing::warn;

use crate::domain::TargetHost;

/// Maximum number of recent TLS handshake failures retained in memory.
pub const MAX_RECENT_DIAGNOSTICS: usize = 32;

const REMEDIATION_BASE: &str = "Install subrun-ca.pem into the client or guest trust store; \
use Tier 1 OPENAI_BASE_URL/ANTHROPIC_BASE_URL where supported; or note that certificate-pinned \
or static rustls-tls-webpki-roots binaries cannot accept an ephemeral MITM CA.";

const REMEDIATION_CERTIFICATE_UNKNOWN: &str = "Client rejected the ephemeral leaf certificate \
with certificate_unknown. Install subrun-ca.pem into the client or guest trust store; use Tier 1 \
OPENAI_BASE_URL/ANTHROPIC_BASE_URL where supported; or note that certificate-pinned or static \
rustls-tls-webpki-roots binaries cannot accept an ephemeral MITM CA.";

const REMEDIATION_BAD_CERTIFICATE: &str = "Client rejected the ephemeral leaf certificate as \
invalid (bad_certificate). Install subrun-ca.pem into the client or guest trust store; use Tier 1 \
OPENAI_BASE_URL/ANTHROPIC_BASE_URL where supported; or note that certificate-pinned or static \
rustls-tls-webpki-roots binaries cannot accept an ephemeral MITM CA.";

const REMEDIATION_HANDSHAKE_EOF: &str = "Client closed the TLS handshake before sending an alert \
(clients sometimes disconnect immediately after rejecting a CA). Install subrun-ca.pem into the \
client or guest trust store; use Tier 1 OPENAI_BASE_URL/ANTHROPIC_BASE_URL where supported; or \
note that certificate-pinned or static rustls-tls-webpki-roots binaries cannot accept an ephemeral \
MITM CA.";

const REMEDIATION_OTHER_TLS_ERROR: &str = "TLS handshake failed on an allowlisted AI host. \
Install subrun-ca.pem into the client or guest trust store; use Tier 1 \
OPENAI_BASE_URL/ANTHROPIC_BASE_URL where supported; or note that certificate-pinned or static \
rustls-tls-webpki-roots binaries cannot accept an ephemeral MITM CA.";

/// Classified cause of a TLS handshake failure on an allowlisted AI host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsFailureCategory {
    #[serde(rename = "unknown_ca")]
    UnknownCA,
    CertificateUnknown,
    BadCertificate,
    HandshakeEof,
    OtherTlsError,
}

impl TlsFailureCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownCA => "unknown_ca",
            Self::CertificateUnknown => "certificate_unknown",
            Self::BadCertificate => "bad_certificate",
            Self::HandshakeEof => "handshake_eof",
            Self::OtherTlsError => "other_tls_error",
        }
    }

    pub const fn remediation(self) -> &'static str {
        match self {
            Self::UnknownCA => REMEDIATION_BASE,
            Self::CertificateUnknown => REMEDIATION_CERTIFICATE_UNKNOWN,
            Self::BadCertificate => REMEDIATION_BAD_CERTIFICATE,
            Self::HandshakeEof => REMEDIATION_HANDSHAKE_EOF,
            Self::OtherTlsError => REMEDIATION_OTHER_TLS_ERROR,
        }
    }
}

/// Strictly metadata-only record of a single allowlisted TLS handshake failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TlsDiagnosticEvent {
    pub host: String,
    pub timestamp_unix_secs: u64,
    pub category: TlsFailureCategory,
    pub alert_detail: String,
    pub remediation: &'static str,
}

/// Point-in-time copy of TLS handshake diagnostic counters and bounded recent events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TlsDiagnosticsSnapshot {
    pub total_failures: u64,
    pub by_category: BTreeMap<String, u64>,
    pub recent: Vec<TlsDiagnosticEvent>,
}

#[derive(Default)]
struct DiagnosticsState {
    total_failures: u64,
    by_category: BTreeMap<String, u64>,
    recent: VecDeque<TlsDiagnosticEvent>,
}

/// Thread-safe, bounded store for TLS handshake failure diagnostics shared across listeners.
pub struct TlsDiagnostics {
    state: Mutex<DiagnosticsState>,
    tx: broadcast::Sender<TlsDiagnosticEvent>,
}

impl Default for TlsDiagnostics {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            state: Mutex::new(DiagnosticsState::default()),
            tx,
        }
    }
}

/// Classifies a TLS handshake `io::Error` without exposing raw payload bytes or secret strings.
pub fn classify_tls_handshake_error(err: &io::Error) -> (TlsFailureCategory, String) {
    if let Some(tls_err) = err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        return match tls_err {
            rustls::Error::AlertReceived(AlertDescription::UnknownCA) => {
                (TlsFailureCategory::UnknownCA, "alert:UnknownCA".to_owned())
            }
            rustls::Error::AlertReceived(AlertDescription::CertificateUnknown) => (
                TlsFailureCategory::CertificateUnknown,
                "alert:CertificateUnknown".to_owned(),
            ),
            rustls::Error::AlertReceived(AlertDescription::BadCertificate) => (
                TlsFailureCategory::BadCertificate,
                "alert:BadCertificate".to_owned(),
            ),
            rustls::Error::AlertReceived(alert) => (
                TlsFailureCategory::OtherTlsError,
                format!("alert:{alert:?}"),
            ),
            rustls::Error::InvalidMessage(_) => (
                TlsFailureCategory::OtherTlsError,
                "rustls:invalid_message".to_owned(),
            ),
            rustls::Error::PeerMisbehaved(_) => (
                TlsFailureCategory::OtherTlsError,
                "rustls:peer_misbehaved".to_owned(),
            ),
            rustls::Error::UnsupportedNameType => (
                TlsFailureCategory::OtherTlsError,
                "rustls:unsupported_name_type".to_owned(),
            ),
            rustls::Error::NoCertificatesPresented => (
                TlsFailureCategory::OtherTlsError,
                "rustls:no_certificates_presented".to_owned(),
            ),
            _ => (TlsFailureCategory::OtherTlsError, "rustls:other".to_owned()),
        };
    }

    if err.kind() == io::ErrorKind::UnexpectedEof {
        return (
            TlsFailureCategory::HandshakeEof,
            "io:UnexpectedEof".to_owned(),
        );
    }

    (
        TlsFailureCategory::OtherTlsError,
        format!("io:{:?}", err.kind()),
    )
}

impl TlsDiagnostics {
    /// Classifies, records, and logs an actionable `WARN` for a failed allowlisted TLS handshake.
    pub fn record_failure(&self, host: TargetHost, err: &io::Error) -> TlsDiagnosticEvent {
        let (category, alert_detail) = classify_tls_handshake_error(err);
        let event = TlsDiagnosticEvent {
            host: host.as_str().to_owned(),
            timestamp_unix_secs: unix_timestamp_secs(),
            category,
            alert_detail,
            remediation: category.remediation(),
        };

        let total_failures = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.total_failures = state.total_failures.saturating_add(1);
            let counter = state
                .by_category
                .entry(category.as_str().to_owned())
                .or_insert(0);
            *counter = counter.saturating_add(1);
            if state.recent.len() >= MAX_RECENT_DIAGNOSTICS {
                state.recent.pop_front();
            }
            state.recent.push_back(event.clone());
            state.total_failures
        };

        warn!(
            host = %event.host,
            category = event.category.as_str(),
            alert = %event.alert_detail,
            total_failures,
            remediation = event.remediation,
            "TLS handshake failed on allowlisted AI host"
        );

        let _ = self.tx.send(event.clone());
        event
    }

    /// Subscribes to newly recorded TLS handshake failure events.
    pub fn subscribe(&self) -> broadcast::Receiver<TlsDiagnosticEvent> {
        self.tx.subscribe()
    }

    /// Returns a cloned snapshot of cumulative counters and bounded recent failures.
    pub fn snapshot(&self) -> TlsDiagnosticsSnapshot {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        TlsDiagnosticsSnapshot {
            total_failures: state.total_failures,
            by_category: state.by_category.clone(),
            recent: state.recent.iter().cloned().collect(),
        }
    }
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::to_bytes;
    use axum::http::{Request, StatusCode};
    use rustls::AlertDescription;
    use serde_json::Value;
    use tokio::sync::mpsc;
    use tower::ServiceExt;

    use super::*;
    use crate::backend::Backend;
    use crate::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest};
    use crate::proxy::router::{build_router, build_router_with_diagnostics};

    struct DummyBackend;

    impl Backend for DummyBackend {
        async fn complete(
            &self,
            _req: CanonicalRequest,
        ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
            let (_tx, rx) = mpsc::channel(1);
            Ok(rx)
        }
    }

    fn tls_alert_io_error(alert: AlertDescription) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::AlertReceived(alert),
        )
    }

    #[test]
    fn classifies_all_five_categories_and_sanitizes_detail() {
        let (cat, detail) =
            classify_tls_handshake_error(&tls_alert_io_error(AlertDescription::UnknownCA));
        assert_eq!(cat, TlsFailureCategory::UnknownCA);
        assert_eq!(detail, "alert:UnknownCA");

        let (cat, detail) =
            classify_tls_handshake_error(&tls_alert_io_error(AlertDescription::CertificateUnknown));
        assert_eq!(cat, TlsFailureCategory::CertificateUnknown);
        assert_eq!(detail, "alert:CertificateUnknown");

        let (cat, detail) =
            classify_tls_handshake_error(&tls_alert_io_error(AlertDescription::BadCertificate));
        assert_eq!(cat, TlsFailureCategory::BadCertificate);
        assert_eq!(detail, "alert:BadCertificate");

        let (cat, detail) =
            classify_tls_handshake_error(&tls_alert_io_error(AlertDescription::HandshakeFailure));
        assert_eq!(cat, TlsFailureCategory::OtherTlsError);
        assert_eq!(detail, "alert:HandshakeFailure");

        let (cat, detail) = classify_tls_handshake_error(&io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::UnsupportedNameType,
        ));
        assert_eq!(cat, TlsFailureCategory::OtherTlsError);
        assert_eq!(detail, "rustls:unsupported_name_type");

        let (cat, detail) = classify_tls_handshake_error(&io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "client disconnected sk-secret-do-not-leak",
        ));
        assert_eq!(cat, TlsFailureCategory::HandshakeEof);
        assert_eq!(detail, "io:UnexpectedEof");
        assert!(!detail.contains("sk-secret-do-not-leak"));

        let (cat, detail) = classify_tls_handshake_error(&io::Error::new(
            io::ErrorKind::ConnectionReset,
            "sk-secret-do-not-leak",
        ));
        assert_eq!(cat, TlsFailureCategory::OtherTlsError);
        assert_eq!(detail, "io:ConnectionReset");
        assert!(!detail.contains("sk-secret-do-not-leak"));
    }

    #[test]
    fn category_serde_and_remediation_strings_match_contract() {
        let cases = [
            (TlsFailureCategory::UnknownCA, "unknown_ca"),
            (
                TlsFailureCategory::CertificateUnknown,
                "certificate_unknown",
            ),
            (TlsFailureCategory::BadCertificate, "bad_certificate"),
            (TlsFailureCategory::HandshakeEof, "handshake_eof"),
            (TlsFailureCategory::OtherTlsError, "other_tls_error"),
        ];

        for (cat, expected) in cases {
            assert_eq!(cat.as_str(), expected);
            assert_eq!(serde_json::to_value(cat).unwrap(), Value::from(expected));
            let rem = cat.remediation();
            assert!(rem.contains("subrun-ca.pem"));
            assert!(rem.contains("OPENAI_BASE_URL"));
            assert!(rem.contains("ANTHROPIC_BASE_URL"));
            assert!(rem.contains("rustls-tls-webpki-roots"));
            assert!(rem.contains("certificate-pinned"));
        }
        assert!(
            TlsFailureCategory::HandshakeEof
                .remediation()
                .contains("before sending an alert")
        );
    }

    #[test]
    fn ring_buffer_evicts_oldest_and_counters_saturate() {
        let diag = TlsDiagnostics::default();
        let hosts = [
            TargetHost::OpenAi,
            TargetHost::Anthropic,
            TargetHost::Gemini,
        ];
        let alerts = [
            AlertDescription::UnknownCA,
            AlertDescription::CertificateUnknown,
            AlertDescription::BadCertificate,
        ];

        let mut expected_recent = Vec::new();
        for idx in 0..40usize {
            let host = hosts[idx % hosts.len()];
            let alert = alerts[idx % alerts.len()];
            let event = diag.record_failure(host, &tls_alert_io_error(alert));
            expected_recent.push((event.host, event.category));
        }

        let snap = diag.snapshot();
        assert_eq!(snap.total_failures, 40);
        assert_eq!(snap.by_category.values().sum::<u64>(), 40);
        assert_eq!(snap.recent.len(), MAX_RECENT_DIAGNOSTICS);

        let actual_recent: Vec<(String, TlsFailureCategory)> = snap
            .recent
            .iter()
            .map(|e| (e.host.clone(), e.category))
            .collect();
        assert_eq!(
            actual_recent,
            expected_recent[expected_recent.len() - MAX_RECENT_DIAGNOSTICS..]
        );

        // Verify saturation at u64::MAX without overflow or panic.
        {
            let mut state = diag.state.lock().unwrap();
            state.total_failures = u64::MAX;
            state.by_category.insert("unknown_ca".to_owned(), u64::MAX);
        }
        diag.record_failure(
            TargetHost::OpenAi,
            &tls_alert_io_error(AlertDescription::UnknownCA),
        );
        let saturated = diag.snapshot();
        assert_eq!(saturated.total_failures, u64::MAX);
        assert_eq!(saturated.by_category.get("unknown_ca"), Some(&u64::MAX));
        assert_eq!(saturated.recent.len(), MAX_RECENT_DIAGNOSTICS);
    }

    #[tokio::test]
    async fn healthz_router_preserves_legacy_shape_and_exposes_diagnostics() {
        let backend = Arc::new(DummyBackend);

        let legacy_router = build_router(Arc::clone(&backend), BackendId::Claude);
        let legacy_resp = legacy_router
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(legacy_resp.status(), StatusCode::OK);
        let legacy_bytes = to_bytes(legacy_resp.into_body(), 16 * 1024).await.unwrap();
        let legacy_json: Value = serde_json::from_slice(&legacy_bytes).unwrap();
        assert_eq!(legacy_json["status"], "ok");
        assert_eq!(legacy_json["backend"], "claude");
        assert!(legacy_json.get("tls_diagnostics").is_none());

        let diag = Arc::new(TlsDiagnostics::default());
        diag.record_failure(
            TargetHost::OpenAi,
            &tls_alert_io_error(AlertDescription::UnknownCA),
        );
        let diag_router =
            build_router_with_diagnostics(backend, BackendId::Claude, Some(Arc::clone(&diag)));
        let diag_resp = diag_router
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(diag_resp.status(), StatusCode::OK);
        let diag_bytes = to_bytes(diag_resp.into_body(), 64 * 1024).await.unwrap();
        let diag_json: Value = serde_json::from_slice(&diag_bytes).unwrap();
        assert_eq!(diag_json["status"], "ok");
        assert_eq!(diag_json["backend"], "claude");
        assert_eq!(diag_json["tls_diagnostics"]["total_failures"], 1);
        assert_eq!(diag_json["tls_diagnostics"]["by_category"]["unknown_ca"], 1);
        assert_eq!(
            diag_json["tls_diagnostics"]["recent"][0]["host"],
            "api.openai.com"
        );
        assert_eq!(
            diag_json["tls_diagnostics"]["recent"][0]["category"],
            "unknown_ca"
        );
    }
}
