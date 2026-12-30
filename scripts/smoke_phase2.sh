#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

primary_backend="${1:-${SUBRUN_SMOKE_BACKEND:-claude}}"
if ! command -v "$primary_backend" >/dev/null 2>&1; then
  echo "ERROR: backend '$primary_backend' is not installed on PATH" >&2
  exit 1
fi

docker_arch="$(docker info --format '{{.Architecture}}')"
case "$docker_arch" in
  aarch64 | arm64)
    go_arch="arm64"
    ;;
  x86_64 | amd64)
    go_arch="amd64"
    ;;
  *)
    echo "ERROR: unsupported Docker architecture '$docker_arch'" >&2
    exit 1
    ;;
esac

tmp_dir="$(mktemp -d)"
pg_name="subrun-smoke-pg-$$"
artex_name="subrun-smoke-artex-$$"
artex_subrun_pid=""

cleanup() {
  local rc=$?
  if [[ -n "$artex_subrun_pid" ]]; then
    kill -TERM "$artex_subrun_pid" >/dev/null 2>&1 || true
    wait "$artex_subrun_pid" >/dev/null 2>&1 || true
    artex_subrun_pid=""
  fi
  docker rm -f "$artex_name" >/dev/null 2>&1 || true
  docker rm -f "$pg_name" >/dev/null 2>&1 || true
  rm -rf "$tmp_dir"
  return "$rc"
}
trap cleanup EXIT INT TERM

tier3_checks=0
container_checks=0
artex_checks=0

# Build SHA-256 hashes of non-empty host API keys (excluding the dummy key) so containers
# verify non-leakage without ever receiving or logging raw secret values.
compute_host_key_hashes() {
  local hashes=()
  local var val hash
  for var in OPENAI_API_KEY ANTHROPIC_API_KEY GEMINI_API_KEY GOOGLE_API_KEY; do
    val="${!var:-}"
    if [[ -n "$val" && "$val" != "sk-subrun-local" ]]; then
      hash="$(printf '%s' "$val" | shasum -a 256 | awk '{print $1}')"
      hashes+=("$hash")
    fi
  done
  local IFS=,
  printf '%s' "${hashes[*]-}"
}

host_key_hashes="$(compute_host_key_hashes)"

run_check() {
  local bucket="$1"
  local label="$2"
  shift 2
  local start_s="$SECONDS"
  echo "--- RUN: $label"
  "$@"
  local elapsed_s=$((SECONDS - start_s))
  echo "--- PASS: $label (${elapsed_s}s)"
  case "$bucket" in
    tier3) tier3_checks=$((tier3_checks + 1)) ;;
    container) container_checks=$((container_checks + 1)) ;;
    artex) artex_checks=$((artex_checks + 1)) ;;
  esac
}

echo "==> Step 1: cargo test, clippy, build (arch=${docker_arch}, go_arch=${go_arch}, backend=${primary_backend})"
cargo test
cargo clippy --all-targets -- -D warnings
cargo build

SUBRUN_BIN="${REPO_ROOT}/target/debug/subrun"

echo "==> Step 2: Build hostile static Linux fixtures"
(
  cd "${REPO_ROOT}/fixtures/hostile_go"
  go vet ./...
  CGO_ENABLED=0 GOOS=linux GOARCH="$go_arch" go build -o "${tmp_dir}/hostile_go" .
)
chmod 0755 "${tmp_dir}/hostile_go"
go_file_desc="$(file "${tmp_dir}/hostile_go")"
echo "    hostile_go: ${go_file_desc}"
if [[ "$go_file_desc" != *"ELF"* || "$go_file_desc" != *"statically linked"* ]]; then
  echo "ERROR: hostile_go is not a statically linked Linux ELF" >&2
  exit 1
fi

mkdir -p "${tmp_dir}/rust-out"
docker run --rm \
  -v "${REPO_ROOT}/fixtures/hostile_rust:/src:ro" \
  -v "${tmp_dir}/rust-out:/out" \
  -v subrun-smoke-cargo-cache:/usr/local/cargo/registry \
  rust:1-alpine \
  sh -c 'set -eu; host="$(rustc -vV | awk "/^host:/{print \$2}")"; cp -r /src /tmp/build && cd /tmp/build && RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target "$host" --target-dir /tmp/target && cp "/tmp/target/${host}/release/hostile_rust" /out/hostile_rust'
chmod 0755 "${tmp_dir}/rust-out/hostile_rust"
rust_file_desc="$(file "${tmp_dir}/rust-out/hostile_rust")"
echo "    hostile_rust: ${rust_file_desc}"
if [[ "$rust_file_desc" != *"ELF"* || "$rust_file_desc" != *"statically linked"* ]]; then
  echo "ERROR: hostile_rust is not a statically linked Linux ELF" >&2
  exit 1
fi

echo "==> Step 3: macOS Tier 3 hook live checks (backend=${primary_backend}, --mitm-only)"
run_check tier3 "Python certifi hook ignores SSL_CERT_FILE removal and completes HTTPS request" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --mitm-only -- python3 -c '
import json, os, ssl, urllib.request, certifi

initial_where = certifi.where()
assert initial_where.endswith("subrun-ca-bundle.pem"), f"unexpected certifi.where(): {initial_where}"
os.environ.pop("SSL_CERT_FILE", None)
after_where = certifi.where()
assert after_where.endswith("subrun-ca-bundle.pem"), f"certifi lost hook after unsetting SSL_CERT_FILE: {after_where}"

api_key = os.environ.get("OPENAI_API_KEY", "")
is_dummy = api_key == "sk-subrun-local"
print(f"api_key_is_dummy={str(is_dummy).lower()}")
assert is_dummy, "OPENAI_API_KEY is not dummy key"

ctx = ssl.create_default_context(cafile=after_where)
payload = json.dumps({
    "model": "gpt-4o",
    "messages": [{"role": "user", "content": "Reply with exactly OK_PY_TIER3."}],
}).encode("utf-8")
req = urllib.request.Request(
    "https://api.openai.com/v1/chat/completions",
    data=payload,
    method="POST",
    headers={"Authorization": f"Bearer {api_key}", "Content-Type": "application/json"},
)
with urllib.request.urlopen(req, context=ctx, timeout=120) as resp:
    assert resp.status == 200, f"unexpected status {resp.status}"
    data = json.loads(resp.read().decode("utf-8"))
content = data["choices"][0]["message"]["content"].strip()
assert content, "empty reply"
print(f"python_tier3 status=200 reply={content}")
'

run_check tier3 "Python --no-tier3-hooks opt-out disables certifi and NODE_OPTIONS hooks" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --mitm-only --no-tier3-hooks -- python3 -c '
import os, certifi

where = certifi.where()
assert not where.endswith("subrun-ca-bundle.pem"), f"unexpected hooked certifi path: {where}"
node_opts = os.environ.get("NODE_OPTIONS", "")
assert "subrun-node-hook.cjs" not in node_opts, f"unexpected node hook in NODE_OPTIONS: {node_opts}"
print("tier3_opt_out=ok")
'

# shellcheck disable=SC2016
run_check tier3 "Node preload preserves NODE_OPTIONS and sets sentinel symbol" \
  env NODE_OPTIONS="--max-old-space-size=256" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --mitm-only -- node -e '
const opts = process.env.NODE_OPTIONS || "";
if (!opts.includes("--max-old-space-size=256")) {
  throw new Error(`lost existing NODE_OPTIONS: ${opts}`);
}
if (!opts.includes("--require") || !opts.includes("subrun-node-hook.cjs")) {
  throw new Error(`missing preload hook in NODE_OPTIONS: ${opts}`);
}
if (/  /.test(opts)) {
  throw new Error(`duplicate spaces in NODE_OPTIONS: ${JSON.stringify(opts)}`);
}
if (globalThis[Symbol.for("subrun.nodeHookInstalled")] !== true) {
  throw new Error("subrun.nodeHookInstalled sentinel is not true");
}
console.log("node_tier3=ok");
'

run_check tier3 "Electron flags inject deterministic proxy and valid SPKI pin" \
  "$SUBRUN_BIN" exec --backend "$primary_backend" --electron -- python3 -c '
import base64, sys

argv = sys.argv[1:]
proxy_idx = [i for i, a in enumerate(argv) if a.startswith("--proxy-server=http://127.0.0.1:")]
bypass_idx = [i for i, a in enumerate(argv) if a == "--proxy-bypass-list=127.0.0.1;localhost"]
spki_idx = [i for i, a in enumerate(argv) if a.startswith("--ignore-certificate-errors-spki-list=")]

assert len(proxy_idx) == 1, f"missing/duplicate --proxy-server in {argv}"
assert len(bypass_idx) == 1, f"missing/duplicate --proxy-bypass-list in {argv}"
assert len(spki_idx) == 1, f"missing/duplicate --ignore-certificate-errors-spki-list in {argv}"
assert proxy_idx[0] < bypass_idx[0] < spki_idx[0], f"non-deterministic flag order: {argv}"

pin = argv[spki_idx[0]].split("=", 1)[1]
assert len(pin) == 44 and pin.endswith("="), f"unexpected SPKI pin format: {pin}"
raw = base64.b64decode(pin.encode("ascii"), validate=True)
assert len(raw) == 32, f"decoded SPKI pin length {len(raw)} != 32"
print("electron_flags=ok spki_len=44")
'

echo "==> Step 4: Kali container transparent interception checks (kalilinux/kali-rolling:latest)"
# Poison OPENAI_BASE_URL and HTTPS_PROXY to prove Go (Proxy: nil) and Rust (no_proxy())
# rely strictly on transparent port-443 iptables DNAT interception.
# shellcheck disable=SC2016
kali_verify_script='
set -eu
check_dummy() {
  label="$1"
  val="$2"
  if [ "$val" = "sk-subrun-local" ]; then
    echo "${label}_is_dummy=true"
  else
    echo "${label}_is_dummy=false"
    exit 1
  fi
  if [ -n "${SUBRUN_HOST_KEY_HASHES:-}" ]; then
    h="$(printf "%s" "$val" | sha256sum | awk "{print \$1}")"
    case ",${SUBRUN_HOST_KEY_HASHES}," in
      *",${h},"*)
        echo "host_key_leak=true"
        exit 1
        ;;
    esac
  fi
}
check_dummy openai "${OPENAI_API_KEY:-}"
check_dummy anthropic "${ANTHROPIC_API_KEY:-}"
check_dummy gemini "${GEMINI_API_KEY:-}"
echo "host_key_leak=false"
exec "$1"
'

run_check container "Kali static Go (Proxy: nil) transparent interception" \
  "$SUBRUN_BIN" container --backend "$primary_backend" -- \
  --rm \
  -e OPENAI_BASE_URL=http://127.0.0.1:1/bad \
  -e HTTPS_PROXY=http://127.0.0.1:1 \
  -e HTTP_PROXY=http://127.0.0.1:1 \
  -e "SUBRUN_HOST_KEY_HASHES=${host_key_hashes}" \
  -v "${tmp_dir}/hostile_go:/usr/local/bin/hostile_go:ro" \
  kalilinux/kali-rolling:latest \
  sh -c "$kali_verify_script" -- /usr/local/bin/hostile_go

run_check container "Kali static Rust (no_proxy()) transparent interception" \
  "$SUBRUN_BIN" container --backend "$primary_backend" -- \
  --rm \
  -e OPENAI_BASE_URL=http://127.0.0.1:1/bad \
  -e HTTPS_PROXY=http://127.0.0.1:1 \
  -e HTTP_PROXY=http://127.0.0.1:1 \
  -e "SUBRUN_HOST_KEY_HASHES=${host_key_hashes}" \
  -v "${tmp_dir}/rust-out/hostile_rust:/usr/local/bin/hostile_rust:ro" \
  kalilinux/kali-rolling:latest \
  sh -c "$kali_verify_script" -- /usr/local/bin/hostile_rust

echo "==> Step 5: Unmodified ARTEX transparent verification"
run_check artex "Unmodified artex-worker:local (uid 10001) direct port-443 AI call" \
  "$SUBRUN_BIN" container --backend "$primary_backend" -- \
  --rm \
  -e OPENAI_BASE_URL=http://127.0.0.1:1/bad \
  -e HTTPS_PROXY=http://127.0.0.1:1 \
  -e HTTP_PROXY=http://127.0.0.1:1 \
  -e "SUBRUN_HOST_KEY_HASHES=${host_key_hashes}" \
  --entrypoint python3 \
  artex-worker:local -c '
import hashlib, json, os, urllib.request

uid = os.getuid()
print(f"worker_uid={uid}")
assert uid == 10001, f"expected non-root uid 10001, got {uid}"

host_hashes = {h for h in os.environ.get("SUBRUN_HOST_KEY_HASHES", "").split(",") if h}
for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY"):
    val = os.environ.get(name, "")
    is_dummy = val == "sk-subrun-local"
    print(f"{name.lower()}_is_dummy={str(is_dummy).lower()}")
    assert is_dummy, f"{name} is not dummy key"
    if host_hashes:
        digest = hashlib.sha256(val.encode("utf-8")).hexdigest()
        assert digest not in host_hashes, f"{name} matched a host key hash"
print("host_key_leak=false")

api_key = os.environ.get("OPENAI_API_KEY", "")
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
payload = json.dumps({
    "model": "gpt-4o",
    "messages": [{"role": "user", "content": "Reply with exactly OK_ARTEX_WORKER."}],
}).encode("utf-8")
req = urllib.request.Request(
    "https://api.openai.com/v1/chat/completions",
    data=payload,
    method="POST",
    headers={
        "Authorization": f"Bearer {api_key}",
        "Content-Type": "application/json",
    },
)
with opener.open(req, timeout=120) as resp:
    assert resp.status == 200, f"unexpected status {resp.status}"
    data = json.loads(resp.read().decode("utf-8"))
content = data["choices"][0]["message"]["content"].strip()
assert content, "empty reply"
print(f"artex_worker status=200 reply={content}")
'

echo "--- Checking postgres:16-alpine availability for unmodified artex:local"
pg_ready=false
if docker image inspect postgres:16-alpine >/dev/null 2>&1; then
  pg_ready=true
elif docker pull postgres:16-alpine >/dev/null 2>&1; then
  pg_ready=true
fi

if [[ "$pg_ready" == "true" ]]; then
  # shellcheck disable=SC2016
  run_check artex "Unmodified artex:local boots with ephemeral Postgres inside subrun container" \
    bash -c '
      set -euo pipefail
      pg_name="$1"
      artex_name="$2"
      subrun_bin="$3"
      backend="$4"
      log_file="$5"

      pg_bind="127.0.0.1:0:5432"
      docker run -d --rm --name "$pg_name" \
        -p "$pg_bind" \
        -e POSTGRES_USER=artex \
        -e POSTGRES_PASSWORD=smoke \
        -e POSTGRES_DB=artex \
        postgres:16-alpine >/dev/null

      for _ in $(seq 1 30); do
        if docker exec "$pg_name" pg_isready -U artex -d artex >/dev/null 2>&1; then
          break
        fi
        sleep 1
      done
      docker exec "$pg_name" pg_isready -U artex -d artex >/dev/null

      pg_port="$(docker port "$pg_name" 5432/tcp | head -n1 | awk -F: "{print \$NF}")"
      if [[ -z "$pg_port" ]]; then
        echo "ERROR: failed to read ephemeral Postgres port" >&2
        exit 1
      fi

      # Test whether host.docker.internal reaches host loopback; fall back to 0.0.0.0 binding if needed.
      probe_rc=0
      docker run --rm curlimages/curl:8.17.0 -s --connect-timeout 2 --max-time 2 "http://host.docker.internal:${pg_port}" >/dev/null 2>&1 || probe_rc=$?
      if [[ "$probe_rc" -eq 7 || "$probe_rc" -eq 28 ]]; then
        docker rm -f "$pg_name" >/dev/null 2>&1 || true
        docker run -d --rm --name "$pg_name" \
          -p "0.0.0.0:0:5432" \
          -e POSTGRES_USER=artex \
          -e POSTGRES_PASSWORD=smoke \
          -e POSTGRES_DB=artex \
          postgres:16-alpine >/dev/null
        for _ in $(seq 1 30); do
          if docker exec "$pg_name" pg_isready -U artex -d artex >/dev/null 2>&1; then
            break
          fi
          sleep 1
        done
        pg_port="$(docker port "$pg_name" 5432/tcp | head -n1 | awk -F: "{print \$NF}")"
      fi

      "$subrun_bin" container --backend "$backend" -- \
        --rm --name "$artex_name" \
        -e ARTEX_ALLOW_UNISOLATED=1 \
        -e "ARTEX_PG_DSN=postgres://artex:smoke@host.docker.internal:${pg_port}/artex?sslmode=disable" \
        artex:local -data /tmp/artex-smoke -addr 127.0.0.1:8787 -proxy "" \
        >"$log_file" 2>&1 &
      artex_pid=$!

      stop_artex() {
        kill -TERM "$artex_pid" >/dev/null 2>&1 || true
        wait "$artex_pid" >/dev/null 2>&1 || true
        docker rm -f "$artex_name" >/dev/null 2>&1 || true
      }
      trap stop_artex EXIT

      ready=false
      for _ in $(seq 1 40); do
        if ! kill -0 "$artex_pid" >/dev/null 2>&1; then
          echo "ERROR: subrun container for artex:local exited early" >&2
          cat "$log_file" >&2
          exit 1
        fi
        if docker container inspect "$artex_name" >/dev/null 2>&1; then
          code="$(docker run --rm --network="container:${artex_name}" curlimages/curl:8.17.0 -s -o /dev/null -w "%{http_code}" --max-time 2 http://127.0.0.1:8787/ || true)"
          if [[ -n "$code" && "$code" != "000" ]]; then
            echo "artex_http_status=${code}"
            ready=true
            break
          fi
        fi
        sleep 1
      done

      if [[ "$ready" != "true" ]]; then
        echo "ERROR: artex:local did not start listening on :8787 within 40s" >&2
        cat "$log_file" >&2
        exit 1
      fi

      docker exec "$artex_name" sh -c "
        [ \"\${OPENAI_API_KEY:-}\" = \"sk-subrun-local\" ] && echo openai_is_dummy=true || { echo openai_is_dummy=false; exit 1; }
        [ \"\${ANTHROPIC_API_KEY:-}\" = \"sk-subrun-local\" ] && echo anthropic_is_dummy=true || { echo anthropic_is_dummy=false; exit 1; }
        [ \"\${GEMINI_API_KEY:-}\" = \"sk-subrun-local\" ] && echo gemini_is_dummy=true || { echo gemini_is_dummy=false; exit 1; }
      "
      llm_test_status="$(docker run --rm --network="container:${artex_name}" curlimages/curl:8.17.0 -s -o /dev/null -w "%{http_code}" --max-time 5 -X POST http://127.0.0.1:8787/api/llm/test || true)"
      echo "artex_llm_test_probe_status=${llm_test_status} (401/403/404 indicates interactive UI admin setup required; transparent startup + dummy-key isolation + DB boot verified)"

      stop_artex
      trap - EXIT
    ' -- "$pg_name" "$artex_name" "$SUBRUN_BIN" "$primary_backend" "${tmp_dir}/artex-subrun.log"
  docker rm -f "$pg_name" >/dev/null 2>&1 || true
else
  echo "SKIP: postgres:16-alpine unavailable; artex:local DB boot check skipped"
fi

echo "==> Step 6: Zero leaked sidecars gate"
leaked="$(docker ps -a --filter 'name=subrun-net-' --format '{{.Names}}')"
if [[ -n "$leaked" ]]; then
  echo "ERROR: leaked sidecar containers found: ${leaked}" >&2
  exit 1
fi
leftover_artex="$(docker ps -a --filter "name=${artex_name}" --format '{{.Names}}')"
leftover_pg="$(docker ps -a --filter "name=${pg_name}" --format '{{.Names}}')"
if [[ -n "$leftover_artex" || -n "$leftover_pg" ]]; then
  echo "ERROR: leftover smoke containers found: artex=${leftover_artex} pg=${leftover_pg}" >&2
  exit 1
fi

echo "==> Summary: backend=${primary_backend} tier3_checks=${tier3_checks} container_checks=${container_checks} artex_checks=${artex_checks} leaked_sidecars=0"
