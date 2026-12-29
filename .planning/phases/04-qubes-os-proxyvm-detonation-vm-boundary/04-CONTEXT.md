# Phase 4: Qubes OS ProxyVM & Detonation VM Boundary - Context

**Gathered:** 2026-12-29
**Status:** Ready for planning

<domain>
## Phase Boundary

Deliver the final v1 phase: structured TLS pinning/`webpki-roots` handshake diagnostics (actionable `WARN` logs + bounded `GET /healthz` counters on both `CONNECT` MITM and transparent SNI), universal zero-crate boundary transports (`subrun bridge-stdio`, `subrun bridge-listen`, and `subrun serve --unix-bind`), a complete `deploy/qubes/` ProxyVM + `qrexec` + multi-distro guest CA kit, and live verification via `scripts/smoke_phase4.sh`.

</domain>

<spec_lock>
## Requirements (locked via SPEC.md)

**4 requirements are locked.** See `04-SPEC.md` for full requirements, boundaries, and acceptance criteria.

Downstream agents MUST read `04-SPEC.md` before planning or implementing. Requirements are not duplicated here.

**In scope (from SPEC.md):**
- `src/proxy/diagnostics.rs` (`TlsHandshakeDiagnostic`, bounded ring buffer, `WARN` remediation logging, `/healthz` exposure)
- `src/bridge_transport.rs` (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`, Unix-socket and stdio bidirectional forwarding with bounded concurrency)
- `deploy/qubes/` complete kit (`proxyvm-redirect.sh`, `qubes-rpc/subrun.Proxy`, `policy/30-subrun.policy`, `install-guest-ca.sh`, `QUBES.md`)
- `tests/diagnostics_tests.rs`, `tests/bridge_transport_tests.rs`, and `scripts/smoke_phase4.sh`

**Out of scope (from SPEC.md):**
- Raw Linux `AF_VSOCK` kernel socket crate (`tokio-vsock`/`nix`) — deferred per user choice
- Bare-metal Xen Qubes hardware execution (verified via Linux containers + real `subrun bridge-listen` <-> `bridge-stdio` tunnels on macOS/OrbStack)
- v2 backlog (`WIRE-01..04`, `INTC-01..02`, `HYBR-01`, `SEC-01`)
- Windows host support — permanently excluded

</spec_lock>

<decisions>
## Implementation Decisions

### TLS Pinning & `webpki-roots` Diagnostics (`QUBE-03`)
- **D-01:** Add `src/proxy/diagnostics.rs` with `TlsDiagnostics` (shared `Arc<TlsDiagnostics>` injected into `serve_mitm`, `serve_transparent`, and `build_router`) classifying `tokio_rustls::TlsAcceptor::accept` failures (`UnknownCA`, `CertificateUnknown`, `BadCertificate`, `HandshakeEof`, `OtherTlsError`), emitting an actionable `WARN` naming the host + likely cause + remediation (trust `subrun-ca.pem`, use Tier 1 `*_BASE_URL`, or note pinned/`rustls-tls-webpki-roots`), and exposing bounded counters (`recent` capped at 32) under `tls_diagnostics` in `GET /healthz`.

### Universal Boundary Transport (`QUBE-02`)
- **D-02:** Implement `src/bridge_transport.rs` with zero new Cargo crates (`tokio::net::{UnixListener, UnixStream}`, `tokio::io::{stdin, stdout, copy_bidirectional}`):
  - `subrun serve --unix-bind <path>` (optional `--unix-mode`, default `0o600`, refuses to unlink non-socket paths, removes socket on shutdown, serves the MITM/HTTP facade cleanly).
  - `subrun bridge-stdio --connect <tcp_or_unix_path>` (bidirectional `stdin`/`stdout` <-> local TCP or Unix socket — directly usable as `/etc/qubes-rpc/subrun.Proxy`).
  - `subrun bridge-listen --bind <127.0.0.1:port> (--unix-connect <path> | --exec <cmd...>) [--max-connections 64]` (bounded `tokio::sync::Semaphore` concurrency, `kill_on_drop(true)` child reaping, rejects `--max-connections 0`).

### Qubes OS & Detonation VM Kit (`QUBE-01`)
- **D-03:** Ship `deploy/qubes/` containing `proxyvm-redirect.sh` (`nftables` + `iptables` `vif+` port-443 redirect, `--dry-run`, `--flush`), `qubes-rpc/subrun.Proxy`, default-deny `policy/30-subrun.policy`, multi-distro `install-guest-ca.sh` (Fedora/Qubes `update-ca-trust`, Debian/Kali/Ubuntu/Alpine `update-ca-certificates`, rejecting any file containing `PRIVATE KEY`), and `QUBES.md` runbook covering ProxyVM, air-gapped `NetVM=none` `qrexec`, and Lima/QEMU Unix-socket setups.

### Live Verification
- **D-04:** Verify live in `scripts/smoke_phase4.sh` on macOS + OrbStack: (1) `bridge-listen --exec "subrun bridge-stdio --connect <mitm_addr>"` -> live `claude` TLS MITM stream, (2) `subrun serve --unix-bind` -> `bridge-listen --unix-connect` live round-trip, (3) untrusting `rustls` client triggering `tls_diagnostics` on `GET /healthz`, (4) `install-guest-ca.sh` negative `PRIVATE KEY` test + real CA install inside `kalilinux/kali-rolling:latest`, and (5) `proxyvm-redirect.sh --dry-run` for both `nft` and `iptables`.

### the agent's Discretion
- Whether `--unix-bind` on `subrun serve` serves the MITM `CONNECT` listener (most useful for `qrexec`/VM `HTTPS_PROXY` tunnels!) or exposes `--unix-mode` + `--unix-target mitm|http|transparent` (default `mitm`, so `HTTPS_PROXY` works out-of-the-box over Unix socket and transparent/HTTP also work cleanly!).
- Exact JSON shape of `tls_diagnostics` inside `GET /healthz` (preserve existing top-level `"status": "ok"` and `"backend"` fields for full backward compatibility!).
- Exact `#[cfg(unix)]` gating so code remains clean on macOS and Linux.

</decisions>

<canonical_refs>
## Canonical References

**Downstream agents MUST read these before planning or implementing.**

### Phase Specification & Project Memory
- `.planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-SPEC.md` — Locked Phase 4 requirements (R1–R4), edges, and must-NOT prohibitions
- `.planning/PROJECT.md` — Core value, constraints, and key decisions
- `.planning/REQUIREMENTS.md` — Traceability (`QUBE-01..03`)

### Existing Source
- `src/proxy/mitm.rs` — `serve_mitm`, `serve_tls_with_router` (`TlsAcceptor::accept`)
- `src/proxy/transparent.rs` — `serve_transparent_with_config`, `handle_transparent_connection`
- `src/proxy/router.rs` — `build_router`, `healthz` handler
- `src/launcher.rs` — `run_serve`, `ServeOptions`, `print_serve_instructions`
- `src/main.rs` — `clap` CLI subcommands
- `tests/proxy_integration.rs` — Existing real-socket MITM and transparent TLS tests

</canonical_refs>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/proxy/mitm.rs::serve_tls_with_router` is the SINGLE chokepoint for TLS termination on BOTH HTTP `CONNECT` MITM AND transparent SNI (`src/proxy/transparent.rs:223`)! Wiring `TlsDiagnostics` inside `serve_tls_with_router` guarantees 100% consistent diagnostics across both interception modes with zero duplication!
- `tokio_rustls` wraps `rustls::Error` inside `io::Error::get_ref()` (`err.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>())`), giving exact access to `rustls::Error::AlertReceived(AlertDescription::UnknownCA | CertificateUnknown | BadCertificate)`!
- `src/proxy/mitm.rs::handle_connection` can easily be made generic over `AsyncRead + AsyncWrite + Unpin + Send + 'static` (or accept `UnixStream` alongside `TcpStream`), allowing `--unix-bind` to serve the exact same `CONNECT` MITM / HTTP / transparent SNI handler with zero duplicated logic!

### Live Environment Facts (Verified 2026-12-29)
- macOS Apple Silicon + OrbStack Docker 29.10.2 (`kalilinux/kali-rolling:latest`, `nicolaka/netshoot:v0.14` cached locally).
- `rustc 1.100.1`, `cargo`, `claude 2.1.358`, `copilot 1.0.129`, `agy 1.6.1`, `python3`, `node v24.22.1`.

</code_context>

<specifics>
## Specific Ideas

- Making `serve_mitm_connection` / `serve_transparent_connection` accept any `S: AsyncRead + AsyncWrite + Unpin + Send + 'static` means `subrun serve --unix-bind /tmp/subrun.sock` (defaulting to MITM `CONNECT` or selectable via `--unix-mode-target mitm|http|transparent`) reuses 100% of our existing proxy code!
- In `tests/diagnostics_tests.rs`, build a real `rustls::ClientConfig` with an empty `RootCertStore` (simulating a pinned binary or `rustls-tls-webpki-roots` binary that ignores our local CA), connect to both `serve_mitm` and `serve_transparent`, confirm the TLS handshake fails with `UnknownCA` / `CertificateUnknown`, and query `GET /healthz` to assert `tls_diagnostics.total_failures >= 1` and the exact host + category are reported!

</specifics>

<deferred>
## Deferred Ideas

- Raw Linux `AF_VSOCK` kernel socket crate (`tokio-vsock`/`nix`) -> v2 backlog
- v2 roadmap items (`WIRE-01..04`, `INTC-01..02`, `HYBR-01`, `SEC-01`)

</deferred>

---

*Phase: 04-qubes-os-proxyvm-detonation-vm-boundary*
*Context gathered: 2026-12-29*
