# Qubes OS & Detonation VM Deployment Guide

These assets route AI API traffic from untrusted guests into a trusted `subrun serve` instance with zero real credentials on guests. Only the public `subrun-ca.pem` certificate crosses into guests.

> **Verification scope:** Bare-metal Xen Qubes execution is outside local macOS verification scope. Scripts and transports are verified using Linux containers (`kalilinux/kali-rolling:latest`, `nicolaka/netshoot:v0.14`) and real local `bridge-listen` / `bridge-stdio` process tunnels via `scripts/smoke_phase4.sh`.

## Topology A: Qubes `ProxyVM` (`sys-ai-proxy`) Transparent Redirect

Use this when untrusted AppVMs route through a dedicated `ProxyVM` running `subrun serve`.

1. On `sys-ai-proxy`, start `subrun serve` bound to the transparent port:

   ```bash
   subrun serve \
     --backend claude \
     --ca-dir /var/lib/subrun/ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 0.0.0.0:8443
   ```

   Linux `REDIRECT` on `vif+` rewrites the packet destination IP to the receiving `vif` interface address (for example `10.137.0.x`), not `127.0.0.1`. Binding `--transparent-bind` to `0.0.0.0:8443` (or the ProxyVM `vif` gateway IP `10.137.0.x:8443`) is required.

2. Apply the `nftables` (Qubes 4.2+ default) or `iptables` fallback rules on `sys-ai-proxy`:

   ```bash
   sudo ./deploy/qubes/proxyvm-redirect.sh --port 8443 --iface vif+
   ```

   Preview rules without modifying kernel tables via `--dry-run`, pick a backend via `--backend-mode nft|iptables`, control IPv6 port-443 blocking via `--ipv6-mode drop|ignore` (default `drop`), and remove rules via `--flush`. The ruleset redirects IPv4 `vif+` TCP port `443` to `:8443`, permits TCP `8443` only on `lo` and `vif+` (dropping other ingress), and drops guest IPv6 TCP port `443` bypass traffic by default (`table ip6 subrun_proxy_v6` / `ip6tables` `SUBRUN_PROXY_V6`).

3. Copy only the public `subrun-ca.pem` (never a bundle or private key) to each guest and install it:

   ```bash
   sudo ./deploy/qubes/install-guest-ca.sh /path/to/subrun-ca.pem
   ```

   `install-guest-ca.sh` refuses any file containing `PRIVATE KEY` markers, requires `-----BEGIN CERTIFICATE-----`, and supports Fedora/Qubes (`update-ca-trust`) and Debian/Kali/Ubuntu/Alpine (`update-ca-certificates`). Bare container images may need `ca-certificates` installed first.

## Topology B: Air-Gapped AppVM (`NetVM = none`) via `qrexec`

Use this when the untrusted AppVM has no IP network interface at all.

1. On trusted `sys-ai`, run `subrun serve --backend claude --ca-dir /var/lib/subrun/ca --bind 127.0.0.1:8787 --mitm-bind 127.0.0.1:8788` and install the single-purpose RPC endpoint:

   ```bash
   sudo install -m 0755 deploy/qubes/qubes-rpc/subrun.Proxy /etc/qubes-rpc/subrun.Proxy
   ```

2. In `dom0`, install the default-deny policy template:

   ```bash
   sudo install -m 0644 deploy/qubes/policy/30-subrun.policy /etc/qubes/policy.d/30-subrun.policy
   ```

   Keep `subrun.Proxy * @anyvm @anyvm deny` active as the fallback. Add one explicit allow line above it for each permitted AppVM:

   ```text
   subrun.Proxy * untrusted-dev sys-ai allow
   ```

3. Inside the air-gapped AppVM, bridge loopback TCP to `qrexec` with a bounded connection limit and install `subrun-ca.pem`:

   ```bash
   subrun bridge-listen \
     --bind 127.0.0.1:8788 \
     --max-connections 64 \
     --exec "qrexec-client-vm sys-ai subrun.Proxy"
   ```

   Point guest clients at `HTTPS_PROXY=http://127.0.0.1:8788` with dummy API keys (`sk-subrun-local`).

## Topology C: Lima / QEMU / OrbStack Unix-Socket Bridge

Use this when host and guest share a Unix domain socket instead of exposing TCP.

1. On the trusted host, place the socket inside a `0o700` parent directory to avoid any umask race between `bind` and `chmod`, and run:

   ```bash
   mkdir -m 0700 -p /tmp/subrun-sock
   subrun serve \
     --backend claude \
     --unix-bind /tmp/subrun-sock/subrun.sock \
     --unix-mode 0600 \
     --unix-target mitm
   ```

2. Forward a local listener inside the guest to the shared socket:

   ```bash
   subrun bridge-listen \
     --bind 127.0.0.1:8788 \
     --unix-connect /tmp/subrun-sock/subrun.sock
   ```

   For stdio-only hypervisor tunnels, run `subrun bridge-stdio --connect /tmp/subrun-sock/subrun.sock` instead.

## Troubleshooting TLS Pinning & Static `rustls-tls-webpki-roots`

If a guest binary ignores the system CA store, pins certificates, or compiles static `rustls-tls-webpki-roots`, check `subrun serve` stderr for `WARN` lines mentioning the allowlisted host and inspect `GET http://127.0.0.1:8787/healthz` under `tls_diagnostics`:

- `unknown_ca` / `certificate_unknown` / `bad_certificate`: guest rejected the ephemeral leaf certificate. Confirm `subrun-ca.pem` is installed via `install-guest-ca.sh`, use Tier 1 `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` where supported, or note that pinned/`webpki-roots` binaries cannot accept an ephemeral MITM CA.
- `handshake_eof`: guest closed the TLS connection before sending an alert (common immediately after rejecting an untrusted CA). Check the same remediation steps above.

`tls_diagnostics` stores metadata only (host, timestamp, category, alert detail, count, and remediation hint) and never records API keys, headers, bodies, or private keys.
