---
phase: 04-qubes-os-proxyvm-detonation-vm-boundary
plan: 03
type: summary
wave: 3
branch: phase-4/wave-3
base_commit: 7686785
commits:
  - 598149a
  - 7aecd6f
requirements:
  - QUBE-01
status: complete
---

# Plan 04-03 Summary — Qubes OS `ProxyVM` Deployment Kit & Live Phase 4 Smoke Verification

## Objective
Ship the fail-closed `deploy/qubes/` deployment kit (`QUBE-01`, `R3`, `D-03`) and add and run live `scripts/smoke_phase4.sh` (`R4`, `D-04`) across macOS, live `claude`, OrbStack `kalilinux/kali-rolling:latest`, and `nicolaka/netshoot:v0.14` to verify `QUBE-01`, `QUBE-02`, and `QUBE-03` end-to-end.

## Commits on `phase-4/wave-3`
- `598149a` — `feat(qubes): add fail-closed ProxyVM, qrexec, CA installer, and runbook`
- `7aecd6f` — `test(smoke): add live Phase 4 Qubes, bridge, and diagnostics smoke script`
- Summary commit follows this file.

## Artifacts Created
- `deploy/qubes/proxyvm-redirect.sh` (executable): idempotent `nftables` (default) and `iptables` fallback script for `vif+` port-443 redirection and ingress restriction (`lo` + guest iface only, drop others on listener port), supporting `--port`, `--iface`, `--backend-mode auto|nft|iptables`, `--dry-run`, `--flush`, and `--help`. Validates `--port` (`1..=65535`, no leading zero) and `--iface` (`^[A-Za-z0-9_.+-]+$`), requires root only in live mode, emits pure `nft -f -`-compatible output under `--dry-run`, and converts trailing `+` to `*` only when `iface` ends in `+` (`eth+` -> `eth*`, `a+b` -> `a+b`).
- `deploy/qubes/qubes-rpc/subrun.Proxy` (executable): single-purpose POSIX `sh` endpoint running `exec /usr/local/bin/subrun bridge-stdio --connect 127.0.0.1:8788` with zero shell expansion of untrusted arguments or `QREXEC_*` env vars.
- `deploy/qubes/policy/30-subrun.policy`: default-deny Qubes qrexec v2 policy (`subrun.Proxy * @anyvm @anyvm deny` active) with commented operator allow example and `/etc/qubes/policy.d/30-subrun.policy` header guidance.
- `deploy/qubes/install-guest-ca.sh` (executable): multi-distro public CA installer supporting Fedora/Qubes (`update-ca-trust`) and Debian/Kali/Ubuntu/Alpine (`update-ca-certificates`). Rejects missing/directory/empty inputs, rejects any file matching `PRIVATE KEY` case-insensitively before writing anything, requires `-----BEGIN CERTIFICATE-----`, and requires root before updating trust stores.
- `deploy/qubes/QUBES.md`: operator runbook covering Topology A (`ProxyVM` `REDIRECT` destination-IP note and `--transparent-bind 0.0.0.0:8443`), Topology B (`NetVM = none` `qrexec` + `bridge-listen`), Topology C (Lima/QEMU/OrbStack `--unix-bind` in a `0o700` parent directory), TLS pinning / `rustls-tls-webpki-roots` troubleshooting via `WARN` logs and `/healthz` `tls_diagnostics`, and explicit bare-metal Xen verification scope note.
- `scripts/smoke_phase4.sh` (executable): end-to-end Phase 4 smoke harness running quality gates, shell syntax checks, live `subrun serve` (`--unix-bind` `0o600`, public-only `subrun-ca.pem`), Check A (`bridge-listen` <-> `bridge-stdio` <-> live `claude` streaming TLS MITM + reap), Check B (`--unix-bind` <-> `--unix-connect` <-> live `claude` streaming TLS MITM), Check C (untrusting TLS client `/healthz` `tls_diagnostics` + ANSI-stripped `WARN` log + no secret leaks), Check D (Kali negative `PRIVATE KEY` refusal + positive `curl` and `python3` trust without `SSL_CERT_FILE`/`CURL_CA_BUNDLE`), Check E (`netshoot` `auto`/`nft`/`iptables` `--dry-run`, `--flush`, `nft -c -f -`, wildcard rules, negative arg checks), and strict teardown leak checks.

## Verification Results
- `cargo test`: **107 passed; 0 failed** (lib: 13, bin: 0, `bridge_tests`: 18, `bridge_transport_tests`: 6, `container_tests`: 5, `core_tests`: 22, `diagnostics_tests`: 4, `hooks_tests`: 5, `pool_tests`: 8, `proxy_integration`: 9, `session_tests`: 10, `sni_tests`: 5, `vscode_lm_contract`: 2, doc-tests: 0).
- `cargo clippy --all-targets -- -D warnings`: exit 0, 0 warnings.
- `cargo build`: exit 0.
- `node --test --test-timeout=15000 extensions/subrun-lm-bridge/test/server.test.mjs && test ! -e extensions/subrun-lm-bridge/node_modules`: **6 passed; 0 failed** (139 ms).
- `bash -n deploy/qubes/proxyvm-redirect.sh deploy/qubes/install-guest-ca.sh scripts/smoke_phase4.sh && sh -n deploy/qubes/qubes-rpc/subrun.Proxy`: exit 0.
- `./scripts/smoke_phase4.sh claude`: exit 0, `passed_checks=11`, `leaked_containers=0`, `leaked_sockets=0`:
  - Check A (`QUBE-02` stdio/qrexec): `stream_mitm status=200 chunks=3 done=true reply='OK_STDIO'`, `lingering_bridge_stdio=0` (2s).
  - Check B (`QUBE-02` Unix socket): `stream_mitm status=200 chunks=3 done=true reply='OK_UNIX'` (2s).
  - Check C (`QUBE-03` diagnostics): `untrusted_client_rejected=true err=SSLCertVerificationError`, `healthz_diag total=1 host=api.anthropic.com category=unknown_ca`, `WARN` line referencing `api.anthropic.com` and `subrun-ca.pem` (0s).
  - Check D (`QUBE-01` Kali CA installer): `kali_negative_private_key_refused=true`, `kali_curl_trust_no_env=ok`, `kali_python3_trust_no_env=ok` (106s).
  - Check E (`QUBE-01` netshoot `proxyvm-redirect.sh`): `netshoot_auto_nft_syntax=ok`, `netshoot_nft_apply_syntax=ok`, `netshoot_nft_flush_syntax=ok`, `netshoot_iptables_apply_dry_run=ok`, `netshoot_iptables_flush_dry_run=ok`, `netshoot_iface_wildcard_rules=ok` (`eth+` -> `eth*`, `a+b` -> `a+b`), `netshoot_negative_validation=ok` (0s).
- Post-smoke leak audit: `docker ps -a --filter 'name=subrun-'` empty, zero lingering `subrun (serve|bridge-stdio|bridge-listen)` processes, zero leftover `subrun.sock` files under `/var/folders` or `/tmp`.
- `git diff --exit-code Cargo.toml`: exit 0 (zero new Cargo dependencies).
- `! grep -rn 'unsafe ' src/`: exit 0 (zero `unsafe`).

## Findings & Fixes During Live Smoke
- **OrbStack pre-seeded Kali trust file (fixed in `scripts/smoke_phase4.sh`)**: `/usr/local/share/ca-certificates/` inside `kalilinux/kali-rolling:latest` on OrbStack contains `orbstack-root.crt` before `install-guest-ca.sh` runs. Check D now snapshots directory entries before/after invocation and asserts no files were added and neither `subrun-ca.crt` nor `subrun-ca.pem` exists.
- **`nft -c -f -` requires netlink cache access in `netshoot` (fixed in `scripts/smoke_phase4.sh`)**: running `nft -c -f -` without `--cap-add NET_ADMIN` failed with `Operation not permitted`. Check E now passes `--cap-add NET_ADMIN` solely to the ephemeral `nicolaka/netshoot:v0.14` container while invoking `proxyvm-redirect.sh` strictly with `--dry-run`.
- **Pre-existing flake observed once (no production code changed)**: the first `smoke_phase4.sh` invocation hung once inside `node --test extensions/subrun-lm-bridge/test/server.test.mjs` after test 4; standalone re-run (154 ms) and both subsequent `smoke_phase4.sh` runs (142 ms, 139 ms) passed cleanly. Added `--test-timeout=15000` in `scripts/smoke_phase4.sh` so future hangs fail loudly.
- **No Rust bugs uncovered**: no changes to `src/` or `tests/` were needed, and all 107 existing Rust tests remained green.
- **Worktree isolation**: all edits and commits ran strictly in `/Users/joshquinn/development/repos/.subrun-p4-w3` on branch `phase-4/wave-3` (`main` untouched, not merged).
