#!/bin/bash
# M7a end-to-end runner: gorca (daemon) + a PRIVATE Firefox + the emulated Mutter, all inside
# private sessions. Nothing here touches the user's live session.
#
#   tests/web/m7/run_m7.sh <label> [e2e options]       the M7a scenarios (B0 W1 BR1 BR2 W2 W2b W3 FM1 FM2)
#   tests/web/m7/run_m7.sh --probe <cmd...>            run <cmd> inside the same private setup
#
# Two private worlds, because the emulated Mutter (fake_mutter.py) owns
# org.freedesktop.a11y.Manager on the session bus that gorca watches, and a real compositor
# would want the same name:
#   * the AT-SPI session  (tests/harness/run-isolated.sh): session bus + a11y bus + registryd,
#     gorca, fake_mutter, the mock speech server, Firefox (as an AT-SPI application);
#   * the compositor world: its own dbus-daemon and a headless gnome-shell on a unique Wayland
#     socket, so Firefox has a display. Firefox reaches it through an absolute WAYLAND_DISPLAY.
#
# env: M7_FIREFOX (default firefox), M7_KEEP=1 keeps the compositor world's temp dir.
# Teardown signals only the PIDs recorded here (CLAUDE.md "Live-session safety"); never by name.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
cd "$ROOT" || exit 1
. ./env.sh

PROBE=0
if [ "${1:-}" = "--probe" ]; then PROBE=1; shift; fi
LABEL=${1:-m7}
[ "$PROBE" = 1 ] || shift

if [ "$PROBE" = 0 ]; then
  echo "== host: load $(cat /proc/loadavg) =="
  cargo build --release -p gorca-bench --bins -p gorca-daemon || exit 2
fi

upargs=()
[ "${M7_KEEP:-0}" = 1 ] && upargs+=(--keep)
cleanup() { . "$ROOT/tests/web/probes/private_a11y_env.sh" down 2>/dev/null; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# --- the compositor world (private_a11y_env -> tools/private-session.sh) ---------------------
. "$ROOT/tests/web/probes/private_a11y_env.sh" up "${upargs[@]}" || exit 3
export GORCA_M7_WAYLAND="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
export GORCA_M7_CBUS="$DBUS_SESSION_BUS_ADDRESS"
echo "private compositor: $GORCA_M7_WAYLAND" >&2

# --- the AT-SPI world -----------------------------------------------------------------------
export GORCA_PASSTHROUGH="GORCA_E2E_READER_LOG GORCA_M7_WAYLAND GORCA_M7_CBUS GORCA_M7_FIREFOX GORCA_E2E_SCRIPTS MOZ_ENABLE_WAYLAND GORCA_M7_BROWSER GORCA_M7_CHROMIUM GORCA_M9_AT GORCA_M9_CHROMIUM_ARGS GORCA_M9_BROWSER_FIRST GORCA_TAP_TRACE"
export GORCA_M7_FIREFOX=${M7_FIREFOX:-firefox}
export MOZ_ENABLE_WAYLAND=1
export GORCA_E2E_SCRIPTS=$ROOT/tests/harness
unset XDG_RUNTIME_DIR TMPDIR

if [ "$PROBE" = 1 ]; then
  tests/harness/run-isolated.sh -- "$@"
  exit $?
fi
# the reader's stderr (with the `gorca_phase` timing lines) lands next to the results
mkdir -p "bench/results/e2e/$LABEL"
export GORCA_E2E_READER_LOG=$ROOT/bench/results/e2e/$LABEL/reader-$(date -u +%Y%m%dT%H%M%SZ).log
tests/harness/run-isolated.sh target/release/e2e run --label "$LABEL" \
  --reader "daemon:$ROOT/target/release/gorca,--impersonate-orca" \
  --reader-env GORCA_M7=1 --reader-env NO_COLOR=1 --reader-env RUST_LOG=${M7_RUST_LOG:-warn,gorca_phase=info} "$@"
exit $?
