# subrun — Architecture Design (v1.0)

## Goal
Run unmodified API-key AI tools (Python, Node.js, Go, Rust, Electron, and containers like `ARTEX`) across macOS, Docker/OrbStack/Kali, and detonation VMs / Qubes OS without forking upstream repos or exposing real subscription credentials inside untrusted targets.

## Architecture (Shape A: Single-Crate Hexagonal Rust Binary)

- **Core domain (`src/domain.rs`, `src/hash.rs`)**: Branded enums (`BackendId`, `TargetHost`, `ProviderProtocol`, `ToolBridgeMode`), `CanonicalRequest` (messages, `tools`, `tool_choice`, `output_format`), `CanonicalEvent` (text deltas, tool-call start/delta/end, usage, stop reason), `StreamPhase` state machine (`Pending -> Streaming -> BetweenBlocks -> Closed`), and pure-Rust FIPS 180-4 SHA-256 (`src/hash.rs`).
- **Config & pooling (`src/config.rs`, `src/backend/pool.rs`)**:
  - Strict JSON config (`#[serde(deny_unknown_fields)]`) loaded from `--config` or `$HOME/.config/subrun/config.json` with exact + longest trailing-`*` model aliases, cycle checks, and CLI > env > config precedence.
  - `PooledBackend`: sequential `fill-first` routing with session stickiness (`MAX_STICKY_ENTRIES = 1024`, TTL `sticky_ttl_secs`), rolling integer-bucket `5h` (`60s` buckets) and `7d` (`3600s` buckets) `>= 90%` quota shedding, strict pre-stream failover, and HTTP `429` + `Retry-After` cooldowns (`default_cooldown_secs`, transient `min(15, default_cooldown_secs)`).
- **Warm prefix-hashed delta sessions (`src/session.rs`)**: Length-prefixed canonical SHA-256 rolling prefix hashes over `[version, model, system, tools, tool_choice, output_format, messages...]`, LRU + TTL eviction (`DEFAULT_SESSION_TTL = 3600s`), sending only newly appended delta messages on hit.
- **Dual tool & structured-output bridge (`src/bridge/`)**:
  - `mcp.rs`: Ephemeral localhost Streamable-HTTP MCP server (`subrun_tools`, `127.0.0.1:0/mcp`, random Bearer token, `250ms` capture grace) capturing tool calls without host side effects.
  - `xml.rs`: Zero-IO streaming `<tool_call>` lookahead parser and JSON output normalizer.
  - Controlled by `--tool-bridge auto|mcp|xml` (default `auto`).
- **Protocol boundary (`src/protocol/`)**: OpenAI `/v1/chat/completions` and Anthropic `/v1/messages` parsers and SSE/JSON encoders (including `tools`, `tool_choice`, `tool_calls`/`tool_use`, `role: "tool"`/`tool_result`, and `response_format` / JSON schema), plus static `/v1/models` and `/healthz` (with optional `tls_diagnostics`).
- **Backends (`src/backend/`)**: Single `Backend` trait returning `tokio::sync::mpsc::Receiver<Result<CanonicalEvent, BackendError>>` via `AnyBackend`:
  - `ClaudeCliBackend` (`claude_cli.rs`): Uses `claude -p --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands --permission-mode dontAsk`; maintains a warm `--input-format stream-json` slot (`capacity = 1`) for non-schema text/XML turns and spawns one-shot processes for `JsonSchema` or MCP tool turns.
  - `AcpBackend` (`acp.rs`): Persistent warm JSON-RPC 2.0 `stdio` actor driving `copilot --acp` (builtin tools denied, `subrun_tools` allowed, isolated `HOME` on macOS) and `agy acp` (`--sandbox --include-default-customizations=false`), ignoring pre-prompt `session/update` warnings and caching up to `16` warm sessions.
  - `VscodeLmBackend` (`vscode_lm.rs`): Forwards OpenAI-compatible requests (with optional Bearer auth and `--no-proxy` HTTP client) to `extensions/subrun-lm-bridge/` (zero-dependency loopback-only VS Code extension using SHA-256 + `crypto.timingSafeEqual` auth, `16 MiB` limit, and disconnect cancellation).
- **Unified proxy & diagnostics (`src/proxy/`)**:
  - `ca.rs`: Ephemeral in-memory Root CA (`rcgen`, AKI enabled) + per-host leaf cache + public `subrun-ca.pem` / `subrun-ca-bundle.pem` (`0o644` inside `0o755` dir).
  - `router.rs`: One `axum::Router` (`16 MiB` limit) handling `/v1/chat/completions`, `/openai/v1/chat/completions`, `/v1/messages`, `/anthropic/v1/messages`, `/v1/models`, `/openai/v1/models`, `/healthz`.
  - `mitm.rs`: Selective `CONNECT` proxy terminating TLS for allowlisted AI hosts (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`) into the unified router; non-AI `CONNECT` passthrough enforces `is_blocked_passthrough_ip` + `is_self_listener_target` by default (`MitmConfig::default().allow_private_passthrough == false`, replying `HTTP/1.1 403 Forbidden` when blocked or `502 Bad Gateway` on resolve/connect failure) before raw `copy_bidirectional` tunneling.
  - `sni.rs` + `transparent.rs`: Pure-Rust ClientHello SNI parser (`MAX_CLIENT_HELLO_WIRE_BYTES = 20 KiB`) + `PrefixedStream` replay listener for port-443 DNAT traffic; blocks non-public IPs (`0.0.0.0/8`, loopback, RFC1918, link-local, broadcast, multicast, IPv6 unspecified/loopback/link-local/ULA, IPv4-mapped IPv6) and self-listener loops on non-AI passthrough.
  - `diagnostics.rs`: Thread-safe bounded (`32` events) metadata-only `TlsDiagnostics` store classifying `unknown_ca`, `certificate_unknown`, `bad_certificate`, `handshake_eof`, and `other_tls_error`, logging actionable `WARN` remediation lines, and serving snapshots under `GET /healthz`.
- **Interception, containers & boundary transports (`src/hooks.rs`, `src/container.rs`, `src/bridge_transport.rs`, `src/launcher.rs`, `src/main.rs`)**:
  - `hooks.rs`: Ephemeral Node.js `undici` `EnvHttpProxyAgent` preload (`NODE_OPTIONS`), chained Python `sitecustomize.py` patching `certifi.where` and `ssl.create_default_context` (`PYTHONPATH`), and Chromium/Electron proxy + SHA-256 SPKI pin flags (`--electron`).
  - `container.rs`: `subrun container` spawns ephemeral host listeners, a single `NET_ADMIN` sidecar (`nicolaka/netshoot:v0.14`) applying `iptables` port-443 DNAT to `host.docker.internal`, validates docker flags fail-closed (no `--privileged`, `--network`/`--net`, `--env-file`, `NET_ADMIN`/`ALL`, non-dummy API keys, or sensitive host mounts), and cleans up via `SidecarGuard`.
  - `bridge_transport.rs`: `--unix-bind` (mode `0600`, rejects `0000`/`>0777`/`0o002`, refuses non-sockets, targets `mitm|http|transparent`), `subrun bridge-stdio`, and `subrun bridge-listen` (bounded `--max-connections 64`, shell-free `--exec`).
  - `deploy/qubes/`: Fail-closed Qubes OS `ProxyVM` (`nftables`/`iptables`) redirect script, `subrun.Proxy` `qrexec` endpoint, default-deny `30-subrun.policy`, multi-distro `install-guest-ca.sh`, and `QUBES.md`.

## Rejected Alternative (`Shape B`)
Multi-crate workspace + `hudsucker` middleware + boxed `Pin<Box<dyn Stream>>` was rejected because it duplicates Tier 1 vs Tier 2 routing handlers and adds async trait boxing overhead without improving type safety.

## Accepted Implementation Decisions
- Explicit `rustls` `ring` provider (avoids `aws-lc-rs` CMake dependency) and X.509 AKI on CA + leaf certs (strict OpenSSL / Python verification).
- Pure-Rust FIPS 180-4 SHA-256 (`src/hash.rs`) and `ClientHello` SNI parser (`src/proxy/sni.rs`) — zero extra crypto or TLS-parsing crate dependencies.
- `AnyBackend` + native RPIT `impl Future + Send` on `Backend::complete` (zero `async-trait` boxing).
- `claude -p --setting-sources ""` instead of `--bare` (retains subscription OAuth while skipping user hooks).
- `NO_PROXY=127.0.0.1,localhost` / `no_proxy=127.0.0.1,localhost` so Tier 1 loopback bypasses `HTTPS_PROXY`; `--mitm-only` explicitly strips pre-existing `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL`.
- `subrun bridge-stdio` exits via `std::process::exit(code)` after flushing stdio so Tokio teardown cannot hang on blocked stdin reads.
