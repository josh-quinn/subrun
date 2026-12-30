#!/usr/bin/env bash
set -euo pipefail

port="8443"
iface="vif+"
backend_mode="auto"
ipv6_mode="drop"
dry_run=false
flush=false

usage() {
  cat <<'EOF'
Usage: proxyvm-redirect.sh [OPTIONS]

Configure idempotent Qubes OS ProxyVM port-443 TCP redirection to subrun's
--transparent-bind listener, restricting listener ingress to loopback and the
guest interface and blocking guest IPv6 port-443 bypass by default.

Options:
  --port <1..65535>              Target subrun --transparent-bind port (default: 8443)
  --iface <name>                 Guest interface name or trailing '+' wildcard (default: vif+)
  --backend-mode <auto|nft|iptables>
                                 Firewall backend (default: auto, prefers nft)
  --ipv6-mode <drop|ignore>      Block guest IPv6 TCP/443 bypass (default: drop) or leave IPv6 untouched
  --dry-run                      Print rules/commands without modifying kernel tables
  --flush                        Remove subrun ProxyVM redirect and input filter rules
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
    --port)
      require_value "$1" "$#"
      port="$2"
      shift 2
      ;;
    --iface)
      require_value "$1" "$#"
      iface="$2"
      shift 2
      ;;
    --backend-mode)
      require_value "$1" "$#"
      backend_mode="$2"
      shift 2
      ;;
    --ipv6-mode)
      require_value "$1" "$#"
      ipv6_mode="$2"
      shift 2
      ;;
    --dry-run)
      dry_run=true
      shift
      ;;
    --flush)
      flush=true
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ ! "$port" =~ ^[1-9][0-9]{0,4}$ ]] || (( port < 1 || port > 65535 )); then
  echo "ERROR: invalid --port '${port}' (expected integer 1..65535)" >&2
  exit 1
fi

if [[ -z "$iface" || ! "$iface" =~ ^[A-Za-z][A-Za-z0-9_.-]*\+?$ ]]; then
  echo "ERROR: invalid --iface '${iface}' (expected ^[A-Za-z][A-Za-z0-9_.-]*+?\$)" >&2
  exit 1
fi

case "$ipv6_mode" in
  drop|ignore) ;;
  *)
    echo "ERROR: invalid --ipv6-mode '${ipv6_mode}' (expected drop or ignore)" >&2
    exit 1
    ;;
esac

case "$backend_mode" in
  auto)
    if command -v nft >/dev/null 2>&1; then
      backend="nft"
    elif command -v iptables >/dev/null 2>&1; then
      backend="iptables"
    else
      echo "ERROR: neither 'nft' nor 'iptables' found on PATH (pass --backend-mode nft|iptables with --dry-run to preview)" >&2
      exit 1
    fi
    ;;
  nft|iptables)
    backend="$backend_mode"
    ;;
  *)
    echo "ERROR: invalid --backend-mode '${backend_mode}' (expected auto, nft, or iptables)" >&2
    exit 1
    ;;
esac

if [[ "$dry_run" == "false" ]]; then
  if [[ "$(id -u)" -ne 0 ]]; then
    echo "ERROR: root privileges are required to modify firewall rules (or pass --dry-run)" >&2
    exit 1
  fi
  if ! command -v "$backend" >/dev/null 2>&1; then
    echo "ERROR: required firewall tool '${backend}' not found on PATH" >&2
    exit 1
  fi
fi

# Translate trailing '+' (iptables wildcard) to '*' (nftables wildcard) only when trailing.
if [[ "$iface" == *+ ]]; then
  nft_iface="${iface%+}*"
else
  nft_iface="$iface"
fi

emit_nft_apply() {
  cat <<EOF
# backend=nft iface=${iface} nft_iface=${nft_iface} port=${port} ipv6_mode=${ipv6_mode}
table ip subrun_proxy
delete table ip subrun_proxy

table ip subrun_proxy {
    chain prerouting {
        type nat hook prerouting priority dstnat; policy accept;
        iifname "${nft_iface}" tcp dport 443 redirect to :${port}
    }

    chain input {
        type filter hook input priority filter; policy accept;
        iifname "lo" tcp dport ${port} accept
        iifname "${nft_iface}" tcp dport ${port} accept
        tcp dport ${port} drop
        iifname "${nft_iface}" udp dport 443 drop
    }

    chain forward {
        type filter hook forward priority filter; policy accept;
        iifname "${nft_iface}" udp dport 443 drop
    }
}
EOF
  if [[ "$ipv6_mode" == "drop" ]]; then
    cat <<EOF

table ip6 subrun_proxy_v6
delete table ip6 subrun_proxy_v6

table ip6 subrun_proxy_v6 {
    chain forward {
        type filter hook forward priority filter; policy accept;
        iifname "${nft_iface}" tcp dport 443 drop
        iifname "${nft_iface}" udp dport 443 drop
    }

    chain input {
        type filter hook input priority filter; policy accept;
        iifname "${nft_iface}" tcp dport 443 drop
        iifname "${nft_iface}" udp dport 443 drop
    }
}
EOF
  fi
}

emit_nft_flush() {
  cat <<EOF
# backend=nft action=flush ipv6_mode=${ipv6_mode}
table ip subrun_proxy
delete table ip subrun_proxy
EOF
  if [[ "$ipv6_mode" == "drop" ]]; then
    cat <<EOF
table ip6 subrun_proxy_v6
delete table ip6 subrun_proxy_v6
EOF
  fi
}

run_cmd() {
  if [[ "$dry_run" == "true" ]]; then
    printf '%s\n' "$*"
  else
    "$@"
  fi
}

if [[ "$backend" == "nft" ]]; then
  if [[ "$flush" == "true" ]]; then
    if [[ "$dry_run" == "true" ]]; then
      emit_nft_flush
    else
      if nft list table ip subrun_proxy >/dev/null 2>&1; then
        nft delete table ip subrun_proxy
      fi
      if nft list table ip6 subrun_proxy_v6 >/dev/null 2>&1; then
        nft delete table ip6 subrun_proxy_v6
      fi
      if nft list chain ip qubes custom-input >/dev/null 2>&1; then
        while IFS= read -r handle; do
          [[ -n "$handle" ]] && nft delete rule ip qubes custom-input handle "$handle" || true
        done < <(nft -a list chain ip qubes custom-input | awk '/comment "subrun-proxy"/ {for (i=1; i<=NF; i++) if ($i=="handle") print $(i+1)}')
      fi
    fi
  else
    if [[ "$dry_run" == "true" ]]; then
      emit_nft_apply
    else
      emit_nft_apply | nft -f -
      if nft list chain ip qubes custom-input >/dev/null 2>&1; then
        while IFS= read -r handle; do
          [[ -n "$handle" ]] && nft delete rule ip qubes custom-input handle "$handle" || true
        done < <(nft -a list chain ip qubes custom-input | awk '/comment "subrun-proxy"/ {for (i=1; i<=NF; i++) if ($i=="handle") print $(i+1)}')
        nft add rule ip qubes custom-input iifname "${nft_iface}" tcp dport "${port}" accept comment '"subrun-proxy"'
      fi
    fi
  fi
  exit 0
fi

# iptables fallback backend
if [[ "$flush" == "true" ]]; then
  if [[ "$dry_run" == "true" ]]; then
    cat <<'EOF'
# backend=iptables action=flush
iptables -t nat -D PREROUTING -j SUBRUN_PROXY
iptables -t nat -F SUBRUN_PROXY
iptables -t nat -X SUBRUN_PROXY
iptables -t filter -D INPUT -j SUBRUN_PROXY_IN
iptables -t filter -D FORWARD -j SUBRUN_PROXY_FWD
iptables -t filter -F SUBRUN_PROXY_IN
iptables -t filter -X SUBRUN_PROXY_IN
iptables -t filter -F SUBRUN_PROXY_FWD
iptables -t filter -X SUBRUN_PROXY_FWD
EOF
    if [[ "$ipv6_mode" == "drop" ]]; then
      cat <<'EOF'
ip6tables -t filter -D FORWARD -j SUBRUN_PROXY_V6
ip6tables -t filter -D INPUT -j SUBRUN_PROXY_V6
ip6tables -t filter -F SUBRUN_PROXY_V6
ip6tables -t filter -X SUBRUN_PROXY_V6
EOF
    fi
  else
    while iptables -t nat -C PREROUTING -j SUBRUN_PROXY >/dev/null 2>&1; do
      iptables -t nat -D PREROUTING -j SUBRUN_PROXY
    done
    if iptables -t nat -L SUBRUN_PROXY >/dev/null 2>&1; then
      iptables -t nat -F SUBRUN_PROXY
      iptables -t nat -X SUBRUN_PROXY
    fi

    while iptables -t filter -C INPUT -j SUBRUN_PROXY_IN >/dev/null 2>&1; do
      iptables -t filter -D INPUT -j SUBRUN_PROXY_IN
    done
    if iptables -t filter -L SUBRUN_PROXY_IN >/dev/null 2>&1; then
      iptables -t filter -F SUBRUN_PROXY_IN
      iptables -t filter -X SUBRUN_PROXY_IN
    fi

    while iptables -t filter -C FORWARD -j SUBRUN_PROXY_FWD >/dev/null 2>&1; do
      iptables -t filter -D FORWARD -j SUBRUN_PROXY_FWD
    done
    if iptables -t filter -L SUBRUN_PROXY_FWD >/dev/null 2>&1; then
      iptables -t filter -F SUBRUN_PROXY_FWD
      iptables -t filter -X SUBRUN_PROXY_FWD
    fi

    if command -v ip6tables >/dev/null 2>&1; then
      while ip6tables -t filter -C FORWARD -j SUBRUN_PROXY_V6 >/dev/null 2>&1; do
        ip6tables -t filter -D FORWARD -j SUBRUN_PROXY_V6
      done
      while ip6tables -t filter -C INPUT -j SUBRUN_PROXY_V6 >/dev/null 2>&1; do
        ip6tables -t filter -D INPUT -j SUBRUN_PROXY_V6
      done
      if ip6tables -t filter -L SUBRUN_PROXY_V6 >/dev/null 2>&1; then
        ip6tables -t filter -F SUBRUN_PROXY_V6
        ip6tables -t filter -X SUBRUN_PROXY_V6
      fi
    fi
  fi
  exit 0
fi

if [[ "$dry_run" == "true" ]]; then
  echo "# backend=iptables iface=${iface} port=${port} ipv6_mode=${ipv6_mode}"
  run_cmd iptables -t nat -N SUBRUN_PROXY
  run_cmd iptables -t nat -F SUBRUN_PROXY
  run_cmd iptables -t nat -A SUBRUN_PROXY -i "$iface" -p tcp --dport 443 -j REDIRECT --to-ports "$port"
  run_cmd iptables -t nat -C PREROUTING -j SUBRUN_PROXY '||' iptables -t nat -I PREROUTING 1 -j SUBRUN_PROXY
  run_cmd iptables -t filter -N SUBRUN_PROXY_IN
  run_cmd iptables -t filter -F SUBRUN_PROXY_IN
  run_cmd iptables -t filter -A SUBRUN_PROXY_IN -i lo -p tcp --dport "$port" -j ACCEPT
  run_cmd iptables -t filter -A SUBRUN_PROXY_IN -i "$iface" -p tcp --dport "$port" -j ACCEPT
  run_cmd iptables -t filter -A SUBRUN_PROXY_IN -p tcp --dport "$port" -j DROP
  run_cmd iptables -t filter -A SUBRUN_PROXY_IN -i "$iface" -p udp --dport 443 -j DROP
  run_cmd iptables -t filter -C INPUT -j SUBRUN_PROXY_IN '||' iptables -t filter -I INPUT 1 -j SUBRUN_PROXY_IN
  run_cmd iptables -t filter -N SUBRUN_PROXY_FWD
  run_cmd iptables -t filter -F SUBRUN_PROXY_FWD
  run_cmd iptables -t filter -A SUBRUN_PROXY_FWD -i "$iface" -p udp --dport 443 -j DROP
  run_cmd iptables -t filter -C FORWARD -j SUBRUN_PROXY_FWD '||' iptables -t filter -I FORWARD 1 -j SUBRUN_PROXY_FWD
  if [[ "$ipv6_mode" == "drop" ]]; then
    run_cmd ip6tables -t filter -N SUBRUN_PROXY_V6
    run_cmd ip6tables -t filter -F SUBRUN_PROXY_V6
    run_cmd ip6tables -t filter -A SUBRUN_PROXY_V6 -i "$iface" -p tcp --dport 443 -j DROP
    run_cmd ip6tables -t filter -A SUBRUN_PROXY_V6 -i "$iface" -p udp --dport 443 -j DROP
    run_cmd ip6tables -t filter -C FORWARD -j SUBRUN_PROXY_V6 '||' ip6tables -t filter -I FORWARD 1 -j SUBRUN_PROXY_V6
    run_cmd ip6tables -t filter -C INPUT -j SUBRUN_PROXY_V6 '||' ip6tables -t filter -I INPUT 1 -j SUBRUN_PROXY_V6
  fi
else
  iptables -t nat -N SUBRUN_PROXY >/dev/null 2>&1 || true
  iptables -t nat -F SUBRUN_PROXY
  iptables -t nat -A SUBRUN_PROXY -i "$iface" -p tcp --dport 443 -j REDIRECT --to-ports "$port"
  if ! iptables -t nat -C PREROUTING -j SUBRUN_PROXY >/dev/null 2>&1; then
    iptables -t nat -I PREROUTING 1 -j SUBRUN_PROXY
  fi

  iptables -t filter -N SUBRUN_PROXY_IN >/dev/null 2>&1 || true
  iptables -t filter -F SUBRUN_PROXY_IN
  iptables -t filter -A SUBRUN_PROXY_IN -i lo -p tcp --dport "$port" -j ACCEPT
  iptables -t filter -A SUBRUN_PROXY_IN -i "$iface" -p tcp --dport "$port" -j ACCEPT
  iptables -t filter -A SUBRUN_PROXY_IN -p tcp --dport "$port" -j DROP
  iptables -t filter -A SUBRUN_PROXY_IN -i "$iface" -p udp --dport 443 -j DROP
  if ! iptables -t filter -C INPUT -j SUBRUN_PROXY_IN >/dev/null 2>&1; then
    iptables -t filter -I INPUT 1 -j SUBRUN_PROXY_IN
  fi

  iptables -t filter -N SUBRUN_PROXY_FWD >/dev/null 2>&1 || true
  iptables -t filter -F SUBRUN_PROXY_FWD
  iptables -t filter -A SUBRUN_PROXY_FWD -i "$iface" -p udp --dport 443 -j DROP
  if ! iptables -t filter -C FORWARD -j SUBRUN_PROXY_FWD >/dev/null 2>&1; then
    iptables -t filter -I FORWARD 1 -j SUBRUN_PROXY_FWD
  fi

  if [[ "$ipv6_mode" == "drop" ]]; then
    if ! command -v ip6tables >/dev/null 2>&1; then
      echo "ERROR: --ipv6-mode drop requires 'ip6tables' (or pass --ipv6-mode ignore if IPv6 is disabled)" >&2
      exit 1
    fi
    ip6tables -t filter -N SUBRUN_PROXY_V6 >/dev/null 2>&1 || true
    ip6tables -t filter -F SUBRUN_PROXY_V6
    ip6tables -t filter -A SUBRUN_PROXY_V6 -i "$iface" -p tcp --dport 443 -j DROP
    ip6tables -t filter -A SUBRUN_PROXY_V6 -i "$iface" -p udp --dport 443 -j DROP
    if ! ip6tables -t filter -C FORWARD -j SUBRUN_PROXY_V6 >/dev/null 2>&1; then
      ip6tables -t filter -I FORWARD 1 -j SUBRUN_PROXY_V6
    fi
    if ! ip6tables -t filter -C INPUT -j SUBRUN_PROXY_V6 >/dev/null 2>&1; then
      ip6tables -t filter -I INPUT 1 -j SUBRUN_PROXY_V6
    fi
  fi
fi
