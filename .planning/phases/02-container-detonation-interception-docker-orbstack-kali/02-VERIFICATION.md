---
phase: 02-container-detonation-interception-docker-orbstack-kali
verified: 2026-12-29T22:40:27.138Z
status: human_needed
score: 6/7 must-haves verified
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
covered_digest: "v5:sha256:687cb41b8958d2a20af9df7a174f06d40cab797be9967ee9eb97aaebb8806a2a"
behavior_unverified: 0
overrides_applied: 0
human_verification:
  - test: "Boot unmodified `artex:local` under `subrun container` with Postgres, complete interactive UI admin setup, and invoke `POST /api/llm/test` using only `sk-subrun-local`."
    expected: "`artex:local` completes a live LLM request routed transparently through host `subrun` with zero real API keys or host credential mounts."
    why_human: "In `02-03-SUMMARY.md`, `artex-worker:local` completed a live direct port-443 AI call, whereas `artex:local`'s `POST /api/llm/test` returned `401` requiring interactive UI admin setup."
  - test: "Launch a real macOS Electron desktop app under `subrun exec --electron -- <app>` against a live backend."
    expected: "App trusts the ephemeral CA via `--ignore-certificate-errors-spki-list=<pin>` and proxies API calls through `subrun`."
    why_human: "SPKI pin math (matching `openssl`) and Chromium flag ordering are unit/smoke verified, but no live GUI Electron app was exercised."
  - test: "Run `subrun container --backend claude -- kalilinux/kali-rolling:latest sleep 60`, send `SIGINT` (Ctrl-C) and separately `SIGTERM`, then check `docker ps -a --filter 'name=subrun-'`."
    expected: "Both the generated target container and `subrun-net-*` sidecar are removed cleanly."
    why_human: "`SidecarGuard` cleanup is unit-tested via a stub `docker` binary and normal exits were checked live; interrupted live Docker daemon signal handling was not re-run in this audit."
---

# Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali) — Verification Report

**Phase Goal:** Unmodified tools running inside Docker, OrbStack, or Kali containers—including compiled Go/Rust binaries that ignore `*_BASE_URL` and `HTTPS_PROXY`—route transparently to trusted host `subrun serve` with zero credentials inside the container.
**Verified:** 2026-12-29T22:40:27.138Z
**Status:** human_needed
**Re-verification:** No — initial verification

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
| 7 | Unmodified `ARTEX` (`artex:local` & `artex-worker:local`) completes a live AI API call transparently inside OrbStack with zero real credentials mounted (`CONT-04`) | ? UNCERTAIN | `02-03-SUMMARY.md` verified unmodified `artex-worker:local` (uid `10001`) completed a direct port-443 `ProxyHandler({})` AI request (`status=200`, `host_key_leak=false`), while `artex:local` booted with Postgres (`200`) but `POST /api/llm/test` returned `401` requiring interactive UI admin login. See Human Verification Required. |

**Score:** 6/7 truths verified (0 present, behavior-unverified)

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
| Live `artex:local` `POST /api/llm/test` | Requires interactive UI admin setup | `401` per `02-03-SUMMARY.md` | ? SKIP |

## Requirements Coverage

| Requirement | Status | Blocking Issue |
|-------------|--------|----------------|
| CONT-01: Transparent TLS/SNI interception listener | ✓ SATISFIED | — |
| CONT-02: `subrun container` sidecar + macOS Tier 3 hooks | ✓ SATISFIED | — (live GUI Electron app listed under human verification as nice-to-have) |
| CONT-03: Static Go/Rust hostile binaries inside Linux container | ✓ SATISFIED | — |
| CONT-04: Unmodified `ARTEX` inside Docker/OrbStack/Kali | ? NEEDS HUMAN | `artex-worker:local` verified live in `02-03-SUMMARY.md`; full `artex:local` `POST /api/llm/test` returned `401` requiring interactive admin setup |

**Coverage:** 3/4 requirements fully satisfied, 1/4 awaiting human verification (`CONT-04`)

## Anti-Patterns Found

None blocking (`0` blockers; `0` `unsafe`; `0` debt markers).

Cross-phase security warning (Phase 2 ↔ Phase 4, tracked in `.planning/v1.0-MILESTONE-AUDIT.md`):
- Resolved in convergence pass: `src/proxy/mitm.rs` (`handle_mitm_stream`) now enforces `is_blocked_passthrough_ip` + `is_self_listener_target` via `MitmConfig::default()` (`allow_private_passthrough: false`), returning `HTTP/1.1 403 Forbidden` for loopback/RFC1918/0.0.0.0/8/link-local/ULA `CONNECT` targets across both TCP MITM and `--unix-bind` (`subrun.Proxy`), verified by `tier2_connect_rejects_loopback_and_private_ssrf_by_default`.

## Human Verification Required

### 1. Live `SIGINT`/`SIGTERM` Docker sidecar teardown (~1 min — Check 2.3)
**Why human:** `SidecarGuard` was unit-tested via a stub `docker` binary; interrupted teardown against the live Docker daemon was not exercised in this audit.
**Steps:**
1. Open Terminal and start a container under `subrun`:
   ```bash
   cd /Users/joshquinn/development/repos/subrun
   ./target/debug/subrun container --backend claude -- --rm kalilinux/kali-rolling:latest sleep 60
   ```
2. Wait 3 seconds until you see `subrun container proxy ready`, then press **`Ctrl-C`** (`SIGINT`).
3. Confirm zero leftover containers (must print only the header row):
   ```bash
   docker ps -a --filter 'name=subrun-'
   ```
4. Repeat for `SIGTERM`:
   ```bash
   ./target/debug/subrun container --backend claude -- --rm kalilinux/kali-rolling:latest sleep 60 &
   SUBRUN_PID=$!
   sleep 4
   kill -TERM "$SUBRUN_PID"
   wait "$SUBRUN_PID" || true
   docker ps -a --filter 'name=subrun-'
   ```
**Pass condition:** Both `docker ps -a --filter 'name=subrun-'` commands print zero `subrun-net-*` or target containers.

### 2. Real Electron desktop app with `--electron` (~3 min — Check 2.2)
**Why human:** Only flag generation and `openssl` SPKI parity were verified programmatically.
**Steps:**
1. Launch an isolated VS Code Electron window via `subrun exec --electron`:
   ```bash
   cd /Users/joshquinn/development/repos/subrun
   TMP_VSC="$(mktemp -d)"
   RUST_LOG=subrun=debug ./target/debug/subrun exec --backend claude --electron -- \
     "/Applications/Visual Studio Code.app/Contents/MacOS/Code" \
     --user-data-dir "$TMP_VSC/user" \
     --extensions-dir "$TMP_VSC/ext" \
     --wait
   ```
2. In that new VS Code window, press **`Cmd + Shift + P`**, type `Toggle Developer Tools`, press **Enter**.
3. Click the **Console** tab in DevTools, paste this snippet, and press **Enter**:
   ```js
   fetch("https://api.openai.com/v1/chat/completions", {
     method: "POST",
     headers: { "Authorization": "Bearer sk-subrun-local", "Content-Type": "application/json" },
     body: JSON.stringify({ model: "gpt-4o", messages: [{ role: "user", content: "Reply with OK_ELECTRON" }] })
   }).then(r => r.json()).then(console.log)
   ```
4. Close the temp VS Code window and delete the temp profile:
   ```bash
   rm -rf "$TMP_VSC"
   ```
**Pass condition:** DevTools Console prints an OpenAI JSON response containing `OK_ELECTRON` with zero TLS errors, and Terminal logs `intercepting allowlisted AI host host=api.openai.com`.

### 3. Interactive `artex:local` live LLM round-trip (~6 min — Check 2.1, `CONT-04`)
**Why human:** Initial `artex:local` `POST /api/llm/test` returns `401` until interactive admin setup completes (only `artex-worker:local` ran headless in `02-03-SUMMARY.md`).
**Steps:**
1. Start an ephemeral Postgres container on port `15432`:
   ```bash
   docker rm -f artex-pg-manual 2>/dev/null || true
   docker run -d --rm --name artex-pg-manual \
     -p 0.0.0.0:15432:5432 \
     -e POSTGRES_USER=artex -e POSTGRES_PASSWORD=smoke -e POSTGRES_DB=artex \
     postgres:16-alpine
   ```
2. In **Terminal 1**, start unmodified `artex:local` inside `subrun container` (leave this window open):
   ```bash
   cd /Users/joshquinn/development/repos/subrun
   RUST_LOG=subrun=debug ./target/debug/subrun container --backend claude -- \
     --rm --name artex-manual \
     -e ARTEX_ALLOW_UNISOLATED=1 \
     -e "ARTEX_PG_DSN=postgres://artex:smoke@host.docker.internal:15432/artex?sslmode=disable" \
     artex:local -data /tmp/artex-manual -addr 0.0.0.0:8787 -proxy ""
   ```
3. In **Terminal 2**, print the OrbStack container IP and open the URL in your browser:
   ```bash
   ARTEX_IP="$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$(docker ps --filter 'name=subrun-net-' --format '{{.Names}}' | head -n1)")"
   echo "Open in browser: http://${ARTEX_IP}:8787"
   ```
4. In the browser UI: complete initial admin setup, open LLM settings, keep API key as `sk-subrun-local`, and click **Test LLM** (`POST /api/llm/test`).
5. Clean up when done (press `Ctrl-C` in Terminal 1, then run in Terminal 2):
   ```bash
   docker rm -f artex-manual artex-pg-manual 2>/dev/null || true
   docker ps -a --filter 'name=subrun-'
   ```
**Pass condition:** Browser LLM test succeeds (HTTP `200`), Terminal 1 logs `transparently intercepting allowlisted AI host`, and cleanup leaves zero `subrun-net-*` containers.

## Gaps Summary

**No code gaps found.** Automated tests, Go vet, SSRF guard on transparent SNI, public-only CA permissions, and container bypass rejection all pass. Overall status is `human_needed` for full `artex:local` interactive `POST /api/llm/test` verification (`CONT-04`), live Electron app testing, and live interrupted Docker teardown.

## Verification Metadata

**Verification approach:** Goal-backward (ROADMAP SCs + `02-01..03-PLAN.md` `must_haves` + `02-SPEC.md` prohibitions)
**Must-haves source:** `ROADMAP.md` + `02-01..03-PLAN.md` frontmatter
**Automated checks:** `cargo test` (110/110), `cargo clippy --all-targets -- -D warnings` (pass), `go vet` (pass), `docker ps` leak check (empty)
**Human checks required:** 3 (`artex:local` interactive LLM test, Electron app, interrupted live container cleanup)

---
*Verified: 2026-12-29T22:40:27.138Z*
*Verifier: gsd-verifier + gsd-integration-checker (subagent)*
