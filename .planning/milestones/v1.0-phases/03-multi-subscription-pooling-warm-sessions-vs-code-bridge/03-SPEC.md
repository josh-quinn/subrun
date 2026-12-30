# Phase 3: Multi-Subscription Pooling, Warm Sessions & VS Code Bridge — Specification

**Created:** 2026-12-29
**Ambiguity score:** 0.12 (gate: ≤ 0.20)
**Requirements:** 5 locked

## Goal

Users can configure a pool of local subscriptions (`claude`, `copilot`, `agy`, `vscode-lm`) via JSON config or CLI flags (`--pool`) with model aliasing, session-sticky `fill-first` routing, rolling `5h`/`7d` quota tracking and pre-stream failover, prefix-matched warm delta sessions on both ACP and persistent `claude --input-format stream-json`, plus a bundled loopback VS Code `vscode.lm` bridge extension (`extensions/subrun-lm-bridge/`).

## Background

Phases 1 and 2 shipped OpenAI/Anthropic text, dual-bridge tool calling (`mcp`/`xml`/`auto`), structured JSON, macOS Tier 3 hooks, transparent SNI interception, and `subrun container` (62 tests, 0 clippy warnings, live verified across macOS and OrbStack/Kali/ARTEX). Today, however, `subrun` targets only a single fixed `--backend`, spawns a fresh `claude -p` process per request and a fresh ACP `session/new` per turn (replaying full history every turn), has no model aliasing or rate-limit failover across subscriptions, and has no bundled VS Code extension to pair with `VscodeLmBackend`.

## Requirements

1. **R1 — JSON configuration, CLI `--pool` shorthand & model aliasing (`ROUT-01`)**: `subrun` loads an optional JSON configuration file (`--config <path>`, defaulting to `~/.config/subrun/config.json` when present, zero new Cargo crates) and accepts CLI shorthand `--pool claude,copilot,agy[,vscode-lm]` across `exec`, `serve`, and `container`, supporting deterministic model aliasing (mapping client model names or glob prefixes like `gpt-4o`, `claude-sonnet-*` to `{ backend, model }` targets without modifying client tools).
   - Current: CLI accepts only a single `--backend <claude|copilot|agy|vscode-lm>` and passes `req.model` through unmapped.
   - Target: Typed `SubrunConfig` parsed at startup via `serde_json` (validating backend names, non-empty pools, alias targets, and quota bounds — failing closed with clear errors on invalid config); `--pool` builds an ordered pool without requiring a file; model aliases rewrite `(backend_preference, model)` cleanly before dispatch.
   - Acceptance: Unit tests verify JSON config parsing, exact/prefix alias resolution, invalid-config rejection, CLI-over-config precedence, and `subrun exec/serve/container --help` exposing `--config` and `--pool`.

2. **R2 — Session-sticky `fill-first` pooling, rolling `5h`/`7d` quota tracking & pre-stream failover (`ROUT-02`)**: A `PooledBackend` implements the existing `Backend` trait, routing requests across configured backends with `fill-first` session-sticky affinity (default 1h TTL), proactive rolling `5h`/`7d` sliding-window utilization tracking (shedding load at `>= 90%` using integer-safe threshold math `used * 100 >= limit * 90` plus ingesting provider rate-limit/429 signals into per-backend cooldowns), and automatic pre-stream failover strictly before the first SSE byte flushes to the caller.
   - Current: `AnyBackend` dispatches to a single backend; any 429, spawn failure, or pre-stream backend error immediately fails the HTTP request.
   - Target: `PooledBackend` pins each logical conversation (keyed by session/prefix fingerprint) to the first healthy non-shedding backend so upstream prompt caches stay warm; if a backend hits a rate limit, cooldown, or pre-stream error while `StreamPhase::Pending`, `PooledBackend` records the cooldown and transparently retries the next healthy backend before forwarding any `CanonicalEvent` to the caller (never duplicating concurrent speculative requests on flat-rate subscriptions, and never attempting failover once streaming has begun).
   - Acceptance: Unit and real-socket integration tests prove: (a) `fill-first` pins repeated turns to backend A until it hits cooldown or `>= 90%` utilization (with `89.9%` staying eligible), (b) pre-stream error/429 on A fails over cleanly to B with `200 OK`, (c) mid-stream failure after first text delta does NOT retry/corrupt stream, and (d) when all backends are exhausted, a clear `429`/`503` error is returned without panicking.

3. **R3 — Prefix-matched warm delta sessions on ACP & persistent `ClaudeCliBackend` (`ROUT-03`)**: A pure rolling prefix-hash delta matcher (SHA-256 over canonical UTF-8 bytes of `(system, model, tools_sig, output_format, messages[0..k])`) enables multi-turn session reuse on BOTH `AcpBackend` (sending only the appended delta prompt onto an existing ACP `sessionId`) AND a persistent `ClaudeCliBackend` worker (`claude -p --input-format stream-json --output-format stream-json --include-partial-messages --verbose --setting-sources "" --no-session-persistence --tools "" --disable-slash-commands`), automatically resetting to a fresh session whenever a caller edits, forks, compacts, or truncates prior turns (or when `--json-schema` / per-request `--mcp-config` requires a fresh spawn).
   - Current: `AcpBackend` opens a new `session/new` per HTTP request and flattens full history; `ClaudeCliBackend` spawns a brand-new `claude -p` process per HTTP request.
   - Target: Consecutive turns extending the exact previous conversation prefix hit the warm session cache and transmit only the new delta turn (`O(delta)` instead of `O(n)` history replay), while empty/single-message requests, modified earlier turns, changed system prompts/tools, or expired TTLs cleanly allocate a fresh session without leaking prior context across callers.
   - Acceptance: Unit tests verify canonical UTF-8 prefix matching, delta extraction, edit/truncation/fork/system-change invalidation, and LRU/TTL eviction; fake-process tests verify persistent `ClaudeCliBackend` reuses one child PID across 2 turns and respawns cleanly on prefix mismatch or process exit; live verification confirms 2-turn secret-word recall (`COBALT`) on warm sessions for `claude`, `copilot`, and `agy`.

4. **R4 — Bundled VS Code `vscode.lm` bridge extension (`ROUT-04`)**: Ship a minimal, zero-dependency (runtime Node stdlib + VS Code API) extension under `extensions/subrun-lm-bridge/` that binds strictly to `127.0.0.1` with constant-time bearer-token authentication, exposes `GET /v1/models` and `POST /v1/chat/completions` (streaming SSE + non-streaming JSON + `tools`/`tool_calls`) backed by `vscode.lm.selectChatModels()` and `model.sendRequest()`, and wire bearer-token support (`--vscode-lm-token` / config `token`) into `VscodeLmBackend`.
   - Current: `VscodeLmBackend` connects unauthenticated to `http://127.0.0.1:4000/v1/chat/completions`, and no bundled VS Code extension exists in the repo.
   - Target: `extensions/subrun-lm-bridge/` contains `package.json`, `extension.js` (or compiled JS with clean modular `server.js` testable under `node --test` using a fake `vscode.lm` provider!), `README.md` with install instructions (`code --install-extension` / dev host), loopback-only binding (`127.0.0.1`), `401 Unauthorized` on missing/wrong bearer token, and end-to-end integration test driving Rust `VscodeLmBackend` against the real Node HTTP server in `extensions/subrun-lm-bridge/server.js`.
   - Acceptance: `node --test` in `extensions/subrun-lm-bridge/` passes (auth `401`/`200`, `/v1/models`, streaming + non-streaming `/v1/chat/completions`, `LanguageModelToolCallPart` -> OpenAI `tool_calls`), AND a Rust integration test starts `extensions/subrun-lm-bridge/server.js` (with mock `vscode.lm`) and verifies `VscodeLmBackend` + `PooledBackend` round-trip over real loopback HTTP.

5. **R5 — End-to-end Phase 3 verification (`scripts/smoke_phase3.sh`)**: Reproducible smoke script verifying `cargo test`, `cargo clippy --all-targets -- -D warnings`, `extensions/subrun-lm-bridge` Node tests, live multi-turn warm-session recall across `claude`/`copilot`/`agy`, live pre-stream failover from an unavailable primary to a live secondary, and `--config`/`--pool` alias routing.
   - Current: Only `scripts/smoke_phase1.sh` and `scripts/smoke_phase2.sh` exist.
   - Target: `scripts/smoke_phase3.sh` runs all automated checks plus live macOS pool/failover/warm-session checks against real subscriptions and exits 0 cleanly.
   - Acceptance: `./scripts/smoke_phase3.sh` exits 0 on this Mac with all automated Rust + Node tests and live multi-backend checks passing.

## Boundaries

**In scope:**
- JSON config loader (`src/config.rs`), `--config` and `--pool` CLI flags, and model aliasing (`ROUT-01`)
- `PooledBackend` (`src/backend/pool.rs`) with `fill-first` session-sticky affinity, rolling `5h`/`7d` quota windows (90% threshold), rate-limit cooldowns, and pre-stream failover (`ROUT-02`)
- Pure SHA-256 rolling prefix-hash delta session matcher (`src/session.rs`) integrated into `AcpBackend` and persistent `ClaudeCliBackend` (`--input-format stream-json`) (`ROUT-03`)
- Bundled loopback VS Code extension (`extensions/subrun-lm-bridge/`) + bearer token support in `VscodeLmBackend` + Rust-to-Node contract tests (`ROUT-04`)
- Reproducible `scripts/smoke_phase3.sh` live verification

**Out of scope:**
- Qubes OS `ProxyVM`, `qrexec`/`vsock` transport, and TLS pinning diagnostics — Phase 4
- Speculative parallel TTFT hedging (sending duplicate requests simultaneously to 2 subscriptions) — explicitly rejected because it doubles flat-rate quota burn
- OpenAI `/v1/responses`, Gemini `streamGenerateContent`, cryptographic reasoning-signature vault, Ollama hybrid escalation — v2 backlog
- Publishing `subrun-lm-bridge` to the public VS Code Marketplace — local/dev install only in Phase 3
- Windows host support — permanently excluded

## Constraints

- **Zero New Cargo Crates & Zero `unsafe`**: Reuse `serde_json` (for JSON config) and our existing pure-Rust SHA-256 helper (from `src/hooks.rs` / shared `src/crypto.rs`) so `Cargo.toml` stays lean and `cargo clippy --all-targets -- -D warnings` stays clean.
- **Zero Speculative Double-Burn**: `PooledBackend` MUST NEVER fire duplicate concurrent requests for the same turn across multiple subscriptions; failover is strictly sequential and pre-stream only.
- **Loopback-Only Extension Surface**: `extensions/subrun-lm-bridge/` MUST bind strictly to `127.0.0.1` and require a bearer token on every `/v1/*` request.
- **Backward Compatibility**: All 62 existing Phase 1–2 tests, `--backend <single>` CLI usage, and `scripts/smoke_phase1.sh`/`smoke_phase2.sh` continue passing unchanged.

## Acceptance Criteria

- [ ] `cargo test` and `cargo clippy --all-targets -- -D warnings` pass with 0 warnings and 0 failures
- [ ] `--config` JSON loader and `--pool claude,copilot,agy` resolve exact and prefix model aliases and reject invalid configs fail-closed
- [ ] `PooledBackend` keeps active sessions sticky (`fill-first`), sheds load at `>= 90%` (`used * 100 >= limit * 90`, keeping `89.9%` eligible), and fails over cleanly on pre-stream `429`/spawn errors before any SSE chunk flushes
- [ ] Rolling prefix-hash delta matcher reuses warm `AcpBackend` sessions and persistent `ClaudeCliBackend` (`--input-format stream-json`) workers across consecutive turns, and resets cleanly on edited/truncated/forked history or changed system/tool schemas
- [ ] `extensions/subrun-lm-bridge/` passes `node --test` (loopback bind, `401` without token, `/v1/models`, streaming + non-streaming `/v1/chat/completions`, `tool_calls`) and passes a Rust `VscodeLmBackend` live-socket integration test
- [ ] `./scripts/smoke_phase3.sh` exits 0 on this Mac proving live 2-turn warm recall (`COBALT`), live pre-stream failover, and model aliasing
- [ ] **MUST NOT:** `PooledBackend` MUST NOT fire concurrent speculative duplicate generations across subscriptions for a single caller request
- [ ] **MUST NOT:** `PooledBackend` MUST NOT fail over or retry after the first SSE chunk/event has been flushed to the HTTP caller
- [ ] **MUST NOT:** `extensions/subrun-lm-bridge/` MUST NOT bind to `0.0.0.0` or accept unauthenticated `/v1/*` requests

## Edge Coverage

**Coverage:** 7/7 applicable edges resolved · 0 unresolved

| Category | Requirement | Status | Resolution / Reason |
|----------|-------------|--------|---------------------|
| Invalid / cyclic / unknown backend in config or `--pool` | R1 | ✅ covered | Config parser validates all pool members and alias targets at startup, returning typed `ConfigError` |
| Quota threshold boundary (`89.9%` vs `90.0%` vs `100%`) | R2 | ✅ covered | Exact integer math `used * 100 >= limit * 90`; unit tests check `89/100` (eligible), `90/100` (shed), `100/100` (shed), and `limit == 0` (unlimited) |
| Floating-point rounding / window expiry precision | R2 | ✅ covered | Integer token/request counters in fixed-duration sliding buckets (no float accumulation); expired buckets evicted deterministically using injectable clock |
| Empty / single-message / edited / forked history in prefix matcher | R3 | ✅ covered | Empty/single message starts fresh session; mutated earlier turn, changed system prompt, or changed tool schema misses prefix hash and allocates a new session cleanly |
| Canonical UTF-8 byte equality for prefix hashing | R3 | ✅ covered | SHA-256 hashes canonical JSON/UTF-8 bytes of `(system, model, tools, output_format, messages[0..k])`; unit tests include multi-byte UTF-8 and whitespace sensitivity |
| Extension auth & non-loopback bind rejection | R4 | ✅ covered | Server rejects non-loopback host config and returns `401` on missing/wrong bearer token (constant-time `crypto.timingSafeEqual`) |
| All backends in cooldown / rate-limited simultaneously | R2, R5 | 🧪 backstop | Returns explicit `BackendError::RateLimited` -> HTTP `429 Too Many Requests` with `Retry-After` header rather than spinning or panicking |

## Prohibitions (must-NOT)

**Coverage:** 3/3 applicable prohibitions resolved · 0 unresolved

| Prohibition (must-NOT statement) | Requirement | Status | Verification / Reason |
|----------------------------------|-------------|--------|------------------------|
| MUST NOT fire concurrent speculative duplicate requests across subscriptions for a single turn | R2 | resolved | verification: `test` (unit test with call-counting mock backends asserting backend B receives 0 calls when backend A succeeds) |
| MUST NOT retry/fail over to another backend after the first SSE chunk/event has been flushed | R2 | resolved | verification: `test` (unit + integration test injecting mid-stream error after first `TextDelta` on backend A and asserting backend B receives 0 calls) |
| MUST NOT bind `extensions/subrun-lm-bridge` to non-loopback interfaces or serve `/v1/*` without valid bearer auth | R4 | resolved | verification: `test` (`node --test` asserting non-loopback host throws and missing/wrong `Authorization` returns `401`) |

## Ambiguity Report

| Dimension           | Score | Min  | Status | Notes                                                            |
|---------------------|-------|------|--------|------------------------------------------------------------------|
| Goal Clarity        | 0.91  | 0.75 | ✓      | Config/pool, quota failover, dual warm sessions, VS Code bridge  |
| Boundary Clarity    | 0.92  | 0.70 | ✓      | Qubes, speculative hedging, v2 endpoints, Marketplace excluded   |
| Constraint Clarity  | 0.86  | 0.65 | ✓      | Zero new crates, zero `unsafe`, loopback auth, backward compat   |
| Acceptance Criteria | 0.84  | 0.70 | ✓      | 9 pass/fail checkboxes including 3 negative must-NOT criteria    |
| **Ambiguity**       | **0.12** | ≤0.20 | ✓   | `1.0 - (0.35*0.91 + 0.25*0.92 + 0.20*0.86 + 0.20*0.84) = 0.112`  |

Status: ✓ = met minimum, ⚠ = below minimum (planner treats as assumption)

## Interview Log

| Round | Perspective     | Question summary | Decision locked |
|-------|-----------------|------------------|-----------------|
| 1     | Researcher      | VS Code currently lacks Copilot Chat / proxy extension — bundle our own `vscode.lm` extension, client-only, or defer? | Ship minimal bundled `extensions/subrun-lm-bridge/` using official `vscode.lm` API + automated contract tests (live-ready when Copilot Chat enabled) |
| 1     | Simplifier      | How to configure pooling, aliases, and quotas? | JSON config file (`--config` / `~/.config/subrun/config.json`, zero new crates) + CLI shorthand (`--pool claude,copilot,agy`) with `fill-first` session-sticky routing and pre-stream 429 failover |
| 1     | Boundary Keeper | Warm prefix-matched sessions on ACP only or both ACP and persistent `ClaudeCliBackend`? | Both `AcpBackend` (reusing `sessionId`) AND persistent `ClaudeCliBackend` (`--input-format stream-json`), resetting cleanly on history edit/truncation |

---

*Phase: 03-multi-subscription-pooling-warm-sessions-vs-code-bridge*
*Spec created: 2026-12-29*
*Next step: `03-CONTEXT.md` -> `/gsd-plan-phase 3`*
