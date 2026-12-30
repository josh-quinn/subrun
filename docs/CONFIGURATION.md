<!-- generated-by: gsd-doc-writer -->
# subrun Configuration Reference

Every key, default, validation rule, and env var below is verified directly against `src/config.rs`, `src/launcher.rs`, `src/container.rs`, `src/backend/pool.rs`, and `src/main.rs`.

## Config File Location & Format

Default path: `$HOME/.config/subrun/config.json` (loaded automatically when present and `HOME` is non-empty). Override via `--config /path/to/config.json`.

- Absent default file: ignored cleanly (`Ok(None)`).
- Present default file that is unreadable or invalid JSON, or any explicit `--config /path/to/config.json` that is missing/unreadable/invalid: **fails closed** with an error.
- `#[serde(deny_unknown_fields)]` is enabled on every config struct — unknown JSON keys are rejected.

Minimal example (see [config.example.json](../config.example.json) for a full template):

```json
{
  "pool": ["claude", "copilot", "agy", "vscode-lm"],
  "sticky_ttl_secs": 3600,
  "default_cooldown_secs": 60,
  "quotas": {
    "claude": {
      "window_5h": { "limit_requests": 100, "limit_tokens": 500000 },
      "window_7d": { "limit_requests": 1000, "limit_tokens": 5000000 }
    }
  },
  "aliases": {
    "gpt-4o": { "backend": "copilot", "model": "gpt-4o" },
    "claude-sonnet-*": { "backend": "claude", "model": "claude-sonnet-4-5" }
  },
  "vscode_lm": {
    "url": "http://127.0.0.1:4000/v1/chat/completions",
    "token": "replace-with-local-bridge-token"
  }
}
```

## JSON Schema (`config.json`)

| Key | Type | Default | Validation / Behavior |
| --- | --- | --- | --- |
| `pool` | `BackendId[]` | `[]` | Allowed values: `"claude"`, `"copilot"`, `"agy"`, `"codex-acp"`, `"gemini"`, `"vscode-lm"`. No duplicates. Empty allowed only if `--backend` or `--pool` is passed on CLI. |
| `sticky_ttl_secs` | `u64` | `3600` | Must be `> 0`. TTL for session-sticky routing entries (max `1024` entries, oldest evicted). |
| `default_cooldown_secs` | `u64` | `60` | Must be `> 0`. Cooldown applied on rate-limit errors without an explicit `Retry-After` (`429`/`529`, quota/overloaded messages). Transient errors use `min(15, default_cooldown_secs)`. |
| `quotas` | `map<BackendId, BackendQuotaConfig>` | `{}` | Optional per-backend rolling windows (`window_5h`, `window_7d`). |
| `quotas.<id>.window_5h` | `{ limit_requests?: u64, limit_tokens?: u64 }` | `null` | `18000s` (`5h`) rolling window, `60s` bucket width. `0` = unlimited. |
| `quotas.<id>.window_7d` | `{ limit_requests?: u64, limit_tokens?: u64 }` | `null` | `604800s` (`7d`) rolling window, `3600s` bucket width. `0` = unlimited. |
| `aliases` | `map<string, { backend: BackendId, model: string }>` | `{}` | Non-empty key; at most one `*` wildcard and only trailing (e.g. `claude-sonnet-*`); non-empty `model`; rejects multi-step cycles across distinct keys (single-hop self-pinning and same-pattern prefix rewrites are allowed). |
| `vscode_lm.url` | `string \| null` | `null` | Falls back to `http://127.0.0.1:4000/v1/chat/completions`. Validated as loopback-only (`127.0.0.1`, `localhost`, `[::1]`) in `src/config.rs`. |
| `vscode_lm.token` | `string \| null` | `null` | Optional bearer token for the VS Code LM bridge (lowest precedence; empty strings ignored). |
| `local_preroute` | `object \| null` | `null` | Optional hybrid loopback Ollama/LM Studio pre-routing: `{ enabled, url, model, max_prompt_chars, max_messages, allow_tools, allow_structured, timeout_secs }`. `url` must be loopback-only (`127.0.0.1`, `localhost`, `[::1]`); fails over pre-stream to the subscription pool when ineligible or unreachable. |

Alias target backend check: `SubrunConfig::validate()` verifies `alias.backend` is present in `config.pool` only when `config.pool` is non-empty. Exact keys match before trailing-`*` prefix patterns; among prefixes, the longest prefix wins.

## Rolling `5h` / `7d` Quota Math (`>= 90%` Shedding)

Implemented with exact integer `u128` arithmetic (no floating point) in `src/backend/pool.rs`:

```text
shed = (limit > 0) && (used * 100 >= limit * 90)
```

- `limit == 0` disables that metric (unlimited).
- A backend is shed if **either** `limit_requests` or `limit_tokens` reaches `>= 90%` in **either** `window_5h` or `window_7d`.
- Token accounting adds `usage.input_tokens + usage.output_tokens` (saturating).
- Bucket retention: single-event buckets evict when `last_ts_secs + window_secs <= now_secs`. Multi-event buckets sharing a bucket slot retain up to `bucket_width_secs - 1` (`<= 59s` on `5h`, `<= 3599s` on `7d`) — conservative against over-burning quotas.
- `Retry-After` on HTTP `429` is the minimum wait across all pool members (each member's wait is `max(cooldown_wait, quota_wait)`), clamped to at least `1` second.

## CLI vs Env vs Config Precedence

| Setting | Precedence (highest -> lowest) | Notes |
| --- | --- | --- |
| Active backend / pool | `--pool` / `--backend` (mutually exclusive) > `config.pool` | Passing `--backend` wraps in `PooledBackend` if `config.aliases` or `config.quotas` is non-empty. Omitting all three fails closed with `no backend or pool configured`. |
| Config file path | `--config /path/to/config.json` > `$HOME/.config/subrun/config.json` | Default file is optional if absent; explicit `--config` is always required. |
| VS Code LM URL | `--vscode-lm-url` > `config.vscode_lm.url` > `http://127.0.0.1:4000/v1/chat/completions` | No env var fallback for the URL. |
| VS Code LM token | `--vscode-lm-token` > `SUBRUN_VSCODE_LM_TOKEN` > `config.vscode_lm.token` | Empty strings are ignored at each tier. |
| Log verbosity | `RUST_LOG` > `--verbose` (`debug`) > default (`info`) | Logs write to `stderr`. |

## Host Environment Variables Read by `subrun`

| Variable | Required | Default | Purpose |
| --- | --- | --- | --- |
| `HOME` | Optional | unset | Resolves `$HOME/.config/subrun/config.json` and sensitive mount checks in `subrun container`. |
| `SUBRUN_VSCODE_LM_TOKEN` | Optional | unset | Bearer token fallback for `vscode-lm` backend (when `--vscode-lm-token` is omitted or empty). |
| `NODE_OPTIONS` | Optional | unset | Read by `subrun exec` when Tier 3 hooks are active; `--require <hook>` is appended idempotently. |
| `PYTHONPATH` | Optional | unset | Read by `subrun exec` when Tier 3 hooks are active; `<python_hook_dir>` is prepended idempotently. |
| `RUST_LOG` | Optional | `info` (`debug` with `--verbose`) | `tracing_subscriber::EnvFilter` directive. |

## Environment Variables Injected into Targets

### `subrun exec` (`src/launcher.rs`)

| Variable | Value | Condition |
| --- | --- | --- |
| `OPENAI_API_KEY` | `sk-subrun-local` | Always |
| `ANTHROPIC_API_KEY` | `sk-subrun-local` | Always |
| `HTTPS_PROXY` | `http://127.0.0.1:<mitm_port>` | Always |
| `HTTP_PROXY` | `http://127.0.0.1:<mitm_port>` | Always |
| `NO_PROXY`, `no_proxy` | `127.0.0.1,localhost` | Always |
| `SSL_CERT_FILE` | `<temp>/subrun-ca-bundle.pem` | Always |
| `REQUESTS_CA_BUNDLE` | `<temp>/subrun-ca-bundle.pem` | Always |
| `CURL_CA_BUNDLE` | `<temp>/subrun-ca-bundle.pem` | Always |
| `NODE_EXTRA_CA_CERTS` | `<temp>/subrun-ca.pem` | Always |
| `NODE_USE_ENV_PROXY` | `1` | Always |
| `OPENAI_BASE_URL` | `http://127.0.0.1:<http_port>/v1` | Omitted (and explicitly removed) when `--mitm-only` |
| `ANTHROPIC_BASE_URL` | `http://127.0.0.1:<http_port>` | Omitted (and explicitly removed) when `--mitm-only` |
| `NODE_OPTIONS` | `<existing> --require <temp>/subrun-node-hook.cjs` | Unless `--no-tier3-hooks` |
| `PYTHONPATH` | `<temp>/py_hooks:<existing>` | Unless `--no-tier3-hooks` |

### `subrun container` (`src/container.rs`)

| Variable | Value |
| --- | --- |
| `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` | `sk-subrun-local` |
| `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE` | `/etc/subrun-ca-bundle.pem` |
| `NODE_EXTRA_CA_CERTS` | `/etc/subrun-ca.pem` |
| `NODE_USE_ENV_PROXY` | `1` |
| `HTTPS_PROXY`, `HTTP_PROXY` | `http://host.docker.internal:<mitm_port>` |
| `NO_PROXY`, `no_proxy` | `127.0.0.1,localhost` |

`subrun container` does **not** inject `OPENAI_BASE_URL` or `ANTHROPIC_BASE_URL`; container traffic routes via `HTTPS_PROXY` and the sidecar's `iptables` TCP port-`443` DNAT to `--transparent-bind`.

Read-only mounts added automatically: `/etc/subrun-ca.pem`, `/etc/subrun-ca-bundle.pem`, and `/etc/ssl/certs/ca-certificates.crt`.

## Per-Backend Runtime Defaults

| Backend | Spawned Process / Endpoint | Warm Session Cache |
| --- | --- | --- |
| `claude` | `claude -p --setting-sources "" --no-session-persistence --output-format stream-json --include-partial-messages --verbose --tools "" --disable-slash-commands --permission-mode dontAsk` | Persistent `--input-format stream-json` slot (`capacity = 1`, `TTL = 3600s`) for non-schema text/XML turns; one-shot subprocess for `JsonSchema` or MCP tool turns |
| `copilot` | `copilot --acp --disable-builtin-mcps --no-custom-instructions --disallow-temp-dir --deny-tool=shell --deny-tool=write --deny-tool=read --deny-tool=url --deny-tool=memory --allow-tool=subrun_tools` (env: `COPILOT_PLUGIN_DIR_ONLY=true`, `COPILOT_AUTO_UPDATE=false`; isolates `HOME` on macOS) | LRU `capacity = 16`, `TTL = 3600s` |
| `agy` | `agy acp --sandbox --include-default-customizations=false` | LRU `capacity = 16`, `TTL = 3600s` |
| `codex-acp` | `codex-acp` (JSON-RPC 2.0 ACP stdio) | LRU `capacity = 16`, `TTL = 3600s` |
| `gemini` | `gemini -p <prompt> --output-format stream-json [--model <gemini-*>]` | One-shot streaming subprocess |
| `vscode-lm` | `POST http://127.0.0.1:4000/v1/chat/completions` (override via `--vscode-lm-url` or `config.vscode_lm.url`) with optional `Authorization: Bearer <token>` | Stateless HTTP (delegated to VS Code extension) |

## VS Code Extension Settings (`extensions/subrun-lm-bridge`)

| Setting | Default | Notes |
| --- | --- | --- |
| `subrunLmBridge.host` | `"127.0.0.1"` | Must remain `127.0.0.1`; `server.js` throws synchronously on any other host. |
| `subrunLmBridge.port` | `4000` | TCP port (`0..65535`). |
| `subrunLmBridge.token` | `""` | Static bearer token; when empty, a 32-byte random hex token is generated and stored in VS Code `SecretStorage`. |
| `subrunLmBridge.autoStart` | `false` | Auto-start loopback HTTP bridge on VS Code activation. |
