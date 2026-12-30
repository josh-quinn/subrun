# Subrun LM Bridge

Zero-dependency VS Code extension that exposes your VS Code `vscode.lm` chat models over a loopback-only OpenAI-compatible HTTP endpoint protected by bearer-token authentication.

## Security guarantees

- **Loopback bind only.** Binds strictly to `127.0.0.1`. `server.js` throws synchronously on `0.0.0.0`, `::`, `localhost`, or any other bind host.
- **Unconditional bearer authentication.** Requires a non-empty bearer token on startup and validates every incoming HTTP request using SHA-256 plus `crypto.timingSafeEqual` (HTTP `401` on failure with zero model calls).
- **DNS rebinding and CSRF protection.** Rejects non-loopback `Host` headers, cross-site `Origin` headers, and `Sec-Fetch-Site: cross-site` with HTTP `403`. Sends `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`.
- **Workspace trust isolation.** All settings declare `"scope": "application"` (a malicious repository's `.vscode/settings.json` cannot alter them) and the extension declares `"untrustedWorkspaces": { "supported": false }`.
- **Input bounds and prototype safety.** Limits request bodies to `16 MiB` (`413`), strips `__proto__`, `constructor`, and `prototype` keys during JSON parsing, caps base64 image attachments to `8` images at `8 MiB` each, and cancels upstream `CancellationToken` on client disconnect.
- **Zero npm dependencies.** Runs directly on VS Code's built-in Node.js runtime (`node_modules` is never needed).

## Install locally

Run inside a VS Code Extension Development Host:

```sh
code --extensionDevelopmentPath="$PWD/extensions/subrun-lm-bridge"
```

Or copy or symlink `extensions/subrun-lm-bridge` into `~/.vscode/extensions/subrun-lm-bridge` and reload VS Code.

## Token setup

1. Open the VS Code Command Palette and run **Subrun LM Bridge: Start**. When `subrunLmBridge.token` is empty, the extension generates a 32-byte random hex token once and saves it in VS Code `SecretStorage` (VS Code's OS keychain-backed credential store).
2. Run **Subrun LM Bridge: Copy Bearer Token** to copy the token to your clipboard.
3. Supply the token to `subrun` using any of these methods (highest precedence first):
   - CLI flag: `--vscode-lm-token <token>`
   - Environment variable: `SUBRUN_VSCODE_LM_TOKEN=<token>`
   - Config file (`~/.config/subrun/config.json`): `{ "vscode_lm": { "url": "http://127.0.0.1:4000/v1/chat/completions", "token": "<token>" } }`

## Endpoints

- `GET /v1/models`
- `POST /v1/chat/completions` (`stream: true` SSE and `stream: false` JSON, including `tools`, `tool_choice`, `tool_calls`, `response_format`, `max_tokens`, and base64 `image_url` attachments)

## Tests

```sh
node --test extensions/subrun-lm-bridge/test/server.test.mjs
```
