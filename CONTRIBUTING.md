# Contributing to `subrun`

Security vulnerabilities must be reported privately as described in [SECURITY.md](SECURITY.md). See [GOVERNANCE.md](GOVERNANCE.md) for maintainer roles and decision making.

## Ground Rules

- **Test first.** Add a failing unit or integration test before changing production code; every bug fix gets a regression test.
- **Coding standards & zero `unsafe`.** Format Rust code with `cargo fmt` (Rust style guide) and keep `cargo clippy --all-targets -- -D warnings` clean. Keep `src/` and `tests/` free of `unsafe` blocks. Shell scripts must pass `shellcheck`.
- **Small, single-purpose commits** using [Conventional Commits](https://www.conventionalcommits.org/) (`feat(proxy): ...`, `fix(mitm): ...`, `docs: ...`) **with DCO sign-off** (`git commit -s`). Both `.githooks/commit-msg` and CI enforce this.
- **Architecture decisions** that are hard to reverse get an ADR in [`docs/adr/`](docs/adr/README.md) in the same pull request.
- **Licensing & DCO.** Contributions are licensed under the [Apache License 2.0](LICENSE) and must include a `Signed-off-by: Name <email>` trailer attesting compliance with the [Developer Certificate of Origin 1.1](https://developercertificate.org/).

## Dependency Management

- **Selection**: Prefer Rust standard library primitives and well-maintained, OSI-licensed crates with minimal transitive trees (for example, `rustls` + `ring`, `rcgen`, `axum`, `tokio`). Justify any new dependency in the pull request description.
- **Acquisition & pinning**: Rust dependencies are declared in [`Cargo.toml`](Cargo.toml) and pinned in [`Cargo.lock`](Cargo.lock) (`cargo build --release --locked` and `cargo test --locked`). The VS Code bridge (`extensions/subrun-lm-bridge`) has zero runtime npm dependencies. Every GitHub Action in `.github/workflows/` is pinned to a full 40-character commit SHA.
- **Tracking & vulnerability scanning**: Dependabot (`.github/dependabot.yml`, weekly schedule with a 7-day cooldown) opens grouped updates for Cargo and GitHub Actions. Every push and pull request is scanned by OSV-Scanner (`security.yml`) and GitHub Dependency Review (`dependency-review.yml`).

## Getting Started

Prerequisites: Rust (`edition = "2024"`, `rustc` >= 1.85), Node.js 22+, Go (for `fixtures/hostile_go` vet), `gitleaks`, and `shellcheck`.

```sh
make hooks    # once per clone: enable commit-msg and gitleaks pre-push hooks
make check    # run everything CI checks locally
```

## Pull Requests

Open a pull request against `main` with signed-off commits (`git commit -s`). All required CI checks (`lint`, `test (ubuntu-latest)`, `test (macos-latest)`, `secrets`, `commits`, `workflows`, `dependencies`) must pass before merge.

If `.githooks/pre-push` blocks a push for a potential secret, remove the secret from git **history** (amend or rebase) and rotate the credential immediately. Only genuine synthetic test fixtures belong in `.gitleaksignore`.
