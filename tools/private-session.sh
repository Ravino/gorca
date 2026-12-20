#!/usr/bin/env bash
# private-session.sh - run a command inside a fresh, isolated headless GNOME/Wayland + AT-SPI
# session that cannot reach the owner's live desktop, session bus or a11y bus.
#
# Usage:
#   tools/private-session.sh [options] [--] <cmd> [args...]
#   tools/private-session.sh --hold [options]
#
# The session (everything under one fresh /tmp/gorca-h.XXXXXX directory, removed on exit):
#   * private XDG_RUNTIME_DIR (= $ROOT/run, mode 700), HOME, XDG_{CONFIG,DATA,CACHE,STATE}_HOME,
#     TMPDIR (= $ROOT/tmp) and a fresh unique Wayland socket name;
#   * private session bus: dbus-daemon with a generated config (no service dirs, so nothing on
#     the host can be activated);
#   * private system bus: another empty dbus-daemon (headless gnome-shell needs a connectable
#     system bus; with this it never contacts the host's);
#   * private a11y bus: the real at-spi-bus-launcher started with ATSPI_DBUS_IMPLEMENTATION=dbus-daemon
#     (never dbus-broker/systemd --user), plus at-spi2-registryd;
#   * org.a11y.Status IsEnabled (+ ScreenReaderEnabled unless --no-screen-reader) set BEFORE any
#     application starts, as in production;
#   * a real headless GNOME Shell 48 on a private virtual monitor (--virtual-monitor), so GTK,
#     Firefox, Chromium, gnome-terminal etc. get a Wayland display; disabled with --no-display;
#   * <cmd> runs under `env -i` with an explicit allowlist (no inherited DISPLAY/WAYLAND_DISPLAY,
#     HOME, XDG_*, DBUS_*, AT_SPI_*). Extra variables pass only through GORCA_PASSTHROUGH="A B";
#     protected names and values naming the live buses/XDG are refused;
#   * every daemon runs in its own session (setsid); teardown signals only the recorded process
#     groups, then sweeps /proc for anything still mentioning the temp dir (by path under /proc,
#     never by process name/pattern);
#   * with --verify-live (default) the clients of the live session/a11y buses are snapshotted
#     read-only before and after; any new client whose process environment names this temp dir
#     fails the run (exit 71) -- proof no test process reached the live bus.
#
# Options:
#   --no-display         AT-SPI session only (no gnome-shell, no WAYLAND_DISPLAY; ~1.5 s startup)
#   --display            headless GNOME Shell on a virtual Wayland display (default)
#   --virtual-monitor WxH  shell virtual monitor size (default 1280x800)
#   --unsafe             pass --unsafe-mode to gnome-shell (needed by Shell Eval probes)
#   --no-notifications   do not start org.gnome.Shell.Notifications (gjs)
#   --no-screen-reader   set only org.a11y.Status.IsEnabled
#   --hold               print the command environment as KEY=VALUE lines, then READY, then keep
#                        the session alive until stdin reaches EOF (for Rust test helpers)
#   --keep               keep the temp dir after exit (also GORCA_PRIVATE_KEEP=1)
#   --quiet              do not print the environment block to stderr
#   --no-verify-live     skip the read-only live-bus snapshot/check
#   --rtkit              point GORCA_RTKIT_BUS_ADDRESS at the host *system* bus (B-5 topology
#                        tests only; off by default so the host is never contacted)
#   -h, --help
#
# Environment passed to <cmd> (also printed to stderr, or as KEY=VALUE before READY in --hold):
#   HOME, XDG_RUNTIME_DIR, XDG_CONFIG_HOME, XDG_DATA_HOME, XDG_CACHE_HOME, XDG_STATE_HOME, TMPDIR,
#   DBUS_SESSION_BUS_ADDRESS, DBUS_SYSTEM_BUS_ADDRESS, AT_SPI_BUS_ADDRESS (same as
#   GORCA_A11Y_BUS_ADDRESS), GORCA_HARNESS_DIR, GORCA_PRIVATE_SESSION=1,
#   ATSPI_DBUS_IMPLEMENTATION=dbus-daemon, GSETTINGS_BACKEND=memory,
#   plus (display mode) WAYLAND_DISPLAY, GORCA_SHELL_PID, GORCA_SHELL_LOG,
#   XDG_SESSION_TYPE=wayland, and DISPLAY is absent.
#   Toolchain vars (PATH, CARGO_HOME, RUSTUP_HOME, CARGO_TARGET_DIR, ..., GOROOT, GOPATH,
#   VIRTUAL_ENV, LD_LIBRARY_PATH) and GORCA_PASSTHROUGH names are copied when set.
#
# Exit status: <cmd>'s status, or 64 usage, 70 startup/isolation setup failure, 71 live-bus leak.
# See tools/private-session.md for the full contract and examples.
set -u

usage() { sed -n '2,/^set -u$/p' "$0" | sed '$d;s/^# \{0,1\}//'; }

HOLD=0; SCREEN_READER=${GORCA_PRIVATE_SCREEN_READER:-1}; KEEP=${GORCA_PRIVATE_KEEP:-0}
DISPLAY_MODE=1; HYPERVISOR_UNSAFE=0; NOTIFICATIONS=1; QUIET=0; VERIFY_LIVE=1; RTKIT=0
VMON=1280x800
while [ $# -gt 0 ]; do
  case "$1" in
    --hold) HOLD=1 ;;
    --no-display) DISPLAY_MODE=0 ;;
    --display) DISPLAY_MODE=1 ;;
    --virtual-monitor) shift; [ $# -gt 0 ] || { echo "private-session: --virtual-monitor needs WxH" >&2; exit 64; }; VMON=$1 ;;
    --virtual-monitor=*) VMON=${1#*=} ;;
    --unsafe) HYPERVISOR_UNSAFE=1 ;;
    --no-notifications) NOTIFICATIONS=0 ;;
    --no-screen-reader) SCREEN_READER=0 ;;
    --keep) KEEP=1 ;;
    --quiet) QUIET=1 ;;
    --no-verify-live) VERIFY_LIVE=0 ;;
    --verify-live) VERIFY_LIVE=1 ;;
    --rtkit) RTKIT=1 ;;
    -h|--help) usage; exit 0 ;;
    --) shift; break ;;
    -*) echo "private-session: unknown option $1" >&2; exit 64 ;;
    *) break ;;
  esac
  shift
done
if [ "$HOLD" = 0 ] && [ $# -eq 0 ]; then echo "private-session: no command (or --hold)" >&2; exit 64; fi

die() { echo "private-session: $*" >&2; exit 70; }

# --- snapshot the ambient (live) environment BEFORE anything is replaced -------------------------
LIVE_XDG=${XDG_RUNTIME_DIR:-}
LIVE_DBUS=${DBUS_SESSION_BUS_ADDRESS:-}
LIVE_A11Y=${AT_SPI_BUS_ADDRESS:-}
LIVE_WAYLAND=${WAYLAND_DISPLAY:-}
REAL_HOME=${HOME:-}

# Required binaries. Fail before creating anything.
for bin in dbus-daemon busctl /usr/libexec/at-spi-bus-launcher /usr/libexec/at-spi2-registryd; do
  command -v "$bin" >/dev/null 2>&1 || die "missing required binary: $bin"
done
[ "$DISPLAY_MODE" = 1 ] && { command -v gnome-shell >/dev/null 2>&1 || die "missing gnome-shell (use --no-display for AT-SPI only)"; }

# Validate GORCA_PASSTHROUGH before reading any of it.
PASSTHROUGH=${GORCA_PASSTHROUGH:-}
PROTECTED_VARS="DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS DBUS_STARTER_BUS_TYPE AT_SPI_BUS_ADDRESS GORCA_A11Y_BUS_ADDRESS XDG_RUNTIME_DIR WAYLAND_DISPLAY DISPLAY HOME XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME TMPDIR ATSPI_DBUS_IMPLEMENTATION GSETTINGS_BACKEND GORCA_HARNESS_DIR GORCA_PRIVATE_SESSION"
for name in $PASSTHROUGH; do
  case "$name" in
    ''|*[!A-Za-z0-9_]*|[0-9]*) die "invalid GORCA_PASSTHROUGH name: '$name'" ;;
  esac
  for p in $PROTECTED_VARS; do
    [ "$name" = "$p" ] && die "GORCA_PASSTHROUGH may not override $name (the session sets it)"
  done
done

# --- fresh temp root with a short path (AF_UNIX sun_path limit ~108 bytes) -----------------------
TMP_BASE=${TMPDIR:-/tmp}
if [ -n "$LIVE_XDG" ]; then
  case "$TMP_BASE" in
    "$LIVE_XDG"|"$LIVE_XDG"/*) die "TMPDIR=$TMP_BASE is inside the live XDG_RUNTIME_DIR; refusing" ;;
  esac
fi
ROOT=$(mktemp -d "$TMP_BASE/gorca-h.XXXXXX") || die "mktemp failed under $TMP_BASE"
ROOT_REAL=$(realpath -m "$ROOT") || die "cannot resolve $ROOT"
if [ -n "$LIVE_XDG" ]; then
  LIVE_XDG_REAL=$(realpath -m "$LIVE_XDG")
  case "$ROOT_REAL" in
    "$LIVE_XDG_REAL"|"$LIVE_XDG_REAL"/*) rm -rf "$ROOT"; die "temp dir $ROOT is inside the live XDG_RUNTIME_DIR; refusing" ;;
  esac
fi
RT="$ROOT/run"; HOME_DIR="$ROOT/home"
mkdir -m 700 "$RT" "$HOME_DIR" "$ROOT/cfg" "$ROOT/data" "$ROOT/cache" "$ROOT/state" "$ROOT/tmp" "$ROOT/log" || die "cannot create session dirs under $ROOT"
[ "$(stat -c %a "$RT" 2>/dev/null || echo 0)" = 700 ] || die "XDG_RUNTIME_DIR $RT is not mode 700"
[ ! -e "$RT/bus" ] || die "fresh runtime dir already has a bus socket: $RT"
SESSION_ADDR="unix:path=$RT/bus"
SYSTEM_ADDR="unix:path=$RT/system-bus"
A11Y_ADDR=""
SHELL_PID=""
SHELL_LOG="$ROOT/log/shell.log"
WL="gorca-wl-$$-$RANDOM"
PIDS=()        # setsid daemons; each PID is its own process-group leader
CMD_PID=""
CLEANED=0

# Reject any value that names the live buses, live runtime dir or live Wayland socket.
guard_value() { # guard_value <name> <value>
  local name=$1 val=$2
  [ -n "$val" ] || return 0
  if [ -n "$LIVE_DBUS" ] && [[ "$val" == *"$LIVE_DBUS"* ]]; then die "refusing: $name contains the live session bus address"; fi
  if [ -n "$LIVE_A11Y" ] && [[ "$val" == *"$LIVE_A11Y"* ]]; then die "refusing: $name contains the live a11y bus address"; fi
  if [ -n "$LIVE_XDG" ] && [[ "$val" == "$LIVE_XDG" || "$val" == "$LIVE_XDG"/* || "$val" == *":$LIVE_XDG"/* || "$val" == *"=$LIVE_XDG"/* ]]; then
    die "refusing: $name refers to the live XDG_RUNTIME_DIR ($LIVE_XDG)"
  fi
  if [ -n "$LIVE_WAYLAND" ] && [ -n "$LIVE_XDG" ] && [[ "$val" == "$LIVE_XDG"*"/$LIVE_WAYLAND"* ]]; then
    die "refusing: $name names the live Wayland display ($LIVE_WAYLAND)"
  fi
  return 0
}

# --- environment -------------------------------------------------------------------------------
# Copied from the caller only if set and safe (the caller usually sourced env.sh).
COPY_VARS="LANG LC_ALL TERM GORCA_E2E_EXPECT_TOPOLOGY CARGO_HOME RUSTUP_HOME CARGO_TARGET_DIR \
CARGO_BUILD_JOBS RUST_TEST_THREADS RUST_LOG RUST_BACKTRACE GOROOT GOPATH GOMODCACHE GOTOOLCHAIN \
VIRTUAL_ENV LD_LIBRARY_PATH"
BASE_ENVS=()
build_base_env() {
  local v val
  BASE_ENVS=(
    "HOME=$HOME_DIR"
    "XDG_RUNTIME_DIR=$RT"
    "XDG_CONFIG_HOME=$ROOT/cfg"
    "XDG_DATA_HOME=$ROOT/data"
    "XDG_CACHE_HOME=$ROOT/cache"
    "XDG_STATE_HOME=$ROOT/state"
    "TMPDIR=$ROOT/tmp"
    "DBUS_SESSION_BUS_ADDRESS=$SESSION_ADDR"
    "DBUS_SYSTEM_BUS_ADDRESS=$SYSTEM_ADDR"
    "ATSPI_DBUS_IMPLEMENTATION=dbus-daemon"
    "GSETTINGS_BACKEND=memory"
    "GORCA_HARNESS_DIR=$ROOT"
    "GORCA_PRIVATE_SESSION=1"
  )
  [ "$DISPLAY_MODE" = 1 ] && BASE_ENVS+=("XDG_SESSION_TYPE=wayland")
  # PATH: keep the caller's if set (it contains the project-local toolchain), else a minimal one.
  if [ -n "${PATH:-}" ]; then BASE_ENVS+=("PATH=$PATH"); else BASE_ENVS+=("PATH=/usr/local/bin:/usr/bin:/bin"); fi
  for v in $COPY_VARS; do
    if [ -n "${!v+x}" ]; then
      val=${!v}
      guard_value "$v" "$val"
      BASE_ENVS+=("$v=$val")
    fi
  done
  for v in $PASSTHROUGH; do
    if [ -n "${!v+x}" ]; then
      val=${!v}
      guard_value "$v" "$val"
      BASE_ENVS+=("$v=$val")
    fi
  done
  if [ "$RTKIT" = 1 ] && [ -S /run/dbus/system_bus_socket ]; then
    BASE_ENVS+=("GORCA_RTKIT_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket")
  fi
  local e
  for e in "${BASE_ENVS[@]}"; do
    guard_value "${e%%=*}" "${e#*=}"
  done
}
CMD_ENVS=()
build_cmd_env() {
  CMD_ENVS=("${BASE_ENVS[@]}"
    "AT_SPI_BUS_ADDRESS=$A11Y_ADDR"
    "GORCA_A11Y_BUS_ADDRESS=$A11Y_ADDR")
  if [ "$DISPLAY_MODE" = 1 ]; then
    CMD_ENVS+=("WAYLAND_DISPLAY=$WL" "GORCA_SHELL_PID=$SHELL_PID" "GORCA_SHELL_LOG=$SHELL_LOG")
  fi
}

print_env_kv() {
  local e
  for e in "${CMD_ENVS[@]}"; do printf '%s\n' "$e"; done
}

# --- live-bus snapshot (read-only) ---------------------------------------------------------------
BUSCTL_CLEAN=(env -i "PATH=/usr/local/bin:/usr/bin:/bin" HOME=/nonexistent XDG_RUNTIME_DIR=/nonexistent busctl)
snapshot_live() { # prints "bus pid name" lines for the live session + a11y buses
  local a pid name
  local addrs=()
  [ -n "$LIVE_XDG" ] && [ -S "$LIVE_XDG/bus" ] && addrs+=("session|unix:path=$LIVE_XDG/bus")
  if [ -n "$LIVE_A11Y" ]; then
    addrs+=("a11y|$LIVE_A11Y")
  elif [ -n "$LIVE_XDG" ] && [ -S "$LIVE_XDG/at-spi/bus" ]; then
    addrs+=("a11y|unix:path=$LIVE_XDG/at-spi/bus")
  fi
  for a in "${addrs[@]:-}"; do
    [ -n "$a" ] || continue
    local tag=${a%%|*} addr=${a#*|}
    while read -r _name pid _proc _rest; do
      [ -n "${pid:-}" ] || continue
      [ "$pid" = "-" ] && continue
      case "$_name" in NAME|org.freedesktop.DBus) continue ;; esac
      printf '%s %s %s\n' "$tag" "$pid" "$_proc"
    done < <("${BUSCTL_CLEAN[@]}" --address="$addr" --no-pager list 2>/dev/null | awk 'NR>1 && $3 != "busctl" {print $1, $2, $3}')
  done
}
LIVE_BEFORE=""
check_live_clients() { # check_live_clients <snapshot>: fail if a live-bus client belongs to $ROOT
  local tag pid proc envs cmdl leak=0
  while read -r tag pid proc; do
    [ -n "${pid:-}" ] || continue
    # Other users' processes (system services on the bus) are readable by their owner only and
    # cannot be ours; skip unreadable entries without noise.
    [ -r "/proc/$pid/environ" ] || continue
    envs=$({ tr '\0' '\n' < "/proc/$pid/environ"; } 2>/dev/null || true)
    cmdl=$({ tr '\0' ' ' < "/proc/$pid/cmdline"; } 2>/dev/null || true)
    if [[ "$envs" == *"$ROOT"* || "$cmdl" == *"$ROOT"* ]]; then
      echo "private-session: ISOLATION FAIL: live $tag bus client pid $pid ($proc) belongs to this session" >&2
      leak=1
    fi
  done <<< "$1"
  return $leak
}

# --- cleanup ------------------------------------------------------------------------------------
sweep_pids() { # pids (not ours) whose cmdline or environment mention $ROOT
  local out
  # The pattern comes on stdin (-f -), so grep's own argv does not contain $ROOT and it cannot
  # match itself while scanning /proc.
  out=$(grep -alF -f - /proc/[0-9]*/cmdline /proc/[0-9]*/environ 2>/dev/null <<<"$ROOT" |
        sed -n 's#^/proc/\([0-9]*\)/.*#\1#p' | sort -un | grep -vx "$$")
  [ -n "$out" ] && { echo $out; return 0; }
  return 1
}
cleanup() {
  [ "$CLEANED" = 1 ] && return 0
  CLEANED=1
  trap '' EXIT INT TERM HUP
  local p i left
  [ -n "$CMD_PID" ] && { kill -TERM "$CMD_PID" 2>/dev/null; }
  for p in "${PIDS[@]:-}"; do
    [ -n "$p" ] || continue
    kill -TERM -- "-$p" 2>/dev/null
    kill -TERM "$p" 2>/dev/null
  done
  for i in 1 2 3 4 5 6 7 8 9 10; do
    sweep_pids >/dev/null || break
    sleep 0.1
  done
  [ -n "$CMD_PID" ] && kill -KILL "$CMD_PID" 2>/dev/null
  for p in "${PIDS[@]:-}"; do
    [ -n "$p" ] || continue
    kill -KILL -- "-$p" 2>/dev/null
    kill -KILL "$p" 2>/dev/null
  done
  left=$(sweep_pids)
  [ -n "$left" ] && kill -KILL $left 2>/dev/null
  # one more short wait for the kernel to reap the killed processes
  for i in 1 2 3 4 5 6 7 8 9 10; do sweep_pids >/dev/null || break; sleep 0.05; done
  if [ -n "${GORCA_KEEP_LOGS:-}" ] && [ -d "$ROOT/log" ]; then
    mkdir -p "$GORCA_KEEP_LOGS" && cp -r "$ROOT/log/." "$GORCA_KEEP_LOGS/" 2>/dev/null
  fi
  if [ "$KEEP" = 1 ]; then
    echo "private-session: kept $ROOT" >&2
  else
    rm -rf "$ROOT"
  fi
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

wait_for() { # wait_for <what> <timeout_s> <cmd...>
  local what=$1 t=$2; shift 2
  local n=$((t * 50))
  while [ $n -gt 0 ]; do "$@" && return 0; sleep 0.02; n=$((n - 1)); done
  echo "private-session: timeout waiting for $what (logs in $ROOT/log)" >&2
  local f
  for f in "$ROOT"/log/*.log; do [ -f "$f" ] && { echo "--- $f" >&2; tail -n 20 "$f" >&2; }; done
  KEEP=1
  exit 70
}
wait_soft() { # wait_soft <timeout_s> <cmd...>; returns 1 on timeout without exiting
  local t=$1; shift
  local n=$((t * 50))
  while [ $n -gt 0 ]; do "$@" && return 0; sleep 0.02; n=$((n - 1)); done
  return 1
}
bus_has_name() { # bus_has_name <address> <name>
  "${BUSCTL_CLEAN[@]}" --address="$1" --no-pager list 2>/dev/null | awk '{print $1}' | grep -qxF -- "$2"
}
bus_has_pid() { # bus_has_pid <address> <pid>
  "${BUSCTL_CLEAN[@]}" --address="$1" --no-pager list 2>/dev/null | awk -v p="$2" '$2==p {f=1} END{exit !f}'
}

build_base_env
if [ "$VERIFY_LIVE" = 1 ]; then LIVE_BEFORE=$(snapshot_live); fi

# --- 1. private session bus ---------------------------------------------------------------------
cat > "$ROOT/session.conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>$SESSION_ADDR</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
  <limit name="reply_timeout">300000</limit>
</busconfig>
CONF
cat > "$ROOT/system.conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>$SYSTEM_ADDR</listen>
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
env -i "${BASE_ENVS[@]}" setsid dbus-daemon --config-file="$ROOT/session.conf" --nofork \
  >"$ROOT/log/session-bus.log" 2>&1 </dev/null &
PIDS+=("$!")
env -i "${BASE_ENVS[@]}" setsid dbus-daemon --config-file="$ROOT/system.conf" --nofork \
  >"$ROOT/log/system-bus.log" 2>&1 </dev/null &
PIDS+=("$!")
wait_for "private session bus" 5 test -S "$RT/bus"
wait_for "private system bus" 5 test -S "$RT/system-bus"
wait_for "session bus name" 5 bus_has_name "$SESSION_ADDR" org.freedesktop.DBus
[ "$SESSION_ADDR" != "$LIVE_DBUS" ] || die "session bus address equals the live one: $SESSION_ADDR"

# --- 2. private a11y bus via the real launcher --------------------------------------------------
env -i "${BASE_ENVS[@]}" setsid /usr/libexec/at-spi-bus-launcher --launch-immediately \
  >"$ROOT/log/at-spi-bus-launcher.log" 2>&1 </dev/null &
PIDS+=("$!")
wait_for "org.a11y.Bus" 10 bus_has_name "$SESSION_ADDR" org.a11y.Bus
A11Y_ADDR=$("${BUSCTL_CLEAN[@]}" --address="$SESSION_ADDR" --no-pager call org.a11y.Bus /org/a11y/bus \
  org.a11y.Bus GetAddress 2>/dev/null | sed -n 's/^s "\(.*\)"$/\1/p')
[ -n "$A11Y_ADDR" ] || die "org.a11y.Bus.GetAddress failed"
case "$A11Y_ADDR" in
  "unix:path=$RT/"*|*"/gorca-h."*) ;;
  *) die "a11y bus address escapes the private session: $A11Y_ADDR" ;;
esac
[ "$A11Y_ADDR" != "$LIVE_A11Y" ] || die "a11y bus address equals the live one: $A11Y_ADDR"
case "$A11Y_ADDR" in *"$ROOT"*) ;; *) die "a11y bus address does not live under $ROOT: $A11Y_ADDR" ;; esac

# --- 3. enable accessibility BEFORE anything registers ------------------------------------------
"${BUSCTL_CLEAN[@]}" --address="$SESSION_ADDR" set-property org.a11y.Bus /org/a11y/bus \
  org.a11y.Status IsEnabled b true >/dev/null || die "cannot set org.a11y.Status.IsEnabled"
if [ "$SCREEN_READER" = 1 ]; then
  "${BUSCTL_CLEAN[@]}" --address="$SESSION_ADDR" set-property org.a11y.Bus /org/a11y/bus \
    org.a11y.Status ScreenReaderEnabled b true >/dev/null || die "cannot set org.a11y.Status.ScreenReaderEnabled"
fi

# --- 4. registry daemon -------------------------------------------------------------------------
env -i "${BASE_ENVS[@]}" setsid /usr/libexec/at-spi2-registryd \
  >"$ROOT/log/at-spi2-registryd.log" 2>&1 </dev/null &
PIDS+=("$!")
wait_for "org.a11y.atspi.Registry" 10 bus_has_name "$A11Y_ADDR" org.a11y.atspi.Registry

# --- 5. headless GNOME Shell + Wayland display --------------------------------------------------
if [ "$DISPLAY_MODE" = 1 ]; then
  shell_args=(--headless --wayland --no-x11 --wayland-display="$WL" --virtual-monitor "$VMON")
  [ "$HYPERVISOR_UNSAFE" = 1 ] && shell_args+=(--unsafe-mode)
  env -i "${BASE_ENVS[@]}" setsid gnome-shell "${shell_args[@]}" \
    >"$SHELL_LOG" 2>&1 </dev/null &
  SHELL_PID=$!
  PIDS+=("$SHELL_PID")
  wait_for "private Wayland socket $WL" 20 test -S "$RT/$WL"
  wait_for "GNOME Shell started" 25 grep -q 'GNOME Shell started at' "$SHELL_LOG"
  kill -0 "$SHELL_PID" 2>/dev/null || die "gnome-shell died during startup (see $SHELL_LOG)"
  if ! wait_soft 20 bus_has_pid "$A11Y_ADDR" "$SHELL_PID"; then
    echo "private-session: WARNING gnome-shell (pid $SHELL_PID) is not registered on the a11y bus" >&2
  fi
  if [ "$NOTIFICATIONS" = 1 ] && [ -f /usr/share/gnome-shell/org.gnome.Shell.Notifications ]; then
    env -i "${BASE_ENVS[@]}" setsid gjs -m /usr/share/gnome-shell/org.gnome.Shell.Notifications \
      >"$ROOT/log/shell-notifications.log" 2>&1 </dev/null &
    PIDS+=("$!")
    if ! wait_soft 10 bus_has_name "$SESSION_ADDR" org.freedesktop.Notifications; then
      echo "private-session: WARNING org.freedesktop.Notifications did not appear" >&2
    fi
  fi
fi

build_cmd_env

# final guard: every exported value must be free of live endpoints, and XDG_RUNTIME_DIR must be ours
for e in "${CMD_ENVS[@]}"; do
  guard_value "${e%%=*}" "${e#*=}"
done
case "$RT" in "$ROOT"/*) ;; *) die "XDG_RUNTIME_DIR $RT is not under $ROOT" ;; esac
[ "$RT" != "$LIVE_XDG" ] || die "XDG_RUNTIME_DIR equals the live one: $RT"

if [ "$QUIET" = 0 ] && [ "$HOLD" = 0 ]; then
  {
    echo "== private session =="
    for v in GORCA_HARNESS_DIR DBUS_SESSION_BUS_ADDRESS DBUS_SYSTEM_BUS_ADDRESS AT_SPI_BUS_ADDRESS \
             GORCA_A11Y_BUS_ADDRESS XDG_RUNTIME_DIR HOME TMPDIR WAYLAND_DISPLAY GORCA_SHELL_PID GORCA_SHELL_LOG; do
      for e in "${CMD_ENVS[@]}"; do
        case "$e" in "$v="*) printf '%s\n' "$e" ;; esac
      done
    done
  } >&2
fi

if [ "$HOLD" = 1 ]; then
  print_env_kv
  echo READY
  cat > /dev/null
  exit 0
fi

# --- 6. run the command -------------------------------------------------------------------------
env -i "${CMD_ENVS[@]}" "$@" &
CMD_PID=$!
wait "$CMD_PID"; rc=$?
CMD_PID=""

# --- 7. verify no live-bus client came from this session, then tear down ------------------------
leak=0
if [ "$VERIFY_LIVE" = 1 ] && [ -n "$LIVE_BEFORE" ]; then
  # Snapshot before cleanup too: a leaked client that references $ROOT would otherwise be swept.
  check_live_clients "$(snapshot_live)" || leak=1
fi
cleanup
if [ "$VERIFY_LIVE" = 1 ] && [ -n "$LIVE_BEFORE" ]; then
  check_live_clients "$(snapshot_live)" || leak=1
  if [ -n "$(sweep_pids)" ]; then
    echo "private-session: ISOLATION FAIL: processes still mention $ROOT after teardown" >&2
    leak=1
  fi
fi
[ "$leak" = 0 ] || exit 71
exit "$rc"
