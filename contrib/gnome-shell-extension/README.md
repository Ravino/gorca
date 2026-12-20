# gorca-helper@gorca

GNOME Shell 48 extension giving gorca in-memory screen crops, window geometry, pointer injection,
application activation and (v4) clipboard text access
(`docs/platform/org.gorca.ShellHelper.md`, report `docs/reports/2026-10-12-screen-capture-options.md`).

## Test without touching the real session (no logout)
    contrib/gnome-shell-extension/headless-shell.sh /tmp/gh /usr/bin/gjs-console=/user.slice/.../app.slice/X.service   # private session + headless shell, extension preloaded
    . /tmp/gh/env                  # BUS, A11Y, WL, RT, HOME, XDG_*, DBUS_*_BUS_ADDRESS, AT_SPI_BUS_ADDRESS
`headless-shell.sh` runs `tools/private-session.sh --no-display` (private session/system/a11y buses,
registryd, private HOME/XDG/TMPDIR, unique Wayland socket `gorca-hs-<pid>-<rand>`), never the host
buses or a fixed display. It writes `WORKDIR/env`, `WORKDIR/wrapper.pgid` (process group of the
private-session wrapper), `WORKDIR/shell.pid` and `WORKDIR/shell.log`. Run it under `setsid` in the
background; tear down by signalling only `WORKDIR/wrapper.pgid` (or `shell.pid`), never by name.
Set `GORCA_TRACE=1` for per-call timing in the shell log.

## Pointer and clipboard tests (helper v4, private shell)
    contrib/gnome-shell-extension/test-pointer.sh [WORKDIR] [--slow]    # starts test-rig.sh, runs testclients/test_pointer.py (caller A) and test_roles.py (callers B, C)
    contrib/gnome-shell-extension/test-clipboard.sh [WORKDIR]           # helper v4 clipboard: caller D (capture+clipboard), denial as B/C, locked, rate, owner signal, disable/enable
`test-rig.sh` also runs inside `tools/private-session.sh --no-display` (private buses, private HOME/XDG, unique Wayland socket) and writes `WORKDIR/env`, `WORKDIR/wrapper.pgid` and `WORKDIR/shell.pid`; it writes an allow-list for four private python binaries (`WORKDIR/py-a|b|c|d`, same cgroup as the rig, no systemd; D has `clipboard`). `run-as.sh WORKDIR a|b|c|d SCRIPT` sources `WORKDIR/env` and runs a script as one of them. `test-clipboard.sh` sets `GORCA_RIG_TEST_PROBE=1`, which copies and enables the test-only `test-probe@gorca` extension (direct `St.Clipboard` write and `Main.sessionMode.isLocked` toggle; never installed). Teardown: `tools/platform-probes/mouse-emulation/teardown.sh WORKDIR` (recorded PIDs and the wrapper process group only).
Spikes: `testclients/spike_*.py` (see ADR-0025 section 14).

## Install for the real session (this user only)
    contrib/gnome-shell-extension/dev.sh install      # copies to ~/.local/share/gnome-shell/extensions/
    # GNOME Shell scans extensions ONLY at startup: log out and in once.
    gsettings set org.gnome.shell disable-user-extensions false    # currently TRUE on this host
    contrib/gnome-shell-extension/dev.sh enable
    # then create /etc/gorca/shell-helper.json (root-owned, preferred) or ~/.config/gorca/shell-helper.json with exe AND full cgroup path, see the platform doc. Access test: test-access.sh
Remove: `dev.sh uninstall [--purge]`. Disable only: `dev.sh disable`.
Production install should use `GORCA_HELPER_DEV=0 dev.sh install` (no `.dev` marker, so no hot re-import).
