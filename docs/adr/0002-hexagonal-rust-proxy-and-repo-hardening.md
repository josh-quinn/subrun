# 0002. Single-crate hexagonal Rust proxy (`Shape A`) and OSPS Baseline hardening

Date: 2026-12-30
Status: Accepted

## Context

`subrun` intercepts unmodified API-key AI tools across macOS, Docker/OrbStack/Kali containers, and Qubes OS / detonation VMs while keeping real subscription credentials strictly on the trusted host. It is maintained by a solo owner (`@josh-quinn`) as a public Apache-2.0 CLI tool.

## Decision

1. **Runtime architecture (`Shape A`):** Single-crate Rust binary with zero `unsafe`, one unified `axum::Router` shared across Tier 1 plaintext HTTP, Tier 2 selective `CONNECT` MITM, Tier 2b pure-Rust transparent ClientHello SNI, and `--unix-bind` boundary sockets, delegating exclusively to unmodified official CLIs (`claude`, `copilot --acp`, `agy acp`) or the zero-dependency loopback VS Code `vscode.lm` extension.
2. **Repository hardening profile (`jq-repo-setup`):** Target OpenSSF OSPS Baseline Level 1 fully, Level 2 where applicable for a solo maintainer, and Level 3 release integrity (tag-driven builds, SHA-256 checksums, SPDX SBOM, Sigstore-backed GitHub Artifact Attestations).
3. **Deliberately skipped controls:**
   - `OSPS-QA-07.01` (independent second human reviewer): solo maintainer (`@josh-quinn`); branch ruleset uses admin PR bypass (`bypass_mode: pull_request`) so direct pushes to `main` remain blocked while solo PR merges remain possible after required checks pass.

## Consequences

- Zero duplicated protocol handlers across interception tiers and a single chokepoint for TLS diagnostics and SSRF guards.
- All CI actions are pinned by full commit SHA with Dependabot keeping `cargo` and `github-actions` updated weekly.
- Adding a second maintainer later only requires removing the admin bypass from the `main` ruleset and updating `.github/CODEOWNERS`.
