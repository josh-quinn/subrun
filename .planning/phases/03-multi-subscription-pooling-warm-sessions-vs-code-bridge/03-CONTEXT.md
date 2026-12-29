# Phase 3: Multi-Subscription Pooling, Warm Sessions & VS Code Bridge - Context

**Gathered:** 2026-12-29
**Status:** Ready for planning

<domain>
## Phase Boundary

Add multi-subscription pooling, model aliasing, rolling `5h`/`7d` quota tracking with pre-stream failover (`PooledBackend`), rolling prefix-hash warm delta session reuse across both `AcpBackend` and persistent `ClaudeCliBackend` (`--input-format stream-json`), and a bundled loopback-authenticated VS Code `vscode.lm` bridge extension (`extensions/subrun-lm-bridge/`), verified end-to-end by `scripts/smoke_phase3.sh`.

</domain>

<spec_lock>
## Requirements (locked via SPEC.md)

**5 requirements are locked.** See `03-SPEC.md` for full requirements, boundaries, and acceptance criteria.

Downstream agents MUST read `03-SPEC.md` before planning or implementing. Requirements are not duplicated here.

**In scope (from SPEC.md):**
- JSON config loader (`src/config.rs`), `--config` and `--pool` CLI flags, and model aliasing (`ROUT-01`)
- `PooledBackend` (`src/backend/pool.rs`) with `fill-first` session-sticky affinity, rolling `5h`/`7d` quota windows (90% threshold), rate-limit cooldowns, and pre-stream failover (`ROUT-02`)
- Pure SHA-256 rolling prefix-hash delta session matcher (`src/session.rs`) integrated into `AcpBackend` and persistent `ClaudeCliBackend` (`--input-format stream-json`) (`ROUT-03`)
- Bundled loopback VS Code extension (`extensions/subrun-lm-bridge/`) + bearer token support in `VscodeLmBackend` + Rust-to-Node contract tests (`ROUT-04`)
- Reproducible `scripts/smoke_phase3.sh` live verification

**Out of scope (from SPEC.md):**
- Qubes OS `ProxyVM`, `qrexec`/`vsock` transport, and TLS pinning diagnostics — Phase 4
- Speculative parallel TTFT hedging across subscriptions — explicitly excluded (doubles quota burn)
- OpenAI `/v1/responses`, Gemini `streamGenerateContent`, cryptographic reasoning-signature vault, Ollama hybrid escalation — v2 backlog
- Public VS Code Marketplace publishing — local/dev install only in Phase 3
- Windows host support — permanently excluded

</spec_lock>

<decisions>
## Implementation Decisions

### Config, Aliasing & Pooling
- **D-01:** Use JSON configuration (`--config <path>`, auto-loading `~/.config/subrun/config.json` when present) plus CLI shorthand `--pool claude,copilot,agy[,vscode-lm]` across `exec`, `serve`, and `container` — zero new Cargo dependencies (`serde_json` already in `Cargo.toml`) — **Reversibility:** costly — establishes config schema and CLI flag contract.
- **D-02:** Route pooled requests `fill-first` with session-sticky affinity (default 1h TTL) to preserve upstream prompt caches, track rolling `5h`/`7d` sliding-window usage with integer-safe `>= 90%` load shedding (`used * 100 >= limit * 90`) plus rate-limit cooldowns (returning HTTP `429` + `Retry-After` when all backends are unavailable), and fail over strictly pre-stream (never after first event flushes, never speculative concurrent hedging).

### Warm Prefix-Matched Delta Sessions
- **D-03:** Implement a pure SHA-256 rolling prefix-hash delta matcher (`src/session.rs`, reusing pure-Rust SHA-256 extracted from `src/hooks.rs` into a shared helper) that keys warm sessions on `(system, model, tools_sig, output_format, messages[0..k])` and cleanly starts a fresh session whenever callers edit, fork, truncate, or change system/tool definitions.
- **D-04:** Wire warm delta session reuse into BOTH `AcpBackend` (reusing `sessionId` for appended delta turns instead of calling `session/new` every turn) AND persistent `ClaudeCliBackend` (`claude -p --input-format stream-json --output-format stream-json --include-partial-messages --verbose --setting-sources "" --no-session-persistence --tools "" --disable-slash-commands`, feeding `{"type":"user","message":{"role":"user","content":"..."}}` verified live on `claude 2.1.358`), falling back cleanly to per-request spawn whenever per-request flags (`--json-schema`, `--mcp-config`) require a fresh CLI invocation.

### Bundled VS Code Extension (`extensions/subrun-lm-bridge/`)
- **D-05:** Ship a minimal zero-runtime-dependency Node/JS VS Code extension under `extensions/subrun-lm-bridge/` (`package.json`, `server.js`, `extension.js`, `test/server.test.mjs`, `README.md`) that binds strictly to `127.0.0.1`, enforces constant-time bearer auth (`crypto.timingSafeEqual`), serves `GET /v1/models` and `POST /v1/chat/completions` (streaming + non-streaming + `tool_calls`), and pairs with `VscodeLmBackend` bearer token support (`--vscode-lm-token` / `SUBRUN_VSCODE_LM_TOKEN` / config).

### the agent's Discretion
- Exact JSON config schema field names (document cleanly in `DESIGN.md` / `--help` / example `config.example.json`), LRU capacity for warm session caches (e.g., 16 sessions), exact rate-limit error classification patterns (`429`, `rate_limit`, `overloaded`, `quota`), and whether `PooledBackend` sits as a new `AnyBackend::Pool(Box<PooledBackend>)` variant.

</decisions>

<canonical_refs>
## Canonical References

**Downstream agents MUST read these before planning or implementing.**

### Phase Specification & Project Memory
- `.planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-SPEC.md` — Locked Phase 3 requirements (R1–R5), edges, and must-NOT prohibitions
- `.planning/PROJECT.md` — Core value, constraints, and key decisions
- `.planning/REQUIREMENTS.md` — Traceability (`ROUT-01..04`)
- `.planning/codebase/ARCHITECTURE.md` — Existing hexagonal Rust layout and invariants

### Existing Source
- `src/domain.rs` — `BackendId`, `BackendError`, `CanonicalRequest`, `CanonicalEvent`, `Usage`
- `src/backend/mod.rs` — `Backend` trait, `AnyBackend`, `render_prompt`
- `src/backend/acp.rs` — Persistent warm ACP actor (currently calls `new_session` per turn)
- `src/backend/claude_cli.rs` — `ClaudeCliBackend` & `ClaudeStreamParser`
- `src/backend/vscode_lm.rs` — `VscodeLmBackend` & `OpenAiSseParser`
- `src/hooks.rs` — Pure-Rust FIPS 180-4 `sha256` implementation (reusable for prefix hashing!)
- `src/proxy/router.rs` — Error-to-HTTP-status mapping (add `429 Too Many Requests` + `Retry-After`)
- `src/launcher.rs` & `src/main.rs` & `src/container.rs` — CLI options and backend construction

</canonical_refs>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/hooks.rs` already implements pure-Rust SHA-256 (`sha256(&[u8]) -> [u8; 32]`); extracting it to a small shared module (e.g. `src/hash.rs` or `pub(crate) fn sha256`) avoids duplicating SHA-256 for `src/session.rs`!
- `src/backend/acp.rs` already maintains a persistent warm child process and parses `session/new` + `session/prompt`; adding a warm session table keyed by prefix hash lets consecutive multi-turn calls skip `session/new` and send only the delta text!
- `src/backend/claude_cli.rs` already has `ClaudeStreamParser`; verified live on `claude 2.1.358` that `--input-format stream-json --output-format stream-json --include-partial-messages --verbose --setting-sources "" --no-session-persistence --tools "" --disable-slash-commands` accepts `{"type":"user","message":{"role":"user","content":"..."}}` NDJSON turns over persistent stdin and retains turn memory across turns (`SAVED` -> `COBALT`, exit 0)!

### Live Environment Facts (Verified 2026-12-29)
- `claude 2.1.358` persistent 2-turn `stream-json` probe passed live (Turn 1: 1.60s `SAVED`, Turn 2: 2.70s `COBALT`, exit 0).
- VS Code (`code`) currently has only `anthropic.claude-code` installed (no Copilot Chat or third-party LM proxy extension), so `extensions/subrun-lm-bridge/server.js` provides a standalone testable loopback HTTP bridge module with `node --test` + Rust `VscodeLmBackend` live-socket contract tests, plus a real `extension.js` wrapper around `vscode.lm.selectChatModels()` ready for VS Code whenever Copilot Chat is enabled.
- `node v24.22.1` is installed on this Mac (supports built-in `node --test` with zero npm install required!).

</code_context>

<specifics>
## Specific Ideas

- Keep `extensions/subrun-lm-bridge/` 100% zero-npm-dependency plain JavaScript (`extension.js` + `server.js` + `package.json` + `test/server.test.mjs`) so `node --test` runs in <1 second with zero `node_modules` bloat and zero supply-chain surface!
- In `PooledBackend`, pre-stream failover is cleanest when `PooledBackend` awaits the **first** item from the selected backend's `mpsc::Receiver<Result<CanonicalEvent, BackendError>>`: if `complete()` returns `Err(...)` OR the first `rx.recv()` returns `Some(Err(...))` / `None`, record cooldown/failure and try the next candidate backend; once the first `Ok(event)` arrives, forward it plus all subsequent events straight through with zero further failover attempts! That makes the "no mid-stream failover" prohibition structurally enforced!

</specifics>

<deferred>
## Deferred Ideas

- Qubes OS `ProxyVM`, `qrexec`/`vsock` transport, and TLS pinning diagnostics (Phase 4)
- Public VS Code Marketplace publishing for `subrun-lm-bridge`
- Speculative TTFT hedging (rejected permanently for flat-rate subscription pools)

</deferred>

---

*Phase: 03-multi-subscription-pooling-warm-sessions-vs-code-bridge*
*Context gathered: 2026-12-29*
