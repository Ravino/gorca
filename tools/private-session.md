# Isolated private session runner (`tools/private-session.sh`)

**Standard rule (2026-12-19):** every test, probe, benchmark or ad-hoc script that touches
D-Bus, AT-SPI, Wayland, a GTK/Electron/browser/terminal window, or a speech-server socket runs
inside `tools/private-session.sh` (or a wrapper built on it). Tests never inherit the owner's
`XDG_RUNTIME_DIR`, `HOME`, `DBUS_*`, `AT_SPI_*` or `WAYLAND_DISPLAY`, never open the live session
or a11y bus, and never start a window on the live compositor. The live session is read-only
observation only when the task explicitly allows it.

## Quick start

```sh
cd <repo>
. ./env.sh

# Full world: private session + system + a11y buses, registryd, headless GNOME Shell 48 on a
# unique Wayland display, private HOME/XDG/TMPDIR. (<cmd> runs under env -i.)
tools/private-session.sh -- /usr/bin/python3 tests/shell/probe_shell.py --out DIR
tools/private-session.sh -- bash                      # interactive shell inside the world

# AT-SPI only, no compositor (~0.8 s startup; matches tests/harness/run-isolated.sh):
tools/private-session.sh --no-display -- \
  /usr/bin/python3 -m unittest tests.harness.smoke.test_smoke.Form

# Shell worlds (original --unsafe-mode, --keep, --no-unsafe flags preserved):
tests/shell/run_shell.sh -- /usr/bin/python3 tests/shell/probe_shell.py --out DIR

# From a Rust test or any program: --hold prints KEY=VALUE lines then READY; closing stdin tears
# the session down. (tests/harness/run-isolated.sh has the same protocol, AT-SPI only.)
tools/private-session.sh --hold --no-display
```

`--help` prints the same option list as the header comment in the script.

## What the script builds

| Piece | How | Isolation guarantee |
|---|---|---|
| Temp root | `mktemp -d "${TMPDIR:-/tmp}/gorca-h.XXXXXX"`; `run/`, `home/`, `cfg/`, `data/`, `cache/`, `state/`, `tmp/`, `log/` | short path for `AF_UNIX` (`sun_path` limit ~108 bytes), removed on exit; the `/gorca-h.` component satisfies the guard in `gorca-testkit`, `gorca-bench`/`e2e`, `b1/b2` and `fake_mutter.py` |
| Session bus | `dbus-daemon` with a generated config (`$ROOT/session.conf`), no service dirs, socket `$ROOT/run/bus` | nothing on the host can be D-Bus-activated; nothing on the host can own a name here |
| System bus | second empty `dbus-daemon` (`$ROOT/system.conf`), socket `$ROOT/run/system-bus` | headless gnome-shell needs a connectable system bus; it connects here instead of `/run/dbus/system_bus_socket` |
| a11y bus | real `/usr/libexec/at-spi-bus-launcher --launch-immediately` with `ATSPI_DBUS_IMPLEMENTATION=dbus-daemon` | never `dbus-broker`/`systemd --user`; socket under `$ROOT/run/at-spi/`; address checked to live under `$ROOT` and differ from the live one |
| Registry | `/usr/libexec/at-spi2-registryd` (no `--use-gnome-session`) | AT-SPI apps register on the private a11y bus only |
| Enablement | `org.a11y.Status.IsEnabled=true` and `ScreenReaderEnabled=true` on the private bus, set **before** any app starts | GTK/Shell build trees only when enabled, same as production |
| Display (default) | `gnome-shell --headless --wayland --no-x11 --wayland-display=<unique> --virtual-monitor 1280x800` (+ `--unsafe-mode` with `--unsafe`) inside the same session | unique socket `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`; Shell registers on the private a11y bus; owns `org.freedesktop.a11y.Manager` and `org.gnome.Shell` |
| Notifications | `gjs -m /usr/share/gnome-shell/org.gnome.Shell.Notifications` (disable with `--no-notifications`) | `org.freedesktop.Notifications` exists as in production; no host activation |
| Command env | `env -i` with an explicit allowlist | no inherited `DISPLAY`, `WAYLAND_DISPLAY`, `HOME`, `XDG_*`, `DBUS_*`, `AT_SPI_*`; see below |
| Teardown | every daemon is started with `setsid`; PID = PGID; on EXIT/INT/TERM/HUP the recorded groups get SIGTERM, 1 s grace, SIGKILL; then `/proc/*/{cmdline,environ}` is swept for `$ROOT` | only recorded PIDs/process groups are signalled, never by name or pattern (the sweep matches the random temp path, not a name) |
| Live verification (`--verify-live`, default) | read-only `busctl --address=... list` of the live session and a11y buses before starting and after the command exits (and again after cleanup) | any live-bus client whose `/proc/<pid>/environ` or `cmdline` mentions `$ROOT` fails the run with exit 71; unrelated owner activity in parallel does not flake the check |

If any isolation check fails (temp dir under the live `XDG_RUNTIME_DIR`, a11y address escaping
`$ROOT`, `GORCA_PASSTHROUGH` trying to override a protected name or carrying a live bus
address/XDG path, session bus equal to the live one) the script exits 70 before running the
command. `--rtkit` is the only opt-in contact with the host (sets `GORCA_RTKIT_BUS_ADDRESS` to the
host system bus for B-5 topology tests); it is off by default.

## Environment passed to `<cmd>`

Set (also printed to stderr; with `--quiet` only in `--hold` mode):

```
HOME=$ROOT/home
XDG_RUNTIME_DIR=$ROOT/run            (mode 700, fresh per run)
XDG_CONFIG_HOME=$ROOT/cfg
XDG_DATA_HOME=$ROOT/data
XDG_CACHE_HOME=$ROOT/cache
XDG_STATE_HOME=$ROOT/state
TMPDIR=$ROOT/tmp
DBUS_SESSION_BUS_ADDRESS=unix:path=$ROOT/run/bus
DBUS_SYSTEM_BUS_ADDRESS=unix:path=$ROOT/run/system-bus
AT_SPI_BUS_ADDRESS=unix:path=$ROOT/run/at-spi/bus,guid=...   (same value as GORCA_A11Y_BUS_ADDRESS)
GORCA_A11Y_BUS_ADDRESS=...
GORCA_HARNESS_DIR=$ROOT
GORCA_PRIVATE_SESSION=1
ATSPI_DBUS_IMPLEMENTATION=dbus-daemon
GSETTINGS_BACKEND=memory
# display mode only:
WAYLAND_DISPLAY=<unique name>        (socket is $XDG_RUNTIME_DIR/$WAYLAND_DISPLAY)
XDG_SESSION_TYPE=wayland
GORCA_SHELL_PID=<pid>
GORCA_SHELL_LOG=$ROOT/log/shell.log
```

`DISPLAY` is never set. `DBUS_STARTER_BUS_TYPE` is never set.

Copied from the caller when set (and checked against live endpoints): `PATH`, `LANG`, `LC_ALL`,
`TERM`, `CARGO_HOME`, `RUSTUP_HOME`, `CARGO_TARGET_DIR`, `CARGO_BUILD_JOBS`, `RUST_TEST_THREADS`,
`RUST_LOG`, `RUST_BACKTRACE`, `GOROOT`, `GOPATH`, `GOMODCACHE`, `GOTOOLCHAIN`, `VIRTUAL_ENV`,
`LD_LIBRARY_PATH`, `GORCA_E2E_EXPECT_TOPOLOGY`. Anything else goes through
`GORCA_PASSTHROUGH="VAR1 VAR2"`; protected names (`DBUS_*`, `AT_SPI_BUS_ADDRESS`,
`GORCA_A11Y_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY`, `DISPLAY`, `HOME`, `XDG_*_HOME`,
`TMPDIR`, `ATSPI_DBUS_IMPLEMENTATION`, `GSETTINGS_BACKEND`, `GORCA_HARNESS_DIR`,
`GORCA_PRIVATE_SESSION`) are refused.

`--hold` prints only the command environment (`KEY=VALUE`, including the toolchain vars) and
`READY` on stdout; logs go to `$ROOT/log/`. The session ends when stdin reaches EOF.

## Building and running tests inside the session

Source `env.sh` first (project-local toolchain, low CPU/IO priority). Use a dedicated target dir
under `/tmp` so the shared checkout's `target/` and the root disk are never touched, and remove it
afterwards. Watch RAM (`free -g`, `/proc/pressure/memory`): a fresh test subset build needs
~2.4 GB in `/tmp`; use `CARGO_BUILD_JOBS=6` when available RAM is low.

```sh
. ./env.sh
TARGET=$(mktemp -d /tmp/gorca-target.XXXXXX)
SRC=$(mktemp -d /tmp/gorca-src.XXXXXX)           # optional clean snapshot (see note)
git archive HEAD | tar -x -C "$SRC" --exclude='bench/*' --exclude='.claude/*'
export CARGO_TARGET_DIR=$TARGET CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 RUST_TEST_THREADS=2
tools/private-session.sh --no-display -- bash -c "cd '$SRC' && cargo test -p gorca-connector-atspi --test harness_focus -- --test-threads=2 --nocapture"
rm -rf "$SRC" "$TARGET"
```

* The test binary runs inside the private session; tests that call `gorca_testkit::harness::Session::start`
  start a nested `run-isolated.sh --hold` inside it (works: the nested temp dir inherits
  `TMPDIR=$ROOT/tmp`, and `forbid_ambient_environment` forbids the outer session's buses too).
* For a display test, drop `--no-display`: `WAYLAND_DISPLAY` is set and a real GTK4 app appears on
  the private a11y bus under the private Shell (verified with `tests/harness/c1a_gtk4.py`).
* The shared worktree may contain another agent's uncommitted, non-compiling code (e.g. a
  half-edited `gorca-config`). Prefer a clean `git archive HEAD` snapshot for verification runs
  when the working tree does not build; never fix another agent's crate to make your test build.
* Never build or write into `<repo>/target` from an isolated test; never hard-code
  `<repo>/...` in test scripts (use `cd "$(dirname "$0")"`/repo root discovery) so worktrees
  and copies work.

## Reusing the session from shell scripts (`--hold`)

`tests/web/probes/private_a11y_env.sh` is the reference wrapper: `. up` starts a held session,
exports its environment (`DBUS_SESSION_BUS_ADDRESS`, `AT_SPI_BUS_ADDRESS`, `A11Y_ADDR`,
`XDG_RUNTIME_DIR`, `HOME`, `TMPDIR`, `WAYLAND_DISPLAY`, `GORCA_SHELL_PID`, `GORCA_SHELL_LOG`,
`GORCA_HARNESS_DIR`, `PRIV_SESSION_PID`), and `. down` closes the hold pipe (and waits), which
runs the runner's cleanup. Exiting the shell also closes the pipe via the kernel, so the runner
tears itself down. Do not `kill` children by name; record PIDs or start them with
`setsid ... &` and kill `-$PID` (the process group) plus `wait`, and let the session sweep catch
stragglers (`$ROOT` appears in their environment). Existing wrappers migrated to this pattern:
`tests/shell/run_shell.sh`, `tests/term/run_real_vte.sh`, `tests/edit/run_edit.sh`,
`tests/web/m7/run_m7.sh`, `tests/web/m8/run_m8.sh`, `tests/web/chr0/signal_cmp/run.sh`,
`tests/web/b6/run_b6.sh`, `tests/web/probes/run_{firefox,chrome}_atspi.sh`,
`tests/web/spa/run_characterize.sh`, `tests/web/clickables/run.sh`.

## Relationship to `tests/harness/run-isolated.sh`

`run-isolated.sh` remains the fast AT-SPI-only harness used directly by `run-smoke.sh` and the
existing rigs; its contract is unchanged (no `WAYLAND_DISPLAY`, `DBUS_SYSTEM_BUS_ADDRESS` points to
a nonexistent socket, optional host-system-bus rtkit trampoline via `GORCA_HARNESS_RTKIT`).
`tools/private-session.sh` is the superset for all new work and for anything that needs a display:
same `/tmp/gorca-h.*` root, same `env -i` allowlist spirit, same setsid teardown, plus private
system bus, headless Shell, `TMPDIR`, fail-closed guards and the live-bus leak check. Do not run
`tests/harness/fake_mutter.py` in a display-mode session: the real Shell owns
`org.freedesktop.a11y.Manager` on the session bus; emulated-Mutter tests use `--no-display`.

## Limits and gotchas

* SIGKILL of `private-session.sh` itself cannot run the trap; daemons keep `$ROOT` in their
  command line or environment. Find and kill only the PIDs you started:
  `grep -alF <root> /proc/[0-9]*/cmdline /proc/[0-9]*/environ`.
* No X11 server is started (`DISPLAY` is unset). GTK3/4, Firefox, Chromium and VTE use Wayland.
  For X11-only clients use `Xvfb` separately and point `DISPLAY` at it via `GORCA_PASSTHROUGH`
  (do not pass the live `DISPLAY`).
* `--verify-live` reads the live session/a11y buses with `busctl list` (no monitor, no writes).
  It fails only on clients attributable to this session; it does not and cannot freeze unrelated
  owner activity.
* The headless Shell logs warnings about missing host services (login1, PolicyKit, volume
  monitors); they are expected with a private system bus and do not affect a11y trees.
* dbus-daemon buffering semantics (dbus-broker F-3) are not covered; same limitation as
  `run-isolated.sh`.
