# Changelog

All notable changes to `subrun` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
