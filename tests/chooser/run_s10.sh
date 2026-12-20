#!/bin/bash
# M15 S-10 acceptance runner (ADR-0034, plan §S-10).
#
# Runs from a clean `git archive HEAD` snapshot with only the S-10 overlay files (the e2e typing
# fix `web.rs`/`apps.rs`, `m8_steps.rs`, `s10_find_ch4.rs` + `s10_m15_gates.rs` appended to browse
# tests, and the private-Shell helper test `s10_shell_rig.rs`). Every attempt gets a new directory
# under `docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results/`; results are never overwritten.
#
#   tests/chooser/run_s10.sh
#
# What it runs:
#   1. release build of `gorca-bench` bins and `gorca-daemon`, debug build of the shell-helper
#      private rig test binary, in a dedicated /tmp target;
#   2. M8-EL (elements list + typed find) and M8-RD (say-all + virtual copy/clipboard read with a
#      mock Shell helper on the private session bus) e2e on private Firefox and Chromium;
#   3. a private headless GNOME Shell with the real ShellHelper v4: CH5 helper reads (10k/4 MiB),
#      W6/SM-4 sink latency, SM-3 sink equality, SM-6 100 copies with a Shell AT-SPI tree watch,
#      CH4 helper journal sweep;
#   4. inside one `tools/private-session.sh --no-display`: S10 CH4/CH5/SM-3/SM-5 core gates,
#      find unit/flow tests, full `chooser::s6::` (CH1/CH4/checklists), release W4 elements list
#      latency on 10k nodes and release W5 find latency at 100k nodes.
#
# Env knobs:
#   S10_KEEP=1            keep snapshot and target
#   S10_BUILD_JOBS=N      override CARGO_BUILD_JOBS (default 6)
#   S10_RESULTS_ROOT=DIR  write attempts under DIR
#   S10_REPEATS=N         e2e repeats (default 3)
#   S10_SKIP_BROWSER=1    skip Firefox/Chromium e2e (M8-EL and M8-RD)
#   S10_RD_REPEATS=N      M8-RD repeats with the mock helper (default 1)
#   S10_SKIP_TESTS=1      skip the private-session unit/W5 suite
#   S10_CHROMIUM=path     Chromium binary (default: chromium from PATH)
#   S10_FIREFOX=path      Firefox binary (default: firefox from PATH)
#
# Exit: 0 all passed, 1 test/e2e failure, 2 build failure, 3 setup/session error.
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
cd "$ROOT" || exit 3
. ./env.sh

export CARGO_BUILD_JOBS="${S10_BUILD_JOBS:-6}"
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_PROFILE_TEST_DEBUG=0
export CARGO_PROFILE_RELEASE_DEBUG=0
export RUST_TEST_THREADS=1
export RUST_BACKTRACE=1
export S10_REQUIRE_PRIVATE=1

RESULTS_ROOT="${S10_RESULTS_ROOT:-$ROOT/docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results}"
mkdir -p "$RESULTS_ROOT" || exit 3
STAMP=$(date +%Y%m%d-%H%M%S)
ATTEMPT_NAME="attempt-$STAMP-$$"
ATTEMPT="$RESULTS_ROOT/$ATTEMPT_NAME"
n=1
while ! mkdir "$ATTEMPT" 2>/dev/null; do
    n=$((n + 1))
    ATTEMPT_NAME="attempt-$STAMP-$$-$n"
    ATTEMPT="$RESULTS_ROOT/$ATTEMPT_NAME"
done
ATTEMPT=$(cd "$ATTEMPT" && pwd)

SNAP=$(mktemp -d /tmp/gorca-te-s10-src.XXXXXX) || exit 3
TARGET=$(mktemp -d /tmp/gorca-te-s10-target.XXXXXX) || { rm -rf "$SNAP"; exit 3; }
export CARGO_TARGET_DIR="$TARGET"

cleanup() {
    if [ "${S10_KEEP:-0}" = 1 ]; then
        echo "kept: SNAP=$SNAP TARGET=$TARGET" >&2
    else
        rm -rf "$SNAP" "$TARGET"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

{
    echo "attempt=$ATTEMPT_NAME"
    echo "date_start=$(date -Is)"
    echo "repo=$ROOT"
    echo "git_commit=$(git -C "$ROOT" rev-parse HEAD)"
    echo "git_branch=$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
    echo "snapshot=git archive HEAD + e2e web.rs/apps.rs typing fix + m8_steps.rs (EL open/move/activate/typed find) + s10_find_ch4.rs + s10_m15_gates.rs (CH4 incl. X-5/X-6 behavioral gates) appended to browse/tests.rs + test s10_shell_rig.rs"
    echo "cargo_target_dir=$TARGET (dedicated /tmp temporary, removed after run)"
    echo "cargo_build_jobs=$CARGO_BUILD_JOBS"
    echo "rustc=$(rustc --version 2>/dev/null || true)"
    echo "cargo=$(cargo --version 2>/dev/null || true)"
    echo "firefox=$("${S10_FIREFOX:-firefox}" --version 2>&1 | head -1 || true)"
    echo "chromium=$("${S10_CHROMIUM:-$(command -v chromium || echo chromium)}" --version 2>&1 | head -1 || true)"
    echo "host_kernel=$(uname -r)"
    echo "host_nproc=$(nproc)"
    echo "host_governors=$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor 2>/dev/null | sort -u | tr '\n' ',' || true)"
    echo "loadavg_start=$(cat /proc/loadavg)"
    echo "pressure_memory_start=$(head -1 /proc/pressure/memory 2>/dev/null || true)"
} > "$ATTEMPT/meta.txt"

# --- clean snapshot plus the S-10 overlay -------------------------------------------------
if ! git -C "$ROOT" archive HEAD | tar -x -C "$SNAP" --exclude='bench/*' --exclude='.claude/*'; then
    echo "git archive HEAD failed" >&2
    exit 3
fi
cp "$ROOT/crates/gorca-bench/src/e2e/m8_steps.rs" "$SNAP/crates/gorca-bench/src/e2e/m8_steps.rs" || exit 3
cp "$ROOT/crates/gorca-bench/src/e2e/web.rs" "$SNAP/crates/gorca-bench/src/e2e/web.rs" || exit 3
cp "$ROOT/crates/gorca-bench/src/e2e/apps.rs" "$SNAP/crates/gorca-bench/src/e2e/apps.rs" || exit 3
for f in s10_run_browser.sh s10_browser_inner.sh s10_mock_helper.py s10_inside.sh s10_find_ch4.rs s10_m15_gates.rs s10_private_shell.sh s10_shell_watch.py s10_shell_rig.rs; do
    cp "$ROOT/tests/chooser/$f" "$SNAP/tests/chooser/$f" || exit 3
done
chmod +x "$SNAP/tests/chooser/s10_run_browser.sh" "$SNAP/tests/chooser/s10_browser_inner.sh" "$SNAP/tests/chooser/s10_inside.sh" "$SNAP/tests/chooser/s10_private_shell.sh" "$SNAP/tests/chooser/s10_shell_watch.py" "$SNAP/tests/chooser/s10_mock_helper.py"
cat "$ROOT/tests/chooser/s10_find_ch4.rs" >> "$SNAP/crates/gorca-core/src/browse/tests.rs" || exit 3
cat "$ROOT/tests/chooser/s10_m15_gates.rs" >> "$SNAP/crates/gorca-core/src/browse/tests.rs" || exit 3
mkdir -p "$SNAP/crates/gorca-shell-helper/tests" || exit 3
cp "$ROOT/tests/chooser/s10_shell_rig.rs" "$SNAP/crates/gorca-shell-helper/tests/s10_shell_rig.rs" || exit 3

STATUS_BUILD=0
STATUS_BROWSER=0
STATUS_TESTS=0
STATUS_SESSION=0
STATUS_SHELL=0

# --- release build of the daemon and the e2e runner ----------------------------------------
{
    echo "### command: cargo build --release -p gorca-bench --bins -p gorca-daemon --offline"
    echo "### started: $(date -Is)"
    echo "### load: $(cat /proc/loadavg)"
} > "$ATTEMPT/build-release.log"
timeout 2400 bash -c "cd '$SNAP' && cargo build --release -p gorca-bench --bins -p gorca-daemon --offline" \
    >> "$ATTEMPT/build-release.log" 2>&1
BUILD_RC=$?
{
    echo
    echo "### exit: $BUILD_RC"
    echo "### finished: $(date -Is)"
    echo "### load: $(cat /proc/loadavg)"
} >> "$ATTEMPT/build-release.log"
[ "$BUILD_RC" -ne 0 ] && STATUS_BUILD=1

# --- shell-helper private rig test binary (debug profile, debuginfo off) --------------------
SHELL_RIG_BIN=""
if [ "$STATUS_BUILD" -eq 0 ]; then
    {
        echo "### command: cargo test -p gorca-shell-helper --test s10_shell_rig --no-run --offline --message-format=json"
        echo "### started: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
    } > "$ATTEMPT/build-shell-rig.log"
    timeout 1200 bash -c "cd '$SNAP' && cargo test -p gorca-shell-helper --test s10_shell_rig --no-run --offline --message-format=json" \
        > "$ATTEMPT/build-shell-rig.json" 2> "$ATTEMPT/build-shell-rig.err"
    SRC="$?"
    SHELL_RIG_BIN=$(python3 -c '
import json, sys
for line in open(sys.argv[1], errors="replace"):
    try:
        m = json.loads(line)
    except Exception:
        continue
    t = m.get("target", {})
    if m.get("reason") == "compiler-artifact" and t.get("name") == "s10_shell_rig" and m.get("executable"):
        print(m["executable"])
' "$ATTEMPT/build-shell-rig.json" | tail -1)
    {
        echo "### exit: $SRC"
        echo "### finished: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
        echo "shell_rig_bin=$SHELL_RIG_BIN"
    } >> "$ATTEMPT/build-shell-rig.log"
    [ "$SRC" -ne 0 ] && STATUS_BUILD=1
    [ -n "$SHELL_RIG_BIN" ] || STATUS_BUILD=1
fi

# --- Firefox and Chromium find e2e in private headless sessions ---------------------------
if [ "$STATUS_BUILD" -eq 0 ] && [ "${S10_SKIP_BROWSER:-0}" != 1 ]; then
    for kind in firefox chromium; do
        outdir="$ATTEMPT/e2e-$kind"
        mkdir -p "$outdir"
        echo "=== $kind M8-EL e2e: $(date -Is) load $(cat /proc/loadavg) ===" > "$ATTEMPT/browser-$kind.log"
        timeout 1200 "$SNAP/tests/chooser/s10_run_browser.sh" "$kind" "s10-$kind" "$outdir" "$TARGET/release" \
            --only M8-EL --quick --repeats "${S10_REPEATS:-3}" \
            >> "$ATTEMPT/browser-$kind.log" 2>&1
        brc=$?
        echo "=== exit: $brc $(date -Is) load $(cat /proc/loadavg) ===" >> "$ATTEMPT/browser-$kind.log"
        echo "browser_${kind}_rc=$brc" >> "$ATTEMPT/status.txt"
        [ "$brc" -ne 0 ] && STATUS_BROWSER=1
    done
    # M8-RD includes the virtual-selection Ctrl+C copy and gorca+C clipboard read; a mock
    # Shell helper on the private session bus makes the sink available (real helper: private-shell).
    for kind in firefox chromium; do
        outdir="$ATTEMPT/e2e-$kind-rd"
        mkdir -p "$outdir"
        echo "=== $kind M8-RD e2e: $(date -Is) load $(cat /proc/loadavg) ===" > "$ATTEMPT/browser-$kind-rd.log"
        S10_MOCK_HELPER=1 timeout 1200 "$SNAP/tests/chooser/s10_run_browser.sh" "$kind" "s10-$kind-rd" "$outdir" "$TARGET/release" \
            --only M8-RD --quick --repeats "${S10_RD_REPEATS:-1}" \
            >> "$ATTEMPT/browser-$kind-rd.log" 2>&1
        brc=$?
        echo "=== exit: $brc $(date -Is) load $(cat /proc/loadavg) ===" >> "$ATTEMPT/browser-$kind-rd.log"
        echo "browser_${kind}_rd_rc=$brc" >> "$ATTEMPT/status.txt"
        [ "$brc" -ne 0 ] && STATUS_BROWSER=1
    done
fi

# --- private headless GNOME Shell: real helper clipboard gates ----------------------------
if [ "$STATUS_BUILD" -eq 0 ]; then
    mkdir -p "$ATTEMPT/private-shell"
    {
        echo "### private shell start: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
    } > "$ATTEMPT/private-shell-run.log"
    timeout 900 "$SNAP/tests/chooser/s10_private_shell.sh" "$SNAP" "$ATTEMPT/private-shell" "$SHELL_RIG_BIN" \
        >> "$ATTEMPT/private-shell-run.log" 2>&1
    SR_RC=$?
    {
        echo "### private shell exit: $SR_RC $(date -Is) load $(cat /proc/loadavg)"
    } >> "$ATTEMPT/private-shell-run.log"
    # Put the metric rows (S10|...) into a top-level log too, for summarize_s10.py.
    grep -a '^S10|' "$ATTEMPT/private-shell-run.log" > "$ATTEMPT/private-shell-metrics.log" 2>/dev/null || true
    echo "private_shell_rc=$SR_RC" >> "$ATTEMPT/status.txt"
    [ "$SR_RC" -ne 0 ] && STATUS_SHELL=1
fi

# --- private-session unit/flow/W5 suite ----------------------------------------------------
if [ "${S10_SKIP_TESTS:-0}" != 1 ]; then
    {
        echo "### private session start: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
    } > "$ATTEMPT/runner.log"
    GORCA_PASSTHROUGH="CARGO_INCREMENTAL CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG CARGO_PROFILE_RELEASE_DEBUG S10_REQUIRE_PRIVATE" \
        timeout 2400 tools/private-session.sh --no-display --quiet -- \
        bash "$SNAP/tests/chooser/s10_inside.sh" "$ATTEMPT" "$SNAP" \
        >> "$ATTEMPT/runner.log" 2>&1
    SESSION_RC=$?
    {
        echo "### private session exit: $SESSION_RC"
        echo "### finished: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
    } >> "$ATTEMPT/runner.log"
    echo "private_session_rc=$SESSION_RC" >> "$ATTEMPT/status.txt"
    if [ "$SESSION_RC" -ne 0 ]; then
        STATUS_SESSION=1
    fi
    if [ -f "$ATTEMPT/inside-status.txt" ]; then
        ins=$(sed -n 's/^build_rc=//p' "$ATTEMPT/inside-status.txt" | tail -1)
        int=$(sed -n 's/^test_rc=//p' "$ATTEMPT/inside-status.txt" | tail -1)
        if [ "${ins:-0}" != 0 ]; then
            STATUS_BUILD=1
        fi
        if [ "${int:-0}" != 0 ]; then
            STATUS_TESTS=1
        fi
    else
        [ "$SESSION_RC" -ne 0 ] && STATUS_TESTS=1
    fi
fi

{
    echo "date_end=$(date -Is)"
    echo "loadavg_end=$(cat /proc/loadavg)"
    echo "pressure_memory_end=$(head -1 /proc/pressure/memory 2>/dev/null || true)"
    echo "status_build=$STATUS_BUILD"
    echo "status_browser=$STATUS_BROWSER"
    echo "status_tests=$STATUS_TESTS"
    echo "status_session=$STATUS_SESSION"
    echo "status_private_shell=$STATUS_SHELL"
    echo "result_dir=$ATTEMPT"
} >> "$ATTEMPT/meta.txt"

# Extra canary scan of every log written in this attempt (the tests also assert on captured
# tracing events; this catches a leak into any subprocess or test-output stream).
CANARY_HITS=$(grep -rIl "S10-CANARY-4f9c2d\|ghp_S10CANARY4f9c2d\|S10-SHELL-CANARY-9e7b3c" "$ATTEMPT" 2>/dev/null | grep -v 's10_find_ch4.rs' | grep -v 'private-shell/shell.log' | wc -l)
# The helper journal (shell.log) must carry no canary either; scan it explicitly and count.
SHELL_CANARY_HITS=$(grep -c "S10-SHELL-CANARY-9e7b3c" "$ATTEMPT/private-shell/shell.log" 2>/dev/null || true)
# X-5/X-6 and every S-10 gate are mandatory at this commit: a SKIP metric row fails the run.
SKIP_ROWS=$(grep -rEh '(^|[[:space:]])(S10|S6)\|[^|]*\|SKIP\|' "$ATTEMPT" --include='*.log' 2>/dev/null | wc -l)
{
    echo "canary_log_files_with_hits=$CANARY_HITS"
    echo "canary_in_shell_journal=${SHELL_CANARY_HITS:-0}"
    echo "skip_metric_rows=$SKIP_ROWS"
} >> "$ATTEMPT/status.txt"

python3 "$ROOT/tests/chooser/summarize_s10.py" "$ATTEMPT" >/dev/null 2>&1 || true

if [ "$STATUS_BUILD" -ne 0 ]; then
    if [ "$STATUS_SESSION" -ne 0 ] && [ ! -f "$ATTEMPT/status.txt" ]; then
        echo "S-10: private session failed; see $ATTEMPT/runner.log" >&2
        exit 3
    fi
    echo "S-10: build failed; see $ATTEMPT/build-release.log" >&2
    exit 2
fi
if [ "$SKIP_ROWS" -ne 0 ]; then
    echo "S-10: $SKIP_ROWS SKIP metric rows are not allowed; results kept at $ATTEMPT" >&2
    exit 1
fi
if [ "$STATUS_BROWSER" -ne 0 ] || [ "$STATUS_TESTS" -ne 0 ] || [ "$STATUS_SESSION" -ne 0 ] || [ "$STATUS_SHELL" -ne 0 ]; then
    echo "S-10: failures recorded; results kept at $ATTEMPT" >&2
    exit 1
fi
echo "S-10: all suites passed; results kept at $ATTEMPT"
