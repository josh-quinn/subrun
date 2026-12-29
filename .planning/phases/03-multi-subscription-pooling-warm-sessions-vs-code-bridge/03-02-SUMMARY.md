---
phase: 03-multi-subscription-pooling-warm-sessions-vs-code-bridge
plan: 02
wave: 2
status: complete
branch: phase-3/wave-2
base_commit: fb7480f
commits:
  - 34cc888 feat(session): extract shared sha256 and add rolling prefix-hash delta cache
  - d690ae3 feat(acp): reuse warm delta sessions with crash clear and pre-flush retry
  - e769a04 feat(claude): add persistent stream-json warm worker with delta reuse and fallbacks
requirements:
  - ROUT-03
---

# Plan 03-02 Summary — Shared SHA-256, Rolling Prefix-Hash Delta Cache & Warm Sessions

Extracted shared pure-Rust FIPS 180-4 SHA-256 into `src/hash.rs` (re-exported by `src/hooks.rs`), implemented the pure canonical UTF-8 rolling prefix-hash delta session cache (`src/session.rs`, `D-03`), and wired warm delta session reuse into both `AcpBackend` and persistent `ClaudeCliBackend` (`--input-format stream-json`, `D-04`, `ROUT-03`) with fake-process PID and `sessionId` reuse tests.

## Delivered

- **Shared SHA-256 (`src/hash.rs`, `src/hooks.rs`, `src/lib.rs`)**:
  - Moved `SHA256_K`, `SHA256_H0`, `compress_sha256_block`, and `sha256` from `src/hooks.rs` into `src/hash.rs` and added `sha256_hex`.
  - Re-exported `pub use crate::hash::sha256;` from `src/hooks.rs` so `tests/hooks_tests.rs` and `src/backend/pool.rs` remain unchanged.
  - Exported `pub mod hash;` and `pub mod session;` from `src/lib.rs`.
- **Rolling Prefix-Hash Delta Cache (`src/session.rs`)**:
  - Implemented `PrefixHasher` with 8-byte little-endian length prefixing over raw UTF-8 bytes and recursive `BTreeMap` JSON key canonicalization.
  - Implemented `compute_header_hash` (`subrun-session-v1`, `model`, `system`, effective `tools`, `tool_choice`, `output_format`), `compute_prefix_hashes`, and `compute_post_turn_hash` (advancing by synthetic assistant message when non-empty, or retaining `(req.messages.len(), last_hash)` when empty).
  - Implemented `SessionCache<V>` with `DEFAULT_SESSION_CACHE_CAPACITY = 16`, `DEFAULT_SESSION_TTL = 3600s`, deterministic LRU tie-breaking via monotonic `last_used_seq`, TTL expiry (`now >= expires_at`), and exclusive `take_match` (`swap_remove`) preventing concurrent or forked callers from sharing a session.
  - Implemented `render_delta_prompt` delegating directly to `crate::backend::render_prompt_with_system` with `include_system = false` to guarantee identical formatting without duplicating message-rendering code.
- **Warm ACP Sessions (`src/backend/acp.rs`)**:
  - Changed `AcpCommand` to carry `req: CanonicalRequest` and `tool_bridge: ToolBridgeMode`.
  - Held `SessionCache<String>` inside `actor_loop`, clearing cached `sessionId`s via `clear_worker` whenever the child dies, respawns, cancels an MCP turn, or fails.
  - Reused warm `sessionId`s for plain text/JSON and XML tool turns (never MCP turns with ephemeral per-turn URLs), sending only `render_delta_prompt` on cache hits, capturing only post-XML `TextDelta` text, and retrying once pre-flush with a fresh `session/new` and full prompt on stale-session errors.
- **Persistent Claude CLI Warm Worker (`src/backend/claude_cli.rs`)**:
  - Added `build_claude_stream_json_args` emitting `-p --input-format stream-json --output-format stream-json --include-partial-messages --verbose --setting-sources "" --no-session-persistence --tools "" --disable-slash-commands --permission-mode dontAsk` plus optional `--system-prompt`.
  - Added lazy `Arc<tokio::sync::Mutex<Option<WarmClaudeSlot>>>` with a 1-entry `SessionCache<()>` and `kill_on_drop(true)` child management, replacing `#[derive(Debug)]` with manual `impl fmt::Debug`.
  - Reused one child PID across extending turns (writing NDJSON `user` delta frames), killed and respawned on prefix mismatch or child exit, passed rate-limit/429 errors straight through (`classify_rate_limit`) without spawning a second `claude` process, mirrored XML `finish()` and `EndTurn -> ToolUse` promotion on `parser.saw_result()`, and fell back cleanly to per-request spawn for `OutputFormat::JsonSchema` and non-XML tool turns (`--json-schema` / `--mcp-config`).
- **Tests (`tests/session_tests.rs`)**:
  - Added 10 tests: 5 unit tests (FIPS 180-4 SHA-256 + `hooks` re-export, extending prefix match + delta render, empty/single/edit/truncation/fork/header invalidation, UTF-8/whitespace sensitivity + JSON key canonicalization, LRU + TTL eviction), 2 fake-ACP integration tests (warm `sessionId` reuse/reset, external kill cache clear + pre-flush JSON-RPC error retry), and 3 `ClaudeCliBackend` tests (`build_claude_stream_json_args`, PID reuse/mismatch respawn, external kill respawn + 429 no-retry passthrough + `--json-schema`/`--mcp-config` per-request fallback).

## Verification

- `cargo test`: **84 passed, 0 failed** (3 lib unit + 18 `bridge_tests` + 5 `container_tests` + 21 `core_tests` + 5 `hooks_tests` + 8 `pool_tests` + 9 `proxy_integration` + 10 `session_tests` + 5 `sni_tests` + 0 doc-tests; 74 prior + 10 new Wave 2 tests).
- `cargo clippy --all-targets -- -D warnings`: exit 0, zero warnings.
- `git diff --exit-code Cargo.toml`: exit 0 (zero new Cargo dependencies).
- `grep -c "unsafe " src/hash.rs src/session.rs src/backend/acp.rs src/backend/claude_cli.rs`: `0` in every file.

## Deviations & Notes

- Skipped caching post-turn session state in both `AcpBackend` and `ClaudeCliBackend` when `xml_parser.emitted_tool_calls() > 0`. Because XML `<tool_call>` tags are stripped from `assistant_text`, an empty `assistant_text` would otherwise record `(req.messages.len(), last_hash)` and risk reusing a warm session whose server transcript diverges from a caller's subsequent tool-call history. `compute_post_turn_hash` itself still implements the exact `(req.messages.len(), last_hash)` behavior for empty `assistant_text`.
- `render_delta_prompt` reuses `crate::backend::render_prompt_with_system` with a synthetic systemless `CanonicalRequest` rather than duplicating message formatting or modifying `src/backend/mod.rs`.
- `SessionCache` tracks a monotonic `last_used_seq` tie-breaker alongside `last_used: Instant` so LRU eviction stays deterministic even when multiple entries share the same `Instant`.
- Verification commands were run in the exclusive worktree `/Users/joshquinn/development/repos/.subrun-p3-w2` instead of `/Users/joshquinn/development/repos/subrun`.
