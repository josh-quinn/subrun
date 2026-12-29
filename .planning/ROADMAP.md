# Roadmap: subrun

## Overview

`subrun` v0.1 already intercepts Tier 1 (`*_BASE_URL`) and Tier 2 (`HTTPS_PROXY` selective `CONNECT` MITM) text/streaming requests on macOS and routes them to live `claude`, `copilot --acp`, and `agy acp` subscriptions. This roadmap turns the v0.1 foundation into a multi-environment zero-fork runner capable of running unmodified agentic tools (`llm`, `mods`, `aichat`, `ARTEX`) across macOS, Docker/OrbStack/Kali containers, and Qubes OS / detonation VMs.

## Phases

- [x] **Phase 1: Agentic Tool Calling & CLI Target Verification** - Translate OpenAI/Anthropic tool calling and structured outputs and verify against real Python, Go, and Rust CLIs
- [x] **Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali)** - Add transparent SNI port-443 interception and container sidecar/netns launcher to catch static Go/Rust binaries and run `ARTEX` unmodified
- [x] **Phase 3: Multi-Subscription Pooling, Warm Sessions & VS Code Bridge** - Add model aliasing, session-sticky failover across `claude`/`copilot`/`agy`/`vscode-lm`, prefix-matched warm sessions, and live `vscode.lm` verification
- [x] **Phase 4: Qubes OS ProxyVM & Detonation VM Boundary** - Package transparent ProxyVM redirection, `qrexec`/vsock bridging, and TLS pinning diagnostics for air-gapped untrusted VMs

## Phase Details

### Phase 1: Agentic Tool Calling & CLI Target Verification
**Goal**: Unmodified agentic CLI tools can execute multi-turn tool-calling loops and structured JSON outputs over OpenAI and Anthropic APIs backed by `claude`, `copilot --acp`, or `agy acp`.
**Depends on**: v0.1 baseline (shipped)
**Requirements**: [TOOL-01, TOOL-02, TOOL-03, TOOL-04]
**Success Criteria** (what must be TRUE):
  1. Unmodified OpenAI and Anthropic clients sending `tools` receive valid streaming and non-streaming `tool_calls` / `tool_use` responses and complete a multi-turn `tool_result` round-trip.
  2. Structured JSON output requests (`response_format` / schema) return schema-valid JSON without breaking streaming callers.
  3. Real unmodified targets (`simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`) pass scripted smoke tests on macOS via `subrun exec`.
**Plans**: 3 plans

Plans:
- [x] 01-01: Domain tool/JSON types, OpenAI & Anthropic tool codecs, and XML lookahead parser
- [x] 01-02: Ephemeral MCP bridge, dual-bridge backend integration (`--tool-bridge`), and MITM integration tests
- [x] 01-03: Minimal multi-turn tool/JSON fixtures and macOS CLI smoke verification

### Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali)
**Goal**: Unmodified tools running inside Docker, OrbStack, or Kali containers—including compiled Go/Rust binaries that ignore `*_BASE_URL` and `HTTPS_PROXY`—route transparently to trusted host `subrun serve` with zero credentials inside the container.
**Depends on**: Phase 1
**Requirements**: [CONT-01, CONT-02, CONT-03, CONT-04]
**Success Criteria** (what must be TRUE):
  1. `subrun serve` accepts direct transparent TLS connections using SNI host extraction (without HTTP `CONNECT`) for allowlisted AI domains and tunnels non-AI SNI flows untouched.
  2. A static Go binary and a Rust binary inside a container that ignore `*_BASE_URL` and `HTTPS_PROXY` are intercepted transparently via sidecar/netns `iptables` redirect.
  3. Unmodified `ARTEX` runs inside a Docker/OrbStack/Kali container against host `subrun serve` without real API keys or host credentials mounted.
**Plans**: 3 plans

Plans:
- [x] 02-01: Pure-Rust TLS ClientHello SNI parser, transparent SNI server (`--transparent-bind`), and real-socket TLS/passthrough integration tests
- [x] 02-02: macOS Tier 3 runtime/Electron hooks (`src/hooks.rs`) and `subrun container` netns sidecar launcher (`src/container.rs`)
- [x] 02-03: Compiled static Go/Rust hostile fixtures, `scripts/smoke_phase2.sh`, and live OrbStack/Kali/ARTEX verification

### Phase 3: Multi-Subscription Pooling, Warm Sessions & VS Code Bridge
**Goal**: Users can pool `claude`, `copilot`, `agy`, and VS Code `vscode.lm` behind one local endpoint with model aliasing, low-latency warm session reuse, and automatic pre-stream failover when a subscription hits rate limits.
**Depends on**: Phase 1
**Requirements**: [ROUT-01, ROUT-02, ROUT-03, ROUT-04]
**Success Criteria** (what must be TRUE):
  1. Config-driven model aliases map arbitrary client model names to chosen backends without modifying the client tool.
  2. When the primary backend returns a pre-stream rate-limit or spawn error, `subrun` fails over transparently to the next healthy backend while keeping active sessions sticky.
  3. `VscodeLmBackend` passes a live end-to-end test against a local VS Code `vscode.lm` bridge extension.
**Plans**: 3 plans

Plans:
- [x] 03-01: JSON config & model aliasing (`src/config.rs`), `PooledBackend` (`src/backend/pool.rs`), HTTP `429` + `Retry-After`, and `--config`/`--pool` CLI wiring
- [x] 03-02: Shared SHA-256 (`src/hash.rs`), rolling prefix-hash delta session cache (`src/session.rs`), and warm sessions on `AcpBackend` & persistent `ClaudeCliBackend`
- [x] 03-03: Bundled loopback VS Code extension (`extensions/subrun-lm-bridge/`), `VscodeLmBackend` bearer token auth + Rust-to-Node contract test, and live `scripts/smoke_phase3.sh`

### Phase 4: Qubes OS ProxyVM & Detonation VM Boundary
**Goal**: Untrusted detonation VMs and Qubes AppVMs route AI API traffic across a transparent network boundary (`ProxyVM` / `qrexec` / `vsock`) to trusted subscription runtimes with clear diagnostics for pinned binaries.
**Depends on**: Phase 2
**Requirements**: [QUBE-01, QUBE-02, QUBE-03]
**Success Criteria** (what must be TRUE):
  1. A documented and scripted Qubes `ProxyVM` / VM router setup redirects guest port-443 AI traffic to `subrun` with only the public CA installed in the guest.
  2. Bridge mode forwards proxy traffic across `qrexec` or `vsock` so untrusted VMs have no direct host network access.
  3. TLS handshake alerts caused by certificate-pinned or static `webpki-roots` binaries produce explicit, actionable diagnostics in `subrun` logs.
**Plans**: 3 plans

Plans:
- [x] 04-01: Structured `TlsHandshakeDiagnostic` classifier (`src/proxy/diagnostics.rs`), `WARN` remediation logging, `/healthz` counters, and untrusting `rustls` client tests
- [x] 04-02: Zero-crate boundary transports (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`) with `JoinSet` reaping and semaphore concurrency caps
- [x] 04-03: Complete `deploy/qubes/` ProxyVM + `qrexec` + multi-distro guest CA kit and live `scripts/smoke_phase4.sh` verification on macOS + OrbStack

## Progress

**Execution Order:**
Phases execute in numeric order: 1 → 2 → 3 → 4

| Phase | Plans Complete | Status | Completed |
|-------|----------------|--------|-----------|
| 1. Agentic Tool Calling & CLI Target Verification | 3/3 | Complete | 2026-12-29 |
| 2. Container & Detonation Interception (Docker / OrbStack / Kali) | 3/3 | Complete | 2026-12-29 |
| 3. Multi-Subscription Pooling, Warm Sessions & VS Code Bridge | 3/3 | Complete | 2026-12-29 |
| 4. Qubes OS ProxyVM & Detonation VM Boundary | 3/3 | Complete | 2026-12-29 |
