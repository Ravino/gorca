#!/usr/bin/env bash
# webbridge-sandbox.sh - run a browser/test command in a throwaway private X11 + D-Bus
# sandbox so it can never touch the owner's live display, Wayland session, D-Bus or home.
#
# Usage: tools/webbridge-sandbox.sh [--keep] [--verify-only] [--] <cmd> [args...]
#
# Guarantees:
#   * a fresh Xvfb on a random display :N (N in 200..899, never :0/:1, lock/socket free),
#     checked with xdpyinfo before the command starts; the only DISPLAY passed is :N;
#   * WAYLAND_DISPLAY is absent (env -i allowlist, never inherited);
#   * unique HOME/XDG_* / TMPDIR under /tmp/gorca-wb.XXXXXX, mode 700 runtime dir;
#   * private session and system dbus-daemon sockets under that runtime dir; the live
#     DBUS_SESSION_BUS_ADDRESS/XDG_RUNTIME_DIR/DISPLAY values are refused if they appear;
#   * the command runs in its own process group and every daemon is setsid'd; teardown
#     signals only recorded PIDs/PGIDs, then deletes the temp tree (unless --keep);
#   * extra variables pass only through GORCA_WB_PASSTHROUGH="A B".
#
# Preview/verification without a browser: tools/webbridge-sandbox.sh --verify-only -- bash -c 'echo $DISPLAY; xdpyinfo | head -3'
set -u

KEEP=0; VERIFY_ONLY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --keep) KEEP=1 ;;
    --verify-only) VERIFY_ONLY=1 ;;
    --) shift; break ;;
    -h|--help) sed -n '2,/^set -u$/p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 0 ;;
    -*) echo "webbridge-sandbox: unknown option $1" >&2; exit 64 ;;
    *) break ;;
  esac
  shift
done
[ $# -gt 0 ] || { echo "webbridge-sandbox: no command" >&2; exit 64; }

die() { echo "webbridge-sandbox: $*" >&2; exit 70; }

# Ambient live values (computed before we replace anything) used for explicit refusal checks.
LIVE_DISPLAY=${DISPLAY:-}
LIVE_WAYLAND=${WAYLAND_DISPLAY:-}
LIVE_XDG=${XDG_RUNTIME_DIR:-}
LIVE_DBUS=${DBUS_SESSION_BUS_ADDRESS:-}
LIVE_HOME=${HOME:-}

for bin in Xvfb xdpyinfo dbus-daemon; do
  command -v "$bin" >/dev/null 2>&1 || die "missing required binary: $bin"
done

# Validate passthrough names before using them.
PASSTHROUGH=${GORCA_WB_PASSTHROUGH:-}
PROTECTED="DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME HOME TMPDIR DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS DBUS_STARTER_BUS_TYPE XAUTHORITY"
for name in $PASSTHROUGH; do
  case "$name" in ''|*[!A-Za-z0-9_]*|[0-9]*) die "invalid GORCA_WB_PASSTHROUGH name: '$name'" ;; esac
  for p in $PROTECTED; do
    [ "$name" = "$p" ] && die "GORCA_WB_PASSTHROUGH may not override $p"
  done
done

TMP_BASE=${TMPDIR:-/tmp}
case "$TMP_BASE" in /run/user/*) TMP_BASE=/tmp ;; esac
ROOT=$(mktemp -d "$TMP_BASE/gorca-wb.XXXXXX") || die "mktemp failed"
RT="$ROOT/run"; mkdir -m 700 -p "$RT" "$ROOT/home" "$ROOT/cfg" "$ROOT/data" "$ROOT/cache" "$ROOT/state" "$ROOT/tmp" "$ROOT/log" || die "mkdir failed"
chmod 700 "$ROOT"
[ "$(stat -c %a "$RT")" = 700 ] || die "runtime dir is not mode 700"
case "$ROOT" in "$LIVE_XDG"|"$LIVE_XDG"/*) die "temp dir is inside live XDG_RUNTIME_DIR" ;; esac

Xvfb_pid=""; CTX_pid=""; Dbus_pid=""; Sys_pid=""; CHILD_pid=""
cleanup() {
  rc=$?
  trap - EXIT INT TERM
  # Kill only process groups we recorded (never by name/pattern).
  for pid in "$CHILD_pid" "$Xvfb_pid" "$Dbus_pid" "$Sys_pid"; do
    [ -n "$pid" ] || continue
    kill -TERM -- "-$pid" 2>/dev/null || true
  done
  for pid in "$CHILD_pid" "$Xvfb_pid" "$Dbus_pid" "$Sys_pid"; do
    [ -n "$pid" ] || continue
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      kill -0 -- "-$pid" 2>/dev/null || break
      sleep 0.1
    done
    kill -KILL -- "-$pid" 2>/dev/null || true
  done
  if [ "$KEEP" = 1 ]; then
    echo "webbridge-sandbox: kept $ROOT" >&2
  else
    rm -rf -- "$ROOT"
  fi
  exit "$rc"
}
trap cleanup EXIT INT TERM

# --- private D-Bus pair under $RT -------------------------------------------------------------
for kind in session system; do
  if [ "$kind" = session ]; then ADDR="unix:path=$RT/bus"; CONF="$ROOT/session.conf"; else ADDR="unix:path=$RT/system-bus"; CONF="$ROOT/system.conf"; fi
  cat > "$CONF" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>$kind</type>
  <listen>$ADDR</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
    <allow user="*"/>
  </policy>
  <limit name="reply_timeout">300000</limit>
</busconfig>
CONF
done
BASE_ENV=(PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin "HOME=$ROOT/home" "XDG_RUNTIME_DIR=$RT" "TMPDIR=$ROOT/tmp")
env -i "${BASE_ENV[@]}" setsid dbus-daemon --config-file="$ROOT/session.conf" --nofork >"$ROOT/log/session-bus.log" 2>&1 </dev/null &
Dbus_pid=$!
env -i "${BASE_ENV[@]}" setsid dbus-daemon --config-file="$ROOT/system.conf" --nofork >"$ROOT/log/system-bus.log" 2>&1 </dev/null &
Sys_pid=$!
for _ in $(seq 1 50); do [ -S "$RT/bus" ] && [ -S "$RT/system-bus" ] && break; sleep 0.1; done
[ -S "$RT/bus" ] && [ -S "$RT/system-bus" ] || die "private dbus-daemon did not start"
SESSION_ADDR="unix:path=$RT/bus"; SYSTEM_ADDR="unix:path=$RT/system-bus"
[ "$SESSION_ADDR" != "$LIVE_DBUS" ] || die "session bus equals the live one"

# --- fresh Xvfb on a random display :N (never :0/:1, never the live DISPLAY) ------------------
DISP_N=""
for _ in $(seq 1 60); do
  n=$((200 + (RANDOM % 700)))
  [ "$n" = 0 ] || [ "$n" = 1 ] && continue
  [ -e "/tmp/.X${n}-lock" ] || [ -e "/tmp/.X11-unix/X${n}" ] && continue
  case "$LIVE_DISPLAY" in ":$n"|":$n."*) continue ;; esac
  env -i "${BASE_ENV[@]}" setsid Xvfb ":$n" -screen 0 1920x1080x24 -nolisten tcp -dpi 96 >"$ROOT/log/xvfb.log" 2>&1 </dev/null &
  Xvfb_pid=$!
  ok=0
  for _ in $(seq 1 40); do
    if env -i "${BASE_ENV[@]}" DISPLAY=":$n" xdpyinfo >"$ROOT/log/xdpyinfo.txt" 2>/dev/null; then ok=1; break; fi
    kill -0 "$Xvfb_pid" 2>/dev/null || break
    sleep 0.1
  done
  if [ "$ok" = 1 ]; then DISP_N=$n; break; fi
  kill -TERM -- "-$Xvfb_pid" 2>/dev/null || true; wait "$Xvfb_pid" 2>/dev/null || true; Xvfb_pid=""
done
[ -n "$DISP_N" ] || die "could not start a private Xvfb display"
grep -q "dimensions: *1920x1080" "$ROOT/log/xdpyinfo.txt" || die "private Xvfb geometry check failed"
[ ":$DISP_N" != "$LIVE_DISPLAY" ] || die "display equals live DISPLAY"
[ -z "$LIVE_WAYLAND" ] || true   # WAYLAND_DISPLAY is simply not passed to the child

# --- construct the child environment with an explicit allowlist ------------------------------
ENV=(PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
     "HOME=$ROOT/home"
     "XDG_RUNTIME_DIR=$RT"
     "XDG_CONFIG_HOME=$ROOT/cfg"
     "XDG_DATA_HOME=$ROOT/data"
     "XDG_CACHE_HOME=$ROOT/cache"
     "XDG_STATE_HOME=$ROOT/state"
     "TMPDIR=$ROOT/tmp"
     "DBUS_SESSION_BUS_ADDRESS=$SESSION_ADDR"
     "DBUS_SYSTEM_BUS_ADDRESS=$SYSTEM_ADDR"
     "DISPLAY=:$DISP_N"
     "LANG=C.UTF-8"
     "LC_ALL=C.UTF-8"
     "XDG_SESSION_TYPE=x11"
     "GORCA_WEBBRIDGE_SANDBOX=1"
     "GORCA_WEBBRIDGE_SANDBOX_ROOT=$ROOT")
REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
[ -d "$REPO_ROOT/.toolchain/venv/bin" ] && ENV+=("PATH=$REPO_ROOT/.toolchain/venv/bin:${ENV[0]#PATH=}")
[ -d "$REPO_ROOT/.toolchain/venv" ] && ENV+=("VIRTUAL_ENV=$REPO_ROOT/.toolchain/venv")
for name in $PASSTHROUGH; do
  case "${!name+x}" in x) ENV+=("$name=${!name}") ;; esac
done
# Post-construction assertions: never let a live value slip in.
for kv in "${ENV[@]}"; do
  case "$kv" in
    DISPLAY=:0|DISPLAY=:1|DISPLAY=:0.*|DISPLAY=:1.*) die "refusing live display $kv" ;;
    WAYLAND_DISPLAY=*) die "refusing to pass WAYLAND_DISPLAY" ;;
    XDG_RUNTIME_DIR=/run/user/1000) die "refusing live runtime dir" ;;
  esac
done

echo "webbridge-sandbox: DISPLAY=:$DISP_N XDG_RUNTIME_DIR=$RT DBUS=$SESSION_ADDR" >&2
if [ "$VERIFY_ONLY" = 1 ]; then
  env -i "${ENV[@]}" "$@"
  exit $?
fi

# Run the child in its own process group; record its PID so teardown kills only it.
env -i "${ENV[@]}" setsid "$@" &
CHILD_pid=$!
wait "$CHILD_pid"; rc=$?
CHILD_pid=""
exit "$rc"
