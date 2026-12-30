# Phase 1: Agentic Tool Calling & CLI Target Verification - Context

**Gathered:** 2026-12-29
**Status:** Ready for planning

<domain>
## Phase Boundary

Extend `subrun` v0.1 so unmodified OpenAI (`/v1/chat/completions`) and Anthropic (`/v1/messages`) API-key clients can complete multi-turn tool-calling loops (`tools`, `tool_choice`, `tool_calls`/`tool_use`, `role: "tool"`/`tool_result`) and structured JSON output requests (`response_format`, `output_config.format`) across `claude`, `copilot --acp`, and `agy acp`, verified by minimal tool-calling fixtures and unmodified macOS CLIs (`simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`).

</domain>

<spec_lock>
## Requirements (locked via SPEC.md)

**5 requirements are locked.** See `01-SPEC.md` for full requirements, boundaries, and acceptance criteria.

Downstream agents MUST read `01-SPEC.md` before planning or implementing. Requirements are not duplicated here.

**In scope (from SPEC.md):**
- `CanonicalRequest`, `CanonicalEvent`, and `StreamPhase` extensions in `src/domain.rs` for tools, tool calls, tool results, and structured JSON output formats
- OpenAI `/v1/chat/completions` and Anthropic `/v1/messages` tool-calling & structured-output parsing and SSE/JSON encoding
- Dual tool-bridging subsystem: ephemeral localhost MCP interceptor bridge AND streaming XML `<tool_call>` lookahead parser, with `--tool-bridge auto|mcp|xml`
- Minimal multi-turn tool-calling fixtures (Python/Node) and reproducible macOS CLI smoke tests (`llm`, `mods`, `aichat`)

**Out of scope (from SPEC.md):**
- `ARTEX` smoke testing or containerization — Phase 2
- Docker / OrbStack / Kali transparent port-443 (`iptables`/`gvisor-tap-vsock`) interception — Phase 2
- Multi-subscription pooling, model aliasing, rate-limit failover, and live `vscode.lm` bridge verification — Phase 3
- Qubes OS `ProxyVM` / `qrexec` / `vsock` boundary — Phase 4
- OpenAI `/v1/responses`, Gemini `streamGenerateContent`, and cryptographic reasoning-signature vaults — v2 backlog (`WIRE-01..03`)
- Windows host support — permanently excluded

</spec_lock>

<decisions>
## Implementation Decisions

### Dual Tool-Bridging Strategy
- **D-01:** Implement BOTH an ephemeral localhost MCP interceptor bridge AND a prompt-injected `<tool_call>` XML streaming lookahead parser, selectable via `--tool-bridge auto|mcp|xml` on `subrun exec` and `subrun serve` — **Reversibility:** costly — touches CLI flags, backend dispatch, and integration tests.
- **D-02:** In `--tool-bridge auto` mode, fall back cleanly before flushing tool-call chunks if the primary bridge is unsupported by the active backend or fails to initialize, so callers are shielded when one strategy fails or is slower on a given backend.
- **D-03:** Underlying subscription CLIs MUST keep all built-in host tools (shell, file edit, web fetch, built-in MCPs) disabled/denied (`--tools ""` for `claude`, `--disable-builtin-mcps` + deny rules for `copilot --acp`). Ephemeral MCP tool invocations MUST be intercepted and converted directly into API `tool_calls`/`tool_use` responses without executing host side effects.

### Protocol & Structured Output Behavior
- **D-04:** Preserve full compatibility with v0.1 text-only calls (`tools` absent or `tool_choice: "none"` bypasses tool bridging with zero extra prompt/MCP overhead).
- **D-05:** Normalize structured JSON responses (`response_format` `json_object`/`json_schema` and Anthropic `output_config.format`) by stripping outer markdown ` ```json ` fences only when valid JSON is enclosed, and use native `claude --json-schema` when applicable.

### Verification & Test Targets
- **D-06:** Use minimal multi-turn tool-calling fixtures (`fixtures/`) plus real unmodified macOS CLIs (`simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`) for Phase 1 verification; do NOT include `ARTEX` in Phase 1.

### the agent's Discretion
- Exact local MCP server transport (Streamable HTTP on `127.0.0.1:0` vs stdio wrapper for `claude --mcp-config` / ACP `mcpServers`), internal Rust module layout under `src/bridge/` or `src/backend/`, exact default primary bridge per backend under `auto` mode (e.g., `xml` fast path vs `mcp` when supported), and synthetic tool-call ID format (`call_<uuid>` / `toolu_<uuid>`).

</decisions>

<canonical_refs>
## Canonical References

**Downstream agents MUST read these before planning or implementing.**

### Phase Specification & Project Memory
- `.planning/phases/01-agentic-tool-calling-cli-target-verification/01-SPEC.md` — Locked Phase 1 requirements (R1–R5), edges, and must-NOT prohibitions
- `.planning/PROJECT.md` — Core value, constraints, and key decisions
- `.planning/REQUIREMENTS.md` — Traceability (`TOOL-01..04`)
- `.planning/codebase/ARCHITECTURE.md` — Existing hexagonal Rust layout and invariants
- `.planning/codebase/INTEGRATIONS.md` — Verified CLI/ACP flags and runtime quirks (`claude`, `copilot --acp`, `agy acp`)

### Architecture & Source
- `DESIGN.md` — v0.1 architecture sketch and accepted deviations
- `src/domain.rs` — Existing pure domain types (`CanonicalRequest`, `CanonicalEvent`, `StreamPhase`)
- `src/protocol/openai.rs` — OpenAI `/v1/chat/completions` parser & encoder
- `src/protocol/anthropic.rs` — Anthropic `/v1/messages` parser & encoder
- `src/backend/acp.rs` — Persistent warm ACP JSON-RPC 2.0 actor
- `src/backend/claude_cli.rs` — Claude CLI streaming driver
- `src/launcher.rs` — CLI options and child env injection

</canonical_refs>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/proxy/router.rs` + `src/proxy/mitm.rs`: Unified `axum::Router` already serves both Tier 1 HTTP and Tier 2 TLS MITM streams; new tool/JSON fields flow automatically through both tiers.
- `src/domain.rs`: `StreamPhase` state machine and `CanonicalEvent` enum are already wired into `OpenAiStreamEncoder` and `AnthropicStreamEncoder`.
- `src/backend/mod.rs`: `AnyBackend` + `render_prompt` provide a single dispatch seam for all backends.

### Established Patterns
- Pure parsers/encoders in `src/protocol/` tested independently in `tests/core_tests.rs`.
- Real-socket HTTP + TLS MITM integration tests in `tests/proxy_integration.rs` using `MockBackend`.
- `cargo clippy --all-targets -- -D warnings` zero-warning gate.

### Integration Points
- `src/main.rs` & `src/launcher.rs`: Add `--tool-bridge auto|mcp|xml` flag and thread into backend execution.
- `src/backend/claude_cli.rs`: Wire `--mcp-config <temp_file>` (when MCP bridge active) and `--json-schema <schema>` (when structured output requested) while preserving `--setting-sources "" --tools ""`.
- `src/backend/acp.rs`: Wire `mcpServers` in `session/new` (both `copilot --acp` and `agy acp` reported `mcpCapabilities: { http: true }` in live probes!) when MCP bridge is active.

</code_context>

<specifics>
## Specific Ideas

- Both `copilot --acp` and `agy acp` reported `mcpCapabilities: { "http": true }` during live initialization probes on this Mac, making a lightweight `axum` Streamable HTTP / JSON-RPC MCP interceptor on `127.0.0.1:0` directly reusable across `claude --mcp-config`, `copilot --acp`, and `agy acp`!
- Keep XML `<tool_call>` lookahead parser strictly pure (unit-testable with 1-byte chunk splits) so it acts as a fast, zero-socket fallback whenever MCP is unavailable or slower.

</specifics>

<deferred>
## Deferred Ideas

- `ARTEX` container integration and transparent port-443 `iptables`/`gvisor-tap-vsock` interception (Phase 2)
- Multi-subscription pooling, rolling `5h`/`7d` quota failover, prefix-matched warm sessions, and live `vscode.lm` bridge verification (Phase 3)
- Qubes OS `ProxyVM` / `qrexec` / `vsock` boundary and TLS pinning diagnostics (Phase 4)

</deferred>

---

*Phase: 01-agentic-tool-calling-cli-target-verification*
*Context gathered: 2026-12-29*
