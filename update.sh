#!/usr/bin/env bash
# SimpleGamesLinux updater
#   ./update.sh          get the latest version from GitHub and reinstall it
#   ./update.sh --deps   also re-check system packages (Wine, winetricks, umu-launcher...)
#   ./update.sh --force  rebuild and reinstall even if there's nothing new
set -euo pipefail

APP=simplegameslinux
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

DEPS=0
FORCE=0
for arg in "$@"; do
    case "$arg" in
        --deps) DEPS=1 ;;
        --force) FORCE=1 ;;
        -h|--help) sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown option: $arg (try --help)" ;;
    esac
done

[ "$(id -u)" -ne 0 ] || die "Run this as your normal user, not with sudo."
command -v git >/dev/null 2>&1 || die "git isn't installed."
cd "$REPO"
[ -d .git ] || die "This folder isn't a git clone, so it can't update itself. Get a fresh copy with:
    git clone https://github.com/hungrygamer9990/SimpleGamesLinux.git"

if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    git status --short --untracked-files=no
    die "These files in $REPO were changed, and updating could overwrite them.
    Undo the changes with 'git checkout -- .' (or commit them), then run this again."
fi

info "Checking GitHub for updates..."
before="$(git rev-parse HEAD)"
git pull --ff-only --quiet || die "Couldn't update (no internet connection, or this copy's history differs from GitHub's). Nothing was changed."
after="$(git rev-parse HEAD)"

if [ "$before" = "$after" ] && [ -x "$HOME/.local/bin/$APP" ] && [ "$FORCE" = 0 ]; then
    info "You already have the latest version."
    exit 0
fi
if [ "$before" != "$after" ]; then
    info "What's new:"
    git --no-pager log --reverse --format='    - %s' "$before..$after"
fi

args=()
[ "$DEPS" = 1 ] || args+=(--no-deps)
exec "$REPO/install.sh" ${args[@]+"${args[@]}"}
