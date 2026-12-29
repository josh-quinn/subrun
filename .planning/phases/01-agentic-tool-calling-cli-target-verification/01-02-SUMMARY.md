---
phase: 01-agentic-tool-calling-cli-target-verification
plan: 02
type: summary
wave: 2
branch: phase-1/wave-2
base_commit: 694425a
commits:
  - b399c1d
  - b5c2e2e
  - de3f428
requirements:
  - TOOL-01
  - TOOL-02
  - TOOL-03
status: complete
---

# Plan 01-02 Summary — Ephemeral MCP Interceptor, Backend Dual-Bridge Integration, and MITM Tool-Loop Tests

## Objective
Implement the ephemeral localhost Streamable-HTTP MCP interceptor (`src/bridge/mcp.rs`), wire `--tool-bridge auto|mcp|xml` across `main.rs`, `launcher.rs`, `ClaudeCliBackend`, `AcpBackend`, and `VscodeLmBackend`, enforce host-tool denial and dummy/ephemeral token isolation, normalize structured JSON outputs in `src/proxy/router.rs`, and verify 2-turn tool loops and auto-fallback via automated tests.

## Tasks Completed

### Task 1 — `b399c1d`
`feat(bridge): add ephemeral localhost Streamable-HTTP MCP interceptor`
- Exported `pub mod mcp;` from `src/bridge/mod.rs` and implemented `src/bridge/mcp.rs` using existing `axum`, `tokio`, `serde_json`, `uuid`, and `tempfile` crates.
- Implemented `McpBridge::start` binding `127.0.0.1:0`, serving `POST /mcp`, enforcing per-session `Authorization: Bearer subrun-mcp-<uuid>` via constant-time byte comparison (`401 Unauthorized` on missing or wrong auth with zero captured calls).
- Handled JSON-RPC 2.0 `initialize` (echoing `protocolVersion` in `["2024-11-05", "2025-03-26", "2025-06-18"]`, defaulting to `"2025-03-26"`), `notifications/*` (`202 Accepted`), `ping`, `tools/list`, and non-executing `tools/call` capture with unknown-tool and non-object-argument `-32602` validation, omitted/`null` arguments defaulted to `{}`, arrival-order batching via `capture_grace`, held responses released cleanly on drop/shutdown, and `take_captured(&self) -> Vec<ToolCall>` (no duplicate `drain_captured` alias).
- Added `claude_mcp_config_json`, `write_claude_mcp_config` (storing `TempDir` on `McpBridge` with `0o600` permissions on Unix and automatic removal on drop), and `acp_mcp_server_entry`.
- Added 4 tests in `tests/bridge_tests.rs`.

### Task 2 — `b5c2e2e`
`feat(backends): wire --tool-bridge, MCP/XML bridges, host-tool denial, and auto fallback`
- Added `--tool-bridge auto|mcp|xml` (default `auto`) to `Exec` and `Serve` in `src/main.rs` and `src/launcher.rs`, threaded `tool_bridge` into `AnyBackend::new`, and printed `tool_bridge=<mode>` in `run_serve` output and `run_exec` tracing.
- Extended `src/backend/mod.rs` to render multi-turn `tool_calls` and `tool_result` entries in `render_prompt_with_system` (preserving the single plain-user fast path) and added shared `emit_tool_calls`, `build_mcp_tool_choice_prompt`, `append_section`, and `append_system_section` helpers.
- Updated `src/backend/claude_cli.rs` with `build_claude_args` (keeping `-p <prompt>` ahead of `--tools ""` and `--allowedTools`, preserving `--setting-sources ""`, `--tools ""`, `--disable-slash-commands`, `--permission-mode dontAsk`, omitting MCP flags when `effective_tools` is empty, passing one comma-joined `mcp__subrun_tools__*` `--allowedTools` argument when MCP is active, and passing `--json-schema` for `OutputFormat::JsonSchema`). Extended `ClaudeStreamParser` to emit `result.structured_output` (falling back to `assistant` `StructuredOutput` `tool_use.input`) once and normalize `stop_reason` to `EndTurn`. Wired MCP capture racing (`child.kill()` after `capture_grace`), XML stream piping (`XmlToolCallParser`), `JsonSchema` prompt-guidance fallback when native structured output yields no output or fails pre-flush, and `auto` MCP-to-XML pre-flush fallback.
- Updated `src/backend/acp.rs` with equals-form `--deny-tool=<kind>` for all 5 Copilot permission kinds (`shell`, `write`, `read`, `url`, `memory`), `--disable-builtin-mcps`, `--no-custom-instructions`, and `agy` `--sandbox --include-default-customizations=false` (never `--dangerously-skip-permissions`). Added `build_acp_session_new_params`, `is_allowed_mcp_permission` (rejecting free-text `title` and mismatched `mcp_server`), `AcpLineAction::PermissionRequest` parsed before generic `id` responses, `PromptBridge<'a>` enum (`None`, `Mcp`, `Xml`), MCP capture racing with `session/cancel` and graceful stdin-EOF shutdown, XML stream piping, and `auto` MCP-to-XML pre-flush fallback.
- Updated `src/backend/vscode_lm.rs` with `build_request_body` (forwarding `tools`, `tool_choice`, assistant `tool_calls`, `role: "tool"` with `tool_call_id`, and `response_format`, omitting `tools`/`tool_choice` when `effective_tools` is empty or explicit `Xml` mode is selected), `OpenAiSseParser` for streaming `delta.tool_calls`, non-streaming `tool_calls` parsing, explicit `Xml` piping, and kept the 2-argument `parse_openai_sse_line` wrapper for `tests/core_tests.rs`.
- Added 7 unit and fake-script tests in `tests/bridge_tests.rs`.

### Task 3 — `de3f428`
`feat(proxy): normalize structured JSON output streams and add Tier 1/2 tool-loop tests`
- Updated `src/proxy/router.rs` so `OutputFormat::JsonObject | OutputFormat::JsonSchema { .. }` normalize non-streaming `collected.text` via `normalize_json_output`, and streaming responses buffer `TextDelta` frames and flush through `normalize_json_output` on `Done`, channel EOF without `Done`, and prior to `ToolCallStart` while discarding buffered partial text on mid-stream `Err`. Left `OutputFormat::Text` streaming unbuffered.
- Extended `tests/proxy_integration.rs` with `ScriptedBackend` and 3 new integration tests covering Tier 1 HTTP and Tier 2 TLS MITM 2-turn parallel OpenAI and Anthropic tool loops (streaming and non-streaming, monotonic indices, Anthropic block ordering, zero leaked XML bridge tags), fence stripping for `json_object`/`json_schema`/`output_config.format`, EOF-without-`Done` flush, pre-`ToolCallStart` flush, and mid-stream error buffer discard while keeping all 3 v0.1 tests unchanged.

## Files Modified / Created
- `src/bridge/mod.rs`
- `src/bridge/mcp.rs` (new)
- `src/backend/mod.rs`
- `src/backend/claude_cli.rs`
- `src/backend/acp.rs`
- `src/backend/vscode_lm.rs`
- `src/proxy/router.rs`
- `src/launcher.rs`
- `src/main.rs`
- `tests/bridge_tests.rs`
- `tests/proxy_integration.rs`

## Constraints & Plan-Checker Notes Verified
- `McpBridge` exposes `take_captured(&self) -> Vec<ToolCall>` consistently (no duplicate `drain_captured` alias).
- `AcpConfig::copilot()` passes equals-form `--deny-tool=shell`, `--deny-tool=write`, `--deny-tool=read`, `--deny-tool=url`, `--deny-tool=memory`.
- Zero new dependencies: `git diff 694425a -- Cargo.toml Cargo.lock` exited 0 with empty output.
- Zero `unsafe` code: `! rg -n '\bunsafe\b' src/ tests/` exited 0.

## Verification Output
Executed in `/Users/joshquinn/development/repos/.subrun-p1-w2`:
- `cargo test`:
  - `src/lib.rs` unit tests: `0 passed; 0 failed`
  - `src/main.rs` unit tests: `0 passed; 0 failed`
  - `tests/bridge_tests.rs`: `17 passed; 0 failed; 0 ignored`
  - `tests/core_tests.rs`: `17 passed; 0 failed; 0 ignored`
  - `tests/proxy_integration.rs`: `6 passed; 0 failed; 0 ignored`
  - Total: **40 passed; 0 failed**
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.

## Deviations & Notes
- `AcpProcess::shutdown_gracefully` closes `stdin` and gives a 100 ms wait window on a background task after `session/cancel` so `kill_on_drop(true)` does not race `SIGKILL` ahead of delivering `session/cancel` to the ACP child process.
- `AcpBackend` groups `None` / `Mcp` / `Xml` into `enum PromptBridge<'a>` so mutually exclusive bridge states are unrepresentable and `run_prompt` stays under Clippy's argument-count lint.
- `tests/bridge_tests.rs` checks `std::env::vars()` against `claude_mcp_config_json()` instead of mutating process env via `unsafe std::env::set_var` (forbidden in Rust 2024 without `unsafe`).
- Work performed exclusively in `/Users/joshquinn/development/repos/.subrun-p1-w2` on branch `phase-1/wave-2`; `main` and `/Users/joshquinn/development/repos/subrun` were not modified.
