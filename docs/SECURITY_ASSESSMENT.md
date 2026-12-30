# Security Assessment & Threat Model

This document records the security assessment for `subrun` (`v1.0.x`), identifying its trust boundaries, primary threat scenarios, implemented controls, and residual risks. Update this assessment whenever interception tiers, privilege boundaries, or network transports change.

## 1. System Actors & Trust Boundaries

`subrun` separates two strict security zones:

1. **Untrusted Target Zone**: Unmodified third-party CLIs, Electron apps, Docker/OrbStack/Kali containers, or Qubes `AppVM`/guest VMs. Targets may be buggy, prompt-injected, or actively hostile. Targets receive **only** the dummy credential `sk-subrun-local` and narrow proxy endpoints.
2. **Trusted Host Zone**: The `subrun` Rust runtime (`zero unsafe`), local subscription CLIs (`claude`, `copilot --acp`, `agy acp`), and optional loopback VS Code `vscode.lm` extension (`extensions/subrun-lm-bridge`). Real subscription logins and OAuth tokens remain strictly in this zone.

See [DESIGN.md](../DESIGN.md) and the architecture diagram in [README.md](../README.md#architecture) for component boundaries.

## 2. Threat Scenarios & Mitigations

| ID | Threat | Attack Surface | Implemented Controls | Code Reference |
| --- | --- | --- | --- | --- |
| **T1** | Real credential exfiltration into untrusted targets | Env vars, container bind mounts, config files | Targets receive dummy `sk-subrun-local` only. `subrun container` rejects non-dummy protected API keys, `--env-file`, and host credential mounts (`/`, `$HOME`, `.claude`, `.copilot`, `.gemini`, `.aws`, `.ssh`, `.config`) after lexical path normalization. | [src/launcher.rs](../src/launcher.rs), [src/container.rs](../src/container.rs) |
| **T2** | Ephemeral Root CA key compromise | Local filesystem, container mounts | CA and shared leaf private keys are generated in memory via `rcgen`/`ring` (ECDSA P-256) and never written to disk. Only public PEM certs (`0644`) are materialized for target trust stores. | [src/proxy/ca.rs](../src/proxy/ca.rs) |
| **T3** | SSRF / loopback pivot via MITM or transparent passthrough | HTTP `CONNECT` proxy, transparent SNI listener, `--unix-bind` | Only `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` terminate TLS. Non-AI passthrough checks `is_blocked_passthrough_ip` (rejecting loopback, RFC 1918, link-local, multicast, ULA, IPv4-mapped IPv6) and `is_self_listener_target` by default (`allow_private_passthrough = false`), returning `403 Forbidden` or closing the socket. | [src/proxy/mitm.rs](../src/proxy/mitm.rs), [src/proxy/transparent.rs](../src/proxy/transparent.rs) |
| **T4** | Container privilege escalation or network bypass | `subrun container` Docker args | Target container runs unprivileged inside the `NET_ADMIN` sidecar's network namespace. Pre-image flag scanner blocks `--privileged`, `--network`/`--net`, and `--cap-add=NET_ADMIN\|ALL`. | [src/container.rs](../src/container.rs) |
| **T5** | Unauthorized access to loopback MCP or VS Code bridges | Local TCP ports (`127.0.0.1`), Electron CORS | Ephemeral MCP bridge and VS Code `vscode.lm` bridge require CSPRNG bearer tokens compared in constant time; `vscode_lm.url` is validated as loopback-only; Electron CORS allows only `vscode-file://` and `app://` origins and never `/healthz`. | [src/bridge/mcp.rs](../src/bridge/mcp.rs), [src/config.rs](../src/config.rs), [src/proxy/router.rs](../src/proxy/router.rs), [extensions/subrun-lm-bridge/server.js](../extensions/subrun-lm-bridge/server.js) |
| **T6** | Command injection, FD exhaustion, or symlink clobbering on VM bridges | `subrun serve --unix-bind`, `bridge-listen --exec`, Qubes `proxyvm-redirect.sh` | `--exec` parses argv without a shell; `--max-connections` defaults to `64`; `--unix-mode` rejects `0000`, `> 0777`, and world-writable modes (`0o002`); `--unix-bind` refuses to unlink non-sockets; Qubes `proxyvm-redirect.sh` drops IPv6 leaks by default (`--ipv6-mode drop`). | [src/bridge_transport.rs](../src/bridge_transport.rs), [deploy/qubes/proxyvm-redirect.sh](../deploy/qubes/proxyvm-redirect.sh) |
| **T7** | Memory corruption or parser DoS on untrusted HTTP/TLS frames | SNI parser, OpenAI/Anthropic JSON & SSE parsers | Zero `unsafe` Rust enforced in CI; bounded TLS ClientHello frame parsing in `src/proxy/sni.rs`; Axum `2 MiB` default body limit and `serde_json` recursion limits on HTTP routes; `16 MiB` body cap on `extensions/subrun-lm-bridge/server.js`. | [src/proxy/sni.rs](../src/proxy/sni.rs), [src/protocol/](../src/protocol/), [.github/workflows/ci.yml](../.github/workflows/ci.yml) |
| **T8** | Supply-chain & release tampering | GitHub Actions, crates, release binaries | SHA-pinned Actions, read-only default `GITHUB_TOKEN`, Dependabot with 7-day cooldown, OSV-Scanner, CodeQL (`rust`, `javascript-typescript`, `actions`), `zizmor`, `gitleaks`, SPDX SBOM, SHA-256 `checksums.txt`, and Sigstore-backed GitHub Artifact Attestations. | [.github/workflows/](../.github/workflows/), [RELEASING.md](../RELEASING.md) |
| **T9** | Control-plane UI exposure, DNS rebinding, or CSRF from untrusted tabs/targets | `subrun serve --ui 127.0.0.1:<port>` | `--ui` refuses non-loopback binds fail-closed and runs on a separate listener never exposed on target proxy ports. All `/api/ui/*` routes require a 256-bit CSPRNG session token compared in constant time; mutating routes verify loopback `Host` and `Origin` headers; telemetry is strictly metadata-only (zero prompt/secret capture); `GET /api/ui/config` masks `vscode_lm.token` and `PUT` validates invariants before atomic `0600` write. | [src/ui/mod.rs](../src/ui/mod.rs), [src/telemetry.rs](../src/telemetry.rs), [src/config.rs](../src/config.rs) |

## 3. Residual Risks & Non-Goals

- **Host-side subscription CLI trust**: `subrun` delegates inference to installed host CLIs (`claude`, `copilot`, `agy`) and VS Code `vscode.lm`. Built-in agent tools are isolated (`--tools ""`, `--strict-mcp-config`, fail-closed ACP permission gating), but host subscription binaries themselves are part of the trusted computing base.
- **Same-user loopback processes**: On a shared single-user desktop, any other process running as the same OS user can inspect process environment variables or reach unauthenticated host-bound ports; use `--unix-bind --unix-mode 0600` or container/VM isolation when running untrusted code.
- **Certificate pinning in hostile targets**: Binaries that hardcode upstream leaf/SPKI pins (rather than trusting system or env CAs) will fail TLS handshakes; `subrun` reports these via `/healthz` diagnostics rather than weakening TLS verification.

## 4. Reporting & Updates

Report suspected security issues privately via [SECURITY.md](../SECURITY.md) (`https://github.com/josh-quinn/subrun/security/advisories/new`).
