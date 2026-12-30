# Rootless Linux interception (no `CAP_NET_ADMIN` or host `root`)

This guide shows how to intercept AI API traffic from Linux containers and compiled Linux binaries without granting `CAP_NET_ADMIN` to a Docker container and without running as `root` on the host.

## Option A: `subrun container --rootless`

Use this option when the tools inside your container honor `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`, or `HTTPS_PROXY`.

`subrun container --rootless` runs the target container directly with `--cap-drop=ALL` and `--security-opt=no-new-privileges:true`, skips the `NET_ADMIN` sidecar, mounts only the ephemeral public CA certificates read-only, and injects `host.docker.internal` Tier 1 and Tier 2 proxy environment variables:

```bash
subrun container --rootless --backend claude -- \
  --rm kalilinux/kali-rolling:latest \
  curl -sS https://api.openai.com/v1/models
```

All container security checks remain active fail-closed (blocking host-escape flags, user `-e` proxy/CA/API-key overrides, and host or credential bind mounts after symlink canonicalization).

## Option B: `deploy/linux/rootless-netns.sh` for hardcoded port-443 binaries

Some static Linux binaries (such as Go or Rust tools) ignore `HTTPS_PROXY` and base URL variables and connect directly to TCP port `443`.

`deploy/linux/rootless-netns.sh` wraps the binary inside an unprivileged Linux user and network namespace (`unshare -Urn`) paired with `slirp4netns` (a user-space virtual network interface that maps the host loopback to `10.0.2.2`), or syscall-level `graftcp`. Neither requires host `root`.

1. Start `subrun serve` with `--transparent-bind` and a CA directory:

   ```bash
   subrun serve --backend claude \
     --ca-dir /tmp/subrun-ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 127.0.0.1:8443
   ```

2. Preview the exact namespace commands without running them (works on macOS or Linux):

   ```bash
   ./deploy/linux/rootless-netns.sh --dry-run \
     --engine slirp4netns \
     --mitm-port 8788 \
     --transparent-port 8443 \
     --ca-bundle /tmp/subrun-ca/subrun-ca-bundle.pem \
     -- /path/to/hardcoded-binary
   ```

3. Run the binary live on Linux (requires `unshare` and `slirp4netns`, or `graftcp`):

   ```bash
   ./deploy/linux/rootless-netns.sh \
     --engine auto \
     --mitm-port 8788 \
     --transparent-port 8443 \
     --ca-bundle /tmp/subrun-ca/subrun-ca-bundle.pem \
     -- /path/to/hardcoded-binary
   ```

## Security properties of `rootless-netns.sh`

- **Namespace-local firewall only.** All `iptables` and `ip6tables` rules execute inside the unprivileged `unshare -Urn` namespace, never in the host network namespace.
- **Scoped host access (`10.0.2.2`).** Inside the namespace, traffic to `10.0.2.2` is allowed only on `--mitm-port` and `--transparent-port`; all other host-loopback ports are rejected.
- **QUIC and IPv6 bypass blocked.** Outbound IPv4 UDP port `443`, IPv6 TCP port `443`, and IPv6 UDP port `443` are dropped so clients cannot bypass interception over HTTP/3 or IPv6.
- **Private FIFO and capability drop.** The readiness FIFO is created inside a `0700` `mktemp -d` directory (`0600` FIFO), and `setpriv --bounding-set -all --no-new-privs --inh-caps -all --ambient-caps -all` drops namespace capabilities before executing the target binary when `setpriv` is installed.
- **Allowlisted TLS only.** `subrun` terminates TLS only for `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com`; all other port-443 traffic passes through untouched with non-global IP SSRF guards active.
