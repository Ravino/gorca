#!/usr/bin/env bash
# usage: gorca_enable.sh ADDR GORCA_BIN [PRESET]   PRIVATE headless shell session only.
# Starts gorca in the private session, shows org.a11y.Status + the private gsettings keyfile
# before / while running / after a SIGTERM of the recorded PID.
# PRESET: "plain" (default), "orca" (ScreenReaderEnabled already true: a screen reader runs)
# Connection details come from $GORCA_STUCK_DIR/sh/env (written by headless-shell.sh).
L="${GORCA_STUCK_DIR:-/tmp/scratch/ns}"
W=$L/sh
[ -f "$W/env" ] || { echo "gorca_enable: missing $W/env (start headless-shell.sh first)" >&2; exit 2; }
. "$W/env"
export DBUS_SESSION_BUS_ADDRESS="${1:-$BUS}"
BIN="$2"
PRESET="${3:-plain}"
export XDG_RUNTIME_DIR="$RT" WAYLAND_DISPLAY="$WL" GSETTINGS_BACKEND=keyfile
export HOME="${HOME:-$W/home}" XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$W/config}" \
       XDG_DATA_HOME="${XDG_DATA_HOME:-$W/data}" XDG_CACHE_HOME="${XDG_CACHE_HOME:-$W/cache}" \
       XDG_STATE_HOME="${XDG_STATE_HOME:-$W/state}" TMPDIR="${TMPDIR:-$W/tmp}"
export AT_SPI_BUS_ADDRESS="${AT_SPI_BUS_ADDRESS:-$A11Y}" GORCA_A11Y_BUS_ADDRESS="${AT_SPI_BUS_ADDRESS}"
mkdir -p "$L/cfg-$PRESET" "$HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"
show() {
  echo "  gsettings screen-reader-enabled=$(gsettings get org.gnome.desktop.a11y.applications screen-reader-enabled) toolkit-accessibility=$(gsettings get org.gnome.desktop.interface toolkit-accessibility)"
  echo "  bus: $(gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.GetAll org.a11y.Status)"
}
set_status() { gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.Set org.a11y.Status "$1" "<$2>" >/dev/null; }
set_status ScreenReaderEnabled false; set_status IsEnabled false; sleep 0.5
if [ "$PRESET" = orca ]; then set_status ScreenReaderEnabled true; fi
echo "[$PRESET] before gorca"; show
"$BIN" --no-probe --config=$L/cfg-$PRESET/gorca.toml --speech=ssip --ssip-socket=$L/none.sock > $L/gorca-$PRESET.log 2>&1 &
PID=$!
echo $PID > $L/gorca-$PRESET.pid
echo "$PID" >> "$W/pids"
sleep 3
echo "[$PRESET] gorca running (pid $PID)"; show
kill -TERM $PID
wait $PID 2>/dev/null
sleep 1
echo "[$PRESET] after gorca stopped"; show
grep -iE "enable|org.a11y.Status|restore" $L/gorca-$PRESET.log | head -5
