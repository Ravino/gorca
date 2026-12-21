#!/bin/bash
set -u
ENGINE=$1; MODE=$2; OUT=$3
PAGE=<repo>/tests/parity/fixtures/parity_page.html
HERE=<repo>/tests/web/probes
BPID=""; PROF=""
cleanup(){ trap '' EXIT INT TERM HUP; if [ -n "$BPID" ]; then kill -TERM -- "-$BPID" 2>/dev/null; kill -TERM "$BPID" 2>/dev/null; sleep 1; kill -KILL -- "-$BPID" 2>/dev/null; kill -KILL "$BPID" 2>/dev/null; wait "$BPID" 2>/dev/null; fi; [ -n "$PROF" ] && rm -rf "$PROF"; . "$HERE/private_a11y_env.sh" down 2>/dev/null; return 0; }
trap cleanup EXIT; trap 'exit 130' INT; trap 'exit 143' TERM
. "$HERE/private_a11y_env.sh" up || exit 70
PROF=$(mktemp -d "${TMPDIR:-/tmp}/x10prof.XXXXXX") || exit 70
if [ "$ENGINE" = firefox ]; then
  printf '%s\n' 'user_pref("accessibility.force_disabled", 0);' 'user_pref("browser.shell.checkDefaultBrowser", false);' 'user_pref("browser.startup.homepage_override.mstone","ignore");' 'user_pref("datareporting.policy.dataSubmissionEnabled", false);' 'user_pref("browser.aboutwelcome.enabled", false);' 'user_pref("browser.tabs.warnOnClose", false);' > "$PROF/user.js"
  EXTRA=""; [ "$MODE" = private ] && EXTRA="--private-window"
  MOZ_ENABLE_WAYLAND=1 setsid firefox-esr --no-remote --new-instance --profile "$PROF" --width 1000 --height 760 $EXTRA "file://$PAGE" >/dev/null 2>&1 &
  BPID=$!; sleep 12
else
  EXTRA=""; [ "$MODE" = private ] && EXTRA="--incognito"
  setsid chromium --user-data-dir="$PROF" --no-first-run --no-default-browser-check --ozone-platform=wayland --window-size=1000,760 --password-store=basic --disable-sync --disable-background-networking --disable-component-update --disable-features=Translate,MediaRouter --no-proxy-server --force-renderer-accessibility $EXTRA "file://$PAGE" >/dev/null 2>&1 &
  BPID=$!; sleep 12
fi
/usr/bin/python3 /tmp/x10_parents.py "$A11Y_ADDR" > "$OUT" 2>&1
cleanup
