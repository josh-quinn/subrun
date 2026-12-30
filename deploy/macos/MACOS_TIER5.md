# Native macOS Tier 5 Transparent Interception (`INTC-01`)

macOS Tier 5 intercepts stubborn native macOS binaries (e.g., compiled Go/Rust tools running directly on macOS outside Docker) that ignore `HTTPS_PROXY`, `OPENAI_BASE_URL`, and `ANTHROPIC_BASE_URL`.

> **Trust store note:** Transparent redirection redirects TCP/443 packets into `subrun serve --transparent-bind 127.0.0.1:8443`, where `subrun` terminates TLS strictly for `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com`. The target binary still must trust `subrun`'s ephemeral public CA (via `SSL_CERT_FILE` or temporary macOS Keychain trust). Binaries with hardcoded leaf/SPKI certificate pinning will fail closed and surface in `/healthz` + the Phase 5 UI TLS Diagnostics panel.

## Mode A: Scoped `pf` Anchor (Available Immediately on Any macOS)

Uses macOS's built-in `pf` packet filter inside a dedicated anchor (`com.subrun.transparent`) scoped **only** to resolved public IPs of the 3 allowlisted AI API hosts — never wildcard port-443 hijacking — and excludes `subrun`'s own UID (`user != <uid>`) so proxy egress never loops.

1. Start `subrun serve` as a dedicated user (or note your UID for loop exclusion when running targets under a separate user):

   ```bash
   subrun serve --backend claude \
     --ca-dir /tmp/subrun-ca \
     --bind 127.0.0.1:8787 \
     --mitm-bind 127.0.0.1:8788 \
     --transparent-bind 127.0.0.1:8443
   ```

2. Preview and syntax-validate the generated `pf` anchor rules (no `sudo` required):

   ```bash
   subrun macos-pf --port 8443 --exclude-uid "$(id -u)" --dry-run
   # Or via the shell helper (also validates syntax with /sbin/pfctl -nvf -):
   ./deploy/macos/subrun-pf-redirect.sh --port 8443 --exclude-uid "$(id -u)" --dry-run
   ```

3. Load the anchor (requires `sudo` on macOS):

   ```bash
   sudo ./deploy/macos/subrun-pf-redirect.sh --port 8443 --exclude-uid "$(id -u)"
   ```

4. Flush cleanly when done:

   ```bash
   sudo ./deploy/macos/subrun-pf-redirect.sh --flush
   ```

> **Loop-prevention note:** macOS `pf` matches `user != <exclude_uid>`. Run `subrun serve` under one macOS user (e.g., `_subrun` or your normal user) and the target binary under a different UID, OR run untrusted binaries in `subrun container` where container netns separation prevents self-redirection without a second macOS user.

## Mode B: Apple `NETransparentProxyProvider` System Extension (Production macOS Enterprise/Signed Path)

`deploy/macos/SubrunTransparentProxyProvider.swift` provides the native Apple `NetworkExtension` System Extension implementation that matches outbound TCP/443 flows by exact SNI/hostname (`api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`) and returns `false` for all other hosts so macOS routes non-AI traffic directly without `pf` IP table refreshes.

### Apple Codesigning & Entitlement Prerequisites (Honest Verification Boundary)

Running `NETransparentProxyProvider` live on macOS with SIP enabled **cannot** be done with ad-hoc signing; it requires:

1. An active paid **Apple Developer Program** membership (`Developer ID Application` signing certificate).
2. A macOS host `.app` bundle embedding the `.systemextension` with the restricted entitlement:
   - `com.apple.developer.networking.networkextension`: `["app-proxy-provider-systemextension"]`
   - `com.apple.developer.system-extension.install`: `true`
3. Apple notarization (`xcrun notarytool`) and explicit user approval in **System Settings → Privacy & Security → Network Extensions**.

In CI and unsigned developer builds, `SubrunTransparentProxyProvider.swift` is syntax-verified (`swiftc -parse`), while the Rust `pf` rule generator (`src/macos_tier5.rs`) and `subrun-pf-redirect.sh` are syntax-verified against `/sbin/pfctl -nvf -` and unit/integration tested in `tests/phase8_interception_tests.rs`.
