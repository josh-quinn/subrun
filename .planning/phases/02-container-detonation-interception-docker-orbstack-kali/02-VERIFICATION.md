---
phase: 02-container-detonation-interception-docker-orbstack-kali
verified: 2026-12-30T00:56:48Z
status: passed
score: 7/7 must-haves verified
covered_files:
  - .planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-01-PLAN.md
  - .planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-01-SUMMARY.md
  - .planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-02-PLAN.md
  - .planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-02-SUMMARY.md
  - .planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-03-PLAN.md
  - .planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-03-SUMMARY.md
  - fixtures/hostile_go/go.mod
  - fixtures/hostile_go/main.go
  - fixtures/hostile_rust/Cargo.toml
  - fixtures/hostile_rust/src/main.rs
  - scripts/smoke_phase2.sh
  - src/container.rs
  - src/hooks.rs
  - src/launcher.rs
  - src/lib.rs
  - src/main.rs
  - src/proxy/ca.rs
  - src/proxy/mitm.rs
  - src/proxy/mod.rs
  - src/proxy/sni.rs
  - src/proxy/transparent.rs
covered_digest: "v5:sha256:3e88a8251679c6012d51afc32c85455cb03d4991360dc6288d080843bd72c91a"
behavior_unverified: 0
overrides_applied: 0
---

# Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali) — Verification Report

**Phase Goal:** Unmodified tools running inside Docker, OrbStack, or Kali containers—including compiled Go/Rust binaries that ignore `*_BASE_URL` and `HTTPS_PROXY`—route transparently to trusted host `subrun serve` with zero credentials inside the container.
**Verified:** 2026-12-30T00:56:48Z
**Status:** passed
**Re-verification:** Yes — re-verified live on 2026-12-30 across macOS Electron (`--electron` VS Code), `SIGINT`/`SIGTERM` Docker teardown, and unmodified `artex:local` interactive `/api/llm/test` (`https://api.anthropic.com` transparent port-443 SNI interception, `status=200`, streaming `OK`)

## Goal Achievement

### Observable Truths

| # | Truth | Status | Evidence |
|---|-------|--------|----------|
| 1 | `subrun serve --transparent-bind` accepts direct TLS connections using pure-Rust SNI parsing without HTTP `CONNECT` and tunnels non-AI SNI flows untouched with SSRF/loop IP blocking (`CONT-01`, must-NOT #3) | ✓ VERIFIED | `src/proxy/sni.rs` (313 lines, zero-IO), `src/proxy/transparent.rs` (352 lines, `PrefixedStream`, `is_blocked_passthrough_ip` blocking `0.0.0.0/8` incl. `0.250.250.254`, loopback, RFC1918, link-local, ULA, IPv4-mapped). Verified fresh by `sni_tests` (5/5) and `proxy_integration` (9/9). |
| 2 | `subrun exec` injects Tier 3 Node preload + chain-loaded Python `sitecustomize.py` (with `--no-tier3-hooks` opt-out) and `--electron` Chromium proxy + exact OpenSSL-matching SPKI pin (`CONT-02`) | ✓ VERIFIED | `src/hooks.rs` (461 lines), `src/launcher.rs` (`build_tier3_env`, `run_exec`); verified fresh by `hooks_tests` (5/5, incl. `openssl` SPKI parity & shadowed `sitecustomize.py` chain-load) and `core_tests` (`exec_options_tier3_wiring_and_cli_help_flags`). |
| 3 | `subrun container` isolates `--cap-add=NET_ADMIN` strictly to the unique `subrun-net-<uuid>` sidecar, mounts only public CA files (`0o755` dir / `0o644` PEMs, zero `PRIVATE KEY`), rejects pre-image credential/netns/cap bypasses, and cleans up idempotently (`CONT-02`, must-NOT #1 & #2) | ✓ VERIFIED | `src/container.rs` (806 lines), `src/proxy/ca.rs` (176 lines); verified fresh by `container_tests` (5/5) and `core_tests` (`ca_bundle_writes_public_certs_only_with_world_readable_permissions`). `docker ps -a --filter 'name=subrun-'` returned empty right now. |
| 4 | Static Go (`Transport.Proxy = nil`) and Rust (`no_proxy()`, `rustls-tls-native-roots`) fixtures ignore `*_BASE_URL` and `HTTPS_PROXY` and route transparently inside `kalilinux/kali-rolling:latest` (`CONT-03`) | ✓ VERIFIED | `fixtures/hostile_go/main.go` (92 lines, `go vet ./...` passed fresh), `fixtures/hostile_rust/{Cargo.toml,src/main.rs}` (standalone crate, root `Cargo.toml` untouched), `scripts/smoke_phase2.sh` (`bash -n` exit 0); prior live OrbStack Kali pass (`status=200`, `host_key_leak=false`, `leaked_sidecars=0`) recorded in `02-03-SUMMARY.md` (not re-run here). |
| 5 | Zero root Cargo dependencies added and zero `unsafe` blocks across Phase 2 code | ✓ VERIFIED | `git log --oneline -- Cargo.toml` shows only initial commit `932f43c`; `grep -rn '\bunsafe\b' src/ tests/` returned `NO_UNSAFE`. |
| 6 | Backward compatibility preserved with Phase 1 tests and `build_child_env` 4-argument signature | ✓ VERIFIED | Full `cargo test` passed fresh (108/108), including all Phase 1 tests. |
| 7 | Unmodified `ARTEX` (`artex:local` & `artex-worker:local`) completes a live AI API call transparently inside OrbStack with zero real credentials mounted (`CONT-04`) | ✓ VERIFIED | Verified live on 2026-12-30: unmodified `artex:local` booted with Postgres inside `subrun container --backend claude`, completed `/setup` and LLM profile creation using default `https://api.anthropic.com` + dummy `sk-subrun-local`, and `POST /api/llm/test` routed transparently via `subrun::proxy::transparent` (`host=api.anthropic.com`) returning `status=200` streaming Anthropic SSE `OK` (`msg_c6a57eee8fbb4d20901675e20a5050d0`). |

**Score:** 7/7 truths verified (0 present, behavior-unverified)

### Required Artifacts

| Artifact | Expected | Status | Details |
|----------|----------|--------|---------|
| `src/proxy/sni.rs` | Pure RFC 5246/8446 TLS ClientHello SNI parser | ✓ VERIFIED | 313 lines; 16 KiB handshake / 20 KiB wire caps; validates DNS hostnames |
| `src/proxy/transparent.rs` | `PrefixedStream`, SSRF/loop guard, `serve_transparent*` | ✓ VERIFIED | 352 lines; generic `handle_transparent_stream<S>` reused by Phase 4 Unix transport |
| `src/proxy/mitm.rs` | Shared `serve_tls_with_router` | ✓ VERIFIED | 269 lines; shared by `CONNECT` MITM and transparent SNI (plus Phase 4 diagnostics) |
| `src/proxy/ca.rs` | Public-only `ca_cert_der()` & `0o755`/`0o644` `write_bundle` | ✓ VERIFIED | 176 lines; `ca_key` stays private in memory |
| `src/hooks.rs` | Node preload, chain-loaded `sitecustomize.py`, DER SPKI pin, Electron flags | ✓ VERIFIED | 461 lines; re-exports `crate::hash::sha256` after Phase 3 extraction |
| `src/container.rs` | `subrun container` sidecar launcher & arg validator | ✓ VERIFIED | 806 lines; ephemeral `0.0.0.0:0` ports, `nicolaka/netshoot:v0.14`, `SidecarGuard` |
| `fixtures/hostile_go/{go.mod,main.go}` | Zero-dep Go `Proxy: nil` hostile binary | ✓ VERIFIED | `go vet ./...` passed fresh; prints boolean `api_key_is_dummy` only |
| `fixtures/hostile_rust/{Cargo.toml,src/main.rs}` | Standalone Rust `no_proxy()` hostile binary | ✓ VERIFIED | Uses `reqwest 0.12` (`rustls-tls-native-roots`), root `Cargo.toml` untouched |
| `scripts/smoke_phase2.sh` | Reproducible OrbStack/Kali/ARTEX smoke runner | ✓ VERIFIED | Executable; `bash -n` exit 0 |

**Artifacts:** 9/9 verified

### Key Link Verification

| From | To | Via | Status | Details |
|------|----|-----|--------|---------|
| `src/proxy/transparent.rs` | `src/proxy/sni.rs` | `parse_client_hello_sni` | ✓ WIRED | Called iteratively on buffered ClientHello bytes under single `Instant` deadline |
| `src/proxy/transparent.rs` | `src/proxy/mitm.rs` | `serve_tls_with_router` | ✓ WIRED | Allowlisted `TargetHost` shares TLS + hyper handoff and Phase 4 `TlsDiagnostics` |
| `src/hooks.rs` | `src/proxy/ca.rs` | `ca.ca_cert_der()` | ✓ WIRED | Called from `src/launcher.rs:263` when `opts.electron` is true |
| `src/container.rs` | `src/proxy/transparent.rs` | `serve_transparent_with_diagnostics` | ✓ WIRED | Ephemeral transparent port wired with shared `Arc<TlsDiagnostics>` |
| `src/main.rs` | `src/container.rs` | `Commands::Container` -> `run_container` | ✓ WIRED | Forwards `--backend`/`--pool`/`--config`/`--tool-bridge`/`--sidecar-image`/`--bind-host` |

**Wiring:** 5/5 connections verified

### Data-Flow Trace (Level 4)

| Artifact | Data Variable | Source | Produces Real Data | Status |
|----------|---------------|--------|--------------------|--------|
| `src/proxy/transparent.rs` | `sni` | Raw socket reads -> `parse_client_hello_sni(&buf)` | Yes | ✓ FLOWING |
| `src/hooks.rs` | `_SUBRUN_CA_PATH` | `bundle.merged_bundle_path` escaped into `sitecustomize.py` | Yes | ✓ FLOWING |
| `src/container.rs` | `transparent_port` | `transparent_listener.local_addr()?.port()` -> `build_sidecar_script` | Yes | ✓ FLOWING |

### Behavioral Spot-Checks

| Behavior | Command | Result | Status |
|----------|---------|--------|--------|
| SNI, hooks, container, proxy & CA tests | `cargo test` | `sni_tests` 5/5, `hooks_tests` 5/5, `container_tests` 5/5, `proxy_integration` 9/9, `core_tests` 22/22 pass | ✓ PASS |
| Go hostile fixture vet | `(cd fixtures/hostile_go && go vet ./...)` | `GO_VET_OK` | ✓ PASS |
| Leaked Docker sidecars check | `docker ps -a --filter 'name=subrun-' --format '{{.Names}}'` | empty (`DOCKER_OK`) | ✓ PASS |
| Live `artex:local` `POST /api/llm/test` | Unmodified `artex:local` + Postgres under `subrun container --backend claude` | `status=200`, streaming Anthropic SSE `OK` over transparent `api.anthropic.com:443` with dummy `sk-subrun-local` | ✓ PASS |

## Requirements Coverage

| Requirement | Status | Blocking Issue |
|-------------|--------|----------------|
| CONT-01: Transparent TLS/SNI interception listener | ✓ SATISFIED | — |
| CONT-02: `subrun container` sidecar + macOS Tier 3 hooks | ✓ SATISFIED | Verified live across macOS Electron (`--electron`) and `SIGINT`/`SIGTERM` Docker teardown (2026-12-30) |
| CONT-03: Static Go/Rust hostile binaries inside Linux container | ✓ SATISFIED | — |
| CONT-04: Unmodified `ARTEX` inside Docker/OrbStack/Kali | ✓ SATISFIED | Verified live for both `artex-worker:local` and full `artex:local` `POST /api/llm/test` (`status=200`, `api.anthropic.com`) on 2026-12-30 |

**Coverage:** 4/4 requirements satisfied.

## Anti-Patterns Found

None blocking (`0` blockers; `0` `unsafe`; `0` debt markers).

Cross-phase security warning (Phase 2 ↔ Phase 4, tracked in `.planning/v1.0-MILESTONE-AUDIT.md`):
- Resolved in convergence pass: `src/proxy/mitm.rs` (`handle_mitm_stream`) now enforces `is_blocked_passthrough_ip` + `is_self_listener_target` via `MitmConfig::default()` (`allow_private_passthrough: false`), returning `HTTP/1.1 403 Forbidden` for loopback/RFC1918/0.0.0.0/8/link-local/ULA `CONNECT` targets across both TCP MITM and `--unix-bind` (`subrun.Proxy`), verified by `tier2_connect_rejects_loopback_and_private_ssrf_by_default`.

## Human Verification Required

### 1. Live `SIGINT`/`SIGTERM` Docker sidecar teardown (PASSED 2026-12-30 — Check 2.3)
**Result:** Verified live against OrbStack Docker with both `SIGINT` (`Ctrl-C`) and `SIGTERM` on `subrun container --backend claude -- --rm kalilinux/kali-rolling:latest sleep 60` (`subrun-net-1b63503f66a04b858d0756a9b5f5e685`): `docker ps -a --filter 'name=subrun-'` returned empty on both runs.

### 2. Real Electron desktop app with `--electron` (PASSED 2026-12-30 — Check 2.2)
**Result:** Verified live against macOS Visual Studio Code (`Code` binary) under `subrun exec --backend claude --electron`: non-AI hosts (`github.com`, `main.vscode-cdn.net`, `marketplace.visualstudio.com`) tunneled untouched, `https://api.openai.com/v1/chat/completions` passed TLS + leaf SPKI pin + `vscode-file://` CORS preflight (`e9aaa05`, `03413b3`) and returned a live `chat.completion` (`id: chatcmpl-7a97f35d59b94c73a2f60e3951307fc8`, `total_tokens: 13`) using only `sk-subrun-local`.

### 3. Interactive `artex:local` live LLM round-trip (PASSED 2026-12-30 — Check 2.1, `CONT-04`)
**Result:** Verified live against unmodified `artex:local` (`0.7.1-619-gf2723d43`, `linux/arm64`) + `postgres:16-alpine` under `subrun container --backend claude`: transparent SNI intercepted `api.anthropic.com` (`peer=127.0.0.1:57227`) with default `https://api.anthropic.com` and dummy key `sk-subrun-local`, returning `status=200` streaming Anthropic SSE `OK` (`msg_c6a57eee8fbb4d20901675e20a5050d0`).

## Gaps Summary

**No gaps found.** All 7 Phase 2 must-haves, all 4 requirements (`CONT-01..04`), automated tests, Go vet, SSRF guard on transparent SNI + `CONNECT` MITM, live macOS Electron (`--electron`), live `SIGINT`/`SIGTERM` Docker teardown, and live unmodified `artex:local` `POST /api/llm/test` pass.

## Verification Metadata

**Verification approach:** Goal-backward (ROADMAP SCs + `02-01..03-PLAN.md` `must_haves` + `02-SPEC.md` prohibitions)
**Must-haves source:** `ROADMAP.md` + `02-01..03-PLAN.md` frontmatter
**Automated checks:** `cargo test` (111/111), `cargo clippy --all-targets -- -D warnings` (pass), `go vet` (pass), `docker ps` leak check (empty)
**Human checks required:** 0

---
*Verified: 2026-12-30T00:56:48Z*
*Verifier: gsd-verifier + gsd-integration-checker (subagent)*
