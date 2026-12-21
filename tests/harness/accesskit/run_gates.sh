#!/usr/bin/env bash
# Run the Block 0.5.0 M19-4..M19-12 evidence runner and keep the JSON/log artifacts.
#
# Outputs under docs/reports/<date>-test-engineer-block050-results/gates-<UTC stamp>-XXXXXX/
# (never overwritten): gates-result.json, one log per step, N2 presentation logs, fuzz JSON.
# Environment: GORCA_AK_PROFILE=debug|release, GORCA_AK_QUICK=1 (5 s storm/churn, 2 s fuzz),
#              GORCA_AK_GATES_DIR (exact run dir), GORCA_AK_RESULTS_DIR (base dir).
# Exit: 0 all gates pass; 1 any fail; 2 partial/skip (reasons in gates-result.json).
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
if [ -n "${GORCA_AK_GATES_DIR:-}" ]; then
  RUN_DIR="$GORCA_AK_GATES_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/gates-${STAMP}-XXXXXX")"
fi
PROFILE="${GORCA_AK_PROFILE:-debug}"
QUICK_ARGS=()
if [ "${GORCA_AK_QUICK:-0}" = "1" ]; then
  QUICK_ARGS+=(--quick)
fi
echo "Gates run dir: $RUN_DIR"
python3 "$ROOT/tests/harness/accesskit/gate_runner.py" \
  --run-dir "$RUN_DIR" \
  --profile "$PROFILE" \
  "${QUICK_ARGS[@]}"
