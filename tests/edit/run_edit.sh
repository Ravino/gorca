#!/bin/bash
# Run a command next to REAL GTK/gedit/Text Editor/Firefox/Chromium/gnome-terminal windows in private
# sessions (the editing matrix, docs/reports/unified-editing.md). Nothing here touches the user's
# live session (CLAUDE.md "Live-session safety").
#
#   tests/edit/run_edit.sh <cmd...>
#
#   * the compositor world (tests/web/probes/private_a11y_env.sh -> tools/private-session.sh): its
#     own session bus, a11y bus, private system bus and headless gnome-shell 48 on a unique Wayland
#     socket; variables of the VTE and M7 rigs are set (GORCA_VTE_*, GORCA_M7_*);
#   * the AT-SPI world (tests/harness/run-isolated.sh): session bus, a11y bus, registryd, in which
#     <cmd> runs with those variables passed through.
#
# Teardown signals only recorded PIDs / process groups, never by name. ED_KEEP=1 keeps the dirs.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
cd "$ROOT" || exit 1
. ./env.sh

upargs=()
[ "${ED_KEEP:-0}" = 1 ] && upargs+=(--keep)
cleanup() { . "$HERE/../web/probes/private_a11y_env.sh" down 2>/dev/null; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

. "$HERE/../web/probes/private_a11y_env.sh" up "${upargs[@]}" || exit 3
export GORCA_VTE_WAYLAND="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
export GORCA_VTE_CBUS="$DBUS_SESSION_BUS_ADDRESS"
export GORCA_VTE_TOOLS=$ROOT/tests/term
export GORCA_M7_WAYLAND=$GORCA_VTE_WAYLAND
export GORCA_M7_CBUS=$GORCA_VTE_CBUS
export GORCA_ED_TOOLS=$HERE
export GORCA_E2E_SCRIPTS=$ROOT/tests/harness
export MOZ_ENABLE_WAYLAND=1
# Chromium learns that a screen reader runs the way it does for gorca (an `orca` process, full
# accessibility mode with inline text boxes: visual lines); GORCA_M9_AT=poke gives paragraph lines.
export GORCA_M9_AT=${GORCA_M9_AT:-orca}
echo "private compositor: $GORCA_VTE_WAYLAND" >&2

export GORCA_PASSTHROUGH="GORCA_VTE_WAYLAND GORCA_VTE_CBUS GORCA_VTE_TOOLS GORCA_M7_WAYLAND GORCA_M7_CBUS GORCA_ED_TOOLS GORCA_E2E_SCRIPTS MOZ_ENABLE_WAYLAND GORCA_M7_BROWSER GORCA_M7_CHROMIUM GORCA_M9_AT GORCA_ED_TARGETS GORCA_ED_OUT GORCA_E2E_READER_LOG GORCA_ED_PLAN GORCA_ED_PHASE GORCA_ED_PROBE"
unset XDG_RUNTIME_DIR TMPDIR
tests/harness/run-isolated.sh -- "$@"
rc=$?
cleanup
exit $rc
