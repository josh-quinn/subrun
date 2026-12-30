# Requirements: subrun v2.0

**Defined:** 2026-12-30
**Milestone:** v2.0 — Control Plane UI, Next-Gen Protocols & Advanced Interception
**Core Value:** Any unmodified API-key AI tool runs cleanly off the shelf against the user's existing local subscriptions while untrusted targets hold only a dummy API key and zero real credentials.

## v2.0 Requirements

### Embedded Control Plane & Localhost Web Dashboard (Phase 5)

- [x] **UI-01**: Dedicated loopback-only control-plane listener (`subrun serve --ui 127.0.0.1:<port>`, rejecting non-loopback binds, isolated from untrusted proxy ports, protected by per-session CSPRNG token + strict `Host`/`Origin` CSRF checks) serves an embedded single-binary web dashboard (`include_str!`) with a live metadata-safe SSE request & tool-call inspector (request ID, protocol, model, chosen backend, latency, streaming phase, token counts, tool names — zero prompt/secret body capture by default).
- [x] **UI-02**: Pool & quota dashboard visualizes per-backend rolling `5h`/`7d` utilization bars, active rate-limit cooldown countdowns, sticky-session count, and exposes live operator actions to pin a preferred backend, drain/undrain backends, or reset cooldowns without restarting `subrun`.
- [x] **UI-03**: Live TLS diagnostics panel streams `TlsDiagnostics` events and bounded counters (certificate pinning / `webpki-roots` / protocol failures) with one-click copy-paste remediation commands per failure category.
- [x] **UI-04**: Validated `config.json` & model-alias editor lets operators view/edit aliases, pool order, quotas, and `vscode_lm` loopback URL (enforcing all `config.rs` invariants before atomic write) and run live backend health/ping probes from the dashboard.

### Next-Gen Wire Protocols & Reasoning Vault (Phase 6)

- [x] **WIRE-01**: OpenAI `/v1/responses` endpoint supports streaming SSE (`response.created`, `response.output_text.delta`, `response.function_call_arguments.delta`, `response.completed`) and non-streaming JSON, tool calling, structured outputs, and bounded LRU/TTL in-memory `previous_response_id` conversation state reconstruction.
- [x] **WIRE-02**: Google Gemini `/v1beta/models/{model}:generateContent` and `:streamGenerateContent` endpoints translate text, streaming SSE (`data:` chunks), function declarations/calls/responses, and JSON schema outputs over the already-allowlisted `generativelanguage.googleapis.com` host.
- [x] **WIRE-03**: Bounded local reasoning-signature vault stores and restores opaque multi-turn reasoning signatures (`signature_delta`, `redacted_thinking`, `thoughtSignature`) keyed by bounded session/response digest without leaking host backend internals or growing unbounded in memory.

### Multimodal/Vision, New Backends & Hybrid Local Pre-Routing (Phase 7)

- [x] **WIRE-04**: Multimodal/vision input forwarding normalizes bounded `image_url` base64 data URIs and image content blocks into `CanonicalRequest` and forwards them to ACP (`image` content blocks) and CLI adapters, alongside new `codex-acp` and `gemini` CLI subscription backend adapters.
- [x] **HYBR-01**: Hybrid local-model pre-routing routes configurable short/trivial turns (length/tool/model heuristics) to a loopback-only Ollama or LM Studio OpenAI-compatible endpoint (`127.0.0.1`), automatically falling back to the paid subscription pool on unavailability, unsupported tools, or complex turns.

### Advanced Interception (Phase 8)

- [x] **INTC-02**: Rootless non-`CAP_NET_ADMIN` Linux netstack interception (`unshare -Urn` + `slirp4netns`/`gvisor-tap-vsock` or `graftcp` launcher mode) intercepts port 443 AI traffic from Linux processes and unprivileged containers without requiring a `CAP_NET_ADMIN` sidecar.
- [x] **INTC-01**: Native macOS Tier 5 transparent redirector (`pf` anchor/helper + NetworkExtension `NETransparentProxyProvider` bridge design and runnable macOS helper) intercepts stubborn host macOS binaries outside containers that ignore proxy env vars and `SSL_CERT_FILE`, with explicit documentation and verification of Apple codesigning/entitlement requirements.

## Future / Deferred (v3+)

- **SEC-01**: Formally verified policy/redaction module experiment (e.g., Rattle in x86_64 OrbStack container)
- **TUI-01**: Native terminal dashboard (`subrun top` / `ratatui`) consuming the Phase 5 SSE control-plane API
- **QUBE-HW**: Bare-metal Xen Qubes OS 4.2+ and Fedora TemplateVM hardware validation (carried from v1.0 deferred list)

## Out of Scope

| Feature | Reason |
|---------|--------|
| Windows host support | Explicitly deferred by user |
| Non-loopback `--ui` binding or serving UI on untrusted proxy ports | Breaks strict untrusted-target vs. trusted-host control-plane isolation |
| Prompt/response body logging enabled by default in UI inspector | Risks leaking sensitive target or host context; inspector stays metadata-only by default |
| Consumer OAuth token harvesting or browser cookie scraping | High ToS / permanent account ban risk across providers |
| Multi-user / network-resold proxy gateway | Violates provider intermediary policies; single-user local tool only |

## Traceability

| Requirement | Phase | Status |
|-------------|-------|--------|
| UI-01 | Phase 5 | Complete |
| UI-02 | Phase 5 | Complete |
| UI-03 | Phase 5 | Complete |
| UI-04 | Phase 5 | Complete |
| WIRE-01 | Phase 6 | Complete |
| WIRE-02 | Phase 6 | Complete |
| WIRE-03 | Phase 6 | Complete |
| WIRE-04 | Phase 7 | Complete |
| HYBR-01 | Phase 7 | Complete |
| INTC-02 | Phase 8 | Complete |
| INTC-01 | Phase 8 | Complete |

**Coverage:**
- v2.0 requirements: 11 total
- Mapped to phases: 11
- Unmapped: 0

---
*Requirements defined: 2026-12-30*
*Last updated: 2026-12-30 for Milestone v2.0 initialization*
