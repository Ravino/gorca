#!/bin/bash
# usage: run_firefox_atspi.sh <page.html> [atspi_tuned_walk args...]
# HEADED private Firefox inside a private headless GNOME Shell Wayland session
# (tools/private-session.sh, started through private_a11y_env.sh): own profile, own session bus,
# own a11y bus, own Wayland socket. Nothing touches the owner's live desktop or buses.
# Firefox headless has no ATK bridge, so AT-SPI against Gecko needs a real widget.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
PAGE=${1:?page.html}; shift
FIREFOX=${FIREFOX:-firefox}
FPID=""; PROF=""
cleanup() {
  trap '' EXIT INT TERM HUP
  if [ -n "$FPID" ]; then
    kill -TERM -- "-$FPID" 2>/dev/null; kill -TERM "$FPID" 2>/dev/null
    sleep 1
    kill -KILL -- "-$FPID" 2>/dev/null; kill -KILL "$FPID" 2>/dev/null
    wait "$FPID" 2>/dev/null
  fi
  [ -n "$PROF" ] && rm -rf "$PROF"
  . "$HERE/private_a11y_env.sh" down 2>/dev/null
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

. "$HERE/private_a11y_env.sh" up || exit 70
PROF=$(mktemp -d "${TMPDIR:-/tmp}/ffprof.XXXXXX") || { echo "mktemp failed" >&2; exit 70; }
printf '%s\n' \
  'user_pref("browser.shell.checkDefaultBrowser", false);' \
  'user_pref("browser.startup.homepage_override.mstone","ignore");' \
  'user_pref("datareporting.policy.dataSubmissionEnabled", false);' \
  'user_pref("browser.aboutwelcome.enabled", false);' > "$PROF/user.js"
MOZ_ENABLE_WAYLAND=1 setsid "$FIREFOX" --no-remote --new-instance -profile "$PROF" \
  --width 300 --height 200 "file://$PAGE" >/dev/null 2>&1 &
FPID=$!
sleep 10
/usr/bin/python3 "$HERE/atspi_tuned_walk.py" "$A11Y_ADDR" Firefox "$@"
rc=$?
echo "{\"step\":\"rss_mb\",\"firefox_total\":$(ps -eo rss,args | grep -F "$PROF" | grep -v grep | awk '{s+=$1} END {print int(s/1024)}')}"
cleanup
exit "$rc"
