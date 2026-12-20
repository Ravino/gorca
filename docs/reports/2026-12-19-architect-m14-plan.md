# M14 implementation plan — `org.gorca.Control1` and `gorca-settings`

Date: 2026-12-19. Author: architect. Status: plan for 0.2 Alpha 2
(`docs/reports/2026-12-18-architect-anamnesis-roadmap.md`). Decision and contract:
`docs/adr/0011-settings-control-boundary.md` (Proposed; §2.3 is the frozen wire contract).
Scope: the live control boundary and the accessible settings app. No redesign of PresIr/FUSE/
fact-api/speech/input contracts; no new Rust crate; no soaks; no live session in any test;
backward compatibility not required (schema 4 breaks cleanly from 3).

**M13 is in flight** and owns, until it merges: `gorca-config/src/{settings,load,patch,save}.rs`
and `profiles/{file,ext_manifest,build}.rs`, `gorca-core/src/commands/{state,handlers,table}.rs`
and `reader.rs`, `gorca-speech/src/{lane,cue,fake}.rs`, `gorca-core/src/quick.rs`,
`gorca-output-api/src/cue.rs`, `gorca-speech-ssip/src/lib.rs`, `gorca-speech-voicego/src/lib.rs`,
`gorca-daemon/src/{lib,main,cli,config_task,dict_cli}.rs`, catalogs, schema 3. M14 Rust slices
that touch those files wait for that merge (or a worktree stacked on the M13 branch, rebased
once). S-0 and S-6 run immediately in parallel (new paths only). CF-8: the schema bump 3 → 4
(S-1) is serialised after M13's schema 3.

## 1. Starting point on `main` (verified 2026-12-19)

| Area | Today | Gap M14 closes |
|---|---|---|
| Control surface | none; no `org.gorca.Control1` owner or object | daemon-owned session-bus object `/org/gorca/Control1`; typed interfaces; auth, rates, deadlines; read paths from existing cells |
| Settings state | `ProfileSnapshot` + `ProfileCell` + `ArcSwap<Settings>` (`runtime.rs:567-572`); `SettingDef`/`SettingsPatch`; `plan_edit` PE-1 focused-app edits (`profiles/edit.rs:269`); `save.rs` `set_keys`/`remove_keys`/`set_profile_enabled` | explicit-target edits (`global`/`profile:<id>`), removals and profile deletions in deltas, save/revert plans for them, schema metadata (labels, helps, flags, bounds, option labels) |
| Catalog / text | `crates/gorca-i18n` catalogs by area; settings diagnostics and `print-default` are English literals (ADR-0010 gap); `DESCRIPTION` table in `settings.rs` | new `settings.msg` en+ru (labels, helps, sections, options, diagnostics, command/cue labels); `DiagMsg` code+args resolved per request `lang`; `xtask strings` covers `apps/gorca-settings` |
| Config task | single writer; save/reload/`SaveProfiles`/`SaveInputProfile`/`Prewarm` (`config_task.rs:1097,1187`); inotify; `WRITE_DEADLINE` | save completion routed to a Control1 reply; bounded serialized content-edit queue (dictionaries, symbols, keymap) with `save-pending` rule |
| Dictionaries/symbols/cues | ADR-0017 being implemented: engine, files, `gorca dict`, watchers, `CueId` extension, `theme_names()`; not merged yet | Control1 `Dictionaries`/`Symbols` on the same engine and writer; `Speech.Cues`/`PlayCue` from `CueId`; `Speech.OpenSpeechViewer` |
| Speech | `SpeechClient` (`gorca-output-api/src/speech.rs:253-273`) has no voice listing; 4 implementors; lane calls `submit` at `lane.rs:849`; history/secret/echo filter in `quick.rs:352-413` | optional voice query (`LIST SYNTHESIS_VOICES`) cached off-lane; opt-in fd JSONL viewer fed by a lane tap gated by the Reader's private-id verdict |
| Extensions | `ExtSchema` rows, manifest `label`/`help` parsed and dropped (`ext_manifest.rs:262-265`); `wire_ext` skips `SHELL_EXT`/`TERMINAL_EXT` (`wire.rs:338,365-368`); plugins CLI-owned (TP-5) | `ext.<id>.*` rows in schema with optional sanitized labels; `extensions.disabled` (schema 4, restart apply); plugins listed read-only, enable refused |
| GUI / CLI | no `gorca-settings`; `gorca` CLI offline only (`cli.rs:356,1051`); presets free of `gorca+ctrl+comma` | `gorca-settings` (Python 3 + PyGObject, GTK 4.18 + libadwaita 1.7, generated from schema); `gorca ctl` live CLI; `gorca settings`; `settings.open` command |
| Constraints | systemd unit `ProtectSystem=strict`, `ConfigurationDirectory=gorca`; no gtk4-rs/libadwaita cargo crates offline, no pkg-config headers; system PyGObject GTK4/Adw works; refs offloaded | plain-binary install of one script + `.desktop` + catalogs; no new crates; nothing in Control1 needs out-of-unit paths |

`gorca+ctrl+comma` is unbound in all four presets (`presets/{nvda,orca}-{desktop,laptop}.toml`).

## 2. File ownership and parallel split

**Arm A — Rust control surface (rust-engineer, one worker, sequential slices):**
- `crates/gorca-config/src/control.rs` (new: control metadata, target parsing, explicit-target
  edit/reset plans, profile CRUD plans), `src/{settings.rs, load.rs, patch.rs, save.rs, lib.rs}`,
  `src/profiles/{mod.rs, edit.rs, snapshot.rs, resolve.rs, file.rs, ext_manifest.rs, build.rs}`,
  `tests/migration.rs`, `tests/fixtures/*`.
- `crates/gorca-core/src/commands/control.rs` (new), `commands/{mod.rs, state.rs, handlers.rs,
  profiles.rs, table.rs}`, `reader.rs`, `runtime.rs`, `quick.rs` (shared filter extraction),
  `viewer.rs` (new, `ViewerGate`).
- `crates/gorca-speech/src/tap.rs` (new), `src/lane.rs` (tap), `src/failover.rs` (voice query
  delegation), `crates/gorca-output-api/src/speech.rs` (additive voice types + defaulted method),
  `crates/gorca-speech-ssip/src/lib.rs`, `crates/gorca-speech-voicego/src/lib.rs` (voice query).
- `crates/gorca-daemon/src/control.rs` (new; may be `control/{mod,wire,auth,limits,views,
  dict,commands,speech,extensions,viewer,edit}.rs`), `ctl_cli.rs` (new), `state_launch.rs`
  (new: one launch function for `gorca settings` and `DaemonRequest::OpenSettings`),
  `dict_files.rs` (new, shared by `dict_cli.rs` and Control1), `src/{lib.rs, main.rs, cli.rs,
  config_task.rs, wire.rs, dict_cli.rs}`, `Cargo.toml` (`rustix` features `["fs","net"]`,
  `serde_json = { workspace = true }`; **no new crate**), `crates/gorca-config/src/presets/
  {nvda,orca}-{desktop,laptop}.toml` (`settings.open` chord).
- `crates/gorca-i18n/catalog/{en,ru}/settings.msg` (new), `crates/gorca-i18n/src/*` only if the
  build needs registering, `xtask/src/strings.rs` (scan `apps/gorca-settings`).

**Arm B — settings app (python-engineer, starts immediately, new paths only):**
- `apps/gorca-settings/**` (new top-level directory: a shipped non-Rust application; `crates/` is
  the cargo workspace and `tools/` is development tooling): `gorca-settings` launcher script,
  `gorca_settings/{app,control,schema,rows,i18n}.py`, `pages/{general,speech,echo,verbosity,
  keyboard,profiles,dictionaries,symbols,cues,extensions,diagnostics,advanced}.py`,
  `i18n/{en,ru}.msg`, `org.gorca.Settings.desktop`, `org.gorca.Control1.xml` (shipped
  introspection XML), `tests/{fake_control.py, test_schema_render.py, a11y_audit.py,
  keyboard_walk.py}`.
- `tools/install-dev.sh` (install/uninstall the app, launcher, desktop file, catalogs),
  `docs/user-guide/install.md` (runtime packages note, coordinate in S-8 if touched).

**Arm C — spike (linux-platform-engineer):** `tests/settings/p13_activation.py` (new),
report `docs/reports/2026-12-19-platform-p13-activation.md` (private headless Shell only).

**Arm D — validation (S-8: test-engineer, perf-engineer, tech-writer, reviewer):**
`tests/settings/**` (e2e scripts, `read_by_gorca.py`, introspection diff),
`crates/gorca-bench/benches/control.rs` (new), `docs/platform/org.gorca.Control1.md`,
`docs/plan/checklists/M14.md` (en/ru columns), `docs/user-guide/settings.md` (new),
`docs/config-reference.md`, review reports.

Shared-file rule: only the listed owner touches a file; any contract change to ADR-0011 §2.3 is
made by the architect in the ADR first. `crates/gorca-daemon/src/lib.rs` is Arm A only;
`tools/private-session.sh` is never edited. No new crate, no Cargo.lock new package versions.

**Parallel schedule with two implementers:**
- **Wave 0 (now, while M13 closes):** Arm B S-6 against `apps/gorca-settings/tests/fake_control.py`
  (implements ADR-0011 §2.3 with a fixture schema); Arm C S-0. Both touch no M13 file.
- **Wave 1 (after M13 merges):** Arm A S-1 → S-2 → S-3 → S-4 → S-5 → S-7. Arm B swaps the fake
  server for the real daemon as S-2/S-3 land and finishes S-6 pages, real-server checks, i18n.
- **Wave 2:** Arm D S-8 (gates, e2e, docs, checklist, review) after S-3/S-4/S-5/S-6/S-7 have
  merged; reviewer round before exit.

## 3. Slices

### S-0 — P-13 activation/focus spike (Arm C, ~0.5 day, start now)
Paths: `tests/settings/p13_activation.py`, report. Inside `tools/private-session.sh` display mode
(private headless GNOME Shell 48 only; never the live session):
- Compare the launch paths for a minimal GTK4 `Gtk.Application` with id `org.gorca.Settings`:
  (a) `.desktop` + `Gio.AppInfo.launch`/`org.freedesktop.Application.Activate` from a gjs probe
  (DBusActivatable); (b) `Shell.AppSystem` activate through a private Shell extension, if
  available without touching the host; (c) plain spawn with and without `XDG_ACTIVATION_TOKEN`.
- Record which path gives keyboard focus to the window (focused a11y window, key reaches the
  window through `org.gnome.Mutter.RemoteDesktop.NotifyKeyboardKeycode`, as in
  `tests/shell/p1_wired.py:156-170`), and whether the ShellHelper needs a new method or a
  documented client-side launcher call.
- Done: reproducible script and a short report naming one chosen path, its fallback, and any
  ShellHelper change (new method reviewed as its own small contract delta). Does not change
  ADR-0011 §2.3.

### S-1 — config/model groundwork (Arm A, ~2 days, after M13)
Paths: `crates/gorca-config/src/control.rs` (new), `src/{settings,load,patch,save,lib}.rs`,
`src/profiles/{mod,edit,snapshot,resolve,file,ext_manifest,build}.rs`, `tests/migration.rs`,
`tests/fixtures/*`, `crates/gorca-i18n/catalog/{en,ru}/settings.msg`, `crates/gorca-i18n/src/*`,
`xtask/src/strings.rs`.
- **Schema 4:** `extensions.disabled: StrList` (Base, `Apply::Restart`, default empty), pure
  `migrate_3_to_4` stamping migration + v3 fixture (M13's schema 3 fixture is the input),
  `SCHEMA = 4`; `print-default`/`Overlay`/load/save/classify updated.
- **Control metadata** (`gorca-config/src/control.rs`): for every `SETTINGS` row a
  `ControlKeyMeta { label_key, help_key, section_key, option_keys, flags, bounds }`; flags from
  `KeyScope`/`vendor`/`privacy`/`Apply::Restart`/new `advanced`; option labels for every enum;
  section order; `ExtKeyMeta { profileable, privacy, default, label: Option<String>, help:
  Option<String> }` populated from the manifest (control chars stripped, ≤ 256 scalars).
  `crates/gorca-i18n/catalog/{en,ru}/settings.msg` holds all labels/helps/sections/options,
  diagnostic templates, `cmd-settings-open`, cue labels. Every `SETTINGS` row and every enum
  option must resolve in both languages (test); missing → test failure.
- **Structured diagnostics:** `load.rs`/`save.rs`/`load` diagnostics become `(code, path, args)`
  with the English text rendered from the catalog (the offline CLI and `print-default` use the
  English catalog), so Control1 can render in the request language. Update existing tests.
- **Delta removals and deletions:** `LayerDelta.removed: BTreeSet<KeyRef>`; `Deltas.deleted:
  BTreeSet<String>`; fold treats removed keys as absent; `Deltas::revert` clears sets, removals
  and deletions; `Dirty` reports removed keys; `plan_save` emits `remove_keys` steps (comment
  preserving) and a hash-checked delete step for a profile (`O_NOFOLLOW`, inside the profiles
  dir); `SavePlan`/`WriteStep` carry a delete variant; nothing else in `save.rs` changes.
- **Control edit plans:** `Target::{Global, Profile(ProfileId)}` parser (`global`,
  `profile:<id>`); `plan_control_set(&ProfileSnapshot, target, KeyRef, Value)`,
  `plan_control_reset`, `plan_profile_create(name, triggers)`, `plan_profile_rename`,
  `plan_profile_delete`, `plan_profile_enabled`, `plan_profile_pin` (pin is session only),
  `plan_keymap_bind/unbind(global_toml_text, ctx, chord, cmd)`; refusal type mapped 1:1 to
  ADR-0011 error codes (`range`, `volume-floor`, `forbidden-layer`, `unknown-key`, `wrong-type`,
  `bad-trigger`, `bad-chord`, `chord-conflict`, `not-found`, `save-pending`, `parse`).
  Validation reuses the existing PK-1/NS-1/GL-1/PC-1 code and the existing chord parser/KC rules
  (do not duplicate them). Triggers use a D-Bus-neutral `TriggerSpec` with cap 16 (globs cap 16,
  256 B) validated by the existing trigger parser.
- Tests: migration/round-trip with comments and unknowns; no key lost on save after removal;
  set/remove/delete/revert algebra (proptest); explicit-target matrix (Base key in profile → 
  `forbidden-layer`; PK-1 unknown key; NS-1 trigger mismatch; PC-1 floor); trigger encode/decode
  lossless; every row/option label in en+ru; `xtask strings` scans `apps/gorca-settings` (file
  type `.py`, `_()` extraction; allow-list only for genuine non-prose).
- Done: `cargo test -p gorca-config -p gorca-i18n` passes, `cargo xtask strings` clean, the
  control API in `gorca-config/src/control.rs` is sufficient for S-2/S-3/S-4 without further
  config changes (any gap found later goes through the architect/owner of the file).

### S-2 — Control1 server shell (Arm A, ~2.5 days, after S-1; new files first)
Paths: `crates/gorca-daemon/src/control.rs` (or `control/*.rs`), `crates/gorca-daemon/src/lib.rs`
(wiring; coordinate with M13 merge), `crates/gorca-daemon/Cargo.toml`, tests in
`crates/gorca-daemon/tests/control_server.rs` (new) and `control/tests.rs`.
- zbus object `/org/gorca/Control1` on a **dedicated connection**, names
  `org.gorca.Control1` (root, `Settings`, `Profiles`, `Dictionaries`, `Symbols`, `Speech`,
  `Commands`, `Extensions`) with the exact signatures of ADR-0011 §2.3; `Version` property;
  `RequestNameFlags::DoNotQueue`, no steal; disabled in shadow mode and without a session bus.
- Peer credentials: `fdo::DBusProxy::get_connection_credentials(sender)`, cache keyed by unique
  name invalidated by `NameOwnerChanged` (bounded 512, negative + positive), fail-closed
  `AccessDenied`; keep pidfd for connection lifetime; pid/exe/start time for logs only.
- Token buckets per unique name (all 100/s burst 200, mutating 20/s burst 40, `GetSchema` 10/s
  burst 20, `OpenSpeechViewer` 1/s burst 2, credential lookup global 10/s burst 20); in-flight
  semaphore 16; deadlines 250 ms quick / 2 s file / 10 s diagnostics wrapping every handler;
  `Error.Busy`/`Error.Timeout`/`Error.Invalid`; size/type validation of every argument before
  allocation (ADR-0011 §2.2 bounds).
- Read handlers from cells: `GetSchema` (SETTINGS rows + installed `ext.<id>.*` from
  `ExtSchema` + localized via S-1), `GetEffective`/`GetLayer`/`Dirty` (pure fold over
  `ProfileCell`; `ctx` parsed to `FocusFacts`/`AppFacts`; explicit absent = no match),
  `Profiles.List`/`Active`/`Pins`, `Commands.List` (from the compiled keymap cell + catalog),
  read-only `Extensions.List`, dictionary/symbol listings from the config-task read view (a new
  `ArcSwap<ControlReadView>` published by the config task; add a minimal placeholder in S-2 if
  S-4 fills it), `Speech.Cues` from `CueId`.
- Writes: an mpsc request to the Reader (`ControlMsg::Control`, S-2 defines and sends through a
  channel returned by `Core`; S-3 implements the receiving side; until S-3 lands, writes answer
  `Error.Unavailable`), and a content-edit queue to the config task (S-4).
- `Changed(as kinds)` coalesced (100 ms, union), property change signals for `Dirty`/`SafeMode`/
  `UiLanguage`; `Save`/`Revert`/`Reload`/`SetSafeMode`/`Restart`/`Diagnostics` handler shells
  (Diagnostics calls `diag::save_bundle` on a blocking task with 10 s deadline; Restart replies
  then signals exit 75 through the daemon's existing exit path; safe-mode checks ADR-0013 state).
- Tests: fake bus inside the private session / testkit; injected `ConnectionCredentials` unit
  tests for denied/mismatched/missing UID; bucket exhaustion → `Busy`; concurrency 17th → `Busy`;
  deadline with a held reader channel → `Timeout` and future dropped; size caps; `Dirty` and
  `Changed` coalescing; name already owned → daemon continues without Control1; disabled in
  shadow mode; introspection XML has every method/property/signal.
- Done: `cargo test -p gorca-daemon control` and `clippy -D warnings` pass; a Python client on
  a private bus can call `Ping`, `GetSchema`, `GetEffective`, `Dirty` and see `Changed`.

### S-3 — Reader control path (Arm A, ~3 days, depends S-2)
Paths: `crates/gorca-core/src/commands/control.rs` (new), `commands/{mod,state,handlers,
profiles}.rs`, `reader.rs`, `runtime.rs`, `crates/gorca-daemon/src/{lib.rs, control.rs}`,
`config_task.rs` (save-reply correlation; coordinate with S-4), tests in
`crates/gorca-core/src/commands/tests/control.rs` (new).
- `ControlRequest` / `ControlReply` (typed, bounded): Set, Reset, CreateProfile, RenameProfile,
  DeleteProfile, SetEnabled, SetPin, Save, Revert, Reload, PreviewVoice, PlayCue. Reader receives
  `ControlMsg::Control(Box<ControlRequest>)` and answers on a bounded `mpsc::Sender<ControlReply>`
  (`try_send`; a full reply channel drops the answer, the call times out and the client
  re-reads — invariant CTL-2: no awaits, no I/O, ≤ 50 µs).
- Set/Reset/profile CRUD apply through S-1 plans on `ProfileSnapshot`, update the snapshot cell
  (new generation), keep SW-3 ordering for speech params; `PreviewVoice` emits
  `ReaderEffect::Speak` as a `Prio::Notification` utterance at the current epoch with a fresh
  id; `PlayCue` emits `ReaderEffect::Cue`; no Reader speech for Control1 mutations (CTL-4).
- Save: `ControlRequest::Save` uses the existing `profiles_save` machinery with a control reply
  tag; `ProfilesSaved`/`SettingsMsg::SaveResult` completes the reply (S-2 handler awaits with the
  2 s class deadline); failure diagnostics localized; `Busy` when a save is in flight; `Revert`
  clears deltas/removals/deletions and publishes; `Reload` emits `ConfigRequest::Reload` and
  completes on `SettingsMsg::Loaded`.
- Config task: save reply routing for a control-originated save (no spoken confirmation; the
  existing command path keeps its announcement); deletion and removal steps in the existing
  `save_profiles`/`save` writers; no new writer.
- Tests: Set/Reset fold outcomes and origins; reset of file value → pending removal → saved
  bytes; profile create/rename/delete/enable/pin and save/revert; PK-1/NS-1/PC-1 refusals;
  save hash mismatch → `disk-changed` and no file change; save in flight → `Busy`; lost reply
  (channel full) leaves applied state and times out; Reload drops deltas; PreviewVoice through a
  fake speech sink and mock server ordering; PlayCue via existing AC1 test; no speech on Set.
- Done: `cargo test -p gorca-core -p gorca-daemon` passes; e2e against a fake speech server:
  GUI/ctl creates a profile, sets, saves, reverts, reloads.

### S-4 — content operations, speech query, commands, extensions (Arm A, ~3 days, depends S-3)
Paths: `crates/gorca-daemon/src/control/{dict,commands,speech,extensions}.rs`,
`crates/gorca-daemon/src/{dict_files.rs, dict_cli.rs, config_task.rs, wire.rs, lib.rs}`,
`crates/gorca-config/src/{save.rs, control.rs}` (keymap patch),
`crates/gorca-core/src/commands/{table.rs, handlers.rs}`, `crates/gorca-output-api/src/speech.rs`,
`crates/gorca-speech/src/{failover.rs, lane.rs}`, `crates/gorca-speech-ssip/src/lib.rs`,
`crates/gorca-speech-voicego/src/lib.rs`, presets, catalog `settings.msg` additions.
- **Dictionaries/Symbols:** `dict_files.rs` factors the M13 file read/write/parse/guard/import/
  export helpers out of `dict_cli.rs`; Control1 handlers adapt typed args to those functions and
  the config task's new serialized content-edit queue (write atomic + hash check + 0600 +
  symlink refusal, then the watcher reload; reply after the write is handed to the writer and
  scheduled ≤ 100 ms / profile ≤ 300 ms). `temporary` applies directly in the Reader (session
  D1); `profile:<id>`/`default`/`voice:<id>`/`ext:*` writes go to the config task. Import fd
  read on `spawn_blocking` with 4 MiB cap and 2 s deadline; all-or-nothing per IM-5; export
  memfd (sealed, offset 0, ≤ 4 MiB); preview on `spawn_blocking` ≤ 4 KiB in / 8 KiB out.
  `save-pending` refusal when the target profile's file has an unsaved delta or a save is in
  flight. `Symbols` mirrors this for `symbols-<tag>.dic` (shipped read-only).
- **Commands:** `Bind`/`Unbind` patch the global `gorca.toml` keymap tables through
  `plan_keymap_bind/unbind` and the config task (immediate; `save-pending` when the global base
  delta is non-empty or a save runs); KC-7 shell conflicts → warning diag; the existing keymap
  reload applies live; `Commands.List` merges effective chords and `overridden`. Add the
  `settings.open` command to `table.rs` + `cmd-settings-open` catalog + presets chord
  `gorca+ctrl+comma`, handled in the Reader as `DaemonRequest::OpenSettings` (S-7 provides the
  shared launch function; the handler is a shell until then).
- **Speech:** additive voice query: `VoiceEntry`/`VoiceInventory` types and a defaulted
  non-blocking `request_voices(lang, reply)` on `SpeechClient`; SSIP and voicego client tasks
  answer `LIST SYNTHESIS_VOICES` with a 500 ms deadline and bounded parse (16k lines read, 256
  per language, 4096 total); `FailoverClient` delegates; the speech lane owns a 60 s cache and a
  non-blocking `voices(lang)` accessor (no list command on the speech lane; configured/current
  voices merged, `complete=false` when unavailable). `Speech.Voices` serves it; `PreviewVoice`
  goes through the Reader (S-3); `Cues` from `CueId::kinds()/theme_names()` and the active
  `CueSink::caps().audible`; `PlayCue` through the Reader (`not-audible` on `CueSupport::None`).
- **Extensions:** `Extensions.List` merges loaded WASM extensions (id/name/version from the
  host, enabled from `extensions.disabled`, running/error) and plugin packages from the plugin
  runtime's local state (read-only). `SetEnabled` for `extension`: global delta on
  `extensions.disabled` + `restart-required` warning; for `plugin`: `forbidden-layer` diag
  naming `gorca plugin enable|disable`. `wire_ext` applies `extensions.disabled` as an
  additional skip set at start (and only at restart; the key is `Apply::Restart`).
- Tests: dictionary/symbol file fixtures through Control1 and `gorca dict` (byte-identical
  outputs, identical diagnostics); guard refusal leaves file untouched; import all-or-nothing;
  export fd round-trip; profile dictionary `save-pending`; keymap bind/unbind KC-1..KC-10 +
  comments preserved + live reload; `settings.open` command produces the daemon request;
  `extensions.disabled` skips an extension in a fake host and `ext.*` rows appear in schema;
  voices: mock SSIP/voicego servers (LIST, cap, timeout, dead server → configured-only with
  `complete=false`); preview voice ordering/mute diag; plugin enable refused; cue list from the
  single table.
- Done: `cargo test` for the touched crates; `gorca dict` CLI tests still pass; `xtask strings`
  clean.

### S-5 — speech viewer stream (Arm A, ~2 days, depends S-3; touches M13-owned `lane.rs`/`quick.rs`)
Paths: `crates/gorca-speech/src/{tap.rs (new), lane.rs}`, `crates/gorca-core/src/{viewer.rs
(new), quick.rs, runtime.rs}`, `crates/gorca-daemon/src/control/viewer.rs`.
- Extract the private/echo verdict from `after_message` (`quick.rs:352-413`) into a helper used
  by both the history ring and `ViewerGate`; the Reader marks secret (`sensitive_utt`,
  terminal secret prompt) and echo ids in the gate (bounded ring of ids, TTL/capacity; ids are
  never reused).
- `SpeechTap` optional observer in the lane: emitted after verbalization/split for `Speak`
  (after the split into parts, before `client.submit`), on stop-all and cue branches; one
  atomic flag check when no viewer is attached; records use `try_send` on a bounded channel
  (never block); secret/echo ids dropped at the tap against the gate.
- `OpenSpeechViewer`: `socketpair` (rustix `net` or `libc`), ≤ 4 viewers, per-viewer 256-event/
  256 KiB queue + writer task, JSONL per ADR-0011 §2.6, line ≤ 8 KiB with scalar-boundary
  truncation, overflow/disconnect closes that viewer, `NameOwnerChanged` cleanup, shutdown.
- Tests: secret and echo ids never appear (unit and fake lane); line format/JSON validity;
  truncation; overflow closes only the slow viewer; 5th viewer `Busy`; no-viewer path does not
  allocate and costs one atomic load (bench in S-8); stop/cue events; no bus signal carries text.
- Done: tests pass; mock speech server + real daemon produces the expected stream in a private
  session; `K2`/`L1` Δ in S-8.

### S-6 — `gorca-settings` (Arm B, ~4 days, starts now against the fake server)
Paths: `apps/gorca-settings/**`, `tools/install-dev.sh`, `docs/user-guide/install.md` note.
- `org.gorca.Settings.desktop` (`DBusActivatable` per P-13 result; localized `Name[ru]`,
  `Icon=preferences-desktop`, `Exec=gorca-settings`), launcher `gorca-settings`.
- `gorca_settings/control.py`: session-bus proxy to `org.gorca.Control1` using the shipped
  `org.gorca.Control1.xml` (Gio.DBusProxy), owner check against the caller's UID, `Changed`
  debounced 100 ms, property change handling, typed value conversion, deadline handling
  (`Gio.DBusProxy` timeout 250 ms for quick calls, 2 s/10 s for file/diagnostics classes; on
  timeout show "daemon busy" and reconcile, never retry mutations).
- `schema.py`/`rows.py`: `GetSchema(lang)` → row widgets per ADR-0011 §2.7 (switch/spin/combo/
  entry/expander-list/expander-switches); `flags` honoured (base/app/doc/focus, vendor, privacy,
  restart, advanced → Advanced page unless claimed); search filters rows/pages; target selector
  ("Global (all applications)" + profiles); pending edits debounced 100 ms and serialized per
  key; error diag → widget reverts to server value, error in status area, focus moved.
- Pages: General (language, backend/output module, safe-mode banner, restart), Speech (voice per
  language from `Voices`, preview, rate/pitch/volume, punctuation, caps, dictionaries toggle),
  Echo/Editing, Verbosity/Report, Keyboard (preset, layout, modifier, `Commands` list +
  bind/unbind), Profiles (list, create with triggers, rename, delete, enable, pin, diff vs
  global), Dictionaries & Symbols (paged rules, add/delete, import/export via file dialog → fd,
  preview, temporary), Sounds & Cues (cue list + play, cue-related settings), Extensions
  (`ext.*` rows + enable toggle; plugin rows read-only with the `gorca plugin` hint),
  Diagnostics (bundle path, restart, safe mode). Every schema key appears exactly once; keys
  not claimed by a page render from their section automatically.
- `i18n/{en,ru}.msg`: app chrome strings only (same `key = template` format, placeholders,
  `_()` helper); all setting text comes from the daemon. `a11y_audit.py` and `keyboard_walk.py`
  run against the fake Control1 under `tools/private-session.sh` (display mode) with the app's
  own catalogs in both languages; assert A11Y-1..A11Y-6 (names/descriptions, no unnamed
  interactive node, schema coverage, keyboard-only walk, focus order/return, status area
  exposure).
- `tools/install-dev.sh`: install/uninstall `gorca-settings` to `$PREFIX/lib/gorca/settings`,
  `/usr/local/bin/gorca-settings`, `$PREFIX/share/applications/org.gorca.Settings.desktop`;
  document the three Debian runtime packages in the install guide.
- Done: app runs on the private session, passes `a11y_audit.py` and `keyboard_walk.py` against
  the fake server (en, ru), and renders every schema key of the fixture; `python3 -m py_compile`
  clean; no third-party Python dependency beyond PyGObject.

### S-7 — CLI parity (Arm A, ~1.5 days, depends S-3/S-4; can overlap S-5)
Paths: `crates/gorca-daemon/src/{cli.rs, ctl_cli.rs (new), state_launch.rs (new), main.rs,
lib.rs}`, `crates/gorca-daemon/tests/ctl_cli.rs` (new).
- `gorca ctl ...` for every Control1 operation (ADR-0011 §2.8): hand-rolled parser in `cli.rs`
  style; calls through `gorca-dbus::call_method` with deadlines (forbidden direct `Proxy::call*`
  stays forbidden); checks name-owner UID before mutating; output one record per line or
  `--json`; exit codes 0 / 1 refused (diags printed) / 2 usage / 3 unavailable or timeout; no
  direct file writes. Subcommands: `status schema get set reset dirty save revert reload layers`,
  `profiles ...`, `dict ...`, `symbols ...`, `voices preview-voice cue ... commands ...`
  `extensions ... viewer diag restart safe-mode`.
- `gorca settings [page]`: launches `gorca-settings` through `state_launch.rs` (P-13 path);
  `DaemonRequest::OpenSettings` uses the same function; `settings.open` command path verified.
- Tests: `ctl_cli.rs` against a fake Control1 service on a private bus: every subcommand parses
  and maps replies; `--json` shapes; exit codes; timeout → 3; refusal → 1; owner mismatch → 3;
  existing offline `config`/`dict`/`input`/`plugin`/`diag`/`safe-mode` tests unchanged.
- Done: `cargo test -p gorca-daemon`; parity checklist in S-8 walks every ADR-0011 method
  through `gorca ctl`.

### S-8 — private-session e2e, gates, docs, review (Arm D, ~3 days, after S-3..S-7)
Paths: `tests/settings/**` (new), `apps/gorca-settings/tests/read_by_gorca.py` (new),
`apps/gorca-settings/org.gorca.Control1.xml` diff script (new),
`crates/gorca-bench/benches/control.rs` (new), `docs/platform/org.gorca.Control1.md` (new),
`docs/plan/checklists/M14.md`, `docs/user-guide/settings.md`, `docs/config-reference.md`,
`docs/user-guide/install.md`, review reports.
- **Private-session verification procedure** (standard rule 2026-12-19, `tools/private-session.md:
  3-8, 10-31`): every test touching D-Bus, GTK, Wayland or a speech socket runs inside
  `tools/private-session.sh` with its private session/system/a11y buses, unique Wayland display,
  private `HOME`/`XDG_*`, `env -i`, `--verify-live` default. Display mode
  (`tools/private-session.sh -- ...`) for the GUI and Shell; `--no-display` for bus-only server
  tests; `--hold` for Rust/Python drivers. Builds use `. ./env.sh`, a `/tmp` target dir, one
  cargo build per agent, RAM check before load (`tools/private-session.md:98-125`). Never touch
  the live session; establish SIGSTOP/SIGCONT and teardown only on PIDs started and recorded in
  the private run (process groups, per `tools/private-session.md:48,134-136`).
- **G1** (`crates/gorca-bench/benches/control.rs` + `tests/settings/g1_e2e.py`): private headless
  Shell + real daemon + mock SSIP speech server + `gorca-settings`. Drive a row change through
  the GUI (AT-SPI action or RemoteDesktop keyboard), measure wall time GUI change → `GetEffective`
  shows the applied value (and confirm the first mock `SPEAK` announces the new value), p99 over
  ≥ 200 trials ≤ 50 ms; then `SIGSTOP` the recorded settings app PID, run the existing L1h/K2
  input load inside the same session, assert daemon L1 Δp99 ≤ 0.2 ms and 0 lost keys, `SIGCONT`.
- **C1** (benches + `tests/settings/c1_flood.py`): 10 s of 1000 req/s Control1 calls from two
  clients, one client holding calls open, one slow viewer; K2/L1 Δp99 ≤ 0.2 ms; excess answers
  `Busy`/`Timeout`; Reader control dispatch ≤ 50 µs each via the reader probe; no hot-path drop.
- **C2** (`crates/gorca-daemon/tests/control_server.rs`): injected credentials (same UID
  accepted; foreign UID, missing UID, mismatched owner refused) plus a live-bus same-UID allow
  test in the private session.
- **C3** (`tests/settings/c3_save.py`): matrix over Set/Reset/Create/Rename/Delete/SetEnabled/
  Pin/Save/Revert/Reload in a private `$XDG_CONFIG_HOME`, with hash mismatch (file edited
  between Set and Save), newer-schema file, partial save and comment preservation; property
  tests in S-1 cover the algebra.
- **C4**: unit coverage of all rows/options/diagnostics in en+ru (S-1) confirmed by
  `cargo xtask strings`; `tests/settings/check_introspection.py` introspects the private daemon
  and diffs against `apps/gorca-settings/org.gorca.Control1.xml` (0 diff).
- **C5** (`tests/settings/c5_viewer.py` + benches): password entry in a private GTK/test app and
  a terminal secret prompt with mock SSIP server; viewer output contains 0 secret/echo text and
  no such ids; cues/stops; 4 viewers; slow viewer overflow closes only it; line cap/truncation;
  K2 Δp99 ≤ 0.1 ms with no viewer, ≤ 0.2 ms with a viewer.
- **C6** (`tests/settings/c6_parity.py`): the same dictionary/symbol/keymap fixtures through
  `gorca dict` and `gorca ctl dict` (and symbols/commands) inside the private env; byte-identical
  files and diagnostics; import/export round-trip; guard; `save-pending` refusal.
- **C7** (`apps/gorca-settings/tests/a11y_audit.py`, `keyboard_walk.py`, `read_by_gorca.py` in
  the private display session): AT-SPI tree audit of every page with `ui.language` en and ru
  (every interactive node named + described, every schema key present and operable); keyboard-only
  walk using `org.gnome.Mutter.RemoteDesktop` virtual keyboard as `tests/shell/p1_wired.py:
  156-170`; `read_by_gorca.py` runs the real gorca daemon on the private a11y bus with a mock
  SSIP server recording `SPEAK`, focuses the settings app, navigates with gorca keys and asserts
  localized names/values, changed-value announcement and Save/Revert/error announcement; record
  which widgets emit AT-SPI property/state change events (GTK 4.18 libadwaita rows) and, where a
  widget does not announce, use the accessible announcement/status path in S-6 (G1 depends on
  this and C7 proves it).
- **Regression**: K2, L1h, D1, P1, AC1 unchanged; `cargo fmt`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask deps`, `strings`,
  `legacy` all pass.
- Docs: `docs/platform/org.gorca.Control1.md` (introspection XML, auth, limits, error codes,
  examples), `docs/user-guide/settings.md`, `docs/config-reference.md` (`extensions.disabled`,
  schema 4, keymap overrides), checklist `docs/plan/checklists/M14.md` en+ru; reviewer
  adversarial review and fix round.

## 4. Exit criteria for M14

1. ADR-0011 accepted by the owner (Q1/Q2 answered or defaults recorded); decisions line present.
2. `org.gorca.Control1` owned by the daemon with all interfaces of ADR-0011 §2.3; documented in
   `docs/platform/org.gorca.Control1.md` with introspection XML equal to the running object;
   auth, rate limits, size caps, deadlines and the never-block rule verified by C1/C2.
3. `gorca-settings` installed by `tools/install-dev.sh`, present in the GNOME app grid with the
   `gorca settings` launcher; opens with keyboard focus (P-13 path); window and pages generated
   from `Settings.GetSchema`; all UI and setting strings in en and ru; every `SETTINGS` key
   reachable, labelled, keyboard-only, clean in the AT-SPI audit, and readable by gorca itself
   in both languages (C7).
4. G1 and C1–C7 green on the quiet-host procedure with load/governor recorded; regression gates
   unchanged; no soaks.
5. Live editing works: Set/Reset/profile CRUD/Pin live with Save/Revert/Reload and hash/atomic
   guarantees; dictionaries/symbols (list/rules/add/remove/import/export/preview, temporary);
   commands bind/unbind and `settings.open`; cues list/play; voices list/preview; extension
   settings and `extensions.disabled` (restart); plugin enable refused; viewer stream with no
   secrets/echo; diagnostics, safe mode, restart; safe-mode and shadow-mode behaviour as §2.9.
6. `gorca ctl` covers every Control1 operation with `--json` and documented exit codes; offline
   `gorca config|dict|input|plugin|diag|safe-mode` still work and pass their tests.
7. Schema 4 (`extensions.disabled`) with v3→v4 migration and fixtures; `cargo fmt`, clippy,
   `cargo test --workspace`, `cargo xtask deps|strings|legacy` pass; checklist `M14` passes both
   languages; reviewer round merged.

## 5. Risks and mitigations

- **M13 in flight on shared files.** S-1/S-3/S-4/S-5/S-7 conflict with M13's config/schema,
  daemon and speech-lane edits; schema bump 3→4 is serialised (CF-8). Mitigation: Wave 0 is S-0
  + S-6 only (new paths); Arm A starts after M13 merges (or on a worktree stacked on M13 and
  rebased once); orchestrator serialises `lib.rs`/catalogs; no new crates; S-1's schema bump
  lands last of the config changes.
- **An announcement gap in GTK4/libadwaita widgets.** G1 requires the changed control to be
  announced; some rows may not emit AT-SPI property/state change events. Mitigation: C7 records
  events per widget class early (against the fake server); S-6 substitutes widgets or writes
  changes to the focusable status area with `Gtk.Accessible` announcement; G1 is the check.
- **Voice inventory on the speech server path.** `LIST SYNTHESIS_VOICES` is ~14.8k lines on
  espeak-ng and some servers may not answer. Mitigation: bounded parse/cache/500 ms deadline,
  never on the speech lane or Reader, configured/current voices always returned with
  `complete=false`, free-text fallback in the GUI; mock-server tests cover timeout/dead cap.
- **Hash conflicts between immediate content writes and pending saves.** Mitigation: the
  `save-pending` refusal for any target file with a dirty delta or a save in flight; the check
  lives in the control handler and is unit/e2e tested (C6); `Save` still refuses on a changed
  hash and writes nothing.
- **Python runtime dependency for a plain-binary install.** `python3-gi`, `gir1.2-gtk-4.0`,
  `gir1.2-adw-1` are on Debian 13 GNOME but not guaranteed elsewhere. Mitigation: documented in
  the install guide and install script output; the app fails with one clear message when imports
  are missing; the D-Bus boundary allows a later Rust rewrite; `.deb` `Depends` in M17.
- **Temporary layer and dict previews touching Reader state.** `temporary` is session D1; a
  Reader restart clears it (documented); previews are pure and run on the control task
  (`spawn_blocking` for > 1 KiB input); no speech is produced.
- **Peer credential cache and pid reuse.** Cache invalidated on `NameOwnerChanged`; pidfd held
  for the connection lifetime; fail-closed when credentials are missing or the bus cannot
  answer; exe/pid are logged only. Tests inject credentials.
- **Save reply correlation / lost replies.** Reader answers via a bounded reply channel tagged
  by request id; lost replies surface as `Timeout`; clients re-read rather than retry; no
  duplicate profile creation (ids are returned by the listing; `Create` never retried
  automatically).
- **Settings app focus and triggers.** The settings app is a normal app; PE-1 is not used for
  Control1 (explicit targets); opening it from the `settings.open` chord can move focus away
  from the user's app — the daemon announces "settings opened" and Escape/closing returns focus
  via the Shell; P-13 confirms the focus path.
- **Scope creep.** Not in M14: app-specific keymaps in the GUI, plugin enable/install in the
  GUI, braille pages (M10), a GUI speech-viewer window (Phase 4; `gorca ctl viewer` here),
  `gorca input` editing in the GUI (ADR-0032 CLI stays), per-role verbosity tables (M22d).
  Recorded in the ADR and the checklist.
- **Russian labels.** All new en/ru strings need a native-speaker pass; the checklist includes
  the page walk in both languages.

## 6. Owner questions (non-blocking)

1. **GUI stack:** Python 3 + PyGObject GTK 4.18 + libadwaita 1.7 (already installed, matches
   `phase-3.md`'s "GTK4 + libadwaita" intent, no new crates/headers; a later Rust gtk4-rs
   rewrite is mechanical behind D-Bus) vs a Rust gtk4-rs binary now (needs a network fetch of
   ~60 crates plus `libgtk-4-dev`/`libadwaita-1-dev`; offline registry lacks them). Default:
   Python.
2. **`settings.open` chord:** `gorca+ctrl+comma` (free in all four presets), provisional; and
   confirm extension enable/disable may require a restart (`restart-required` warning) and that
   plugin enable stays in `gorca plugin`.
