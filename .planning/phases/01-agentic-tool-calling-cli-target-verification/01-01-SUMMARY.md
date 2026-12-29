---
phase: 01-agentic-tool-calling-cli-target-verification
plan: 01
type: summary
wave: 1
branch: phase-1/wave-1
base_commit: 332e4b7
commits:
  - d22224e
  - 0216e82
  - 7553883
requirements:
  - TOOL-01
  - TOOL-02
  - TOOL-03
status: complete
---

# Plan 01-01 Summary — Domain Tool Types, Codecs, and Pure XML Lookahead Parser

## Objective
Extend `subrun`'s pure domain model, OpenAI and Anthropic protocol codecs, and add `src/bridge/xml.rs` so tool definitions, tool choices, parallel tool calls, tool results, and structured JSON output formats round-trip with exhaustive Rust enum state machines and zero leaked bridge markup.

## Tasks Completed

### Task 1 — `d22224e`
`feat(domain,openai): add tool types, multi-block StreamPhase, and OpenAI tool-calling codec`
- Extended `src/domain.rs` with `ToolBridgeMode` (`Auto`, `Mcp`, `Xml`, deriving `clap::ValueEnum`), `ToolDefinition`, `ToolChoice` (`Auto`, `None`, `Required`, `Tool(String)`), `ToolCall`, `ToolResult`, `OutputFormat` (`Text`, `JsonObject`, `JsonSchema { name, schema, strict }`), `BlockKind` (`Text`, `ToolCall`), `CanonicalMessage::text`, `CanonicalMessage.tool_calls` / `tool_result`, `CanonicalRequest.tools` / `tool_choice` / `output_format`, `CanonicalRequest::effective_tools` (`ToolChoice::None` yields empty per D-04), `CanonicalEvent::ToolCallStart` / `ToolCallDelta` / `ToolCallEnd`, and multi-block `StreamPhase` (`Streaming { block_idx, kind }`, `BetweenBlocks { next_block_idx }`, `ensure_text_block`, `start_tool_call_block`, `ensure_tool_call_block`, `close_active_block`). Kept `ToolBridgeMode` out of `CanonicalRequest`.
- Updated `src/protocol/openai.rs` to parse `tools`, `tool_choice` (rejecting unknown forced tool names with `ProtocolError::InvalidRequest`), assistant `tool_calls` (string JSON arguments parsed into `serde_json::Value`), `role: "tool"` messages, and `response_format` (`text`, `json_object`, `json_schema`). Updated `OpenAiStreamEncoder` to emit `role: "assistant"` once (whether starting with text or tool call), drive `delta.tool_calls[].index` directly from `event.index`, include `"id"`, `"type": "function"`, and `"function": { "name", "arguments": "" }` on `ToolCallStart`, and emit `finish_reason: "tool_calls"` on `StopReason::ToolUse`. Updated `encode_non_streaming_response` to serialize `message.tool_calls` and `content: null` when text is empty with tool calls.
- Updated `src/protocol/sse.rs` with `CollectedResponse { text, tool_calls, usage, stop_reason }` backed by `BTreeMap<usize, PartialToolCall>` (empty argument buffer defaults to `{}`, invalid JSON returns `BackendError::Protocol`).
- Updated `src/proxy/router.rs` call sites to unpack `CollectedResponse`, and updated `src/protocol/anthropic.rs` call sites for clean intermediate compilation.
- Updated existing `tests/core_tests.rs` call sites and added `stream_phase_enforces_multi_block_tool_transitions`, `openai_parses_tools_choices_tool_messages_and_response_format`, `openai_rejects_invalid_tool_definitions_and_choices`, and `openai_stream_and_collected_response_encode_parallel_tool_calls`.

### Task 2 — `0216e82`
`feat(anthropic): add tool_use/tool_result, output_config.format, and multi-block SSE encoding`
- Updated `src/protocol/anthropic.rs` to parse `tools` (`input_schema` required object), `tool_choice` (`auto`, `any` -> `Required`, `none`, `{ type: "tool", name }`, rejecting unknown tools), assistant `tool_use` blocks, user `tool_result` blocks (string or block-array `content`, `is_error`, preserving accompanying text blocks in message order), and `output_config.format` (`text`, `json_object`, `json_schema` defaulting `name` to `"output"` and `strict` to `true`). Preserved string and block-array `system` handling.
- Updated `AnthropicStreamEncoder` to close any active block before starting a new text or `tool_use` block, emit `content_block_start` -> `input_json_delta` -> `content_block_stop` with monotonic `index`, and emit `content_block_stop` on `Done` only if a block is still `Streaming` (preventing duplicate stops).
- Updated `anthropic::encode_non_streaming_response` and `handle_anthropic_messages` in `src/proxy/router.rs` to pass `collected.tool_calls` and omit empty `text` block when `tool_calls` is non-empty.
- Added `anthropic_parses_tools_choices_tool_blocks_and_output_config`, `anthropic_rejects_invalid_tools_and_unknown_tool_choice`, and `anthropic_stream_and_json_encode_parallel_tool_use_with_exact_ordering` in `tests/core_tests.rs`.

### Task 3 — `7553883`
`feat(bridge): add pure XML tool_call lookahead parser and JSON fence normalizer`
- Registered `pub mod bridge;` in `src/lib.rs` and added `src/bridge/mod.rs` and `src/bridge/xml.rs`.
- Implemented pure, zero-IO `XmlToolCallParser` with exhaustive `XmlParserState` (`Normal { pending_prefix }`, `InToolCall { body, pending_close }`), UTF-8-safe longest-suffix prefix matching for overlapping `<` and false-alarm tags, `MAX_TOOL_CALL_BYTES` (1 MiB) cap, truncated opening tag prefix dropping at EOF (preserving lone `"<"`), error on unterminated blocks at EOF, JSON validation (`name` required non-empty string, omitted/`null` `arguments` -> `{}`, non-object rejected), and `call_<uuid>` IDs.
- Implemented `build_xml_tool_prompt` (empty when `tools` empty or `ToolChoice::None`, mandatory directives for `Required` and `Tool(name)`), `build_json_output_prompt`, and `normalize_json_output` (strips outer triple-backtick fences with empty or `json`/`JSON` info string only when enclosed text parses as valid JSON).
- Added 6 tests in `tests/bridge_tests.rs` covering 1-byte and multi-byte UTF-8 splits, parallel calls, false-alarm angle brackets and overlapping prefixes, truncated tag EOF no-leak, lone `<`, unterminated block, omitted/null/malformed/oversized payloads, prompt builders, and JSON fence normalization.

## Files Modified / Created
- `src/lib.rs`
- `src/domain.rs`
- `src/protocol/openai.rs`
- `src/protocol/anthropic.rs`
- `src/protocol/sse.rs`
- `src/proxy/router.rs`
- `src/bridge/mod.rs` (new)
- `src/bridge/xml.rs` (new)
- `tests/core_tests.rs`
- `tests/bridge_tests.rs` (new)

## Constraints Verified
- Zero new dependencies: `git diff 332e4b7 -- Cargo.toml Cargo.lock` produced empty output.
- Zero `unsafe` code: `! rg -n '\bunsafe\b' src/ tests/` exited 0.
- `OpenAiStreamEncoder` emits `"id"`, `"type": "function"`, and `"function": { "name", "arguments": "" }` on `ToolCallStart`, indexed directly by `event.index`.
- `src/protocol/anthropic.rs` call sites updated in Task 1 so every commit compiles and passes tests cleanly.

## Verification Output
Executed in `/Users/joshquinn/development/repos/.subrun-p1-w1`:
- `cargo test`:
  - `tests/bridge_tests.rs`: `6 passed; 0 failed; 0 ignored`
  - `tests/core_tests.rs`: `17 passed; 0 failed; 0 ignored`
  - `tests/proxy_integration.rs`: `3 passed; 0 failed; 0 ignored`
  - Total: **26 passed; 0 failed** (all 13 v0.1 tests preserved + 13 new tests)
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.

## Deviations & Notes
- `ToolChoice::Tool` and `Anthropic` `output_config.format` with `json_schema` default `strict` to `true` when omitted (matching Anthropic structured outputs), while OpenAI `response_format.json_schema` defaults `strict` to `false` when omitted.
- In `src/protocol/anthropic.rs`, `AnthropicStreamEncoder` closes any open block before starting a new `text` or `tool_use` block (as specified in Task 2), while `StreamPhase::ensure_text_block` / `ensure_tool_call_block` enforce strict state transitions and return `StreamTransitionError` on illegal interleavings.
- Task 1 fixed an intermediate `unused_assignments` warning in `src/protocol/anthropic.rs` during Task 2 before committing `0216e82`.
- Work performed exclusively in `/Users/joshquinn/development/repos/.subrun-p1-w1` on branch `phase-1/wave-1`; `main` and `/Users/joshquinn/development/repos/subrun` were not modified.
