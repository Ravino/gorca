#!/usr/bin/env bash
# Run the N2 private-session AccessKit acceptance tests (M19, ADR-0014 section 13.4) and write a
# machine-readable result JSON plus the presentation-log evidence.
#
# The Rust tests are `#[ignore]` under plain `cargo test` (a visible documented marker, never a
# silent pass). This wrapper runs them with `--ignored` inside `tools/private-session.sh
# --no-display` (only the private buses and temp dirs; only child PIDs started by the tests).
#
# Outputs (unique run directory, never overwritten):
#   $GORCA_AK_RESULTS_DIR/<date>-test-engineer-block050-results/n2-<UTC timestamp>-XXXXXX/
#     n2.log, n2-result.json, evidence/present-*.jsonl
# Overrides: GORCA_AK_RESULTS_DIR, GORCA_AK_N2_DIR, GORCA_AK_EVIDENCE_DIR,
#            GORCA_AK_N2_RESULT_JSON, GORCA_AK_PROFILE=debug|release.
# Exit: 0 PASS, 1 FAIL, 2 SKIP (documented nonzero marker; reasons in the JSON).
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
# The private session copies the toolchain variables; load the project-local toolchain first.
if [ -f env.sh ]; then
  # shellcheck disable=SC1091
  . ./env.sh
fi

DATE="${GORCA_AK_RESULT_DATE:-$(date -u +%F)}"
BASE="${GORCA_AK_RESULTS_DIR:-$ROOT/docs/reports/${DATE}-test-engineer-block050-results}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -n "${GORCA_AK_N2_DIR:-}" ]; then
  RUN_DIR="$GORCA_AK_N2_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/n2-${STAMP}-XXXXXX")"
fi
LOG="$RUN_DIR/n2.log"
RESULT="${GORCA_AK_N2_RESULT_JSON:-$RUN_DIR/n2-result.json}"
EVIDENCE="${GORCA_AK_EVIDENCE_DIR:-$RUN_DIR/evidence}"
mkdir -p "$EVIDENCE"
PROFILE="${GORCA_AK_PROFILE:-debug}"

export GORCA_AK_EVIDENCE_DIR="$EVIDENCE"
export GORCA_PASSTHROUGH="${GORCA_PASSTHROUGH:-}${GORCA_PASSTHROUGH:+ }GORCA_AK_EVIDENCE_DIR"

CARGO_ARGS=(test -p gorca-testkit --test accesskit_n2)
if [ "$PROFILE" = "release" ]; then
  CARGO_ARGS+=(--release)
fi
CMD="tools/private-session.sh --no-display --quiet -- cargo ${CARGO_ARGS[*]} -- --ignored --nocapture --test-threads=1"

echo "N2 run dir: $RUN_DIR"
echo "N2 command: $CMD"
set +e
tools/private-session.sh --no-display --quiet -- cargo "${CARGO_ARGS[@]}" -- \
  --ignored --nocapture --test-threads=1 2>&1 | tee "$LOG"
status=${PIPESTATUS[0]}
set -e

set +e
python3 "$ROOT/tests/harness/accesskit/write_result.py" \
  --suite accesskit_n2 \
  --log "$LOG" \
  --out "$RESULT" \
  --command "$CMD" \
  --exit-code "$status" \
  --private-session yes \
  --evidence-dir "$EVIDENCE" \
  --profile "$PROFILE"
code=$?
set -e
exit "$code"
