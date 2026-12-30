# How subrun works

This guide explains the mental model behind `subrun`: where credentials live, how the five interception tiers differ, how tool calling works safely, and how requests move from a client tool to a local subscription.

For copy-paste setup steps, see [Getting started](GETTING-STARTED.md) or the [Operator runbook](RUNBOOK.md). For exact flags and defaults, see [Configuration reference](CONFIGURATION.md).

## Two trust zones

`subrun` divides everything into two zones with a strict boundary between them:

1. **Untrusted target zone.** This is the AI tool, script, desktop app, Docker container, or guest virtual machine (VM) that you want to run. It might be buggy, prompt-injected, or actively hostile. It never receives a real API key, OAuth token, or access to your host credential folders. It receives only the dummy string `sk-subrun-local` and a local proxy address.
2. **Trusted host zone.** This is the `subrun` process and the official subscription CLIs (`claude`, `copilot`, `agy`, `codex-acp`, `gemini`) or VS Code extension installed on your host machine. Your real subscription logins stay here.

Every interception tier, container rule, and VM bridge exists to keep data flowing across this boundary without letting credentials leak into the untrusted side.

## Plain-English glossary of terms used in subrun

- **HTTP facade (Tier 1).** A local HTTP server (default `127.0.0.1:8787`) that accepts OpenAI, Anthropic, and Gemini API requests directly when a tool respects `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, or `GOOGLE_GEMINI_BASE_URL`.
- **HTTPS `CONNECT` proxy (Tier 2).** A standard proxy protocol (`HTTPS_PROXY`) where a client asks the proxy to open a tunnel to a domain name such as `api.openai.com:443`. `subrun` intercepts only the 3 allowlisted AI domains and tunnels all other domains untouched without decrypting them.
- **Ephemeral Root CA.** A temporary certificate authority generated in memory each time `subrun` starts. Its private key never touches disk. Only its public certificate (`subrun-ca.pem`) is shared with target tools so they trust `subrun` for the 3 allowlisted AI domains.
- **TLS SNI (Server Name Indication).** The plaintext hostname a client sends in the first packet (the `ClientHello`) of an HTTPS connection before encryption starts. Transparent listeners inspect this hostname to decide whether to intercept an AI domain or pass the connection straight through to the internet.
- **SPKI pin (Subject Public Key Info hash).** A SHA-256 fingerprint of a certificate's public key. Chromium and Electron apps accept `--ignore-certificate-errors-spki-list=<hash>` so they trust `subrun`'s temporary certificate without modifying system trust stores.
- **ACP (Agent Client Protocol).** A JSON-RPC 2.0 protocol over standard input and output used by `copilot --acp`, `agy acp`, and `codex-acp` for structured, multi-turn sessions.
- **MCP (Model Context Protocol).** A JSON-RPC protocol for exposing tools to an AI backend. `subrun` runs a short-lived local MCP server (`subrun_tools`) so a backend can request a client's tool call without executing anything on your host.
- **User and network namespace (`unshare -Urn`).** A Linux kernel feature that lets an unprivileged user create an isolated virtual network stack without `root` privileges.
- **`pf` anchor (macOS Packet Filter).** A named, isolated group of firewall rules in macOS's built-in `pf` firewall that can be loaded and flushed cleanly without disturbing the rest of `/etc/pf.conf`.
- **`qrexec` (Qubes OS).** Qubes's inter-VM RPC mechanism that pipes standard input and output between two VMs even when the source VM has no network interface (`NetVM = none`).

## The five interception tiers and when to pick each

Different tools ignore different proxy settings. `subrun` layers five tiers so you only reach for the heavier mechanism when a tool refuses the lighter one.

| Tier | How traffic reaches subrun | Pick this tier when |
| --- | --- | --- |
| **Tier 1 (Base URL env)** | `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL` | The tool respects custom base URLs. No TLS interception is needed. |
| **Tier 2 (Selective HTTPS MITM)** | `HTTPS_PROXY` + `SSL_CERT_FILE` / `NODE_EXTRA_CA_CERTS` / `REQUESTS_CA_BUNDLE` | The tool hardcodes `https://api.openai.com` or `https://api.anthropic.com` but obeys proxy environment variables. |
| **Tier 3 (Runtime hooks and Electron)** | `NODE_OPTIONS` preload (`undici`), Python `sitecustomize.py`, or `--electron` SPKI pin | Node.js `fetch`, Python `requests`/`httpx`, or an Electron app ignores env proxy vars or bundles its own root certificates. |
| **Tier 4 (Transparent SNI for containers, rootless Linux, and VMs)** | `subrun container` (`NET_ADMIN` sidecar or `--rootless`), `deploy/linux/rootless-netns.sh`, Qubes `ProxyVM`, `qrexec`, or `--unix-bind` | You are running untrusted code inside Docker, OrbStack, Kali, rootless Linux, or an isolated VM. |
| **Tier 5 (Native macOS transparent redirect)** | `subrun macos-pf` (`pf` anchor) or `SubrunTransparentProxyProvider.swift` (`NetworkExtension`) | A compiled macOS binary runs directly on your Mac outside Docker and ignores all proxy environment variables. |

In all tiers, `subrun` terminates TLS only for `api.openai.com`, `api.anthropic.com`, and `generativelanguage.googleapis.com`. Non-AI traffic tunnels untouched, and passthrough blocks private, loopback, link-local, carrier-grade NAT, and non-global IP ranges by default so an untrusted target cannot pivot to local host services.

## From client request to backend response

Every intercepted request passes through the same pipeline:

1. **Wire protocol parsing.** `subrun` accepts four API shapes on its local HTTP router:
   - OpenAI Chat Completions (`POST /v1/chat/completions`, `/openai/v1/chat/completions`)
   - OpenAI Responses (`POST /v1/responses`, `/openai/v1/responses`) with bounded in-memory `previous_response_id` state
   - Anthropic Messages (`POST /v1/messages`, `/anthropic/v1/messages`)
   - Google Gemini (`POST /v1beta/models/{model}:generateContent` and `:streamGenerateContent`)
2. **Canonical internal representation.** Each parser validates tool names, message counts, and inline base64 images (up to 8 images, 8 MiB each, never remote URLs), then produces one shared `CanonicalRequest`.
3. **Reasoning signature vault.** Opaque multi-turn reasoning signatures (`signature_delta`, `redacted_thinking`, `thoughtSignature`) are stored in a bounded, per-instance salted vault and restored on follow-up turns without exposing host backend internals.
4. **Routing decision.** If hybrid local pre-routing (`local_preroute`) is enabled and the turn is a short, plain request within your configured thresholds, `subrun` tries your loopback Ollama or LM Studio endpoint first. If the local server is unavailable or the turn requires tools, vision, or larger context, `subrun` routes to the subscription pool instead.
5. **Subscription pool.** `PooledBackend` resolves model aliases, checks sticky session affinity (keyed on a SHA-256 hash of the system prompt and first message), skips members in rate-limit cooldown or at or above 90% of their rolling 5-hour or 7-day quota, and selects the first healthy backend. Failover happens strictly before the first response chunk arrives. Once streaming starts, the chosen backend stays locked for that turn.
6. **Warm sessions.** For multi-turn conversations, `ClaudeCliBackend` (persistent `stream-json` slot) and `AcpBackend` (LRU cache of 16 warm sessions) hash the conversation prefix and send only the newly appended user or tool messages on a prefix hit.
7. **Response encoding.** Backend events stream through `StreamPhase` back into the exact wire protocol and streaming format the client expects.

## How tool calling stays safe

Host subscription CLIs such as `claude` and `copilot` come with built-in shell and file tools. Letting an untrusted client trigger those host tools would break the trust boundary.

`subrun` disables every built-in host tool on every backend (`--tools ""`, `--disable-slash-commands`, `--deny-tool=shell/write/read/url/memory`, `sandbox_mode="read-only"`, `--extensions ""`, `--allowed-mcp-server-names ""`). When the client supplies its own `tools` list, `subrun` bridges them back to the client in one of two ways (`--tool-bridge auto|mcp|xml`):

- **MCP mode (`mcp`).** `subrun` starts a per-request loopback MCP server named `subrun_tools` protected by a random bearer token. When the host backend asks to invoke one of the client's tools, `subrun` captures the tool name and JSON arguments, stops the host turn, and returns the tool call to the client in native OpenAI, Anthropic, or Gemini format. The client executes the tool inside its own sandbox and sends the tool result on the next turn.
- **XML mode (`xml`).** `subrun` describes the client's tools in the prompt and parses `<tool_call>` blocks from the model stream using a parser that ignores markdown code fences and inline backticks and rejects any tool name not in the client's declared tool list.
- **Auto mode (`auto`, default).** Uses MCP where supported and falls back cleanly to XML when a backend does not support MCP tool capture.

## Control Plane isolation

When you pass `--ui 127.0.0.1:<port>` to `subrun serve`, the web dashboard binds on a separate loopback-only listener that is never mounted on the target proxy ports. Untrusted targets cannot reach `/api/ui/*` through the proxy. Every API call and live Server-Sent Events (SSE) stream requires the per-session 256-bit bearer token, loopback `Host` header, and same-origin checks, and records metadata only (never prompts, tool arguments, or secrets).
