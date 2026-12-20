#!/usr/bin/env bash
# Private headless gnome-shell with gorca-helper@gorca enabled (dev marker) and a generated allow-list, for
# test-pointer.sh and the MO-0 spikes. The world is built by tools/private-session.sh --no-display:
# own private session bus, private empty system bus, private a11y bus + registryd, private HOME/XDG,
# and a unique Wayland socket. Never the host system bus, never a fixed display name.
#   test-rig.sh WORKDIR ["WxH WxH ..."]      foreground; run it with setsid; teardown: tools/platform-probes/mouse-emulation/teardown.sh WORKDIR
# Writes WORKDIR/env (BUS, A11Y, WL, RT, HOME, XDG_*; also BUS/WL/RT for the drive scripts), WORKDIR/rig.pgid
# (process group = this script), WORKDIR/shell.pid, WORKDIR/py-a, py-b, py-c, py-d (private copies of the python binary
# used as caller identities: A has capture+pointer, B has capture only, C is not listed, D has capture+clipboard) and
# WORKDIR/shell.log.
# No systemd, no service manager, nothing outside WORKDIR and the session temp dir.
# Env: GORCA_RIG_EXTRA_EXE=path (copied to WORKDIR/rs-a and allowed with capture+pointer, or GORCA_RIG_EXTRA_CAPS JSON); GORCA_RIG_NO_X11=  (empty) enables XWayland; GORCA_RIG_KEYFILE_EXTRA="key=value\n..." appended under [org/gnome/mutter];
# GORCA_RIG_TEST_PROBE=1 copies and enables the test-only test-probe@gorca (clipboard/lock helpers for test-clipboard.sh).
set -euo pipefail
if [ $# -lt 1 ]; then
    echo "usage: test-rig.sh WORKDIR [\"WxH WxH ...\"]" >&2
    exit 64
fi
W="$(realpath -m "$1")"; VM="${2:-1280x800}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
rm -rf "$W"; mkdir -p "$W"/{config/glib-2.0/settings,config/gorca,data/gnome-shell/extensions,home,tmp,state,cache}
cp -r "$HERE/gorca-helper@gorca" "$W/data/gnome-shell/extensions/"
# test-only companion (HideOverview/ShowOverview/Notify/MoveFrame/Frames); the helper itself never needs it
cp -r "$HERE/../../tools/platform-probes/mouse-emulation/ext/mouse-probe@gorca" "$W/data/gnome-shell/extensions/"
ENABLED="'gorca-helper@gorca','mouse-probe@gorca'"
if [ "${GORCA_RIG_TEST_PROBE:-0}" = 1 ]; then
  cp -r "$HERE/test-probe@gorca" "$W/data/gnome-shell/extensions/"
  ENABLED="'gorca-helper@gorca','mouse-probe@gorca','test-probe@gorca'"
fi
: > "$W/data/gnome-shell/extensions/gorca-helper@gorca/.dev"
[ -n "${GORCA_TRACE:-}" ] && : > "$W/data/gnome-shell/extensions/gorca-helper@gorca/.trace"
cat > "$W/config/glib-2.0/settings/keyfile" <<K
[org/gnome/shell]
enabled-extensions=[$ENABLED]
disable-user-extensions=false
welcome-dialog-last-shown-version='99'
[org/gnome/mutter]
experimental-features=['scale-monitor-framebuffer','xwayland-native-scaling']
${GORCA_RIG_KEYFILE_EXTRA:-}
K
# Caller identities WITHOUT touching any service manager: four private copies of the python binary (distinct exe),
# all in the cgroup this script runs in. A has capture+pointer, B capture only, C is not listed, D capture+clipboard.
CGP="$(sed -n 's/^0:://p' /proc/self/cgroup)"
for r in a b c d; do cp /usr/bin/python3.13 "$W/py-$r"; done
EXTRA=""
if [ -n "${GORCA_RIG_EXTRA_EXE:-}" ]; then
  # An extra caller binary (for example the Rust pointer/clipboard client example), allowed as rs-a.
  cp "$GORCA_RIG_EXTRA_EXE" "$W/rs-a"
  EXTRA_CAPS="${GORCA_RIG_EXTRA_CAPS:-[\"capture\",\"pointer\"]}"
  EXTRA=",
 {\"exe\":\"$W/rs-a\",\"cgroup\":\"$CGP\",\"caps\":$EXTRA_CAPS}"
fi
cat > "$W/config/gorca/shell-helper.json" <<J
{"allowed":[
 {"exe":"$W/py-a","cgroup":"$CGP","caps":["capture","pointer"]},
 {"exe":"$W/py-b","cgroup":"$CGP"},
 {"exe":"$W/py-d","cgroup":"$CGP","caps":["capture","clipboard"]}$EXTRA
]}
J
chmod 600 "$W/config/gorca/shell-helper.json"
NO_X11="${GORCA_RIG_NO_X11---no-x11}"
echo $$ > "$W/rig.pgid"   # run via setsid: this pid is the process-group leader (kept across exec)
# exec: the private-session process keeps this script's PID and process group for teardown.
exec "$REPO/tools/private-session.sh" --no-display --quiet -- bash -c '
set -euo pipefail
W=$1; VM=$2; NO_X11=$3
export HOME="$W/home" XDG_CONFIG_HOME="$W/config" XDG_DATA_HOME="$W/data" \
       XDG_CACHE_HOME="$W/cache" XDG_STATE_HOME="$W/state" TMPDIR="$W/tmp" \
       GSETTINGS_BACKEND=keyfile XDG_SESSION_TYPE=wayland
unset DISPLAY
ps -o pgid= -p $$ | tr -d " " > "$W/wrapper.pgid"
WL="gorca-rig-$$-$RANDOM"
args=()
for m in $VM; do args+=(--virtual-monitor "$m"); done
gnome-shell --wayland --headless $NO_X11 --sm-disable "${args[@]}" \
  --wayland-display "$WL" >"$W/shell.log" 2>&1 &
SPID=$!
echo "$SPID" > "$W/shell.pid"
trap "kill -TERM $SPID 2>/dev/null; wait $SPID 2>/dev/null || true" TERM INT
for _ in $(seq 1 400); do
  [ -S "$XDG_RUNTIME_DIR/$WL" ] && break
  kill -0 "$SPID" 2>/dev/null || { echo "test-rig: gnome-shell exited early" >&2; exit 1; }
  sleep 0.05
done
[ -S "$XDG_RUNTIME_DIR/$WL" ] || { echo "test-rig: Wayland socket did not appear" >&2; exit 1; }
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
