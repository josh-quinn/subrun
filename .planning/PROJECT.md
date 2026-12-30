# subrun

## What This Is

`subrun` is a standalone Rust zero-fork AI subscription proxy runner that lets unmodified, API-key-only AI tools (Python, Node.js, Go, Rust, Electron, and containerized agents like `ARTEX`) execute against locally logged-in official AI subscriptions (`claude`, `copilot --acp`, `agy acp`, and VS Code `vscode.lm`). It runs on macOS, inside Docker/OrbStack/Kali containers, and across detonation VMs or containment OSes like Qubes OS without forking upstream repositories or exposing real subscription credentials inside untrusted targets.

## Core Value

Any unmodified API-key AI tool runs cleanly off the shelf against the user's existing local subscriptions while untrusted targets hold only a dummy API key and zero real credentials.

## Current Milestone: v2.0 Control Plane UI, Next-Gen Protocols & Advanced Interception

**Goal:** Add an isolated single-binary localhost web dashboard (`--ui`) for live observability and pool/config control, expand wire coverage to OpenAI `/v1/responses`, Gemini `streamGenerateContent`, reasoning signatures, multimodal/vision + `codex-acp`/`gemini` CLI + hybrid Ollama pre-routing, and unlock rootless Linux netstack and macOS Tier 5 native interception.

**Target features:**
- Dedicated loopback-only embedded web dashboard (`subrun serve --ui 127.0.0.1:<port>`): live SSE request/tool-call inspector, `5h`/`7d` quota & pool controls, live TLS diagnostics, and validated `config.json`/alias editor + backend ping tester.
- OpenAI `/v1/responses` (`previous_response_id` state), Google Gemini `generateContent`/`streamGenerateContent`, and local cryptographic reasoning-signature vault.
- Multimodal/vision input forwarding, `codex-acp` and `gemini` CLI subscription adapters, and hybrid loopback Ollama/LM Studio pre-routing.
- Rootless non-`CAP_NET_ADMIN` Linux netstack interception and native macOS Tier 5 transparent redirector.

## Requirements

### Validated

- ✓ Single Rust binary (`subrun`) with unified `axum::Router` serving Tier 1 plaintext (`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`) and Tier 2 selective `CONNECT` TLS MITM (`tokio-rustls` + in-memory `rcgen` CA with AKI) — v0.1
- ✓ Live streaming & non-streaming delegation to unmodified `claude -p`, `copilot --acp`, and `agy acp`, plus HTTP forwarding to a local VS Code `vscode.lm` bridge — v0.1
- ✓ `subrun exec` launcher (with `--mitm-only`) and `subrun serve` persistent daemon printing container/ProxyVM setup — v0.1
- ✓ Automated test suite (13 tests, `clippy -D warnings` clean) and 3 live-verified hostile hardcoded-URL fixtures (`hostile_openai.py`, `hostile_anthropic.py`, `hostile_node.mjs`) — v0.1
- ✓ Full OpenAI & Anthropic multi-turn tool calling (`tools`, `tool_choice`, `tool_calls`/`tool_use`, `role: "tool"`/`tool_result`), dual MCP + XML `<tool_call>` bridging (`--tool-bridge auto|mcp|xml`), structured JSON outputs, dynamic alias-backed `/v1/models`, and live passes on 23/23 fixtures plus unmodified `llm`, `mods`, and `aichat` — v1.0 (Phase 1 `passed`)
- ✓ Pure-Rust transparent TLS SNI listener (`--transparent-bind`), `subrun container` netns sidecar (`iptables` port-443 DNAT + hardened docker-arg isolation + live `SIGINT`/`SIGTERM` teardown), macOS Tier 3 hooks (`NODE_OPTIONS`, chained Python `sitecustomize.py`, `--electron` leaf SPKI pin + Electron CORS), and live OrbStack verification of static Go (`Proxy: nil`) + static Rust (`no_proxy()`) in Kali, live macOS VS Code Electron interception, and unmodified `artex-worker:local` + full `artex:local` `/api/llm/test` (`api.anthropic.com`, `200` `OK`) — v1.0 (Phase 2 `passed`)
- ✓ JSON config & model aliasing (`--config`, `--pool`, loopback-only `vscode_lm.url`), session-sticky `fill-first` `PooledBackend` with rolling `5h`/`7d` `>= 90%` quota shedding & strict pre-stream failover (HTTP `429` + `Retry-After`), rolling SHA-256 prefix-hash warm delta sessions on both `AcpBackend` & persistent `ClaudeCliBackend` (`--input-format stream-json`), and zero-dep loopback VS Code extension (`extensions/subrun-lm-bridge/`) verified live inside VS Code + GitHub Copilot Chat (`SecretStorage` reload persistence, streaming text, 2-turn tool calling, `response_format`/`max_tokens`/`usage`) — v1.0 (Phase 3 `passed`)
- ✓ Structured TLS pinning / `webpki-roots` diagnostics (`TlsDiagnostics`, `WARN` remediation + bounded `GET /healthz` counters), non-AI `CONNECT` MITM SSRF guard (`HTTP/1.1 403 Forbidden`), zero-crate boundary transports (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`), and fail-closed `deploy/qubes/` ProxyVM (IPv4 redirect + default IPv6 TCP/443 drop) + `qrexec` + multi-distro guest CA kit verified on macOS + OrbStack Kali/`netshoot` (`111` Rust + `8` Node tests, `0` clippy warnings, `0` unsafe) — v1.0 (Phase 4 shipped; bare-metal Xen Qubes hardware deferred)
- ✓ Public GitHub repository (`josh-quinn/subrun`, Apache-2.0, `v1.0.0` signed/attested release + SPDX SBOM, OpenSSF Best Practices Passing `100%` + OSPS Baseline 1 `100%` + OSPS Baseline 2 `100%`, protected `main` with DCO + 7 required CI/security checks) — v1.0

### Active

- [ ] **UI-01**: Embedded localhost web dashboard (`subrun serve --ui 127.0.0.1:<port>`) on a dedicated loopback control plane with live metadata-safe SSE request & tool-call inspector
- [ ] **UI-02**: Pool & quota dashboard (`5h`/`7d` utilization bars, cooldown timers, sticky-session visibility, and live backend pin/drain/undrain/clear-cooldown controls)
- [ ] **UI-03**: Live TLS diagnostics & troubleshooting panel streaming `TlsDiagnostics` alerts and one-click remediation snippets
- [ ] **UI-04**: Validated `config.json` & model-alias editor (atomic write, loopback validation) + live backend health/ping tester
- [ ] **WIRE-01**: OpenAI `/v1/responses` endpoint (streaming SSE & JSON, tools, structured output, bounded `previous_response_id` state)
- [ ] **WIRE-02**: Google Gemini `/v1beta/models/{model}:generateContent` & `:streamGenerateContent` endpoints (text, SSE, function calling, JSON output)
- [ ] **WIRE-03**: Bounded local cryptographic reasoning-signature vault (`signature_delta`, `redacted_thinking`, `thoughtSignature`)
- [ ] **WIRE-04**: Multimodal/vision input forwarding (`image_url` data URIs & bounded attachments) + `codex-acp` and `gemini` CLI adapters
- [ ] **HYBR-01**: Hybrid local-model pre-routing (loopback Ollama / LM Studio) with configurable heuristics and automatic subscription pool fallback
- [ ] **INTC-02**: Rootless non-`CAP_NET_ADMIN` Linux netstack interception (`unshare -Urn` + `slirp4netns`/`gvisor-tap-vsock`/`graftcp`)
- [ ] **INTC-01**: Native macOS Tier 5 transparent redirector (`pf` / `NETransparentProxyProvider` bridge for stubborn macOS host binaries)

### Out of Scope

- Windows host support — explicitly excluded by user ("Don't care about windows for now")
- Direct consumer OAuth token extraction or browser cookie scraping — high ToS/account-ban risk across Anthropic, Google, GitHub, and OpenAI (documented in [AI subscription proxy runner architectures.md](file:///Users/joshquinn/development/repos/reports/AI%20subscription%20proxy%20runner%20architectures.md))
- Multi-user shared proxy gateway or credential reselling — violates provider intermediary policies; strict single-user local boundary only
- Browser-extension / Electron WebView web-only subscription bridge — high ToS/account-ban risk and fragile DOM/API churn; covered instead by official CLI/ACP and VS Code `vscode.lm` backends
- Exposing the control-plane UI (`--ui`) on non-loopback interfaces or on the untrusted target proxy listener — breaks zero-credential/control-plane isolation between targets and host

## Context

- v1.0.0 shipped on `main` (`https://github.com/josh-quinn/subrun`, tag `v1.0.0`), passing `111` Rust + `8` Node tests with `0` `unsafe`, OpenSSF Best Practices Passing (`100%`), and OSPS Baseline Levels 1 & 2 (`100%`).
- Every PR to `main` requires Conventional Commits, DCO `Signed-off-by:` (`git commit -s`), `make check` green, zero `unsafe` in `src/` and `tests/`, and updated `docs/SECURITY_ASSESSMENT.md` whenever trust boundaries or network listeners change.
- GSD Core (`@opengsd/gsd-core@1.26.0`, `--local --relative-includes --profile=full`) is installed for Claude Code, Copilot, and Antigravity.

## Constraints

- **Security / Isolation**: Untrusted targets (containers, Kali, detonation VMs, Qubes AppVMs) MUST NEVER receive real subscription credentials, OAuth tokens, direct host CLI access, or access to the `--ui` control-plane listener — only `sk-subrun-local` and narrow proxy ports.
- **Control Plane Hardening**: `--ui` MUST bind strictly to loopback (`127.0.0.1` / `[::1]` / `localhost`), enforce per-session bearer auth / origin checks against DNS rebinding & cross-site requests on mutating endpoints, and keep request inspection metadata-safe by default.
- **Policy / Durability**: Delegate only to unmodified vendor CLIs (`claude`, `copilot --acp`, `agy acp`, `codex-acp`, `gemini`), local open-weight servers (`ollama`/LM Studio), or sanctioned IDE APIs (`vscode.lm`); never scrape browser cookies or extract/replay consumer OAuth tokens.
- **Tech Stack**: Rust (`edition = "2024"`, `tokio`, `axum`, `tokio-rustls` + `ring`, `rcgen`), zero `unsafe`, single static binary per target OS/arch (embedded HTML/CSS/JS via `include_str!` — zero Node build step required to compile `subrun`).

## Key Decisions

| Decision | Rationale | Outcome |
|----------|-----------|---------|
| Rust single-crate hexagonal architecture (`Shape A`) | Exhaustive `enum` state machines (`StreamPhase`, `CanonicalEvent`), memory-safe MITM boundary (`tokio-rustls`), single static binary for macOS/Docker/Qubes | ✓ Good (v1.0 shipped, 111 Rust + 8 Node tests, 0 unsafe) |
| Unified `axum::Router` for Tier 1 HTTP & Tier 2 decrypted `CONNECT` | Eliminates duplicate protocol handlers vs. separate `hudsucker` middleware | ✓ Good (also serves Tier 2b transparent SNI & `--unix-bind` + Electron CORS) |
| Separate loopback-only `--ui` control plane (`127.0.0.1`) | Prevents untrusted containers/VMs talking to `0.0.0.0` proxy ports from mutating `config.json`, draining backends, or inspecting host telemetry | — Pending (Phase 5) |
| Single-binary embedded web assets (`include_str!`) | Preserves single static binary deployment (`cargo install` / GitHub Release tarballs) with zero external frontend runtime | — Pending (Phase 5) |

## Evolution

This document evolves at phase transitions and milestone boundaries.

**After each phase transition** (via `/gsd-transition`):
1. Requirements invalidated? → Move to Out of Scope with reason
2. Requirements validated? → Move to Validated with phase reference
3. New requirements emerged? → Add to Active
4. Decisions to log? → Add to Key Decisions
5. "What This Is" still accurate? → Update if drifted

**After each milestone** (via `/gsd-complete-milestone`):
1. Full review of all sections
2. Core Value check — still the right priority?
3. Audit Out of Scope — reasons still valid?
4. Update Context with current state

---
*Last updated: 2026-12-30 after Milestone v2.0 initialization*
