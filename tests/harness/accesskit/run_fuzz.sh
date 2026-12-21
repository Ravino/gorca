#!/usr/bin/env bash
# Run the deterministic AccessKit GAK1 fuzz target (M19-8) and keep its JSON/log artifact.
#
# The fuzz target is a seeded test (repository convention; cargo-fuzz is not installed in the
# project toolchain): 10 000 mutated frames + 1 000 invalid trees, optionally extended by
# GORCA_AK_FUZZ_SECS. Results and any crash files are written to a unique run directory and
# never overwritten. Exit: 0 PASS, 1 FAIL, 2 SKIP (nonzero marker; reasons in JSON).
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
if [ -f env.sh ]; then
  # shellcheck disable=SC1091
  . ./env.sh
fi
DATE="${GORCA_AK_RESULT_DATE:-$(date -u +%F)}"
BASE="${GORCA_AK_RESULTS_DIR:-$ROOT/docs/reports/${DATE}-test-engineer-block050-results}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -n "${GORCA_AK_FUZZ_DIR:-}" ]; then
  RUN_DIR="$GORCA_AK_FUZZ_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/fuzz-${STAMP}-XXXXXX")"
fi
LOG="$RUN_DIR/fuzz.log"
RESULT_JSON="$RUN_DIR/fuzz-result.json"
CARGO_RESULT="$RUN_DIR/fuzz-cargo-result.json"
PROFILE="${GORCA_AK_PROFILE:-debug}"
export GORCA_AK_FUZZ_RESULT="$RESULT_JSON"
export GORCA_AK_FUZZ_CRASH_DIR="$RUN_DIR"
export GORCA_AK_FUZZ_SECS="${GORCA_AK_FUZZ_SECS:-10}"
export GORCA_AK_FUZZ_FRAMES="${GORCA_AK_FUZZ_FRAMES:-10000}"

CARGO_ARGS=(test -p gorca-testkit --test accesskit_fuzz)
if [ "$PROFILE" = "release" ]; then
  CARGO_ARGS+=(--release)
fi
CMD="cargo ${CARGO_ARGS[*]} -- --nocapture --test-threads=1"
echo "Fuzz run dir: $RUN_DIR"
echo "Fuzz command: $CMD (GORCA_AK_FUZZ_SECS=$GORCA_AK_FUZZ_SECS)"
set +e
cargo "${CARGO_ARGS[@]}" -- --nocapture --test-threads=1 2>&1 | tee "$LOG"
status=${PIPESTATUS[0]}
set -e
set +e
python3 "$ROOT/tests/harness/accesskit/write_result.py" \
  --suite accesskit_fuzz \
  --log "$LOG" \
  --out "$CARGO_RESULT" \
  --command "$CMD" \
  --exit-code "$status" \
  --private-session no \
  --evidence-dir "$RUN_DIR" \
  --profile "$PROFILE"
code=$?
set -e
exit "$code"
