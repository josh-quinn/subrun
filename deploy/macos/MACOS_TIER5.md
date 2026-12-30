# Native macOS Tier 5 transparent interception

Use macOS Tier 5 when a compiled macOS binary runs directly on your Mac (outside Docker) and ignores `HTTPS_PROXY`, `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, and `GOOGLE_GEMINI_BASE_URL`.

> **Trust store requirement.** Transparent redirection sends TCP port `443` packets to `subrun serve --transparent-bind 127.0.0.1:8443`, where `subrun` terminates TLS strictly for `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com`. The target binary must still trust `subrun`'s ephemeral public CA (via `SSL_CERT_FILE` or temporary macOS Keychain trust). Binaries that hardcode leaf or SPKI pins fail closed and appear in `/healthz` and the Control Plane **TLS Diagnostics** view.

## Mode A: Scoped `pf` anchor (works immediately on any macOS)

macOS includes a kernel packet filter called `pf`. A `pf` **anchor** is an isolated sub-ruleset that you can load and flush cleanly without rewriting the rest of `/etc/pf.conf`.

`subrun` scopes its anchor (`com.subrun.transparent`) strictly to the resolved public IP addresses of the 3 allowlisted AI API hosts (never wildcard port `443`), drops IPv4 and IPv6 UDP port `443` (QUIC) to prevent HTTP/3 bypass, and excludes the UID running `subrun serve` (`user != <exclude_uid>`) so `subrun`'s own outbound requests never loop back into itself.

### One-time `/etc/pf.conf` anchor registration

Verify that `/etc/pf.conf` loads the `com.subrun.transparent` anchor (both `rdr-anchor` and `anchor`). If these two lines are missing, add them to `/etc/pf.conf` and reload with `sudo pfctl -f /etc/pf.conf`:

```text
rdr-anchor "com.subrun.transparent"
anchor "com.subrun.transparent"
```

`deploy/macos/subrun-pf-redirect.sh` checks `/etc/pf.conf` on live load and prints a warning if the anchor is not referenced.

### Load and flush the anchor

1. Start `subrun serve` with `--transparent-bind`:

   ```bash
   subrun serve --backend claude \
     --ca-dir /tmp/subrun-ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 127.0.0.1:8443
   ```

2. Preview and syntax-check the generated `pf` rules without `sudo`:

   ```bash
   ./deploy/macos/subrun-pf-redirect.sh --port 8443 --exclude-uid "$(id -u)" --dry-run
   # Or render directly from the subrun CLI:
   subrun macos-pf --port 8443 --exclude-uid "$(id -u)" --dry-run
   ```

3. Load the anchor with `sudo` (`--exclude-uid` defaults to `${SUDO_UID:-$(id -u)}` so running under `sudo` excludes your normal macOS user rather than `root`):

   ```bash
   sudo ./deploy/macos/subrun-pf-redirect.sh --port 8443
   ```

4. Flush the anchor cleanly when finished:

   ```bash
   sudo ./deploy/macos/subrun-pf-redirect.sh --flush
   ```

> **Loop prevention.** Because `pf` filters by `user != <exclude_uid>`, run `subrun serve` under one macOS user (such as your normal user or a dedicated `_subrun` user) and run the target binary under a different UID. If you prefer single-user operation without a second UID, run the binary inside `subrun container`.

## Mode B: Apple `NETransparentProxyProvider` System Extension

`deploy/macos/SubrunTransparentProxyProvider.swift` implements Apple's `NETransparentProxyProvider` API for signed macOS deployments.

Key controls in `SubrunTransparentProxyProvider.swift`:

- Scopes `includedNetworkRules` strictly to outbound TCP port `443` (`0.0.0.0:443` and `[::]:443`) and excludes loopback (`127.0.0.0/8`, `::1/128`).
- Inspects `flow.metaData.sourceAppAuditToken` via `audit_token_to_euid` and declines flows originating from the configured `excludedUid` (preventing self-interception loops).
- Matches exact allowlisted AI hostnames (and optional `allowlistedIps`) and returns `false` for all other hosts so macOS routes non-AI traffic directly.

### Apple signing prerequisites

With macOS System Integrity Protection (SIP) enabled, running `NETransparentProxyProvider` live requires:

1. An active paid Apple Developer Program account (`Developer ID Application` certificate).
2. A macOS host `.app` bundle embedding the `.systemextension` with restricted entitlements:
   - `com.apple.developer.networking.networkextension`: `["app-proxy-provider-systemextension"]`
   - `com.apple.developer.system-extension.install`: `true`
3. Apple notarization (`xcrun notarytool`) and user approval in **System Settings -> Privacy & Security -> Network Extensions**.

In CI and unsigned builds, `SubrunTransparentProxyProvider.swift` is syntax-verified with `swiftc -parse`, while `src/macos_tier5.rs` and `deploy/macos/subrun-pf-redirect.sh` are verified against `/sbin/pfctl -nvf -` and automated tests in `tests/phase8_interception_tests.rs` and `tests/phase10_security_tests.rs`.
