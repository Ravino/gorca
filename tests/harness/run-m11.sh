#!/usr/bin/env bash
# M11 verification gates (ADR-0013 section 5): SELF, H1-H9, M1-M3.
#
# Usage: tests/harness/run-m11.sh [all|SELF|H1|H2|H3|H4|H6|H7|H8|H9|M1|M2|M3]
#
# Every gate except H8's host-manager probe runs inside tools/private-session.sh --no-display
# (private session/system/a11y buses + registryd, private HOME/XDG/TMPDIR, env -i, live-bus
# leak check). H8's static systemd-analyze verify and its unique transient StateDirectory probe
# need the host user manager and run before entering the session; they never touch gorca.service
# or any live unit (unique unit/dir name, removed by the probe).
#
# Results (per-gate .json/.log + summary) go to $GORCA_M11_OUT or a fresh /tmp/gorca-m11-results.*
# directory printed on exit. Exit: 0 all selected passed; 1 failure; 77 no failure but at least
# one gate skipped/pending (e.g. the binary lacks a knob that S-4/S-6 has not landed yet).
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
GATE=${1:-all}

if [ "$GATE" = "-h" ] || [ "$GATE" = "--help" ]; then
  sed -n '2,/^set -u$/p' "$0" | sed '$d;s/^# \{0,1\}//'
  exit 0
fi

if [ "${GORCA_M11_INNER:-}" != "1" ] && [ "${GORCA_PRIVATE_SESSION:-}" != "1" ]; then
  # Keep the results outside the private session's temp root (removed on teardown).
  if [ -z "${GORCA_M11_OUT:-}" ]; then
    GORCA_M11_OUT=$(mktemp -d "${TMPDIR:-/tmp}/gorca-m11-results.XXXXXX") || exit 70
  fi
  mkdir -p "$GORCA_M11_OUT"
  export GORCA_M11_OUT
  export GORCA_M11_INNER=1
  PT="GORCA_M11_INNER GORCA_M11_OUT"
  for v in GORCA_BIN GORCA_M11_H1_REPEATS GORCA_M11_H1_PANIC_LANE GORCA_M11_M1_REPEATS \
           GORCA_M11_M2_SAMPLES GORCA_M11_M2_ROUNDS GORCA_M11_M2_STORM_SECS \
           CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG CARGO_INCREMENTAL; do
    if [ -n "${!v+x}" ]; then export "$v"; PT="$PT $v"; fi
  done
  for v in PATH LANG LC_ALL TERM CARGO_HOME RUSTUP_HOME CARGO_TARGET_DIR CARGO_BUILD_JOBS \
           RUST_TEST_THREADS RUST_LOG RUST_BACKTRACE GOROOT GOPATH GOMODCACHE GOTOOLCHAIN \
           VIRTUAL_ENV LD_LIBRARY_PATH; do
    if [ -n "${!v+x}" ]; then export "$v"; fi
  done
  host_rc=""
  if [ "$GATE" = "H8" ] || [ "$GATE" = "all" ]; then
    /usr/bin/python3 "$HERE/m11_gates.py" H8 --host --out "$GORCA_M11_OUT"
    host_rc=$?
    if [ "$GATE" = "H8" ]; then
      echo "results: $GORCA_M11_OUT"
      exit "$host_rc"
    fi
  fi
  GORCA_PASSTHROUGH="$PT" "$REPO/tools/private-session.sh" --no-display --quiet -- \
    bash "$0" "$GATE"
  rc=$?
  if [ -n "$host_rc" ] && [ "$host_rc" != 0 ]; then rc=1; fi
  echo "results: $GORCA_M11_OUT"
  exit "$rc"
fi

# Inside the private session.
OUT=${GORCA_M11_OUT:?}
/usr/bin/python3 "$HERE/m11_gates.py" "$GATE" --out "$OUT"
