# Architecture

## Pattern
Single-crate hexagonal Rust binary (`Shape A` in `DESIGN.md`) separating interception tiers, boundary transports, wire-protocol translation, dual tool/output bridging, pooling/quota policy, and subscription execution backends behind pure domain types.

## Data Flow
```text
[Target Tool (macOS / Electron / Container / VM / Qubes Guest)]
  │  Tier 1: *_BASE_URL -> 127.0.0.1:<http_port>
  │  Tier 2: HTTPS_PROXY CONNECT -> 127.0.0.1:<mitm_port> (or --unix-bind)
  │           ├─ Non-AI host -> SSRF/loop guard (403 if blocked) -> raw TCP copy_bidirectional (untouched)
  │           └─ Allowlisted AI host -> rcgen leaf cert + tokio-rustls
  │  Tier 2b: port-443 DNAT -> --transparent-bind (container sidecar / Qubes ProxyVM)
  │           └─ ClientHello SNI peek (<= 20 KiB) -> AI TLS+Router | public-IP passthrough
  │  Tier 3: NODE_OPTIONS undici preload, chained Python sitecustomize.py, --electron SPKI pin
  ▼
[Unified axum::Router] (src/proxy/router.rs, 16 MiB body limit)
  │  Parse wire JSON -> CanonicalRequest (src/protocol/{openai,anthropic}.rs)
  │  TLS handshake failures -> TlsDiagnostics (src/proxy/diagnostics.rs -> WARN + GET /healthz)
  ▼
[PooledBackend] (src/backend/pool.rs)
  │  Exact/prefix model alias -> sticky session -> fill-first order
  │  Rolling 5h/7d >= 90% quota shedding, strict pre-stream failover, HTTP 429 + Retry-After
  ▼
[Backend trait / AnyBackend] (src/backend/mod.rs) -> mpsc::Receiver<Result<CanonicalEvent, BackendError>>
  ├─ ClaudeCliBackend (warm `--input-format stream-json` cap 1, TTL 3600s; one-shot for schema/MCP)
  ├─ AcpBackend (copilot --acp, agy acp — warm JSON-RPC 2.0 actor, LRU cap 16, TTL 3600s)
  └─ VscodeLmBackend (loopback HTTP bridge -> extensions/subrun-lm-bridge)
  ▼
[Dual Bridge] (src/bridge/{mcp,xml}.rs) + [StreamPhase + SSE/JSON Encoder] (src/protocol/sse.rs) -> Caller
```

## Key Architectural Invariants
- Real subscription credentials never enter untrusted targets; callers receive only `sk-subrun-local`.
- Ephemeral CA private key stays strictly in memory; only public `.pem` files (`0o644` inside `0o755` dir) are written to disk.
- One `axum::Router` serves Tier 1 HTTP, Tier 2 `CONNECT` MITM, Tier 2b transparent SNI TLS, and Unix-socket listeners.
- `StreamPhase` (`Pending -> Streaming -> BetweenBlocks -> Closed`) enforces valid multi-block SSE transitions at the type level.
- Failover never happens mid-stream: `PooledBackend` commits permanently on the first `Ok(CanonicalEvent)`.
- Both non-AI `CONNECT` passthrough (`HTTP/1.1 403 Forbidden` when blocked) and non-AI transparent passthrough enforce `is_blocked_passthrough_ip` (private, loopback, `0.0.0.0/8`, link-local, broadcast, multicast, IPv6 unspecified/loopback/link-local/ULA, and IPv4-mapped IPv6 addresses) plus `is_self_listener_target` by default.
