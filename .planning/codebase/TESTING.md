# Testing

## Automated Suite (111 Rust tests + 8 Node tests)
Run all automated checks:
```bash
cargo test
cargo clippy --all-targets -- -D warnings
node --test extensions/subrun-lm-bridge/test/server.test.mjs
```

### Rust Test Files (`tests/` — 97 tests; `src/` inline — 14 tests)
| File | Count | Coverage |
| --- | --- | --- |
| `tests/core_tests.rs` | 22 | `StreamPhase`, `TargetHost`, OpenAI/Anthropic parsers & encoders, `ClaudeStreamParser`, ACP parsing, `vscode_lm` SSE, `CONNECT` parsing, env builder |
| `tests/bridge_tests.rs` | 18 | Dual MCP + XML `<tool_call>` bridging, streaming lookahead, JSON normalization |
| `tests/session_tests.rs` | 10 | Rolling SHA-256 prefix hashing, canonical JSON, LRU+TTL eviction, delta prompt rendering |
| `tests/proxy_integration.rs` | 11 | Live-socket Tier 1 HTTP, Tier 2 TLS MITM, non-AI passthrough, SSRF 403 guard, Electron CORS, streaming/tool calls |
| `tests/pool_tests.rs` | 9 | Config parsing/validation, aliasing, dynamic `/v1/models`, cycle rejection, stickiness, `5h`/`7d` quota shedding, failover |
| `tests/bridge_transport_tests.rs` | 6 | `--unix-mode` validation, Unix socket bind/cleanup, `bridge-stdio`, bounded `bridge-listen`, shell-free `--exec` |
| `tests/container_tests.rs` | 5 | Hardened docker arg validation, mount/env blocking, sidecar script, `SidecarGuard` cleanup |
| `tests/hooks_tests.rs` | 5 | Node preload merge, Python `sitecustomize.py` chaining, DER SPKI pin, Electron flags |
| `tests/sni_tests.rs` | 5 | Pure-Rust TLS ClientHello SNI parsing, multi-record reassembly, malformed/overflow guards |
| `tests/diagnostics_tests.rs` | 4 | TLS alert classification, redaction, ring buffer eviction, `/healthz` snapshot |
| `tests/vscode_lm_contract.rs` | 2 | Real Rust `VscodeLmBackend` <-> Node `extensions/subrun-lm-bridge/server.js` contract |

### Node Tests (`extensions/subrun-lm-bridge/test/server.test.mjs` — 8 tests)
Loopback-only enforcement, Bearer token SHA-256 timing-safe auth (`401`), `400`/`404`/`413` handling, streaming/non-streaming tool calls, disconnect `CancellationToken` cancellation, `response_format` + `max_tokens` + `usage` forwarding, and exact -> prefix -> `auto`/first model fallback.

## Fixtures & Live Smoke Scripts
- `fixtures/`: `hostile_openai.py`, `hostile_anthropic.py`, `hostile_node.mjs`, `tool_openai.py`, `tool_anthropic.py`, `tool_node.mjs`, `structured_json.py`, `hostile_go/`, `hostile_rust/`.
- `scripts/smoke_phase1.sh` (env: `SUBRUN_SMOKE_BACKENDS`, `SUBRUN_SMOKE_BRIDGES`): Live tool calling & structured JSON.
- `scripts/smoke_phase2.sh [backend]` (env: `SUBRUN_SMOKE_BACKEND`): Live OrbStack container sidecar + static Go/Rust + `ARTEX`.
- `scripts/smoke_phase3.sh`: Auto-detects installed `claude`/`copilot`/`agy`, exercises config/pool/warm sessions/VS Code bridge tests.
- `scripts/smoke_phase4.sh [backend]` (env: `SUBRUN_SMOKE_BACKEND`): Live diagnostics, `bridge-stdio`/`bridge-listen`/`--unix-bind`, Qubes scripts in Kali/`netshoot`.

## Remaining Test Gaps
- Bare-metal Xen Qubes `ProxyVM` and `dom0` `qrexec` execution (verified only via Linux containers and local process tunnels on macOS).
- Live interactive VS Code Extension Development Host `vscode.lm` invocation (contract tested against `server.js` with mock `lm`).
