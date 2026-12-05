#!/usr/bin/env bash
# SimpleGamesLinux uninstaller
#   ./uninstall.sh          remove the launcher and its menu entry (keeps your library and saves)
#   ./uninstall.sh --purge  also delete your library, every game's Windows prefix (saves too) and cover art
#   ./uninstall.sh --purge --yes   same, without asking (for scripts)
set -euo pipefail

APP=simplegameslinux
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CACHE_HOME="${XDG_CACHE_HOME:-$HOME/.cache}"
DATA_DIR="$DATA_HOME/$APP"
CACHE_DIR="$CACHE_HOME/$APP"
FILES=(
    "$BIN_DIR/$APP"
    "$DATA_HOME/applications/$APP.desktop"
    "$DATA_HOME/icons/hicolor/scalable/apps/$APP.svg"
    "$DATA_HOME/icons/hicolor/256x256/apps/$APP.png"
)

info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

PURGE=0
YES=0
for arg in "$@"; do
    case "$arg" in
        --purge) PURGE=1 ;;
        -y|--yes) YES=1 ;;
        -h|--help) sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown option: $arg (try --help)" ;;
    esac
done

[ "$(id -u)" -ne 0 ] || die "Run this as your normal user, not with sudo."

# Linux keeps only the first 15 characters of a process name ("simplegameslinu").
if command -v pgrep >/dev/null 2>&1 && pgrep -x "${APP:0:15}" >/dev/null 2>&1; then
    die "SimpleGamesLinux is open. Close it, then run this again."
fi

removed=0
for f in "${FILES[@]}"; do
    if [ -e "$f" ]; then
        rm -f "$f"
        removed=1
    fi
done
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q "$DATA_HOME/applications" 2>/dev/null || true
fi
if [ "$removed" = 1 ]; then
    info "Removed SimpleGamesLinux and its menu entry."
else
    info "SimpleGamesLinux wasn't installed for this user, so there was nothing to remove."
fi

if [ "$PURGE" = 0 ]; then
    if [ -d "$DATA_DIR" ]; then
        echo "    Your library, Windows prefixes and saves are still in $DATA_DIR"
        echo "    Run ./uninstall.sh --purge to delete those too."
    fi
    exit 0
fi

if [ ! -d "$DATA_DIR" ] && [ ! -d "$CACHE_DIR" ]; then
    info "No SimpleGamesLinux data to delete."
    exit 0
fi

size="$(du -sh "$DATA_DIR" 2>/dev/null | cut -f1 || true)"
warn "This deletes $DATA_DIR${size:+ ($size)}:"
echo "    your library, every game's Windows prefix (including saves kept there), logs, and cached cover art."
echo "    Your games themselves (~/Games, Steam, ~/.wine) and GE-Proton builds are not touched."
if [ "$YES" = 0 ]; then
    if [ -t 0 ]; then
        read -r -p "Type yes to delete them: " answer
        if [ "$answer" != yes ]; then
            echo "Kept your data."
            exit 0
        fi
    else
        die "Not running in a terminal, so nothing was deleted. Add --yes to confirm."
    fi
fi
rm -rf "$DATA_DIR" "$CACHE_DIR"
info "Deleted your SimpleGamesLinux data."
echo "    You can also delete this folder: $REPO"
