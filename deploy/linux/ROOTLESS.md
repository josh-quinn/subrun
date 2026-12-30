# Rootless Non-`CAP_NET_ADMIN` Linux Interception (`INTC-02`)

`subrun` supports intercepting AI API traffic from Linux processes and unprivileged containers **without granting `CAP_NET_ADMIN` to any Docker container or running as host `root`**.

## Option A: `subrun container --rootless` (Zero Sidecar, `--cap-drop=ALL`)

Runs the target container directly with `--cap-drop=ALL` and `--security-opt=no-new-privileges:true`, mounting only the ephemeral public CA certificates read-only and injecting `host.docker.internal` Tier 1 + Tier 2 proxy environment variables:

```bash
subrun container --rootless --backend claude -- \
  --rm kalilinux/kali-rolling:latest \
  curl -sS https://api.openai.com/v1/models
```

All container hardening invariants still apply fail-closed (rejects `--privileged`, `--network`/`--net`, `--env-file`, `--cap-add=NET_ADMIN|ALL`, real API keys, and host credential mounts).

## Option B: `deploy/linux/rootless-netns.sh` (Hardcoded Port-443 Binaries Without Host Root)

For static Linux binaries (Go/Rust) that ignore `HTTPS_PROXY` and `OPENAI_BASE_URL`, use an unprivileged Linux user+network namespace (`unshare -Urn`) paired with `slirp4netns`, or syscall-level `graftcp`:

1. Start `subrun serve` with transparent SNI listening:

   ```bash
   subrun serve --backend claude \
     --ca-dir /tmp/subrun-ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 127.0.0.1:8443
   ```

2. Dry-run preview (works on macOS or Linux):

   ```bash
   ./deploy/linux/rootless-netns.sh --dry-run \
     --engine slirp4netns \
     --transparent-port 8443 \
     --ca-bundle /tmp/subrun-ca/subrun-ca-bundle.pem \
     -- /path/to/hardcoded-binary
   ```

3. Run live on Linux (requires `unshare` + `slirp4netns` or `graftcp`; zero host `root` required):

   ```bash
   ./deploy/linux/rootless-netns.sh \
     --engine auto \
     --transparent-port 8443 \
     --ca-bundle /tmp/subrun-ca/subrun-ca-bundle.pem \
     -- /path/to/hardcoded-binary
   ```

### Security Properties

- Any `iptables` DNAT rule executes strictly inside the unprivileged `unshare -Urn` user namespace — never in the host network namespace or in a privileged Docker container.
- Only `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com` terminate TLS inside `subrun`; all other port-443 traffic passes through untouched with `is_blocked_passthrough_ip` SSRF guards active.
