#!/bin/bash
# Inner half of tests/chooser/run_s6.sh: runs inside tools/private-session.sh so every cargo
# command shares one private HOME/TMPDIR (stable build fingerprints) and one private bus world.
#
# Args: <attempt-dir> <snapshot-dir> <skip-support 0|1>
set -u

ATTEMPT=${1:?attempt dir}
SNAP=${2:?snapshot dir}
SKIP_SUPPORT=${3:-0}
cd "$SNAP" || exit 3

env | grep -E '^(GORCA_PRIVATE_SESSION|GORCA_HARNESS_DIR|XDG_RUNTIME_DIR|TMPDIR|AT_SPI_BUS_ADDRESS|DBUS_SESSION_BUS_ADDRESS|DBUS_SYSTEM_BUS_ADDRESS|DISPLAY|WAYLAND_DISPLAY)=' | sort > "$ATTEMPT/private-env.txt"

export RUST_TEST_THREADS=1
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
    timeout 1200 cargo "$@" >> "$log" 2>&1
    LAST_RC=$?
    {
        echo
        echo "### exit: $LAST_RC"
        echo "### finished: $(date -Is)"
        echo "### load: $(cat /proc/loadavg)"
    } >> "$log"
    return 0
}

# Compile every test binary first, in this same private session, so the timed runs do no building.
run_step build test -p gorca-core --lib --no-run --offline
[ "$LAST_RC" -ne 0 ] && BUILD_RC=1
if [ "$SKIP_SUPPORT" != 1 ]; then
    run_step build-ext-host-port test -p gorca-ext-host --test chooser_port --no-run --offline
    [ "$LAST_RC" -ne 0 ] && BUILD_RC=1
    run_step build-ext-host-lib test -p gorca-ext-host --lib --no-run --offline
    [ "$LAST_RC" -ne 0 ] && BUILD_RC=1
    run_step build-daemon test -p gorca-daemon --lib --no-run --offline
    [ "$LAST_RC" -ne 0 ] && BUILD_RC=1
fi

if [ "$BUILD_RC" -eq 0 ]; then
    run_step s6-core test -p gorca-core --lib chooser::s6:: --no-fail-fast --offline -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1

    run_step ext-host-chooser-port test -p gorca-ext-host --test chooser_port --offline -- --test-threads=1 --nocapture
    [ "$LAST_RC" -ne 0 ] && TEST_RC=1

    if [ "$SKIP_SUPPORT" != 1 ]; then
        run_step support-core-chooser-prompt test -p gorca-core --lib commands::tests::chooser_prompt:: --offline -- --test-threads=1 --nocapture
        [ "$LAST_RC" -ne 0 ] && TEST_RC=1
        run_step support-ext-host-chooser-unit test -p gorca-ext-host --lib chooser::tests:: --offline -- --test-threads=1 --nocapture
        [ "$LAST_RC" -ne 0 ] && TEST_RC=1
        run_step support-daemon-input test -p gorca-daemon --lib input::tests:: --offline -- --test-threads=1 --nocapture
        [ "$LAST_RC" -ne 0 ] && TEST_RC=1
    fi
fi

printf 'build_rc=%s\ntest_rc=%s\n' "$BUILD_RC" "$TEST_RC" > "$ATTEMPT/status.txt"
exit 0
