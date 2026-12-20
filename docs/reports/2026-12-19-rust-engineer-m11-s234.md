# M11 hardening S-2, S-3, S-4, S-6 — rust-engineer report

Date: 2026-12-19. Scope: config schema v2, state/safe mode/exit codes, sd_notify +
liveness/panic/crash/supervision, diagnostics CLI/bundle wiring. No semantic or presentation
contracts were changed; the only diagnostic hook into presentation is the additive
`PresentationSink` recording text + secret flag (no model/PresIr changes).

## S-2 — config schema v2
- `crates/gorca-config`: schema 2; `ReportSettings::{restart, safe_mode, diagnostics}` and
  `RestartReport::{Off,Once,Always}`; migration 1→2 in `load.rs`; `SaveResult{text, upgraded_from}`
  in `save.rs`; profiles editing threads `upgraded_from` (`profiles/edit.rs`), default keymap
  entries `session.save_diagnostics` / `session.safe_mode_off` in `presets/*.toml`.
- `crates/gorca-i18n/catalog/{en,ru}/commands.msg` + `system.msg`: new command ids, restart/safe
  mode/diagnostics notices and report toggles. ru placeholder parity covered by i18n tests.
- `crates/gorca-core/src/commands`: 5 commands (`SessionSaveDiagnostics`, `SessionSafeModeOff`,
  `ReportRestartToggle`, `ReportSafeModeToggle`, `ReportDiagnosticsToggle`), COUNT 267;
  `Change::Report*`; startup notices deferred until the first `SettingsMsg::Loaded(Startup)` so
  `report.*` filters apply.
- `crates/gorca-ext-host/src/kv.rs`: ext-settings writes `version = 1`, rejects newer versions.

## S-3 — state, session record, safe mode, exit codes
- New `crates/gorca-daemon/src/state.rs`: `StateLayout` precedence (flag > `STATE_DIRECTORY` >
  `XDG_STATE_HOME/gorca` > `HOME/.local/state/gorca`, same config/cache), `SessionRecord`
  (schema 1, boot_id, phase, start_unix_ms, safe_mode, failures), private atomic writes (0700 dirs,
  0600 + fsync), unclean detection same-boot, 60 s failure window, ≥2 crashes → persisted safe
  mode, one-shot `--safe-mode`/`GORCA_SAFE_MODE=1`, `gorca safe-mode status|on|off`.
- Safe mode skips user config/profiles/extensions/plugins and wires native policies/connectors.
- `main.rs`: exit 0 clean, 1 fatal non-crash, 2 usage, 70 internal crash, 75 clean restart
  (`session.safe_mode_off` → `LeaveSafeMode` → daemon exits 75). CLI resolved env once in
  `cli.rs::with_env`: `--state-dir`, `--safe-mode`, `GORCA_TEST_STALL/PANIC/PLUGIN_TRAP`,
  `diag`/`safe-mode` subcommands.
- `gorca-daemon/src/main.rs::restart_unit` only calls `systemctl --user restart gorca.service`
  when the unit is active and the run is not private (explicit state dir or `STATE_DIRECTORY`).

## S-4 — notify, liveness, panic capture, crash reports, supervisor
- `notify.rs`: `NOTIFY_SOCKET` path/abstract parsing, `WATCHDOG_USEC`/`WATCHDOG_PID`,
  `READY=1`, `WATCHDOG=1`, `STOPPING=1`, `STATUS=`, no-op without socket; temp-socket tests.
- `gorca-rt/src/watchdog.rs`: `ProbeHandle`/`ProbeCall`/`ProbeLane`, 250 ms probe/deadline,
  test stall/panic knobs (panic fires once via `TEST_PANIC_FIRED`).
- `gorca-daemon/src/liveness.rs`: lanes Reader/Input/Speech/Drain/Ext (gated while not ready),
  2 missed rounds → stall crash report + abort; 1 s OS-thread backstop; `WATCHDOG=1` after a
  healthy round. Probes answered in reader loop, input pump, speech lane, drain loop (100 ms
  read slice in Running), extension host worker; nothing touches app IPC/locks.
- `gorca-rt/src/trace.rs`: lock-free `EventRing` (256 u16 kinds) + `EVENTS`; recorded at
  ingress batch, focus, fetch request/reply, speech submit, config, present.
- `crash.rs`: capture-only panic hook (payload ≤512 B, location, thread, backtrace, counter);
  `crash/report-<UTC>-<pid>.toml` 0600 fsync, ≤64 KiB, rotate newest 10.
- Task supervisor in `lib.rs`: `TaskSet::join_next()` watched beside the core future; panicked or
  unexpectedly completed core task / `ReaderLaneDied` → crash report + exit 70. Outer `main`
  `catch_unwind` → report + 70. Reader lane restarts emit `ControlMsg::ReaderRestart` →
  "gorca restarted" (ADR-0001 §6.5) and bump `reader_restarts`.

## S-6 — diagnostics
- `gorca-daemon/src/diag.rs`: `run_diag_cli` (state/home/out resolution, `write_bundle_with_
  redactor`, returns path) and async `save_bundle` with 10 s deadline; bundles in
  `<state>/diag/gorca-diagnostics-<UTC>.tar.zst`, newest 5 kept.
- `counters.rs`: `counters.toml` every 10 s (core/speech/lanes/extra) ≤64 KiB atomic.
- `session.save_diagnostics` → `DaemonRequest::SaveDiagnostics` → `ControlMsg::Diagnostics`
  (`Saved(path)`/`Failed`); `report.diagnostics` silences `Saved` only. Periodic presentation
  ring collected through `PresentationRingSink` (presentation log includes text + secret flag).

## Files added (implementation)
- `crates/gorca-daemon/src/{state,crash,liveness,diag,notify,counters}.rs`
- `crates/gorca-rt/src/trace.rs`
- `crates/gorca-config/tests/{migration.rs,fixtures/*.toml}`
- Tests added in `cli.rs`, `config_task.rs`, `commands/tests.rs`, `watchdog.rs`, `crash.rs`,
  `state.rs`, `notify.rs`, `counters.rs`, `diag.rs`, `liveness.rs`, `trace.rs`, `kv.rs`.
- `xtask/strings.allow`: allowlisted non-spoken CLI/log/TOML/protocol strings of the new daemon
  modules and `ext-host/src/kv.rs` warning. No `gorca-diag`, `contrib/systemd`, `tools/*` or
  other agents' files were edited.

## Verification
All commands with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-m11-rs-target`,
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0` (target removed afterwards).

- `cargo fmt --all -- --check` → OK.
- `cargo clippy --workspace --all-targets -- -D warnings` → OK.
- `cargo run -p xtask -- deps` → dependency/environment/entry rules OK; `strings` → ok
  (405 literals, 152 allowed); `legacy`/`secret`/`hostfeature` → ok.
- Library tests: `cargo test -p gorca-rt -p gorca-config -p gorca-core -p gorca-i18n
  -p gorca-speech -p gorca-dbus -p gorca-connector-atspi -p gorca-ext-host -p gorca-daemon --lib`
  → all pass (gorca-core 1207, daemon 101, ext-host 146, rt 50, config 31, i18n 28, speech 33,
  dbus 94, connector 7). Daemon run with `ulimit -r 0` because the host's RLIMIT_RTPRIO=95 makes
  the pre-existing `topology::tests::a_missing_rtkit_does_not_stop_the_arm` see `fifo:15`; it
  passes with the limit lowered and is unrelated to this work.
- `cargo test -p gorca-daemon --test signals` → 3 passed.
- Private fault-injection runs (env -i, private `STATE_DIRECTORY`, nonexistent buses/speech,
  no live session): `GORCA_TEST_STALL=reader` → SIGABRT/134, `kind="stall"` report 0600 843 B,
  session phase `running`, counters.toml 0600; second attempt with `timeout 3` total including
  startup; `GORCA_TEST_PANIC=reader` → reader restarts once, `reader_restarts: 1`,
  `utterances: 1`, clean SIGTERM exit with phase `stopped`; `GORCA_TEST_PANIC=speech` → exit 70
  with crash report (12 KiB); 3 consecutive speech-panic runs → third shows
  `safe_mode = true` with two recorded failures. `gorca safe-mode status/on/status/off/status`
  and `gorca diag --out ...` verified in private dirs (safe-mode writes session 0600, diag bundle
  produced, `safe-mode off` prints `restart gorca` and never calls systemctl in private runs).

## Remaining / risks / requests for other owners
- LPE: S-5 (unit files, `/etc` safe-mode, wrapper) and S-7 were not touched. `docs/platform/
  supervision.md` should document the implemented paths/exit codes and the `state.rs` layout.
- Liveness `EventKind::{Bind,ExtCall,PluginCall,SpeechEnded}` exist in the ring but are not yet
  recorded at bind/ext/speech-end sites (a follow-up, no contract change).
- `GORCA_TEST_PLUGIN_TRAP` is parsed into `Options::test_plugin_trap` but no plugin runtime
  injection consuming it exists yet; `GORCA_TEST_STALL`/`GORCA_TEST_PANIC` are wired.
- Crash report filename uses UTC seconds + pid; rotation sorts lexicographically and keeps 10.
- `gorca diag` with `--with-presentation-log` passes the presentation log; the in-daemon
  `session.save_diagnostics` always includes the last 256 presentation samples (text + secret
  flags) collected since start.
- `xtask/strings.allow` gained allowlist entries for the new non-spoken strings; review or
  replace CLI messages with catalog entries if LPE wants them translated.
