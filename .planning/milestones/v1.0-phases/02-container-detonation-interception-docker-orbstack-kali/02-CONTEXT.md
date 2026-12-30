# Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali) - Context

**Gathered:** 2026-12-29
**Status:** Ready for planning

<domain>
## Phase Boundary

Add a direct transparent TLS SNI listener (`--transparent-bind`) to `subrun serve`, a `subrun container` Docker/OrbStack/Kali netns sidecar launcher (`iptables` port-443 redirect + read-only public CA mount + guaranteed teardown), and macOS Tier 3 runtime/Electron hooks (`NODE_OPTIONS`, `PYTHONPATH` `sitecustomize.py`, `--electron` SPKI flags). Verify live on macOS/OrbStack against compiled Go (`Proxy: nil`) and Rust (`no_proxy()`) binaries inside `kalilinux/kali-rolling:latest` plus unmodified `artex:local` / `artex-worker:local` with zero host credentials inside containers.

</domain>

<spec_lock>
## Requirements (locked via SPEC.md)

**5 requirements are locked.** See `02-SPEC.md` for full requirements, boundaries, and acceptance criteria.

Downstream agents MUST read `02-SPEC.md` before planning or implementing. Requirements are not duplicated here.

**In scope (from SPEC.md):**
- Transparent TLS ClientHello SNI parser and direct port-443 listener (`--transparent-bind`) feeding the unified `axum::Router`
- `subrun container` CLI subcommand managing per-run netns sidecar (`iptables` port-443 redirect), CA cert mounting, dummy env injection, and guaranteed teardown
- macOS Tier 3 runtime/desktop hooks (`NODE_OPTIONS`, `PYTHONPATH` `sitecustomize.py`, `--electron` SPKI pin flags)
- Compiled Go (`Proxy: nil`) and Rust (`no_proxy()`) hostile fixtures, Kali container smoke test, and unmodified `artex:local` / `artex-worker:local` transparent smoke verification (`scripts/smoke_phase2.sh`)

**Out of scope (from SPEC.md):**
- Rootless non-`CAP_NET_ADMIN` Linux netstack (`unshare -Urn` + `gvisor-tap-vsock` / `graftcp`) — deferred to v2 backlog
- Multi-subscription pooling, rolling `5h`/`7d` quota failover, prefix-matched warm sessions, and live `vscode.lm` verification — Phase 3
- Qubes OS `ProxyVM`, `qrexec`/`vsock` transport, and TLS pinning diagnostics — Phase 4
- Running a full autonomous `ARTEX` penetration test campaign — Phase 2 verifies transparent AI API interception only
- Windows host support — permanently excluded

</spec_lock>

<decisions>
## Implementation Decisions

### Transparent SNI Listener & Container Sidecar
- **D-01:** Add `--transparent-bind <addr>` to `subrun serve` (default disabled unless passed; used automatically by `subrun container` on an ephemeral host port). Parse TLS ClientHello SNI in pure Rust (zero new crates), replay the buffered prefix bytes into `tokio_rustls::TlsAcceptor` for allowlisted `TargetHost`s (handing off to the exact same `axum::Router`) or into raw TCP `copy_bidirectional` for non-AI hosts — **Reversibility:** reversible.
- **D-02:** Add `subrun container --backend <...> [--tool-bridge auto|mcp|xml] [--sidecar-image <img_name>] -- <docker run args...>` — **Reversibility:** costly — establishes the container CLI UX. Use a lightweight netns sidecar container (`--cap-add=NET_ADMIN`, unique name `subrun-net-<uuid>`) that installs `iptables` `OUTPUT -t nat -p tcp --dport 443 -j DNAT` (or `REDIRECT` + tiny TCP forwarder to `host.docker.internal:<transparent_port>`), and launch the unmodified target container with `--network=container:<sidecar>` + read-only public CA PEM mount + CA env vars + dummy API keys (`sk-subrun-local`).
- **D-03:** Guarantee zero port collisions with target apps like `artex:local` (whose entrypoint uses `:8787`/`:8788` internally) by binding ephemeral host ports (`0.0.0.0:0` or OrbStack-reachable host interface) and cleaning up the sidecar via both normal exit and `SIGINT`/`SIGTERM` handler (`docker rm -f <sidecar>`).

### macOS Tier 3 Hooks
- **D-04:** Extend `subrun exec` with Tier 3 hooks: ephemeral Node preload `.cjs` merged cleanly into `NODE_OPTIONS`, ephemeral Python `sitecustomize.py` prepended cleanly into `PYTHONPATH` (patching `certifi.where()` when `certifi` is installed), and `--electron` flag computing the ephemeral CA's SHA-256 base64 SPKI pin and injecting Chromium proxy + `--ignore-certificate-errors-spki-list=<hash>` flags. Provide `--no-tier3-hooks` opt-out if a target rejects preload vars.

### Verification Targets
- **D-05:** Verify live inside OrbStack (`Arch=aarch64`, Docker 29.10.2) with: (1) compiled Go (`http.Transport{Proxy: nil}`) and Rust (`reqwest` `no_proxy()`) hostile Linux binaries running inside `kalilinux/kali-rolling:latest`, and (2) unmodified `artex:local` or `artex-worker:local` completing a real AI API call routed transparently through host `subrun` with zero real host credentials in the container.

### the agent's Discretion
- Sidecar base image choice (e.g., `alpine` with `iptables` or `kalilinux/kali-rolling` / minimal built helper image with `iptables` + `socat`/forwarder — note on OrbStack macOS, `host.docker.internal` resolves to the host IP inside the sidecar so `iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT --to-destination <host_ip>:<transparent_port>` works directly without even needing `socat` if `ip_forward`/DNAT resolves cleanly; verify empirically in Wave 2!).
- Exact pure-Rust module layout (`src/proxy/sni.rs`, `src/proxy/transparent.rs`, `src/container.rs`, `src/hooks.rs`).
- Exact Go/Rust cross-compilation helper inside `scripts/smoke_phase2.sh` (`GOOS=linux GOARCH=arm64 go build` + container-built or target-built Rust binary matching `docker info` arch).

</decisions>

<canonical_refs>
## Canonical References

**Downstream agents MUST read these before planning or implementing.**

### Phase Specification & Project Memory
- `.planning/phases/02-container-detonation-interception-docker-orbstack-kali/02-SPEC.md` — Locked Phase 2 requirements (R1–R5), edges, and must-NOT prohibitions
- `.planning/PROJECT.md` — Core value, security constraints, and key decisions
- `.planning/REQUIREMENTS.md` — Traceability (`CONT-01..04`)
- `.planning/codebase/ARCHITECTURE.md` — Existing hexagonal Rust layout and invariants

### Existing Source
- `src/domain.rs` — `TargetHost` allowlist (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`)
- `src/proxy/ca.rs` — `CertificateAuthority`, `rcgen` CA cert generation, `server_config_for`, `write_bundle`
- `src/proxy/mitm.rs` — Existing `CONNECT` proxy + `tokio_rustls::TlsAcceptor` + `AutoBuilder` + `TowerToHyperService` handoff
- `src/proxy/router.rs` — Unified `axum::Router`
- `src/launcher.rs` — `run_exec`, `run_serve`, `build_child_env`
- `src/main.rs` — `clap` CLI subcommands

</canonical_refs>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/proxy/mitm.rs`: Already wires `ca.server_config_for(target_host)` -> `TlsAcceptor::from(server_config).accept(...)` -> `AutoBuilder::new(TokioExecutor::new()).serve_connection(TokioIo::new(tls_stream), TowerToHyperService::new(router))`. Transparent SNI listener reuses this exact handoff by wrapping the `TcpStream` in a tiny `PrefixedStream { prefix: Vec<u8>, offset: usize, inner: TcpStream }` implementing `AsyncRead` + `AsyncWrite`!
- `src/proxy/ca.rs`: Already generates `rcgen::Certificate` whose DER bytes contain the SubjectPublicKeyInfo (`SPKI`) needed for `--electron` `--ignore-certificate-errors-spki-list=<base64-sha256>` (and `ring::digest::SHA256` + `base64` are already transitive deps, or pure-Rust SHA-256 / checking `Cargo.toml`!).

### Established Patterns
- Pure parsers in dedicated modules tested with 1-byte chunk splits (`src/bridge/xml.rs` pattern -> mirror for `src/proxy/sni.rs`).
- Real-socket TLS tests in `tests/proxy_integration.rs` using `MockBackend`.
- Zero `unsafe`, `cargo clippy --all-targets -- -D warnings`.

### Live Environment Facts (Verified 2026-12-29)
- OrbStack running: Docker `29.10.2`, `linux/aarch64`.
- Local images already present: `kalilinux/kali-rolling:latest`, `artex:local`, `artex-worker:local`, `artex-egress-proxy:local`, `node:22-alpine`, `curlimages/curl:latest`.
- `artex:local` uses `Entrypoint=["/app/start.sh"]`, `Cmd=["-addr",":8787","-proxy",":8788"]`, Python 3.12.16.
- Host has `/opt/homebrew/bin/go`, `rustc 1.100.1`, `cargo`, `claude`, `copilot`, `agy`.

</code_context>

<specifics>
## Specific Ideas

- Using `PrefixedStream` over `TcpStream` for transparent SNI lets us peek/read the TLS ClientHello cleanly once, parse SNI in pure Rust (RFC 5246 / RFC 8446 record + handshake + extension `0x0000`), and replay the exact raw ClientHello bytes seamlessly into either `TlsAcceptor` or raw upstream `TcpStream`!
- In `subrun container`, remember to pass `--cap-add=NET_ADMIN` ONLY to the tiny network sidecar — NEVER to the untrusted target container! The untrusted target container runs unprivileged and shares `--network=container:<sidecar>`, so untrusted code cannot flush `iptables` rules!

</specifics>

<deferred>
## Deferred Ideas

- Rootless non-`CAP_NET_ADMIN` Linux netstack (`unshare -Urn` + `gvisor-tap-vsock` / `graftcp`) -> moved to v2 backlog (`INTC-02`).
- Multi-subscription pooling, quota tracking, and live `vscode.lm` bridge -> Phase 3.
- Qubes OS `ProxyVM`, `qrexec`/`vsock` transport -> Phase 4.

</deferred>

---

*Phase: 02-container-detonation-interception-docker-orbstack-kali*
*Context gathered: 2026-12-29*
