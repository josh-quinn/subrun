# subrun — Architecture Sketch (v0.1)

## Goal
Run unmodified API-key AI tools (Python, Node.js, Go, Rust, containers like ARTEX) across macOS, Docker/OrbStack/Kali, and detonation VMs/Qubes without forking upstream repos or exposing real subscription credentials inside untrusted targets.

## Two Candidate Shapes

### Shape A (Selected): Single-crate Rust binary + unified Axum router for Tier 1 & Tier 2 + `mpsc` event channel
- **Core domain (`src/domain.rs`)**: Branded types (`BackendId`, `TargetHost`, `ProviderProtocol`), `CanonicalRequest`, `CanonicalEvent` enum, and `StreamPhase` state machine (`Pending -> Streaming -> Closed`).
- **Protocol boundary (`src/protocol/`)**: Pure parsers for OpenAI `/v1/chat/completions` and Anthropic `/v1/messages` + exhaustive SSE/JSON serializers driven by `CanonicalEvent`.
- **Backends (`src/backend/`)**: Single `Backend` trait returning `tokio::sync::mpsc::Receiver<Result<CanonicalEvent, BackendError>>`.
  - `AcpBackend`: Persistent JSON-RPC 2.0 `stdio` worker driving both `copilot --acp` and `agy acp` (handles `initialize`, `session/new`, `session/prompt`, ignores pre-prompt `session/update` warnings).
  - `ClaudeCliBackend`: Runs `claude -p --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands`, parsing `stream_event` deltas.
  - `VscodeLmBackend`: Forwards OpenAI-compatible requests to a local `vscode-lm-proxy` / `http-lm-api` endpoint.
- **Unified proxy (`src/proxy/`)**:
  - `ca.rs`: Ephemeral Root CA (`rcgen`) + per-domain leaf cert cache + merged system+local CA PEM bundle.
  - `router.rs`: One `axum::Router` handling `/v1/chat/completions`, `/openai/v1/chat/completions`, `/v1/messages`, `/anthropic/v1/messages`, `/v1/models`, `/healthz`.
  - `mitm.rs`: Selective `CONNECT` proxy. Non-AI domains tunnel untouched via `copy_bidirectional`. Allowlisted AI domains (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`) terminate TLS with an in-memory `rcgen` leaf cert + `tokio-rustls` and serve the *exact same* `axum::Router` over the decrypted stream.
- **CLI & launchers (`src/launcher.rs`, `src/main.rs`)**:
  - `subrun exec --backend <claude|copilot|agy|vscode-lm> [--mitm-only] -- <cmd> [args...]`: Injects Tier 1 (`*_BASE_URL` + dummy keys) and Tier 2 (`HTTPS_PROXY` + merged CA env vars) unless `--mitm-only` is set (for testing hardcoded-endpoint interception), forwards child exit code, cleans up ephemeral CA dir.
  - `subrun serve --backend <...> --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788`: Persistent daemon mode for Docker/OrbStack/Kali containers and Qubes ProxyVMs, writing the CA cert path and printing container/ProxyVM wiring hints.

### Shape B (Rejected): Multi-crate workspace + `hudsucker` middleware + `Pin<Box<dyn Stream>>`
- Rejected because `hudsucker` splits plaintext Tier 1 routing and MITM Tier 2 routing into two handler paths, multi-crate boilerplate adds friction without removing illegal states, and boxed async `Stream` lifetimes complicate backend traits compared to `tokio::sync::mpsc::Receiver`.

## Authoritative Wire Formats Verified Locally (2026-12-29)
- `copilot --acp --disable-builtin-mcps --no-custom-instructions`: JSON-RPC 2.0 `initialize` -> `session/new` -> `session/prompt`; emits `session/update` with `update.sessionUpdate == "agent_message_chunk"` and `update.content = {"type":"text","text":"..."}`; may emit warning `agent_message_chunk` notifications *before* `session/prompt` (must ignore until prompt is active).
- `agy acp`: Identical ACP JSON-RPC 2.0 protocol (`session/update` -> `agent_message_chunk`).
- `claude -p ... --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands`: Keeps subscription auth (unlike `--bare`), skips user hooks, emits `{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"..."}}}` and final `{"type":"result",...}`.

## Accepted Implementation Deviations (reviewed & accepted by owner, 2026-12-29)
- Dropped `rustls-pemfile` (`rcgen` yields DER directly and `reqwest::Certificate::from_pem` parses PEM directly).
- Added explicit `rustls` (`ring` provider) to avoid `aws-lc-rs` CMake build dependencies on macOS/Linux.
- Enabled X.509 Authority Key Identifier (AKI) on both CA and leaf certificates so Python 3.15 / OpenSSL strict verification accepts ephemeral leaf certs.
- Injected `NO_PROXY=127.0.0.1,localhost` / `no_proxy=127.0.0.1,localhost` so Tier 1 loopback calls bypass `HTTPS_PROXY`, and explicitly stripped pre-existing `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` under `--mitm-only`.
- Used `AnyBackend` + native RPIT `impl Future + Send` on `Backend::complete` (zero `async-trait` boxing).
- Kept CA private key strictly in memory (only public PEMs written to disk).

