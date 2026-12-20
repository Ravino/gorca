#!/bin/bash
# usage: run_characterize.sh chrome|firefox [characterize.py args...]
# Starts the static server (if needed) and ONE private headless session (tools/private-session.sh:
# private session bus, a11y bus, registryd and headless GNOME Shell on a unique Wayland socket),
# then runs the characterization inside it. Chrome is headless; Firefox is headed in the private
# shell, so the owner's desktop, focus and screen reader are never touched.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
B=${1:?chrome|firefox}; shift
REAL_HOME=${HOME:-}
# Chromium lives in the caller's cache; browsers.py expands ~ before the private HOME is set.
export CHROME=${CHROME:-$REAL_HOME/.cache/ms-playwright/chromium-1243/chrome-linux64/chrome}
SERVER_PID=""
cleanup() {
  trap '' EXIT INT TERM HUP
  if [ -n "$SERVER_PID" ]; then
    kill -TERM -- "-$SERVER_PID" 2>/dev/null; kill -TERM "$SERVER_PID" 2>/dev/null
    sleep 1
    kill -KILL -- "-$SERVER_PID" 2>/dev/null; kill -KILL "$SERVER_PID" 2>/dev/null
    wait "$SERVER_PID" 2>/dev/null
  fi
  . "$HERE/../probes/private_a11y_env.sh" down 2>/dev/null
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

[ -f "$HERE/dist/react/main.js" ] || (cd "$HERE" && node build.mjs) || exit 2
. "$HERE/../probes/private_a11y_env.sh" up || exit 70
if ! curl -s --noproxy '*' -o /dev/null http://127.0.0.1:8089/react/; then
  (cd "$HERE" && exec setsid node serve.mjs 8089) >"$TMPDIR/characterize-server.log" 2>&1 &
  SERVER_PID=$!
  sleep 1
fi
/usr/bin/python3 "$HERE/driver/characterize.py" --browser "$B" "$@"
rc=$?
cleanup
exit "$rc"
