# Directory Structure

```text
subrun/
├── Cargo.toml                 # Single-crate Rust manifest (subrun v0.1.0)
├── DESIGN.md                  # v0.1 architecture sketch & accepted deviations
├── src/
│   ├── main.rs                # CLI entrypoint (clap: `subrun exec`, `subrun serve`)
│   ├── lib.rs                 # Public crate modules
│   ├── domain.rs              # Pure types: BackendId, TargetHost, CanonicalRequest/Event, StreamPhase
│   ├── launcher.rs            # `subrun exec` / `subrun serve`, env builder, shutdown lifecycle
│   ├── protocol/
│   │   ├── mod.rs             # Protocol exports
│   │   ├── openai.rs          # OpenAI /v1/chat/completions parser & SSE/JSON encoder
│   │   ├── anthropic.rs       # Anthropic /v1/messages parser & SSE/JSON encoder
│   │   └── sse.rs             # Shared SSE framing helpers
│   ├── backend/
│   │   ├── mod.rs             # Backend trait, AnyBackend enum, prompt renderer
│   │   ├── acp.rs             # Persistent warm ACP JSON-RPC 2.0 actor (copilot, agy)
│   │   ├── claude_cli.rs      # Claude Code streaming CLI driver + ClaudeStreamParser
│   │   └── vscode_lm.rs       # HTTP bridge driver for VS Code vscode.lm proxies
│   └── proxy/
│       ├── mod.rs             # Proxy exports
│       ├── ca.rs              # Ephemeral Root CA, leaf cert cache, merged system+CA PEM
│       ├── router.rs          # Unified Axum HTTP router (/v1/chat/completions, /v1/messages, /v1/models, /healthz)
│       └── mitm.rs            # Selective CONNECT proxy (AI hosts -> TLS+Axum; others -> raw TCP tunnel)
├── fixtures/                  # Zero-dep hostile hardcoded-URL clients (Python OpenAI/Anthropic, Node fetch)
└── tests/
    ├── core_tests.rs          # 10 unit tests (domain, protocols, parsers, launcher env)
    └── proxy_integration.rs   # 3 live-socket tests (Tier 1 HTTP, Tier 2 TLS MITM, passthrough tunnel)
```
