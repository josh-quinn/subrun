# subrun

**Run any API-key AI tool on the subscriptions you already pay for. Keep every real credential off the target.**

[![CI](https://github.com/josh-quinn/subrun/actions/workflows/ci.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/ci.yml)
[![Security](https://github.com/josh-quinn/subrun/actions/workflows/security.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/security.yml)
[![CodeQL](https://github.com/josh-quinn/subrun/actions/workflows/codeql.yml/badge.svg)](https://github.com/josh-quinn/subrun/actions/workflows/codeql.yml)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/josh-quinn/subrun/badge)](https://scorecard.dev/viewer/?uri=github.com/josh-quinn/subrun)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/19039/badge)](https://www.bestpractices.dev/projects/19039)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust Edition 2024](https://img.shields.io/badge/Rust-edition%202024-orange.svg)](Cargo.toml)
[![Release](https://img.shields.io/github/v/release/josh-quinn/subrun?display_name=tag)](https://github.com/josh-quinn/subrun/releases)

Prefix your command with `subrun`. Your agent, CLI, Electron app, Docker container, or VM keeps calling OpenAI, Anthropic, or Google Gemini endpoints with zero code changes, while `subrun` routes each request locally through your official signed-in subscriptions and hands the target process only a throwaway dummy key (`sk-subrun-local`).

```bash
# Run any local script, CLI, or agent with zero code changes
subrun exec --backend claude -- python3 your_agent.py

# Run an unmodified container with zero real API keys inside it
subrun container --backend claude -- --rm kalilinux/kali-rolling:latest your-tool

# Pool multiple subscriptions with automatic failover and a live Control Plane UI
subrun serve --pool claude,copilot,gemini --ui 127.0.0.1:8789
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/control-plane-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/control-plane-light.png" />
  <img alt="subrun Control Plane UI showing live request telemetry, backend pool health, request stream, and metadata-only inspector" src="docs/assets/control-plane-dark.png" />
</picture>

*Embedded single-binary Control Plane (`--ui`): live metadata-only request inspector, pool pinning and draining, quota meters, TLS diagnostics, and atomic config editing. Zero prompts, tool arguments, or keys captured.*

## Why developers use subrun

You already pay for Claude, GitHub Copilot, Gemini, Codex, or VS Code language models. Then you install a new coding agent, Python script, desktop app, or security container that refuses to run without a separate `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` billed per token, or expects you to paste live production tokens into an untrusted environment.

`subrun` removes that tradeoff in one single Rust binary:

- **Zero forks and zero config to start.** Keep upstream tools, SDKs, and container images unmodified. `subrun` translates OpenAI (`/v1/chat/completions`, `/v1/responses`), Anthropic (`/v1/messages`), and Google Gemini (`generateContent`, `streamGenerateContent`) traffic, including streaming SSE, multi-turn tool calling, structured JSON outputs, and inline vision attachments.
- **Official local clients, never scraped tokens.** `subrun` invokes the vendor CLIs and IDE APIs you already authenticated on your workstation: `claude`, `copilot --acp`, `agy acp`, `codex-acp`, `gemini`, and VS Code's official `vscode.lm` API ([`extensions/subrun-lm-bridge`](extensions/subrun-lm-bridge/README.md)). It never extracts browser cookies, steals OAuth refresh secrets, reverse-engineers private endpoints, or relays traffic through third-party servers. Everything stays on `127.0.0.1` under your own local sessions.
- **Automatic subscription pooling and local offload.** Pass `--pool claude,copilot,gemini` to stick sessions to one backend, shed load at 90% of rolling 5-hour or 7-day quotas, and fail over before a stream begins on `429` rate limits. Add an optional loopback Ollama or LM Studio model (`local_preroute`) to handle short turns locally with automatic fail-open to your subscriptions.
- **Real credentials never cross the trust boundary.** Untrusted processes, containers, and guest VMs receive only `sk-subrun-local`. Even if a prompt-injected agent or hostile container reads every environment variable and file it can access, there are zero real API keys or subscription logins to steal.

## Security guarantees you can verify

Every defense in `subrun` is enforced in code and verified in CI:

- **RAM-only ephemeral Root CA.** The local CA (`BasicConstraints::Constrained(0)`, 7-day validity) keeps its private key strictly in memory and writes only public PEM certificates atomically (`0644`).
- **Strict 3-host interception and SSRF defense.** TLS terminates only for `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com`. All other HTTPS traffic tunnels untouched on ports `443` and `8443`, IP-literal SNI is rejected, and non-global IPv4 and IPv6 ranges are blocked by default (`allow_private_passthrough = false`).
- **Fail-closed container isolation.** `subrun container` validates every Docker argument before execution. It rejects host-escape flags (`--privileged`, `--network`, `--pid`, `--ipc`, `--uts`, `--userns`, `--cgroupns`, `--device`, `--volumes-from`, `--sysctl`, `--gpus`, `--runtime`, `--cap-add`, unsafe `--security-opt`, and unrecognized flags), blocks 16 protected API-key env vars and sensitive host mounts after symlink canonicalization, and drops UDP/443 QUIC so HTTP/3 cannot bypass interception. Run `--rootless` to drop `CAP_NET_ADMIN` altogether (`--cap-drop=ALL`).
- **Isolated, air-gapped Control Plane.** `--ui` refuses non-loopback binds, authenticates via a 256-bit CSPRNG session token scrubbed from the URL fragment (`/#token=...`), streams events over Bearer-only `fetch()`, checks loopback `Host` and same-port `Origin`, and enforces `default-src 'self'; script-src 'self'; style-src 'self'` with zero external CDN requests.
- **Zero `unsafe` Rust.** CI fails if `unsafe` appears anywhere under `src/` or `tests/`.

Report vulnerabilities privately through [GitHub Private Vulnerability Reporting](https://github.com/josh-quinn/subrun/security/advisories/new) (see [SECURITY.md](SECURITY.md) and [docs/SECURITY_ASSESSMENT.md](docs/SECURITY_ASSESSMENT.md)).

## Works across every tool and environment

Whether an app respects `OPENAI_BASE_URL` or hardcodes `https://api.openai.com` inside a compiled binary or container, `subrun` handles it:

| Environment | Command | How traffic is captured |
| --- | --- | --- |
| **SDKs and CLIs** (`llm`, `mods`, `aichat`, Python, Node) | `subrun exec --backend claude -- <cmd>` | Tier 1 base URL env vars (`OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`) plus `sk-subrun-local` |
| **Hardcoded HTTPS and Electron apps** | `subrun exec --backend claude --mitm-only --electron -- <app>` | Tier 2 allowlisted HTTPS `CONNECT` MITM plus Tier 3 runtime hooks (`NODE_OPTIONS`, `sitecustomize.py`, Chromium SPKI pin) |
| **Docker, OrbStack, and Kali containers** | `subrun container --backend claude -- --rm <image> <cmd>` | Tier 4 transparent TLS SNI sidecar (or `--rootless` with `--cap-drop=ALL` and zero `CAP_NET_ADMIN`) |
| **Multi-subscription pool and Control Plane** | `subrun serve --pool claude,copilot,gemini --ui 127.0.0.1:8789` | Persistent HTTP + MITM proxy with quota shedding, pre-stream failover, and live loopback web UI |
| **Air-gapped VMs, Qubes OS, and native macOS binaries** | `subrun serve --unix-bind ...`, `bridge-stdio`, `bridge-listen`, `macos-pf` | Unix sockets, `qrexec` stdio bridges, Qubes `ProxyVM`, and scoped macOS Tier 5 `pf` / `NETransparentProxyProvider` |

## Install

### Download a verified prebuilt binary

Tagged releases ship binaries for `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu`, and `aarch64-unknown-linux-gnu` with SHA-256 checksums, an SPDX SBOM, and GitHub build provenance attestations.

```bash
# Download from https://github.com/josh-quinn/subrun/releases, then verify:
sha256sum -c checksums.txt --ignore-missing
gh attestation verify subrun-<target>.tar.gz --repo josh-quinn/subrun
```

### Build from source

Requires Rust (`edition = "2024"`) and at least one logged-in local backend (`claude`, `copilot`, `agy`, `codex-acp`, `gemini`, or VS Code 1.95+ with [`extensions/subrun-lm-bridge`](extensions/subrun-lm-bridge/README.md)).

```bash
git clone https://github.com/josh-quinn/subrun.git
cd subrun
cargo install --path . --locked
subrun --version
```

## Quick examples

All 6 subcommands (`exec`, `container`, `serve`, `bridge-stdio`, `bridge-listen`, `macos-pf`) accept `--verbose` for debug logging and `--help` for full option lists. Follow the step-by-step [Getting started tutorial](docs/GETTING-STARTED.md) for your first end-to-end call.

```bash
# 1. Run a Python tool that hardcodes api.openai.com
subrun exec --backend claude -- python3 fixtures/hostile_openai.py --stream

# 2. Run a rootless container with zero real keys and --cap-drop=ALL
subrun container --rootless --backend claude -- --rm kalilinux/kali-rolling:latest curl -sS https://api.openai.com/v1/models

# 3. Launch a pooled proxy with the live Control Plane UI
subrun serve --pool claude,copilot,agy --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788 --ui 127.0.0.1:8789

# 4. Bridge a host Unix socket into an isolated VM or Qubes AppVM
subrun bridge-listen --bind 127.0.0.1:8788 --max-connections 64 --exec "qrexec-client-vm sys-ai subrun.Proxy"

# 5. Preview scoped macOS Tier 5 transparent pf redirect rules
subrun macos-pf --port 8443 --exclude-uid "$(id -u)" --dry-run
```

## Architecture

Untrusted targets sit on the left with only `sk-subrun-local`. `subrun` terminates only allowlisted AI endpoints, normalizes all four wire protocols into one canonical format, bridges tools over MCP or XML, and dispatches to your local subscription pool on the trusted host. Read [How subrun works](docs/HOW-IT-WORKS.md) for the complete walkthrough.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/subrun-architecture-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/diagrams/subrun-architecture-light.svg" />
  <img alt="subrun system architecture showing trust boundaries, selective TLS interception, protocol router, quota pool, and local subscription backends" src="docs/diagrams/subrun-architecture-light.svg" />
</picture>

<details>
<summary>Visual codebase map and engineering overview</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/map.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/map-light.png" />
  <img alt="subrun visual codebase map generated with show-my-code" src="docs/assets/map-light.png" />
</picture>

Also available as vector SVG ([`docs/assets/map.svg`](docs/assets/map.svg)) and a one-page engineering overview ([`docs/assets/report.pdf`](docs/assets/report.pdf)). See [DESIGN.md](DESIGN.md) and [docs/adr/README.md](docs/adr/README.md) for architecture decisions.

</details>

## Documentation

- [Getting started tutorial](docs/GETTING-STARTED.md): install `subrun` and run your first intercepted tool call
- [How subrun works](docs/HOW-IT-WORKS.md): trust zones, 5 interception tiers, tool bridging, and routing explained
- [Operator runbook](docs/RUNBOOK.md): practical guides for macOS, Electron, Docker, pooling, Control UI, Qubes and VMs, and troubleshooting
- [Configuration reference](docs/CONFIGURATION.md): every CLI flag, `config.json` field, environment variable, HTTP route, and backend adapter
- [Platform deployment guides](deploy/linux/ROOTLESS.md): rootless Linux ([`ROOTLESS.md`](deploy/linux/ROOTLESS.md)), macOS Tier 5 ([`MACOS_TIER5.md`](deploy/macos/MACOS_TIER5.md)), and Qubes OS ([`QUBES.md`](deploy/qubes/QUBES.md))
- [VS Code LM bridge](extensions/subrun-lm-bridge/README.md): expose `vscode.lm` models over loopback HTTP with bearer auth
- [Security assessment and threat model](docs/SECURITY_ASSESSMENT.md): full STRIDE analysis and hardening controls

## Contributing and license

- Bug reports and feature requests: [GitHub Issues](https://github.com/josh-quinn/subrun/issues)
- Governance and maintainer roles: [GOVERNANCE.md](GOVERNANCE.md)
- Contribution workflow, DCO sign-off, and Conventional Commits: [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- Release history and verification: [CHANGELOG.md](CHANGELOG.md) and [RELEASING.md](RELEASING.md)
- Licensed under the [Apache License, Version 2.0](LICENSE).
