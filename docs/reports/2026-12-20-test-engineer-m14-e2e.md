# M14 S-8 partial: real Control1 + real gorca-settings end-to-end verification

Date: 2026-12-20 (run logs timestamped 2026-12-19 UTC). Agent: test-engineer.
Tested artifact: clean `git archive HEAD` snapshot of `a17ab7b4` (the tree that has landed
M14 S-1/S-2 plus S-6 GUI), built into `/tmp/gorca-m14s8-target.cmcGgQ/debug/gorca`
(`cargo build -p gorca-daemon --bin gorca`, `CARGO_INCREMENTAL=0`, 53.84 s).
No commit was made; nothing outside `tests/settings/**` and `docs/reports/**` was changed.
All runs used `tools/private-session.sh` (unique private Wayland display, private session
bus, empty system bus, private AT-SPI bus, headless GNOME Shell); no live bus, desktop,
process or screen reader was touched. Only process groups/PIDs started by the harness were
terminated.

**Concurrency caveat.** The main worktree changed while the runs were in progress (102
modified/untracked entries at the end, including in-flight S-3/S-5/S-7 files such as
`crates/gorca-daemon/src/content.rs`, `control/viewer.rs`, `state_launch.rs`,
`crates/gorca-core/src/commands/control.rs`, `viewer.rs`, `crates/gorca-speech/src/tap.rs`).
The binary tested here is the clean `a17ab7b4` snapshot, not the moving worktree. The
pending S-3/S-4/S-5/S-7 results below are BLOCKED-for-this-binary, not a verdict on the
in-flight slices. BUG-1 and BUG-2 were additionally re-checked against the live tree at
the end and were still present in the source.

Deliverables:
- Harness: `tests/settings/e2e_control1_gui.py`
- Harness README: `tests/settings/README.md`
- Preserved results: `docs/reports/2026-12-20-test-engineer-m14-e2e-results/`
  (`<scenario>.json`, `<scenario>.log`, `data/`, `logs/`). Note: `data/protocol-exception.txt`
  is a stale earlier harness trace from before a GVariant-construction fix; the current
  `protocol.json` supersedes it.

Run commands (per scenario, one private session each):

```sh
. ./env.sh
export GORCA_BIN=/tmp/gorca-m14s8-target.cmcGgQ/debug/gorca
export GORCA_PASSTHROUGH="GORCA_BIN"
OUT=<repo>/docs/reports/2026-12-20-test-engineer-m14-e2e-results

tools/private-session.sh --no-display --quiet -- \
  /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario protocol --out "$OUT"
tools/private-session.sh --unsafe --quiet -- \
  /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario <gui-render|gui-ru|gui-keyboard|gui-unavailable-retry|gui-safemode|activation|file-dialog-probe> --out "$OUT"
/usr/bin/python3 tests/settings/e2e_control1_gui.py --summary --out "$OUT"
```

## Matrix

Totals: **PASS 142, FAIL 10, BLOCKED 27, INFO 8**. FAILs collapse to four product
findings (BUG-1 appears in protocol + gui-render + gui-ru; BUG-2 twice in protocol;
BUG-3 in gui-render + gui-ru; BUG-4 in gui-keyboard) plus their direct consequences.

| Scenario | PASS | FAIL | BLOCKED | INFO | Result |
|---|---:|---:|---:|---:|---|
| `protocol` | 91 | 3 | 21 | 4 | Real server contract passes; BUG-1 (`KeyDef.section`), BUG-2 (safe-mode marker lost on clean restart); S-3/S-4/S-5/S-7 placeholders BLOCKED |
| `gui-render` | 9 | 3 | 0 | 0 | GUI connects and renders real schema 4 chrome/extension row, but BUG-1 hides 7 pages and 60 labels/63 helps; BUG-3 blocks extension a11y audit |
| `gui-ru` | 9 | 3 | 0 | 0 | Russian schema/chrome/pages localized correctly; same BUG-1 (7 pages, 59 labels/63 helps) and BUG-3 |
| `gui-keyboard` | 12 | 1 | 2 | 0 | Focus order, search, target/profile disabling, diagnostics bundle, Cues not-audible all work; BUG-4 (Cues Play buttons all named `Play`); S-3 edit/toggle pending |
| `gui-unavailable-retry` | 6 | 0 | 0 | 0 | `--check` exit 3, Retry after daemon start, MF-12 signal binding after Retry all pass |
| `gui-safemode` | 10 | 0 | 0 | 1 | Banner, MF-13 CamelCase switch ON across Changed refresh, disabled content controls, global enabled, switch-off warning all pass |
| `activation` | 4 | 0 | 3 | 1 | Desktop entry launch + second-instance `--page=diagnostics` + Orca KeyboardMonitor owner pass; S-7 `settings.open`/ShellHelper pending |
| `file-dialog-probe` | 1 | 0 | 1 | 2 | Standalone GTK4 `Gtk.FileDialog` opens in-process `FileChooserDialog` without portal; S-4 blocks GUI Import |
| **Total** | **142** | **10** | **27** | **8** | |

### Verified PASS areas

- **Wire contract (protocol):** introspection XML matches shipped
  `org.gorca.Control1.xml` field-by-field across 8 interfaces; root properties
  `Version=1 UiLanguage=en SafeMode=false Dirty=false`; `Ping=1`.
- **Schema 4:** 77 core key paths equal `gorca config defaults`, plus 3 ext-test keys
  (80 total); 17 sections; types/defaults/bounds/metadata valid in en and ru; localized
  labels/helps/section titles/options (77/80 labels and helps differ between en and ru);
  `extensions.disabled` present `since=4` default `[]`; flags bits match ADR-0011.
  No `ui.language` key (UiLanguage derives from `speech.language`) — expected schema 4.
- **Reads/layers:** `GetEffective` global/profile/ctx/ext/subset and errors;
  `GetLayer` global/profile/defaults/unknown; `Dirty` empty; `Profiles.List/Pins/Active`
  (firefox -> `firefox-test`); `Commands.List` 274 commands localized, browse binding `z`
  for `report.position_cycle` overridden; `Speech.Voices` 2 configured voices
  (`complete=false`, paging/limits/errors); `Speech.Cues` 71 cues; `Extensions.List`
  lists `ext-test`; `PlayCue(boundary)` returns `not-audible`.
- **Pre-validation diagnostics:** invalid target, unknown key, wrong type, range,
  base-key-in-profile, volume floor, profile CRUD not-found, bad chord (Bind/Unbind), bad
  trigger, unknown cue — all return the expected `Diag` without a write.
- **Diagnostics bundle:** real bundle tar.zst under state dir contains
  `manifest.toml`, `config/gorca.toml`, `config/keymap.toml`, `versions.toml`,
  `state/session.toml`, `state/counters.toml`, `extensions.toml`, `journal/gorca.log`;
  HOME is replaced with `~` and `password = "hunter2"` becomes `<secret>`.
- **Limits/events:** `GetSchema` flood returns `Error.Busy` (22 ok, 13 Busy; rate limiter);
  external config edit reloads live (rate 70 -> 71) and emits `Changed(settings, profiles,
  commands, extensions)`; `Dirty` stays empty.
- **Safe-mode refusals (forced `--safe-mode`):** profile `Set`, `Profiles.Create`,
  `Commands.Bind` return `Error.Unavailable("safe mode")`; `SetSafeMode` warning and
  marker clear work; `Root.Restart` replies then exits 75.
- **GUI accessibility/chrome (rendered pages):** sidebar list named/described; search,
  menu, target selector, Save/Revert, status button named/described; extension switch
  `ext-test, enabled` from real server; RU chrome (`Поиск по настройкам`, `Цель
  изменения`, pages) localized; rendered claimed/ext/advanced controls (`speech.backend`,
  `speech.output_module`, `ext.ext-test.level`, `keyboard.double_tap_guard_ms`) carry
  schema help.
- **Keyboard/GUI flows:** Ctrl+F focus order search -> menu -> sidebar -> page content;
  sidebar arrows; target selector Global -> Profile: Firefox -> Global; base key
  `Speech backend` disabled in profile with `Can only be changed globally.`; Diagnostics
  Save bundle writes a real file and reports path; Cues Play reaches real `PlayCue` and
  shows `Error: cues are not audible`; extension toggle and schema-row edit reach the
  daemon and surface its pending S-3 error; config file hash unchanged.
- **Unavailable/Retry:** `gorca-settings --check` exits 3 with no daemon; unavailable
  window shows Retry (keyboard-focused); after daemon starts, Space on Retry connects;
  external backend edit appears as `Speech Dispatcher (SSIP)` (MF-12 retry signal binding
  works with real `Changed`).
- **Safe mode GUI:** banner visible; Diagnostics `Safe mode` switch ON with real
  `SafeMode=true` CamelCase property and stays ON after a real `Changed` refresh (MF-13
  fixed); profile switch disabled with safe-mode reason; extensions skipped (empty page,
  ADR-0013); dictionary Add disabled with safe-mode reason; global `Speech backend`
  remains sensitive; switch-off shows `Warning: restart to apply this change`, writes the
  marker, and switch remains ON while daemon runs.
- **Activation:** shipped desktop entry has `Exec=gorca-settings`,
  `DBusActivatable=false`; `GDesktopAppInfo` PATH launch starts the real GUI and connects;
  second `gorca-settings --page=diagnostics` forwards to the running instance (rc 0);
  `--impersonate-orca` daemon owns `org.gnome.Orca.KeyboardMonitor`.
- **FileDialog:** standalone GTK4 `Gtk.FileDialog.open` in the private headless session
  creates a real `FileChooserDialog` titled `File dialog probe` (no xdg portal in the
  private session; in-process GTK fallback; probe times out waiting for a user as expected).

## Bugs for owners

### BUG-1 (blocker for real data): `KeyDef.section` is a localized title, but the GUI treats it as a section id

- **Evidence:** `protocol.json` FAIL `KeyDef.section uses section ids (GUI page mapping
  contract)` — 80/80 keys carry a localized title (e.g. `Browse mode`, `Speech`,
  `Extension ext-test`). `gui-render.json`: actual 11 sidebar pages
  (`General, Speech, Keyboard and Commands, Profiles, Dictionaries, Symbols, Sounds and
  Cues, Extensions, Diagnostics, Speech Viewer, Advanced`) vs 18 expected; missing
  `Echo and Editing, Verbosity and Reports, Text, Browse mode, Terminal, Virtual actions,
  Mouse`. 60/80 labels and 63/80 helps never appear in AT-SPI (`gui-render` data
  `gui-render-gui-render-missing-keys.json`; exact node dump in
  `gui-render-gui-render-pages.json`). `gui-ru.json`: 7 Russian pages missing, 59 labels /
  63 helps missing. Only claimed paths + `ext.*` + advanced-flag rows render (16 rows).
- **Cause:** core resolves labels/helps/titles then stores the localized section **title**
  in `KeyDef.section`:
  - `crates/gorca-config/src/control.rs:264-283` (`resolve_core_meta`, line 267
    `catalog_or(lang, &meta.section_key, def.section)` where `section_key` is
    `settings-section-<id>`, built at `:188`);
  - `crates/gorca-config/src/control.rs:342` (`resolve_ext_meta`, line 343
    `section_title(lang, "ext.<ext>")`);
  - tests codify the title behavior: `crates/gorca-config/tests/control_plans.rs:148`
    (non-empty only) and `:1137-1152` (expects localized title for ext);
  - GUI expects ids: `apps/gorca-settings/gorca_settings/app.py:568-598`
    (`hosts.get(defn.section)`, `auto_sections.setdefault(defn.section)`), and renders
    `schema.section_title(section)` against `schema.sections` ids in
    `schema.py:112-122` / `pages/base.py:114-125`; `pages/*.py` `host_sections` are ids.
  - ADR-0011 §2.3 (`docs/adr/0011-settings-control-boundary.md:282`) says only “section
    titles localized”, which is ambiguous; `GetSchema` has a separate `sections a(ss)`
    map `(id, localized title)`.
- **Recommended fix (core, low-risk):** put the section **id** in `KeyDef.section`
  (`def.section` for core; `format!("ext.{ext}")` for ext) and keep the localized title
  only in the `sections` map. Update `control_plans.rs:148,1137-1152` and the ADR wording
  to say `section` is an id whose title is in `sections`. The GUI and fake server already
  use ids, so no GUI change is needed. Alternative GUI-only inverse lookup
  (`sections` title -> id) is brittle for localized/duplicate titles.
- **Owner:** rust-engineer (`crates/gorca-config/src/control.rs`, tests) + tech-writer
  (ADR wording); re-run `protocol`, `gui-render`, `gui-ru`.
- **Live tree:** bug still present in `crates/gorca-config/src/control.rs` at end of run.

### BUG-2: `SetSafeMode(true)` marker is lost on clean stop/Restart

- **Evidence:** `protocol.json` FAIL `session.toml keeps safe_mode=true after clean
  Restart exit (BUG-2)` — marker is `safe_mode = true` while running, but after
  `Root.Restart` exits 75 the file is `phase = "stopped"`, `safe_mode = false`; a daemon
  restarted without `--safe-mode` reports `SafeMode=false` (verified directly in the
  `daemon-after-marker` run). Protocol still verifies the refusal contract with forced
  `--safe-mode` in a separate run.
- **Repro:** `protocol` scenario lines around `SetSafeMode(true)` -> check marker ->
  `Root.Restart` -> wait exit 75 -> inspect `$XDG_STATE_HOME/gorca/session.toml` -> start
  daemon without `--safe-mode` -> `Properties.Get(SafeMode)` is false.
- **Cause:** clean shutdown writes a stale session record *before* `finish_clean` reloads
  the externally edited marker:
  - `crates/gorca-daemon/src/lib.rs:1135-1136` calls
    `session_phase(&session_cell, Phase::Stopping)` -> `state.rs:412-415` `set_phase`
    immediately persists the in-memory `SessionRecord` whose `safe_mode` is still the
    startup value (`false`);
  - `crates/gorca-daemon/src/lib.rs:1146-1147` then calls `session_finish_clean` ->
    `state.rs:426-435` `finish_clean` reloads `session.toml`, but the marker was already
    overwritten by the stopping write, so it reloads `false` and writes `stopped` false.
  - The same clobbering occurs for the CLI/Signal `session.safe_mode_on/off` path that
    writes the file while the daemon runs if the daemon then stops cleanly.
- **Fix:** do not persist a stale `safe_mode` in the `Stopping` phase (reload external
  `safe_mode`/`failures` before any persist, e.g. inside `set_phase` when phase != Running
  or make `set_phase` only change phase in the file), and add a regression test:
  `SetSafeMode(true)` -> clean stop/Restart exit 75 -> next `Session::start` reports
  `safe_mode=true` and `StartupState::safe_mode=true`. Re-run `protocol`.
- **Owner:** daemon supervision/state (rust-engineer or linux-platform-engineer per
  M11/M14 split). **Live tree:** `state.rs` stopping/finish_clean logic was unchanged at
  end of run.

### BUG-3: Every Cues Play button has accessible name `Play` (71 identical names)

- **Evidence:** `gui-render` node dump (`data/gui-render-gui-render-pages.json`, page
  `Sounds and Cues`): 71 buttons with `name="Play"` (plus Menu/Revert/Save/Close);
  `gui-keyboard.json` FAIL `keyboard: Cues Play button has a unique cue-specific
  accessible name` — focused button is `name='Play'`,
  `desc='Not audible on the current speech backend'` instead of
  `Play cue Line boundary`.
- **Cause:** `apps/gorca-settings/gorca_settings/pages/cues.py:76-78` creates
  `Gtk.Button(label=_("cue-play"))` then calls
  `set_a11y(btn, _("cue-play-name", label=cue.label), desc)`. `_("cue-play-name", ...)`
  returns `Play cue Line boundary` (verified directly), and
  `rows.py:29-42 set_a11y` calls `update_property(LABEL)`, but GTK4 exposes the button's
  visible label `Play` over AT-SPI; the description is applied. All 71 cue buttons are
  therefore indistinguishable to a screen reader.
- **Fix:** set the button's accessible name effectively for text buttons (e.g. use the
  unique label as the visible text? or update the accessible name on a child/after map,
  or use a labelled button/icon+text pattern that exposes `cue-play-name`; verify with
  AT-SPI). Add a real/fake assertion that Play button names are unique and match
  `Play cue <label>`. Also check other text buttons that intentionally override the
  visible label.
- **Owner:** python-engineer (`apps/gorca-settings`).

### BUG-4: Extension schema keys with optional empty `help` produce undescribed controls

- **Evidence:** `gui-render`/`gui-ru` FAIL `interactive nodes on every visited page named
  and described` — 3 errors on Extensions: `undescribed combo box 'a'`,
  `undescribed toggle button 'a'`, `undescribed check box 'secret'`. The fixture manifest
  (`EXT_MANIFEST` in the harness) defines `ext-test.mode` and `ext-test.secret` without
  optional `help`; `GetSchema` correctly returns `help=""` (ADR-0011 says ext
  label/help are optional, `docs/adr/0011-settings-control-boundary.md:383-384`);
  `crates/gorca-config/src/control.rs:339-342` uses `meta.help.clone().unwrap_or_default()`.
- **Cause:** GUI rows pass schema `help` directly as accessible description
  (`rows.py` BoolRow/OptionCombo builders; `pages/base.py:114-125`), so empty help means
  empty description on the inner switch/combo. The a11y contract expects every
  interactive control to have a name and description; a real extension can legally omit
  help.
- **Fix:** in GUI row builders fall back to something meaningful when `help` is empty
  (e.g. key path or label, localized “Setting for extension …”), or ensure the control
  inherits the row label as description; add a fake-server test with empty help.
- **Owner:** python-engineer (`apps/gorca-settings`). Severity: medium-low (only ext keys
  without help).

## Pending slices in the tested snapshot (BLOCKED evidence)

These are placeholders in `a17ab7b4` (live worktree has in-flight work for them); the
harness reports exact errors and will re-test when rebuilt.

- **S-3 reader write path (13 protocol BLOCKED + 2 GUI BLOCKED):**
  `Root.Save`, `Root.Revert`, `Root.Reload`, `Settings.Set`/`Reset` (global/profile),
  `Profiles.Create/Rename/Delete/SetEnabled/SetPin`, `Commands.Bind`/`Unbind`,
  `Extensions.SetEnabled(ext-test)`, `PreviewVoice` all return
  `Error.Unavailable("the reader control path is not available")` or
  `"keymap edits are not available yet"`; config/state files unchanged. Source:
  `crates/gorca-core/src/commands/handlers.rs:1061-1064` (`ControlMsg::Control` placeholder),
  `crates/gorca-daemon/src/control/wire.rs` keymap placeholders. In the GUI, clicking a
  setting or switching `ext-test` hits this Unavailable and the GUI treats it as app
  unavailable (`Error: gorca is not running` detail `unavailable: the reader control path
  is not available`), disabling controls; re-test write round-trip, backups, locks,
  save-pending, stale-hash/conflict and GUI status after S-3 lands. A bad-chord Bind
  request pre-validation passes (fixed test chord `bogus+a`; `gorca+nonsense` is a
  syntactically valid key name).
- **S-4 dictionaries/symbols content:** `Dictionaries.List` and `Symbols.List` return `[]`
  placeholders; rules/put/delete/import/export/preview flows unavailable
  (`Dictionaries.Preview` -> `Unavailable: dictionary preview is not available yet`);
  GUI dictionaries/symbols pages show empty lists; Import disabled because no writable
  dictionary/symbol is selected. Standalone `Gtk.FileDialog` works (see above); end-to-end
  Import with real file selection remains blocked until S-4 lists populate.
- **S-5 viewer/voice inventory:** `Speech.OpenSpeechViewer` returns
  `Unavailable("the speech viewer is not available yet")`; `Speech.Voices` returns only 2
  configured voices with `complete=false`; viewer stream opt-in/redaction cannot be tested
  yet. Diagnostics bundle redaction is verified independently. Cues `PlayCue` path works
  and reports `not-audible` when no audible speech backend.
- **S-7 settings.open/ShellHelper activation:** `Commands.List` has 274 commands without
  `settings.open`; `gorca config check` rejects a chord bound to `settings.open`
  (`unknown command settings.open`); `org.gorca.ShellHelper` is unowned in the private
  session. Desktop-entry launch via `GDesktopAppInfo` and second-instance `--page`
  forwarding pass; `--impersonate-orca` owns `org.gnome.Orca.KeyboardMonitor`. Live
  worktree now contains `state_launch.rs`, `settings.open` in `table.rs`, and content
  wiring; re-run `activation` after building it (ShellHelper branch still needs a helper
  or a session where it is owned).

## Reviewer gaps and fixture drift

- **CmdInfo context (SF-13): confirmed still open by contract.** `Commands.List` returns
  5 fields `(sssbb)` (`apps/gorca-settings/org.gorca.Control1.xml:19,229-233`; protocol
  PASS “CmdInfo has no context field” with browse-only `z` binding). The GUI
  `keyboard.py:242-268` `_unbind` must pick a context from the Bind form (`self._ctx`)
  because the list does not report the context of the effective chord. Fix needs a wire
  field/extension or per-context listing; not fixed in this snapshot.
- **lowercase vs CamelCase properties:** fixed in the GUI and verified against the real
  daemon: `DiagnosticsPage.fetch` reads `props.get("SafeMode", ...)`, and the real
  `SafeMode=true` keeps the switch ON across a real `Changed` refresh (MF-13 PASS).
- **Real `Gtk.FileDialog`:** verified standalone in the private headless display (opens
  `FileChooserDialog` titled `File dialog probe`; no xdg portal; in-process fallback).
  GUI Import path remains unreachable while S-4 lists are empty.
- **Fake-server drift:** `apps/gorca-settings/tests/fake_control.py` serves 34 keys and
  14 sections (including `ui.language`, absent from real schema 4 and still claimed by
  `pages/general.py:15`) with section IDs; the real server has 77 core + ext keys, 17
  sections, and localized titles in `KeyDef.section`. This is why the fake tests pass
  while the real GUI drops 64 keys/pages (BUG-1). Fake fixtures should use schema-4 IDs
  and match the real key set, or at least keep one scenario against the real server.

## Residual risks / not verified

- Live-worktree S-3/S-4/S-5/S-7 implementations were not compiled or exercised; the
  snapshot binary is from `a17ab7b4`. A re-run after those slices land is required for
  write round-trip, backups/locks/save-pending, dictionary/symbol/file-dialog, viewer
  stream/redaction, and `settings.open`/ShellHelper activation.
- ShellHelper activation was not testable privately (no owner; no fake helper in this
  harness); plain-spawn fallback code lives in the live worktree, not the tested binary.
- Busy/stale-hash and save-pending GUI error paths need real writes to occur (S-3).
- The private session has no portal/voicego/SSIP server; `OpenSpeechViewer`/cue
  audibility were tested only for protocol/UI error behavior, not audio output.
- `data/protocol-exception.txt` is a superseded harness trace (kept, not a product
  failure). Build directories under `/tmp` are removed after preserving evidence.
