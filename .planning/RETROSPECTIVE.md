# Retrospective: subrun

## Milestone: v1.0 — MVP

**Shipped:** 2026-12-30 (`v1.0.0`)
**Phases:** 4 | **Plans:** 12 | **Automated Tests:** 111 Rust + 8 Node (`0` clippy warnings, `0` `unsafe`, `0` new Cargo deps)

### What Was Built
- Unified single-crate Rust hexagonal proxy (`Shape A`) serving Tier 1 plaintext HTTP, Tier 2 selective `CONNECT` MITM, Tier 2b pure-Rust transparent ClientHello SNI, Tier 3 macOS runtime/Electron hooks, and Unix-socket/stdio boundary transports through one `axum::Router`.
- Full OpenAI & Anthropic multi-turn tool calling via dual MCP + XML `<tool_call>` bridges, structured JSON outputs, and dynamic alias-backed `/v1/models`.
- Hardened `subrun container` netns sidecar (`nicolaka/netshoot:v0.14`) running unmodified compiled Go/Rust binaries in Kali and unmodified `artex:local` + `artex-worker:local` with zero real credentials in the container.
- Multi-subscription `PooledBackend` (`fill-first`, sticky sessions, integer `5h`/`7d` `>= 90%` quota shedding, pre-stream failover, `429` + `Retry-After`), rolling SHA-256 delta warm sessions on ACP & persistent `ClaudeCliBackend`, and zero-dependency loopback VS Code `vscode.lm` extension.
- Fail-closed `deploy/qubes/` ProxyVM (IPv4 redirect + default IPv6 TCP/443 drop), `qrexec` RPC, default-deny `30-subrun.policy`, multi-distro `install-guest-ca.sh`, and metadata-only `TlsDiagnostics`.

### What Worked
- **Single-crate hexagonal boundaries (`Shape A`)**: Sharing one `axum::Router` and `serve_tls_with_router` chokepoint across Tier 1, Tier 2, Tier 2b, and `--unix-bind` eliminated duplicated protocol logic and kept `TlsDiagnostics` uniform.
- **GSD verification + integration audit**: `gsd-integration-checker` caught the real cross-phase SSRF seam on non-AI `CONNECT` tunneling (`src/proxy/mitm.rs`) before shipping, and independent `gsd-doc-verifier` caught 9 subtle doc mismatches against the compiled binary.
- **Real-world human verification**: Testing real unmodified targets caught four issues synthetic tests missed:
  1. Claude re-invoking MCP tools on Turn 2 (`tool_openai.py`) -> fixed via `build_tool_history_prompt`.
  2. Chromium `--ignore-certificate-errors-spki-list` matching leaf SPKI rather than untrusted root CA SPKI + Electron `vscode-file://` CORS preflight -> fixed via shared ephemeral `leaf_key`, `[leaf, ca]` cert chain, and desktop-scheme-only CORS.
  3. Live GitHub Copilot Chat exposing `gpt-4o-mini`/`auto`/`gpt-5.6-luna` instead of `gpt-4o` -> fixed via exact -> prefix -> `auto`/first fallback in `server.js`.
  4. macOS Go (`mods`) ignoring `SSL_CERT_FILE` -> surfaced live by our own `TlsDiagnostics` `bad_certificate` warning and handled cleanly via Tier 1 `base-url`.

### What Was Inefficient
- `Cargo.toml` and `package.json` stayed at `0.1.0` until archive time instead of bumping on milestone prep.
- `zsh` vs `bash` `read -s -p` syntax tripped one interactive check (`read -rs 'VAR?prompt'` fixed it).

### Key Lessons
- Pin **leaf SPKI** (not untrusted self-signed Root CA SPKI) and send the full `[leaf, ca]` chain for Chromium/Electron MITM.
- Apply SSRF/loop IP filtering symmetrically across **every** non-AI passthrough path (`CONNECT` MITM AND transparent SNI).
- Always test real unmodified target apps (`llm`, `mods`, `aichat`, VS Code Electron, VS Code Copilot Chat, `artex:local`) alongside unit/integration suites.

## Cross-Milestone Trends

| Milestone | Date | Phases | Plans | Rust Tests | Node Tests | Integration Wired |
|-----------|------|--------|-------|------------|------------|-------------------|
| v1.0 MVP | 2026-12-30 | 4 | 12 | 111 | 8 | 9/9 (0 warnings) |
