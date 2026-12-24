#!/usr/bin/env bash
# Run the Block 0.9.0 RC evidence gate runner (ADR-0039 §8/§9, block 080 plan §5.3).
#
# Outputs under docs/reports/<date>-test-engineer-block090-results/rc-gates-<UTC stamp>-XXXXXX/
# (never overwritten): gates-result.json, per-step logs, N2 evidence, takeover/import JSON,
# copied local real-corpus eval reports (metrics only), and optional training reproduction.
# Environment: GORCA_RC_PROFILE=release|debug (default release), GORCA_RC_GATES_DIR,
#              GORCA_RC_RESULTS_DIR, GORCA_RC_SKIP_TRAINING=1, GORCA_RC_SKIP_PERF=1,
#              GORCA_RC_SKIP_TAKEOVER=1, GORCA_RC_SKIP_N2=1, GORCA_RC_SKIP_XTASK=1.
# Exit: 0 all gates pass; 1 any fail; 2 partial with reasons in gates-result.json.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"
if [ -f env.sh ]; then
  # shellcheck disable=SC1091
  . ./env.sh
fi
DATE="${GORCA_RC_RESULT_DATE:-$(date -u +%F)}"
BASE="${GORCA_RC_RESULTS_DIR:-$ROOT/docs/reports/${DATE}-test-engineer-block090-results}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
if [ -n "${GORCA_RC_GATES_DIR:-}" ]; then
  RUN_DIR="$GORCA_RC_GATES_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/rc-gates-${STAMP}-XXXXXX")"
fi
PROFILE="${GORCA_RC_PROFILE:-release}"
EXTRA=()
if [ "${GORCA_RC_SKIP_TRAINING:-0}" = "1" ]; then EXTRA+=(--skip-training); fi
if [ "${GORCA_RC_SKIP_PERF:-0}" = "1" ]; then EXTRA+=(--skip-perf); fi
if [ "${GORCA_RC_SKIP_TAKEOVER:-0}" = "1" ]; then EXTRA+=(--skip-takeover); fi
if [ "${GORCA_RC_SKIP_N2:-0}" = "1" ]; then EXTRA+=(--skip-n2); fi
if [ "${GORCA_RC_SKIP_XTASK:-0}" = "1" ]; then EXTRA+=(--skip-xtask); fi
echo "RC gates run dir: $RUN_DIR"
python3 "$ROOT/tests/harness/rc/gate_runner.py" \
  --run-dir "$RUN_DIR" \
  --profile "$PROFILE" \
  "${EXTRA[@]}"
