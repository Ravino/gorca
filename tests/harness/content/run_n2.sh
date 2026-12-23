#!/usr/bin/env bash
# Run the Block 0.7.0 content-backend private-session evidence test (CB-8/CB-9:
# content views en/ru, Related v2 chooser/inferred disclosure, semantic alternative wording,
# settings/braille unchanged, no canaries, graph_edges==0, flag-off transcript).
#
# The Rust test is #[ignore] under plain cargo test. This wrapper runs it with --ignored inside
# tools/private-session.sh --no-display (private buses and temp dirs only; in-process Core +
# AccessKit connector, no live-session contact).
#
# Outputs (unique run directory, never overwritten):
#   $GORCA_CONTENT_RESULTS_DIR/<date>-test-engineer-block070-results/content-n2-<stamp>-XXXXXX/
#     content-n2.log, n2-result.json, evidence/gate-cb8.json, cb8-off-transcript.json
# Overrides: GORCA_CONTENT_RESULTS_DIR, GORCA_CONTENT_N2_DIR, GORCA_CONTENT_EVIDENCE_DIR,
#            GORCA_CONTENT_N2_RESULT_JSON, GORCA_CONTENT_PROFILE=debug|release.
# Exit: 0 PASS, 1 FAIL, 2 SKIP (documented nonzero marker; reasons in the JSON).
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
if [ -f env.sh ]; then
  # shellcheck disable=SC1091
  . ./env.sh
fi

DATE="${GORCA_CONTENT_RESULT_DATE:-$(date -u +%F)}"
BASE="${GORCA_CONTENT_RESULTS_DIR:-$ROOT/docs/reports/${DATE}-test-engineer-block070-results}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -n "${GORCA_CONTENT_N2_DIR:-}" ]; then
  RUN_DIR="$GORCA_CONTENT_N2_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/content-n2-${STAMP}-XXXXXX")"
fi
LOG="$RUN_DIR/content-n2.log"
RESULT="${GORCA_CONTENT_N2_RESULT_JSON:-$RUN_DIR/n2-result.json}"
EVIDENCE="${GORCA_CONTENT_EVIDENCE_DIR:-$RUN_DIR/evidence}"
mkdir -p "$EVIDENCE"
PROFILE="${GORCA_CONTENT_PROFILE:-release}"

export GORCA_CONTENT_EVIDENCE_DIR="$EVIDENCE"
export GORCA_REPR_EVIDENCE_DIR="$EVIDENCE"
export GORCA_PASSTHROUGH="${GORCA_PASSTHROUGH:-}${GORCA_PASSTHROUGH:+ }GORCA_CONTENT_EVIDENCE_DIR GORCA_REPR_EVIDENCE_DIR"

CARGO_ARGS=(test -p gorca-testkit --test content_core)
if [ "$PROFILE" = "release" ]; then
  CARGO_ARGS+=(--release)
fi
CMD="tools/private-session.sh --no-display --quiet -- cargo ${CARGO_ARGS[*]} -- --ignored --nocapture --test-threads=1"

echo "Content N2 run dir: $RUN_DIR"
echo "Content N2 command: $CMD"
set +e
tools/private-session.sh --no-display --quiet -- cargo "${CARGO_ARGS[@]}" -- \
  --ignored --nocapture --test-threads=1 2>&1 | tee "$LOG"
status=${PIPESTATUS[0]}
set -e

set +e
python3 "$ROOT/tests/harness/content/write_result.py" \
  --suite content_core \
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
