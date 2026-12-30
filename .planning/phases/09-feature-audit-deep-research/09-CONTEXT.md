# Phase 9 Context: Feature Audit & Deep Research

**Phase:** 09 — Feature Audit & Deep Research
**Milestone:** v2.0 (pre-`v2.0.0` release gate)
**Requirements:** `FEAT-01`, `FEAT-02`
**GSD Flow:** `discuss-phase` (this file) → `/deep-research` + `gsd-project-researcher` → `09-RESEARCH.md` → `plan-phase 9` (`09-PLAN.md`) → `execute-phase 9` → `verify-work 9` (`09-VERIFICATION.md`)

## Locked Decisions & Scope

1. **Order of operations**: Runs FIRST among Phases 9–12 so any missing feature, wire-protocol edge case, or broken backend behavior is caught and fixed BEFORE the Phase 10 security audit, Phase 11 Stitch UI redesign, and Phase 12 documentation overhaul.
2. **Research methodology**: Combine live codebase verification with `/deep-research` (web + current upstream SDK/CLI specs as of late 2026) across:
   - **Wire protocols**: OpenAI `/v1/chat/completions`, OpenAI `/v1/responses` (`previous_response_id`, tool calls, SSE event types, multimodal, usage fields), Anthropic `/v1/messages` (thinking/redacted_thinking, cache/usage, tools, streaming), Google Gemini `generateContent` / `streamGenerateContent` (auth header `x-goog-api-key` vs `?key=`, `systemInstruction`, `thoughtSignature`, function calling, SSE `?alt=sse`).
   - **Backends**: `claude -p` (`--input-format stream-json`), `copilot --acp`, `agy acp`, `codex-acp` (real CLI flags/invocation!), Google `gemini` CLI (real flags/NDJSON format!), `vscode-lm` extension, and hybrid loopback Ollama/LM Studio `local_preroute` (streaming vs non-streaming, OpenAI compat).
   - **Tool bridging & structured output**: MCP vs XML `<tool_call>`, parallel calls, multi-turn `tool_result`, JSON schema strictness.
   - **Interception Tiers 1–5**: macOS `exec`/hooks/Electron, Docker/OrbStack/Kali sidecar & `--rootless`, Qubes `ProxyVM`/`qrexec`, Unix sockets, macOS `pf` & `NETransparentProxyProvider`.
   - **Control Plane API**: Are all v2.0 features (e.g., `local_preroute` toggle/editor, `codex-acp`/`gemini` ping buttons, `/v1/responses` & Gemini protocol badges) fully exposed in `src/ui/` API endpoints?
3. **Output contract**:
   - `09-RESEARCH.md`: Categorized findings table (`Severity`, `Component`, `Evidence`, `Fix in Phase 9 vs Defer to v3+`).
   - `09-PLAN.md` + PR: Fix all Critical/High feature gaps and wiring mismatches with automated regression tests (`make check` green).
   - Zero speculative bloat: Do not add unrelated v3+ features; close real gaps in advertised v1.0–v2.0 capabilities.
