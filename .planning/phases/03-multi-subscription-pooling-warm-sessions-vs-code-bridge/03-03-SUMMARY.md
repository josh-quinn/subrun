---
phase: 03-multi-subscription-pooling-warm-sessions-vs-code-bridge
plan: 03
wave: 3
status: complete
branch: phase-3/wave-3
base_commit: cdd71b7
commits:
  - 94b121c feat(vscode-bridge): add zero-dep loopback vscode.lm bridge extension
  - 4b27cb2 feat(vscode-lm): add bearer token auth and live Rust-to-Node contract test
  - 07c690c feat(cli): wire vscode-lm bearer token and add live smoke_phase3 script
requirements:
  - ROUT-04
---

# Plan 03-03 Summary — Loopback VS Code `vscode.lm` Bridge, Bearer Auth & Live Phase 3 Verification

Shipped the zero-dependency loopback VS Code `vscode.lm` bridge extension (`extensions/subrun-lm-bridge/`), wired bearer-token authentication into `VscodeLmBackend`, `AnyBackend`, `launcher`, `container`, and CLI (`--vscode-lm-token` + manual `SUBRUN_VSCODE_LM_TOKEN` fallback, keeping `Cargo.toml` unchanged), added the live Rust-to-Node contract integration test (`tests/vscode_lm_contract.rs`), and executed `scripts/smoke_phase3.sh` live on macOS across `claude`, `copilot`, `agy`, and the Node bridge.

## Delivered

- **Zero-Dependency VS Code `vscode.lm` Bridge (`extensions/subrun-lm-bridge/`)**:
  - `package.json`: zero `dependencies` and zero `devDependencies`, VS Code engine `^1.95.0`, configuration keys (`host`, `port`, `token`, `autoStart`), commands (`start`, `stop`, `status`, `copyToken`), and `node --test test/server.test.mjs` script.
  - `server.js`: pure Node stdlib (`node:http`, `node:crypto`, zero `vscode` import) enforcing literal `127.0.0.1` binding (`isLoopbackHost`) and non-empty bearer token synchronously, validating every `/v1/*` request via SHA-256 + `crypto.timingSafeEqual` (`verifyBearerToken`), serving `GET /v1/models` and streaming/non-streaming `POST /v1/chat/completions` (including `LanguageModelToolCallPart` -> OpenAI `tool_calls`), capping bodies at `16 MiB` (`413`), returning `400`/`401`/`404` without token leakage, and cancelling upstream `CancellationToken` on client disconnect (`req.on("aborted")` and `res.on("close")` while `!res.writableEnded`).
  - `extension.js`: thin VS Code wrapper wiring `server.js` to `vscode.lm` and language model part constructors, reusing `context.secrets` (`SecretStorage`) before generating a 32-byte random hex token when `subrunLmBridge.token` is empty, and never logging raw tokens.
  - `test/server.test.mjs`: 6 `node --test` tests covering non-loopback/blank-token rejection, `401` auth with zero model calls, `/v1/models`, streaming SSE + JSON `/v1/chat/completions` with `tool_calls`, `400`/`404`/`413` error handling, and mid-stream disconnect cancellation.
  - `README.md`: local dev/CLI install instructions, token configuration, security guarantees, and test command.
- **Bearer Auth in `VscodeLmBackend` & Live Contract Test (`src/backend/vscode_lm.rs`, `src/backend/mod.rs`, `tests/vscode_lm_contract.rs`)**:
  - Added `bearer_token: Option<String>` and `with_bearer_token` (trimming and mapping empty/whitespace strings to `None`), attaching `request.bearer_auth(token)` in `complete()` without logging token values.
  - Kept `AnyBackend::new` backward-compatible and added `AnyBackend::new_with_vscode_token`.
  - Added 2 integration tests in `tests/vscode_lm_contract.rs` verifying trimmed header injection / blank-token omission and driving Rust `VscodeLmBackend` + `PooledBackend` against the real Node `extensions/subrun-lm-bridge/server.js` on `127.0.0.1:0` (401 on missing/wrong/blank token, 200 streaming text + `tool_calls`, and pre-stream pool failover).
- **CLI Token Wiring, Pool Debug Logs & Live Smoke Script (`src/launcher.rs`, `src/container.rs`, `src/main.rs`, `src/backend/pool.rs`, `tests/core_tests.rs`, `scripts/smoke_phase3.sh`)**:
  - Added `vscode_lm_token: Option<String>` to `ExecOptions`, `ServeOptions`, and `ContainerOptions`, added pure `resolve_vscode_lm_token(cli, env, config)` (CLI > `SUBRUN_VSCODE_LM_TOKEN` > config `vscode_lm.token` > `None`, ignoring empty strings), and logged only boolean `vscode_lm_auth_configured`.
  - Added `--vscode-lm-token` (manual env fallback, zero clap `env` feature) across `exec`, `serve`, and `container` in `src/main.rs`.
  - Added `tracing::debug!` lines in `PooledBackend::complete` for backend attempt and pre-stream failover diagnostics.
  - Added `vscode_lm_token_cli_help_precedence_and_backend_wiring` in `tests/core_tests.rs` verifying `--help` output, pure precedence without mutating process env, and end-to-end header delivery for both single-backend and pooled configs.
  - Created executable `scripts/smoke_phase3.sh` verifying `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo build`, `node --test`, live 2-turn warm `COBALT` recall on `claude`/`copilot`/`agy`, live pre-stream failover from dead `127.0.0.1:1` to `claude`, direct `smoke-alias` routing with zero `vscode-lm` attempts, and `--pool claude,copilot,agy`.

## Verification

- `node --test extensions/subrun-lm-bridge/test/server.test.mjs`: **6 passed, 0 failed** (150.7ms); `extensions/subrun-lm-bridge/node_modules` does not exist.
- `cargo test`: **87 passed, 0 failed** (3 lib unit + 0 bin + 18 `bridge_tests` + 5 `container_tests` + 22 `core_tests` + 5 `hooks_tests` + 8 `pool_tests` + 9 `proxy_integration` + 10 `session_tests` + 5 `sni_tests` + 2 `vscode_lm_contract` + 0 doc-tests; 84 prior + 3 new Wave 3 tests).
- `cargo clippy --all-targets -- -D warnings`: exit 0, zero warnings.
- `git diff --exit-code Cargo.toml`: exit 0 (zero new Cargo dependencies).
- `grep -c "unsafe " src/backend/vscode_lm.rs src/backend/mod.rs src/backend/pool.rs src/launcher.rs src/container.rs src/main.rs`: `0` in every file.
- `bash -n scripts/smoke_phase3.sh && bash scripts/smoke_phase3.sh`: **exit 0, `passed_checks=10 live_backends=claude,copilot,agy`**:
  - `claude`: `turn1='SAVED' turn2='COBALT'`, `reusing warm claude stream-json worker backend="claude" delta_start=2` (6s).
  - `copilot`: `turn1='SAVED' turn2='COBALT'`, `reusing warm ACP session backend=copilot session_id=3472b5c2-81ce-4290-8599-68e865ab0d30 delta_start=2` (8s).
  - `agy`: `turn1='SAVED' turn2='COBALT'`, `reusing warm ACP session backend=agy session_id=380c61c8-597f-4390-996e-d16b40955b57 delta_start=2` (10s).
  - Pre-stream failover (`gpt-4o` aliased to dead `vscode-lm` at `127.0.0.1:1`): failed over cleanly to `claude`, `status=200 reply='OK_SMOKE'` (2s).
  - Direct alias (`smoke-alias -> claude`): `status=200 reply='OK_SMOKE'`, stderr confirmed `pool attempting backend backend=claude model=default` with zero `vscode-lm` attempt or failover (4s).
  - `subrun exec --pool claude,copilot,agy`: `status=200 reply='OK_SMOKE'` (2s).

## Deviations & Notes

- Added two `tracing::debug!` log lines in `src/backend/pool.rs` so `scripts/smoke_phase3.sh` Step 3(b) can positively confirm direct `smoke-alias` routing to `claude` and negatively confirm zero `vscode-lm` attempt/failover without colliding with the startup `info!` line (`backend=vscode-lm`, the first pool entry).
- Added ANSI-escape stripping in `scripts/smoke_phase3.sh` (`strip_ansi`) before matching `pool attempting backend backend=claude ` because `tracing_subscriber` emits ANSI styling around field keys/`=`, causing the first unstripped grep check to miss the matching line.
- No live product bugs were uncovered in warm session reuse, pre-stream failover, alias routing, or the VS Code bridge during macOS verification.
- All verification commands were executed in the exclusive worktree `/Users/joshquinn/development/repos/.subrun-p3-w3`.
