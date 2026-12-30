# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| `1.0.x` (latest release) | yes |
| older releases | no — please upgrade |

## Reporting a Vulnerability

Please **do not open a public issue**. Report vulnerabilities privately via GitHub:

- **Security** tab -> **Report a vulnerability**: <https://github.com/josh-quinn/subrun/security/advisories/new>

Include reproduction steps, what happened, your `subrun --version`, and your OS/runtime environment.

We aim to acknowledge reports within 7 days and provide an initial assessment within 14 days. Confirmed issues are fixed as soon as practical (targets: critical 7 days, high 30 days), credited unless you prefer anonymity, and publicly disclosed via [GitHub Security Advisories](https://github.com/josh-quinn/subrun/security/advisories) (with a CVE where appropriate, affected versions, detection guidance, and mitigation or upgrade steps).

## Scope

In scope:
- Credential or token leakage across host/container/VM boundaries (`sk-subrun-local` isolation, ephemeral CA key containment, MCP/VS Code bridge bearer auth).
- SSRF or loopback bypasses in `CONNECT` MITM, transparent SNI passthrough, or Unix/stdio boundary transports.
- Container flag validation bypasses (`subrun container`), Qubes firewall/policy scripts (`deploy/qubes/`), and release supply-chain integrity.

Out of scope:
- Deliberate host-side subscription CLI behavior (`claude`, `copilot`, `agy`, VS Code), social engineering, and volumetric DoS against loopback listeners.

## Verifying Releases

Every tagged release (`v*`) publishes SHA-256 checksums (`checksums.txt`), an SPDX SBOM, and Sigstore-backed GitHub Artifact Attestations. See [RELEASING.md](RELEASING.md) for verification commands:

```sh
shasum -a 256 -c checksums.txt --ignore-missing
gh attestation verify subrun-<target>.tar.gz --repo josh-quinn/subrun
```
