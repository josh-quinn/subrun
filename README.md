# subrun

[![CI](https://github.com/josh-quinn/subrun/actions/workflows/ci.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/ci.yml)
[![Security](https://github.com/josh-quinn/subrun/actions/workflows/security.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/security.yml)
[![CodeQL](https://github.com/josh-quinn/subrun/actions/workflows/codeql.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/codeql.yml)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/josh-quinn/subrun/badge)](https://scorecard.dev/viewer/?uri=github.com/josh-quinn/subrun)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/19039/badge)](https://www.bestpractices.dev/projects/19039)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust Edition 2024](https://img.shields.io/badge/Rust-edition%202024-orange.svg)](Cargo.toml)
[![Release](https://img.shields.io/github/v/release/josh-quinn/subrun?display_name=tag)](https://github.com/josh-quinn/subrun/releases)

Run unmodified, API-key-only AI tools (Python, Node.js, Go, Rust, Electron, containers, and isolated VMs) against your local official AI subscriptions (`claude`, `copilot --acp`, `agy acp`, `codex-acp`, `gemini`, and VS Code `vscode.lm`, with optional local Ollama/LM Studio hybrid pre-routing) without forking upstream repos or exposing real credentials to untrusted targets.

## Architecture

Untrusted targets receive only the dummy key `sk-subrun-local`. `subrun` terminates TLS strictly for allowlisted AI API hosts (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`) using an in-memory ephemeral Root CA, translates OpenAI (`/v1/chat/completions` and `/v1/responses`), Anthropic (`/v1/messages`), and Google Gemini (`generateContent`/`streamGenerateContent`) requests — including streaming SSE, tool calls, JSON schemas, reasoning signatures, and bounded base64 images — into a canonical IR, and routes them across your local subscription backends with quota shedding, failover, and an isolated loopback web control plane (`--ui`).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/subrun-architecture-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/diagrams/subrun-architecture-light.svg" />
  <img alt="subrun system architecture showing trust boundaries, selective TLS interception, protocol router, quota pool, and local subscription backends" src="docs/diagrams/subrun-architecture-light.svg" />
</picture>

*Generated with Archify from verified source symbols. See [DESIGN.md](DESIGN.md) and [docs/adr/README.md](docs/adr/README.md) for design decisions.*

### Codebase Map

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/map.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/map-light.png" />
  <img alt="subrun visual codebase map generated with show-my-code" src="docs/assets/map-light.png" />
</picture>

*Also available as vector SVG ([`docs/assets/map.svg`](docs/assets/map.svg)) and a one-page printable engineering overview ([`docs/assets/report.pdf`](docs/assets/report.pdf)).*

## Interception Tiers

| Tier | Mechanism | Covers | Notes |
| --- | --- | --- | --- |
| **Tier 1** | Base URL + dummy API key env (`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `sk-subrun-local`) | Well-behaved SDKs and CLIs (`llm`, `mods`, `aichat`) | Zero TLS termination needed |
| **Tier 2** | Allowlisted HTTPS `CONNECT` MITM + ephemeral Root CA (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`) | Tools with hardcoded upstream URLs (Python, Node, Rust, Go) | Non-AI hosts tunnel untouched; SSRF guard blocks private/loopback IPs |
| **Tier 3** | Runtime hooks (`NODE_OPTIONS` `undici`/`fetch`, Python `sitecustomize`) + Chromium/Electron `--electron` SPKI pin | Bundled CA / non-proxy-aware Node, Python, and Electron apps | Ephemeral leaf SPKI pin + desktop-scheme CORS (`vscode-file://`, `app://`) |
| **Tier 4** | Transparent TLS SNI interception (`NET_ADMIN` netshoot sidecar, rootless `unshare -Urn` + `slirp4netns`/`graftcp`, Qubes `ProxyVM` `nftables`, `qrexec`/Unix sockets) | Unprivileged Docker/OrbStack/Kali containers, rootless Linux binaries, and air-gapped VMs | `--rootless` drops all caps (`--cap-drop=ALL`) with zero `NET_ADMIN` sidecar |
| **Tier 5** | Native macOS transparent redirector (scoped `pf` anchor `subrun macos-pf` + `NETransparentProxyProvider` System Extension) | Stubborn host macOS binaries outside containers that ignore proxy env vars | Scoped strictly to resolved public IPs of the 3 allowlisted AI hosts (`user != <uid>`) |

## Prerequisites

- **Rust toolchain** (`edition = "2024"`, `cargo`) to build `subrun` from source
- **At least one local subscription backend** (logged in on the trusted host):
  - `claude` CLI (Claude Code subscription login)
  - `copilot` CLI (`copilot --acp`)
  - `agy` CLI (`agy acp`)
  - `codex-acp` CLI (Codex ACP) or Google `gemini` CLI
  - VS Code `>= 1.95.0` with [`extensions/subrun-lm-bridge`](extensions/subrun-lm-bridge/README.md) (`vscode-lm`)
  - Optional loopback Ollama / LM Studio server (`local_preroute` in `config.json`)
- **Optional**: Docker / OrbStack (for `subrun container`, default sidecar `nicolaka/netshoot:v0.14`) and Node.js `>= 22` (to run `extensions/subrun-lm-bridge` tests)

## Install

### Build from source

```bash
cargo build --release
# Binary: ./target/release/subrun

# Or install onto PATH:
cargo install --path .
subrun --version
```

### Download & verify a prebuilt release

Tagged releases publish `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu` tarballs with SHA-256 checksums, an SPDX SBOM, and GitHub build provenance attestations:

```bash
# Verify checksum
sha256sum -c checksums.txt --ignore-missing

# Verify Sigstore/GitHub build provenance attestation
gh attestation verify subrun-<target>.tar.gz --repo josh-quinn/subrun
```

See [RELEASING.md](RELEASING.md) for full release and verification details.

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
# Or rootless mode (zero CAP_NET_ADMIN sidecar, --cap-drop=ALL):
subrun container --rootless --backend claude -- --rm kalilinux/kali-rolling:latest <cmd...>
```

Starts ephemeral host listeners (`--bind-host 0.0.0.0` by default) and either a `NET_ADMIN` sidecar (`nicolaka/netshoot:v0.14`) that DNATs TCP port `443` to the host transparent TLS SNI listener, or `--rootless` direct unprivileged execution with `--cap-drop=ALL`.

### 3. `subrun serve` — Persistent HTTP + MITM + transparent + Unix-socket proxy + Control UI

```bash
subrun serve --pool claude,copilot,agy --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788 --ui 127.0.0.1:8789
```

Prints copy-paste host shell, Docker/OrbStack, and Qubes wiring snippets, plus a tokenized loopback-only dashboard URL (`--ui`). Add `--transparent-bind 0.0.0.0:8443` for direct TLS SNI interception or `--unix-bind /tmp/subrun-sock/subrun.sock --unix-mode 0600 --unix-target mitm` for host-to-VM transport.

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
- **Allowlisted selective MITM**: Only `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` terminate TLS. Non-AI `CONNECT` and transparent passthrough both enforce `is_blocked_passthrough_ip` (rejecting private, loopback, link-local, broadcast, `0.0.0.0/8`, multicast, IPv6 unspecified/loopback/link-local/ULA, and IPv4-mapped IPv6 destinations) plus `is_self_listener_target` by default (`allow_private_passthrough = false`).
- **Container hardening**: `subrun container` rejects `--privileged`, `--network`/`--net`, `--env-file`, `--cap-add=NET_ADMIN|ALL`, non-dummy protected API keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`), and host credential mounts (`/`, `$HOME`, `~`, `/Users`, `/Users/<user>`, and `.claude`/`.copilot`/`.gemini`/`.aws`/`.ssh`/`.config`).
- **Fail-closed Unix & bridge bounds**: `--unix-mode` rejects `0000`, `> 0777`, and world-writable modes (`0o002`); `--unix-bind` refuses to unlink non-socket files; `bridge-listen` caps concurrency (`--max-connections`, default `64`) and parses `--exec` without a shell.
- **Zero `unsafe` Rust**: CI enforces zero `unsafe` blocks across `src/` and `tests/`.

Report security vulnerabilities privately via [GitHub Private Vulnerability Reporting](https://github.com/josh-quinn/subrun/security/advisories/new) (see [SECURITY.md](SECURITY.md)).

## Documentation

- [docs/README.md](docs/README.md) — Documentation index and secure-use checklist
- [docs/RUNBOOK.md](docs/RUNBOOK.md) — End-to-end architecture, macOS/Docker/pooling/Qubes/VM workflows, diagnostics, and smoke checks
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — Complete `config.json` schema, CLI/env/config precedence, quota math, and injected env vars
- [deploy/qubes/QUBES.md](deploy/qubes/QUBES.md) — Qubes OS `ProxyVM`, air-gapped `qrexec`, and Lima/QEMU/OrbStack Unix-socket deployment kit
- [deploy/linux/ROOTLESS.md](deploy/linux/ROOTLESS.md) & [deploy/macos/MACOS_TIER5.md](deploy/macos/MACOS_TIER5.md) — Rootless non-`CAP_NET_ADMIN` Linux netstack and native macOS Tier 5 transparent interception guides
- [extensions/subrun-lm-bridge/README.md](extensions/subrun-lm-bridge/README.md) — Zero-dependency loopback VS Code `vscode.lm` extension setup
- [DESIGN.md](DESIGN.md), [docs/SECURITY_ASSESSMENT.md](docs/SECURITY_ASSESSMENT.md), & [docs/adr/README.md](docs/adr/README.md) — Architecture design, threat model, and ADRs

## Contributing & License

- Feedback and bug reports: [GitHub Issues](https://github.com/josh-quinn/subrun/issues)
- Governance and maintainer roles: [GOVERNANCE.md](GOVERNANCE.md)
- Contribution guide, dependency policy, DCO sign-off, and commit conventions: [CONTRIBUTING.md](CONTRIBUTING.md) & [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- Changelog: [CHANGELOG.md](CHANGELOG.md)
- Licensed under the [Apache License, Version 2.0](LICENSE).
