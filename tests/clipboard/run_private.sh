#!/usr/bin/env bash
# M15 S-9b: the daemon ShellHelperClipboard sink against the real ShellHelper v4 in a private
# headless GNOME Shell (contrib/gnome-shell-extension/test-rig.sh with the test-only
# test-probe@gorca for the lock toggle and direct St.Clipboard writes). Nothing touches the live
# session; teardown kills only PIDs recorded by the rig (tools/platform-probes/mouse-emulation/
# teardown.sh). The test binary is copied to $W/rs-a and allow-listed with capture+clipboard.
#
#   tests/clipboard/run_private.sh [WORKDIR] [OUT_DIR]
#
# Exit 0 pass, 1 test/canary failure, 2 build/rig setup failure.
set -u
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
W="${1:-${TMPDIR:-/tmp}/gorca-s9b-clip-$$}"
OUT="${2:-$ROOT/docs/reports/2026-12-21-lpe-m15-s9b-results}"
mkdir -p "$OUT"
TD="$ROOT/tools/platform-probes/mouse-emulation/teardown.sh"
cd "$ROOT" || exit 3
. ./env.sh

CLEAN_TARGET=0
if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  CARGO_TARGET_DIR=$(mktemp -d /tmp/gorca-s9b-cliptarget.XXXXXX)
  CLEAN_TARGET=1
fi
export CARGO_TARGET_DIR CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-6}
cleanup() {
  "$TD" "$W" 2>/dev/null || true
  [ "$CLEAN_TARGET" = 1 ] && rm -rf "$CARGO_TARGET_DIR"
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

echo "== S-9b private ShellHelper clipboard sink: load $(cat /proc/loadavg) =="
cargo test -p gorca-daemon --lib --offline --no-run --message-format=json \
  > "$OUT/build.json" 2> "$OUT/build.err" || {
  echo "build failed (see $OUT/build.err)" >&2
  tail -30 "$OUT/build.err" >&2
  exit 2
}
BIN=$(python3 -c '
import json, sys
for line in open(sys.argv[1]):
    try:
        m = json.loads(line)
    except Exception:
        continue
    t = m.get("target", {})
    if (m.get("reason") == "compiler-artifact"
            and t.get("name") in ("gorca-daemon", "gorca_daemon")
            and t.get("kind") == ["lib"]
            and m.get("profile", {}).get("test")
            and m.get("executable")):
        print(m["executable"])
' "$OUT/build.json" | tail -1)
[ -n "$BIN" ] && [ -x "$BIN" ] || { echo "test binary not found in $OUT/build.json" >&2; exit 2; }
echo "test binary: $BIN"

export GORCA_RIG_TEST_PROBE=1 GORCA_RIG_EXTRA_EXE="$BIN" GORCA_RIG_EXTRA_CAPS='["capture","clipboard"]'
setsid "$ROOT/contrib/gnome-shell-extension/test-rig.sh" "$W" >/dev/null 2>&1 < /dev/null &
for _ in $(seq 1 90); do
  sleep 1
  if grep -q "v4 owns" "$W/shell.log" 2>/dev/null && grep -q "test-probe: ready" "$W/shell.log" 2>/dev/null; then
    break
  fi
done
if ! grep -q "v4 owns" "$W/shell.log" 2>/dev/null; then
  echo "rig did not start helper v4 (see $W/shell.log)" >&2
  exit 2
fi
if ! grep -q "test-probe: ready" "$W/shell.log" 2>/dev/null; then
  echo "rig did not start test-probe (see $W/shell.log)" >&2
  exit 2
fi

set -a
. "$W/env"
set +a
export GORCA_S9B_PRIVATE_RIG=1 GORCA_S9B_RIG_WORKDIR="$W"
LOG="$OUT/private-sink.log"
timeout 120 "$W/rs-a" clipboard::tests::private_shell_sink_roundtrip_latency_owner_watch_and_canary \
  --exact --ignored --nocapture --test-threads=1 > "$LOG" 2>&1
rc=$?
cat "$LOG"
cp "$W/shell.log" "$OUT/shell.log"
CANARY="GORCA_S9B_CANARY_d41f"
log_hits=$(grep -c "$CANARY" "$OUT/shell.log" 2>/dev/null || true)
out_hits=$(grep -c "$CANARY" "$LOG" 2>/dev/null || true)
echo "M15|S9B|CH4_JOURNAL|CANARY_IN_SHELL_LOG=$log_hits CANARY_IN_TEST_OUTPUT=$out_hits"
if [ "${log_hits:-0}" != 0 ] || [ "${out_hits:-0}" != 0 ]; then
  echo "FAIL: secret canary leaked" >&2
  rc=1
fi
echo "private-sink rc=$rc (workdir $W, output $OUT)"
exit $rc
