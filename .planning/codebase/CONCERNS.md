# Known Concerns & Gaps (v0.1)

1. **No tool-calling / function-calling translation yet**: `CanonicalRequest` and `CanonicalEvent` currently handle text messages and streaming text deltas only. Agentic targets (`ARTEX`, `aichat`, `mods` with MCP) require OpenAI `tools`/`tool_calls` and Anthropic `tool_use`/`tool_result` translation (plus structured outputs and reasoning-signature caching).
2. **Per-request process & session overhead**:
   - `ClaudeCliBackend` spawns a fresh `claude -p` process per HTTP request (~1–1.5s latency) rather than reusing a persistent `--input-format stream-json` worker or prefix-matched session.
   - `AcpBackend` keeps the process warm, but opens a fresh `session/new` per HTTP request and flattens multi-turn `messages[]` into a single prompt string instead of prefix-hashing deltas onto an existing session.
3. **Single-backend execution only**: No model aliasing, multi-subscription pooling, or automatic 429 rate-limit failover across `claude`, `copilot`, `agy`, and `vscode-lm`.
4. **No automated container / VM interception packaging yet**: `subrun serve` prints manual Docker/OrbStack/Qubes commands, but there is no `subrun container` sidecar/netns wrapper (handling static Go/Rust binaries that ignore `HTTPS_PROXY`), no `iptables`/`nftables` transparent redirect mode (only HTTP `CONNECT` proxy), and no Qubes `ProxyVM` / `qrexec` packaging.
5. **Gemini API route missing**: `generativelanguage.googleapis.com` is in `TargetHost`, but `src/proxy/router.rs` currently implements only OpenAI `/v1/chat/completions` and Anthropic `/v1/messages` (no OpenAI `/v1/responses` or Gemini `streamGenerateContent` endpoints yet).
6. **Hardened binary edge cases**: Binaries compiled with static `rustls-tls-webpki-roots` or pinned certificates will fail TLS MITM; clear diagnostic logging on TLS handshake failure is needed.
