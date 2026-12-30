# subrun documentation

`subrun` documentation follows the Diátaxis structure so you can find the right document for what you are doing right now.

## Choose a guide

| Goal | Document | Mode |
| --- | --- | --- |
| Build `subrun` and run your first proxied call from scratch | [Getting started](GETTING-STARTED.md) | Tutorial |
| Understand the trust zones, 5 interception tiers, tool bridging, and routing | [How subrun works](HOW-IT-WORKS.md) | Explanation |
| Follow step-by-step recipes for macOS, Electron, Docker, pooling, UI, and VMs | [Operator runbook](RUNBOOK.md) | How-to |
| Look up every CLI flag, `config.json` key, env var, route, and default | [Configuration reference](CONFIGURATION.md) | Reference |

## Specialized deployment and architecture docs

- [Rootless Linux interception](../deploy/linux/ROOTLESS.md): `subrun container --rootless` and `deploy/linux/rootless-netns.sh` without `CAP_NET_ADMIN` or host `root`.
- [Native macOS Tier 5 redirection](../deploy/macos/MACOS_TIER5.md): scoped `pf` anchors (`subrun macos-pf`) and Apple `NETransparentProxyProvider`.
- [Qubes OS and detonation VMs](../deploy/qubes/QUBES.md): `ProxyVM` `nftables` redirect, air-gapped `qrexec`, and Lima/QEMU Unix-socket bridges.
- [VS Code LM bridge extension](../extensions/subrun-lm-bridge/README.md): zero-dependency loopback bridge for `vscode.lm` models.
- [Security assessment and threat model](SECURITY_ASSESSMENT.md): trust boundaries, `T1` through `T11` controls, and deployment hardening checklist.
- [Architecture design](../DESIGN.md) and [Architecture decision records](adr/README.md): engineering rationale and historical decisions.
- [Releasing and artifact verification](../RELEASING.md): checksums, SPDX SBOM, and Sigstore build provenance checks.

## Five rules for running subrun securely

1. **Keep real credentials on the trusted host.** Never pass real provider API keys or host credential directories (`~/.claude`, `~/.copilot`, `~/.gemini`, `~/.ssh`, `~/.aws`, `~/.config`) into untrusted targets or containers. Targets receive only `sk-subrun-local`.
2. **Keep private passthrough disabled.** Leave `allow_private_passthrough = false` so non-AI connections cannot pivot to loopback, RFC 1918, or link-local addresses.
3. **Lock down Unix sockets and the Control UI.** Place `--unix-bind` sockets inside a `0700` directory with `--unix-mode 0600`. Bind `--ui` strictly to loopback (`127.0.0.1:<port>`).
4. **Block IPv6 and QUIC leaks in transparent deployments.** Keep `--ipv6-mode drop` (default) on Qubes ProxyVMs and macOS `pf` anchors so clients cannot bypass TCP port 443 redirection over IPv6 or HTTP/3 (UDP port 443).
5. **Report security issues privately.** Use [GitHub Private Vulnerability Reporting](https://github.com/josh-quinn/subrun/security/advisories/new) as described in [SECURITY.md](../SECURITY.md).
