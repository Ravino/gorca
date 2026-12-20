#!/bin/bash
# M15a S-6 acceptance suite runner (ADR-0034, plan §S-6).
#
# Runs the in-crate chooser/prompt acceptance tests (`chooser::s6`), the extension chooser port
# fake-host tests (`gorca-ext-host/tests/chooser_port.rs`) and the existing chooser support tests
# in a private session, from a clean `git archive HEAD` snapshot with only the S-6 test files
# overlaid. Every attempt gets its own directory under
# `docs/reports/2026-12-20-test-engineer-m15a-s6-results/`; existing results are never overwritten.
#
#   tests/chooser/run_s6.sh
#
# Environment knobs:
#   S6_KEEP=1            keep the snapshot and target directories for inspection
#   S6_BUILD_JOBS=N      override CARGO_BUILD_JOBS (default 6)
#   S6_RESULTS_ROOT=DIR  write attempts under DIR instead of docs/reports/...
#   S6_SKIP_SUPPORT=1    skip the existing support suites
#   S6_FIX_OVERLAY_DIR=DIR
#                        copy this directory tree over the clean snapshot (after the S-6 test
#                        files) to verify uncommitted fixes without committing them; the overlay
#                        file list and hashes are recorded in the attempt directory
#
# Exit status: 0 all suites passed, 1 a test failed, 2 build failed, 3 setup/private-session error.
# Results with failures are kept; rerunning creates a new attempt directory.
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
cd "$ROOT" || exit 3
. ./env.sh

export CARGO_BUILD_JOBS="${S6_BUILD_JOBS:-6}"
export RUST_TEST_THREADS=1
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_PROFILE_TEST_DEBUG=0
export RUST_BACKTRACE=1
export S6_REQUIRE_PRIVATE=1
export GORCA_PASSTHROUGH="CARGO_INCREMENTAL CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG S6_REQUIRE_PRIVATE"

RESULTS_ROOT="${S6_RESULTS_ROOT:-$ROOT/docs/reports/2026-12-20-test-engineer-m15a-s6-results}"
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

SNAP=$(mktemp -d /tmp/gorca-te-s6-src.XXXXXX) || exit 3
TARGET=$(mktemp -d /tmp/gorca-te-s6-target.XXXXXX) || { rm -rf "$SNAP"; exit 3; }
export CARGO_TARGET_DIR="$TARGET"

cleanup() {
    if [ "${S6_KEEP:-0}" = 1 ]; then
        echo "kept: SNAP=$SNAP TARGET=$TARGET" >&2
    else
        rm -rf "$SNAP" "$TARGET"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# --- clean snapshot: HEAD plus only the S-6 test files -----------------------------------
if ! git -C "$ROOT" archive HEAD | tar -x -C "$SNAP" --exclude='bench/*' --exclude='.claude/*'; then
    echo "git archive HEAD failed" >&2
    exit 3
fi
cp "$ROOT/crates/gorca-core/src/chooser/s6.rs" "$SNAP/crates/gorca-core/src/chooser/s6.rs" || exit 3
cp "$ROOT/crates/gorca-ext-host/tests/chooser_port.rs" "$SNAP/crates/gorca-ext-host/tests/chooser_port.rs" || exit 3
OVERLAY="${S6_FIX_OVERLAY_DIR:-}"
if [ -n "$OVERLAY" ]; then
    if [ ! -d "$OVERLAY" ]; then
        echo "S6_FIX_OVERLAY_DIR is not a directory: $OVERLAY" >&2
        exit 3
    fi
    cp -a "$OVERLAY/." "$SNAP/" || exit 3
    (cd "$OVERLAY" && find . -type f -print0 | sort -z | xargs -0 sha256sum) \
        > "$ATTEMPT/overlay.sha256" || exit 3
    (cd "$OVERLAY" && find . -type f | sort) > "$ATTEMPT/overlay.files" || exit 3
fi
python3 - "$SNAP/crates/gorca-core/src/chooser/mod.rs" <<'PY' || exit 3
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
text = path.read_text()
if "mod s6;" not in text:
    marker = "pub mod reader;\n"
    if marker not in text:
        raise SystemExit("mod.rs: marker not found to add `mod s6;`")
    text = text.replace(marker, marker + "#[cfg(test)]\nmod s6;\n", 1)
    path.write_text(text)
PY

# --- metadata ----------------------------------------------------------------------------
{
    echo "attempt=$ATTEMPT_NAME"
    echo "date_start=$(date -Is)"
    echo "repo=$ROOT"
    echo "git_commit=$(git -C "$ROOT" rev-parse HEAD)"
    echo "git_branch=$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
    echo "git_worktree_dirty_lines=$(git -C "$ROOT" status --porcelain | wc -l)"
    echo "snapshot=git archive HEAD + crates/gorca-core/src/chooser/s6.rs + crates/gorca-ext-host/tests/chooser_port.rs + #[cfg(test)] mod s6;"
    if [ -n "$OVERLAY" ]; then
        echo "fix_overlay_dir=$OVERLAY"
        echo "fix_overlay_files=$(wc -l < "$ATTEMPT/overlay.files")"
        echo "fix_overlay_sha256=$ATTEMPT/overlay.sha256"
    fi
    echo "runner=tools/private-session.sh --no-display --quiet (S6_REQUIRE_PRIVATE=1)"
    echo "cargo_profile=test (debug assertions on, opt-level 0, debuginfo off)"
    echo "cargo_target_dir=$TARGET (dedicated /tmp temporary, removed after run)"
    echo "cargo_build_jobs=$CARGO_BUILD_JOBS"
    echo "rustc=$(rustc --version 2>/dev/null || true)"
    echo "cargo=$(cargo --version 2>/dev/null || true)"
    echo "host_kernel=$(uname -r)"
    echo "host_nproc=$(nproc)"
    echo "host_mem=$(free -g 2>/dev/null | sed -n '2p' || true)"
    echo "host_governors=$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor 2>/dev/null | sort -u | tr '\n' ',' || true)"
    echo "loadavg_start=$(cat /proc/loadavg)"
    echo "uptime_start=$(uptime)"
    echo "pressure_memory_start=$(head -1 /proc/pressure/memory 2>/dev/null || true)"
} > "$ATTEMPT/meta.txt"

# --- one private session for build and tests ---------------------------------------------
# A single session keeps HOME/TMPDIR stable so cargo compiles each target once, and covers the
# whole suite with one live-bus leak check. run_s6_inside.sh writes one log per step and status.txt.
{
    echo "### private session start: $(date -Is)"
    echo "### load: $(cat /proc/loadavg)"
} > "$ATTEMPT/runner.log"
tools/private-session.sh --no-display --quiet -- \
    bash "$ROOT/tests/chooser/run_s6_inside.sh" "$ATTEMPT" "$SNAP" "${S6_SKIP_SUPPORT:-0}" \
    >>"$ATTEMPT/runner.log" 2>&1
SESSION_RC=$?
{
    echo "### private session exit: $SESSION_RC"
    echo "### finished: $(date -Is)"
} >> "$ATTEMPT/runner.log"

BUILD_RC=3
TEST_RC=3
if [ -f "$ATTEMPT/status.txt" ]; then
    BUILD_RC=$(sed -n 's/^build_rc=//p' "$ATTEMPT/status.txt" | head -1)
    TEST_RC=$(sed -n 's/^test_rc=//p' "$ATTEMPT/status.txt" | head -1)
    [ -n "$BUILD_RC" ] || BUILD_RC=3
    [ -n "$TEST_RC" ] || TEST_RC=3
fi

{
    echo "date_end=$(date -Is)"
    echo "loadavg_end=$(cat /proc/loadavg)"
    echo "uptime_end=$(uptime)"
    echo "pressure_memory_end=$(head -1 /proc/pressure/memory 2>/dev/null || true)"
    echo "private_session_rc=$SESSION_RC"
    echo "build_rc=$BUILD_RC"
    echo "test_rc=$TEST_RC"
    echo "result_dir=$ATTEMPT"
} >> "$ATTEMPT/meta.txt"

python3 "$ROOT/tests/chooser/summarize.py" "$ATTEMPT" || true

if [ "$BUILD_RC" -ne 0 ]; then
    if [ "$SESSION_RC" -ne 0 ] && [ ! -f "$ATTEMPT/status.txt" ]; then
        echo "S-6: private session failed; see $ATTEMPT/runner.log" >&2
        exit 3
    fi
    echo "S-6: build failed; see $ATTEMPT/build.log" >&2
    exit 2
fi
if [ "$TEST_RC" -ne 0 ]; then
    echo "S-6: failures recorded; results kept at $ATTEMPT" >&2
    exit 1
fi
echo "S-6: all suites passed; results kept at $ATTEMPT"
