#!/usr/bin/env bash
set -euo pipefail

anchor="com.subrun.transparent"
port="8443"
exclude_uid="${SUDO_UID:-$(id -u)}"
ipv6_mode="drop"
dry_run=false
flush=false
subrun_bin=""

usage() {
  cat <<'EOF'
Usage: subrun-pf-redirect.sh [OPTIONS]

Configure a scoped macOS pf anchor that transparently redirects outbound TCP/443
traffic ONLY for resolved public IPs of allowlisted AI API hosts
(api.openai.com, api.anthropic.com, generativelanguage.googleapis.com)
to subrun's --transparent-bind listener on 127.0.0.1:<port>.

Options:
  --port <1..65535>         Target subrun --transparent-bind port (default: 8443)
  --exclude-uid <uid>       UID running subrun serve (prevents redirect loops; default: current UID)
  --anchor <name>           macOS pf anchor name (default: com.subrun.transparent)
  --ipv6-mode <drop|ignore> Block IPv6 TCP/443 to allowlisted AI IPs (default: drop)
  --subrun-bin <path>       Optional path to subrun binary (uses subrun macos-pf renderer)
  --dry-run                 Print generated pf rules and validate with pfctl -nvf - (no root required)
  --flush                   Flush the subrun pf anchor cleanly
  -h, --help                Show this help message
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
    --exclude-uid)
      require_value "$1" "$#"
      exclude_uid="$2"
      shift 2
      ;;
    --anchor)
      require_value "$1" "$#"
      anchor="$2"
      shift 2
      ;;
    --ipv6-mode)
      require_value "$1" "$#"
      ipv6_mode="$2"
      shift 2
      ;;
    --subrun-bin)
      require_value "$1" "$#"
      subrun_bin="$2"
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

if [[ ! "$exclude_uid" =~ ^[0-9]+$ ]]; then
  echo "ERROR: invalid --exclude-uid '${exclude_uid}' (expected non-negative integer)" >&2
  exit 1
fi

if [[ ! "$anchor" =~ ^[A-Za-z0-9._/-]+$ ]] || [[ "$anchor" == /* ]] || [[ "$anchor" == *..* ]]; then
  echo "ERROR: invalid --anchor '${anchor}'" >&2
  exit 1
fi

case "$ipv6_mode" in
  drop|ignore) ;;
  *)
    echo "ERROR: invalid --ipv6-mode '${ipv6_mode}' (expected drop or ignore)" >&2
    exit 1
    ;;
esac

if [[ "$flush" == "true" ]]; then
  if [[ "$dry_run" == "true" ]]; then
    printf '/sbin/pfctl -a %s -F all\n' "$anchor"
    exit 0
  fi
  if [[ "$(id -u)" -ne 0 ]]; then
    echo "ERROR: root privileges required to flush pf anchor (use sudo or pass --dry-run)" >&2
    exit 1
  fi
  /sbin/pfctl -a "$anchor" -F all
  exit 0
fi

render_rules() {
  if [[ -n "$subrun_bin" ]]; then
    "$subrun_bin" macos-pf \
      --anchor "$anchor" \
      --port "$port" \
      --exclude-uid "$exclude_uid" \
      --ipv6-mode "$ipv6_mode" \
      --dry-run
    return
  fi

  local v4_csv=""
  local v6_csv=""
  local host ip
  for host in api.openai.com api.anthropic.com generativelanguage.googleapis.com; do
    while IFS= read -r ip; do
      [[ -z "$ip" ]] && continue
      # Skip loopback / RFC1918 / link-local / CGNAT fail-closed.
      if [[ "$ip" =~ ^(127\.|10\.|192\.168\.|169\.254\.|0\.|172\.(1[6-9]|2[0-9]|3[01])\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.) ]]; then
        continue
      fi
      if [[ -z "$v4_csv" ]]; then
        v4_csv="$ip"
      elif [[ ", ${v4_csv}," != *", ${ip},"* ]] && [[ "$v4_csv" != "$ip" ]]; then
        v4_csv="${v4_csv}, ${ip}"
      fi
    done < <(dscacheutil -q host -a name "$host" 2>/dev/null | awk '/^ip_address:/ {print $2}')

    if [[ "$ipv6_mode" == "drop" ]]; then
      while IFS= read -r ip; do
        [[ -z "$ip" ]] && continue
        # Skip IPv6 loopback, unspecified, ULA (fc00::/7), link-local (fe80::/10), multicast (ff00::/8).
        if [[ "$ip" =~ ^(::1|::|[fF][cCdD]|[fF][eE][89aAbB]|[fF][fF]) ]]; then
          continue
        fi
        if [[ -z "$v6_csv" ]]; then
          v6_csv="$ip"
        elif [[ ", ${v6_csv}," != *", ${ip},"* ]] && [[ "$v6_csv" != "$ip" ]]; then
          v6_csv="${v6_csv}, ${ip}"
        fi
      done < <(dscacheutil -q host -a name "$host" 2>/dev/null | awk '/^ipv6_address:/ {print $2}')
    fi
  done

  if [[ -z "$v4_csv" ]]; then
    echo "ERROR: failed to resolve public IPv4 addresses for allowlisted AI hosts" >&2
    exit 1
  fi

  cat <<EOF
# subrun macOS Tier 5 pf anchor: ${anchor}
table <subrun_ai_hosts> const { ${v4_csv} }
rdr pass on lo0 inet proto tcp from any to <subrun_ai_hosts> port 443 -> 127.0.0.1 port ${port}
pass out route-to (lo0 127.0.0.1) inet proto tcp from any to <subrun_ai_hosts> port 443 user != ${exclude_uid} keep state
block drop out quick inet proto udp from any to <subrun_ai_hosts> port 443 user != ${exclude_uid}
EOF
  if [[ "$ipv6_mode" == "drop" && -n "$v6_csv" ]]; then
    cat <<EOF
table <subrun_ai_hosts_v6> const { ${v6_csv} }
block drop out quick inet6 proto tcp from any to <subrun_ai_hosts_v6> port 443 user != ${exclude_uid}
block drop out quick inet6 proto udp from any to <subrun_ai_hosts_v6> port 443 user != ${exclude_uid}
EOF
  fi
}

rules="$(render_rules)"

if [[ "$dry_run" == "true" ]]; then
  printf '%s\n' "$rules"
  if [[ -x /sbin/pfctl ]]; then
    printf '%s\n' "$rules" | /sbin/pfctl -nvf - >/dev/null
    echo "# pfctl syntax check: OK" >&2
  fi
  exit 0
fi

if [[ "$(id -u)" -ne 0 ]]; then
  echo "ERROR: root privileges required to load pf anchor (use sudo or pass --dry-run)" >&2
  exit 1
fi

if [[ -f /etc/pf.conf ]] && ! grep -Eq "(rdr-)?anchor[[:space:]]+\"${anchor}\"" /etc/pf.conf; then
  echo "WARNING: /etc/pf.conf does not reference anchor \"${anchor}\"; add rdr-anchor \"${anchor}\" and anchor \"${anchor}\" and reload pf.conf" >&2
fi

printf '%s\n' "$rules" | /sbin/pfctl -a "$anchor" -f -
/sbin/pfctl -E >/dev/null 2>&1 || true
echo "Loaded macOS pf anchor '${anchor}' -> 127.0.0.1:${port} (excluding UID ${exclude_uid})"
