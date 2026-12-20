#!/bin/bash
# Runs INSIDE tests/harness/run-isolated.sh: starts the mock Shell helper on the private session
# bus (for clipboard e2e steps), waits until it owns both names, then execs the e2e command.
# Args: <mock-helper.py> <ready-file> <cmd...>
set -u
MOCK=$1; READY=$2; shift 2
/usr/bin/python3 "$MOCK" "$READY" > "${READY%.ready}.log" 2>&1 &
MPID=$!
for _ in $(seq 1 100); do
    [ -s "$READY" ] && break
    sleep 0.1
done
if [ ! -s "$READY" ]; then
    echo "s10_browser_inner: mock helper did not become ready" >&2
    cat "${READY%.ready}.log" >&2 2>/dev/null
    kill "$MPID" 2>/dev/null
    exit 3
fi
"$@" &
CPID=$!
trap 'kill "$CPID" "$MPID" 2>/dev/null' TERM INT
wait "$CPID"
RC=$?
kill "$MPID" 2>/dev/null
exit $RC
