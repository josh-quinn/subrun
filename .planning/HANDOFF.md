# Session Handoff — subrun (v2.0 Pre-Release Gate)

**Generated:** 2026-12-30
**Repository:** `/Users/joshquinn/development/repos/subrun` (`https://github.com/josh-quinn/subrun`, Apache-2.0, Rust edition 2024)
**Previous Session Transcript (fallback reference only):**
`/Users/joshquinn/.gemini/antigravity-cli/brain/ac42850f-2c75-43d0-a623-5fc41a22c4bd/.system_generated/logs/transcript.jsonl`

## 1. Where Things Stand Right Now

- **Shipped on `main`:**
  - `v1.0.0` (Phases 1–4, signed/attested GitHub Release, OpenSSF Best Practices Passing `100%`, OSPS Baseline 1 `100%`, OSPS Baseline 2 `100%`).
  - `v2.0` **Phases 5–8** merged via PRs `#5`–`#8` (`127` Rust tests + `8` Node tests, `0` clippy warnings, `0` `unsafe`):
    - **PR #5 (Phase 5 — `UI-01..04`)**: Loopback-only embedded Control Plane UI (`--ui 127.0.0.1:<port>`), CSPRNG session token, strict `script-src 'self'; style-src 'self'` CSP, metadata-only SSE inspector, live pool pin/drain/clear-cooldown, `TlsDiagnostics` stream, atomic `0600` `config.json` editor, backend ping probes.
    - **PR #6 (Phase 6 — `WIRE-01..03`)**: OpenAI `/v1/responses` (`previous_response_id` LRU+TTL store), Google Gemini `generateContent`/`streamGenerateContent`, and bounded `ReasoningVault`.
    - **PR #7 (Phase 7 — `WIRE-04`, `HYBR-01`)**: SSRF-safe base64 multimodal forwarding (`<=8` images, `<=8 MiB` each, remote URLs rejected), `codex-acp` & `gemini` CLI adapters, and loopback Ollama/LM Studio `HybridPreRouteBackend`.
    - **PR #8 (Phase 8 — `INTC-02`, `INTC-01`)**: `subrun container --rootless` (verified live on OrbStack with `CapEff: 0000000000000000`, zero `NET_ADMIN` sidecar), `deploy/linux/rootless-netns.sh`, `subrun macos-pf`, `deploy/macos/subrun-pf-redirect.sh` (`pfctl -nvf -` validated), and `deploy/macos/SubrunTransparentProxyProvider.swift` (`swiftc -parse` validated).
- **`v2.0.0` release tag has NOT been cut yet.** `Cargo.toml` intentionally remains at `1.0.0` until Phases 9–12 complete.
- **Specs PR:** Phases 9–12 GSD specs & this handoff landed via PR `#9`.

## 2. Immediate Next Work: Milestone v2.0 Phases 9–12

Execute strictly in this order before cutting `v2.0.0`:

1. **Phase 9 — Feature Audit & Deep Research (`FEAT-01`, `FEAT-02`)**:
   - Context: `.planning/phases/09-feature-audit-deep-research/09-CONTEXT.md`
   - Run `/deep-research` + codebase inventory across all 4 wire protocols, 6 backends, tool bridges, pooling/quotas, UI APIs, and Tiers 1–5; fix high-impact gaps with regression tests.
2. **Phase 10 — Full Security & Deployment Audit (`AUD-01..03`)**:
   - Context: `.planning/phases/10-full-security-deployment-audit/10-CONTEXT.md`
   - Run GSD `secure-phase` (`gsd-security-auditor` at `workflow.security_asvs_level = 2` in `.planning/config.json`) + `security-audit` skill across all code & deployment surfaces; remediate Critical/High/Medium findings; resolve or disposition open CodeQL alerts `#10`, `#12`, `#13`.
3. **Phase 11 — Google Stitch Control-Plane UX & UI Redesign (`UX-01..03`)**:
   - Context: `.planning/phases/11-google-stitch-control-plane-ux-ui-redesign/11-CONTEXT.md`
   - `stitch` MCP (`https://stitch.googleapis.com/mcp`) was added to `~/.gemini/config/mcp_config.json` (backup at `~/.gemini/config/mcp_config.json.bak-pre-stitch`) and should be active in a fresh Antigravity session.
   - Follow GSD `ui-phase 11` → Stitch MCP + `taste-design` / `design-critique` → single-binary `include_str!` `src/ui/` implementation preserving strict CSP & loopback auth → `ui-review 11` + `accessibility-audit` in Chromium.
4. **Phase 12 — Human-Grade Documentation Overhaul (`DOC-01..03`)**:
   - Context: `.planning/phases/12-human-grade-documentation-overhaul/12-CONTEXT.md`
   - Follow GSD `docs-update` + Diátaxis + `technical-writing` + `unslop` + `gsd-doc-verifier` (zero AI slop, zero assumed knowledge, 100% source-verified), then run GSD `audit-milestone` prior to tagging `v2.0.0`.

## 3. Hard Repository Invariants & Gotchas (Do Not Break)

1. **Zero `unsafe` regex check in CI**: `.github/workflows/ci.yml` runs `grep -rnE '\bunsafe\b' src/ tests/`. Never write the standalone word `unsafe` even inside comments, strings, or CSP headers (`'unsafe-inline'` will fail CI!).
2. **Branch protection & DCO on `main`**:
   - Never push directly to `main`. Always branch → PR → wait for all 7 required checks (`gh pr checks <N> --repo josh-quinn/subrun --required --watch`) → solo admin merge (`gh pr merge <N> --repo josh-quinn/subrun --admin --merge --delete-branch`).
   - Every commit MUST use Conventional Commits AND DCO sign-off (`git commit -s`).
3. **Untracked `.show-my-code/`**: Intentionally local/untracked (user chose not to `.gitignore` it). Never `git add .` blindly or commit `.show-my-code/`.
4. **Baseline `/v1/models` contract**: `tests/pool_tests.rs` asserts exact baseline models `["subrun-default", "gpt-4o", "claude-sonnet-4-5"]` — preserve those 3 defaults.
5. **Rust atomic API portability**: Use `compare_exchange_weak` loops instead of `AtomicU64::fetch_update` (deprecated on local `rustc 1.100`) or `try_update` (absent on older CI stable).
6. **Shell scripts & CI**: Any new script in `scripts/` or `deploy/` must pass `shellcheck -S info` and be listed in both `Makefile` (`shell-check`) and `.github/workflows/security.yml`.
7. **Open CodeQL alerts to handle in Phase 10** (do NOT dismiss without explicit user confirmation):
   - `#10`: `src/ui/app.js:211` (`js/user-controlled-bypass` on UI-only `if (!token)` guard; real auth is server-side in `src/ui/mod.rs`).
   - `#12`: `src/protocol/gemini.rs:71` (`rust/unsafe-deserialization` on bounded Axum `serde_json::from_slice`).
   - `#13`: `src/protocol/responses.rs:168` (`rust/unsafe-deserialization` on bounded Axum `serde_json::from_slice`).
   - (Alerts `#1`–`#4` and `#11` are OpenSSF Scorecard informational alerts.)
8. **PR #1 (Dependabot `rcgen`)**: Leave untouched unless the user explicitly asks to handle it.
9. **User preferences**: User has ADHD (`user_global` rules apply strictly: answer/command first, numbered steps, max 5 items per list, concrete time estimates, one <2-minute next action at the end, no preamble/recaps/closers). User's local subscriptions installed & logged in on host: `claude`, `copilot`, `agy`, and VS Code GitHub Copilot (`extensions/subrun-lm-bridge`).
