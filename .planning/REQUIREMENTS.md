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

### Feature Audit & Deep Research (Phase 9)

- [x] **FEAT-01**: Complete feature-by-feature audit and `/deep-research` gap analysis across all 4 wire protocols, 6 subscription/local backends, tool bridges, pooling/quotas, and interception Tiers 1–5 against real-world AI CLIs/SDKs, documented in `.planning/phases/09-feature-audit-deep-research/09-RESEARCH.md`.
- [x] **FEAT-02**: Remediate every high-impact bug, partial wiring gap, or parity issue identified in `09-RESEARCH.md` with automated regression tests, and explicitly classify deferred v3+ items so zero half-wired features ship in `v2.0.0`.

### Full Security & Deployment Audit (Phase 10)

- [x] **AUD-01**: Full ASVS L2/L3 STRIDE security audit (`gsd-security-auditor` + `security-audit` skill) across all code paths and deployment topologies (macOS `exec`/`pf`/`NE`, Docker/OrbStack/Kali sidecar & `--rootless`, Qubes `ProxyVM`/`qrexec`, `--unix-bind`/`bridge-*`, `--ui` control plane, multimodal/reasoning-vault/hybrid pre-routing, VS Code bridge, and CI/supply chain).
- [x] **AUD-02**: Remediate all Critical/High/Medium findings with automated security regression tests, resolve or evidence-disposition open CodeQL alerts (`#10`, `#12`, `#13`, `#15`, `#16`), and record full audit proof in `.planning/phases/10-full-security-deployment-audit/10-SECURITY.md`.
- [x] **AUD-03**: Update `docs/SECURITY_ASSESSMENT.md` with verified controls, residual risks, and deployment hardening checklists; verify `make check`, `0` `unsafe`, `gitleaks`, `shellcheck -S info`, and `osv-scanner` pass cleanly.

### Google Stitch Control-Plane UX & UI Redesign (Phase 11)

- [x] **UX-01**: Lock GSD UI design contract (`.planning/phases/11-google-stitch-control-plane-ux-ui-redesign/11-UI-SPEC.md` via `ui-phase` + `taste-design` + `design-critique`) and generate/iterate high-craft screens in a Google Stitch project using Stitch MCP (`stitch::generate-design`, `stitch::manage-design-system`) covering live traffic inspector, pool/quota controls, TLS diagnostics, hybrid pre-routing, and config/alias editor.
- [x] **UX-02**: Implement the Stitch-approved UX/UI in single-binary embedded `src/ui/` assets (`include_str!`) while preserving every Phase 5 security invariant (loopback-only bind, 256-bit CSPRNG token, strict `script-src 'self'; style-src 'self'` CSP, zero `unsafe`, metadata-only inspector, keyboard + WCAG 2.2 AA accessibility).
- [x] **UX-03**: Pass GSD 6-pillar visual & accessibility audit (`ui-review` + `accessibility-audit` + live headless Chromium screenshots across desktop and narrow viewports) documented in `.planning/phases/11-google-stitch-control-plane-ux-ui-redesign/11-UI-REVIEW.md`.

### Human-Grade Documentation Overhaul (Phase 12)

- [x] **DOC-01**: Complete Diátaxis documentation overhaul (Getting Started tutorials, How-To runbooks, Configuration/CLI reference, Architecture/How-It-Works explanation) via GSD `docs-update` so any user with zero prior context can install, configure, run, deploy, and troubleshoot every `subrun` feature with zero gaps of assumed knowledge.
- [x] **DOC-02**: Pass `technical-writing` and `unslop` editorial review across all user-facing Markdown (`README.md`, `docs/*.md`, `deploy/*/*.md`, `extensions/subrun-lm-bridge/README.md`) to remove AI slop, filler, and unexplained jargon.
- [x] **DOC-03**: Fact-verify 100% of commands, flags, defaults, JSON schemas, env vars, and file paths against live source code (`gsd-doc-verifier`), producing `.planning/phases/12-human-grade-documentation-overhaul/12-VERIFICATION.md` with zero stale claims or broken links.

## Future / Deferred (v3+)

- **SEC-01**: Formally verified policy/redaction module experiment (e.g., Rattle in x86_64 OrbStack container)
- **TUI-01**: Native terminal dashboard (`subrun top` / `ratatui`) consuming the Phase 5 SSE control-plane API
- **QUBE-HW**: Bare-metal Xen Qubes OS 4.2+ and Fedora TemplateVM hardware validation (carried from v1.0 deferred list)
- **AUX-API (Phase 9 D-01)**: Auxiliary metadata endpoints (`GET /v1/models/{id}`, `GET /v1beta/models`, `POST /v1/messages/count_tokens`, `POST /v1beta/models/{model}:countTokens`, `GET/DELETE /v1/responses/{id}`, and host-aware `/v1/models` switching)
- **PROTO-ADV (Phase 9 D-02)**: Provider built-in server tools (`web_search_preview`, `file_search`, `code_interpreter`, `bash_20250124`, `text_editor_20250124`), Responses `item_reference`, interleaved multi-slot parallel tool-call streaming, and full JSON Schema argument validation
- **MCP-STREAM (Phase 9 D-03)**: Full Streamable-HTTP MCP transport (`GET /mcp` SSE, `DELETE /mcp`, `Mcp-Session-Id`, JSON-RPC batching, non-blocking sequential multi-call turns)
- **POOL-V3 (Phase 9 D-04)**: Native `gemini --acp` backend migration, multi-slot concurrent warm session pools, and persistent on-disk quota accounting across restarts
- **CLI-V3 (Phase 9 D-05)**: `subrun doctor` subcommand, `subrun exec --ui` / `--rootless` CLI modes, `graftcp` SOCKS5 bridge, and VS Code extension `onDidChangeConfiguration` live hot-reload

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
| FEAT-01 | Phase 9 | Complete |
| FEAT-02 | Phase 9 | Complete |
| AUD-01 | Phase 10 | Complete |
| AUD-02 | Phase 10 | Complete |
| AUD-03 | Phase 10 | Complete |
| UX-01 | Phase 11 | Complete |
| UX-02 | Phase 11 | Complete |
| UX-03 | Phase 11 | Complete |
| DOC-01 | Phase 12 | Complete |
| DOC-02 | Phase 12 | Complete |
| DOC-03 | Phase 12 | Complete |

**Coverage:**
- v2.0 requirements: 22 total
- Mapped to phases: 22
- Unmapped: 0

---
*Requirements defined: 2026-12-30*
*Last updated: 2026-12-30 for Milestone v2.0 initialization*
