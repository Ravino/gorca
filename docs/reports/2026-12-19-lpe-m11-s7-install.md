# M11 S-7 harness, test-session hardening and 0.1 install slice

Date: 2026-12-19. Author: linux-platform-engineer. Scope: M11 S-7 (ADR-0013 §5, architect plan
S-7), remaining hard-coded live-session test leaks, and the 0.1 plain-binary install slice.
No commit was made; no live desktop, live gorca, live bus, live unit or live installation was
touched. All tests ran under `tools/private-session.sh` (or H8's unique transient user unit).
No semantic/presentation contract or model protocol was changed; no file under `crates/` was
edited (the only Rust files read were daemon/connector sources to identify behaviour and bugs).

## 1. Deliverables

### 1.1 S-7 fault-injection and verification harness

New files under `tests/harness/`:

| File | Purpose |
|---|---|
| `supervisor.py` | systemd unit-policy emulator for private sessions: `Type=notify` `READY=1` / `WATCHDOG=1` / `STOPPING=1` over a private `NOTIFY_SOCKET`, `Restart=on-failure`, `RestartMode=direct`, `RestartSec=200ms`, start limit 3 per 60 s counting every start, exit 75 force-restart, SIGKILL prevent-restart + fallback, clean stop no restart/no fallback, watchdog/start timeouts, `OnFailure=` fallback spawn, per-start env overrides, a recording `systemctl --user` shim (`is-active`, `restart`, `reset-failed`). Refuses to start outside `GORCA_PRIVATE_SESSION=1`. |
| `m11_stub_gorca.py` | scriptable stub daemon (exit 0/1/70/75, SIGSEGV, SIGKILL, notify/no-watchdog/no-ready, `reset75`) for emulator self-tests; logs to a JSONL file. |
| `fallback_stub.py` | private-session guarded reader stub: requests `org.gnome.Orca.KeyboardMonitor` (`RequestName` flags 0), speaks over the test SSIP socket, rejects `--replace`, logs name ownership/release and clean SIGTERM. |
| `m11_gates.py` | SELF, H1, H2, H3, H4, H6, H7, H8, H9, M1, M3 gates; minimal SSIP mock with `SPEAK` timestamps; per-gate JSON/log output, exit 0/1/77. |
| `run-m11.sh` | dispatcher: creates the results dir, runs H8's host-side verify/unique transient probe, then re-execs itself inside `tools/private-session.sh --no-display --quiet`; `all` or one gate. |

Design points:

- Fault injection knobs are the daemon's (`GORCA_TEST_PANIC=<lane>`, `GORCA_TEST_STALL=<lane>[:ms]`,
  `--safe-mode`, `GORCA_SAFE_MODE=1`); no harness ever signals an unrecorded PID, and no gate
  touches the live buses, monitor name, units or gorca process.
- H2 uses the real daemon (3 × SIGSEGV, via the supervisor) and the real `tools/gorca-fallback.sh`
  with `GORCA_FALLBACK_READER=fallback_stub.py`; it proves handover ownership on the private
  session bus, one announcement, 10 s of no restart/name fight, and clean SIGTERM release.
- Externally delivered `SIGSEGV` needs two sends on Rust binaries: `std`'s installed signal
  handler resets to `SIG_DFL` and returns on the first external delivery (`crash_with_sigsegv`
  sends a second signal only if the process is still alive).
- M1 starts a `FakeApp` (form) with focus already on `name`, starts the daemon under the
  supervisor, waits `READY=1`, then focuses `email` and measures exec→first SPEAK. The connector
  subscribes to AT-SPI events asynchronously just after `READY=1`, so a focus event sent in the
  first milliseconds after READY can be lost; the gate toggles focus until one is accepted
  (elapsed time still includes the wait), accepts either node, and reports the retry-implicit
  time. `H1` measures the restart speech time and asserts `"gorca restarted"` once.

Results from the final `all` run (current WIP daemon built with `CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_INCREMENTAL=0`; binary `/dev/shm/gorca-lpe-target/debug/gorca`, not release):

| Gate | Result | Measured evidence |
|---|---|---|
| SELF | PASS 15/15 | exit 70 restart gap 0.200 s; SIGKILL → fallback; start limit 3; exit 75 restarts; at-limit exit 75 without reset → fallback; with `reset-failed` → 4th start; watchdog timeout; missing READY timeout; fallback script announces once, no `--replace`, clean SIGTERM |
| H8 | PASS | unit content checks, `systemd-analyze --user verify` rc 0, transient unit `gorca-m11probe-c35d5d17.service` directory `~/.local/state/gorca-m11probe-c35d5d17` mode 0700, `cargo test -p gorca-daemon --lib state::` rc 0 |
| H1 | PASS | 2 restarts, worst restart speech 0.266 s (SIGSEGV) / 0.262 s (panic, rc 70, crash report present); ceiling 2 s |
| H2 | PASS | fallback owns `org.gnome.Orca.KeyboardMonitor` 0.244 s after crash; 3 starts; announced once; 10 s silent/no fight; clean SIGTERM releases name |
| H3 | PASS | reader 0.587 s detect / 0.256 s speech; input 0.607/0.262; speech 0.587/0.264; drain 0.851/0.263; ext 0.607/1.603 — all SIGABRT with `kind=stall`, lane recorded, speech ≤ 2 s |
| H4 | PASS | `cargo test -p gorca-config --test migration` rc 0; 10 fixture daemon starts clean (absent, v1-full, v2, future, schema-zero, broken, binary, crlf, oversize, huge-key) |
| H6 | **FAIL (1 check)** | safe-mode record/sticky/one announcement/CLI leave/forced `--safe-mode`/`GORCA_SAFE_MODE=1` all pass; `cli_leave_resets_start_limit` fails: `safe mode: off\nrestart gorca`, systemctl log `['--user is-active --quiet gorca.service', '--user restart gorca.service']` — no `reset-failed` |
| H7 | PASS | `cargo test -p gorca-diag` rc 0; CLI bundle 9 entries, 0 leaked values, 0 forbidden entries, allowlisted positives present |
| H9 | PASS | 12 scripted panics → newest 10 reports, mode 0600, ≤ 64 KiB, no payload text |
| M1 | PASS | 5 cold starts: READY p99 21 ms (max 21), first SPEAK p99 50 ms (max 51); a separate 10-repeat run: READY p99 21 ms (max 22), first SPEAK p99 151 ms (max 153, after the connector-subscription retry) |
| M3 | PASS | `gorca diag --no-journal`: 0.08 s, 2891 bytes, `zstd -t` rc 0 |

Durable copies of the all-run JSON/logs: `docs/reports/2026-12-19-lpe-m11-s7-results/`
(original results dir `/dev/shm/gorca-m11-results.e5nyaR`, kept in place as a failing result).

Run with:

```sh
. ./env.sh
CARGO_TARGET_DIR=/dev/shm/gorca-lpe-target CARGO_PROFILE_DEV_DEBUG=0 \
  TMPDIR=/dev/shm GORCA_BIN=/dev/shm/gorca-lpe-target/debug/gorca \
  tests/harness/run-m11.sh all
```

`TMPDIR=/dev/shm` avoids `/tmp` (its 16 GiB tmpfs was full during the run from another
agent's build target; that target was left untouched).

### 1.2 Test-session hardening

All rewritten scripts now build their world with `tools/private-session.sh --no-display`
(private session/system/a11y buses, private registryd, private HOME/XDG/TMPDIR, unique Wayland
socket, live-bus leak check) and write `WORKDIR/env`, `WORKDIR/wrapper.pgid`, `WORKDIR/shell.pid`
and `WORKDIR/shell.log`; teardown signals only recorded PIDs/process groups, never by name.

| File | Change |
|---|---|
| `contrib/gnome-shell-extension/headless-shell.sh` | private-session wrapper; unique `gorca-hs-<pid>-<rand>` display; writes `env` (BUS, A11Y, WL, RT, HOME, XDG_*, DBUS_*, AT_SPI_BUS_ADDRESS), `wrapper.pgid`, `shell.pid`; no fixed display, no live bus |
| `contrib/gnome-shell-extension/test-rig.sh` | same; unique `gorca-rig-*` display; env includes `GORCA_RIG_NO_X11` support; allow-list/private python identities unchanged |
| `contrib/gnome-shell-extension/run-as.sh` | exports `XDG_RUNTIME_DIR`, HOME/XDG/TMPDIR, AT-SPI/system bus addresses from `WORKDIR/env` |
| `tools/platform-probes/mouse-emulation/rig.sh` | same private-session world; unique `gorca-mouse-*` display; `env`/`wrapper.pgid`; optional extra keyfile |
| `tools/platform-probes/mouse-emulation/{drive,drive2,drive3,drive_btn,drive_web,drive_x,drive_xbtn,ei_drive}.sh` | source `WORKDIR/env`; skip starting a private registryd when the session's `A11Y` bus is present |
| `tools/platform-probes/mouse-emulation/teardown.sh` | sanitized `env -i` re-exec (private-session teardown sweep kills processes whose initial environment names the session root, including the stopper itself); kills recorded PIDs and `wrapper.pgid` only |
| `tools/platform-probes/stuck-modifier/fresh.sh` | same private-session wrapper; `GORCA_STUCK_DIR` (default `/tmp/scratch/lk`); `wrapper.pgid`; sanitized `env -i` stop path; waits for `env` + shell start |
| `tools/platform-probes/stuck-modifier/{bare,heal,replay2}.py` | read `L/sh/env` for WL/RT/HOME/XDG; no fixed `gorca-test-0` |
| `tools/platform-probes/stuck-modifier/{apps_a11y.sh,gorca_enable.sh,status.sh}` | source `W/env`, private HOME/XDG/buses, fail if env missing, recorded PIDs |
| `tools/platform-probes/stuck-modifier/a11y_pids.py` | accepts `/tmp/dbus-*` or `/gorca-h.*` private buses; refuses the live bus |
| `tools/platform-probes/adr6/rig.py` | relaxed private-bus assertion to accept `/gorca-h.*` or the older adr6 private path |
| `tools/platform-probes/m1probe.c` | default display uses `GORCA_WL_DISPLAY`, else `WAYLAND_DISPLAY`, else errors (no fixed display) |
| `tests/web/spa/driver/characterize.py`, `tests/web/spa/README.md` | `STATIC_DIR` default `${TMPDIR:-/tmp}/gorca-static` instead of a stale fixed path |

Verification of the rewritten paths (private sessions only): `fresh.sh start` + `stop` (headless
shell reaches `GNOME Shell started`, private `env` written, teardown leaves no process/temp root);
`contrib/gnome-shell-extension/test-access.sh` all four cases rc 0; mouse-emulation `rig.sh`
start + `Monitors` call + `teardown.sh` clean. READMEs updated for
`contrib/gnome-shell-extension/` and both probe directories.

### 1.3 0.1 install slice

- `tools/install-dev.sh`: finalized two layouts. `--system` installs the 0.1 plain-binary layout:
  `PREFIX/bin/{gorca,gorca-toggle,gorca-fallback,gorca-fallback.sh}` (fallback alias),
  `PREFIX/lib/gorca/extensions/`, cue sounds, three user units with `ExecStart` rewritten to the
  prefix, udev rule (unless `--no-udev`) and Super+Alt+G keybinding (unless `--no-keybinding`);
  `--prefix`, `--bin-dir`, `--lib-dir`, `--unit-dir`, `--sound-dir`, `--udev-dir`,
  `--no-udev`, `--no-keybinding`, `--no-systemctl`, `--no-sudo`, `--uninstall`. Never starts,
  stops or restarts Orca; never kills by name; units are not enabled at login.
- `docs/user-guide/install.md`: new user guide (build, install, verify, Orca coexistence/fallback,
  safe-mode/start-limit reset, diagnostics, uninstall, developer install, safe scratch-prefix test,
  limitations including `disabled_quirks`).
- `README.md`: install (0.1 alpha) pointer and Run/unit description updated to the 0.1 paths and
  fallback unit.
- `docs/platform/supervision.md`: verified exit-75/start-limit/reset-failed finding (§1.2),
  leave-path requirement (§3), alias and fallback details (§4), verification commands (§8),
  install slice (§9), and `disabled_quirks` deferral (§7).

Scratch-prefix verification (no live paths, no sudo, `--no-udev --no-keybinding --no-systemctl
--no-sudo`): installed `gorca`, `gorca-toggle`, `gorca-fallback`, `gorca-fallback.sh`, two WASM
extension dirs (`ext-gnome-shell`, `ext-vte`), three units with prefix `ExecStart`;
`systemd-analyze --user verify` rc 0; `--uninstall` removed all installed files cleanly.

## 2. Open issues for rust-engineer (not edited by me)

1. **Leave-safe-mode path does not clear the start limit (H6 FAIL).**
   `crates/gorca-daemon/src/main.rs:13-31` (`restart_unit`) runs `is-active` then `restart`
   without `systemctl --user reset-failed gorca.service`; on restart failure it returns
   `"restart gorca\n"` and `main.rs:110-115` still exits 0 (`ok = true`), hiding the failure.
   `crates/gorca-daemon/src/lib.rs:497-516` (`DaemonRequest::LeaveSafeMode`) exits 75 without any
   reset, and `main.rs:104-105` treats `state_dir`/`STATE_DIRECTORY` as private (no systemd).
   Verified systemd 257 behaviour (`docs/platform/supervision.md` §1.2): the start-limit counter
   counts exit-75 restarts too, so leaving safe mode on the third start without `reset-failed`
   ends in `start-limit-hit` and starts the fallback. Required: CLI and in-daemon leave paths run
   `systemctl --user reset-failed gorca.service` before exit 75/restart (and propagate failure).
2. **`cargo fmt --check` fails in WIP code:** `crates/gorca-daemon/src/crash.rs:159`
   (`CAPTURE.lock().unwrap_or_else(...)` needs rustfmt wrapping).
3. **Pending daemon wiring/coverage marked in the gates (not failures):**
   - H3 plugin trap (`GORCA_TEST_PLUGIN_TRAP=1` stays in-process `Degraded`, fault count): not
     exercised; needs a plugin fixture.
   - H4 first-save `.bak-v1` + `schema = 2` on disk: reported covered by daemon tests, not
     triggered by the fixture daemon starts.
   - H6 in-daemon `session.safe_mode_off` key chord (`gorca+ctrl+shift+d`): needs a
     `fake_mutter` key-injection fixture; SELF covers the exit-75/reset-failed emulator semantics.
   - H6 safe mode with no extensions/plugins and default config: harness runs an empty ext dir;
     add a loaded-extension fixture to prove the safe-mode skip through the daemon.
   - H7 daemon command bundle with live presentation ring / opt-in `--with-presentation-log`
     secret taint: `crates/gorca-diag` unit tests pass and CLI bundle scan is clean; the command's
     path/announcement (M3 second half) is not exercised through a live daemon.
   - M1 on a release binary with 20 repeats: measured here on the debug build (5 and 10 repeats);
     release/quiet-host numbers remain for the owner/perf run.
4. **`gorca-testkit` and `gorca-bench` still hard-code the old private world** (reported only,
   not edited): `crates/gorca-testkit/src/harness.rs` `Session::start` invokes
   `tests/harness/run-isolated.sh --hold` (nested under `private-session.sh` still works because
   it spawns its own private buses, but it does not reuse `GORCA_PRIVATE_SESSION` or
   `tools/private-session.sh --hold`); `crates/gorca-bench/src/e2e/{runner,m4b,...}.rs` spawns
   its own shell (`m4b` spawns a `FakeApp` named `gnome-shell`, not the real shell) and its error
   strings still mention `run-isolated.sh`; `adr6`/other probes had the older `/run/user/1000/adr6`
   assertion (relaxed in `rig.py`).
5. **Observation, not a failure:** READY=1 is sent before the AT-SPI connector has subscribed to
   events; a focus event in the first milliseconds can be lost (M1 retries and still measures
   ~50 ms typical, 151 ms p99 with a missed first event). Consider whether READY should wait for
   the connector subscription, or whether the focus event loss is acceptable at startup.

## 3. Verification run summary

- `py_compile` on all new/changed Python harness files: ok.
- `bash -n` on all new/changed shell scripts (harness, install, extensions, probes): ok.
- `cargo fmt --check`: **rc 1** — only `crates/gorca-daemon/src/crash.rs:159` (WIP, not edited).
- `cargo clippy -p gorca-diag -p xtask --all-targets -- -D warnings`: rc 0.
- `cargo run -p xtask -- deps`: ok (47 crates, 327 packages; env/entry/strings/legacy/host
  feature/secret rules all ok); `legacy`: ok; `strings`: ok (405 literals, 152 allowed).
- Cargo tests exercised through gates: `gorca-config --test migration`, `gorca-daemon --lib state::`,
  `gorca-diag` — all rc 0.
- `tests/harness/run-m11.sh all`: 9 passed, 1 failed (H6 `cli_leave_resets_start_limit`), 0
  skipped; 88 KiB of JSON/logs copied to `docs/reports/2026-12-19-lpe-m11-s7-results/`.
- Installer scratch-prefix test: install, `systemd-analyze --user verify` rc 0, uninstall clean.

## 4. Risks and unverified

- Live installation into `/usr/local` was not run (no live-session changes); the sudo path for
  root-owned destinations and udev reload were not exercised, only a scratch prefix without sudo.
- H6 remains red until issue 1 is fixed; `run-m11.sh all` exits 1 for that reason.
- H1/H2/H3/H9 and M1 were measured on a debug-profile build; timings are indicative and not the
  final release/quiet-host p99.
- M2 (probe overhead) and H5/V5 soaks were out of this slice; the plugin-trap and key-chord
  paths listed above are unverified end to end.
- `/tmp` was full during earlier runs (another agent's build target); all final runs used
  `TMPDIR=/dev/shm`. A leftover `/tmp/gorca-h.UZTgU3` from ~01:07 was observed and left untouched
  (not active, no process matched); it is not from the final run.

## 5. Follow-up (owner accepted Option A): leave-safe-mode start-limit fix

Date: 2026-12-19 (follow-up). Scope: `crates/gorca-daemon/src/main.rs`, `crates/gorca-daemon/src/lib.rs`, `crates/gorca-daemon/src/crash.rs`, `xtask/strings.allow`, `tests/harness/m11_gates.py`. No live systemd user unit or live session was touched.

### 5.1 What changed

- `crates/gorca-daemon/src/main.rs`: `restart_unit()` now checks `systemctl --user is-active`, runs
  `systemctl --user reset-failed gorca.service` before `systemctl --user restart gorca.service`,
  and returns `(ok, message)`. A failed reset stops before restart; a failed reset or restart
  prints a `gorca: systemctl --user ... failed` line and exits non-zero (no longer masked as
  success with `"restart gorca"`). Private-session/explicit-state-dir CLI runs still never touch
  systemd.
- `crates/gorca-daemon/src/lib.rs`: new bounded async helper `reset_start_limit()` runs
  `systemctl --user reset-failed gorca.service` via `tokio::process::Command` with a 2 s timeout
  and `kill_on_drop`, logging failure and never blocking the leave path. `DaemonRequest::LeaveSafeMode`
  calls it after `stopping()` and before the 500 ms announcement drain / `shutdown.cancel`
  (exit 75). Private-session runs have no unit: the failure is logged best-effort and bounded.
- `crates/gorca-daemon/src/crash.rs:159` formatting fixed; `cargo fmt -p gorca-daemon -- --check`
  rc 0. (Workspace `cargo fmt --all -- --check` still reports formatting diffs in
  `crates/gorca-output-api/src/queue.rs` and `crates/gorca-speech-ssip/src/lower.rs`, which are
  rust-engineer's active speech crates, not edited here.)
- `xtask/strings.allow`: one allow-list entry for the non-spoken log text
  `"systemctl --user reset-failed gorca.service failed"` in `gorca-daemon/src/lib.rs`.
- `tests/harness/m11_gates.py` H6 additions: `cli_leave_reset_failure_not_masked`,
  `cli_leave_restart_failure_not_masked`, and `in_daemon_leave_resets_start_limit` (starts
  `fake_mutter.py`, drives `gorca+ctrl+shift+d` through `fake_mutter`, verifies the daemon
  runs exactly `--user reset-failed gorca.service`, speaks `"leaving safe mode, restarting"`,
  clears `safe_mode` in `session.toml` and exits 75).

### 5.2 Verification

- `tests/harness/run-m11.sh H6` (inside `tools/private-session.sh`): **PASS**, including:
  - `cli_leave_resets_start_limit`: `systemctl=['--user is-active --quiet gorca.service',
    '--user reset-failed gorca.service', '--user restart gorca.service']`, rc 0, out
    `'safe mode: off\nrestarting gorca.service'`.
  - `cli_leave_reset_failure_not_masked`: rc 1, no restart call, out contains
    `gorca: systemctl --user reset-failed gorca.service failed`.
  - `cli_leave_restart_failure_not_masked`: rc 1, reset then restart called, out contains
    `gorca: systemctl --user restart gorca.service failed` and no `restarting`.
  - `in_daemon_leave_resets_start_limit`: `grabbed=True rc=75`,
    `systemctl=['--user reset-failed gorca.service']`, safe-mode + leaving announcements,
    `safe_mode=False`.
- Full `tests/harness/run-m11.sh all` (new binary, `TMPDIR=/dev/shm`,
  `GORCA_BIN=/dev/shm/gorca-lpe-target/debug/gorca`): **10 passed, 0 failed, 0 skipped**
  (results `/dev/shm/gorca-m11-results.Q9zTgs`, copied to
  `docs/reports/2026-12-19-lpe-m11-s7-results-recheck/`). Numbers: SELF 15/15; H8 verify rc 0 +
  transient `gorca-m11probe-74dd620e` state dir 0700 + `state::` tests rc 0; H1 worst restart
  speech 0.265 s; H2 fallback owns monitor name 0.245 s; H3 detection 0.587–0.851 s, speech
  0.257–1.600 s; H4 migration tests + 10 fixtures; H6 all checks green; H7 diag tests + bundle
  9 entries/0 leaks; H9 10 reports 0600 ≤64 KiB; M1 READY p99 21 ms, first SPEAK p99 53 ms
  (max 62); M3 0.10 s / 2891 B.
- `cargo clippy -p gorca-daemon --all-targets -- -D warnings`: rc 0.
- `cargo run -p xtask -- deps|strings|legacy`: all rc 0 (47 crates, 327 packages; 408 literals,
  153 allowed; legacy ok).
- `cargo test -p gorca-daemon`: 100/101 passed; `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
  failed because this shell has `RLIMIT_RTPRIO=95` (the lane got `fifo:15` instead of `none`);
  it passes with `ulimit -r 0` (1/1). Unrelated to the change.

### 5.3 Remaining risks

- The in-daemon `systemctl` child is verified against the PATH shim in a private session, not
  inside a real sandboxed `gorca.service` unit (no live unit touched). It uses the same user
  manager socket and command as the CLI/toggle, which already run outside the sandbox; if the
  sandbox ever blocks it, the leave path still exits 75 and the log records the failure (the
  start limit would then need the CLI/toggle reset).
- Workspace-wide `cargo fmt --check` stays red until rust-engineer formats the two speech files.
- Previous risks (debug-profile timings, pending plugin trap/live presentation bundle, no live
  install, out-of-scope soaks/M2) are unchanged.
