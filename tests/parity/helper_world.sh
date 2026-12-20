#!/usr/bin/env bash
# M21 S-17 private helper world: a private headless gnome-shell with the real gorca-helper@gorca
# extension (v4 pointer + clipboard), under tools/private-session.sh --no-display. No live
# session, no host bus. Adapted from contrib/gnome-shell-extension/test-rig.sh; adds
# --unsafe-mode (Shell Eval for window titles/positions in the harness only) and runs a command
# inside the same private world.
#
#   tests/parity/helper_world.sh WORKDIR GORCA_BIN -- <cmd...>
# Writes WORKDIR/env (sourced by tests where needed) and copies GORCA_BIN to WORKDIR/rs-a
# (allow-listed capture+pointer+clipboard). Teardown signals only the shell PID recorded here.
set -euo pipefail
if [ $# -lt 4 ]; then
  echo "usage: helper_world.sh WORKDIR GORCA_BIN -- <cmd...>" >&2
  exit 64
fi
W="$(realpath -m "$1")"; GORCA="$2"; shift 2
[ "$1" = "--" ] && shift
GORCA="$(realpath "$GORCA")"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
rm -rf "$W"; mkdir -p "$W"/{config/glib-2.0/settings,config/gorca,data/gnome-shell/extensions,home,tmp,state,cache}
cp -r "$REPO/contrib/gnome-shell-extension/gorca-helper@gorca" "$W/data/gnome-shell/extensions/"
cp -r "$REPO/tools/platform-probes/mouse-emulation/ext/mouse-probe@gorca" "$W/data/gnome-shell/extensions/"
: > "$W/data/gnome-shell/extensions/gorca-helper@gorca/.dev"
cat > "$W/config/glib-2.0/settings/keyfile" <<K
[org/gnome/shell]
enabled-extensions=['gorca-helper@gorca','mouse-probe@gorca']
disable-user-extensions=false
welcome-dialog-last-shown-version='99'
[org/gnome/mutter]
experimental-features=['scale-monitor-framebuffer','xwayland-native-scaling']
K
CGP="$(sed -n 's/^0:://p' /proc/self/cgroup)"
cp "$GORCA" "$W/rs-a"
chmod 755 "$W/rs-a"
for r in a b c d; do cp /usr/bin/python3.13 "$W/py-$r"; done
cat > "$W/config/gorca/shell-helper.json" <<J
{"allowed":[
 {"exe":"$W/rs-a","cgroup":"$CGP","caps":["capture","pointer","clipboard"]},
 {"exe":"$W/py-a","cgroup":"$CGP","caps":["capture","pointer"]},
 {"exe":"$W/py-b","cgroup":"$CGP"},
 {"exe":"$W/py-d","cgroup":"$CGP","caps":["capture","clipboard"]}
]}
J
chmod 600 "$W/config/gorca/shell-helper.json"
echo $$ > "$W/rig.pgid"
exec "$REPO/tools/private-session.sh" --no-display --quiet -- bash -c '
set -euo pipefail
W=$1; shift
export HOME="$W/home" XDG_CONFIG_HOME="$W/config" XDG_DATA_HOME="$W/data" \
       XDG_CACHE_HOME="$W/cache" XDG_STATE_HOME="$W/state" TMPDIR="$W/tmp" \
       GSETTINGS_BACKEND=keyfile XDG_SESSION_TYPE=wayland
unset DISPLAY
WL="gorca-rig-$$-$RANDOM"
gnome-shell --wayland --headless --no-x11 --unsafe-mode --sm-disable \
  --virtual-monitor 1280x800 --wayland-display "$WL" >"$W/shell.log" 2>&1 &
SPID=$!
echo "$SPID" > "$W/shell.pid"
cleanup() { kill -TERM "$SPID" 2>/dev/null || true; wait "$SPID" 2>/dev/null || true; }
trap cleanup EXIT INT TERM
for _ in $(seq 1 400); do
  [ -S "$XDG_RUNTIME_DIR/$WL" ] && break
  kill -0 "$SPID" 2>/dev/null || { echo "helper_world: gnome-shell exited early" >&2; exit 1; }
  sleep 0.05
done
[ -S "$XDG_RUNTIME_DIR/$WL" ] || { echo "helper_world: no Wayland socket" >&2; exit 1; }
for _ in $(seq 1 180); do
  grep -q "v4 owns" "$W/shell.log" 2>/dev/null && break
  kill -0 "$SPID" 2>/dev/null || { echo "helper_world: shell exited before helper ready" >&2; exit 1; }
  sleep 0.5
done
grep -q "v4 owns" "$W/shell.log" || { echo "helper_world: helper did not become ready (see $W/shell.log)" >&2; exit 1; }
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
  echo "WAYLAND_DISPLAY=$WL"
  echo "GORCA_SHELL_PID=$SPID"
  echo "GORCA_SHELL_LOG=$W/shell.log"
  echo "GORCA_HARNESS_DIR=$GORCA_HARNESS_DIR"
} > "$W/env"
export WAYLAND_DISPLAY="$WL" GORCA_SHELL_PID="$SPID" GORCA_SHELL_LOG="$W/shell.log"
sleep 1
"$@"
' _ "$W" "$@"
