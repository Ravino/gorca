# Block 0.2.0: remaining ADR-0028 virtual-action items

Date: 2026-12-21. Agent: rust-engineer. Scope: `gorca-core` vact/browse actions, connector API/AT-SPI locator geometry,
plugin bridge pointer aims, tests. No live session was used; no commits were made.

## Landed

### Virtual buttons as real browse/elements/object-navigation stops

- `VactAvail` (`crates/gorca-core/src/vact.rs:43`) carries `enabled`, `pointer`, `keys`, `buttons`; the `[vactions] enabled`
  gate and `report.virtual_buttons` decide whether a synthetic button is visible.
- Synthetic virtual buttons are skipped by browse line description and line navigation when hidden
  (`crates/gorca-core/src/browse/present.rs`), by browse/quick-nav/activation targets
  (`crates/gorca-core/src/browse/commands.rs`), and by the elements chooser source/count/filter unless
  `include_virtual` is set (`crates/gorca-core/src/chooser/sources/elements.rs`). Review object navigation reports hidden
  virtual buttons unavailable (`crates/gorca-core/src/review/docwalk.rs`).
- Enter on a visible virtual button runs its host offer through `vact_activate_button`
  (`crates/gorca-core/src/vact.rs:952`); destructive actions still require the spoken confirmation. Synthetic buttons are
  never sent to the connector. `action_origin` is recorded for browse click, elements click, review activate and doc-item
  click (`crates/gorca-core/src/browse/elements.rs`, `crates/gorca-core/src/commands/mouse.rs`,
  `crates/gorca-core/src/review/commands.rs`).

### L3 `ActionOrigin`, popup follow and return

- New types `ActionOrigin` and `ActionPopup` and constants `ORIGIN_POPUP_WINDOW = 1 s`, `ORIGIN_TTL = 60 s`
  (`crates/gorca-core/src/browse/mod.rs:791-830`, state at `:901`).
- `web_record_action_origin[_here]` snapshots the document, node, offset, item anchor, ancestor chain, mode, time and
  pre-action node IDs (`crates/gorca-core/src/browse/commands.rs:1713`, `:1724`).
- `web_origin_changed` (`:1773`) follows a new top-level subtree appearing within 1 s after an action when it is a
  menu/menubar/listbox/dialog/alertdialog (or contains focusable menu items), moves the browse cursor to its first item,
  speaks the lead name/role and re-arms scrolling. `popup_open` stays true while focus/cursor is inside the followed
  popup, so Escape goes to the page first.
- `web_origin_return` (`:1894`) returns by item anchor, surviving origin node, ancestor-chain reanchor, then offset;
  restores the stored mode and mode cursor, clears the selection/tab fallback, speaks the restored line and marks the
  origin returned/closed. A meaningful focused node in the popup or after it keeps the focus instead. User cursor moves
  clear the origin; a new action replaces it; `DocGone` clears it; a 60 s timer expires an unused origin.
- Popups outside the 1 s window or after an own cursor move are not followed.

### Pointer geometry (`Aim::At` / `Aim::Outside`)

- Connector API: `LocateAim::{Centre, At{x,y}, Outside{node}}` in `BackendOp::Locate`
  (`crates/gorca-connector-api/src/backend.rs:78`, `:103`).
- Core: `PointerAim` in `crates/gorca-core/src/commands/pointer_req.rs:59`; the vact executor resolves plan aims into
  pointer requests (`crates/gorca-core/src/vact.rs:1588`) and the runtime passes the aim through initial locate, scroll
  and fallback locate (`crates/gorca-core/src/runtime.rs`).
- AT-SPI connector: visible-rectangle clipping, fractional `At` points, `Outside` strip selection over the widest
  uncovered visible part of the target and hit-test acceptance for aimed points
  (`crates/gorca-connector-atspi/src/fetch/locate.rs`); `hit_test_ok` is kept flat with a clippy allow.
- Plugin admission (`crates/gorca-core/src/plugin_port.rs:1240`): `At`/`Outside` aims are admitted for allowed tiers;
  T3 pointer and non-Click `Invoke` remain refused; `Outside(SubMatch)` resolves with the owner selector.
- The Telegram manifest fixture resolves the Reply row's `aim=outside` against `message-content-wrapper`
  (`crates/gorca-daemon/tests/plugin_runtime.rs:1189`).

### Class-token await matching

- `SrcBasis` carries the source class string (`crates/gorca-doc/src/web/cats.rs`), filled by fused flags
  (`crates/gorca-core/src/doc_actor/flags_sem.rs`, consumed in `crates/gorca-core/src/present/position.rs`).
- `await` selectors compare a whole class token, not a substring (`crates/gorca-core/src/vact.rs:1652`).

## Tests and verification

- `cargo test -p gorca-core --lib`: 1682 passed, 0 failed, 10 ignored (74.02 s), including all 20
  `browse::tests::vaction_tests` (4 virtual-button/gate tests, class-token test, 2 pointer-aim tests, 3 L3 popup/origin
  tests, plus earlier selector/trust/confirmation tests).
- `cargo test -p gorca-connector-atspi`: unit 228 passed / 3 ignored; `harness_focus` 4 passed; `path_table_rss` 1 passed
  (0 failed overall).
- `cargo test -p gorca-model -p gorca-present -p gorca-plugin-host`: 317 passed, 0 failed, 2 ignored.
- Telegram manifest fixture: `cargo test -p gorca-daemon --test plugin_runtime
  the_telegram_manifest_resolves_the_reply_aim_outside_the_message_bubble` passed (1 passed).
- `cargo fmt --all -- --check`: pass.
- `cargo run -p xtask -- deps`: ok (48 workspace crates, 330 packages), environment/entry/host-feature/secret rules ok.
- `cargo run -p xtask -- strings`: ok (1228 literals, 253 allowed).
- `cargo run -p xtask -- legacy`: ok (no legacy API).
- `cargo run -p xtask -- build-ext`: ok; installed `ext-gnome-shell.wasm` and `ext-vte.wasm` under the dedicated target.
- `cargo clippy -p gorca-connector-atspi --all-targets -- -D warnings`: pass.
- `cargo clippy -p gorca-core --lib -- -D warnings`: pass.
- Workspace `cargo clippy --workspace --all-targets -- -D warnings`: fails only on a concurrent file outside this task,
  `crates/gorca-core/src/doc_actor/tests.rs:1293` (`wildcard_enum_match_arm`, `_ => {}` in the X-10 test added by the
  browser agent). No lint errors remain in this task's files.

## Remaining ADR-0028 items (not implemented here)

- **Keys injection**: no helper v3 keyboard capability is wired. `VactAvail.keys` is always false
  (`crates/gorca-core/src/vact.rs:387`) and the injector is `UnavailableInjector`
  (`crates/gorca-input-inject/src/lib.rs:85`), so the `Keys` step stays unavailable.
- **L4 actions menu port**: the existing `VactMenu` is a core-owned grab-all menu
  (`crates/gorca-core/src/vact.rs:124`, `:576`); it was not moved onto the `Mode::Chooser` engine in menu style.
- **Native connector L1 / `aria-actions` / AccessKit custom actions**: only Click is synthesized for clickable/link
  nodes; the connector has no `aria-actions` or custom-action bridge, and named connector L1 actions are still limited
  to the review paths.
- **`actions.perform` (R lane)**: remains an unsupported counted stub in `gorca-plugin-host`
  (`crates/gorca-plugin-host/src/host.rs:974` and friends).
- **Live Telegram scenario**: not run (no live session allowed by the brief); the manifest resolution is covered by the
  private fixture above.

## Risks / open questions

- `web_record_action_origin` snapshots all attached node IDs per action (`Arc<[DocNodeId]>`). This is needed to tell a
  newly created popup subtree from pre-existing content; it is unmeasured on very large documents. The HashSet lookup is
  built only when scanning for a popup inside the 1 s window.
- Popup recognition is generic (menu/menubar/listbox/dialog/alertdialog or focusable items); a page popup with an
  unclassified role and no focusable items will not be followed.
- `At`/`Outside` geometry is tested against the connector locator and the Telegram manifest fixture, not a live browser
  or Telegram session.
