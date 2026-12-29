# subrun

## What This Is

`subrun` is a standalone Rust zero-fork AI subscription proxy runner that lets unmodified, API-key-only AI tools (Python, Node.js, Go, Rust, and containerized agents like `ARTEX`) execute against locally logged-in official AI subscriptions (`claude`, `copilot --acp`, `agy acp`, and VS Code `vscode.lm`). It runs on macOS, inside Docker/OrbStack/Kali containers, and across detonation VMs or containment OSes like Qubes OS without forking upstream repositories or exposing real subscription credentials inside untrusted targets.

## Core Value

Any unmodified API-key AI tool runs cleanly off the shelf against the user's existing local subscriptions while untrusted targets hold only a dummy API key and zero real credentials.

## Requirements

### Validated

- ✓ Single Rust binary (`subrun`) with unified `axum::Router` serving Tier 1 plaintext (`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`) and Tier 2 selective `CONNECT` TLS MITM (`tokio-rustls` + in-memory `rcgen` CA with AKI) — v0.1
- ✓ Live streaming & non-streaming delegation to unmodified `claude -p`, `copilot --acp`, and `agy acp`, plus HTTP forwarding to a local VS Code `vscode.lm` bridge — v0.1
- ✓ `subrun exec` launcher (with `--mitm-only`) and `subrun serve` persistent daemon printing container/ProxyVM setup — v0.1
- ✓ Automated test suite (13 tests, `clippy -D warnings` clean) and 3 live-verified hostile hardcoded-URL fixtures (`hostile_openai.py`, `hostile_anthropic.py`, `hostile_node.mjs`) — v0.1
- ✓ Full OpenAI & Anthropic multi-turn tool calling (`tools`, `tool_choice`, `tool_calls`/`tool_use`, `role: "tool"`/`tool_result`), dual MCP + XML `<tool_call>` bridging (`--tool-bridge auto|mcp|xml`), structured JSON outputs, and 23/23 live `--mitm-only` smoke passes on `claude`, `copilot --acp`, and `agy acp` (41 tests, 0 clippy warnings) — Phase 1
- ✓ Pure-Rust transparent TLS SNI listener (`--transparent-bind`), `subrun container` netns sidecar (`iptables` port-443 DNAT + hardened docker-arg isolation + guaranteed teardown), macOS Tier 3 hooks (`NODE_OPTIONS`, chained Python `sitecustomize.py`, `--electron` SPKI pin), and live OrbStack verification of static Go (`Proxy: nil`) + static Rust (`no_proxy()`) in Kali plus unmodified `artex-worker:local` & `artex:local` (62 tests, 0 clippy warnings, 0 leaked sidecars) — Phase 2
- ✓ JSON config & model aliasing (`--config`, `--pool`), session-sticky `fill-first` `PooledBackend` with rolling `5h`/`7d` `>= 90%` quota shedding & strict pre-stream failover (HTTP `429` + `Retry-After`), rolling SHA-256 prefix-hash warm delta sessions on both `AcpBackend` & persistent `ClaudeCliBackend` (`--input-format stream-json`), and zero-dep loopback VS Code extension (`extensions/subrun-lm-bridge/`) verified live across `claude`/`copilot`/`agy` + Rust-to-Node contract tests (87 Rust + 6 Node tests, 0 clippy warnings) — Phase 3
- ✓ Structured TLS pinning / `webpki-roots` diagnostics (`TlsDiagnostics`, `WARN` remediation + bounded `GET /healthz` counters), zero-crate boundary transports (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`), and fail-closed `deploy/qubes/` ProxyVM + `qrexec` + multi-distro guest CA kit verified live on macOS + OrbStack Kali/`netshoot` (107 Rust + 6 Node tests, 0 clippy warnings, 0 leaked containers/sockets) — Phase 4

### Active

- [ ] v2 milestone backlog (see `.planning/REQUIREMENTS.md` v2 Requirements: OpenAI `/v1/responses`, Gemini `streamGenerateContent`, cryptographic reasoning-signature vault, multimodal/vision + `codex-acp`/`gemini` CLI, native macOS Tier 5 / rootless Linux netstack, Ollama hybrid pre-routing, optional Rattle policy gate)

### Out of Scope

- Windows host support — explicitly excluded by user ("Don't care about windows for now")
- Direct consumer OAuth token extraction or browser cookie scraping — high ToS/account-ban risk across Anthropic, Google, GitHub, and OpenAI (documented in [AI subscription proxy runner architectures.md](file:///Users/joshquinn/development/repos/reports/AI%20subscription%20proxy%20runner%20architectures.md))
- Multi-user shared proxy gateway or credential reselling — violates provider intermediary policies; strict single-user local boundary only
- Browser-extension / Electron WebView web-only subscription bridge — high ToS/account-ban risk and fragile DOM/API churn; covered instead by official CLI/ACP and VS Code `vscode.lm` backends

## Context

- v0.1 shipped on `main` (`243ecea`) and passed live streaming TLS MITM tests against `claude` (`2.1.358`), `copilot --acp` (`1.0.129`), and `agy acp` (`1.6.1`) on macOS Apple Silicon (`rustc 1.100.1`).
- Prior deep research lives in `/Users/joshquinn/development/repos/reports/AI subscription proxy runner architectures.md`.
- Real target ladder for validation: `simonw/llm` (Python), `charmbracelet/mods` (Go), `sigoden/aichat` (Rust), hostile fixtures (Python/Node/Go/Rust), and `ARTEX` (Go + Next.js in Docker/Kali).
- GSD Core (`@opengsd/gsd-core@1.26.0`, `--local --relative-includes --profile=full`) is installed for Claude Code (`.claude/`), Copilot (`.github/`), and Antigravity (`.agents/`) so work can pause and resume cleanly across sessions and subscriptions.

## Constraints

- **Security / Isolation**: Untrusted targets (containers, Kali, detonation VMs, Qubes AppVMs) MUST NEVER receive real subscription credentials, OAuth tokens, or direct access to host CLIs — only `sk-subrun-local` and narrow proxy ports.
- **Policy / Durability**: Delegate only to unmodified vendor CLIs (`claude`, `copilot --acp`, `agy acp`) or sanctioned IDE APIs (`vscode.lm`); never scrape browser cookies or extract/replay consumer OAuth tokens.
- **Tech Stack**: Rust (`rustc 1.100.1`, `tokio`, `axum`, `tokio-rustls` + `ring`, `rcgen`), single static binary per target OS/arch (macOS `arm64`, Linux `amd64`/`arm64`).
- **Interception Scope**: Do not rely on one interception model; stack environment-appropriate tiers (macOS env+MITM, Linux container transparent redirect, VM/Qubes ProxyVM boundary).

## Key Decisions

| Decision | Rationale | Outcome |
|----------|-----------|---------|
| Rust single-crate hexagonal architecture (`Shape A`) | Exhaustive `enum` state machines (`StreamPhase`, `CanonicalEvent`), memory-safe MITM boundary (`tokio-rustls`), single static binary for macOS/Docker/Qubes | ✓ Good (v0.1 shipped, 13/13 tests, live verified) |
| Unified `axum::Router` for Tier 1 HTTP & Tier 2 decrypted `CONNECT` | Eliminates duplicate protocol handlers vs. separate `hudsucker` middleware | ✓ Good |
| Dual backend: Persistent CLI/ACP + VS Code `vscode.lm` | Broadest multi-subscription coverage without breaking provider ToS | ✓ Good (`claude`, `copilot`, `agy` live verified; `vscode.lm` live check pending) |
| `claude -p --setting-sources ""` instead of `--bare` | `--bare` drops Claude subscription OAuth; `--setting-sources ""` skips user hooks while keeping subscription login | ✓ Good |
| Local GSD Core install for Claude + Copilot + Antigravity (`full`) | Enables session handoffs across all 3 subscriptions without mutating global `~/.claude` or `~/.gemini` configs | — Pending first cross-session handoff |

## Evolution

This document evolves at phase transitions and milestone boundaries. After each phase, move shipped items from Active to Validated, update Key Decisions with outcomes, and check Constraints against reality.

---
*Last updated: 2026-12-29 after GSD Core onboarding (v0.1 baseline)*
