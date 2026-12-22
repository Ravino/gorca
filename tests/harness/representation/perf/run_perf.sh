#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run Block 0.6.0 representation performance evidence (ADR-0036 R-6/R-8).
# Refuses to run while another cargo/rustc is active; keeps every run under
# docs/reports/2026-12-22-perf-engineer-block060-gates/run-.../.
set -euo pipefail
cd "$(dirname "$0")/../../../.."
. ./env.sh
exec python3 tests/harness/representation/perf/run_perf.py "$@"
