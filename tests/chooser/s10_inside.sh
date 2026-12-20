#!/bin/bash
# Inner half of tests/chooser/run_s10.sh: runs inside tools/private-session.sh --no-display so
# every cargo command shares one private HOME/TMPDIR and one private bus world.
#
# Args: <attempt-dir> <snapshot-dir>
set -u
ATTEMPT=${1:?attempt dir}
SNAP=${2:?snapshot dir}
cd "$SNAP" || exit 3

env | grep -E '^(GORCA_PRIVATE_SESSION|GORCA_HARNESS_DIR|XDG_RUNTIME_DIR|TMPDIR|AT_SPI_BUS_ADDRESS|DBUS_SESSION_BUS_ADDRESS|DBUS_SYSTEM_BUS_ADDRESS|DISPLAY|WAYLAND_DISPLAY)=' | sort > "$ATTEMPT/private-env.txt"

export RUST_TEST_THREADS=1
# The S-6 in-crate isolation check is mandatory inside this private session too (no SKIP rows).
export S6_REQUIRE_PRIVATE=1
BUILD_RC=0
TEST_RC=0
LAST_RC=0

run_step() {
    local name=$1
    shift
    local log="$ATTEMPT/$name.log"
    {
        echo "### command: cargo $*"
        echo "### snapshot: $PWD"
        echo "### private_session=${GORCA_PRIVATE_SESSION:-unset}"
        echo "### harness_dir=${GORCA_HARNESS_DIR:-unset}"
        echo "### started: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
        echo
    } > "$log"
    timeout 2400 cargo "$@" >> "$log" 2>&1
    LAST_RC=$?
    {
        echo
        echo "### exit: $LAST_RC"
        echo "### finished: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
    } >> "$log"
    return 0
}

# --- debug/test profile: find unit/flow, S10 CH4 sweep, S-6 gates ---------------------------
run_step build-core-test test -p gorca-core --lib --no-run --offline
[ "$LAST_RC" -ne 0 ] && BUILD_RC=1

if [ "$BUILD_RC" -eq 0 ]; then
    # All S-10 in-crate gates: s10_find_ch4.rs (CH4 find sweep) + s10_m15_gates.rs (CH4 elements,
    # copy, clipboard read, X-5 probe, CH5 core timing/privacy, SM-3 200 trials, SM-5 latency) and
    # the isolation probe.
    run_step s10-gates test -p gorca-core --lib --offline browse::tests::s10_ -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step commands-clipboard test -p gorca-core --lib --offline commands::tests::clipboard:: -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step sm7-gate test -p gorca-core --lib --offline commands::compile::sm7_tests:: -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step elements-source test -p gorca-core --lib --offline chooser::sources::elements:: -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step copy-unit test -p gorca-core --lib --offline browse::copy::tests:: -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step elements-browse test -p gorca-core --lib --offline browse::tests::elements_list_ -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-copy test -p gorca-core --lib --offline browse::tests::browse_copy -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-ctrl-c test -p gorca-core --lib --offline browse::tests::ctrl_c_is_grabbed -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-selection-model test -p gorca-core --lib --offline browse::tests::the_selection_model_defaults -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-secret test -p gorca-core --lib --offline browse::tests::find_on_a_document_never_matches -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-selmirror test -p gorca-core --lib --offline browse::tests::select_all_mirrors -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-shift-end test -p gorca-core --lib --offline browse::tests::shift_end_and_select_all -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step find-unit-review test -p gorca-core --lib --offline find:: -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-1 test -p gorca-core --lib --offline browse::tests::browse_find -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-2 test -p gorca-core --lib --offline browse::tests::find_ -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-3 test -p gorca-core --lib --offline browse::tests::f3_after_a_cancelled_find -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-4 test -p gorca-core --lib --offline browse::tests::a_pending_find_is_cancelled -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-5 test -p gorca-core --lib --offline browse::tests::a_document_revision_change_drops -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step browse-find-6 test -p gorca-core --lib --offline browse::tests::a_find_result_moves -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step s6-chooser-prompt test -p gorca-core --lib --offline chooser::s6:: -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
fi

# Free the debug artifacts before the release test build (tmpfs budget).
rm -rf "$CARGO_TARGET_DIR/debug" "$CARGO_TARGET_DIR/tmp" 2>/dev/null || true

# --- release W5: find next/prev on 100k nodes with a warm index ----------------------------
if [ "$BUILD_RC" -eq 0 ]; then
    run_step build-release-gates test --release -p gorca-core --lib --offline --no-run
    [ "$LAST_RC" -ne 0 ] && BUILD_RC=1
fi
if [ "$BUILD_RC" -eq 0 ]; then
    run_step w5-release test --release -p gorca-core --lib --offline find::latency_tests -- --ignored --nocapture --test-threads=1
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step w4-release test --release -p gorca-core --lib --offline chooser::sources::elements::w4_latency -- --ignored --nocapture --test-threads=1
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    run_step ch5-core-release test --release -p gorca-core --lib --offline browse::tests::s10_ch5 -- --nocapture --test-threads=1
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1
fi
rm -rf "$CARGO_TARGET_DIR/release" "$CARGO_TARGET_DIR/tmp" 2>/dev/null || true

printf 'build_rc=%s\ntest_rc=%s\n' "$BUILD_RC" "$TEST_RC" > "$ATTEMPT/inside-status.txt"
exit 0
