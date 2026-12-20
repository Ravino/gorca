#!/usr/bin/env bash
# M12 per-segment language switching through the speech stack, inside tools/private-session.sh.
#
#   . ./env.sh
#   export CARGO_TARGET_DIR=$(mktemp -d /tmp/gorca-target.XXXXXX)
#   tests/speech/run_m12_lang.sh
set -euo pipefail

if [ "${GORCA_PRIVATE_SESSION:-}" != "1" ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  exec "$root/tools/private-session.sh" --no-display --quiet -- "$0" "$@"
fi
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo test -p gorca-speech --test m12_lang_private -- --ignored --nocapture
