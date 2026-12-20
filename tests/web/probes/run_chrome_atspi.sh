#!/bin/bash
# usage: run_chrome_atspi.sh <page.html> [atspi_tuned_walk args...]
# Private headless Chrome with --force-renderer-accessibility inside a private session
# (tools/private-session.sh, started through private_a11y_env.sh): own profile, own session bus,
# own a11y bus. Never touches the owner's live buses, browsers or runtime directory.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
PAGE=${1:?page.html}; shift
REAL_HOME=${HOME:-}
CH=${CHROME:-$REAL_HOME/.cache/ms-playwright/chromium-1243/chrome-linux64/chrome}
CPID=""; PROF=""
cleanup() {
  trap '' EXIT INT TERM HUP
  if [ -n "$CPID" ]; then
    kill -TERM -- "-$CPID" 2>/dev/null; kill -TERM "$CPID" 2>/dev/null
    sleep 1
    kill -KILL -- "-$CPID" 2>/dev/null; kill -KILL "$CPID" 2>/dev/null
    wait "$CPID" 2>/dev/null
  fi
  [ -n "$PROF" ] && rm -rf "$PROF"
  . "$HERE/private_a11y_env.sh" down 2>/dev/null
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

. "$HERE/private_a11y_env.sh" up || exit 70
PROF=$(mktemp -d "${TMPDIR:-/tmp}/chprof.XXXXXX") || { echo "mktemp failed" >&2; exit 70; }
setsid "$CH" --headless=new --no-sandbox --force-renderer-accessibility --disable-gpu \
  --user-data-dir="$PROF" "file://$PAGE" >/dev/null 2>&1 &
CPID=$!
sleep 6
/usr/bin/python3 "$HERE/atspi_tuned_walk.py" "$A11Y_ADDR" Chrome "$@"
rc=$?
echo "{\"step\":\"rss_mb\",\"chrome_total\":$(ps -eo rss,args | grep -F "$PROF" | grep -v grep | awk '{s+=$1} END {print int(s/1024)}')}"
cleanup
exit "$rc"
