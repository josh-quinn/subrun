---
phase: 03-multi-subscription-pooling-warm-sessions-vs-code-bridge
verified: 2026-12-29T22:40:27.138Z
status: human_needed
score: 7/8 must-haves verified
covered_files:
  - .planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-01-PLAN.md
  - .planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-01-SUMMARY.md
  - .planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-02-PLAN.md
  - .planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-02-SUMMARY.md
  - .planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-03-PLAN.md
  - .planning/phases/03-multi-subscription-pooling-warm-sessions-vs-code-bridge/03-03-SUMMARY.md
  - config.example.json
  - extensions/subrun-lm-bridge/README.md
  - extensions/subrun-lm-bridge/extension.js
  - extensions/subrun-lm-bridge/package.json
  - extensions/subrun-lm-bridge/server.js
  - scripts/smoke_phase3.sh
  - src/backend/acp.rs
  - src/backend/claude_cli.rs
  - src/backend/mod.rs
  - src/backend/pool.rs
  - src/backend/vscode_lm.rs
  - src/config.rs
  - src/container.rs
  - src/domain.rs
  - src/hash.rs
  - src/hooks.rs
  - src/launcher.rs
  - src/lib.rs
  - src/main.rs
  - src/proxy/router.rs
  - src/session.rs
covered_digest: "v5:sha256:b115bfe32413f407154d8d6bb746f47023338adb38f45f3ca849e1db4d7cf2d9"
behavior_unverified: 0
overrides_applied: 0
human_verification:
  - test: "Install or launch `extensions/subrun-lm-bridge/` in a real VS Code host with GitHub Copilot Chat enabled, run `Subrun LM Bridge: Start` and `Copy Bearer Token`, then run `subrun exec --backend vscode-lm --vscode-lm-token <tok>` (including a tool-calling turn and mid-stream disconnect)."
    expected: "Bridge binds `127.0.0.1`, serves live `vscode.lm.selectChatModels()` responses, maps `LanguageModelToolCallPart` to OpenAI `tool_calls`, persists the generated token in `SecretStorage` across reloads, and cancels upstream requests on client disconnect."
    why_human: "`node --test` (6/6) and `tests/vscode_lm_contract.rs` (2/2) test `server.js` against a mock `vscode.lm`; `extension.js` has not been activated inside a live VS Code host."
---

# Phase 3: Multi-Subscription Pooling, Warm Sessions & VS Code Bridge — Verification Report

**Phase Goal:** Users can pool `claude`, `copilot`, `agy`, and VS Code `vscode.lm` behind one local endpoint with model aliasing, low-latency warm session reuse, and automatic pre-stream failover when a subscription hits rate limits.
**Verified:** 2026-12-29T22:40:27.138Z
**Status:** human_needed
**Re-verification:** No — initial verification

## Goal Achievement

### Observable Truths

| # | Truth | Status | Evidence |
|---|-------|--------|----------|
| 1 | JSON config (`--config`, auto `~/.config/subrun/config.json`) and `--pool` resolve exact and longest trailing-`*` prefix model aliases with fail-closed validation across `exec`, `serve`, and `container` (`ROUT-01`) | ✓ VERIFIED | `src/config.rs` (381 lines, `deny_unknown_fields`, cycle/wildcard/duplicate checks), `config.example.json`, `src/launcher.rs` (`build_configured_backend`), `src/main.rs`; verified fresh by `pool_tests` (8/8) and `core_tests` (`cli_exposes_config_and_pool_and_build_configured_backend_enforces_precedence`). |
| 2 | `PooledBackend` implements session-sticky `fill-first` routing, integer-safe rolling `5h`/`7d` quota load shedding (`u128 used * 100 >= limit * 90`), rate-limit cooldowns, and HTTP `429` + `Retry-After` when exhausted (`ROUT-02`) | ✓ VERIFIED | `src/backend/pool.rs` (812 lines), `src/proxy/router.rs` (`backend_error_response` sets `429` + `Retry-After >= 1`); verified fresh by `pool_tests` (8/8) including `ManualClock` sliding-window expiry and real-socket `200`/`429` tests. |
| 3 | Prohibition #1 & #2: `PooledBackend` fires zero concurrent speculative duplicate requests and never fails over after the first `Ok(CanonicalEvent)` flushes | ✓ VERIFIED | Sequential candidate loop commits permanently on first `Ok(first_event)` in `src/backend/pool.rs:483-539`; verified fresh by `must_not_1_no_concurrent_speculative_requests_when_primary_succeeds` and `must_not_2_no_mid_stream_failover_after_first_text_delta`. |
| 4 | Shared pure-Rust SHA-256 (`src/hash.rs`) feeds canonical UTF-8 rolling prefix-hash delta matching (`src/session.rs`) with LRU/TTL bounds and exclusive `take_match` (`ROUT-03`) | ✓ VERIFIED | `src/hash.rs` (110 lines, re-exported by `src/hooks.rs`), `src/session.rs` (307 lines, length-prefixed UTF-8 + `BTreeMap` JSON key sorting); verified fresh by `session_tests` (10/10) and `hooks_tests` (5/5). |
| 5 | `AcpBackend` reuses warm `sessionId`s and persistent `ClaudeCliBackend` (`--input-format stream-json`) reuses child PIDs across extending turns, resetting on edit/exit and falling back cleanly for `--json-schema`/`--mcp-config` (`ROUT-03`) | ✓ VERIFIED | `src/backend/acp.rs` (`clear_worker`, pre-flush retry), `src/backend/claude_cli.rs` (`WarmClaudeProcess`, `can_use_warm_stream_json`, `classify_rate_limit` no-retry on 429); verified fresh by fake-process tests in `session_tests` (10/10). Live 2-turn `COBALT` recall on `claude`/`copilot`/`agy` recorded in `03-03-SUMMARY.md` (not re-run here). |
| 6 | Prohibition #3: `extensions/subrun-lm-bridge/server.js` refuses non-`127.0.0.1` hosts and blank tokens synchronously, enforces SHA-256 + `crypto.timingSafeEqual` bearer auth on every `/v1/*` route, with zero `node_modules` | ✓ VERIFIED | `extensions/subrun-lm-bridge/server.js` (635 lines), `package.json` (zero `dependencies`/`devDependencies`); `node --test` passed fresh (6/6 in 148.7ms) and `NO_NODE_MODULES` confirmed. |
| 7 | Rust `VscodeLmBackend` attaches bearer auth (CLI > `SUBRUN_VSCODE_LM_TOKEN` > config) and passes live loopback Rust-to-Node contract tests (`401`, streaming text + `tool_calls`, `PooledBackend` failover) (`ROUT-04`) | ✓ VERIFIED | `src/backend/vscode_lm.rs`, `src/launcher.rs` (`resolve_vscode_lm_token`), `tests/vscode_lm_contract.rs` (2/2 passed fresh) and `core_tests` (`vscode_lm_token_cli_help_precedence_and_backend_wiring`). |
| 8 | `extensions/subrun-lm-bridge/extension.js` activates cleanly inside a real VS Code host against live GitHub Copilot Chat `vscode.lm` (`ROUT-04`) | ? UNCERTAIN | `extension.js` (137 lines) wires `vscode.lm` and `context.secrets`, but only mock-`vscode.lm` tests ran against `server.js`; no live VS Code host with Copilot Chat was tested. See Human Verification Required. |

**Score:** 7/8 truths verified (0 present, behavior-unverified)

### Required Artifacts

| Artifact | Expected | Status | Details |
|----------|----------|--------|---------|
| `src/config.rs` | JSON config loader, validator, alias resolver, `--pool` parser | ✓ VERIFIED | 381 lines; zero `unsafe`, zero new Cargo deps |
| `config.example.json` | Documented example config schema | ✓ VERIFIED | 41 lines covering `pool`, `quotas`, `aliases`, `vscode_lm` |
| `src/backend/pool.rs` | `PooledBackend<B>`, rolling `5h`/`7d` windows, stickiness, failover | ✓ VERIFIED | 812 lines; 3 inline unit tests + 8 `pool_tests` pass |
| `src/hash.rs` | Shared pure-Rust FIPS 180-4 SHA-256 | ✓ VERIFIED | 110 lines; re-exported in `src/hooks.rs` |
| `src/session.rs` | Rolling prefix-hash delta cache (`SessionCache<V>`) | ✓ VERIFIED | 307 lines; monotonic `last_used_seq` tie-breaker |
| `extensions/subrun-lm-bridge/{package.json,server.js,extension.js,README.md}` | Zero-dep loopback VS Code bridge extension | ✓ VERIFIED | No `node_modules`; `node --test` 6/6 pass |
| `tests/vscode_lm_contract.rs` | Live Rust-to-Node loopback contract test | ✓ VERIFIED | 2/2 pass fresh in 0.06s |
| `scripts/smoke_phase3.sh` | Reproducible Phase 3 smoke runner | ✓ VERIFIED | Executable; `bash -n` exit 0; live results recorded in `03-03-SUMMARY.md` |

**Artifacts:** 8/8 verified

### Key Link Verification

| From | To | Via | Status | Details |
|------|----|-----|--------|---------|
| `src/config.rs` | `src/domain.rs` | `BackendId` serde kebab-case | ✓ WIRED | Used in `pool`, `quotas`, `aliases` |
| `src/backend/mod.rs` | `src/backend/pool.rs` | `AnyBackend::Pool(Box<PooledBackend<AnyBackend>>)` | ✓ WIRED | Delegates via `Box::pin(async move { ... })` |
| `src/proxy/router.rs` | `src/domain.rs` | `BackendError::RateLimited` -> `429` + `Retry-After` | ✓ WIRED | Applied to both OpenAI and Anthropic error paths |
| `src/backend/acp.rs` & `claude_cli.rs` | `src/session.rs` | `SessionCache` `take_match`/`insert`/`clear` | ✓ WIRED | Warm delta reuse; skips caching XML tool-call turns to prevent divergence |
| `src/backend/vscode_lm.rs` | `extensions/subrun-lm-bridge/server.js` | `Authorization: Bearer <token>` over `127.0.0.1` | ⚠️ PARTIAL | Auth, `/v1/models`, streaming text & `tool_calls` wired; `server.js` ignores forwarded `response_format` and `max_tokens` and omits `usage` token counts |
| `src/backend/pool.rs` | `src/hash.rs` | `crate::hash::sha256` | ✓ WIRED | Direct import (cleaned up from `crate::hooks::sha256` re-export in convergence pass) |

**Wiring:** 5/6 fully wired, 1/6 partial (`response_format`/`max_tokens`/`usage` on `vscode-lm` bridge)

### Data-Flow Trace (Level 4)

| Artifact | Data Variable | Source | Produces Real Data | Status |
|----------|---------------|--------|--------------------|--------|
| `src/backend/pool.rs` | `usage` tokens | `CanonicalEvent::Usage` on `first_event` & relay loop | Yes (for `claude`/`acp`; `0` on `vscode-lm` bridge) | ✓ FLOWING |
| `src/session.rs` | `delta_start` | `compute_prefix_hashes(req)` matched against `SessionCache` | Yes | ✓ FLOWING |
| `extensions/subrun-lm-bridge/server.js` | `choices[0].delta.tool_calls` | `response.stream` `LanguageModelToolCallPart` | Yes (verified with mock `vscode.lm`) | ✓ FLOWING |

### Behavioral Spot-Checks

| Behavior | Command | Result | Status |
|----------|---------|--------|--------|
| Pool, session & VS Code contract tests | `cargo test` | `pool_tests` 8/8, `session_tests` 10/10, `vscode_lm_contract` 2/2, lib pool tests 3/3 pass | ✓ PASS |
| Node bridge tests & zero `node_modules` | `node --test --test-timeout=15000 extensions/subrun-lm-bridge/test/server.test.mjs` | 6/6 pass (148.7ms), `NO_NODE_MODULES` | ✓ PASS |
| Clippy strict lint | `cargo clippy --all-targets -- -D warnings` | exit 0, 0 warnings | ✓ PASS |
| Live VS Code Copilot Chat extension activation | Requires VS Code desktop host + Copilot Chat | Not available in headless CLI audit | ? SKIP |

## Requirements Coverage

| Requirement | Status | Blocking Issue |
|-------------|--------|----------------|
| ROUT-01: Model aliasing & JSON config / `--pool` | ✓ SATISFIED | — |
| ROUT-02: Sticky `fill-first`, rolling `5h`/`7d` quotas, pre-stream failover | ✓ SATISFIED | — |
| ROUT-03: Warm delta sessions on ACP & persistent `ClaudeCliBackend` | ✓ SATISFIED | — |
| ROUT-04: Bundled `vscode.lm` bridge + live contract tests | ? NEEDS HUMAN | `server.js` + `VscodeLmBackend` pass automated/contract tests, but `extension.js` has not been activated inside a real VS Code host with Copilot Chat |

**Coverage:** 3/4 requirements fully satisfied, 1/4 awaiting human VS Code host verification (`ROUT-04`)

## Anti-Patterns Found

No blockers (`0` blockers, `0` `unsafe`, `0` debt markers, `0` integration warnings). Resolved in polish pass (`68844e1`):
- `extensions/subrun-lm-bridge/server.js` now forwards `response_format` guidance, `max_tokens` (`options.modelOptions.max_tokens`), and `usage` token counts (`model.countTokens` with char-ratio fallback) in both SSE and JSON.
- `src/backend/pool.rs` calls `crate::hash::sha256` directly and includes `model`, `tools`, and `output_format` in `sticky_key_for_request`.
- `src/backend/vscode_lm.rs` guards duplicate `Done` on trailing `data: [DONE]` in `OpenAiSseParser::parse_line` and enforces loopback-only `vscode_lm.url` alongside `src/config.rs`.
- `04-03-SUMMARY.md` noted one prior hang in `node --test`; mitigated in `scripts/smoke_phase4.sh` via `--test-timeout=15000` (not reproduced here).

## Human Verification Required

### 1. Activate `extensions/subrun-lm-bridge/` in a live VS Code Copilot Chat host (~5 min — Check 3.1, `ROUT-04`)
**Why human:** No live VS Code + GitHub Copilot Chat host is available in headless verification.
**Steps:**
1. Launch a VS Code Extension Development Host with the bundled bridge:
   ```bash
   cd /Users/joshquinn/development/repos/subrun
   code --extensionDevelopmentPath="$PWD/extensions/subrun-lm-bridge"
   ```
2. In the **new** `[Extension Development Host]` VS Code window, press **`Cmd + Shift + P`**, type `Subrun LM Bridge: Start`, press **Enter**.
3. Press **`Cmd + Shift + P`**, type `Subrun LM Bridge: Copy Bearer Token`, press **Enter**.
4. Back in Terminal, paste your token into `SUBRUN_VSCODE_LM_TOKEN` and run streaming + tool-calling tests:
   ```bash
   cd /Users/joshquinn/development/repos/subrun
   read -rs 'SUBRUN_VSCODE_LM_TOKEN?Paste token now and press Enter: '; echo " (len=${#SUBRUN_VSCODE_LM_TOKEN})"
   export SUBRUN_VSCODE_LM_TOKEN
   ./target/debug/subrun exec --backend vscode-lm -- python3 fixtures/hostile_openai.py --stream
   ./target/debug/subrun exec --backend vscode-lm -- python3 fixtures/tool_openai.py --stream
   ```
5. Test reload persistence: in `[Extension Development Host]`, press **`Cmd + Shift + P`** -> `Developer: Reload Window` -> run `Subrun LM Bridge: Start` -> re-run `hostile_openai.py --stream` WITHOUT copying a new token.
**Pass condition:** `hostile_openai.py --stream` prints a reply, `tool_openai.py --stream` prints `OK tool_openai.py ... answer=...42...`, and the same `SecretStorage` token still works after reloading VS Code.

## Gaps Summary

**No blocking code gaps found.** All automated Rust and Node checks, fail-closed config validation, quota math, dual warm-session caches, and contract tests pass. Overall status is `human_needed` pending live VS Code Copilot Chat host activation (`ROUT-04`).

## Verification Metadata

**Verification approach:** Goal-backward (ROADMAP SCs + `03-01..03-PLAN.md` `must_haves` + `03-SPEC.md` prohibitions)
**Must-haves source:** `ROADMAP.md` + `03-01..03-PLAN.md` frontmatter
**Automated checks:** `cargo test` (111/111), `node --test` (8/8), `cargo clippy --all-targets -- -D warnings` (pass)
**Human checks required:** 1 (live VS Code Copilot Chat host)

---
*Verified: 2026-12-29T22:40:27.138Z*
*Verifier: gsd-verifier + gsd-integration-checker (subagent)*
