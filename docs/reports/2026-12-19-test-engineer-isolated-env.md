# Isolated headless test environment (owner requirement, 2026-12-19)

Owner requirement: all tests and probes must run on a virtual display and a separate D-Bus bus
(private headless session with its own Wayland display, `XDG_RUNTIME_DIR`, session bus, a11y bus),
completely isolated from the working desktop, and this must be the standard for future tests.

## 1. Audit of the existing tooling

| Path | What it did | Gap that leaked / could disturb the live session |
|---|---|---|
| `tests/harness/run-isolated.sh` | private session bus (`dbus-daemon`, no service dirs), a11y bus via real `at-spi-bus-launcher` with `ATSPI_DBUS_IMPLEMENTATION=dbus-daemon`, `at-spi2-registryd`, `env -i` allowlist, setsid groups + `/proc` sweep, `/tmp/gorca-h.XXXXXX` | no display at all (`DISPLAY`/`WAYLAND_DISPLAY` never set); `DBUS_SYSTEM_BUS_ADDRESS` points at a nonexistent socket; `GORCA_HARNESS_RTKIT=1` (default) points the reader's rtkit client at the **host system bus**; no live-bus leak check inside the runner (`run-smoke.sh` does one around it) |
| `tests/harness/run-smoke.sh`, `tests/harness/smoke/test_smoke.py` | snapshots live session/a11y clients before/after; asserts run-isolated's exact env | only guards its own invocation; `Isolation.test_environment_is_private` assumed no private system bus and no `WAYLAND_DISPLAY` |
| `tests/shell/run_shell.sh` | started a headless gnome-shell inside run-isolated | passed **host system bus** (`DBUS_SYSTEM_BUS_ADDRESS=/run/dbus/system_bus_socket`) to Shell |
| `tests/term/run_real_vte.sh`, `tests/edit/run_edit.sh`, `tests/web/m7/run_m7.sh`, `tests/web/m8/run_m8.sh`, `tests/web/chr0/signal_cmp/run.sh` | duplicated "compositor world": own `dbus-daemon` + headless gnome-shell on `/tmp/gorca-<x>.XXXXXX`, then run-isolated as AT-SPI world | gnome-shell inherited live `HOME`, `XDG_CONFIG_HOME`/`DATA`/`CACHE`, and the live host system bus; `sleep 3` readiness; duplicate setup code; compositor dirs outside `/gorca-h.` convention |
| `tests/web/probes/private_a11y_env.sh` | sourced `up`/`down` helper | **fixed shared** `/tmp/xg` (concurrent runs collide); `at-spi2-registryd --use-gnome-session`; no `ATSPI_DBUS_IMPLEMENTATION` (picks dbus-broker/systemd `--user`); no trap; `down` killed only 3 PIDs (leaked bus/daemons); no display |
| `tests/web/probes/run_firefox_atspi.sh` | "private" bus, but ran **headed Firefox on the owner's live Wayland socket** (`$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`); read live a11y bus for active app; killed via `ps \\| grep -F "$PROF" \\| xargs kill` | direct live-desktop window/focus theft; live-bus observation; kill by matched process lines; fixed `/tmp` profile |
| `tests/web/probes/run_chrome_atspi.sh` | private_a11y_env + headless Chrome | fixed `/tmp` profile; default Chrome under real `$HOME`; same `ps\\|grep\\|xargs kill`; no trap |
| `tests/web/spa/run_characterize.sh` | private_a11y_env + own headless shell on fixed socket `gorca-wl`, inherited ambient env, read live bus via `active_app.py`, `ps \\| grep -E 'gorca-(cdp\\|ff)-' \\| xargs kill`, detached node server | fixed socket collision; inherited HOME/XDG/system bus; kill by process-name pattern; live-bus calls; no trap |
| `tests/web/clickables/run.sh` | same pattern with fixed `clk-wl` | fixed socket collision; inherited env; pattern kill; no trap |
| `tests/web/b6/run_b6.sh` | private bus via `at-spi-bus-launcher` without implementation override, registryd `--use-gnome-session`, fixed `/tmp/b6-$$`, own shell with inherited env | dbus-broker/systemd risk; inherited HOME/XDG/system bus; hard-coded temp base |
| `tests/web/telegram/run.sh` | uses run_shell; default `GORCA_BIN=<repo>/target/release/gorca` | hard-coded main-checkout target (breaks worktrees; writes/reads shared target) |
| `tests/web/chr0/signal_cmp/driver.py`, `matrix.sh`, `README.md` | private two worlds | default `SC_GORCA_BIN=<repo>/target/release/gorca`; ambient env for the shell (fixed with run.sh) |
| `tests/web/chr0/electron_ab.sh` | e2e wrapper | hard-coded session scratchpad path `/tmp/<session>/scratchpad` |
| `tests/web/spa/driver/characterize.py` | driver | `STATIC_DIR` default `/tmp/static` (retained; not live XDG, but a stale absolute path) |
| `tools/platform-probes/*`, `contrib/gnome-shell-extension/headless-shell.sh`, `test-rig.sh` | platform probes | headless shell gets `DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket` (host system bus) or `dbus-run-session` without an a11y bus; fixed socket `gorca-test-0`; reported, not edited (outside assigned ownership) |
| `crates/gorca-bench*`, `crates/gorca-testkit` | harness code | `Session::start` hard-codes `tests/harness/run-isolated.sh`; e2e/runner requires bus paths to contain `/gorca-h.` (our runner satisfies the guard); e2e m4b spawns its own `gnome-shell`; reported, not edited |
| `.claude/skills/live-test/SKILL.md` | procedure | documents only `run-isolated.sh` (AT-SPI only); draft update below (not edited) |

## 2. New runner: `tools/private-session.sh`

One self-contained Bash runner (documented in `tools/private-session.md`):

* fresh `mktemp -d "${TMPDIR:-/tmp}/gorca-h.XXXXXX"` root (short path + `/gorca-h.` so existing
  `gorca-testkit`/`gorca-bench*`/`fake_mutter.py` guards accept it), private `run/` (700),
  `home/`, `cfg/`, `data/`, `cache/`, `state/`, `tmp/`, `log/`;
* private session bus (`dbus-daemon`, generated config, no service dirs);
* private **system** bus (second empty `dbus-daemon`) so headless gnome-shell never contacts the
  host system bus (verified: Shell starts and registers without login1/PolicyKit);
* private a11y bus via real `/usr/libexec/at-spi-bus-launcher --launch-immediately` with
  `ATSPI_DBUS_IMPLEMENTATION=dbus-daemon`, plus `/usr/libexec/at-spi2-registryd`;
  `org.a11y.Status.IsEnabled` (+ `ScreenReaderEnabled`) set before any app;
* default display mode: real headless GNOME Shell 48 (`--headless --wayland --no-x11
  --wayland-display=<unique> --virtual-monitor 1280x800`, optional `--unsafe`), plus
  `org.gnome.Shell.Notifications`; `--no-display` gives an AT-SPI-only session (~0.8 s);
* command under `env -i` with explicit allowlist; `GORCA_PASSTHROUGH` validated (protected names
  and values naming the live buses/XDG/Wayland socket are refused); `DISPLAY` never set;
* teardown: recorded setsid groups only (TERM, 1 s, KILL), then `/proc` sweep for the random
  temp path (grep pattern on stdin so it cannot match itself); `--keep`, `GORCA_KEEP_LOGS`;
* `--verify-live` (default): read-only `busctl list` snapshots of live session/a11y clients
  before, after command exit and after cleanup; any live-bus client whose `/proc/<pid>/environ`
  or `cmdline` mentions `$ROOT` fails with exit 71 (parallel owner activity does not flake);
* `--hold` prints `KEY=VALUE` + `READY`, tears down on stdin EOF (same protocol as
  `run-isolated.sh --hold`).

Also added `tests/web/probes/private_a11y_env.sh` as a held-wrapper library (`. up` / `. down`)
that scripts use to run browsers/tools inside the private display + buses.

## 3. Verification (evidence)

All commands run from `<repo>`; nothing signaled/killed by name; only recorded PIDs/groups
and `/tmp` dirs created by these runs were removed.

1. **Runner start-up and env** (live `XDG_RUNTIME_DIR=/run/user/1000`,
   live session bus `unix:path=/run/user/1000/bus`):
   * `tools/private-session.sh --no-display -- python3 -c ...` -> 0.79 s total, exit 0,
     `HOME/XDG_RUNTIME_DIR/DBUS_*/AT_SPI_*/TMPDIR` all under `/tmp/gorca-h.*`, `DISPLAY=None`,
     `WAYLAND_DISPLAY=None`.
   * `tools/private-session.sh -- bash -c ...` (display mode) -> 3.45 s total, exit 0,
     `WAYLAND_DISPLAY=gorca-wl-<pid>-<n>`, socket present, `gnome-shell` (PID `$GORCA_SHELL_PID`)
     on the private a11y bus next to `org.a11y.atspi.Registry`.
   * `tools/private-session.sh --hold --no-display --quiet` -> 0.18 s to `READY`.
   * Guards: `GORCA_PASSTHROUGH=DBUS_SESSION_BUS_ADDRESS` -> exit 70 ("may not override");
     `GORCA_PASSTHROUGH=FOO FOO=$DBUS_SESSION_BUS_ADDRESS` -> exit 70 ("contains the live
     session bus address").
2. **Fake AT-SPI app in the private session**:
   `tools/private-session.sh --quiet --no-display -- /usr/bin/python3 -W ignore::ResourceWarning
   -m unittest -v tests.harness.smoke.test_smoke.Form tests.harness.smoke.test_smoke.Isolation`
   -> 5 tests, OK (0.45 s; `Form` spawns `tests/harness/fakeapp.py` and queries it over the
   private a11y bus with dbus-python). `run-isolated.sh` still passes its 3 Isolation tests.
3. **Real GTK4 window on the private display**:
   `tools/private-session.sh -- bash -c '/usr/bin/python3 tests/harness/c1a_gtk4.py & ...'`
   with pyatspi -> `apps: [('gnome-shell','application'), ('ibus-extension-gtk3','application'),
   ('c1a-gtk4','application')]`, exit 0 (5.9 s total).
4. **gorca Rust test subset against fake AT-SPI apps, built from clean `HEAD` inside the
   session**: the shared worktree had another agent's uncommitted `gorca-config` WIP that does
   not compile (`crates/gorca-config/src/profiles/edit.rs` type errors, 7 errors), so the run
   used a clean `git archive HEAD` snapshot in `/tmp/gorca-src.*` (66 MB) and a dedicated
   `CARGO_TARGET_DIR=/tmp/gorca-target.*` (2.4 GB), both removed afterwards:
   ```
   tools/private-session.sh --no-display -- bash -c \
     "cd '$SRC' && cargo test -p gorca-connector-atspi --test harness_focus -- --test-threads=2 --nocapture"
   ```
   Result: build 32.83 s, tests 12.25 s (total 46 s), **4 passed; 0 failed**:
   `tabbing_through_a_form_is_heard`, `a_hung_app_does_not_stop_the_reader`,
   `an_app_that_quits_is_retired_and_a_new_one_is_heard`,
   `losing_the_buses_does_not_make_the_connector_spin`. Each test starts its own fake AT-SPI
   app via `gorca_testkit::harness` (nested `run-isolated.sh --hold` under the session `TMPDIR`)
   and runs the real AT-SPI connector + core + recording speech sink.
5. **Live session untouched** (read-only `/proc` + bus snapshots):
   * live gorca PIDs before and after: `3363850 /usr/local/bin/gorca --identity-helper` and
     `3363859 /usr/local/bin/gorca --speech=auto --impersonate-orca` — `diff` empty
     ("live gorca PIDs unchanged");
   * runner `--verify-live` passed on every run (no live session/a11y bus client referenced
     the session temp dir; exit 0);
   * new live-`XDG_RUNTIME_DIR=/run/user/1000` processes observed during the 46 s run belonged
     to another agent's `/www/voicego` `make race` tests and the owner's Firefox content
     process; none referenced our source/target/session dirs (the only `/proc/*/environ` hit
     for our target path was the test shell itself, which exported `CARGO_TARGET_DIR`);
   * after all runs: no `/tmp/gorca-h.*` left by us (only pre-existing `/tmp/gorca-h.UZTgU3`
     from 01:07, not ours), no `/tmp/gorca-pae.*`, no matching processes.
6. **Migrated wrappers smoke**: `tests/shell/run_shell.sh -- ...` (3.7 s; private env, Shell
   PID alive, `GORCA_M7_CBUS` set); `run_m7.sh --probe true` (2.8 s), `run_m8.sh --probe true`
   (3.8 s), `run_real_vte.sh true` (2.9 s), `run_edit.sh true` (3.0 s) — all exit 0, private
   compositor paths under `/tmp/gorca-h.*`, no leftovers.

## 4. Files changed / added

Added:
* `tools/private-session.sh` — the runner (executable)
* `tools/private-session.md` — persistent usage/isolation contract
* `docs/reports/2026-12-19-test-engineer-isolated-env.md` — this report

Changed (scripts owned by test-engineer):
* `tests/web/probes/private_a11y_env.sh` — rewritten over `tools/private-session.sh --hold`;
  unique root, private system bus/display, `dbus-daemon` a11y launcher, cleanup on `down`/exit
* `tests/web/probes/run_firefox_atspi.sh`, `run_chrome_atspi.sh` — private headless display,
  unique profiles in private `TMPDIR`, setsid group + recorded-PID cleanup, no live Wayland/bus
  use, no `ps|grep|xargs kill`
* `tests/web/spa/run_characterize.sh`, `tests/web/clickables/run.sh` — private display only,
  unique profiles/socket, recorded node-server PID, trap cleanup, no live-bus `active_app` calls
* `tests/web/b6/run_b6.sh` — now runs `b6` directly under `tools/private-session.sh`
* `tests/shell/run_shell.sh` — now maps to `tools/private-session.sh` (`--unsafe-mode` default,
  `GORCA_M7_CBUS` alias, `--no-unsafe`, `--keep` preserved)
* `tests/term/run_real_vte.sh`, `tests/edit/run_edit.sh`, `tests/web/m7/run_m7.sh`,
  `tests/web/m8/run_m8.sh`, `tests/web/chr0/signal_cmp/run.sh` — compositor world now uses
  `private_a11y_env.sh` (isolated bus, a11y, system bus, display, HOME/XDG/TMPDIR) instead of
  their duplicated shell blocks; AT-SPI world remains run-isolated; recorded cleanup preserved
* `tests/web/telegram/run.sh`, `tests/web/chr0/signal_cmp/driver.py`, `matrix.sh`,
  `README.md` — default gorca binary uses repo root instead of `<repo>/target/...`
* `tests/web/chr0/electron_ab.sh` — server logs under `${TMPDIR:-/tmp}`
* `tests/harness/smoke/test_smoke.py` — Isolation check accepts a private system bus and a
  private `WAYLAND_DISPLAY` socket under the session dir (still rejects `DISPLAY`)
* READMEs: `tests/harness/README.md`, `tests/web/probes/README.md`, `tests/web/spa/README.md`

## 5. Remaining / reported to orchestrator (not edited)

* **`gorca-testkit` (`crates/gorca-testkit/src/harness.rs`)**: `Session::start` still spawns
  `tests/harness/run-isolated.sh` directly. It works nested under the new runner and its
  `/gorca-h.` guard passes, but to make display tests use the standard runner it should either
  honor an outer `GORCA_PRIVATE_SESSION=1`/bus env or start `tools/private-session.sh --hold`
  (optionally `--display`). Same for `crates/gorca-bench/src/e2e/runner.rs` (message text says
  `run-isolated.sh`, but it only checks `/gorca-h.` so the new runner already works) and
  `crates/gorca-bench/src/e2e/m4b.rs` (spawns `gnome-shell` itself; should receive the private
  display or start through the runner). These crates were being edited concurrently; not touched.
* **`crates/gorca-bench*`**: `e2e`/`b1`/`b2` already accept our `/gorca-h.` temp roots; only
  their documentation/error strings mention `run-isolated.sh`.
* **`contrib/gnome-shell-extension/headless-shell.sh`**, `test-rig.sh`,
  `tools/platform-probes/mouse-emulation/rig.sh` and `stuck-modifier/fresh.sh`: still connect the
  headless Shell to the **host system bus** (`/run/dbus/system_bus_socket`), use `dbus-run-session`
  without a private a11y bus, fixed socket `gorca-test-0`, or `pgrep -P ... -f`. Reported for the
  owning agents to migrate to `tools/private-session.sh` (or `--no-display` + private shell).
* **`tests/web/spa/driver/characterize.py`**: `STATIC_DIR` default `/tmp/static`
  (stale absolute path, not live XDG); owners may want `${TMPDIR:-/tmp}` or an env override.
* **Worktree compile state**: `crates/gorca-config` uncommitted WIP currently fails to compile;
  the verification used a clean `git archive HEAD` snapshot. Not modified.

## 6. Draft update for `.claude/skills/live-test/SKILL.md` (not edited)

Suggested replacement for the "Preferred: private headless session" section:

> ## Preferred: private headless session
>
> Use `tools/private-session.sh` (documented in `tools/private-session.md`) for every test,
> probe or benchmark that needs D-Bus, AT-SPI, a Wayland display, GTK/browsers/terminal, or a
> speech socket. It creates one fresh `/tmp/gorca-h.XXXXXX` root with its own session bus,
> private system bus, a11y bus (`at-spi-bus-launcher` with `dbus-daemon` + registryd,
> `IsEnabled`/`ScreenReaderEnabled`), private `HOME`/`XDG_*`/`TMPDIR`, and (default) a headless
> GNOME Shell 48 on a unique Wayland socket, under `env -i` with a live-endpoint refusal and a
> read-only live-bus leak check. Nothing from the live session is inherited.
>
> ```sh
> cd <repo>
> . ./env.sh
> tools/private-session.sh -- /usr/bin/python3 tests/shell/probe_shell.py --out DIR
> tools/private-session.sh --no-display -- /usr/bin/python3 -m unittest tests.harness.smoke.test_smoke.Form
> tools/private-session.sh --hold --no-display     # KEY=VALUE + READY; close stdin to tear down
> tools/private-session.sh -- bash                 # interactive shell inside the session
> tests/shell/run_shell.sh -- ...                  # display + Shell alias; same private world
> ```
>
> `--help` lists options (`--no-display`, `--display`, `--virtual-monitor WxH`, `--unsafe`,
> `--no-screen-reader`, `--keep`, `--no-verify-live`, `--rtkit`, `--quiet`). Build/test inside
> the session with a dedicated `CARGO_TARGET_DIR` under `/tmp` and clean it up; never write to
> `<repo>/target` or hard-code `<repo>/...`. Run Python fixtures with `/usr/bin/python3`
> (never the project venv).
>
> - Shell scripts: use `tests/web/probes/private_a11y_env.sh` (`. up` / `. down`) or the
>   existing wrappers (`tests/shell/run_shell.sh`, `tests/term/run_real_vte.sh`,
>   `tests/edit/run_edit.sh`, `tests/web/m7/run_m7.sh`, `tests/web/m8/run_m8.sh`,
>   `tests/web/b6/run_b6.sh`). Create child processes with `setsid ... &`, record PIDs, and kill
>   only `-$PID` groups; never `pkill`/`killall`/`ps | grep | xargs kill`.
> - `tests/harness/run-isolated.sh` remains the AT-SPI-only fast path (no display, no system bus)
>   used by `run-smoke.sh` and existing rigs.
> - For a long-lived held session, record the runner PID/state and close stdin or terminate only
>   the recorded process group when done; never `pkill`/`killall`/`pgrep | xargs kill` anything.
> - Real GTK test apps run headless on the private Wayland display; never start them on the live
>   `WAYLAND_DISPLAY`/`DISPLAY`.

Keep the existing "Hard prohibitions on the live session" and "Read-only observation of the live
bus" sections unchanged.
