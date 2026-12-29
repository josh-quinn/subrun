# Requirements: subrun

**Defined:** 2026-12-29
**Core Value:** Any unmodified API-key AI tool runs cleanly off the shelf against the user's existing local subscriptions while untrusted targets hold only a dummy API key and zero real credentials.

> Note: Initial brownfield draft derived from v0.1 codebase and conversation goals. Requirements for each phase are locked only after running `/gsd-spec-phase <N>` with user confirmation.

## v1 Requirements

### Tool Calling & Agentic Fidelity

- [x] **TOOL-01**: OpenAI `/v1/chat/completions` accepts `tools`, `tool_choice`, and `role: "tool"` messages and emits valid `tool_calls` (streaming SSE and non-streaming JSON) via dual tool-bridging strategy (ephemeral local MCP bridge AND prompt-injected `<tool_call>` XML lookahead fallback)
- [x] **TOOL-02**: Anthropic `/v1/messages` accepts `tools`, `tool_choice`, and `tool_result` blocks and emits valid `tool_use` content blocks (streaming SSE and non-streaming JSON) via the same dual tool-bridging strategy
- [x] **TOOL-03**: Structured outputs (`response_format` / `json_schema` / `output_config`) pass through or emulate cleanly without corrupting valid JSON
- [x] **TOOL-04**: Minimal smoke targets (hardcoded tool-calling fixtures + real unmodified macOS CLIs `simonw/llm`, `charmbracelet/mods`, `sigoden/aichat`) pass scripted verification unmodified (no `ARTEX` in Phase 1)

### Container & Detonation Interception (Docker / OrbStack / Kali)

- [x] **CONT-01**: Transparent TLS/SNI interception listener (non-`CONNECT`, direct port-443 SNI termination) works behind Linux `iptables`/`nftables` `REDIRECT`/`DNAT` rules for binaries that ignore `HTTPS_PROXY`
- [x] **CONT-02**: Container wrapper (`subrun container` or sidecar compose/netns helper) launches an unmodified Docker/OrbStack/Kali container with CA trust + transparent redirect to host `subrun serve`; macOS launcher adds Tier 3 runtime/desktop hooks (`NODE_OPTIONS=--require`, Python `sitecustomize.py`, Electron `--host-resolver-rules` + SPKI hash) for uncooperative interpreted/Electron apps
- [x] **CONT-03**: Hardcoded-endpoint compiled Go and Rust test binaries (ignoring both `*_BASE_URL` and `HTTPS_PROXY`) route transparently through host `subrun serve` inside a Linux container
- [x] **CONT-04**: `ARTEX` runs unmodified inside Docker/OrbStack/Kali against host `subrun serve` with zero real credentials in the container

### Multi-Subscription Routing & VS Code `vscode.lm`

- [x] **ROUT-01**: Model aliasing maps client model names (e.g. `gpt-4o`, `claude-sonnet-*`) to configured backend + model pairs
- [x] **ROUT-02**: Session-sticky `fill-first` scheduler with proactive rolling `5h`/`7d` quota tracking (sliding-window 90% load shedding + provider rate-limit/429 cooldown ingestion) and pre-stream rate-limit (429/error) failover routes across `claude`, `copilot`, `agy`, and `vscode-lm`
- [x] **ROUT-03**: Prefix-matched warm session reuse reduces multi-turn latency on ACP (`copilot`, `agy`) and persistent `ClaudeCliBackend` (`--input-format stream-json`) workers
- [x] **ROUT-04**: Bundled loopback VS Code `vscode.lm` bridge extension (`extensions/subrun-lm-bridge/`) verified via automated `node --test` + live Rust-to-Node `VscodeLmBackend` contract tests

### Qubes OS & Detonation VM Boundary

- [x] **QUBE-01**: Qubes `ProxyVM` setup script (`deploy/qubes/proxyvm-redirect.sh` `nftables` + `iptables`) + `qubes-rpc/subrun.Proxy` + default-deny `30-subrun.policy` + multi-distro `install-guest-ca.sh` + `QUBES.md` redirects `vif+` port 443 AI traffic with guest-only public CA installation
- [x] **QUBE-02**: Narrow host/ProxyVM boundary transports (`subrun bridge-stdio`, `subrun bridge-listen`, `subrun serve --unix-bind`) keep real subscription runtimes isolated from air-gapped `NetVM=none` Qubes AppVMs and detonation VMs
- [x] **QUBE-03**: TLS handshake alerts caused by certificate-pinned or static `rustls-tls-webpki-roots` binaries produce explicit, actionable `WARN` diagnostics and bounded `GET /healthz` counters (`TlsDiagnostics`)

## v2 Requirements

- **WIRE-01**: OpenAI `/v1/responses` endpoint support (including `previous_response_id` local state reconstruction)
- **WIRE-02**: Google Gemini `streamGenerateContent` / `generateContent` endpoint support
- **WIRE-03**: Local cryptographic reasoning-signature vault (`signature_delta`, `redacted_thinking`, `thoughtSignature`)
- **WIRE-04**: Multimodal/vision input forwarding (`image_url` -> inline base64 / ACP image prompt blocks) and additional ACP/CLI adapters (`codex-acp`, `gemini` CLI)
- **INTC-01**: Native macOS Tier 5 transparent redirector (`NETransparentProxyProvider` / `mitmproxy_rs`) for stubborn macOS binaries outside containers
- **INTC-02**: Rootless non-`CAP_NET_ADMIN` Linux netstack interception (`unshare -Urn` + `gvisor-tap-vsock` / `graftcp`)
- **HYBR-01**: Hybrid local-model (Ollama/LM Studio) pre-routing for trivial turns to preserve subscription quotas
- **SEC-01**: Optional formally verified policy/redaction module experiment (e.g., Rattle in x86_64 OrbStack container)

## Out of Scope

| Feature | Reason |
|---------|--------|
| Windows host support | Explicitly deferred by user |
| Consumer OAuth token harvesting / browser cookie scraping | High ToS / permanent account ban risk across providers |
| Browser-extension / Electron WebView web-only bridge | Fragile to DOM/API churn and high ToS risk; CLI/ACP + `vscode.lm` cover target subscriptions |
| Multi-user / network-resold proxy gateway | Violates provider intermediary policies; single-user local tool only |

## Traceability

| Requirement | Phase | Status |
|-------------|-------|--------|
| TOOL-01 | Phase 1 | Complete |
| TOOL-02 | Phase 1 | Complete |
| TOOL-03 | Phase 1 | Complete |
| TOOL-04 | Phase 1 | Complete |
| CONT-01 | Phase 2 | Complete |
| CONT-02 | Phase 2 | Complete |
| CONT-03 | Phase 2 | Complete |
| CONT-04 | Phase 2 | Complete |
| ROUT-01 | Phase 3 | Complete |
| ROUT-02 | Phase 3 | Complete |
| ROUT-03 | Phase 3 | Complete |
| ROUT-04 | Phase 3 | Complete |
| QUBE-01 | Phase 4 | Complete |
| QUBE-02 | Phase 4 | Complete |
| QUBE-03 | Phase 4 | Complete |

**Coverage:**
- v1 requirements: 15 total
- Mapped to phases: 15
- Unmapped: 0

---
*Requirements defined: 2026-12-29*
*Last updated: 2026-12-29 after GSD Core onboarding (draft awaiting Phase 1 spec interview)*
