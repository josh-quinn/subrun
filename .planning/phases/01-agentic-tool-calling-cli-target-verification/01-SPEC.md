# Phase 1: Agentic Tool Calling & CLI Target Verification — Specification

**Created:** 2026-12-29
**Ambiguity score:** 0.13 (gate: ≤ 0.20)
**Requirements:** 5 locked

## Goal

Unmodified OpenAI and Anthropic API-key clients can execute multi-turn tool-calling loops and structured JSON output requests through `subrun` backed by `claude`, `copilot --acp`, or `agy acp`, verified by minimal tool-calling fixtures and real macOS CLIs (`simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`).

## Background

`subrun` v0.1 (`src/domain.rs`, `src/protocol/{openai,anthropic}.rs`, `src/backend/{acp,claude_cli,vscode_lm}.rs`) intercepts Tier 1 (`*_BASE_URL`) and Tier 2 (`HTTPS_PROXY` selective `CONNECT` TLS MITM) traffic and streams plain text deltas end-to-end across `claude`, `copilot --acp`, and `agy acp`. However, `CanonicalRequest` currently drops `tools`, `tool_choice`, `tool_calls`, `tool_result`, and `response_format` fields, and `CanonicalEvent` emits only `TextDelta`, `Usage`, and `Done`. As a result, agentic CLIs and multi-turn tool loops cannot complete function-calling turns through `subrun`.

## Requirements

1. **R1 — OpenAI tool calling (`TOOL-01`)**: `POST /v1/chat/completions` (and `/openai/v1/chat/completions`) parses `tools`, `tool_choice`, assistant `tool_calls`, and `role: "tool"` messages into `CanonicalRequest`, and emits valid OpenAI `tool_calls` with `finish_reason: "tool_calls"` in both streaming SSE and non-streaming JSON modes.
   - Current: `src/protocol/openai.rs` ignores `tools`, `tool_choice`, and `tool_calls`, and only handles text messages.
   - Target: Full multi-turn round-trip works: client sends `tools` -> `subrun` returns `tool_calls` (with deterministic non-empty `id`, `function.name`, JSON string `function.arguments`, and `finish_reason: "tool_calls"`) -> client sends `role: "tool"` result -> `subrun` returns final assistant answer.
   - Acceptance: Integration tests and hostile Python/Node tool-calling fixtures pass a 2-turn tool loop (`get_weather` / `add_numbers`) in both `stream: false` and `stream: true` modes with exit code 0 and exact expected final output.

2. **R2 — Anthropic tool calling (`TOOL-02`)**: `POST /v1/messages` (and `/anthropic/v1/messages`) parses `tools` (`input_schema`), `tool_choice`, assistant `tool_use` blocks, and user `tool_result` blocks into `CanonicalRequest`, and emits valid Anthropic `tool_use` content blocks with `stop_reason: "tool_use"` in both streaming SSE (`content_block_start` -> `input_json_delta` -> `content_block_stop`) and non-streaming JSON modes.
   - Current: `src/protocol/anthropic.rs` only extracts `type: "text"` blocks and ignores `tools`, `tool_choice`, `tool_use`, and `tool_result`.
   - Target: Full multi-turn Anthropic tool loop works cleanly over both Tier 1 and Tier 2 MITM, including parallel tool calls when emitted.
   - Acceptance: Integration tests and a hostile Anthropic Python tool-calling fixture pass a 2-turn `tool_use` -> `tool_result` loop in both streaming and non-streaming modes with valid Anthropic SSE event ordering.

3. **R3 — Dual tool-bridging strategy (ephemeral MCP bridge + XML lookahead parser)**: `subrun` supports BOTH an ephemeral local MCP bridge AND a prompt-injected XML `<tool_call>` streaming lookahead parser, selectable via CLI/config (`--tool-bridge auto|mcp|xml`) with automatic fallback when one strategy fails or is unsupported/less performant on a given backend.
   - Current: Neither MCP tool bridging nor XML `<tool_call>` stream parsing exists; `claude` runs with `--tools ""` and ACP runs with `mcpServers: []`.
   - Target:
     - **MCP bridge mode**: Spins up an ephemeral localhost MCP server advertising the caller's `tools[]` schemas to the backend (`claude --mcp-config` / ACP `session/new` `mcpServers`); when the backend invokes one of those MCP tools, `subrun` intercepts the call immediately (without executing host side effects), returns the tool call to the HTTP caller as `tool_calls`/`tool_use`, and cleanly terminates/pauses the backend turn.
     - **XML lookahead mode**: Injects strict `<tool_call>{"name":...,"arguments":...}</tool_call>` instructions into the prompt and parses the output stream through a stateful lookahead buffer that holds candidate opening tag prefixes so raw XML markup never leaks into `TextDelta`, emitting structured `ToolCallStart`/`ToolCallDelta`/`ToolCallEnd` events.
     - **`auto` mode**: Chooses the configured default per backend and falls back cleanly before flushing `tool_calls` if the primary bridge fails to initialize or is unsupported by the active backend.
   - Acceptance: Automated tests verify both `mcp` and `xml` bridges independently (including split-token XML chunks across chunk boundaries), plus `auto` fallback when the primary bridge is unavailable; live verification confirms at least one subscription backend completes a real tool call through each bridge mode.

4. **R4 — Structured JSON outputs (`TOOL-03`)**: OpenAI `response_format` (`json_object` and `json_schema`) and Anthropic `output_config.format` (and `claude --json-schema` where applicable) return syntactically valid JSON matching the requested schema without breaking SSE framing.
   - Current: `response_format` and `output_config` are ignored by protocol parsers.
   - Target: `CanonicalRequest` carries typed `OutputFormat` (`Text`, `JsonObject`, `JsonSchema { name, schema, strict }`), backends enforce JSON output (native `--json-schema` or strict prompt/validator enforcement), and responses parse cleanly as JSON with no markdown code-fence leakage.
   - Acceptance: Integration tests and live smoke tests pass both `json_object` and `json_schema` requests (streaming and non-streaming) and assert `serde_json::from_str` succeeds with all required schema keys present.

5. **R5 — Minimal real CLI target verification (`TOOL-04`)**: Minimal smoke tests verify unmodified tool-calling fixtures AND real macOS CLI tools (`simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`) running via `subrun exec` with zero forks and zero real API keys (no `ARTEX` in Phase 1).
   - Current: Only single-turn text fixtures (`hostile_openai.py`, `hostile_anthropic.py`, `hostile_node.mjs`) are verified; no real third-party CLI tools are covered by smoke scripts.
   - Target: Reproducible smoke script(s) under `fixtures/` or `scripts/` verify: (a) minimal multi-turn tool-calling fixtures (OpenAI + Anthropic, `--mitm-only`), and (b) unmodified `llm`, `mods`, and `aichat` (or clearly report skipped tools if not installed, while running all installed ones on this Mac).
   - Acceptance: Smoke script exits 0 on this Mac with all automated Rust tests (`cargo test`), `cargo clippy --all-targets -- -D warnings`, minimal tool fixtures, and installed real CLI targets (`llm`, `mods`, `aichat`) verified.

## Boundaries

**In scope:**
- `CanonicalRequest`, `CanonicalEvent`, and `StreamPhase` extensions in `src/domain.rs` for tools, tool calls, tool results, and structured JSON output formats
- OpenAI `/v1/chat/completions` and Anthropic `/v1/messages` tool-calling & structured-output parsing and SSE/JSON encoding
- Dual tool-bridging subsystem: ephemeral localhost MCP interceptor bridge AND streaming XML `<tool_call>` lookahead parser, with `--tool-bridge auto|mcp|xml`
- Minimal multi-turn tool-calling fixtures (Python/Node) and reproducible macOS CLI smoke tests (`llm`, `mods`, `aichat`)

**Out of scope:**
- `ARTEX` smoke testing or containerization — explicitly deferred to Phase 2 per user direction
- Docker / OrbStack / Kali transparent port-443 (`iptables`/`gvisor-tap-vsock`) interception — Phase 2
- Multi-subscription pooling, model aliasing, rate-limit failover, and live `vscode.lm` bridge verification — Phase 3
- Qubes OS `ProxyVM` / `qrexec` / `vsock` boundary — Phase 4
- OpenAI `/v1/responses`, Gemini `streamGenerateContent`, and cryptographic reasoning-signature vaults — v2 backlog (`WIRE-01..03`)
- Windows host support — permanently excluded

## Constraints

- **Type System & Boundary Discipline**: Tool-call states and XML lookahead buffers must be modeled as exhaustive Rust enums (zero scattered booleans, zero `unsafe`, `cargo clippy --all-targets -- -D warnings` clean).
- **Zero Host Tool Execution**: Underlying CLIs (`claude`, `copilot --acp`, `agy acp`) must keep their built-in shell/file/web tools disabled or denied so caller tool definitions never trigger unauthorized host actions.
- **No Credential Leakage**: Wrapped tools and ephemeral MCP bridges receive only `sk-subrun-local`; real subscription credentials never cross into child process env vars or MCP payloads.
- **Backward Compatibility**: All 13 existing v0.1 unit/integration tests and all 3 v0.1 hostile text fixtures must keep passing unchanged.

## Acceptance Criteria

- [ ] `cargo test` and `cargo clippy --all-targets -- -D warnings` pass with 0 warnings and 0 failures
- [ ] OpenAI `/v1/chat/completions` completes a 2-turn `tools` -> `tool_calls` -> `role: "tool"` -> final answer loop in both streaming SSE and non-streaming JSON modes
- [ ] Anthropic `/v1/messages` completes a 2-turn `tools` -> `tool_use` -> `tool_result` -> final answer loop in both streaming SSE and non-streaming JSON modes
- [ ] `--tool-bridge mcp` intercepts backend MCP tool invocations without executing host code and translates them into standard API `tool_calls`/`tool_use`
- [ ] `--tool-bridge xml` parses `<tool_call>` blocks split arbitrarily across 1-byte/multi-byte SSE chunks without leaking raw `<tool_call>` markup into text deltas
- [ ] `--tool-bridge auto` selects the configured primary bridge and falls back cleanly when the primary bridge fails to initialize or is unsupported
- [ ] Structured JSON output requests (`response_format` / `output_config.format`) return valid JSON matching requested schema fields without markdown fence corruption
- [ ] Minimal tool-calling fixtures and real unmodified macOS CLIs (`llm`, `mods`, `aichat`) pass scripted smoke verification via `subrun exec` (no `ARTEX`)
- [ ] **MUST NOT:** Underlying subscription CLIs MUST NOT execute built-in host shell/file tools when serving a `subrun` API request
- [ ] **MUST NOT:** Raw `<tool_call>` XML wrapper tags MUST NOT leak into emitted `content` / `text_delta` frames when XML bridging is active
- [ ] **MUST NOT:** Real subscription tokens or host secrets MUST NOT be passed to wrapped child processes or ephemeral MCP endpoints

## Edge Coverage

**Coverage:** 6/6 applicable edges resolved · 0 unresolved

| Category | Requirement | Status | Resolution / Reason |
|----------|-------------|--------|---------------------|
| Streaming split-token boundary (`<tool` + `_call>` across chunks) | R3 | ✅ covered | XML lookahead state machine buffers partial tag prefixes; covered by unit test feeding 1-byte chunks |
| Parallel tool calls in a single turn | R1, R2 | ✅ covered | Both encoders track monotonic `index` per tool call (`tool_calls[0..n]` / `content_block` indices); backstop unit test required |
| Malformed or non-JSON tool arguments emitted by model | R1, R2, R3 | 🧪 backstop | Parser recovers gracefully (returns structured `BackendError` or valid JSON object wrapper, never panics); held-out edge test in plan-phase |
| `tool_choice: "none"` vs `"auto"` vs forced specific tool | R1, R2 | ✅ covered | `"none"` disables tool bridging for that turn; forced tool constrains prompt/MCP to that single tool |
| Markdown-fenced JSON (` ```json ... ``` `) in structured outputs | R4 | ✅ covered | JSON output normalizer strips outer fences only when valid JSON is enclosed; covered by unit test |
| Missing/uninstalled real CLI during local smoke run | R5 | ✅ covered | Smoke runner checks installed tools explicitly, runs every available target, and prints clear install hint rather than silently passing 0 targets |

## Prohibitions (must-NOT)

**Coverage:** 3/3 applicable prohibitions resolved · 0 unresolved

| Prohibition (must-NOT statement) | Requirement | Status | Verification / Reason |
|----------------------------------|-------------|--------|------------------------|
| MUST NOT allow underlying CLIs (`claude`, `copilot`, `agy`) to invoke built-in host shell/file tools while serving `subrun` API requests | R3 | resolved | verification: `test` (assert `--tools ""` / `--disable-builtin-mcps` / deny rules in spawned argv tests) |
| MUST NOT leak raw `<tool_call>` / `</tool_call>` bridge tags into caller-visible `text_delta` or `message.content` output | R3 | resolved | verification: `test` (unit + integration test asserting zero XML tag substrings in text stream) |
| MUST NOT leak real subscription credentials or non-dummy API keys into child process env vars or ephemeral MCP requests | R1, R2, R3 | resolved | verification: `test` (assert `build_child_env` and MCP server headers contain only `sk-subrun-local` / loopback auth) |

## Ambiguity Report

| Dimension           | Score | Min  | Status | Notes                                                              |
|---------------------|-------|------|--------|--------------------------------------------------------------------|
| Goal Clarity        | 0.90  | 0.75 | ✓      | Exact protocols, dual bridge, and minimal CLI target bar locked    |
| Boundary Clarity    | 0.92  | 0.70 | ✓      | `ARTEX`, containers, pooling, and Qubes explicitly out of Phase 1  |
| Constraint Clarity  | 0.85  | 0.65 | ✓      | Rust enum state machine, zero host tool exec, backward compat      |
| Acceptance Criteria | 0.80  | 0.70 | ✓      | 11 pass/fail checkboxes including 3 negative must-NOT criteria     |
| **Ambiguity**       | **0.13** | ≤0.20 | ✓   | `1.0 - (0.35*0.90 + 0.25*0.92 + 0.20*0.85 + 0.20*0.80) = 0.125`    |

Status: ✓ = met minimum, ⚠ = below minimum (planner treats as assumption)

## Interview Log

| Round | Perspective     | Question summary | Decision locked |
|-------|-----------------|------------------|-----------------|
| 1     | Boundary Keeper | Commit `.claude`/`.github`/`.agents` or `.planning/` only? | Commit `.planning/` only; `.gitignore` local runtime dirs |
| 1     | Simplifier      | Confirm 4-phase roadmap order? | Approved: Phase 1 Tools -> Phase 2 Containers/ARTEX -> Phase 3 Pooling/`vscode.lm` -> Phase 4 Qubes |
| 1     | Researcher      | Phase 1 tool-calling bridge: MCP, XML lookahead, or both? | Both (`auto|mcp|xml`) so one backs up the other when a backend fails or is slower |
| 1     | Boundary Keeper | Include `ARTEX` smoke test in Phase 1 or minimal CLI tools only? | No `ARTEX` in Phase 1; use minimal smoke tests + appropriate CLI tools (`llm`, `mods`, `aichat`) |

---

*Phase: 01-agentic-tool-calling-cli-target-verification*
*Spec created: 2026-12-29*
*Next step: `/gsd-discuss-phase 1` — implementation decisions (how to build what's specified above)*
