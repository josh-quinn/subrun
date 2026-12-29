---
phase: 01-agentic-tool-calling-cli-target-verification
verified: 2026-12-29T22:40:27.138Z
status: human_needed
score: 7/8 must-haves verified
covered_files:
  - .planning/phases/01-agentic-tool-calling-cli-target-verification/01-01-PLAN.md
  - .planning/phases/01-agentic-tool-calling-cli-target-verification/01-01-SUMMARY.md
  - .planning/phases/01-agentic-tool-calling-cli-target-verification/01-02-PLAN.md
  - .planning/phases/01-agentic-tool-calling-cli-target-verification/01-02-SUMMARY.md
  - .planning/phases/01-agentic-tool-calling-cli-target-verification/01-03-PLAN.md
  - .planning/phases/01-agentic-tool-calling-cli-target-verification/01-03-SUMMARY.md
  - fixtures/structured_json.py
  - fixtures/tool_anthropic.py
  - fixtures/tool_node.mjs
  - fixtures/tool_openai.py
  - scripts/smoke_phase1.sh
  - src/backend/acp.rs
  - src/backend/claude_cli.rs
  - src/backend/mod.rs
  - src/backend/vscode_lm.rs
  - src/bridge/mcp.rs
  - src/bridge/mod.rs
  - src/bridge/xml.rs
  - src/domain.rs
  - src/launcher.rs
  - src/lib.rs
  - src/main.rs
  - src/protocol/anthropic.rs
  - src/protocol/openai.rs
  - src/protocol/sse.rs
  - src/proxy/router.rs
covered_digest: "v5:sha256:5c6ef45d37fd05bb89886421d4dad1fd29d5aad3ca518834a660311592498e2d"
behavior_unverified: 0
overrides_applied: 0
human_verification:
  - test: "Install `simonw/llm` (`brew install llm` or `uv tool install llm`) and run `scripts/smoke_phase1.sh`."
    expected: "`llm -m gpt-4o \"Reply with OK.\"` exits 0 under `subrun exec` with non-empty output and zero real API keys."
    why_human: "`llm` is not installed on this macOS host (`command -v llm` returned missing during verification)."
  - test: "Install `charmbracelet/mods` (`brew install charmbracelet/tap/mods`) and run `scripts/smoke_phase1.sh`."
    expected: "`printf 'Reply with OK.\\n' | subrun exec --backend claude -- mods --raw` exits 0 with non-empty output."
    why_human: "`mods` is not installed on this macOS host (`command -v mods` returned missing during verification)."
  - test: "Install `sigoden/aichat` (`brew install aichat`) and run `scripts/smoke_phase1.sh`."
    expected: "`aichat \"Reply with OK.\"` exits 0 with temp config under `subrun exec` and non-empty output."
    why_human: "`aichat` is not installed on this macOS host (`command -v aichat` returned missing during verification)."
---

# Phase 1: Agentic Tool Calling & CLI Target Verification — Verification Report

**Phase Goal:** Unmodified agentic CLI tools can execute multi-turn tool-calling loops and structured JSON outputs over OpenAI and Anthropic APIs backed by `claude`, `copilot --acp`, or `agy acp`.
**Verified:** 2026-12-29T22:40:27.138Z
**Status:** human_needed
**Re-verification:** No — initial verification

## Goal Achievement

### Observable Truths

| # | Truth | Status | Evidence |
|---|-------|--------|----------|
| 1 | OpenAI `/v1/chat/completions` parses `tools`, `tool_choice`, `tool_calls`, `role: "tool"` and emits streaming SSE and non-streaming JSON `tool_calls` with `finish_reason: "tool_calls"` (`TOOL-01`) | ✓ VERIFIED | `src/protocol/openai.rs`, `src/protocol/sse.rs` (`CollectedResponse`); `core_tests` (`openai_parses_tools_choices_tool_messages_and_response_format`, `openai_stream_and_collected_response_encode_parallel_tool_calls`) and `proxy_integration` (`tier1_and_tier2_openai_two_turn_parallel_tool_loops_stream_and_json`) passed fresh. Prior live smoke on `claude`/`copilot`/`agy` recorded in `01-03-SUMMARY.md` (23/23 each; not re-executed here to avoid quota burn). |
| 2 | Anthropic `/v1/messages` parses `tools`, `tool_choice`, `tool_use`, `tool_result` and emits `content_block_start` -> `input_json_delta` -> `content_block_stop` SSE and JSON `tool_use` with `stop_reason: "tool_use"` (`TOOL-02`) | ✓ VERIFIED | `src/protocol/anthropic.rs` closes active blocks cleanly with no duplicate stop; `core_tests` (`anthropic_parses_tools_choices_tool_blocks_and_output_config`, `anthropic_stream_and_json_encode_parallel_tool_use_with_exact_ordering`) and `proxy_integration` (`tier1_and_tier2_anthropic_two_turn_tool_loops_stream_and_json`) passed fresh. |
| 3 | Structured JSON output requests (`response_format` / `output_config.format`) return valid JSON without corrupting SSE framing or leaking markdown fences (`TOOL-03`) | ✓ VERIFIED | `src/bridge/xml.rs` (`normalize_json_output`), `src/proxy/router.rs` (`normalize_json_event_stream` buffering on `Done`/EOF/pre-`ToolCallStart`, discarding on `Err`), `src/backend/claude_cli.rs` (`--json-schema` + `StructuredOutput` extraction); verified fresh by `bridge_tests` and `proxy_integration`. |
| 4 | Dual tool-bridging strategy (`--tool-bridge auto|mcp|xml`) supports ephemeral bearer-authenticated MCP capture AND split-chunk XML `<tool_call>` parsing with pre-flush `auto` fallback | ✓ VERIFIED | `src/bridge/mcp.rs` (`127.0.0.1:0`, constant-time bearer check, non-executing `tools/call` capture), `src/bridge/xml.rs` (UTF-8 prefix lookahead), `src/backend/{claude_cli,acp,vscode_lm}.rs`; verified fresh by 18/18 `bridge_tests` including `claude_cli_backend_mcp_capture_and_auto_fallback_to_xml` and `acp_backend_auto_falls_back_to_xml_and_enforces_permission_guard_in_mcp_mode`. |
| 5 | Prohibition P1: Underlying CLIs keep built-in host shell/file tools disabled or denied while serving `subrun` API requests | ✓ VERIFIED | `src/backend/claude_cli.rs` enforces `--setting-sources ""`, `--tools ""`, `--permission-mode dontAsk`, `--strict-mcp-config`; `src/backend/acp.rs` enforces `--deny-tool=shell|write|read|url|memory`, `--disable-builtin-mcps`, `agy --sandbox --include-default-customizations=false`, and strict structured-ID `is_allowed_mcp_permission`. Verified fresh in `bridge_tests`. |
| 6 | Prohibition P2: Raw `<tool_call>` / `</tool_call>` bridge tags never leak into caller-visible `TextDelta` or JSON `content` | ✓ VERIFIED | `src/bridge/xml.rs` buffers candidate tag prefixes and drops truncated 2+ char opening-tag prefixes at EOF; verified fresh by `xml_parser_handles_one_byte_and_multibyte_utf8_splits_with_parallel_calls`, `xml_parser_drops_truncated_open_tag_prefix_preserves_lone_lt_and_rejects_unterminated_body`, and `proxy_integration`. |
| 7 | Prohibition P3: Child processes and ephemeral MCP configs receive only dummy `sk-subrun-local` / ephemeral `subrun-mcp-<uuid>` tokens | ✓ VERIFIED | `src/launcher.rs` (`build_child_env`), `src/bridge/mcp.rs` (`0o600` temp file removed on drop); verified fresh by `child_env_and_mcp_config_expose_only_dummy_and_ephemeral_tokens` and `mcp_bridge_rejects_missing_or_wrong_bearer_token_with_401`. |
| 8 | Real unmodified macOS CLI targets (`simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`) pass scripted smoke tests via `subrun exec` (`TOOL-04`) | ? UNCERTAIN | `fixtures/{tool_openai.py,tool_node.mjs,tool_anthropic.py,structured_json.py}` and `scripts/smoke_phase1.sh` exist, pass `bash -n`, and exclude `ARTEX`. However, `llm`, `mods`, and `aichat` are NOT installed on this host (`cli_targets_ran=0`, `cli_targets_skipped=3`). See Human Verification Required. |

**Score:** 7/8 truths verified (0 present, behavior-unverified)

### Required Artifacts

| Artifact | Expected | Status | Details |
|----------|----------|--------|---------|
| `src/domain.rs` | Tool types, `OutputFormat`, `ToolBridgeMode`, multi-block `StreamPhase` | ✓ VERIFIED | 502 lines; exhaustive enums, `effective_tools()` returns empty for `ToolChoice::None` |
| `src/protocol/openai.rs` | OpenAI tool & `response_format` codec | ✓ VERIFIED | 630 lines; validates unknown forced tools, stringifies/parses args |
| `src/protocol/anthropic.rs` | Anthropic `tool_use`/`tool_result` & `output_config.format` codec | ✓ VERIFIED | 712 lines; multi-block SSE ordering with no duplicate stop |
| `src/protocol/sse.rs` | `CollectedResponse` non-streaming aggregator | ✓ VERIFIED | 173 lines; `BTreeMap<usize, PartialToolCall>` |
| `src/bridge/xml.rs` | Pure XML lookahead parser & JSON fence normalizer | ✓ VERIFIED | 285 lines; 1 MiB cap, `normalize_json_output` validates JSON before stripping |
| `src/bridge/mcp.rs` | Ephemeral Streamable-HTTP MCP interceptor | ✓ VERIFIED | 366 lines; constant-time bearer auth, parallel `capture_grace`, cleanup on drop |
| `src/backend/claude_cli.rs` | Claude CLI dual-bridge + `--json-schema` | ✓ VERIFIED | 1103 lines; `-p` precedes variadic flags, MCP + XML + `auto` fallback |
| `src/backend/acp.rs` | Copilot/agy ACP dual-bridge + permission guard | ✓ VERIFIED | 1098 lines; `session/request_permission` precedes generic `id` branch; macOS `COPILOT_HOME` isolation |
| `src/backend/vscode_lm.rs` | OpenAI tool/schema forwarding + `OpenAiSseParser` | ✓ VERIFIED | 566 lines; forwards `tools`, `tool_choice`, `tool_calls`, `role: "tool"`, `response_format` |
| `fixtures/tool_openai.py`, `tool_node.mjs`, `tool_anthropic.py`, `structured_json.py` | Executable stdlib-only hostile MITM fixtures | ✓ VERIFIED | Present and executable (`-rwxr-xr-x`); live pass recorded in `01-03-SUMMARY.md` |
| `scripts/smoke_phase1.sh` | Reproducible macOS smoke runner (no `ARTEX`) | ✓ VERIFIED | Executable; `bash -n` exit 0; `! grep -qi artex` confirmed |

**Artifacts:** 11/11 verified

### Key Link Verification

| From | To | Via | Status | Details |
|------|----|-----|--------|---------|
| `src/main.rs` | `src/launcher.rs` | `ExecOptions.tool_bridge` / `ServeOptions.tool_bridge` | ✓ WIRED | `--tool-bridge` parsed and forwarded on `Exec`, `Serve`, and `Container` |
| `src/launcher.rs` | `src/backend/mod.rs` | `AnyBackend::new_with_vscode_token` | ✓ WIRED | `tool_bridge` threaded into `ClaudeCliBackend`, `AcpBackend`, `VscodeLmBackend`, and `PooledBackend` members |
| `src/backend/claude_cli.rs` | `src/bridge/mcp.rs` & `xml.rs` | `McpBridge::start` / `XmlToolCallParser` | ✓ WIRED | `Auto` tries `Mcp` then falls back pre-flush to `Xml` |
| `src/backend/acp.rs` | `src/bridge/mcp.rs` & `xml.rs` | `build_acp_session_new_params` / `PromptBridge` | ✓ WIRED | `Mcp` passes `mcpServers`; `Xml` pipes through `XmlToolCallParser` |
| `src/proxy/router.rs` | `src/bridge/xml.rs` | `normalize_json_output` | ✓ WIRED | Runs for non-`Text` `OutputFormat` on non-streaming and buffered streaming responses |
| `scripts/smoke_phase1.sh` | `fixtures/*.{py,mjs}` | `subrun exec --tool-bridge ... --mitm-only` | ✓ WIRED | All 4 Phase 1 fixtures + 3 v0.1 fixtures invoked with `ran_fixtures > 0` gate |

**Wiring:** 6/6 connections verified

### Data-Flow Trace (Level 4)

| Artifact | Data Variable | Source | Produces Real Data | Status |
|----------|---------------|--------|--------------------|--------|
| `src/proxy/router.rs` | `collected.tool_calls` | `collect_non_streaming(rx)` from backend stream | Yes | ✓ FLOWING |
| `src/bridge/mcp.rs` | `captured` | `POST /mcp` JSON-RPC `tools/call` handler | Yes | ✓ FLOWING |
| `src/bridge/xml.rs` | `ToolCallStart/Delta/End` | `XmlToolCallParser::push` on backend `TextDelta` | Yes | ✓ FLOWING |

### Behavioral Spot-Checks

| Behavior | Command | Result | Status |
|----------|---------|--------|--------|
| Unit + integration suites (`core_tests`, `bridge_tests`, `proxy_integration`) | `cargo test` | 107 passed, 0 failed (incl. 22 `core_tests`, 18 `bridge_tests`, 9 `proxy_integration`) | ✓ PASS |
| Clippy strict lint | `cargo clippy --all-targets -- -D warnings` | exit 0, 0 warnings | ✓ PASS |
| `smoke_phase1.sh` syntax & no `ARTEX` | `bash -n scripts/smoke_phase1.sh && ! grep -qi artex scripts/smoke_phase1.sh` | `ALL_SYNTAX_OK`, `NO_ARTEX` | ✓ PASS |
| Unmodified macOS CLIs present | `command -v llm mods aichat` | `MISSING:llm`, `MISSING:mods`, `MISSING:aichat` | ? SKIP |
| Zero `unsafe` & zero debt markers | `grep -rn '\bunsafe\b' src/ tests/` & `TODO/FIXME/XXX/TBD` grep | `NO_UNSAFE`, `NO_DEBT_MARKERS` | ✓ PASS |

## Requirements Coverage

| Requirement | Status | Blocking Issue |
|-------------|--------|----------------|
| TOOL-01: OpenAI `/v1/chat/completions` dual-bridge tool calling | ✓ SATISFIED | — |
| TOOL-02: Anthropic `/v1/messages` dual-bridge tool calling | ✓ SATISFIED | — |
| TOOL-03: Structured JSON outputs (`response_format` / `output_config`) | ✓ SATISFIED | — (note cross-phase seam: `vscode-lm` bridge ignores `response_format`; see milestone audit) |
| TOOL-04: Minimal fixtures + unmodified `llm`, `mods`, `aichat` smoke | ? NEEDS HUMAN | Fixtures passed live per `01-03-SUMMARY.md`, but `llm`, `mods`, and `aichat` are uninstalled on this Mac |

**Coverage:** 3/4 requirements fully satisfied, 1/4 awaiting human CLI verification (`TOOL-04`)

## Anti-Patterns Found

None blocking (`0` blockers, `0` warnings in Phase 1 code; `0` `unsafe`, `0` `TODO`/`FIXME`/`XXX`/`TBD`).

Cross-phase notes (tracked in `.planning/v1.0-MILESTONE-AUDIT.md`):
- `src/backend/claude_cli.rs:117-125` disables the Phase 3 warm `stream-json` worker for tool-calling turns under default `--tool-bridge auto` (by design per D-04) and for `OutputFormat::JsonSchema`.
- `src/backend/vscode_lm.rs:124-142` forwards `response_format`, which Phase 3's `extensions/subrun-lm-bridge/server.js` ignores (relying on prompt phrasing + `router.rs` fence stripping).

## Human Verification Required

### 1. Run unmodified `simonw/llm` via `subrun exec`
**Test:** Install `llm` (`brew install llm` or `uv tool install llm`) and run `./scripts/smoke_phase1.sh`.
**Expected:** `llm -m gpt-4o "Reply with OK."` exits 0 with non-empty output and zero real API keys.
**Why human:** `llm` is not installed on this macOS host (`command -v llm` returned missing).

### 2. Run unmodified `charmbracelet/mods` via `subrun exec`
**Test:** Install `mods` (`brew install charmbracelet/tap/mods`) and run `./scripts/smoke_phase1.sh`.
**Expected:** `printf 'Reply with OK.\n' | subrun exec --backend claude -- mods --raw` exits 0 with non-empty output.
**Why human:** `mods` is not installed on this macOS host.

### 3. Run unmodified `sigoden/aichat` via `subrun exec`
**Test:** Install `aichat` (`brew install aichat`) and run `./scripts/smoke_phase1.sh`.
**Expected:** `aichat "Reply with OK."` exits 0 using temp config under `subrun exec` with non-empty output.
**Why human:** `aichat` is not installed on this macOS host.

## Gaps Summary

**No code gaps found.** All Phase 1 implementations, prohibitions, and automated checks pass. Overall status is `human_needed` solely because `llm`, `mods`, and `aichat` (`TOOL-04`) are not installed on this host to execute the real-CLI probes.

## Verification Metadata

**Verification approach:** Goal-backward (ROADMAP SCs + `01-01..03-PLAN.md` `must_haves` + `01-SPEC.md` prohibitions)
**Must-haves source:** `ROADMAP.md` + `01-01..03-PLAN.md` frontmatter
**Automated checks:** `cargo test` (107/107), `cargo clippy --all-targets -- -D warnings` (pass), shell syntax (pass), `unsafe`/debt scan (clean)
**Human checks required:** 3 (`llm`, `mods`, `aichat`)

---
*Verified: 2026-12-29T22:40:27.138Z*
*Verifier: gsd-verifier + gsd-integration-checker (subagent)*
