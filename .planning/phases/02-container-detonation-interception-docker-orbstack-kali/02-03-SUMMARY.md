---
phase: 02-container-detonation-interception-docker-orbstack-kali
plan: 03
type: summary
wave: 3
branch: phase-2/wave-3
base_commit: 616a99a
commits:
  - 7be0fdf
  - 3630daa
  - 74b7674
requirements:
  - CONT-03
  - CONT-04
status: complete
---

# Plan 02-03 Summary — Hostile Go/Rust Fixtures & Live OrbStack/Kali/ARTEX Verification

## Objective
Create static compiled Linux hostile Go (`http.Transport{Proxy: nil}`) and Rust (`reqwest::blocking::Client::builder().no_proxy()` + `rustls-tls-native-roots`) fixtures and `scripts/smoke_phase2.sh`, verify macOS Tier 3 hooks, `kalilinux/kali-rolling:latest`, unmodified `artex-worker:local`, and unmodified `artex:local` live on macOS OrbStack (`aarch64`, Docker `29.10.2`) against the `claude` subscription backend, fix any real live bug uncovered with regression tests, and confirm zero leaked `subrun-net-*` sidecars.

## Commits on `phase-2/wave-3`
- `7be0fdf` — `fix(hooks): chain-load shadowed sitecustomize.py before patching certifi`
- `3630daa` — `feat(fixtures): add static hostile Go and Rust Linux container clients`
- `74b7674` — `test(phase-2): add live OrbStack/Kali/ARTEX smoke script`
- Summary commit follows this file.

## Artifacts Created & Modified
- `src/hooks.rs` (modified): chain-loads the first shadowed `sitecustomize.py` found on `sys.path` (under `_subrun_chained_sitecustomize`, skipping `py_hooks` and self-realpath) before patching `certifi` and `ssl.create_default_context`.
- `tests/hooks_tests.rs` (modified): extended `generated_python_and_node_hooks_parse_and_behave_safely` with a shadowed downstream `sitecustomize.py` regression test verifying that the downstream script runs (adding a stub `certifi` site-packages directory) and `subrun`'s baked CA bundle still overrides `certifi.where()` with `SSL_CERT_FILE` unset.
- `fixtures/hostile_go/go.mod` & `fixtures/hostile_go/main.go` (new): zero-dependency Go 1.22 module hardcoding `https://api.openai.com/v1/chat/completions` with `http.Transport{Proxy: nil}` (ignoring `OPENAI_BASE_URL` and `HTTPS_PROXY`/`HTTP_PROXY`) and printing only boolean `api_key_is_dummy=true|false`.
- `fixtures/hostile_rust/Cargo.toml` & `fixtures/hostile_rust/src/main.rs` (new): standalone crate (root `Cargo.toml` untouched) using `reqwest = "0.12"` (`blocking`, `json`, `rustls-tls-native-roots`) and `serde_json = "1"` with `.no_proxy()`, hardcoding `https://api.openai.com/v1/chat/completions` and printing only boolean `api_key_is_dummy=true|false`.
- `scripts/smoke_phase2.sh` (new, executable): accepts optional positional backend arg (`${1:-${SUBRUN_SMOKE_BACKEND:-claude}}`), runs `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo build`, builds static Linux `hostile_go` and `hostile_rust` (via `rust:1-alpine` with `--target "$host"` and `RUSTFLAGS="-C target-feature=+crt-static"`), runs 4 live macOS Tier 3 checks, 2 Kali container transparent interception checks with poisoned `OPENAI_BASE_URL`/`HTTPS_PROXY`/`HTTP_PROXY` and SHA-256 host-key non-leak verification, unmodified `artex-worker:local` (uid `10001`) direct port-443 AI request, unmodified `artex:local` ephemeral Postgres boot + dummy-key isolation check, `EXIT`/`INT`/`TERM` cleanup trap, and hard zero-leaked-sidecar gate.

## Live Bug Caught & Fixed
- **Homebrew Python `sitecustomize.py` shadowing (`src/hooks.rs`)**:
  - Symptom: `./scripts/smoke_phase2.sh` failed at Step 3 with `ModuleNotFoundError: No module named 'certifi'` inside `subrun exec` even though `/opt/homebrew/bin/python3` imports `certifi` normally outside `subrun`.
  - Root cause: Prepending `py_hooks` to `PYTHONPATH` shadowed Homebrew's `/opt/homebrew/Cellar/python@3.15/3.15.3/Frameworks/Python.framework/Versions/3.15/lib/python3.15/sitecustomize.py`, which registers `/opt/homebrew/lib/python3.15/site-packages` via `site.addsitedir`.
  - Fix (`7be0fdf`): chain-load the first non-shadowed `sitecustomize.py` later on `sys.path` via `importlib.util.spec_from_file_location` before patching `certifi` and `ssl.create_default_context`, covered by a regression assertion in `tests/hooks_tests.rs`.

## Verification Results
- `cargo test`: **62 passed; 0 failed** (`tests/bridge_tests.rs`: 18, `tests/container_tests.rs`: 5, `tests/core_tests.rs`: 20, `tests/hooks_tests.rs`: 5, `tests/proxy_integration.rs`: 9, `tests/sni_tests.rs`: 5, unit/doc tests: 0).
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.
- `./scripts/smoke_phase2.sh claude`: exit 0 (38s warm cache):
  - `hostile_go`: static `ELF 64-bit LSB executable, ARM aarch64, statically linked`
  - `hostile_rust`: static `ELF 64-bit LSB executable, ARM aarch64, statically linked` (`rust:1-alpine`, 22.78s)
  - `tier3_checks=4`: Python `certifi` hook survived `SSL_CERT_FILE` removal and returned `status=200 reply=OK_PY_TIER3` (2s); `--no-tier3-hooks` disabled both hooks; Node preload preserved `NODE_OPTIONS=--max-old-space-size=256` with sentinel symbol `true`; `--electron` injected deterministic `--proxy-server`, `--proxy-bypass-list`, and 44-char base64 `--ignore-certificate-errors-spki-list` pin.
  - `container_checks=2`: Kali static Go (`Proxy: nil`) returned `hostile_go status=200 reply=OK_GO` (2s) with `openai_is_dummy=true`, `anthropic_is_dummy=true`, `gemini_is_dummy=true`, `host_key_leak=false`; Kali static Rust (`no_proxy()`) returned `hostile_rust status=200 reply=OK_RUST` (1s) with identical isolation markers.
  - `artex_checks=2`: unmodified `artex-worker:local` (`worker_uid=10001`) completed direct port-443 `urllib` request with `ProxyHandler({})` returning `artex_worker status=200 reply=OK_ARTEX_WORKER` (2s) and `host_key_leak=false`; unmodified `artex:local` booted with ephemeral `postgres:16-alpine` inside `subrun container` (`artex_http_status=200`, all dummy-key checks `true`, `POST /api/llm/test` returned `401` confirming interactive UI admin setup required), then tore down cleanly on `SIGTERM`.
  - `leaked_sidecars=0`.
- `docker ps -a --filter 'name=subrun-net-' --format '{{.Names}}'`: empty.
- `git diff main -- Cargo.toml`: empty (zero new root Cargo dependencies).
- `! rg -n '\bunsafe\b' src/ tests/`: exit 0 (zero `unsafe`).

## Notes & Deviations
- In `scripts/smoke_phase2.sh`, `rust:1-alpine` required passing `--target "$host"` alongside `RUSTFLAGS="-C target-feature=+crt-static"` so Cargo keeps proc-macros dynamic instead of failing on `displaydoc v0.2.7`.
- In `scripts/smoke_phase2.sh`, `artex-worker:local` runs Python 3.11.2, so `api_key` is extracted before the f-string header expression.
- `scripts/smoke_phase2.sh` accepts an optional positional backend argument (`./scripts/smoke_phase2.sh claude`) falling back to `SUBRUN_SMOKE_BACKEND` and then `claude`.
- Work ran strictly inside `/Users/joshquinn/development/repos/.subrun-p2-w3` on branch `phase-2/wave-3`; `/Users/joshquinn/development/repos/subrun` was untouched and `main` was not merged.
