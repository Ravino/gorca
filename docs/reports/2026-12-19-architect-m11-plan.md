# M11 implementation plan — supervision, crash recovery, diagnostics, safe mode

Date: 2026-12-19. Author: architect. Status: plan for the 0.1 alpha layer
("survives itself and installs"). Decisions and rationale: `docs/adr/0013-supervision-and-diagnostics.md`
(Proposed). Scope: 0.1 alpha only; no 8 h/72 h soak gates; plain binary at `/usr/local/bin/gorca`,
no apt repo; speech through the speech-dispatcher compatibility backend.

## 1. Starting point on `main` (verified 2026-12-19)

| Area | Today | Gap M11 closes |
|---|---|---|
| Unit | `contrib/systemd/gorca.service`: `Type=simple`, `Restart=on-failure`, `RestartSec=1`, `RestartPreventExitStatus=SIGKILL`, `ProtectSystem=strict`, no writable dirs | `Type=notify`, `WatchdogSec=2`, `RestartMode=direct`, `RestartSec=200ms`, start limit 3/60 s, `OnFailure=gorca-fallback.service`, `StateDirectory/ConfigurationDirectory/CacheDirectory=gorca`, exit-code 75 |
| Watchdog | `gorca-rt/src/watchdog.rs` (`Heartbeat`, 250 ms/2 s) unused; `supervisor.rs` `RestartTracker` unused | probe round-trip lanes, OS-thread + systemd backstops, ≤ 1 s detection |
| Panics | `TaskSet` captures `JoinError::is_panic`; `Core::run` returns `CoreError::TaskPanicked` / `ReaderLaneDied`; `reader_lane` restarts 5/10 s then cancels `dead` | fatal-path crash reports, task supervisor, capture-only hook |
| Config | `SCHEMA = 1`, `MIGRATIONS = []`, `load` migrates in memory, `save` ignores migrations, no backup; corrupt files already degrade | v2 chain, save migrates, `.bak-v<N>`, fixture matrix |
| State | `ext-settings.toml` under `$XDG_STATE_HOME/gorca`, no version; `session.toml`/crash/counters absent | `StateLayout`, record, crash dir, rotation, version stamp |
| Safe mode | none | trigger, minimal wiring, leaves via command/CLI |
| Diagnostics | `--bench-present-log` only | `crates/gorca-diag`, `gorca diag`, `session.save_diagnostics` |
| Fallback | none | `gorca-fallback.service` + script, toggle update |
| Quirks | `disabled_quirks` not implemented (`m3b-m7b-impl.md:181`) | recorded out of 0.1 (ADR-0013 §2.11), no code |

Facts that constrain the design: `systemd-coredump` not installed and
`/proc/sys/kernel/core_pattern = |/bin/false`; systemd 257 (has `RestartMode=direct`,
directory options); Orca `--replace` SIGKILLs `comm=orca` (ID-3); `orca`, `spd-say`,
`journalctl` exist; `/usr/local/lib/gorca/extensions` and `/usr/local/bin/gorca-toggle` are
the 0.1 install paths (`docs/reports/2026-12-19-linux-platform-engineer-install-cleanup.md`).

## 2. File ownership (disjoint)

**rust-engineer** (daemon/core/rt/config):
- `crates/gorca-rt/src/{lib.rs, watchdog.rs, trace.rs(new)}` — event-kind ring, probe handle type.
- `crates/gorca-config/src/{lib.rs, settings.rs, load.rs, save.rs}`, `crates/gorca-config/presets/*.toml`,
  new `crates/gorca-config/tests/fixtures/*` — schema 2, migrations, report keys, save result.
- `crates/gorca-core/src/commands/{table.rs, spec.rs}` and `crates/gorca-core/src/runtime.rs` —
  three commands, reader probe arm, reader-death notice hook.
- `crates/gorca-daemon/src/{main.rs, lib.rs, cli.rs, wire.rs, input.rs, config_task.rs,
  state.rs(new), crash.rs(new), liveness.rs(new), notify.rs(new), safe_mode.rs(new),
  diag.rs(new)}`, `crates/gorca-daemon/Cargo.toml` — wiring, CLI, probes, crash, liveness,
  safe mode, diag glue, periodic counters + presentation ring.
- `crates/gorca-speech/src/{lane.rs, lib.rs}` — speech lane probe arm / stall hook.
- `crates/gorca-ingress/src/*` or the connector drain task (whichever owns the drain loop) —
  drain probe arm; `crates/gorca-ext-host/src/lib.rs` + `crates/gorca-plugin-host/src/*` —
  ext/plugin probe arm and fault counter.
- `crates/gorca-i18n/catalog/{en,ru}/{notices,commands}.msg` — new messages (en + ru) and
  command help.
- `crates/gorca-ext-host/src/kv.rs` — `version = 1` in `ext-settings.toml`.

**linux-platform-engineer** (units, XDG state, diagnostics crate, platform probes):
- Root `Cargo.toml` — only the `[workspace.dependencies]` line `gorca-diag = { path = "crates/gorca-diag" }`.
- `crates/gorca-diag/{Cargo.toml, src/lib.rs, src/redact.rs, src/bundle.rs, src/probes.rs,
  src/manifest.rs, tests/*}` — new std-only crate (`tar` + `zstd`).
- `contrib/systemd/gorca.service`, `contrib/systemd/gorca-fallback.service` (new),
  `contrib/systemd/gorca-identity.service` (only if needed).
- `tools/gorca-toggle.sh`, `tools/gorca-fallback.sh` (new), `tools/install-dev.sh` (paths and
  copies), `tools/platform-probes/sdnotify_probe.py` (new).
- `docs/platform/supervision.md` (new: sd_notify, exit codes, unit contract, state layout,
  fallback, toggle, host prerequisites/limitations, coredump note).
- `tests/harness/supervisor.py` (new: restart/start-limit/OnFailure emulator),
  `tests/harness/fallback_stub.py` (new: owns the monitor name on the private bus), and the
  H1–H9 runner script `tests/harness/run-m11.sh` (new).

**Not in this round:** ADR + this report + `docs/decisions.md` (architect); user checklist
`docs/plan/checklists/M11.md` and the formal e2e gates (test-engineer, follow-up); reviewer.

Shared-file rule: only the owner listed touches a file; if a cross-crate change is needed
(e.g. core needs a `gorca-diag` type), it goes through a function in the owner's crate, never
a second edit.

## 3. Slices

### S-1 — `gorca-diag` crate and redaction (linux-platform-engineer)
No dependencies; start first.
- API sketch (frozen for S-6):
  ```rust
  pub struct BundleInput<'a> {
      pub state_dir: PathBuf, pub config_dir: PathBuf, pub out: PathBuf,
      pub created_by: CreatedBy,              // Cli | Command
      pub journal: bool,                      // --no-journal
      pub presentation: Option<&'a [PresentSample]>, // Some only with --with-presentation-log
      pub counters_toml: Option<&'a str>,     // live snapshot when called from the daemon
      pub versions: Versions,                 // filled by collect_versions()
  }
  pub struct PresentSample { pub text: String, pub secret: bool }
  pub fn collect_versions(get: &dyn Fn(&str) -> Option<String>) -> Versions;
  pub fn write_bundle(input: &BundleInput<'_>) -> Result<BundleSummary, DiagError>;
  pub mod redact { pub struct Redactor { .. } pub fn redact(text: &str, r: &Redactor) -> String }
  ```
- Bundle layout (exact): `manifest.toml`, `config/gorca.toml`, `config/keymap.toml` (resolved
  command names only), `versions.toml`, `state/session.toml`, `state/counters.toml`,
  `crash/report-*.toml`, `extensions.toml`, `journal/gorca.log`, optional
  `presentation.log`. `.tar.zst`, written to a temp file next to `out` then renamed.
- Allowlist only: unknown files never included; `ext-settings.toml` values excluded (only
  `extension.toml`-style list of namespace/key/length is produced from a helper call, not by
  reading the file content raw). Host probes (`uname`, GNOME Shell/Mutter/at-spi versions via
  `gdbus`/`dpkg` or `gnome-shell --version`, speech backend version) each bounded to 500 ms
  with a spawned child that is killed on timeout; no network.
- Redaction rules R1–R6 from ADR-0013 §2.10 implemented in `redact.rs`; `$HOME` → `~`,
  user/host → placeholders; secret-tainted presentation always `<secret>`.
- Tests: unit tests for each rule and for an allowlist violation (a planted secret file in
  `state_dir` must not appear); bundle round-trip (untar via `tar` crate dev-dep or a tiny
  reader; check file list, sizes, manifest); a "no network" check (no socket imports).
- Done when `cargo test -p gorca-diag` and `cargo xtask deps` pass.

### S-2 — config schema v2, migration, backup, report keys, commands, ext-settings version (rust-engineer)
No dependencies; start in parallel with S-1.
- `gorca-config`: `SCHEMA = 2`; `migrate_1_to_2` pure (stamps schema; future steps documented
  with the golden fixture pattern); `load` unchanged behaviour plus the v2 fixture; `save`
  returns `SaveResult { text, upgraded_from: Option<u32> }` and runs migrations on the
  original doc before `set`/overlay; profiles writer uses the same chain; `save` still refuses
  newer schema.
- `ReportSettings`: `restart: RestartReport` (`Off|Once|Always`, default `Once`),
  `safe_mode: bool` (true), `diagnostics: bool` (true); rows in `SETTINGS`, `Overlay`,
  `SettingsPatch`, defaults TOML and the "every key changes Settings" test.
- Commands (table + spec + handlers in core): `session.save_diagnostics` (`ContextMask::ANY`),
  `session.safe_mode_off` (`ANY`), `report.restart_toggle`, `report.safe_mode_toggle`,
  `report.diagnostics_toggle`; help MsgIds en+ru. Presets: bind `gorca+ctrl+d =
  session.save_diagnostics`, `gorca+ctrl+shift+d = session.safe_mode_off` in all four presets
  (no collision today; the duplicate-chord test enforces it).
- i18n messages: restart, restart-after-error, safe-mode entry/leave, diagnostics-saved
  (with path), command help; ru entries pass on the existing native-review note.
- `ext-host kv.rs`: `version = 1` top-level integer on flush; load accepts absent/1, ignores
  newer with a warning (non-table top-level item already skipped).
- Tests: migration golden v1→v2; comments/unknown/obsolete keys kept; backup trigger is
  daemon-side (S-3); corrupt/oversize/schema 0/future fixtures (H4); presets parse; `xtask
  strings` clean.
- Done when `cargo test -p gorca-config -p gorca-core -p gorca-ext-host`, `cargo xtask
  strings`, `cargo xtask legacy` pass.

### S-3 — state layout, session record, safe mode, exit codes, recovery notices (rust-engineer)
Depends on S-2 (report keys, messages). Files: `state.rs`, `safe_mode.rs`, `main.rs`, `lib.rs`,
`cli.rs`, `config_task.rs`.
- `StateLayout::resolve` (flag `--state-dir=PATH` > `STATE_DIRECTORY` (first component) >
  `XDG_STATE_HOME/gorca` > `HOME/.local/state/gorca`; same for config and cache with
  `CONFIGURATION_DIRECTORY`/`CACHE_DIRECTORY`); unit tests for the priority matrix; config
  default path and `--ext-settings` default use it.
- `session.rs` (inside `state.rs`): read/write `session.toml` atomically; boot_id from
  `/proc/sys/kernel/random/boot_id`; phase transitions `running → stopping → stopped`;
  prune failures older than 60 s; safe-mode rules; corrupt file → fresh record + log warning.
- `main.rs`: resolve state dir before runtime; panic capture install for daemon only; map
  `CoreError::ReaderLaneDied | TaskPanicked` to exit 70; `Exit::Restart` → 75; SIGTERM/SIGINT
  write `stopping` before `shutdown.cancel()` and `stopped` before exit 0.
- Safe mode wiring in `run_inner`: skip `wire_ext` (native policies wire as today), skip
  `wire_plugins`, config = `load(None, presets)` (no user file/profiles); announce once
  (`report.safe_mode`); `session.safe_mode_off` clears flag, announces leave, exits 75;
  `gorca safe-mode status|on|off` CLI.
- Restart notice: if previous phase was unclean, enqueue the notice once before the first
  presentation (`report.restart`: `once` default; `always` also on clean start).
- Backup on save: `config_task::write_step` for global and profile files writes
  `<file>.bak-v<old>` (original bytes, fsynced, create-if-absent) when `upgraded_from` is
  `Some(old)`.
- Done when `cargo test -p gorca-daemon` (state/config_task unit tests) passes.

### S-4 — sd_notify, liveness watchdog, panic capture, crash reports, task supervisor (rust-engineer)
Depends on S-3 (state dir, crash dir) for integration; `notify.rs`, `crash.rs` can be written
alongside S-3.
- `notify.rs`: parse `NOTIFY_SOCKET` (path and `@abstract` via `SocketAddrExt`), `WATCHDOG_USEC`
  (factor 4; honor `WATCHDOG_PID`), no-op when unset; `ready()`, `watchdog()`, `stopping()`,
  `status()`; unit tests with a temp Unix datagram socket.
- `liveness.rs`: `LaneId::{Reader, Input, Speech, Drain, Ext}`; `ProbeHandle` (oneshot
  reply). One tokio task every 250 ms sends probes to all registered lanes with a 250 ms
  timeout, collects results, sends `WATCHDOG=1` after a fully healthy round, writes one
  `drain`/`reader`/... stall log on the first miss, on the second consecutive failed round
  writes a `stall` crash report and `std::process::abort()`s. OS thread checks the round stamp
  every 50 ms and aborts after 1000 ms without a completed round (writes `stall` report,
  lane = `runtime`).
- Probe arms: reader loop (biased first arm of the inbox select), input lane loop, speech lane
  pump, drain task, ext/plugin host worker. Each must answer without touching app IPC or
  waiting on a lock held by a potentially stuck path; priority in `select!` so event storms
  do not starve probes. Per-app actors are not probed.
- `crash.rs`: capture-only panic hook (location, payload ≤ 512 B, backtrace ≤ 64 frames /
  32 KiB, thread, counter) in a bounded global; `write_report(dir, CrashKind, extra)`; TOML
  file `crash/report-<UTC>-<pid>.toml` ≤ 64 KiB, 0600, fsync; rotate newest 10. `EventRing`
  in `gorca-rt/src/trace.rs` (lock-free u16 kinds, last 256, snapshot); record kinds at
  ingress/present/bind/etc. never payloads.
- Task supervisor: the daemon's `TaskSet` gets a watcher via `join_next()` during run;
  `TaskExit::Panicked` or unexpected `Completed` for a core task → report + exit 70. Outer
  `main` wraps `block_on` in `catch_unwind` → report + exit 70. `ReaderLaneDied` → report +
  exit 70; in-process reader restarts emit the restart notice (ADR-0001 §6.5) and a counter.
- Test-only knobs parsed in `Options::with_env`: `GORCA_TEST_STALL=<lane>[:ms]`,
  `GORCA_TEST_PANIC=<lane>`, `GORCA_TEST_PLUGIN_TRAP=1`.
- Done when unit tests (probe timeout/abort decision, ring, report writer, rotation, notify
  framing) pass and `GORCA_TEST_STALL=reader` in a private run aborts ≤ 1 s.

### S-5 — systemd units, fallback, toggle, platform probes, docs (linux-platform-engineer)
Depends on the contract in ADR-0013 §2.1/2.6 (fixed); can run beside S-2..S-4.
- `contrib/systemd/gorca.service` exactly as ADR-0013 §2.1 (`ExecStart=/usr/local/bin/gorca
  --speech=auto --impersonate-orca`; `install-dev.sh` rewrites `ExecStart` with `GORCA_BIN` or
  keeps its path logic; no `--ext-dir` needed because `default_ext_dirs` already has
  `/usr/local/lib/gorca/extensions`; keep the dev `--ext-dir` note if the dev tree needs it).
- `contrib/systemd/gorca-fallback.service`; `tools/gorca-fallback.sh` (no `--replace`; test
  override `GORCA_FALLBACK_READER` absolute path; announce via `spd-say` 5 s timeout +
  `notify-send`; missing reader → speak and exit 1). `install-dev.sh` installs both scripts
  and units, and warns about the safe-mode/fallback paths.
- `tools/gorca-toggle.sh`: fallback-active → stop `gorca-fallback.service`, `reset-failed
  gorca.service`, start; gorca active → stop; neither → `reset-failed` + start. Still uses
  `spd-say`/`espeak-ng` + `notify-send`. Never kills Orca by name.
- `tools/platform-probes/sdnotify_probe.py`: a tiny datagram listener for `NOTIFY_SOCKET`
  to observe readiness/watchdog/stopping from a private-run gorca; plus a transient
  `systemd-run --user` probe with a **unique** `StateDirectory=gorca-m11probe-<rand>` and
  `ProtectSystem=strict`/`PrivateUsers=yes` writing one file, then removing that unique
  directory (never touches live state; no live gorca unit).
- `docs/platform/supervision.md`: sd_notify protocol, exit-code table, unit properties and
  why, state layout, fallback and toggle behavior, `kill -9` caveat, graceful `stop`,
  systemd-coredump limitation, systemd ≥ 254 requirement (257 on Debian 13), verification
  checklist.
- Done when `systemd-analyze --user verify contrib/systemd/gorca.service
  contrib/systemd/gorca-fallback.service` is clean and the probe passes.

### S-6 — `gorca diag` and safe-mode CLI wiring (rust-engineer + linux-platform-engineer)
Depends on S-1, S-3. rust-engineer edits `cli.rs`/`main.rs`/`diag.rs`; LPE owns the crate.
- `gorca diag [--out PATH] [--with-presentation-log] [--no-journal]`: resolves state/config,
  calls `collect_versions` + `write_bundle`, prints the path; default out
  `$HOME/gorca-diagnostics-<UTC>.tar.zst`; exit 1 on error.
- Command path `session.save_diagnostics`: builds `BundleInput` with a live counters snapshot
  and the optional presentation ring on a `spawn_blocking` thread under a 10 s deadline,
  writes `$STATE_DIRECTORY/diag/gorca-diagnostics-<UTC>.tar.zst`, keeps newest 5, announces
  the path (`report.diagnostics`) on the speech lane; never blocks the reader.
- Periodic `counters.toml` writer (10 s, atomic, ≤ 64 KiB) and `PresentationRing` (last 256
  samples with secret taint from the existing secret mark; no disk writes) live in S-8/S-6.
- Done when `gorca diag` on a private state dir produces a valid bundle and the command
  produces one and announces the path.

### S-7 — harness: supervisor emulator, fallback stub, H1–H9 runners (linux-platform-engineer)
Depends on S-4, S-5, S-6.
- `tests/harness/supervisor.py`: spawns gorca inside a private session (run under
  `tests/harness/run-isolated.sh`), implements the unit policy (restart on non-zero/non-SIGKILL
  with 200 ms delay, burst 3 per 60 s, then run fallback), records exit codes/timestamps and
  reads the fake speech server SPEAK lines + a `NOTIFY_SOCKET` datagram log.
- `tests/harness/fallback_stub.py`: requests `org.gnome.Orca.KeyboardMonitor` on the private
  session bus (`DoNotQueue`/`ReplaceExisting`? plain `RequestName(0)` like gorca), records
  ownership and speaks one line to the fake speech server; used as `GORCA_FALLBACK_READER`.
- `tests/harness/run-m11.sh` + per-gate scripts: H1 (SIGSEGV and `GORCA_TEST_PANIC`), H2,
  H3 per-lane matrix, H4 (config fixtures via cargo tests + one private daemon start), H6
  safe-mode cycle with the emulator, H7 redaction (password + say-all + diag), H8 (unit
  verify/probe), H9 rotation; M1 cold start and M2 probe overhead (reuse K2/L1h runners).
- Every runner uses unique private dirs/buses and kills only its own PIDs/process groups.

## 4. Dependencies and order

```
S-1 (LPE) ──────────────┐
S-2 (rust) ── S-3 (rust) ── S-4 (rust) ──┐
S-5 (LPE, contract-fixed) ───────────────┼── S-6 ── S-7
S-8 (rust, counters/ring) ───────────────┘
```

- First wave: S-1 (LPE), S-2 (rust), S-5 (LPE, unit/probe only after contract).
- Second: S-3, then S-4; S-6 after S-1 and S-3.
- Third: S-7 runners and the measured gates; then reviewer, then the owner checklist.

## 5. Verification commands

Builds/gates (source `. ./env.sh` first; one cargo build per agent at a time):
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test -p gorca-config -p gorca-core -p gorca-daemon -p gorca-rt -p gorca-diag -p gorca-ext-host`
- `cargo test --workspace` (before declaring done, per `/gate`)
- `cargo run -p xtask -- deps`, `strings`, `secret`, `legacy`, `env`, `entry`
- `systemd-analyze --user verify contrib/systemd/gorca.service contrib/systemd/gorca-fallback.service`

Private session (no live desktop/bus; use `/live-test` rules):
- `tests/harness/run-isolated.sh -- tests/harness/run-m11.sh H1` (and H2, H3, H6, H7, H8, H9)
- `tests/harness/run-isolated.sh -- bash` for the `sdnotify_probe.py` and supervisor runs
- M1 cold start: `tests/harness/run-m11.sh M1` (20 repeats, release binary, conditions recorded)
- M2: existing K2/L1h runners with `GORCA_LIVENESS=1` default; compare p99 with the same tree
  before/after the probe wiring; also run the L3-50k storm to show 0 false aborts
- Never run the live `gorca.service`; never own `org.gnome.Orca.KeyboardMonitor` on the live
  bus; never signal gnome-shell/mutter/Orca/dbus/pipewire.

## 6. Exit criteria for 0.1 alpha (no soaks)

1. ADR-0013 status settled (Proposed→Accepted after review/owner; Q-1/Q-2 answered) and the
   `docs/decisions.md` row present.
2. H1 (ceiling 2 s, target 1 s, notice once), H2 (≤ 5 s, once, no fight, clean stop safe),
   H3 (detection ≤ 1 s, speech ≤ 2 s, per-lane matrix incl. plugin trap staying in-process),
   H4 (0 startup failures, comments/unknown keys, `.bak-v1`, future-schema refusal),
   H6 (safe-mode cycle + exit 75), H7 (0 leaked strings), H8 (unit verify + StateDirectory
   sandbox probe), H9 (rotation) all green with results kept.
3. M1 cold start READY p99 ≤ 300 ms, first SPEAK p99 ≤ 1 s; M2 probe overhead Δp99 ≤ 0.1 ms
   and 0 false aborts across the gate suite; M3 bundle CLI ≤ 2 s / ≤ 5 MiB, command ≤ 10 s
   deadline with announced path.
4. Phase 2 gates (K2, K4, L1h, L3-50k) pass without regression; full Rust gate and xtask
   rules pass.
5. Unit/script/doc changes are in `contrib/systemd/`, `tools/`, `docs/platform/supervision.md`
   ready for the 0.1 install slice (`/usr/local/bin/gorca`, `/usr/local/bin/gorca-toggle`,
   `/usr/local/bin/gorca-fallback`, `/usr/local/lib/gorca/extensions`).
6. Owner checklist M11 (toggle off/on, `gorca diag` from a terminal, `GORCA_SAFE_MODE=1`
   start and leave, extension setting survives a service restart) passes; M6/M8/M9
   checklists remain separate (C0).
7. Explicitly not required: 8 h/72 h soaks (H5, V5), `disabled_quirks`, R4-2/R4-3,
   systemd-coredump.

## 7. Risks and open questions for the owner

- **Q-1 (exit 75 + `RestartMode=direct`)**: `SuccessExitStatus=75` + `RestartForceExitStatus=75`
  is expected to restart without firing `OnFailure`; verified in S-5/S-7 (transient unit +
  emulator). If systemd fires `OnFailure` on 75, fallback: the CLI restarts the unit via
  `systemctl --user restart gorca.service` and the command asks the user to toggle; no
  behavior change for crashes.
- **Q-2 (`disabled_quirks`)**: recommend deferring out of 0.1 (ADR-0013 §2.11); if the owner
  wants it in 0.1, add a post-0.1 slice with row ids `<profile>/<rule name>`, touching
  `gorca-config`, `gorca-fuse`, `gorca-sem-atspi`, connector + doc source.
- **Q-3 (in-daemon bundle path)**: the command writes `$STATE_DIRECTORY/diag/` and speaks
  that path (the service cannot write `$HOME` under `ProtectSystem=strict`); the CLI keeps
  `~/gorca-diagnostics-<UTC>.tar.zst`. Confirm the spoken path is acceptable for the "gorca,
  save diagnostics" wording.
- **Q-4 (new report fields)**: `report.restart` (`off|once|always`, default `once`),
  `report.safe_mode` (bool, true), `report.diagnostics` (bool, true); quick toggles exist as
  commands, not bound in presets (same as `report.list_item_count_toggle`). Confirm defaults.
- **Q-5 (toggle from fallback)**: pressing Super+Alt+G while `gorca-fallback.service` is
  active stops that unit and starts gorca (user intent to return). An Orca started outside our
  fallback unit is never touched; gorca then queues for the monitor name (ID-1). Confirm.
- **Risk: `kill -9`/OOM** ends in the Orca handover because `RestartPreventExitStatus=SIGKILL`
  is kept (ID-3); documented; the toggle/`systemctl stop` is the supported stop.
- **Risk: probe overhead under event storms** — probe arms must be biased-first and lock-free;
  M2 measures it; if a lane's probe can wait behind a long lock, that lane's design must be
  fixed rather than the threshold raised.
- **Risk: crash-report text leakage** — the panic hook captures payloads; the invariant "no
  user text in panic/assert messages" is existing convention, enforced by review + H7; a
  lint extension in `xtask secret` is a follow-up, not part of M11.
- **Risk: systemd version** — `RestartMode=direct` needs ≥ 254; Debian 13 has 257; unit is
  GNOME/Debian-targeted for 0.1 and the requirement is documented in
  `docs/platform/supervision.md`.
- Not verified in this design: live behavior of `OnFailure`/exit-75 combinations was read from
  systemd.service(5)/systemd.unit(5) on this host, not run against a live unit; S-5/S-7 are
  the verification.
