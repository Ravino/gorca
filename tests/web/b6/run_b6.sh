#!/bin/bash
# B-6 harness runner: runs the `b6` binary inside ONE private headless session
# (tools/private-session.sh: private session bus, a11y bus, registryd, private system bus and a
# headless GNOME Shell on a unique Wayland display). b6 launches Firefox in that environment with
# its own temporary profile and stops only its own process group. Nothing touches the live session.
#
# usage: tests/web/b6/run_b6.sh [b6 run arguments...]
#   e.g. tests/web/b6/run_b6.sh --pages large10k,spa-list-200 --scenarios build,churn --runs 5 \
#                               --out bench/results/web-prep/run1
# env:   B6_BIN (default <repo>/target/release/b6), B6_FIREFOX (default firefox),
#        B6_KEEP=1 keeps the private session dir
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
B6_BIN=${B6_BIN:-$ROOT/target/release/b6}
[ -x "$B6_BIN" ] || { echo "build first: cargo build --release -p gorca-bench-web (expected $B6_BIN)" >&2; exit 2; }
export B6_BIN B6_FIREFOX=${B6_FIREFOX:-firefox} B6_TESTS_ROOT=$ROOT/tests/web
export GORCA_PASSTHROUGH="${GORCA_PASSTHROUGH:+$GORCA_PASSTHROUGH }B6_BIN B6_FIREFOX B6_TESTS_ROOT"
extra=()
[ "${B6_KEEP:-0}" = 1 ] && extra+=(--keep)
exec "$ROOT/tools/private-session.sh" "${extra[@]}" -- bash -c \
  'exec "$B6_BIN" run --bus "$AT_SPI_BUS_ADDRESS" --tests-root "$B6_TESTS_ROOT" --firefox "$B6_FIREFOX" "$@"' \
  _ "$@"
