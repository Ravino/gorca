#!/usr/bin/env bash
# Run a PRIVATE headless gnome-shell with gorca-helper@gorca enabled, for testing without touching
# the real session. The world is built by tools/private-session.sh --no-display: private session
# bus, private empty system bus, private a11y bus + registryd (IsEnabled/ScreenReaderEnabled set),
# private HOME/XDG/TMPDIR, and a unique Wayland socket name (never a fixed display, never the host
# system bus). Usage: headless-shell.sh WORKDIR [EXE=CGROUP-PATH ...]    (runs until killed)
# Each rule needs the executable AND the full cgroup path (e.g. /user.slice/.../app.slice/gorca.service).
# Writes WORKDIR/env (BUS, A11Y, WL, RT, HOME), WORKDIR/shell.pid and WORKDIR/shell.log.
# Teardown: kill the recorded process group (or WORKDIR/shell.pid); never signal by name.
set -euo pipefail
if [ $# -lt 1 ]; then
    echo "usage: headless-shell.sh WORKDIR [EXE=CGROUP-PATH ...]" >&2
    exit 64
fi
W="$(realpath -m "$1")"; shift
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
EXT="$HERE/gorca-helper@gorca"
rm -rf "$W"; mkdir -p "$W"/{config/glib-2.0/settings,config/gorca,data/gnome-shell/extensions,home,tmp,state,cache}
cp -r "$EXT" "$W/data/gnome-shell/extensions/"; : > "$W/data/gnome-shell/extensions/gorca-helper@gorca/.dev"
[ -n "${GORCA_TRACE:-}" ] && : > "$W/data/gnome-shell/extensions/gorca-helper@gorca/.trace"
cat > "$W/config/glib-2.0/settings/keyfile" <<K
[org/gnome/shell]
enabled-extensions=['gorca-helper@gorca']
disable-user-extensions=false
K
rules=""; for e in "$@"; do rules="$rules{\"exe\":\"${e%%=*}\",\"cgroup\":\"${e#*=}\"},"; done
printf '{"allowed":[%s]}\n' "${rules%,}" > "$W/config/gorca/shell-helper.json"; chmod 600 "$W/config/gorca/shell-helper.json"
vm="${GORCA_VMON:-1280x800}"
# exec: the private-session process keeps this script's PID (and process group) for teardown.
exec "$REPO/tools/private-session.sh" --no-display --quiet -- bash -c '
set -euo pipefail
W=$1; VM=$2
export HOME="$W/home" XDG_CONFIG_HOME="$W/config" XDG_DATA_HOME="$W/data" \
       XDG_CACHE_HOME="$W/cache" XDG_STATE_HOME="$W/state" TMPDIR="$W/tmp" \
       GSETTINGS_BACKEND=keyfile XDG_SESSION_TYPE=wayland
unset DISPLAY
ps -o pgid= -p $$ | tr -d " " > "$W/wrapper.pgid"
WL="gorca-hs-$$-$RANDOM"
gnome-shell --wayland --headless --no-x11 --sm-disable \
  --virtual-monitor "$VM" --wayland-display "$WL" >"$W/shell.log" 2>&1 &
SPID=$!
echo "$SPID" > "$W/shell.pid"
trap "kill -TERM $SPID 2>/dev/null; wait $SPID 2>/dev/null || true" TERM INT
for _ in $(seq 1 400); do
  [ -S "$XDG_RUNTIME_DIR/$WL" ] && break
  kill -0 "$SPID" 2>/dev/null || { echo "headless-shell: gnome-shell exited early" >&2; exit 1; }
  sleep 0.05
done
[ -S "$XDG_RUNTIME_DIR/$WL" ] || { echo "headless-shell: Wayland socket did not appear" >&2; exit 1; }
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
' _ "$W" "$vm"
