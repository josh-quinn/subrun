---
phase: 04-qubes-os-proxyvm-detonation-vm-boundary
plan: 02
type: summary
wave: 2
branch: phase-4/wave-2
base_commit: 2fdccf5
commits:
  - 212b4b2
  - db04b77
  - 3bf4894
requirements:
  - QUBE-02
status: complete
---

# Plan 04-02 Summary — Universal `qrexec` Stdio & Unix-Socket Boundary Transport

## Objective
Implement the zero-crate universal boundary transports (`QUBE-02`, `R2`, `D-02`) in `src/bridge_transport.rs` — adding `subrun serve --unix-bind`, `subrun bridge-stdio`, and `subrun bridge-listen` — by generalizing the existing MITM, HTTP, and transparent SNI handlers over `AsyncRead + AsyncWrite` streams with strict socket-permission, stale-file, concurrency-cap, upstream-EOF, and child-reaping guarantees.

## Commits on `phase-4/wave-2`
- `212b4b2` — `feat(transport): add generic stream handlers, safe unix bind, and bridge-stdio`
- `db04b77` — `feat(cli): add bridge-listen, --unix-bind serve flags, and SIGTERM cleanup`
- `3bf4894` — `test(transport): add bridge-stdio, bridge-listen, and unix-bind integration tests`
- Summary commit follows this file.

## Artifacts Created & Modified
- `src/proxy/mitm.rs` (modified): preserved `serve_mitm` and `serve_mitm_with_diagnostics` signatures while exposing generic `pub(crate) async fn serve_http_stream<S>` and `pub(crate) async fn handle_mitm_stream<S>` (with generic `read_connect_head<S>`).
- `src/proxy/transparent.rs` (modified): preserved public signatures while exposing generic `pub(crate) async fn handle_transparent_stream<S>` accepting `local_addr: Option<SocketAddr>` so Unix sockets skip only the self-listener port check while keeping `is_blocked_passthrough_ip` SSRF filtering active.
- `src/lib.rs` (modified): exported `pub mod bridge_transport;`.
- `src/bridge_transport.rs` (new): defines `DEFAULT_UNIX_MODE = 0o600`, `DEFAULT_MAX_CONNECTIONS = 64`, `UnixTarget`, `ConnectEndpoint`, `BridgeTarget`, `BridgeListenOptions`, `BridgeTransportError`, `parse_unix_mode` (rejects `0o000`, `> 0o777`, and world-writable `0o002`), `parse_connect_endpoint` (recognizes `unix:`, `/`, `./`, `../`, `.sock`, and existing Unix socket paths), `parse_exec_command` (pure zero-shell quote-aware tokenizer with no `$VAR` expansion), `bind_unix_listener_checked` (`symlink_metadata().file_type().is_socket()` stale check, refuses regular files/symlinks/directories, enforces mode immediately), `UnixSocketGuard` (`cleanup().await` and `Drop`), `serve_unix_listener`, `IoPair`, `wait_for_shutdown_signal` (`SIGINT` + Unix `SIGTERM`), `pump_stdio_bridge` / `run_bridge_stdio` (split-upstream pump avoiding `Stdout::poll_shutdown` EOF hang), and `serve_bridge_listen` / `run_bridge_listen` (`max_connections >= 1`, `Semaphore::try_acquire_owned` cap, `JoinSet` tracking, `kill_on_drop(true)` plus explicit `child.kill().await` + `child.wait().await` reaping on disconnect/shutdown). Includes 6 inline unit tests.
- `src/launcher.rs` (modified): added `LauncherError::BridgeTransport`, added `unix_bind`, `unix_mode`, and `unix_target` to `ServeOptions`, wired `bind_unix_listener_checked`, `serve_unix_listener`, `wait_for_shutdown_signal`, and explicit `guard.cleanup().await` in `run_serve`, and updated serve instructions with `0o700` parent-directory guidance and `deploy/qubes/QUBES.md` / `subrun bridge-stdio` hint.
- `src/main.rs` (modified): added `--unix-bind`, `--unix-mode` (`value_parser = parse_unix_mode`, default `0600`), and `--unix-target` (default `mitm`) on `serve`; added `bridge-stdio --connect <ENDPOINT>` (flushing stdout/stderr and calling `std::process::exit(code)` to avoid blocking stdin teardown hang); added `bridge-listen --bind <ADDR> (--unix-connect <PATH> | --exec <CMD>) [--max-connections 64]` with single-string `--exec`.
- `tests/core_tests.rs` (modified): updated `ServeOptions` literals for the new fields and expanded CLI help assertions across `serve`, `bridge-stdio`, and `bridge-listen`.
- `tests/bridge_transport_tests.rs` (new, 6 tests, `#![cfg(unix)]`): CLI validation bounds and flag-order check (`--exec` before `--bind`/`--max-connections`/`--verbose`), Unix socket permission/stale/non-socket/cleanup safety, live `subrun serve --unix-bind` `0o600` + `SIGTERM` removal, `max_connections = 2` concurrency cap + zero-zombie reaping on disconnect and shutdown, end-to-end streaming TLS MITM over both `bridge-listen --exec "<subrun> bridge-stdio ..."` and `--unix-bind` <-> `--unix-connect` plus `UnixTarget::Http` `/healthz`, and upstream-first `405` `Connection: close` EOF prompt exit + semaphore permit release.

## Verification Results
- `cargo test`: **107 passed; 0 failed** (lib: 13, bin: 0, `bridge_tests`: 18, `bridge_transport_tests`: 6, `container_tests`: 5, `core_tests`: 22, `diagnostics_tests`: 4, `hooks_tests`: 5, `pool_tests`: 8, `proxy_integration`: 9, `session_tests`: 10, `sni_tests`: 5, `vscode_lm_contract`: 2, doc-tests: 0).
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.
- `cargo run --quiet -- bridge-stdio --help`, `bridge-listen --help`, and `serve --help`: verified all expected subcommands, flags, and defaults.
- `grep -c 'pub mod bridge_transport;' src/lib.rs`: `1`.
- `! grep -rn 'unsafe ' src/`: exit 0 (zero `unsafe`).
- `git diff --exit-code Cargo.toml`: exit 0 (zero new Cargo dependencies).

## Deviations & Notes
- All commands and edits ran strictly inside worktree `/Users/joshquinn/development/repos/.subrun-p4-w2` on branch `phase-4/wave-2`; `/Users/joshquinn/development/repos/subrun` was untouched and `main` was not merged.
- `IoPair` was deferred from commit `212b4b2` into commit `db04b77` alongside `handle_bridge_connection` so Task 1 passed `cargo clippy --all-targets -- -D warnings` with zero dead-code warnings.
- `Task 2` clippy verification ran `--lib --bins -- -D warnings` before Task 3 updated existing `ServeOptions` literals in `tests/core_tests.rs`; Task 3 then passed full `cargo clippy --all-targets -- -D warnings`.
- In `bridge_listen_caps_concurrency_and_reaps_children_on_disconnect_and_shutdown`, `wait_for_pid_exit` uses async `tokio::time::sleep` instead of blocking `std::thread::sleep` so the `current_thread` `#[tokio::test]` runtime polls `serve_bridge_listen` immediately on client disconnect.
