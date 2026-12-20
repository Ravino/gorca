#!/bin/bash
# Run a command next to a REAL gnome-terminal-server (VTE) in private sessions. Nothing here touches
# the user's live session (CLAUDE.md "Live-session safety").
#
#   tests/term/run_real_vte.sh <cmd...>
#
#   * the compositor world (tests/web/probes/private_a11y_env.sh -> tools/private-session.sh): its
#     own session bus, a11y bus, private system bus and a headless gnome-shell 48 on a unique
#     Wayland socket, so the terminal has a display and (via tests/web/m7/rd.py) a RemoteDesktop
#     session that gives the headless seat a keyboard;
#   * the AT-SPI world (tests/harness/run-isolated.sh): session bus, a11y bus, registryd. <cmd> runs
#     in it with GORCA_VTE_WAYLAND (the compositor socket) and GORCA_VTE_CBUS (its bus) set.
#
# Teardown signals only recorded PIDs / process groups, never by name. VTE_KEEP=1 keeps the dirs.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
cd "$ROOT" || exit 1
. ./env.sh

upargs=()
[ "${VTE_KEEP:-0}" = 1 ] && upargs+=(--keep)
cleanup() { . "$HERE/../web/probes/private_a11y_env.sh" down 2>/dev/null; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

. "$HERE/../web/probes/private_a11y_env.sh" up "${upargs[@]}" || exit 3
export GORCA_VTE_WAYLAND="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
export GORCA_VTE_CBUS="$DBUS_SESSION_BUS_ADDRESS"
export GORCA_VTE_TOOLS=$HERE
echo "private compositor: $GORCA_VTE_WAYLAND" >&2

export GORCA_PASSTHROUGH="GORCA_VTE_WAYLAND GORCA_VTE_CBUS GORCA_VTE_TOOLS GORCA_VTE_OUT GORCA_E2E_READER_LOG GORCA_VV_KEEP_DIR GORCA_VD_ROUNDS GORCA_V2_SECS GORCA_VK_SECS GORCA_VK_LOG GORCA_VK_FLOOD_SECS"
unset XDG_RUNTIME_DIR TMPDIR
tests/harness/run-isolated.sh -- "$@"
rc=$?
cleanup
exit $rc
