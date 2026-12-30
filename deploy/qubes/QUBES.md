# Qubes OS and detonation VM deployment guide

This guide explains how to route AI API traffic from untrusted VMs into a trusted `subrun serve` instance with zero real credentials on guests. Only the public `subrun-ca.pem` certificate crosses into guests.

> **Verification scope.** Bare-metal Xen Qubes execution is outside local macOS verification scope. Firewall scripts, CA validation, and `bridge-listen` / `bridge-stdio` transports are tested on Linux containers (`kalilinux/kali-rolling:latest`, `nicolaka/netshoot:v0.14`) and local process tunnels via `scripts/smoke_phase4.sh` and `tests/phase10_security_tests.rs`.

## Topology A: Qubes `ProxyVM` (`sys-ai-proxy`) transparent redirect

Use this topology when untrusted AppVMs route their network traffic through a dedicated Qubes `ProxyVM` running `subrun serve`.

1. On `sys-ai-proxy`, start `subrun serve` with `--transparent-bind` listening on `0.0.0.0:8443` (or the ProxyVM `vif` gateway IP `10.137.0.x:8443`):

   ```bash
   subrun serve \
     --backend claude \
     --ca-dir /var/lib/subrun/ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 0.0.0.0:8443
   ```

   Linux `REDIRECT` on `vif+` rewrites the destination IP to the receiving `vif` interface address rather than `127.0.0.1`, so `--transparent-bind` cannot bind only to `127.0.0.1`.

2. Apply the `nftables` (Qubes 4.2+ default) or `iptables` firewall rules on `sys-ai-proxy`:

   ```bash
   sudo ./deploy/qubes/proxyvm-redirect.sh --port 8443 --iface vif+
   ```

   Useful options:
   - `--dry-run`: print rules without modifying kernel tables.
   - `--backend-mode nft|iptables`: select firewall backend (default `auto`, prefers `nft`).
   - `--ipv6-mode drop|ignore`: drop guest IPv6 TCP/443 and UDP/443 bypass traffic (default `drop`).
   - `--flush`: remove all `subrun` redirect, filter, and Qubes `custom-input` rules cleanly.

   Security behavior: validates `--iface` against `^[A-Za-z][A-Za-z0-9_.-]*\+?$` (no leading `-` or bare `+`), restricts TCP port `8443` ingress to `lo` and `vif+`, adds a tagged `subrun-proxy` accept rule to Qubes 4.2 `table ip qubes custom-input` when present, and drops IPv4/IPv6 UDP port `443` (QUIC) to prevent HTTP/3 bypass.

3. Copy only the public `subrun-ca.pem` file (never a private key) into each guest and install it:

   ```bash
   sudo ./deploy/qubes/install-guest-ca.sh /path/to/subrun-ca.pem
   ```

   `install-guest-ca.sh` refuses symlinks and directories, stages the file inside a `0700` temporary directory to avoid TOCTOU races, rejects any file containing `PRIVATE KEY` markers, requires exactly one valid X.509 `BEGIN CERTIFICATE` block (verified with `openssl x509` when installed), and installs it with `install -m 0644` for Fedora/Qubes (`update-ca-trust`) or Debian/Kali/Ubuntu/Alpine (`update-ca-certificates`).

## Topology B: Air-gapped AppVM (`NetVM = none`) over `qrexec`

`qrexec` is Qubes OS's inter-VM command bridge. It lets an air-gapped guest with no network interface open a controlled stdin/stdout stream to a named service in a trusted VM (`sys-ai`).

1. On trusted `sys-ai`, run `subrun serve` on loopback (`127.0.0.1:8787` / `:8788`) and install the single-purpose RPC handler:

   ```bash
   sudo install -m 0755 deploy/qubes/qubes-rpc/subrun.Proxy /etc/qubes-rpc/subrun.Proxy
   ```

2. In `dom0`, install the default-deny policy template:

   ```bash
   sudo install -m 0644 deploy/qubes/policy/30-subrun.policy /etc/qubes/policy.d/30-subrun.policy
   ```

   Keep `subrun.Proxy * @anyvm @anyvm deny` as the final rule. Add one explicit allow line above it for each permitted AppVM:

   ```text
   subrun.Proxy * untrusted-dev sys-ai allow
   ```

3. Inside the air-gapped AppVM, forward local TCP port `8788` through `qrexec` (bounded to `64` concurrent connections by default) and install `subrun-ca.pem`:

   ```bash
   subrun bridge-listen \
     --bind 127.0.0.1:8788 \
     --max-connections 64 \
     --exec "qrexec-client-vm sys-ai subrun.Proxy"
   ```

   Point guest clients at `HTTPS_PROXY=http://127.0.0.1:8788` with dummy API keys (`sk-subrun-local`).

## Topology C: Lima, QEMU, or OrbStack Unix-socket bridge

Use this topology when host and guest share a Unix domain socket instead of exposing host TCP ports.

1. On the trusted host, create a `0700` parent directory (prevents any umask window between `bind` and `chmod`, and `--unix-bind` refuses symlinked parent directories) and start `subrun serve`:

   ```bash
   mkdir -m 0700 -p /tmp/subrun-sock
   subrun serve \
     --backend claude \
     --unix-bind /tmp/subrun-sock/subrun.sock \
     --unix-mode 0600 \
     --unix-target mitm
   ```

2. Inside the guest, expose the shared socket on local TCP port `8788`:

   ```bash
   subrun bridge-listen \
     --bind 127.0.0.1:8788 \
     --unix-connect /tmp/subrun-sock/subrun.sock
   ```

   For stdio-only hypervisor tunnels, run `subrun bridge-stdio --connect /tmp/subrun-sock/subrun.sock` instead.

## Troubleshooting TLS pinning and static `webpki-roots`

If a guest binary ignores the system CA store, pins certificates, or embeds static `rustls-tls-webpki-roots`, check `subrun serve` stderr or `GET http://127.0.0.1:8787/healthz` under `tls_diagnostics` (or the Control Plane **TLS Diagnostics** view):

- `unknown_ca`, `certificate_unknown`, or `bad_certificate`: guest rejected the ephemeral leaf certificate. Confirm `subrun-ca.pem` is installed via `install-guest-ca.sh`, use Tier 1 `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` where supported, or note that certificate-pinned and static `webpki-roots` binaries cannot trust an ephemeral MITM CA.
- `handshake_eof`: guest closed the TLS connection before sending an alert (common immediately after rejecting an untrusted CA). Apply the same checks above.
