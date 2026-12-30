# Phase 11 UI Specification (`11-UI-SPEC.md`)

**Phase:** 11 — Google Stitch Control-Plane UX & UI Redesign  
**Requirements:** `UX-01`, `UX-02`, `UX-03`  
**Stitch Project:** `projects/6895251260321712704` (`subrun Control Plane v2.0`)  
**Design System:** `.planning/phases/11-google-stitch-control-plane-ux-ui-redesign/DESIGN.md`

---

## 1. Critique of Legacy Control Plane UI (`src/ui/`)

Auditing the Phase 5 baseline (`dashboard.html`, `app.css`, `app.js`) revealed 6 concrete UX and accessibility gaps:

1. **All-at-once wall of panels (ADHD cognitive overload):** Pool, TLS Diagnostics, Live Request Table, and raw JSON Config textarea all stack vertically on one long scroll page with no workspace tabs or view focus.
2. **Missing Hybrid Local Pre-Routing visibility:** `GET /api/ui/state` returns `local_preroute` (`enabled`, `url`, `model`, `max_prompt_chars`, `max_messages`, `allow_tools`, `allow_structured`, `timeout_secs`, `token_configured`), yet the legacy UI never displayed it anywhere except inside raw JSON!
3. **Weak traffic scannability & no row inspection:** Protocols render as raw snake_case strings (`openai_chat`, `openai_responses`, `anthropic_messages`, `gemini_generate`) with no protocol filter, no hybrid/local indicator, and no expandable metadata detail panel.
4. **Raw JSON-only config editor:** Operators must hand-edit raw JSON in a `<textarea>` even for simple tasks like toggling `local_preroute.enabled`, editing `sticky_ttl_secs`, or adding a model alias.
5. **Accessibility gaps (WCAG 2.2 AA):**
   - No skip-to-main-content link, no `<nav>` landmark, no `aria-live` status regions, no explicit `<label>` elements for `tokenInput`, `filterInput`, or `cfgEditor`.
   - No keyboard-visible `:focus-visible` outlines on buttons/inputs/rows.
   - `grid-2` uses `minmax(420px, 1fr)` which overflows narrow mobile viewports (`<440px`) horizontally.
   - `progress.meter` lacks accessible labels and Firefox `::-moz-progress-bar` styling.
6. **Unpolished empty states & theme control:** No manual Dark/Light theme toggle, no composed empty states when zero requests or TLS alerts have occurred, and no copy feedback for listener addresses.

---

## 2. Target Information Architecture & Live API Contract

### Global Sticky Chrome (Always Visible)
- **Skip link:** `<a class="skip-link" href="#mainContent">Skip to main content</a>`
- **Brand cluster:** Crisp geometric SVG mark + `subrun` wordmark + version pill (`state.version`) + live SSE badge (`#sseDot` + `#sseText`, `aria-live="polite"`)
- **Listener summary pill:** Compact pill showing `HTTP :<http_port> · MITM :<mitm_port>` (plus `Transparent` / `Unix` indicator when active in `state.listeners`)
- **Global actions:** `Ping Backends`, `Refresh`, `Theme` toggle (Dark/Light, persisted in `localStorage`, defaulting to system preference)
- **Auth Lock Banner (`#authBanner`):** Accessible `<form>` with `<label for="tokenInput">`, password input, and `Unlock` button; shown automatically on HTTP `401` and hidden once Bearer session authenticates.

### Global Telemetry Strip (5 KPI Cards — Live from `GET /api/ui/state`)
1. **Total Requests** (`telemetry.total_requests` + `telemetry.total_errors` error count sub-label)
2. **Active Streams** (`telemetry.active_requests`)
3. **Tokens (In / Out)** (`telemetry.total_input_tokens` / `telemetry.total_output_tokens`)
4. **Sticky Sessions** (`pool.sticky_sessions`)
5. **TLS Alerts** (`tls_diagnostics.total_failures`)

### Tabbed Workspace Navigation (`role="tablist"`, Arrow-Key + Click Accessible)
1. **Overview & Traffic** (default active tab):
   - **Left column (62%):** **Live Request & Tool-Call Inspector**
     - Metadata-only privacy badge (`Metadata-only · zero prompts or keys`)
     - Filter toolbar: text search (`#filterInput` with `<label>`), protocol filter chips (`All`, `OpenAI Chat`, `Responses`, `Anthropic`, `Gemini`), status filter (`All`, `Errors only`), and `Clear View`
     - Responsive table with sticky header, protocol badges, backend badges, status tags (`streaming` / HTTP code), tabular latency (`ms`), tabular `in/out` tokens, and tool pills
     - **Expandable Request Metadata Inspector Drawer/Panel:** clicking or pressing `Enter`/`Space` on a row shows full metadata (Request ID, timestamp, protocol, model, backend, stream flag, latency, input/output tokens, stop reason, complete `tool_names` list, sanitized `error_summary`)
     - Composed empty state when zero requests match
   - **Right column (38%):**
     - **Quick Pool Health Card:** Compact live status of each pool member (`primary`, `pinned`, `drained`, `cooldown`, 5h/7d bar preview, quick `Pin` / `Ping`) + link to full Pool & Routing tab
     - **Hybrid Local Pre-Routing Card:** Live status badge (`Enabled` / `Disabled` / `Not Configured`), local endpoint URL, model, prompt/message thresholds, and flags (`tools`, `structured`) from `state.local_preroute`
2. **Pool & Routing** tab:
   - Full **Subscription Pool & Quotas** manager with `Unpin` button, per-member cards (`primary`, `pinned`, `drained`, `quota-shed`, live cooldown countdown, last ping latency & detail), `5h` request meter + `7d` token meter, and live action buttons (`Pin`/`Unpin`, `Drain`/`Undrain`, `Clear Cooldown`, `Ping`) calling `/api/ui/pool/*` and `/api/ui/ping`
   - Full **Hybrid Local Pre-Routing** status overview card
3. **TLS Diagnostics** tab (badge shows live failure count when > 0):
   - Category breakdown pills (`unknown_ca`, `certificate_unknown`, `bad_certificate`, `handshake_eof`, `other_tls_error` from `tls_diagnostics.by_category`)
   - Scrollable feed of `tls_diagnostics.recent` items with host, timestamp, category tag, sanitized alert detail, remediation text, and one-click `Copy Fix` button with accessible confirmation state
   - Composed healthy empty state explaining how TLS handshake diagnostics work
4. **Configuration** tab:
   - Dual-mode **Structured Form / Raw JSON** toggle synchronized cleanly:
     - **Structured Form:** Pool order checkboxes/order controls, `sticky_ttl_secs`, `default_cooldown_secs`, `vscode_lm` loopback URL + masked token status + optional replacement token + `Clear stored token` checkbox, `local_preroute` enable toggle + loopback URL + model + `max_prompt_chars` + `max_messages` + `timeout_secs` + `allow_tools` + `allow_structured`, and dynamic **Model Aliases** table (`alias -> backend + model`, add/remove row)
     - **Raw JSON:** Full validated JSON `<textarea id="cfgEditor">` for power users (including fine-grained `quotas`)
   - Actions: `Reload` (`GET /api/ui/config`) and `Validate & Save config.json` (`PUT /api/ui/config`) with accessible `aria-live` status feedback and restart note

---

## 3. Non-Negotiable Security & Engineering Contracts

| Invariant | Verification Requirement |
| --- | --- |
| Single-binary static embedding | Only `src/ui/dashboard.html`, `src/ui/app.css`, `src/ui/app.js` embedded via `include_str!` |
| Strict CSP (air-gapped) | `default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'` — zero inline `<script>`, zero inline `style=""`, zero `onclick=`, zero external CDN URLs |
| Auth & CSRF (Phase 5 & 10) | URL fragment `/#token=...` bootstrap only, Bearer header on all `/api/ui/*` including `fetch()` SSE stream, never `?token=`, strict loopback `Host`/`Origin`/`Sec-Fetch-Site` |
| XSS & CodeQL safety | Escape `& < > " '` via `esc()` or prefer DOM `textContent` construction; keep server-authenticated `startAuthenticatedSession()` pattern so CodeQL `#10` stays closed |
| Zero `unsafe` Rust | `! grep -rnE '\bunsafe\b' src/ tests/` passes |
| WCAG 2.2 AA & Responsive | Keyboard navigable (`Tab`, `Enter`/`Space`, `ArrowLeft`/`ArrowRight` on tabs), `:focus-visible` rings, >=4.5:1 text contrast, zero horizontal page overflow at `1440×900`, `768×900`, and `390×844` |
