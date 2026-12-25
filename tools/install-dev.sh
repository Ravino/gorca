#!/usr/bin/env bash
# gorca installer (0.1 alpha). Plain-binary distribution: no apt repository, no enabled units,
# never starts/stops/restarts Orca and never kills anything by name.
#
#   tools/install-dev.sh --system [options]
#       0.1 alpha plain-binary install (uses sudo only when a destination is not writable):
#         PREFIX/bin/gorca                       (copied atomically from --bin / GORCA_BIN)
#         PREFIX/bin/gorca-toggle                Super+Alt+G toggle
#         PREFIX/bin/gorca-fallback              crash-loop handover script (unit entry point)
#         PREFIX/bin/gorca-fallback.sh           alias of the same script under its source name
#         PREFIX/bin/gorca-settings              settings window launcher (system /usr/bin/python3)
#         PREFIX/libexec/gorca/gorca-braille-helper  host-glibc braille sidecar (dlopens
#                                                libbrlapi/liblouis at runtime; optional)
#         PREFIX/libexec/gorca/gorca-webbridge   Web Bridge native-messaging host (optional
#                                                preview; browser launches it explicitly)
#         PREFIX/share/gorca/webbridge/{chromium,firefox}/  gorca-web WebExtension assets
#         PREFIX/lib/gorca/extensions/           WASM extensions (ext-gnome-shell, ext-vte)
#         /usr/lib/gorca/addons/<id>/            first-party plugin packages pinned in plugins/pins.txt
#         PREFIX/lib/gorca/settings/             gorca-settings app, catalogs, Control1 XML
#         PREFIX/share/applications/org.gorca.Settings.desktop
#         PREFIX/share/icons/hicolor/scalable/apps/org.gorca.Settings.svg
#         /usr/share/gorca/sounds/default/       default cue theme (--sound-dir overrides)
#         ~/.config/systemd/user/{gorca,gorca-identity,gorca-fallback}.service
#         ~/.local/share/gnome-shell/extensions/gorca-helper@gorca/ (unless --no-extension)
#         /etc/udev/rules.d/70-gorca-cpu-dma-latency.rules (unless --no-udev)
#         Super+Alt+G keybinding -> PREFIX/bin/gorca-toggle (unless --no-keybinding)
#       PREFIX defaults to /usr/local. Units are never enabled at login; start/stop gorca with
#       the toggle or `systemctl --user start/stop gorca.service`. Installation never stops or
#       restarts running processes; if gorca.service is already active, restart it yourself
#       (the script prints the exact command). gorca never displaces a running Orca (see
#       docs/user-guide/install.md).
#
#   tools/install-dev.sh [options]
#       Developer install (no root, binary stays in the build tree): toggle+fallback scripts in
#       ~/.local/bin, settings app in ~/.local/lib/gorca/settings, launcher/desktop/icon under
#       ~/.local, cue sounds under ~/.local/share/gorca/sounds/default, the three user units in
#       ~/.config/systemd/user with ExecStart=GORCA_BIN (default <repo>/target/release/gorca),
#       the GNOME Shell helper extension and the Super+Alt+G keybinding. The host-glibc
#       gorca-braille-helper is built for the host glibc target (never static musl) and placed
#       beside GORCA_BIN unless --braille-helper PATH is given. The Web Bridge native host
#       gorca-webbridge (host target) is placed beside GORCA_BIN and the gorca-web WebExtension
#       assets under ~/.local/share/gorca/webbridge (auto-built from the tree when absent;
#       override with --webbridge-host / --webbridge-ext-src / --webbridge-ext-dir, skip with
#       --no-webbridge). The installer never writes native-messaging manifests or touches
#       browser profiles; `gorca webbridge install` remains an explicit user action.
#
# Options:
#   --system              0.1 alpha plain-binary install layout (see above)
#   --prefix DIR          prefix for --system (default /usr/local)
#   --bin PATH            gorca executable to install (default $GORCA_BIN or target/release/gorca)
#   --braille-helper PATH host-glibc gorca-braille-helper to install (default: build it for the
#                         host glibc target from the tree, or the sibling of --bin)
#   --no-braille-helper   do not install the braille helper sidecar
#   --webbridge-host PATH Web Bridge native host to install (default $GORCA_WEBBRIDGE_BIN, the
#                         sibling of --bin, or an automatic host-target source build)
#   --webbridge-ext-src DIR  WebExtension assets source containing chromium/ and firefox/
#                         (default $GORCA_WEBBRIDGE_EXT_SRC or an automatic build of
#                         contrib/webbridge/extension into the Cargo target directory)
#   --webbridge-ext-dir DIR  WebExtension assets install directory (default
#                         PREFIX/share/gorca/webbridge; dev: XDG_DATA_HOME/gorca/webbridge)
#   --no-webbridge        do not install/remove the Web Bridge host and WebExtension assets
#   --ext-src DIR         extensions source (default $GORCA_EXT_SRC or target/release/extensions)
#   --plugin-src DIR      first-party plugin packages source (default $GORCA_PLUGIN_SRC or plugins/dist)
#   --addons-dir DIR      first-party addons install directory (default /usr/lib/gorca/addons; dev: none)
#   --build-plugins       build first-party plugins via tools/build-plugins.sh before installing
#   --bin-dir DIR         override the binary/script directory
#   --lib-dir DIR         override the extensions directory (--system)
#   --unit-dir DIR        override the user unit directory (default ${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user)
#   --sound-dir DIR       cue sound theme directory (default /usr/share/gorca/sounds/default)
#   --settings-lib DIR    gorca-settings app directory (default PREFIX/lib/gorca/settings)
#   --desktop-dir DIR     applications directory for the settings .desktop file
#   --icon-dir DIR        scalable application icon directory (hicolor/scalable/apps)
#   --extension-dir DIR   GNOME Shell extension directory for gorca-helper@gorca
#   --udev-dir DIR        udev rules directory (--system; default /etc/udev/rules.d)
#   --no-udev             do not install/remove the udev rule
#   --no-extension        do not install/remove the GNOME Shell helper extension
#   --no-plugins          do not install/remove first-party plugin packages
#   --no-keybinding       do not change GNOME custom keybindings
#   --no-systemctl        do not run systemctl --user (testing / offline)
#   --no-sudo             never run sudo; non-writable destinations fail
#   --dry-run             print what would be done, change nothing
#   --verify              verify the installed files, modes, units and settings runtime deps
#   --uninstall           remove the files of the selected layout (same options; stops our units
#                         only: gorca.service, gorca-identity.service, gorca-fallback.service)
#   -h, --help
#
# Environment: GORCA_BIN, GORCA_EXT_SRC, GORCA_PLUGIN_SRC, GORCA_BRAILLE_HELPER_BIN,
# GORCA_WEBBRIDGE_BIN, GORCA_WEBBRIDGE_EXT_SRC (installer source overrides), GORCA_PYTHON
# (default /usr/bin/python3 for the gorca-settings runtime dependency check).
# The braille helper dlopens libbrlapi and liblouis at runtime; on Debian/Ubuntu the optional
# runtime packages are libbrlapi0.8 (or brltty), liblouis20 and liblouis-data. Without them
# braille reports Unavailable and everything else keeps working.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
MODE=dev
PREFIX=/usr/local
BIN_DIR=""
LIB_DIR=""
UNIT_DIR=""
SOUND_DIR=""
SETTINGS_LIB=""
DESKTOP_DIR=""
ICON_DIR=""
EXTENSION_DIR=""
WEBBRIDGE_EXT_DIR=""
UDEV_DIR=""
NO_UDEV=0
NO_KEYBINDING=0
NO_SYSTEMCTL=0
NO_SUDO=0
NO_EXTENSION=0
UNINSTALL=0
DRY_RUN=0
VERIFY=0
BIN_OPT=""
EXT_SRC_OPT=""
ADDONS_DIR_OPT=""
PLUGIN_SRC_OPT=""
NO_PLUGINS=0
BUILD_PLUGINS=0
BRAILLE_HELPER_OPT=""
NO_BRAILLE_HELPER=0
WEBBRIDGE_HOST_OPT=""
WEBBRIDGE_EXT_SRC_OPT=""
NO_WEBBRIDGE=0

usage() { sed -n '2,/^set -euo pipefail$/p' "$0" | sed '$d;s/^# \{0,1\}//'; }

die() { echo "install-dev: $*" >&2; exit 1; }
usage_error() { echo "install-dev: $*" >&2; exit 64; }
say() { printf '%s\n' "$*"; }

abs_path() { realpath -m -- "$1"; }

while [ $# -gt 0 ]; do
    case "$1" in
        --system) MODE=system ;;
        --prefix) shift; [ $# -gt 0 ] || usage_error "--prefix needs DIR"; PREFIX=$1 ;;
        --prefix=*) PREFIX=${1#*=} ;;
        --bin) shift; [ $# -gt 0 ] || usage_error "--bin needs PATH"; BIN_OPT=$1 ;;
        --bin=*) BIN_OPT=${1#*=} ;;
        --ext-src) shift; [ $# -gt 0 ] || usage_error "--ext-src needs DIR"; EXT_SRC_OPT=$1 ;;
        --ext-src=*) EXT_SRC_OPT=${1#*=} ;;
        --plugin-src) shift; [ $# -gt 0 ] || usage_error "--plugin-src needs DIR"; PLUGIN_SRC_OPT=$1 ;;
        --plugin-src=*) PLUGIN_SRC_OPT=${1#*=} ;;
        --addons-dir) shift; [ $# -gt 0 ] || usage_error "--addons-dir needs DIR"; ADDONS_DIR_OPT=$1 ;;
        --addons-dir=*) ADDONS_DIR_OPT=${1#*=} ;;
        --build-plugins) BUILD_PLUGINS=1 ;;
        --no-plugins) NO_PLUGINS=1 ;;
        --braille-helper) shift; [ $# -gt 0 ] || usage_error "--braille-helper needs PATH"; BRAILLE_HELPER_OPT=$1 ;;
        --braille-helper=*) BRAILLE_HELPER_OPT=${1#*=} ;;
        --no-braille-helper) NO_BRAILLE_HELPER=1 ;;
        --webbridge-host) shift; [ $# -gt 0 ] || usage_error "--webbridge-host needs PATH"; WEBBRIDGE_HOST_OPT=$1 ;;
        --webbridge-host=*) WEBBRIDGE_HOST_OPT=${1#*=} ;;
        --webbridge-ext-src) shift; [ $# -gt 0 ] || usage_error "--webbridge-ext-src needs DIR"; WEBBRIDGE_EXT_SRC_OPT=$1 ;;
        --webbridge-ext-src=*) WEBBRIDGE_EXT_SRC_OPT=${1#*=} ;;
        --webbridge-ext-dir) shift; [ $# -gt 0 ] || usage_error "--webbridge-ext-dir needs DIR"; WEBBRIDGE_EXT_DIR=$1 ;;
        --webbridge-ext-dir=*) WEBBRIDGE_EXT_DIR=${1#*=} ;;
        --no-webbridge) NO_WEBBRIDGE=1 ;;
        --bin-dir) shift; [ $# -gt 0 ] || usage_error "--bin-dir needs DIR"; BIN_DIR=$1 ;;
        --bin-dir=*) BIN_DIR=${1#*=} ;;
        --lib-dir) shift; [ $# -gt 0 ] || usage_error "--lib-dir needs DIR"; LIB_DIR=$1 ;;
        --lib-dir=*) LIB_DIR=${1#*=} ;;
        --unit-dir) shift; [ $# -gt 0 ] || usage_error "--unit-dir needs DIR"; UNIT_DIR=$1 ;;
        --unit-dir=*) UNIT_DIR=${1#*=} ;;
        --sound-dir) shift; [ $# -gt 0 ] || usage_error "--sound-dir needs DIR"; SOUND_DIR=$1 ;;
        --sound-dir=*) SOUND_DIR=${1#*=} ;;
        --settings-lib) shift; [ $# -gt 0 ] || usage_error "--settings-lib needs DIR"; SETTINGS_LIB=$1 ;;
        --settings-lib=*) SETTINGS_LIB=${1#*=} ;;
        --desktop-dir) shift; [ $# -gt 0 ] || usage_error "--desktop-dir needs DIR"; DESKTOP_DIR=$1 ;;
        --desktop-dir=*) DESKTOP_DIR=${1#*=} ;;
        --icon-dir) shift; [ $# -gt 0 ] || usage_error "--icon-dir needs DIR"; ICON_DIR=$1 ;;
        --icon-dir=*) ICON_DIR=${1#*=} ;;
        --extension-dir) shift; [ $# -gt 0 ] || usage_error "--extension-dir needs DIR"; EXTENSION_DIR=$1 ;;
        --extension-dir=*) EXTENSION_DIR=${1#*=} ;;
        --udev-dir) shift; [ $# -gt 0 ] || usage_error "--udev-dir needs DIR"; UDEV_DIR=$1 ;;
        --udev-dir=*) UDEV_DIR=${1#*=} ;;
        --no-udev) NO_UDEV=1 ;;
        --no-extension) NO_EXTENSION=1 ;;
        --no-keybinding) NO_KEYBINDING=1 ;;
        --no-systemctl) NO_SYSTEMCTL=1 ;;
        --no-sudo) NO_SUDO=1 ;;
        --dry-run) DRY_RUN=1 ;;
        --verify) VERIFY=1 ;;
        --uninstall) UNINSTALL=1 ;;
        -h|--help) usage; exit 0 ;;
        *) usage_error "unknown argument $1" ;;
    esac
    shift
done

if [ "$VERIFY" = 1 ] && [ "$UNINSTALL" = 1 ]; then usage_error "--verify and --uninstall cannot be combined"; fi
if [ "$VERIFY" = 1 ] && [ "$DRY_RUN" = 1 ]; then usage_error "--verify and --dry-run cannot be combined"; fi
if [ "$BUILD_PLUGINS" = 1 ] && { [ "$VERIFY" = 1 ] || [ "$UNINSTALL" = 1 ]; }; then
    usage_error "--build-plugins cannot be combined with --verify or --uninstall"
fi

PREFIX=$(abs_path "$PREFIX")
if [ -z "$UNIT_DIR" ]; then
    UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
fi

if [ "$MODE" = system ]; then
    BIN_DIR=${BIN_DIR:-$PREFIX/bin}
    LIB_DIR=${LIB_DIR:-$PREFIX/lib/gorca/extensions}
    ADDONS_DIR=${ADDONS_DIR_OPT:-/usr/lib/gorca/addons}
    SOUND_DIR=${SOUND_DIR:-/usr/share/gorca/sounds/default}
    SETTINGS_LIB=${SETTINGS_LIB:-$PREFIX/lib/gorca/settings}
    DESKTOP_DIR=${DESKTOP_DIR:-$PREFIX/share/applications}
    ICON_DIR=${ICON_DIR:-$PREFIX/share/icons/hicolor/scalable/apps}
    UDEV_DIR=${UDEV_DIR:-/etc/udev/rules.d}
    WEBBRIDGE_EXT_DIR=${WEBBRIDGE_EXT_DIR:-$PREFIX/share/gorca/webbridge}
    EXTENSION_DIR=${EXTENSION_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/gorca-helper@gorca}
    bin="${BIN_OPT:-${GORCA_BIN:-$root/target/release/gorca}}"
    ext_src="${EXT_SRC_OPT:-${GORCA_EXT_SRC:-$root/target/release/extensions}}"
    plugin_src="${PLUGIN_SRC_OPT:-${GORCA_PLUGIN_SRC:-$root/plugins/dist}}"
else
    BIN_DIR=${BIN_DIR:-${XDG_BIN_HOME:-$HOME/.local/bin}}
    LIB_DIR=""
    ADDONS_DIR=${ADDONS_DIR_OPT:-}
    SOUND_DIR=${SOUND_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/gorca/sounds/default}
    SETTINGS_LIB=${SETTINGS_LIB:-${XDG_LIB_HOME:-$HOME/.local/lib}/gorca/settings}
    DESKTOP_DIR=${DESKTOP_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/applications}
    ICON_DIR=${ICON_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps}
    UDEV_DIR=""
    WEBBRIDGE_EXT_DIR=${WEBBRIDGE_EXT_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/gorca/webbridge}
    EXTENSION_DIR=${EXTENSION_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/gorca-helper@gorca}
    bin="${BIN_OPT:-${GORCA_BIN:-$root/target/release/gorca}}"
    ext_src=""
    plugin_src="${PLUGIN_SRC_OPT:-${GORCA_PLUGIN_SRC:-$root/plugins/dist}}"
fi

BIN_DIR=$(abs_path "$BIN_DIR")
[ -n "$LIB_DIR" ] && LIB_DIR=$(abs_path "$LIB_DIR")
[ -n "$ADDONS_DIR" ] && ADDONS_DIR=$(abs_path "$ADDONS_DIR")
UNIT_DIR=$(abs_path "$UNIT_DIR")
SOUND_DIR=$(abs_path "$SOUND_DIR")
SETTINGS_LIB=$(abs_path "$SETTINGS_LIB")
DESKTOP_DIR=$(abs_path "$DESKTOP_DIR")
ICON_DIR=$(abs_path "$ICON_DIR")
WEBBRIDGE_EXT_DIR=$(abs_path "$WEBBRIDGE_EXT_DIR")
EXTENSION_DIR=$(abs_path "$EXTENSION_DIR")
[ -n "$UDEV_DIR" ] && UDEV_DIR=$(abs_path "$UDEV_DIR")
bin=$(abs_path "$bin")
[ -n "$ext_src" ] && ext_src=$(abs_path "$ext_src")
plugin_src=$(abs_path "$plugin_src")
if [ -n "$BRAILLE_HELPER_OPT" ]; then
    BRAILLE_HELPER_OPT=$(abs_path "$BRAILLE_HELPER_OPT")
fi
braille_helper_env_opt="${GORCA_BRAILLE_HELPER_BIN:-}"
[ -n "$braille_helper_env_opt" ] && braille_helper_env_opt=$(abs_path "$braille_helper_env_opt")

# The daemon resolves the helper via GORCA_BRAILLE_HELPER, then <exe dir>/gorca-braille-helper,
# then <exe dir>/../libexec/gorca/gorca-braille-helper. A --system install uses the second form
# (PREFIX/libexec/gorca/); the dev layout keeps the binary in the build tree, so the helper is
# its sibling.
braille_helper_build_src="$root/${CARGO_TARGET_DIR:-target}/release/gorca-braille-helper"
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in
        /*) braille_helper_build_src="$CARGO_TARGET_DIR/release/gorca-braille-helper" ;;
        *) braille_helper_build_src="$root/$CARGO_TARGET_DIR/release/gorca-braille-helper" ;;
    esac
fi
braille_helper_source_crate="$root/crates/gorca-braille-brlapi/src/bin/gorca-braille-helper.rs"
braille_helper_will_build=0
if [ "$NO_BRAILLE_HELPER" = 1 ]; then
    braille_helper_src=""
elif [ -n "$BRAILLE_HELPER_OPT" ]; then
    braille_helper_src="$BRAILLE_HELPER_OPT"
elif [ -n "$braille_helper_env_opt" ]; then
    braille_helper_src="$braille_helper_env_opt"
elif [ -f "$braille_helper_source_crate" ]; then
    braille_helper_src="$braille_helper_build_src"
    braille_helper_will_build=1
elif [ -f "$(dirname "$bin")/gorca-braille-helper" ]; then
    braille_helper_src="$(dirname "$bin")/gorca-braille-helper"
elif [ -f "$(dirname "$bin")/../libexec/gorca/gorca-braille-helper" ]; then
    braille_helper_src="$(abs_path "$(dirname "$bin")/../libexec/gorca/gorca-braille-helper")"
else
    braille_helper_src="$(dirname "$bin")/gorca-braille-helper"
fi
if [ "$MODE" = system ]; then
    braille_helper_dst="$PREFIX/libexec/gorca/gorca-braille-helper"
else
    braille_helper_dst="$(dirname "$bin")/gorca-braille-helper"
fi

# Web Bridge native host + gorca-web WebExtension assets (ADR-0040 W-2). The browser launches
# the host from its user-level native-messaging manifest (written explicitly by
# `gorca webbridge install`, never by the package/installer); the extension files are plain JS
# the user loads/unpacks in the browser. A --system install places the host under
# PREFIX/libexec/gorca and the extension under PREFIX/share/gorca/webbridge; the dev layout
# keeps both beside GORCA_BIN / under XDG_DATA_HOME/gorca/webbridge.
webbridge_target_root="${CARGO_TARGET_DIR:-$root/target}"
case "$webbridge_target_root" in
    /*) ;;
    *) webbridge_target_root="$root/$webbridge_target_root" ;;
esac
webbridge_build_src="$webbridge_target_root/release/gorca-webbridge"
webbridge_ext_build_src="$webbridge_target_root/webbridge-ext"
webbridge_source_crate="$root/crates/gorca-webbridge/src/bin/gorca-webbridge.rs"
webbridge_ext_script="$root/contrib/webbridge/tools/build_extension.py"
if [ -n "$WEBBRIDGE_HOST_OPT" ]; then
    WEBBRIDGE_HOST_OPT=$(abs_path "$WEBBRIDGE_HOST_OPT")
fi
if [ -n "$WEBBRIDGE_EXT_SRC_OPT" ]; then
    WEBBRIDGE_EXT_SRC_OPT=$(abs_path "$WEBBRIDGE_EXT_SRC_OPT")
fi
webbridge_env_opt="${GORCA_WEBBRIDGE_BIN:-}"
[ -n "$webbridge_env_opt" ] && webbridge_env_opt=$(abs_path "$webbridge_env_opt")
webbridge_ext_env_opt="${GORCA_WEBBRIDGE_EXT_SRC:-}"
[ -n "$webbridge_ext_env_opt" ] && webbridge_ext_env_opt=$(abs_path "$webbridge_ext_env_opt")
webbridge_will_build=0
if [ "$NO_WEBBRIDGE" = 1 ]; then
    webbridge_host_src=""
elif [ -n "$WEBBRIDGE_HOST_OPT" ]; then
    webbridge_host_src="$WEBBRIDGE_HOST_OPT"
elif [ -n "$webbridge_env_opt" ]; then
    webbridge_host_src="$webbridge_env_opt"
elif [ -f "$(dirname "$bin")/gorca-webbridge" ]; then
    webbridge_host_src="$(dirname "$bin")/gorca-webbridge"
elif [ -f "$(dirname "$bin")/../libexec/gorca/gorca-webbridge" ]; then
    webbridge_host_src="$(abs_path "$(dirname "$bin")/../libexec/gorca/gorca-webbridge")"
elif [ -f "$webbridge_source_crate" ]; then
    webbridge_host_src="$webbridge_build_src"
    webbridge_will_build=1
else
    webbridge_host_src="$(dirname "$bin")/gorca-webbridge"
fi
if [ "$MODE" = system ]; then
    webbridge_host_dst="$PREFIX/libexec/gorca/gorca-webbridge"
else
    webbridge_host_dst="$(dirname "$bin")/gorca-webbridge"
fi
webbridge_ext_will_build=0
if [ "$NO_WEBBRIDGE" = 1 ]; then
    webbridge_ext_src=""
elif [ -n "$WEBBRIDGE_EXT_SRC_OPT" ]; then
    webbridge_ext_src="$WEBBRIDGE_EXT_SRC_OPT"
elif [ -n "$webbridge_ext_env_opt" ]; then
    webbridge_ext_src="$webbridge_ext_env_opt"
elif [ -d "$(dirname "$bin")/webbridge" ]; then
    webbridge_ext_src="$(dirname "$bin")/webbridge"
elif [ -f "$webbridge_ext_script" ]; then
    webbridge_ext_src="$webbridge_ext_build_src"
    webbridge_ext_will_build=1
elif [ -d "$root/contrib/webbridge/dist" ]; then
    webbridge_ext_src="$root/contrib/webbridge/dist"
else
    webbridge_ext_src="$root/contrib/webbridge/dist"
fi

PLUGINS_ACTIVE=1
if [ "$NO_PLUGINS" = 1 ] || [ -z "$ADDONS_DIR" ]; then
    PLUGINS_ACTIVE=0
fi
pins_src="$root/plugins/pins.txt"
build_plugins_src="$root/tools/build-plugins.sh"

unit_src="$root/contrib/systemd/gorca.service.in"
id_src="$root/contrib/systemd/gorca-identity.service.in"
fallback_unit_src="$root/contrib/systemd/gorca-fallback.service.in"
# Legacy checkouts without templates keep working with the pre-rendered defaults.
if [ ! -f "$unit_src" ]; then unit_src="$root/contrib/systemd/gorca.service"; fi
if [ ! -f "$id_src" ]; then id_src="$root/contrib/systemd/gorca-identity.service"; fi
if [ ! -f "$fallback_unit_src" ]; then fallback_unit_src="$root/contrib/systemd/gorca-fallback.service"; fi
toggle_src="$root/tools/gorca-toggle.sh"
fallback_src="$root/tools/gorca-fallback.sh"
udev_src="$root/packaging/udev/70-gorca-cpu-dma-latency.rules"
sounds_src="$root/packaging/sounds/default"
settings_src="$root/apps/gorca-settings"
extension_src="$root/contrib/gnome-shell-extension/gorca-helper@gorca"
icon_src="$settings_src/org.gorca.Settings.svg"

unit_dst="$UNIT_DIR/gorca.service"
id_dst="$UNIT_DIR/gorca-identity.service"
fallback_unit_dst="$UNIT_DIR/gorca-fallback.service"
settings_bin="$BIN_DIR/gorca-settings"
settings_desktop="$DESKTOP_DIR/org.gorca.Settings.desktop"
settings_icon="$ICON_DIR/org.gorca.Settings.svg"
toggle_dst="$BIN_DIR/gorca-toggle"
fallback_dst="$BIN_DIR/gorca-fallback"
fallback_alias_dst="$BIN_DIR/gorca-fallback.sh"

# ---- root/user split and atomic file helpers --------------------------------------------

# Can the current user create/write/remove PATH without elevation? For a directory, checks that
# the directory is writable; for a file or missing path, checks the nearest existing parent.
writable_for() {
    local p=$1 d
    if [ -e "$p" ]; then
        if [ -d "$p" ]; then [ -w "$p" ]; return; fi
        [ -w "$(dirname "$p")" ]; return
    fi
    d=$p
    while [ ! -e "$d" ] && [ "$(dirname "$d")" != "$d" ]; do d=$(dirname "$d"); done
    [ -d "$d" ] && [ -w "$d" ]
}

# Run a command as root only when TARGET is not writable as the current user (or after sudo).
do_root() {
    local target=$1
    shift
    if [ "$DRY_RUN" = 1 ]; then return 0; fi
    if [ "$(id -u)" -eq 0 ] || writable_for "$target"; then
        "$@"
        return 0
    fi
    if [ "$NO_SUDO" = 1 ]; then
        die "destination is not writable and --no-sudo is set: $target"
    fi
    command -v sudo >/dev/null 2>&1 || die "sudo is required for $target (or run as root)"
    sudo "$@"
}

# Atomic installation of one file (temp beside the target, then rename).
install_file() { # SRC DST MODE
    local src=$1 dst=$2 mode=$3 dir tmp
    dir=$(dirname "$dst")
    if [ "$DRY_RUN" = 1 ]; then say "would install: $dst (mode $mode)"; return 0; fi
    [ -e "$src" ] || die "missing source: $src"
    do_root "$dir" mkdir -p -- "$dir"
    tmp="$dst.gorca-tmp.$$"
    do_root "$dir" install -m "$mode" -- "$src" "$tmp"
    if ! do_root "$dir" mv -f -- "$tmp" "$dst"; then
        do_root "$dir" rm -f -- "$tmp" || true
        die "failed to install $dst"
    fi
}

# Swap a fully prepared staging directory into place (rename-based, keeps a backup until done).
swap_stage() { # DST STAGE OLD
    local dst=$1 stage=$2 old=$3 parent
    parent=$(dirname "$dst")
    if [ -e "$dst" ]; then
        do_root "$parent" mv -- "$dst" "$old"
        if ! do_root "$parent" mv -- "$stage" "$dst"; then
            do_root "$parent" mv -- "$old" "$dst" 2>/dev/null || true
            die "failed to replace $dst"
        fi
        do_root "$parent" rm -rf -- "$old"
    else
        do_root "$parent" mv -- "$stage" "$dst"
    fi
}

remove_file() {
    local dst=$1 parent
    parent=$(dirname "$dst")
    if [ "$DRY_RUN" = 1 ]; then say "would remove: $dst"; return 0; fi
    if [ -e "$dst" ] || [ -L "$dst" ]; then do_root "$parent" rm -f -- "$dst"; fi
}

remove_tree() {
    local dst=$1 parent
    parent=$(dirname "$dst")
    if [ "$DRY_RUN" = 1 ]; then say "would remove: $dst"; return 0; fi
    if [ -e "$dst" ] || [ -L "$dst" ]; then do_root "$parent" rm -rf -- "$dst"; fi
}

# Remove empty directories walking from START up to (excluding) STOP. Only acts inside STOP.
cleanup_dirs() { # START STOP
    local d=$1 stop=$2 parent
    if [ "$DRY_RUN" = 1 ]; then return 0; fi
    case "$d" in
        "$stop"|"$stop"/*) ;;
        *) return 0 ;;
    esac
    while [ -n "$d" ] && [ "$d" != "/" ] && [ "$d" != "$stop" ]; do
        if [ -d "$d" ]; then
            parent=$(dirname "$d")
            do_root "$parent" rmdir -- "$d" 2>/dev/null || return 0
        fi
        d=$(dirname "$d")
    done
}

# ---- braille helper (host glibc sidecar) -----------------------------------------------

# The helper is a host-glibc dynamic ELF that dlopens libbrlapi/liblouis at runtime; the
# static-musl gorca binary cannot load glibc shared libraries, so the helper must never be
# built for musl.
helper_is_glibc_elf() {
    local f=$1 magic
    [ -f "$f" ] || return 1
    magic=$(head -c 4 -- "$f" 2>/dev/null | od -An -tx1 | tr -d ' \n')
    [ "$magic" = "7f454c46" ] || return 1
    if command -v readelf >/dev/null 2>&1; then
        readelf -l "$f" 2>/dev/null | grep -q 'INTERP' || return 1
        readelf -d "$f" 2>/dev/null | grep -Eq 'NEEDED.*libc\.so\.6' || return 1
        return 0
    fi
    if command -v ldd >/dev/null 2>&1; then
        case "$(ldd "$f" 2>&1 || true)" in
            *'libc.so.6'*) return 0 ;;
        esac
    fi
    return 1
}

build_braille_helper() {
    [ "$NO_BRAILLE_HELPER" = 1 ] && return 0
    [ "$braille_helper_will_build" = 1 ] || return 0
    if [ "$DRY_RUN" = 1 ]; then
        say "would build host-glibc braille helper: cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper"
        return 0
    fi
    (
        cd "$root"
        if [ -f "$root/env.sh" ] && [ -x "$root/.toolchain/cargo/bin/cargo" ] \
            && [ "${CARGO_HOME:-}" != "$root/.toolchain/cargo" ]; then
            # shellcheck disable=SC1091
            . "$root/env.sh"
        fi
        command -v cargo >/dev/null 2>&1 \
            || { echo "install-dev: cargo is required to build gorca-braille-helper (or pass --braille-helper PATH / --no-braille-helper)" >&2; exit 1; }
        host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
        case "$host" in
            *-linux-gnu) ;;
            *) echo "install-dev: host toolchain target '${host:-unknown}' is not Linux glibc; build gorca-braille-helper for the host glibc target and pass --braille-helper PATH" >&2; exit 1 ;;
        esac
        echo "== building host-glibc braille helper ($host, $(uname -m))"
        unset CARGO_BUILD_TARGET
        CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_INCREMENTAL=0 \
            cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper
    ) || die "failed to build host-glibc gorca-braille-helper"
    [ -x "$braille_helper_src" ] || die "braille helper build did not produce $braille_helper_src"
    helper_is_glibc_elf "$braille_helper_src" \
        || die "built braille helper is not a host-glibc dynamic ELF: $braille_helper_src"
}

install_braille_helper() {
    if [ "$NO_BRAILLE_HELPER" = 1 ]; then
        say "skipping braille helper (--no-braille-helper)"
        return 0
    fi
    if [ "$DRY_RUN" = 1 ]; then
        if [ "$braille_helper_src" != "$braille_helper_dst" ]; then
            say "would install: $braille_helper_dst (mode 0755)"
        else
            say "braille helper: $braille_helper_dst (mode 0755)"
        fi
        return 0
    fi
    if [ "$braille_helper_src" = "$braille_helper_dst" ]; then
        say "braille helper: $braille_helper_dst"
    else
        install_file "$braille_helper_src" "$braille_helper_dst" 0755
        say "installed braille helper: $braille_helper_dst"
    fi
}

# ---- Web Bridge native host + WebExtension assets ---------------------------------------

is_elf_file() { # PATH
    local f=$1 magic
    [ -f "$f" ] || return 1
    magic=$(head -c 4 -- "$f" 2>/dev/null | od -An -tx1 | tr -d ' \n')
    [ "$magic" = "7f454c46" ]
}

# Validate the built gorca-web assets (chromium/ and firefox/ only, three regular files each).
webbridge_ext_error() { # DIR -> prints a reason and returns 1 when invalid
    local dir=$1
    python3 -I - "$dir" <<'PY'
import json, os, sys
root = sys.argv[1]
def bad(msg):
    print(msg)
    sys.exit(1)
if not os.path.isdir(root):
    bad(f"directory missing: {root}")
entries = sorted(os.listdir(root))
if entries != ["chromium", "firefox"]:
    bad(f"expected only chromium/ and firefox/, found: {', '.join(entries) or 'nothing'}")
files = ["manifest.json", "background.js", "content.js"]
for browser in entries:
    bdir = os.path.join(root, browser)
    if os.path.islink(bdir) or not os.path.isdir(bdir):
        bad(f"{browser}: not a regular directory")
    if sorted(os.listdir(bdir)) != sorted(files):
        bad(f"{browser}: expected {', '.join(files)}, found: {', '.join(sorted(os.listdir(bdir)))}")
    for f in files:
        p = os.path.join(bdir, f)
        if os.path.islink(p) or not os.path.isfile(p) or os.path.getsize(p) == 0:
            bad(f"{browser}/{f}: missing, empty, or not a regular file")
    try:
        with open(os.path.join(bdir, "manifest.json"), encoding="utf-8") as fh:
            m = json.load(fh)
    except Exception as e:
        bad(f"{browser}/manifest.json: invalid JSON: {e}")
    if m.get("manifest_version") != 3:
        bad(f"{browser}/manifest.json: manifest_version is not 3")
    if m.get("name") != "gorca-web":
        bad(f"{browser}/manifest.json: name is not gorca-web")
    if not m.get("version"):
        bad(f"{browser}/manifest.json: missing version")
    if browser == "chromium":
        if not m.get("key"):
            bad("chromium/manifest.json: missing pinned key")
        if not m.get("background", {}).get("service_worker"):
            bad("chromium/manifest.json: missing background.service_worker")
    else:
        if m.get("browser_specific_settings", {}).get("gecko", {}).get("id") != "gorca-web@gorca.local":
            bad("firefox/manifest.json: gecko id is not gorca-web@gorca.local")
        bg = m.get("background", {})
        if not bg.get("scripts"):
            bad("firefox/manifest.json: missing background.scripts")
PY
}

validate_webbridge_ext() { # DIR
    local dir=$1 err
    command -v python3 >/dev/null 2>&1 || die "python3 is required to validate the gorca-web WebExtension assets"
    [ -d "$dir" ] || die "gorca-web WebExtension assets missing: $dir (build them with contrib/webbridge/tools/build_extension.py, pass --webbridge-ext-src DIR, or --no-webbridge)"
    err=$(webbridge_ext_error "$dir" || true)
    [ -z "$err" ] || die "invalid gorca-web WebExtension assets in $dir: $err"
}

build_webbridge() {
    [ "$NO_WEBBRIDGE" = 1 ] && return 0
    if [ "$webbridge_will_build" = 1 ]; then
        if [ "$DRY_RUN" = 1 ]; then
            say "would build Web Bridge native host (host target): cargo build --release --locked -p gorca-webbridge --bin gorca-webbridge"
        else
            (
                cd "$root"
                if [ -f "$root/env.sh" ] && [ -x "$root/.toolchain/cargo/bin/cargo" ] \
                    && [ "${CARGO_HOME:-}" != "$root/.toolchain/cargo" ]; then
                    # shellcheck disable=SC1091
                    . "$root/env.sh"
                fi
                command -v cargo >/dev/null 2>&1 \
                    || { echo "install-dev: cargo is required to build gorca-webbridge (or pass --webbridge-host PATH / --no-webbridge)" >&2; exit 1; }
                echo "== building host-target Web Bridge native host"
                unset CARGO_BUILD_TARGET
                CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_INCREMENTAL=0 \
                    cargo build --release --locked -p gorca-webbridge --bin gorca-webbridge
            ) || die "failed to build gorca-webbridge"
            [ -x "$webbridge_host_src" ] || die "Web Bridge host build did not produce $webbridge_host_src"
            is_elf_file "$webbridge_host_src" || die "built Web Bridge host is not an ELF executable: $webbridge_host_src"
        fi
    fi
    if [ "$webbridge_ext_will_build" = 1 ]; then
        if [ "$DRY_RUN" = 1 ]; then
            say "would build gorca-web WebExtension assets: python3 $webbridge_ext_script --out $webbridge_ext_src"
        else
            [ -f "$webbridge_ext_script" ] || die "WebExtension build script missing: $webbridge_ext_script"
            command -v python3 >/dev/null 2>&1 || die "python3 is required to build the gorca-web WebExtension assets"
            echo "== building gorca-web WebExtension assets"
            python3 "$webbridge_ext_script" --out "$webbridge_ext_src" \
                || die "failed to build gorca-web WebExtension assets"
        fi
    fi
}

install_webbridge() {
    local parent stage old
    if [ "$NO_WEBBRIDGE" = 1 ]; then
        say "skipping Web Bridge host and WebExtension assets (--no-webbridge)"
        return 0
    fi
    if [ "$DRY_RUN" = 1 ]; then
        say "would install Web Bridge native host: $webbridge_host_dst (mode 0755)"
        say "would install gorca-web WebExtension assets: $WEBBRIDGE_EXT_DIR"
        return 0
    fi
    if [ "$webbridge_host_src" != "$webbridge_host_dst" ]; then
        install_file "$webbridge_host_src" "$webbridge_host_dst" 0755
    fi
    say "installed Web Bridge native host: $webbridge_host_dst"
    if [ "$(abs_path "$webbridge_ext_src")" = "$WEBBRIDGE_EXT_DIR" ]; then
        say "gorca-web WebExtension assets: $WEBBRIDGE_EXT_DIR"
        return 0
    fi
    parent=$(dirname "$WEBBRIDGE_EXT_DIR")
    stage="$WEBBRIDGE_EXT_DIR.gorca-new.$$"
    old="$WEBBRIDGE_EXT_DIR.gorca-old.$$"
    do_root "$parent" mkdir -p -- "$parent"
    do_root "$parent" rm -rf -- "$stage" "$old"
    do_root "$parent" mkdir -p -- "$stage"
    do_root "$stage" cp -R -- "$webbridge_ext_src/." "$stage/"
    do_root "$stage" find "$stage" -type d -exec chmod 0755 -- {} +
    do_root "$stage" find "$stage" -type f -exec chmod 0644 -- {} +
    do_root "$stage" chmod 0755 -- "$stage"
    swap_stage "$WEBBRIDGE_EXT_DIR" "$stage" "$old"
    say "installed gorca-web WebExtension assets: $WEBBRIDGE_EXT_DIR"
}

uninstall_webbridge() {
    if [ "$NO_WEBBRIDGE" = 1 ]; then return 0; fi
    remove_file "$webbridge_host_dst"
    remove_tree "$WEBBRIDGE_EXT_DIR"
}

# Remove empty directories for a path that may live under BOUNDARY; otherwise remove just the
# path itself (and leave unrelated parents alone).
cleanup_path() { # PATH BOUNDARY
    local p=$1 boundary=$2
    case "$p" in
        "$boundary"/*) cleanup_dirs "$p" "$boundary" ;;
        *) if [ -d "$p" ] && [ "$DRY_RUN" = 0 ]; then do_root "$(dirname "$p")" rmdir -- "$p" 2>/dev/null || true; fi ;;
    esac
}

# ---- settings runtime dependency check --------------------------------------------------

PY_DEPS_STATUS=ok
PY_DEPS_MISSING=""
PY_DEPS_HINT="sudo apt-get install --no-install-recommends python3-gi gir1.2-gtk-4.0 gir1.2-adw-1 python3-dbus"

python_deps_check() {
    local py="${GORCA_PYTHON:-/usr/bin/python3}" out rc
    PY_DEPS_MISSING=""
    if [ ! -x "$py" ]; then
        PY_DEPS_STATUS=nopython
        PY_DEPS_MISSING="python3 (interpreter $py not found)"
        return 0
    fi
    set +e
    out=$("$py" -I -c '
miss = []
try:
    import gi
except Exception:
    print("python3-gi")
    gi = None
if gi is not None:
    for ns, ver, pkg in (("Gtk", "4.0", "gir1.2-gtk-4.0"), ("Adw", "1", "gir1.2-adw-1")):
        try:
            gi.require_version(ns, ver)
            mod = __import__("gi.repository", fromlist=[ns])
            getattr(mod, ns)
        except Exception:
            print(pkg)
try:
    import dbus
except Exception:
    print("python3-dbus")
' 2>/dev/null)
    rc=$?
    set -e
    if [ "$rc" -ne 0 ]; then
        PY_DEPS_STATUS=nopython
        PY_DEPS_MISSING="python3 (dependency probe failed in $py)"
        return 0
    fi
    PY_DEPS_MISSING=$(printf '%s' "$out" | tr '\n' ' ' | sed 's/ *$//')
    if [ -z "$PY_DEPS_MISSING" ]; then
        PY_DEPS_STATUS=ok
    else
        PY_DEPS_STATUS=missing
    fi
}

report_python_deps() {
    python_deps_check
    case "$PY_DEPS_STATUS" in
        ok)
            say "settings runtime dependencies: ok (Gtk 4.0, libadwaita 1, PyGObject, python3-dbus)"
            ;;
        missing)
            echo "warning: gorca-settings runtime dependencies missing: $PY_DEPS_MISSING" >&2
            echo "  Debian 13 packages: python3-gi gir1.2-gtk-4.0 gir1.2-adw-1 python3-dbus" >&2
            echo "  install with: $PY_DEPS_HINT" >&2
            echo "  (the daemon works without the settings window; no packages were installed)" >&2
            ;;
        nopython)
            echo "warning: gorca-settings runtime check: $PY_DEPS_MISSING" >&2
            echo "  Debian 13 packages: python3-gi gir1.2-gtk-4.0 gir1.2-adw-1 python3-dbus" >&2
            echo "  install with: $PY_DEPS_HINT" >&2
            ;;
    esac
}

# ---- keybinding helpers -----------------------------------------------------------------

gsettings_available() { [ "$NO_KEYBINDING" = 0 ] && command -v gsettings >/dev/null 2>&1; }
schema=org.gnome.settings-daemon.plugins.media-keys
base=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings
bind_name="gorca toggle"
bind_key="<Super><Alt>g"

list_paths() { gsettings get $schema custom-keybindings | grep -o "$base/custom[0-9]*/" || true; }
kb() { echo "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$1"; }
fmt_list() { # stdin: one path per line -> GVariant string array
    local out="" p
    while read -r p; do [ -n "$p" ] && out+="${out:+, }'$p'"; done
    echo "[$out]"
}
find_ours() {
    local p cmd
    for p in $(list_paths); do
        cmd=$(gsettings get "$(kb "$p")" command 2>/dev/null || true)
        # Match the installed script and the old in-repo keybinding command.
        if [ "$cmd" = "'$toggle_dst'" ] || [ "$cmd" = "'$toggle_src'" ]; then echo "$p"; return; fi
    done
}
run_gsettings() {
    if [ "$DRY_RUN" = 1 ]; then say "would run: gsettings $*"; return 0; fi
    gsettings "$@"
}

install_keybinding() {
    gsettings_available || return 0
    local ours n list
    ours=$(find_ours)
    if [ -z "$ours" ]; then
        n=0
        while list_paths | grep -qxF "$base/custom$n/"; do n=$((n + 1)); done
        ours="$base/custom$n/"
        list=$({ list_paths; echo "$ours"; } | fmt_list)
        run_gsettings set $schema custom-keybindings "$list"
    fi
    run_gsettings set "$(kb "$ours")" name "$bind_name"
    run_gsettings set "$(kb "$ours")" command "$toggle_dst"
    run_gsettings set "$(kb "$ours")" binding "$bind_key"
    if [ "$DRY_RUN" = 1 ]; then
        say "would bind $bind_key at $ours -> $toggle_dst"
    else
        say "keybinding $bind_key at $ours -> $toggle_dst"
    fi
}

remove_keybinding() {
    gsettings_available || return 0
    local ours list
    ours=$(find_ours)
    if [ -n "$ours" ]; then
        list=$(list_paths | { grep -vxF "$ours" || true; } | fmt_list)
        run_gsettings set $schema custom-keybindings "$list"
        if [ "$DRY_RUN" = 1 ]; then
            say "would reset keybinding $ours"
        elif ! gsettings reset-recursively "$(kb "$ours")" 2>/dev/null; then
            dconf reset -f "$ours" 2>/dev/null || true
        fi
    fi
}

# ---- units ------------------------------------------------------------------------------

write_one_unit() { # SRC DST EXEC_GORCA EXEC_FALLBACK
    local src=$1 dst=$2 prog=$3 fallback=$4 gen bindir libexec
    if [ "$DRY_RUN" = 1 ]; then
        say "would install unit: $dst (ExecStart executable $prog)"
        return 0
    fi
    if [ "$MODE" = system ]; then
        bindir="$BIN_DIR"
        libexec="$PREFIX/libexec/gorca"
    else
        bindir="$(dirname "$bin")"
        libexec="$(dirname "$bin")"
    fi
    gen=$(mktemp "${TMPDIR:-/tmp}/gorca-unit.XXXXXX")
    if grep -qE '@(BINDIR|LIBEXECDIR)@' "$src"; then
        # ADR-0012 section 2.3: templates carry @BINDIR@/@LIBEXECDIR@; render them with the
        # selected layout instead of rewriting hard-coded ExecStart lines.
        awk -v gorca="$prog" -v fallback="$fallback" -v bindir="$bindir" -v libexec="$libexec" '
            {
                gsub(/@BINDIR@\/gorca-fallback/, fallback)
                gsub(/@BINDIR@\/gorca/, gorca)
                gsub(/@BINDIR@/, bindir)
                gsub(/@LIBEXECDIR@/, libexec)
                print
            }
        ' "$src" > "$gen"
    else
        awk -v prog="$prog" '
            /^ExecStart=/ {
                line = $0
                sub(/^ExecStart=[^ ]+/, "ExecStart=" prog, line)
                print line
                next
            }
            { print }
        ' "$src" > "$gen"
    fi
    install_file "$gen" "$dst" 0644
    rm -f -- "$gen"
}

write_units() { # EXEC_GORCA EXEC_FALLBACK
    local exec_gorca=$1 exec_fallback=$2
    write_one_unit "$unit_src" "$unit_dst" "$exec_gorca" "$exec_fallback"
    write_one_unit "$id_src" "$id_dst" "$exec_gorca" "$exec_fallback"
    write_one_unit "$fallback_unit_src" "$fallback_unit_dst" "$exec_gorca" "$exec_fallback"
    if [ "$DRY_RUN" = 0 ]; then
        if [ "$MODE" = system ]; then
            say "installed units: $unit_dst, $id_dst, $fallback_unit_dst"
        else
            say "installed: $unit_dst, $id_dst, $fallback_unit_dst, $toggle_dst, $fallback_dst"
        fi
    fi
}

daemon_reload() {
    if [ "$NO_SYSTEMCTL" = 0 ] && command -v systemctl >/dev/null 2>&1; then
        if [ "$DRY_RUN" = 1 ]; then
            say "would run: systemctl --user daemon-reload"
        elif ! systemctl --user daemon-reload 2>/dev/null; then
            echo "warning: systemctl --user daemon-reload failed (no user manager?)" >&2
        fi
    fi
}

# ---- first-party plugins ----------------------------------------------------------------

PIN_IDS=()
PIN_DIGESTS=()
ADDONS_DEFAULT="/usr/lib/gorca/addons"

is_digest() { [[ "$1" =~ ^[0-9a-f]{64}$ ]]; }

load_pins() {
    PIN_IDS=()
    PIN_DIGESTS=()
    [ -f "$pins_src" ] || die "first-party pin list missing: $pins_src (build with tools/build-plugins.sh or make release)"
    [ "$(head -n 1 -- "$pins_src")" = "# gorca-pins v2" ] \
        || die "unsupported pin list format in $pins_src (expected '# gorca-pins v2')"
    local line id digest extra existing
    while IFS= read -r line || [ -n "$line" ]; do
        line=${line%$'\r'}
        case "$line" in ''|'#'*) continue ;; esac
        read -r id digest extra <<<"$line"
        [ -n "$id" ] && [ -n "$digest" ] && [ -z "${extra:-}" ] \
            || die "malformed pin line in $pins_src: $line"
        [[ "$id" =~ ^[A-Za-z0-9._-]+$ ]] || die "malformed plugin id in $pins_src: $id"
        is_digest "$digest" || die "malformed package digest in $pins_src: $digest"
        for existing in "${PIN_IDS[@]}"; do
            [ "$existing" != "$id" ] || die "duplicate pin for $id in $pins_src"
        done
        PIN_IDS+=("$id")
        PIN_DIGESTS+=("$digest")
    done < "$pins_src"
    [ "${#PIN_IDS[@]}" -gt 0 ] || die "no first-party plugin pins found in $pins_src"
}

plugin_digest() { # BIN DIR
    local bin=$1 dir=$2 out rc
    [ -x "$bin" ] || die "cannot compute plugin digest: $bin is not executable"
    set +e
    out=$("$bin" plugin digest "$dir" 2>/dev/null)
    rc=$?
    set -e
    [ "$rc" -eq 0 ] || die "gorca plugin digest failed for $dir (rc $rc): $bin"
    out=${out%%[[:space:]]*}
    is_digest "$out" || die "gorca plugin digest returned an invalid digest for $dir: '$out'"
    printf '%s\n' "$out"
}

plugin_binary_has_pin() { # BIN ID DIGEST
    local bin=$1 id=$2 digest=$3
    if grep -aqF -- "$id $digest" "$bin" 2>/dev/null; then
        return 0
    fi
    # UPX-packed binaries compress the compiled-in pin strings; ask the binary itself.
    "$bin" plugin pins 2>/dev/null | grep -qxF -- "$id $digest"
}

plugin_package_complete() { # DIR
    local pkg=$1 world
    [ -f "$pkg/manifest.toml" ] || return 1
    world=$(sed -n 's/^[[:space:]]*world[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$pkg/manifest.toml" | head -n1)
    if [ "$world" = data ]; then
        [ ! -e "$pkg/plugin.wasm" ] && [ -s "$pkg/scopes.toml" ]
    else
        [ -f "$pkg/plugin.wasm" ]
    fi
}

validate_plugin_source() { # DIGEST_BIN
    local dbin=$1 i id pin pkg got entry base found
    load_pins
    [ -d "$plugin_src" ] \
        || die "first-party plugin source not found: $plugin_src (build with tools/build-plugins.sh or make release)"
    for i in "${!PIN_IDS[@]}"; do
        id=${PIN_IDS[$i]}
        pin=${PIN_DIGESTS[$i]}
        pkg="$plugin_src/$id"
        [ -d "$pkg" ] \
            || die "first-party plugin package missing: $pkg (run tools/build-plugins.sh or make release)"
        plugin_package_complete "$pkg" \
            || die "first-party plugin package incomplete: $pkg (manifest.toml and plugin.wasm required, or manifest.toml and scopes.toml for a data package)"
        got=$(plugin_digest "$dbin" "$pkg")
        [ "$got" = "$pin" ] \
            || die "first-party plugin $id digest mismatch: source $got, pins.txt $pin; run tools/build-plugins.sh and rebuild gorca (make release)"
    done
    for entry in "$plugin_src"/*; do
        [ -d "$entry" ] || continue
        [ -f "$entry/manifest.toml" ] || continue
        base=$(basename "$entry")
        found=0
        for id in "${PIN_IDS[@]}"; do
            if [ "$id" = "$base" ]; then found=1; break; fi
        done
        [ "$found" = 1 ] \
            || die "unpinned first-party plugin package in $plugin_src: $base (regenerate plugins/pins.txt with tools/build-plugins.sh)"
    done
    for i in "${!PIN_IDS[@]}"; do
        id=${PIN_IDS[$i]}
        pin=${PIN_DIGESTS[$i]}
        plugin_binary_has_pin "$dbin" "$id" "$pin" \
            || die "gorca binary $dbin does not embed the pin for $id ($pin); rebuild the daemon (make release or cargo build --release -p gorca-daemon)"
    done
}

plugin_permissions_bad() { # DIR -> prints first offending entry, exit 0 even when bad
    local dir=$1
    find "$dir" \
        \( \( -type d \( ! -perm -005 -o -perm /022 \) \) \
        -o \( -type f \( ! -perm -004 -o -perm /022 \) \) \
        -o \( ! -type d ! -type f \) \) \
        -print -quit 2>/dev/null
}

plugin_owner_bad() { # DIR
    local dir=$1
    find "$dir" \( ! -uid 0 -o ! -gid 0 \) -print -quit 2>/dev/null
}

install_plugins() {
    local id parent stage old
    if [ "$NO_PLUGINS" = 1 ]; then
        say "skipping first-party plugins (--no-plugins)"
        return 0
    fi
    if [ "$PLUGINS_ACTIVE" != 1 ]; then
        say "first-party plugins: skipped in dev layout (use --system or --addons-dir DIR)"
        return 0
    fi
    validate_plugin_source "$bin"
    if [ "$DRY_RUN" = 1 ]; then
        for id in "${PIN_IDS[@]}"; do
            say "would install plugin: $ADDONS_DIR/$id"
        done
        say "would install first-party plugins (${#PIN_IDS[@]}): $ADDONS_DIR"
        return 0
    fi
    parent=$(dirname "$ADDONS_DIR")
    stage="$parent/.gorca-addons-new.$$"
    old="$parent/.gorca-addons-old.$$"
    do_root "$parent" mkdir -p -- "$parent"
    do_root "$parent" rm -rf -- "$stage" "$old"
    do_root "$parent" mkdir -p -- "$stage"
    for id in "${PIN_IDS[@]}"; do
        do_root "$stage" cp -R -- "$plugin_src/$id" "$stage/$id"
    done
    do_root "$stage" chmod 0755 -- "$stage"
    do_root "$stage" find "$stage" -type d -exec chmod 0755 -- {} +
    do_root "$stage" find "$stage" -type f -exec chmod 0644 -- {} +
    swap_stage "$ADDONS_DIR" "$stage" "$old"
    say "installed first-party plugins (${#PIN_IDS[@]}): $ADDONS_DIR (${PIN_IDS[*]})"
}

uninstall_plugins() {
    if [ "$PLUGINS_ACTIVE" != 1 ]; then return 0; fi
    remove_tree "$ADDONS_DIR"
    if [ "$DRY_RUN" = 0 ]; then say "removed first-party plugins: $ADDONS_DIR"; fi
}

post_install_plugins_check() { # BIN
    local bin=$1 id pin pkg got entry base found bad
    [ "$PLUGINS_ACTIVE" = 1 ] || return 0
    load_pins
    [ -d "$ADDONS_DIR" ] || die "installed first-party addons directory missing: $ADDONS_DIR"
    for i in "${!PIN_IDS[@]}"; do
        id=${PIN_IDS[$i]}
        pin=${PIN_DIGESTS[$i]}
        pkg="$ADDONS_DIR/$id"
        [ -d "$pkg" ] || die "installed first-party plugin missing: $pkg"
        got=$(plugin_digest "$bin" "$pkg")
        [ "$got" = "$pin" ] \
            || die "installed first-party plugin $id digest mismatch: installed $got, pins.txt $pin"
        plugin_binary_has_pin "$bin" "$id" "$pin" \
            || die "installed gorca binary $bin does not embed the pin for $id ($pin)"
        bad=$(plugin_permissions_bad "$pkg")
        [ -z "$bad" ] || die "installed first-party plugin $id has an unreadable or writable entry: $bad"
        if [ "$MODE" = system ] && [ "$ADDONS_DIR" = "$ADDONS_DEFAULT" ]; then
            bad=$(plugin_owner_bad "$pkg")
            [ -z "$bad" ] || die "installed first-party plugin $id is not root-owned: $bad"
        fi
    done
    for entry in "$ADDONS_DIR"/*; do
        [ -e "$entry" ] || continue
        base=$(basename "$entry")
        found=0
        for id in "${PIN_IDS[@]}"; do
            if [ "$id" = "$base" ]; then found=1; break; fi
        done
        [ "$found" = 1 ] \
            || die "unexpected entry in first-party addons directory $ADDONS_DIR: $base (keep backups outside the scanned directory)"
    done
}

verify_plugins() {
    local digest_bin got out rc id pin pkg bad extra entry base found
    [ "$PLUGINS_ACTIVE" = 1 ] || return 0
    if [ "$MODE" = system ]; then digest_bin="$BIN_DIR/gorca"; else digest_bin="$bin"; fi
    if [ ! -x "$digest_bin" ]; then
        check_fail "first-party plugins: gorca binary missing or not executable: $digest_bin"
        return 0
    fi
    load_pins
    if [ ! -d "$ADDONS_DIR" ]; then
        check_fail "first-party addons directory missing: $ADDONS_DIR"
        return 0
    fi
    for i in "${!PIN_IDS[@]}"; do
        id=${PIN_IDS[$i]}
        pin=${PIN_DIGESTS[$i]}
        pkg="$ADDONS_DIR/$id"
        if [ ! -d "$pkg" ]; then
            check_fail "first-party plugin $id: missing $pkg"
            continue
        fi
        set +e
        out=$("$digest_bin" plugin digest "$pkg" 2>/dev/null)
        rc=$?
        set -e
        got=${out%%[[:space:]]*}
        if [ "$rc" -ne 0 ] || ! is_digest "$got"; then
            check_fail "first-party plugin $id: digest command failed (rc $rc): $pkg"
        elif [ "$got" = "$pin" ]; then
            check_ok "first-party plugin $id: digest matches pin ($pin)"
        else
            check_fail "first-party plugin $id: installed digest $got, expected pin $pin ($pins_src)"
        fi
        if plugin_binary_has_pin "$digest_bin" "$id" "$pin"; then
            check_ok "first-party plugin $id: gorca binary embeds pin"
        else
            check_fail "first-party plugin $id: gorca binary $digest_bin does not embed pin $pin; rebuild (make release)"
        fi
        bad=$(plugin_permissions_bad "$pkg")
        if [ -n "$bad" ]; then
            check_fail "first-party plugin $id: unreadable or writable entry: $bad"
        elif [ "$MODE" = system ] && [ "$ADDONS_DIR" = "$ADDONS_DEFAULT" ]; then
            bad=$(plugin_owner_bad "$pkg")
            if [ -n "$bad" ]; then
                check_fail "first-party plugin $id: not root-owned: $bad"
            else
                check_ok "first-party plugin $id: readable, root-owned ($pkg)"
            fi
        else
            check_ok "first-party plugin $id: readable ($pkg)"
        fi
    done
    extra=""
    while IFS= read -r entry; do
        base=$(basename "$entry")
        found=0
        for id in "${PIN_IDS[@]}"; do
            if [ "$id" = "$base" ]; then found=1; break; fi
        done
        if [ "$found" != 1 ]; then extra="$extra $base"; fi
    done < <(find "$ADDONS_DIR" -mindepth 1 -maxdepth 1 -print 2>/dev/null | sort)
    if [ -n "$extra" ]; then
        check_fail "first-party addons directory has unexpected entries:$extra (backups must live outside $ADDONS_DIR)"
    else
        check_ok "first-party addons directory contains only pinned packages: $ADDONS_DIR"
    fi
    bad=$(find "$ADDONS_DIR" -maxdepth 0 -type d ! -perm 0755 -print -quit 2>/dev/null || true)
    if [ -n "$bad" ]; then
        check_fail "first-party addons directory mode is not 0755: $ADDONS_DIR"
    elif [ "$MODE" = system ] && [ "$ADDONS_DIR" = "$ADDONS_DEFAULT" ] && [ -n "$(plugin_owner_bad "$ADDONS_DIR")" ]; then
        check_fail "first-party addons directory is not root-owned: $ADDONS_DIR"
    else
        check_ok "first-party addons directory permissions: $ADDONS_DIR (0755)"
    fi
}

build_plugins() {
    [ "$BUILD_PLUGINS" = 1 ] || return 0
    [ -x "$build_plugins_src" ] || die "plugin build script missing: $build_plugins_src"
    if [ "$DRY_RUN" = 1 ]; then
        say "would build first-party plugins: $build_plugins_src"
        return 0
    fi
    say "building first-party plugins: $build_plugins_src"
    "$build_plugins_src"
}

# ---- settings app, desktop entry and icon -----------------------------------------------

install_settings_lib() {
    local parent stage old
    if [ "$DRY_RUN" = 1 ]; then
        say "would install settings app: $SETTINGS_LIB"
        return 0
    fi
    [ -f "$settings_src/gorca_settings/__init__.py" ] || die "settings package missing: $settings_src/gorca_settings"
    parent=$(dirname "$SETTINGS_LIB")
    stage="$SETTINGS_LIB.gorca-new.$$"
    old="$SETTINGS_LIB.gorca-old.$$"
    do_root "$parent" mkdir -p -- "$parent"
    do_root "$parent" rm -rf -- "$stage" "$old"
    do_root "$parent" mkdir -p -- "$stage"
    do_root "$stage" cp -R -- "$settings_src/gorca_settings" "$stage/gorca_settings"
    do_root "$stage" cp -R -- "$settings_src/i18n" "$stage/i18n"
    do_root "$stage" install -m 0644 -- "$settings_src/org.gorca.Control1.xml" "$stage/org.gorca.Control1.xml"
    do_root "$stage" find "$stage" -type d -name __pycache__ -prune -exec rm -rf -- {} +
    do_root "$stage" find "$stage" -type f -name '*.pyc' -delete
    do_root "$stage" chmod -R u+rwX,go+rX,go-w -- "$stage"
    do_root "$stage" chmod 0755 -- "$stage"
    swap_stage "$SETTINGS_LIB" "$stage" "$old"
}

install_settings() {
    install_settings_lib
    install_file "$settings_src/gorca-settings" "$settings_bin" 0755
    install_file "$settings_src/org.gorca.Settings.desktop" "$settings_desktop" 0644
    install_file "$icon_src" "$settings_icon" 0644
    if [ "$DRY_RUN" = 0 ]; then
        say "installed settings app: $settings_bin, $SETTINGS_LIB, $settings_desktop, $settings_icon"
    fi
}

uninstall_settings() {
    remove_tree "$SETTINGS_LIB"
    remove_file "$settings_bin"
    remove_file "$settings_desktop"
    remove_file "$settings_icon"
}

# ---- extensions, sounds, shell helper ---------------------------------------------------

install_extensions() {
    local parent stage old
    if [ "$DRY_RUN" = 1 ]; then
        say "would install extensions to: $LIB_DIR"
        return 0
    fi
    [ -d "$ext_src" ] || die "extensions dir $ext_src not found (build with 'make ext' or set --ext-src)"
    [ -n "$(find "$ext_src" -mindepth 1 -maxdepth 1 -type d -print -quit)" ] \
        || die "extensions dir $ext_src contains no extension directories (build with 'make ext' or set --ext-src)"
    parent=$(dirname "$LIB_DIR")
    stage="$LIB_DIR.gorca-new.$$"
    old="$LIB_DIR.gorca-old.$$"
    do_root "$parent" mkdir -p -- "$parent"
    do_root "$parent" rm -rf -- "$stage" "$old"
    do_root "$parent" mkdir -p -- "$stage"
    do_root "$stage" cp -R -- "$ext_src/." "$stage/"
    do_root "$stage" chmod -R u+rwX,go+rX,go-w -- "$stage"
    do_root "$stage" chmod 0755 -- "$stage"
    swap_stage "$LIB_DIR" "$stage" "$old"
    say "installed extensions: $LIB_DIR"
}

install_sounds() {
    local n=0 f
    for f in "$sounds_src"/*.wav; do
        [ -e "$f" ] || continue
        n=$((n + 1))
    done
    [ "$n" -gt 0 ] || die "no cue sound files in $sounds_src"
    if [ "$DRY_RUN" = 1 ]; then
        say "would install cue sounds ($n .wav files): $SOUND_DIR"
        return 0
    fi
    for f in "$sounds_src"/*.wav; do
        [ -e "$f" ] || continue
        install_file "$f" "$SOUND_DIR/$(basename "$f")" 0644
    done
    say "installed cue sounds: $SOUND_DIR ($n files)"
}

uninstall_sounds() {
    local f
    if [ -d "$sounds_src" ] && ls "$sounds_src"/*.wav >/dev/null 2>&1; then
        for f in "$sounds_src"/*.wav; do
            remove_file "$SOUND_DIR/$(basename "$f")"
        done
    elif [ -d "$SOUND_DIR" ]; then
        for f in "$SOUND_DIR"/*.wav; do
            [ -e "$f" ] || continue
            remove_file "$f"
        done
    fi
}

install_extension() {
    local parent stage old f
    if [ "$NO_EXTENSION" = 1 ]; then
        say "skipping GNOME Shell helper extension (--no-extension)"
        return 0
    fi
    if [ "$DRY_RUN" = 1 ]; then
        say "would install GNOME Shell helper extension: $EXTENSION_DIR"
        return 0
    fi
    parent=$(dirname "$EXTENSION_DIR")
    stage="$EXTENSION_DIR.gorca-new.$$"
    old="$EXTENSION_DIR.gorca-old.$$"
    do_root "$parent" mkdir -p -- "$parent"
    do_root "$parent" rm -rf -- "$stage" "$old"
    do_root "$parent" mkdir -p -- "$stage"
    do_root "$stage" chmod 0755 -- "$stage"
    for f in metadata.json extension.js helper.js; do
        do_root "$stage" install -m 0644 -- "$extension_src/$f" "$stage/$f"
    done
    swap_stage "$EXTENSION_DIR" "$stage" "$old"
    say "installed GNOME Shell helper extension: $EXTENSION_DIR"
}

uninstall_extension() {
    if [ "$NO_EXTENSION" = 1 ]; then return 0; fi
    remove_tree "$EXTENSION_DIR"
}

# ---- udev -------------------------------------------------------------------------------

install_udev() {
    [ "$MODE" = system ] || return 0
    [ "$NO_UDEV" = 1 ] && return 0
    [ -f "$udev_src" ] || { echo "warning: $udev_src missing; skipping udev rule" >&2; return 0; }
    install_file "$udev_src" "$UDEV_DIR/70-gorca-cpu-dma-latency.rules" 0644
    if [ "$DRY_RUN" = 0 ]; then
        say "installed udev rule: $UDEV_DIR/70-gorca-cpu-dma-latency.rules"
    fi
    if [ "$UDEV_DIR" = "/etc/udev/rules.d" ] && command -v udevadm >/dev/null 2>&1; then
        if [ "$DRY_RUN" = 1 ]; then
            say "would reload udev (udevadm control --reload && udevadm trigger cpu_dma_latency)"
        else
            do_root "$UDEV_DIR" udevadm control --reload 2>/dev/null \
                || echo "note: run 'sudo udevadm control --reload' to activate the rule" >&2
            do_root "$UDEV_DIR" udevadm trigger --subsystem-match=misc --sysname-match=cpu_dma_latency 2>/dev/null || true
        fi
    elif [ "$DRY_RUN" = 0 ]; then
        say "note: reload udev in the target system (udevadm control --reload && udevadm trigger)"
    fi
}

uninstall_udev() {
    [ "$MODE" = system ] || return 0
    [ "$NO_UDEV" = 1 ] && return 0
    remove_file "$UDEV_DIR/70-gorca-cpu-dma-latency.rules"
    if [ "$UDEV_DIR" = "/etc/udev/rules.d" ] && command -v udevadm >/dev/null 2>&1; then
        if [ "$DRY_RUN" = 1 ]; then
            say "would reload udev"
        else
            do_root "$UDEV_DIR" udevadm control --reload 2>/dev/null \
                || echo "note: run 'sudo udevadm control --reload'" >&2
        fi
    fi
}

# ---- stop units on uninstall (never during install) -------------------------------------

stop_units_for_uninstall() {
    [ "$NO_SYSTEMCTL" = 1 ] && return 0
    command -v systemctl >/dev/null 2>&1 || return 0
    local unit
    for unit in gorca.service gorca-identity.service gorca-fallback.service; do
        if [ "$DRY_RUN" = 1 ]; then
            say "would stop $unit if active"
        else
            systemctl --user stop "$unit" 2>/dev/null || true
        fi
    done
}

# ---- input validation -------------------------------------------------------------------

validate_install_inputs() {
    [ -f "$settings_src/gorca_settings/__init__.py" ] || die "settings package missing: $settings_src"
    [ -f "$settings_src/gorca-settings" ] || die "settings launcher missing: $settings_src/gorca-settings"
    [ -f "$settings_src/org.gorca.Settings.desktop" ] || die "settings desktop entry missing: $settings_src"
    [ -f "$icon_src" ] || die "settings icon missing: $icon_src"
    [ -f "$toggle_src" ] || die "toggle script missing: $toggle_src"
    [ -f "$fallback_src" ] || die "fallback script missing: $fallback_src"
    [ -f "$unit_src" ] && [ -f "$id_src" ] && [ -f "$fallback_unit_src" ] \
        || die "systemd unit templates missing under $root/contrib/systemd (expected *.service.in or *.service)"
    if [ "$NO_EXTENSION" = 0 ]; then
        local f
        for f in metadata.json extension.js helper.js; do
            [ -f "$extension_src/$f" ] || die "GNOME Shell helper extension file missing: $extension_src/$f"
        done
    fi
    if [ "$NO_BRAILLE_HELPER" = 0 ]; then
        if [ "$DRY_RUN" = 1 ] && [ "$braille_helper_will_build" = 1 ]; then
            :
        else
            [ -f "$braille_helper_src" ] \
                || die "braille helper missing: $braille_helper_src (build it with cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper, pass --braille-helper PATH, or --no-braille-helper)"
            [ -x "$braille_helper_src" ] || die "braille helper is not executable: $braille_helper_src"
            helper_is_glibc_elf "$braille_helper_src" \
                || die "braille helper is not a host-glibc dynamic ELF (must be built for the host glibc target, not static musl): $braille_helper_src"
        fi
    fi
    if [ "$NO_WEBBRIDGE" = 0 ]; then
        if [ "$DRY_RUN" = 1 ] && [ "$webbridge_will_build" = 1 ]; then
            :
        else
            [ -f "$webbridge_host_src" ] \
                || die "Web Bridge native host missing: $webbridge_host_src (build gorca-webbridge, pass --webbridge-host PATH, or --no-webbridge)"
            [ -x "$webbridge_host_src" ] || die "Web Bridge native host is not executable: $webbridge_host_src"
            is_elf_file "$webbridge_host_src" || die "Web Bridge native host is not an ELF executable: $webbridge_host_src"
        fi
        if [ "$DRY_RUN" = 1 ] && [ "$webbridge_ext_will_build" = 1 ]; then
            :
        else
            validate_webbridge_ext "$webbridge_ext_src"
        fi
    fi
    if [ "$MODE" = system ]; then
        [ -x "$bin" ] || die "--system: binary $bin is not executable (build with 'make release' or use --bin / GORCA_BIN)"
        [ -d "$ext_src" ] || die "--system: extensions dir $ext_src not found (build with 'make ext' or use --ext-src / GORCA_EXT_SRC)"
        [ -n "$(find "$ext_src" -mindepth 1 -maxdepth 1 -type d -print -quit)" ] \
            || die "--system: extensions dir $ext_src contains no extension directories"
    else
        [ -x "$bin" ] || echo "warning: $bin not executable (build with make release or set GORCA_BIN)" >&2
        if [ ! -f "$root/target/release/extensions/ext-gnome-shell/ext_gnome_shell.wasm" ]; then
            echo "warning: the Shell policy component is not built (make ext); gorca falls back to the native build of the same policy" >&2
        fi
    fi
    if [ "$PLUGINS_ACTIVE" = 1 ]; then
        validate_plugin_source "$bin"
    fi
}

# ---- verify -----------------------------------------------------------------------------

VERIFY_TOTAL=0
VERIFY_FAILED=0

check_ok() { VERIFY_TOTAL=$((VERIFY_TOTAL + 1)); say "ok   $*"; }
check_fail() { VERIFY_TOTAL=$((VERIFY_TOTAL + 1)); VERIFY_FAILED=$((VERIFY_FAILED + 1)); echo "FAIL $*" >&2; }

verify_file() { # PATH MODE DESC
    local p=$1 mode=$2 desc=$3 m
    if [ ! -f "$p" ]; then check_fail "$desc: missing $p"; return; fi
    if [ ! -r "$p" ]; then check_fail "$desc: unreadable $p"; return; fi
    if [ -n "$mode" ]; then
        m=$(stat -c '%04a' -- "$p" 2>/dev/null || echo '????')
        if [ "$m" != "$mode" ]; then check_fail "$desc: mode $m, expected $mode: $p"; return; fi
    fi
    check_ok "$desc: $p${mode:+ (mode $mode)}"
}

verify_exec() { # PATH DESC
    local p=$1 desc=$2 m
    if [ ! -f "$p" ]; then check_fail "$desc: missing $p"; return; fi
    if [ ! -x "$p" ]; then check_fail "$desc: not executable: $p"; return; fi
    m=$(stat -c '%04a' -- "$p" 2>/dev/null || echo '????')
    if [ "$m" != "0755" ]; then check_fail "$desc: mode $m, expected 0755: $p"; return; fi
    check_ok "$desc: $p (mode 0755)"
}

verify_braille_helper() { # PATH DESC
    local p=$1 desc=$2 m
    if [ ! -f "$p" ]; then check_fail "$desc: missing $p"; return; fi
    if [ ! -x "$p" ]; then check_fail "$desc: not executable: $p"; return; fi
    m=$(stat -c '%04a' -- "$p" 2>/dev/null || echo '????')
    if [ "$m" != "0755" ]; then
        check_fail "$desc: mode $m, expected 0755: $p"
    else
        check_ok "$desc: $p (mode 0755)"
    fi
    if helper_is_glibc_elf "$p"; then
        check_ok "$desc: host-glibc dynamic ELF (dlopens libbrlapi/liblouis at runtime)"
    else
        check_fail "$desc: not a host-glibc dynamic ELF: $p"
    fi
}

verify_webbridge() {
    local host=$webbridge_host_dst dir=$WEBBRIDGE_EXT_DIR err m sub
    verify_exec "$host" "Web Bridge native host"
    if [ -f "$host" ]; then
        if is_elf_file "$host"; then
            if command -v readelf >/dev/null 2>&1 \
                && ! readelf -l "$host" 2>/dev/null | grep -q 'INTERP'; then
                check_ok "Web Bridge native host: ELF executable (static; no PT_INTERP)"
            else
                check_ok "Web Bridge native host: ELF executable"
            fi
        else
            check_fail "Web Bridge native host is not an ELF executable: $host"
        fi
    fi
    verify_group "$dir/chromium" 0644 "gorca-web Chromium extension" \
        manifest.json background.js content.js
    verify_group "$dir/firefox" 0644 "gorca-web Firefox extension" \
        manifest.json background.js content.js
    for sub in "$dir" "$dir/chromium" "$dir/firefox"; do
        if [ ! -d "$sub" ]; then
            check_fail "gorca-web extension directory missing: $sub"
            continue
        fi
        m=$(stat -c '%04a' -- "$sub" 2>/dev/null || echo '????')
        if [ "$m" = "0755" ]; then
            check_ok "gorca-web extension directory mode: $sub (0755)"
        else
            check_fail "gorca-web extension directory mode is $m, expected 0755: $sub"
        fi
    done
    if [ -d "$dir" ]; then
        if err=$(webbridge_ext_error "$dir" 2>&1); then
            check_ok "gorca-web extension manifests: chromium + firefox (MV3 gorca-web)"
        else
            check_fail "gorca-web extension assets in $dir: $err"
        fi
    fi
}

verify_xkb_data() {
    local dir=/usr/share/X11/xkb
    if [ -r "$dir/symbols/us" ] && [ -r "$dir/symbols/ru" ]; then
        check_ok "XKB layout data: $dir (xkeyboard-config; needed for non-US quick-navigation grabs)"
    else
        check_fail "XKB layout data missing under $dir; install xkeyboard-config for layout-aware quick navigation"
    fi
}

verify_group() { # DIR MODE DESC REL...
    local dir=$1 mode=$2 desc=$3
    shift 3
    local rel p m bad=""
    for rel in "$@"; do
        p="$dir/$rel"
        if [ ! -f "$p" ]; then bad="$bad $rel(missing)"; continue; fi
        if [ ! -r "$p" ]; then bad="$bad $rel(unreadable)"; continue; fi
        m=$(stat -c '%04a' -- "$p" 2>/dev/null || echo '????')
        if [ "$m" != "$mode" ]; then bad="$bad $rel(mode $m)"; fi
    done
    if [ -z "$bad" ]; then check_ok "$desc: $dir ($# files, mode $mode)"; else check_fail "$desc ($dir):$bad"; fi
}

verify_unit() { # PATH EXPECTED_EXEC_LINE DESC
    local p=$1 expected=$2 desc=$3 m count
    if [ ! -f "$p" ]; then check_fail "$desc: missing $p"; return; fi
    m=$(stat -c '%04a' -- "$p" 2>/dev/null || echo '????')
    if [ "$m" != "0644" ]; then check_fail "$desc: mode $m, expected 0644: $p"; return; fi
    count=$(grep -c '^ExecStart=' "$p" || true)
    if [ "$count" != 1 ]; then check_fail "$desc: expected one ExecStart line, found $count: $p"; return; fi
    if ! grep -qxF "$expected" "$p"; then
        local got
        got=$(grep '^ExecStart=' "$p" | head -n 1)
        check_fail "$desc: $p has '$got', expected '$expected'"
        return
    fi
    check_ok "$desc: $p ($expected)"
}

verify_units() {
    local gorca_bin
    if [ "$MODE" = system ]; then gorca_bin="$BIN_DIR/gorca"; else gorca_bin="$bin"; fi
    local expected_gorca="ExecStart=$gorca_bin --speech=auto --impersonate-orca"
    local expected_identity="ExecStart=$gorca_bin --identity-helper"
    local expected_fallback="ExecStart=$BIN_DIR/gorca-fallback"
    verify_unit "$unit_dst" "$expected_gorca" "gorca.service"
    verify_unit "$id_dst" "$expected_identity" "gorca-identity.service"
    verify_unit "$fallback_unit_dst" "$expected_fallback" "gorca-fallback.service"
    if [ -f "$id_dst" ] && grep -Eq '^[[:space:]]*MemoryDenyWriteExecute[[:space:]]*=[[:space:]]*(yes|true|1|on)[[:space:]]*$' "$id_dst"; then
        check_fail "gorca-identity.service enables MemoryDenyWriteExecute, which crashes a UPX-packed gorca: $id_dst"
    elif [ -f "$id_dst" ]; then
        check_ok "gorca-identity.service: no MemoryDenyWriteExecute (UPX-compatible)"
    fi
    if [ ! -f "$unit_dst" ] || [ ! -f "$id_dst" ] || [ ! -f "$fallback_unit_dst" ]; then
        check_fail "systemd-analyze --user verify: unit files missing"
        return
    fi
    if ! command -v systemd-analyze >/dev/null 2>&1; then
        check_fail "systemd-analyze not found; cannot verify units"
        return
    fi
    local out rc
    set +e
    out=$(systemd-analyze --user verify "$unit_dst" "$id_dst" "$fallback_unit_dst" 2>&1)
    rc=$?
    set -e
    if [ "$rc" -eq 0 ]; then
        check_ok "systemd-analyze --user verify (3 units)"
    else
        check_fail "systemd-analyze --user verify (rc $rc): $out"
    fi
}

run_verify() {
    local f b n missing="" m
    say "verifying gorca installation ($MODE layout)"
    if [ "$MODE" = system ]; then
        verify_exec "$BIN_DIR/gorca" "gorca binary"
    fi
    if [ "$NO_BRAILLE_HELPER" = 0 ]; then
        verify_braille_helper "$braille_helper_dst" "braille helper (host glibc sidecar)"
    fi
    if [ "$NO_WEBBRIDGE" = 0 ]; then
        verify_webbridge
    fi
    verify_exec "$toggle_dst" "gorca-toggle"
    verify_exec "$fallback_dst" "gorca-fallback"
    if [ "$MODE" = system ]; then
        verify_exec "$fallback_alias_dst" "gorca-fallback.sh alias"
    elif [ -f "$fallback_alias_dst" ]; then
        verify_exec "$fallback_alias_dst" "gorca-fallback.sh alias"
    fi
    verify_exec "$settings_bin" "gorca-settings launcher"
    verify_group "$SETTINGS_LIB" 0644 "settings app" \
        gorca_settings/__init__.py gorca_settings/app.py i18n/en.msg i18n/ru.msg org.gorca.Control1.xml
    verify_file "$settings_desktop" 0644 "settings desktop entry"
    if [ -f "$settings_desktop" ]; then
        if grep -qxF 'DBusActivatable=false' "$settings_desktop" \
            && grep -qxF 'Icon=org.gorca.Settings' "$settings_desktop" \
            && grep -qxF 'Exec=gorca-settings' "$settings_desktop" \
            && grep -qxF 'StartupWMClass=org.gorca.Settings' "$settings_desktop"; then
            check_ok "settings desktop entry keys (DBusActivatable=false, Icon=org.gorca.Settings, Exec=gorca-settings)"
        else
            check_fail "settings desktop entry is missing expected keys: $settings_desktop"
        fi
    fi
    verify_file "$settings_icon" 0644 "settings icon"
    if [ -f "$settings_icon" ] && [ ! -s "$settings_icon" ]; then
        check_fail "settings icon is empty: $settings_icon"
    fi

    if [ "$MODE" = system ]; then
        verify_group "$LIB_DIR" 0644 "WASM extensions" \
            ext-gnome-shell/ext.toml ext-gnome-shell/ext_gnome_shell.wasm \
            ext-gnome-shell/i18n/en.msg ext-gnome-shell/i18n/ru.msg \
            ext-vte/ext.toml ext-vte/ext_vte.wasm \
            ext-vte/i18n/en.msg ext-vte/i18n/ru.msg
        local dir_mode
        dir_mode=$(stat -c '%04a' -- "$LIB_DIR" 2>/dev/null || echo '????')
        if [ "$dir_mode" = "0755" ]; then
            check_ok "extensions dir mode: $LIB_DIR (0755)"
        else
            check_fail "extensions dir mode is $dir_mode, expected 0755: $LIB_DIR"
        fi
    fi

    n=0
    for f in "$sounds_src"/*.wav; do
        [ -e "$f" ] || continue
        n=$((n + 1))
        b=$(basename "$f")
        if [ ! -f "$SOUND_DIR/$b" ]; then missing="$missing $b(missing)"; continue; fi
        if [ ! -r "$SOUND_DIR/$b" ]; then missing="$missing $b(unreadable)"; continue; fi
        m=$(stat -c '%04a' -- "$SOUND_DIR/$b" 2>/dev/null || echo '????')
        if [ "$m" != "0644" ]; then missing="$missing $b(mode $m)"; fi
    done
    if [ "$n" -eq 0 ]; then
        check_fail "no cue sound files found in $sounds_src"
    elif [ -z "$missing" ]; then
        check_ok "cue sounds: $SOUND_DIR ($n files, mode 0644)"
    else
        check_fail "cue sounds in $SOUND_DIR:$missing"
    fi

    verify_plugins
    verify_units

    if [ "$MODE" = system ] && [ "$NO_UDEV" = 0 ]; then
        verify_file "$UDEV_DIR/70-gorca-cpu-dma-latency.rules" 0644 "udev rule"
    fi

    if [ "$NO_EXTENSION" = 0 ]; then
        verify_group "$EXTENSION_DIR" 0644 "GNOME Shell helper extension" \
            metadata.json extension.js helper.js
        if [ -d "$EXTENSION_DIR" ]; then
            m=$(stat -c '%04a' -- "$EXTENSION_DIR" 2>/dev/null || echo '????')
            if [ "$m" = "0755" ]; then
                check_ok "helper extension dir mode: $EXTENSION_DIR (0755)"
            else
                check_fail "helper extension dir mode is $m, expected 0755: $EXTENSION_DIR"
            fi
            if [ -e "$EXTENSION_DIR/.dev" ]; then
                check_fail "helper extension has a dev marker: $EXTENSION_DIR/.dev"
            fi
            if grep -q '"uuid"[[:space:]]*:[[:space:]]*"gorca-helper@gorca"' "$EXTENSION_DIR/metadata.json" 2>/dev/null; then
                check_ok "helper extension uuid: gorca-helper@gorca"
            else
                check_fail "helper extension metadata uuid is not gorca-helper@gorca: $EXTENSION_DIR/metadata.json"
            fi
        fi
    fi

    if [ "$NO_KEYBINDING" = 0 ]; then
        if ! command -v gsettings >/dev/null 2>&1; then
            check_fail "keybinding: gsettings not available"
        else
            local ours cmd binding
            ours=$(find_ours)
            if [ -z "$ours" ]; then
                check_fail "keybinding: no custom keybinding points to $toggle_dst"
            else
                cmd=$(gsettings get "$(kb "$ours")" command 2>/dev/null || true)
                binding=$(gsettings get "$(kb "$ours")" binding 2>/dev/null || true)
                if [ "$cmd" = "'$toggle_dst'" ] && [ "$binding" = "'$bind_key'" ]; then
                    check_ok "keybinding: $bind_key -> $toggle_dst ($ours)"
                else
                    check_fail "keybinding at $ours is binding=$binding command=$cmd, expected binding='$bind_key' command='$toggle_dst'"
                fi
            fi
        fi
    fi

    verify_xkb_data
    python_deps_check
    if [ "$PY_DEPS_STATUS" = ok ]; then
        check_ok "settings Python runtime (Gtk 4.0, libadwaita 1, PyGObject, python3-dbus)"
    else
        check_fail "settings Python runtime missing: $PY_DEPS_MISSING (Debian 13: $PY_DEPS_HINT)"
    fi

    if [ "$VERIFY_FAILED" -eq 0 ]; then
        say "verify: ok ($VERIFY_TOTAL checks)"
        return 0
    fi
    say "verify: $VERIFY_FAILED of $VERIFY_TOTAL checks failed" >&2
    return 1
}

# ---- post-install notes -----------------------------------------------------------------

post_install_notes() {
    local uid cgroup
    uid=$(id -u)
    cgroup="/user.slice/user-${uid}.slice/user@${uid}.service/app.slice/gorca.service"
    local toggle_hint="systemctl --user start/stop gorca.service"
    if gsettings_available; then
        toggle_hint="Super+Alt+G or systemctl --user start/stop gorca.service"
    fi
    cat >&2 <<NOTE
note: install did not start, stop or restart any process or Orca, and did not enable units at
      login. Start/stop gorca with: $toggle_hint.
note: if gorca.service (or gorca-identity.service) is already running, restart it yourself to
      pick up the new files: systemctl --user daemon-reload && systemctl --user restart gorca.service
      (or press Super+Alt+G twice).
note: safe mode: --safe-mode, GORCA_SAFE_MODE=1 or two unclean starts in 60 s; leave with
      \`gorca safe-mode off\` (restarts the active gorca.service) or gorca+Ctrl+Shift+D.
note: fallback: gorca-fallback.service runs on OnFailure= after 3 starts in 60 s and execs
      Orca without --replace (never kills a running Orca; GORCA_FALLBACK_READER overrides the
      reader for tests). The toggle stops only our gorca/gorca-fallback units, never Orca.
note: safe-mode exit 75 restarts through systemd only after clearing the start limit; the
      leave path runs \`systemctl --user reset-failed gorca.service\` first (see supervision.md).
note: the units need systemd >= 254 for RestartMode=direct (Debian 13 has 257).
NOTE
    if [ "$PLUGINS_ACTIVE" = 1 ]; then
        cat >&2 <<NOTE
note: first-party plugins installed under $ADDONS_DIR (${#PIN_IDS[@]} pinned package(s); every
      digest equals plugins/pins.txt). gorca reads first-party packages only at startup:
      restart it (Super+Alt+G twice or systemctl --user restart gorca.service) to load them.
NOTE
    fi
    if [ "$NO_BRAILLE_HELPER" = 0 ]; then
        cat >&2 <<NOTE
note: braille helper installed at $braille_helper_dst (host glibc sidecar that dlopens
      libbrlapi and liblouis at runtime). Optional runtime packages on Debian/Ubuntu:
      libbrlapi0.8 (or brltty), liblouis20, liblouis-data. Without them braille reports
      Unavailable; speech and everything else keep working. The daemon finds it next to
      gorca or in PREFIX/libexec/gorca/; GORCA_BRAILLE_HELPER overrides the path.
NOTE
    fi
    if [ "$NO_WEBBRIDGE" = 0 ]; then
        local wb_host_flag=""
        if [ "$webbridge_host_dst" != "/usr/libexec/gorca/gorca-webbridge" ]; then
            wb_host_flag=" --host $webbridge_host_dst"
        fi
        cat >&2 <<NOTE
note: Web Bridge native host installed at $webbridge_host_dst and gorca-web WebExtension assets
      at $WEBBRIDGE_EXT_DIR/{chromium,firefox} (preview, config default [webbridge] enabled=false).
      Nothing is registered automatically and browser profiles are untouched: load/unpack the
      extension in the browser and write the user-level native-messaging manifests explicitly:
        gorca webbridge install --browser firefox,chromium$wb_host_flag
      Uninstall them with \`gorca webbridge uninstall\` (never run by package scripts).
NOTE
    fi
    if [ "$NO_EXTENSION" = 0 ]; then
        cat >&2 <<NOTE
note: GNOME Shell helper extension installed at $EXTENSION_DIR (ShellHelper v4: capture, pointer,
      activate, and opt-in clipboard text up to 4 MiB). GNOME Shell scans extensions only at
      startup: log out and back in, then enable it (if user extensions are disabled, turn them on
      first):
        gsettings set org.gnome.shell disable-user-extensions false   # if currently true
        gnome-extensions enable gorca-helper@gorca
      If this replaced an already enabled extension (e.g. v3 -> v4), Shell runs the old code until
      the extension is reloaded: disable/re-enable it or log out and back in (next login), then
      restart gorca.service if running:
        gnome-extensions disable gorca-helper@gorca && gnome-extensions enable gorca-helper@gorca
        systemctl --user restart gorca.service
      Allow-list gorca in /etc/gorca/shell-helper.json (root-owned, authoritative) or
      ~/.config/gorca/shell-helper.json (mode 0600). The helper requires the executable AND the
      full cgroup path; activation of gorca Settings needs the \`activate\` cap and the desktop id;
      virtual clipboard text needs the \`clipboard\` cap (v4):
        {"allowed":[{"exe":"$BIN_DIR/gorca","cgroup":"$cgroup","caps":["capture","pointer","activate","clipboard"],"apps":["org.gorca.Settings.desktop"]}]}
      (omit "pointer" if mouse emulation is not wanted, or "clipboard" if clipboard text is not
      wanted; gorca works without the helper).
NOTE
    fi
}

# ---- install / uninstall ----------------------------------------------------------------

if [ "$VERIFY" = 1 ]; then
    run_verify
    exit $?
fi

if [ "$UNINSTALL" = 1 ]; then
    stop_units_for_uninstall
    remove_file "$unit_dst"
    remove_file "$id_dst"
    remove_file "$fallback_unit_dst"
    remove_file "$toggle_dst"
    remove_file "$fallback_dst"
    remove_file "$fallback_alias_dst"
    uninstall_settings
    uninstall_sounds
    uninstall_plugins
    uninstall_extension
    uninstall_webbridge
    if [ "$MODE" = system ]; then
        remove_file "$BIN_DIR/gorca"
        if [ "$NO_BRAILLE_HELPER" = 0 ]; then
            remove_file "$braille_helper_dst"
        fi
        remove_tree "$LIB_DIR"
        uninstall_udev
    fi
    daemon_reload
    remove_keybinding
    [ "$DRY_RUN" = 1 ] && { say "dry run: no changes made"; exit 0; }

    # Remove empty directories (bottom-up, only known install paths; never non-empty dirs).
    if [ "$MODE" = system ]; then
        cleanup_path "$BIN_DIR" "$PREFIX"
        if [ "$NO_BRAILLE_HELPER" = 0 ]; then
            cleanup_dirs "$(dirname "$braille_helper_dst")" "$PREFIX"
        fi
        if [ "$NO_WEBBRIDGE" = 0 ]; then
            cleanup_dirs "$(dirname "$webbridge_host_dst")" "$PREFIX"
            cleanup_path "$WEBBRIDGE_EXT_DIR" "$PREFIX"
        fi
        cleanup_dirs "$LIB_DIR" "$PREFIX"
        cleanup_path "$SETTINGS_LIB" "$PREFIX"
        cleanup_path "$DESKTOP_DIR" "$PREFIX"
        cleanup_path "$ICON_DIR" "$PREFIX"
        if [ "$PLUGINS_ACTIVE" = 1 ]; then cleanup_dirs "$ADDONS_DIR" /usr/lib; fi
        case "$SOUND_DIR" in
            /usr/share/*) cleanup_dirs "$SOUND_DIR" /usr/share ;;
            *) cleanup_path "$SOUND_DIR" "$PREFIX" ;;
        esac
        cleanup_dirs "$PREFIX" "$(dirname "$PREFIX")"
    else
        cleanup_path "$BIN_DIR" "$HOME"
        cleanup_path "$SETTINGS_LIB" "$HOME"
        cleanup_path "$DESKTOP_DIR" "$HOME"
        cleanup_path "$ICON_DIR" "$HOME"
        cleanup_path "$SOUND_DIR" "$HOME"
        if [ "$NO_WEBBRIDGE" = 0 ]; then cleanup_path "$WEBBRIDGE_EXT_DIR" "$HOME"; fi
        if [ "$PLUGINS_ACTIVE" = 1 ]; then cleanup_path "$ADDONS_DIR" "$HOME"; fi
    fi
    cleanup_path "$EXTENSION_DIR" "$HOME"
    cleanup_path "$UNIT_DIR" "$HOME"
    if [ "$MODE" = system ] && [ "$NO_UDEV" = 0 ] && [ -n "$UDEV_DIR" ]; then
        cleanup_path "$UDEV_DIR" "/etc"
    fi
    say "gorca units, scripts, settings, extensions, sounds and keybinding removed"
    exit 0
fi

build_plugins
build_braille_helper
build_webbridge
validate_install_inputs

if [ "$MODE" = system ]; then
    install_extensions
    install_file "$bin" "$BIN_DIR/gorca" 0755
    install_file "$toggle_src" "$toggle_dst" 0755
    install_file "$fallback_src" "$fallback_dst" 0755
    install_file "$fallback_src" "$fallback_alias_dst" 0755
    if [ "$DRY_RUN" = 0 ]; then
        say "installed: $BIN_DIR/gorca, $toggle_dst, $fallback_dst, $fallback_alias_dst"
    fi
else
    if [ -L "$SOUND_DIR" ]; then rm -f -- "$SOUND_DIR"; fi
    install_file "$toggle_src" "$toggle_dst" 0755
    install_file "$fallback_src" "$fallback_dst" 0755
fi
install_braille_helper
install_webbridge

install_plugins
if [ "$DRY_RUN" = 0 ]; then
    if [ "$MODE" = system ]; then
        post_install_plugins_check "$BIN_DIR/gorca"
    else
        post_install_plugins_check "$bin"
    fi
fi
install_settings
install_sounds
# Units: dev points at GORCA_BIN; system points at PREFIX/bin (rewritten so --prefix works).
if [ "$MODE" = system ]; then
    write_units "$BIN_DIR/gorca" "$BIN_DIR/gorca-fallback"
else
    write_units "$bin" "$BIN_DIR/gorca-fallback"
fi
install_udev
install_extension
daemon_reload
install_keybinding
report_python_deps

if [ "$DRY_RUN" = 1 ]; then
    say "dry run: no changes made"
    exit 0
fi

if [ "$MODE" = system ]; then
    say "start/stop gorca with $toggle_dst (Super+Alt+G) or systemctl --user start/stop gorca.service;"
    say "the service is not enabled at login. docs/user-guide/install.md has the full checklist."
fi
post_install_notes
