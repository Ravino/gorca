#!/usr/bin/env bash
# M15 S-10 private headless GNOME Shell run: real ShellHelper v4 clipboard through the
# gorca-shell-helper ClipboardClient (run as the allow-listed caller `rs-a`), with the Shell
# AT-SPI tree watched during 100 copies (SM-6). Never touches the live session: the rig builds
# its own private bus/display/HOME; teardown kills only recorded PIDs/process groups.
#
#   tests/chooser/s10_private_shell.sh <snapshot-root> <out-dir> <shell-helper-test-bin> [workdir]
#
# Exit 0 pass, 1 test/canary/SM-6 failure, 2 rig/setup failure.
set -u
SNAP=${1:?snapshot root}
OUT=${2:?out dir}
TBIN=${3:?shell-helper test binary}
W=${4:-/tmp/gorca-s10-shell-$$}
ROOT=$(cd "$SNAP" && pwd)
OUT=$(realpath -m "$OUT")
mkdir -p "$OUT"
cd "$ROOT" || exit 2
TD="$ROOT/tools/platform-probes/mouse-emulation/teardown.sh"

WPID=""
cleanup() {
    [ -n "$WPID" ] && kill "$WPID" 2>/dev/null
    "$TD" "$W" 2>/dev/null || true
    return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

[ -x "$TBIN" ] || { echo "missing test binary $TBIN" >&2; exit 2; }
export GORCA_RIG_EXTRA_EXE="$TBIN"
export GORCA_RIG_EXTRA_CAPS='["capture","clipboard"]'
echo "== S-10 private Shell: load $(cat /proc/loadavg) governor $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo unknown) =="
setsid "$ROOT/contrib/gnome-shell-extension/test-rig.sh" "$W" >/dev/null 2>&1 < /dev/null &
for _ in $(seq 1 90); do
    sleep 1
    grep -q "v4 owns" "$W/shell.log" 2>/dev/null && break
done
if ! grep -q "v4 owns" "$W/shell.log" 2>/dev/null; then
    echo "rig did not start helper v4 (see $W/shell.log)" >&2
    tail -20 "$W/shell.log" >&2
    exit 2
fi

set -a
. "$W/env"
set +a
export GORCA_SHELL_PID="$(cat "$W/shell.pid" 2>/dev/null || echo 0)"
sleep 2
export GORCA_S10_PRIVATE_RIG=1 GORCA_S10_RIG_WORKDIR="$W"

rm -f "$OUT/watch.ready" "$OUT/watch.stop" "$OUT/watch.json"
/usr/bin/python3 "$ROOT/tests/chooser/s10_shell_watch.py" \
    "$OUT/watch.json" "$OUT/watch.ready" "$OUT/watch.stop" > "$OUT/watch.log" 2>&1 &
WPID=$!
for _ in $(seq 1 60); do
    [ -s "$OUT/watch.ready" ] && break
    sleep 0.5
done
if ! grep -q ready "$OUT/watch.ready" 2>/dev/null; then
    echo "SM-6 watcher did not start: $(cat "$OUT/watch.log" 2>/dev/null)" >&2
fi

LOG="$OUT/private-shell.log"
timeout 180 "$W/rs-a" s10_private_shell_clipboard_gates --exact --nocapture --test-threads=1 > "$LOG" 2>&1
rc=$?
touch "$OUT/watch.stop"
wait "$WPID" 2>/dev/null || true
WPID=""
cat "$LOG"
# Normalize the cargo test lines so every metric row starts at column 0 (S10|...).
grep -ao 'S10|[A-Za-z0-9_]*|[A-Za-z0-9_]*|[^[:cntrl:]]*' "$LOG" 2>/dev/null || true

/usr/bin/python3 - "$OUT/watch.json" <<'PY2'
import json, sys
try:
    w = json.load(open(sys.argv[1]))
except Exception as e:
    print("S10|SM6_SHELL_WATCH|FAIL|watch.json missing or invalid: %r" % (e,))
    sys.exit(0)
susp = len(w.get("suspicious") or [])
extra = len(w.get("added_showing") or [])
errs = len(w.get("errors") or [])
st = "PASS" if susp == 0 and errs == 0 and w.get("polls", 0) > 0 else "FAIL"
print("S10|SM6_SHELL_WATCH|%s|polls=%s baseline_nodes=%s max_nodes=%s added_showing=%s indicator_or_prompt=%s errors=%s"
      % (st, w.get("polls"), w.get("baseline_nodes"), w.get("max_nodes"), extra, susp, errs))
if susp:
    print("SM6_SUSPICIOUS:", w["suspicious"])
if w.get("added_showing"):
    print("SM6_ADDED_SHOWING:", w["added_showing"][:20])
if w.get("errors"):
    print("SM6_ERRORS:", w["errors"][:5])
PY2

cp "$W/shell.log" "$OUT/shell.log" 2>/dev/null || true
CANARY="S10-SHELL-CANARY-9e7b3c"
log_hits=$(grep -c "$CANARY" "$OUT/shell.log" 2>/dev/null || true)
out_hits=$(grep -c "$CANARY" "$LOG" 2>/dev/null || true)
payload_hits=$(grep -c "abcdefghijabcdefghij" "$OUT/shell.log" 2>/dev/null || true)
echo "S10|CH4_HELPER_JOURNAL|CANARY_IN_SHELL_LOG=${log_hits:-0} PAYLOAD_IN_SHELL_LOG=${payload_hits:-0} CANARY_IN_TEST_OUTPUT=${out_hits:-0}"
if [ "${log_hits:-0}" != 0 ] || [ "${out_hits:-0}" != 0 ]; then
    echo "FAIL: canary leaked into the helper journal or test output" >&2
    rc=1
fi
if [ "$rc" -eq 0 ] && ! grep -q "S10|SM6_SHELL_WATCH|PASS" "$OUT/watch.log" 2>/dev/null; then
    # The watcher summary is printed to this script's stdout, not watch.log; re-check JSON.
    if ! /usr/bin/python3 -c 'import json,sys; w=json.load(open(sys.argv[1])); sys.exit(0 if not w.get("suspicious") and not w.get("errors") and w.get("polls",0)>0 else 1)' "$OUT/watch.json" 2>/dev/null; then
        echo "FAIL: SM-6 Shell tree watch failed" >&2
        rc=1
    fi
fi
echo "private-shell rc=$rc (workdir $W, output $OUT)"
exit $rc
