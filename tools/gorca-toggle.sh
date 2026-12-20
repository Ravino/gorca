#!/usr/bin/env bash
# Toggle the gorca user service. Bound to Super+Alt+G by tools/install-dev.sh.
# Feedback is spoken without depending on gorca itself (espeak-ng first, then spd-say).
# ADR-0013 section 2.6: if the crash-loop fallback unit is active, stop that unit (ours only,
# never Orca by name), clear the start-limit state and start gorca; if gorca is active, stop it;
# otherwise clear the start-limit state and start gorca. Safe mode stays sticky until cleared.
# Clearing the start-limit state is best-effort: reset-failed fails with "Unit not loaded" when
# the unit has no state, which must never prevent the start attempt.
set -u

lock="${XDG_RUNTIME_DIR:-/tmp}/gorca-toggle.lock"
exec 9>"$lock" || exit 1
# A second press while the first is still running is dropped, not queued,
# so a double press cannot start and immediately stop the service.
flock -n 9 || exit 0

say() {
    local text=$1
    # espeak-ng speaks directly and is independent of speech-dispatcher/gorca. spd-say -w can
    # return success while speech-dispatcher 0.12 plays nothing, so it is only the fallback.
    if command -v espeak-ng >/dev/null 2>&1 && timeout 5 espeak-ng -- "$text" >/dev/null 2>&1; then
        return 0
    fi
    if command -v spd-say >/dev/null 2>&1; then
        timeout 5 spd-say -w -- "$text" >/dev/null 2>&1
    fi
}

notify() {
    command -v notify-send >/dev/null 2>&1 && notify-send -a gorca -t 2000 gorca "$1" >/dev/null 2>&1
    return 0
}

if systemctl --user is-active --quiet gorca-fallback.service; then
    # User intent: return to gorca. Stop our fallback unit only; Orca started outside it is
    # never touched.
    if systemctl --user stop gorca-fallback.service; then
        systemctl --user reset-failed gorca.service >/dev/null 2>&1 || true
        if systemctl --user start gorca.service; then
            notify "gorca on"; say "gorca on"
            exit 0
        fi
    fi
    notify "gorca failed to start"; say "gorca start failed"; exit 1
elif systemctl --user is-active --quiet gorca.service; then
    if systemctl --user stop gorca.service; then
        notify "gorca off"; say "gorca off"
    else
        notify "gorca failed to stop"; say "gorca stop failed"; exit 1
    fi
else
    systemctl --user reset-failed gorca.service >/dev/null 2>&1 || true
    if systemctl --user start gorca.service; then
        notify "gorca on"; say "gorca on"
    else
        notify "gorca failed to start"; say "gorca start failed"; exit 1
    fi
fi
