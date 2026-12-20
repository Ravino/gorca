#!/usr/bin/env bash
# usage: status.sh ADDR   -- PRIVATE session only: does org.a11y.Status Set write gsettings?
# Connection details come from $GORCA_STUCK_DIR/sh/env (written by headless-shell.sh).
L="${GORCA_STUCK_DIR:-/tmp/scratch/ns}"
W=$L/sh
[ -f "$W/env" ] || { echo "status: missing $W/env (start headless-shell.sh first)" >&2; exit 2; }
. "$W/env"
export DBUS_SESSION_BUS_ADDRESS="${1:-$BUS}" GSETTINGS_BACKEND=keyfile
export HOME="${HOME:-$W/home}" XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$W/config}" \
       XDG_DATA_HOME="${XDG_DATA_HOME:-$W/data}" XDG_CACHE_HOME="${XDG_CACHE_HOME:-$W/cache}" \
       XDG_STATE_HOME="${XDG_STATE_HOME:-$W/state}" TMPDIR="${TMPDIR:-$W/tmp}"
show() {
  echo "  gsettings screen-reader-enabled=$(gsettings get org.gnome.desktop.a11y.applications screen-reader-enabled) toolkit-accessibility=$(gsettings get org.gnome.desktop.interface toolkit-accessibility)"
  echo "  bus: $(gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.GetAll org.a11y.Status)"
}
echo initial; show
echo "Set ScreenReaderEnabled=true"
gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.Set org.a11y.Status ScreenReaderEnabled '<true>'
sleep 1; show
echo "Set IsEnabled=true"
gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled '<true>'
sleep 1; show
echo "Set ScreenReaderEnabled=false"
gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.Set org.a11y.Status ScreenReaderEnabled '<false>'
sleep 1; show
echo "Set IsEnabled=false"
gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled '<false>'
sleep 1; show
