# Changelog

All notable changes to `subrun` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.0.1] - 2026-12-30

### Changed
- **Exact Stitch Control-Plane UI Parity (All 5 Views):** Ported all five Google Stitch screens directly into `src/ui/{dashboard.html,app.css,app.js}` while keeping strict air-gapped CSP (`default-src 'self'; script-src 'self'; style-src 'self'`), Bearer-only SSE, and WCAG 2.2 AA contrast across Dark and Light themes:
  - **Live Traffic & Inspector:** Single-row inline telemetry bar + backend health pills, `256px` left rail, `56px` topbar with inline SVG icons, full-bleed 7-column Request Stream table, and persistent Inspector with dual-tone teal+amber `Token Split` bar.
  - **Pool & Quotas:** 2-column inset backend cards, tinted status chips, stacked 5h/7d quota meters, per-card probe/role footer, and flush bottom failover policy & live health bar.
  - **TLS Diagnostics:** 65/35 split with interactive category filter chips, embedded `#0D1117` remediation command box + `Copy Fix`, and right-hand `CA Trust & Interception` panel.
  - **Config & Aliases:** Mono path chip, icon-paired `Reload` / `Validate & Save` CTAs, dark inset fieldsets, `+ Add Alias`, and atomic-save footer notice.
  - **Hybrid Pre-Routing:** 65/35 split with 3-step horizontal routing pipeline, 2×4 specification grid, and right-hand `Pre-Route Policy & Guardrails` panel.
- **Public-Facing README Overhaul:** Rewrote `README.md` around problem-to-solution adoption, official local client routing, verifiable security mechanics, and dark/light Control Plane UI hero screenshots (`docs/assets/control-plane-{dark,light}.png`).

### Fixed
- **macOS Loopback 413 Test Determinism:** Fixed `extensions/subrun-lm-bridge/test/server.test.mjs` to write `MAX_BODY_BYTES + 1 byte` instead of 17 full 1 MiB chunks, eliminating intermittent macOS TCP `RST` + swallowed `ECONNRESET` 15s test timeouts.

## [2.0.0] - 2026-12-30

### Added
- **Embedded Control Plane & Localhost Web Dashboard (Phases 5 & 11):** Isolated loopback-only `--ui 127.0.0.1:<port>` listener with 256-bit CSPRNG session auth (`/#token=...` fragment bootstrap, Bearer-only `fetch()` SSE stream), loopback `Host`/`Origin`/`Sec-Fetch-Site` CSRF guard, strict air-gapped `default-src 'self'; script-src 'self'; style-src 'self'` CSP, and single-binary Stitch-redesigned Left Rail + Master-Detail Observatory UI (`Live Traffic` + persistent `Request Inspector`, `Pool & Quotas`, `TLS Diagnostics`, bidirectional Structured Form / Raw JSON `Config & Aliases`, and `Hybrid Pre-Routing`, Dark & Light themes, WCAG 2.2 AA).
- **Next-Gen Wire Protocols & Reasoning Vault (Phase 6):** OpenAI `/v1/responses` (streaming SSE, non-streaming JSON, tool calls, structured outputs, bounded LRU+TTL `previous_response_id` state), Google Gemini `/v1beta/models/{model}:generateContent` & `:streamGenerateContent` (text, SSE, `functionDeclarations`/`functionCall`/`functionResponse`, `thoughtSignature`), and bounded CSPRNG-salted `ReasoningVault` (`signature_delta`, `redacted_thinking`, `thoughtSignature`).
- **Multimodal Vision, New Backends & Hybrid Local Pre-Routing (Phase 7):** Bounded inline base64 image forwarding across all four wire protocols (allowlisted raster MIME types, `8 MiB`/image & `8` images/request caps, remote-URL SSRF blocked) into ACP `image` blocks and `vscode-lm`, `codex-acp` and Google `gemini` CLI subscription adapters, and loopback-only Ollama/LM Studio `local_preroute` with automatic pre-stream failover.
- **Advanced Interception (Phase 8):** Rootless non-`CAP_NET_ADMIN` Linux interception (`subrun container --rootless` with `--cap-drop=ALL` + `deploy/linux/rootless-netns.sh` for `unshare -Urn` + `slirp4netns`/`gvisor-tap-vsock`/`graftcp`) and native macOS Tier 5 transparent redirection (`subrun macos-pf`, `deploy/macos/subrun-pf-redirect.sh`, and Apple `NETransparentProxyProvider` in `deploy/macos/SubrunTransparentProxyProvider.swift`).
- **Diátaxis Documentation Overhaul (Phase 12):** Added `docs/GETTING-STARTED.md` and `docs/HOW-IT-WORKS.md`, refreshed `README.md`, `docs/CONFIGURATION.md`, `docs/RUNBOOK.md`, `config.example.json`, `deploy/*`, and `extensions/subrun-lm-bridge/README.md` with 100% source-verified flags and zero AI filler.

### Fixed & Hardened
- **Feature Audit & Parity Fixes (Phase 9):** Resolved 14 cross-protocol, backend, XML bridge, UI config/state, and macOS 413 backpressure gaps (`F-01`–`F-14`).
- **Full ASVS L2/L3 STRIDE Security Audit (Phase 10):** Fail-closed Docker flag/mount/symlink/env scanner (16 protected keys, 13 sensitive home subdirs, sidecar QUIC UDP/443 drop), cross-OS Copilot home isolation & Codex `read-only`/`untrusted` & Gemini `--extensions ""`/`--allowed-mcp-server-names ""`, fenced/allowlisted XML tool-call parsing, protocol message/tool/store/SSE caps, expanded IANA non-global passthrough IP blocking & RFC 6066 §3 SNI IP-literal rejection, constrained 7-day CA with atomic writes, proxy `415` CSRF guard & error redaction, Qubes 4.2 `custom-input` & symlink/X.509-verified `install-guest-ca.sh`, rootless `0700` FIFO + `10.0.2.2` scoping + `setpriv`, macOS `pf`/`NE` QUIC drop & UID loop guard, and VS Code extension `"scope": "application"` + unconditional Bearer/`Host`/`Origin` enforcement.

## [1.0.0] - 2026-12-30

### Added
- **Agentic tool calling & structured outputs:** Full OpenAI `/v1/chat/completions` and Anthropic `/v1/messages` multi-turn tool calling (`tools`, `tool_choice`, `tool_calls`/`tool_use`, `role: "tool"`/`tool_result`), dual MCP + XML `<tool_call>` bridge (`--tool-bridge auto|mcp|xml`), structured JSON outputs, and dynamic alias-backed `/v1/models`.
- **Container & detonation interception:** Pure-Rust TLS ClientHello SNI parser + `--transparent-bind`, `subrun container` netns sidecar (`nicolaka/netshoot:v0.14` with isolated `CAP_NET_ADMIN` and fail-closed Docker flag validation), and macOS Tier 3 runtime/desktop hooks (`NODE_OPTIONS`, chained `sitecustomize.py`, `--electron` leaf SPKI pinning and desktop-scheme CORS).
- **Multi-subscription pooling & warm sessions:** JSON config & exact/prefix model aliasing (`--config`, `--pool`), session-sticky `fill-first` `PooledBackend` with rolling `5h`/`7d` `>= 90%` quota load shedding and pre-stream failover (`429` + `Retry-After`), rolling SHA-256 prefix-hash warm delta sessions on ACP (`copilot`, `agy`) and persistent `ClaudeCliBackend`, and zero-dependency loopback VS Code extension (`extensions/subrun-lm-bridge/`).
- **Qubes OS & VM boundary isolation:** Metadata-only `TlsDiagnostics` (`WARN` remediation + bounded `/healthz`), non-AI `CONNECT` MITM SSRF guard (`403 Forbidden`), zero-crate boundary transports (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`), and fail-closed `deploy/qubes/` ProxyVM (IPv4 redirect + default IPv6 TCP/443 drop), `qrexec` RPC, default-deny `30-subrun.policy`, and multi-distro `install-guest-ca.sh`.
- **Repository hardening & documentation:** Apache-2.0 license, CI/security/CodeQL/Scorecard/release workflows, local git hooks, ADRs, operator runbook (`docs/RUNBOOK.md`), configuration guide (`docs/CONFIGURATION.md`), and visual architecture assets.

## [0.1.0] - 2026-12-29

### Added
- Initial single-crate Rust hexagonal proxy (`subrun exec`, `subrun serve`) with Tier 1 plaintext base URLs, Tier 2 selective `CONNECT` TLS MITM (`tokio-rustls` + in-memory `rcgen` CA), and streaming/non-streaming adapters for `claude -p`, `copilot --acp`, `agy acp`, and local `vscode-lm`.
