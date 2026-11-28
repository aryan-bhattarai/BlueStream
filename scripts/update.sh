#!/usr/bin/env bash
# Update an installed bluestream to the latest version on GitHub.
#
#   scripts/update.sh              # pull, rebuild only what changed, reinstall, restart
#   scripts/update.sh --check      # only say whether an update is available
#   scripts/update.sh --no-restart # install but leave the running app alone
#
# Run it from the clone you installed from. Cargo recompiles only the crates whose
# source (or dependencies) changed, and the installed files are replaced only if the
# new build differs. Afterwards build files for dependencies that are no longer used
# are deleted. Your settings, keys, profile and history are not touched.
{ # Braces: bash reads the whole script before running it, so `git pull` can safely rewrite this file.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(dirname "$HERE")"
CHECK=0
RESTART=1
RESUMED=""

say()  { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mxx\033[0m %s\n' "$*" >&2; exit 1; }

ARGS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --check) CHECK=1; ARGS+=("$1"); shift ;;
    --no-restart) RESTART=0; ARGS+=("$1"); shift ;;
    --resumed) RESUMED="$2"; shift 2 ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

cd "$REPO"
git rev-parse --git-dir >/dev/null 2>&1 || die "$REPO is not a git clone; reinstall from a clone (see README)."

# Where the installed copy lives: $PREFIX, else wherever bluestream-cli is on PATH.
if [ -z "${PREFIX:-}" ]; then
  if command -v bluestream-cli >/dev/null 2>&1; then PREFIX="$(dirname "$(command -v bluestream-cli)")"; else PREFIX="$HOME/.local/bin"; fi
fi
[ -x "$PREFIX/bluestream" ] || die "bluestream is not installed in $PREFIX. Run scripts/install.sh first."

# ---- 1. pull ----------------------------------------------------------------------
if [ -z "$RESUMED" ]; then
  BRANCH="$(git rev-parse --abbrev-ref HEAD)"
  UPSTREAM="$(git rev-parse --abbrev-ref --symbolic-full-name '@{u}' 2>/dev/null || echo "origin/$BRANCH")"
  say "Checking $UPSTREAM for updates…"
  git fetch --quiet "${UPSTREAM%%/*}"
  OLD="$(git rev-parse HEAD)"
  NEW="$(git rev-parse "$UPSTREAM")"
  BEHIND="$(git rev-list --count "HEAD..$UPSTREAM")"

  if [ "$BEHIND" = 0 ]; then
    say "The code is up to date ($(git log -1 --format='%h %s' HEAD))."
  else
    say "$BEHIND new change(s):"
    git log --format='    %h %s' "HEAD..$UPSTREAM"
  fi
  [ "$CHECK" = 1 ] && exit 0

  if [ "$BEHIND" != 0 ]; then
    if ! git diff --quiet || ! git diff --cached --quiet; then
      git status --short --untracked-files=no
      die "You changed the files above in this clone. Commit or undo them (git stash), then run this again."
    fi
    git merge --ff-only --quiet "$UPSTREAM" || die "Can't fast-forward to $UPSTREAM (this clone has its own commits). Rebase or reset it first."
    say "Pulled $(git rev-parse --short "$OLD") → $(git rev-parse --short "$NEW")"
    # Continue with the new version of this script, in case it changed.
    if ! git diff --quiet "$OLD" "$NEW" -- scripts/update.sh; then
      exec bash "$HERE/update.sh" --resumed "$OLD" "${ARGS[@]}"
    fi
  fi
  RESUMED="$OLD"
fi
OLD="$RESUMED"

# ---- 2. build (incremental) -------------------------------------------------------
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
command -v cargo >/dev/null || die "cargo is not on PATH (install Rust from https://rustup.rs)."
if [ -d target/release ]; then
  say "Building — only what changed is recompiled…"
else
  say "No previous build in this clone, so this build compiles everything once…"
fi
cargo build --release -p bluestream

# ---- 3. remove build files nothing uses any more ----------------------------------
# A dependency's build files record its source folder (…/registry/src/<index>/<name>-<version>/).
# If that <name>-<version> is no longer in Cargo.lock, its files are leftovers from an older version.
sweep_stale() {
  local lock_set deps="target/release/deps" removed=0 freed=0
  [ -d "$deps" ] || return 0
  lock_set="$(awk -F'"' '/^name = /{n=$2} /^version = /{print n"-"$2}' Cargo.lock)"
  for d in "$deps"/*.d; do
    [ -e "$d" ] || continue
    local pkg stem hash
    pkg="$(head -c 4096 "$d" | grep -oE 'registry[/\\]src[/\\][^/\\]+[/\\][^/\\]+' | head -1 | sed -E 's#.*[/\\]##')" || true
    [ -n "$pkg" ] || continue
    grep -qxF "$pkg" <<<"$lock_set" && continue
    stem="$(basename "$d" .d)"; hash="${stem##*-}"
    for f in "$deps/$stem".* "$deps/lib$stem".* target/release/.fingerprint/*-"$hash" target/release/build/*-"$hash"; do
      [ -e "$f" ] || continue
      freed=$((freed + $(du -sk "$f" | cut -f1))); rm -rf "$f"
    done
    removed=$((removed + 1))
  done
  if [ "$removed" -gt 0 ]; then say "Removed build files of $removed dependency version(s) no longer used ($((freed / 1024)) MB)."; fi
}
sweep_stale

# ---- 4. install only if the binaries changed ---------------------------------------
CHANGED=()
for b in bluestream bluestream-cli; do
  cmp -s "target/release/$b" "$PREFIX/$b" || CHANGED+=("$b")
done

if [ "${#CHANGED[@]}" = 0 ]; then
  say "The installed app is already this version; nothing to replace."
else
  for b in "${CHANGED[@]}"; do
    # Copy beside it, then rename over it: works while the old one is still running.
    install -m 755 "target/release/$b" "$PREFIX/.$b.new"
    mv -f "$PREFIX/.$b.new" "$PREFIX/$b"
  done
  say "Updated ${CHANGED[*]} in $PREFIX"
  if [ "$RESTART" = 1 ]; then
    if systemctl --user cat bluestream.service >/dev/null 2>&1; then
      systemctl --user restart bluestream.service
      say "Restarted the background service."
    elif pgrep -x bluestream >/dev/null; then
      pkill -x bluestream || true; sleep 0.5
      nohup "$PREFIX/bluestream" --headless >"$HOME/.config/bluestream-service.log" 2>&1 &
      say "Restarted bluestream."
    fi
  else
    warn "Not restarted: the new version starts the next time bluestream starts."
  fi
fi

# ---- 5. refresh the agent skills wherever you installed them ----------------------
# (bluestream-cli setup-agent puts them in these folders; a --skills-dir folder is yours to update.)
for root in "$HOME/.agents/skills" "$HOME/.claude/skills" "$HOME/.gemini/config/skills"; do
  for s in bluestream bluestream-interviewee; do
    dst="$root/$s/SKILL.md"
    if [ -f "$dst" ] && ! cmp -s "skills/$s/SKILL.md" "$dst"; then
      cp "skills/$s/SKILL.md" "$dst"; say "Updated the $s skill in $root"
    fi
  done
done

if [ "${#CHANGED[@]}" != 0 ]; then
  for _ in $(seq 1 30); do "$PREFIX/bluestream-cli" status >/dev/null 2>&1 && break; sleep 0.3; done
fi
say "Done: $(git log -1 --format='%h %s' HEAD)"
exit 0
}
