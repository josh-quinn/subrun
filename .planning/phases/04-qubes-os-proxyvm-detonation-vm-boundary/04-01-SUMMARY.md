---
phase: 04-qubes-os-proxyvm-detonation-vm-boundary
plan: 01
type: summary
wave: 1
branch: phase-4/wave-1
base_commit: 721d3c1
commits:
  - 9946e4c
  - e36227d
  - 2bffaca
requirements:
  - QUBE-03
status: complete
---

# Plan 04-01 Summary — Structured TLS Pinning & `webpki-roots` Diagnostics

## Objective
Implement structured TLS handshake failure classification and bounded in-memory diagnostics (`QUBE-03`, `R1`, `D-01`) in `src/proxy/diagnostics.rs`, record allowlisted AI host failures through the shared `serve_tls_with_router` chokepoint across both HTTP `CONNECT` MITM and transparent SNI, expose `tls_diagnostics` on `GET /healthz`, and verify with real untrusting `tokio-rustls` client tests while adding zero Cargo dependencies and zero `unsafe` code.

## Commits on `phase-4/wave-1`
- `9946e4c` — `feat(proxy): add TlsDiagnostics classifier and /healthz exposure`
- `e36227d` — `feat(proxy): wire shared TlsDiagnostics into transparent, launcher, and container`
- `2bffaca` — `test(proxy): add real-socket untrusting rustls diagnostics tests`
- Summary commit follows this file.

## Artifacts Created & Modified
- `src/proxy/diagnostics.rs` (new): defines `MAX_RECENT_DIAGNOSTICS = 32`, `TlsFailureCategory` (`UnknownCA` serialized as `unknown_ca`, `CertificateUnknown`, `BadCertificate`, `HandshakeEof`, `OtherTlsError`), `TlsDiagnosticEvent`, `TlsDiagnosticsSnapshot`, `TlsDiagnostics` (`std::sync::Mutex` never held across `.await`, saturating `u64` counters, FIFO `VecDeque` capped at 32), `classify_tls_handshake_error`, and actionable `tracing::warn!` remediation logging naming `subrun-ca.pem`, Tier 1 `OPENAI_BASE_URL`/`ANTHROPIC_BASE_URL`, and certificate-pinned / static `rustls-tls-webpki-roots` incompatibility without leaking secrets. Includes 4 unit tests covering all 5 categories, variant sanitization, JSON serialization, FIFO eviction over 40 events, `u64::MAX` saturation, and `/healthz` legacy vs diagnostics responses.
- `src/proxy/mod.rs` (modified): exported `pub mod diagnostics;`.
- `src/proxy/mitm.rs` (modified): preserved `serve_mitm` wrapper delegating to new `pub async fn serve_mitm_with_diagnostics` with a default `Arc<TlsDiagnostics>`, extended `serve_tls_with_router` with `diagnostics: Option<Arc<TlsDiagnostics>>` to call `record_failure` once on `TlsAcceptor::accept` errors.
- `src/proxy/transparent.rs` (modified): preserved `serve_transparent` and `serve_transparent_with_config` wrappers delegating to new `serve_transparent_with_diagnostics` and `serve_transparent_with_config_and_diagnostics` with a default `Arc<TlsDiagnostics>`, threading `Option<Arc<TlsDiagnostics>>` through `handle_transparent_connection` into `serve_tls_with_router`.
- `src/protocol/mod.rs` (modified): preserved `healthz_response` and added `healthz_response_with_diagnostics` attaching `tls_diagnostics` when `Some`.
- `src/proxy/router.rs` (modified): added `diagnostics: Option<Arc<TlsDiagnostics>>` to `AppState`, preserved `build_router` (passing `None`), added `build_router_with_diagnostics`, and updated `handle_healthz` to return live diagnostic snapshots when configured.
- `src/launcher.rs` (modified): allocated one shared `Arc<TlsDiagnostics>` per runtime in `run_exec` and `run_serve`, passing it to `build_router_with_diagnostics`, `serve_mitm_with_diagnostics`, and `serve_transparent_with_diagnostics` (`ServeOptions` unchanged).
- `src/container.rs` (modified): allocated one shared `Arc<TlsDiagnostics>` in `run_container`, passing it to `build_router_with_diagnostics`, `serve_mitm_with_diagnostics`, and `serve_transparent_with_diagnostics`.
- `tests/diagnostics_tests.rs` (new, 4 tests): real-socket untrusting `tokio-rustls` client (`RootCertStore::empty()`) against HTTP `CONNECT` MITM (`api.openai.com`), real-socket untrusting `tokio-rustls` client against transparent SNI (`api.anthropic.com`), 40-event ring-buffer bounding + canary secret exclusion (`sk-canary-secret-123`, `prompt-canary-xyz`, `PRIVATE KEY`), and abrupt mid-handshake `handshake_eof` + silent non-AI `CONNECT`/transparent passthrough.

## Verification Results
- `cargo test`: **95 passed; 0 failed** (lib: 7, bin: 0, `bridge_tests`: 18, `container_tests`: 5, `core_tests`: 22, `diagnostics_tests`: 4, `hooks_tests`: 5, `pool_tests`: 8, `proxy_integration`: 9, `session_tests`: 10, `sni_tests`: 5, `vscode_lm_contract`: 2, doc-tests: 0).
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.
- `grep -c 'tls_diagnostics' src/protocol/mod.rs`: `1`.
- `! grep -rn 'unsafe ' src/`: exit 0 (zero `unsafe`).
- `git diff --exit-code main -- Cargo.toml`: exit 0 (zero new Cargo dependencies).

## Deviations & Notes
- All commands and edits ran strictly inside worktree `/Users/joshquinn/development/repos/.subrun-p4-w1` on branch `phase-4/wave-1`; `/Users/joshquinn/development/repos/subrun` was untouched and `main` was not merged.
- For Task 1 compilation before Task 2 wired `transparent.rs`, commit `9946e4c` passed `None` at the single `serve_tls_with_router` call site in `src/proxy/transparent.rs`; commit `e36227d` replaced it with `diagnostics`.
- Non-alert `rustls::Error` variants map to fixed static labels (`rustls:invalid_message`, `rustls:peer_misbehaved`, `rustls:unsupported_name_type`, `rustls:no_certificates_presented`, `rustls:other`) and fallback `io::Error` uses only `io::ErrorKind` so raw error strings or payload bytes can never leak into `alert_detail` or `/healthz`.
