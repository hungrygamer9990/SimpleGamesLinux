#!/usr/bin/env bash
# SimpleGamesLinux installer
#   ./install.sh              build and install for your user
#   ./install.sh --no-deps    skip system packages (Wine, winetricks, umu-launcher...)
#   To update: ./update.sh    To uninstall: ./uninstall.sh
set -euo pipefail

APP=simplegameslinux
MIN_RUST=1.95
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
DESKTOP_FILE="$DATA_HOME/applications/$APP.desktop"
ICON_SVG="$DATA_HOME/icons/hicolor/scalable/apps/$APP.svg"
ICON_PNG="$DATA_HOME/icons/hicolor/256x256/apps/$APP.png"

info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

DEPS=1
MODE=install
for arg in "$@"; do
    case "$arg" in
        --no-deps) DEPS=0 ;;
        --uninstall) MODE=uninstall ;;  # kept for older instructions; same as ./uninstall.sh
        -h|--help) sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) die "unknown option: $arg (try --help)" ;;
    esac
done

[ "$(id -u)" -ne 0 ] || die "Run this as your normal user, not with sudo. It asks for your password when it needs it."

refresh_menus() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$DATA_HOME/applications" 2>/dev/null || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t "$DATA_HOME/icons/hicolor" 2>/dev/null || true
    fi
}

if [ "$MODE" = uninstall ]; then
    exec "$REPO/uninstall.sh"
fi

# From a release download the program is already built (no Cargo.toml, binary included):
# nothing to compile, so no Rust and no build tools.
PREBUILT=0
if [ ! -f "$REPO/Cargo.toml" ] && [ -x "$REPO/$APP" ]; then
    PREBUILT=1
fi

# ---------------------------------------------------------------- system packages

PM=""
if [ -r /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
fi
case " ${ID:-} ${ID_LIKE:-} " in
    *arch*) PM=pacman ;;
    *debian*|*ubuntu*) PM=apt ;;
    *fedora*|*rhel*|*centos*) PM=dnf ;;
    *suse*) PM=zypper ;;
esac
if [ -z "$PM" ]; then
    for c in pacman apt-get dnf zypper; do
        if command -v "$c" >/dev/null 2>&1; then PM="${c%-get}"; break; fi
    done
fi

SUDO=""
if command -v sudo >/dev/null 2>&1; then SUDO=sudo
elif command -v doas >/dev/null 2>&1; then SUDO=doas
fi

FAILED=()
install_pkg() {
    local p="$1"
    case "$PM" in
        pacman) $SUDO pacman -S --needed --noconfirm "$p" ;;
        apt)    $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y "$p" ;;
        dnf)    $SUDO dnf install -y "$p" ;;
        zypper) $SUDO zypper --non-interactive install "$p" ;;
    esac || FAILED+=("$p")
}

if [ "$DEPS" = 1 ]; then
    if [ -z "$PM" ]; then
        warn "Couldn't tell which package manager you use. Install these yourself: wine, winetricks, python3 (and a C compiler and curl to build from source)."
    elif [ -z "$SUDO" ]; then
        warn "Neither sudo nor doas is available, so system packages are skipped."
    elif [ "$SUDO" = sudo ] && ! sudo -v; then
        warn "Couldn't get sudo access, so system packages are skipped. The launcher's Updates tab can install them later."
    else
        # What games need at runtime, plus build tools when compiling from source.
        case "$PM" in
            pacman) PKGS=(wine winetricks umu-launcher python xdg-utils); BUILD=(base-devel curl) ;;
            apt)    PKGS=(wine winetricks python3 xdg-utils); BUILD=(build-essential curl ca-certificates) ;;
            dnf)    PKGS=(wine winetricks umu-launcher python3 xdg-utils); BUILD=(gcc curl) ;;
            zypper) PKGS=(wine winetricks python3 xdg-utils); BUILD=(gcc curl) ;;
        esac
        if [ "$PREBUILT" = 0 ]; then
            PKGS=("${BUILD[@]}" "${PKGS[@]}")
        fi
        info "Installing system packages with $PM (you may be asked for your password)..."
        if [ "$PM" = apt ]; then $SUDO apt-get update || true; fi
        for p in "${PKGS[@]}"; do install_pkg "$p"; done
        if [ "${#FAILED[@]}" -gt 0 ]; then
            warn "These packages didn't install: ${FAILED[*]}"
            if [ "$PM" = pacman ] && printf '%s\n' "${FAILED[@]}" | grep -qx wine; then
                warn "On Arch, wine needs the [multilib] repo enabled in /etc/pacman.conf. Proton works without it."
            fi
            echo "    Carrying on; the launcher's Updates tab can install them later."
        fi
    fi
fi

# ---------------------------------------------------------------- Rust

version_ge() { [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n1)" = "$2" ]; }

CARGO=""
RUSTC=""
find_rust() {
    if [ -x "$HOME/.cargo/bin/cargo" ]; then
        CARGO="$HOME/.cargo/bin/cargo"; RUSTC="$HOME/.cargo/bin/rustc"
    elif command -v cargo >/dev/null 2>&1; then
        CARGO="$(command -v cargo)"; RUSTC="$(command -v rustc || true)"
    fi
}
rust_ok() {
    [ -n "$RUSTC" ] && [ -x "$RUSTC" ] || return 1
    RUST_VERSION="$("$RUSTC" --version 2>/dev/null | awk '{print $2}')"
    [ -n "$RUST_VERSION" ] && version_ge "$RUST_VERSION" "$MIN_RUST"
}

RUST_VERSION=""
find_rust
if [ "$PREBUILT" = 0 ] && ! rust_ok; then
    RUSTUP=""
    if [ -x "$HOME/.cargo/bin/rustup" ]; then RUSTUP="$HOME/.cargo/bin/rustup"
    elif command -v rustup >/dev/null 2>&1; then RUSTUP="$(command -v rustup)"
    fi
    if [ -n "$RUSTUP" ]; then
        info "Updating Rust to the latest stable (needs $MIN_RUST+, found ${RUST_VERSION:-none})..."
        "$RUSTUP" toolchain install stable --profile minimal
        "$RUSTUP" default stable
    else
        command -v curl >/dev/null 2>&1 || die "curl is needed to download Rust. Install curl and run this again."
        info "Installing Rust with rustup (into ~/.cargo, nothing system-wide)..."
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
            | RUSTUP_INIT_SKIP_PATH_CHECK=yes sh -s -- -y --profile minimal --no-modify-path
    fi
    find_rust
    rust_ok || die "Rust $MIN_RUST or newer is needed, but found ${RUST_VERSION:-none}."
fi

# ---------------------------------------------------------------- build & install

if [ "$PREBUILT" = 1 ]; then
    BINARY="$REPO/$APP"
    info "Using the included, already-built SimpleGamesLinux ($("$BINARY" --version 2>/dev/null || echo "unknown version"))."
else
    info "Building SimpleGamesLinux with Rust $RUST_VERSION (the first build takes a few minutes)..."
    "$CARGO" build --release --locked --manifest-path "$REPO/Cargo.toml"
    BINARY="$REPO/target/release/$APP"
fi

info "Installing..."
# Copy then rename, so this works even while the launcher is open.
install -Dm755 "$BINARY" "$BIN_DIR/.$APP.new"
mv -f "$BIN_DIR/.$APP.new" "$BIN_DIR/$APP"
install -Dm644 "$REPO/assets/$APP.svg" "$ICON_SVG"
install -Dm644 "$REPO/assets/$APP.png" "$ICON_PNG"
mkdir -p "$(dirname "$DESKTOP_FILE")"
cat > "$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Name=SimpleGamesLinux
GenericName=Game Launcher
Comment=Play your Windows and Linux games from one place
Exec=$BIN_DIR/$APP
Icon=$APP
Terminal=false
Categories=Game;
Keywords=games;launcher;wine;proton;steam;exe;
StartupWMClass=$APP
EOF
refresh_menus

echo
info "Done! Open SimpleGamesLinux from your app menu."
case ":$PATH:" in
    *":$BIN_DIR:"*) echo "    Or run: $APP" ;;
    *) echo "    Or run: $BIN_DIR/$APP"
       echo "    ($BIN_DIR isn't on your PATH. The menu entry works anyway.)" ;;
esac
# Linux keeps only the first 15 characters of a process name ("simplegameslinu").
if command -v pgrep >/dev/null 2>&1 && pgrep -x "${APP:0:15}" >/dev/null 2>&1; then
    echo "    SimpleGamesLinux is open: restart it to use the new version."
fi
if [ "$PREBUILT" = 1 ]; then
    echo "    To update later: download the newest release from"
    echo "    https://github.com/hungrygamer9990/SimpleGamesLinux/releases and run its install.sh"
else
    echo "    To update later: cd \"$REPO\" && ./update.sh"
fi
