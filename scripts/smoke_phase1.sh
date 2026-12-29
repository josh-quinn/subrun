#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

echo "==> Step 1: cargo test, clippy, build"
cargo test
cargo clippy --all-targets -- -D warnings
cargo build

SUBRUN_BIN="${REPO_ROOT}/target/debug/subrun"
read -r -a REQUESTED_BACKENDS <<< "${SUBRUN_SMOKE_BACKENDS:-claude}"
read -r -a BRIDGES <<< "${SUBRUN_SMOKE_BRIDGES:-mcp xml auto}"

BACKENDS=()
for b in "${REQUESTED_BACKENDS[@]}"; do
  if command -v "$b" >/dev/null 2>&1; then
    BACKENDS+=("$b")
  else
    echo "SKIP: backend '$b' not installed on PATH"
  fi
done

if [[ ${#BACKENDS[@]} -eq 0 ]]; then
  echo "ERROR: no requested subscription backends installed (${REQUESTED_BACKENDS[*]})" >&2
  exit 1
fi

primary_backend="${BACKENDS[0]}"
ran_fixtures=0
cli_targets_ran=0
cli_targets_skipped=0

run_fixture() {
  local label="$1"
  shift
  local start_s="$SECONDS"
  echo "--- RUN: $label"
  "$@"
  local elapsed_s=$((SECONDS - start_s))
  echo "--- PASS: $label (${elapsed_s}s)"
  ran_fixtures=$((ran_fixtures + 1))
}

echo "==> Step 2: v0.1 backward-compat text fixtures (backend=${primary_backend}, --mitm-only)"
run_fixture "v0.1 hostile_openai.py (${primary_backend})" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --mitm-only -- python3 fixtures/hostile_openai.py
run_fixture "v0.1 hostile_anthropic.py (${primary_backend})" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --mitm-only -- python3 fixtures/hostile_anthropic.py
run_fixture "v0.1 hostile_node.mjs (${primary_backend})" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --mitm-only -- node fixtures/hostile_node.mjs

echo "==> Step 3: Phase 1 tool-calling and structured JSON fixtures"
for backend in "${BACKENDS[@]}"; do
  for bridge in "${BRIDGES[@]}"; do
    run_fixture "tool_openai.py (${backend}, bridge=${bridge}, stream=false)" \
      "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$bridge" --mitm-only -- \
      python3 fixtures/tool_openai.py
    run_fixture "tool_openai.py (${backend}, bridge=${bridge}, stream=true)" \
      "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$bridge" --mitm-only -- \
      python3 fixtures/tool_openai.py --stream

    run_fixture "tool_node.mjs (${backend}, bridge=${bridge}, stream=false)" \
      "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$bridge" --mitm-only -- \
      node fixtures/tool_node.mjs
    run_fixture "tool_node.mjs (${backend}, bridge=${bridge}, stream=true)" \
      "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$bridge" --mitm-only -- \
      node fixtures/tool_node.mjs --stream

    run_fixture "tool_anthropic.py (${backend}, bridge=${bridge}, stream=false)" \
      "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$bridge" --mitm-only -- \
      python3 fixtures/tool_anthropic.py
    run_fixture "tool_anthropic.py (${backend}, bridge=${bridge}, stream=true)" \
      "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$bridge" --mitm-only -- \
      python3 fixtures/tool_anthropic.py --stream
  done

  json_bridge="auto"
  if [[ " ${BRIDGES[*]} " != *" auto "* ]]; then
    json_bridge="${BRIDGES[0]}"
  fi
  run_fixture "structured_json.py (${backend}, bridge=${json_bridge}, stream=false)" \
    "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$json_bridge" --mitm-only -- \
    python3 fixtures/structured_json.py
  run_fixture "structured_json.py (${backend}, bridge=${json_bridge}, stream=true)" \
    "$SUBRUN_BIN" exec --backend "$backend" --tool-bridge "$json_bridge" --mitm-only -- \
    python3 fixtures/structured_json.py --stream
done

if [[ "$ran_fixtures" -le 0 ]]; then
  echo "ERROR: ran_fixtures is 0; refusing to report success" >&2
  exit 1
fi

echo "==> Step 4: Real CLI target probes (backend=${primary_backend})"
run_cli_probe() {
  local name="$1"
  local install_hint="$2"
  shift 2
  if ! command -v "$name" >/dev/null 2>&1; then
    echo "SKIP: $name not installed (install: $install_hint)"
    cli_targets_skipped=$((cli_targets_skipped + 1))
    return 0
  fi
  local start_s="$SECONDS"
  echo "--- RUN CLI: $name"
  local out
  out="$("$@")"
  if [[ -z "${out//[[:space:]]/}" ]]; then
    echo "ERROR: $name exited 0 with empty output" >&2
    exit 1
  fi
  local elapsed_s=$((SECONDS - start_s))
  echo "--- PASS CLI: $name (${elapsed_s}s): ${out:0:120}"
  cli_targets_ran=$((cli_targets_ran + 1))
}

run_cli_probe "llm" "brew install llm  # or uv tool install llm" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" -- llm -m gpt-4o "Reply with OK."

if command -v mods >/dev/null 2>&1; then
  start_s="$SECONDS"
  echo "--- RUN CLI: mods"
  mods_out="$(printf 'Reply with OK.\n' | "$SUBRUN_BIN" exec --backend "$primary_backend" -- mods --raw)"
  if [[ -z "${mods_out//[[:space:]]/}" ]]; then
    echo "ERROR: mods exited 0 with empty output" >&2
    exit 1
  fi
  echo "--- PASS CLI: mods ($((SECONDS - start_s))s): ${mods_out:0:120}"
  cli_targets_ran=$((cli_targets_ran + 1))
else
  echo "SKIP: mods not installed (install: brew install charmbracelet/tap/mods)"
  cli_targets_skipped=$((cli_targets_skipped + 1))
fi

if command -v aichat >/dev/null 2>&1; then
  aichat_tmp="$(mktemp -d)"
  trap 'rm -rf "$aichat_tmp"' EXIT
  cat > "${aichat_tmp}/config.yaml" <<'EOF'
model: openai:gpt-4o
clients:
  - type: openai
EOF
  start_s="$SECONDS"
  echo "--- RUN CLI: aichat"
  aichat_out="$("$SUBRUN_BIN" exec --backend "$primary_backend" -- env AICHAT_CONFIG_DIR="$aichat_tmp" aichat "Reply with OK.")"
  if [[ -z "${aichat_out//[[:space:]]/}" ]]; then
    echo "ERROR: aichat exited 0 with empty output" >&2
    exit 1
  fi
  echo "--- PASS CLI: aichat ($((SECONDS - start_s))s): ${aichat_out:0:120}"
  cli_targets_ran=$((cli_targets_ran + 1))
  rm -rf "$aichat_tmp"
  trap - EXIT
else
  echo "SKIP: aichat not installed (install: brew install aichat)"
  cli_targets_skipped=$((cli_targets_skipped + 1))
fi

echo "==> Summary: backends=[${BACKENDS[*]}] bridges=[${BRIDGES[*]}] fixtures_passed=${ran_fixtures} cli_targets_ran=${cli_targets_ran} cli_targets_skipped=${cli_targets_skipped}"
