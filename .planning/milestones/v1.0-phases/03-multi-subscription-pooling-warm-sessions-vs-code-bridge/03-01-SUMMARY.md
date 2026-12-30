---
phase: 03-multi-subscription-pooling-warm-sessions-vs-code-bridge
plan: 01
wave: 1
status: complete
branch: phase-3/wave-1
base_commit: bce2777
commits:
  - 0a96a24 feat(pool): add config loader, RateLimited error, PooledBackend tracer, and AnyBackend::Pool
  - d31ccf4 feat(pool): add rolling 5h/7d quotas, sticky affinity, strict validation, and HTTP 429 Retry-After
  - 7ab0b4a feat(cli): wire --config and --pool across exec, serve, and container
requirements:
  - ROUT-01
  - ROUT-02
---

# Plan 03-01 Summary — Multi-Subscription Config, Aliasing & PooledBackend

Implemented JSON configuration loading with exact/longest-prefix model aliasing (`ROUT-01`, `D-01`) and `PooledBackend` with session-sticky `fill-first` routing, integer-safe rolling `5h`/`7d` quota windows, rate-limit cooldowns, strict pre-stream failover, and HTTP `429` + `Retry-After` responses (`ROUT-02`, `D-02`) across `exec`, `serve`, and `container`.

## Delivered

- **Domain & Backend Dispatch (`src/domain.rs`, `src/backend/mod.rs`)**:
  - Derived `PartialOrd`, `Ord`, `serde::Serialize`, and `serde::Deserialize` (`#[serde(rename_all = "kebab-case")]`) on `BackendId`.
  - Added `BackendError::RateLimited { retry_after_secs: u64 }`.
  - Added `AnyBackend::Pool(Box<PooledBackend<AnyBackend>>)` delegating via `Box::pin(async move { ... })` matching the `Backend` trait signature with zero `E0733` recursion and zero `refining_impl_trait` warnings.
- **Configuration & Aliasing (`src/lib.rs`, `src/config.rs`, `config.example.json`)**:
  - Exported `pub mod config;` with `SubrunConfig`, `ModelAliasTarget`, `QuotaWindowConfig`, `BackendQuotaConfig`, `VscodeLmConfig` (including `token` placeholder for Wave 3), `ResolvedRuntimeConfig`, and `ConfigError`.
  - Enforced `#[serde(deny_unknown_fields)]`, fail-closed `load_config` / `load_config_with_default`, `parse_pool_arg`, `merge_runtime_config`, and `validate()` (permitting `pool: []`, single-hop self-pins, and prefix-to-concrete self-rewrites while rejecting zero TTL/cooldown, duplicates, invalid wildcards, empty target models, out-of-pool targets, and multi-step cycles across distinct keys).
  - Implemented single-pass exact-then-longest-trailing-`*` prefix alias matching shared between `SubrunConfig` and `PooledBackend`.
  - Documented full example JSON schema in `config.example.json`.
- **Pool Scheduler & Quota Windows (`src/backend/pool.rs`)**:
  - Added injectable monotonic `Clock` trait and `SystemClock`.
  - Implemented fixed-width integer sliding buckets (`60s` for `5h` = `18000s`, `3600s` for `7d` = `604800s`) with conservative `<= bucket_width - 1` retention bound documented for multi-event buckets and exact eviction for single-event buckets.
  - Added `is_quota_shed(used, limit)` using `u128::from(used) * 100 >= u128::from(limit) * 90` (`limit == 0` unlimited).
  - Added `classify_rate_limit` (`RateLimited`, HTTP `429`/`529`, and case-insensitive rate-limit/quota/overloaded/resource_exhausted patterns) plus `TRANSIENT_FAILURE_COOLDOWN_SECS = 15` capped at `default_cooldown`.
  - Implemented length-prefixed SHA-256 session-sticky affinity (reusing `crate::hooks::sha256`, capped at `1024` entries, empty-message requests non-sticky).
  - Enforced sequential candidate dispatch (must-NOT #1) and permanent commit on the first `Ok(first_event)` before forwarding any event (must-NOT #2). Recorded request count, sticky binding, and `first_event` `Usage` tokens before spawning the relay task; recorded subsequent `Usage` and mid-stream rate-limit cooldowns inside the relay task without retrying active streams.
  - Computed `retry_after_secs` from `max(cool_wait, quota_wait)` per backend and `min` across all pool members, clamped `>= 1`.
- **Router HTTP `429` Mapping (`src/proxy/router.rs`)**:
  - Mapped `BackendError::RateLimited { retry_after_secs }` to `429 Too Many Requests`, `"rate_limit_error"`, and `Retry-After` header (`>= 1`) for both OpenAI and Anthropic routes.
- **CLI & Launcher Wiring (`src/launcher.rs`, `src/container.rs`, `src/main.rs`)**:
  - Added shared `build_configured_backend` helper in `src/launcher.rs` reused by `src/container.rs`, wrapping single-backend configs with non-empty `quotas` or `aliases` in `AnyBackend::Pool`.
  - Added `--config`, `--pool` (conflicting with `--backend`), and optional `--vscode-lm-url` (preserving config `vscode_lm.url` when omitted) across `exec`, `serve`, and `container`.
  - Updated `print_serve_instructions` to print `pool=<order>` when pooled.
- **Tests (`tests/pool_tests.rs`, `tests/core_tests.rs`)**:
  - Added 3 inline unit tests in `src/backend/pool.rs`, 8 tests in `tests/pool_tests.rs` (config validation, alias precedence, integer quota boundaries, rolling `5h`/`7d` expiry with `ManualClock`, sticky affinity + capacity bound, must-NOT #1, must-NOT #2, and real-socket Axum `200`/`429` + `Retry-After` for rate-limit and quota-shed exhaustion + alias rewriting), and 1 CLI/launcher precedence test in `tests/core_tests.rs`.

## Verification

- `cargo test`: **74 passed, 0 failed** (3 lib unit + 18 `bridge_tests` + 5 `container_tests` + 21 `core_tests` + 5 `hooks_tests` + 8 `pool_tests` + 9 `proxy_integration` + 5 `sni_tests` + 0 doc-tests; 62 existing Phase 1-2 tests + 12 new Wave 1 tests).
- `cargo clippy --all-targets -- -D warnings`: exit 0, zero warnings.
- `cargo run --quiet -- exec --help`, `serve --help`, `container --help`: all display `--config`, `--pool`, and `--backend`.
- `git diff --exit-code Cargo.toml`: exit 0 (zero new Cargo dependencies).
- `grep -c "unsafe "` across `src/config.rs`, `src/backend/pool.rs`, `src/domain.rs`, `src/proxy/router.rs`, `src/launcher.rs`, `src/container.rs`, `src/main.rs`: `0` in every file.

## Deviations & Notes

- `cli_exposes_config_and_pool_and_build_configured_backend_enforces_precedence` in `tests/core_tests.rs` uses `#[tokio::test]` because `AcpBackend::new` spawns an actor task on the active Tokio runtime when constructing `copilot` or `agy` pool members.
- `build_configured_backend` accepts `vscode_lm_token` and resolves CLI > config `vscode_lm.token`, leaving bearer header attachment and `SUBRUN_VSCODE_LM_TOKEN` env fallback for Wave 3 as planned.
- Prefix-to-concrete alias rewrites whose target resolves back to the same pattern key (e.g. `claude-sonnet-* -> claude-sonnet-4-5`) are explicitly allowed alongside exact single-hop self-pins because alias resolution is strictly single-pass.
