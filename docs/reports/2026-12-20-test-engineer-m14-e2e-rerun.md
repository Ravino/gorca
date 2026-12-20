# M14 S-3/S-4/S-5/S-7 rerun: real Control1 + real gorca-settings e2e

Date: 2026-12-20 (run logs timestamped 2026-12-19 UTC). Agent: test-engineer.
Supersedes the earlier partial baseline in
`docs/reports/2026-12-20-test-engineer-m14-e2e.md`.

No commit was made. Only `tests/settings/**` and `docs/reports/**` were changed. All
runs used `tools/private-session.sh` (unique private Wayland display, private session
bus, empty system bus, private AT-SPI bus, headless GNOME Shell); no live bus, desktop,
process or screen reader was touched. Only process groups/PIDs started by the harness
were terminated.

## Tested artifact and concurrency caveat

- The worktree changed while the task was running. A fresh binary was built **once**
  from a snapshot of the then-current `<repo>` tree (base commit `a17ab7b4`, with
  uncommitted landed M14 S-3/S-4/S-5/S-7 code plus concurrent WIP in M15a chooser/prompt
  and LPE daemon schema tests). At the end of the run `git status --porcelain` had 145
  entries. This is an integrated-worktree snapshot, not a clean commit.
- Snapshot: `/tmp/te-m14-src` (179 MB); target: `/tmp/te-m14-target` (1.5 GB); build:
  `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo build -p
  gorca-daemon --bin gorca`, 52.55 s; binary `/tmp/te-m14-gorca` (167,335,096 bytes),
  `sha256 d46c34d3b29a05a405af6bef4220d4644712923b2dd240ea0a761b79745a1ead`. The temporary
  snapshot/target/binary were removed after preserving the results; rerun after the
  fixes land on a merged commit.
- Harness README updated: `tests/settings/README.md`.

Run commands (one private session per scenario):

```sh
. ./env.sh
export GORCA_BIN=/tmp/te-m14-gorca
export GORCA_PASSTHROUGH="GORCA_BIN"
OUT=docs/reports/2026-12-20-test-engineer-m14-e2e-rerun-results/final

tools/private-session.sh --no-display --quiet -- \
  /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario protocol --out "$OUT"
tools/private-session.sh --unsafe --quiet -- \
  /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario <gui-render|gui-ru|gui-keyboard|gui-unavailable-retry|gui-safemode|activation|file-dialog-probe> --out "$OUT"
/usr/bin/python3 tests/settings/e2e_control1_gui.py --summary --out "$OUT"
```

Preserved results: `docs/reports/2026-12-20-test-engineer-m14-e2e-rerun-results/final/`
(`<scenario>.json`, `<scenario>.log`, `data/`, `logs/`, `summary.txt`) and earlier
attempts under `...-rerun-results/attempts/` (attempts were never overwritten).

## Matrix

Final: **PASS 244, FAIL 4, BLOCKED 1, INFO 14**. Every FAIL is a real product bug
(BUG-5/6/7/8); no stale protocol expectation remains.

| Scenario | PASS | FAIL | BLOCKED | INFO | Result |
|---|---:|---:|---:|---:|---|
| `protocol` | 174 | 4 | 0 | 8 | All Control1/S-3/S-4/S-5/S-7 contracts pass; BUG-5, BUG-6, BUG-7, BUG-8 regressions fail |
| `gui-render` | 15 | 0 | 0 | 0 | 19/19 pages including 7 recovered pages; BUG-1/3/4 fixed; S-4 rules/Import render |
| `gui-ru` | 15 | 0 | 0 | 0 | Same in Russian; localized labels/helps/Import buttons pass |
| `gui-keyboard` | 16 | 0 | 0 | 0 | S-3 row edit + Ctrl+S writes config; S-4 extension toggle + Ctrl+S writes `disabled` |
| `gui-unavailable-retry` | 6 | 0 | 0 | 0 | `--check` exit 3, Retry, MF-12 signal binding pass |
| `gui-safemode` | 10 | 0 | 0 | 2 | Banner, MF-13 switch, disabled controls, global control, marker/warning pass |
| `activation` | 7 | 0 | 0 | 2 | Desktop launch, second-instance forwarding, KeyboardMonitor, S-7 chord/fallback pass |
| `file-dialog-probe` | 1 | 0 | 1 | 2 | `Gtk.FileDialog` opens headless; interactive file selection remains BLOCKED |
| **Total** | **244** | **4** | **1** | **14** | |

Preserved attempt history (`attempts/`):
- `protocol-run1` (PASS 170 / FAIL 7 / INFO 6): first updated run with stale harness
  assumptions for `Profiles.Delete`, CLI get layer, viewer lang, plus BUG-5/6/7.
- `protocol-run2` (PASS 174 / FAIL 4 / INFO 8): after fixing those, Create+Save exposed
  BUG-8 (and a BUG-5 dropped reply in the prior immediate sequence).
- `gui-keyboard-wrong-keycode` (PASS 14 / FAIL 2): Ctrl+S was sent as keycode 44
  (`KEY_Z` = Ctrl+Z Revert); fixed to 31 (`KEY_S`).
- `gui-safemode-timing`, `-timing2`, `-host-plugin`: Extensions page settle and
  `/usr/lib/gorca/addons` first-party plugin discovery outside private-session isolation.

## Five stale protocol expectations (from LPE) and updated assertions

All five now pass:

1. **18 sections / 91 keys (was 17 / 80).** Counts are derived from the real
   `GetSchema(en)` response and cross-checked dynamically: `GetSchema sections cover
   every KeyDef.section id with localized titles` PASS (`sections=18 referenced=18
   keys=91`; INFO `sections=18 keys=91 core=88 ext=3`). Core paths still equal
   `gorca config defaults` (`schema=88 defaults=88 missing=[] extra=[]`); en/ru
   localization PASS (88/91 labels and helps differ).
2. **Extension metadata section id.** Expects `section == "ext.ext-test"` and section
   title `Extension ext-test`; PASS with manifest label/help/vendor/bounds (`ext.ext-test.level`).
3. **Pre-validation after destructive profile writes.** Pre-validation calls were moved
   before `Profiles.Rename/Delete` writes, so `Set base key on profile`
   (`forbidden-layer`) and `Set volume below floor on profile` (`volume-floor`) run
   against the still-existing profile; both PASS, along with `Profiles.Delete unknown`.
4. **Pending Reset removal + save-pending.** `Reset global speech.rate` records a pending
   removal in `Dirty`; `Commands.Bind` then correctly returns `save-pending`; `Root.Save`
   applies the removal (rate removed, default 50 active). PASS (`S-3 Reset...`,
   `S-4 Commands.Bind refuses with save-pending...`, `S-3 Root.Save applies the pending Reset`).
5. **Remaining exact LPE list.** Keymap Bind valid-chord expectation now expects
   `save-pending` while dirty (above), and profile pre-validation runs before deletion;
   the earlier `Commands.Bind valid chord` check was followed by a clean Bind after Save
   (`S-4 Commands.Bind writes [keymap.global]...` PASS).

Additional harness expectation corrections discovered while verifying real behavior:

- **`Profiles.Delete` is two-phase.** After `Delete`, `Profiles.List` still lists the row
  with `dirty=true`, `pending_delete=true`, `enabled=false`; after `Save`, it is gone from
  `List` and the file is deleted. Check updated to assert both phases
  (`S-3 Profiles.Delete marks pending_delete and Save removes it from disk` PASS).
- **CLI `get --json` layer/value.** Before setting a value the layer can be `default`
  (and `value` is the debug string `OwnedValue(I64(50))`); the check now asserts the
  resolved record shape and reads back the saved edit (`layer=user-base`, value contains
  `66`, `dirty=false`). The debug-string value is recorded as INFO (known limitation).
- **Viewer `lang` for PreviewVoice.** `PreviewVoice` has no explicit language
  (`Utterance.lang == None`), so the viewer `speak` event has `"lang":""`; the check
  accepts `""`/`"en"` and reports INFO. The event otherwise passes (`v=1`, id, epoch,
  `prio=notification`, text).
- **`Ctrl+S` keycode.** The private RemoteDesktop helper keycode 44 is evdev `KEY_Z`
  (Ctrl+Z, the app's Revert accel); corrected to evdev `KEY_S = 31` in the harness
  (helper file is outside assigned paths; no edit there).
- **Safe-mode Extensions page.** `/usr/lib/gorca/addons` is outside private-session
  isolation; an installed first-party plugin (Telegram Web) is listed read-only even in
  safe mode. Check now requires no `ext-test` nodes/switches and accepts either the
  "No extensions are loaded" row or read-only plugin rows (INFO records the plugin).

## BUG-1 / BUG-2 / BUG-3 / BUG-4 re-verification

- **BUG-1 fixed.** `KeyDef.section` carries section ids for all 91 keys (0 localized
  titles); `sections` map covers 18/18 referenced ids; extension row is
  `ext.ext-test`/`Extension ext-test`. `gui-render` and `gui-ru` render all **19** pages
  (actual == expected): the 7 pages missing in the earlier baseline (`Echo and Editing`,
  `Verbosity and Reports`, `Text`, `Browse mode`, `Terminal`, `Virtual actions`, `Mouse`)
  plus the new `Review` page from the concurrent schema work. All 91 labels and helps are
  exposed in AT-SPI (`missing_labels=0 missing_helps=0`); accessibility audit 0 errors in
  both languages.
- **BUG-2 fixed.** `session.toml` keeps `safe_mode = true` after `Root.Restart` exits 75;
  a daemon restarted without `--safe-mode` reports `SafeMode=true`; `SetSafeMode(false)`
  writes a `restart-required` warning and clears the marker. All PASS.
- **BUG-3 fixed.** Cues Play buttons have unique cue-specific accessible names: 71
  buttons, 71 unique (`Play cue Line boundary`, ...) in en and ru; PASS.
- **BUG-4 fixed.** Extension keys with empty `help` (`ext.ext-test.mode`,
  `ext.ext-test.secret`) carry the localized fallback description
  (`T_("row-default-help", label=...)`) in en and ru; PASS.

## New M14 S-3 / S-4 / S-5 / S-7 coverage and results

- **S-3 reader write path:** `Settings.Set` is in-memory (file unchanged, dirty), `Save`
  writes `gorca.toml`, clears `Dirty` and the dirty flag; `Revert` discards; `Reset` on a
  file-set key records a pending removal and `Save` removes it; `Reload` publishes an
  external edit (`rate 66 -> 67`); profile Set/Save writes
  `profiles/firefox-test.toml` (rate 61); `Profiles.SetEnabled/Rename/SetPin + Save` pass;
  `Profiles.Delete` pending-delete/Save pass. **FAIL:** BUG-5 and BUG-8.
- **S-4 content/extension writes:** `Commands.Bind` writes `[keymap.global]`
  immediately (`gorca+alt+9 = "speech.stop"`), `Unbind` writes `"none"`; dictionary
  `PutRule/Rules/Preview/DeleteRule` write `dictionaries/default.toml`; NVDA import via fd
  applies 1 rule and writes; NVDA export via fd returns `gorca\tgorka\t0\t2\n`;
  temporary dictionary Put/Delete works and Export returns `Error.Unavailable`; profile
  dictionary dirty refusal **FAIL (BUG-7)**; symbols Put/Delete write
  `symbols-en.dic`; shipped `ru` table returns `read-only`; NVDA symbol import appends;
  Orca symbol import rejected with `parse`; `Extensions.SetEnabled` warns
  `restart-required`, updates effective list and `Dirty`, file unchanged until Save, Save
  writes `disabled = ["ext-test"]`, re-enable restores `[]` and clean state. All pass
  except BUG-7.
- **S-5 speech viewer:** fake SSIP server accepts the lane connection and logs
  `SET/GET` commands. `OpenSpeechViewer` returns a valid fd; `PreviewVoice` emits a JSONL
  `speak` event on it (PASS). **FAIL:** BUG-6 (stream closes with `closed/overflow`).
  Redaction of secret/echo ids is not reachable through Control1; covered by unit tests
  and recorded as INFO.
- **S-7 CLI and activation:** `gorca ctl status --json` (version 1, dirty, safe_mode,
  ui_language), `get --json` + read-back, `set`, `save`, `dict list/preview`, `symbols
  list`, `profiles list`, `commands bind/unbind`, `extensions disable/enable/save`, and
  exit codes 1 (unknown key), 2 (unknown subcommand), 3 (unreachable bus) all PASS.
  `gorca settings diagnostics` spawns `--page=diagnostics`, no page spawns with no args,
  invalid page is dropped; a fake `ShellHelper` owning both `org.gorca.ShellHelper` and
  `org.gnome.Shell` is preferred and receives `ActivateApp` without also spawning; PASS.
  `activation` verifies the real desktop launch, second-instance forwarding, Orca
  KeyboardMonitor ownership, `settings.open` chord `gorca+ctrl+comma`, config check, and
  `gorca settings speech` fallback GUI launch. Real ShellHelper is absent in the private
  session (INFO).
- **Kernel GUI:** `gui-keyboard` edits `keyboard.double_tap_guard_ms` (15 -> 16),
  Ctrl+S saves `gorca.toml` and shows `Saved`; toggling `ext-test` reaches the daemon and
  flips effective `extensions.disabled`, stays in memory until Ctrl+S, then saves
  `disabled = ["ext-test"]`. `gui-render` proves S-4 dictionary/symbol rows and localized
  Import buttons render. `file-dialog-probe` remains BLOCKED for interactive selection in
  the headless GTK fallback.

## Remaining bugs for owners

### BUG-5 (high): `Root.Save` immediately after a content edit drops its reply

- **Evidence:** `protocol.json` FAIL `S-3 Root.Save immediately after a content edit
  completes without dropping the reply (BUG-5)`:
  `bind=ok save=err reply=('Unavailable', 'org.gorca.Control1.Error.Unavailable',
  'the reader dropped the control reply') dirty={'global': ['speech.rate']}`.
  Reproduced in isolated probes; `Root.Reload` recovers. In `protocol-run2` the same
  error also hit `Profiles.Create + Save` when it ran immediately after `Profiles.Delete`
  Save; with a 0.5 s settle it returned `ok` (and exposed BUG-8).
- **Cause:** a content edit (`Commands.Bind`, dictionary/symbol Put/Import) writes its
  file immediately. The watcher reload can land while the next `Save` is in flight:
  `crates/gorca-core/src/commands/profiles.rs:796-823` (`profiles_loaded`, `FileChanged`
  branch) clears `rt.saving` and `rt.control_save` at lines 817-818. When the config task
  answers `ProfilesSaved`, `profiles_saved` at `profiles.rs:1165` finds `rt.saving.take()`
  is `None` and returns without replying; the control task times out with
  `"the reader dropped the control reply"` (`crates/gorca-daemon/src/control/mod.rs:549`).
- **Suggested fix / owner:** rust-engineer (core). Do not drop an in-flight Control1 save
  reply on a watcher reload (correlate/ignore the self-write reload or answer/queue the
  pending reply), and add a regression test for immediate Save after a file-writing
  content edit and after a Save.

### BUG-6 (high): speech viewer stream emits `closed`/`overflow` when idle for 200 ms

- **Evidence:** `protocol.json` FAIL `S-5 viewer stream stays open between utterances
  (BUG-6)`: rows are the expected `speak` event followed ~200 ms later by
  `{"type":"closed","reason":"overflow"}`. `S-5 viewer stream opt-in` PASS for the speak
  event itself.
- **Cause:** `crates/gorca-daemon/src/control/viewer.rs:187-196`: `writer` wraps
  `rx.recv()` in a 200 ms timeout and treats `Err(_)` (no new event) as a stalled viewer,
  setting `overrun` and breaking; lines 213-218 then write `closed/overflow` and shut the
  stream down. Any idle gap longer than 200 ms closes the viewer.
- **Suggested fix / owner:** linux-platform-engineer (Control1 viewer) or rust-engineer.
  Only the socket write should have a timeout (or treat idle `recv` as waiting); closed
  should be reserved for real queue overflow/reader errors. Add a regression test that
  keeps the stream open across an idle period and delivers a second utterance.

### BUG-7 (medium): profile dictionary write ignores `save-pending`

- **Evidence:** `protocol.json` FAIL `S-4 profile dictionary write refuses with
  save-pending while profile is dirty (BUG-7)`:
  `dirty={'profile:firefox-test': ['speech.rate']} reply=(2, []) profile_written=True`.
  A `Dictionaries.PutRule` on `profile:firefox-test` succeeded and wrote the profile
  file while `profile:firefox-test` had a dirty key delta; expected `save-pending`.
- **Cause:** `crates/gorca-daemon/src/control/wire.rs:721-727` (`target_save_pending`)
  strips `"profile:"` to `pid` and checks `st.dirty_map().contains_key(pid)`, but
  `dirty_map` keys are `format!("profile:{id}")` (`crates/gorca-config/src/control.rs:1342,
  1372`). `contains_key("firefox-test")` is always false, so dictionary/symbol writes to
  a dirty profile bypass the refusal.
- **Suggested fix / owner:** linux-platform-engineer (Control1) / rust-engineer. Check
  `format!("profile:{pid}")` (or compare against the original id) and add symbol-profile
  coverage too. `Dictionaries.Rules` / GUI should not write profile files under a dirty
  delta.

### BUG-8 (high): `Profiles.Create` then `Save` silently writes no profile file

- **Evidence:** `protocol.json` FAIL `S-3 Profiles.Create + Save writes the new profile
  file (BUG-8)`: `create=('new-app-4a7db176', [])`, `listed=True`, `save=([],)`,
  `file_exists=False`. `Profiles.List` keeps the row with `created=true, dirty=true`.
  Reproduced in an isolated probe: after Create and Save, `profiles/` contains only
  `firefox-test.toml`; `Dirty` is `{}`.
- **Cause:** `plan_profile_create` inserts the new profile only into
  `deltas.created` (`crates/gorca-config/src/control.rs:977-1030`), with no entry in
  `deltas.profiles`. `plan_save` iterates only `for (id, delta) in &self.deltas.profiles`
  (`crates/gorca-config/src/profiles/edit.rs:658, 729-735`), so a created profile with no
  key delta is never visited and the plan has no steps; it returns
  `SaveRefusal::NothingToSave`. `save_note` does include created profiles
  (`crates/gorca-core/src/commands/profiles.rs:211-235`), so `control_save` starts a save,
  and `control_save_diags` maps `NothingToSave` to empty diagnostics
  (`profiles.rs:1494`), reporting success with no file written.
- **Suggested fix / owner:** rust-engineer (config/core). Iterate the union of
  `deltas.profiles` keys and `deltas.created` keys in `plan_save` (or record an empty
  profile delta on create); do not treat a non-empty save note followed by nothing to do
  as silent success. Add a unit test for create-without-edits + `plan_save` + complete and
  an e2e regression for Create + Save. **Impact:** settings GUI "add profile" appears to
  save but is lost on restart.

## Known limitations / unfixed observations

- `gorca ctl get <key> --json` serializes `value` as a D-Bus `OwnedValue(...)` debug
  string (`OwnedValue(I64(50))`); recorded as INFO, CLI checks assert record/read-back
  behavior. Owner: S-7 CLI.
- `Dirty` omits created profiles (`dirty_map` only walks key deltas); `Profiles.List`
  marks them `created=true, dirty=true`. This makes BUG-8 harder to notice. Confirm
  whether `Dirty` should report created profiles; if yes, fix alongside BUG-8.
- The profile dictionary save-pending refusal is only e2e-tested for `Dictionaries`;
  symbols on `profile:<id>` likely share `target_save_pending` and should be covered
  after BUG-7.
- Viewer redaction cannot be triggered through Control1; only unit tests cover
  secret/echo ids. A real speech backend and long-running viewer idle behavior were not
  tested beyond the fake SSIP server.
- `file-dialog-probe` cannot select a file in a headless `FileChooserDialog` without a
  portal; GUI Import/Export end-to-end through the real file dialog remains BLOCKED
  (the server-side fd import/export is covered in `protocol`). A portal-enabled session
  would be needed for full GUI Import coverage.
- Real `org.gorca.ShellHelper` is absent in a private session; the fake helper proves the
  owner pre-check and `ActivateApp` forwarding, but a real ShellHelper/Shell integration
  needs a live-session smoke test (out of scope here for safety).
- `/usr/lib/gorca/addons` first-party plugin packages are host-global and not isolated by
  `tools/private-session.sh`; if an installed plugin version changes, the Extensions page
  row content changes. The safe-mode check only depends on read-only plugin presence, not
  its name.

## Risks / open questions

- Binary is an uncommitted integrated worktree snapshot with concurrent M15a/LPE WIP.
  After BUG-5/6/7/8 and the concurrent work land, rebuild a clean snapshot and rerun the
  full matrix. The four failures are deterministic in this build; BUG-5 is timing-related
  by nature and should get both an immediate-Save and post-Save regression test.
- `gui-keyboard` uses a single row edit and one extension toggle; it does not exercise
  Save/Revert/Reload buttons or dictionary/symbol GUI editing beyond render/Import
  presence. File-dialog selection is the remaining GUI gap.
- S-5 behavior is verified with a fake SSIP server; real speech, rapid speech and viewer
  overflow under sustained load are not covered e2e.
- Harness helper `apps/gorca-settings/tests/session_helpers.py` lacks a `KEY_S` constant;
  the harness uses literal 31. Adding `KEY_S = 31` there (outside this task's paths) would
  prevent future Ctrl+Z/Ctrl+S confusion.
