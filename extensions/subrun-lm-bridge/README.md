# Subrun LM Bridge

Zero-dependency VS Code extension exposing `vscode.lm` chat models over a strictly loopback OpenAI-compatible HTTP endpoint protected by bearer-token authentication.

## Security Guarantees

- Binds strictly to `127.0.0.1` (`server.js` throws synchronously on `0.0.0.0`, `::`, `localhost`, or any other host).
- Requires a non-empty bearer token on startup and validates every `/v1/*` request via SHA-256 + `crypto.timingSafeEqual` (returning HTTP `401` on failure with zero model calls).
- Limits request bodies to `16 MiB` (`413`), rejects malformed JSON (`400`), returns `404` on unknown routes or missing models, cancels upstream `CancellationToken` on client disconnect, and never logs or returns raw tokens.
- Zero runtime or dev npm dependencies (`node_modules` is never needed).

## Local Install / Dev Host

Run inside a VS Code Extension Development Host:

```sh
code --extensionDevelopmentPath="$PWD/extensions/subrun-lm-bridge"
```

Or copy/symlink `extensions/subrun-lm-bridge` into `~/.vscode/extensions/subrun-lm-bridge` (or package locally with `vsce` if desired) and reload VS Code.

## Token Setup

1. Run **Subrun LM Bridge: Start** from the Command Palette. When `subrunLmBridge.token` is empty, a 32-byte random hex token is generated once and persisted in VS Code `SecretStorage`.
2. Run **Subrun LM Bridge: Copy Bearer Token** to copy the token to your clipboard.
3. Pass the token to `subrun` via any of (highest precedence first):
   - CLI flag: `--vscode-lm-token <token>`
   - Environment variable: `SUBRUN_VSCODE_LM_TOKEN=<token>`
   - Config file (`~/.config/subrun/config.json`): `{ "vscode_lm": { "url": "http://127.0.0.1:4000/v1/chat/completions", "token": "<token>" } }`

## Endpoints

- `GET /v1/models`
- `POST /v1/chat/completions` (`stream: true` SSE and `stream: false` JSON, including `tools`, `tool_choice`, and `tool_calls`)

## Tests

```sh
node --test extensions/subrun-lm-bridge/test/server.test.mjs
```
