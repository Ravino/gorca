# M14 S-6 — review fixes for `apps/gorca-settings`

Date: 2026-12-20
Author: python-engineer
Status: fixed and verified in the private headless session against the fake Control1 server;
real daemon wiring remains S-1..S-5/S-8. No commit was made.

## Must-fix findings

- **MF-10 — desktop activation.** `org.gorca.Settings.desktop:11` now has
  `DBusActivatable=false` (no `.service` file is shipped). `docs/user-guide/install.md:55` and the
  settings-launch paragraph document `Exec=gorca-settings`, no `.service`, and that Shell helper
  `ActivateApp` still needs the helper allowlist rule (`~/.config/gorca/shell-helper.json` or
  `/etc/gorca/shell-helper.json`, caps `activate`, apps `org.gorca.Settings.desktop`); that
  provisioning belongs to S-1..S-5/S-7. New `tests/desktop_activation.py` checks the shipped
  entry with `Gio.DesktopAppInfo`: `DBusActivatable=false`, `Exec=gorca-settings`, ru name, and
  launches it through Gio on the private session, proving a window reaches the daemon.
- **MF-11 — edit lost during in-flight Save.** `app.py:59` blocks edit dispatch while
  `save`/`revert`/`reload` are busy; `_clear_committed_dirty` (`app.py:786`) only clears edits
  up to the save snapshot revision and preserves pending/in-flight edits made during Save.
  Save/Revert/Reload now also have `fail` handlers that release the busy op and reschedule
  pending edits. Stale refresh protection (`_state_rev` captured in `_start_refresh` and checked
  in `_apply_refresh` at `app.py:1311`) refetches instead of letting an older refresh overwrite a
  newer local edit/save state (found while verifying MF-11 with async startup).
- **MF-12 — Retry did not rebind signals.** `_signals_client` (`app.py:507,517`) binds callbacks
  per client object; closing or replacing the client clears it, and Retry binds the new client
  before rebuilding. `scenario_unavailable` performs an external value change after Retry and
  verifies both the `Changed` refresh and `Dirty` property propagation.
- **MF-13 — diagnostics safe mode reset.** `pages/diagnostics.py:80` reads CamelCase
  `SafeMode` (with lowercase fallback only for fixtures). The safe-mode scenario opens the
  diagnostics switch ON from CamelCase properties and proves a page refresh does not reset it.
- **MF-14 — profile toggle focus loss.** `pages/profiles.py:311` updates existing switch rows in
  place (`SwitchControl.update`), rebuilds only when ids/order change, and restores focus to the
  toggled profile id (`_focus_after` / `_restore_focus`). A rejected double activation now
  requests a refresh to reconcile the switch. `scenario_bindings` asserts the same widget keeps
  focus after Space; `keyboard_walk.py` step 8b drives it through the private keyboard.

## Should-fix findings

- **SF-12 — safe-mode mutations on custom pages.** Every mutating custom control is disabled
  with the safe-mode reason while global L5 edits/save stay enabled: profiles CRUD/toggle/pin
  (`profiles.py:412,438`), dictionary/symbol add/delete/import
  (`dictionaries.py:204,240`, `symbols.py:174,198`), command bind/unbind
  (`keyboard.py:142,161`), extension toggles (`extensions.py:55,61`). Read-only export/preview
  and cue play remain usable. The safe-mode scenario asserts the disabled controls and reasons.
- **SF-13 — command unbind context.** Not fixable inside the GUI: Control1 `CmdInfo` from
  `Commands.List` has no context field, so `Unbind(ctx, chord)` cannot know a row's original
  context. Needs a Control1 contract change (`CmdInfo` context or per-context listing) in
  S-4/S-8; tracked below.
- **SF-14 — unbounded import read.** `rows`/pages use `read_bounded_file` (`pages/base.py`):
  stat check then read at most `MAX_IMPORT + 1` (4 MiB). Test uses an 8 MiB sparse file and
  verifies the oversized import is rejected before reaching the daemon.
- **SF-15 — export fd deadline and short write.** `control.py:588` loops short writes and
  `InterruptedError`; `control.py:645` polls the export fd with `select` against an overall 2 s
  deadline and a running byte cap, closing every fd path. The robust scenario uses a stalled
  export fd (returns after ~2 s with no partial file), a short `os.write` memfd import, and a
  bounded sparse read.
- **SF-16 — speech voices.** `control.py:737` uses a 1 s timeout (matching the daemon's 500 ms
  probe plus margin); `pages/speech.py:72` fetches pages in the worker (500/page, up to 4096),
  tracks `total`/`complete`, surfaces loading/error/empty/incomplete states, and retries on show
  after an error. Preview text is capped at 256 scalars. Tests cover 620 voices over two pages,
  timeout recovery, and the 256 cap.
- **SF-17 — refresh kinds.** `PAGE_FETCH_KINDS` (`app.py:49`) uses only the six ADR-0011 kinds;
  cues follow `settings`, extensions follow `extensions|settings`; diagnostics/root properties
  are always fetched and applied from the property map. Save/Revert/Reload refresh all kinds.
  Each kind is exercised through the fake `Changed` signals.
- **SF-18 — custom-row search.** `Page.filter_custom_rows`/`custom_search_rows` are implemented
  by profiles, dictionaries, symbols, keyboard, cues and extensions; `app.py` counts them,
  hides/reveals custom rows/groups, and Enter jumps to a matching custom row. Tests search each
  page's custom rows and Enter focus.
- **SF-19 — status overwrite.** `handle_diags(..., success_text=...)` only shows success when
  there are no errors or warnings; profile create/pin and the other page handlers use it.
  `--profile-warning` asserts create and pin warnings keep their warning kind/detail.
- **SF-20 — synchronous startup/retry.** Startup now builds a loading view immediately and runs
  the client/properties/schema/profiles/dirty/values fan-out on the bounded worker pool
  (`app.py:256-334`); pages fetch their own data asynchronously after `_build_main`. Retry uses
  the same worker with a disabled/`Connecting to gorca…` busy state (`app.py:1909`). The startup
  scenario uses `--slow-core-ms 180` + `--slow-pages-ms 150`: the loading window is up in under
  0.5 s while the connection settles after ≥0.8 s and page data fills in later. The fake keeps
  each delay under the 250 ms quick deadline. `_relanguage` still reloads synchronously (rare,
  property-driven); noted below.
- **SF-21 — busy guards / bounded pool.** `WorkerPool` (`app.py:64`) runs 6 daemon workers with
  a 64-queue limit; `run_async` reports `busy` when full. Per-page `begin_op`/`end_op` guard
  create/rename/delete/pin/toggle/bind/unbind/import/export/rule/preview/play; double command
  bind in `scenario_bindings` produces one Bind event.
- **SF-22 — settings string guard.** No xtask changes in this slice (file scope was
  `apps/gorca-settings`). Added `tests/catalog_audit.py`: en/ru parity (369 keys each), matching
  placeholders, plural form counts (en 2, ru 3), every literal `_()`/`t()` and `title_key`
  resolves, and widget text setters/constructors contain no hard-coded UI literals. The gate
  integration in `xtask strings` remains an S-8 item.

## Verification (all in `tools/private-session.sh --quiet --unsafe`, separate sessions)

- `/usr/bin/python3 apps/gorca-settings/tests/catalog_audit.py` → `PASS catalog-audit: en=369
  ru=369`.
- `test_schema_render.py` (14 scenarios) → all PASS: `schema bindings ru save-error
  reload-warning safe-mode restart unavailable save-race profile-warning voice voice-retry robust
  startup` (`/tmp/s6-fix-all-final3.log`).
- `a11y_audit.py --lang en` → `PASS a11y-audit-en: 14 pages, 34 schema keys`
  (`/tmp/s6-fix-a11y-en-final.log`); `--lang ru` → `PASS a11y-audit-ru: 14 pages, 34 schema keys`
  (`/tmp/s6-fix-a11y-ru-final.log`).
- `keyboard_walk.py walk|save-error|unavailable` → `PASS keyboard-walk`,
  `PASS keyboard-walk-save-error`, `PASS keyboard-walk-unavailable`
  (`/tmp/s6-fix-keyboard-*-final.log`). The walk includes the profile Space-toggle focus step.
- `desktop_activation.py` → `PASS desktop-activation`
  (`/tmp/s6-fix-desktop-activation-final.log`).
- Scratch install check: `tools/install-dev.sh --system --prefix TMP/usr --unit-dir ... --no-udev
  --no-keybinding --no-systemctl --no-sudo` installs the launcher/package/desktop file,
  `DBusActivatable=false`, zero `__pycache__`/`.pyc` before or after `gorca-settings --version`
  (`gorca-settings 0.1`), and `--system --uninstall` leaves 0 files in the scratch prefix.

## Remaining / risks

- **SF-13 contract gap:** Control1 `Commands.List` must return the binding context for each
  command before Unbind can address the row's real context. S-4/S-8 owner action.
- **SF-22 xtask wiring:** `tests/catalog_audit.py` is a local guard only; `cargo xtask strings`
  must scan `apps/gorca-settings` and run in the gate (S-8).
- **Helper allowlist provisioning:** `ActivateApp` still denies until S-1..S-5/S-7 install the
  allowlist rule documented in `docs/user-guide/install.md`.
- **Accessibility workarounds remain GTK/libadwaita version-sensitive:** dropdown popup
  `GtkListItemWidget` patching, ActionRow child labels, `SwitchControl`/`ActionRow` replacements
  for `Adw.SwitchRow`/`Adw.ComboRow`, `Adw.Banner` reveal/visible, and the `Gtk.Window` focus
  hooks. Rerun `a11y_audit.py` (en/ru) and `keyboard_walk.py` on any GTK/libadwaita upgrade; a
  `Gtk-WARNING: Tried to remove non-child` appears while rebuilding custom rows but tests and
  a11y checks pass.
- **`_relanguage` and manual child `group.remove` paths** still run synchronously on the UI
  thread; language changes are rare and small. Remove/insert in custom lists is still used where
  row order can change; profile rows now update in place.
- Startup now builds a loading status page; tests wait for the connected title (` — gorca
  Settings`). Real-daemon timing and S-8 integration remain to be measured.
