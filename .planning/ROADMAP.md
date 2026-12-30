# Roadmap: subrun

## Milestones

- ✅ **v1.0 MVP** — Phases 1–4 (shipped 2026-12-30, tag `v1.0.0`) — [v1.0-ROADMAP.md](milestones/v1.0-ROADMAP.md)
- 🚧 **v2.0 Control Plane UI, Next-Gen Protocols & Advanced Interception** — Phases 5–12 (in progress, pre-`v2.0.0` release)

## Phases

<details>
<summary>✅ v1.0 MVP (Phases 1–4) — SHIPPED 2026-12-30</summary>

- [x] Phase 1: Agentic Tool Calling & CLI Target Verification (3/3 plans) — `passed` (2026-12-29)
- [x] Phase 2: Container & Detonation Interception (Docker / OrbStack / Kali) (3/3 plans) — `passed` (2026-12-30)
- [x] Phase 3: Multi-Subscription Pooling, Warm Sessions & VS Code Bridge (3/3 plans) — `passed` (2026-12-30)
- [x] Phase 4: Qubes OS ProxyVM & Detonation VM Boundary (3/3 plans) — shipped (2026-12-29; bare-metal Xen Qubes hardware check deferred)

</details>

### 🚧 v2.0 Control Plane UI, Next-Gen Protocols & Advanced Interception (In Progress)

- [x] **Phase 5: Embedded Control Plane & Localhost Web Dashboard** — Dedicated loopback `--ui` server, live metadata-safe SSE request/tool inspector, `5h`/`7d` quota & pool controls, TLS diagnostics panel, and validated `config.json`/alias editor + live backend ping tester
- [x] **Phase 6: Next-Gen Wire Protocols & Reasoning Vault** — OpenAI `/v1/responses` (`previous_response_id` state), Google Gemini `generateContent`/`streamGenerateContent`, and bounded local reasoning-signature vault
- [x] **Phase 7: Multimodal/Vision, New Backends & Hybrid Local Pre-Routing** — Bounded `image_url`/vision forwarding, `codex-acp` and `gemini` CLI adapters, and hybrid loopback Ollama/LM Studio pre-routing with pool failover
- [x] **Phase 8: Advanced Interception (Rootless Linux Netstack & macOS Tier 5)** — Rootless non-`CAP_NET_ADMIN` Linux netstack interception and native macOS Tier 5 transparent redirector
- [x] **Phase 9: Feature Audit & Deep Research** — End-to-end feature review + `/deep-research` gap analysis across protocols, backends, tool bridges, and interception tiers, plus targeted gap fixes
- [ ] **Phase 10: Full Security & Deployment Audit** — ASVS L2/L3 STRIDE audit across all code paths and deployment topologies (`secure-phase` + `security-audit`), hardening remediations, and CodeQL closure
- [ ] **Phase 11: Google Stitch Control-Plane UX & UI Redesign** — GSD `ui-phase` design contract, Google Stitch MCP screen generation, single-binary `src/ui/` implementation, and `ui-review` + WCAG 2.2 AA audit
- [ ] **Phase 12: Human-Grade Documentation Overhaul** — GSD `docs-update` + Diátaxis + `unslop` rewrite of all user docs with zero assumed knowledge and 100% live-source fact verification

## Phase Details

### Phase 5: Embedded Control Plane & Localhost Web Dashboard
**Goal**: Operators can observe live proxy traffic, manage multi-subscription pool quotas/draining, inspect TLS pinning diagnostics, and validate/edit `config.json` and ping backends from a single-binary loopback web UI isolated from untrusted targets.
**Depends on**: Phase 4 (v1.0 complete)
**Requirements**: `UI-01`, `UI-02`, `UI-03`, `UI-04`
**Success Criteria** (what must be TRUE):
  1. `subrun serve --ui 127.0.0.1:<port>` starts a separate loopback control-plane listener (refusing non-loopback binds and enforcing CSPRNG session token + `Host`/`Origin` CSRF validation on mutating routes) while untrusted proxy ports never expose `/api/ui/*` routes.
  2. Opening the embedded dashboard displays real-time SSE request and tool-call metadata (latency, protocol, model, backend, token counts, tool names, streaming state) without capturing or rendering prompt/secret bodies by default.
  3. Operators can inspect live `5h`/`7d` quota utilization bars, cooldown timers, and sticky-session counts, and execute live pin, drain/undrain, and cooldown-reset actions that immediately alter routing decisions.
  4. Operators can view live `TlsDiagnostics` failure alerts with one-click remediation snippets, edit/validate/save `config.json` + model aliases atomically, and trigger live backend health/ping probes from the browser.
**Plans**: TBD (run `/gsd-plan-phase 5`)

### Phase 6: Next-Gen Wire Protocols & Reasoning Vault
**Goal**: Unmodified tools using OpenAI `/v1/responses`, Google Gemini `generateContent`/`streamGenerateContent`, or multi-turn reasoning signatures work seamlessly across all local subscription backends.
**Depends on**: Phase 5 (inspector automatically surfaces new wire endpoints)
**Requirements**: `WIRE-01`, `WIRE-02`, `WIRE-03`
**Success Criteria** (what must be TRUE):
  1. OpenAI `/v1/responses` handles streaming SSE and non-streaming JSON, tool calls, structured JSON outputs, and multi-turn `previous_response_id` state reconstruction via a bounded LRU/TTL store.
  2. Google Gemini `/v1beta/models/{model}:generateContent` and `:streamGenerateContent` work over Tier 1 HTTP and Tier 2/4 TLS MITM on `generativelanguage.googleapis.com` with streaming text, function calls, and JSON outputs.
  3. Opaque reasoning signatures (`signature_delta`, `redacted_thinking`, `thoughtSignature`) round-trip through a bounded in-memory vault across multi-turn conversations without leaking backend internals.
**Plans**: TBD (run `/gsd-plan-phase 6`)

### Phase 7: Multimodal/Vision, New Backends & Hybrid Local Pre-Routing
**Goal**: Tools sending vision/image payloads work end-to-end, operators can add `codex-acp` and `gemini` CLI to their subscription pools, and trivial turns can pre-route to a local Ollama/LM Studio model to conserve paid quotas.
**Depends on**: Phase 6
**Requirements**: `WIRE-04`, `HYBR-01`
**Success Criteria** (what must be TRUE):
  1. Bounded base64 `image_url` / Anthropic image / Gemini inlineData attachments parse into `CanonicalRequest` (rejecting oversized payloads and non-image MIME types) and forward cleanly to ACP image blocks and CLI adapters.
  2. `codex-acp` and `gemini` CLI adapters integrate into `BackendId`, `--backend`, `--pool`, `/v1/models`, and the Phase 5 UI health/ping tester with isolated tool flags.
  3. Configurable loopback-only Ollama / LM Studio pre-routing (`127.0.0.1`) serves qualifying short/trivial turns locally and seamlessly falls back to the subscription pool when local inference is unavailable or ineligible.
**Plans**: TBD (run `/gsd-plan-phase 7`)

### Phase 8: Advanced Interception (Rootless Linux Netstack & macOS Tier 5)
**Goal**: Stubborn binaries that ignore proxy environment variables and custom CA env vars can be intercepted without `CAP_NET_ADMIN` on Linux and natively on macOS outside Docker containers.
**Depends on**: Phase 7
**Requirements**: `INTC-02`, `INTC-01`
**Success Criteria** (what must be TRUE):
  1. Rootless Linux launcher mode (`unshare -Urn` + `slirp4netns`/`gvisor-tap-vsock` or `graftcp`) intercepts hardcoded port-443 AI traffic in an OrbStack/Kali environment without granting `CAP_NET_ADMIN` to any container.
  2. Native macOS Tier 5 transparent redirector (`pf` anchor helper and/or `NETransparentProxyProvider` bridge) intercepts a hardcoded macOS Go/Rust binary outside Docker while leaving non-AI traffic untouched, with entitlements/codesigning prerequisites explicitly documented and verified.
  3. `docs/SECURITY_ASSESSMENT.md`, `docs/RUNBOOK.md`, and automated integration tests cover all v2.0 trust boundaries with `0` `unsafe` Rust and `make check` green.
**Plans**: TBD (run `/gsd-plan-phase 8`)

## Progress

| Phase | Milestone | Plans Complete | Status | Completed |
|-------|-----------|----------------|--------|-----------|
| 1. Agentic Tool Calling & CLI Targets | v1.0 | 3/3 | Complete | 2026-12-29 |
| 2. Container & Detonation Interception | v1.0 | 3/3 | Complete | 2026-12-30 |
| 3. Multi-Subscription Pooling & VS Code Bridge | v1.0 | 3/3 | Complete | 2026-12-30 |
| 4. Qubes OS ProxyVM & Detonation VM Boundary | v1.0 | 3/3 | Complete | 2026-12-29 |
| 5. Embedded Control Plane & Localhost Web Dashboard | v2.0 | 1/1 | Complete | 2026-12-30 |
| 6. Next-Gen Wire Protocols & Reasoning Vault | v2.0 | 1/1 | Complete | 2026-12-30 |
| 7. Multimodal/Vision, New Backends & Hybrid Pre-Routing | v2.0 | 1/1 | Complete | 2026-12-30 |
| 8. Advanced Interception (Rootless Linux & macOS Tier 5) | v2.0 | 1/1 | Complete | 2026-12-30 |
| 9. Feature Audit & Deep Research | v2.0 | 1/1 | Complete | 2026-12-30 |
| 10. Full Security & Deployment Audit | v2.0 | 1/1 | Complete | 2026-12-30 |
| 11. Google Stitch Control-Plane UX & UI Redesign | v2.0 | 1/1 | Complete | 2026-12-30 |
| 12. Human-Grade Documentation Overhaul | v2.0 | 1/1 | Complete | 2026-12-30 |

### Phase 9: Feature Audit & Deep Research

**Goal:** Audit every implemented `subrun` feature against real-world AI CLI/SDK expectations using `/deep-research` and codebase inspection, fix every high-impact gap or edge-case bug with regression tests, and lock the `v2.0.0` feature boundary before security hardening and UI redesign.
**Depends on:** Phase 8
**Requirements**: `FEAT-01`, `FEAT-02`
**GSD Flow:** `discuss-phase` (`09-CONTEXT.md`) → `/deep-research` + `gsd-project-researcher` (`09-RESEARCH.md`) → `plan-phase 9` → `execute-phase 9` → `verify-work 9`
**Success Criteria** (what must be TRUE):
  1. `09-RESEARCH.md` audits all 4 wire protocols, 6 backends, MCP/XML bridges, pooling/quotas, hybrid pre-routing, control-plane API, and interception Tiers 1–5 against current vendor CLIs/SDKs with evidence citations.
  2. Every identified high-impact bug, missing wire field, or broken integration path is fixed with automated regression tests and `make check` green.
  3. Any out-of-scope or v3+ enhancement discovered during research is explicitly documented in `REQUIREMENTS.md` Deferred section rather than left ambiguous.
**Plans:** 1 plan

Plans:
- [x] 09-PLAN.md — Remediate F-01..F-14 across wire protocols, backends, XML bridge, UI config/state, and interception Tiers 1–5 (verified in `09-VERIFICATION.md`)

### Phase 10: Full Security & Deployment Audit

**Goal:** Conduct a full ASVS L2/L3 STRIDE security audit across `subrun`'s Rust runtime, VS Code extension, embedded web UI, deploy scripts, container/VM/Qubes boundaries, and CI/supply-chain pipeline, remediating every security hole and closing/dispositioning all open CodeQL alerts.
**Depends on:** Phase 9
**Requirements**: `AUD-01`, `AUD-02`, `AUD-03`
**GSD Flow:** `plan-phase 10` (with `<threat_model>`) → `execute-phase 10` → `secure-phase 10` (`gsd-security-auditor` ASVS L2/L3 + `security-audit` skill) → `verify-work 10`
**Success Criteria** (what must be TRUE):
  1. `10-SECURITY.md` documents a complete STRIDE & deployment attack-surface audit across macOS (`exec`, `pf`, `NE`), Docker/OrbStack/Kali (sidecar & `--rootless`), Qubes (`ProxyVM`, `qrexec`), Unix sockets, `--ui` control plane, multimodal/reasoning-vault/hybrid pre-routing, and `extensions/subrun-lm-bridge`.
  2. All Critical, High, and Medium findings are remediated in code with automated security regression tests, and open CodeQL alerts (`#10`, `#12`, `#13`) are resolved or documented with explicit evidence.
  3. `docs/SECURITY_ASSESSMENT.md` is updated with verified controls and residual risks, and `make check`, `0` `unsafe`, `gitleaks`, `shellcheck -S info`, and `osv-scanner` all pass.
**Plans:** 1 plan

Plans:
- [x] 10-PLAN.md — Full ASVS L2/L3 STRIDE audit & remediations (`TM-01`–`TM-05`), `tests/phase10_security_tests.rs`, `10-SECURITY.md`, and `docs/SECURITY_ASSESSMENT.md` update

### Phase 11: Google Stitch Control-Plane UX & UI Redesign

**Goal:** Redesign the embedded localhost Control Plane dashboard (`src/ui/`) using a Google Stitch project (via Stitch MCP) plus UX/design/accessibility skills so operators have a clear, responsive, high-craft interface without sacrificing single-binary deployment or any Phase 5 security control.
**Depends on:** Phase 10
**Requirements**: `UX-01`, `UX-02`, `UX-03`
**GSD Flow:** `ui-phase 11` (`gsd-ui-researcher` + `taste-design` + `design-critique` + Stitch MCP `stitch::generate-design` / `stitch::manage-design-system` → `11-UI-SPEC.md` + `gsd-ui-checker`) → `plan-phase 11` → `execute-phase 11` → `ui-review 11` (`gsd-ui-auditor` + `accessibility-audit` → `11-UI-REVIEW.md`)
**Success Criteria** (what must be TRUE):
  1. A Google Stitch project exists with generated and refined desktop/narrow screens and a semantic `DESIGN.md` / `11-UI-SPEC.md` design contract covering all live control-plane workflows (traffic inspector, pool/quota controls, hybrid pre-routing, TLS diagnostics, config/alias editor, backend ping).
  2. The redesigned UI compiles into the single `subrun` binary via `include_str!` with strict `script-src 'self'; style-src 'self'` CSP, zero `unsafe`, intact CSPRNG auth + loopback CSRF checks, and metadata-only default telemetry.
  3. `11-UI-REVIEW.md` passes GSD's 6-pillar visual audit and WCAG 2.2 AA accessibility checks verified against live headless Chromium screenshots.
**Plans:** 1 plan

Plans:
- [x] 11-UI-SPEC.md + DESIGN.md — Google Stitch project (`6895251260321712704`), 3 generated options, Option 2 (Left Rail + Master-Detail Observatory) implemented in `src/ui/` and verified in `11-UI-REVIEW.md`

### Phase 12: Human-Grade Documentation Overhaul

**Goal:** Overhaul all user and operator documentation so anyone can understand how `subrun` works, configure it, and run every deployment mode without assumed knowledge, AI slop, or stale claims.
**Depends on:** Phase 11
**Requirements**: `DOC-01`, `DOC-02`, `DOC-03`
**GSD Flow:** `plan-phase 12` → `docs-update` (`gsd-doc-writer` + `technical-writing` Diátaxis + `unslop` + `gsd-doc-verifier`) → `verify-work 12` → `audit-milestone` (pre-`v2.0.0` release gate)
**Success Criteria** (what must be TRUE):
  1. Diátaxis docs cover every user journey end-to-end with zero assumed knowledge: plain-English architecture ("how it works"), zero-to-working Getting Started tutorial, task-oriented How-To runbooks (macOS, Electron, Docker/Kali/rootless, Qubes/VMs, Control Plane UI, macOS Tier 5), and exhaustive Configuration/CLI reference.
  2. Editorial pass (`technical-writing` + `unslop`) eliminates AI filler, marketing fluff, and unexplained jargon across `README.md`, `docs/*.md`, `deploy/*/*.md`, and `extensions/subrun-lm-bridge/README.md`.
  3. `gsd-doc-verifier` confirms 100% of commands, flags, defaults, JSON keys, env vars, and links match live source code, recorded in `12-VERIFICATION.md`.
**Plans:** 1 plan

Plans:
- [x] 12-VERIFICATION.md — Full Diátaxis docs overhaul (`GETTING-STARTED.md`, `HOW-IT-WORKS.md`, `RUNBOOK.md`, `CONFIGURATION.md`, `README.md`, `config.example.json`, `deploy/*`, `extensions/subrun-lm-bridge/README.md`), `unslop` pass, link/fact verification, and CodeQL `#17`/`#18` fix
