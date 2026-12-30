---
phase: 01-agentic-tool-calling-cli-target-verification
plan: 03
type: summary
wave: 3
branch: phase-1/wave-3
base_commit: 7fa23f6
commits:
  - 587767d
  - 4126e7d
requirements:
  - TOOL-01
  - TOOL-02
  - TOOL-03
  - TOOL-04
status: complete
---

# Plan 01-03 Summary — Multi-Turn Tool/JSON Fixtures, Smoke Runner, and Live macOS Verification

## Objective
Create four stdlib-only hostile TLS MITM fixtures (`fixtures/tool_openai.py`, `fixtures/tool_node.mjs`, `fixtures/tool_anthropic.py`, `fixtures/structured_json.py`) and the reproducible macOS smoke script (`scripts/smoke_phase1.sh`), verify live across `claude`, `copilot`, and `agy` with zero real API keys and zero forks, fix any live-runtime wire bugs uncovered, and record exact pass/skip results for `simonw/llm`, `charmbracelet/mods`, and `sigoden/aichat`.

## Commits on `phase-1/wave-3`
- `587767d` — `test(phase-1): add multi-turn tool/JSON fixtures and smoke_phase1.sh`
- `4126e7d` — `fix(copilot,xml): isolate COPILOT_HOME/plugins, allow subrun_tools, clarify XML prompt`
- Summary commit follows this file.

## Artifacts Created
- `fixtures/tool_openai.py` (executable, Python stdlib only): hardcoded `https://api.openai.com/v1/chat/completions`, 2-turn `add_numbers` (`17 + 25 -> 42`), `--stream` and `--force-tool`, asserts HTTP 200, non-empty `id`, `finish_reason == "tool_calls"`, valid JSON object arguments, zero `<tool_call>`/`</tool_call>` markup leakage, and `"42"` in Turn 2.
- `fixtures/tool_node.mjs` (executable, Node built-in `fetch` only): identical hardcoded-URL OpenAI 2-turn loop and assertions in ESM JavaScript.
- `fixtures/tool_anthropic.py` (executable, Python stdlib only): hardcoded `https://api.anthropic.com/v1/messages`, 2-turn `tool_use -> tool_result` loop, `--stream` and `--force-tool`, asserts Anthropic SSE lifecycle ordering (`message_start`, `content_block_start`, `input_json_delta`, `content_block_stop`, `message_delta` with `stop_reason: "tool_use"`, `message_stop`), valid JSON input, zero bridge markup leakage, and `"42"` in Turn 2.
- `fixtures/structured_json.py` (executable, Python stdlib only): covers OpenAI `response_format: json_object` (prompt includes `"json"`, asserts `dict`), OpenAI `response_format: json_schema`, and Anthropic `output_config.format` in both streaming and non-streaming modes, asserting clean `json.loads`, exact schema keys/types, and zero markdown code fences.
- `scripts/smoke_phase1.sh` (executable, bash with `set -euo pipefail`): runs `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo build`, 3 v0.1 text fixtures under `--mitm-only`, all Phase 1 tool fixtures across `SUBRUN_SMOKE_BRIDGES` (default `mcp xml auto`) and `SUBRUN_SMOKE_BACKENDS` (default `claude`), `structured_json.py` streaming and non-streaming, enforces `ran_fixtures > 0`, and explicitly probes `llm`, `mods`, and `aichat` with install hints when absent. Verified `! grep -qi "artex" scripts/smoke_phase1.sh`.

## Live Bugs Caught and Fixed (`4126e7d`)
1. **Copilot CLI user config/plugin/MCP bleed (`src/backend/acp.rs`)**:
   - Observed: `--disable-builtin-mcps` only disabled built-in servers (`github-mcp-server`, `githubiq`). Copilot CLI `1.0.129` still loaded user plugins (`tokeneconomizer`, `plannotator-copilot`, `pstack`), skills, and `~/.copilot/mcp-config.json` (`context-mode`, `chrome-devtools`, `rea`), causing plain prompts and `tool_openai.py (mcp)` to trigger `ctx_resume`, get denied by `subrun`, and return `"Info: Operation cancelled by user"` with 25k–50k prompt tokens.
   - Fix: Added `env` and `isolate_copilot_home` fields on `AcpConfig`. `AcpConfig::copilot()` sets `COPILOT_PLUGIN_DIR_ONLY=true`, `COPILOT_AUTO_UPDATE=false`, `--disallow-temp-dir`, and `isolate_copilot_home: cfg!(target_os = "macos")` (ephemeral `TempDir` passed via `COPILOT_HOME` and deleted on `AcpProcess` drop; macOS keychain auth works without copying any credentials).
2. **Copilot ACP MCP permission schema omission (`src/backend/acp.rs`)**:
   - Observed: Copilot CLI `1.0.129` omits `mcpServer` and `toolName` in `session/request_permission` (putting `"subrun_tools-add_numbers"` only in `session/update` `title`), so `is_allowed_mcp_permission` rightly denied the call rather than trusting free-text `title`.
   - Fix: Kept `is_allowed_mcp_permission` strict (rejecting free-text `title` and mismatched servers) and passed `--allow-tool=subrun_tools` in `AcpConfig::copilot()`. Built-in tools remain denied via `--deny-tool=shell|write|read|url|memory`, and `session/new` passes `mcpServers: []` when tools are empty or XML mode is active.
3. **Copilot XML bridge refusal and Turn 2 duplicate tool call (`src/bridge/xml.rs`)**:
   - Observed: Under `--tool-bridge xml`, Copilot initially refused (`"Unable to call add_numbers because it is not available in this session."`). After clarifying that an external proxy dispatches literal `<tool_call>` tags, Turn 2 occasionally re-emitted `<tool_call>` instead of reading the tool result (1 of 3 diagnostic trials).
   - Fix: Added two concise rules in `build_xml_tool_prompt` clarifying external-proxy `<tool_call>` dispatch and instructing direct reply once a tool result already answers the request.
4. **Regression tests (`tests/bridge_tests.rs`)**:
   - Extended `acp_configs_deny_builtin_tools_and_permission_parser_precedes_generic_id_response` for Copilot isolation flags/env and `agy` non-isolation defaults.
   - Added `acp_backend_isolates_copilot_home_and_cleans_up_on_drop` verifying ephemeral `COPILOT_HOME` isolation, `COPILOT_PLUGIN_DIR_ONLY=true`, and temp-dir cleanup after drop.
   - Added `"external proxy"` assertion in `xml_tool_prompt_and_json_prompt_respect_tool_choice_and_format`.

## Host Environment & Versions
- `claude`: `2.1.358 (Claude Code)` (`/opt/homebrew/bin/claude`)
- `copilot`: `GitHub Copilot CLI 1.0.129` (`/opt/homebrew/bin/copilot`)
- `agy`: `1.6.1` (`/opt/homebrew/bin/agy`)
- `python3`: `Python 3.15.3` (`/opt/homebrew/bin/python3`)
- `node`: `v24.22.1`
- `llm`: missing — `SKIP` (`brew install llm  # or uv tool install llm`)
- `mods`: missing — `SKIP` (`brew install charmbracelet/tap/mods`)
- `aichat`: missing — `SKIP` (`brew install aichat`)

## Verification Results

### Automated Gates (post-fix `4126e7d`)
- `cargo test`: **41 passed; 0 failed** (`tests/bridge_tests.rs`: 18, `tests/core_tests.rs`: 17, `tests/proxy_integration.rs`: 6, unit/doc tests: 0)
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings
- `cargo build`: exit 0
- `git diff 7fa23f6 -- Cargo.toml Cargo.lock`: empty (zero new dependencies)
- `! rg -n '\bunsafe\b' src/ tests/`: exit 0 (zero `unsafe`)

### Live macOS Smoke Results (all under `--mitm-only`)
| Backend | Suite | Result | Timings |
|---------|-------|--------|---------|
| `claude` (`2.1.358`) | Full `scripts/smoke_phase1.sh` (3 v0.1 + 18 tool across `mcp`/`xml`/`auto` + 2 `structured_json`) | **23/23 PASS** (exit 0) | v0.1: 1–2s; tools: 3–5s; JSON: 6s |
| `claude` (`2.1.358`) | Post-`4126e7d` `xml` regression (`tool_openai.py --stream`, `tool_anthropic.py --stream`) | **2/2 PASS** (exit 0) | 3–4s |
| `agy` (`1.6.1`) | Full `scripts/smoke_phase1.sh` (3 v0.1 + 18 tool across `mcp`/`xml`/`auto` + 2 `structured_json`) | **23/23 PASS** (exit 0) | v0.1: 6–7s; `mcp`: 22–34s; `xml`: 13–18s; `auto`: 23–28s; JSON: 15–16s |
| `agy` (`1.6.1`) | Post-`4126e7d` `xml` regression (`tool_openai.py --stream`, `tool_anthropic.py --stream`) | **2/2 PASS** (exit 0) | 13–15s |
| `copilot` (`1.0.129`) | Full `scripts/smoke_phase1.sh` post-`4126e7d` with `set -o pipefail` (3 v0.1 + 18 tool across `mcp`/`xml`/`auto` + 2 `structured_json`) | **23/23 PASS** (exit 0) | v0.1: 4–5s; `mcp`: 9–12s; `xml`: 10–18s; `auto`: 9s; JSON: 10s |

### Real CLI Target Status (`scripts/smoke_phase1.sh`)
- `cli_targets_ran=0`, `cli_targets_skipped=3`
- `SKIP: llm not installed (install: brew install llm  # or uv tool install llm)`
- `SKIP: mods not installed (install: brew install charmbracelet/tap/mods)`
- `SKIP: aichat not installed (install: brew install aichat)`
- Third-party packages were not installed unprompted.

## Deviations & Notes
- `claude --tool-bridge mcp` debug run (`RUST_LOG=debug`) confirmed zero fallback warnings; explicit `--tool-bridge mcp` has no XML fallback, so passing proves live localhost MCP tool interception.
- Live work happened exclusively in `/Users/joshquinn/development/repos/.subrun-p1-w3` on branch `phase-1/wave-3` without modifying `/Users/joshquinn/development/repos/subrun` or merging to `main`.
- `copilot` `isolate_copilot_home` is gated with `cfg!(target_os = "macos")` because macOS authenticates via Keychain without files under `COPILOT_HOME`; Linux environments using plaintext config files remain unaffected (env/token auth continues working).
