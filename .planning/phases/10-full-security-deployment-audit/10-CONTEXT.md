# Phase 10 Context: Full Security & Deployment Audit

**Phase:** 10 — Full Security & Deployment Audit
**Milestone:** v2.0 (pre-`v2.0.0` release gate)
**Requirements:** `AUD-01`, `AUD-02`, `AUD-03`
**GSD Flow:** `plan-phase 10` (with formal `<threat_model>`) → `execute-phase 10` → `secure-phase 10` (`gsd-security-auditor` at `workflow.security_asvs_level = 2` + `security-audit` skill) → `10-SECURITY.md` → `verify-work 10`

## Locked Decisions & Scope

1. **Audit depth**: Full codebase + deployment attack-surface audit (`security_asvs_level: 2`, with L3 end-to-end trace checks on trust boundaries). Not just static grep — trace real untrusted inputs from socket/HTTP/CLI/container into host execution.
2. **Mandatory attack surfaces to inspect**:
   - **Credential isolation**: Verify zero real API keys, subscription tokens, OAuth caches, or `vscode_lm.token` can leak to targets via env vars, error messages, `/healthz`, UI SSE telemetry, container mounts, or logs.
   - **Network & SSRF boundaries**: `src/proxy/mitm.rs`, `src/proxy/transparent.rs`, `src/proxy/sni.rs` (DNS rebinding, IPv6-mapped IPv4, SNI mismatch vs HTTP `Host` header, self-listener loop, slowloris/unbounded connections).
   - **Control-Plane UI (`src/ui/`)**: Loopback bind enforcement, timing-safe auth, query-token leakage (`Referer`/history), CSRF/`Host`/`Origin` bypasses, DOM XSS in `app.js`, config write race/symlink/path-traversal, `/api/ui/ping` SSRF or command-injection risk.
   - **Protocol & parser hardening**: Axum body limits (`16 MiB` vs multimodal `8 MiB * 8`), `ReasoningVault` & `ResponseStateStore` memory/DoS bounds, XML `<tool_call>` prompt-injection/smuggling, `local_preroute` loopback check (DNS rebinding on `localhost`?).
   - **Container, Linux rootless, Qubes, and macOS Tier 5 deployments**: `src/container.rs` flag scanner bypasses (weird Docker syntax, symlinked mount sources, `--pid=host`, `--ipc=host`, `--volumes-from`, `--device`), `src/rootless.rs`, `deploy/linux/rootless-netns.sh`, `deploy/qubes/*`, `src/macos_tier5.rs`, `deploy/macos/*`, `src/bridge_transport.rs` (`--unix-bind` TOCTOU, `--exec` argv parsing).
   - **VS Code extension & CI/supply chain**: `extensions/subrun-lm-bridge/server.js`, GitHub Actions workflows, pinned SHAs, open CodeQL alerts (`#10`, `#12`, `#13`), `osv-scanner`, `gitleaks`, `0` `unsafe`.
3. **Output contract**:
   - `10-SECURITY.md`: Full STRIDE + deployment findings register with severity, PoC/evidence, remediation commit, and regression test reference.
   - Remediate all Critical/High/Medium findings before Phase 11.
   - Resolve CodeQL alerts `#10`, `#12`, `#13` (fix in code where cleaner, or document & confirm disposition).
   - Update `docs/SECURITY_ASSESSMENT.md`.
