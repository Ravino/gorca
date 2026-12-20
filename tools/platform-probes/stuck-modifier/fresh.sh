#!/usr/bin/env bash
# usage: fresh.sh start|stop ; prints bus address
# Private headless shell via contrib/gnome-shell-extension/headless-shell.sh (own private session,
# system, a11y buses and a unique Wayland socket). STUCK_DIR overrides the scratch dir (default
# /tmp/scratch/lk). Teardown signals only the recorded process group; never matches by name.
L="${GORCA_STUCK_DIR:-/tmp/scratch/lk}"
W="$L/sh"
if [ "${1:-}" = stop ]; then
  # Re-exec with a clean environment: the private-session teardown sweep kills every process
  # whose initial environment still names the session root, and this script may be invoked from
  # a shell that sourced WORKDIR/env.
  if [ "${GORCA_FRESH_STOP_SANITIZED:-}" != 1 ]; then
    exec env -i PATH=/usr/local/bin:/usr/bin:/bin GORCA_FRESH_STOP_SANITIZED=1 \
      GORCA_STUCK_DIR="$L" bash "$0" stop
  fi
  P=""
  [ -f "$W/wrapper.pgid" ] && P=$(cat "$W/wrapper.pgid")
  # Fall back to the recorded launch pid only when no wrapper pgid was written.
  if [ -z "$P" ] && [ -f "$L/shell.pid" ]; then P=$(cat "$L/shell.pid"); fi
  if [ -n "$P" ]; then
    kill -TERM -- "-$P" 2>/dev/null || kill -TERM "$P" 2>/dev/null
    for _ in $(seq 1 30); do kill -0 "$P" 2>/dev/null || break; sleep 0.1; done
    kill -KILL -- "-$P" 2>/dev/null || kill -KILL "$P" 2>/dev/null
  fi
  rm -f "$L/shell.pid" "$W/wrapper.pgid"
  exit 0
fi
mkdir -p "$L"
bash "$(dirname "$0")/fresh.sh" stop
setsid bash "$(dirname "$0")/../../../contrib/gnome-shell-extension/headless-shell.sh" "$W" > "$L/shell.log" 2>&1 &
echo $! > "$L/shell.pid"
for _ in $(seq 1 80); do
  sleep 0.25
  if [ -f "$W/env" ] && grep -q "GNOME Shell started" "$W/shell.log" 2>/dev/null; then break; fi
  LIVE=""
  [ -f "$W/wrapper.pgid" ] && LIVE=$(cat "$W/wrapper.pgid")
  [ -z "$LIVE" ] && LIVE=$(cat "$L/shell.pid")
  kill -0 "$LIVE" 2>/dev/null || { echo "fresh: headless-shell exited (see $L/shell.log)" >&2; exit 1; }
done
grep -q "GNOME Shell started" "$W/shell.log" 2>/dev/null || { echo "fresh: shell did not start (see $L/shell.log)" >&2; exit 1; }
sleep 2
sed -n 's/^BUS=//p' "$W/env"
