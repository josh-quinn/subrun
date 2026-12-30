# Phase 4: Qubes OS ProxyVM & Detonation VM Boundary — Specification

**Created:** 2026-12-29
**Ambiguity score:** 0.11 (gate: ≤ 0.20)
**Requirements:** 4 locked

## Goal

Untrusted detonation VMs and air-gapped Qubes OS AppVMs (`NetVM = none` or `ProxyVM`) can route AI API traffic across narrow `qrexec` stdio or Unix-socket boundaries into trusted `subrun serve` instances with zero credentials on guests, complete `deploy/qubes/` scripts verified in Linux containers, and actionable TLS pinning / `webpki-roots` diagnostics surfaced in logs and `GET /healthz`.

## Background

Phases 1–3 shipped OpenAI/Anthropic dual-bridge tool calling, structured JSON, transparent TLS SNI interception (`--transparent-bind`), `subrun container` for Docker/OrbStack/Kali/`ARTEX`, multi-subscription pooling/aliasing/quota failover (`PooledBackend`), warm delta sessions, and a bundled loopback VS Code extension (87 Rust + 6 Node tests, 0 clippy warnings). Two gaps remain for full v1 completion: (1) air-gapped VMs and Qubes OS qubes need a narrow non-IP boundary transport (`qrexec` stdio and Unix domain sockets) plus Qubes `ProxyVM` / guest CA deployment tooling, and (2) when a compiled binary rejects our ephemeral CA due to certificate pinning or static `rustls-tls-webpki-roots`, `src/proxy/mitm.rs` currently logs only a terse `debug!` line with no user-facing diagnostics or `/healthz` visibility.

## Requirements

1. **R1 — Structured TLS pinning & `webpki-roots` diagnostics (`QUBE-03`)**: Add a pure `TlsHandshakeDiagnostic` classifier and bounded in-memory diagnostic ring buffer (`src/proxy/diagnostics.rs`, max 32 recent events + cumulative counters) wired into BOTH HTTP `CONNECT` MITM (`src/proxy/mitm.rs`) and transparent SNI (`src/proxy/transparent.rs`), logging an actionable `WARN` on allowlisted AI host TLS handshake failures (naming the host, classified alert/cause — `UnknownCA`, `CertificateUnknown`, `BadCertificate`, `HandshakeEof`, or `OtherTlsError` — and concrete remediation: trust `subrun-ca.pem`, use Tier 1 `*_BASE_URL`, or note pinned/`webpki-roots` incompatibility) and exposing the summary on `GET /healthz`.
   - Current: `serve_tls_with_router` returns raw `io::Error` to callers that log `debug!(..., "MITM connection closed with error")` and `GET /healthz` returns only `{"status":"ok","backend":"..."}`.
   - Target: Every TLS handshake failure on an allowlisted AI host is classified cleanly (inspecting `rustls::Error::AlertReceived(...)` inside `io::Error` and EOF/UnexpectedEof), logged at `WARN` with zero secrets, recorded in a bounded thread-safe store (`Arc<TlsDiagnostics>`), and returned under `tls_diagnostics` in `GET /healthz` (`total_failures`, `by_category`, `recent` capped at 32 entries).
   - Acceptance: Unit tests verify classification of `UnknownCA`, `CertificateUnknown`, `BadCertificate`, `UnexpectedEof`, and ring-buffer bounding (>32 events); real-socket integration test connects a `tokio-rustls` client that intentionally rejects our ephemeral CA (simulating `rustls-tls-webpki-roots` / cert pinning) to both `CONNECT` MITM and `--transparent-bind` SNI and verifies `GET /healthz` reports the exact host and `unknown_ca` / `certificate_unknown` failure category.

2. **R2 — Universal `qrexec` stdio & Unix-socket boundary transport (`QUBE-02`)**: Add two boundary bridge subcommands plus Unix-socket listener support to `subrun` using zero new Cargo crates (`tokio::net::UnixListener` / `UnixStream` + `tokio::io::stdin/stdout` on Unix):
   - `subrun serve --unix-bind <path>` (alongside TCP `--bind`/`--mitm-bind`/`--transparent-bind`): binds a Unix domain socket (removing stale socket on startup, `0o600` permissions by default or `--unix-mode`, cleaning up socket file on shutdown) serving either the HTTP facade or transparent/MITM proxy so host-to-VM hypervisor bridges (Lima/QEMU/OrbStack) work with zero TCP exposure.
   - `subrun bridge-stdio --connect <tcp_addr_or_unix_path>`: bridges raw bytes bidirectionally between `stdin`/`stdout` and a local TCP or Unix-socket `subrun serve` endpoint (designed to run directly as `/etc/qubes-rpc/subrun.Proxy` or over `ssh -W` / `qrexec`).
   - `subrun bridge-listen --bind <127.0.0.1:port> (--unix-connect <path> | --exec <cmd...>) [--max-connections <N>]`: listens locally inside an air-gapped guest/AppVM (where `NetVM = none`) and forwards each accepted TCP connection either to a Unix socket (`--unix-connect`) or to a newly spawned stdio command (`--exec qrexec-client-vm sys-ai subrun.Proxy`), enforcing a bounded concurrency limit (default 64) and clean child reaping on disconnect or shutdown.
   - Current: `subrun` only speaks TCP on `127.0.0.1` / `0.0.0.0`; no `bridge-stdio`, `bridge-listen`, or `--unix-bind` exists.
   - Target: Full air-gapped loopback-to-stdio-to-TCP and TCP-to-Unix-socket round-trips work transparently with HTTP `CONNECT` MITM AND direct transparent TLS SNI, preserving full SSE streaming and closing half-open/abandoned children cleanly (`kill_on_drop(true)`).
   - Acceptance: Unit tests verify CLI parsing, `--max-connections` bounds (`0` rejected, cap enforced), stale Unix socket cleanup, and `0o600` permissions; real-process integration test runs `bridge-listen --exec "subrun bridge-stdio --connect <mitm_addr>"` AND `--unix-bind` <-> `--unix-connect`, streaming real TLS MITM AI responses end-to-end with zero orphaned child processes.

3. **R3 — Complete Qubes OS `ProxyVM` & guest deployment kit (`QUBE-01`)**: Ship a ready-to-use `deploy/qubes/` directory containing:
   - `deploy/qubes/proxyvm-redirect.sh`: Idempotent Qubes 4.2+ `nftables` (default) and legacy `iptables` fallback script for `sys-ai-proxy` redirecting `vif+` TCP port 443 to `subrun serve --transparent-bind` (with `--dry-run`, `--flush`, `--port`, and `--backend-mode nft|iptables` flags; refuses to run without explicit port/iface sanity checks).
   - `deploy/qubes/qubes-rpc/subrun.Proxy`: Minimal Qubes RPC service script invoking `exec /usr/local/bin/subrun bridge-stdio --connect 127.0.0.1:8788` (strictly single-purpose, zero shell expansion of untrusted args).
   - `deploy/qubes/policy/30-subrun.policy`: Deny-by-default Qubes qrexec v2 policy template explicitly scoping `subrun.Proxy` to named untrusted AppVMs -> trusted `sys-ai` qube (`* @anyvm @anyvm deny` default-deny fallback).
   - `deploy/qubes/install-guest-ca.sh`: Multi-distro guest public CA installer supporting Fedora/Qubes (`update-ca-trust`), Debian/Kali/Ubuntu (`update-ca-certificates`), and Alpine, explicitly refusing any input file containing `PRIVATE KEY` markers!
   - `deploy/qubes/QUBES.md`: Concise operator runbook documenting both Topology A (Qubes `ProxyVM` transparent `vif+` redirect) and Topology B (air-gapped `NetVM = none` AppVM via `qrexec` `subrun.Proxy` + `bridge-listen`), plus Lima/QEMU VM Unix-socket setup.
   - Current: Only 2-line print hints exist in `src/launcher.rs`.
   - Target: Every script passes `bash -n` / `sh -n`, `--dry-run`, and real Linux container verification inside OrbStack (`kalilinux/kali-rolling:latest` + `nicolaka/netshoot:v0.14`).
   - Acceptance: `install-guest-ca.sh` refuses a file with `PRIVATE KEY` (non-zero exit) and installs a real `subrun` public CA cert inside a Kali container so `curl`/`python3` trusts it without `SSL_CERT_FILE`; `proxyvm-redirect.sh --dry-run` validates both `nft` and `iptables` rule emission cleanly.

4. **R4 — Reproducible Phase 4 verification (`scripts/smoke_phase4.sh`)**: Add `scripts/smoke_phase4.sh` verifying `cargo test`, `cargo clippy --all-targets -- -D warnings`, live end-to-end `bridge-listen --exec "subrun bridge-stdio ..."` -> `subrun serve` (`claude` backend) streaming TLS MITM, live `--unix-bind` -> `bridge-listen --unix-connect` streaming TLS MITM, live untrusting TLS client triggering `TlsHandshakeDiagnostic` visible on `GET /healthz`, and OrbStack Linux container checks of `deploy/qubes/install-guest-ca.sh` and `deploy/qubes/proxyvm-redirect.sh`.
   - Current: Only `smoke_phase1.sh`, `smoke_phase2.sh`, and `smoke_phase3.sh` exist.
   - Target: `./scripts/smoke_phase4.sh` exits 0 cleanly on macOS + OrbStack with zero leaked containers, sockets, or background processes.
   - Acceptance: `./scripts/smoke_phase4.sh` passes end-to-end with exit code 0 and verifies all 3 `QUBE-01..03` requirements live.

## Boundaries

**In scope:**
- `src/proxy/diagnostics.rs` (`TlsHandshakeDiagnostic`, bounded ring buffer, `WARN` remediation logging, `/healthz` exposure)
- `src/bridge_transport.rs` (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`, Unix-socket and stdio bidirectional forwarding with bounded concurrency)
- `deploy/qubes/` complete kit (`proxyvm-redirect.sh`, `qubes-rpc/subrun.Proxy`, `policy/30-subrun.policy`, `install-guest-ca.sh`, `QUBES.md`)
- `tests/diagnostics_tests.rs`, `tests/bridge_transport_tests.rs`, and `scripts/smoke_phase4.sh`

**Out of scope:**
- Raw Linux `AF_VSOCK` kernel socket crate (`tokio-vsock`/`nix`) — explicitly deferred per user choice (Unix-socket + stdio `qrexec` cover Qubes, Lima, QEMU, OrbStack with zero new crates)
- Testing on bare-metal Xen Qubes hardware (verified via Linux containers + real `subrun bridge-listen` <-> `bridge-stdio` process tunnels on macOS/OrbStack)
- v2 backlog (`WIRE-01..04`, `INTC-01..02`, `HYBR-01`, `SEC-01`)
- Windows host support — permanently excluded

## Constraints

- **Zero New Cargo Crates & Zero `unsafe`**: Use `tokio::net::{UnixListener, UnixStream}`, `tokio::io::{stdin, stdout, copy_bidirectional}`, `std::os::unix::fs::PermissionsExt`, and `rustls::Error` already in `Cargo.toml`.
- **Fail-Closed Guest & Policy Defaults**: `30-subrun.policy` MUST default-deny; `install-guest-ca.sh` MUST reject any PEM containing `PRIVATE KEY`; `--unix-bind` MUST create sockets with `0o600` permissions by default; `bridge-listen` MUST enforce `--max-connections` (rejecting `0`) so an untrusted VM cannot fork-bomb the trusted qube.
- **No Secret Leakage in Diagnostics**: `TlsHandshakeDiagnostic` logs and `/healthz` JSON MUST NEVER contain API keys, request payloads, headers, or private key bytes — only host, timestamp, alert category, count, and remediation hint.
- **Backward Compatibility**: All 87 Rust tests, 6 Node tests, and `smoke_phase1..3.sh` remain green.

## Acceptance Criteria

- [ ] `cargo test` and `cargo clippy --all-targets -- -D warnings` pass with 0 warnings and 0 failures (zero new Cargo crates, zero `unsafe`)
- [ ] Both `CONNECT` MITM and `--transparent-bind` SNI classify untrusting/pinned TLS client handshake failures into actionable `WARN` logs and bounded `GET /healthz` `tls_diagnostics` counters
- [ ] `subrun bridge-listen --bind 127.0.0.1:0 --exec "<subrun> bridge-stdio --connect <mitm_addr>"` streams live TLS MITM AI responses end-to-end and reaps child processes cleanly on disconnect
- [ ] `subrun serve --unix-bind <sock>` (mode `0o600`) paired with `subrun bridge-listen --unix-connect <sock>` streams live AI responses end-to-end and removes the socket file on shutdown
- [ ] `deploy/qubes/install-guest-ca.sh` rejects private keys and installs a public `subrun` CA inside a Linux container (`kalilinux/kali-rolling:latest`)
- [ ] `deploy/qubes/proxyvm-redirect.sh` validates clean `nftables` and `iptables` `vif+` port-443 redirect rules (`--dry-run` + `--flush`) and `30-subrun.policy` enforces default-deny
- [ ] `./scripts/smoke_phase4.sh` exits 0 live on macOS + OrbStack with zero leaked containers, sockets, or child processes
- [ ] **MUST NOT:** `GET /healthz` `tls_diagnostics` and `WARN` logs MUST NOT include request bodies, auth headers, API keys, or private key material
- [ ] **MUST NOT:** `deploy/qubes/install-guest-ca.sh` MUST NOT install any PEM file containing `PRIVATE KEY`
- [ ] **MUST NOT:** `subrun bridge-listen` MUST NOT spawn unbounded concurrent `--exec` children past `--max-connections` or leave zombie/orphan children after disconnect

## Edge Coverage

**Coverage:** 6/6 applicable edges resolved · 0 unresolved

| Category | Requirement | Status | Resolution / Reason |
|----------|-------------|--------|---------------------|
| TLS alert variants & non-alert EOF/timeout errors | R1 | ✅ covered | Classifier handles `AlertDescription::{UnknownCA, CertificateUnknown, BadCertificate}`, `UnexpectedEof`, and fallback `OtherTlsError`; bounded ring buffer caps at 32 entries |
| `--max-connections` boundary (`0`, `1`, `N`, `N+1`) | R2 | ✅ covered | `0` rejected at CLI/constructor validation; semaphore permits cap live concurrent connections at `N` (overflow either waits with timeout or closes cleanly without spawning past `N`) |
| Port / socket-mode / timeout integer bounds | R2 | ✅ covered | `u16` port validation, `u32` octal `--unix-mode` validation (`0o600` default, rejecting world-writable `0o002`), no integer overflow on counters (`u64::saturating_add`) |
| Concurrent bridge connections, mid-stream disconnect & Ctrl-C teardown | R2, R4 | ✅ covered | Each connection runs in its own `tokio::spawn` task with `kill_on_drop(true)` child guard and `Semaphore` permit; shutdown removes bound Unix socket cleanly |
| `deploy/qubes/` distro detection & missing `nft`/`iptables` binary | R3 | ✅ covered | `install-guest-ca.sh` detects `update-ca-trust` (Fedora/Qubes) vs `update-ca-certificates` (Debian/Kali/Ubuntu/Alpine) and exits non-zero with clear error if unsupported; `proxyvm-redirect.sh` auto-detects `nft` -> `iptables` |
| Stale Unix socket path on startup | R2 | 🧪 backstop | Removes pre-existing socket file only when `FileType::is_socket()` (refuses to unlink regular files/directories!) |

## Prohibitions (must-NOT)

**Coverage:** 3/3 applicable prohibitions resolved · 0 unresolved

| Prohibition (must-NOT statement) | Requirement | Status | Verification / Reason |
|----------------------------------|-------------|--------|------------------------|
| MUST NOT emit API keys, headers, prompt text, or private keys in `TlsHandshakeDiagnostic` logs or `GET /healthz` JSON | R1 | resolved | verification: `test` (unit + integration test asserting `TlsHandshakeDiagnostic` serializes strictly allowlisted metadata fields and contains no secret/payload strings) |
| MUST NOT allow `deploy/qubes/install-guest-ca.sh` to install any file containing `PRIVATE KEY` | R3 | resolved | verification: `test` (`smoke_phase4.sh` negative test feeding a dummy `PRIVATE KEY` PEM and asserting non-zero exit + zero files written) |
| MUST NOT exceed `--max-connections` concurrent spawned `--exec` processes in `bridge-listen` or unlink non-socket files on `--unix-bind` | R2 | resolved | verification: `test` (`tests/bridge_transport_tests.rs` enforcing semaphore cap and asserting `--unix-bind` refuses to overwrite a regular file) |

## Ambiguity Report

| Dimension           | Score | Min  | Status | Notes                                                            |
|---------------------|-------|------|--------|------------------------------------------------------------------|
| Goal Clarity        | 0.92  | 0.75 | ✓      | Exact transports, `deploy/qubes/` kit, and TLS diagnostics       |
| Boundary Clarity    | 0.93  | 0.70 | ✓      | `AF_VSOCK` crate, bare-metal Xen, v2 backlog, Windows excluded   |
| Constraint Clarity  | 0.87  | 0.65 | ✓      | Zero new crates, `0o600` sockets, default-deny policy, caps      |
| Acceptance Criteria | 0.86  | 0.70 | ✓      | 10 pass/fail checkboxes including 3 negative must-NOT criteria   |
| **Ambiguity**       | **0.11** | ≤0.20 | ✓   | `1.0 - (0.35*0.92 + 0.25*0.93 + 0.20*0.87 + 0.20*0.86) = 0.100`  |

Status: ✓ = met minimum, ⚠ = below minimum (planner treats as assumption)

## Interview Log

| Round | Perspective     | Question summary | Decision locked |
|-------|-----------------|------------------|-----------------|
| 1     | Researcher      | Boundary transports for `QUBE-02`: stdio/qrexec + Unix socket (zero crates) or add Linux `AF_VSOCK` crate? | Universal stdio/qrexec (`bridge-listen` + `bridge-stdio`) + Unix socket (`--unix-bind` / `--unix-connect`), zero new Cargo crates |
| 1     | Boundary Keeper | Scope of `deploy/qubes/` (`QUBE-01`)? | Complete kit: `proxyvm-redirect.sh` (`nftables` + `iptables`), `qubes-rpc/subrun.Proxy`, `30-subrun.policy`, multi-distro `install-guest-ca.sh`, and `QUBES.md`, live-tested in OrbStack containers |
| 1     | Failure Analyst | How should TLS pinning / `webpki-roots` diagnostics (`QUBE-03`) surface? | Structured `TlsHandshakeDiagnostic` classifier on both `CONNECT` MITM & transparent SNI (actionable `WARN` logs) + bounded counters on `GET /healthz` + untrusting `rustls` client test |

---

*Phase: 04-qubes-os-proxyvm-detonation-vm-boundary*
*Spec created: 2026-12-29*
*Next step: `04-CONTEXT.md` -> `/gsd-plan-phase 4`*
