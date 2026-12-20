#!/bin/bash
# M8 gate runner (NVDA browse-mode parity, docs/plan/m8-spec.md): gorca (daemon) + a PRIVATE
# Firefox + the emulated Mutter, all inside private sessions. Nothing here touches the user's live
# session. Same two private worlds as tests/web/m7/run_m7.sh.
#
#   tests/web/m8/run_m8.sh <label> [e2e-m8 options]    all scenarios (--only M8-QN,M8-TB ... to pick; --quick)
#   tests/web/m8/run_m8.sh --list                      the scenario and step table (no rig)
#   tests/web/m8/run_m8.sh --probe <cmd...>            run <cmd> inside the same private setup
#
# Expected-fail steps do not fail the run; unexpected failures and latency gates do (see
# crates/gorca-bench/src/bin/e2e_m8.rs). Results: bench/results/e2e/<label>/<UTC>{.json,.txt,-steps.md}.
#
# Two private worlds, because the emulated Mutter (fake_mutter.py) owns
# org.freedesktop.a11y.Manager on the session bus that gorca watches, and a real compositor
# would want the same name:
#   * the AT-SPI session  (tests/harness/run-isolated.sh): session bus + a11y bus + registryd,
#     gorca, fake_mutter, the mock speech server, Firefox (as an AT-SPI application);
#   * the compositor world: its own dbus-daemon and a headless gnome-shell on a unique Wayland
#     socket, so Firefox has a display. Firefox reaches it through an absolute WAYLAND_DISPLAY.
#
# env: M8_READER_BIN (the gorca binary under test; default target/release/gorca), M7_FIREFOX (default firefox), M7_KEEP=1 keeps the compositor world's temp dir,
# GORCA_M8_STEPS=QN.h,QN.k restricts the steps of a scripted scenario to those id prefixes;
# M8_IP=1 installs and trusts the dummy input-policy site plugin (tests/fixtures/plugins/input-policy-site)
# for the scenarios M8-IP and M8-IPR (ADR-0032); M8_IP=0 runs the daemon with plugins on but without it
# (the control M8-IP0). Use with --only M8-IP,M8-IPR or --only M8-IP0. Without M8_IP those skip.
# GORCA_M8_DUMP=1 keeps the speech and bus tail of every failing step next to the results.
# Teardown signals only the PIDs recorded here (CLAUDE.md "Live-session safety"); never by name.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
cd "$ROOT" || exit 1
. ./env.sh

if [ "${1:-}" = "--list" ]; then
  . ./env.sh
  cargo build --release -p gorca-bench --bins >/dev/null || exit 2
  exec target/release/e2e-m8 list
fi
PROBE=0
if [ "${1:-}" = "--probe" ]; then PROBE=1; shift; fi
LABEL=${1:-m8}
[ "$PROBE" = 1 ] || shift

if [ "$PROBE" = 0 ]; then
  echo "== host: load $(cat /proc/loadavg) =="
  cargo build --release -p gorca-bench --bins -p gorca-daemon || exit 2
fi

PIDS=()
upargs=()
[ "${M7_KEEP:-0}" = 1 ] && upargs+=(--keep)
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

# --- the compositor world (private_a11y_env -> tools/private-session.sh) ---------------------
. "$ROOT/tests/web/probes/private_a11y_env.sh" up "${upargs[@]}" || exit 3
export GORCA_M7_WAYLAND="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
export GORCA_M7_CBUS="$DBUS_SESSION_BUS_ADDRESS"
echo "private compositor: $GORCA_M7_WAYLAND" >&2

# --- the AT-SPI world -----------------------------------------------------------------------
export GORCA_PASSTHROUGH="GORCA_E2E_READER_LOG GORCA_M7_WAYLAND GORCA_M7_CBUS GORCA_M7_FIREFOX GORCA_E2E_SCRIPTS GORCA_M8_STEPS GORCA_M8_DUMP MOZ_ENABLE_WAYLAND GORCA_M7_BROWSER GORCA_M7_CHROMIUM GORCA_M9_AT GORCA_M9_CHROMIUM_ARGS"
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
BIN=${M8_READER_BIN:-$ROOT/target/release/gorca}
READER_SPEC="daemon:$BIN,--impersonate-orca"
IP_ENV=()
if [ -n "${M8_IP:-}" ]; then
  IPD=$(mktemp -d "${TMPDIR:-/tmp}/gorca-m8ip.XXXXXX") || exit 3
  chmod 700 "$IPD"
  PIDS+=()   # shared with cleanup: files (and the HTTP server) are removed below
  trap 'cleanup; rm -rf "$IPD"' EXIT
  export GORCA_PLUGINS_DIR=$IPD/plugins GORCA_PLUGINS_TRUST_FILE=$IPD/trust.toml
  export GORCA_PLUGINS_FIRST_PARTY_DIR=$IPD/none GORCA_PLUGINS_CACHE_DIR=$IPD/cwasm
  mkdir -p "$GORCA_PLUGINS_DIR" "$IPD/none"
  # The corpus page is served on a free loopback port: a third-party site plugin's scope is its
  # own trusted manifest, so it can only name an http origin (never a file:// page).
  IPPORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')
  ( cd "$ROOT/tests/web/m8/pages" && exec python3 -m http.server "$IPPORT" --bind 127.0.0.1 >"$IPD/http.log" 2>&1 ) &
  PIDS+=($!)
  if [ "$M8_IP" = 1 ]; then
    tests/fixtures/plugins/input-policy-site/build.sh "$IPD/src/example.input-policy" "$IPPORT" >/dev/null || exit 3
    "$BIN" plugin install "$IPD/src/example.input-policy" >/dev/null || exit 3
    DIGEST=$("$BIN" plugin digest "$IPD/src/example.input-policy" | cut -d' ' -f1)
    "$BIN" plugin trust example.input-policy --digest "$DIGEST" --yes >/dev/null || exit 3
  fi
  IP_ENV=(--reader-env "GORCA_M8_IP=$M8_IP" --reader-env "GORCA_PLUGINS_DIR=$GORCA_PLUGINS_DIR"
    --reader-env "GORCA_PLUGINS_TRUST_FILE=$GORCA_PLUGINS_TRUST_FILE"
    --reader-env "GORCA_PLUGINS_FIRST_PARTY_DIR=$GORCA_PLUGINS_FIRST_PARTY_DIR"
    --reader-env "GORCA_PLUGINS_CACHE_DIR=$GORCA_PLUGINS_CACHE_DIR"
    --reader-env "GORCA_M8_HTTP_PORT=${IPPORT:-}")
fi
tests/harness/run-isolated.sh target/release/e2e-m8 run --label "$LABEL" \
  --reader "$READER_SPEC" \
  --reader-env GORCA_M7=1 --reader-env GORCA_M8=1 --reader-env NO_COLOR=1 --reader-env RUST_LOG=${M7_RUST_LOG:-warn,gorca_phase=info,gorca_core::browse=info} \
  "${IP_ENV[@]}" "$@"
rc=$?
# Dual-carry agreement gate (M22a): the doc actor warns once per legacy-vs-fused disagreement
# (capped) and summarises at retire (phase="agree"). Any disagreement fails the run.
if [ -f "$GORCA_E2E_READER_LOG" ]; then
  bad=$(grep -c "legacy and fused values disagree" "$GORCA_E2E_READER_LOG")
  summary=$(grep 'phase="agree"' "$GORCA_E2E_READER_LOG" | tail -1 | grep -o 'checked=[0-9]* disagreements=[0-9]*')
  echo "== agreement gate: ${summary:-no fusion summary logged}; disagreement warnings: $bad"
  if [ "$bad" != 0 ]; then rc=1; fi
fi
exit $rc
