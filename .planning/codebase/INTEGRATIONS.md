# External Integrations

## Local Subscription Runtimes
1. **Claude Code (`claude`)**:
   - One-shot: `claude -p <prompt> --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands --permission-mode dontAsk` (+ `--system-prompt`, `--json-schema`, `--strict-mcp-config`, `--mcp-config`, `--allowedTools` when active).
   - Warm persistent: `claude -p --input-format stream-json --output-format stream-json ...` (`SessionCache` cap `1`, TTL `3600s`) for non-schema text/XML turns.
   - Quirks: `--bare` breaks subscription OAuth; `--setting-sources ""` skips user hooks while preserving login.
2. **GitHub Copilot CLI (`copilot`)**:
   - Command: `copilot --acp --disable-builtin-mcps --no-custom-instructions --disallow-temp-dir --deny-tool=shell --deny-tool=write --deny-tool=read --deny-tool=url --deny-tool=memory --allow-tool=subrun_tools` with `COPILOT_PLUGIN_DIR_ONLY=true`, `COPILOT_AUTO_UPDATE=false`, and isolated `HOME` on macOS.
   - Quirks: Emits pre-prompt `agent_message_chunk` warnings during `session/new`; ignored until `session/prompt` is active.
3. **Antigravity CLI (`agy`)**:
   - Command: `agy acp --sandbox --include-default-customizations=false` (warm JSON-RPC 2.0 actor, `SessionCache` cap `16`, TTL `3600s`).
4. **VS Code `vscode.lm` Bridge (`extensions/subrun-lm-bridge/`)**:
   - Zero-dependency VS Code extension (`vscode ^1.95.0`) bound strictly to `127.0.0.1` (default `http://127.0.0.1:4000/v1/chat/completions`), SHA-256 + `crypto.timingSafeEqual` Bearer auth (`SUBRUN_VSCODE_LM_TOKEN` / `--vscode-lm-token` / `config.vscode_lm.token`), `16 MiB` limit, disconnect `CancellationToken` propagation.

## Intercepted Upstream Host Allowlist (`src/domain.rs`)
- `api.openai.com`
- `api.anthropic.com`
- `generativelanguage.googleapis.com`
- Both non-AI `CONNECT` passthrough (`HTTP/1.1 403 Forbidden` when blocked) and transparent non-AI passthrough enforce `is_blocked_passthrough_ip` (private, loopback, link-local, broadcast, `0.0.0.0/8`, multicast, IPv6 unspecified/loopback/link-local/ULA, IPv4-mapped IPv6) plus `is_self_listener_target` by default before raw `copy_bidirectional` tunneling.

## Container & VM Boundary Tooling
- **Docker / OrbStack** (`src/container.rs`): Default sidecar `nicolaka/netshoot:v0.14` applying `iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT --to-destination <host_ip>:<transparent_port>`.
- **Qubes OS & VM tunnels** (`deploy/qubes/`): `proxyvm-redirect.sh` (`nftables` / `iptables`), `qubes-rpc/subrun.Proxy`, default-deny `policy/30-subrun.policy`, and `install-guest-ca.sh` (Fedora/Qubes `update-ca-trust`, Debian/Kali/Ubuntu/Alpine `update-ca-certificates`).
