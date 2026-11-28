#!/usr/bin/env bash
# Install bluestream for the current Linux user (headless service + CLI).
#
#   scripts/install.sh                                   # wait for the other computer to connect
#   scripts/install.sh --mode connect --address 192.168.1.20 --code ABCD-EFGH
#   scripts/install.sh --name "My laptop" --no-service   # just install the binaries
#   scripts/install.sh --uninstall
#
# Binaries come from (first match): $BLUESTREAM_BIN, this script's folder
# (release tarball layout), target/release, or a fresh `cargo build --release`.
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local/bin}"
UNIT_DIR="$HOME/.config/systemd/user"
UNIT="$UNIT_DIR/bluestream.service"
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(dirname "$HERE")"
SERVICE=1
ARGS=()

while [ $# -gt 0 ]; do
  case "$1" in
    --uninstall)
      systemctl --user disable --now bluestream.service 2>/dev/null || true
      rm -f "$UNIT" "$PREFIX/bluestream" "$PREFIX/bluestream-cli"
      systemctl --user daemon-reload 2>/dev/null || true
      echo "bluestream uninstalled (data kept in ~/.config/bluestream)."
      exit 0 ;;
    --no-service) SERVICE=0; shift ;;
    --mode|--address|--code|--port|--name|--device-id|--api-port|--prompter|--prompter-port) ARGS+=("$1" "$2"); shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

find_bin() {
  for d in "${BLUESTREAM_BIN:-}" "$HERE"; do
    [ -n "$d" ] && [ -x "$d/bluestream" ] && [ -x "$d/bluestream-cli" ] && { echo "$d"; return; }
  done
  # Build when possible so an updated checkout is never installed stale.
  if command -v cargo >/dev/null; then
    echo "Building bluestream (release)..." >&2
    (cd "$REPO" && cargo build --release -p bluestream >&2)
  fi
  [ -x "$REPO/target/release/bluestream" ] && { echo "$REPO/target/release"; return; }
  echo "No bluestream binaries found and cargo is not installed." >&2; exit 1
}

SRC="$(find_bin)"
mkdir -p "$PREFIX"
install -m 755 "$SRC/bluestream" "$SRC/bluestream-cli" "$PREFIX/"
echo "Installed bluestream + bluestream-cli to $PREFIX"

# Save the connection settings once (they persist in ~/.config/bluestream/config.json).
if [ ${#ARGS[@]} -gt 0 ]; then
  timeout 2 "$PREFIX/bluestream" --headless "${ARGS[@]}" >/dev/null 2>&1 || true
fi

if [ "$SERVICE" = 1 ] && systemctl --user show-environment >/dev/null 2>&1; then
  mkdir -p "$UNIT_DIR"
  cat > "$UNIT" <<UNITEOF
[Unit]
Description=bluestream text bridge
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=$PREFIX/bluestream --headless
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
UNITEOF
  systemctl --user daemon-reload
  systemctl --user enable --now bluestream.service
  echo "Service started:  systemctl --user status bluestream"
  echo "Keep it running when you're logged out:  sudo loginctl enable-linger $USER"
elif [ "$SERVICE" = 1 ]; then
  echo "systemd --user is not available; start it yourself:  $PREFIX/bluestream --headless &"
fi
case ":$PATH:" in *":$PREFIX:"*) ;; *) echo "Add $PREFIX to your PATH to use bluestream-cli." ;; esac
"$PREFIX/bluestream-cli" pair 2>/dev/null || true
echo "Teleprompter link:  bluestream-cli prompter"
echo "Agents:  bluestream-cli setup-agent"
echo "Firewall: allow TCP 47801-47802 and UDP 47803 on your LAN if they are blocked (e.g. firewall-cmd)."
