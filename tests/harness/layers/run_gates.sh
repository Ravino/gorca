#!/usr/bin/env bash
# Run the Block 0.8.0 layer/compute/experience/map/weights evidence runner.
#
# Outputs under docs/reports/<date>-test-engineer-block080-results/gates-<UTC stamp>-XXXXXX/
# (never overwritten): gates-result.json, per-step logs, nested content-gates run, weights repro.
# Environment: GORCA_LAYER_PROFILE=release|debug (default release), GORCA_LAYER_GATES_DIR,
#              GORCA_LAYER_RESULTS_DIR, GORCA_LAYER_QUICK=1, GORCA_LAYER_SKIP_CONTENT=1,
#              GORCA_LAYER_CONTENT_RESULT=path, GORCA_LAYER_SKIP_XTASK=1,
#              GORCA_LAYER_SKIP_TRAINING=1, GORCA_LAYER_SKIP_BENCHES=1.
# Exit: 0 all gates pass; 1 any fail; 2 partial with reasons in gates-result.json.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
if [ -f env.sh ]; then
  # shellcheck disable=SC1091
  . ./env.sh
fi
DATE="${GORCA_LAYER_RESULT_DATE:-$(date -u +%F)}"
BASE="${GORCA_LAYER_RESULTS_DIR:-$ROOT/docs/reports/${DATE}-test-engineer-block080-results}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -n "${GORCA_LAYER_GATES_DIR:-}" ]; then
  RUN_DIR="$GORCA_LAYER_GATES_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/gates-${STAMP}-XXXXXX")"
fi
PROFILE="${GORCA_LAYER_PROFILE:-release}"
EXTRA=()
if [ "${GORCA_LAYER_QUICK:-0}" = "1" ]; then EXTRA+=(--quick); fi
if [ "${GORCA_LAYER_SKIP_CONTENT:-0}" = "1" ]; then EXTRA+=(--skip-content-runner); fi
if [ -n "${GORCA_LAYER_CONTENT_RESULT:-}" ]; then EXTRA+=(--content-result "$GORCA_LAYER_CONTENT_RESULT"); fi
if [ "${GORCA_LAYER_SKIP_XTASK:-0}" = "1" ]; then EXTRA+=(--skip-xtask); fi
if [ "${GORCA_LAYER_SKIP_TRAINING:-0}" = "1" ]; then EXTRA+=(--skip-training); fi
if [ "${GORCA_LAYER_SKIP_BENCHES:-0}" = "1" ]; then EXTRA+=(--skip-benches); fi
echo "Layer gates run dir: $RUN_DIR"
python3 "$ROOT/tests/harness/layers/gate_runner.py" \
  --run-dir "$RUN_DIR" \
  --profile "$PROFILE" \
  "${EXTRA[@]}"
