# mouse-emulation probes (2026-10-19)

PRIVATE headless shell only; report: `docs/reports/mouse-emulation-design.md`. Probe extension `ext/mouse-probe@gorca` exports
`org.gorca.MouseProbe` (virtual pointer, window frames, monitors). `rig.sh WORKDIR "1280x800 1200x900"` starts the shell
inside `tools/private-session.sh --no-display` (private session/system/a11y buses, registryd, private HOME/XDG, unique
Wayland socket; `GORCA_RIG_NO_X11=` enables XWayland) and writes `WORKDIR/env` (BUS, A11Y, WL, RT, HOME, XDG_*),
`WORKDIR/wrapper.pgid`, `WORKDIR/shell.pid` and `WORKDIR/shell.log`. `drive*.sh WORKDIR` source `WORKDIR/env` and run
clients (`client.py` click logger, `client_btn.py 3|4` button, `page.html` for browsers) and print results; `extents*.py`
dump AT-SPI extents (uses the private session's registryd; `drive*.sh` no longer starts one, `extents*.py` can take the
private a11y bus from `WORKDIR/env`); `apply_scale.py BUS 1 1.5` sets monitor 2 to 1.5; `ei_pointer.c` direct
RemoteDesktop + libei absolute pointer; `rd_probe.py` direct RD D-Bus calls; `lat.py` round trips.
Teardown: `teardown.sh WORKDIR` (re-execs with a clean environment, because the private-session sweep kills processes
whose initial environment names the session root; kills only recorded PIDs in `pids`/`*.pid` and the wrapper process
group in `wrapper.pgid`). Never kill by pattern.
