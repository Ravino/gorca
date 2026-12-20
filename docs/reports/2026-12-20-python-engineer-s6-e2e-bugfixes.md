# S-6 GUI e2e bugfixes (BUG-3 / BUG-4)

Date: 2026-12-20. Agent: python-engineer.
Scope: `apps/gorca-settings` plus GUI a11y/keyboard tests and the GUI e2e harness.
No Rust crate was changed; no commit was made; all runs used `tools/private-session.sh`
(one GUI application per private session, live desktop/buses untouched).

## Fixes

### BUG-3: duplicate cue Play button accessible names

- Cause: `Gtk.Button(label=...)` exposes the visible label text as its AT-SPI name and ignores
  `update_property(LABEL)` (measured on GTK 4.18); description updates still apply.
- Fix: new `make_text_button(visible, accessible_name, description)` in `rows.py` creates an
  empty `Gtk.Button` with an explicit `Gtk.Label` child, then sets name/description/tooltip.
- Applied to every text button whose accessible name intentionally differs from its visible text:
  - `pages/cues.py` Play buttons: `cue-play-name` ("Play cue {label}" / "Воспроизвести сигнал
    {label}") with cue help/not-audible description.
  - `pages/keyboard.py` Unbind buttons (`command-unbind-name`).
  - `pages/dictionaries.py` delete-rule buttons (`rule-delete-name`).
  - `pages/symbols.py` delete-symbol buttons (`sym-delete-name`).

### BUG-4: extension keys with empty `help` had undescribed controls

- Cause: schema rows passed `KeyDef.help` directly; extension manifests may omit optional
  `help`, so `GetSchema` returns `help=""`.
- Fix: `setting_description(label, path, help_text)` in `rows.py` falls back to localized
  `row-default-help` ("Setting {label}." / "Настройка «{label}».") in en/ru.
- Wired through all `RowEditor` types (bool/switch, int, slider, enum, str, strlist, map),
  `SwitchControl` and `OptionCombo`. Visible subtitles keep the original (possibly empty) help;
  accessible descriptions always get the fallback.
- Added four fake-server extension keys with empty help covering bool/enum/int/str:
  `ext.demo.blank_flag`, `blank_mode`, `blank_limit`, `blank_text`.

## Tests updated

- `apps/gorca-settings/tests/fake_control.py`: empty-help extension fixtures (schema count 34→38).
- `apps/gorca-settings/tests/test_schema_render.py`: asserts fallback descriptions on the inner
  focus widget and row base description for the four empty-help keys; asserts cue button visible
  label, unique `cue-play-name` accessible labels and descriptions; asserts unique accessible names
  for command unbind, dictionary delete and symbol delete buttons.
- `apps/gorca-settings/tests/a11y_audit.py`: fails on duplicate/generic cue Play names, requires
  the exact cue-name set, and requires the localized fallback description on every empty-help key.
- `apps/gorca-settings/tests/keyboard_walk.py`: new keyboard step on the Cues page (Alt+9):
  verifies the three unique cue names/descriptions, Tabs to the first Play button, presses Space,
  checks fake `Speech.PlayCue(id=lock-on)` and the cue-played status.
- `tests/settings/e2e_control1_gui.py`: waits for the new cue Play names; made page navigation
  resilient to the now-fixed schema section ids (BUG-1 in the live tree): `_goto_alt` cycles pages
  with Ctrl+Page_Down/Up instead of relying on old page indices, sidebar focus skips enabled
  Save/Revert buttons, sidebar arrow test expects Echo and Editing, and the live S-3 write path's
  accepted edits/toggles are detected instead of requiring the old S-3 placeholder error.

## Verification (all in private sessions)

| Run | Result |
|---|---|
| `catalog_audit.py` | PASS en=370 ru=370 |
| `test_schema_render.py` (14 scenarios, each in its own session) | all PASS |
| `a11y_audit.py --lang en` | PASS 14 pages, 38 schema keys |
| `a11y_audit.py --lang ru` | PASS 14 pages, 38 schema keys |
| `keyboard_walk.py walk` / `save-error` / `unavailable` | PASS (each own session) |
| e2e `gui-render` against live-tree daemon | 12 PASS, 0 FAIL |
| e2e `gui-ru` against live-tree daemon | 12 PASS, 0 FAIL |
| e2e `gui-keyboard` against live-tree daemon | 15 PASS, 0 FAIL |
| e2e total (`--summary`) | PASS=39 FAIL=0 BLOCKED=0 INFO=0 |

Real Control1 evidence (`gui-render`/`gui-ru` page dumps):
- 71/71 Play buttons unique in en (`Play cue Line boundary`, ...) and ru
  (`Воспроизвести сигнал Граница строки`, ...).
- `ext-test.mode` combo/toggle description `Setting Test mode.` (ru `Настройка «Test mode».`);
  `ext-test.secret` check box description `Setting secret.`
- `gui-keyboard`: focused Play button name `Play cue Line boundary`, description
  `Not audible on the current speech backend`; Space reaches real `PlayCue` and reports
  `cues are not audible`.

The live-tree daemon binary was built locally as `<repo>/target/debug/gorca`
(`. ./env.sh && CARGO_INCREMENTAL=0 cargo build -p gorca-daemon --bin gorca`, 57.28 s) only to
drive the real Control1 e2e; the source tree was not modified.

## Evidence

- `docs/reports/2026-12-20-python-engineer-s6-e2e-results/`
  - `summary.txt`, `gui-render.json`, `gui-ru.json`, `gui-keyboard.json` and `.log` files
  - `data/gui-render-gui-render-pages.json`, `data/gui-ru-gui-ru-pages.json`
  - `logs/a11y-en.log`, `logs/a11y-ru.log`, `logs/keyboard-walk.log`,
    `logs/keyboard-save-error.log`, `logs/keyboard-unavailable.log`,
    `logs/catalog-audit.log`, `logs/test-schema-render.log`

## Remaining / risks

- No commit; `tests/settings/e2e_control1_gui.py` remains untracked as created by test-engineer.
  The harness now targets the fixed schema-id page list; a run against the old snapshot binary
  still works for `_goto_alt` (Alt accelerator is tried first) but the keyboard scenario expects
  the fixed page order and live S-3 write behavior.
- `target/debug/gorca` was built from the moving live worktree; it is verification-only evidence.
- BUG-1 and BUG-2 are Rust-side findings outside this task. BUG-1's live worktree source is fixed
  (all 19 pages rendered and e2e `gui-render`/`gui-ru` pass); BUG-2 was not re-verified.
- `Gtk.DropDown` still exposes the selected option text as its name (GTK override), so the
  ext-test.mode combo is named `a` with row label `Test mode` as sibling and a description now
  present; not changed.
