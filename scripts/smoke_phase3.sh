#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

tmp_dir="$(mktemp -d)"
cleanup() {
  local rc=$?
  rm -rf "$tmp_dir"
  return "$rc"
}
trap cleanup EXIT INT TERM

passed_checks=0

run_check() {
  local label="$1"
  shift
  local start_s="$SECONDS"
  echo "--- RUN: $label"
  "$@"
  local elapsed_s=$((SECONDS - start_s))
  echo "--- PASS: $label (${elapsed_s}s)"
  passed_checks=$((passed_checks + 1))
}

echo "==> Step 1: cargo test, clippy, build, and Node bridge tests"
run_check "cargo test" cargo test
run_check "cargo clippy" cargo clippy --all-targets -- -D warnings
run_check "cargo build" cargo build
run_check "node bridge tests" bash -c 'node --test extensions/subrun-lm-bridge/test/server.test.mjs && test ! -e extensions/subrun-lm-bridge/node_modules'

SUBRUN_BIN="${REPO_ROOT}/target/debug/subrun"

installed_backends=()
for b in claude copilot agy; do
  if command -v "$b" >/dev/null 2>&1; then
    installed_backends+=("$b")
  fi
done
if [[ "${#installed_backends[@]}" -eq 0 ]]; then
  echo "ERROR: none of claude, copilot, or agy is installed on PATH" >&2
  exit 1
fi
echo "==> Detected live CLI backends: ${installed_backends[*]}"

echo "==> Step 2: Live 2-turn warm COBALT recall per installed backend"
warm_recall_py='
import json, os, urllib.request

base = os.environ["OPENAI_BASE_URL"].rstrip("/")
key = os.environ["OPENAI_API_KEY"]

def chat(messages, model="gpt-4o"):
    payload = json.dumps({
        "model": model,
        "stream": False,
        "messages": messages,
    }).encode("utf-8")
    req = urllib.request.Request(
        f"{base}/chat/completions",
        data=payload,
        method="POST",
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
        },
    )
    with urllib.request.urlopen(req, timeout=120) as resp:
        assert resp.status == 200, f"expected HTTP 200, got {resp.status}"
        return json.loads(resp.read().decode("utf-8"))

m1 = {"role": "user", "content": "Remember the secret word COBALT. Reply with exactly SAVED."}
r1 = chat([m1])
a1 = r1["choices"][0]["message"]["content"]
assert a1 is not None and len(a1.strip()) > 0, f"empty Turn 1 reply: {r1}"

r2 = chat([
    m1,
    {"role": "assistant", "content": a1},
    {"role": "user", "content": "What was the secret word I asked you to remember? Reply with just the word."},
])
a2 = r2["choices"][0]["message"]["content"] or ""
print(f"turn1={a1.strip()!r} turn2={a2.strip()!r}")
assert "COBALT" in a2.upper(), f"Turn 2 did not recall COBALT: {a2!r}"
'

warm_check() {
  local backend="$1"
  local stderr_log="${tmp_dir}/warm-${backend}.stderr"
  env RUST_LOG=subrun=debug "$SUBRUN_BIN" exec --backend "$backend" --verbose -- python3 -c "$warm_recall_py" 2>"$stderr_log"
  if ! grep -q "reusing warm" "$stderr_log"; then
    echo "ERROR: expected 'reusing warm' debug log for backend=${backend}" >&2
    cat "$stderr_log" >&2
    return 1
  fi
  grep -m1 "reusing warm" "$stderr_log"
}

for b in "${installed_backends[@]}"; do
  run_check "2-turn warm COBALT recall on ${b}" warm_check "$b"
done

echo "==> Step 3: Config-driven pre-stream failover and direct alias routing"
live_cli="${installed_backends[0]}"
smoke_cfg="${tmp_dir}/smoke-config.json"
cat >"$smoke_cfg" <<EOF
{
  "pool": ["vscode-lm", "${live_cli}"],
  "vscode_lm": {
    "url": "http://127.0.0.1:1/v1/chat/completions",
    "token": "smoke-token"
  },
  "aliases": {
    "gpt-4o": { "backend": "vscode-lm", "model": "gpt-4o" },
    "smoke-alias": { "backend": "${live_cli}", "model": "default" }
  }
}
EOF

single_turn_py='
import json, os, sys, urllib.request

model = sys.argv[1]
base = os.environ["OPENAI_BASE_URL"].rstrip("/")
key = os.environ["OPENAI_API_KEY"]
payload = json.dumps({
    "model": model,
    "stream": False,
    "messages": [{"role": "user", "content": "Reply with exactly OK_SMOKE."}],
}).encode("utf-8")
req = urllib.request.Request(
    f"{base}/chat/completions",
    data=payload,
    method="POST",
    headers={
        "Authorization": f"Bearer {key}",
        "Content-Type": "application/json",
    },
)
with urllib.request.urlopen(req, timeout=120) as resp:
    assert resp.status == 200, f"expected HTTP 200, got {resp.status}"
    data = json.loads(resp.read().decode("utf-8"))
content = (data["choices"][0]["message"]["content"] or "").strip()
assert content, f"empty reply for model={model}: {data}"
print(f"model={model} status=200 reply={content!r}")
'

failover_check() {
  local stderr_log="${tmp_dir}/failover.stderr"
  env RUST_LOG=subrun=debug "$SUBRUN_BIN" exec --config "$smoke_cfg" --verbose -- \
    python3 -c "$single_turn_py" "gpt-4o" 2>"$stderr_log"
  if ! grep -q "failing over" "$stderr_log"; then
    echo "ERROR: expected pre-stream failover debug log from vscode-lm to ${live_cli}" >&2
    cat "$stderr_log" >&2
    return 1
  fi
  grep -m1 "failing over" "$stderr_log"
}

strip_ansi() {
  python3 -c 'import re, sys; print(re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", sys.stdin.read()), end="")'
}

alias_direct_check() {
  local stderr_log="${tmp_dir}/alias-direct.stderr"
  local clean_log="${tmp_dir}/alias-direct.clean"
  env RUST_LOG=subrun=debug "$SUBRUN_BIN" exec --config "$smoke_cfg" --verbose -- \
    python3 -c "$single_turn_py" "smoke-alias" 2>"$stderr_log"
  strip_ansi <"$stderr_log" >"$clean_log"
  if ! grep -q "pool attempting backend backend=${live_cli} " "$clean_log"; then
    echo "ERROR: expected direct routing attempt to backend=${live_cli} for smoke-alias" >&2
    cat "$clean_log" >&2
    return 1
  fi
  if grep -Eq "pool attempting backend backend=vscode-lm|failing over|127\.0\.0\.1:1" "$clean_log"; then
    echo "ERROR: smoke-alias unexpectedly attempted or failed over on vscode-lm" >&2
    cat "$clean_log" >&2
    return 1
  fi
  grep -m1 "pool attempting backend" "$clean_log"
}

run_check "pre-stream failover from dead vscode-lm (127.0.0.1:1) to ${live_cli}" failover_check
run_check "direct alias routing (smoke-alias -> ${live_cli}, zero vscode-lm attempts)" alias_direct_check

echo "==> Step 4: CLI --pool shorthand live check"
pool_arg="$(IFS=,; echo "${installed_backends[*]}")"
run_check "subrun exec --pool ${pool_arg}" \
  "$SUBRUN_BIN" exec --pool "$pool_arg" -- python3 -c "$single_turn_py" "gpt-4o"

echo "==> Summary: passed_checks=${passed_checks} live_backends=${pool_arg}"
