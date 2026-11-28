#!/usr/bin/env bash
# Install bluestream on Linux / macOS for the current user, then run setup.
#
#   git clone https://github.com/aryan-bhattarai/BlueStream && cd BlueStream
#   scripts/install.sh                       # installs Rust if needed, builds, starts the
#                                            # background service, then runs the setup wizard
#   scripts/install.sh --role helper         # answer the wizard's first question up front
#   scripts/install.sh --yes                 # don't ask before installing prerequisites
#   scripts/install.sh --no-setup            # install only
#   scripts/install.sh --uninstall
#
# Any other --flag is passed on to `bluestream-cli setup` (e.g. --role main --code ABCD-EFGH).
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local/bin}"
UNIT_DIR="$HOME/.config/systemd/user"
UNIT="$UNIT_DIR/bluestream.service"
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(dirname "$HERE")"
SERVICE=1
SETUP=1
YES=0
SETUP_ARGS=()

say()  { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
ask_yes() { [ "$YES" = 1 ] && return 0; read -r -p "$1 [Y/n] " a || return 1; [ -z "$a" ] || [[ "$a" =~ ^[Yy] ]]; }

while [ $# -gt 0 ]; do
  case "$1" in
    --uninstall)
      systemctl --user disable --now bluestream.service 2>/dev/null || true
      rm -f "$UNIT" "$PREFIX/bluestream" "$PREFIX/bluestream-cli"
      systemctl --user daemon-reload 2>/dev/null || true
      echo "bluestream uninstalled (your data is kept in ~/.config/bluestream)."
      exit 0 ;;
    --no-service) SERVICE=0; shift ;;
    --no-setup) SETUP=0; shift ;;
    --yes|-y) YES=1; SETUP_ARGS+=("--yes"); shift ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    --*)
      if [ $# -ge 2 ] && [[ "$2" != --* ]]; then SETUP_ARGS+=("$1" "$2"); shift 2; else SETUP_ARGS+=("$1"); shift; fi ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

# ---- prerequisites ---------------------------------------------------------------
find_bin() {
  for d in "${BLUESTREAM_BIN:-}" "$HERE"; do
    [ -n "$d" ] && [ -x "$d/bluestream" ] && [ -x "$d/bluestream-cli" ] && { echo "$d"; return 0; }
  done
  return 1
}

ensure_compiler() {
  command -v cc >/dev/null || command -v gcc >/dev/null || command -v clang >/dev/null && return 0
  warn "A C compiler is needed to build (used by the TLS library)."
  local cmd=""
  if command -v dnf >/dev/null; then cmd="sudo dnf install -y gcc"
  elif command -v apt-get >/dev/null; then cmd="sudo apt-get install -y build-essential"
  elif command -v pacman >/dev/null; then cmd="sudo pacman -S --needed --noconfirm base-devel"
  elif command -v zypper >/dev/null; then cmd="sudo zypper install -y gcc"
  elif [ "$(uname)" = Darwin ]; then cmd="xcode-select --install"
  fi
  if [ -n "$cmd" ] && ask_yes "Install it now with: $cmd ?"; then
    $cmd
  else
    echo "Install a C compiler (e.g. $cmd) and run this script again." >&2; exit 1
  fi
}

ensure_rust() {
  [ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
  command -v cargo >/dev/null && return 0
  say "Rust is not installed (it's needed once, to build bluestream)."
  if ask_yes "Install Rust now from rustup.rs (into ~/.cargo, no root needed)?"; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
  else
    echo "Install Rust from https://rustup.rs and run this script again." >&2; exit 1
  fi
}

if SRC="$(find_bin)"; then
  say "Using prebuilt binaries from $SRC"
else
  ensure_compiler
  ensure_rust
  say "Building bluestream (release) — the first build takes a few minutes…"
  (cd "$REPO" && cargo build --release -p bluestream)
  SRC="$REPO/target/release"
fi

# ---- install --------------------------------------------------------------------
mkdir -p "$PREFIX"
systemctl --user stop bluestream.service 2>/dev/null || true
pkill -x bluestream 2>/dev/null || true
install -m 755 "$SRC/bluestream" "$SRC/bluestream-cli" "$PREFIX/"
say "Installed bluestream + bluestream-cli to $PREFIX"
case ":$PATH:" in
  *":$PREFIX:"*) ;;
  *) warn "$PREFIX is not on your PATH; add it (e.g. in ~/.bashrc) to type bluestream-cli directly." ;;
esac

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
  say "Background service started (systemctl --user status bluestream)"
  # Keep it running when you log out / before you log in, where allowed.
  loginctl enable-linger "$USER" 2>/dev/null || warn "To keep it running while logged out: sudo loginctl enable-linger $USER"
elif [ "$SERVICE" = 1 ]; then
  nohup "$PREFIX/bluestream" --headless >"$HOME/.config/bluestream-service.log" 2>&1 &
  warn "systemd --user isn't available: started bluestream for this session only."
fi

# Firewalls: open the LAN ports if firewalld is active and they are blocked.
if command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
  if ! firewall-cmd --query-port=47801/tcp >/dev/null 2>&1 && ! firewall-cmd --list-ports 2>/dev/null | grep -q '1025-65535/tcp'; then
    warn "firewalld may block bluestream. Allow it with:"
    echo "    sudo firewall-cmd --permanent --add-port=47801-47802/tcp --add-port=47803/udp && sudo firewall-cmd --reload"
  fi
fi

# Wait for the service's API before the wizard talks to it.
for _ in $(seq 1 30); do "$PREFIX/bluestream-cli" status >/dev/null 2>&1 && break; sleep 0.3; done

if [ "$SETUP" = 1 ]; then
  exec "$PREFIX/bluestream-cli" setup "${SETUP_ARGS[@]}"
else
  say "Done. Run  bluestream-cli setup  to pair the computers and set up the agent."
fi
