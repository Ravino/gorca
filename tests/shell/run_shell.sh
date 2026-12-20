#!/bin/bash
# run_shell.sh - run <cmd...> inside ONE private world (tools/private-session.sh) in which a real
# headless GNOME Shell 48 is an AT-SPI application on a private a11y bus (M4b ground-truth rig).
#
#   tests/shell/run_shell.sh [--no-unsafe] [--keep] [--] <cmd...>
#   tests/shell/run_shell.sh -- /usr/bin/python3 tests/shell/probe_shell.py --out DIR
#
# The private session provides: session bus, a11y bus, registryd, a private system bus, a fresh
# XDG_RUNTIME_DIR/HOME/TMPDIR, and a headless `gnome-shell --headless --wayland --no-x11
# --unsafe-mode` on a unique Wayland socket, with org.a11y.Status IsEnabled/ScreenReaderEnabled
# already set so Shell/Clutter's cally + atk-bridge registers on the session's a11y bus.
#
# The Shell owns org.freedesktop.a11y.Manager and org.freedesktop.Notifications on the private
# session bus. !! DO NOT start tests/harness/fake_mutter.py in this world (it wants the same
# org.freedesktop.a11y.Manager name).
#
# Env exported to <cmd> (also printed on stderr as KEY=VALUE lines before it starts):
#   DBUS_SESSION_BUS_ADDRESS, AT_SPI_BUS_ADDRESS (= GORCA_A11Y_BUS_ADDRESS), XDG_RUNTIME_DIR,
#   WAYLAND_DISPLAY, GORCA_SHELL_PID, GORCA_SHELL_LOG, GORCA_M7_CBUS (= session bus; for
#   tests/web/m7/rd.py and selcopy/rd2.py), GORCA_HARNESS_DIR.
# Teardown: tools/private-session.sh signals only the process groups it started and sweeps /proc
# for processes whose environment mentions its temp dir.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)

UNSAFE=1; KEEP=()
while [ $# -gt 0 ]; do
  case "$1" in
    --no-unsafe) UNSAFE=0 ;;
    --keep) KEEP=(--keep) ;;
    --) shift; break ;;
    -*) echo "run_shell: unknown option $1" >&2; exit 64 ;;
    *) break ;;
  esac
  shift
done
[ $# -gt 0 ] || { echo "run_shell: no command" >&2; exit 64; }
export GORCA_PASSTHROUGH="${GORCA_PASSTHROUGH:-} GORCA_PROBE_FILTER"
opts=()
[ "$UNSAFE" = 1 ] && opts+=(--unsafe)
opts+=("${KEEP[@]}")
exec "$ROOT/tools/private-session.sh" "${opts[@]}" -- bash -c '
  export GORCA_M7_CBUS="$DBUS_SESSION_BUS_ADDRESS"
  {
    echo "== private shell world =="
    echo "load=$(cat /proc/loadavg)"
    for v in DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS XDG_RUNTIME_DIR WAYLAND_DISPLAY GORCA_SHELL_PID GORCA_SHELL_LOG GORCA_HARNESS_DIR GORCA_M7_CBUS; do echo "$v=${!v}"; done
  } >&2
  exec "$@"' _ "$@"
