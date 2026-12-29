#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: install-guest-ca.sh <ca-pem-path>

Install a public subrun ephemeral CA certificate into the guest system trust
store (Fedora/Qubes via update-ca-trust, Debian/Kali/Ubuntu/Alpine via
update-ca-certificates). Refuses any file containing PRIVATE KEY markers.

Options:
  -h, --help   Show this help message
EOF
}

if [[ $# -eq 1 && ( "$1" == "-h" || "$1" == "--help" ) ]]; then
  usage
  exit 0
fi

if [[ $# -ne 1 ]]; then
  echo "ERROR: expected exactly one <ca-pem-path> argument" >&2
  usage >&2
  exit 1
fi

ca_path="$1"

if [[ -z "$ca_path" ]]; then
  echo "ERROR: CA path must not be empty" >&2
  exit 1
fi

if [[ -d "$ca_path" ]]; then
  echo "ERROR: refusing directory path '${ca_path}'" >&2
  exit 1
fi

if [[ ! -f "$ca_path" ]]; then
  echo "ERROR: CA certificate file not found or not a regular file: '${ca_path}'" >&2
  exit 1
fi

if [[ ! -s "$ca_path" ]]; then
  echo "ERROR: CA certificate file is empty: '${ca_path}'" >&2
  exit 1
fi

if grep -qi 'PRIVATE KEY' "$ca_path"; then
  echo "ERROR: refusing to install '${ca_path}': file contains PRIVATE KEY material" >&2
  exit 1
fi

if ! grep -q -- '-----BEGIN CERTIFICATE-----' "$ca_path"; then
  echo "ERROR: refusing to install '${ca_path}': missing '-----BEGIN CERTIFICATE-----' marker" >&2
  exit 1
fi

if [[ "$(id -u)" -ne 0 ]]; then
  echo "ERROR: root privileges are required to update the system CA trust store" >&2
  exit 1
fi

if command -v update-ca-trust >/dev/null 2>&1; then
  dest="/etc/pki/ca-trust/source/anchors/subrun-ca.pem"
  mkdir -p "$(dirname "$dest")"
  cp "$ca_path" "$dest"
  chmod 0644 "$dest"
  update-ca-trust extract
  echo "Installed public subrun CA to ${dest} (update-ca-trust)"
elif command -v update-ca-certificates >/dev/null 2>&1; then
  dest="/usr/local/share/ca-certificates/subrun-ca.crt"
  mkdir -p "$(dirname "$dest")"
  cp "$ca_path" "$dest"
  chmod 0644 "$dest"
  update-ca-certificates
  echo "Installed public subrun CA to ${dest} (update-ca-certificates)"
else
  echo "ERROR: neither 'update-ca-trust' nor 'update-ca-certificates' found; install the 'ca-certificates' package first" >&2
  exit 1
fi
