#!/usr/bin/env bash
set -euo pipefail

engine="auto"
mitm_port="8788"
transparent_port="8443"
ca_bundle=""
dry_run=false

usage() {
  cat <<'EOF'
Usage: rootless-netns.sh [OPTIONS] -- <command...>

Run a Linux target binary inside an unprivileged rootless network boundary
(zero host root and zero container CAP_NET_ADMIN) redirecting TCP/443 AI traffic
to a host subrun listener.

Options:
  --engine <auto|slirp4netns|gvisor-tap-vsock|graftcp>
                                 Rootless netstack engine (default: auto)
  --mitm-port <1..65535>         Host subrun MITM port (default: 8788)
  --transparent-port <1..65535>  Host subrun --transparent-bind port (default: 8443)
  --ca-bundle <path>             Path to ephemeral subrun CA bundle PEM
  --dry-run                      Print resolved commands without executing
  -h, --help                     Show this help message
EOF
}

require_value() {
  local flag="$1"
  local remaining="$2"
  if [[ "$remaining" -lt 2 ]]; then
    echo "ERROR: ${flag} requires a value" >&2
    exit 1
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --engine)
      require_value "$1" "$#"
      engine="$2"
      shift 2
      ;;
    --mitm-port)
      require_value "$1" "$#"
      mitm_port="$2"
      shift 2
      ;;
    --transparent-port)
      require_value "$1" "$#"
      transparent_port="$2"
      shift 2
      ;;
    --ca-bundle)
      require_value "$1" "$#"
      ca_bundle="$2"
      shift 2
      ;;
    --dry-run)
      dry_run=true
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      break
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ $# -eq 0 ]]; then
  echo "ERROR: missing target command after --" >&2
  usage >&2
  exit 1
fi

for port_val in "$mitm_port" "$transparent_port"; do
  if [[ ! "$port_val" =~ ^[1-9][0-9]{0,4}$ ]] || (( port_val < 1 || port_val > 65535 )); then
    echo "ERROR: invalid port '${port_val}' (expected integer 1..65535)" >&2
    exit 1
  fi
done

resolve_engine() {
  case "$engine" in
    auto)
      if command -v unshare >/dev/null 2>&1 && command -v slirp4netns >/dev/null 2>&1; then
        echo "slirp4netns"
      elif command -v graftcp >/dev/null 2>&1; then
        echo "graftcp"
      elif [[ "$dry_run" == "true" ]]; then
        echo "slirp4netns"
      else
        echo "ERROR: no rootless engine found (install slirp4netns or graftcp; gvisor-tap-vsock requires explicit --engine gvisor-tap-vsock)" >&2
        exit 1
      fi
      ;;
    slirp4netns|gvisor-tap-vsock|graftcp)
      echo "$engine"
      ;;
    *)
      echo "ERROR: unsupported --engine '${engine}'" >&2
      exit 1
      ;;
  esac
}

selected="$(resolve_engine)"

if [[ -n "$ca_bundle" ]]; then
  export SSL_CERT_FILE="$ca_bundle"
  export REQUESTS_CA_BUNDLE="$ca_bundle"
  export CURL_CA_BUNDLE="$ca_bundle"
  export NODE_EXTRA_CA_CERTS="$ca_bundle"
fi
export OPENAI_API_KEY="sk-subrun-local"
export ANTHROPIC_API_KEY="sk-subrun-local"
export GEMINI_API_KEY="sk-subrun-local"
export GOOGLE_API_KEY="sk-subrun-local"
export NODE_USE_ENV_PROXY="1"
export NO_PROXY="127.0.0.1,localhost"
export no_proxy="127.0.0.1,localhost"

if [[ "$selected" == "graftcp" ]]; then
  export HTTPS_PROXY="http://127.0.0.1:${mitm_port}"
  export HTTP_PROXY="http://127.0.0.1:${mitm_port}"
  if [[ "$dry_run" == "true" ]]; then
    printf 'engine=graftcp mitm_port=%s cmd=graftcp -s 127.0.0.1 -p %s -- %s\n' \
      "$mitm_port" "$mitm_port" "$*"
    exit 0
  fi
  exec graftcp -s 127.0.0.1 -p "$mitm_port" -- "$@"
fi

# Unprivileged user+network namespace path (slirp4netns or gvisor-tap-vsock).
export HTTPS_PROXY="http://10.0.2.2:${mitm_port}"
export HTTP_PROXY="http://10.0.2.2:${mitm_port}"

ns_inner_cmd="ip link set lo up && iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT --to-destination 10.0.2.2:${transparent_port} && exec \"\$@\""

if [[ "$dry_run" == "true" ]]; then
  printf 'engine=%s transparent_port=%s mitm_port=%s\n' "$selected" "$transparent_port" "$mitm_port"
  printf 'unshare -Urn sh -c %q -- %s\n' "$ns_inner_cmd" "$*"
  if [[ "$selected" == "slirp4netns" ]]; then
    printf 'slirp4netns --configure --mtu=65520 <child_pid> tap0\n'
  else
    printf 'gvproxy -listen-unix /tmp/subrun-gvproxy.sock\n'
  fi
  exit 0
fi

if [[ "$selected" == "slirp4netns" ]]; then
  ready_fifo="$(mktemp -u)"
  mkfifo "$ready_fifo"
  # shellcheck disable=SC2329
  cleanup() {
    rm -f "$ready_fifo"
    if [[ -n "${slirp_pid:-}" ]]; then
      kill "$slirp_pid" 2>/dev/null || true
    fi
  }
  trap cleanup EXIT INT TERM

  # Launch child in unprivileged user+netns waiting for slirp4netns tap0 setup.
  # shellcheck disable=SC2016
  unshare -Urn sh -c '
    read -r _ < "$1"
    shift
    ip link set lo up
    iptables -t nat -A OUTPUT -p tcp --dport 443 -j DNAT --to-destination "10.0.2.2:$1"
    if command -v ip6tables >/dev/null 2>&1; then
      ip6tables -A OUTPUT -p tcp --dport 443 -j REJECT --reject-with tcp-reset 2>/dev/null || ip6tables -A OUTPUT -p tcp --dport 443 -j DROP 2>/dev/null || true
    fi
    shift
    exec "$@"
  ' -- "$ready_fifo" "$transparent_port" "$@" &
  child_pid=$!

  slirp4netns --configure --mtu=65520 --ready-fd=3 "$child_pid" tap0 3>"$ready_fifo" &
  slirp_pid=$!

  wait "$child_pid"
  exit $?
fi

# gvisor-tap-vsock (gvproxy) mode
echo "ERROR: live gvproxy tap attachment requires an active gvproxy socket; use --engine slirp4netns or graftcp, or pass --dry-run to inspect the namespace plan" >&2
exit 1
