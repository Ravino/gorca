#!/usr/bin/env bash
# usage: apps_a11y.sh ADDR GORCA_BIN MODE APP     PRIVATE headless shell session only.
# MODE: off = IsEnabled=false, no gorca;  gorca = the given gorca binary running (IsEnabled only)
# APP:  firefox | gtk4 | gtk3
# Prints whether the app's process holds a connection on the a11y bus.
# Connection details come from $GORCA_STUCK_DIR/sh/env (written by headless-shell.sh); HOME and
# all XDG dirs are private to the scratch dir (never the live session's).
L="${GORCA_STUCK_DIR:-/tmp/scratch/ns}"
W="$L/sh"
[ -f "$W/env" ] || { echo "apps_a11y: missing $W/env (start headless-shell.sh first)" >&2; exit 2; }
. "$W/env"
export DBUS_SESSION_BUS_ADDRESS="${1:-$BUS}" BIN="$2" MODE="$3" APP="$4"
export XDG_RUNTIME_DIR="$RT" WAYLAND_DISPLAY="$WL" GDK_BACKEND=wayland MOZ_ENABLE_WAYLAND=1
export HOME="${HOME:-$W/home}" XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$W/config}" \
       XDG_DATA_HOME="${XDG_DATA_HOME:-$W/data}" XDG_CACHE_HOME="${XDG_CACHE_HOME:-$W/cache}" \
       XDG_STATE_HOME="${XDG_STATE_HOME:-$W/state}" TMPDIR="${TMPDIR:-$W/tmp}" GSETTINGS_BACKEND=keyfile
export AT_SPI_BUS_ADDRESS="${AT_SPI_BUS_ADDRESS:-$A11Y}" GORCA_A11Y_BUS_ADDRESS="${AT_SPI_BUS_ADDRESS}"
mkdir -p "$L/cfg-apps" "$L/ffprof" "$HOME" "$TMPDIR"
set_status() { gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.Set org.a11y.Status "$1" "<$2>" >/dev/null; }
set_status ScreenReaderEnabled false; set_status IsEnabled false; sleep 0.5
GPID=""
if [ "$MODE" = gorca ]; then
  "$BIN" --no-probe --config=$L/cfg-apps/gorca.toml --speech=ssip --ssip-socket=$L/none.sock > $L/gorca-apps.log 2>&1 &
  GPID=$!
  echo "$GPID" >> "$W/pids"
  sleep 2
fi
echo "[$MODE/$APP] status: $(gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.GetAll org.a11y.Status)"
case "$APP" in
  firefox)
    PROF=$L/ffprof; rm -rf $PROF; mkdir -p $PROF
    setsid firefox-esr --profile $PROF --no-remote --new-instance about:blank > $L/app.log 2>&1 &
    APID=$!; WAIT=15 ;;
  gtk4)
    setsid env -u NO_AT_BRIDGE -u GTK_A11Y /usr/bin/python3 "$(dirname "$0")/../gtkkeys.py" > $L/app.log 2>&1 &
    APID=$!; WAIT=5 ;;
  gtk3)
    setsid env -u NO_AT_BRIDGE -u GTK_A11Y /usr/bin/python3 $L/gtk3app.py > $L/app.log 2>&1 &
    APID=$!; WAIT=5 ;;
esac
echo "$APID" >> "$W/pids"
sleep $WAIT
/usr/bin/python3 $L/a11y_pids.py "$APID"
# tear down only what this script started (own process group / recorded pid)
kill -TERM -- -$APID 2>/dev/null; sleep 1; kill -KILL -- -$APID 2>/dev/null
if [ -n "$GPID" ]; then kill -TERM $GPID; wait $GPID 2>/dev/null; fi
