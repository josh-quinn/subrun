# Phase 11 Context: Google Stitch Control-Plane UX & UI Redesign

**Phase:** 11 — Google Stitch Control-Plane UX & UI Redesign
**Milestone:** v2.0 (pre-`v2.0.0` release gate)
**Requirements:** `UX-01`, `UX-02`, `UX-03`
**GSD Flow:** `ui-phase 11` (`gsd-ui-researcher` + `taste-design` + `design-critique` + Google Stitch MCP → `11-UI-SPEC.md` + `gsd-ui-checker`) → `plan-phase 11` → `execute-phase 11` → `ui-review 11` (`gsd-ui-auditor` + `accessibility-audit` → `11-UI-REVIEW.md`)

## Locked Decisions & Scope

1. **Google Stitch MCP prerequisite**:
   - `stitch` MCP (`https://stitch.googleapis.com/mcp`) is now configured in `~/.gemini/config/mcp_config.json` (copied from `~/.claude.json`).
   - **Important**: Restart/open a fresh Antigravity session before executing Phase 11 so the `stitch` MCP tools (`generate_screen_from_text`, `create_project`, design system tools, etc.) are loaded into the active toolset.
2. **Design skills pipeline**:
   - Audit current `src/ui/` (`dashboard.html`, `app.css`, `app.js`) using `design-critique` & `accessibility-audit` to list UX friction points.
   - Generate a semantic `DESIGN.md` using `taste-design` + `design-md` tailored for a calm, high-signal, developer-grade security/proxy control plane (crisp information hierarchy, scannable status indicators, ADHD-friendly progressive disclosure, dark + light theme support, zero generic AI-slop gradients).
   - Create a Google Stitch project via Stitch MCP (`stitch::manage-design-system` + `stitch::generate-design`) and iterate screens covering:
     1. Live Traffic & Tool-Call Inspector (protocol badges for OpenAI Chat, OpenAI Responses, Anthropic, Gemini; hybrid local vs subscription indicator; expandable metadata drawer).
     2. Subscription Pool & Quota Manager (`5h`/`7d` progress bars, active cooldown timers, sticky-session count, live Pin / Drain / Clear Cooldown actions, backend Health Ping status).
     3. TLS Diagnostics & Remediation Center (live failure stream + one-click copy remediation snippets).
     4. Validated Config, Model Aliases & Hybrid Pre-Routing Editor (structured form + JSON toggle, masked token UX, atomic save feedback).
3. **Hard engineering & security constraints (non-negotiable)**:
   - Single-binary static embedding via `include_str!` (`src/ui/{dashboard.html,app.css,app.js}`) — zero runtime Node/CDN dependencies, zero external font/script fetches (strict offline/air-gapped loopback operation).
   - Preserve strict CSP (`default-src 'self'; script-src 'self'; style-src 'self'`), 256-bit CSPRNG token auth, loopback `Host`/`Origin` CSRF checks, zero `unsafe` in Rust, and metadata-only default telemetry.
   - Verify with live `subrun serve --ui` screenshots in headless Chromium (`chrome-devtools` MCP / Playwright) across desktop (`1440x900`) and narrow (`768x900`) viewports, plus keyboard-only navigation and WCAG 2.2 AA contrast checks.
