# Phase 12 Context: Human-Grade Documentation Overhaul

**Phase:** 12 — Human-Grade Documentation Overhaul
**Milestone:** v2.0 (final pre-`v2.0.0` release gate)
**Requirements:** `DOC-01`, `DOC-02`, `DOC-03`
**GSD Flow:** `plan-phase 12` → `docs-update` (`gsd-doc-writer` + `technical-writing` + `unslop` + `gsd-doc-verifier`) → `12-VERIFICATION.md` → `audit-milestone` (v2.0 release readiness)

## Locked Decisions & Scope

1. **Why Phase 12 runs last**: Documents the final feature-audited (Phase 9), security-hardened (Phase 10), Stitch-redesigned (Phase 11) `subrun` so every screenshot, flag, security guarantee, and workflow matches the exact `v2.0.0` binary.
2. **Quality bar (non-negotiable user requirements)**:
   - **Zero assumed knowledge**: Never assume the reader knows what ACP, TLS SNI, `pf` anchors, `unshare -Urn`, `qrexec`, `SecretStorage`, or `SPKI` pinning are — explain each concept in plain English the first time it appears before giving copy-paste commands.
   - **Zero AI slop**: Run `unslop` + `technical-writing` (Diátaxis + Google Developer Style + Global English) across every doc to strip filler transitions, buzzword adjectives, passive voice, and repetitive summaries.
   - **Complete coverage (Diátaxis structure)**:
     1. **Tutorials (`docs/GETTING-STARTED.md`)**: Zero-to-first-working-call walkthroughs from scratch (installing prerequisites, logging into at least one subscription CLI, verifying with a real target tool, opening the Control Plane UI).
     2. **Explanation (`docs/HOW-IT-WORKS.md` / `DESIGN.md`)**: Clear mental model of how `subrun` sits between a tool and AI APIs, how Tiers 1–5 differ and when to pick each one, how tool calling (MCP vs XML) works, how pooling/quotas/hybrid pre-routing decide where a request goes, and where credentials stay isolated.
     3. **How-To Guides (`docs/RUNBOOK.md`, `deploy/linux/ROOTLESS.md`, `deploy/macos/MACOS_TIER5.md`, `deploy/qubes/QUBES.md`, `extensions/subrun-lm-bridge/README.md`)**: Step-by-step recipes for macOS CLIs, Electron apps, Docker/OrbStack/Kali (sidecar & `--rootless`), Qubes/VMs, hybrid Ollama pre-routing, and troubleshooting every common error.
     4. **Reference (`docs/CONFIGURATION.md`, `README.md`, `config.example.json`)**: Every subcommand, flag, default, JSON key, env var, HTTP route, exit code, and error message verified 100% against source code.
3. **Verification contract**:
   - `gsd-doc-verifier` checks every documented command, flag, default, file path, and JSON schema field directly against `src/` and `deploy/`.
   - Refresh `config.example.json` so it includes every v2.0 option (`codex-acp`, `gemini`, `local_preroute`) with comments/docs explaining each field.
   - Final milestone audit (`audit-milestone`) confirms readiness for tagging `v2.0.0`.
