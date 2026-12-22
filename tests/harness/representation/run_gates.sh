#!/usr/bin/env bash
# Run the Block 0.6.0 representation-preview evidence runner; keep JSON/log artifacts.
#
# Outputs under docs/reports/<date>-test-engineer-block060-results/gates-<UTC stamp>-XXXXXX/
# (never overwritten): gates-result.json, one log per step, exported JSONL, N2 result JSON.
# Environment: GORCA_REPR_PROFILE=release|debug (default release), GORCA_REPR_GATES_DIR,
#              GORCA_REPR_RESULTS_DIR, GORCA_REPR_QUICK=1, GORCA_REPR_SKIP_XTASK=1.
# Exit: 0 all gates pass; 1 any fail; 2 partial/skip (reasons in gates-result.json).
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
if [ -f env.sh ]; then
  # shellcheck disable=SC1091
  . ./env.sh
fi
DATE="${GORCA_REPR_RESULT_DATE:-$(date -u +%F)}"
BASE="${GORCA_REPR_RESULTS_DIR:-$ROOT/docs/reports/${DATE}-test-engineer-block060-results}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -n "${GORCA_REPR_GATES_DIR:-}" ]; then
  RUN_DIR="$GORCA_REPR_GATES_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/gates-${STAMP}-XXXXXX")"
fi
PROFILE="${GORCA_REPR_PROFILE:-release}"
EXTRA=()
if [ "${GORCA_REPR_QUICK:-0}" = "1" ]; then
  EXTRA+=(--quick)
fi
if [ "${GORCA_REPR_SKIP_XTASK:-0}" = "1" ]; then
  EXTRA+=(--skip-xtask)
fi
echo "Representation gates run dir: $RUN_DIR"
python3 "$ROOT/tests/harness/representation/gate_runner.py" \
  --run-dir "$RUN_DIR" \
  --profile "$PROFILE" \
  "${EXTRA[@]}"
