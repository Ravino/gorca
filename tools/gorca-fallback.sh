#!/usr/bin/env bash
# gorca crash-loop fallback (ADR-0013 section 2.6). Started only by OnFailure= of
# gorca.service after the start limit. Announces once and execs a screen reader WITHOUT
# --replace: Orca's --replace SIGKILLs every comm=orca process (ID-3), and with gorca dead a
# plain start succeeds because no `orca` process exists. If another Orca is already running it
# is left alone. Never kills or restarts gorca or any other process.
#
# GORCA_FALLBACK_READER: absolute path of the reader (private-session stub); default: `orca`
# from PATH. Missing reader: speak and exit 1.
set -u

say() {
    local text=$1
    if command -v spd-say >/dev/null 2>&1 && timeout 5 spd-say -w -- "$text" >/dev/null 2>&1; then
        return 0
    fi
    if command -v espeak-ng >/dev/null 2>&1; then
        timeout 5 espeak-ng -- "$text" >/dev/null 2>&1
    fi
}

notify() {
    if command -v notify-send >/dev/null 2>&1; then
        timeout 2 notify-send -a gorca -u critical -t 5000 gorca "$1" >/dev/null 2>&1
    fi
    return 0
}

# Read-only check for an already running Orca (never signals anything).
orca_running() {
    if command -v pgrep >/dev/null 2>&1; then
        pgrep -x orca >/dev/null 2>&1
        return $?
    fi
    local comm name
    for comm in /proc/[0-9]*/comm; do
        [ -r "$comm" ] || continue
        IFS= read -r name <"$comm" || continue
        [ "$name" = "orca" ] && return 0
    done
    return 1
}

reader="${GORCA_FALLBACK_READER:-}"
if [ -n "$reader" ]; then
    case "$reader" in
        /*) ;;
        *)
            echo "gorca-fallback: GORCA_FALLBACK_READER must be an absolute path" >&2
            say "gorca stopped after repeated crashes; no fallback screen reader is available"
            exit 1
            ;;
    esac
    if [ ! -x "$reader" ]; then
        say "gorca stopped after repeated crashes; no fallback screen reader is available"
        exit 1
    fi
else
    reader=$(command -v orca 2>/dev/null || true)
    if [ -z "$reader" ] || [ ! -x "$reader" ]; then
        say "gorca stopped after repeated crashes; no fallback screen reader is available"
        exit 1
    fi
fi

# Another Orca is already running: leave it alone (no fight over the monitor name).
if [ "$(basename -- "$reader")" = "orca" ] && orca_running; then
    exit 0
fi

notify "gorca stopped after repeated crashes; starting Orca"
say "gorca stopped after repeated crashes; starting Orca"
exec "$reader"
