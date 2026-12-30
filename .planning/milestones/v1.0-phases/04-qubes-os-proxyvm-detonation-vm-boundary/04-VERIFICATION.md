---
phase: 04-qubes-os-proxyvm-detonation-vm-boundary
verified: 2026-12-29T22:40:27.138Z
status: human_needed
score: 6/7 must-haves verified
covered_files:
  - .planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-01-PLAN.md
  - .planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-01-SUMMARY.md
  - .planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-02-PLAN.md
  - .planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-02-SUMMARY.md
  - .planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-03-PLAN.md
  - .planning/phases/04-qubes-os-proxyvm-detonation-vm-boundary/04-03-SUMMARY.md
  - deploy/qubes/QUBES.md
  - deploy/qubes/install-guest-ca.sh
  - deploy/qubes/policy/30-subrun.policy
  - deploy/qubes/proxyvm-redirect.sh
  - deploy/qubes/qubes-rpc/subrun.Proxy
  - scripts/smoke_phase4.sh
  - src/bridge_transport.rs
  - src/container.rs
  - src/launcher.rs
  - src/lib.rs
  - src/main.rs
  - src/protocol/mod.rs
  - src/proxy/diagnostics.rs
  - src/proxy/mitm.rs
  - src/proxy/mod.rs
  - src/proxy/router.rs
  - src/proxy/transparent.rs
covered_digest: "v5:sha256:4c858bea4ced483d00a7a24bb44db1990a5a17d3b950916216ff8b42441372e6"
behavior_unverified: 0
overrides_applied: 0
human_verification:
  - test: "Deploy Topology A on a real Qubes OS 4.2+ `sys-ai-proxy` ProxyVM: run `subrun serve --transparent-bind 0.0.0.0:8443` and `sudo deploy/qubes/proxyvm-redirect.sh --port 8443 --iface vif+`, then verify guest `vif+` port-443 traffic redirects and non-`vif+` ingress to port 8443 is dropped."
    expected: "Allowlisted AI hosts terminate on `sys-ai-proxy`; external ingress to `:8443` is dropped; only `subrun-ca.pem` sits on guests."
    why_human: "Bare-metal Xen Qubes hardware (`vif+` routing, live `nft` apply) is outside local macOS verification scope."
  - test: "Deploy Topology B on Qubes (`NetVM = none` AppVM -> `sys-ai`): install `qubes-rpc/subrun.Proxy`, `policy/30-subrun.policy` in `dom0`, and run `subrun bridge-listen --exec \"qrexec-client-vm sys-ai subrun.Proxy\"` in the AppVM."
    expected: "Unauthorized qubes are denied by `30-subrun.policy`; permitted AppVM streams TLS MITM AI responses with zero credentials on guest."
    why_human: "Requires physical Qubes `dom0` qrexec policy enforcement and Xen `qrexec-client-vm`."
  - test: "Run `sudo deploy/qubes/install-guest-ca.sh <subrun-ca.pem>` inside a Fedora/Qubes TemplateVM."
    expected: "`update-ca-trust extract` installs `/etc/pki/ca-trust/source/anchors/subrun-ca.pem` and system `curl`/`python3` trust the ephemeral CA without `SSL_CERT_FILE`."
    why_human: "Only the Debian/Kali `update-ca-certificates` branch was exercised in OrbStack `kalilinux/kali-rolling:latest` (`04-03-SUMMARY.md`); Fedora `update-ca-trust` has not been executed live."
audit_acknowledged:
  milestone: v1.0
  at: 2026-12-30
  status: human_needed
---

# Phase 4: Qubes OS ProxyVM & Detonation VM Boundary — Verification Report

**Phase Goal:** Untrusted detonation VMs and Qubes AppVMs route AI API traffic across a transparent network boundary (`ProxyVM` / `qrexec` / `vsock`) to trusted subscription runtimes with clear diagnostics for pinned binaries.
**Verified:** 2026-12-29T22:40:27.138Z
**Status:** human_needed
**Re-verification:** No — initial verification

## Goal Achievement

### Observable Truths

| # | Truth | Status | Evidence |
|---|-------|--------|----------|
| 1 | Both `CONNECT` MITM and `--transparent-bind` SNI classify untrusting/pinned TLS client handshake failures into actionable `WARN` logs and bounded `GET /healthz` `tls_diagnostics` counters with zero secret leakage (`QUBE-03`, must-NOT #1) | ✓ VERIFIED | `src/proxy/diagnostics.rs` (439 lines, 32-entry FIFO ring buffer, saturating `u64` counters, static variant labels), wired via `serve_tls_with_router` across `mitm.rs`, `transparent.rs`, `launcher.rs`, `container.rs`. Verified fresh by 4 lib unit tests + 4 real-socket `diagnostics_tests`. |
| 2 | `subrun serve --unix-bind <path>` defaults to `0o600`, rejects `0o000`/world-writable modes and non-socket unlinks, serves MITM/HTTP/transparent handlers, and cleans up on `SIGINT`/`SIGTERM` (`QUBE-02`, must-NOT #3) | ✓ VERIFIED | `src/bridge_transport.rs` (928 lines), `src/proxy/{mitm,transparent}.rs` generic stream handlers, `src/launcher.rs` `wait_for_shutdown_signal`; verified fresh by `bridge_transport_tests` (6/6) incl. `serve_unix_bind_applies_0600_mode_and_cleans_socket_on_sigterm`. |
| 3 | `subrun bridge-stdio` and `subrun bridge-listen` stream TLS MITM end-to-end, exit promptly on upstream-first EOF, reject `--max-connections 0`, enforce the semaphore cap, and kill/reap children via `JoinSet` (`QUBE-02`, must-NOT #3) | ✓ VERIFIED | `src/bridge_transport.rs` (`pump_stdio_bridge`, `parse_exec_command` zero-shell, `Semaphore::try_acquire_owned`, `JoinSet`), `src/main.rs` (`std::process::exit` on `BridgeStdio`); verified fresh by 6 lib unit tests + 6 `bridge_transport_tests`. Live `claude` Checks A & B recorded in `04-03-SUMMARY.md`. |
| 4 | `deploy/qubes/install-guest-ca.sh` refuses any `PRIVATE KEY` file (case-insensitive) before writing anything and requires `-----BEGIN CERTIFICATE-----` (`QUBE-01`, must-NOT #2) | ✓ VERIFIED | Script inspected (82 lines); verified fresh locally (`PRIVKEY_REJECTED` exit != 0) and live inside Kali container per `04-03-SUMMARY.md`. |
| 5 | `deploy/qubes/policy/30-subrun.policy` defaults to deny, `qubes-rpc/subrun.Proxy` execs `bridge-stdio` without shell expansion, and `proxyvm-redirect.sh` emits validated `nft`/`iptables` rules with `--dry-run`/`--flush` (`QUBE-01`) | ✓ VERIFIED | Verified fresh: `POLICY_DEFAULT_DENY_OK`, `RPC_EXEC_OK`, `nft`/`iptables` `--dry-run`, `eth+` -> `eth*`, `PORT0_REJECTED`, `IFACE_REJECTED`, shell syntax `ALL_SYNTAX_OK`. `netshoot` `nft -c -f -` check recorded in `04-03-SUMMARY.md`. |
| 6 | Zero new root Cargo crates and zero `unsafe` blocks across Phase 4 code | ✓ VERIFIED | `git log --oneline -- Cargo.toml` unchanged since `932f43c`; `grep -rn '\bunsafe\b' src/ tests/` returned `NO_UNSAFE`. |
| 7 | Physical Qubes OS `ProxyVM`, `dom0` `qrexec`, and Fedora `update-ca-trust` execution verified live (`QUBE-01`) | ? UNCERTAIN | Explicitly documented in `deploy/qubes/QUBES.md:5` as outside local macOS verification scope (tested via OrbStack Kali + `netshoot` containers instead). See Human Verification Required. |

**Score:** 6/7 truths verified (0 present, behavior-unverified)

### Required Artifacts

| Artifact | Expected | Status | Details |
|----------|----------|--------|---------|
| `src/proxy/diagnostics.rs` | `TlsDiagnostics` classifier + 32-entry ring buffer | ✓ VERIFIED | 439 lines; 5 categories, metadata-only `WARN` logs |
| `src/bridge_transport.rs` | `bridge-stdio`, `bridge-listen`, `--unix-bind` + guards | ✓ VERIFIED | 928 lines; 6 inline unit tests pass |
| `src/protocol/mod.rs` | `healthz_response_with_diagnostics` | ✓ VERIFIED | 64 lines; preserves legacy `status`/`backend` fields |
| `deploy/qubes/proxyvm-redirect.sh` | Idempotent `nft`/`iptables` `vif+` port-443 redirect | ✓ VERIFIED | 238 lines, executable; `--port`/`--iface` validated |
| `deploy/qubes/qubes-rpc/subrun.Proxy` | Single-purpose `qrexec` RPC wrapper | ✓ VERIFIED | 3 lines, executable; `exec /usr/local/bin/subrun bridge-stdio --connect 127.0.0.1:8788` |
| `deploy/qubes/policy/30-subrun.policy` | Default-deny Qubes qrexec v2 policy | ✓ VERIFIED | 8 lines; active `subrun.Proxy * @anyvm @anyvm deny` |
| `deploy/qubes/install-guest-ca.sh` | Multi-distro public-CA-only installer | ✓ VERIFIED | 82 lines, executable; refuses `PRIVATE KEY` |
| `deploy/qubes/QUBES.md` | Topologies A/B/C + TLS troubleshooting runbook | ✓ VERIFIED | 105 lines; notes Xen scope and `0o700` parent dir |
| `scripts/smoke_phase4.sh` | Reproducible macOS + OrbStack smoke runner | ✓ VERIFIED | Executable; `bash -n` exit 0; 11/11 live checks recorded in `04-03-SUMMARY.md` |

**Artifacts:** 9/9 verified

### Key Link Verification

| From | To | Via | Status | Details |
|------|----|-----|--------|---------|
| `src/proxy/mitm.rs` | `src/proxy/diagnostics.rs` | `serve_tls_with_router` -> `record_failure` | ✓ WIRED | Single chokepoint shared by `CONNECT` MITM and transparent SNI |
| `src/proxy/transparent.rs` | `src/proxy/mitm.rs` | `Option<Arc<TlsDiagnostics>>` | ✓ WIRED | Forwarded through `handle_transparent_stream` |
| `src/launcher.rs` & `src/container.rs` | `src/proxy/diagnostics.rs` | Shared `Arc<TlsDiagnostics>` | ✓ WIRED | `run_exec`, `run_serve`, and `run_container` share one instance across router + listeners |
| `src/bridge_transport.rs` | `src/proxy/{mitm,transparent}.rs` | `handle_mitm_stream`, `serve_http_stream`, `handle_transparent_stream` | ✓ WIRED | `UnixTarget::Transparent` passes `local_addr: None` keeping `is_blocked_passthrough_ip` active |
| `src/main.rs` | `src/bridge_transport.rs` | `Commands::BridgeStdio` / `BridgeListen` / `Serve --unix-*` | ✓ WIRED | Single-string `--exec`, `value_parser = parse_unix_mode` |
| `deploy/qubes/qubes-rpc/subrun.Proxy` | `src/bridge_transport.rs` | `exec /usr/local/bin/subrun bridge-stdio --connect 127.0.0.1:8788` | ✓ WIRED | Zero shell expansion |

**Wiring:** 6/6 connections verified

### Data-Flow Trace (Level 4)

| Artifact | Data Variable | Source | Produces Real Data | Status |
|----------|---------------|--------|--------------------|--------|
| `src/proxy/router.rs` | `tls_diagnostics` | `state.diagnostics.as_deref().map(TlsDiagnostics::snapshot)` | Yes | ✓ FLOWING |
| `src/bridge_transport.rs` | `pump_stdio_bridge` bytes | `tokio::io::stdin/stdout` <-> `TcpStream`/`UnixStream` | Yes | ✓ FLOWING |
| `src/bridge_transport.rs` | `UnixSocketGuard` cleanup | `serve_run` `SIGINT`/`SIGTERM` shutdown + `Drop` | Yes | ✓ FLOWING |

### Behavioral Spot-Checks

| Behavior | Command | Result | Status |
|----------|---------|--------|--------|
| Diagnostics & bridge transport tests | `cargo test` | `diagnostics_tests` 4/4, lib diagnostics 4/4, `bridge_transport_tests` 6/6, lib bridge_transport 6/6 pass | ✓ PASS |
| `proxyvm-redirect.sh` dry-run & validation | `--backend-mode nft/iptables --dry-run`, `--iface eth+`, `--port 0`, `--iface 'vif0;id'` | `eth*`, `PORT0_REJECTED`, `IFACE_REJECTED` | ✓ PASS |
| `install-guest-ca.sh` negative `PRIVATE KEY` | Temp dummy `PRIVATE KEY` PEM | `PRIVKEY_REJECTED` | ✓ PASS |
| `30-subrun.policy` & `subrun.Proxy` checks | `grep` assertions | `POLICY_DEFAULT_DENY_OK`, `RPC_EXEC_OK` | ✓ PASS |
| Live Xen Qubes `ProxyVM`/`dom0` | Physical hardware required | Outside macOS verification scope | ? SKIP |

## Requirements Coverage

| Requirement | Status | Blocking Issue |
|-------------|--------|----------------|
| QUBE-01: Qubes `ProxyVM` + `qrexec` + policy + CA kit + `QUBES.md` | ? NEEDS HUMAN | Kit complete & verified in OrbStack containers; bare-metal Xen Qubes and Fedora `update-ca-trust` untested |
| QUBE-02: Narrow boundary transports (`bridge-stdio`, `bridge-listen`, `--unix-bind`) | ✓ SATISFIED | Non-AI `CONNECT` MITM SSRF guard enforced by default (`HTTP/1.1 403 Forbidden`) across TCP and `--unix-bind` (`subrun.Proxy`). |
| QUBE-03: TLS pinning/`webpki-roots` `TlsDiagnostics` logs + `/healthz` | ✓ SATISFIED | — |

**Coverage:** 2/3 requirements fully satisfied, 1/3 awaiting bare-metal Xen / Fedora verification (`QUBE-01`)

## Anti-Patterns Found

No blockers (`0` blockers, `0` `unsafe`, `0` debt markers). Cross-phase hardening notes (tracked in `.planning/v1.0-MILESTONE-AUDIT.md`):
- **Resolved (Phase 2 ↔ Phase 4 security seam):** `src/proxy/mitm.rs` (`handle_mitm_stream`) now enforces `is_blocked_passthrough_ip` + self-listener loop guard by default (`MitmConfig::default()`), returning `HTTP/1.1 403 Forbidden` for loopback/RFC1918/0.0.0.0/8/link-local/ULA `CONNECT` targets across both TCP MITM and `--unix-bind` / `subrun.Proxy`.
- **Resolved (IPv6 bypass guard, `68844e1`):** `deploy/qubes/proxyvm-redirect.sh` now drops guest IPv6 TCP/443 bypass traffic by default (`--ipv6-mode drop|ignore`, `table ip6 subrun_proxy_v6` / `ip6tables` `SUBRUN_PROXY_V6`).

## Human Verification Required

### 1. Fedora/Qubes `update-ca-trust` path in `install-guest-ca.sh` (~3 min — Check 4.2, `QUBE-01`)
**Why human:** Only the Debian/Kali `update-ca-certificates` branch was exercised in OrbStack containers.
**Steps:**
1. Copy ONLY the public `subrun-ca.pem` (never a private key) into a Fedora/Qubes TemplateVM.
2. Run:
   ```bash
   sudo ./deploy/qubes/install-guest-ca.sh /path/to/subrun-ca.pem
   ```
3. Verify `/etc/pki/ca-trust/source/anchors/subrun-ca.pem` exists and `curl` / `python3` trust it without setting `SSL_CERT_FILE`.
**Pass condition:** Script prints CA installed via `update-ca-trust`, exits `0`, and `curl` trusts the ephemeral leaf cert without `SSL_CERT_FILE`.

### 2. Bare-metal Xen Qubes Topology A (`ProxyVM`) (~7 min — Check 4.1, `QUBE-01`)
**Why human:** Bare-metal Xen Qubes hardware is unavailable in local macOS verification.
**Steps:**
1. In `sys-ai-proxy` Terminal 1, start `subrun serve`:
   ```bash
   subrun serve \
     --backend claude \
     --ca-dir /var/lib/subrun/ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 0.0.0.0:8443
   ```
2. In `sys-ai-proxy` Terminal 2, apply the firewall rules (IPv4 redirect + default IPv6 port-443 drop):
   ```bash
   sudo ./deploy/qubes/proxyvm-redirect.sh --port 8443 --iface vif+
   ```
3. Attach a guest AppVM (with `subrun-ca.pem` installed) to `sys-ai-proxy` as its NetVM and run:
   ```bash
   curl -sS https://api.openai.com/v1/chat/completions \
     -H "Authorization: Bearer sk-subrun-local" \
     -H "Content-Type: application/json" \
     -d '{"model":"gpt-4o","messages":[{"role":"user","content":"Reply with OK_QUBES_A"}]}'
   ```
4. Clean up rules when finished:
   ```bash
   sudo ./deploy/qubes/proxyvm-redirect.sh --flush
   ```
**Pass condition:** AppVM receives `OK_QUBES_A` with only `sk-subrun-local` on the guest; non-`vif+` ingress to `:8443` is dropped; IPv6 port-443 bypass is dropped.

### 3. Bare-metal Xen Qubes Topology B (`NetVM = none` + `dom0` `qrexec`) (~5 min — Check 4.1, `QUBE-01`)
**Why human:** Requires physical Qubes `dom0` policy enforcement and `qrexec-client-vm`.
**Steps:**
1. In trusted `sys-ai`, run `subrun serve --backend claude --ca-dir /var/lib/subrun/ca --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788` and install the RPC endpoint:
   ```bash
   sudo install -m 0755 deploy/qubes/qubes-rpc/subrun.Proxy /etc/qubes-rpc/subrun.Proxy
   ```
2. In `dom0`, install the default-deny policy and add one explicit allow line above `deny`:
   ```bash
   sudo install -m 0644 deploy/qubes/policy/30-subrun.policy /etc/qubes/policy.d/30-subrun.policy
   # Edit /etc/qubes/policy.d/30-subrun.policy to add above the deny line:
   # subrun.Proxy * untrusted-dev sys-ai allow
   ```
3. In `untrusted-dev` (`NetVM = none`, `subrun-ca.pem` installed), run:
   ```bash
   subrun bridge-listen \
     --bind 127.0.0.1:8788 \
     --max-connections 64 \
     --exec "qrexec-client-vm sys-ai subrun.Proxy"
   ```
4. In a second terminal inside `untrusted-dev`, send a request via `HTTPS_PROXY=http://127.0.0.1:8788`:
   ```bash
   HTTPS_PROXY=http://127.0.0.1:8788 curl -sS https://api.openai.com/v1/chat/completions \
     -H "Authorization: Bearer sk-subrun-local" \
     -H "Content-Type: application/json" \
     -d '{"model":"gpt-4o","messages":[{"role":"user","content":"Reply with OK_QUBES_B"}]}'
   ```
5. Verify denial from any unlisted qube: `qrexec-client-vm sys-ai subrun.Proxy` fails with permission denied.
**Pass condition:** Unlisted qube is denied by `dom0`; permitted `untrusted-dev` returns `OK_QUBES_B` with zero credentials on guest.

## Gaps Summary

**No code gaps found.** All automated diagnostics, boundary-transport, socket-safety, concurrency-cap, child-reaping, and Qubes script validation checks pass. Overall status is `human_needed` for bare-metal Xen Qubes Topologies A/B and the Fedora `update-ca-trust` branch (`QUBE-01`).

## Verification Metadata

**Verification approach:** Goal-backward (ROADMAP SCs + `04-01..03-PLAN.md` `must_haves` + `04-SPEC.md` prohibitions)
**Must-haves source:** `ROADMAP.md` + `04-01..03-PLAN.md` frontmatter
**Automated checks:** `cargo test` (110/110), `cargo clippy --all-targets -- -D warnings` (pass), Qubes script dry-run/validation (pass)
**Human checks required:** 3 (Xen Topology A, Xen Topology B, Fedora `update-ca-trust`)

---
*Verified: 2026-12-29T22:40:27.138Z*
*Verifier: gsd-verifier + gsd-integration-checker (subagent)*
