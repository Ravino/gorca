#!/usr/bin/env bash
# test-clipboard.sh [WORKDIR] : helper v4 clipboard tests in a PRIVATE headless gnome-shell (own bus, own
# Wayland display, own runtime dir). Nothing touches the live session; teardown kills only PIDs recorded by
# the rig (tools/platform-probes/mouse-emulation/teardown.sh).
set -u
D="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
W="${1:-${TMPDIR:-/tmp}/gorca-cliptest-$$}"
TD="$D/../../tools/platform-probes/mouse-emulation/teardown.sh"
trap '"$TD" "$W"' EXIT
export GORCA_RIG_TEST_PROBE=1
setsid "$D/test-rig.sh" "$W" >/dev/null 2>&1 < /dev/null &
for _ in $(seq 1 60); do
  sleep 1
  grep -q "v4 owns" "$W/shell.log" 2>/dev/null && grep -q "test-probe: ready" "$W/shell.log" 2>/dev/null && break
done
if ! grep -q "v4 owns" "$W/shell.log" 2>/dev/null; then
  echo "rig did not start helper v4 (see $W/shell.log)"; exit 2
fi
if ! grep -q "test-probe: ready" "$W/shell.log" 2>/dev/null; then
  echo "rig did not start test-probe (see $W/shell.log)"; exit 2
fi
rc=0
"$D/run-as.sh" "$W" d "$D/testclients/test_clipboard.py" main || rc=1
"$D/run-as.sh" "$W" b "$D/testclients/test_clipboard.py" b || rc=1
"$D/run-as.sh" "$W" c "$D/testclients/test_clipboard.py" c || rc=1
echo "test-clipboard.sh exit $rc (workdir $W)"
exit $rc
