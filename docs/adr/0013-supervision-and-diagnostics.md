# ADR-0013: Supervision, crash recovery, diagnostics and safe mode

- **Status:** Proposed (2026-12-19). Implements the owner-accepted 0.1 alpha ladder
  (`docs/decisions.md` 2026-12-18/19: M11 + install slice); the technical choices below await
  owner sign-off on the open questions in §2.9. Implementation status (2026-12-19): slices
  S-1..S-8 landed and the M11 harness passes 11 PASS / 0 FAIL / 0 SKIP on a release build; review
  must-fixes MF-1..MF-5 fixed; M2 K2 delta is load-sensitive
  (`docs/reports/2026-12-19-lpe-m11-review-fixes.md`,
  `docs/reports/2026-12-19-lpe-m11-review-results-final/run.log`).
- **Date:** 2026-12-19
- **Deciders:** architect; owner for the open questions
- **Supersedes:** none. **Amends:** ADR-0001 §6.5 (task-boundary panic policy), §6.6 (watchdog
  thresholds: detection ≤ 1 s instead of 2 s), §17.2 / unit `RestartSec` (200 ms).
  **Related:** ADR-0001 §5.5 (identity, ID-1/ID-3), ADR-0005 (settings SV-1..SV-4),
  ADR-0008 (`disabled_quirks`), ADR-0016 (profile files), ADR-0026 (extensions/plugins),
  `docs/plan/phase-3.md` M11, `docs/reports/2026-12-19-architect-m11-plan.md`.

## 0. Changelog

| Date | Change |
|---|---|
| 2026-12-19 | First draft (Proposed): systemd as the process supervisor, lane-probe watchdog, capture-only panic hook + crash reports, `gorca-diag` crate with redaction, safe mode, config schema v2 migration, state/config/cache directory resolution, `disabled_quirks` status. |
| 2026-12-21 | Safe-mode wording aligned with ADR-0011 §2.9 (Block 7 MF-2): the global settings file stays readable, editable and savable in safe mode (so a bad global setting can be repaired); user profiles, dictionaries, symbols, extensions and plugins stay off. |

## 1. Context

Facts verified on `main` (`8259c9d4` + 2026-12-19 close-out):

- **No supervision on `main`.** `gorca.service` has `Restart=on-failure`, `RestartSec=1`, no
  `Type=notify`, no watchdog, no start limit, no fallback unit (`contrib/systemd/gorca.service`).
  `gorca-rt` has `TaskSet`, `RestartTracker` and `Heartbeat` (250 ms log / 2 s restart) but none
  is wired in the daemon; the `reader_lane` catches panics and restarts in-process up to 5 in
  10 s, then emits `CoreError::ReaderLaneDied`; `Core::run` returns `CoreError::TaskPanicked`
  for a dead core task (`crates/gorca-core/src/runtime.rs:111-120, 589-675`).
- **Exit paths.** `main.rs` returns `Result<ExitCode>`; only SIGINT/SIGTERM/SIGUSR1 are
  installed (`gorca-daemon/src/lib.rs:103-140`). SIGUSR1 must stay non-fatal (Orca's `--setup`
  sends it; ADR-0001 ID-3).
- **Identity constraints (ADR-0001 §5.5, verified in `docs/platform/`):** Mutter authorises
  `org.freedesktop.a11y.KeyboardMonitor` only for the owner of
  `org.gnome.Orca.KeyboardMonitor`; gorca requests the name queued (never displaces Orca);
  Orca's `other_orcas()` refuses to start while an `orca`-named process runs and
  `orca --replace` sends SIGKILL to `comm=orca`. The unit already sets
  `RestartPreventExitStatus=SIGKILL` for that reason.
- **Sandbox.** The dev unit sets `ProtectSystem=strict` + `PrivateTmp=yes`, which in a user unit
  enters a private user namespace (comment in `contrib/systemd/gorca.service:24-31`; identity
  helper exists because `/proc/<pid>/exe` is refused there). Nothing is listed writable:
  `ext-settings.toml` (`$XDG_STATE_HOME/gorca/ext-settings.toml`,
  `crates/gorca-daemon/src/cli.rs:103-105, 322-333`), settings saves and profiles
  (`~/.config/gorca/`, `config_task.rs:214-240`) and the plugin `.cwasm` cache
  (`$XDG_CACHE_HOME/gorca/plugins-cwasm`, `cli.rs:159`) cannot be written by the service today.
- **Config versioning.** `gorca_config::SCHEMA = 1`, `MIGRATIONS = []`, migration chain exists
  in `load.rs:103-138` (in-memory only), `save` refuses a newer schema (SV-3) but does not run
  migrations and writes no backup; corrupt/syntax/oversize files already degrade to defaults
  with diagnostics (`load.rs`, CV-1). Profile files carry the same `schema` field
  (`profiles/file.rs:581`). `ext-settings.toml` has no version marker (`gorca-ext-host/src/kv.rs`).
- **Host facts (2026-12-19, read-only):** systemd 257 (Debian 13) — `RestartMode=direct`
  (≥254), `ConfigurationDirectory=`/`StateDirectory=`/`CacheDirectory=` (imply
  `BindPaths=` and exempt the path from `ProtectSystem=strict`, systemd.exec(5)).
  `systemd-coredump` is **not installed** and `/proc/sys/kernel/core_pattern` is `|/bin/false`,
  so coredumps are not a source of truth on this host. `orca`, `spd-say`, `journalctl` exist.
- **No diagnostics, no safe mode, no state record, no crash report.** `--bench-present-log` is
  the only presentation log and is off by default.
- **0.1 alpha distribution** (owner, 2026-12-19): plain binary at `/usr/local/bin/gorca`,
  extensions under `/usr/local/lib/gorca/extensions` (already in `default_ext_dirs`,
  `cli.rs:197-212`), toggle script `/usr/local/bin/gorca-toggle`; no apt repo; speech through
  the speech-dispatcher compatibility backend (voicego later); no 8 h/72 h soak gates; no
  backward compatibility required for old formats.

## 2. Decision

### 2.1 Process supervision: systemd is the supervisor, no child-reader, no custom parent

The gorca process is supervised by the user service manager. gorca does not spawn a supervisor
process or a child reader; it cooperates with systemd through `Type=notify`, `WatchdogSec=`,
exit codes and a state record. Rationale: systemd lives outside the sandbox, survives gorca
crashes, owns start limits and `OnFailure=`, and is already the launcher; a custom parent would
duplicate its lifecycle and become a second crash point. Session restore is the first focus
re-read (no persisted session), so a whole-process restart is cheap.

`contrib/systemd/gorca.service` (installed unit; `ExecStart` path is rewritten by the installer):

```ini
[Unit]
Description=gorca screen reader
PartOf=graphical-session.target
After=graphical-session.target gorca-identity.service
Wants=gorca-identity.service
OnFailure=gorca-fallback.service
StartLimitIntervalSec=60
StartLimitBurst=3

[Service]
Type=notify
NotifyAccess=main
ExecStart=/usr/local/bin/gorca --speech=auto --impersonate-orca
Restart=on-failure
RestartMode=direct
RestartSec=200ms
SuccessExitStatus=75
RestartForceExitStatus=75
RestartPreventExitStatus=SIGKILL
TimeoutStartSec=10
TimeoutStopSec=5
WatchdogSec=2
StateDirectory=gorca
StateDirectoryMode=0700
ConfigurationDirectory=gorca
CacheDirectory=gorca
# existing hardening unchanged: NoNewPrivileges, ProtectSystem=strict,
# ProtectKernelTunables/Modules/ControlGroups, RestrictSUIDSGID, RestrictNamespaces,
# LockPersonality, PrivateTmp, RestrictAddressFamilies, SystemCallArchitectures
```

- `RestartMode=direct` skips the failed/inactive state during automatic restarts, so
  `OnFailure=` fires only when the start limit is hit (the handover), not on every crash.
  (Verified against systemd.service(5) for 257; pinned as a probe in S-5.)
- Start budget: 3 starts per 60 s = start 1 (normal), restart 1 (normal), restart 2 (safe
  mode); a crash of restart 2 makes the 4th start refused (`start-limit-hit` → unit fails →
  `OnFailure=gorca-fallback.service`). This matches H2 ("3 crashes in 60 s → fallback") and the
  second-restart safe-mode rule.
- `RestartPreventExitStatus=SIGKILL` stays (Orca `--replace`, operator kill, OOM). An
  operator `kill -9` leaves the unit failed and lets the fallback run; documented; use the
  toggle or `systemctl --user stop` to stop gorca.
- **Exit codes** (gorca contract): `0` clean stop (SIGTERM/SIGINT, shutdown completed) or
  success code; `1` fatal startup/runtime error that is not a crash; `2` CLI usage;
  `70` internal crash (unhandled panic, dead core task, dead reader lane, `--version`-like
  paths never reach it); `75` intentional clean restart (leave safe mode). `SuccessExitStatus=75`
  + `RestartForceExitStatus=75` makes 75 restart without a failed state, so `OnFailure` does
  not fire. (If the S-5 probe shows 75 still firing `OnFailure` under `RestartMode=direct`,
  the fallback is: the command/CLI writes the flag and the toggle restarts the unit; recorded
  as verification item V-1.)
- **sd_notify** (no libsystemd; `std::os::unix::net::UnixDatagram` + abstract addresses via
  `std::os::linux::net::SocketAddrExt`, `NOTIFY_SOCKET` read only in the daemon startup):
  `READY=1` once the core is wired (at the existing "gorca started" point), `STATUS=...`
  optional, `WATCHDOG=1` after each healthy liveness round, `STOPPING=1` on signal.
  `WATCHDOG_USEC`/`WATCHDOG_PID` are honored when present; without `NOTIFY_SOCKET` (dev, tests)
  notification is a no-op and the liveness supervisor still runs (§2.3).
- Signals: SIGTERM/SIGINT → graceful shutdown (§2.2 clean marker); SIGUSR1 → logged, ignored
  (unchanged); no new signals.

### 2.2 Supervisor state: explicit enums, session record in `$STATE_DIRECTORY`

gorca's in-process state (pure `step(self, Msg) -> (Self, Effects)`, exhaustive `match`):

```rust
enum SelfState {
    Starting,
    Running,
    Degraded { reason: DegradeReason },  // ExtHostUnavailable | PluginsFailed | ReaderRestarted | SpeechFallback | ConfigRecovered
    SafeMode { reason: SafeModeReason }, // CrashesInWindow | ForcedByFlag | ForcedByCli
}
enum SelfMsg {
    Ready, ReaderRestarted, Degrade(DegradeReason), ConfigLoaded { recovered: bool },
    Stall { lane: LaneId }, Panic { task: &'static str }, CoreFatal,
    SafeModeOff, Sigterm,
}
enum SelfEffect { Exit(Exit), Announce(Notice), WriteSession, SetSafeMode(bool), LeaveSafeMode }
```

External transitions (systemd): crash → `Restarting` (200 ms) → `Starting`; start limit →
`CrashLoop` → `OnFailure` → `HandedOver` (`gorca-fallback.service`); explicit stop → stopped.
The daemon never restarts itself in-process after a core-task crash and never kills another
process.

**Session record** `$STATE_DIRECTORY/session.toml` (schema 1, atomic temp+rename, 0600,
never fatal: unreadable/corrupt → fresh record):

```toml
schema = 1
boot_id = "..."          # /proc/sys/kernel/random/boot_id; timestamps from another boot ignored
phase = "running"        # running | stopping | stopped
start_unix_ms = 1766...
safe_mode = false
failures = [1766...]     # start_unix_ms of runs that ended uncleanly, within the window
```

- At startup: `Running → Starting`. Previous `phase == "running"` with the same `boot_id` is
  an unclean exit; its `start_unix_ms` joins `failures`; `phase == "stopping"` (signal
  received) is clean even if a later SIGKILL during shutdown lands. Keep `failures` newer than
  60 s. `failures.len() >= 2` ⇒ `SafeMode{CrashesInWindow}`; otherwise `Running`. `safe_mode =
  true` is sticky across clean restarts until cleared.
- On SIGTERM/SIGINT: write `phase = "stopping"` first, then shut down, write `phase = "stopped"`,
  exit 0. On fatal exit: write a crash report (§2.4) and exit 70. `announce` of the restart
  notice happens once on the first presentation after start when the previous run was unclean:
  `NoticeRestartedAfterError` if a crash report exists for it, else `NoticeRestarted`, then the
  normal startup focus re-read.
- `Degraded{reason}` is in-process only: one lane or subsystem failed and the reader continues
  with reduced function (e.g. extension host failed → native policies; speech backend failover;
  reader lane panic restarted in-process with state reset to `NoFocus`, which also emits the
  restart notice per ADR-0001 §6.5). Degrades are logged and counted in `counters.toml`.

### 2.3 Liveness watchdog: probe round-trip, OS-thread backstop, systemd backstop

Refines ADR-0001 §6.6. One task on the main runtime runs probe rounds, one OS thread outside
tokio evaluates them, systemd is the last resort.

- **Probed lanes** (`LaneId`): `reader`, `input`, `speech`, `drain`, `ext` (registered by the
  wiring; `ext` is registered only when an extension host or plugin runtime was loaded, absent
  in safe mode). Per-application actors are **not** probed: their health stays with app health
  and deadlines (ADR-0001 §6.4/6.5); a stuck application must never restart gorca.
- **Probe**: a dedicated, highest-priority message per lane's loop (biased first arm of its
  `select!`, or checked each pump) that only replies on a oneshot; it performs no app IPC and
  touches no user data. The reply proves the loop is turning, not merely that the thread is
  alive.
- **Constants**: `PROBE_PERIOD = 250 ms`, `PROBE_TIMEOUT = 250 ms`, abort after `2` consecutive
  failed rounds, `RUNTIME_STALL_ABORT = 1000 ms`. Worst-case stall-to-abort ≤ 1 s
  (round 1 fails at ≤500 ms, round 2 at ≤1000 ms). One failed round logs `tracing::error!`
  with lane name, queue depths and a backtrace (250 ms rule kept). Round 2 failure: the liveness
  code writes a crash report (`kind = "stall"`, lane, last event kinds), then
  `std::process::abort()` so systemd restarts and, where the host enables coredumps, a core is
  taken. The OS thread checks a lock-free "last completed round" stamp every 50 ms; a stalled
  main runtime (liveness task itself not running) aborts after 1000 ms the same way.
- **systemd watchdog**: after every fully healthy round the liveness task sends `WATCHDOG=1`
  (ping period ≤ 250 ms; `WatchdogSec=2` is the backstop if the OS thread or process hangs in
  a way not visible to either).
- The liveness supervisor always runs (also without systemd, e.g. dev/tests): a hung reader is
  useless; abort + report is the deterministic outcome. No step/time caps; per-probe deadline
  only. `GORCA_TEST_STALL=<lane>[:ms]` / `GORCA_TEST_PANIC=<lanes>` are test-only environment
  knobs parsed in `Options::with_env`, like the existing `GORCA_*` test knobs.

### 2.4 Panic capture and crash reports (local, telemetry-free, redacted)

- **Panic hook is capture-only**: installed at daemon start (not for `--version`, `--help`,
  `--identity-helper`, `config`, `plugin`, `diag`, `safe-mode`); it stores into a bounded global
  slot: timestamp, thread name, panic location (crate-relative path + line), payload string
  (≤ 512 B, truncated), a captured backtrace (≤ 64 frames / 32 KiB), and increments a counter.
  No file I/O in the hook, so contained panics (extension host `catch_unwind`, config compile,
  web policy steps) do not create reports.
- **Fatal paths write the report**: the daemon's task supervisor awaits `TaskSet::join_next()`
  for the whole run; `TaskExit::Panicked` (or an unexpected `Completed`) for a core task →
  report + exit 70. `CoreError::ReaderLaneDied` / `CoreError::TaskPanicked` → report + exit 70.
  Outer `main` wraps `block_on` in `catch_unwind` for panics escaping the main task. Liveness
  stall and reader-lane death write their own kind.
- **Crash report** `$STATE_DIRECTORY/crash/report-<YYYYMMDDTHHMMSSZ>-<pid>.toml` (≤ 64 KiB,
  0600, fsync, rotate to the newest 10): `schema`, `kind` (`panic` | `task-panic` |
  `reader-lane` | `stall` | `startup-fatal`), `gorca_rev`, `build_profile`, `time_utc`, `pid`,
  `boot_id`, `thread`, `location`, `message`, `backtrace`, `stats` (core/lane counters),
  `events` (last 256 event **kinds** as numeric codes + names, from a lock-free ring in
  `gorca-rt`), `last_lane_verdicts`. **Never** payloads, node names, window titles, typed text,
  config, environment, argv, or paths under `$HOME`.
- Native signal deaths (SIGSEGV etc., and systemd's SIGABRT on watchdog timeout) cannot run
  our code. They appear as unclean exits in `session.toml`; the diagnostics bundle records
  `coredumpctl`/journal evidence **if** the host has systemd-coredump, and reports "no crash
  report" otherwise (host fact: coredump is disabled here, §1). M11 does not depend on coredumps.
- Invariant: `panic!`/`assert!` messages and `Debug`/`Display` outputs written to logs or crash
  reports must never contain presentation text, typed text or window titles (extended rule 14,
  `xtask secret`); a private-session test enters a password and a say-all, triggers a panic and
  asserts the string is absent from the report and the diagnostics bundle.

### 2.5 Safe mode

- **Entered** when `failures.len() >= 2` in the 60 s window at startup (§2.2), or with
  `--safe-mode` / `GORCA_SAFE_MODE=1` (this run), or `gorca safe-mode on` (persistent flag).
- **What it changes**: extensions are not loaded (`wire_ext` skipped; the native `ShellPolicy`
  and `NativeTerminal` of the same sources are wired); plugins are not loaded regardless of
  `[plugins] enabled`; user profiles, dictionaries, symbols and extension settings are off. The
  global `gorca.toml` stays readable and editable and its global L5 settings can be saved
  (ADR-0011 §2.9), so a bad global setting can be repaired in safe mode. The watchdog, crash
  capture, session record, state dir and diagnostics stay on; speech backend comes from the CLI
  as usual. The state dir and extension settings are not modified.
- **Announcement** once at startup (`report.safe_mode`): "gorca started in safe mode:
  extensions and add-ons are off" + the leave instructions (`gorca safe-mode off` or
  `gorca+Ctrl+Shift+D`). Stays until left explicitly; a clean restart does not silently
  re-enable a crashing extension.
- **Leaving**: command `session.safe_mode_off` (bound `gorca+ctrl+shift+d` in the four presets)
  or `gorca safe-mode off` clears the persisted flag; the command announces
  "leaving safe mode, restarting" and exits 75 (clean forced restart, §2.1). The CLI clears the
  flag and restarts the unit (`systemctl --user restart gorca.service` when the unit is active;
  in a private session without systemd it prints "restart gorca"). `gorca safe-mode status`
  prints the flag and reason.

### 2.6 Crash-loop handover to Orca

- `gorca-fallback.service` (new user unit, `Type=simple`, `After=gorca.service`,
  `PartOf=graphical-session.target`, `Restart=no`, `TimeoutStopSec=3`,
  `ExecStart=/usr/local/bin/gorca-fallback`). It is started only by `OnFailure=` of
  `gorca.service`, i.e. after the start limit; an explicit stop never triggers it.
- `gorca-fallback` (installed script): resolves the reader (`$GORCA_FALLBACK_READER` absolute
  path for the private-session stub, else `orca` from `PATH`); if none, speaks and exits 1.
  Announces once through `spd-say` (bounded 5 s) and `notify-send` (best effort): "gorca
  stopped after repeated crashes; starting Orca". Then `exec`s the reader **without
  `--replace`** (ID-3: `--replace` sends SIGKILL to any `comm=orca`, and with gorca dead a
  plain start succeeds because `other_orcas()` finds no `orca` process). If another Orca is
  already running it is left alone (no fight); gorca is not restarted by anything.
- Fallback's spoken line is outside the catalogue and not governed by `report.*` (no gorca
  config is available in that state); localization goes with the install/onboarding slice
  (M17). Recorded as an exemption in §2.7.
- `gorca-toggle` (`/usr/local/bin/gorca-toggle`, from `tools/gorca-toggle.sh`): if
  `gorca-fallback.service` is active → stop that unit (our unit only, never Orca by name) and
  `reset-failed gorca.service`, start `gorca.service`; else if `gorca.service` is active →
  stop; else `reset-failed gorca.service` then start. Feedback stays `spd-say`/`espeak-ng` +
  `notify-send` as today. `reset-failed` clears the start-limit counter for a deliberate
  restart; safe mode remains sticky until cleared.

### 2.7 Announcements and `report.*` fields (per-field verbosity rule)

| Key | Type / values | Default | Speaks |
|---|---|---|---|
| `report.restart` | enum `off` \| `once` \| `always` | `once` | "gorca restarted" (or "after an error; report saved"); `always` also on a clean start |
| `report.safe_mode` | bool | `true` | safe-mode entry and leave notices |
| `report.diagnostics` | bool | `true` | "diagnostics saved to <path>" |

Each gets a quick-toggle command (`report.restart_toggle`, `report.safe_mode_toggle`,
`report.diagnostics_toggle`), global and profile-resolved like the other `report.*` keys
(ADR-0028 2.2.1), and is listed in presets' defaults. Silencing a field never changes
behaviour (the record, report, bundle or safe mode still happen). Exempt from `report.*`:
the fallback script's handover line and the toggle script's on/off lines (§2.6); failure
information remains available through `gorca safe-mode status` and `gorca diag`. All daemon
strings go through `gorca-i18n` (en + ru) under PR-7.

### 2.8 Configuration: schema v2, migration, backup, corrupt recovery

- `gorca-config::SCHEMA` becomes `2`. Migration chain entry `migrate_1_to_2` is a pure
  function on `toml_edit::DocumentMut` (stamps `schema = 2`; today no key renames; future
  steps get a golden fixture per PR-9/SV-4). `load` keeps its chain in memory and reports the
  migrated text; **`save` runs the chain on the original document before merging the overlay**,
  so renamed/obsolete keys are fixed on disk, then writes `schema = 2`, keeping comments and
  unknown keys. Profile files run the same chain (profile writer covers `profiles/`).
- **Backup**: before a write that upgrades an existing file from schema `N < SCHEMA`, the
  daemon writes `<file>.bak-v<N>` (original bytes, fsynced, created only if absent so the
  oldest original is kept), then the atomic write. The pure `save` returns
  `{ text, upgraded_from: Option<u32> }`; the daemon's `write_step` does the backup.
- **Downgrade tolerance** (unchanged, SV-3): a newer-schema file honors known keys, ignores
  unknown ones with one diagnostic, and `save` refuses (`SaveError::NewerSchema`).
- **Corrupt/oversize/syntax-error** user file: already starts with defaults + diagnostics;
  M11 adds the recovery test matrix (truncated, binary, CRLF, 1 MiB+1, schema 0/negative,
  huge key) and makes sure a fully unreadable file does not block the startup focus re-read.
- New keys in this ADR (`[report] restart/safe_mode/diagnostics`) are added with the v2 row;
  `crates/gorca-config/presets/*.toml` gain the two `session.*` bindings and the presets'
  defaults test covers the new rows.
- `ext-settings.toml`: top-level `version = 1` integer written by `SettingsKv::flush`; `load`
  already skips non-table top-level items; missing version reads as 1; a newer version is
  ignored with a warning, never fatal.

### 2.9 State, config and cache directories

`StateLayout::resolve(get_env, flags)`: explicit `--state-dir` (tests) → `$STATE_DIRECTORY`
(first component if colon-separated) → `$XDG_STATE_HOME/gorca` → `$HOME/.local/state/gorca`;
same rule for `$CONFIGURATION_DIRECTORY` → `$XDG_CONFIG_HOME/gorca` → `~/.config/gorca` and
`$CACHE_DIRECTORY` → `$XDG_CACHE_HOME/gorca` → `~/.cache/gorca`. The unit's
`StateDirectory=gorca`, `ConfigurationDirectory=gorca`, `CacheDirectory=gorca` create the
directories, exempt them from `ProtectSystem=strict` and export the variables; outside systemd
the XDG fallback gives the same paths (so the live `~/.config/gorca/gorca.toml` and
`~/.local/state/gorca/ext-settings.toml` keep working without a move). Under the unit:
`~/.local/share/gorca` (plugins, sounds) and `/usr/local/lib/gorca` stay read-only.

```
$STATE_DIRECTORY/ (= ~/.local/state/gorca)
  session.toml            supervisor record (§2.2)
  counters.toml           latest stats snapshot (core + lanes + extension faults; ≤ 64 KiB, every 10 s, atomic)
  crash/report-*.toml     crash reports, newest 10 (§2.4)
  diag/gorca-diagnostics-*.tar.zst   bundles produced by the in-daemon command
  ext-settings.toml       extension KV (version = 1)
$CONFIGURATION_DIRECTORY/ (= ~/.config/gorca)
  gorca.toml, gorca.toml.bak-v1, profiles/*.toml, plugin-trust.toml
$CACHE_DIRECTORY/ (= ~/.cache/gorca)
  plugins-cwasm/
```

### 2.10 Diagnostics command and redacted bundle

A new leaf crate `crates/gorca-diag` (std-only, no tokio, no zbus; owned by
linux-platform-engineer) holds the bundle code and the redactor; the daemon and CLI only call
it. API sketch:

```rust
pub struct BundleInput { pub state_dir: PathBuf, pub config_dir: PathBuf, pub out: PathBuf,
    pub created_by: CreatedBy, pub presentation: Option<&[PresentSample]>,
    pub counters_toml: Option<&str>, pub profiles: Vec<PresentSample> }
pub fn write_bundle(input: &BundleInput) -> Result<BundleSummary, DiagError>; // .tar.zst (tar + zstd crates)
```

- Entry points: `gorca diag [--out PATH] [--no-journal]` (CLI; default
  out `$HOME/gorca-diagnostics-<UTC>.tar.zst`, exit non-zero on failure) and the command
  `session.save_diagnostics` (bound `gorca+ctrl+d`), which runs the bundle on a blocking thread
  (10 s deadline, never on the reader) writing
  `$STATE_DIRECTORY/diag/gorca-diagnostics-<UTC>.tar.zst` — the service cannot write `$HOME`
  under `ProtectSystem=strict` — and announces the path (`report.diagnostics`). Keep the newest
  5 bundles.
- Bundle contents: `manifest.toml` (format version, gorca revision, UTC time, creator, options,
  file list); `config/gorca.toml` and resolved keymap command names (config has no secrets by
  construction); `versions.toml` (gorca/rustc build info, GNOME Shell, Mutter, at-spi, speech
  backend + server version, kernel, session type); `state/session.toml`, `state/counters.toml`;
  `crash/*.toml`; `extensions.toml` (extension settings namespace/key names and value lengths,
  quirk profile name + active quirk rule names — no plugin KV values); extension fault/reset/
  disabled/degraded counts ride in `state/counters.toml`; `journal/gorca.log` (last 2000 lines
  of `journalctl --user -u gorca.service -o cat`, 2 s timeout, ≤ 1 MiB, included by default).
  The CLI and the daemon command never include `presentation.log` (say-all text, window titles):
  only a library caller may opt in through `BundleInput::presentation`, and secret-tainted
  entries are always `<secret>`. Bundles are created `0600` (tar entries `0600`, newly created
  parent directories `0700`) via a same-directory temp file, rename and parent fsync.
- Redaction rules in one module with tests (PR-8): allowlisted files/fields only; `$HOME` →
  `~`, user name and hostname → placeholders; no environment, argv, clipboard, speech history,
  undo buffers, `ext-settings` values, plugin/extension state; every text input passes the
  same function used for the journal lines (so the scripted password/say-all test can prove
  absence). "Nothing leaves the machine": no network, no upload, only the file the user asked
  for.

### 2.11 `disabled_quirks` status, and other recorded statuses

- **`disabled_quirks` (ADR-0008:130) is not implemented** on `main` (`m3b-m7b-impl.md:181`;
  C0 was closed 2026-12-19 without it). Decision: **out of 0.1 alpha, not a release
  blocker**; no config key is added now (it would need stable row ids across
  `gorca-sem-atspi` `quirks/*.toml` `name`s and the hard-coded `Toolkit` flags, plus a
  connector/fuse pass-through — a debugging escape hatch, not a survival feature). The
  diagnostics bundle lists the active quirk profile and rule names so a bad row can be
  identified in a report; safe mode is the 0.1 escape hatch for crash-causing behaviour. A
  future implementation names rows `<profile>/<rule name>` (e.g. `gecko/gecko.list-marker`)
  and `toolkit/<flag>`; recorded as owner question Q-2.
- **R4-2 (systemd scope cgroup grouping) and R4-3 (async `/proc` reads)** from Phase 1: still
  no completion record; not 0.1 alpha blockers; left in the backlog (not M11 work).
- **`systemd-coredump`** is not assumed (§2.4).
- **Soaks H5 and V5**: deferred by the owner (2026-12-19); not part of 0.1 exit criteria.

### 2.12 Slices (details and owned paths in `docs/reports/2026-12-19-architect-m11-plan.md`)

| Slice | Owner | Content | Depends on |
|---|---|---|---|
| S-1 | linux-platform-engineer | `crates/gorca-diag` (manifest, allowlist, redactor, probes, tar.zst, fixtures/tests) + workspace dep line | — |
| S-2 | rust-engineer | `gorca-config` schema v2, migration chain, save migrates + `upgraded_from`, backup trigger in `config_task`, corrupt matrix, `[report]` keys, presets, i18n, commands, `ext-settings` version | — |
| S-3 | rust-engineer | state layout, `session.toml`, safe mode wiring (skip ext/plugins/config), exit codes, restart/safe-mode notices | S-2 |
| S-4 | rust-engineer | sd_notify, liveness probes + watchdog thread, probe arms (reader/input/speech/drain/ext), panic capture, task supervisor, crash reports + rotation, test fault knobs | S-3 |
| S-5 | linux-platform-engineer | units (`gorca.service`, new `gorca-fallback.service`), `gorca-fallback`, `gorca-toggle`, `install-dev.sh`, `docs/platform/supervision.md`, `systemd-analyze verify` + transient-unit StateDirectory probe | S-2 (contract fixed here) |
| S-6 | rust-engineer + linux-platform-engineer | `gorca diag`, `gorca safe-mode status\|off` CLI wiring (rust) against S-1; in-daemon command path; announcement | S-1, S-3 |
| S-7 | linux-platform-engineer | harness: supervisor emulator, fallback stub owning the monitor name, H1–H4 runners in private session | S-4, S-5, S-6 |
| S-8 | rust-engineer | `counter.rs` periodic snapshot + presentation ring for opt-in bundle (event-kind ring lives in S-4) | S-3 |

## 3. Alternatives considered

1. **A parent supervisor process with a child reader** (gorca-supervisor spawns gorca, keeps
   speech and state warm, restarts the child). Rejected: doubles crash surface and sandbox
   rules, duplicates systemd's restart/start-limit/`OnFailure`, splits identity ownership,
   and buys nothing because the first focus re-read restores everything; systemd already
   survives the crash.
2. **In-process self-respawn / re-exec on stall** (`execve` self after watchdog). Rejected:
   a hung or corrupted process cannot be trusted to re-exec cleanly; an external supervisor
   is the only safe judge. Systemd abort+restart gives the same speed (200 ms) with a core
   where enabled.
3. **Watchdog by heartbeat counters only** (the existing `Heartbeat`/`LaneVerdict`). Rejected
   as the only signal: it misses a loop stuck while its queue is empty and gives no positive
   proof of turn; kept as log enrichment. Probe round-trip is the primary signal; systemd
   `WatchdogSec` the backstop.
4. **`systemd-coredump` as source of truth for native crashes.** Rejected as a dependency:
   not installed and cores disabled on the reference host (`|/bin/false`); used only as an
   optional evidence source in the bundle.
5. **Custom crash-upload/telemetry channel.** Rejected by PR-8: local file only.
6. **Safe mode as "retry normal once more"** or auto-exit after one clean run. Rejected: a
   crashing extension would be re-enabled on the next start and loop; sticky flag is
   predictable and explainable.
7. **Fallback via `orca --replace`.** Rejected: ID-3 — `--replace` SIGKILLs any `comm=orca`
   process and would fight a running instance; plain `orca` after gorca's death is sufficient.
8. **`gorca diag` writing to `$HOME` from the daemon.** Rejected: `ProtectSystem=strict`
   makes `$HOME` read-only; the in-daemon bundle goes to `$STATE_DIRECTORY/diag/`, the CLI
   (outside the unit) writes `$HOME` by default.
9. **Ext-settings KV values in the bundle** (for convenience). Rejected: values are
   arbitrary extension text (PR-8); names and lengths only.

## 4. Consequences

- Every state var gains 3 lines in the unit (`StateDirectory`, `ConfigurationDirectory`,
  `CacheDirectory`), fixing saves, profiles, ext settings and the plugin cache under the
  sandbox with no path move. The unit also gains `Type=notify`, `WatchdogSec=2`,
  `RestartMode=direct`, `RestartSec=200ms`, start limit, `OnFailure`, and two exit-code
  statuses.
- Restart budget: worst-case crash-to-speech = 200 ms (`RestartSec`) + cold start + speech
  connect + first focus re-read; budgets are 2 s ceiling / 1 s target (H1). Startup gets
  faster in safe mode (no WASM extensions/plugins).
- A deliberate `kill -9` of gorca now ends in the Orca handover (unit fails, no restart);
  stopping must use the toggle or `systemctl --user stop` — documented in the supervision
  page and the user guide.
- Reader lane panics stay in-process (up to 5 in 10 s, reset to `NoFocus`, "gorca restarted"
  spoken); the 6th exits 70 and the process restarts through systemd. All other core-task
  panics are fatal and restart through systemd; extension-host panics inside `catch_unwind`
  stay contained and do not write crash reports.
- Config: the first save after the upgrade creates `gorca.toml.bak-v1`; files from a newer
  schema are never rewritten. No old format is supported beyond the one-step v1→v2 chain.
- `gorca-diag` adds `tar` and `zstd` crates to a new leaf crate; build time grows once; no
  transport or tokio dependency, so `xtask deps` rules are unchanged.
- Bundle size stays small (no presentation text by default, journal truncated); the user can
  attach it to a report.
- Localized strings for five new notices/command help entries (en + ru) go through the
  catalogue; the fallback and toggle scripts stay unlocalized until M17.

## 5. Metrics / how to validate

Measured in a private headless session (`tests/harness/run-isolated.sh`: own buses, runtime
dir, `HOME`, state/config/cache dirs), release binary; conditions recorded (B-5 SPEC §7).
Faults are injected only into processes the harness started.

| ID | Stimulus → end | Gate |
|---|---|---|
| H1 | injected core panic (hook) and `SIGSEGV` to the harness-started PID → first SPEAK of re-read focus | ≤ 2 s ceiling, ≤ 1 s target (multi-repeat p99); "gorca restarted" spoken once; report file exists for the panic |
| H2 | 3 crashes in 60 s → fallback stub owns `org.gnome.Orca.KeyboardMonitor` | ≤ 5 s wall; announced once; no restart/name fight for 10 s; clean SIGTERM → no restart, no fallback |
| H3 | `GORCA_TEST_STALL=<lane>` for each of reader, input, speech, drain, ext, plus `GORCA_TEST_PLUGIN_TRAP=1` (three injected bounded `Fault::Trap` calls on the WASM extension slot) | detection ≤ 1 s; speech ≤ 2 s wall; report `kind = stall`; plugin trap stays in-process (slot reset/rebuild, disabled after three resets with one notice, degraded + fault counts in `state/counters.toml` and the command bundle) |
| H4 | fixture corpus: schema absent, v1 (comments, unknown keys, obsolete key), future schema, syntax error, binary, oversize, schema 0, profile v1, ext-settings | 0 startup failures; round-trip keeps comments/unknown keys; first save writes `.bak-v1` and `schema = 2`; newer schema save refused; 0 leaked keys |
| H6 | startup/safe-mode cycle in the supervisor emulator: 2 unclean exits in 60 s → safe mode; clean start stays safe while flagged; `session.safe_mode_off` restarts normal via exit 75; `--safe-mode`/`GORCA_SAFE_MODE=1` | safe mode has no extensions/plugins/profiles/dictionaries/symbols and the global file remains editable/savable, one announcement; sticky flag; exit 75 restarts without `OnFailure` (V-1) |
| H7 | scripted password entry + say-all, then panic report + `gorca diag` bundle and `gorca+ctrl+d` command bundle | password, document text, window title absent (0 hits); manifest/config positive control present; `ext-settings` values absent; `presentation.log` absent and manifest `presentation = false` (library-only opt-in keeps secret samples `<secret>`); 0600/0700 modes; journal captured and redacted |
| H8 | `systemd-analyze --user verify` on both units; transient `systemd-run --user` unit with `ProtectSystem=strict`, `PrivateUsers=yes`, a unique `StateDirectory=` name writing a file; `StateLayout::resolve` unit tests | verify clean; file written under the sandbox in `$STATE_DIRECTORY`; resolve priority matrix green |
| H9 | 12 crash reports written by scripted crashes | newest 10 kept, each ≤ 64 KiB, 0600; no payload text |
| M1 | cold start on the reference host: exec → `READY=1`, exec → first SPEAK | READY p99 ≤ 300 ms; first SPEAK p99 ≤ 1 s (H1 budget) |
| M2 | watchdog overhead: probe rounds during K2 and L1h | Δp99 ≤ 0.1 ms (within noise) and 0 false aborts across the gate suite including L3-50k storms |
| M3 | `gorca diag` and the command bundle | CLI ≤ 2 s, ≤ 5 MiB typical, valid `.tar.zst`; command ≤ 10 s deadline, announcement carries the path |
| M4 | 8 h/72 h soaks | not run for 0.1 (owner, 2026-12-19); H5/V5 stay M20 gates |

Exit criteria for 0.1 alpha (excluding soaks): H1–H9, M1–M3 green; per-actor fault matrix
(reader, input, speech, drain, ext) records the expected transition; the full Rust gate
(`fmt`, `clippy --all-targets -D warnings`, `cargo test`, `xtask deps/strings/secret/legacy/
env/entry`) and Phase 2 gates (K2, K4, L1h) pass without regression; owner checklist M11
(toggle off/on, `gorca diag`, safe mode forced on/off) passes; unit and script changes are in
`contrib/systemd/` and `tools/` for the install slice.
