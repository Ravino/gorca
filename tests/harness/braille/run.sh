#!/usr/bin/env bash
# run.sh - run the gorca braille virtual-display harness (ADR-0009 section 14.4).
#
# Examples:
#   tests/harness/braille/run.sh                 # self-tests + all scenarios
#   tests/harness/braille/run.sh --selftest-only
#   tests/harness/braille/run.sh --only connect
#   tests/harness/braille/run.sh --build         # cargo build helper first
#   GORCA_BRAILLE_HELPER=/path/to/gorca-braille-helper tests/harness/braille/run.sh
#   tests/harness/braille/run.sh --json /tmp/braille-report.json
#
# Print the full result list with PASS/FAIL/SKIP; missing brltty, liblouis or
# the helper binary are reported as explicit SKIP lines.  Exit status: 0 if no
# FAIL (or 1 with --fail-on-skip when something was skipped), 1 on FAIL.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)

BUILD=0
for arg in "$@"; do
  [ "$arg" = "--build" ] && BUILD=1
done
if [ "$BUILD" = "1" ] && [ -f "$REPO/env.sh" ]; then
  # shellcheck disable=SC1091
  . "$REPO/env.sh"
fi

if [ -x /usr/bin/python3 ]; then PY=/usr/bin/python3; else PY=python3; fi
exec "$PY" "$HERE/run_all.py" "$@"
