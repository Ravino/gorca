#!/bin/bash
# usage: run.sh chromium|firefox <mode> [walk.py args]   (mode: none|root|document|window|body|html)
# Measures which AT-SPI action names an engine reports for the delegation matrix page. Everything
# runs in ONE private headless session (tools/private-session.sh via private_a11y_env.sh): own
# session bus, a11y bus, registryd and private GNOME Shell Wayland display. The owner's desktop,
# focus and screen reader are never touched.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
B=${1:?chromium|firefox}; MODE=${2:?mode}; shift 2
URL="file://$HERE/delegation.html?mode=$MODE"
BPID=""; PROF=""
cleanup() {
  trap '' EXIT INT TERM HUP
  if [ -n "$BPID" ]; then
    kill -TERM -- "-$BPID" 2>/dev/null; kill -TERM "$BPID" 2>/dev/null
    sleep 1
    kill -KILL -- "-$BPID" 2>/dev/null; kill -KILL "$BPID" 2>/dev/null
    wait "$BPID" 2>/dev/null
  fi
  [ -n "$PROF" ] && rm -rf "$PROF"
  . "$HERE/../probes/private_a11y_env.sh" down 2>/dev/null
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

. "$HERE/../probes/private_a11y_env.sh" up || exit 70
PROF=$(mktemp -d "${TMPDIR:-/tmp}/clk-prof.XXXXXX") || { echo "mktemp failed" >&2; exit 70; }
if [ "$B" = firefox ]; then
  printf '%s\n' \
    'user_pref("browser.shell.checkDefaultBrowser", false);' \
    'user_pref("browser.aboutwelcome.enabled", false);' \
    'user_pref("datareporting.policy.dataSubmissionEnabled", false);' >"$PROF/user.js"
  MOZ_ENABLE_WAYLAND=1 setsid /usr/lib/firefox-esr/firefox-esr --no-remote --new-instance \
    -profile "$PROF" "$URL" >/dev/null 2>&1 &
  BPID=$!
  sleep 12
  /usr/bin/python3 "$HERE/${WALK:-walk.py}" Firefox "$@"
  rc=$?
else
  setsid /usr/bin/chromium --headless=new --no-sandbox --force-renderer-accessibility \
    --disable-gpu --user-data-dir="$PROF" "$URL" >/dev/null 2>&1 &
  BPID=$!
  sleep 8
  /usr/bin/python3 "$HERE/${WALK:-walk.py}" Chrom "$@"
  rc=$?
fi
cleanup
exit "$rc"
