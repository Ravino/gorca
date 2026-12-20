#!/usr/bin/env bash
# Speech-dispatcher audio-cue checks (ADR-0033 S-1..S-3), inside tools/private-session.sh.
#
#   . ./env.sh
#   export CARGO_TARGET_DIR=$(mktemp -d /tmp/gorca-target.XXXXXX)
#   tests/speech/run_sd_cues.sh
#
# Runs two checks in one private session:
#   1. the ignored Rust integration test: real speech-dispatcher + sd_espeak-ng with ALSA
#      `null`, verifying GET OUTPUT_MODULE, the short stock icons, and the Configure allowlist;
#   2. the raw-SSIP before/after priority probe measuring STOP -> next utterance latency.
# Shell/network/audio isolation comes from tools/private-session.sh (--no-display, unique
# runtime dir and socket, private HOME/XDG/TMPDIR); nothing reaches the live session or an audio
# device.
set -euo pipefail

if [ "${GORCA_PRIVATE_SESSION:-}" != "1" ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  exec "$root/tools/private-session.sh" --no-display --quiet -- "$0" "$@"
fi
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
cargo test -p gorca-speech-ssip --test private_sd -- --ignored --nocapture
/usr/bin/python3 tests/speech/sd_cue_latency.py
