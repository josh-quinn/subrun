# Configuration and CLI reference

Every subcommand, flag, default, JSON field, HTTP route, and environment variable on this page matches `src/main.rs`, `src/config.rs`, `src/launcher.rs`, `src/container.rs`, `src/rootless.rs`, `src/backend/`, `src/proxy/router.rs`, and `src/ui/mod.rs`.

For step-by-step setup, see [Getting started](GETTING-STARTED.md) or the [Operator runbook](RUNBOOK.md).

## CLI subcommands

Every subcommand accepts `--verbose` (switches default log filter from `info` to `debug`; `RUST_LOG` overrides both) and `-h` / `--help`.

### `subrun exec [OPTIONS] -- <COMMAND>...`

Runs a local target command behind ephemeral Tier 1, Tier 2, and Tier 3 listeners.

| Flag | Default | Values / Behavior |
| --- | --- | --- |
| `--backend <BACKEND>` | none | Single backend: `claude`, `copilot`, `agy`, `codex-acp`, `gemini`, `vscode-lm`. Mutually exclusive with `--pool`. |
| `--pool <BACKENDS>` | none | Comma-separated pool order (for example `claude,copilot,agy`). Mutually exclusive with `--backend`. |
| `--config <PATH>` | `$HOME/.config/subrun/config.json` | Optional JSON config file path. |
| `--tool-bridge <MODE>` | `auto` | `auto`, `mcp`, or `xml`. |
| `--vscode-lm-url <URL>` | `http://127.0.0.1:4000/v1/chat/completions` | Loopback-only VS Code LM bridge URL. |
| `--vscode-lm-token <TOKEN>` | none | Bearer token for `vscode-lm` (falls back to `SUBRUN_VSCODE_LM_TOKEN`, then `config.json`). |
| `--mitm-only` | `false` | Omits and removes `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, and `GOOGLE_GEMINI_BASE_URL` so traffic uses Tier 2 TLS MITM. |
| `--electron` | `false` | Injects Chromium `--proxy-server`, `--proxy-bypass-list`, and `--ignore-certificate-errors-spki-list` flags. |
| `--no-tier3-hooks` | `false` | Disables ephemeral `NODE_OPTIONS` preload and Python `sitecustomize.py` hooks. |

### `subrun container [OPTIONS] -- <DOCKER_ARGS>...`

Runs an unmodified container behind ephemeral host listeners and either a `NET_ADMIN` sidecar or `--rootless` direct execution.

| Flag | Default | Values / Behavior |
| --- | --- | --- |
| `--backend`, `--pool`, `--config`, `--tool-bridge`, `--vscode-lm-url`, `--vscode-lm-token` | same as `exec` | Backend and config selection. |
| `--sidecar-image <IMAGE>` | `nicolaka/netshoot:v0.14` | Sidecar image used for transparent port-443 DNAT when `--rootless` is not set. |
| `--bind-host <ADDR>` | `0.0.0.0` | Host bind IP for ephemeral container listeners. |
| `--rootless` | `false` | Runs the target directly with `--cap-drop=ALL` and `--security-opt=no-new-privileges:true` and no `NET_ADMIN` sidecar. |

### `subrun serve [OPTIONS]`

Runs persistent proxy listeners (and optional Control Plane UI) until `SIGINT` or `SIGTERM`.

| Flag | Default | Values / Behavior |
| --- | --- | --- |
| `--backend`, `--pool`, `--config`, `--tool-bridge`, `--vscode-lm-url`, `--vscode-lm-token` | same as `exec` | Backend and config selection. |
| `--bind <ADDR>` | `127.0.0.1:8787` | HTTP facade bind address. |
| `--mitm-bind <ADDR>` | `127.0.0.1:8788` | Selective HTTPS `CONNECT` MITM bind address. |
| `--transparent-bind <ADDR>` | none | Optional transparent TLS SNI listener address (for example `0.0.0.0:8443`). |
| `--unix-bind <PATH>` | none | Optional Unix domain socket path for host-to-VM transport. Parent directory must not be a symlink. |
| `--unix-mode <OCTAL>` | `0600` | Socket permissions. Rejects `0000`, `> 0777`, and world-writable modes (`mode & 0o002 != 0`). |
| `--unix-target <TARGET>` | `mitm` | Handler mounted on `--unix-bind`: `mitm`, `http`, or `transparent`. |
| `--ca-dir <DIR>` | temporary directory | Directory where public `subrun-ca.pem` and `subrun-ca-bundle.pem` are written. |
| `--ui <LOOPBACK_ADDR>` | none | Dedicated loopback-only Control Plane dashboard address (`127.0.0.1:<port>`, `[::1]:<port>`, or `localhost:<port>`). |

### `subrun bridge-stdio --connect <ENDPOINT>`

Bridges `stdin` and `stdout` to a local TCP address (`127.0.0.1:8788`) or Unix domain socket (`/path/subrun.sock`, `unix:/path`).

### `subrun bridge-listen --bind <ADDR> (--unix-connect <PATH> | --exec <CMD>)`

Forwards each accepted local TCP connection to a Unix socket or a spawned stdio child process (parsed without a shell; sensitive host env vars scrubbed from `--exec` children).

| Flag | Default | Values / Behavior |
| --- | --- | --- |
| `--bind <ADDR>` | required | Local TCP bind address (for example `127.0.0.1:8788`). |
| `--unix-connect <PATH>` | none | Unix socket destination. Mutually exclusive with `--exec`. |
| `--exec <CMD>` | none | Quoted command string spawned per connection. Mutually exclusive with `--unix-connect`. |
| `--max-connections <N>` | `64` | Maximum concurrent connections or child processes (`>= 1`). |

### `subrun macos-pf --exclude-uid <UID> [OPTIONS]`

Generates or previews scoped macOS Tier 5 `pf` anchor rules for allowlisted AI host IPs.

| Flag | Default | Values / Behavior |
| --- | --- | --- |
| `--anchor <NAME>` | `com.subrun.transparent` | Anchor name matching `^[A-Za-z0-9._/-]+$` (no leading `/` or `..`). |
| `--port <PORT>` | `8443` | Localhost port where `subrun serve --transparent-bind` listens. |
| `--exclude-uid <UID>` | required | Host UID running `subrun serve`, excluded via `user != <uid>`. |
| `--ipv6-mode <MODE>` | `drop` | `drop` (block IPv6 TCP/443 and UDP/443 to allowlisted AI IPs) or `ignore`. |
| `--ipv4 <IP>` / `--ipv6 <IP>` | live DNS lookup | Explicit public target IPs for deterministic dry-runs (repeatable). |
| `--dry-run` | `false` | Print ruleset without printing apply hint. |
| `--flush` | `false` | Print `/sbin/pfctl -a <anchor> -F all`. |

## Config file location and format

Default path: `$HOME/.config/subrun/config.json` (loaded automatically when present and `HOME` is non-empty). Override with `--config /path/to/config.json`.

- Missing default file: ignored cleanly.
- Present default file with invalid JSON, or any explicit `--config` path that is missing or unreadable: fails closed with an error.
- `#[serde(deny_unknown_fields)]` is enabled on every config struct. Unknown JSON keys are rejected.
- Atomic saves (`PUT /api/ui/config`) refuse symlinked parent directories and write `0600` files.

See [`config.example.json`](../config.example.json) for a full template covering every v2.0 field.

## JSON schema (`config.json`)

| Key | Type | Default | Validation and behavior |
| --- | --- | --- | --- |
| `pool` | `BackendId[]` | `[]` | Allowed values: `"claude"`, `"copilot"`, `"agy"`, `"codex-acp"`, `"gemini"`, `"vscode-lm"`. No duplicates. Empty allowed only when `--backend` or `--pool` is passed on CLI. |
| `sticky_ttl_secs` | `u64` | `3600` | Must be `> 0`. Session-sticky TTL (max `1024` entries, oldest evicted). |
| `default_cooldown_secs` | `u64` | `60` | Must be `> 0`. Cooldown applied on rate-limit errors without an explicit `Retry-After`. Transient errors use `min(15, default_cooldown_secs)`. |
| `quotas` | `map<BackendId, BackendQuotaConfig>` | `{}` | Optional per-backend rolling windows (`window_5h`, `window_7d`). |
| `quotas.<id>.window_5h` | `{ limit_requests?: u64, limit_tokens?: u64 }` | `null` | `18000s` (5-hour) rolling window, `60s` bucket width. `0` means unlimited. |
| `quotas.<id>.window_7d` | `{ limit_requests?: u64, limit_tokens?: u64 }` | `null` | `604800s` (7-day) rolling window, `3600s` bucket width. `0` means unlimited. |
| `aliases` | `map<string, { backend: BackendId, model: string }>` | `{}` | Non-empty key; at most one trailing `*` wildcard (for example `claude-sonnet-*`); non-empty `model`; rejects multi-step alias cycles. Exact matches win over prefix matches; longest prefix wins among prefixes. |
| `vscode_lm.url` | `string \| null` | `null` | Falls back to `http://127.0.0.1:4000/v1/chat/completions`. Must be loopback (`127.0.0.1`, `localhost`, `[::1]`). |
| `vscode_lm.token` | `string \| null` | `null` | Optional bearer token (lowest precedence; blank strings ignored). |
| `local_preroute` | `object \| null` | `null` | Optional hybrid local pre-routing configuration (fields below). |
| `local_preroute.enabled` | `bool` | `false` | Enables pre-routing eligible turns to the loopback local server. |
| `local_preroute.url` | `string` | required if object set | Loopback-only OpenAI-compatible URL (for example `http://127.0.0.1:11434/v1/chat/completions`). |
| `local_preroute.model` | `string` | required if object set | Local model identifier forwarded to the local endpoint. |
| `local_preroute.token` | `string \| null` | `null` | Optional bearer token for the local endpoint (masked in `GET /api/ui/config`). |
| `local_preroute.max_prompt_chars` | `usize` | `600` | Maximum total prompt character count eligible for local pre-routing (`> 0`). |
| `local_preroute.max_messages` | `usize` | `4` | Maximum conversation message count eligible for local pre-routing (`> 0`). |
| `local_preroute.allow_tools` | `bool` | `false` | When `false`, requests carrying tools bypass local inference and go to the subscription pool. |
| `local_preroute.allow_structured` | `bool` | `false` | When `false`, requests with JSON or schema output formats bypass local inference. |
| `local_preroute.timeout_secs` | `u64` | `10` | HTTP timeout before pre-stream fallback to the subscription pool (`> 0`). |

## HTTP routes

### Proxy router (`--bind`, `--mitm-bind`, `--transparent-bind`, `--unix-bind`)

Body limit: `16 MiB` (`MAX_REQUEST_BODY_BYTES`). Rejects CSRF-eligible simple `Content-Type` headers (`text/plain`, `application/x-www-form-urlencoded`, `multipart/form-data`) with HTTP `415`.

| Method and path | Protocol |
| --- | --- |
| `POST /v1/chat/completions`, `POST /openai/v1/chat/completions` | OpenAI Chat Completions (JSON and SSE) |
| `POST /v1/responses`, `POST /openai/v1/responses` | OpenAI Responses API (JSON, SSE, bounded `previous_response_id`) |
| `POST /v1/messages`, `POST /anthropic/v1/messages` | Anthropic Messages API (JSON and SSE) |
| `POST /v1beta/models/{model}:generateContent`, `:streamGenerateContent` | Google Gemini API (JSON and SSE) |
| `GET /v1/models`, `GET /openai/v1/models` | Baseline model list plus configured exact aliases |
| `GET /healthz` | Health status, active backend, and `tls_diagnostics` snapshot |

### Control Plane router (`--ui`, isolated listener)

All `/api/ui/*` routes require `Authorization: Bearer <session_token>`, a single valid loopback `Host` header, and non-cross-site `Sec-Fetch-Site`. Mutating routes (`POST`, `PUT`) also verify same-port loopback `Origin` when present. Body limit: `256 KiB`.

| Method and path | Purpose |
| --- | --- |
| `GET /`, `GET /assets/app.css`, `GET /assets/app.js` | Embedded single-binary web dashboard |
| `GET /api/ui/state` | Version, listeners, pool snapshot, sanitized `local_preroute`, telemetry, and TLS diagnostics |
| `GET /api/ui/events` | Authenticated SSE live event stream (max `16` concurrent streams; Bearer header only) |
| `POST /api/ui/pool/pin` | Pin (`{ "backend": "claude" }`) or clear pin (`{ "backend": null }`) |
| `POST /api/ui/pool/drain` | Drain or undrain a pool member (`{ "backend": "copilot", "drained": true }`) |
| `POST /api/ui/pool/clear-cooldown` | Clear active cooldown (`{ "backend": "gemini" }`) |
| `GET /api/ui/config`, `PUT /api/ui/config` | Read sanitized config (tokens masked) or validate and atomically save `config.json` |
| `POST /api/ui/ping` | Live backend reachability probe (`{ "backend": "claude" }`, max `4` concurrent pings) |

## Rolling 5-hour and 7-day quota math

Quota shedding uses exact integer `u128` arithmetic in `src/backend/pool.rs`:

```text
shed = (limit > 0) && (used * 100 >= limit * 90)
```

- `limit == 0` disables that limit (unlimited).
- A backend is shed when either `limit_requests` or `limit_tokens` reaches 90% or more in either `window_5h` or `window_7d`.
- Token accounting sums `usage.input_tokens + usage.output_tokens` (saturating).
- `Retry-After` on HTTP `429` is the minimum wait across all pool members (`max(cooldown_wait, quota_wait)`), clamped to at least `1` second.

## Precedence rules

| Setting | Precedence (highest to lowest) | Notes |
| --- | --- | --- |
| Active backend or pool | `--pool` or `--backend` (mutually exclusive) > `config.pool` | Passing `--backend` still wraps in `PooledBackend` when `aliases` or `quotas` exist in `config.json`. Omitting all three fails closed. |
| Config file path | `--config <PATH>` > `$HOME/.config/subrun/config.json` | Default file is optional when absent; explicit `--config` must exist. |
| VS Code LM URL | `--vscode-lm-url` > `config.vscode_lm.url` > `http://127.0.0.1:4000/v1/chat/completions` | Validated as loopback unconditionally on startup and UI ping. |
| VS Code LM token | `--vscode-lm-token` > `SUBRUN_VSCODE_LM_TOKEN` > `config.vscode_lm.token` | Blank strings are ignored at each tier. |
| Log verbosity | `RUST_LOG` > `--verbose` (`debug`) > default (`info`) | Logs write to `stderr`. |

## Host environment variables read by subrun

| Variable | Required | Default | Purpose |
| --- | --- | --- | --- |
| `HOME` | Optional | unset | Resolves `$HOME/.config/subrun/config.json` and sensitive mount checks in `subrun container`. |
| `SUBRUN_VSCODE_LM_TOKEN` | Optional | unset | Bearer token fallback for `vscode-lm`. |
| `NODE_OPTIONS` | Optional | unset | Preserved and appended idempotently with `--require <hook>` in `subrun exec` unless `--no-tier3-hooks`. |
| `PYTHONPATH` | Optional | unset | Preserved and prepended idempotently with `<python_hook_dir>` in `subrun exec` unless `--no-tier3-hooks`. |
| `RUST_LOG` | Optional | `info` (`debug` with `--verbose`) | `tracing_subscriber::EnvFilter` directive. |

## Environment variables injected into targets

### `subrun exec` (`src/launcher.rs`)

| Variable | Value | Condition |
| --- | --- | --- |
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY` | `sk-subrun-local` | Always |
| `HTTPS_PROXY`, `HTTP_PROXY` | `http://127.0.0.1:<mitm_port>` | Always |
| `NO_PROXY`, `no_proxy` | `127.0.0.1,localhost` | Always |
| `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE` | `<temp>/subrun-ca-bundle.pem` | Always |
| `NODE_EXTRA_CA_CERTS` | `<temp>/subrun-ca.pem` | Always |
| `NODE_USE_ENV_PROXY` | `1` | Always |
| `OPENAI_BASE_URL` | `http://127.0.0.1:<http_port>/v1` | Omitted and removed when `--mitm-only` |
| `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL` | `http://127.0.0.1:<http_port>` | Omitted and removed when `--mitm-only` |
| `NODE_OPTIONS` | `<existing> --require <temp>/subrun-node-hook.cjs` | Unless `--no-tier3-hooks` |
| `PYTHONPATH` | `<temp>/py_hooks:<existing>` | Unless `--no-tier3-hooks` |

### `subrun container` and `subrun container --rootless` (`src/container.rs`, `src/rootless.rs`)

| Variable | Sidecar mode | `--rootless` mode |
| --- | --- | --- |
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY` | `sk-subrun-local` | `sk-subrun-local` |
| `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE` | `/etc/subrun-ca-bundle.pem` | `/etc/subrun-ca-bundle.pem` |
| `NODE_EXTRA_CA_CERTS` | `/etc/subrun-ca.pem` | `/etc/subrun-ca.pem` |
| `NODE_USE_ENV_PROXY` | `1` | `1` |
| `HTTPS_PROXY`, `HTTP_PROXY` | `http://host.docker.internal:<mitm_port>` | `http://host.docker.internal:<mitm_port>` |
| `NO_PROXY`, `no_proxy` | `127.0.0.1,localhost` | `127.0.0.1,localhost` |
| `OPENAI_BASE_URL`, `ANTHROPIC_BASE_URL`, `GOOGLE_GEMINI_BASE_URL` | Not injected (sidecar DNATs port 443) | Injected (`http://host.docker.internal:<http_port>[/v1]`) |

Read-only mounts added automatically in both container modes: `/etc/subrun-ca.pem`, `/etc/subrun-ca-bundle.pem`, and `/etc/ssl/certs/ca-certificates.crt`.

## Per-backend runtime isolation defaults

| Backend | Spawned command or endpoint | Isolation and warm session cache |
| --- | --- | --- |
| `claude` | `claude -p --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands --permission-mode dontAsk` (uses `-- <prompt>` for leading-`-` prompts) | Persistent `--input-format stream-json` slot (cap `1`, TTL `3600s`) for non-schema text and XML turns; one-shot subprocess for `JsonSchema` or MCP turns. |
| `copilot` | `copilot --acp --disable-builtin-mcps --no-custom-instructions --disallow-temp-dir --deny-tool=shell --deny-tool=write --deny-tool=read --deny-tool=url --deny-tool=memory --allow-tool=subrun_tools` | Sets `COPILOT_PLUGIN_DIR_ONLY=true`, `COPILOT_AUTO_UPDATE=false`, isolates `HOME` in a temporary directory on all OSes. Warm ACP LRU cache (cap `16`, TTL `3600s`). |
| `agy` | `agy acp --sandbox --include-default-customizations=false` | Warm ACP LRU cache (cap `16`, TTL `3600s`). |
| `codex-acp` | `codex-acp -c approval_policy="untrusted" -c sandbox_mode="read-only"` | Warm ACP LRU cache (cap `16`, TTL `3600s`). |
| `gemini` | `gemini -p <prompt> --output-format stream-json --extensions "" --allowed-mcp-server-names "" [--model <gemini-*>]` | Runs inside an isolated temporary working directory. One-shot streaming subprocess. |
| `vscode-lm` | `POST http://127.0.0.1:4000/v1/chat/completions` | Redirects disabled, `localhost` pinned to `127.0.0.1`, optional Bearer auth. Stateless HTTP. |

## VS Code extension settings (`extensions/subrun-lm-bridge`)

All settings have `"scope": "application"` (workspace `.vscode/settings.json` cannot override them) and `"untrustedWorkspaces": { "supported": false }`.

| Setting | Default | Notes |
| --- | --- | --- |
| `subrunLmBridge.host` | `"127.0.0.1"` | Must remain `127.0.0.1`; `server.js` throws on any other host. |
| `subrunLmBridge.port` | `4000` | TCP port (`0..65535`). |
| `subrunLmBridge.token` | `""` | Static bearer token; when empty, a 32-byte random hex token is generated and saved in VS Code `SecretStorage`. |
| `subrunLmBridge.autoStart` | `false` | Auto-start loopback HTTP bridge when VS Code activates. |
