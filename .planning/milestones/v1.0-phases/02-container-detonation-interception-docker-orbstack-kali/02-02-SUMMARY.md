---
phase: 02-container-detonation-interception-docker-orbstack-kali
plan: 02
type: summary
wave: 2
branch: phase-2/wave-2
base_commit: 6d8d9be
commits:
  - fb91001
  - 95de9b0
  - 3e3c9f3
requirements:
  - CONT-02
status: complete
---

# Plan 02-02 Summary — macOS Tier 3 Hooks & `subrun container` Netns Sidecar Launcher

## Objective
Add macOS Tier 3 runtime and Electron interception hooks (`src/hooks.rs`, wired into `subrun exec`) and the `subrun container` Docker/OrbStack/Kali netns sidecar launcher (`src/container.rs`) with zero new Cargo dependencies, zero `unsafe`, strict host credential isolation, ephemeral non-colliding host ports, and guaranteed sidecar teardown.

## Commits on `phase-2/wave-2`
- `fb91001` — `feat(hooks): add macOS Tier 3 Node/Python/Electron hooks and SPKI pin`
- `95de9b0` — `feat(container): add netns sidecar launcher and docker arg isolation`
- `3e3c9f3` — `feat(cli): wire Tier 3 hooks, --electron, and subrun container subcommand`
- Summary commit follows this file.

## Artifacts Created & Modified
- `src/proxy/ca.rs` (modified): added `pub fn ca_cert_der(&self) -> &[u8]` (exposing public DER bytes only; `ca_key` remains strictly in memory) and set mode `0o755` on the CA directory in `write_bundle` on Unix (alongside `0o644` on both public PEM files) so non-root container users such as `artex-worker:local` (uid `10001`) can read mounted public PEMs.
- `src/hooks.rs` (new): pure-Rust `HookError`, `HookArtifacts`, `write_tier3_hooks` (writes `subrun-node-hook.cjs` with `Symbol.for('subrun.nodeHookInstalled')` sentinel and `try/catch` `undici.EnvHttpProxyAgent` setup, plus isolated `py_hooks/sitecustomize.py` baking the exact CA bundle path literal and patching `certifi.where` / `certifi.core.where` and `ssl.create_default_context`), `merge_node_options` (quotes paths with spaces/escapes, token-aware idempotency), `merge_pythonpath` (strips empty/duplicate `:` entries, idempotent prepend), `extract_spki_der` (strict ASN.1 DER TLV walker using `DerTlv` struct), FIPS 180-4 `sha256` (using `as_chunks::<64>()`), RFC 4648 `base64_encode`, `spki_pin_sha256_base64`, and deterministic `build_electron_args`.
- `src/container.rs` (new): `DEFAULT_SIDECAR_IMAGE` (`nicolaka/netshoot:v0.14`), `SIDECAR_READY_MARKER` (`SUBRUN_SIDECAR_READY`), `ContainerError`, `ContainerOptions`, `generate_sidecar_name` (`subrun-net-<uuid>`), `generate_target_name` (`subrun-target-<uuid>`), `build_sidecar_script` (`iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT` to `host.docker.internal:<transparent_port>` with fast `INT`/`TERM` trap), `build_sidecar_docker_args` (`--cap-add=NET_ADMIN` strictly on sidecar), `validate_target_docker_args` + `has_docker_name_flag` sharing `scan_pre_image_flags` (stops strictly at the positional image or `--`; rejects bare `-e`/`--env <KEY>` and non-dummy `KEY=val` overrides for `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `--env-file`, `--network`/`--net`, `--privileged`, `--cap-add NET_ADMIN`/`ALL`, and `-v`/`--volume`/`--mount` `source=`/`src=` equal to, ancestors of, or descendants of sensitive credential dirs including `/`, `$HOME`, `/Users/<user>`, `~/.claude`, `~/.copilot`, `~/.gemini`, `~/.aws`, `~/.ssh`, `~/.config`), `build_target_docker_args` (`--network=container:<sidecar>`, auto `--name` unless user supplied, read-only public CA mounts at `/etc/subrun-ca.pem`, `/etc/subrun-ca-bundle.pem`, `/etc/ssl/certs/ca-certificates.crt`, dummy keys only, zero `*_BASE_URL` / `--cap-add` / `--privileged`), `SidecarGuard` (idempotent async `cleanup()` + synchronous `Drop` removing both generated target name when present and sidecar), and `run_container` (ephemeral `bind_host:0` listeners, 15s bounded readiness poll checking early container exit, `SIGINT`/`SIGTERM` race with child kill and cleanup).
- `src/lib.rs` (modified): exported `pub mod hooks;` and `pub mod container;`.
- `src/launcher.rs` (modified): extended `ExecOptions` with `tier3_hooks: bool` and `electron: bool`, added `LauncherError::Hook` and `pub fn build_tier3_env`, preserved `build_child_env` 4-arg signature unchanged, and wired Tier 3 hook env overrides and Electron SPKI flags into `run_exec`.
- `src/main.rs` (modified): added `--electron` and `--no-tier3-hooks` on `subrun exec`, added `subrun container` (`--backend`, `--tool-bridge`, `--vscode-lm-url`, `--sidecar-image`, `--bind-host`, `--verbose`, trailing `DOCKER_ARGS`), updated `verbose` matching, and dispatched to `run_container`.
- `tests/hooks_tests.rs` (new, 5 tests): covers `merge_node_options`, `merge_pythonpath`, FIPS 180-4 SHA-256 / RFC 4648 base64 / malformed DER / live `openssl` SPKI pin parity, deterministic `build_electron_args`, and `python3 -m py_compile` + unset-`SSL_CERT_FILE` runtime check + `node --check` and sentinel symbol check.
- `tests/container_tests.rs` (new, 5 tests): covers unique sidecar/target naming, `NET_ADMIN` scoping strictly to sidecar, target argv isolation and `--name` auto-injection vs preservation, exhaustive pre-image bypass rejection + safe post-image passthrough, and idempotent `SidecarGuard` async cleanup and `Drop` via a stub `docker` binary.
- `tests/core_tests.rs` (modified, +2 tests -> 20 total): asserts `write_bundle` sets dir mode `0o755` and PEM modes `0o644` with zero `PRIVATE KEY` markers on disk, and verifies `ExecOptions` / `build_tier3_env` / `build_electron_args` plus `subrun exec --help` and `subrun container --help` flags.

## Verification Results
- `cargo test`: **62 passed; 0 failed** (`tests/bridge_tests.rs`: 18, `tests/container_tests.rs`: 5, `tests/core_tests.rs`: 20, `tests/hooks_tests.rs`: 5, `tests/proxy_integration.rs`: 9, `tests/sni_tests.rs`: 5, unit/doc tests: 0) — all 41 Phase 1 + 9 Wave 1 tests preserved plus 12 new Wave 2 tests.
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.
- `cargo run --quiet -- exec --help`: shows `--electron` and `--no-tier3-hooks`.
- `cargo run --quiet -- container --help`: shows `--backend`, `--tool-bridge`, `--sidecar-image`, `--bind-host`, and `<DOCKER_ARGS>...`.
- `git diff main -- Cargo.toml`: empty (zero new Cargo dependencies).
- `! rg -n '\bunsafe\b' src/hooks.rs src/container.rs src/proxy/ca.rs src/launcher.rs src/main.rs`: exit 0 (zero `unsafe`).

## Deviations & Notes
- Added `#[doc(hidden)] pub fn with_docker_bin` on `SidecarGuard` so `tests/container_tests.rs` verifies idempotent async cleanup and synchronous `Drop` against a local stub script without requiring a live Docker daemon.
- Added `pub fn build_tier3_env` in `src/launcher.rs` so `tests/core_tests.rs` exercises the exact `NODE_OPTIONS`/`PYTHONPATH` override builder used by `run_exec` without duplicating merge logic.
- In `src/container.rs`, `validate_target_docker_args` additionally rejects descendants of the 6 sensitive credential subdirectories (e.g. `~/.claude/settings.json`), unexpanded `~`/`$HOME`/`${HOME}` forms when `home_dir` is `None`, and literal `/Users`, `/Users/<user>`, and `/Users/<user>/<sensitive>` paths even when `home_dir` differs or is `None`.
- In `src/container.rs`, `build_sidecar_script` uses `while :; do sleep 3600 & wait $!; done` with `trap 'exit 0' INT TERM` so `SIGTERM` exits promptly across POSIX shells.
- Work executed strictly inside `/Users/joshquinn/development/repos/.subrun-p2-w2` on branch `phase-2/wave-2`; `/Users/joshquinn/development/repos/subrun` was untouched and `main` was not merged.
