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
- ✓ **UI-01..UI-04**: Embedded single-binary loopback control-plane dashboard (`subrun serve --ui 127.0.0.1:<port>`) with metadata-only SSE inspector, live pool pin/drain/cooldown controls, `TlsDiagnostics` stream, atomic `config.json` editor, and backend health probes — v2.0 (Phase 5, PR #5)
- ✓ **WIRE-01..WIRE-03**: OpenAI `/v1/responses` (`previous_response_id` state), Google Gemini `generateContent`/`streamGenerateContent`, and bounded cryptographic `ReasoningVault` — v2.0 (Phase 6, PR #6)
- ✓ **WIRE-04, HYBR-01**: Bounded inline base64 multimodal forwarding (SSRF-safe), `codex-acp` & Google `gemini` CLI adapters, and loopback Ollama/LM Studio `HybridPreRouteBackend` — v2.0 (Phase 7, PR #7)
- ✓ **INTC-02, INTC-01**: Rootless non-`CAP_NET_ADMIN` Linux interception (`subrun container --rootless` + `deploy/linux/rootless-netns.sh`) and native macOS Tier 5 transparent redirection (`subrun macos-pf`, `deploy/macos/subrun-pf-redirect.sh`, `SubrunTransparentProxyProvider.swift`) — v2.0 (Phase 8, PR #8)

### Active

- [ ] **FEAT-01**: Feature-by-feature inventory & `/deep-research` gap analysis across all protocols, backends, tool bridges, pooling, and interception tiers (Phase 9)
- [ ] **FEAT-02**: Remediate high-impact feature gaps and edge-case bugs with regression tests before `v2.0.0` (Phase 9)
- [ ] **AUD-01**: Full ASVS L2/L3 STRIDE security audit across all code paths and deployment topologies (Phase 10)
- [ ] **AUD-02**: Remediate Critical/High/Medium security findings and resolve/evidence-disposition CodeQL alerts `#10/#12/#13` (Phase 10)
- [ ] **AUD-03**: Update `docs/SECURITY_ASSESSMENT.md` and pass all security/static gates with `0` `unsafe` (Phase 10)
- [ ] **UX-01**: Google Stitch project + GSD `11-UI-SPEC.md` design contract using Stitch MCP and UX/design skills (Phase 11)
- [ ] **UX-02**: Implement Stitch-approved UX/UI in single-binary `src/ui/` preserving strict CSP, CSPRNG auth, and loopback isolation (Phase 11)
- [ ] **UX-03**: Pass GSD 6-pillar `ui-review` + WCAG 2.2 AA accessibility audit with live Chromium verification (Phase 11)
- [ ] **DOC-01**: Diátaxis documentation overhaul with zero gaps of assumed knowledge (Phase 12)
- [ ] **DOC-02**: `technical-writing` + `unslop` editorial review across all user-facing docs (Phase 12)
- [ ] **DOC-03**: 100% live-source fact verification (`gsd-doc-verifier`) with zero stale defaults or broken links (Phase 12)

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
| Separate loopback-only `--ui` control plane (`127.0.0.1`) | Prevents untrusted containers/VMs talking to `0.0.0.0` proxy ports from mutating `config.json`, draining backends, or inspecting host telemetry | ✓ Good (Phase 5 shipped, PR #5) |
| Single-binary embedded web assets (`include_str!`) | Preserves single static binary deployment (`cargo install` / GitHub Release tarballs) with zero external frontend runtime | ✓ Good (Phase 5 shipped, strict CSP, zero `unsafe`) |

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
