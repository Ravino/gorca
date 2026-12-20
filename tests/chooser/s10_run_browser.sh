#!/bin/bash
# M15 S-10 browser find runner: the M8-EL scenario against a private Firefox or Chromium in the
# two private worlds of tests/web/m8/run_m8.sh (compositor world via private_a11y_env, AT-SPI
# world via tests/harness/run-isolated.sh). Nothing touches the live session.
#
#   tests/chooser/s10_run_browser.sh <firefox|chromium> <label> <out-dir> <bin-dir> [e2e-m8 opts]
#
# Adapted from tests/web/m8/run_m8.sh (run from a clean snapshot in /tmp by run_s10.sh):
# no build here; binaries come from <bin-dir> (a dedicated /tmp target); results go to
# <out-dir>; Chromium uses the daemon wake path (GORCA_M9_AT=isenabled) and IsEnabled only.
set -u
KIND=${1:?firefox|chromium}
LABEL=${2:?label}
OUT_DIR=${3:?out-dir}
BIN_DIR=${4:?bin-dir}
shift 4

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT" || exit 3

export GORCA_M7_FIREFOX=${S10_FIREFOX:-firefox}
export MOZ_ENABLE_WAYLAND=1
export GORCA_E2E_SCRIPTS=$ROOT/tests/harness
case "$KIND" in
  firefox) ;;
  chromium)
    CHR=${S10_CHROMIUM:-$(command -v chromium || true)}
    [ -x "$CHR" ] || { echo "s10_run_browser: no Chromium binary" >&2; exit 3; }
    export GORCA_M7_BROWSER=chromium
    export GORCA_M7_CHROMIUM=$CHR
    export GORCA_M9_AT=${M9_AT:-isenabled}
    export GORCA_M9_CHROMIUM_ARGS=${M9_ARGS:-}
    export GORCA_HARNESS_SCREEN_READER=0
    echo "chromium: $CHR ($("$CHR" --version 2>&1 | head -1))" >&2
    ;;
  *) echo "usage: $0 firefox|chromium label out-dir bin-dir [opts]" >&2; exit 64 ;;
esac

PIDS=()
upargs=()
cleanup() {
  for ((i=${#PIDS[@]}-1; i>=0; i--)); do kill "${PIDS[i]}" 2>/dev/null; done
  sleep 1
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill -0 "$p" 2>/dev/null && kill -KILL "$p" 2>/dev/null; done
  . "$ROOT/tests/web/probes/private_a11y_env.sh" down 2>/dev/null
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

echo "== $LABEL ($KIND): load $(cat /proc/loadavg) ==" >&2
. "$ROOT/tests/web/probes/private_a11y_env.sh" up "${upargs[@]}" || exit 3
export GORCA_M7_WAYLAND="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
export GORCA_M7_CBUS="$DBUS_SESSION_BUS_ADDRESS"
echo "private compositor: $GORCA_M7_WAYLAND" >&2

export GORCA_PASSTHROUGH="GORCA_E2E_READER_LOG GORCA_M7_WAYLAND GORCA_M7_CBUS GORCA_M7_FIREFOX GORCA_E2E_SCRIPTS GORCA_M8_STEPS GORCA_M8_DUMP MOZ_ENABLE_WAYLAND GORCA_M7_BROWSER GORCA_M7_CHROMIUM GORCA_M9_AT GORCA_M9_CHROMIUM_ARGS GORCA_M9_BROWSER_FIRST"
unset XDG_RUNTIME_DIR TMPDIR

mkdir -p "$OUT_DIR"
export GORCA_E2E_READER_LOG="$OUT_DIR/reader-$(date -u +%Y%m%dT%H%M%SZ).log"
BIN="$BIN_DIR/gorca"
[ -x "$BIN_DIR/e2e-m8" ] || { echo "s10_run_browser: missing $BIN_DIR/e2e-m8" >&2; exit 3; }
[ -x "$BIN" ] || { echo "s10_run_browser: missing $BIN" >&2; exit 3; }

if [ "${S10_MOCK_HELPER:-0}" = 1 ]; then
  rm -f "$OUT_DIR/mock.ready" "$OUT_DIR/mock.log"
  tests/harness/run-isolated.sh bash "$ROOT/tests/chooser/s10_browser_inner.sh" \
    "$ROOT/tests/chooser/s10_mock_helper.py" "$OUT_DIR/mock.ready" "$BIN_DIR/e2e-m8" \
    run --label "$LABEL" \
    --reader "daemon:$BIN,--impersonate-orca" \
    --reader-env GORCA_M7=1 --reader-env GORCA_M8=1 --reader-env NO_COLOR=1 \
    --reader-env RUST_LOG=${M7_RUST_LOG:-warn,gorca_phase=info,gorca_core::browse=info} \
    --out "$OUT_DIR" "$@"
else
  tests/harness/run-isolated.sh "$BIN_DIR/e2e-m8" run --label "$LABEL" \
    --reader "daemon:$BIN,--impersonate-orca" \
    --reader-env GORCA_M7=1 --reader-env GORCA_M8=1 --reader-env NO_COLOR=1 \
    --reader-env RUST_LOG=${M7_RUST_LOG:-warn,gorca_phase=info,gorca_core::browse=info} \
    --out "$OUT_DIR" "$@"
fi
rc=$?
if [ -f "$GORCA_E2E_READER_LOG" ]; then
  bad=$(grep -c "legacy and fused values disagree" "$GORCA_E2E_READER_LOG")
  summary=$(grep 'phase="agree"' "$GORCA_E2E_READER_LOG" | tail -1 | grep -o 'checked=[0-9]* disagreements=[0-9]*')
  echo "== agreement gate: ${summary:-no fusion summary logged}; disagreement warnings: $bad" >&2
  if [ "$bad" != 0 ]; then rc=1; fi
fi
exit $rc
