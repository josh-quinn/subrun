# Testing

## Automated Suite (`cargo test` — 13 tests passing)
- `tests/core_tests.rs` (10 tests):
  - `StreamPhase` state machine transitions
  - `TargetHost` allowlist acceptance/rejection
  - OpenAI & Anthropic request parsing and SSE/JSON encoding
  - `ClaudeStreamParser` partial deltas, fallback, and error results
  - `parse_acp_line` pre-prompt warning filtering and active delta emission
  - `vscode_lm` SSE parsing, `CONNECT` authority parsing, `build_child_env`, and prompt rendering
- `tests/proxy_integration.rs` (3 real-socket integration tests with `MockBackend`):
  - Tier 1 plaintext OpenAI & Anthropic streaming/non-streaming
  - Tier 2 real TLS `CONNECT` MITM to `https://api.openai.com` and `https://api.anthropic.com`
  - Non-AI host raw TCP passthrough tunneling without MITM

## Live Hostile Fixtures (`fixtures/`)
- `fixtures/hostile_openai.py` (Python stdlib `urllib`, hardcoded `https://api.openai.com/v1/chat/completions`)
- `fixtures/hostile_anthropic.py` (Python stdlib `urllib`, hardcoded `https://api.anthropic.com/v1/messages`)
- `fixtures/hostile_node.mjs` (Node 22+ `fetch()`, hardcoded `https://api.openai.com/v1/chat/completions`)
- Verified live on macOS against `claude`, `copilot --acp`, and `agy acp` under `--mitm-only --stream` (all exited 0).

## Gaps to Cover Next
- No automated tests yet for tool-calling (`tools`/`tool_calls`/`tool_result`), real Go/Rust CLI targets (`mods`, `aichat`), containerized Docker/OrbStack/Kali targets (`ARTEX`), or live VS Code `vscode.lm` bridge.
