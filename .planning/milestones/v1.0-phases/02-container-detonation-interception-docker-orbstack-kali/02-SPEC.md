# Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali) — Specification

**Created:** 2026-12-29
**Ambiguity score:** 0.12 (gate: ≤ 0.20)
**Requirements:** 5 locked

## Goal

Unmodified tools inside Docker, OrbStack, or Kali containers—including static Go and Rust binaries ignoring `*_BASE_URL` and `HTTPS_PROXY`, plus unmodified `artex:local`—route AI API traffic transparently through host `subrun serve` with zero real credentials in the container, while macOS `subrun exec` adds Tier 3 runtime and Electron interception hooks.

## Background

Phase 1 delivered full OpenAI/Anthropic text, tool-calling (`--tool-bridge auto|mcp|xml`), and structured JSON support across `claude`, `copilot --acp`, and `agy acp` (41 tests, 23/23 live `--mitm-only` smoke tests passing on macOS). Currently, `subrun` intercepts only cooperative Tier 1 (`*_BASE_URL`) and explicit Tier 2 HTTP `CONNECT` proxy (`HTTPS_PROXY`) traffic (`src/proxy/mitm.rs`). Binaries inside Docker/OrbStack/Kali that ignore `HTTPS_PROXY` bypass interception, `subrun` has no `subrun container` sidecar launcher, and macOS `subrun exec` lacks Tier 3 `NODE_OPTIONS`/`PYTHONPATH`/Electron hooks.

## Requirements

1. **R1 — Transparent TLS SNI listener (`CONT-01`)**: `subrun serve` exposes an optional transparent TLS SNI listener (`--transparent-bind <addr>`) that accepts direct port-443 TLS connections without HTTP `CONNECT`, parses the TLS ClientHello SNI hostname, terminates allowlisted AI domains (`TargetHost`) with dynamic `rcgen` leaf certs into the unified `axum::Router`, and tunnels non-AI SNI flows untouched via raw TCP to `<sni>:443`.
   - Current: `src/proxy/mitm.rs` only handles explicit HTTP `CONNECT` proxy framing; direct TLS sockets are rejected with `405 Method Not Allowed`.
   - Target: Pure Rust ClientHello SNI parser handles fragmented TCP reads cleanly without consuming bytes needed by `TlsAcceptor` or passthrough upstream TCP (replaying peeked/buffered initial bytes into `TlsAcceptor` or `copy_bidirectional`); non-TLS or missing-SNI connections close cleanly without panicking; allowlisted AI hosts (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`) serve the exact same `axum::Router`.
   - Acceptance: Unit tests cover full, fragmented (1-byte), missing-SNI, and malformed ClientHello frames; real-socket integration test connects a raw `tokio-rustls` client (NO HTTP `CONNECT`) directly to `--transparent-bind` for `api.openai.com` and `api.anthropic.com` and verifies streaming + tool-calling responses, plus a non-AI SNI passthrough test.

2. **R2 — `subrun container` sidecar transparent launcher (`CONT-02`)**: A new `subrun container --backend <...> [--tool-bridge auto|mcp|xml] [--image <img_or_docker_args...>] -- <docker run args>` subcommand starts host `subrun` listeners (HTTP + `CONNECT` MITM + transparent SNI) on ephemeral non-colliding ports, launches a lightweight netns sidecar container with `NET_ADMIN` that installs `iptables` `OUTPUT -p tcp --dport 443 -j DNAT` (or `REDIRECT` + forwarder) rules redirecting container outbound port-443 traffic to host `subrun`'s transparent SNI port, mounts ONLY the ephemeral public CA PEM into the target container (`--network=container:<sidecar>`), injects dummy API keys (`sk-subrun-local`), runs the unmodified target container, and tears down the sidecar cleanly on exit or Ctrl-C.
   - Current: `subrun serve` prints manual Docker `HTTPS_PROXY` hints only; no `subrun container` subcommand or netns sidecar exists.
   - Target: Single command wraps any unmodified Docker/OrbStack/Kali image with unique per-run sidecar name (`subrun-net-<uuid>`) and ephemeral host ports (safe for concurrent runs and avoiding `artex:local`'s `:8787`/`:8788` ports), installs CA into standard Linux CA env vars + mounted PEM, keeps real host credentials strictly on the macOS host, and guarantees sidecar cleanup on normal exit, error, or SIGINT.
   - Acceptance: Unit tests verify sidecar `docker run` argv, target container `docker run` argv (`--network=container:...`, zero host credential mounts, dummy keys only), unique naming, and cleanup lifecycle; live OrbStack test verifies `kalilinux/kali-rolling:latest` runs unmodified with zero orphaned sidecars after exit.

3. **R3 — macOS Tier 3 runtime & Electron interception hooks (`CONT-02`)**: `subrun exec` adds opt-in/auto Tier 3 interception helpers for uncooperative interpreted and desktop runtimes on macOS without elevated privileges:
   - **Node.js preload (`--hook-node` / enabled by default when non-destructive)**: writes a tiny ephemeral `.cjs` preload script configuring `undici`/global proxy agent for legacy Node scripts and appends `--require <hook.cjs>` to existing `NODE_OPTIONS` (preserving any pre-existing flags cleanly).
   - **Python `sitecustomize.py` (`--hook-python` / enabled by default)**: writes an ephemeral `sitecustomize.py` patching `certifi.where()` / `ssl` default CA paths to return the merged PEM bundle and prepends its directory to existing `PYTHONPATH` (preserving existing entries with `:`, or setting cleanly when empty).
   - **Electron launch flags (`--electron`)**: computes the base64 SHA-256 SPKI pin of the ephemeral CA cert and injects Chromium flags (`--proxy-server=http://127.0.0.1:<mitm_port>` or `--host-resolver-rules` + `--ignore-certificate-errors-spki-list=<spki_hash>`) into the launched command args.
   - Current: `src/launcher.rs` only sets Tier 1 + Tier 2 env vars; no preload scripts, `PYTHONPATH` preservation, or SPKI hash flags exist.
   - Target: Clean, idempotent env-merging helpers (handling empty, single, and multi-entry existing `NODE_OPTIONS`/`PYTHONPATH` without duplicate separators), SPKI pin derived from `rcgen` CA DER public key, and temp hook files cleaned up on exit.
   - Acceptance: Unit tests cover empty/existing/adjacent `NODE_OPTIONS` and `PYTHONPATH` merging, SPKI base64 SHA-256 derivation against OpenSSL/DER reference, and Electron arg injection; live test verifies a Python script using `certifi` / ignoring `SSL_CERT_FILE` and a Node script honor the Tier 3 hooks cleanly.

4. **R4 — Compiled static Go & Rust hostile container fixtures (`CONT-03`)**: Minimal compiled Linux `arm64`/`amd64` Go and Rust binaries that hardcode `https://api.openai.com/v1/chat/completions` and explicitly ignore `OPENAI_BASE_URL` AND `HTTPS_PROXY` (e.g., Go `http.Transport{Proxy: nil}`, Rust `reqwest` with `no_proxy()` + `rustls-native-certs` / system CA) route transparently through host `subrun` inside a Docker/OrbStack/Kali container and complete a live request.
   - Current: Only Python and Node fixtures exist, all using `HTTPS_PROXY` on the macOS host.
   - Target: Self-contained Go (`fixtures/hostile_go/main.go`) and Rust (`fixtures/hostile_rust/`) hostile clients compiled for Linux container arch and executed inside `kalilinux/kali-rolling:latest` via `subrun container`, proving port-443 transparent interception works when `HTTPS_PROXY` and `*_BASE_URL` are completely ignored.
   - Acceptance: Both Go (`Proxy: nil`) and Rust (`no_proxy()`) container runs exit 0 against live host `subrun` (verified via `scripts/smoke_phase2.sh`) while `env` inside the container shows only dummy API keys.

5. **R5 — Unmodified `artex:local` / `artex-worker:local` live transparent verification (`CONT-04`)**: Prove that the unmodified local Docker image (`artex:local` or `artex-worker:local`) completes a real AI API call routed transparently through host `subrun` inside OrbStack with zero real API keys or host credential directories mounted in the container.
   - Current: `artex:local` and `artex-worker:local` are present in local Docker (`Entrypoint=["/app/start.sh"]`, `Cmd=["-addr",":8787","-proxy",":8788"]`, Python 3.12), never tested through `subrun`.
   - Target: Reproducible smoke check inside `scripts/smoke_phase2.sh` launches `artex:local` (or `artex-worker:local` running an unmodified AI call / ARTEX health + single LLM turn) under `subrun container` with `OPENAI_API_KEY=sk-subrun-local` / `ANTHROPIC_API_KEY=sk-subrun-local`, verifies transparent interception on host `subrun`, and cleans up all containers afterward.
   - Acceptance: `scripts/smoke_phase2.sh` exits 0 on this Mac showing transparent interception of Go (`Proxy: nil`), Rust (`no_proxy()`), Kali, and unmodified `artex:local`/`artex-worker:local`, with `docker ps -a` confirming zero leaked `subrun-net-*` sidecars.

## Boundaries

**In scope:**
- Transparent TLS ClientHello SNI parser and direct port-443 listener (`--transparent-bind`) feeding the unified `axum::Router`
- `subrun container` CLI subcommand managing per-run netns sidecar (`iptables` port-443 redirect), CA cert mounting, dummy env injection, and guaranteed teardown
- macOS Tier 3 runtime/desktop hooks (`NODE_OPTIONS`, `PYTHONPATH` `sitecustomize.py`, `--electron` SPKI pin flags)
- Compiled Go (`Proxy: nil`) and Rust (`no_proxy()`) hostile fixtures, Kali container smoke test, and unmodified `artex:local` / `artex-worker:local` transparent smoke verification (`scripts/smoke_phase2.sh`)

**Out of scope:**
- Rootless non-`CAP_NET_ADMIN` Linux netstack (`unshare -Urn` + `gvisor-tap-vsock` / `graftcp`) — moved to v2/Phase 4 backlog per user selection
- Multi-subscription pooling, rolling `5h`/`7d` quota failover, prefix-matched warm sessions, and live `vscode.lm` verification — Phase 3
- Qubes OS `ProxyVM`, `qrexec`/`vsock` transport, and TLS pinning diagnostics — Phase 4
- Running a full autonomous `ARTEX` penetration test campaign — Phase 2 verifies transparent AI API interception of the unmodified image only
- Windows host support — permanently excluded

## Constraints

- **Credential Isolation**: Containerized targets and sidecars MUST NEVER mount `~/.claude`, `~/.copilot`, `~/.gemini`, `~/.config`, or real API keys; only the public ephemeral CA `.pem` file is mounted read-only.
- **No Port Collisions**: `subrun container` binds ephemeral host ports (never hardcoding `:8787`/`:8788`, which `artex:local` itself uses internally) and generates unique sidecar container names per run so concurrent runs do not collide.
- **Zero `unsafe` & Clean Build**: `cargo test` and `cargo clippy --all-targets -- -D warnings` pass with zero warnings; minimal/zero new crate dependencies unless clearly justified (pure Rust TLS ClientHello SNI parsing needs zero new crates).
- **Backward Compatibility**: All 41 Phase 1 tests and `scripts/smoke_phase1.sh` continue passing unchanged.

## Acceptance Criteria

- [ ] `cargo test` and `cargo clippy --all-targets -- -D warnings` pass with 0 warnings and 0 failures
- [ ] `subrun serve --transparent-bind <addr>` terminates allowlisted AI SNI connections directly without HTTP `CONNECT` and tunnels non-AI SNI flows untouched via raw TCP
- [ ] Pure Rust TLS ClientHello SNI parser handles 1-byte fragmented reads, missing SNI, and malformed non-TLS bytes without panicking
- [ ] `subrun exec` preserves existing `NODE_OPTIONS` / `PYTHONPATH` while injecting Tier 3 hooks cleanly, and `--electron` computes the exact SHA-256 base64 SPKI pin of the ephemeral CA
- [ ] `subrun container` launches a unique netns sidecar + target container with transparent port-443 redirection, mounted public CA only, and guaranteed cleanup on exit or Ctrl-C
- [ ] Compiled Go (`Proxy: nil`) and Rust (`no_proxy()`) hostile binaries running inside `kalilinux/kali-rolling:latest` complete live AI requests via host `subrun` while ignoring `*_BASE_URL` and `HTTPS_PROXY`
- [ ] Unmodified `artex:local` or `artex-worker:local` completes a live AI API call routed transparently through host `subrun` inside OrbStack with zero real credentials in the container and zero leaked sidecars after exit
- [ ] **MUST NOT:** `subrun container` MUST NOT mount host credential directories (`~/.claude`, `~/.copilot`, `~/.gemini`, `~/.aws`, `~/.ssh`) or pass real host API keys into either the sidecar or target container
- [ ] **MUST NOT:** `subrun container` MUST NOT write the ephemeral CA private key to disk or expose it to any container
- [ ] **MUST NOT:** Transparent SNI listener MUST NOT MITM non-allowlisted domains (all non-AI SNI traffic must tunnel raw TCP untouched)

## Edge Coverage

**Coverage:** 7/7 applicable edges resolved · 0 unresolved

| Category | Requirement | Status | Resolution / Reason |
|----------|-------------|--------|---------------------|
| Fragmented / missing / non-TLS ClientHello bytes | R1 | ✅ covered | Buffered prefix peek + pure SNI parser; unit tests with 1-byte chunk splits, empty SNI, and garbage bytes |
| Concurrent runs & interrupted teardown (`SIGINT` / target failure) | R2, R4, R5 | ✅ covered | Unique `subrun-net-<uuid>` sidecar names + ephemeral host ports + `Drop`/signal cleanup guard verifying `docker rm -f <sidecar>` |
| Pre-existing `NODE_OPTIONS` / `PYTHONPATH` adjacency & merging | R3 | ✅ covered | Appends `--require ...` with single space and prepends hook dir with `:` without clobbering existing values |
| Empty / absent `NODE_OPTIONS` / `PYTHONPATH` | R3 | ✅ covered | Sets exact value with no leading/trailing `:` or whitespace |
| Stable env var / arg ordering (`--electron` flags) | R3 | ✅ covered | Deterministic flag ordering verified by unit tests |
| Non-AI SNI passthrough & self-loop prevention | R1 | 🧪 backstop | Non-AI SNI tunnels raw TCP via `copy_bidirectional`; rejects loopback/private destination IPs when connecting upstream to avoid redirect loops |
| `artex:local` internal port `:8787`/`:8788` collision | R2, R5 | ✅ covered | `subrun container` binds ephemeral host ports (`0`) so it never collides with `artex:local`'s internal ports |

## Prohibitions (must-NOT)

**Coverage:** 3/3 applicable prohibitions resolved · 0 unresolved

| Prohibition (must-NOT statement) | Requirement | Status | Verification / Reason |
|----------------------------------|-------------|--------|------------------------|
| MUST NOT mount host credential paths or forward real host AI API keys into sidecar or target containers | R2, R5 | resolved | verification: `test` (unit test inspecting generated `docker run` argv & env; smoke check asserting `env` inside container contains only `sk-subrun-local`) |
| MUST NOT write the ephemeral CA private key to disk or share it with containers | R2 | resolved | verification: `test` (assert `CaBundlePaths` contains public cert PEMs only and zero `PRIVATE KEY` markers on disk) |
| MUST NOT terminate TLS for non-allowlisted domains on the transparent SNI listener | R1 | resolved | verification: `test` (real-socket integration test verifying non-AI SNI host connects to raw upstream server without TLS termination by `subrun`) |

## Ambiguity Report

| Dimension           | Score | Min  | Status | Notes                                                            |
|---------------------|-------|------|--------|------------------------------------------------------------------|
| Goal Clarity        | 0.90  | 0.75 | ✓      | Exact CLI subcommand, transparent SNI listener, Tier 3, ARTEX    |
| Boundary Clarity    | 0.92  | 0.70 | ✓      | Rootless `gvisor-tap-vsock`, Phase 3 pooling, Qubes out of scope |
| Constraint Clarity  | 0.86  | 0.65 | ✓      | Credential isolation, ephemeral ports, zero `unsafe`             |
| Acceptance Criteria | 0.85  | 0.70 | ✓      | 10 pass/fail checkboxes including 3 negative must-NOT criteria   |
| **Ambiguity**       | **0.12** | ≤0.20 | ✓   | `1.0 - (0.35*0.90 + 0.25*0.92 + 0.20*0.86 + 0.20*0.85) = 0.113`  |

Status: ✓ = met minimum, ⚠ = below minimum (planner treats as assumption)

## Interview Log

| Round | Perspective     | Question summary | Decision locked |
|-------|-----------------|------------------|-----------------|
| 1     | Researcher      | Container interception scope: sidecar + `subrun container`, compose only, or add rootless `gvisor-tap-vsock`? | Transparent SNI listener on `subrun serve` + `subrun container` sidecar launcher (Docker/OrbStack/Kali `iptables` netns + CA mount); rootless `gvisor-tap-vsock` deferred |
| 1     | Boundary Keeper | Keep macOS Tier 3 runtime/Electron hooks in Phase 2 or split out? | Include macOS Tier 3 hooks (`NODE_OPTIONS`, Python `sitecustomize.py`, `--electron` SPKI flags) in Phase 2 |
| 1     | Simplifier      | Phase 2 `ARTEX` acceptance bar (`artex:local` / `artex-worker:local` already in Docker)? | Verify unmodified `artex:local` / `artex-worker:local` completes a live AI API call transparently via host `subrun` alongside static Go + Rust + Kali fixtures |

---

*Phase: 02-container-detonation-interception-docker-orbstack-kali*
*Spec created: 2026-12-29*
*Next step: `02-CONTEXT.md` -> `/gsd-plan-phase 2`*
