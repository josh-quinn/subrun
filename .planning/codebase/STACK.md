# Technology Stack

## Language & Toolchain
- **Rust** (`rustc 1.100.1`, Cargo edition 2024 in `Cargo.toml`) — single static binary (`subrun`).
- Zero `unsafe` code; `cargo clippy --all-targets -- -D warnings` clean.

## Core Crates
- **Async runtime & HTTP**: `tokio` (full), `axum` 0.8, `hyper` 1, `hyper-util` 0.1 (`server-auto`, `tokio`, `service`), `tower` 0.5, `http-body-util`, `futures-util`.
- **TLS & Certificates**: `rcgen` 0.13 (ephemeral Root CA + per-domain leaf certs with X.509 AKI), `tokio-rustls` 0.26 + `rustls` 0.23 (`ring` crypto provider; intentionally avoids `aws-lc-rs` CMake overhead).
- **Upstream HTTP client**: `reqwest` 0.12 (`rustls-tls`, `stream`, `json`, `default-features = false`) for `vscode-lm` bridge forwarding and integration tests.
- **CLI, Serialization & Diagnostics**: `clap` 4 (`derive`), `serde` / `serde_json`, `thiserror`, `tracing` / `tracing-subscriber`, `tempfile`, `uuid`.

## Target Platforms
- **Primary**: macOS (Apple Silicon `arm64`, local CLI/ACP runtimes).
- **Secondary**: Linux containers (Docker, OrbStack, Kali Linux).
- **Tertiary**: Detonation VMs and containment OSes (Qubes OS ProxyVM).
- **Out of scope**: Windows.
