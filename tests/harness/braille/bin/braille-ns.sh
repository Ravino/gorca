#!/usr/bin/env bash
# braille-ns.sh - run a command inside a private unprivileged user+mount+network
# namespace for the braille harness (ADR-0009 section 14.4).
#
# Inside the namespace:
#   * its own loopback only (127.0.0.1:4101 is private, never the host's);
#   * /var/lib/BrlAPI is a private tmpfs, so the default BrlAPI Unix socket and
#     lock file never touch the live /var/lib/BrlAPI;
#   * a fresh temp root /tmp/gorca-brl.XXXXXX with private HOME/XDG/TMPDIR;
#   * BRLAPI_HOST=127.0.0.1, BRLAPI_AUTH=none, CONTROLVT=0 are exported.
#
# The wrapper never starts/stops the system brltty.service and only records/
# kills PIDs that the harness itself starts.  The temp root is removed on
# success unless GORCA_BRAILLE_KEEP=1; it is kept on failure for debugging.
#
# Usage: tests/harness/braille/bin/braille-ns.sh [--keep] <cmd> [args...]
set -u

SELF=$(readlink -f "$0")
die() { echo "braille-ns: $*" >&2; exit 70; }

if [ "${GORCA_BRAILLE_NS:-0}" = "1" ]; then
  ROOT=${GORCA_BRAILLE_ROOT:?GORCA_BRAILLE_ROOT must be set inside the namespace}
  command -v ip >/dev/null 2>&1 || die "ip (iproute2) is required for the private loopback"
  ip link set lo up >/dev/null 2>&1 || die "cannot bring up private loopback"
  [ -d /var/lib/BrlAPI ] || die "/var/lib/BrlAPI does not exist (cannot hide it)"
  mount -t tmpfs tmpfs /var/lib/BrlAPI >/dev/null 2>&1 || die "cannot mount private tmpfs over /var/lib/BrlAPI"
  if ! awk '$5 == "/var/lib/BrlAPI" && $0 ~ / - tmpfs / {found=1} END {exit !found}' /proc/self/mountinfo; then
    die "/var/lib/BrlAPI is not private after mount"
  fi
  export HOME="$ROOT/home" XDG_RUNTIME_DIR="$ROOT/run" TMPDIR="$ROOT/tmp"
  export XDG_CONFIG_HOME="$ROOT/config" XDG_DATA_HOME="$ROOT/data"
  export XDG_CACHE_HOME="$ROOT/cache" XDG_STATE_HOME="$ROOT/state"
  export BRLAPI_HOST=127.0.0.1 BRLAPI_AUTH=none CONTROLVT=0
  export GORCA_BRAILLE_NS=1 GORCA_BRAILLE_ROOT="$ROOT"
  # Never inherit anything that names the live session/display.
  unset DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS AT_SPI_BUS_ADDRESS \
        GORCA_A11Y_BUS_ADDRESS WAYLAND_DISPLAY DISPLAY
  exec "$@"
fi

KEEP=${GORCA_BRAILLE_KEEP:-0}
if [ "${1:-}" = "--keep" ]; then KEEP=1; shift; fi
[ $# -gt 0 ] || die "no command (usage: braille-ns.sh <cmd> [args...])"
command -v unshare >/dev/null 2>&1 || die "unshare (util-linux) is required"

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/gorca-brl.XXXXXX") || die "mktemp failed"
chmod 700 "$ROOT" || die "chmod failed"
mkdir -p "$ROOT/run" "$ROOT/home" "$ROOT/tmp" "$ROOT/config" "$ROOT/data" "$ROOT/cache" "$ROOT/state" || die "mkdir failed"
chmod 700 "$ROOT/run"

set +e
unshare -Urmn -- env GORCA_BRAILLE_NS=1 GORCA_BRAILLE_ROOT="$ROOT" \
  PATH="${PATH:-/usr/bin:/bin}" LANG="${LANG:-C.UTF-8}" LC_ALL="${LC_ALL:-C.UTF-8}" \
  "$SELF" "$@"
rc=$?
set -e

if [ "$KEEP" = "1" ] || [ "$rc" != "0" ]; then
  echo "braille-ns: kept $ROOT" >&2
else
  rm -rf "$ROOT"
fi
exit $rc
