# Milestones

## v1.0 MVP (Shipped: 2026-12-30)

**Version:** `1.0.0` (git tag `v1.0.0`)
**Phases completed:** 4 phases (`01`–`04`), 12 plans
**Verification:** `111/111` Rust tests, `8/8` Node tests, `cargo clippy --all-targets -- -D warnings` clean, `0` `unsafe`, `0` new Cargo dependencies since initial commit, `9/9` cross-phase integration paths wired (`0` warnings), Phases 1–3 `passed` live.
**Closeout type:** `override_closeout`
**Known verification overrides:** 1 newly acknowledged, 0 carried forward (`Phase 04: 04-VERIFICATION.md [human_needed]` — bare-metal Xen Qubes 4.2+ and Fedora TemplateVM hardware checks deferred)

**Key accomplishments:**
- **Phase 1 — Agentic Tool Calling & CLI Targets (`passed`, 8/8):** OpenAI `/v1/chat/completions` & Anthropic `/v1/messages` multi-turn tool calling, dual MCP + XML `<tool_call>` bridge (`--tool-bridge auto|mcp|xml`), structured JSON outputs, dynamic alias-backed `/v1/models`, and live passes on 23/23 fixtures plus unmodified `llm`, `mods`, and `aichat`.
- **Phase 2 — Container & Detonation Interception (`passed`, 7/7):** Pure-Rust TLS ClientHello SNI parser + `--transparent-bind`, `subrun container` (`NET_ADMIN` isolated to `nicolaka/netshoot:v0.14` sidecar, live `SIGINT`/`SIGTERM` teardown), macOS Tier 3 hooks (`NODE_OPTIONS`, chained `sitecustomize.py`, `--electron` leaf SPKI pin + Electron CORS), and live OrbStack verification of static Go/Rust in Kali, live macOS VS Code Electron, and unmodified `artex:local` `/api/llm/test` (`api.anthropic.com`, `200` `OK`).
- **Phase 3 — Multi-Subscription Pooling, Warm Sessions & VS Code Bridge (`passed`, 8/8):** JSON config & aliasing (`--config`, `--pool`, loopback-only `vscode_lm.url`), session-sticky `fill-first` `PooledBackend` with rolling `5h`/`7d` `>= 90%` quota shedding & strict pre-stream failover (`429` + `Retry-After`), rolling SHA-256 delta session reuse on ACP + persistent `ClaudeCliBackend`, and zero-dep loopback VS Code extension verified live inside VS Code + GitHub Copilot Chat.
- **Phase 4 — Qubes OS ProxyVM & Detonation VM Boundary (shipped; bare-metal Qubes hardware deferred):** Structured metadata-only `TlsDiagnostics` (`WARN` + bounded `/healthz`), default-deny SSRF guard on non-AI `CONNECT` MITM & transparent SNI (`403 Forbidden`), zero-crate boundary transports (`bridge-stdio`, `bridge-listen`, `serve --unix-bind`), and fail-closed `deploy/qubes/` kit (`proxyvm-redirect.sh` IPv4 redirect + default IPv6 TCP/443 drop, `qubes-rpc/subrun.Proxy`, default-deny `30-subrun.policy`, `install-guest-ca.sh`).

**Archives:**
- [v1.0-ROADMAP.md](milestones/v1.0-ROADMAP.md)
- [v1.0-REQUIREMENTS.md](milestones/v1.0-REQUIREMENTS.md)
- [v1.0-MILESTONE-AUDIT.md](milestones/v1.0-MILESTONE-AUDIT.md)
- [v1.0-phases/](milestones/v1.0-phases/)

---
