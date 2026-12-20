# ADR-0028 virtual actions — implementation report (2026-12-19)

Owner brief: implement ADR-0028 on top of the live WIT 0.11 package (`wit/gorca-ext-0.11/`),
without committing; coordinate with the in-flight rust-engineer changes in
gorca-core/config/present. This round lands the data path, the model side table, the actions
menu/executor, the report fields, the Telegram Web manifest rows and tests. It does not claim
the full ADR.

## What landed

### WIT / plugin host

- WIT 0.11 already carried `vactions.wit`; the host implements `vactions.offer` and
  `vactions.withdraw` (writer lane, buffered effects, `offer-actions` grant, per-step grants
  `act`/`navigate`/`pointer`/`hover`/`keys`, PA-5 64-step effect cap, T3 degradation of
  `primary`/`show = button`, T3 pointer refusal, T3 `await-node` only after
  invoke/focus/hover, destructive kind cannot be primary).
- Manifest v3 parses `[[selector]]`, `[[vaction]]`, `[permissions.offer-actions]` and
  `[permissions.keys]`, with schema/version gating, label/effect/grant checks. Test:
  `telegram_manifest_parses_with_its_virtual_actions`.
- New permissions in `gorca-plugin-host` trust: `offer-actions`, `keys`, `hover` (with consent
  mask); pointer remains T2-only.
- Host test guest gained cause 35 (`vactions.offer`) and the runtime test
  `vaction_offer_is_decoded_and_needs_the_grant` covers grant denial, first-party decode with
  `ShowAs::Button`, and third-party primary/button degradation.

### Core model and bridge

- `gorca-model::vact`: `VActKind` (registry codes 0..11, destructive 64..68), `VActOwner`,
  `VActTarget`, `VActAim`, `VActButton`, `VActPointer`, `VActHover`, `VActChord`, `VActAwait`,
  `VActStep` (closed step set, step codes, pointer/keys predicates), `ShowAs`, `VAction`,
  `VSelector::matches`, `VActs` (retain/primary/selector), `virtual_node_key`, limits
  `MAX_VACTIONS = 8`, `MAX_VACT_STEPS = 64`, await 50..=1500 ms.
- `gorca-doc`: `NodeData.vacts: Option<Arc<VActs>>`, `NodeView::vacts()`, `vacts_nodes`
  counter in WebDoc.
- `gorca-core::plugin_port`: `VActionOn`/`VActionDecl`/`VActionEffect`, `ReplyBody::Done`
  carries offers, bridge admission by tier/source/secret/opaque filters, `Sub`/`SubMatch`
  resolution, dirty tracking, `vacts_of`, `refresh_vacts_of_plugin`, `vacts_resolved`.
  Test: `vactions_offer_is_admitted_and_mapped_by_tier` (first-party pointer+primary/button
  admitted; third-party pointer refused/counted; focus primary/button degraded).
- `gorca-core::doc_actor`: `FuseStage`/`SemLookup` carry `vacts` and retirement on scope close;
  `translate.rs` maps source ids to mirror neutral node keys, enforces host subtree depth <= 8
  and secret checks, drops invalid selectors/targets, patches `NodeData.vacts` without marking
  content dirty.
- `gorca-daemon::plugins`: manifest rows + guest offers become core `VActionDecl`/`Action`
  with label resolution and owner/basis metadata; scope runner exposes decls/matches.

### Presentation and config

- `gorca-present-ir`: append-only `FieldKind::ACTIONS` code 15.
- `gorca-present::compose`: `ReportFlags` bits (actions hint 2 bits, virtual buttons off bit,
  destructive warning 2 bits); `ComposeCtx.has_actions`; `actions_field` inserted after states
  and before description in `native_focus` and `web_focus` when hint is `word`; every test
  ComposeCtx updated, determinism test randomises `has_actions`.
- `gorca-config`: `ActionsHint {Word, Cue, Off}`, `DestructiveWarning {Full, Brief, Cue}`,
  `ReportSettings` fields, schema rows/help/defaults, `SettingsPatch` get/set/cycle/overlay,
  save overlay, `ReportFlags::of`, `report.actions_hint_cycle`/`report.virtual_buttons_toggle`
  commands and presets `gorca+shift+a` / `gorca+ctrl+shift+a` as ADR QV-3. Verbosity bundle
  applies only to report keys still at Default. Fixed the schema default for the new
  `prompt_markers` marker from the concurrent terminal work so defaults agree.
- `gorca-core::present/node` encodes the report bits and per-node `has_actions`;
  `browse/present` adds the `Item::Actions` hint in announced/ancestor/describe paths and
  language/speak-items machinery; `browse/commands` strips it from non-word report items and
  exposes `browse_cursor_to`; `commands/table` adds the four commands/wiring.

### Actions menu and executor (`crates/gorca-core/src/vact.rs`, new)

- Menu is core-owned and Reader-local: one list with L1 native action words first, then L2
  offered actions sorted first-party first then owner id, de-duplicated by primary choice,
  grouped by owner when there are multiple owners or native entries; T3 items carry
  attribution (`label, kind: role name`); unavailable items say `unavailable` and the reason.
  Navigation: Up/Down/Tab/ISO_Left_Tab/Home/End/Enter/KP_Enter/Space/Escape/first letter;
  grab-all while open; any command other than `vactions.menu` closes and falls through;
  `vactions.menu` toggles closed.
- Destructive kinds: first press warns per `report.destructive_warning`, enters `Confirming`
  for 2 s (timer armed, second Enter runs, other key/menu close cancels silently); second
  press runs. Destructive actions cannot be `primary` or Enter-run.
- Enter rule VA-P1: when a web node has no native activation target and a first-party primary
  action is available, browse Enter starts it; otherwise the existing activation runs.
- Executor steps: `Invoke` (web `DocAction::Click`, secret recheck), `Focus`, `ScrollIntoView`,
  `Cursor` (browse cursor move), `Pointer` (1/2 clicks with `if_covered = Refuse`, 150 ms
  deadline, `Pending::Vact` reply path), `Hover` (`AtAct::Hover`), `Await` (new-node poll in
  host doc, selector tag/class-hash/role match, 50..=1500 ms deadline), `Keys` admits but is
  `NotAvailable` (no injector backend, ADR-0028 G-6). Abort on any user key, scope change or
  lost/renamed action (owner id + id + basis), pointer deadline miss, missed await. One INFO
  audit line per run (`vaction run owner=... action=... kind=... steps=... outcome=... ms=...`).
- Failure sentences and menu/confirmation words are in new catalogs
  `crates/gorca-i18n/catalog/{en,ru}/vactions.msg` plus commands catalog help/confirmation keys.

### Telegram Web plugin (VA-TG1 host side)

- `plugins/telegram-web/manifest.toml` bumped to version 3: `offer-actions`, `act`, `pointer`
  grants and reasons; `[permissions.offer-actions]` kinds/effects; watch 17 `MessageContextMenu`;
  selectors 10 `message-content-wrapper`, 11 `MenuItem`; `[[vaction]]` 1 (open-menu, primary:
  pointer right sub-match 10 -> await-node selector 11 -> focus awaited) and 2 (reply: pointer
  left double-click host, aim outside sub-match 10).
- `plugins/telegram-web/src/lib.rs` patches the menu container to role `menu` and name
  `menu-message`; catalogs add `vact-menu`/`vact-reply`/reasons/menu-message in en+ru.
- Rebuilt `plugins/dist/gorca.telegram-web/plugin.wasm` and regenerated `plugins/pins.txt`
  with `tools/build-plugins.sh telegram-web` (component 89 KiB, pin
  `bc6d6747b3a0909c333c75c3afef9b0edec3bd0392d8b9e94efdd2d782a19078`).

### Docs

- `README.md` now states the real ABI split: extension boundary `0.4.0`, plugin package
  `gorca:ext@0.11.0` at `wit/gorca-ext-0.11/`, and virtual actions as implemented in part.
- `docs/plan/phase-3.md` ledger updated for M18 SDK and ADR-0028 partial status.
- `docs/adr/0028-virtual-actions.md` status carries a factual implementation-status note
  pointing here; no architectural redesign.
- `docs/config-reference.md` documents the three report keys and default values.

## Verification

All commands with `. ./env.sh`, `CARGO_INCREMENTAL=0`, `CARGO_TARGET_DIR=/tmp/wasm-va-target`
(dedicated tmpfs target; cleaned after reporting; no commit).

- `cargo check --workspace --all-targets`: pass (only pre-existing `holds_utterance` warning).
- `cargo test -p gorca-config --lib`: 176 passed, 0 failed.
- `cargo test -p gorca-model -p gorca-present-ir -p gorca-present --lib`: pass (42 model,
  96 present, 14 present-ir).
- `cargo test -p gorca-core --lib`: 1289 passed at first run; two spec-count tests updated
  afterwards and re-run (`commands::spec::tests::m1_m3...`, `commands::passkeys::tests::the_hatch_flag...`);
  `plugin_port::tests` 34 passed after clippy refactors. Full core suite was not re-run after
  the final clippy-only refactors.
- `cargo test -p gorca-plugin-host --lib`: 96 passed; `--test runtime vaction_offer_is_decoded_and_needs_the_grant`:
  passed; manifest parse test included in the 96.
- `cargo clippy -p gorca-model -p gorca-doc -p gorca-present-ir -p gorca-present -p gorca-config -p gorca-core -p gorca-plugin-host -p gorca-i18n --all-targets -- -D warnings`: pass.
- `cargo clippy --workspace --all-targets -- -D warnings`: fails only in concurrent
  `gorca-daemon` work (`config_task.rs`, `dict_cli.rs`: await-holding-lock, disallowed sleep,
  underscore binding, etc.); no error in this work.
- `cargo run -p xtask -- deps`: workspace deps/env/entry/legacy/hostfeature/secret checks
  pass; `strings` exits 1 on literals in concurrent daemon files (`config_task.rs`,
  `input_file.rs`). Our new literals were moved to catalogs (`vactions-with-unavailable`,
  `vactions-grouped`) and internal audit/stage lines added to `xtask/strings.allow`; a rerun
  reports no `gorca-core`/`gorca-model`/plugin-host hits.
- `cargo run -p xtask -- legacy`: pass. `cargo run -p xtask -- build-ext`: pass (both
  `ext-gnome-shell` and `ext-vte` installed under target).
- `tools/build-plugins.sh telegram-web`: pass, rebuilt dist + pins.

## Remaining gaps / risks (honest)

- **Virtual buttons (`show = button`)**: parsed, admitted and degraded for T3, and
  `report.virtual_buttons` exists, but no synthetic browse/object-nav/quick-nav button node or
  stop is produced yet (VA-3).
- **L3 aftermath**: `ActionOrigin`/generic popup follow are not wired; only Telegram's menu
  role/name patch and existing focus/menu rules work. `vact_record_origin` is a placeholder.
- **Menu engine**: implemented as a Reader-local menu state with grab-all, not `Mode::Chooser`
  menu style as ADR r3 asks (there is no `Mode::Chooser` yet); reusing the chooser later
  should keep behaviour.
- **Pointer aim**: `Aim::Outside` and `Aim::At` are admitted and flow through, but the runtime
  currently locates only a point and the pointer request carries no cross-node geometry, so
  the executor clicks the target centre. Telegram reply's double click on the host centre
  therefore does not guarantee outside the bubble; this needs a runtime/connector rectangle
  path (G-2/G-3).
- **Await selector**: class matching compares the stored whole-class FNV hash, so multi-class
  or combined selectors need exact class matching work; tag/role are compared directly.
- **Keys steps** are admitted with `keys` grant but always fail `NotAvailable` (no key
  injector, VA-5/KI-1); `tts`/input policy interfaces remain separate.
- **Feature gate**: ADR VA-1 mentions `[vactions] enabled`, default off and `[vactions]
  pointer`; neither setting exists in this round, so virtual actions are active whenever a
  plugin offers them (plugins are still off by default and off in safe mode via the daemon,
  so offered actions are absent in safe mode; native L1 words still exist).
- **`actions.perform` R-lane** remains the existing unsupported stub; native connector L1
  actions in the menu are web-only synthesized words, and `aria-actions`/AccessKit L1 (VA-4,
  VA-7) are not implemented.
- Telegram VA-TG1 has host-side manifest/component tests only; no live Firefox/Telegram run
  (VM-4) and no real-tree fixture test was possible in this agent round.
- Full workspace tests and workspace clippy are blocked by other agents' uncommitted changes
  noted above; final cleanup of the dedicated target was planned after this report.

## Files (primary)

- `crates/gorca-model/src/vact.rs`
- `crates/gorca-doc/src/web/{cats.rs,doc.rs}`
- `crates/gorca-plugin-host/src/{host.rs,package.rs,trust.rs}`
- `crates/gorca-plugin-host/tests/{guest/src/lib.rs,runtime.rs}`
- `crates/gorca-core/src/{vact.rs,plugin_port.rs,lib.rs,reader.rs,present/node.rs}`
- `crates/gorca-core/src/doc_actor/{fuse.rs,translate.rs,mod.rs}`
- `crates/gorca-core/src/browse/{commands.rs,present.rs,mod.rs}`
- `crates/gorca-core/src/commands/{keys.rs,handlers.rs,mouse.rs,mod.rs,pointer_req.rs,table.rs,spec.rs,profiles.rs,passkeys/tests.rs}`
- `crates/gorca-core/src/runtime.rs`
- `crates/gorca-present-ir/src/lib.rs`, `crates/gorca-present/src/compose.rs`
- `crates/gorca-config/src/{settings.rs,patch.rs,load.rs,save.rs,lib.rs,profiles/resolve.rs,profiles/tests.rs}` and presets
- `crates/gorca-daemon/src/plugins.rs`
- `crates/gorca-i18n/catalog/{en,ru}/{vactions.msg,commands.msg}`
- `plugins/telegram-web/{manifest.toml,src/lib.rs,i18n/en.msg,i18n/ru.msg}`, `plugins/pins.txt`
- `xtask/strings.allow`, `README.md`, `docs/config-reference.md`, `docs/plan/phase-3.md`,
  `docs/adr/0028-virtual-actions.md`
