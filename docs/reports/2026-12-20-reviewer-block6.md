# Block 6 review — uncommitted work on `45e56be0` (2026-12-20)

Reviewer: reviewer (adversarial). Scope: the uncommitted work in `<repo>` on top of
`45e56be0`: M13 review fixes (D2/S2/U+FFFC/read cap, SF-1..SF-12), M16 `ext-vte` gaps, ADR-0028
VA-1 virtual actions, M14 S-6 `apps/gorca-settings`, ShellHelper v3 activation follow-ups
(SF-9), and the docs sync. Excluded: `.claude/`, `gorca.err`, probe directories and large
generated logs.

**Verdict: PASS WITH FIXES.** The architecture and most M13/M16 fixes are sound, but 16
must-fix items remain: the Rust test gate is red because of four uncommitted-work failures,
ADR-0028 has a manifest grant bypass, a secret-target gap and a destructive-confirmation
timeout gap, two M13 should-fixes are not actually fixed in production, and the S-6 GUI has
broken activation, a save/edit data-loss race, broken retry signal binding and a wrong safe-mode
switch.

No code was changed; no live session or live bus was touched; every runtime check ran inside
`tools/private-session.sh`. The temporary target directory and generated `__pycache__` directories
were removed; logs are preserved under `/tmp/reviewer-block6-*.log`.

---

## Must-fix

### MF-1. ADR-0028: manifest v3 virtual actions bypass per-step grants and consent

- **Files:** `crates/gorca-plugin-host/src/package.rs:1378-1516` (`parse_vaction_rows`),
  `crates/gorca-plugin-host/src/package.rs:767-783` (`parse_manifest`), `crates/gorca-daemon/src/plugins.rs:2001-2117`
  (`vaction_decls`), `crates/gorca-core/src/plugin_port.rs:1030-1128` (`admit_action`).
- **Failure scenario:** A third-party manifest with `[permissions] grants = ["offer-actions"]`
  and `[permissions.offer-actions] effects = ["invoke", "focus", "hover", "await-node"]` passes
  parsing. `parse_vaction_rows` checks only that a step kind is in `offer_effects`; it never
  checks that the package also holds `act`, `hover`, `navigate`, or `keys` (the only cross-check is
  `keys` effect -> `keys` grant at `package.rs:776-778`). The daemon/plugin path does not go
  through the guest host's `offer` checks (`crates/gorca-plugin-host/src/host.rs:1155-1178`),
  and `admit_action` checks only pointer/T3 refusal, selector existence and target shape. So a
  third-party package without `act`/`hover` grants (and without the user's consent for those
  capabilities) can run `Invoke` (`DocAction::Click`), `Focus` and `Hover`, and can put an
  `await-node` first even though T3 await is only allowed after invoke/focus/hover. The same
  `keys` path does not require the chords to be in `[permissions.keys] chords` (KS-1).
- **Evidence:** The host's own comment and checks (`host.rs:1155-1178`) implement exact
  per-step grants and T3 await ordering for guest offers; the manifest path has no equivalent.
  ADR-0028 §2.4 and ADR-0032 §4.5 require both.
- **Suggested fix:** Extract one validator for vaction plans (grants per step, T3 await ordering,
  selector membership, `Sub`/`SubMatch`/secret checks, chord membership) and call it from
  `parse_vaction_rows`, `parse_manifest` and `admit_action` (and keep the host `offer` path on the
  same validator). Add tests for a third-party manifest lacking `act`/`hover`, a T3 await-first
  plan, and a keys step with an undeclared chord, all refused.

### MF-2. ADR-0028: `await-node` can select a secret node and Focus/Cursor/Pointer can target it

- **Files:** `crates/gorca-core/src/vact.rs:1226-1264` (`vact_await_poll`),
  `crates/gorca-core/src/vact.rs:1193-1235` (`vact_selector_match`),
  `crates/gorca-core/src/vact.rs:919-1055` (step execution), `crates/gorca-daemon/src/plugins.rs:2050-2155`
  (`vaction_matches` only filters the host row), `crates/gorca-core/src/doc_actor/translate.rs:1268-1272`.
- **Failure scenario:** `vact_await_poll` walks all document nodes (up to 4096) and calls
  `vact_selector_match` without checking `is_secret_view`; a selector that matches a password
  field or another SemFlags::SECRET node resolves to it. Only `Invoke` rechecks
  `is_secret_view` (`vact.rs:922-939`). `Focus`, `ScrollIntoView`, `Cursor`, `Pointer` and
  `Hover` do not recheck the target, and `vact_check_scope` does not recheck the host becoming
  secret. A third-party plugin can therefore make a plan await a selector that matches a secret
  node and then focus/scroll/cursor it, violating VS-6. The translator's own check at
  `translate.rs:1268-1272` is also narrower than `vact.rs:190-192` (role only, missing
  `SemFlags::SECRET`); plugin_port usually filters rows first, making that part a
  defence-in-depth gap rather than an independent bypass.
- **Suggested fix:** Skip secret nodes in `vact_selector_match`/`vact_await_poll`; centralize a
  target/host secret check in `vact_continue` before every step (and on `Awaited`), and in
  `vact_check_scope`; use the same `is_secret_view` predicate in `translate::resolve_vacts`. Add
  tests where an await selector matches a secret node and the plan must fail Changed without
  acting; add a test for a host that becomes secret mid-run.

### MF-3. ADR-0028: destructive action confirmation in the actions menu never expires

- **Files:** `crates/gorca-core/src/vact.rs:60-66` (`VactMenu.confirming: Option<(NodeKey, u16)>`),
  `crates/gorca-core/src/vact.rs:529-590` (`vact_menu_enter`), `crates/gorca-core/src/vact.rs:596-627`
  (`vact_on_key`), `crates/gorca-core/src/vact.rs:686-731` (`vact_primary`), `crates/gorca-core/src/vact.rs:1291-1310`
  (`vact_timer`).
- **Failure scenario:** In the L4 actions menu, first Enter on a destructive action stores
  `m.confirming = Some((host, id))` and warns; second Enter runs `vact_run_destructive`
  unconditionally, with no timestamp, no `ArmTimer`, no `VactRun::Confirming`, and no "Cancelled"
  result. Leaving the menu open for minutes and pressing Enter still deletes/sends/blocks. The
  only `VactRun::Confirming` implementation with a 2 s timer is `vact_primary`, but destructive
  actions are rejected as primary by `admit_action` (`plugin_port.rs:1046-1049`), the manifest
  parser (`package.rs:1458-1461`) and the host (`host.rs:1187-1190`), so that path is effectively
  dead for destructive actions. ADR-0028 VS-8/VA-9 requires the second press within 2 s and a
  `Cancelled` result after timeout.
- **Suggested fix:** Store the deadline in the menu confirmation (or drive the menu
  confirmation through the existing `VactRun::Confirming` state), arm a timer, clear/expire it in
  `vact_timer` and emit `VactError::Cancelled` plus the audit line on expiry; accept the second
  Enter only when `now <= until`. Add tests for second press inside/outside 2 s and timer expiry.
  While there, remove or properly use the dead `VactRun::Confirming` path in `vact_primary`.

### MF-4. ADR-0028: `VActKind::is_destructive` treats unknown codes >= 64 as non-destructive

- **Files:** `crates/gorca-model/src/vact.rs:42-43,74-76,98-107`,
  `crates/gorca-plugin-host/src/host.rs:1187-1190`, `wit/gorca-ext-0.11/vactions.wit:12-16`,
  `crates/gorca-core/src/vact.rs:162-190`.
- **Failure scenario:** WIT says "64 and above are destructive: always confirmed, never Enter"
  and "Unknown codes are `other`"; the model comment says unknown is "never destructive". A
  guest offer with an unknown kind 69 is treated as non-primary/destructive by the host's raw
  `a.kind >= 64` check but `is_destructive()` returns false in the core. `admit_action` does not
  reject it, the actions menu does not require confirmation, and `VActKind::code()` returns 0
  in the audit line. A plugin can use an unknown destructive code to avoid the confirmation
  path (even though it cannot be primary).
- **Suggested fix:** Decide the WIT ambiguity explicitly (prefer `Unknown(c) => c >= 64` for
  destructive and `code()` returns the raw code), reject unknown codes in admission if they are
  not intended, and add a test for a guest offer with kind 69 (never primary, destructive warning
  required, audit code correct). Resolve the contradiction between the WIT and model comments.

### MF-5. ADR-0028: declaration/matches index mismatch can attach or run the wrong action

- **Files:** `crates/gorca-daemon/src/plugins.rs:2001-2117` (`vaction_decls`, compacts rows),
  `crates/gorca-daemon/src/plugins.rs:2119-2155` (`vaction_matches`, raw `enumerate()` index),
  `crates/gorca-core/src/plugin_port.rs:953-965` (`refresh_vacts` indexes `vact_decls[p][di]`).
- **Failure scenario:** `vaction_decls` `continue`s past rows whose label fails to resolve in
  the current language, rows with empty/overlong steps, or rows with an invalid step, compacting
  the vector. `vaction_matches` returns indices from the uncompacted `vaction_rows`. With an
  earlier unresolved row and later kept rows, a raw index `i` for a kept row points at a later
  decl in the compacted vector (or falls off the end): a host can show/run a different
  action's steps, including a destructive action attached to the wrong row. The repository
  already has a localization path where this happens when a catalog is missing a translation.
- **Suggested fix:** Build matches against the same compacted declaration list (e.g., keep a
  `Vec<Option<VActionDecl>>` or return `(plugin, decl_index)` from `vaction_decls`/matching),
  never mix raw row indices with the compacted vector. Add a test with an unresolved label
  before two valid actions and assert the surviving host gets the intended action.

### MF-6. Rust test gate is red because of uncommitted-work failures

- **Evidence:** `cargo test -p gorca-core -p gorca-daemon -p gorca-config -p gorca-speech -p gorca-speech-ssip -p gorca-model -p gorca-present -p gorca-present-ir -p gorca-plugin-host -p gorca-shell-helper -p gorca-ext-api -p ext-vte --no-fail-fast` exited **101**: 2455 passed, **5 failed**, 14 ignored (`/tmp/reviewer-block6-test.log`). Four failures are caused by this block:
  1. `plugin_latency::writer_delay_with_ten_plugins_against_none` and
     `plugin_runtime::a_tampered_first_party_package_is_refused_and_a_trusted_copy_is_tainted`:
     both panic at `crates/gorca-daemon/tests/util/mod.rs:119` with
     `inspect: Rule { rule: "MV-4", why: "`pointer` is never available to a third party" }`.
     The tests copy the first-party Telegram package (whose manifest now declares `pointer` for
     VA-TG1) into a user directory and call `inspect_dir`, which applies `check_third_party` MV-4
     (`crates/gorca-plugin-host/src/package.rs:1639-1644`) as `Source::User` (`package.rs:1928-1948`).
  2. `plugin_runtime::a_manifest_v1_package_is_refused`: `plugin_runtime.rs:572` replaces
     `"manifest-version = 2\n"`, but the Telegram manifest is now `manifest-version = 3`; the
     unchanged v3 package loads and the assertion at `plugin_runtime.rs:582` fails.
  3. `gorca-present --test determinism p2_4_sem_rev_and_report_flags_do_not_change_the_words`:
     `determinism.rs:351` fails on seed 4 because `gen_ctx` now randomizes `has_actions`
     (`determinism.rs:182`) while the test's `ReportFlags(ctx.flags.0 ^ 0xFF)` inherently
     changes `actions_hint`/destructive-warning bits and therefore legitimately adds/removes the
     ACTIONS hint word (`compose.rs:103-114`). The invariant as written is stale; the report only
     ran `gorca-present --lib` (`docs/reports/2026-12-19-wasm-engineer-adr0028-vactions.md:120`),
     not the integration test.
  - The fifth failure, `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
    (`crates/gorca-daemon/src/topology.rs:1151`), is environmental: the reviewer shell has
    `ulimit -r` 95; rerunning the same test with `ulimit -r 0` passes (1/1,
    `/tmp/reviewer-block6-topology-ulimit0.log`). `topology.rs` is unmodified.
- **Suggested fix:** Fix the two daemon tests by using a pointer-free third-party fixture (or a
  first-party trust test that does not call `inspect_dir`), keep a positive MV-4 refusal test,
  and update `a_manifest_v1_package_is_refused` to strip `manifest-version = 3`. Update
  `p2_4` to state the actual P2.4 invariant (flags may change only the hint field / destructive
  warning presentation) and add explicit `actions_hint` word/cue/off expectations. Re-run the
  targeted integration tests and record the result; the current “gate pass” claims omitted
  these integration targets.

### MF-7. M13 SF-2 is not fixed in production: extension state is always `Active`

- **Files:** `crates/gorca-config/src/profiles/ext_manifest.rs:57-67` (`ExtState` defaults to
  `Active`), `crates/gorca-daemon/src/config_task.rs:306-327` and `:344-350` (contributions built
  with `..Default::default()`), `crates/gorca-daemon/src/dict_load.rs:260` (`is_active` filter),
  `crates/gorca-core/src/commands/profiles.rs:373-378` (same filter).
- **Failure scenario:** `read_ext_dir` and `parse_extension_manifest` never set a non-Active
  state, and no production code (daemon, plugin runtime, trust store, config task) sets
  `ExtState::Disabled`, `Faulted` or `Unloaded`. Only the unit test helper
  `deliver_ext_state` (`crates/gorca-core/src/commands/tests/profiles.rs:1134-1204`) injects
  those states directly into a snapshot. In a real run, a disabled, faulted or unloaded
  extension remains in the extension directory (its `manifest.toml`/`ext.toml` is still read)
  and still contributes D5 dictionary layers and S2 symbol tables whenever its matcher matches the
  focused app. The report's statement that “profile runtime filters inactive extensions for
  D5/S2” (`docs/reports/2026-12-19-rust-engineer-m13-review-fixes.md:15`) is true of the filter
  but not of the producer.
- **Suggested fix:** Feed extension enablement/load/fault state from the plugin runtime/extension
  registry/trust records into `ExtContribution.state` in `read_ext_dir` (or a readiness
  callback) and add an integration test that disables/faults an extension through the production
  path rather than assigning `ExtState` directly. Until then, do not claim SF-2 fixed.

### MF-8. M13 SF-10 is only fixed for dictionaries: symbol import still writes unknown rules and exits 0

- **Files:** `crates/gorca-daemon/src/dict_cli.rs:2075-2171` (`run_import_symbols`),
  specifically `:2098`, `:2102`, `:2110-2121`, `:2141-2166`; prior finding
  `docs/reports/2026-12-19-reviewer-m13.md:98-102`; report claim
  `docs/reports/2026-12-19-rust-engineer-m13-review-fixes.md:23`.
- **Failure scenario:** `run_import_symbols` keeps every non-comment line in `kept` (`:2098`),
  counts unknown rules from `symbol_layer_diags` (`:2102-2108`), fails only on syntax errors
  (`:2110-2121`), then writes all kept lines including unknown `@` rules (`:2141-2147`) and
  returns `ok: true` (`:2165-2166`). `gorca dict import --format nvda --into symbols:en file.dic`
  with typos or unknown rules prints diagnostics to stderr but exits 0 and mutates the target.
  The new test `import_is_all_or_nothing_with_per_line_diagnostics` (`dict_cli.rs:3088-3140`)
  covers only `run_import`; `symbols_import_counts_unknown_and_rejects_syntax_errors`
  (`dict_cli.rs:2841-2875`) still asserts success with `unknown 1` and writes the unknown rule.
  IM-5 all-or-nothing and the report's blanket “imports are all-or-nothing” claim are not met.
- **Suggested fix:** Choose and document one rule for symbols consistent with IM-5: either
  refuse the write/exit 1 when `unknown > 0` (leaving the target untouched) or explicitly define
  a partial mode; update the symbols test and add an all-or-nothing symbols test. If unknown
  rules are intentionally accepted, change the report and ADR/IM-5 wording rather than claiming
  all-or-nothing.

### MF-9. ADR-0028: `report.actions_hint = cue` is silent and destructive `cue` uses the wrong cue plus words

- **Files:** `crates/gorca-core/src/present/node.rs:151-163` (flags only),
  `crates/gorca-present/src/compose.rs:42-46` (`actions_hint_cue` defined but never called),
  `crates/gorca-core/src/browse/commands.rs:1290,1309-1310` (strips ACTIONS when not word, no
  cue), `crates/gorca-core/src/vact.rs:806-818` (Cue branch pushes `CueId::Error` and speaks
  `VactionsConfirmCue`), `crates/gorca-output-api/src/cue.rs:13-43` (no `Actions`/`Confirm`
  variants), `crates/gorca-i18n/catalog/en/vactions.msg:3,35,42-43`.
- **Failure scenario:** Setting `report.actions_hint = "cue"` removes the word field but no
  earcon is emitted anywhere: `actions_hint_cue` has no callers and `CueId` has no actions
  variant, so the user gets silence instead of the actions earcon. Setting
  `report.destructive_warning = "cue"` plays `CueId::Error` and speaks the word “confirm”
  (`vactions-confirm-cue`) instead of "the core `confirm` earcon only" (ADR-0028 §2.2.1 table).
  Unused catalog keys `vactions-menu-title`, `vactions-native-menu`, `vactions-run-done` suggest
  the L4/aftermath wording was not finished. These are advertised config values, so the cue
  mode is non-functional rather than merely unimplemented.
- **Suggested fix:** Add the required `CueId` variants/theme entries (`Actions`, `Confirm`), emit
  the actions earcon once for the hint (not in say-all), make the destructive cue branch emit
  only the confirm earcon, and wire or remove the unused keys. Add tests for word/cue/off and
  warning full/brief/cue that assert the exact cue IDs and absence/presence of words.

### MF-10. S-6: `DBusActivatable=true` without a `.service` makes launch silently fail; helper allowlist also absent

- **Files:** `apps/gorca-settings/org.gorca.Settings.desktop:11`,
  `tools/install-dev.sh:240-247` (installs desktop only, no `.service`),
  `docs/reports/2026-12-19-lpe-m14-s0-activation-spike.md:62-66,76-81,185-186`,
  `docs/user-guide/install.md:55`, `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js:651-697`.
- **Failure scenario:** The S-0/P-13 spike measured both `Gio.AppInfo.launch` and
  `Shell.AppSystem.app.activate()` with `DBusActivatable=true` and no
  `org.gorca.Settings.service`: both report success but no process/window appears and no
  activation token is set. The desktop file shipped by S-6 still has `DBusActivatable=true`;
  the S-6 report leaves the path to S-8 (`docs/reports/2026-12-19-python-engineer-m14-s6-gui.md:193-197`)
  despite the spike saying explicitly **“S-6 should set it to `false`”**. The install guide also
  claims `DBusActivatable`. Even after setting `false`, `ActivateApp` requires the caller rule
  in `~/.config/gorca/shell-helper.json` (or `/etc/gorca/shell-helper.json`) to list
  `caps:["…","activate"]` and `apps:["org.gorca.Settings.desktop"]`; no installer, example or
  user guide ships that rule, so helper activation will be denied until S-1..S-5/S-7 provision
  it.
- **Suggested fix:** Set `DBusActivatable=false` (or ship and test a `.service` file), update
  `docs/user-guide/install.md:55`, and add the private-session activation check. Track the
  helper allowlist/config provisioning explicitly in the M14 daemon/CLI slice and document it.

### MF-11. S-6: an edit made during an in-flight Save can be silently lost

- **Files:** `apps/gorca-settings/gorca_settings/app.py:1560-1592` (`_do_save.done` clears
  `pending` at `:1587-1588` and dirty flags at `:1583-1586`), `:574-595` (`on_row_change`
  accepts edits), `:724-732` (`_run_after_edits`), `:1555-1558`.
- **Failure scenario:** Save is asynchronous (`client.save` up to 2 s). Editing is not blocked
  during it: `_busy_ops` gates only the Save action, and rows remain editable. Suppose the user
  changes a debounced entry while Save is in flight: `on_row_change` stores `rec["pending"]` and
  starts a 100 ms timer. Save finishes first; `done` clears every `rec["pending"]` and every
  dirty flag, then requests an immediate refresh. When the timer fires it sees `pending is
  None`, and the refresh applies the server value over the local text. The edit never reaches
  the daemon and the user sees it disappear. An already-inflight Set can instead re-dirty after
  Save cleared state, producing inconsistent dirty tracking.
- **Suggested fix:** Block edit dispatch while `save` is in `_busy_ops` (or capture an edit
  revision/snapshot for the save and only clear records matching that snapshot), and keep
  pending edits made after save started. Add a test with a delayed Save and an edit during the
  wait, then assert the edit is sent/preserved.

### MF-12. S-6: Retry after an unavailable start never binds signals on the new client

- **Files:** `apps/gorca-settings/gorca_settings/app.py:365-374` (`_bind_client_signals` sets
  `_signals_bound=True` once), `:1678-1690` (`_retry_connection` creates a new `ControlClient`
  and calls `_bind_client_signals`), startup `:148-166` (binds old client before `_load_initial`).
- **Failure scenario:** At startup with the daemon absent but the session bus available,
  `ControlClient()` succeeds, `_bind_client_signals()` sets `_signals_bound=True` on the old
  client, and `_load_initial()` fails unavailable. After the daemon starts and the user clicks
  Retry, `_retry_connection` closes the old client, creates a new one, and calls
  `_bind_client_signals()`, which returns early because `_signals_bound` is already true. The
  new client has no `Changed`, `PropertiesChanged` or owner-changed callbacks; the window works
  on the initial snapshot but never receives live updates or detects a later daemon loss.
- **Suggested fix:** Make signal binding per-client (reset `_signals_bound` when closing/replacing
  the client, or store/bind a client generation and guard stale callbacks), and test Retry
  followed by a `Changed`/property event. Also clean up the old client's listeners before
  closing.

### MF-13. S-6: Diagnostics safe-mode switch is reset to OFF by its own fetch

- **Files:** `apps/gorca-settings/gorca_settings/pages/diagnostics.py:76-78` (`fetch` reads
  `props.get("safe_mode", False)`), `apps/gorca-settings/gorca_settings/control.py:47-61,330-360`
  (properties are CamelCase `SafeMode`, `UiLanguage`, `Dirty`, `Version`), `app.py:1117-1142`
  (applies `props["SafeMode"]`, then applies `page_data["diagnostics"]`).
- **Failure scenario:** With the daemon in safe mode, `_apply_refresh` first applies
  `SafeMode=True` to the page (banner and switch ON), then `page_data` contains
  `fetch()`’s `False` (because the key is lowercase and the real `get_properties` returns
  `SafeMode`), and `DiagnosticsPage.apply(False)` sets the switch OFF. The user sees an OFF
  switch while the reader is in safe mode and cannot use it to turn safe mode off (clicking
  toggles to ON, not OFF). The fake-control tests use matching lowercase keys, so the
  safe-mode scenario passes.
- **Suggested fix:** Read `props.get("SafeMode", props.get("safe_mode", False))` consistently
  (or make `fetch` return `SafeMode` from the same normalized property map), and add a test
  where `SafeMode=True` arrives in CamelCase props plus a page refresh.

### MF-14. S-6: toggling a profile loses keyboard focus because the list is rebuilt

- **Files:** `apps/gorca-settings/gorca_settings/pages/profiles.py:258-271` (`apply` calls
  `_rebuild_list`, only restores `_focus_after`), `:273-310` (removes every row widget and
  recreates `SwitchControl`s), `:421-432` (`_toggle_profile.done` requests `{"profiles","settings"}`
  with no `_focus_after`), contrast `ExtensionsPage` which has explicit `_focus_ext`.
- **Failure scenario:** A keyboard user on Profiles lands on the “Enable Firefox” switch and
  presses Space. `profiles_set_enabled` succeeds; the refresh calls `apply`, `_rebuild_list`
  removes the focused switch and creates a new one, and no `_focus_after` is set. Focus is lost
  (or returns to the root/sidebar); the user cannot continue from the same row and screen-reader
  focus order is broken (A11Y-3). Any unrelated `settings` change while the Profiles page is
  open also destroys and recreates all profile rows.
- **Suggested fix:** Update existing switch rows in place (or skip rebuilding when the profile
  list is unchanged), and restore focus to the toggled profile id (or the selected row) after
  refresh; add a keyboard test for Space-toggle focus retention. Do not rebuild rows on every
  refresh just for changed subtitles.

### MF-15. M16: `list_below` treats any non-blank row below the cursor as a completion menu and breaks Up/Down history

- **Files:** `extensions/ext-vte/src/session.rs:1737-1741` (`list_below`), `:1308-1310`
  (`recalled` returns `None`), `:1366-1378` (`line_edit` speaks `word_at` instead of the
  recalled command).
- **Failure scenario:** `list_below` is true for any non-blank row below the cursor row. In
  tmux/screen, a status line is always non-blank at the bottom; background output or an
  asynchronous status line below the prompt has the same effect. Every Up/Down after a history
  key is then misclassified as a completion selection: `recalled` returns `None`, and
  `line_edit` enters the `Expect::Vertical` branch and reads only a word at the cursor instead
  of the recalled command (or is silent). This is a regression of ordinary history navigation in
  any screen with a row below the prompt, not only a missing tmux feature. The report describes
  `list_below` as “candidate rows”, but the code checks non-blank only.
- **Suggested fix:** Recognize actual candidate/menu rows (e.g., rows below that changed in the
  same diff as the cursor line, column layout/indent, known completion markers) or require
  `Expect::Vertical` to have been opened by a completion key; do not treat an unrelated status
  bar or static output as a menu. Add replay tests with a persistent status row below the prompt
  and with async output below it (Up/Down must recall the history command).

### MF-16. ADR-0028: the actions hint ignores available capabilities

- **Files:** `crates/gorca-core/src/present/node.rs:126-142` (`has_available(true, true)`),
  `crates/gorca-core/src/browse/present.rs:160-162` (same hardcoded true/true),
  `crates/gorca-core/src/vact.rs:297-306` (`action_available` uses `pointer_ready()` and
  `keys = false`).
- **Failure scenario:** ADR-0028 §2.2.1 says the hint appears only when at least one virtual
  action is *available*; an action needing the absent pointer service is listed but not counted.
  ADR-0028 §2.7 says without the helper pointer cap the hint is silent and both items say
  unavailable. `node_has_vacts` and `has_visible_vacts` hardcode availability to true/true, so a
  Telegram node with only pointer actions and no helper pointer cap still announces “has
  actions”; keys-only plans are announced as available though no key injector exists. In
  addition both functions inspect only the node's own `vacts`, while `vact_node_info`
  (`vact.rs:200-280`) walks ancestors up to 16 hops to find the host, so a cursor child of a
  host can miss its hint.
- **Suggested fix:** Thread runtime pointer/keys availability and the same ancestor host lookup
  into `ComposeCtx.has_actions` and browse `Item::Actions` (`present`/`browse`). Add tests for
  no pointer service, keys-only plan, and a child under a host with actions.

---

## Should-fix

### SF-1. ADR-0028: `Aim::At`/`Aim::Outside` are ignored; pointer/hover clicks target the centre
- **Files:** `crates/gorca-core/src/vact.rs:978-1054`; report admits it
  (`docs/reports/2026-12-19-wasm-engineer-adr0028-vactions.md:150-153`).
- **Scenario:** Telegram reply declares `aim = outside sub-match 10`, but `PointerAtReq` has
  `offset: None`, so the resolver clicks the host centre. A reply double-click can hit a link or
  media inside the bubble; `aim=at` is ignored too. ADR-0028 G-2/G-3 require geometry and
  hit-test acceptance.
- **Fix:** Pass aim/offset and excluded target through `PointerAtReq`/`Locate`, validate hit-test
  against the target subtree, and test `outside`/`at`; until then mark pointer aim unsupported in
  the report/feature gate.

### SF-2. ADR-0028: scope/run revalidation is narrower than VS-4/PA-3
- **Files:** `crates/gorca-core/src/vact.rs:1105-1132` (`vact_check_scope` checks only action
  id/basis/owner id), `:788-790` (`vact_record_origin` placeholder), `:1226-1264`
  (`vact_await_poll` never calls `vact_check_scope`).
- **Scenario:** Changing the focused document/scope, renaming/replacing the target node, or
  withdrawing the action during an `Await` is not observed until the await deadline (and only
  “NotAvailable”, not “Changed”); cursor/focus leaving the scope is not checked; L3
  origin/aftermath is a stub. The report claims “abort on ... scope change or lost/renamed action
  (owner id + id + basis)”, but no scope or target signature is checked.
- **Fix:** Record the doc/scope generation and target role/name/generation in the run, revalidate
  on every step and await poll, cancel with Changed when scope/action/target changes, and
  implement the L3 origin hook or mark it open.

### SF-3. ADR-0028: `await-node` polling is O(n²) over a full document walk under the read lock
- **Files:** `crates/gorca-core/src/vact.rs:1226-1264` (`vact_await_poll` scans `vact_doc_nodes`
  and uses linear `await_before.contains`), `:1173-1190` (DFS up to 4096 nodes under `h.read`),
  `:1395-1410` (`vact_on_doc` calls poll on every `DocNotice::Changed`).
- **Scenario:** A page with thousands of nodes and an `Await` step runs a full DFS plus up to
  4096 linear membership checks and selector matches on every document change and timer tick;
  ten thousand changes/s can turn this into tens of millions of comparisons under the document
  read lock, threatening the p99 < 15 ms goal.
- **Fix:** Use a hash/FastSet for `await_before`, avoid walking the whole document on every
  Changed (track known nodes/selectors or scan only changed/new nodes), and bound/measure the
  poll cost; add a large-tree latency test.

### SF-4. ADR-0028: selectors are unioned across owners and resolved by id only
- **Files:** `crates/gorca-core/src/plugin_port.rs:1002-1010` (unions selectors from all owners
  into one `VActs.selectors`), `crates/gorca-core/src/vact.rs:1244-1266` and
  `plugin_port.rs:1160-1203` (first matching id), `crates/gorca-daemon/src/plugins.rs:2221-2232`
  (`vaction_selectors` returns selectors even without `offer-actions`), `package.rs:749-771`
  parse selectors for grants.
- **Scenario:** Two plugins both use selector id 1 with different tag/class; the merged vector
  and first-id lookup can resolve an `Await`/`SubMatch` using the other owner's selector, or drop
  one. Selectors of packages without `offer-actions` are still carried to the bridge.
- **Fix:** Keep selectors owner-scoped (per action/owner id), resolve using the action's owner,
  and return empty selectors for packages without the grant; add a two-owner collision test.

### SF-5. ADR-0028: keys step caps and KS-1 chord membership are not enforced on the manifest path
- **Files:** `crates/gorca-plugin-host/src/package.rs:1346-1371` (caps 1..=16 chords; no
  membership check), `crates/gorca-plugin-host/src/host.rs:1063-1087` (caps 16; no membership
  check), `wit/gorca-ext-0.11/vactions.wit:69-80` (WIT: bounded only by PA-5 call size; every
  chord must be listed in `[permissions.keys] chords`).
- **Scenario:** A manifest keys step may use arbitrary Ctrl/Alt chords not declared in
  `[permissions.keys] chords` (KS-1), and a plan with 17+ chords is rejected by the host even
  though WIT bounds only by PA-5. Keys execution currently returns NotAvailable (no injector),
  so this is a contract/permission defect rather than a live injection bug.
- **Fix:** Verify every chord against `key_chords` and refuse undeclared chords; remove the
  arbitrary 16 cap or document/enforce it against PA-5 consistently in WIT; add tests for
  undeclared chord refusal and >16 chord plan handling.

### SF-6. ADR-0028: `nvda-laptop` preset deviates from QV-3 and omits the hint cycle chord
- **Files:** `crates/gorca-config/presets/nvda-laptop.toml:5,81`, other presets lines 5-6,
  `docs/adr/0028-virtual-actions.md:220-222,503`.
- **Scenario:** QV-3 and ADR say `gorca+Shift+A` lists actions in every preset; `nvda-laptop`
  uses `gorca+ctrl+shift+a` for `vactions.menu` and keeps `gorca+shift+a = review.say_all`, and
  does not bind `report.actions_hint_cycle`; desktop/orca presets use `gorca+shift+a` and
  `gorca+ctrl+shift+a`. The report claims “presets ... as ADR QV-3”. Users switching presets get
  different chords and no hint cycle in the laptop preset.
- **Fix:** Resolve the conflict explicitly with the owner/ADR (update QV-3 wording to the
  conflict-checked choice, or rebind `review.say_all`), and document per-preset chords in the
  report/config reference.

### SF-7. ADR-0028: `[vactions] enabled`/`[vactions] pointer` feature gate is absent
- **Files:** report admits (`docs/reports/2026-12-19-wasm-engineer-adr0028-vactions.md:158-162`);
  ADR VA-1 (`docs/adr/0028-virtual-actions.md:449`; `[vactions] pointer` at `:323`).
- **Scenario:** ADR VA-1 says virtual actions sit behind `[vactions] enabled` default off; no
  such setting exists, so offered actions are active whenever a plugin offers them (plugins are
  off by default, but first-party plugins/actions may be enabled independently). No `pointer`
  option either.
- **Fix:** Implement the config gate/default off (and pointer sub-gate) or amend the ADR and
  report explicitly; add config/profile tests.

### SF-8. ADR-0028: `Invoke` ignores the action class and native menu choices always click
- **Files:** `crates/gorca-core/src/vact.rs:920-943` (`VActStep::Invoke(_, _class)` always
  `DocAction::Click`), `:542-551` (Native choice always `DocAction::Click`).
- **Scenario:** A plan declaring `invoke` with a non-default class or a native AT-SPI action
  other than click cannot invoke that action; every menu native word performs Click. Report
  admits G-4/VA-4 partial; this is a user-visible limitation for non-click native actions.
- **Fix:** Carry the class in the `WebEffect::Act`/`DocAction::Invoke` path and map native menu
  entries to their connector action names, or exclude non-click steps/entries while the contract
  is incomplete.

### SF-9. ADR-0028: translator secret predicate is narrower than the core's
- **Files:** `crates/gorca-core/src/doc_actor/translate.rs:1268-1272` vs
  `crates/gorca-core/src/vact.rs:190-192` (`is_secret_view` includes `SemFlags::SECRET`).
- **Scenario:** plugin_port currently filters secret rows, so this is a defence-in-depth gap;
  if a sem-secret target reaches `resolve_vacts`, the translator accepts it because its role is
  not `PasswordBox`.
- **Fix:** Reuse `is_secret_view`/`is_secret_entry` for `ok_node` and host checks; test a
  SemFlags::SECRET target.

### SF-10. M13 SF-5: `AwaitWrite::Unknown` is flattened to generic `Failed`
- **Files:** `crates/gorca-daemon/src/config_task.rs:1371-1376` (`SaveResult::Failed`),
  `:1429-1432` (`EditError::Failed`).
- **Scenario:** When a committing write exceeds the 2 s commit wait, the daemon logs “it may
  have landed” but returns the same failure the client/GUI sees for a pre-commit failure
  (`SaveResult::Failed`/`EditError::Failed`). A client may retry a write that actually landed or
  tell the user nothing was saved. The report claims SF-5 “reports unknown”, but the typed
  distinction is lost at the protocol boundary.
- **Fix:** Add a typed “outcome unknown / may have landed” result (or include a retry-safe
  status/diagnostic in the reply), map it through Control1/GUI, and test at least the save path.

### SF-11. M13 SF-8: a persistent read error causes a full reload every 3 s
- **Files:** `crates/gorca-daemon/src/config_task.rs:1606-1616` (`retry.tick()` reloads while
  `text_read_failed`), `:1017-1023`, `:890-920` (`read_extensions` spawn_blocking each time),
  `dict_load.rs:222-355` (reads all dictionary/symbol/extension files each time).
- **Scenario:** If a dictionary/symbol file remains unreadable (EACCES, NFS outage), the retry
  interval re-reads all config/text files and spawns blocking reads every 3 s indefinitely,
  producing repeated I/O/log churn (bounded per file at 1 MiB but continuing forever). Last-good
  retention itself is fixed.
- **Fix:** Add backoff for repeated failures or skip expensive re-read when the read error set
  and file metadata are unchanged; keep the 3 s retry only for transient/rewatch cases; test
  with a persistent error.

### SF-12. S-6: safe-mode mutations are left enabled on non-schema pages
- **Files:** `apps/gorca-settings/gorca_settings/pages/base.py:147-158` (only schema rows are
  disabled), `app.py:597-602` (`editing_blocked` only schema rows), profiles/dictionaries/
  symbols/keyboard/extensions pages (no safe-mode override); `docs/adr/0011-settings-control-boundary.md:576`.
- **Scenario:** In safe mode, profile CRUD/toggle/pin, dictionary/symbol Put/Delete/Import,
  command Bind/Unbind and extension enable toggles remain active. The daemon answers
  `Error.Unavailable`; the GUI shows a generic unavailable error after the user tries, rather
  than disabling the controls with the safe-mode reason the ADR requires. The report says
  “all profile rows in safe mode with the safe-mode reason”, which is true only for schema
  rows on a profile target, not the profile list controls.
- **Fix:** Propagate safe mode to every mutating page control and disable it with the safe-mode
  reason (mirroring `set_target_state`), leaving global L5 edits/save enabled as ADR allows; add
  tests for each page.

### SF-13. S-6: Commands Unbind ignores the command's actual context
- **Files:** `apps/gorca-settings/gorca_settings/pages/keyboard.py:169-178` (`_unbind` uses
  `self._ctx.value() or "global"`), `apps/gorca-settings/gorca_settings/schema.py:201-206,607-618`
  (`CmdInfo` has no context field), `control.py:743-753`.
- **Scenario:** `Commands.List` returns `CmdInfo` without context; the GUI lists bound commands
  and unbinds by `(ctx, chord)` using the current context combo. A command bound in focus/browse
  context while the combo says global either fails to unbind or removes a different global
  binding with the same chord. Bind has a context selector, Unbind cannot know the row's context.
- **Fix:** Add context to `CmdInfo`/the Control1 `List` contract (S-4/S-8) and pass `cmd.context`
  to `Unbind`, or list commands per context; test focus/browse/global bindings with the same
  chord.

### SF-14. S-6: import reads an unbounded file before enforcing the 4 MiB cap
- **Files:** `apps/gorca-settings/gorca_settings/pages/dictionaries.py:430-433`,
  `pages/symbols.py:374-377`.
- **Scenario:** Selecting a multi-gigabyte file calls `Path(path).read_bytes()` before checking
  `len(data) > MAX_IMPORT`; the worker can exhaust memory before the cap applies. The cap is
  enforced only after full read.
- **Fix:** `stat()` and reject early, and/or read at most `MAX_IMPORT + 1` bytes in a bounded
  read; test with an oversized sparse file and assert no large allocation/clean error.

### SF-15. S-6: export fd read has no deadline; memfd write can be short
- **Files:** `apps/gorca-settings/gorca_settings/control.py:647-665` (`os.read` loop after the
  2 s D-Bus reply, no nonblocking/poll timeout; `sum(len(c) for c in chunks)` recomputed each
  chunk), `:602-606` (`os.write(fd, data)` ignores short writes), `:735-740`.
- **Scenario:** A malicious or stalled daemon can return the fd and never write/close it; the
  worker thread blocks in `os.read` forever (one such call per export). A partial write to the
  memfd imports truncated data silently. `sum(len(...))` is minor O(n²).
- **Fix:** Use a bounded/select or nonblocking read with an overall deadline and running byte
  counter, loop `os.write` until all bytes written, and ensure fds are closed on every error
  path; add tests with a stalled/short-writing fake.

### SF-16. S-6: Speech voices are fetched once synchronously with a shorter timeout than the daemon's probe, and never retried
- **Files:** `apps/gorca-settings/gorca_settings/pages/speech.py:36-38,66-75`,
  `control.py:47,715-722` (`speech_voices` uses default `TIMEOUT_QUICK_MS=250`),
  `docs/adr/0011-settings-control-boundary.md:357` (daemon `Voices` probes backend inventory
  with a 500 ms deadline, cached ≤60 s), `speech.py:109-120` (preview text not capped to 256
  scalars).
- **Scenario:** On a cold backend the daemon's `Voices` may take up to 500 ms; the GUI's 250 ms
  call times out, catches all exceptions, sets `_voice_error=True` (never read) and shows an
  empty inventory permanently until page rebuild. `_total` is ignored (limit 500 of up to 4096)
  and an overlong preview text is rejected by the daemon with no client-side cap/hint.
- **Fix:** Load voices asynchronously with a timeout matching the daemon probe (or retry/refresh
  on speech events), use paging/total to expose more than 500 voices, and cap/validate preview
  text at 256 scalars; test timeout recovery and paging.

### SF-17. S-6: refresh kinds and post-save refresh do not match the ADR-0011 contract
- **Files:** `apps/gorca-settings/gorca_settings/app.py:46-54` (`PAGE_FETCH_KINDS` invents
  `"cues"`, `"diagnostics"`, `"properties"`, `"safe_mode"`), `:1589-1590` (Save success refresh
  omits dictionaries/symbols/cues), `docs/adr/0011-settings-control-boundary.md:204-212`
  (Changed kinds: settings, profiles, dictionaries, symbols, commands, extensions).
- **Scenario:** The real daemon's Changed(kinds) contract does not contain cues/diagnostics/
  properties/safe_mode; CuesPage only refetches on `"cues"` or `None`, so cue/speech changes may
  not refresh live. Save success deliberately refreshes four kinds while Revert refreshes seven;
  a settings save that affects a non-refreshed page can leave stale rows until manual Reload.
- **Fix:** Align PAGE_FETCH_KINDS with the real Control1 Changed kinds (and extend the ADR if
  new kinds are needed) and use one complete refresh set for Save/Revert; test each kind.

### SF-18. S-6: search does not filter custom rows or reflect their matches
- **Files:** `apps/gorca-settings/gorca_settings/pages/base.py:125-137` (`filter_rows` only
  `self.units` schema rows), custom rows in `pages/profiles.py`, `dictionaries.py`,
  `symbols.py`, `keyboard.py`, `cues.py`, `extensions.py`; `app.py:1382-1425` uses counts and
  `_on_search_activate:1441-1445` scans only `page.units`.
- **Scenario:** Typing a profile name, rule text, command name, cue label or extension name in
  the search box yields “no results” (counts from schema rows only) and hides the page even
  though the custom row is visible; custom rows are not hidden/revealed by the query and Enter
  cannot jump to them. A11Y-2/Report claim search “filters pages and rows”.
- **Fix:** Give each custom page a row-search hook integrated with `filter_rows` and Enter jump,
  or make custom rows uniform `RowEditor`-like units; add tests searching profile/dictionary/
  command/extension rows.

### SF-19. S-6: profile status messages overwrite warnings/errors from diagnostics
- **Files:** `apps/gorca-settings/gorca_settings/pages/profiles.py:480-489` (`_create.done`
  calls `show_status(profiles-created)` unconditionally after `handle_diags`),
  `:537-540` (`_apply_pin.done` calls `show_status(profile-pin-set)` when `handle_diags`
  returned False, i.e. warnings).
- **Scenario:** `handle_diags` returns True for errors and displays them; `_create.done` ignores
  the return and overwrites the error with “profile created” (while still setting selected id
  if pid). For warnings `handle_diags` returns False and displays warning details; `_apply_pin`
  overwrites it with a plain info status, losing warning detail. Other page handlers may have
  similar patterns.
- **Fix:** Have `handle_diags` return a success boolean and only show success status when there
  were no errors/warnings, or fold success text into `handle_diags` (as other pages do); add
  tests with warning/error diagnostics for profile create/pin and audit other `done` handlers.

### SF-20. S-6: startup fans out synchronous D-Bus calls on the UI thread
- **Files:** `apps/gorca-settings/gorca_settings/app.py:148-166` (`_load_initial` synchronous),
  `pages/profiles.py:106-131` (`build_extra` calls `fetch`: profiles list, pins, `GetEffective`,
  `GetLayer` per user profile), dictionaries/symbols/keyboard/cues/extensions/speech
  `build_extra` synchronous calls (`speech.py:36-38`, etc.).
- **Scenario:** The report acknowledges base startup sync calls (`...m14-s6-gui.md:201-203`), but
  page builders add many more sequential calls, each bounded by 250 ms, before the main window
  is shown. With a slow/busy daemon or many profiles the window can be delayed by seconds; Retry
  repeats the whole fan-out synchronously.
- **Fix:** Build the window first and fetch page data in background workers, populating rows as
  results arrive; make Retry asynchronous with a loading state. Measure startup against the real
  daemon in S-8.

### SF-21. S-6: mutating actions have no busy guards and `run_async` spawns unbounded threads
- **Files:** `apps/gorca-settings/gorca_settings/app.py:724-745` (new `threading.Thread` per
  call), `pages/keyboard.py:150-179`, `pages/profiles.py` create/delete/pin/toggle,
  `pages/extensions.py` toggle, etc. (only Save/Revert/Reload/Restart use `_busy_ops`).
- **Scenario:** Repeated clicks/Enter on Bind, Unbind, Create, Delete, Pin or extension toggles
  start multiple overlapping D-Bus mutations/threads (and a stalled export blocks one thread
  each). Results can arrive out of order and refresh races produce stale rows/focus; a flood of
  actions creates unbounded OS threads.
- **Fix:** Add per-operation busy guards/disabled controls and use a bounded worker pool (or at
  least a per-page operation lock) with cancellation-safe callbacks; test double activation.

### SF-22. S-6: `xtask strings` does not scan `apps/gorca-settings`
- **Files:** `xtask/src/strings.rs` (PR-7 scans Rust speech crates only); `apps/gorca-settings`
  has 364 en/ru keys (verified parity) but no scanner/guard; report defers to S-8
  (`...m14-s6-gui.md:176,188`); ADR-0011 §2.7/C4.
- **Scenario:** New hard-coded UI literals in Python can bypass PR-7 string guards; the shipped
  app's translations are outside the repository's policy gate.
- **Fix:** Extend the strings scanner to Python `_()`/catalog use in `apps/gorca-settings`, with
  allowlist for technical strings, and run it in the gate; or explicitly amend ADR/plan and track
  as a must-do S-8 item.

### SF-23. M16: `placeholder_at` accepts any non-alphanumeric scalar, so literal angle text is misread
- **Files:** `extensions/ext-vte/src/session.rs:1745-1762` (`placeholder_at` filter
  `!is_control && !is_alphanumeric` accepts space, punctuation, symbols), `:1557-1585` (`say_at`
  Char uses it unconditionally for any `<XXXX>` at the caret).
- **Scenario:** A command line containing the literal text `<00b0>` or `<0020>` (for example a
  documentation example or printf argument) causes character motion over it to read the decoded
  base scalar (`°` or space) instead of `<`; a literal `<0301>` mid-word reads the previous
  base. Pasted/late placeholders are also affected. The echoed-typing path already limits
  consumption to pending typed keys, but `say_at` does not.
- **Fix:** Restrict placeholder recognition to Unicode combining marks (Mn/Mc/Me) and, where
  needed, to positions pending an echo; add tests for literal `<00b0>`/`<0020>` text and
  combining placeholders.

### SF-24. M16: continuation-line heuristic and right-prompt trimming have edge regressions
- **Files:** `extensions/ext-vte/src/session.rs:559-632` (`command_at` strips `start` leading
  spaces from any continuation row as fish indent), `:635-643` (`trim_prompt_right` only trims
  when the scalar at the caret is a space).
- **Scenario:** A hard-newline command whose continuation genuinely starts with prompt-width
  spaces loses them on recall (report admits the ambiguity); a right prompt directly adjacent
  to the command text or not preceded by a space is not trimmed and is spoken with the prompt
  line. These are low-frequency but user-visible text fidelity issues.
- **Fix:** Restrict fish-indent stripping to fish/shape evidence (prompt width + continuation
  indicator, or only when the row is a soft continuation) and trim right prompts by geometry/
  known RPROMPT spans or at least a non-space guard; add fixtures for both.

### SF-25. M13: `ExtState`/read-error retry and helper SF-9 residuals
- **Files:** `crates/gorca-daemon/src/config_task.rs:1023,1606-1616`; helper
  `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js:330-413`.
- **Scenario:** SF-11/§8 retry notes above; helper has no automated JS tests (only
  `node --check` and review). The SF-9 coalescing/cancel/fd cleanup logic looks correct in
  review and `node --check` passes, but there is no regression test for concurrent first calls
  or sender-gone races.
- **Fix:** Add a small JS unit harness or extend the private-session helper tests for
  `_identityFor` concurrency/cancel/fd closure; keep SF-9 marked verified-by-review only if no
  harness.

---

## Nits

- **Dead/unreachable GUI code:** `control.py:130-145` dead duplicate error mapping after
  `return` at `:129`; `control.py:420` `mutating` parameter unused; `app.py:784` redundant
  `exc.kind in ("unavailable","access-denied") and exc.kind == "unavailable"`;
  `pages/diagnostics.py:103-117` identical if/else branches in `_toggle_safe`;
  `pages/speech.py:71,75` `_voice_error` set but never read; `pages/profiles.py:313`
  `_row_descendants` and `pages/extensions.py:122` `_iter_desc` unused; `control.py:636`
  `dictionaries_import_fd` unused.
- **Viewer:** `pages/viewer.py:54,70` uses `viewer-events-label` for both the action group and
  the events group; per-line `GLib.idle_add` can queue unboundedly if the UI stalls while the
  reader thread drains; consider coalescing/bounded batch.
- **Duplicate rule keys:** dictionaries/symbol rules keyed by pattern/key can collide when two
  rules share the same pattern (delete/focus restore may hit the wrong row); use the rule id
  where available.
- **`Settings` desktop/docs:** `docs/user-guide/install.md:55` still advertises `DBusActivatable`
  (update with MF-10); `docs/adr/0022-...` FieldKind text still says 1..13 while `TEXT=14` and
  `ACTIONS=15` exist; `docs/config-reference.md` is updated for the new keys.
- **Unused/underused ADR-0028 catalog keys:** `vactions-menu-title`, `vactions-native-menu`,
  `vactions-run-done` in en/ru catalogs; `vact_finish` speaks `action.label` rather than
  `vactions-run-done`.
- **Pin/feature note:** `plugins/pins.txt` is modified for the rebuilt Telegram package; ensure
  the rebuilt `plugins/dist` and `tools/build-plugins.sh` artifact are included consistently
  (checkout-only tests rebuild dist, but a clean checkout needs the build step).
- **Docs sync:** `docs/adr/0017`, `0013`, `0030`, `0032`, `phase-3` status text is generally
  consistent with the tree; the M16 report's “15/15, 94/94” is the implementer's private-session
  run and was not re-run by this review.

---

## Verification performed by reviewer

All commands ran after `. ./env.sh`, with a dedicated `CARGO_TARGET_DIR=/tmp/reviewer-block6-target`
(removed afterwards); no live session or live bus was touched.

- `cargo clippy --workspace --all-targets -- -D warnings`: **exit 0**, 35.36 s
  (`/tmp/reviewer-block6-clippy.log`).
- `cargo fmt --all -- --check`: **exit 0**.
- `cargo run -p xtask -- deps`, `strings`, `legacy`: **exit 0**; `strings` reports 572 literals /
  170 allowed (it does not scan `apps/gorca-settings`).
- Targeted `cargo test -p gorca-core -p gorca-daemon -p gorca-config -p gorca-speech -p
  gorca-speech-ssip -p gorca-model -p gorca-present -p gorca-present-ir -p gorca-plugin-host -p
  gorca-shell-helper -p gorca-ext-api -p ext-vte --no-fail-fast`: **exit 101**, 2455 passed,
  5 failed, 14 ignored (`/tmp/reviewer-block6-test.log`); details in MF-6. Topology test rerun
  with `ulimit -r 0`: 1 passed (`/tmp/reviewer-block6-topology-ulimit0.log`).
- `ext-vte` inside that run: 112 lib passed, fuzz 1 passed, `m16_replay` 24 passed / 1 ignored,
  `replay` 2 passed.
- `node --check contrib/gnome-shell-extension/gorca-helper@gorca/helper.js`: exit 0.
- GUI private-session runs (system `/usr/bin/python3`):
  - `tools/private-session.sh --quiet -- /usr/bin/python3 apps/gorca-settings/tests/test_schema_render.py`:
    **PASS** all 8 scenarios (`/tmp/reviewer-block6-gui-schema.log`).
  - `... --quiet --unsafe -- ... a11y_audit.py --lang en`: **PASS** 14 pages, 34 schema keys
    (`/tmp/reviewer-block6-a11y-en.log`).
  - `... --quiet --unsafe -- ... a11y_audit.py --lang ru`: **PASS** 14 pages, 34 schema keys
    (`/tmp/reviewer-block6-a11y-ru.log`).
  - `... --quiet --unsafe -- ... keyboard_walk.py walk`: **PASS** (`/tmp/reviewer-block6-keyboard-walk.log`).
- Python `py_compile` of the app/tests passed; catalog parity script: en=364, ru=364 keys,
  0 placeholder mismatches, 322 statically used keys (unused static keys mostly dynamic page/
  context/error keys).
- Verified M13 MF fixes in code/tests: D2 `.rev()` precedence
  (`crates/gorca-core/src/commands/profiles.rs:342-357`), symbol scope selection, U+FFFC handling
  for all Hows, extension read bounds/dedupe/NOFOLLOW. SF-1/3/4/6/7/11/12 tests passed in the
  targeted run; SF-9 helper code reviewed.
- Not re-run by this review: full workspace tests outside the listed packages; live/private VTE
  corpus (`tests/term/run_m16.sh`); GUI `save-error`/`unavailable`/installer checks; real-daemon
  S-8 integration; `plugins/pins.txt` rebuild verification beyond the existing build output;
  helper JS concurrency tests (no harness exists).

## Unverified / risk notes

- The S-6 GUI is verified only against `tests/fake_control.py` (34 schema keys, 14 pages); the
  real Control1 server belongs to S-1..S-5/S-8. The real schema has more settings rows and
  different property casing (MF-13 proves fixture drift).
- ADR-0028 live Telegram/Firefox tree, pointer-aim geometry, keys injection, virtual buttons,
  L3 aftermath and `actions.perform` remain open as disclosed in the implementer report; the
  `plugin_runtime` pin/tamper tests now fail because of the new pointer grant, so the Telegram
  package loading path's test coverage needs the MF-6 fixture update.
- M16 real-VTE corpus results were not reproduced here; `tmux`/`screen`/vim/htop/mc and OSC 133
  remain next-block items, but the `list_below` regression is reachable without tmux when any
  non-blank row exists below the prompt.
- Reviewer memory note: this report is the authoritative full finding list; the final brief cites
  only its top findings.
