#!/usr/bin/env bash
# Run the Block 0.7.0 content-backend evidence runner (ADR-0037 CB-1..CB-10); keep JSON/logs.
#
# Outputs under docs/reports/<date>-test-engineer-block070-results/gates-<UTC stamp>-XXXXXX/
# (never overwritten): gates-result.json, one log per step, exported JSONL, N2 evidence.
# Environment: GORCA_CONTENT_PROFILE=release|debug (default release), GORCA_CONTENT_GATES_DIR,
#              GORCA_CONTENT_RESULTS_DIR, GORCA_CONTENT_QUICK=1, GORCA_CONTENT_SKIP_XTASK=1.
# Exit: 0 all gates pass; 1 any fail; 2 partial/skip (reasons in gates-result.json).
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
if [ -n "${GORCA_CONTENT_GATES_DIR:-}" ]; then
  RUN_DIR="$GORCA_CONTENT_GATES_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/gates-${STAMP}-XXXXXX")"
fi
PROFILE="${GORCA_CONTENT_PROFILE:-release}"
EXTRA=()
if [ "${GORCA_CONTENT_QUICK:-0}" = "1" ]; then
  EXTRA+=(--quick)
fi
if [ "${GORCA_CONTENT_SKIP_XTASK:-0}" = "1" ]; then
  EXTRA+=(--skip-xtask)
fi
echo "Content gates run dir: $RUN_DIR"
python3 "$ROOT/tests/harness/content/gate_runner.py" \
  --run-dir "$RUN_DIR" \
  --profile "$PROFILE" \
  "${EXTRA[@]}"
