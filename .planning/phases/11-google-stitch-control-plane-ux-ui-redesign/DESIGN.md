# Design System: subrun Control Plane

## 1. Visual Theme & Atmosphere
A calm, high-signal developer security console inspired by precision laboratory instrumentation and modern observability cockpits. Balanced operational density (density 6/10) with clear progressive disclosure: primary status and live traffic sit front and center, while secondary diagnostics, hybrid local pre-routing controls, and raw JSON editing stay tucked behind clean tabbed or toggleable surfaces. Dark-first by default with a matched high-contrast light mode that honors `prefers-color-scheme` and an explicit header theme switch. Zero marketing fluff, zero neon glows, zero visual noise.

## 2. Color Palette & Roles

### Dark Theme (Default)
- **Obsidian Slate Canvas** (`#0D1117`) — Primary page canvas (never pure `#000000`)
- **Elevated Graphite** (`#151B23`) — Primary panel, card, and navigation rail surface
- **Recessed Zinc** (`#1C2430`) — Inset table rows, code editors, progress tracks, and secondary pills
- **Hairline Slate Border** (`#283444`) — 1px structural dividers, panel outlines, and table separators
- **Crisp Chalk Ink** (`#EDF2F7`) — Primary headings, values, and active labels (14.4:1 contrast on `#151B23`)
- **Muted Pewter** (`#93A3B8`) — Secondary metadata, timestamps, and column headers (6.4:1 contrast on `#151B23`, WCAG AA compliant)
- **Signal Teal** (`#2DD4BF`) — Single calibrated accent (saturation 66%) for primary CTAs, active navigation indicators, live focus rings, and active streaming tags (10.5:1 on `#151B23`; button ink `#062825` at 10.2:1)
- **Emerald Status** (`#34D399`) — Healthy backends, HTTP 2xx, SSE live indicator, pinned badges
- **Amber Caution** (`#FBBF24`) — Quota warning (>=70%), active rate-limit cooldowns, SSE reconnecting, TLS alert accents
- **Crimson Fault** (`#F87171`) — Drained backends, quota shed (>=90%), HTTP 4xx/5xx errors, failed pings

### Light Theme (Matched Neutral Slate)
- **Alabaster Slate Canvas** (`#F6F8FA`) — Primary page canvas
- **Clean Paper Surface** (`#FFFFFF`) — Primary panel and card surface
- **Soft Cloud Inset** (`#EDF1F5`) — Inset pills, editor background, and meter tracks
- **Mist Border** (`#D0D9E3`) — 1px structural dividers
- **Deep Slate Ink** (`#111827`) — Primary text (16.7:1 on `#FFFFFF`)
- **Slate Muted** (`#4B5563`) — Secondary metadata (7.5:1 on `#FFFFFF`, WCAG AA compliant)
- **Deep Signal Teal** (`#0F766E`) — Single calibrated accent for primary CTAs, active tabs, and focus rings (5.4:1 on `#FFFFFF`; button ink `#FFFFFF`)
- **Forest Status** (`#15803D`) — Healthy status
- **Ochre Caution** (`#B45309`) — Warning / cooldown status
- **Brick Fault** (`#B91C1C`) — Error / drained status

## 3. Typography Rules
- **Display & UI Sans:** `Geist` (air-gapped fallback stack: `-apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", system-ui, sans-serif`) — Track-tight headings (`-0.02em`), controlled scale (18px page title, 14px section titles, 13–14px body), weight-driven hierarchy (600/700 headings vs 400/500 body).
- **Monospace Data & Telemetry:** `Geist Mono` / `JetBrains Mono` (air-gapped fallback: `ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace`) with `font-variant-numeric: tabular-nums` enforced on ALL KPI counters, latencies, token counts, quota fractions, timestamps, and port indicators.
- **Banned:** `Inter`, generic serif fonts (`Times New Roman`, `Georgia`, `Garamond`), decorative display fonts, and any external CDN/Google Fonts `<link>` fetches (strict `default-src 'self'` CSP).

## 4. Component Stylings
- **Roundness:** Precision technical radii — `10px` panels/cards, `8px` nested member tiles and inputs, `6px` buttons and inline badges, `999px` live status pills.
- **Buttons:** Flat tactile controls with `1px` crisp borders, minimum `36px` desktop / `44px` touch target height, visible `2px solid` Signal Teal focus-visible ring (`2px` offset), subtle `translateY(1px)` active press feedback. Zero outer neon glows. Primary CTA uses Signal Teal fill with high-contrast dark/white ink; destructive or drain actions use outline crimson styling.
- **Panels & Elevation:** Flat crisp `1px` structural borders with subtle background-tinted elevation; never heavy drop shadows. Clear header bar with single primary action per panel.
- **Navigation Tabs (Progressive Disclosure):** Clean horizontal segmented control in the sticky top workspace bar (`Overview & Traffic`, `Pool & Routing`, `TLS Diagnostics`, `Configuration`) with live numeric badges (active streams, TLS failure count) and keyboard arrow-key navigation (`role="tablist"` / `role="tab"`). Reduces visual overwhelm while keeping global KPIs and live SSE status visible.
- **Protocol & Backend Badges:** Compact monospace pill badges with clear semantic labels (`OpenAI Chat`, `Responses`, `Anthropic`, `Gemini`, `Local Pre-Route`) and non-color-only text states so colorblind operators never rely on hue alone.
- **Inspector Detail Drawer:** Clicking or pressing Enter on any request row opens a clean right-hand or inline expandable metadata drawer showing request ID, full tool list, stream mode, stop reason, latency, token split, and sanitized error summary — while explicitly reiterating `Metadata-only · zero prompts or keys captured`.
- **Quota Meters:** Crisp 6px linear meters (`<progress>` + accessible `aria-label`) paired with right-aligned tabular `used / limit` fractions and clear percentage readout.
- **Config Editor:** Structured form controls for Pool order, Sticky TTL, Default Cooldown, VS Code LM loopback URL + masked token status, and Hybrid Local Pre-Routing (enable toggle, URL, model, thresholds), paired with a 1-click `Form / Raw JSON` mode toggle that stays synchronized before atomic `PUT /api/ui/config`.

## 5. Layout Principles
- **App Shell:** Sticky 56px top bar (brand wordmark + version pill + live SSE status dot + listener ports summary + `Ping All`, `Refresh`, theme toggle) above a centered `1380px` max-width workspace.
- **KPI Strip:** Asymmetric 5-cell telemetry ribbon (Total Requests, Active Streams, Tokens In/Out, Sticky Sessions, TLS Alerts) using CSS Grid (`repeat(auto-fit, minmax(180px, 1fr))`), collapsing cleanly to 2-up on tablet and single-column stack below `640px`.
- **Asymmetric Split on Overview:** 62% / 38% CSS Grid (`minmax(0, 1.6fr) minmax(340px, 1fr)`) pairing Live Request & Tool-Call Inspector with compact Pool Status & Hybrid Pre-Route summary, collapsing cleanly to single column below `1024px`.
- **Zero Horizontal Overflow:** Tables scroll horizontally inside contained `.table-wrap` regions with sticky headers; outer page never overflows horizontally at `1440px`, `768px`, or `390px`.

## 6. Motion & Interaction
- **Restrained Hardware-Accelerated Motion:** `150ms cubic-bezier(0.2, 0.8, 0.2, 1)` transitions strictly on `transform`, `opacity`, `border-color`, and `background-color`.
- **Perpetual Micro-Indicator:** Subtle opacity pulse (`2.4s ease-in-out`) exclusively on the live SSE connection dot when connected, disabled cleanly under `@media (prefers-reduced-motion: reduce)`.
- **Zero Layout Shift:** Explicit min-heights on status regions (`aria-live="polite"`) and tabular numerals prevent jitter during live streaming updates.

## 7. Anti-Patterns (Banned)
- No emojis anywhere in UI chrome (use crisp inline `<svg aria-hidden="true">` icons or plain text labels).
- No AI purple/indigo gradients or glowing neon shadows.
- No pure `#000000` black backgrounds.
- No external CDN stylesheets, scripts, or webfont links (must run 100% air-gapped under strict `default-src 'self'` CSP).
- No fabricated or placeholder metrics when live telemetry is zero (show composed empty states with exact `curl` or `subrun exec` hint).
- No unescaped `innerHTML` with untrusted data, no inline `<script>` or `onclick=` handlers, and no `?token=` query-string authentication.
