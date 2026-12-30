# Phase 9 Plan: Feature Audit Remediations (`FEAT-02`)

**Phase:** 09 — Feature Audit & Deep Research
**Branch:** `feat/phase-9-feature-audit-fixes`
**Basis:** `.planning/phases/09-feature-audit-deep-research/09-RESEARCH.md` (Findings `F-01`–`F-14`)
**Invariants:** `0` `unsafe` (including comments/strings), preserve baseline `/v1/models` (`["subrun-default", "gpt-4o", "claude-sonnet-4-5"]`), `compare_exchange_weak` atomics, `shellcheck -S info`, Conventional Commits + DCO (`git commit -s`), `make check` green.

---

## Wave 1: Wire Protocols & `ReasoningVault` Parity (`F-01`, `F-02`, `F-03`, `F-04`, `F-09`)

**Files:** `src/domain.rs`, `src/protocol/openai.rs`, `src/protocol/responses.rs`, `src/protocol/anthropic.rs`, `src/protocol/gemini.rs`, `src/proxy/router.rs`, `tests/`

1. **Gemini wire & streaming (`F-01`, `F-02`)**:
   - Mount `POST /v1/models/{*model_action}` and `POST /gemini/v1/models/{*model_action}` alongside `v1beta` in `src/proxy/router.rs`.
   - Extract `Query<GeminiQuery>` (`alt: Option<String>`); stream `text/event-stream` when `alt == Some("sse")` and streaming JSON array (`application/json`) when omitted.
   - Map `backend_error_response` Gemini `status` to Google RPC enums (`RESOURCE_EXHAUSTED`, `INVALID_ARGUMENT`, `INTERNAL`).
   - Accept `"function"` role in `contents`, correlate `functionResponse` IDs to preceding unmatched `functionCall` IDs by function name when `id` is omitted, skip `thought: true` parts from plain text content, seal & emit `ReasoningSignature` in BOTH streaming and non-streaming (all signatures, even when text/tools empty), flush pending tool calls on `Done`, and include `usageMetadata` in `GeminiStreamEncoder::finish_frames`.
2. **OpenAI `/v1/responses` (`F-03`)**:
   - Fix `previous_response_id` `instructions` duplication (do not re-append identical/prior `instructions` when current `raw.instructions` is provided; replace cleanly).
   - Fix `tap_responses_store_stream` to only persist turns when `saw_done && !had_err`.
   - Populate `CanonicalMessage.content` for `function_call_output` and extract text parts from array `output`.
   - Update `OpenAiResponsesStreamEncoder`: add monotonic `sequence_number`, `response.in_progress`, `response.content_part.done`, `response.incomplete` (on `MaxTokens`), dynamic `output_index` tracking (preventing tool-before-text collision), and seal/emit `ReasoningSignature` into `response.completed` output items.
   - Accept nested `{type: "function", function: {...}}` fallback in tools/tool_choice and validate `text.format.schema.is_object()`.
3. **OpenAI Chat Completions & Anthropic + `ReasoningVault` (`F-04`, `F-09`)**:
   - Parse `stream_options.include_usage` in `RawOpenAiRequest`; emit separate trailing `choices: []` usage chunk when requested (and omit inline usage on finish chunk when not requested unless needed; verify existing OpenAI SSE tests stay compatible).
   - Validate non-empty `tools` for OpenAI `tool_choice: "required"` and Anthropic `tool_choice: "any"`.
   - Accept `image/jpg` (normalized to `image/jpeg`) and case-insensitive `;base64` in `src/domain.rs`.
   - Wire `ReasoningVault` into Anthropic (`anthropic.rs` + `router.rs`): unseal `thinking.signature` / `redacted_thinking.data` on parse; seal & emit opaque handles on BOTH streaming and non-streaming responses; emit `input_tokens` in Anthropic `message_delta.usage` when available.
   - Add `x-goog-api-key`, `x-goog-api-client`, `anthropic-beta`, `openai-beta` to `electron_origin_cors`.

**Verification:** Unit + integration tests for all 4 protocols (`cargo test`).

---

## Wave 2: Backends, Telemetry Attribution, Pool & Hybrid (`F-05`, `F-06`, `F-07`, `F-10`, `F-11`)

**Files:** `src/domain.rs`, `src/session.rs`, `src/config.rs`, `src/backend/mod.rs`, `src/backend/claude_cli.rs`, `src/backend/gemini_cli.rs`, `src/backend/vscode_lm.rs`, `src/backend/pool.rs`, `src/backend/hybrid.rs`, `src/proxy/router.rs`, `src/launcher.rs`, `extensions/subrun-lm-bridge/server.js`, `extensions/subrun-lm-bridge/test/server.test.mjs`

1. **Accurate telemetry backend attribution (`F-07`)**:
   - Add `CanonicalEvent::BackendSelected(BackendId)` (or per-stream attribution event emitted by `PooledBackend` and `HybridPreRouteBackend`) consumed in `router.rs` so `TelemetryHub` records the actual backend serving each request instead of static `primary_backend`.
2. **`claude_cli.rs` & multimodal (`F-06`)**:
   - Forward `--model <req.model>` when `req.model.starts_with("claude-")`.
   - Fix `render_prompt_with_system` single-user fast path to check `msg.images.is_empty()` so images are never silently dropped.
   - Update `WarmClaudeProcess::send_user_message` to emit Anthropic `[{"type":"text",...}, {"type":"image",...}]` content blocks when images are attached.
   - Include `msg.images` in `session.rs::hash_message` and `pool.rs::sticky_key_for_request`.
   - Include `cache_creation_input_tokens` + `cache_read_input_tokens` in `claude_cli.rs::merge_usage` and emit `CanonicalEvent::ReasoningSignature` for `signature_delta` / `redacted_thinking`.
3. **`gemini_cli.rs` (`F-05`)**:
   - Check `status == "error"` / `error` object on `type == "result"` and handle `type == "error"` events so errors/429s emit `BackendError` instead of `Done(EndTurn)`.
   - Pass prompt via `stdin` (with `-p ""`) instead of `-p <prompt>` CLI arg, add `--approval-mode plan` and `.current_dir("/tmp")`, drain full `stderr` while capping stored bytes at 2048, and propagate EOF `xml_parser.finish()` errors.
4. **`vscode_lm.rs` + JS bridge (`F-10`)**:
   - Buffer raw `Vec<u8>` bytes per SSE line before UTF-8 decoding (fixes split multi-byte UTF-8) and flush trailing EOF line without `\n`.
   - Defer `Done` in `OpenAiSseParser` until `[DONE]`/EOF so trailing usage-only chunks after `finish_reason` are preserved.
   - Flatten tool call/result history to text in `vscode_lm.rs` when `tool_bridge == Xml`.
   - In `extensions/subrun-lm-bridge/server.js`: forward `image_url` base64 data URIs via `LanguageModelDataPart.image` when supported by VS Code API, and return HTTP `429` for rate-limit/quota errors instead of `502`.
   - Fix `resolve_vscode_lm_token` in `src/launcher.rs` to check `!s.trim().is_empty()`.
5. **`pool.rs`, `hybrid.rs`, `config.rs` (`F-11`)**:
   - Preserve non-rate-limit errors when all pool members fail (`PooledBackend::complete`) instead of masking them as HTTP 429; exclude drained members from `retry_after_secs`.
   - In `hybrid.rs`: include `tool_calls`/`tool_result` chars in `max_prompt_chars`, skip local pre-routing when an explicit model alias targets a pool backend, and add optional `token: Option<String>` to `LocalPreRouteConfig` passed to `VscodeLmBackend::with_bearer_token`.
   - Pass `field_name` to `validate_loopback_url` so `local_preroute.url` errors report the right key name.

**Verification:** `cargo test` + `make node-test`.

---

## Wave 3: XML Tool Bridge & Control Plane API (`F-08`, `F-12`)

**Files:** `src/bridge/xml.rs`, `src/ui/mod.rs`, `src/ui/app.js`, `src/backend/mod.rs`, `tests/`

1. **XML tool bridge (`F-12`)**:
   - Track markdown fenced code blocks (`` ``` ``) so `<tool_call>` inside code blocks passes through as plain text.
   - Track JSON string state inside `<tool_call>...</tool_call>` so a literal `</tool_call>` inside a JSON string argument does not prematurely close the tag.
   - Support optional `allowed_tools` validation, fenced JSON inside `<tool_call>`, and stringified JSON `"arguments": "{...}"`.
   - Fix `XmlToolCallParser::finish()` to flush any valid trailing `<tool_call>` prefix (e.g. `"<tool"`) as text instead of dropping it.
2. **Control Plane UI API & frontend (`F-08`)**:
   - Add `#[serde(deny_unknown_fields)]` to `ConfigUpdatePayload` and `VscodeLmUpdateInput`.
   - Support `local_preroute` viewing, editing, and explicit `null` clearing in `GET/PUT /api/ui/config` and `app.js` `#cfgEditor`, and return HTTP 500/400 (fail closed) instead of `unwrap_or_default()` if on-disk `config.json` fails to parse.
   - Expose `local_preroute` runtime config/status in `GET /api/ui/state` (`AnyBackend::Hybrid`).
   - Refresh `#cfgEditor` from `res.config` after save; handle SSE `lagged` via `loadState()`; preserve in-flight `pending: true` rows when `request_completed` refreshes `recent`.

**Verification:** `cargo test` (including `ui_tests` and `xml` unit tests).

---

## Wave 4: Interception Tiers 1–5 Functional Fixes (`F-13`, `F-14`)

**Files:** `src/launcher.rs`, `src/container.rs`, `src/rootless.rs`, `src/proxy/diagnostics.rs`, `src/main.rs`, `deploy/linux/rootless-netns.sh`, `deploy/macos/subrun-pf-redirect.sh`, `tests/`

1. **Tier 1 & Electron (`F-13`)**:
   - Inject `GEMINI_API_KEY`, `GOOGLE_API_KEY`, and `GOOGLE_GEMINI_BASE_URL` in `build_child_env` and unset `GOOGLE_GEMINI_BASE_URL` in `--mitm-only`.
   - Inject `GOOGLE_API_KEY` alongside `GEMINI_API_KEY` in `container.rs`, `rootless.rs`, and `rootless-netns.sh`.
   - Prepend Electron Chromium flags before user args / `--` in `launcher.rs`.
   - Include `GOOGLE_GEMINI_BASE_URL` in `diagnostics.rs` hints and `subrun serve` instructions.
2. **Container, Rootless & macOS Tier 5 (`F-14`)**:
   - Add `--add-host=host.docker.internal:host-gateway` to `build_sidecar_docker_args` and `build_rootless_container_docker_args`.
   - Add best-effort `ip6tables` TCP/443 drop in container sidecar and `rootless-netns.sh` `slirp4netns` path.
   - Fix `rootless-netns.sh` auto-selection to never auto-select unconfigured `gvisor-tap-vsock`.
   - Fix `deploy/macos/subrun-pf-redirect.sh` shell fallback to emit IPv6 `block drop out quick proto tcp to <ipv6> port 443` when `--ipv6-mode drop` is active.
   - Update `subrun macos-pf` hint in `src/main.rs` to include `--anchor` and `--ipv6-mode`.

**Verification:** `make check` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `node --test`, `shellcheck -S info`, `gitleaks`), `0` `unsafe` grep check, `09-VERIFICATION.md`, PR + 7 required CI checks green.
