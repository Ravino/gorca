# Virtual checkable control (owner challenge: "no fake checkbox")

Date: 2026-12-25
Author: architect
Status: ruling; amends ADR-0029 (r2), ADR-0028 (r5), ADR-0040 (r2); no code implemented.
Intended readers: orchestrator; implementers `rust-engineer`, `wasm-engineer`, `web-a11y-engineer`,
`test-engineer`, `reviewer`; owner for minor confirmations in §8.

## 1. Ruling

The earlier "no fake checkbox" rule rejected a checkbox that **invented a control or a state**.
The owner's request is different and is approved: a **first-party (T2) virtual checkable
control**, built by the same synthetic-node mechanism as a virtual button, that wraps a real
clickable DOM control/row and mirrors the real client selection state. It is not a fake object:

> A virtual checkable is a synthetic **leaf in the published gorca model only** (`role =
> Checkbox`), backed by a real observed host node's real action (ADR-0040 `activate` ladder) and
> its real published state (`Check` or `Select`). It owns no state, accepts no direct input, is
> never sent to a connector or the DOM, never creates or mutates page elements, and is absent
> whenever the real state or a working activation target is unavailable.

This generalizes Telegram's `.Message` selection toggle (`.message-select-control` is decorative,
no role/state, pruned from AT-SPI; the real toggle is the row's click in selection mode and the
real state is `is-selected` → `Select::On/Off`). It is **not** tied to Telegram: any first-party
site plugin may declare it for a real clickable control whose checked state is published by
facts.

Supersedes: the 2026-12-21 R&D advice "do not expose `.message-select-control` as a fake
checkbox" as applied to an **unbacked** checkbox. The ruling still forbids:
- a checkbox with invented or client-local state;
- a synthetic node sent to a connector/bridge or DOM;
- a duplicate checkbox when a native checkable control is present;
- offering a control outside selection mode/state when state is absent;
- binding to a decorative node with no real activation path.

## 2. Evidence and current state (2026-12-25)

- `plugins/telegram-web/manifest.toml:139-168`: watch 26 hides decorative
  `.message-select-control`; watch 25 exposes the real count; watch 19 toolbar (Gecko prunes the
  container). Watch 3 `Message` is the row.
- `plugins/telegram-web/src/lib.rs:223-360`: `ancestor_in_selection_mode`, `selection_state`
  publishes `Select` On/Off only in selection mode and retracts outside; `offer_selection_action`
  already offers id 3, kind `Select`, `show = Button`, `primary = true`, pointer left click on
  **host row** (not the content wrapper). It currently flips the label between
  "Выбрать сообщение"/"Снять выделение" (`vact-select`/`vact-unselect`).
- `plugins/telegram-web/src/rules.rs`: `selection_code`, `decorative_select_control`; real native
  checkable roles `{11,43,44,51,64}` are kept.
- `crates/gorca-model/src/synth.rs:264-274`: `SynthKind` has exactly `Container` and `Button`;
  `MaxSynthNodes = 256`, `MAX_VGROUPS_PER_OWNER = 64`, depth 2; `SynthState`/`Dissolve`.
- `crates/gorca-core/src/doc_actor/translate.rs:1780-1970`: synthetic buttons built per host from
  first-party `show = button` offers, one leaf after host, `buttons_by_host`, `synth_spec` sem
  entry (role/name only; no check), bounds and update path.
- `crates/gorca-core/src/vact.rs:71-90,1025+`: `vbutton_of` maps synthetic leaf → `(host,
  action)`; Enter/elements/review on synthetic runs host action; synthetic never sent to
  connector.
- `crates/gorca-plugin-host/src/host.rs:1352-1372`: T3 degrades `ShowAs::Button` to attached,
  `show_button` flag; `package.rs:1843-1848` manifest `show` parser (`attached|button`).
- `crates/gorca-daemon/src/plugins.rs:2659-2672`: manifest `[[vaction]]` → `VActionDecl`
  first-party only for `ShowAs::Button`.
- `crates/gorca-model/src/sem/states.rs`: `Check::{NotCheckable,Off,On,Mixed}` and
  `Select::{NotSelectable,Off,On}`. `gorca-present/src/compose.rs:426-476` speaks `checked` /
  `not checked` for `Class::Checkable` from `sem.check` and `selected` from `sem.select`.
- W-1 quick results (`docs/reports/2026-12-25-rust-engineer-w1-quick.md`): `DocAction::Invoke(ActionClass)`
  and AT-SPI name-index lookup landed; `Group::Check` mapping to `Val::Check` landed; Gecko
  href-less mention extents are now positive in the private probe but still have no action → L1
  bridge still needed for semantics; Telegram menu pointer still needs bridge/geometry for
  robust operation.
- `docs/adr/0028-virtual-actions.md` (virtual buttons, T2 only, `report.virtual_buttons`),
  `docs/adr/0029-synthetic-nodes.md` (exactly two kinds, SN-1..SN-7, SN-I1..I6),
  `docs/adr/0040-web-activation-event-capability.md` (`activate` step, ladder, verification).

## 3. Contract

### 3.1 A third synthetic kind: `Checkable`

Extend ADR-0029 from two kinds to three; share the existing key space, writer, bounds, placement,
lifetime and index path (no new engine, no new bounds):

```rust
// gorca-model::synth (paper)
pub enum SynthKind {
    Container { role: SynthRole },
    Button { host: DocNodeId, action: u16 },
    /// Virtual checkable control: leaf right after host, role Checkbox, state read-only from host.
    Checkable { host: DocNodeId, action: u16 },
}
// SynthState / Dissolve gain:
pub enum Dissolve { ..., StateUnavailable, NativeControlPresent }
```

Why a new kind instead of overloading `Button`: a button has no state binding and no activation
verification; reusing it would hide checkbox invariants inside generic button code and allow
"button with role checkbox" without a state source. A distinct kind makes admission, state
sync, expectation, dissolve and explain explicit while reusing `SynthKey`, `SynthInfo`,
`synth_spec`, `buttons_by_host`-style tracking and the 256-node budget.

Invariants added to ADR-0029 (SN-I7..SN-I9):
- **SN-I7** A Checkable's checked value is a read-only copy of its host's published `Check`
  or `Select` state; the synthetic node never stores an independent or optimistic state.
- **SN-I8** A Checkable is built only when a real state resolves without conflict, the host is
  not secret, and neither host nor a visible descendant is a native checkable role; otherwise
  it is withheld/dissolved.
- **SN-I9** Activation of a Checkable runs the host's offered action plan and is verified by the
  host's published state reaching the expected value; timeout is a spoken failure, never a
  local flip or a retry.

### 3.2 Declaration: `show = "checkbox"`

- WIT `show-as` gains `checkbox` (WIT 0.12, same bump as ADR-0040 `activate`); model
  `ShowAs::Checkbox`; guest SDK generated. Manifest `[[vaction]]` accepts `show = "checkbox"`
  (manifest version 4), mapping to `ShowAs::Checkbox` only for first-party (T2) actions.
- T3/T3-trusted: `show = checkbox` degrades to `Attached` (no synthetic node), exactly like
  `button`. The action stays in the actions menu with attribution.
- Allowed only when `kind ∈ {Toggle, Select}` and non-destructive. Other kinds are rejected at
  admission (manifest row dropped with a malformed-offer count; guest offer is a malformed
  effect). At most **one** Checkable per host; a host may also carry one virtual Button and
  attached actions. Plans keep the existing closed step set and permissions: W-1b
  `activate` (`intent = toggle|select`, `verify = state`) is the preferred single step; existing
  `invoke`/`pointer` plans remain valid and are verified by the core. No new grant: `offer-actions`
  plus the steps' existing grants (`act`, `pointer`, and later `web-events` for bridge dispatch).
- The action label must be stable across states (e.g. "Select message"/«Выделить сообщение»),
  not flip between "Select"/"Unselect"; checked/not-checked is carried by state, not by renaming
  the control. (The attached action menu may still show the stable label; toggling from checked
  unselects.)

### 3.3 Checked state binding (no invented state)

Derived at build and on every host publish from the host's fused `SemEntry`:

| Host `sem.check` | Host `sem.select` | Checkable state | Result |
|---|---|---|---|
| `On` / `Off` / `Mixed` | `NotSelectable` / absent | `On` / `Off` / `Mixed` | built |
| `NotCheckable` / absent | `On` / `Off` | `On` / `Off` | built |
| `On` | `Off` (or `Off` vs `On`) | conflict | withheld (`StateUnavailable`) |
| `NotCheckable` / absent | `NotSelectable` / absent | unavailable | withheld/dissolved (`StateUnavailable`) |
| any | any, host or parent secret | secret | never built / dissolved (`Secret`) |
| any | any, native checkable present | duplicate | withheld (`NativeControlPresent`) |

- Published on the synthetic node's `SemEntry`: `role = SemRole::Checkbox`, `check = derived`,
  `known(Group::Check)`, provenance `Derived`/mirrored (explain names host + plugin); name as
  §3.4. `sem_rev` bumps when name/state/host signature changes; the synthetic node re-publishes
  through the same doc ops, so presentation, quick nav (`Cat` forms/checkbox), elements list,
  object nav and `explain` need no synthetic special case (SN-5).
- **Native checkable suppression:** if the host or a visible descendant has a native checkable
  role (`Checkbox`, `MenuItemCheckbox`, `MenuItemRadio`, `Radio`, `Switch`) or the host itself
  is `Check::On/Off`, no Checkable is built; the engine's control is used. This prevents a
  duplicate/fake checkbox over a real one.
- **Telegram outside selection mode** the plugin retracts `Select` → unavailable → the Checkable
  dissolves (`StateUnavailable`); a cursor on it re-anchors to the host via `cursor_chain`.
  Entering selection mode republishes `Select` → Checkable rebuilds.

### 3.4 Accessible name

- Stable catalog label from the action (`vact-select-message`: en "Select message", ru
  «Выделить сообщение») plus the host's published name as context, bounded:
  `"{label}, {host_snippet}"` with the host name whitespace-normalized and truncated on a char
  boundary to **80 chars**; omit `", …"` when the host name is empty. The synthetic name updates
  when the host name changes (same sync step as state).
- The plugin never reads or passes message text for this; the host composes it from the host's
  already-published name (PR-0: speech output is never filtered; synthetic published names are
  not persisted as content). If the host is secret, no node exists.
- Example: "Select message, Hello there, checkbox, not checked" / «Выделить сообщение, Привет,
  флажок, не отмечено» (exact Russian role/state wording from existing catalogs).
- No new announcement kind: role word and checked/not-checked are existing `compose` fields.
  No new `report.*` key is needed. Visibility of synthetic checkables follows the existing
  `report.virtual_buttons` field (same virtual-control family); silencing it removes the stop
  from browse/quick nav/elements list but keeps the action in the actions menu and the host's
  Select state and Enter primary.

### 3.5 Activation, expectation and verification

- **Gesture:** Enter on the synthetic Checkable (browse/elements/object nav), the host's
  `vactions.primary`/actions-menu item, or plugin command `actions.perform` (same checks). No
  new binding; Space unchanged (native checkboxes keep existing browse behavior).
- **Plan execution:** identical executor (ADR-0028/0032/0040): all tier/scope/secret/signature
  checks, PA-1..PA-5 abort rules, one run at a time, VS-9 audit with mechanism/intent.
- **Expected value:** read at run start from the host state: `Off → On`, `On → Off`,
  `Mixed → On`; unavailable = `Changed` (refuse before any effect). For Telegram, `Off ↔ On`
  toggles the real row selection.
- **Verification:** after the last step, wait up to **300 ms** (constant `CHECKABLE_VERIFY_MS`;
  bounded by the step/verify deadline) for the host's published `Check`/`Select` state to equal
  the expected value. Success → `Done` (the synthetic state already reflects the mirror).
  Timeout → `Failed(Unverified)`, spoken once ("No effect", catalog `vactions.msg`, en/ru;
  failure text, not a report field); **no retry** and **no optimistic flip**. A late real state
  change is still mirrored and updates the control naturally. Any cancel/timeout/withdraw stops
  the run per PA rules.
- **Activation target:** the real host or a real observed descendant/awaited node; the bridge
  descriptor resolves the real element (`.Message` row for Telegram; `.message-select-control`
  is decorative pointer-events:none and pruned, so the plugin targets the row). Synthetic
  nodes are never targets (WA-1). W-1b executes `activate(toggle)` through L0 engine action or
  L3 pointer; W-2 adds L1 dispatch (`click` on the row through the real Teact document listener)
  and L2 exact-point pointer without any plugin change.

### 3.6 Limits, lifetime and privacy

- Counts toward existing `MAX_SYNTH_NODES = 256` (containers + buttons + checkables together);
  per-owner containers ≤ 64 unchanged; nesting depth 2 unchanged; leaf depth 0. At the bound the
  later declaration is skipped, counted, oldest kept (existing SN-6 policy).
- Placement: leaf immediately after host, shared with virtual buttons; ordering among a host's
  controls follows action id ascending (existing button order). Containers that span the host
  move its controls with it (SN-2 wording extended to "synthetic controls").
- Lifetime: withdraw, action removed, host/parent gone, scope close, source masked, secret
  appears, native control appears, state unavailable/conflict, limit → dissolve (new reasons
  above). Cursor re-anchors to host. `resync` restores Checkable entries from `SynthInfo` like
  Buttons.
- Privacy: secret/private/sensitive marks never build a Checkable and dissolve an active one;
  no state or name from secret hosts; no bridge call (ADR-0040 WA-4); no logs/labels in audit or
  explain beyond already-published names; no persistence of synthetic names into content,
  vector, graph or experience layers (SemFlags::SYNTHETIC stays set; PR-0 applies to speech).
- Truth separation: host `Select`/`Check` facts remain the only source of truth; the synthetic
  node copies them; the core never sets facts from the synthetic node. Selection toolbar count
  and batch actions remain the page's real controls/facts (existing watches 19/25; no synthetic
  toolbar or batch menu; destructive real actions keep core confirmation when offered as
  destructive vacts).

## 4. Exact changes (for implementation)

### 4.1 Model (`gorca-model`)
- `vact.rs`: `ShowAs::Checkbox` (after Button; keep `is_button`-style helpers or add
  `is_checkable`).
- `synth.rs`: `SynthKind::Checkable { host: DocNodeId, action: u16 }`; `Dissolve::StateUnavailable`,
  `Dissolve::NativeControlPresent`; doc comments "three kinds"; `MAX_SYNTH_*` unchanged; state
  binding helper `checkable_state(host_sem) -> Option<Check>` with the §3.3 truth table and
  conflict rule; constants `MAX_CHECKABLE_HOST_NAME = 80`, `CHECKABLE_VERIFY_MS = 300`.
- `sem` unchanged (existing `Check`/`Select`/`SemRole::Checkbox`); no new role/group.

### 4.2 Plugin manifest/WIT/SDK (`gorca-plugin-host`, `gorca-ext-api`, `wit/`, daemon)
- `wit/gorca-ext-0.12/vactions.wit`: `show-as` adds `checkbox`; alongside ADR-0040 `activate`
  step/`activate-intent`/`verify-spec` (one WIT 0.12 bump). Manifest version 4 accepts
  `show = "checkbox"` and `activate`; `web-events` grant string recognized at W-2b.
- `gorca-plugin-host/package.rs`: `ShowRow::Checkbox`; parse `"checkbox"`; error text updated.
- `gorca-plugin-host/host.rs`: `VActionData.show_checkbox`; `matches!(a.show, ShowAs::Checkbox)
  && !third && matches!(kind, 6 | 11)`; reject destructive/other kinds (malformed); one per host
  check at admission; T3 degrades to attached. WIT-generated types/SDK updated (WIT-11-style
  generated copy + equality tests).
- `gorca-daemon/src/plugins.rs`: manifest row → `ShowAs::Checkbox` only when `first_party`,
  kind Toggle/Select, non-destructive; otherwise `Attached`; one-per-host handled in host/core
  admission; tests for T3 degrade and row parsing.
- `gorca-core/plugin_port.rs`: carry `ShowAs`; `to_write`/offer admission; budget counts; T3
  check; no new grant.
- WIT 0.12 is the one breaking bump; W-1b can land it with `activate` and checkbox; W-2b adds
  only the bridge rung/grant. If W-1b must ship before generated SDK regeneration is complete,
  the manifest `show = checkbox` path is independent of guest-generated types, but Telegram's
  guest `selection_state` needs the guest `ShowAs::Checkbox`; bundle SDK regeneration in W-1b.

### 4.3 Node writer (`gorca-core/doc_actor/translate.rs`)
- Track `checkables: HashMap<SynthKey, CheckableEntry>` + `checkables_by_host` (or unify
  `ControlEntry { id, parent, host, action, kind: Button|Checkable, name, plugin, owner,
  tainted }`); populate from `SynthInfo.kind`/`resync`; count with buttons in
  `MAX_SYNTH_NODES`.
- Reconcile alongside `reconcile_buttons`: for `ShowAs::Checkbox` offers, compute state binding
  from the host's fused `SemEntry` (the same `sems` map the batch reads); skip when secret,
  native checkable role present in host subtree, conflict, or unavailable; dissolve with reason;
  enforce ≤1 checkable per host; name = label + bounded host name; build `synth_spec` with
  `SemRole::Checkbox` and `SemEntry.check` set (extend `synth_sem_entry`/`synth_spec` with
  optional `Check` + `known(Group::Check)`; keep `SYNTHETIC/ROLE_AUTHORED/Derived`).
- Update hook: when a host with a Checkable publishes a new fused state or name (Select/Check
  facts, class re-derive), re-sync its Checkable state/name regardless of whether vacts changed
  (bump sem_rev on change). Add to the synthetic pass so both initial and incremental publishes
  work.
- Dissolve/remove on state unavailable, conflict, native checkable appearance, secret, limit;
  host removal reuses existing control cleanup; re-anchor cursor to host.
- Keep buttons/containers behavior unchanged; tests for ordering (message menu button + select
  checkbox), moves, resync, bounds.

### 4.4 Executor and navigation (`gorca-core/vact.rs`, `browse/*`, `review/docwalk.rs`, `chooser/sources/elements.rs`)
- Generalize `vbutton_of` → `vcontrol_of` returning `(host, action, SynthControlKind)`;
  callers (`vact_activate_button`, `elements_activate`, review docwalk) run the action for both
  Button and Checkable; synthetic never sent to connector (unchanged).
- On activation of a Checkable action: capture host state + expected value; add
  `VactWait::State { expect: Check, deadline }`; after last step wait for host published state
  == expect within `CHECKABLE_VERIFY_MS`; update from doc state/events; success → Done; timeout
  → `VactError::Unverified` with spoken "No effect"; failure/cancel stops; no retry; no local
  state write.
- `explain`: synthetic Checkable says plugin/owner, host, action id, state source
  (`Check`/`Select`), rung used (once ADR-0040 `activate` is wired). Audit line unchanged plus
  `mechanism` from ADR-0040; no label/name/text.
- `report.virtual_buttons` hides Checkable stops identically to buttons; actions menu/Enter
  primary remain. No new report key; if implementation adds any wording beyond existing
  checked/not checked, it must be a report field (owner rule).

### 4.5 Presentation (`gorca-present`)
- No synthetic special case: `SemRole::Checkbox` + `sem.check` already speaks checked/not
  checked via `Class::Checkable`; `Select::On` on the host still speaks selected on the row.
  Verify both in browse, elements list, object nav, quick nav forms/checkbox, say-all rules.
  Ensure synthetic Checkbox does not duplicate form navigation incorrectly (it is a real
  Checkbox role in published view, so forms/checkbox quick nav finds it as expected).

### 4.6 Telegram plugin (`plugins/telegram-web`)
- `src/lib.rs`:
  - `offer_selection_action(selected)` becomes stable-label checkbox offer (only when
    `selection_code` is Some):
    ```rust
    Vaction {
      id: 3,
      label: msg_ref("vact-select-message"), // new key: "Select message"/«Выделить сообщение»
      kind: VACT_SELECT,
      primary: true,
      show: vtypes::ShowAs::Checkbox,
      steps: vec![vtypes::Step::Activate(ActivateStep {
        target: StepTarget::Host,
        intent: ActivateIntent::Toggle,
        verify: Some(VerifySpec::State { within_ms: 300 }),
      })],
    }
    ```
    (W-1b interim if `activate` is not yet accepted: keep pointer left click on host with
    `show = Checkbox`; core verifies state either way.)
  - Remove label flipping; `vact-unselect` no longer used for the control (keep catalog cleanup
    or leave unused key; tests updated). `selection_state` unchanged (Select On/Off only in
    mode).
  - `selection_control`: keep current hide-decorative/keep-native behavior (fixes S3 from the
    quick-batch review: role-less decorative div with no action/focus hidden; real interactive
    roles kept and named if empty); never name a decorative div as checkbox.
- `manifest.toml`:
  - `[permissions.offer-actions] kinds` already includes `select`; add `"activate"` to
    `effects` once WIT 0.12/manifest 4; keep `pointer` for interim/fallback.
  - Watches 25/26/19 stay; toolbar/buttons stay real; no synthetic toolbar/batch menu.
  - Add `vact-select-message` to en/ru catalogs ("Select message" / «Выделить сообщение»).
- Selection workflow after selection: toolbar and real buttons (`div role=button`) activate via
  ADR-0040 ladder/native actions; count live (watch 25); batch delete/forward etc. are real
  controls, destructive confirmation applies only if the plugin offers a destructive vact
  (otherwise the page's own button flow rules); exiting selection mode dissolves checkboxes.

### 4.7 ADR updates
- ADR-0029 r2: third `SynthKind::Checkable`; §2 table/rules/limits/trust/presentation/WIT/
  invariants SN-I7..SN-I9; changelog.
- ADR-0028 r5: `show-as.checkbox`; T2-only, Toggle/Select non-destructive, state naming,
  verification, `report.virtual_buttons`, manifest/WIT; changelog.
- ADR-0040 r2: WIT 0.12 carries `activate` + `show-as.checkbox` (availability note); virtual
  checkable backed by real host action/state; §2.8 selection wording; W-1b/W-2b slices; changelog.

## 5. Test requirements

1. **Model/admission (unit)**: state truth table incl. conflict and Mixed; name composition
   (empty, long, whitespace, update); `show=checkbox` accepted only for T2 + Toggle/Select +
   non-destructive; one per host; bound 256 shared with containers/buttons; T3 degrades; WIT
   round-trip + generated equality; manifest parse/error.
2. **Writer**: built right after host; checked On/Off/Mixed from host `Check` and `Select`;
   updates on Select fact change/name change; dissolves on retract, conflict, secret, native
   checkable, action withdraw, host move/removal, scope close, limit; `resync` restores;
   container spans host and control together; ordering with virtual button; cursor re-anchor.
3. **Executor**: Enter on synthetic Checkable and host primary run host action; expected Off→On,
   On→Off, Mixed→On; verified success; unverified timeout speaks "No effect", no retry, no
   optimistic state; late state change updates control; abort rules PA-1..PA-4; unavailable state
   → Changed; secret → refuse; synthetic never sent to connector/bridge; `report.virtual_buttons`
   off hides stop but action remains; explain/audit fields.
4. **Presentation**: browse "Select message, <host>, checkbox, not checked/checked", list item
   selected state on host, elements list/object nav/quick nav forms-checkbox, live update after
   toggle; no duplicate state words; Russian forms.
5. **Plugin**: selection only in mode; stable label; target host row; decorative control hidden;
   native checkbox kept and virtual suppressed; toolbar/count watches; catalog keys.
6. **Private-session fixtures** (sanitized `tests/web/telegram`, no owner data): enter selection
   mode from real menu; synthetic checkboxes appear; toggle via Enter flips `.is-selected`,
   Select fact, toolbar count; multi-select and batch button; exit mode dissolves; W-1b
   pointer/engine rung and W-2 bridge dispatch both verified; handler that does nothing → "No
   effect" and unchecked; secret/private doc → no control and no bridge call; no DOM creation by
   gorca; no fake state.
7. **Regression**: virtual buttons/containers unchanged; existing Telegram menu/quote/toolbar
   tests; 256 bound; flag off identical; reviewer round.

## 6. Risks and mitigation

- **Duplicate state speech** (host row selected + checkbox checked): both are truthful; expected
  when navigating both stops. If noisy, the host row remains a list item; do not hide its state.
- **Name length/update churn**: bounded 80-char snippet; state/name sync only for bound hosts;
  no per-event full-document work.
- **Slow page**: 300 ms verify timeout could say "No effect" while a slow handler later
  changes state; no retry; real state eventually mirrors; tune constant only with measurements.
- **Synthetic checkbox over a real control**: suppression check covers host and visible
  descendants; a hidden native control inside the host? Only visible descendants count; if a
  hidden one appears, control dissolves.
- **Bridge not installed**: Checkable still works via engine action/pointer where the row has
  usable geometry/handler (Telegram row works with pointer L3; mentions/menu still benefit from
  W-2). If no rung can activate, control remains but activation fails with spoken reason; state
  never fabricated.

## 7. Handoff order

1. **W-1b (now, no bridge):** model ShowAs::Checkbox + SynthKind::Checkable + writer/executor/
   presentation + plugin/WIT 0.12 `activate`+checkbox admission + Telegram `offer_selection_action`
   migration + tests. Owner-visible: selection checkboxes in Telegram work through real row
   click, checked state from Select, verified.
2. **W-2b:** bridge rung under the same `activate` step and `show=checkbox`; no plugin change;
   add private-session bridge matrix.
3. **Reviewer:** verify SN-I7..SN-I9, no optimistic state, no connector/DOM fake node, privacy
   canaries, T3 degrade, bounds.

## 8. Minor confirmations (not blocking)

- Default host-context name ("Select message, <host>") chosen per owner request; if the owner
  prefers label-only, make `MAX_CHECKABLE_HOST_NAME = 0`/drop snippet.
- `Mixed → On` on activation (no Telegram case; standard checkbox cycle).
- Space in browse on a virtual Checkable remains unbound (Enter toggles, as for virtual
  buttons/native browse activation); note if native checkbox Space parity is wanted later.
- Russian wording uses existing catalog terms for checkbox/checked/not checked; plugin catalog
  supplies only the action label.
