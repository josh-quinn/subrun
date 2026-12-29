# External Integrations

## Local Subscription Runtimes (Verified on macOS, 2026-12-29)
1. **Claude Code (`claude` 2.1.358)**:
   - Command: `claude -p <prompt> --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands` (+ `--system-prompt` when present).
   - Quirks: `--bare` breaks subscription OAuth ("Not logged in"); `--setting-sources ""` skips user hooks while keeping subscription login.
2. **GitHub Copilot CLI (`copilot` 1.0.129)**:
   - Command: `copilot --acp --disable-builtin-mcps --no-custom-instructions` (JSON-RPC 2.0 over stdio).
   - Quirks: Emits a skill-budget warning `agent_message_chunk` during `session/new` before `session/prompt`; `AcpBackend` ignores pre-prompt `session/update` notifications.
3. **Antigravity CLI (`agy` 1.6.1)**:
   - Command: `agy acp` (identical JSON-RPC 2.0 ACP protocol over stdio).
4. **VS Code `vscode.lm` Bridge (`--backend vscode-lm`)**:
   - Connects over HTTP to a local OpenAI-compatible bridge extension (default `http://127.0.0.1:4000/v1/chat/completions`, override via `--vscode-lm-url`).

## Intercepted Upstream Host Allowlist (`src/domain.rs`)
- `api.openai.com`
- `api.anthropic.com`
- `generativelanguage.googleapis.com`
- All other hosts pass through untouched via `copy_bidirectional`.
