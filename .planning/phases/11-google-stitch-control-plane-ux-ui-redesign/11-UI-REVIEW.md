# Phase 11 — Stitch Exact-Fidelity Design Critique & Accessibility Audit

**Audited Artifacts:**
- Live server: `subrun serve --backend claude --ui 127.0.0.1:18789` (`src/ui/{dashboard.html,app.css,app.js}`)
- Stitch references (all 5 workspace views generated under design system `assets/d904b2db772c4a248ed93498751ad38d` in project `6895251260321712704`):
  - Live Traffic & Inspector: `screens/45b21356194a45b3bd129e6e014125dc`
  - Pool & Quotas: `screens/4077f03c00e641558df19a2a02ba5522`
  - TLS Diagnostics: `screens/485383b395fa45e29f1f067558e446f0`
  - Config & Aliases: `screens/da122e0977f646e09c6eec49e9e08cb3`
  - Hybrid Pre-Routing: `screens/6bd4ab58dfe14a3c9ca0b7c96713d0b1`

## 1. Visual Parity Against Stitch (`screen.png` & `code.html`)

| Surface / Element | Prior Phase 11 Pass (Diverged) | Current Exact-Fidelity Port | Parity |
|---|---|---|---|
| Telemetry & Health Strip | 5 boxed KPI cards + separate 2nd row | Single horizontal bar with `1px` dividers + inline backend pills (`Claude`, `Copilot`, `Gemini`, `Local Ollama`) | Exact match |
| Left Sidebar | `236px`, bottom brand divider, translucent teal wash, badges on every tab | `256px`, `28×28` boxed terminal mark, `2px` version chip, `#1C2430` + `#283444` + `#57F1DB` active item, amber badge on TLS alerts only | Exact match |
| Sidebar Footer | Left dot + `SSE`, uppercase `LISTENERS`, bordered theme button | Emerald sensor icon + `SSE Live` + right dot; LAN icon + `Listeners`; borderless `Theme  Dark` toggle | Exact match |
| Top Action Header | `#0D1117` inputs, missing inline icons, `999px` privacy pill | `56px` bar, `2px` `Metadata-only telemetry` chip, `#1C2430` search/select with leading inline SVGs, `#2DD4BF` `Ping Backends` CTA | Exact match |
| Request Stream Table | Inner double-bordered `.table-wrap`, uppercase `11px` headers, boxed status pills | Flush `border-b` card header, full-bleed table, Title-case headers, right-aligned Latency/Tokens, `#1C2430` + `2px` `#57F1DB` active row, clean colored status text | Exact match |
| Request Inspector | Uppercase labels, single-color progress bar, privacy footer outside body | Teal `manage_search` icon + `Copy Summary`, inset Request ID card, 2×2 grid (`Routing Decision` in `#57F1DB`), two-tone teal+amber `<progress>` bar (zero inline `style=`), `Stop Reason` + `#57F1DB` `Tool Calls`, inset shield footer | Exact match |
| Radii & Typography | `10px`/`8px`/`6px`/`999px` rounded shapes | Exact Stitch `code.html` radii (`8px` panels, `4px` controls/insets, `2px` chips) + Geist / Geist Mono tabular scale | Exact match |
| Pool & Quotas View | Auto-fit cards, 3-col cramped bars, no failover bar | 2-col `#1C2430` inset cards, tinted semantic chips, stacked 5h/7d quota meters, per-card probe/role footer, flush bottom failover policy & status bar | Exact match |
| TLS Diagnostics View | Single full-width card, plain text remediation | 65/35 split: left amber-accented incident cards with interactive category filter chips & `#0D1117` `#57F1DB` command box + `Copy Fix`; right `CA Trust & Interception` panel | Exact match |
| Config & Aliases View | Plain path label, text-only action buttons | Mono path chip, icon-paired `Reload` & `Validate & Save` CTAs, `#1C2430` inset fieldsets with `#151B23` tiles/inputs, `+ Add Alias`, bottom atomic-save notice | Exact match |
| Hybrid Pre-Routing View | Single flat grid without pipeline or guardrails | 65/35 split: left 3-step horizontal routing pipeline (`Incoming -> Complexity Gate -> Local Ollama` + fail-open footer) + 2×4 spec grid; right `Pre-Route Policy & Guardrails` panel | Exact match |

## 2. Structured Design Critique (`design-critique` Skill)

### Nielsen's 10 Heuristics & UX Laws
1. **Visibility of system status:** SSE live connection card, active streams counter in `#57F1DB`, backend status dots, and `Pinging...` -> `All Healthy` CTA feedback communicate live state immediately.
2. **Match between system and real world:** Human backend names (`Claude`, `Copilot`, `Gemini`, `Local Ollama`), protocol labels (`Anthropic`, `OpenAI Chat`, `Responses`, `Gemini`), and `429 Rate` / `200 OK` status text match operator mental models.
3. **User control and freedom:** `Auto-scroll: ON/OFF`, `Errors only`, `Clear`, `Structured Form` <-> `Raw JSON` toggle, and reversible `Pin`/`Drain` actions give full operator control without dead ends.
4. **Consistency and standards:** All 5 views (`Live Traffic`, `Pool & Quotas`, `TLS Diagnostics`, `Config & Aliases`, `Hybrid Pre-Routing`) share identical `8px` panels, flush `border-b` headers, `4px` `#1C2430` insets, and `2px` chips.
5. **Error prevention:** Config validation happens atomically server-side (`PUT /api/ui/config`), JSON syntax errors block mode switching with inline error copy, and dark `color-scheme` keeps form controls legible.
6. **Recognition rather than recall:** Persistent right-hand inspector updates live on row click/keyboard selection without opening a modal or losing table context.
7. **Flexibility and efficiency of use (Hick's & Fitts's Law):** Global search (`Filter by model, request ID, or tool...`), protocol filter, and `Ping Backends` live in the sticky `56px` header; clicking any backend health pill jumps straight to `Pool & Quotas` or `Hybrid Pre-Routing`.
8. **Aesthetic and minimalist design:** Zero decorative glow, zero redundant KPI cards, zero badges on healthy nav items; signal-to-noise ratio matches Stitch's precision-instrumentation aesthetic.
9. **Help users recognize, diagnose, and recover from errors:** `TLS Diagnostics` surfaces categorized handshake alerts with one-click `Copy Fix` remediation commands; sanitized request errors appear directly in the Inspector.
10. **Krug "Don't Make Me Think" Test:** Primary action (`Ping Backends`), active view (`Live Traffic`), live telemetry counts, and selected request metadata are scannable within 2 seconds on initial load.

## 3. WCAG 2.2 AA Accessibility Audit (`accessibility-audit` Skill)

### Automated Live Headless Browser Verification (`subrun serve --ui`)
- **Console errors:** `0`
- **CSP violations:** `0` (strict `default-src 'self'; script-src 'self'; style-src 'self'`; zero external CDNs, zero inline `<script>`, zero inline `style=""`, zero `onclick=`)
- **Failed network requests:** `0`
- **URL token hygiene:** `tokenInUrl: false` (fragment `#token=...` scrubbed immediately via `history.replaceState`, Bearer header only)
- **Horizontal overflow:** `false` at `1440×900`, `768×900`, and `390×844`
- **Form labels:** `0` unlabeled `<input>`, `<select>`, or `<textarea>` controls
- **Landmarks & ARIA:** `1` `<header>`, `1` `<nav>` (`role="tablist"`, `aria-orientation="vertical"`, arrow/Home/End keyboard navigation across `5` tabs / `5` tabpanels), `1` `<main>`, `2` `<aside>`, `1` `<h1>`, `.skip-link` present, `aria-live="polite"` on SSE status and action status lines, `prefers-reduced-motion: reduce` respected, `44px` minimum touch targets at `<= 640px`.

### Computed Color Contrast Matrix (WCAG 2.2 AA >= 4.5:1 Normal Text)

| Pair | Dark Mode Ratio | Light Mode Ratio | WCAG 2.2 AA |
|---|---|---|---|
| Primary text on canvas | `16.80:1` | `16.66:1` | PASS (AAA) |
| Primary text on surface | `15.37:1` | `17.74:1` | PASS (AAA) |
| Secondary text on surface | `6.74:1` | `7.56:1` | PASS |
| Secondary text on inset | `6.08:1` | `6.66:1` | PASS |
| Active nav (`primary`) on inset | `11.16:1` | `4.82:1` | PASS |
| Primary CTA text on fill | `4.57:1` | `5.47:1` | PASS |
| Status emerald on surface | `9.01:1` | `5.02:1` | PASS |
| Status amber on surface | `10.37:1` | `5.02:1` | PASS |
| Status crimson on surface | `6.26:1` | `6.47:1` | PASS |

### Bugs Caught & Fixed During Visual Inspection
1. **Search input icon overlap:** `input[type="text"]` specificity `(0,1,1)` overrode `.search-input` `(0,1,0)` `padding-left: 34px` -> fixed with `input[type="text"].search-input`.
2. **Table right-edge clipping at 1440px:** Tightened cell horizontal padding (`10px`) and `67fr / 33fr` split so all 7 columns (`Time`..`Tokens`) display without clipping at `1440px`.
3. **Telemetry strip 2-line wrap at 1440px:** Tuned counter/pill gaps (`10px` / `6px`) and dropped trailing `.0` in compact token counts so all 5 counters + 4 backend pills remain on a single row at `1440px`.
4. **Native white checkboxes in dark mode:** Added `color-scheme: dark` on `:root` and `color-scheme: light` on `:root[data-theme="light"]`.
5. **Pool quota progress bar colors dropped in Chromium:** Split combined `::-webkit-progress-value, ::-moz-progress-bar` selectors into separate rules so Chromium applies emerald/amber/crimson quota fill colors properly.
