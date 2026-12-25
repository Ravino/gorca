# Reviewer: quick-win batch (A/B/C/E2/W-1) before test release

Date: 2026-12-25. Scope: uncommitted working tree against `95afe4ce3` (126 files, +5139/-1077),
covering A (stale-while-rebuild representation coverage), B (schema 13 defaults/presets/docs),
C (NVDA M7 quick nav/info/refresh/live/quit), E2 (Telegram plugin + pin), W-1 (Check, selection
speech, `ActionClass`/`Invoke`). ADR-0040 r1 is Proposed; no code is committed and no live
session was touched.

## Verdict: **NOT accepted yet** — 6 must-fix, 6 should-fix

All six must-fix items are substantiated by code paths and/or reproduction; existing tests pass
because they bypass the failing path (direct `rep = 2`, fabricated `details_target`, fabricated
`SemText.link_destination`, direct `HubMsg::Relatch`, single-action-name fixtures).

## Must-fix (ranked)

### M1 HIGH — `info.link_destination` / `info.focus_shortcut` speak secret nodes' metadata
- **Where:** `crates/gorca-core/src/present/node.rs:361-381`, `:648-657`;
  `crates/gorca-core/src/commands/handlers.rs:1313-1327`.
- **Scenario:** a link in an X-5 sensitive app or X-10 private window (whole subtree sticky
  secret; `is_secret` true) has `SemText.link_destination` or `rec.link_destination` /
  `SrcBasis.link_destination`. `words_of` deliberately gates `FieldKind::VALUE` and value text on
  `!secret` (`present/node.rs:617-646`), but `w.link_destination`, `w.focus_shortcut` and the
  `info_words` fallbacks at `:361-381` copy them unconditionally. `answer_node` returns them with
  no `is_secret` check. Pressing `gorca+k` / `info.focus_shortcut` on a secret node speaks the
  private URL / shortcut. The new test `the_new_info_commands_never_leak_a_secret_fields_value`
  plants only a value canary, not a link-destination or shortcut canary.
- **Fix:** in `words_of` and both `info_words` fallbacks, suppress `link_destination` (and
  `focus_shortcut`) when `is_secret(entry, snap)`; check `is_secret` at `PendingKind::
  LinkDestination/FocusShortcut`; extend the secret test with `link_destination`/`key_shortcuts`
  canaries and an X-5 app.

### M2 HIGH — `info.details` target resolution is test-only; `has_details` is dead
- **Where:** `crates/gorca-core/src/commands/handlers.rs:1329-1350`,
  `crates/gorca-core/src/present/node.rs:658-663`,
  `crates/gorca-sem-atspi/src/attrs.rs:548`, `crates/gorca-sem-accesskit/src/map.rs:463`,
  `crates/gorca-model/src/sem/states.rs:253`.
- **Scenario:** `SemText.details_target` is set only in tests and `gorca-present/tests`. Every
  real source initialises it to `None`; no code resolves `details-from`/`details-roles` to a
  `NodeKey`. `Words.has_details` is computed from `SemFlags::HAS_DETAILS` but never read by
  `answer_node`. A real ARIA `aria-details` element with no `description` answers "no details";
  one with an unrelated tooltip description answers that tooltip as "details". The positive test
  (`commands/tests/m7_info.rs:60-112`) fabricates `details_target: Some(key(4))`, so it cannot
  fail on real data.
- **Fix:** either wire the source relation (read the referenced node and map to `NodeKey`, web
  join and AT-SPI relation) or use `has_details` so a node with details and no target is not
  reported as having none; add a source-level test (AT-SPI fake peer / web fixture) rather than
  only a constructed `SemText`.

### M3 HIGH — `gorca.quit` confirmation window (500 ms) is shorter than its spoken prompt
- **Where:** `crates/gorca-core/src/commands/handlers.rs:1053-1063`,
  `crates/gorca-core/src/commands/table.rs:1311-1318`,
  `crates/gorca-config/src/settings.rs:772`, `crates/gorca-input-api/src/lane.rs:647-666`.
- **Scenario:** first press speaks "press again to quit" (4 words, ~1.3-2 s at the default rate);
  `rep` only reaches 2 if the second `PressKind::Press` arrives within `multi_press_ms = 500`.
  A user who waits to hear the confirmation gets `rep = 1` again and restarts the prompt; only a
  blind double-tap within 500 ms quits. Auto-repeat does not raise `rep` (held keys keep
  `multi.count`), so the failure is one-directional. `m7_info` calls `f.run(CoreCmd::GorcaQuit, 2)`
  directly and never exercises the lane timing.
- **Fix:** arm a dedicated confirmation deadline (e.g., 2-3 s or until another command)
  independent of `multi_press_ms`, or remove the spoken prompt and document a double-press;
  add an input-lane integration test with a real second press after the prompt duration.

### M4 HIGH — `browse.refresh` cannot re-latch App-level `browse.enabled` when no document exists
- **Where:** `crates/gorca-core/src/browse/commands.rs:4120-4146`,
  `crates/gorca-core/src/doc_registry.rs:586-602`, `:696-740`,
  `crates/gorca-core/src/commands/profiles.rs:810-829`.
- **Scenario:** an app is latched `web = false` at `Appeared` (profile row
  `browse.mode_default = off`, or the app is a non-web executable). No document is created, so
  `b.mode.doc().or(b.active)` is `None`; `web_refresh` speaks "page refresh unavailable" and
  returns **before** pushing `WebEffect::Relatch`. After the user changes the profile to enable
  browsing, pressing `browse.refresh` in that app can never re-enable it (the only caller of
  `HubMsg::Relatch` is `web_refresh`, which needs a doc for the app id). The doc_registry test
  drives `HubMsg::Relatch` directly and so misses this.
- **Fix:** resolve the app from the focused node (`current_node()`/focus lane) when no doc is
  open, push `Relatch` for it, and speak the resulting state rather than failing early; add a
  Reader-level test with an app latched off.

### M5 HIGH — `action_index_for`: priority inversion and a Click activation regression
- **Where:** `crates/gorca-doc-source-atspi/src/source.rs:60-79` (`class_action_names`),
  `:2583-2623` (`action_index_for`).
- **Scenario A (priority):** the doc says names are "in priority order", but the loop returns
  the **lowest action index** that appears anywhere in the class set (`wanted.iter().any(...)`
  at `:2618`). For actions `["open", "click"]`, `ActionClass::Click` runs index 0 (`open`), not
  `click` at 1; for `["show-menu", "expand"]`, `Expand` runs `show-menu`. Wrong action selected
  whenever an object has two names from the same class set. The single test uses
  `["show-context-menu", "click"]` where the sets are disjoint.
- **Scenario B (regression):** `DocAction::Click` (browse Enter for every app) previously
  accepted any non-empty action name except `doDefault`/`none` (`has_usable_action`), always
  at index 0. The allowlist now accepts only `click/press/jump/open/activate/clickAncestor`; a
  node whose sole AT-SPI action is named `toggle`, `check`, `uncheck`, `select` or `expand`
  (Qt checkables/toggles expose these names) is now `Refused`, breaking Enter where it worked
  before.
- **Fix:** collect up to 8 names once, then iterate `wanted` outer / indices inner to honour
  priority; for `Click`, keep the old index-0 fallback when no listed name matched and
  `GetName(0)` is non-empty and not `doDefault`/`none` (or add the missing names). Tests: a
  multi-name priority case and a `toggle`-only action Click case.

### M6 HIGH/MEDIUM — stale-while-rebuild timer loops forever in an open coverage chooser
- **Where:** `crates/gorca-core/src/representation/commands.rs:1105-1140`,
  `:1026-1037`; `crates/gorca-core/src/chooser/engine.rs:280-292`;
  `crates/gorca-core/src/chooser/sources/coverage.rs:151-173`, `:385-407`;
  `crates/gorca-core/src/representation/mod.rs:2215-2217`, `:2260`, `:2318`.
- **Scenario:** field is `Ready` but stale (mirror revision moved). Chooser page calls `peek`,
  which queues a refresh (`PendingField` deadline 250 ms) and `arm_preview_deadline` arms a timer
  for 255 ms. If the worker is stalled/queue-full, or replies `KeptReady` (failure keeps the
  Ready field), `expire_deadlines` clears pending but returns 0 (only `Building` counts, `mod.rs:
  625-640`). `preview_timer` then calls `retry_chooser_page` -> `Chooser::retry_pending` ->
  `source.categories()` -> `compute_categories` -> `field_now` -> `peek` -> `schedule_field_refresh`
  sets a new pending, and `arm_preview_deadline` re-arms. The chooser sits open rewriting/retrying
  every 255 ms indefinitely (unbounded attempts; bounded only by the 4 Hz timer). `peek` is also
  documented as not requesting work; it now does.
- **Fix:** do not schedule a refresh from `peek` (or suppress scheduling while a chooser is
  open), have `expire_deadlines` report pending expiry, and in `preview_timer` only re-arm when
  a real `Building`/query state remains; add a test: stale Ready + worker never replies (or
  fails) + open chooser, assert no second request/timer after expiry.

## Should-fix (ranked)

### S1 MEDIUM — X-6 / per-node secret marking never invalidates representation fields
- **Where:** `crates/gorca-core/src/doc_actor/fuse.rs:1021` (`enforce_x6`), `:945-972`;
  `crates/gorca-core/src/representation/mod.rs:214-221`; bump sites only at
  `runtime.rs:2652,2674`, `app_actor.rs:466`.
- **Scenario:** before this batch, the doc revision bump made the field key mismatch -> rebuild
  from the now-secret mirror. Now `compatible` ignores revision and serves the pre-secret
  `Ready` field until refresh, and `KeptReady` keeps it indefinitely. Activation/jump paths
  re-check `is_secret` (`representation/commands.rs:471,493`; chooser `coverage.rs:205-268`), so
  no confirmed direct speech leak, but cached pre-secret features/counts and target offers remain.
- **Fix:** bump the privacy epoch or `drop_scope` when X-6/per-node secret marks are applied;
  add a test: secret mark + revision bump -> no stale field served.

### S2 MEDIUM — policy/ADR decisions are not recorded and ADRs now contradict the code
- ADR-0036 §5.3 (`docs/adr/0036-math-representation-preview.md:893`) says "no stale field
  served"; ADR-0039 (`:134`, `:196`) says previews are "off by default" and experience is
  opt-in; the batch ships stale-while-rebuild and default-on previews/plugins. `docs/decisions.md`
  has only the ADR-0040 entry, no line for the 2026-12-25 default flip or stale-while-rebuild.
- **Fix:** record one decisions.md line and amend ADR-0036 §5.2/5.3 and ADR-0039 §2/§7.

### S3 MEDIUM — E2 `decorative_select_control` hides real controls and skips role-less nodes
- **Where:** `plugins/telegram-web/src/rules.rs:35-42`,
  `plugins/telegram-web/src/lib.rs:343-355`.
- **Scenario:** hides every role not in `{11,43,44,51,64}`, including Button (8), Link (31),
  ToggleButton-like `Button+PRESSED`; a real interactive element rendered with
  `class="message-select-control"` is removed from browse/quicknav. A node whose observed role is
  `None` is never hidden (`decorative_select_control(None) == false`), so a role-less decorative
  div still leaks as an unnamed stop.
- **Fix:** hide only non-interactive roles (and `None` when flags show no action/focus), keeping
  Button/Link/etc.; add tests for Button and None.

### S4 LOW/MEDIUM — quick-nav category gaps
- `SemRole::SpinButton` gets `Cat::SLIDER_SPIN` only, not the new `Cat::SLIDER`, while the
  comment says "slider or spin button" (`crates/gorca-doc/src/web/cats.rs:68-70`, `:271-272`);
  `quicknav.*.slider` misses spin buttons. Add `Cat::SLIDER` to SpinButton (keep SLIDER_SPIN for
  label logic).
- Same-style scan stops at 4096 candidates (`browse/commands.rs:5624`), reporting "no next text
  of the same style" on large pages with a later match; document the cap or use a category/index.
- `describe_from_fields` keeps one `sel_field` for the whole line (`browse/present.rs:661-800`);
  if two selectable list items share a line, only the last item's state is spoken, attached at
  end of line. Attach per item.

### S5 LOW — config dependency warnings fire on default-on children
- **Where:** `crates/gorca-config/src/load.rs:103-145`.
- A schema-12/13 file with only `representation = false` (explicit kill-switch) now loads with
  3-4 warnings for `related`/`summaries`/`semantic_graph`/`semantic_alternative` the user never
  wrote (defaults are true). Warn only for keys explicitly present, or reword to "inactive".

### S6 LOW — refresh/quit edge reporting and delivery
- `web_refresh` speaks "page refreshed" even when the queued `Relatch` then disables the app
  (`browse/commands.rs:4133-4146`); `WebEffect::Relatch` uses `try_send` and can be silently
  dropped (`runtime.rs:2726-2727`).
- `DaemonRequest::Quit` is sent with the generic `try_send` (`runtime.rs:2437-2443`); a full
  daemon queue drops the quit after "quitting gorca" was spoken. `lib.rs:729-735` sleeps only
  500 ms before shutdown, which can cut the announcement (~0.8-1.2 s). Reserve a delivery path
  for quit and wait for speech drain (or drop the announcement).

## Verified in this review (commands run / measured)

- `./target/debug/deps/migration-078dfdf10e9c574b`: 21/21 pass (schema 12->13 fixture preserves
  explicit false, comments, unknowns; explicit parent/child effective rules).
- `./target/debug/deps/gorca_core-75272c07891bcf5d` filtered: `representation::` 51 pass (1
  ignored); `preview::` 43 pass; `quicknav` 6 pass; `m7_info` 6 pass; `presets_bind` 3 pass;
  `doc_registry::tests` 14 pass; `selectable_list_item` 2 pass; `hide_` 5 pass;
  `plugin_check` 1 pass; `vaction_admission` 1 pass.
- `./target/debug/deps/telegram_rules-b08b274e32e22256`: 4/4 pass.
- `./target/debug/deps/fake_peer-7823554d81c48581 invoke_action_class`: 1/1 pass.
- `./target/debug/xtask deps`: all rules ok (strings 1492 literals/285 allowed; legacy ok; env
  ok; secret ok); architecture/dependency rules ok.
- E2 pin: `target/debug/examples/pkg_digest plugins/dist/gorca.telegram-web` =
  `6b110fbf1402fc06d28668d64df32b12fcc2bfdefcc7f1e7b4980618ab75b028`, exactly
  `plugins/pins.txt`; dist manifest/i18n equal source; running the plugin test rebuilt the
  package with the same digest (10:42).
- B safety spot checks: safe mode forces `ExperimentalSettings::safe_off()` and skips
  `wire_plugins` (`gorca-daemon/src/lib.rs:1055-1086`, `:1315-1319`); third-party trust/pin
  loaders unchanged; `learned_weights` stays false and is documented in settings.msg,
  config-reference and user guides; all four presets load conflict-free (preset test); en/ru
  catalog key sets equal across all `*.msg` files.
- C: `m7_quicknav`/`doc_registry` relatch tests pass; heading 7-9 accept `aria-level`; hidden
  nodes drop all cats; live regions exclude secrets (`doc_actor/live.rs:383-391`).

## Not verified / residual risks

- No live AT-SPI or browser run was performed (targeted tests only, per brief).
- Toolkits' real `Action.GetName` sets for non-Click classes were not re-probed; M5 Scenario B
  is based on the allowlist change and known Qt action names.
- Worker-failure stale-while-rebuild behaviour was established from code paths, not a new test
  harness (no code was modified).
- ADR-0040 r1 remains Proposed; W-1 code is a subset of the ADR (Invoke/Check/selection/quick
  nav), no bridge code is present.

## Re-check round (2026-12-25, fixes): all 6 must-fix FIXED, no residual blocker

- **M1 fixed.** `present/node.rs:350-359` (`info_entry` web-first, `info_is_secret`) and
  `:373-397`, `:648-683` withhold name/state/description/value/link/shortcut/position/details
  for secret entries including record/web fallbacks; `commands/handlers.rs:1312-1386` guards
  shortcut/link/details on `!secret` (and target `info_is_secret`). Tests:
  `m7_info` 10/10 pass (`the_new_info_commands_never_leak...` with password + X-5 sticky,
  `info_link_destination_never_falls_back_to_a_secret_record_link`).
- **M2 fixed.** `handlers.rs:1357-1386` uses `has_details`: real `aria-details` node without a
  resolved target answers `info-details-unavailable` (en `system.msg:512`, ru `:510`), never the
  unrelated description. Tests: `m7_info` `details_uses_has_details...`,
  `details_never_reads_a_secret_target_node`, `sem-atspi details` 1/1 pass. Residual (honest,
  non-blocking): source-side target text mapping still absent, so real `aria-details` answers
  "unavailable".
- **M3 fixed.** `handlers.rs:43,1064-1089` Reader-owned 5 s deadline (`quit_deadline`, timer,
  disarm on other commands at `:148` and key presses at `keys.rs:21-31`). Tests: real
  `InputLane` slow 2.6 s second press, expiry and disarm pass (`m7_info` 10/10).
- **M4 fixed.** `browse/commands.rs:4128-4166` resolves `current_node().app` when no doc and
  queues `WebEffect::Relatch`; `profiles.rs:813-826` reports via `app_browse_enabled`. Test
  `browse_refresh_relatches_browse_enabled_without_an_open_document` passes. Residual
  (non-blocking): "page refreshed" wording for a non-web app with browse enabled (Reader lacks
  `is_web`).
- **M5 fixed.** `gorca-doc-source-atspi/src/source.rs:2583-2626` reads ≤8 names and iterates
  `wanted` outer (priority), Click falls back to action 0 for non-`doDefault`/`none` names
  (parse errors included). Tests: `fake_peer` priority (`open,click` → index 1; `show-menu,expand`
  → index 1) and Qt toggle/check/select/expand fallback 1/1 each pass.
- **M6 fixed.** `representation/mod.rs:2198-2271` `peek` never schedules, `peek_refresh`
  schedules; `chooser/sources/coverage.rs:156-173` uses `peek_refresh` once per source, then
  `peek`; `expire_deadlines` returns `{fatal,pending}` and `preview_timer`
  (`representation/commands.rs:1120-1144`) retries/re-arms only while a real deadline remains.
  Test `stale_ready_coverage_chooser_refreshes_once_and_stops_after_deadline` passes (one
  request, then no second request and no ArmTimer after expiry).
- **SFs verified**: X-6 marks now notify `DocNotice::SecretMarked` (`doc_actor/mod.rs:693-771`),
  app fusion `on_x6_marked` bumps epoch + `PrivacyRevoked` (`app_actor.rs:478-493,1017,1124`),
  Reader drops doc/cache and closes chooser (`browse/commands.rs:3015-3023`); 13 X-6 tests and
  `secret_marked_bumps_the_epoch_and_closes_the_coverage_chooser` pass. ADR-0036 r1.3 (:3,:39,
  :849-853,:901), ADR-0039 r2 (:3,:44,:137-141,:208-211), decisions.md 2026-12-25 line present.
  Telegram S3: `plugins/telegram-web/src/rules.rs:35-73` hides only non-interactive/role-less
  no-action nodes, keeps the 15 interactive roles, tests 4/4 pass; `plugins/pins.txt` =
  `7f5de7e5…` matches `pkg_digest plugins/dist/gorca.telegram-web` (rebuilt identically by the
  test). `xtask deps` all rules ok (1492 literals/285 allowed).
- Remaining should-fixes not changed (non-blocking): SpinButton missing `Cat::SLIDER`; 4096
  same-style scan cap; multi-item line selection attachment; config dependency warnings on
  default-on children; Quit try_send/500 ms sleep; refresh/quit edge wording.
- **Re-check verdict: ACCEPT** (all must-fix fixed; residuals documented).
