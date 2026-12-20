# M14 S-6 — `gorca-settings` GTK4/libadwaita client (fake Control1)

Date: 2026-12-19
Author: python-engineer
Status: implemented and verified against `apps/gorca-settings/tests/fake_control.py`; real daemon
wiring belongs to S-1..S-5 and S-8.

## Owner questions (defaults taken)

- **Q1 — Python PyGObject vs Rust gtk4-rs:** kept the default **Python with system PyGObject**
  (`/usr/bin/python3`, GTK 4.18, libadwaita 1.7). It is a thin client of `org.gorca.Control1`:
  all typed calls and deadlines live in `control.py`, and the plain-binary install layout ships
  the package under `PREFIX/lib/gorca/settings/` with no third-party Python dependency beyond
  PyGObject. Rust gtk4-rs remains an option if startup latency or packaging later favours it.
- **Q2 — `gorca+ctrl+comma`:** kept as the **provisional** `settings.open` binding
  (`apps/gorca-settings/i18n/en.msg:255`, fake fixture and docs unchanged); no core contract or
  preset change was made. It stays provisional until P-13/S-8 validates desktop activation.

## What landed

### Client and schema model

- `apps/gorca-settings/gorca_settings/control.py` — typed `Gio.DBusProxy` client built from the
  shipped `org.gorca.Control1.xml`, deadlines (250 ms quick, 2 s file, 10 s diagnostics), owner
  UID check, `Changed` coalesced at 100 ms, property/owner listeners, `close()` for retry.
- `apps/gorca-settings/gorca_settings/schema.py` — typed values (`b|x|s|as|a{sb}`), schema/profile/
  rule/info dataclasses, section lookup.
- `apps/gorca-settings/gorca_settings/rows.py` — row widgets per ADR-0011 §2.7 (bool, int, slider
  int, enum, str, str list, map); 100 ms per-key debounce and serialization lives in `app.py`;
  accessible-name/description helpers and a dropdown-popup accessibility hook.
- `apps/gorca-settings/gorca_settings/pages/*.py` — General, Speech, Echo/Editing,
  Verbosity/Report, Keyboard/Commands (bind/unbind), Profiles (list, create/rename/delete,
  enable, pin, triggers, diff vs global), Dictionaries and Symbols (select, paged rules,
  add/delete, import/export via file dialog + fd, preview, read-only tables), Sounds & Cues,
  Extensions (enable toggles + read-only plugin rows + manifest keys), Diagnostics (bundle,
  restart, safe mode), Speech Viewer (fd JSON-line stream, open/close/clear) and Advanced.
  Auto pages are generated for schema sections without a fixed host; empty pages are omitted
  (A11Y-5). Every fixture schema key is rendered exactly once; `profiles.rows` is rendered by
  the Profiles page as its list group title/help while all other keys are attached once in
  `rows_by_key`.

### Window and behaviour (`app.py`)

- Header: target selector (Global + profiles), search entry, Save/Revert, application menu
  (Reload, Diagnostics, About), safe-mode banner; sidebar list (one Tab stop, arrows switch
  pages, Tab/Shift+Tab leave to page content/Menu); page stack; persistent focusable status
  button with description. Accelerators: Ctrl+S/Z/R/F, Ctrl+Page_Down/Up, Alt+1..9.
- Save/Revert/Reload flush/discard pending edits, show persistent status, reload warnings and
  error diagnostics; errors revert the widget to the server value and move focus to status;
  timeouts map to "gorca is busy" and reconcile; reload and `Changed` merge values while
  preserving dirty rows and pending edits. Dirty state follows properties and optimistic edits.
- Target selection re-reads `GetEffective` + profile `GetLayer`, disables base keys with
  `key-global-only` (and all profile rows in safe mode with the safe-mode reason), and restores
  the global target.
- Lifecycle: `org.gorca.Settings` unique GApplication with `--page/-p`, `--check` (0/3),
  `--version/-V` handled before GApplication so they never quit a running primary; second
  launch presents the existing window and switches page. Unavailable startup shows a status
  page with Retry (owner watcher reconnects) and exits 3 when closed (`--check` also exits 3).
- Startup focus goes to the search entry (`map`/`is-active` hooks); search filters pages/rows
  and Enter focuses the first matching row; Escape clears; no-results is a warning status.
- Safe mode banner, restart confirmation dialog, status dialog, About, and destructive
  dialogs use `show_confirm`/`_present_dialog` with Escape cancel, focus trap and focus return;
  response buttons carry accessible descriptions.
- Packaging: `apps/gorca-settings/gorca-settings` launcher (system `/usr/bin/python3`,
  bytecode writes disabled, package lookup for dev/system installs),
  `org.gorca.Settings.desktop` (`DBusActivatable`, localized names, `Icon=preferences-desktop`,
  `Exec=gorca-settings`). `tools/install-dev.sh` installs/uninstalls `gorca-settings`,
  `PREFIX/lib/gorca/settings/{gorca_settings,i18n,org.gorca.Control1.xml}` and the desktop file
  (tar copy excludes `__pycache__`); `docs/user-guide/install.md` already documents the three
  runtime packages and destination table.

### Measured GTK 4.18 / libadwaita 1.7 accessibility gaps and workarounds

These were measured in the private headless session and are recorded for reviewers/future GTK
upgrades:

1. `Adw.SpinRow` is exposed with role PRESENTATION (absent from AT-SPI) → `IntRow` and
   `SliderIntRow` use an `Adw.ActionRow` + `Gtk.SpinButton`/`Gtk.Scale` (sliders keep a spin-box
   equivalent, A11Y-2).
2. `Adw.ComboRow` drops its accessible description over AT-SPI → `EnumRow` and `OptionCombo`
   use `Adw.ActionRow` + `Gtk.DropDown`; the dropdown's name is synchronised with the selected
   value because GTK overrides it, while its description (help + disabled reason) survives.
3. `Adw.SwitchRow` drops the accessible description on both row and inner switch →
   `SwitchControl` uses a plain `Gtk.Switch` inside an `Adw.ActionRow`; both carry name/help.
4. `Gtk.DropDown`'s popup list items are focusable `GtkListItemWidget`s with empty accessible
   name/description; the focused option was an unnamed list item. `make_dropdown` hooks the
   internal `Gtk.Popover` `show`/`map` signals and copies each option label and the dropdown
   help onto the list items. A custom `Gtk.SignalListItemFactory` reused across popup opens was
   rejected: it caused a SIGSEGV on popup close in the private session.
5. `Adw.ActionRow` is exposed as a list item whose title/subtitle are child labels and whose
   description property stays empty; the actual interactive controls inside the row carry names
   and descriptions. Non-focusable rows are excluded from the description check, while sidebar
   page rows (focusable) are verified to have descriptions.
6. A plain non-focusable `Adw.ActionRow` placed between two rows with focusable suffix buttons
   broke forward Tab traversal between those buttons in `Gtk.ListBox` → the Diagnostics bundle
   result row was moved into its own group, and forward/backward Tab now visits both Save
   diagnostics bundle and Restart gorca.
7. GTK propagates sensitivity for input, but AT-SPI reports the inner control's own sensitive
   property; `RowEditor.set_edit_allowed` now sets sensitivity on all descendants explicitly, so
   disabled profile/base rows read as insensitive over AT-SPI and carry the reason in the
   control description. `EnumRow` also preserves the reason description across value updates.
8. `Adw.Banner` started visible/revealed unexpectedly when added as a top bar; both
   `set_revealed` and `set_visible` are set from the safe-mode state.
9. Sidebar focus: the `Gtk.ScrolledWindow` stays focusable and the list rows stay focusable, and
   a capture `EventControllerKey` on the list intercepts Tab/ISO_Left_Tab so the whole sidebar
   is a single Tab stop; arrow keys change the selected page.
10. `Adw.AlertDialog` response buttons had empty accessible descriptions; `_decorate_dialog_button`
    sets the dialog response descriptions after creation. The alert node itself exposes its
    title; the body is a child label. Focus traps inside the dialog and returns to the opener
    on close/Escape.

## Tests and verification

All tests run with system `/usr/bin/python3` inside `tools/private-session.sh` (display mode;
`--unsafe` is only used to enable Shell `Eval` inside the private headless Shell for focusing the
window — the fallback clicks the AT-SPI frame titlebar; the live session is never touched). Tests
start fake Control1 and the app in recorded process groups and terminate only those PIDs.

Commands and results (run separately so each GUI run has its own private a11y registry/session;
a second GTK app started after a first exits in the same private session stops receiving AT-SPI
updates and keyboard focus in this environment):

```sh
. ./env.sh
/usr/bin/python3 -m py_compile apps/gorca-settings/gorca-settings \
  apps/gorca-settings/gorca_settings/*.py apps/gorca-settings/gorca_settings/pages/*.py \
  apps/gorca-settings/tests/*.py
# clean

tools/private-session.sh --quiet -- /usr/bin/python3 apps/gorca-settings/tests/test_schema_render.py
# PASS schema / bindings / ru / save-error / reload-warning / safe-mode / restart / unavailable

tools/private-session.sh --quiet --unsafe -- /usr/bin/python3 apps/gorca-settings/tests/a11y_audit.py --lang en
# PASS a11y-audit-en: 14 pages, 34 schema keys
tools/private-session.sh --quiet --unsafe -- /usr/bin/python3 apps/gorca-settings/tests/a11y_audit.py --lang ru
# PASS a11y-audit-ru: 14 pages, 34 schema keys

tools/private-session.sh --quiet --unsafe -- /usr/bin/python3 apps/gorca-settings/tests/keyboard_walk.py walk
# PASS keyboard-walk
tools/private-session.sh --quiet --unsafe -- /usr/bin/python3 apps/gorca-settings/tests/keyboard_walk.py save-error
# PASS keyboard-walk-save-error
tools/private-session.sh --quiet --unsafe -- /usr/bin/python3 apps/gorca-settings/tests/keyboard_walk.py unavailable
# PASS keyboard-walk-unavailable
```

- `test_schema_render.py` (8 scenarios): schema coverage 34 keys exactly once (except custom
  `profiles.rows` group), 14 pages, row types/values, debounce coalescing (two edits → one Set
  with latest value), per-key serialization (no overlap, latest wins), Save/Revert/Reload,
  range error revert + status focus + dirty false, timeout → busy, profile target/base disabling,
  search/filter/Enter jump/no-results, profiles CRUD/pin/diff/triggers, dictionaries/symbols
  paging/add/delete focus/import/export/preview/read-only, commands bind/unbind, cues play,
  extensions toggle + warning + focus, diagnostics bundle, safe-mode warning/reconcile, viewer
  stream open/clear/close/reopen, single-instance second launch with `--page speech`, Russian
  schema/chrome, `--save-error disk-changed`, `--reload-warning`, safe mode banner/target
  restrictions, restart exit 75, unavailable `--check` 3 → Retry recovery.
- `a11y_audit.py` (en and ru, 14 pages each): every checked interactive role has a non-empty
  accessible name; non-list-item controls have descriptions; sidebar rows are named/described;
  search/menu/target/status chrome has labels/descriptions; all 34 schema labels and helps from
  `GetSchema` are present; all 14 pages are reached; Ctrl+F → Tab order starts
  search → menu → sidebar → page content without unnamed/undescribed focus; the target dropdown
  popup options are named/described. Captured page node counts: 111–243 per page.
- `keyboard_walk.py`: keyboard-only virtual input (RemoteDesktop) covers focus order, sidebar
  arrows/single Tab stop, switches with Space + dirty/Save (Ctrl+S)/Revert (Ctrl+Z), slider and
  spin-box arrow edits, dropdown selection with named/described popup options, expander + child
  switch, search typing/Enter jump/spin edit/Escape/no-results, text entry debounce, target
  selector Global → Profile: Firefox (base key disabled with reason) → Global, menu popover
  Escape focus return and Diagnostics activation, bundle save, restart dialog Escape + focus
  return, viewer open/close; save-error focuses status and opens/closes the status dialog with
  focus return; unavailable window focuses Retry and closes on Alt+F4 with exit code 3.
- Installer check: scratch `install-dev.sh --system --prefix TMP/usr ...` installed the launcher,
  package, catalogs, XML and desktop file, created zero `__pycache__`/`.pyc` files during install
  or after running `gorca-settings --version` (prints `gorca-settings 0.1`), and
  `--system --uninstall` removed them.
- Catalog parity: `i18n/en.msg` and `i18n/ru.msg` both contain 364 keys with matching
  placeholders; every static catalog key used by the app resolves (checked with a local parity
  script; `cargo xtask strings` scanning of `apps/gorca-settings` is Arm A/S-8 work).

## Remaining wiring to real Control1 (S-1..S-5 / S-8)

- Replace `fake_control.py` with the real daemon for every method; the client is generated from
  `org.gorca.Control1.xml`, so wire signatures should not drift, but real `Changed` burst volume,
  properties (`Dirty`, `UiLanguage`, `SafeMode`), owner loss/restart timing, error diag shapes,
  real schema sections/claims, real dictionaries/symbols sizes and paging, real voices/cues,
  real extension/plugin manifests, diagnostic bundle paths, and the real speech-viewer
  truncation/overflow/5th-viewer semantics still need an S-8 end-to-end run.
- `UiLanguage` live change via `ui.language` save → schema relanguage path is implemented and
  exercised by the fake property path, but should be verified against the real daemon.
- `xtask strings` scanner/guard for `apps/gorca-settings` and any translation-of-literal check
  remain Arm A/S-8 (no Rust files were edited here).
- A11Y-4 speech announcement of status/results (SW-3) is not implemented in this GUI: outcomes
  are persisted in the focusable status area and exposed via AT-SPI; live announcement of those
  changes depends on the core/SW-3 path.
- P-13 desktop activation/`DBusActivatable` launch path (and `gorca settings` / `settings.open`)
  was not run against the real Shell/GNOME activation token; the app exposes
  `org.gorca.Settings`, `DBusActivatable=true`, initial focus and `--page` handling. The test
  session's headless Shell needs a titlebar click (or Shell Eval) to deliver keyboard focus;
  verify the activation token path in S-8.
- File import/export tests use the `_new_file_dialog()` hook; real `Gtk.FileDialog` and portal
  interaction should be checked manually or in S-8.

## Risks and open questions

- The a11y workarounds rely on GTK 4.18/libadwaita 1.7 internals (dropdown popup GtkListItemWidget
  patching, ActionRow internals); upgrade tests `a11y_audit.py` should be rerun on GTK updates.
- `make_dropdown` patches options when the popup opens; a dropdown whose model changes while the
  popup is open (not done by the app) or a future GTK popup structure change needs revalidation.
- Startup schema/properties/values are fetched synchronously before the main window is shown;
  each call is bounded by the 250 ms quick deadline, but a very slow daemon could delay window
  creation. A background startup/reveal pass can be considered once the real daemon is wired.
- Tests require `--unsafe` for Shell Eval in this headless Shell; keyboard-only and a11y checks
  still operate through private RemoteDesktop/AT-SPI and never touch the live session. One GUI
  app per private session is required by the private a11y registry behaviour measured above
  (documented in the scripts).
- Python PyGObject was retained per the default; if startup latency or packaging changes the
  calculus, the Rust gtk4-rs path would need a fresh prototype (Q1 remains open for the owner).
