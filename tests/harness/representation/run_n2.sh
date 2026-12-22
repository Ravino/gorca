#!/usr/bin/env bash
# Run the Block 0.6.0 representation preview private-session evidence tests (R-5 chooser/command
# latency and R-10 chooser/JumpTo/filter/paging/speech/braille/no-setting-changes/flag-off) and
# write a machine-readable result JSON plus a transcript evidence directory.
#
# The Rust tests are `#[ignore]` under plain `cargo test` (a visible documented marker, never a
# silent pass). This wrapper runs them with `--ignored` inside `tools/private-session.sh
# --no-display` (only the private buses and temp dirs; in-process Core + AccessKit connector, no
# live-session contact).
#
# Outputs (unique run directory, never overwritten):
#   $GORCA_REPR_RESULTS_DIR/<date>-test-engineer-block060-results/representation-n2-<stamp>-XXXXXX/
#     representation-n2.log, n2-result.json, evidence/gate-r5.json, gate-r10.json, r10-transcript.json
# Overrides: GORCA_REPR_RESULTS_DIR, GORCA_REPR_N2_DIR, GORCA_REPR_EVIDENCE_DIR,
#            GORCA_REPR_N2_RESULT_JSON, GORCA_REPR_PROFILE=debug|release.
# Exit: 0 PASS, 1 FAIL, 2 SKIP (documented nonzero marker; reasons in the JSON).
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
if [ -n "${GORCA_REPR_N2_DIR:-}" ]; then
  RUN_DIR="$GORCA_REPR_N2_DIR"
  mkdir -p "$RUN_DIR"
else
  mkdir -p "$BASE"
  RUN_DIR="$(mktemp -d "$BASE/representation-n2-${STAMP}-XXXXXX")"
fi
LOG="$RUN_DIR/representation-n2.log"
RESULT="${GORCA_REPR_N2_RESULT_JSON:-$RUN_DIR/n2-result.json}"
EVIDENCE="${GORCA_REPR_EVIDENCE_DIR:-$RUN_DIR/evidence}"
mkdir -p "$EVIDENCE"
PROFILE="${GORCA_REPR_PROFILE:-release}"

export GORCA_REPR_EVIDENCE_DIR="$EVIDENCE"
export GORCA_PASSTHROUGH="${GORCA_PASSTHROUGH:-}${GORCA_PASSTHROUGH:+ }GORCA_REPR_EVIDENCE_DIR"

CARGO_ARGS=(test -p gorca-testkit --test representation_core)
if [ "$PROFILE" = "release" ]; then
  CARGO_ARGS+=(--release)
fi
CMD="tools/private-session.sh --no-display --quiet -- cargo ${CARGO_ARGS[*]} -- --ignored --nocapture --test-threads=1"

echo "Representation N2 run dir: $RUN_DIR"
echo "Representation N2 command: $CMD"
set +e
tools/private-session.sh --no-display --quiet -- cargo "${CARGO_ARGS[@]}" -- \
  --ignored --nocapture --test-threads=1 2>&1 | tee "$LOG"
status=${PIPESTATUS[0]}
set -e

set +e
python3 "$ROOT/tests/harness/representation/write_result.py" \
  --suite representation_core \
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
