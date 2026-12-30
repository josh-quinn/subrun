# subrun

[![CI](https://github.com/josh-quinn/subrun/actions/workflows/ci.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/ci.yml)
[![Security](https://github.com/josh-quinn/subrun/actions/workflows/security.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/security.yml)
[![CodeQL](https://github.com/josh-quinn/subrun/actions/workflows/codeql.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/codeql.yml)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/josh-quinn/subrun/badge)](https://scorecard.dev/viewer/?uri=github.com/josh-quinn/subrun)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/19039/badge)](https://www.bestpractices.dev/projects/19039)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust Edition 2024](https://img.shields.io/badge/Rust-edition%202024-orange.svg)](Cargo.toml)
[![Release](https://img.shields.io/github/v/release/josh-quinn/subrun?display_name=tag)](https://github.com/josh-quinn/subrun/releases)

`subrun` lets you run unmodified, API-key-only AI tools (Python, Node.js, Go, Rust, Electron apps, Docker containers, and isolated VMs) against your existing local AI subscriptions without forking those tools and without giving them real credentials.

Supported local backends: `claude`, `copilot` (`--acp`), `agy` (`acp`), `codex-acp`, `gemini`, VS Code `vscode.lm` ([`extensions/subrun-lm-bridge`](extensions/subrun-lm-bridge/README.md)), and optional loopback Ollama or LM Studio pre-routing (`local_preroute`).

## How it works in one paragraph

Untrusted targets receive only the dummy key `sk-subrun-local`. `subrun` intercepts traffic only for `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` using an in-memory ephemeral Root CA, translates OpenAI (`/v1/chat/completions`, `/v1/responses`), Anthropic (`/v1/messages`), and Google Gemini (`generateContent`, `streamGenerateContent`) requests into one canonical format, and routes them across your local subscriptions with tool bridging, rolling quota shedding, pre-stream failover, and a loopback-only web Control Plane (`--ui`). See [How subrun works](docs/HOW-IT-WORKS.md) for the full explanation.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/subrun-architecture-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/diagrams/subrun-architecture-light.svg" />
  <img alt="subrun system architecture showing trust boundaries, selective TLS interception, protocol router, quota pool, and local subscription backends" src="docs/diagrams/subrun-architecture-light.svg" />
</picture>

*Generated with Archify from source symbols. See [DESIGN.md](DESIGN.md) and [docs/adr/README.md](docs/adr/README.md) for architecture decisions.*

### Codebase map

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/map.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/map-light.png" />
  <img alt="subrun visual codebase map generated with show-my-code" src="docs/assets/map-light.png" />
</picture>

*Also available as vector SVG ([`docs/assets/map.svg`](docs/assets/map.svg)) and a one-page engineering overview ([`docs/assets/report.pdf`](docs/assets/report.pdf)).*

## Interception tiers

| Tier | Mechanism | Covers | Notes |
| --- | --- | --- | --- |
| **Tier 1** | Base URL env vars (`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`) plus `sk-subrun-local` | Well-behaved SDKs and CLIs (`llm`, `mods`, `aichat`) | No TLS termination needed |
| **Tier 2** | Allowlisted HTTPS `CONNECT` MITM plus ephemeral Root CA (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`) | Tools with hardcoded upstream URLs (Python, Node, Rust, Go) | Non-AI hosts tunnel untouched; SSRF guard blocks non-global IPs |
| **Tier 3** | Runtime hooks (`NODE_OPTIONS` `undici`, Python `sitecustomize.py`) plus `--electron` SPKI pin | Node, Python, and Electron apps that ignore proxy env vars or bundle CAs | Desktop-scheme CORS (`vscode-file://`, `app://`) |
| **Tier 4** | Transparent TLS SNI (`NET_ADMIN` sidecar, `--rootless`, `unshare -Urn` + `slirp4netns`/`graftcp`, Qubes `ProxyVM`, `qrexec`, `--unix-bind`) | Docker, OrbStack, Kali containers, rootless Linux binaries, and air-gapped VMs | Drops UDP/443 (QUIC) to prevent HTTP/3 bypass |
| **Tier 5** | Native macOS transparent redirector (`subrun macos-pf` scoped `pf` anchor and `NETransparentProxyProvider`) | Compiled macOS binaries outside containers that ignore proxy env vars | Scoped strictly to resolved public AI host IPs with `user != <uid>` |

## Prerequisites

- **Rust toolchain** (`edition = "2024"`, `cargo`) to build from source.
- **At least one logged-in local backend** on the trusted host: `claude`, `copilot`, `agy`, `codex-acp`, `gemini`, or VS Code 1.95.0 or newer with [`extensions/subrun-lm-bridge`](extensions/subrun-lm-bridge/README.md).
- **Optional:** Docker or OrbStack for `subrun container` (default sidecar `nicolaka/netshoot:v0.14`), Ollama or LM Studio on loopback for `local_preroute`, and Node.js 22 or newer to run VS Code bridge tests.

## Install

### Build from source

```bash
cargo build --release
cargo install --path .
subrun --version
```

### Download and verify a prebuilt release

Tagged releases publish tarballs for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu` with SHA-256 checksums, an SPDX SBOM, and GitHub build provenance attestations:

```bash
sha256sum -c checksums.txt --ignore-missing
gh attestation verify subrun-<target>.tar.gz --repo josh-quinn/subrun
```

See [RELEASING.md](RELEASING.md) for full release verification steps.

## Quickstart commands

All 6 subcommands (`exec`, `container`, `serve`, `bridge-stdio`, `bridge-listen`, `macos-pf`) accept `--verbose` to switch the default log filter from `info` to `debug`. Run `subrun <subcommand> --help` for full option lists, or follow the step-by-step [Getting started tutorial](docs/GETTING-STARTED.md).

### 1. Run a local CLI or Electron app (`subrun exec`)

```bash
subrun exec --backend claude -- python3 fixtures/hostile_openai.py --stream
```

Pass `--mitm-only` to strip base URL env vars and force Tier 2 TLS MITM, `--electron` to inject Chromium proxy and SPKI pin flags, or `--no-tier3-hooks` to disable Node and Python preload hooks.

### 2. Run an unmodified container (`subrun container`)

```bash
subrun container --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models
# Or rootless mode (zero CAP_NET_ADMIN sidecar, --cap-drop=ALL):
subrun container --rootless --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models
```

### 3. Start a persistent proxy and Control Plane UI (`subrun serve`)

```bash
subrun serve --pool claude,copilot,agy --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788 --ui 127.0.0.1:8789
```

Open the printed `http://127.0.0.1:8789/#token=<hex>` URL to inspect live metadata-only traffic, pin or drain pool backends, view TLS diagnostics, and edit `config.json`. Add `--transparent-bind 0.0.0.0:8443` for direct TLS SNI interception or `--unix-bind /tmp/subrun-sock/subrun.sock --unix-mode 0600 --unix-target mitm` for host-to-VM transport.

### 4. Bridge stdin/stdout to a local endpoint (`subrun bridge-stdio`)

```bash
subrun bridge-stdio --connect 127.0.0.1:8788
subrun bridge-stdio --connect /tmp/subrun-sock/subrun.sock
```

### 5. Forward local TCP to a Unix socket or stdio command (`subrun bridge-listen`)

```bash
subrun bridge-listen --bind 127.0.0.1:8788 --unix-connect /tmp/subrun-sock/subrun.sock
subrun bridge-listen --bind 127.0.0.1:8788 --max-connections 64 --exec "qrexec-client-vm sys-ai subrun.Proxy"
```

### 6. Render scoped macOS Tier 5 `pf` rules (`subrun macos-pf`)

```bash
subrun macos-pf --port 8443 --exclude-uid "$(id -u)" --dry-run
```

## Security model

- **Zero real credentials in targets.** Untrusted processes, containers, and guest VMs receive only `sk-subrun-local`. Real subscription logins stay on the trusted host.
- **In-memory CA private key.** The ephemeral Root CA (`BasicConstraints::Constrained(0)`, 7-day validity) keeps its private key strictly in memory and writes only public PEM certificates atomically (`0644`).
- **Allowlisted selective MITM and SSRF defense.** Only `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` terminate TLS. Non-AI passthrough restricts ports to `443` and `8443`, rejects IP-literal SNI, and blocks all non-global IPv4 and IPv6 ranges by default (`allow_private_passthrough = false`).
- **Fail-closed container hardening.** `subrun container` rejects host-escape flags (`--privileged`, `--network`, `--pid`, `--ipc`, `--uts`, `--userns`, `--cgroupns`, `--device`, `--volumes-from`, `--sysctl`, `--gpus`, `--runtime`, `--cap-add`, unsafe `--security-opt`, unrecognized flags), user `-e` proxy/CA/base-URL overrides, 16 protected API keys, and host/credential mounts after symlink canonicalization.
- **Isolated Control Plane UI.** `--ui` refuses non-loopback binds, uses URL-fragment `/#token=...` bootstrap with Bearer-only `fetch` SSE streaming, enforces loopback `Host` and same-port `Origin` checks, serves strict `default-src 'self'; script-src 'self'; style-src 'self'` CSP, and records metadata only.
- **Zero `unsafe` Rust.** CI fails if `unsafe` appears anywhere under `src/` or `tests/`.

Report security vulnerabilities privately via [GitHub Private Vulnerability Reporting](https://github.com/josh-quinn/subrun/security/advisories/new) (see [SECURITY.md](SECURITY.md)).

## Documentation

- [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md): zero-to-first-working-call tutorial
- [docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md): trust zones, 5 interception tiers, tool bridging, and routing explained
- [docs/RUNBOOK.md](docs/RUNBOOK.md): task-oriented guides for macOS, Electron, Docker, pooling, Control UI, Qubes/VMs, and troubleshooting
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md): full CLI, `config.json`, environment variable, HTTP route, and backend reference
- [deploy/linux/ROOTLESS.md](deploy/linux/ROOTLESS.md), [deploy/macos/MACOS_TIER5.md](deploy/macos/MACOS_TIER5.md), and [deploy/qubes/QUBES.md](deploy/qubes/QUBES.md): platform deployment guides
- [extensions/subrun-lm-bridge/README.md](extensions/subrun-lm-bridge/README.md): VS Code `vscode.lm` bridge setup
- [docs/SECURITY_ASSESSMENT.md](docs/SECURITY_ASSESSMENT.md), [DESIGN.md](DESIGN.md), and [docs/adr/README.md](docs/adr/README.md): threat model and architecture decisions

## Contributing and license

- Bug reports and feature requests: [GitHub Issues](https://github.com/josh-quinn/subrun/issues)
- Governance and maintainer roles: [GOVERNANCE.md](GOVERNANCE.md)
- Contribution workflow, DCO sign-off, and Conventional Commits: [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- Changelog: [CHANGELOG.md](CHANGELOG.md)
- Licensed under the [Apache License, Version 2.0](LICENSE).
