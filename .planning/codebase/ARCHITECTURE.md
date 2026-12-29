# Architecture

## Pattern
Single-crate hexagonal Rust binary (`Shape A` in `DESIGN.md`) separating environment-specific interception, wire-protocol translation, and subscription execution backends behind pure domain types.

## Data Flow
```text
[Target Tool (macOS / Container / VM)]
  │  Tier 1: *_BASE_URL -> 127.0.0.1:<http_port>
  │  Tier 2: HTTPS_PROXY CONNECT -> 127.0.0.1:<mitm_port>
  │           ├─ Non-AI host -> raw TCP copy_bidirectional (untouched)
  │           └─ Allowlisted AI host -> rcgen leaf cert + tokio-rustls
  ▼
[Unified axum::Router] (src/proxy/router.rs)
  │  Parse wire JSON -> CanonicalRequest (src/protocol/{openai,anthropic}.rs)
  ▼
[Backend trait] (src/backend/mod.rs) -> mpsc::Receiver<Result<CanonicalEvent, BackendError>>
  ├─ AcpBackend (copilot --acp, agy acp — warm JSON-RPC 2.0 stdio actor)
  ├─ ClaudeCliBackend (claude -p --setting-sources "" --output-format stream-json)
  └─ VscodeLmBackend (local OpenAI-compatible HTTP bridge)
  ▼
[StreamPhase + SSE/JSON Encoder] (src/protocol/sse.rs) -> Caller
```

## Key Architectural Invariants
- Real subscription credentials never enter untrusted targets; callers receive only `sk-subrun-local`.
- Ephemeral CA private key stays strictly in memory; only public `.pem` files are written to disk.
- One `axum::Router` serves both plaintext Tier 1 HTTP and decrypted Tier 2 TLS MITM streams.
- `StreamPhase` (`Pending -> Streaming -> Closed`) enforces valid SSE lifecycle transitions at the type level.
