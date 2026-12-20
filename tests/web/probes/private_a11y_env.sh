#!/bin/bash
# Source this file:  . tests/web/probes/private_a11y_env.sh up|down
#
# Starts ONE private, headless instance of tools/private-session.sh (own session bus, a11y bus,
# registryd, headless GNOME Shell on a unique Wayland display, private HOME/XDG/TMPDIR and private
# system bus) and exports its environment into the current shell. Nothing here touches the live
# session. Closing the hold pipe (down, or exiting the shell) tears the whole world down.
#
# Exports: DBUS_SESSION_BUS_ADDRESS, AT_SPI_BUS_ADDRESS, GORCA_A11Y_BUS_ADDRESS, A11Y_ADDR,
#   XDG_RUNTIME_DIR, HOME, TMPDIR, WAYLAND_DISPLAY (socket is $XDG_RUNTIME_DIR/$WAYLAND_DISPLAY),
#   GORCA_SHELL_PID, GORCA_SHELL_LOG, GORCA_HARNESS_DIR, plus the toolchain variables.
# State: PRIV_SESSION_PID, PRIV_SESSION_STATE (dir with env, log, fifo).
#
# `up` passes any extra arguments to tools/private-session.sh (e.g. --no-display).
_pae_here=$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)
_pae_script=$(cd "$_pae_here/../../.." && pwd)/tools/private-session.sh
# Keep state across re-sourcing (`up`, later `down` in the same shell).
: "${_pae_state:=}"
: "${_pae_fd:=}"
: "${PRIV_SESSION_PID:=}"
: "${PRIV_SESSION_STATE:=}"

private_a11y_env_up() {
  command -v "$_pae_script" >/dev/null 2>&1 || [ -x "$_pae_script" ] || { echo "private_a11y_env: missing $_pae_script" >&2; return 70; }
  _pae_state=$(mktemp -d "${TMPDIR:-/tmp}/gorca-pae.XXXXXX") || return 70
  PRIV_SESSION_STATE=$_pae_state
  mkfifo "$_pae_state/in" || { rm -rf "$_pae_state"; return 70; }
  "$_pae_script" --hold --quiet "$@" < "$_pae_state/in" > "$_pae_state/env" 2> "$_pae_state/log" &
  PRIV_SESSION_PID=$!
  exec {_pae_fd}> "$_pae_state/in" || { echo "private_a11y_env: cannot open hold pipe" >&2; return 70; }
  local i
  for i in $(seq 1 1600); do
    grep -qx READY "$_pae_state/env" 2>/dev/null && break
    if ! kill -0 "$PRIV_SESSION_PID" 2>/dev/null; then
      echo "private_a11y_env: private session failed to start:" >&2
      cat "$_pae_state/log" >&2
      private_a11y_env_down
      return 70
    fi
    sleep 0.05
  done
  if ! grep -qx READY "$_pae_state/env" 2>/dev/null; then
    echo "private_a11y_env: timeout waiting for READY (log: $_pae_state/log)" >&2
    private_a11y_env_down
    return 70
  fi
  local k v
  while IFS='=' read -r k v; do
    [ -n "$k" ] || continue
    [ "$k" = READY ] && continue
    export "$k=$v"
  done < "$_pae_state/env"
  export A11Y_ADDR=$AT_SPI_BUS_ADDRESS
  export PRIV_SESSION_PID PRIV_SESSION_STATE
  return 0
}

private_a11y_env_down() {
  if [ -n "${_pae_fd:-}" ]; then eval "exec ${_pae_fd}>&-" 2>/dev/null; _pae_fd=""; fi
  if [ -n "${PRIV_SESSION_PID:-}" ]; then wait "$PRIV_SESSION_PID" 2>/dev/null; PRIV_SESSION_PID=""; fi
  if [ -n "${_pae_state:-}" ] && [ -d "$_pae_state" ]; then rm -rf "$_pae_state"; fi
  _pae_state=""; PRIV_SESSION_STATE=""
  unset PRIV_SESSION_PID PRIV_SESSION_STATE _pae_fd _pae_state
  return 0
}

case "${1:-}" in
  up) shift; private_a11y_env_up "$@" ;;
  down) private_a11y_env_down ;;
  *) echo "usage: . private_a11y_env.sh up|down" >&2; return 2 2>/dev/null || exit 2 ;;
esac
