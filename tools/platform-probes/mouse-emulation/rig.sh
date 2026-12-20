#!/usr/bin/env bash
# Private headless gnome-shell with the mouse-probe extension. Usage: rig.sh WORKDIR "VMONS" [extra gsettings keyfile lines]
# The world is built by tools/private-session.sh --no-display: own private session bus, private
# empty system bus, private a11y bus + registryd, private HOME/XDG, unique Wayland socket name
# (never the host system bus, never a fixed display). Writes WORKDIR/env (BUS, A11Y, WL, RT, HOME,
# XDG_*), WORKDIR/rig.pgid, WORKDIR/shell.pid, WORKDIR/shell.log. Foreground; teardown kills only
# the recorded ids (tools/platform-probes/mouse-emulation/teardown.sh).
set -euo pipefail
if [ $# -lt 1 ]; then
    echo "usage: rig.sh WORKDIR [\"WxH WxH ...\"] [extra keyfile lines]" >&2
    exit 64
fi
W="$(realpath -m "$1")"; VM="${2:-1280x800}"; EXTRA_GS="${3:-}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
rm -rf "$W"; mkdir -p "$W"/{config/glib-2.0/settings,data/gnome-shell/extensions,home,tmp,state,cache}
cp -r "$HERE/ext/mouse-probe@gorca" "$W/data/gnome-shell/extensions/"
cat > "$W/config/glib-2.0/settings/keyfile" <<K
[org/gnome/shell]
enabled-extensions=['mouse-probe@gorca']
disable-user-extensions=false
welcome-dialog-last-shown-version='99'
[org/gnome/mutter]
experimental-features=['scale-monitor-framebuffer','xwayland-native-scaling']
${EXTRA_GS}
K
NO_X11="${GORCA_RIG_NO_X11---no-x11}"
echo $$ > "$W/rig.pgid"   # run via setsid: this pid is the process-group leader (kept across exec)
exec "$REPO/tools/private-session.sh" --no-display --quiet -- bash -c '
set -euo pipefail
W=$1; VM=$2; NO_X11=$3
export HOME="$W/home" XDG_CONFIG_HOME="$W/config" XDG_DATA_HOME="$W/data" \
       XDG_CACHE_HOME="$W/cache" XDG_STATE_HOME="$W/state" TMPDIR="$W/tmp" \
       GSETTINGS_BACKEND=keyfile XDG_SESSION_TYPE=wayland
unset DISPLAY
ps -o pgid= -p $$ | tr -d " " > "$W/wrapper.pgid"
WL="gorca-mouse-$$-$RANDOM"
args=()
for m in $VM; do args+=(--virtual-monitor "$m"); done
gnome-shell --wayland --headless $NO_X11 --sm-disable "${args[@]}" \
  --wayland-display "$WL" >"$W/shell.log" 2>&1 &
SPID=$!
echo "$SPID" > "$W/shell.pid"
trap "kill -TERM $SPID 2>/dev/null; wait $SPID 2>/dev/null || true" TERM INT
for _ in $(seq 1 400); do
  [ -S "$XDG_RUNTIME_DIR/$WL" ] && break
  kill -0 "$SPID" 2>/dev/null || { echo "rig: gnome-shell exited early" >&2; exit 1; }
  sleep 0.05
done
[ -S "$XDG_RUNTIME_DIR/$WL" ] || { echo "rig: Wayland socket did not appear" >&2; exit 1; }
{
  echo "BUS=$DBUS_SESSION_BUS_ADDRESS"
  echo "A11Y=$AT_SPI_BUS_ADDRESS"
  echo "WL=$WL"
  echo "RT=$XDG_RUNTIME_DIR"
  echo "HOME=$HOME"
  echo "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR"
  echo "XDG_CONFIG_HOME=$XDG_CONFIG_HOME"
  echo "XDG_DATA_HOME=$XDG_DATA_HOME"
  echo "XDG_CACHE_HOME=$XDG_CACHE_HOME"
  echo "XDG_STATE_HOME=$XDG_STATE_HOME"
  echo "DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS"
  echo "DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SYSTEM_BUS_ADDRESS"
  echo "AT_SPI_BUS_ADDRESS=$AT_SPI_BUS_ADDRESS"
} > "$W/env.tmp"
mv "$W/env.tmp" "$W/env"
wait "$SPID"
' _ "$W" "$VM" "$NO_X11"
