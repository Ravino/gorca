#!/bin/bash
# Run the M16 terminal corpus (real gnome-terminal / VTE, bash + zsh + fish, wide characters)
# inside private headless sessions. Nothing here touches the user's live session.
#
#   tests/term/run_m16.sh [--out DIR] [--only id,id...]
#
# Results are kept: a new timestamped directory under tests/term/results/ unless --out is given;
# an existing recording is never overwritten. Logs and the JSONL recordings live next to
# summary.json. Set M16_KEEP=1 to keep the private session temporary directories.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
cd "$ROOT" || exit 1
. ./env.sh
exec tests/term/run_real_vte.sh /usr/bin/python3 "$HERE/m16_probe.py" "$@"
