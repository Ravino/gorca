#!/usr/bin/env bash
# Private-session takeover/import/P-15 harness (ADR-0012 §2.7–2.9).
#
# Usage: tests/harness/takeover/run.sh [OUT_DIR]
#
# Runs everything inside tools/private-session.sh --no-display (private HOME/XDG/buses/a11y;
# live-bus leak check at teardown): P-15 probes (Orca entry, private gnome-session + dconf
# toggle, nested private systemd --user start --wait, private-root dpkg-divert restore),
# dispatcher state table + 20 switch cycles, `gorca takeover`, and `gorca import-orca`.
# Never touches the live desktop, host systemd user manager, host dconf or autostart dirs.
#
# GORCA_BIN selects the built gorca binary (default: target/debug/gorca; build it first).
# Results (p15.json, takeover.json, import.json, run.log) go to OUT_DIR, printed on exit.
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)
if [ "${GORCA_PRIVATE_SESSION:-}" != "1" ] || [ "${GORCA_TAKEOVER_INNER:-}" != "1" ]; then
    OUT=${1:-}
    if [ -z "$OUT" ]; then
        OUT=$(mktemp -d "${TMPDIR:-/tmp}/gorca-takeover-results.XXXXXX") || exit 70
    fi
    mkdir -p "$OUT"
    BIN=${GORCA_BIN:-$REPO/target/debug/gorca}
    if [ ! -x "$BIN" ]; then
        echo "takeover harness: missing gorca binary $BIN (run cargo build -p gorca-daemon --bin gorca)" >&2
        exit 70
    fi
    export GORCA_BIN="$BIN"
    export GORCA_TAKEOVER_INNER=1
    export GORCA_P15_OUT="$OUT/p15.json"
    export GORCA_TAKEOVER_OUT="$OUT/takeover.json"
    export GORCA_IMPORT_OUT="$OUT/import.json"
    export GORCA_PASSTHROUGH="GORCA_BIN GORCA_TAKEOVER_INNER GORCA_P15_OUT GORCA_TAKEOVER_OUT GORCA_IMPORT_OUT"
    "$REPO/tools/private-session.sh" --no-display --quiet -- bash "$0" >"$OUT/run.log" 2>&1
    rc=$?
    echo "results: $OUT"
    /usr/bin/python3 - "$OUT" <<'PY'
import json, os, sys
out = sys.argv[1]
ok = True
for name in ("p15", "takeover", "import"):
    p = os.path.join(out, name + ".json")
    try:
        r = json.load(open(p))
        if "passed" in r:
            print(f"{name}: {r['passed']} passed, {r.get('failed', 0)} failed, all_pass={r.get('all_pass')}")
        else:
            print(f"{name}: all_pass={r.get('all_pass')}")
        ok = ok and bool(r.get("all_pass"))
    except Exception as e:
        print(f"{name}: missing/invalid result ({e})")
        ok = False
sys.exit(0 if ok else 1)
PY
    summary_rc=$?
    tail -20 "$OUT/run.log" | sed 's/^/  | /'
    [ "$rc" = 0 ] && [ "$summary_rc" = 0 ]
    exit $?
fi

rc=0
/usr/bin/python3 "$HERE/p15_probes.py" >/dev/null || rc=1
/usr/bin/python3 "$HERE/takeover_tests.py" >/dev/null || rc=1
/usr/bin/python3 "$HERE/import_tests.py" >/dev/null || rc=1
exit "$rc"
