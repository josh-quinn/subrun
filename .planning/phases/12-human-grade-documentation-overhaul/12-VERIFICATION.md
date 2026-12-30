# Phase 12 Documentation Verification Report (`12-VERIFICATION.md`)

**Phase:** 12 — Human-Grade Documentation Overhaul (`DOC-01`, `DOC-02`, `DOC-03`)  
**Date:** 2026-12-30  
**Verdict:** **PASS** (100% of commands, flags, defaults, JSON fields, env vars, HTTP routes, and relative links verified against live source code; zero banned AI slop words or em-dashes; `config.example.json` tested in Rust CI).

---

## 1. Diátaxis Coverage Matrix (`DOC-01`)

| Mode | Document(s) | Scope Verified |
| --- | --- | --- |
| **Tutorial** | `docs/GETTING-STARTED.md` | Zero-assumed-knowledge walkthrough: prerequisites, build/install, first `subrun exec` call, `subrun serve --ui` fragment auth (`/#token=...`), live `curl` + Request Inspector verification, and `~/.config/subrun/config.json` creation. |
| **Explanation** | `docs/HOW-IT-WORKS.md` | Two trust zones, plain-English glossary (HTTP facade, HTTPS `CONNECT`, ephemeral Root CA, TLS SNI, SPKI pin, ACP, MCP, `unshare -Urn`, `pf` anchor, `qrexec`), 5 interception tiers, request pipeline, safe tool bridging (`mcp` vs `xml` vs `auto`), and Control Plane isolation. |
| **How-To Guides** | `docs/RUNBOOK.md`, `deploy/linux/ROOTLESS.md`, `deploy/macos/MACOS_TIER5.md`, `deploy/qubes/QUBES.md`, `extensions/subrun-lm-bridge/README.md` | Task-oriented recipes for macOS/Electron, Docker/OrbStack/Kali (sidecar & `--rootless`), pooling/aliases/hybrid pre-routing, VS Code `vscode.lm` bridge, 5-view Control Plane dashboard, rootless Linux netns, macOS Tier 5 `pf`/`NE`, Qubes `ProxyVM`/`qrexec`/Unix sockets, TLS/429 troubleshooting, and verification scripts. |
| **Reference** | `docs/CONFIGURATION.md`, `README.md`, `docs/README.md`, `config.example.json` | All 6 subcommands (`exec`, `container`, `serve`, `bridge-stdio`, `bridge-listen`, `macos-pf`) and flags verified against `subrun <cmd> --help`; full `config.json` schema (including `codex-acp`, `gemini`, `local_preroute` + `token`); proxy and `/api/ui/*` routes; quota formula; env vars; per-backend isolation defaults; VS Code extension settings. |

---

## 2. Editorial & Anti-Slop Audit (`DOC-02`)

Automated scan across all 10 user-facing Markdown documents (`README.md`, `docs/*.md`, `deploy/*/*.md`, `extensions/subrun-lm-bridge/README.md`):

- **Banned AI vocabulary hits:** `0`
- **Em-dash / en-dash prose hits:** `0`
- **Stale references (`?token=`, `All 5 subcommands`, `111 Rust tests`):** `0`
- **Unexplained jargon:** Every protocol and OS term (`ACP`, `MCP`, `TLS SNI`, `SPKI`, `pf` anchor, `unshare -Urn`, `qrexec`, `SecretStorage`) is defined in plain English on first use.

---

## 3. Source Fact-Verification Results (`DOC-03`)

- **Relative Markdown link resolution:** `0` broken links across all 10 user-facing Markdown documents.
- **CLI help parity:** Verified all 6 subcommands (`exec`, `container`, `serve`, `bridge-stdio`, `bridge-listen`, `macos-pf`) and defaults directly against `./target/debug/subrun <cmd> --help`.
- **Example config validation:** `tests/pool_tests.rs::config_example_json_loads_and_validates_cleanly` loads and validates `config.example.json` through `subrun::config::load_config` in CI.
- **Bonus CodeQL remediation included in PR #13:** Resolved CodeQL `#17` and `#18` (`js/user-controlled-bypass`) in `extensions/subrun-lm-bridge/server.js` via unconditional Bearer authentication across all routes and unconditional `isOriginPermitted()` validation (`10/10` Node tests passing).
