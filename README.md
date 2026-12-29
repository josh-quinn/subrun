<!-- generated-by: gsd-doc-writer -->
# subrun

Run unmodified, API-key-only AI tools (Python, Node.js, Go, Rust, Electron, and containers like `ARTEX`) against your local official AI subscriptions without forking upstream repos or exposing real credentials to untrusted targets.

## Prerequisites

- **Rust toolchain** (`edition = "2024"`, `cargo`) to build `subrun` from source
- **At least one local subscription backend** (logged in on the trusted host):
  - `claude` CLI (Claude Code subscription login)
  - `copilot` CLI (`copilot --acp`)
  - `agy` CLI (`agy acp`)
  - VS Code `>= 1.95.0` with [`extensions/subrun-lm-bridge`](extensions/subrun-lm-bridge/README.md) (`vscode-lm`)
- **Optional**: Docker / OrbStack (for `subrun container`, default sidecar `nicolaka/netshoot:v0.14`) and Node.js (to run `extensions/subrun-lm-bridge` tests)

## Install

```bash
cargo build --release
# Binary: ./target/release/subrun

# Or install onto PATH:
cargo install --path .
```

Package manifest version in `Cargo.toml` is `0.1.0`; run `subrun --version` to verify installation.

## 60-Second Quickstarts

All 5 subcommands accept `--verbose` (switches default log filter from `info` to `debug`, overridable via `RUST_LOG`). Run `subrun <subcommand> --help` for full option lists.

### 1. `subrun exec` — Run a local CLI or Electron app

```bash
subrun exec --backend claude -- python3 fixtures/hostile_openai.py --stream
```

Forces Tier 2 TLS MITM only (omits `OPENAI_BASE_URL` and `ANTHROPIC_BASE_URL`) with `--mitm-only`, injects Chromium proxy + SPKI pin flags with `--electron`, and disables Node/Python Tier 3 hooks with `--no-tier3-hooks`.

### 2. `subrun container` — Run an unmodified container

```bash
subrun container --backend claude -- --rm kalilinux/kali-rolling:latest <cmd...>
```

Starts ephemeral host listeners (`--bind-host 0.0.0.0` by default) and a `NET_ADMIN` sidecar (`nicolaka/netshoot:v0.14`) that DNATs TCP port `443` to the host transparent TLS SNI listener, while keeping the target container unprivileged.

### 3. `subrun serve` — Persistent HTTP + MITM + transparent + Unix-socket proxy

```bash
subrun serve --pool claude,copilot,agy --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788
```

Prints copy-paste host shell, Docker/OrbStack, and Qubes wiring snippets. Add `--transparent-bind 0.0.0.0:8443` for direct TLS SNI interception or `--unix-bind /tmp/subrun-sock/subrun.sock --unix-mode 0600 --unix-target mitm` for host-to-VM transport.

### 4. `subrun bridge-stdio` — Bridge stdin/stdout to a local endpoint

```bash
subrun bridge-stdio --connect 127.0.0.1:8788
# Or Unix domain socket:
subrun bridge-stdio --connect /tmp/subrun-sock/subrun.sock
```

Used inside `qrexec` RPC handlers (`deploy/qubes/qubes-rpc/subrun.Proxy`) and hypervisor stdio tunnels.

### 5. `subrun bridge-listen` — Forward local TCP to a Unix socket or stdio command

```bash
# To a shared host Unix socket:
subrun bridge-listen --bind 127.0.0.1:8788 --unix-connect /tmp/subrun-sock/subrun.sock

# To a per-connection stdio command (no shell expansion, default max 64 connections):
subrun bridge-listen --bind 127.0.0.1:8788 --max-connections 64 --exec "qrexec-client-vm sys-ai subrun.Proxy"
```

## Security Model

- **Zero real credentials in targets**: Untrusted processes, containers, and guest VMs receive only the dummy key `sk-subrun-local` and narrow proxy endpoints. Real subscription logins stay on the trusted host.
- **In-memory CA private key**: Only public certificates (`subrun-ca.pem`, `subrun-ca-bundle.pem`, mode `0644` inside `0755` dir) are written to disk; the ephemeral Root CA private key never leaves process memory.
- **Allowlisted selective MITM**: Only `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` terminate TLS. Both non-AI `CONNECT` passthrough (`HTTP/1.1 403 Forbidden` when blocked; `502 Bad Gateway` on resolve/connect failure) and transparent non-AI passthrough enforce `is_blocked_passthrough_ip` (rejecting private, loopback, link-local, broadcast, `0.0.0.0/8`, multicast, IPv6 unspecified/loopback/link-local/ULA, and IPv4-mapped IPv6 destinations) plus `is_self_listener_target` by default (`MitmConfig::default().allow_private_passthrough == false`) before raw `copy_bidirectional` tunneling.
- **Container hardening**: `subrun container` rejects `--privileged`, `--network`/`--net`, `--env-file`, `--cap-add=NET_ADMIN|ALL`, non-dummy protected API keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`), and host credential mounts (`/`, `$HOME`, `~`, `/Users`, `/Users/<user>`, and `.claude`/`.copilot`/`.gemini`/`.aws`/`.ssh`/`.config`).
- **Fail-closed Unix & bridge bounds**: `--unix-mode` rejects `0000`, `> 0777`, and world-writable modes (`0o002`); `--unix-bind` refuses to unlink non-socket files; `bridge-listen` caps concurrency (`--max-connections`, default `64`) and parses `--exec` without a shell.

## Documentation

- [docs/RUNBOOK.md](docs/RUNBOOK.md) — End-to-end architecture, macOS/Docker/pooling/Qubes/VM workflows, diagnostics, and smoke checks
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — Complete `config.json` schema, CLI/env/config precedence, quota math, and injected env vars
- [deploy/qubes/QUBES.md](deploy/qubes/QUBES.md) — Qubes OS `ProxyVM`, air-gapped `qrexec`, and Lima/QEMU/OrbStack Unix-socket deployment kit
- [extensions/subrun-lm-bridge/README.md](extensions/subrun-lm-bridge/README.md) — Zero-dependency loopback VS Code `vscode.lm` extension setup
- [DESIGN.md](DESIGN.md) — Current v1.0 architecture design and accepted implementation decisions
