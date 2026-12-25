#!/usr/bin/env bash
# Build the WebExtension, run JS syntax checks, host/daemon unit tests and the
# private-sandbox browser E2E tests (Chromium + Firefox ESR).
# Usage: contrib/webbridge/tools/run_tests.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
cd "$ROOT"
if [ -f env.sh ]; then . ./env.sh; fi
for f in contrib/webbridge/extension/src/*.js; do node --check "$f"; done
python3 contrib/webbridge/tools/build_extension.py --out /tmp/gorca-wb-build-check >/dev/null
rm -rf /tmp/gorca-wb-build-check
python3 contrib/webbridge/tests/test_protocol_daemon.py
tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_chromium.py
tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_firefox.py
tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_consent_chromium.py
