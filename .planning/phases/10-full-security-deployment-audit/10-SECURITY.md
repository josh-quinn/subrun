# Phase 10 Security & Deployment Audit Report (`10-SECURITY.md`)

**Date:** 2026-12-30  
**Scope:** Milestone v2.0 pre-`v2.0.0` full ASVS L2/L3 STRIDE security and deployment audit (`AUD-01`, `AUD-02`, `AUD-03`)  
**Verdict:** `SECURED` (all Critical, High, and Medium findings remediated with regression tests; zero `unsafe` Rust; 0 OSV vulnerabilities; all static, shell, workflow, and Swift checks green)

---

## 1. Audit Coverage

Three parallel specialist security audit passes covered every trust boundary and deployment topology:

1. **Container, Rootless, Deployment Scripts & CI/Supply Chain:** `src/container.rs`, `src/rootless.rs`, `src/macos_tier5.rs`, `deploy/linux/rootless-netns.sh`, `deploy/macos/subrun-pf-redirect.sh`, `deploy/macos/SubrunTransparentProxyProvider.swift`, `deploy/qubes/proxyvm-redirect.sh`, `deploy/qubes/install-guest-ca.sh`, `.github/workflows/{ci,security,scorecard,release}.yml`.
2. **Network Proxies, Wire Protocols, Backends & Bridges:** `src/proxy/{mitm,transparent,sni,ca,router}.rs`, `src/protocol/{openai,anthropic,responses,gemini,reasoning_vault,sse}.rs`, `src/backend/{claude_cli,acp,gemini_cli,vscode_lm,pool}.rs`, `src/bridge/{xml,mcp}.rs`, `src/domain.rs`.
3. **Control Plane UI, Config, Unix/Stdio Bridges & VS Code Extension:** `src/ui/{mod.rs,app.js}`, `src/config.rs`, `src/launcher.rs`, `src/bridge_transport.rs`, `extensions/subrun-lm-bridge/{server.js,package.json}`.

---

## 2. Threat Model Verification Matrix (`TM-01` – `TM-05`)

| Threat ID | Domain | Key Remediations Implemented | Status | Verification Evidence |
| --- | --- | --- | --- | --- |
| **TM-01** | Container Isolation & Mount Escapes | Fail-closed Docker flag scanner (`src/container.rs`): blocks `--pid`/`--ipc`/`--uts`/`--userns`/`--cgroupns`/`--volumes-from`/`--device`/`--sysctl`/`--gpus`/`--runtime`, all `--cap-add`, unsafe `--security-opt`, `--add-host` for AI/`host.docker.internal`, unrecognized flags, and user `-e` proxy/CA/base-URL overrides. RFC-4180 CSV `--mount` parsing; `canonicalize()` symlink check; blocks `/etc`, `/proc`, `/sys`, `/dev`, `/var/run`, `/run`, `docker.sock`, `/root`, bare `/tmp`, `/home`, `/System/Volumes/Data/Users`, 16 protected API keys, 13 sensitive home subdirs. Sidecar drops UDP/443 (QUIC). `src/rootless.rs` injects `GOOGLE_API_KEY`. | **SECURED** | `tests/phase10_security_tests.rs::tm01_*`, `tests/container_tests.rs` |
| **TM-02** | Backend CLI Injection, Tool Spoofing & Cooldown Abuse | Strict `validate_tool_name` (`^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$`) enforced in all 4 wire parsers. `XmlToolCallParser` tracks fenced code blocks (` ``` ` / `~~~`) and inline backtick spans, and enforces `with_allowed_tools` fail-closed across `claude_cli`, `acp`, `gemini_cli`, `vscode_lm`. Leading-`-` prompt guard (`-- <prompt>`) in `claude_cli.rs`. `AcpConfig::copilot()` isolates `HOME` on all OSes; `AcpConfig::codex()` enforces `approval_policy="untrusted"` and `sandbox_mode="read-only"`; 15s `initialize`/`new_session` timeouts. `GeminiCliBackend` passes `--extensions ""` and `--allowed-mcp-server-names ""` with isolated `TempDir` cwd. `vscode_lm.rs` disables redirects, pins `localhost` -> `127.0.0.1`, caps upstream error bodies (4 KiB). `classify_rate_limit` ignores `InvalidRequest`/`SpawnFailed` and bare `"429"`/`"quota"` substrings. | **SECURED** | `tests/phase10_security_tests.rs::tm02_*`, `tests/bridge_tests.rs`, `tests/pool_tests.rs` |
| **TM-03** | Wire Protocol DoS, Proxy SSRF, CA Hygiene & CSRF | All 4 parsers cap messages/contents (`512`), tools (`256`), signatures (`MAX_SIGNATURE_BYTES`), and stop reflecting raw JSON in errors. `responses.rs` and `gemini.rs` use `BTreeMap` + `MAX_TOOL_CALLS_PER_TURN = 128`. `ResponseStateStore` caps messages (`256`), per-entry bytes (`2 MiB`), total bytes (`64 MiB`), and strips images on save. `ReasoningVault` salts handles with per-instance CSPRNG salt and caps signatures (`32`/response). `sse.rs` caps non-streaming buffer (`16 MiB`) and tool calls (`128`). `mitm.rs` bounds `CONNECT` head reads + 10s timeouts, rejects port `0`, restricts non-private passthrough to `443|8443`, enforces 256-connection semaphore, resilient accept backoff, and 15s HTTP/1 header timeout (`TokioTimer`). `transparent.rs` blocks full IANA non-global IPv4/IPv6 ranges, drops IP-literal SNI bypass, adds 256-connection semaphore. `sni.rs` rejects IP literals (RFC 6066 §3). `ca.rs` uses `BasicConstraints::Constrained(0)`, 7-day validity, and atomic `create_new`+`rename` writes. `router.rs` rejects CSRF simple content types (`415`), caps `normalize_json_event_stream` (`16 MiB`), and redacts secrets/paths from error responses. | **SECURED** | `tests/phase10_security_tests.rs::tm03_*`, `tests/sni_tests.rs`, `tests/proxy_integration.rs` |
| **TM-04** | Control Plane UI, Config, Unix/Stdio Bridges & VS Code Extension | `src/ui/mod.rs` & `app.js`: removed `?token=` query auth (Bearer header + `fetch()` SSE stream only); bootstrap token uses URL fragment `/#token=...` cleared before persistence; strict single loopback `Host` with numeric port, exact-port `Origin`, and `Sec-Fetch-Site: cross-site` rejection across all routes; CSP adds `form-action 'none'; object-src 'none'`; constant-time SHA-256 digest token comparison; `CONFIG_WRITE_LOCK` + concurrency semaphores on SSE (`16`) and ping (`4`); `probe_vscode_lm` validates loopback URL, disables redirects, pins `localhost` -> `127.0.0.1`; `esc()` escapes `'`. `src/config.rs` refuses symlinked parent dirs and avoids `chmod` on pre-existing dirs. `src/launcher.rs` unconditionally validates `vscode_lm_url`. `src/bridge/mcp.rs` enforces loopback `Host`, rejects `Origin` (`403`), and writes `mcp-config.json` via atomic `create_new` (`0600`). `src/bridge_transport.rs` rejects symlinked parent dirs, adds 256-connection semaphore + accept backoff, and scrubs sensitive env vars from `--exec` children. `extensions/subrun-lm-bridge` sets `"scope": "application"` + `untrustedWorkspaces.supported: false`, enforces loopback `Host` + cross-site `403`, top-level async error guard, `nosniff`/`no-store`, `__proto__` stripping, image caps (`8` × `8 MiB`), and safe 413 drain. | **SECURED** | `tests/phase10_security_tests.rs::tm04_*`, `tests/ui_control_plane_tests.rs`, `extensions/subrun-lm-bridge/test/server.test.mjs` |
| **TM-05** | Linux Rootless, macOS Tier 5, Qubes & CI Supply Chain | `deploy/linux/rootless-netns.sh` replaces `mktemp -u` race with `0700` `mktemp -d` + `0600` FIFO, restricts `10.0.2.2` to subrun ports, drops IPv4/IPv6 UDP/443 (QUIC), and drops caps via `setpriv` before exec. `deploy/macos/SubrunTransparentProxyProvider.swift` scopes rules to TCP/443, excludes loopback (`127.0.0.0/8`, `::1/128`), declines flows matching excluded `subrun` UID (`audit_token_to_euid`), and supports allowlisted AI IPs. `src/macos_tier5.rs` & `deploy/macos/subrun-pf-redirect.sh` drop IPv4/IPv6 UDP/443 (QUIC), default `--exclude-uid` to `${SUDO_UID:-$(id -u)}`, and warn if `/etc/pf.conf` lacks the anchor. `deploy/qubes/proxyvm-redirect.sh` tightens `--iface` regex (`^[A-Za-z][A-Za-z0-9_.-]*\+?$`), adds Qubes 4.2 `table ip qubes custom-input` integration, and drops UDP/443. `deploy/qubes/install-guest-ca.sh` rejects symlinks, stages in `0700` temp dir, validates single X.509 cert via `openssl x509`, and installs via `install -m 0644`. `.github/workflows/security.yml` extracts `.githooks/commit-msg` from PR base SHA and runs weekly; `scorecard.yml` uses `permissions: {}` + job-scoped permissions; `release.yml` adds `concurrency` and attests `checksums.txt`. | **SECURED** | `tests/phase10_security_tests.rs::tm05_*`, `shellcheck -S info`, `actionlint`, `swiftc -parse`, `pfctl -nvf -` |

---

## 3. GitHub CodeQL Alert Disposition (`#10`, `#12`, `#13`, `#15`, `#16`)

*Note: Open alerts `#1`–`#4` and `#11` are OpenSSF Scorecard informational notices. No GitHub alert has been dismissed automatically without explicit user approval.*

| Alert # | Severity | Rule | Location | Resolution / Evidence |
| --- | --- | --- | --- | --- |
| **#10** | High | `js/user-controlled-bypass` | `src/ui/app.js:234` | **Fixed in code.** Removed client-side `if (!token)` early-return bypass before `EventSource`; replaced with server-authenticated `startAuthenticatedSession()` (`GET /api/ui/state` Bearer validation) followed by header-authenticated `fetch("/api/ui/events")` SSE reader. Expected to auto-close on CodeQL scan of this PR. |
| **#15** | High | `rust/cleartext-logging` | `src/main.rs:387` | **Fixed in code.** Replaced raw `{exclude_uid}` interpolation in stderr remediation hint with `<SUBRUN_UID>` placeholder. Expected to auto-close on CodeQL scan of this PR. |
| **#12** | Critical | `rust/unsafe-deserialization` | `src/protocol/gemini.rs:74` | **Hardened in code; architectural false positive if still flagged.** `serde_json::from_slice::<Value>(body)` parses untrusted JSON API bodies (not memory-corrupting object deserialization; Rust is `zero unsafe`, Axum enforces a `2 MiB` body cap, `serde_json` enforces recursion depth `128`, and Phase 10 added `MAX_CONTENTS_PER_REQUEST = 512`, `MAX_TOOLS_PER_REQUEST = 256`, `MAX_TOOL_CALLS_PER_TURN = 128`, and strict `validate_tool_name`). Requires user confirmation before dismissing on GitHub if CodeQL still alerts on `serde_json::Value`. |
| **#13** | Critical | `rust/unsafe-deserialization` | `src/protocol/responses.rs:168` | **Hardened in code; architectural false positive if still flagged.** Same root cause as `#12` (`serde_json::from_slice` on bounded HTTP API body with Phase 10 message/tool/store/name caps). Requires user confirmation before dismissing if still flagged. |
| **#16** | Critical | `rust/unsafe-deserialization` | `src/protocol/openai.rs:58` | **Hardened in code; architectural false positive if still flagged.** Same root cause as `#12` (`serde_json::from_slice` on bounded HTTP API body with Phase 10 message/tool/name caps). Requires user confirmation before dismissing if still flagged. |

---

## 4. Verification Gate Results

- `cargo fmt --all -- --check`: **PASS**
- `! grep -rnE '\bunsafe\b' src/ tests/`: **PASS** (0 matches)
- `cargo clippy --all-targets -- -D warnings`: **PASS** (0 warnings)
- `cargo test`: **PASS** (`139` passed, `0` failed — includes `5` new `TM-01`–`TM-05` test suites in `tests/phase10_security_tests.rs`)
- `node --test extensions/subrun-lm-bridge/test/server.test.mjs`: **PASS** (`10` passed, `0` failed)
- `shellcheck -S info` (`.githooks/*`, `scripts/*.sh`, `deploy/qubes/*`, `deploy/linux/*`, `deploy/macos/*`): **PASS** (0 warnings)
- `actionlint` (`.github/workflows/*.yml`): **PASS** (0 errors)
- `swiftc -parse deploy/macos/SubrunTransparentProxyProvider.swift`: **PASS**
- `osv-scanner scan -r .`: **PASS** (`0` vulnerabilities across 192 packages)
- `./deploy/macos/subrun-pf-redirect.sh --dry-run --ipv6-mode drop`: **PASS** (`# pfctl syntax check: OK`)
- `./deploy/linux/rootless-netns.sh --dry-run -- echo hi`: **PASS**
