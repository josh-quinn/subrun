# subrun operator runbook

Task-oriented recipes for running `subrun` across macOS, Electron, Docker, Kali, multi-subscription pools, hybrid Ollama pre-routing, Qubes OS, and isolated VMs.

For first-time setup, see [Getting started](GETTING-STARTED.md). For architecture concepts, see [How subrun works](HOW-IT-WORKS.md). For exact flags and defaults, see [Configuration reference](CONFIGURATION.md).

## Recipe 1: Run native CLI tools and Electron apps on macOS

1. Run a standard CLI tool (Tier 1 base URLs, Tier 2 HTTPS MITM, and Tier 3 Node/Python hooks all active):

   ```bash
   subrun exec --backend claude -- python3 fixtures/hostile_openai.py --stream
   ```

2. Force Tier 2 TLS MITM only (removes `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, and `GOOGLE_GEMINI_BASE_URL` so you can verify hardcoded HTTPS interception):

   ```bash
   subrun exec --backend copilot --mitm-only -- node fixtures/hostile_node.mjs --stream
   ```

3. Run an Electron or Chromium desktop app with automatic proxy and ephemeral CA SPKI pin flags:

   ```bash
   subrun exec --backend agy --electron -- /Applications/MyApp.app/Contents/MacOS/MyApp
   ```

   `subrun` injects `--proxy-server=http://127.0.0.1:<mitm_port>`, `--proxy-bypass-list=127.0.0.1;localhost`, and `--ignore-certificate-errors-spki-list=<sha256-base64>`, skipping any flag already present in your command.

4. Disable Tier 3 runtime hooks (`NODE_OPTIONS` preload and Python `sitecustomize.py`) when isolating a hook conflict:

   ```bash
   subrun exec --backend claude --no-tier3-hooks -- <cmd...>
   ```

5. Override tool bridging (`auto` uses MCP then XML; `mcp` forces MCP; `xml` forces `<tool_call>` XML framing and keeps warm `claude` `stream-json` sessions active during tool turns):

   ```bash
   subrun exec --backend claude --tool-bridge xml -- python3 fixtures/tool_openai.py
   ```

   Temporary CA and hook directories are removed automatically when the child exits.

## Recipe 2: Run unmodified Docker, OrbStack, and Kali containers

### Sidecar mode (intercepts hardcoded port 443 traffic)

```bash
subrun container --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models
```

How it works:

- Host opens 3 ephemeral listeners (`http`, `mitm`, `transparent`) on `--bind-host` (default `0.0.0.0`).
- A temporary sidecar container (`subrun-net-<uuid>`, default image `nicolaka/netshoot:v0.14`) receives `--cap-add=NET_ADMIN`, redirects TCP port `443` to the host transparent TLS SNI listener, and drops UDP port `443` (QUIC) so clients cannot bypass interception over HTTP/3.
- Your target container shares the sidecar's network namespace (`--network=container:<sidecar>`) with zero extra capabilities, read-only public CA mounts, and dummy keys (`sk-subrun-local`).

### Rootless mode (zero `CAP_NET_ADMIN` sidecar, `--cap-drop=ALL`)

When your container tools honor `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`, or `HTTPS_PROXY`, skip the sidecar entirely:

```bash
subrun container --rootless --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models
```

### Container arguments blocked fail-closed

Before Docker runs, `subrun container` rejects:

- Host-escape and network flags: `--privileged`, `--network`/`--net`, `--pid`, `--ipc`, `--uts`, `--userns`, `--cgroupns`, `--volumes-from`, `--device`, `--sysctl`, `--gpus`, `--runtime`, `--env-file`, any `--cap-add`, unsafe `--security-opt`, `--add-host` targeting `host.docker.internal` or allowlisted AI domains, and unrecognized flags.
- User `-e` overrides of proxy, CA, base URL, or 16 protected API key variables (any value other than `sk-subrun-local`).
- Host and credential bind mounts (`-v` or `--mount`, checked after symlink canonicalization): `/`, `/etc`, `/proc`, `/sys`, `/dev`, `/var/run`, `/run`, `docker.sock`, `/root`, bare `/tmp`, `/home`, `$HOME`, `/Users`, `/Users/<user>`, `/System/Volumes/Data/Users`, and 13 sensitive home subdirectories (`.claude`, `.copilot`, `.gemini`, `.aws`, `.ssh`, `.config`, `.docker`, `.kube`, `.gnupg`, `.npmrc`, `.netrc`, `.git-credentials`, `.pypirc`).

### Cleanup verification

`SidecarGuard` removes both `subrun-net-<uuid>` and generated target containers on normal exit, `Ctrl-C`, and `SIGTERM`. If you pass a custom `--name <name>` before the image, pass `--rm` or remove `<name>` yourself. Check for leftover sidecars with:

```bash
docker ps -a --filter name=subrun-net-
```

## Recipe 3: Pool subscriptions, set aliases, and enable hybrid local pre-routing

1. Copy [`config.example.json`](../config.example.json) to `~/.config/subrun/config.json`:

   ```bash
   mkdir -p ~/.config/subrun
   cp config.example.json ~/.config/subrun/config.json
   ```

2. Edit `pool` to list your installed backends in priority order (`claude`, `copilot`, `agy`, `codex-acp`, `gemini`, `vscode-lm`).
3. Optional: to send short plain-text turns to a local Ollama or LM Studio server before touching paid subscriptions, set `local_preroute.enabled` to `true`, point `local_preroute.url` to your loopback endpoint (for example `http://127.0.0.1:11434/v1/chat/completions`), and set `local_preroute.model`.
4. Start `subrun serve`:

   ```bash
   subrun serve --ui 127.0.0.1:8789
   ```

   If the local server is stopped or a request carries tools, images, or structured output (unless enabled), `subrun` falls back cleanly before streaming begins.

## Recipe 4: Connect the VS Code `vscode.lm` bridge extension

1. Open VS Code with the local extension loaded:

   ```bash
   code --extensionDevelopmentPath="$PWD/extensions/subrun-lm-bridge"
   ```

2. In the VS Code Command Palette, run **Subrun LM Bridge: Start**. If `subrunLmBridge.token` is empty, the extension generates a 32-byte random hex token and stores it in VS Code `SecretStorage` (VS Code's OS keychain-backed credential store).
3. Run **Subrun LM Bridge: Copy Bearer Token**, then export it in your shell:

   ```bash
   export SUBRUN_VSCODE_LM_TOKEN="<paste-copied-token>"
   subrun exec --backend vscode-lm -- python3 fixtures/hostile_openai.py --stream
   ```

See [`extensions/subrun-lm-bridge/README.md`](../extensions/subrun-lm-bridge/README.md) for permanent install steps and security controls.

## Recipe 5: Operate the Control Plane dashboard (`--ui`)

Start `subrun serve` with `--ui` bound strictly to a loopback address:

```bash
subrun serve --pool claude,copilot,gemini --ui 127.0.0.1:8789
```

Open the printed URL (`http://127.0.0.1:8789/#token=<64-hex-chars>`). The `#token=...` URL fragment is stored in `sessionStorage` only after server verification and removed from your browser address bar immediately.

Use the left navigation rail (keyboard `ArrowUp` / `ArrowDown` supported) to switch between five views:

1. **Live Traffic.** Filter metadata-only requests by text, wire protocol, or errors. Click any row to inspect its Request ID, routing decision (Subscription vs Local Pre-Route), latency, token split, stop reason, and tool names in the persistent **Request Inspector**.
2. **Pool & Quotas.** Inspect rolling 5-hour and 7-day quota bars, active cooldown timers, and ping latency. Click **Pin**, **Drain**, **Clear Cooldown**, or **Ping** without restarting `subrun`.
3. **TLS Diagnostics.** View handshake failure counts by category and copy exact remediation steps with **Copy Fix**.
4. **Config & Aliases.** Edit pool membership, failover timing, VS Code LM settings, hybrid local pre-routing, and model aliases in **Structured Form** mode or switch to **Raw JSON** mode for quota windows. Click **Validate & Save** for an atomic `0600` write.
5. **Hybrid Pre-Routing.** Check live local pre-routing status, endpoint URL, model, and threshold flags.

## Recipe 6: Deploy on rootless Linux, macOS Tier 5, Qubes OS, and VMs

- **Rootless Linux binaries (no host `root`, no `CAP_NET_ADMIN`):** See [`deploy/linux/ROOTLESS.md`](../deploy/linux/ROOTLESS.md).
- **Native macOS binaries outside Docker (`pf` anchor or `NETransparentProxyProvider`):** See [`deploy/macos/MACOS_TIER5.md`](../deploy/macos/MACOS_TIER5.md).
- **Qubes OS `ProxyVM`, air-gapped `qrexec`, and Lima/QEMU Unix sockets:** See [`deploy/qubes/QUBES.md`](../deploy/qubes/QUBES.md).

## Recipe 7: Diagnose TLS failures and HTTP `429` cooldowns

### Check live TLS handshake failures

Query `/healthz` or open the **TLS Diagnostics** view in the Control Plane:

```bash
curl -sS http://127.0.0.1:8787/healthz
```

| Category | Cause | Action |
| --- | --- | --- |
| `unknown_ca` | Client sent a TLS `UnknownCA` alert. | Install `subrun-ca.pem` in the client or guest trust store, or use Tier 1 `*_BASE_URL`. |
| `certificate_unknown` | Client rejected the ephemeral leaf certificate. | Check trust store install. Binaries that pin upstream certs or bundle static `rustls-tls-webpki-roots` cannot trust a MITM CA; use Tier 1 base URLs where supported. |
| `bad_certificate` | Client rejected the certificate as invalid. | Verify system clock accuracy and re-install `subrun-ca.pem`. |
| `handshake_eof` | Client closed the TCP connection during TLS handshake. | Usually follows a rejected CA; apply the `unknown_ca` checks above. |
| `other_tls_error` | Other TLS or IO error. | Re-run with `--verbose` and check `alert_detail` on `stderr`. |

### Handle HTTP `429` and `Retry-After` cooldowns

When every pool member is in cooldown or at or above 90% rolling quota, `subrun` returns HTTP `429` with `Retry-After: <seconds>` (minimum `1`).

- Rate-limit detection ignores `InvalidRequest` and `SpawnFailed` errors and requires explicit HTTP `429` / `529` status or rate-limit phrases (`http 429`, `status 429`, `rate limit`, `too many requests`, `overloaded`, `quota exceeded`, `resource_exhausted`).
- To recover immediately, add another backend to `pool`, click **Clear Cooldown** in the Control Plane, or increase `quotas` in `config.json`.

### Run automated and live verification checks

```bash
# Full local verification suite (fmt, clippy, 141 Rust tests, 10 Node tests, shellcheck, gitleaks)
make check

# Live end-to-end smoke scripts (require logged-in host CLIs; phase 2 and 4 require Docker/OrbStack)
SUBRUN_SMOKE_BACKENDS="claude" SUBRUN_SMOKE_BRIDGES="mcp xml auto" ./scripts/smoke_phase1.sh
./scripts/smoke_phase2.sh claude
./scripts/smoke_phase3.sh
./scripts/smoke_phase4.sh claude
```
