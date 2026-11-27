#!/usr/bin/env bash
# Install bluestream for the current Linux user (headless service + CLI).
#
#   scripts/install.sh                                   # wait for a connection over Bluetooth
#   scripts/install.sh --mode connect --address rfcomm:AA:BB:CC:DD:EE:FF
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
    --mode|--address|--name|--device-id|--api-port) ARGS+=("$1" "$2"); shift 2 ;;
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
After=bluetooth.target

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
echo "Agents:  bluestream-cli setup-agent"
