# Contributing to `subrun`

Security vulnerabilities must be reported privately as described in [SECURITY.md](SECURITY.md).

## Ground Rules

- **Test first.** Add a failing unit or integration test before changing production code; every bug fix gets a regression test.
- **Zero `unsafe` & minimal dependencies.** Keep `src/` free of `unsafe` blocks and justify any new crate in the pull request. Lockfiles (`Cargo.lock`) are committed; Dependabot keeps dependencies current.
- **Small, single-purpose commits** using [Conventional Commits](https://www.conventionalcommits.org/) (`feat(proxy): ...`, `fix(mitm): ...`, `docs: ...`). Both `.githooks/commit-msg` and CI enforce this.
- **Architecture decisions** that are hard to reverse get an ADR in [`docs/adr/`](docs/adr/README.md) in the same pull request.
- **Licensing.** Contributions are licensed under the [Apache License 2.0](LICENSE).

## Getting Started

Prerequisites: Rust (edition 2024, `rustc` >= 1.85), Node.js 20+, `gitleaks`, and `shellcheck`.

```sh
make hooks    # once per clone: enable commit-msg and gitleaks pre-push hooks
make check    # run everything CI checks locally
```

## Pull Requests

Open a pull request against `main`. All required CI checks (`test`, `lint`, `secrets`, `commits`, `workflows`, `dependencies`) must pass before merge.

If `.githooks/pre-push` blocks a push for a potential secret, remove the secret from git **history** (amend or rebase) and rotate the credential immediately. Only genuine synthetic test fixtures belong in `.gitleaksignore`.
