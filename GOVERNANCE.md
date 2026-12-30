# Governance

`subrun` is a solo-maintained open-source project under the [Apache License, Version 2.0](LICENSE).

## Roles and Responsibilities

### Maintainer

- **Scope**: Repository administration, architecture and roadmap decisions, pull-request review and merge, security triage and advisory publication, and cutting signed releases.
- **Expectations**: Keep `main` green under CI and security checks, triage bug reports and security advisories within the timelines in [SECURITY.md](SECURITY.md), and document significant architectural changes as ADRs in [`docs/adr/`](docs/adr/README.md).

### Contributor

- **Scope**: Anyone opening issues, reporting security vulnerabilities, submitting pull requests, or improving documentation.
- **Expectations**: Follow [CONTRIBUTING.md](CONTRIBUTING.md), sign off commits under the Developer Certificate of Origin (`git commit -s`), and abide by [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## Members with Access to Sensitive Resources

The table below lists every individual with write, administrative, release, or private security-advisory access to `josh-quinn/subrun`:

| GitHub Handle | Role | Access Scope |
| --- | --- | --- |
| `@josh-quinn` (Josh Quinn) | Maintainer, Release Manager, Security Contact | Repository admin, `main` ruleset PR-merge authority, signed release tags (`v*`), GitHub Private Vulnerability Reporting & Security Advisories |

No bots or external accounts hold administrative or release-publishing rights; GitHub Actions workflows run with read-only default `GITHUB_TOKEN` permissions and scoped OIDC tokens only during tagged releases.

## Decision Making

- Routine changes (bug fixes, tests, documentation) are proposed via pull request and merged after all required CI and security checks pass.
- Significant or hard-to-reverse architectural changes are recorded as Architecture Decision Records in [`docs/adr/`](docs/adr/README.md).
- Additional maintainers are added only by explicit review and approval from the existing maintainer, starting from least-privilege repository roles.
