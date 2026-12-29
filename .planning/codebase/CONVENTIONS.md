# Coding Conventions

- **Boundary Discipline**: Parse untrusted JSON/HTTP/CONNECT lines at boundaries (`src/protocol/`, `src/proxy/mitm.rs`, backend line parsers); keep `src/domain.rs` pure and free of framework types.
- **Type System Discipline**: Prefer enums and state machines (`StreamPhase`, `CanonicalEvent`, `BackendId`, `TargetHost`, `AnyBackend`) over stringly-typed flags or boolean pairs.
- **Zero Boxing on Backend Trait**: `Backend::complete` uses native Rust RPIT (`impl Future + Send`) dispatched through `AnyBackend` enum (no `async-trait`).
- **Errors**: Typed domain errors via `thiserror` (`BackendError`, `CaError`, `LauncherError`); never panic on malformed network or child-process lines.
- **Lint & Test Gate**: `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass with zero warnings before commits.
