# Directory Structure

```text
subrun/
├── Cargo.toml                        # Single-crate Rust manifest (subrun v0.1.0, edition 2024)
├── DESIGN.md                         # v1.0 architecture design & accepted decisions
├── README.md                         # Entry point, install, 5-command quickstarts, security model
├── config.example.json               # Example pool, quota, alias, and vscode_lm config
├── docs/
│   ├── RUNBOOK.md                    # Operator runbook across macOS, Docker, pooling, Qubes/VMs
│   └── CONFIGURATION.md              # config.json schema, precedence, quota math, env vars
├── src/
│   ├── main.rs                       # CLI (exec, container, serve, bridge-stdio, bridge-listen)
│   ├── lib.rs                        # Public crate module exports
│   ├── domain.rs                     # Branded types, tools, CanonicalRequest/Event, StreamPhase
│   ├── hash.rs                       # Pure-Rust FIPS 180-4 SHA-256
│   ├── config.rs                     # Strict JSON config loader, alias matcher, cycle validator
│   ├── session.rs                    # Rolling prefix-hash LRU+TTL SessionCache & delta renderer
│   ├── hooks.rs                      # Tier 3 Node preload, Python sitecustomize.py, Electron SPKI pin
│   ├── launcher.rs                   # `subrun exec` / `subrun serve`, env & token precedence
│   ├── container.rs                  # `subrun container`, sidecar netns DNAT, arg checks, SidecarGuard
│   ├── bridge_transport.rs           # --unix-bind, `bridge-stdio`, bounded `bridge-listen`
│   ├── protocol/
│   │   ├── mod.rs                    # Shared models & healthz (with tls_diagnostics) responses
│   │   ├── openai.rs                 # OpenAI /v1/chat/completions parser & SSE/JSON encoder
│   │   ├── anthropic.rs              # Anthropic /v1/messages parser & SSE/JSON encoder
│   │   └── sse.rs                    # StreamPhase-checked SSE framing & non-streaming collector
│   ├── bridge/
│   │   ├── mod.rs                    # Bridge module exports
│   │   ├── mcp.rs                    # Ephemeral localhost Streamable-HTTP MCP server (subrun_tools)
│   │   └── xml.rs                    # Streaming <tool_call> lookahead parser & JSON normalizer
│   ├── backend/
│   │   ├── mod.rs                    # Backend trait, AnyBackend enum, prompt renderer
│   │   ├── acp.rs                    # Persistent warm ACP actor (copilot, agy, LRU cap 16)
│   │   ├── claude_cli.rs             # Claude CLI driver + warm stream-json slot (cap 1)
│   │   ├── pool.rs                   # PooledBackend, stickiness, 5h/7d >=90% quota shedding
│   │   └── vscode_lm.rs              # Loopback HTTP client for vscode.lm bridge
│   └── proxy/
│       ├── mod.rs                    # Proxy module exports
│       ├── ca.rs                     # Ephemeral Root CA (AKI), leaf cache, merged PEM bundle
│       ├── diagnostics.rs            # Bounded (32) metadata-only TlsDiagnostics store & classifier
│       ├── mitm.rs                   # Selective HTTP CONNECT proxy
│       ├── router.rs                 # Unified Axum router (/v1/chat/completions, /v1/messages, /v1/models, /healthz)
│       ├── sni.rs                    # Pure-Rust TLS ClientHello SNI parser (<= 20 KiB wire)
│       └── transparent.rs            # Direct port-443 SNI listener + PrefixedStream + IP guard
├── extensions/subrun-lm-bridge/      # Zero-dep loopback VS Code extension + node:test suite
├── deploy/qubes/                     # Qubes ProxyVM redirect, qrexec RPC, policy, CA installer, QUBES.md
├── scripts/                          # smoke_phase1.sh .. smoke_phase4.sh live end-to-end scripts
├── fixtures/                         # Hostile HTTP, tool-calling, structured JSON, Go & Rust fixtures
└── tests/                            # 11 integration/unit test files (95 tests + 13 src tests = 108)
```
