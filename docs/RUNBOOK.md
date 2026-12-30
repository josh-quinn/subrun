<!-- generated-by: gsd-doc-writer -->
# subrun Operator Runbook

Commands first. For config keys and env var defaults, see [CONFIGURATION.md](CONFIGURATION.md).

## How `subrun` Works End-to-End

```text
[Target Tool: CLI / Electron / Docker / Qubes Guest / VM]
  │
  ├─ Tier 1 (env base URL): OPENAI_BASE_URL / ANTHROPIC_BASE_URL -> 127.0.0.1:<http_port>
  ├─ Tier 2 (HTTP CONNECT): HTTPS_PROXY -> 127.0.0.1:<mitm_port>
  │    ├─ Non-AI host -> SSRF/loop guard (403 if blocked) -> raw TCP copy_bidirectional (untouched)
  │    └─ Allowlisted AI host -> ephemeral rcgen leaf cert + tokio-rustls
  ├─ Tier 2b (transparent SNI): port-443 DNAT -> --transparent-bind (or container sidecar)
  │    └─ Peek ClientHello SNI (<= 20 KiB wire); allowlisted AI host -> TLS+Router, else public-IP passthrough
  └─ Tier 3 (macOS runtime hooks): NODE_OPTIONS preload (undici), chained Python sitecustomize.py, --electron SPKI pin
  ▼
[Unified axum::Router] (16 MiB limit)
  POST /v1/chat/completions | /openai/v1/chat/completions
  POST /v1/responses        | /openai/v1/responses   (bounded LRU+TTL previous_response_id state)
  POST /v1/messages         | /anthropic/v1/messages
  POST /v1beta/models/{model}:generateContent | :streamGenerateContent
  GET  /v1/models           | /openai/v1/models | /healthz
  (Separate loopback-only --ui listener: embedded dashboard + SSE telemetry + pool/config API)
  ▼
[Tool, Multimodal & Reasoning Vault Layer] (--tool-bridge auto|mcp|xml)
  ├─ mcp: ephemeral 127.0.0.1:0 Streamable-HTTP MCP server ("subrun_tools", Bearer token, 250ms grace)
  ├─ xml: streaming <tool_call> lookahead parser + JSON output normalization
  └─ bounded base64 image attachments (<=8 images, <=8 MiB each, no remote URLs) + reasoning-signature vault
  ▼
[Optional HybridPreRouteBackend -> loopback Ollama / LM Studio for short plain-text turns]
  ▼
[PooledBackend (fill-first, sticky, 5h/7d >=90% quota shedding, pre-stream failover)]
  ├─ ClaudeCliBackend -> `claude -p` (warm `--input-format stream-json` slot, cap 1, TTL 3600s; one-shot for JSON schema or MCP)
  ├─ AcpBackend       -> `copilot --acp` / `agy acp` / `codex-acp` (warm JSON-RPC 2.0 stdio actor, LRU cap 16, TTL 3600s)
  ├─ GeminiCliBackend -> `gemini -p --output-format stream-json`
  └─ VscodeLmBackend  -> HTTP loopback POST to extensions/subrun-lm-bridge (default http://127.0.0.1:4000/v1/chat/completions)
```

Allowlisted MITM/SNI hosts (`src/domain.rs`): `api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`. Routed wire protocols cover OpenAI Chat Completions (`/v1/chat/completions`), OpenAI Responses (`/v1/responses`), Anthropic Messages (`/v1/messages`), and Google Gemini (`/v1beta/models/{model}:generateContent` & `:streamGenerateContent`). `StreamPhase` (`Pending -> Streaming -> BetweenBlocks -> Closed`) enforces valid SSE block transitions.

## Workflow 1: macOS Native CLI & Desktop / Electron Apps

1. Run a standard CLI tool (Tier 1 + Tier 2 + Tier 3 hooks enabled):

   ```bash
   subrun exec --backend claude -- python3 fixtures/hostile_openai.py --stream
   ```

2. Force Tier 2 selective TLS MITM (strip pre-existing `OPENAI_BASE_URL` and `ANTHROPIC_BASE_URL`):

   ```bash
   subrun exec --backend copilot --mitm-only -- node fixtures/hostile_node.mjs --stream
   ```

3. Run an Electron / Chromium app with proxy and ephemeral CA SPKI pin flags:

   ```bash
   subrun exec --backend agy --electron -- /Applications/MyApp.app/Contents/MacOS/MyApp
   ```

   Injects `--proxy-server=http://127.0.0.1:<mitm_port>`, `--proxy-bypass-list=127.0.0.1;localhost`, and `--ignore-certificate-errors-spki-list=<sha256-base64>` (skipping any flag already present in your command args).

4. Disable Tier 3 runtime hooks (`NODE_OPTIONS` preload and chained Python `sitecustomize.py`) when debugging hook interactions:

   ```bash
   subrun exec --backend claude --no-tier3-hooks -- <cmd...>
   ```

5. Override tool-bridging strategy (`auto` tries MCP then XML on `claude`/ACP; `mcp` forces MCP; `xml` forces `<tool_call>` XML framing and also enables warm `claude` `stream-json` sessions for tool turns):

   ```bash
   subrun exec --backend claude --tool-bridge xml -- python3 fixtures/tool_openai.py
   ```

   The ephemeral CA directory and Tier 3 hook directory are deleted automatically when the child exits.

## Workflow 2: Docker / OrbStack / Kali & `ARTEX`

1. Run an unmodified container behind ephemeral host listeners and the `NET_ADMIN` netns sidecar:

   ```bash
   subrun container --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models
   ```

   Default flags: `--sidecar-image nicolaka/netshoot:v0.14`, `--bind-host 0.0.0.0`, `--tool-bridge auto`.

2. How network isolation works:
   - Host opens 3 ephemeral TCP listeners (`http`, `mitm`, `transparent`).
   - Only the sidecar (`subrun-net-<uuid>`) receives `--cap-add=NET_ADMIN`, resolves `host.docker.internal` to IPv4 via `getent ahostsv4`, and runs:
     `iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT --to-destination "${host_ip}:<transparent_port>"`.
   - Target runs with `--network=container:<sidecar_name>`, zero extra capabilities, read-only public CA mounts (`/etc/subrun-ca.pem`, `/etc/subrun-ca-bundle.pem`, `/etc/ssl/certs/ca-certificates.crt`), dummy keys (`sk-subrun-local`), and `HTTPS_PROXY`/`HTTP_PROXY`/`SSL_CERT_FILE`/`REQUESTS_CA_BUNDLE`/`CURL_CA_BUNDLE`/`NODE_EXTRA_CA_CERTS`/`NODE_USE_ENV_PROXY`.

3. Security blocks (rejected fail-closed before Docker starts):
   - Flags: `--privileged`, `--network`/`--net`, `--env-file`, `--cap-add=NET_ADMIN` (or `CAP_NET_ADMIN`), `--cap-add=ALL` (or `CAP_ALL`).
   - Env keys: `-e OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY` (pass-through or any value other than `sk-subrun-local`).
   - Bind mounts (`-v` / `--mount`): `/`, `~`, `$HOME`, `${HOME}`, `$HOME` ancestors, `/Users`, `/Users/<user>`, or any `.claude`, `.copilot`, `.gemini`, `.aws`, `.ssh`, `.config` path (or ancestor/descendant).

4. Running multi-container apps like `ARTEX` or passing a custom `--name`:
   - Pass extra Docker flags before the image (e.g., `-p 3000:3000`, `-e ARTEX_...`).
   - Wait for `subrun container` exit (`Ctrl-C` / `SIGTERM` kills the Docker client and cleans up).

5. Cleanup behavior:
   - `SidecarGuard` runs `docker rm -f` idempotently on both `subrun-net-<uuid>` and the generated `subrun-target-<uuid>` (on normal exit, signal, and `Drop`).
   - If you pass your own `--name <custom>` before the image, `SidecarGuard` only deletes the sidecar — remove `<custom>` yourself or pass `--rm`.
   - Verify no leaked sidecars remain: `docker ps -a --filter name=subrun-net-`.

## Workflow 3: Multi-Subscription Pooling, Aliases, Warm Sessions & VS Code `vscode-lm`

1. Create `~/.config/subrun/config.json` from [config.example.json](../config.example.json) (see [CONFIGURATION.md](CONFIGURATION.md) for every field).

2. Start `subrun serve` with a sequential `fill-first` pool (or pass `--config /path/to/config.json`):

   ```bash
   subrun serve --pool claude,copilot,agy,vscode-lm --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788
   ```

   - **Fill-first + stickiness**: Picks the alias target backend (if matched), else the sticky session backend (keyed on SHA-256 of `system` + first message role/content, TTL `sticky_ttl_secs`, max `1024` entries), else pool order.
   - **Strict pre-stream failover**: Fails over to the next healthy member only before the first `Ok(CanonicalEvent)` arrives. Once streaming starts, the member is committed permanently (never splices two backends mid-stream).
   - **Warm delta sessions**: Both `AcpBackend` (LRU cap `16`, TTL `3600s`) and `ClaudeCliBackend` (warm `--input-format stream-json` slot, cap `1`, TTL `3600s` for text/XML turns without `JsonSchema`) hash `[version ("subrun-session-v1"), model, system, tools, tool_choice, output_format, messages...]` with rolling SHA-256 and send only newly appended delta messages on a prefix hit.

3. Wire the VS Code LM bridge ([`extensions/subrun-lm-bridge/README.md`](../extensions/subrun-lm-bridge/README.md)):
   - Launch VS Code with `code --extensionDevelopmentPath="$PWD/extensions/subrun-lm-bridge"` (or symlink into `~/.vscode/extensions/`).
   - Run **Subrun LM Bridge: Start** (generates a 32-byte random hex token in `SecretStorage` if `subrunLmBridge.token` is empty; binds strictly to `127.0.0.1:4000`).
   - Run **Subrun LM Bridge: Copy Bearer Token**, then export it (never hardcode in shell history if avoidable):

     ```bash
     export SUBRUN_VSCODE_LM_TOKEN="<copied-token>"
     subrun exec --backend vscode-lm -- python3 fixtures/hostile_openai.py --stream
     ```

## Workflow 4: Air-Gapped Qubes OS & Lima/QEMU VM Unix Sockets

Full scripts, policy templates, and troubleshooting notes live in [`deploy/qubes/QUBES.md`](../deploy/qubes/QUBES.md).

- **Topology A (Qubes `ProxyVM` transparent redirect)**:
  1. On `sys-ai-proxy`: `subrun serve --backend claude --ca-dir /var/lib/subrun/ca --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788 --transparent-bind 0.0.0.0:8443`
  2. Apply firewall rules: `sudo ./deploy/qubes/proxyvm-redirect.sh --port 8443 --iface vif+` (supports `--dry-run`, `--backend-mode nft|iptables`, `--flush`).
  3. On each guest: `sudo ./deploy/qubes/install-guest-ca.sh /path/to/subrun-ca.pem` (refuses `PRIVATE KEY` markers; supports `update-ca-trust` and `update-ca-certificates`).
- **Topology B (Air-gapped AppVM, `NetVM=none`, `qrexec`)**:
  1. On `sys-ai`: run `subrun serve` (`127.0.0.1:8787` / `:8788`) and install `deploy/qubes/qubes-rpc/subrun.Proxy` to `/etc/qubes-rpc/subrun.Proxy` (`0755`).
  2. In `dom0`: install `deploy/qubes/policy/30-subrun.policy` to `/etc/qubes/policy.d/30-subrun.policy` (`0644`), keep `subrun.Proxy * @anyvm @anyvm deny` last, and add explicit allow rules above it.
  3. In the guest: `subrun bridge-listen --bind 127.0.0.1:8788 --max-connections 64 --exec "qrexec-client-vm sys-ai subrun.Proxy"`.
- **Topology C (Lima / QEMU / OrbStack Unix socket)**:
  1. Host (use a `0700` parent directory to eliminate any bind-to-chmod umask race):
     `mkdir -m 0700 -p /tmp/subrun-sock && subrun serve --backend claude --unix-bind /tmp/subrun-sock/subrun.sock --unix-mode 0600 --unix-target mitm`
  2. Guest: `subrun bridge-listen --bind 127.0.0.1:8788 --unix-connect /tmp/subrun-sock/subrun.sock` (or `subrun bridge-stdio --connect /tmp/subrun-sock/subrun.sock` for stdio-only tunnels).

## Workflow 5: Embedded Control-Plane UI, Rootless Linux & macOS Tier 5

1. **Launch the isolated loopback control-plane dashboard**:

   ```bash
   subrun serve --pool claude,copilot,agy,codex-acp,gemini,vscode-lm --ui 127.0.0.1:8789
   ```

   Open the printed tokenized `http://127.0.0.1:8789/?token=<hex>` URL to inspect live metadata-only SSE requests/tool calls, pin/drain/clear-cooldown pool members, monitor `5h`/`7d` utilization bars and `TlsDiagnostics`, edit/save `config.json` atomically, and ping installed backends.

2. **Rootless container mode (zero `CAP_NET_ADMIN` sidecar, `--cap-drop=ALL`)**:

   ```bash
   subrun container --rootless --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models
   ```

   For hardcoded port-443 Linux binaries without host root, see [`deploy/linux/ROOTLESS.md`](../deploy/linux/ROOTLESS.md) and `deploy/linux/rootless-netns.sh`.

3. **Native macOS Tier 5 transparent redirection (`pf` anchor / `NETransparentProxyProvider`)**:

   ```bash
   # Preview & syntax-check rules (no sudo required):
   ./deploy/macos/subrun-pf-redirect.sh --port 8443 --exclude-uid "$(id -u)" --dry-run
   # Or render directly from subrun:
   subrun macos-pf --port 8443 --exclude-uid "$(id -u)" --dry-run
   ```

   See [`deploy/macos/MACOS_TIER5.md`](../deploy/macos/MACOS_TIER5.md) for `sudo` load/flush steps and Apple Developer ID / NetworkExtension requirements.

## Troubleshooting & Verification

### Inspect live TLS handshake diagnostics

```bash
curl -sS http://127.0.0.1:8787/healthz
```

Response contains `status`, `backend`, and `tls_diagnostics` (`total_failures`, `by_category`, and the last `32` events in `recent`, metadata-only — never keys, headers, bodies, or private keys). Check `subrun serve` / `subrun exec` stderr for matching `WARN` lines.

| Category | Meaning | Remediation |
| --- | --- | --- |
| `unknown_ca` | Client sent TLS `UnknownCA` alert | Install `subrun-ca.pem` in client/guest trust store, or use Tier 1 `*_BASE_URL` |
| `certificate_unknown` | Client rejected ephemeral leaf cert | Same as above; check if binary pins certs or embeds static `rustls-tls-webpki-roots` |
| `bad_certificate` | Client rejected leaf as invalid | Verify clock skew and CA trust store install (`install-guest-ca.sh`) |
| `handshake_eof` | Client disconnected before sending alert | Common immediately after rejecting an untrusted CA; apply same checks above |
| `other_tls_error` | Other rustls alert / IO error | Re-run with `--verbose` and inspect `alert_detail` (`alert:*`, `rustls:*`, `io:*`) |

Certificate-pinned binaries and static `rustls-tls-webpki-roots` binaries cannot trust an ephemeral MITM CA; use Tier 1 `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` where supported.

### Handle HTTP `429` and `Retry-After` cooldowns

When all pool members are in cooldown or at `>= 90%` rolling quota, `subrun` returns HTTP `429` (`type: "rate_limit_error"`) with a `Retry-After: <seconds>` header (minimum `1`):

- Explicit `RateLimited { retry_after_secs }` sets cooldown to `max(retry_after_secs, 1)` seconds.
- HTTP `429`/`529` or error text containing `429`, `rate_limit`, `rate limit`, `too many requests`, `overloaded`, `quota`, or `resource_exhausted` triggers `default_cooldown_secs` (default `60`).
- Other pre-stream failures trigger a transient cooldown of `min(15, default_cooldown_secs)` seconds.
- Fix: wait for `Retry-After`, add another backend to `--pool`, or adjust `quotas` / `default_cooldown_secs` in `config.json`.

### Run automated and live smoke checks

```bash
# Unit + integration tests (111 Rust tests + 8 Node tests)
cargo test
cargo clippy --all-targets -- -D warnings
node --test extensions/subrun-lm-bridge/test/server.test.mjs

# Live smoke scripts (require logged-in host CLI; phase 2 & 4 require Docker/OrbStack)
SUBRUN_SMOKE_BACKENDS="claude" SUBRUN_SMOKE_BRIDGES="mcp xml auto" ./scripts/smoke_phase1.sh
./scripts/smoke_phase2.sh claude          # or SUBRUN_SMOKE_BACKEND=copilot
./scripts/smoke_phase3.sh                 # auto-detects installed claude/copilot/agy
./scripts/smoke_phase4.sh claude          # or SUBRUN_SMOKE_BACKEND=copilot
```

Note: `scripts/smoke_phase1.sh` reads `SUBRUN_SMOKE_BACKENDS` and `SUBRUN_SMOKE_BRIDGES`; `scripts/smoke_phase2.sh` and `scripts/smoke_phase4.sh` take an optional positional backend arg (or `SUBRUN_SMOKE_BACKEND`, default `claude`); `scripts/smoke_phase3.sh` takes no backend arg and uses all installed `claude`/`copilot`/`agy` CLIs.
