#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

primary_backend="${1:-${SUBRUN_SMOKE_BACKEND:-claude}}"
if ! command -v "$primary_backend" >/dev/null 2>&1; then
  echo "ERROR: backend '$primary_backend' is not installed on PATH" >&2
  exit 1
fi

tmp_dir="$(mktemp -d)"
serve_pid=""
stdio_bridge_pid=""
unix_bridge_pid=""
kali_serve_pid=""
kali_neg_name="subrun-smoke-p4-kali-neg-$$"
kali_pos_name="subrun-smoke-p4-kali-pos-$$"
netshoot_name="subrun-smoke-p4-netshoot-$$"

stop_pid() {
  local pid="$1"
  local grace_tenths="${2:-50}"
  if [[ -z "$pid" ]]; then
    return 0
  fi
  if kill -0 "$pid" >/dev/null 2>&1; then
    kill -INT "$pid" >/dev/null 2>&1 || true
    for _ in $(seq 1 "$grace_tenths"); do
      if ! kill -0 "$pid" >/dev/null 2>&1; then
        break
      fi
      sleep 0.1
    done
    if kill -0 "$pid" >/dev/null 2>&1; then
      kill -KILL "$pid" >/dev/null 2>&1 || true
    fi
  fi
  wait "$pid" >/dev/null 2>&1 || true
}

cleanup() {
  local rc=$?
  stop_pid "$stdio_bridge_pid" 30
  stdio_bridge_pid=""
  stop_pid "$unix_bridge_pid" 30
  unix_bridge_pid=""
  stop_pid "$kali_serve_pid" 50
  kali_serve_pid=""
  stop_pid "$serve_pid" 50
  serve_pid=""
  docker rm -f "$kali_neg_name" "$kali_pos_name" "$netshoot_name" >/dev/null 2>&1 || true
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

alloc_ports() {
  local count="$1"
  python3 - "$count" <<'PY'
import socket, sys
n = int(sys.argv[1])
socks = []
ports = []
try:
    for _ in range(n):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.bind(("127.0.0.1", 0))
        ports.append(str(s.getsockname()[1]))
        socks.append(s)
finally:
    for s in socks:
        s.close()
print(" ".join(ports))
PY
}

wait_tcp() {
  local host="$1"
  local port="$2"
  local timeout_s="${3:-10}"
  local label="$4"
  python3 - "$host" "$port" "$timeout_s" "$label" <<'PY'
import socket, sys, time
host, port, timeout_s, label = sys.argv[1], int(sys.argv[2]), float(sys.argv[3]), sys.argv[4]
deadline = time.monotonic() + timeout_s
last_err = None
while time.monotonic() < deadline:
    try:
        with socket.create_connection((host, port), timeout=0.2):
            sys.exit(0)
    except OSError as exc:
        last_err = exc
        time.sleep(0.1)
sys.stderr.write(f"ERROR: timed out waiting for {label} at {host}:{port}: {last_err}\n")
sys.exit(1)
PY
}

wait_healthz() {
  local port="$1"
  local pid="$2"
  local stderr_log="$3"
  local i
  for i in $(seq 1 100); do
    if ! kill -0 "$pid" >/dev/null 2>&1; then
      echo "ERROR: subrun serve exited early before /healthz became ready" >&2
      cat "$stderr_log" >&2 || true
      return 1
    fi
    if python3 - "$port" <<'PY' >/dev/null 2>&1
import json, sys, urllib.request
with urllib.request.urlopen(f"http://127.0.0.1:{sys.argv[1]}/healthz", timeout=1) as resp:
    data = json.loads(resp.read().decode("utf-8"))
    assert resp.status == 200 and data.get("status") == "ok"
PY
    then
      return 0
    fi
    sleep 0.1
  done
  echo "ERROR: timed out waiting for /healthz on 127.0.0.1:${port}" >&2
  cat "$stderr_log" >&2 || true
  return 1
}

stream_mitm_check() {
  local proxy_port="$1"
  local ca_bundle="$2"
  local expected_tag="$3"
  python3 - "$proxy_port" "$ca_bundle" "$expected_tag" <<'PY'
import json, os, ssl, sys, urllib.request

proxy_port, ca_bundle, expected_tag = sys.argv[1], sys.argv[2], sys.argv[3]
os.environ["HTTPS_PROXY"] = f"http://127.0.0.1:{proxy_port}"
os.environ["SSL_CERT_FILE"] = ca_bundle
os.environ["OPENAI_API_KEY"] = "sk-subrun-local"

ctx = ssl.create_default_context(cafile=ca_bundle)
opener = urllib.request.build_opener(
    urllib.request.ProxyHandler({"https": os.environ["HTTPS_PROXY"]}),
    urllib.request.HTTPSHandler(context=ctx),
)
payload = json.dumps({
    "model": "gpt-4o",
    "stream": True,
    "messages": [{"role": "user", "content": f"Reply with exactly {expected_tag}."}],
}).encode("utf-8")
req = urllib.request.Request(
    "https://api.openai.com/v1/chat/completions",
    data=payload,
    method="POST",
    headers={
        "Authorization": f"Bearer {os.environ['OPENAI_API_KEY']}",
        "Content-Type": "application/json",
    },
)
seen_done = False
chunks = 0
text_parts = []
with opener.open(req, timeout=120) as resp:
    assert resp.status == 200, f"expected HTTP 200, got {resp.status}"
    for raw_line in resp:
        line = raw_line.decode("utf-8", errors="replace").strip()
        if not line.startswith("data:"):
            continue
        data = line[len("data:"):].strip()
        if data == "[DONE]":
            seen_done = True
            break
        event = json.loads(data)
        chunks += 1
        for choice in event.get("choices", []):
            delta = choice.get("delta", {})
            content = delta.get("content")
            if content:
                text_parts.append(content)
full_text = "".join(text_parts).strip()
print(f"stream_mitm status=200 chunks={chunks} done={str(seen_done).lower()} reply={full_text!r}")
assert seen_done, "missing SSE data: [DONE]"
assert full_text, "empty streamed response"
PY
}

echo "==> Step 1: Quality gates and script syntax checks"
run_check "cargo test" cargo test
run_check "cargo clippy" cargo clippy --all-targets -- -D warnings
run_check "cargo build" cargo build
run_check "node bridge tests" bash -c 'node --test --test-timeout=15000 extensions/subrun-lm-bridge/test/server.test.mjs && test ! -e extensions/subrun-lm-bridge/node_modules'
run_check "shell syntax checks" bash -c 'bash -n deploy/qubes/proxyvm-redirect.sh deploy/qubes/install-guest-ca.sh scripts/smoke_phase4.sh && sh -n deploy/qubes/qubes-rpc/subrun.Proxy'

SUBRUN_BIN="${REPO_ROOT}/target/debug/subrun"

echo "==> Step 2: Start live subrun serve (backend=${primary_backend})"
read -r http_port mitm_port trans_port stdio_bridge_port unix_bridge_port kali_http_port kali_mitm_port kali_trans_port <<<"$(alloc_ports 8)"
mkdir -m 0700 "${tmp_dir}/sock"
sock_path="${tmp_dir}/sock/subrun.sock"
serve_stderr="${tmp_dir}/serve.stderr"

"$SUBRUN_BIN" serve \
  --backend "$primary_backend" \
  --ca-dir "${tmp_dir}/ca" \
  --bind "127.0.0.1:${http_port}" \
  --mitm-bind "127.0.0.1:${mitm_port}" \
  --transparent-bind "127.0.0.1:${trans_port}" \
  --unix-bind "$sock_path" \
  --unix-mode 0600 \
  --unix-target mitm \
  >"${tmp_dir}/serve.stdout" 2>"$serve_stderr" &
serve_pid=$!

wait_healthz "$http_port" "$serve_pid" "$serve_stderr"
run_check "verify unix socket 0o600 and public-only CA cert" python3 - "$sock_path" "${tmp_dir}/ca/subrun-ca.pem" <<'PY'
import os, stat, sys
sock_path, ca_pem = sys.argv[1], sys.argv[2]
st = os.lstat(sock_path)
assert stat.S_ISSOCK(st.st_mode), f"not a unix socket: {sock_path}"
mode = stat.S_IMODE(st.st_mode)
assert mode == 0o600, f"expected socket mode 0o600, got {oct(mode)}"
with open(ca_pem, "r", encoding="utf-8") as fh:
    pem = fh.read()
assert "-----BEGIN CERTIFICATE-----" in pem, "missing CERTIFICATE marker in subrun-ca.pem"
assert "PRIVATE KEY" not in pem.upper(), "PRIVATE KEY unexpectedly found in subrun-ca.pem"
print(f"unix_socket_mode={oct(mode)} ca_pem_public_only=true")
PY

echo "==> Step 3: Live Check A — bridge-listen <-> bridge-stdio <-> ${primary_backend} streaming TLS MITM"
check_a_stdio() {
  local exec_cmd="'${SUBRUN_BIN}' bridge-stdio --connect 127.0.0.1:${mitm_port}"
  "$SUBRUN_BIN" bridge-listen \
    --bind "127.0.0.1:${stdio_bridge_port}" \
    --max-connections 8 \
    --exec "$exec_cmd" \
    >"${tmp_dir}/stdio-bridge.stdout" 2>"${tmp_dir}/stdio-bridge.stderr" &
  stdio_bridge_pid=$!
  wait_tcp 127.0.0.1 "$stdio_bridge_port" 5 "stdio bridge-listen"
  stream_mitm_check "$stdio_bridge_port" "${tmp_dir}/ca/subrun-ca-bundle.pem" "OK_STDIO"
  stop_pid "$stdio_bridge_pid" 30
  stdio_bridge_pid=""

  local pattern="bridge-stdio --connect 127.0.0.1:${mitm_port}"
  for _ in $(seq 1 30); do
    if ! pgrep -f "$pattern" >/dev/null 2>&1; then
      echo "lingering_bridge_stdio=0"
      return 0
    fi
    sleep 0.1
  done
  echo "ERROR: lingering bridge-stdio child processes found:" >&2
  pgrep -af "$pattern" >&2 || true
  return 1
}
run_check "Check A: QUBE-02 stdio/qrexec streaming TLS MITM + clean reap" check_a_stdio

echo "==> Step 4: Live Check B — --unix-bind <-> --unix-connect <-> ${primary_backend} streaming TLS MITM"
check_b_unix() {
  "$SUBRUN_BIN" bridge-listen \
    --bind "127.0.0.1:${unix_bridge_port}" \
    --max-connections 8 \
    --unix-connect "$sock_path" \
    >"${tmp_dir}/unix-bridge.stdout" 2>"${tmp_dir}/unix-bridge.stderr" &
  unix_bridge_pid=$!
  wait_tcp 127.0.0.1 "$unix_bridge_port" 5 "unix bridge-listen"
  stream_mitm_check "$unix_bridge_port" "${tmp_dir}/ca/subrun-ca-bundle.pem" "OK_UNIX"
  stop_pid "$unix_bridge_pid" 30
  unix_bridge_pid=""
}
run_check "Check B: QUBE-02 unix socket streaming TLS MITM" check_b_unix

echo "==> Step 5: Live Check C — untrusting TLS client /healthz diagnostics"
check_c_diag() {
  env -u SSL_CERT_FILE -u SSL_CERT_DIR -u REQUESTS_CA_BUNDLE \
    python3 - "$trans_port" "$http_port" <<'PY'
import json, socket, ssl, sys, time, urllib.request

trans_port, http_port = int(sys.argv[1]), int(sys.argv[2])
ctx = ssl.create_default_context()
failed = False
try:
    with socket.create_connection(("127.0.0.1", trans_port), timeout=5) as raw:
        with ctx.wrap_socket(raw, server_hostname="api.anthropic.com"):
            pass
except ssl.SSLError as exc:
    failed = True
    print(f"untrusted_client_rejected=true err={type(exc).__name__}")
assert failed, "expected strict TLS client to reject ephemeral subrun CA"

allowed_cats = {"unknown_ca", "certificate_unknown", "bad_certificate"}
deadline = time.monotonic() + 3.0
last_body = ""
while time.monotonic() < deadline:
    with urllib.request.urlopen(f"http://127.0.0.1:{http_port}/healthz", timeout=2) as resp:
        assert resp.status == 200
        raw = resp.read().decode("utf-8")
    last_body = raw
    data = json.loads(raw)
    assert data.get("status") == "ok"
    diag = data.get("tls_diagnostics", {})
    if diag.get("total_failures", 0) >= 1:
        assert "sk-subrun-local" not in raw, "dummy key leaked in /healthz"
        assert "private key" not in raw.lower(), "private key marker leaked in /healthz"
        recent = diag.get("recent", [])
        matching = [
            e for e in recent
            if e.get("host") == "api.anthropic.com"
            and e.get("category") in allowed_cats
            and "subrun-ca.pem" in e.get("remediation", "")
        ]
        if matching:
            print(f"healthz_diag total={diag['total_failures']} host={matching[-1]['host']} category={matching[-1]['category']}")
            sys.exit(0)
    time.sleep(0.1)
sys.stderr.write(f"ERROR: /healthz did not record expected diagnostic; last={last_body}\n")
sys.exit(1)
PY

  python3 - "$http_port" "$primary_backend" "$serve_stderr" <<'PY'
import json, re, sys, urllib.request
http_port, backend, stderr_path = sys.argv[1], sys.argv[2], sys.argv[3]
with urllib.request.urlopen(f"http://127.0.0.1:{http_port}/healthz", timeout=2) as resp:
    data = json.loads(resp.read().decode("utf-8"))
assert data.get("status") == "ok"
assert data.get("backend") == backend, f"expected backend={backend}, got {data.get('backend')}"
with open(stderr_path, "r", encoding="utf-8", errors="replace") as fh:
    clean = re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", fh.read())
matches = [
    line for line in clean.splitlines()
    if "WARN" in line and "api.anthropic.com" in line and "subrun-ca.pem" in line
]
assert matches, f"expected WARN line with api.anthropic.com and subrun-ca.pem in serve stderr:\n{clean}"
print(f"stderr_warn_line={matches[-1]}")
PY
}
run_check "Check C: QUBE-03 untrusting TLS client /healthz + WARN diagnostics" check_c_diag

echo "==> Step 6: Live Check D — Kali install-guest-ca.sh negative + positive trust"
check_d_kali() {
  local fake_key="${tmp_dir}/fake-key.pem"
  cat >"$fake_key" <<'EOF'
-----BEGIN PRIVATE KEY-----
DUMMY_NOT_A_REAL_KEY_FOR_NEGATIVE_TEST
-----END PRIVATE KEY-----
EOF

  # Negative test: bare Kali container rejects PRIVATE KEY input without writing trust files.
  docker run --rm --name "$kali_neg_name" \
    -v "${REPO_ROOT}/deploy/qubes/install-guest-ca.sh:/work/install-guest-ca.sh:ro" \
    -v "${fake_key}:/work/fake-key.pem:ro" \
    kalilinux/kali-rolling:latest \
    sh -eu -c '
      before=""
      if [ -d /usr/local/share/ca-certificates ]; then
        before="$(ls -A /usr/local/share/ca-certificates | sort)"
      fi
      if /work/install-guest-ca.sh /work/fake-key.pem >/tmp/neg.out 2>/tmp/neg.err; then
        echo "ERROR: install-guest-ca.sh unexpectedly accepted PRIVATE KEY file" >&2
        cat /tmp/neg.out /tmp/neg.err >&2
        exit 1
      fi
      grep -qi "PRIVATE KEY" /tmp/neg.err
      after=""
      if [ -d /usr/local/share/ca-certificates ]; then
        after="$(ls -A /usr/local/share/ca-certificates | sort)"
      fi
      if [ "$before" != "$after" ] || [ -e /usr/local/share/ca-certificates/subrun-ca.crt ] || [ -e /usr/local/share/ca-certificates/subrun-ca.pem ]; then
        echo "ERROR: install-guest-ca.sh wrote files into /usr/local/share/ca-certificates/" >&2
        ls -la /usr/local/share/ca-certificates/ >&2
        exit 1
      fi
      echo "kali_negative_private_key_refused=true"
    '

  # Start a short-lived subrun serve to verify real chain trust from inside Kali without SSL_CERT_FILE.
  local kali_stderr="${tmp_dir}/kali-serve.stderr"
  "$SUBRUN_BIN" serve \
    --backend "$primary_backend" \
    --ca-dir "${tmp_dir}/kali-ca" \
    --bind "127.0.0.1:${kali_http_port}" \
    --mitm-bind "127.0.0.1:${kali_mitm_port}" \
    --transparent-bind "127.0.0.1:${kali_trans_port}" \
    >"${tmp_dir}/kali-serve.stdout" 2>"$kali_stderr" &
  kali_serve_pid=$!
  wait_healthz "$kali_http_port" "$kali_serve_pid" "$kali_stderr"

  # Probe whether host.docker.internal reaches host loopback; fall back to 0.0.0.0 binding if needed.
  local probe_rc=0
  docker run --rm curlimages/curl:8.17.0 -sk --connect-timeout 2 --max-time 2 \
    "https://host.docker.internal:${kali_trans_port}/healthz" >/dev/null 2>&1 || probe_rc=$?
  if [[ "$probe_rc" -eq 7 || "$probe_rc" -eq 28 ]]; then
    stop_pid "$kali_serve_pid" 50
    kali_serve_pid=""
    "$SUBRUN_BIN" serve \
      --backend "$primary_backend" \
      --ca-dir "${tmp_dir}/kali-ca" \
      --bind "127.0.0.1:${kali_http_port}" \
      --mitm-bind "127.0.0.1:${kali_mitm_port}" \
      --transparent-bind "0.0.0.0:${kali_trans_port}" \
      >"${tmp_dir}/kali-serve.stdout" 2>"$kali_stderr" &
    kali_serve_pid=$!
    wait_healthz "$kali_http_port" "$kali_serve_pid" "$kali_stderr"
  fi

  docker run --rm --name "$kali_pos_name" \
    -v "${REPO_ROOT}/deploy/qubes/install-guest-ca.sh:/work/install-guest-ca.sh:ro" \
    -v "${tmp_dir}/kali-ca/subrun-ca.pem:/work/subrun-ca.pem:ro" \
    kalilinux/kali-rolling:latest \
    sh -eu -c '
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq >/dev/null
      apt-get install -y -qq --no-install-recommends ca-certificates curl python3 >/dev/null
      /work/install-guest-ca.sh /work/subrun-ca.pem >/dev/null
      host_ip="$(getent hosts host.docker.internal | awk "{print \$1; exit}")"
      test -n "$host_ip"
      printf "%s api.openai.com\n" "$host_ip" >> /etc/hosts

      body="$(env -u SSL_CERT_FILE -u SSL_CERT_DIR -u CURL_CA_BUNDLE -u REQUESTS_CA_BUNDLE \
        curl -fsS --max-time 10 "https://api.openai.com:'"$kali_trans_port"'/healthz")"
      printf "%s" "$body" | grep -q "\"status\":\"ok\""
      echo "kali_curl_trust_no_env=ok"

      env -u SSL_CERT_FILE -u SSL_CERT_DIR -u CURL_CA_BUNDLE -u REQUESTS_CA_BUNDLE \
        python3 -c "
import json, urllib.request
with urllib.request.urlopen(\"https://api.openai.com:'"$kali_trans_port"'/healthz\", timeout=10) as resp:
    assert resp.status == 200
    data = json.loads(resp.read().decode(\"utf-8\"))
assert data.get(\"status\") == \"ok\", data
print(\"kali_python3_trust_no_env=ok\")
"
    '

  stop_pid "$kali_serve_pid" 50
  kali_serve_pid=""
}
run_check "Check D: QUBE-01 Kali install-guest-ca.sh negative + positive trust" check_d_kali

echo "==> Step 7: Live Check E — netshoot proxyvm-redirect.sh dry-run & nft syntax"
check_e_netshoot() {
  docker run --rm --name "$netshoot_name" --cap-add NET_ADMIN \
    -v "${REPO_ROOT}/deploy/qubes/proxyvm-redirect.sh:/work/proxyvm-redirect.sh:ro" \
    nicolaka/netshoot:v0.14 \
    bash -eu -o pipefail -c '
      auto_out="$(/work/proxyvm-redirect.sh --backend-mode auto --dry-run)"
      printf "%s\n" "$auto_out" | grep -q "^# backend=nft "
      printf "%s\n" "$auto_out" | nft -c -f -
      echo "netshoot_auto_nft_syntax=ok"

      /work/proxyvm-redirect.sh --backend-mode nft --dry-run | nft -c -f -
      echo "netshoot_nft_apply_syntax=ok"

      /work/proxyvm-redirect.sh --backend-mode nft --flush --dry-run | nft -c -f -
      echo "netshoot_nft_flush_syntax=ok"

      ipt_apply="$(/work/proxyvm-redirect.sh --backend-mode iptables --dry-run)"
      printf "%s\n" "$ipt_apply" | grep -q "SUBRUN_PROXY"
      printf "%s\n" "$ipt_apply" | grep -q "SUBRUN_PROXY_IN"
      printf "%s\n" "$ipt_apply" | grep -q "\-i vif+"
      echo "netshoot_iptables_apply_dry_run=ok"

      ipt_flush="$(/work/proxyvm-redirect.sh --backend-mode iptables --flush --dry-run)"
      printf "%s\n" "$ipt_flush" | grep -q "SUBRUN_PROXY"
      printf "%s\n" "$ipt_flush" | grep -q "SUBRUN_PROXY_IN"
      echo "netshoot_iptables_flush_dry_run=ok"

      eth_out="$(/work/proxyvm-redirect.sh --iface eth+ --backend-mode nft --dry-run)"
      printf "%s\n" "$eth_out" | grep -q "iifname \"eth\*\""
      printf "%s\n" "$eth_out" | nft -c -f -

      mid_out="$(/work/proxyvm-redirect.sh --iface a+b --backend-mode nft --dry-run)"
      printf "%s\n" "$mid_out" | grep -q "iifname \"a+b\""
      printf "%s\n" "$mid_out" | nft -c -f -
      echo "netshoot_iface_wildcard_rules=ok"

      if /work/proxyvm-redirect.sh --port 0 --dry-run >/dev/null 2>&1; then
        echo "ERROR: --port 0 unexpectedly succeeded" >&2
        exit 1
      fi
      if /work/proxyvm-redirect.sh --port 65536 --dry-run >/dev/null 2>&1; then
        echo "ERROR: --port 65536 unexpectedly succeeded" >&2
        exit 1
      fi
      if /work/proxyvm-redirect.sh --iface "vif0;id" --dry-run >/dev/null 2>&1; then
        echo "ERROR: malicious --iface unexpectedly succeeded" >&2
        exit 1
      fi
      echo "netshoot_negative_validation=ok"
    '
}
run_check "Check E: QUBE-01 netshoot proxyvm-redirect.sh nft/iptables validation" check_e_netshoot

echo "==> Step 8: Graceful shutdown and leak checks"
stop_pid "$serve_pid" 50
serve_pid=""

if [[ -e "$sock_path" ]]; then
  echo "ERROR: unix socket was not cleaned up on SIGINT: ${sock_path}" >&2
  exit 1
fi
if pgrep -f "127.0.0.1:${mitm_port}" >/dev/null 2>&1 || pgrep -f "${tmp_dir}" >/dev/null 2>&1; then
  echo "ERROR: lingering subrun smoke processes found" >&2
  pgrep -af "127.0.0.1:${mitm_port}|${tmp_dir}" >&2 || true
  exit 1
fi
leaked_containers="$(docker ps -a --filter "name=subrun-smoke-p4-" --format '{{.Names}}' | grep -E -- "-$$$" || true)"
if [[ -n "$leaked_containers" ]]; then
  echo "ERROR: leaked smoke containers found: ${leaked_containers}" >&2
  exit 1
fi

echo "==> Summary: backend=${primary_backend} passed_checks=${passed_checks} leaked_containers=0 leaked_sockets=0"
