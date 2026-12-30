# subrun Documentation

This directory holds operational, configuration, and architectural documentation for `subrun`, a zero-fork Rust AI subscription proxy runner.

## Quick Links

- **Installing & building from source**: See [Install in README.md](../README.md#install) and [RELEASING.md](../RELEASING.md) for checksum and GitHub artifact attestation verification.
- **Starting & using `subrun`**: See [60-Second Quickstarts in README.md](../README.md#60-second-quickstarts) and the full operational walkthrough in [RUNBOOK.md](RUNBOOK.md).
- **CLI & configuration reference**: See [CONFIGURATION.md](CONFIGURATION.md) and [`config.example.json`](../config.example.json).
- **Qubes OS & isolated VM deployment**: See [deploy/qubes/QUBES.md](../deploy/qubes/QUBES.md).
- **VS Code `vscode.lm` bridge extension**: See [extensions/subrun-lm-bridge/README.md](../extensions/subrun-lm-bridge/README.md).
- **Architecture, security assessment & ADRs**: See [DESIGN.md](../DESIGN.md), [SECURITY_ASSESSMENT.md](SECURITY_ASSESSMENT.md), [GOVERNANCE.md](../GOVERNANCE.md), and [adr/README.md](adr/README.md).

## Using `subrun` Securely

See [Security Model in README.md](../README.md#security-model) and [SECURITY.md](../SECURITY.md) for the full threat model and vulnerability reporting process. Key rules when operating `subrun`:

1. **Keep real credentials on the trusted host**: Never pass real `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, or host credential directories (`~/.claude`, `~/.copilot`, `~/.gemini`, `~/.ssh`, `~/.aws`) into untrusted targets or containers. Targets receive only the dummy key `sk-subrun-local`.
2. **Leave private passthrough disabled**: Do not relax default SSRF blocking (`allow_private_passthrough = false`) when proxying untrusted software; only `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` terminate TLS.
3. **Restrict socket permissions**: Keep `--unix-mode` non-world-writable (e.g., `0600`) and keep `vscode_lm.url` bound to loopback (`127.0.0.1` / `localhost` / `[::1]`) with a generated bearer token.
4. **Drop IPv6 leaks on Qubes ProxyVMs**: Keep the default `--ipv6-mode drop` when running `deploy/qubes/proxyvm-redirect.sh`.
5. **Report vulnerabilities privately**: Use [GitHub Private Vulnerability Reporting](https://github.com/josh-quinn/subrun/security/advisories/new) as described in [SECURITY.md](../SECURITY.md).
