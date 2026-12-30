---
phase: 02-container-detonation-interception-docker-orbstack-kali
plan: 01
type: summary
wave: 1
branch: phase-2/wave-1
base_commit: d081efc
commits:
  - a5168af
  - ad5f933
  - 466bc93
requirements:
  - CONT-01
status: complete
---

# Plan 02-01 Summary — Pure-Rust TLS ClientHello SNI Parser & Transparent TLS Listener

## Objective
Add a pure-Rust TLS ClientHello SNI parser and direct transparent TLS SNI listener (`--transparent-bind`) to `subrun serve`, sharing the existing `CertificateAuthority` and unified `axum::Router` via an extracted `serve_tls_with_router` helper, with zero new Cargo dependencies and zero `unsafe` code.

## Commits on `phase-2/wave-1`
- `a5168af` — `feat(proxy): add pure-Rust SNI parser and transparent TLS listener tracer`
- `ad5f933` — `feat(proxy): add non-AI raw TCP SNI passthrough, SSRF guard, and SNI tests`
- `466bc93` — `feat(cli): wire --transparent-bind on subrun serve`
- Summary commit follows this file.

## Artifacts Created & Modified
- `src/proxy/sni.rs` (new, pure zero-IO): `MAX_CLIENT_HELLO_BYTES` (16 KiB), `MAX_CLIENT_HELLO_WIRE_BYTES` (20 KiB), exhaustive `SniParseResult`, and `parse_client_hello_sni`. Returns `NotTls` immediately when `buf[0] != 0x16`, walks contiguous single- or multi-record TLS Handshake (`0x16`) frames with RFC 5246/8446 structural validation (rejecting duplicate `server_name` extensions or duplicate `host_name` entries, odd `cipher_suites_len`, empty `compression_methods`, invalid record versions/lengths, oversized handshake payloads/wire buffers, and non-DNS hostname bytes), strips a single trailing dot, and lowercases valid hostnames.
- `src/proxy/mitm.rs` (modified): extracted `pub(crate) async fn serve_tls_with_router<S>` shared by HTTP `CONNECT` MITM and transparent SNI interception.
- `src/proxy/transparent.rs` (new): `PrefixedStream<S>` replaying buffered ClientHello prefix bytes before delegating to `inner` (dropping the prefix allocation once drained), `TransparentConfig` (default `passthrough_port: 443`, `allow_private_passthrough: false`, `read_timeout: 10s`, test-only `passthrough_connect_override: None`), `is_blocked_passthrough_ip` (blocks `0.0.0.0/8` incl. OrbStack `0.250.250.254`, loopback, RFC1918 private, link-local, broadcast, multicast, IPv6 unspecified/loopback/multicast/ULA/link-local, and IPv4-mapped encodings), `serve_transparent`, and `serve_transparent_with_config`. Spawns one task per accepted socket under a single `Instant` ClientHello deadline; allowlisted `TargetHost` domains terminate TLS via `serve_tls_with_router`; non-AI hosts resolve once, reject blocked IPs and self-listener targets, connect directly to the validated `SocketAddr` (avoiding DNS rebinding), and tunnel raw TCP via `copy_bidirectional`.
- `src/proxy/mod.rs` (modified): exported `pub mod sni;` and `pub mod transparent;`.
- `src/launcher.rs` & `src/main.rs` (modified): added `transparent_bind: Option<String>` to `ServeOptions` and `--transparent-bind` to `subrun serve` (disabled by default), spawning `serve_transparent` with graceful shutdown join and printing `Transparent : tls://<addr>` in `print_serve_instructions`. Kept `build_child_env` unchanged.
- `tests/sni_tests.rs` (new, 5 tests): covers full + case/trailing-dot normalization, 1-byte split single- and multi-record fragmented ClientHellos, missing-SNI and non-TLS inputs, malformed/oversized (>16 KiB handshake, >20 KiB wire buffer)/invalid-hostname frames, and `is_blocked_passthrough_ip` edge cases.
- `tests/proxy_integration.rs` (modified, +3 tests -> 9 total): direct raw `tokio-rustls` transparent OpenAI tool-call SSE + Anthropic SSE without HTTP `CONNECT`, non-AI raw TCP passthrough byte-fidelity test (`RAW-UPSTREAM-MARKER`, zero TLS termination by `subrun`), and default loopback SSRF/loop rejection test.
- `tests/core_tests.rs` (modified, +1 test -> 18 total): verifies `ServeOptions` default/explicit `transparent_bind` and `subrun serve --help` exposing `--transparent-bind`.

## Verification Results
- `cargo test`: **50 passed; 0 failed** (`tests/bridge_tests.rs`: 18, `tests/core_tests.rs`: 18, `tests/proxy_integration.rs`: 9, `tests/sni_tests.rs`: 5, unit/doc tests: 0) — all 41 Phase 1 tests preserved plus 9 new Wave 1 tests.
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.
- `cargo run --quiet -- serve --help`: displays `--transparent-bind <TRANSPARENT_BIND>`.
- `git diff main -- Cargo.toml`: empty (zero new Cargo dependencies).
- `! rg -n '\bunsafe\b' src/proxy/sni.rs src/proxy/transparent.rs src/proxy/mitm.rs`: exit 0 (zero `unsafe`).

## Deviations & Notes
- Added `passthrough_connect_override: Option<SocketAddr>` on `TransparentConfig` (honored strictly when `allow_private_passthrough` is `true`) so the non-AI passthrough integration test runs completely offline without DNS lookup for `example.invalid`.
- Added an explicit `MAX_CLIENT_HELLO_WIRE_BYTES` check inside `parse_client_hello_sni` (in addition to the read loop cap in `src/proxy/transparent.rs`) so passing an oversized fragmented wire buffer (>20 KiB) directly to the parser returns `Malformed` instead of `NeedMoreBytes`.
- All read iterations in `handle_transparent_connection` share a single `tokio::time::Instant` deadline (`tokio::time::timeout_at`) to prevent slow-drip ClientHello connections from extending past `read_timeout`.
- Work executed strictly inside `/Users/joshquinn/development/repos/.subrun-p2-w1` on branch `phase-2/wave-1`; `/Users/joshquinn/development/repos/subrun` was untouched and `main` was not merged.
- Note on `handle_connection` in `src/proxy/mitm.rs`: `ca.server_config_for` moved inside `serve_tls_with_router`, matching the planned shared helper signature verbatim.
