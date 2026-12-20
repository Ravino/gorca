# ADR-0032: Add-on input policy (browse on item focus, pass-through keys), the hover command, and the WIT 0.11 bump

Status: **Accepted** (r3, 2026-10-27: persistent per-site / per-app user input profiles on `gorca+Shift+F2`, §3.1,
slice IP-3, owner decision; r2, 2026-10-27: owner answers QW-5..QW-14, §15; QW-13 changed to "no artificial caps",
§4.1; r1 Proposed 2026-10-27). Owner: architect.
Implementation status (2026-12-21): IP-1 and IP-2 landed (manifest v3, `NodePolicy`, `PassIndex`,
active pass) and IP-3 is implemented in unit/storage form (`[[input.profile]]`, `gorca input
list|reset`, `report.input_profile`); WIT 0.11 is live at `wit/gorca-ext-0.11/` (the `extent`,
`vactions`, `structure` and `input` interfaces). Open: private-session e2e gates G-P3..G-P5 and
G-P8, the hover command and key injection; the `keys`/`hover` steps are declared and fail closed
until an injector exists (`docs/reports/2026-12-20-wasm-engineer-vactions-review-fixes.md`).
Amends: ADR-0028 r3 → r4 (a `hover` step, plans without a step or time cap, the `keys` step's rules and backend,
third-party `keys` and `hover`; §4 here, pointer text in ADR-0028 §9), ADR-0026 r8 (§2.7 grants `input-policy` and the
`keys` chord list; the WIT part of slice M18a-4w is carried by slice WIT-11, §6/§10 here), ADR-0031 r2 (§2.5 rows for
input policy, `keys`, `hover`; manifest-version 3, §5), ADR-0005 (the browse grab set loses add-on pass chords;
command `input.profile_toggle`; a `hatch` flag on core commands), ADR-0016 (r3: the `[[input.profile]]` array in L5
`gorca.toml`, written at once as an exception to PE-5; `FocusCause::Pinned` above `browse.mode_default`), ADR-0025 (`AtAct::Hover`, hover follow, §7).
Builds on: ADR-0001 (actors, R3, K-1 "prefer changing the grab set over re-injection"), ADR-0003 (web mirror),
ADR-0016 / ADR-0028 §2.2.1 (report fields), ADR-0024 (facts, tiers, AC-1), ADR-0029, ADR-0030.
WIT: the exact 0.11 package, `wit/drafts/gorca-ext-0.11/` (parsed with `wit-parser` 0.261.0:
`ok gorca:ext@0.11.0 interfaces=19 worlds=2`, `app-module` imports 13 / exports 4, `site` 13 / 5). It supersedes the
three partial drafts `wit/drafts/gorca-ext-0.11-{warmup,vactions,synth}/`.

Why one ADR for three topics: items 1 and 2 share one model object (a per-container input policy), item 4 shares the
pointer path with ADR-0028's steps, and all five needs land in the one breaking WIT bump the owner asked for. The
virtual-action changes stay ADR-0028's (r4 pointer there); this ADR holds their rationale.

## 1. Context

**Why now.** A real third-party site plugin for a single-page chat application (React, Mattermost-like; local,
user-trusted, ADR-0031) is blocked by missing vocabulary. The application has its own keyboard model (Up/Down between
posts, Ctrl+\`, Alt+Up/Down, Alt+Shift+Up/Down, Ctrl+K, Ctrl+Shift+L), hover-only post toolbars, and post actions
behind a "more" menu. Nothing below names a site or an application.

**What exists today** (verified in the tree on 2026-10-27):

- *Focus mode on focus.* `forms::passes_through` (`crates/gorca-core/src/browse/forms.rs:49`) implements NVDA's D-1:
  a focus event on a focusable or selectable `ListItem`/`Option`, a focusable cell or row, a radio, tab or menu item
  enters focus mode `Auto`; a focusable list, listbox or tree container too (`:172`). The owner kept this as the
  global default (decisions 2026-10-27) and asked for a per-site opt-out. The transition is the pure function in
  `browse/mod.rs:276` (`WebEv::FocusIn { passes, application }`): `Manual` and `Application` focus mode ignore
  `passes`; everything else goes to `Focus{Auto}` when `passes`, else to browse with the cursor on the node.
- *Keys.* gorca captures keys only by Mutter grabs (`SetKeyGrabs`, exact modifier mask, applied asynchronously with
  no acknowledgement). Unbound chords are never grabbed, so in browse mode Ctrl+K, Ctrl+\`, Ctrl+Shift+L and
  Alt+Shift+Up/Down already reach the page. Up/Down (`browse.cursor_*_line`) are bound in every preset's
  `[keymap.browse]`; Alt+Up/Down (`browse.cursor_*_sentence`) in the two NVDA presets
  (`crates/gorca-config/presets/nvda-desktop.toml:185-186`, `nvda-laptop.toml:184-185`). The Reader already removes
  chords from the browse grab set at run time: single letters (`browse.single_letter_toggle`) and Tab per direction
  (D-2), with the comment "a grabbed key cannot be given back" (`browse/commands.rs:891-925`). Re-injection is not
  available (stub injector, `crates/gorca-input-inject/src/lib.rs:1-20`) and ADR-0001 K-1 prefers grab changes.
- *Hover.* `mouse.route_to_review` (`commands/mouse.rs:299`, NVDA's "move mouse to navigator object") already moves
  the pointer to the browse cursor's node through the ADR-0025 helper (`AtAct::Move`, `IfCovered::Proceed`) and says
  "mouse moved". Nothing tells the user what the hover revealed, and a pointer already at the point produces no event.
- *Virtual actions* (ADR-0028, Accepted r3): third parties get menu-only actions, `act` with consent, **never pointer,
  keys or Enter** (VA-5; ADR-0031 §2.5, I-L7). The chat plugin's "Reply" (hover the post, open "more", choose Reply)
  is therefore impossible for it today; the step set also lacks a hover and caps plans at 4 steps.
- *Injected keys come back.* Mutter runs every key event, from any device, through the a11y manager before the
  application (`refs/mutter/src/core/events.c:150-166`, `backends/meta-a11y-manager.c:618-650`), so a key gorca
  injects is seen by gorca's monitor and swallowed if gorca grabs it.

### 1.1 Prior art and its failures

| System | Mechanism | Lesson |
|---|---|---|
| NVDA | `shouldPassThrough(obj, reason)` with `SWITCH_TO_PASS_THROUGH_ON_FOCUS_ROLES` (list item, radio, tab, menu items) (`refs/nvda/source/browseMode.py:346-436`); a hard-coded exception for "Slack message lists" (#13221, `:403-411`); add-ons override `shouldPassThrough` in code | the focus rule is right as a default and wrong for some apps; the fix belongs in per-app data, not in core special cases |
| NVDA | keys without a browse script pass through; scripts can `gesture.send()` a key back (`browseMode.py:2172-2178`); `getAlternativeScript` releases single letters (`:446-462`) | re-sending needs a global input hook; on Wayland a grabbed key cannot be given back, so the decision must be made **before** the key arrives: in the grab set |
| NVDA app modules | `__gestures` maps keys to scripts that call `gesture.send()` | imperative per-key code with full input power; we keep it declarative and reviewable |
| Orca 48 | `use_focus_mode` (`refs/orca/src/orca/document_presenter.py:1193-1253`): widget by state/role/ancestry, `_force_browse_mode_for_web_app_descendant` (`:1132`), and "the user last changed the mode in this document" (`:244`) | a per-document memory of the user's choice is a second, implicit policy; ours stays explicit: the user's toggle (sticky) always wins |
| ARIA | `role=application` regions take all keys | already `FocusCause::Application`; too coarse for "only Up/Down" |

## 2. Decision 1: item focus policy (browse on focus)

### 2.1 Model

An **input policy** is a per-node side-table entry of the fused model, like `VActs` and `ExtCats` (ADR-0028 §2.1,
ADR-0022 §2.9): written only by the node's writer inside `FUSE` (SM-8), owned by a source slot, admitted under the
call's revision token, and gone with its source (withdraw, node removed, epoch bump, mask, backoff, disable, reload,
scope close, TTL of `inferred`). It is **not** a `Group` and not a `SemFlags` bit (§2.3).

```rust
// gorca-model (paper only)
pub enum ItemFocus { Inherit, Browse, Core }
pub struct PassRef { pub owner: SlotId, pub set: NonZeroU8 }       // manifest [[pass-keys]] id
pub struct InputPolicy { pub owner: SlotId, pub items: ItemFocus, pub pass: Option<PassRef> }
pub struct InputPolicies(SmallVec<[InputPolicy; 1]>);               // per node, <= 4 owners
// Published, resolved per node (owner precedence of IF-4/PK-8 applied), 4 bytes:
pub struct NodePolicy { pub items: ItemFocus, pub pass: Option<PassRef> }
```

The document actor publishes `NodePolicy` in `gorca_doc::web::NodeData` (beside `sem` and `basis`) and keeps a
per-document count of nodes that carry one. A document with count 0 costs the Reader one integer test per decision.

### 2.2 Semantics and precedence (normative)

- **IF-1 Overridable decisions only.** A policy can change `passes` from true to false only when the focus event's
  node `N`, by its **source-reported role** (`SrcBasis::native`, decisions 2026-10-26), is a collection item
  (`ListItem`, `Option`, `TreeItem`, `Row`, `Cell`, `GridCell`, `RowHeader`, `ColumnHeader`) or a focusable
  collection (`List`, `Listbox`, `Tree`, `TreeGrid`, `Grid`), and `N` is not editable. Nothing else is overridable.
- **IF-2 Never affected.** Editable nodes, `TextBox`, `Combobox`, `Slider`, `SpinButton`, `Tab`, `Radio`, every menu
  item role, `Application` regions, and `Reason::Activate` (Enter/Space in browse mode, ADR-0028 VA-P1). The L3 menu
  entry of ADR-0028 §2.0.2 relies on menu items entering focus mode and keeps it.
- **IF-3 Nearest declaration wins.** Walk from `N` up to its document's root (never across a nested document; a
  frame's document is its own scope, ADR-0031 SC-3) and take the first node whose `NodePolicy.items != Inherit`.
  `Browse` → `passes = false`; `Core` → today's rule. None found → today's rule.
- **IF-4 Several owners on one node.** First-party before third-party; within a tier `Core` beats `Browse` (the
  conservative answer when two add-ons disagree); then plugin id order.
- **IF-5 The user's switch.** Setting `browse.addon_input = on | off` (Focus scope: global, profile, app, site;
  default `on`). `off` ignores every add-on input policy (items and pass keys).
- **IF-6 The user's mode wins.** `Manual` and `Application` focus mode are untouched (the existing table rows). From
  `Focus{Auto}`, focus moving onto an opted-out item returns to browse (the existing `passes = false` row). The
  user's toggle (`gorca+Space`) always enters focus mode on any node.
- **IF-7 No new speech.** An opted-out focus is presented exactly as browse mode presents a focus today (cursor on
  the node). No report field is needed.
- **IF-8 Tiers.** Every tier may declare item focus (it only removes an automatic switch). Third parties never in a
  system scope (ADR-0031 SY-1); a declaration on or inside a secret node or a foreign frame is rejected (AC-1, SC-3).

### 2.3 Why not `SemFlags` bit 22 (the earlier survey's proposal)

1. `flags` is a whole-value register: a plugin fact replaces the observed flags (`FOCUSABLE`, `EDITABLE`, `SECRET`
   rules in `gorca-fuse/src/strata.rs:1139`, `register.rs:191`); a single-bit patch needs a new bit-merge write mode
   in admission and conflict rules (ADR-0024), and an untrusted (S4) flags fact would never apply because S0 always
   has flags.
2. `Semantics` says what a node *is* for every consumer (presentation, caches, the x32 entry); "stay in browse mode"
   is reader policy about keys, like `ExtCats` and `VActs`, which already live beside the entry.
3. A bit cannot carry item 2's chord set, so a second mechanism would be needed anyway.
The side table keeps everything the bit would give: fact lifetime, tier, provenance in `explain`, data rows.

## 3. Decision 2: plugin-declared pass-through keys

A plugin declares **pass sets** (chord lists) as manifest data and attaches a set to a container (WIT or data row)
or to the whole page (data row only). While the set is active gorca does not grab those chords, so they reach the
application natively. Nothing is re-injected (ADR-0001 K-1) and the plugin never sees a key.

- **PK-1 Declared and reviewed.** `[[pass-keys]] id = 1..=8, chords = [...]` (1..=16 chords, ADR-0005 chord syntax,
  e.g. `"alt+shift+up"`). `gorca plugin info/trust` prints every set and where it applies; a changed set is in the
  re-trust diff.
- **PK-2 Never passable** (dropped when the set is compiled against the effective keymap, recompiled on every
  keymap, preset or profile change; each drop is a load diagnostic spoken once in input help): (a) any chord with
  the gorca modifier; (b) a bare modifier; (c) Tab and Shift+Tab; (d) any chord bound in `[keymap.global]`;
  (e) the chords of `browse.activate` (Enter, keypad Enter, Space: the Enter path stays the core's); (f) the chords
  of every command flagged `hatch` (ADR-0005 amendment): `browse.toggle`, `input.pass_next_key`,
  `input.learn_mode_toggle`, `input.sleep_toggle`, `speech.stop`, `vactions.menu`, `input.profile_toggle`, whatever
  chord the user binds them to.
- **PK-3 Only grabbed chords matter.** Removing a chord the browse grab set does not contain is a no-op (valid, so a
  plugin can list Ctrl+K for documentation and review).
- **PK-4 Unmodified keys only inside collections.** Chords without Ctrl or Alt (arrows, Home/End, Page keys,
  letters, digits) are honoured only on a container whose fused role is `List`, `Listbox`, `Feed`, `Log`, `Grid`,
  `TreeGrid`, `Tree`, `Table` or `Toolbar` and that is not the document root. Page-wide sets (`on = "page"`) and
  other containers pass only chords with Ctrl or Alt, and F1..F24. The user can always read the page.
- **PK-5 Activation predicate.** A set is active iff: the base mode is browse (`Mode::Browse`, `WebMode::Browse` for
  document `D`); focus `F` is a non-editable, non-secret node of `D`; the browse cursor `X` is in `D`; the nearest
  ancestor-or-self of `F` with a pass declaration is container `C` (the root for a page set); `X` is in `C`'s subtree;
  `browse.addon_input = on` and the session toggle is on; the owner's slot is active; for a third party, the scope is
  `Ordinary` (ADR-0031 SY-1). Focus **and** cursor: the app acts on its focus, and moving the cursor out with quick
  navigation gives the keys back at once.
- **PK-6 Mechanism.** `current_grabs()` subtracts the active set's chords exactly as it subtracts letters and Tab.
  The Reader keeps `ActivePass { doc, container, owner, set }` and publishes a new `GrabSet` only when it changes
  (at most one per input or focus event).
- **PK-7 Race.** A key of the active set that meets the old grab set (Mutter had not applied the new
  one) is either run by its browse binding, as without the plugin, when the lane already saw the new
  set committed (`pass_race`), or, while the new set is still in flight, `Ambiguous`: nothing runs, the
  reader says "press again" and the key is lost (`pass_lost`). Each is counted once. The new grab set
  leaves before the utterance of the message that activated it. Keys are never re-injected.
- **PK-8 Nesting and owners.** The nearest container with a pass declaration wins; sets never merge across
  containers or owners. On one node: first-party first, then plugin id order.
- **PK-9 Always a way out.** Every gorca-modifier chord, Tab/Shift+Tab, `gorca+Space`, `input.pass_next_key`, the
  actions menu and `input.profile_toggle` stay gorca's in every state. `input.profile_toggle` (`gorca+Shift+F2` in
  all four presets; r3: a **persistent** per-site / per-app user input profile, §3.1, replacing r2's session toggle
  `input.addon_keys_toggle`) turns the add-on's pass sets off or on for this site or app and says so. Learn mode
  grabs everything and describes a passed chord as "passed to the page by <add-on name>".
  Review mode, focus mode and pass-next-key are unaffected (nothing to subtract).
- **PK-10 No feedback, no content.** The plugin learns nothing (no key, no timing). Logs carry counts only.
- **PK-11 Limits.** At most 8 sets per plugin, 16 chords per set, 64 pass declarations per scope and plugin. Every
  tier may declare pass sets (releasing a key is not input power, ADR-0031 I-L7 unchanged); third parties never in
  system scopes.

Announcement: when the active set changes, `report.addon_keys` (§9): `cue` (default) plays the `addon-keys-on` /
`addon-keys-off` earcon, `word` says "page keys" / "reader keys", `off` is silent. Silencing never changes the keys.

### 3.1 User input profiles (r3, owner decision 2026-10-27; slice IP-3)

`gorca+Shift+F2` (`input.profile_toggle`) is a **persistent per-site / per-app input profile** that works with or
without an add-on. Use cases: a site whose add-on passes keys the user does not want; a web terminal, a game or any
application with its own complete keyboard model and no add-on.

- **UP-1 Profile key.** Exactly one key per focus:
  - **Site**: focus is in a web document whose URL is known → the document's **origin** (scheme, host, port),
    normalised as ADR-0031 SC-1 (host lower-cased, IDN as punycode, default port elided), exact host, no wildcard,
    path ignored. Browser-independent: a site pinned in one browser is pinned in every browser.
  - **App**: otherwise → the application identity from the identity helper (ADR-0031 §2.11.1: `Exe` file name,
    `snap:<name>`, `flatpak:<id>`, desktop attestation). An application without verified identity (a game under
    `$HOME`, an AppImage) gets the key `name:<AT-SPI application name>` and is listed as unverified. This is
    acceptable here (unlike plugin activation): a profile changes only which keys gorca grabs while that
    application has the focus, and a focused application receives typed keys in focus mode anyway; a spoofer
    gains nothing it does not already have.
  - A document of an application with an App profile and no Site profile uses the App profile (Electron-style
    applications whose UI is a document). The confirmation names this ("pinned for <app>, all its pages").
- **UP-2 Values.** One entry per key, `mode`:
  - `pin-focus`: **pinned focus mode**. Documents enter `WebMode::Focus { cause: FocusCause::Pinned }` at focus,
    no automatic mode change ever happens there (IF rules, D-1, Escape grab and `browse.mode_default` are
    ignored), and in every mode the grab set is reduced to exactly: the gorca modifiers, the chords that include
    the gorca modifier, and the chords of `hatch` commands (PK-2(f): `browse.toggle`, `input.pass_next_key`,
    `input.learn_mode_toggle`, `input.sleep_toggle`, `speech.stop`, `vactions.menu`, `input.profile_toggle`) even
    if the user rebound them to non-gorca chords. Everything else, including bare keypad review keys of the
    desktop presets, arrows, letters, Tab, Escape and Enter, reaches the application.
  - `addon-keys-off`: every add-on pass set in this scope is inactive (PK-5 gains "no `addon-keys-off` profile");
    item-focus policy (§2) is unaffected.
  - No entry: defaults.
- **UP-3 The toggle.** In the focused scope's key: an existing entry (either mode) is removed ("Input profile
  removed for <name>"). Otherwise, if any add-on declares a pass set in this scope (active or not), the entry
  `addon-keys-off` is created ("Add-on keys off for <name>"); else `pin-focus` ("Focus mode pinned for <name>").
  `<name>` is the host for a site, the application's display name for an app. The entry is written at once
  (UP-6); there is no separate save step for this key. No focus, a gorca UI (actions menu, chooser, learn mode),
  a secret focus or the gorca process (SS-4) → "Not available here", nothing written.
- **UP-4 Precedence**, highest first:
  1. gorca's own modal UI (actions menu, chooser, learn mode, pass-next-key) sets its own grabs, as today;
  2. the user's **session override**: `gorca+Space` in a pinned scope suspends the pin for that scope until
     `gorca+Space` again or the daemon restarts ("Pin suspended"; the document gets browse mode, sticky; an
     application gets its normal grab set). The suspension is reader state, never written;
  3. the **user input profile**: Site before App;
  4. the **add-on policy** (§2 item focus, §3 pass sets), gated by `browse.addon_input`;
  5. ADR-0016 settings (`browse.enabled`, `browse.mode_default`, `browse.auto_focus_mode`, per profile layers) and
     the global defaults.
- **UP-5 Never stuck.** In a pinned scope every gorca-modifier chord is grabbed (Mutter grabs every key while a
  grabbed gorca modifier is held, so `gorca+X` always reaches gorca), plus the `hatch` chords. The mode toggle
  suspends the pin (UP-4 step 2), `input.profile_toggle` removes it, `input.pass_next_key` and sleep work, and
  focus leaving the scope ends it. A pin cannot be created where it would take gorca's own keys (UP-3).
- **UP-6 Storage: the user's `gorca.toml`** (L5, ADR-0016), a dedicated array the user can read and edit:

  ```toml
  [[input.profile]]
  site = "https://term.example.org"   # origin, exact; or:
  # app = "firefox-esr" | "snap:<name>" | "flatpak:<id>" | "name:<application name>"
  mode = "pin-focus"                  # "pin-focus" | "addon-keys-off"
  ```

  Exactly one of `site` / `app` per entry; duplicates keep the last and are a load diagnostic; values are escaped
  literals (ADR-0016 PE-6), never globs. The daemon's config task writes the entry at once with `toml_edit`
  (comments kept), atomic rename and the content-hash check of ADR-0016 PE-5; only `[[input.profile]]` is touched,
  so other unsaved deltas are neither written nor lost (this key is an owner-approved exception to PE-5's explicit
  save). A hand edit is picked up by the existing reload (HR-4). Lookup: an interned `HashMap<ProfileKey, Mode>`
  in the published settings snapshot, one lookup per focus change.
- **UP-7 Listing and reset.** CLI (the user's terminal, outside the sandbox, the same writer and lock):
  `gorca input list` (every entry: key, mode, verified or not) and `gorca input reset <key> | --all`. Spoken:
  `settings.explain_current` (ADR-0016 PE-4) names the active input profile and its origin; the toggle is the
  per-scope reset. No default chord for reset-all (destructive, CLI only).
- **UP-8 Announcement.** Entering a scope with a `pin-focus` profile (focus moves into it, or at start) plays one
  cue per entry under the new report field `report.input_profile` = `cue` (default, earcon `input-pinned`) |
  `word` ("pinned") | `off`. `addon-keys-off` scopes are silent (no pass set becomes active, so `report.addon_keys`
  does not fire). The toggle's own confirmations are command feedback, not report fields.
- **UP-9 Privacy.** Hosts and application names are stored only in the user's own `gorca.toml`. They never reach
  a log, a diagnostic bundle or telemetry: logs carry the entry index, the key kind (site/app/unverified) and the
  mode (ADR-0031 LG-1/LG-2). `explain` and the CLI may show them (user surfaces).

**IP-2 must be profile-ready** (instruction to the slice in progress): the pass-set suspension state is kept as
`HashMap<ProfileKey, InputMode>` resolved per focus (not a global session bool), the toggle command is the single
entry point that IP-3 extends, and `ActivePass` resolution consults that map first; IP-3 then adds persistence,
`pin-focus` and the rename to `input.profile_toggle`.

## 4. Decision 3: virtual actions, minimal set for third parties (ADR-0028 r4)

What the host executes on the plugin's behalf is ADR-0028's closed step set plus `hover`: **focus**, **invoke**
(a named connector action, DoAction, on the host, a descendant or the awaited node), **hover**, **keys**,
**scroll-into-view**, **cursor**, **await-node**, and (first-party only) **pointer** clicks. Plans stay data; no
plugin code runs at the gesture (VA-2).

### 4.1 Plan length and abort rules (owner QW-13: no artificial caps)

There is **no step-count limit and no whole-plan time cap** (ADR-0028 r3's "≤ 4 steps" and "plan ≤ 2 s" are
deleted). The common hover-only toolbar flow, `hover(host)` → `await-node(more)` → `invoke(awaited)` →
`await-node(menu item)` → `invoke(awaited)`, needs five steps; another app may need more. Safety comes from the
rules below, enforced by the executor (`RunState`, ADR-0028 §2.3), not from a count:

- **PA-1 Per-step deadline.** Every step has its own deadline: `invoke`, `focus`, `scroll-into-view`, `hover`,
  `pointer` and `keys` 150 ms each (ADR-0025 call deadline; plus the one bounded scroll-and-relocate of an off-screen
  pointer target); `await-node` its declared `within-ms` (50..=1500); `cursor` is local. A step that misses its
  deadline **aborts the plan** (`Failed(Timeout)`, "Not available"); no retry.
- **PA-2 Any user key aborts.** Any key event from the user (not an injected key of this plan, KS-7) cancels the
  run before its next step (`Cancelled(AnyKey)`), as VA-8.
- **PA-3 Leaving the scope aborts.** The plan aborts when the focus or the browse cursor leaves the plugin's scope,
  and on any navigation, document `Reset`, document generation change or scope close (`Cancelled(FocusLeftScope |
  ScopeClosed)`), checked on every focus, cursor and document event while the run is active and again before each
  step.
- **PA-4 Any failed check aborts.** Every step re-runs the target, scope and tier checks (VS-4, VS-5, KS-3, §4.5);
  one failure aborts the whole plan ("Changed, not done" or "Not available").
- **PA-5 Memory bound, not policy.** A plan is a guest list argument: it is length-checked before the host copies it
  (ADR-0026 §2.5.3) against the existing per-call effect limit, 64 effects per call (ADR-0026 §2.3 `facts`), and each
  step counts as one effect; a manifest `[[vaction]]` row uses the same number. This is a sanity bound on one
  call's size, not a cap on what a plan may do; a longer plan is a malformed effect (§2.5.4), counted.

Menus are driven by `await-node` + `invoke`, never by typing an accelerator letter (VS-7 stays). A `keys` step's
chords are bounded the same way (PA-5) and must each be declared (KS-1); the r3 "at most 4 chords" is deleted. Rate
limits (≤ 2 runs/s per scope, pointer ≤ 2/s) and one run at a time (VA-8) are unchanged.

### 4.2 `hover` step

`hover(hover-step { target, aim })`: ADR-0025 `PointerAt { act: AtAct::Hover, if_covered: Refuse }` (a move plus a
one-pixel second motion so a pointer already there still moves, §7). Same resolver, hit test, window-family and
occlusion guards and `not-after` expiry as a click; counts toward the pointer rate (≤ 2/s). Gates: helper `pointer`
cap, `mouse.enabled`, `[vactions] pointer`.

### 4.3 `keys` step

- **KS-1 Declared.** Every chord of a `keys` step must be in the manifest's `[permissions.keys] chords` (≤ 16), for
  every tier; review prints them.
- **KS-2 Gesture-bound.** As VA-3/VS-1: the actions menu, `vactions.primary`, a first-party primary Enter, or the
  plugin's own command (`actions.perform`, AC-3).
- **KS-3 Scope-confined, checked twice** (in `Validating` and immediately before the backend call): focus is a
  node of the plan's scope (same document actor, same document generation, origin still matching, ADR-0031 SC-2),
  not editable, not secret, not in a system scope, not inside a foreign frame; the backend receives the expected
  window and refuses if the focused window differs or `not-after` (150 ms) passed.
- **KS-4 No compositor or system chords.** Super is not expressible in `key-chord`. Refused at admission:
  Ctrl+Alt+any, Alt+Tab, Alt+Escape, Alt+Space, Alt+F1..F12, Print. Refused by the backend at injection: any chord
  Mutter has a keybinding for (`meta_display_get_keybinding_action`, `refs/mutter/src/core/keybindings.c:1133`).
  Refused at run time: any chord gorca grabs in the current mode (it would come straight back to gorca) and the
  `hatch` chords of PK-2(f).
- **KS-5 No text.** ADR-0028 VS-7 unchanged: a printable keysym needs Ctrl or Alt.
- **KS-6 Physical key.** The keysym is mapped to a keycode through the active keymap's group-0 table (the lane's
  `KeysymTable`); modifiers pressed first and released last, in one backend call. The application sees what a user
  pressing that key sees, layout included.
- **KS-7 Self-feedback.** Each injected (keycode, press/release) enters the expectation table
  (`gorca-input-inject`, TTL 50 ms) before the call; matching monitor events are consumed: they cancel no run
  (VA-8), echo nothing, never reach learn mode.
- **KS-8 Hands off.** No injection while any physical key or the gorca modifier is down; wait ≤ 300 ms, else
  "Busy".
- **KS-9 Audit.** The VS-9 line gains `keys=<n>`; no keysym text.

### 4.4 Key backend (resolves ADR-0028 QV-6; owner QW-11 yes)

**Helper v3 virtual keyboard**: `gorca-helper` creates a Clutter `KEYBOARD_DEVICE` (beside the existing
`POINTER_DEVICE`, `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js:676`) behind a new opt-in `keyboard` cap
in the owner-written allow-list (`KNOWN_CAPS`, `helper.js:25`). Method `InjectKeys(window: t, chords: a(uu), not_after:
t) -> u`: refuses on a window mismatch, expiry, a Mutter keybinding (KS-4) or the rate (≤ 4 calls/s); calls
`clutter_virtual_input_device_notify_key` (`refs/mutter/clutter/clutter/clutter-virtual-input-device.h:129`) for each
press and release in one main-loop turn. Core side: a `KeySink` trait in `gorca-input-api`, implemented by the helper
client; the core never names the backend.

**RemoteDesktop/libei is not the GNOME backend.** A RemoteDesktop session registers a remote-access handle
(`refs/mutter/src/backends/meta-remote-desktop-session.c:158-170`), which makes the Shell show the "Stop Screen
Sharing" indicator for as long as the session lives (`refs/gnome-shell/js/ui/status/remoteAccess.js:133-200`); a
screen reader would show it all session or flash it per action, after a portal consent dialog. libei stays the
`KeySink` for a future non-GNOME session (KDE is out of scope today). VA-5's measurement remains as a gate (KI-M1),
not as the choice.

### 4.5 Tier table (replaces ADR-0028 §2.4's table)

| Step | T2 first-party | T3, T3-trusted (same input power, ADR-0031 I-L7) | Gates for all tiers |
|---|---|---|---|
| `invoke`, `focus` | `act` | `act` + per-plugin consent (unchanged) | target not secret; T3 not in system scopes |
| `scroll-into-view`, `cursor` | `navigate` | `navigate` | — |
| `pointer` (click) | `pointer` | **never** (QP-5 unchanged) | helper `pointer` cap, `mouse.enabled`, `[vactions] pointer`, `Refuse` when covered |
| `hover` | `pointer` | **`hover` + consent** (QW-10 yes) | as `pointer` |
| `keys` | `keys` | **`keys` + consent, KS-1..KS-9** (QW-9 yes) | helper `keyboard` cap, KS-1..KS-9 |
| `await-node` | any | after `invoke`, `focus` or `hover` (was: after `invoke`, ≤ 1 per plan; no count, PA-1..PA-5) | — |
| `show = button`, Enter `primary` | yes | no (unchanged) | — |

Why T3 `keys` and `hover` are acceptable (QW-9, QW-10 yes): both run only from a gesture the user made in gorca's own
menu, after the attributed item text (VS-3 now also names a `keys` step's chords and a `hover` target), only into
the plugin's own scope (KS-3, VS-5), never as text (KS-5), never as compositor shortcuts (KS-4), and never with a
click (`pointer` stays first-party). The residual risk is a scope-internal effect the page itself offers to any
keyboard user, which the trusted plugin could equally cause by a plain `invoke` with consent.

## 5. Manifest (manifest-version 3)

Version 3 = version 2 plus the tables below (ADR-0031 MV-7: a closed schema grows only with a version). Slices IP-1
and IP-2 accept v2 and v3; slice WIT-11 refuses v2 (a v2 package is a 0.10 component and `Incompatible` anyway,
ADR-0031 AU-5). Every new table is validated by the one validator (daemon, `gorca plugin check`, `trust`).

### 5.1 `[[input]]` and `[[pass-keys]]` (slices IP-1, IP-2)

```toml
[permissions]
grants = ["read-names", "read-attributes", "contribute-facts", "input-policy"]
[permissions.reasons]
input-policy = "reason-input-policy"

[[pass-keys]]                 # PK-1; chords are reviewed at trust time
id = 1
chords = ["up", "down"]
[[pass-keys]]
id = 2
chords = ["alt+up", "alt+down", "alt+shift+up", "alt+shift+down"]

[[input]]                     # the post list: stay in browse mode on its items, pass Up/Down inside it
on = { watch = 4 }
items = "browse"              # "browse" | "core"; absent = no item rule
pass-keys = 1                 # absent = none
[[input]]                     # page-wide: Ctrl/Alt chords only (PK-4)
on = "page"
pass-keys = 2
```

Rows are evaluated natively by the host with the `[[watch]]` prefilter on the observed view (no guest code, ADR-0026
PM-2), admitted with the same revision token as a derive of that node, and owned by the plugin's slot. `on = "page"`
attaches to the root of every document of the plugin's scope.

### 5.2 Later tables (their slices)

`[permissions.keys] chords = [...]` (KS-1; KI-1), `[[selector]]` and `[[vaction]]` (ADR-0028 §2.7, G-7; VA-1),
`[[vgroup]]` (ADR-0029 §2.6; SN-1). Grants: `input-policy` (IP-1), `keys` and `hover` (KI-1, KI-2).

## 6. The WIT 0.11 diff (exact; slice WIT-11, one breaking bump, no compatibility path)

Source of truth: `wit/drafts/gorca-ext-0.11/` (`types.wit`, `host.wit`, `plugin.wit`, `vactions.wit`,
`structure.wit`, `input.wit`). Against `wit/gorca-ext-0.10/`:

| File | Change |
|---|---|
| all | `package gorca:ext@0.10.0` → `@0.11.0`; directory `wit/gorca-ext-0.10/` → `wit/gorca-ext-0.11/` |
| `types.wit` | unchanged apart from the version and header |
| `host.wit` `facts` | doc only: a set-position `assert` is `NotAdmitted` (ADR-0030 §2.8) |
| `host.wit` `actions` | **replaced**: `activate`, `focus`, `pointer-click` deleted; `perform(n, list<step>)` added (no step bound; PA-5 size check only); `move-cursor`, `request-mode`, `pass-key` kept; `use vtypes.{step}` |
| `vactions.wit` (new) | `interface vtypes`: `vaction-kind`, `step-target`, `aim`, `button`, `pointer-step`, **`hover-step`** (new vs the ADR-0028 draft), `key-chord` (mods bits 0..2 only), `await-step`, `variant step` with **`hover`** added, `show-as`, `record vaction` (steps: no bound, PA-5); `interface vactions { offer, withdraw }` |
| `structure.wit` (new) | `interface structure`: ADR-0029 `synth-role`, `member-spec`, `span`, `vgroup`, `group`, `ungroup`; ADR-0030 `enum extent { open-ended, unknown }` and `set-extent(target, e)` (parameter renamed from `list`, a WIT keyword) |
| `input.wit` (new) | `interface input`: `enum item-focus { inherit, browse, core }`, `items(container, rule)`, `pass-keys(container, set: u8)` |
| `plugin.wit` | new `interface warmup { type warm-kind = u8; warm: func(kind) }` (ADR-0026 §2.4.8, text unchanged); `app-module` adds `import vactions; import structure; import input;` and **required** `export warmup;`; `site` inherits all |

Host side in WIT-11: the inline world of `crates/gorca-plugin-host/src/host.rs:31-52` moves to 0.11 with the new
imports and `export warmup`. `input.*` is wired to the IP-1/IP-2 machinery; `vactions.*`, `structure.*` and
`actions.perform` are linked and drop-and-count with code `unsupported` until VA-1, SN-1 and LP-c land (a plugin may
call them; nothing happens; `explain` says why). `model`, `facts`, `output`, `settings`, `timers`, `requests` and
`diag` are unchanged.

## 7. Decision 4: the hover command (core, generic)

- **H-1 One command.** `mouse.route_to_review` *is* the hover command (it moves the pointer to the review target,
  which in browse mode is the browse cursor's node; existing chords `gorca+KP_Divide`, laptop `gorca+Shift+M`). No
  new chord. Help text gains "hover".
- **H-2 Backend.** ADR-0025 helper v2 pointer device, all ADR-0025 gates unchanged (opt-in `pointer` cap,
  `mouse.enabled`, window family, `not-after`; the user's command keeps `IfCovered::Proceed` and the "covered"
  remark). New `AtAct::Hover`: the move plus a second motion one pixel away and back, in one helper call (additive
  helper flag), so an element already under the pointer still gets `mousemove`. libei: no (§4.4).
- **H-3 Hover follow (HF).** After the helper confirms, the Reader arms `HoverWatch { doc, node, after: RevToken,
  until: now + 1500 ms }`. The document actor answers once (150 ms after the last appearance, or at the deadline)
  with the number of interactive nodes (focusable or with an action) that appeared after `after` in the hovered
  node's subtree or as new children of its parent (overlay toolbars are often siblings), using the ADR-0028 G-5
  "appeared after" primitive. Speech per `report.hover_reveal`: `count` (default) "2 new controls" / «2 новых
  элемента», `cue`, `off`; nothing when the count is 0 ("mouse moved" was already said). The browse cursor does
  not move; the controls are reached with the usual keys (arrows, `B`, Tab).
- **H-4 No automatic pointer moves.** The pointer stays where the hover left it until the user moves the mouse or
  hovers again; moving the browse cursor never moves the pointer.
- **H-5 Plugins** request a hover only as a `hover` step (§4.2): gesture-bound, never on their own.

## 8. Decision 5: warm hook and resident plugins in the same bump

ADR-0026 r7.1 §2.4.8 unchanged: the required `warmup` export ships in WIT-11 (text above); WIT-11 also deletes the
M18a-4 replay (`warm_on_arm`, `crates/gorca-plugin-host/src/actor.rs:63,474,488`, the `WARM_JOB` tag, the bench
switch) and calls `warm(0)` on every new instance before its first call. The scheduler occasions (`soon`), the warm
bucket and residency (§2.4.8.3-§2.4.8.7) are host policy without ABI and follow as slice R-1 (`[plugins] warm`
stays `off` until C-5).

## 9. Report fields, settings and commands

| Key / command | Values (default) | What | Never silenced / never changed |
|---|---|---|---|
| `report.addon_keys` | `cue` \| `word` \| `off` (`cue`) | the active pass set changed (§3) | which keys pass |
| `report.hover_reveal` | `count` \| `cue` \| `off` (`count`) | what a hover revealed (H-3) | the hover; "mouse moved" and failure text (ADR-0025) |
| `browse.addon_input` | `on` \| `off` (`on`), Focus scope | honour add-on item-focus and pass-key policy | gorca's own keys |
| `input.profile_toggle` | command, `gorca+Shift+F2`, `hatch` | r3: create or remove the persistent input profile of the focused site or app (§3.1 UP-3) | — |
| `report.input_profile` | `cue` \| `word` \| `off` (`cue`) | entering a pinned site or app (UP-8) | the pin itself |

Both report fields follow ADR-0028 §2.2.1: global/profile/app/site, bundled by the verbosity presets (`normal` →
`cue`/`count`, `brief` → `cue`/`cue`), compiled into `ReportFlags`. Security and failure sentences are not fields.

## 10. Slices, dependency order and gates

Every slice also passes the Rust gates of `CLAUDE.md` (`fmt`, `clippy -D warnings`, `test`, `xtask deps`, `strings`,
`legacy`). The first three need **no WIT bump** and give the owner the chat plugin's essentials fast.

| # | Slice | Depends on | Content | Gates |
|---|---|---|---|---|
| 1 | **IP-1** item focus as data | — | manifest v3 parser for `[[input]] items` + `input-policy` grant; native row evaluation in the plugin bridge; `InputPolicies` side table in `FUSE`; `NodePolicy` in `NodeData` + per-doc count; one `focus_passes(doc, id)` used by every `Reason::Focus` call site of `passes_through`; `browse.addon_input`; `explain` line; review printing | **G-1a** precedence unit tests, every IF row, IF-2 exhaustive over `SemRole`; **G-1b** property test: resolution = reference nearest-ancestor function on random trees; **G-1c** e2e (private session, Firefox ESR, neutral fixture `chat-postlist.html`: roving-tabindex list items with arrow handlers): Tab into the list stays in browse mode with the item spoken; without the row focus mode (default kept); **G-1d** decision ≤ 2 µs p99 at depth 64, keypress→speech p99 within noise of main; **G-1e** T3 rows inert in a system scope; **G-1f** no URL, selector or chord text in logs |
| 2 | **IP-2** pass-through keys | IP-1 | `[[pass-keys]]`, `pass-keys` on rows (incl. `on = "page"`), PK-2/PK-4 compile against the effective keymap, `ActivePass`, grab subtraction, PK-7 race, `hatch` flag, `input.addon_keys_toggle`, `report.addon_keys` + earcons, learn-mode text | **G-2a** property test 10^5 random (keymap, sets): no PK-2 chord ever leaves a `GrabSet`, PK-4 holds; **G-2b** exactly one `GrabSet` per `ActivePass` change, none otherwise (focus in/out, quick nav out, mode toggle, learn mode, pass-next-key, review); **G-2c** e2e on the fixture: Up/Down reach the page inside the list (the page moves focus, gorca speaks the item), `H` still gorca's, cursor out → Up/Down gorca's, toggle restores, `gorca+Space` works; `pass_race` ≤ 1 % at 30 ms between keys; **G-2d** grab recompute ≤ 20 µs p99; **G-2e** 10 min fuzz of the manifest chord parser. r3: the toggle state is the profile-ready `HashMap<ProfileKey, InputMode>` of §3.1, session only in IP-2 |
| 2b | **IP-3** user input profiles (r3) | IP-2 | §3.1 UP-1..UP-9: `ProfileKey` (origin / identity / unverified name), `[[input.profile]]` parser, immediate targeted writer, settings-snapshot map, `FocusCause::Pinned` + pinned grab set (web and native), session suspension by `gorca+Space`, `input.profile_toggle` (rename of `input.addon_keys_toggle`, same chord), `report.input_profile` + earcon, `explain` line, CLI `gorca input list` / `reset` | **G-P1** precedence unit table UP-4, every row and pair (modal UI > suspension > Site > App > add-on > ADR-0016 > defaults); **G-P2** property test over the four presets and 10^4 random keymaps: the pinned grab set = gorca modifiers ∪ gorca-modifier chords ∪ hatch chords, exactly, and always contains `browse.toggle`, `input.pass_next_key`, `input.profile_toggle`; **G-P3** e2e (private session, Firefox ESR, neutral fixture `keylogger.html` that records every keydown): the toggle pins; arrows, letters, Tab, Escape, Enter and keypad keys reach the page; `gorca+Space` gives browse mode back and again re-pins; daemon restart → pin restored, one `input-pinned` cue on entry; the toggle removes it and `gorca.toml` no longer has the entry; **G-P4** native e2e (GTK key-logger app, `nvda-desktop` preset): pinned → bare keypad keys reach the app; **G-P5** with the IP-2 add-on fixture: the toggle writes `addon-keys-off`, never `pin-focus`; Up/Down return to gorca there across a restart; **G-P6** storage: atomic write, hash mismatch refused and spoken, a hand edit reloads, other dirty deltas untouched, CLI list/reset round trip, hostile hosts and names (PE-6 set) escaped and matched literally, IDN host normalised; **G-P7** log scan: no host or application name in the journal across G-P3..G-P6; **G-P8** profile lookup ≤ 5 µs p99 per focus change, keypress→speech p99 within noise of main |
| 3 | **HV-1a** hover command | — (parallel to 1-2) | `AtAct::Hover` + helper flag; `mouse.route_to_review` help text | **G-3a** fixture with a hover-only toolbar (`:hover` and `mouseenter`-rendered): after the command the toolbar exists in the mirror and `B` reaches it; **G-3b** pointer gates honoured (no cap → ADR-0025 permission hint) |
| 4 | **WIT-11** the bump | IP-1, IP-2 | §6 and §8: package move, host world, SDK (`gorca plugin sdk`), guest `Warm` default, telegram-web with a real warm, host test guest, fixtures, pins; replay deleted; `warm(0)` on every new instance; `input.*` wired; `vactions`/`structure`/`perform` drop-and-count; manifest v2 refused | ADR-0026 **W-T3, W-T4, W-T5**; **G-4a** host `bindgen!` and guest `wit-bindgen` build; `gorca plugin build` of a scaffolded plugin links; **G-4b** a 0.10 component is `Incompatible` naming `gorca:ext@0.10.0`; **G-4c** the host test guest calls every import once with the documented result and no fault; **G-4d** telegram-web fixture parity unchanged; **G-4e** `input.items`/`pass-keys` from guest code behave as the data rows (same tests as G-1a/G-2b through the WIT path) |
| 5 | **R-1** residency and warm policy | WIT-11 | ADR-0026 §2.4.8.3-§2.4.8.7 | **W-T1, W-T2, W-T6**, PX-16, PX-17; C-5 A/B later |
| 6 | **VA-1** (ADR-0028) | WIT-11 | as ADR-0028 §2.7, with uncapped plans under PA-1..PA-5, the r4 tier table, VS-3 text for `keys`/`hover`, and the QW-12 chord fix | ADR-0028 VM-1, VM-2, VM-5 (rows that need no pointer/keys), **VM-7** (PA-1..PA-4 abort table: a step past its deadline, a user key, focus or cursor out of scope, navigation/document reset, a failed scope or tier check each abort with no further step, unit tests over every `RunState` × abort cause), **VM-8** (PA-5: a 65-step `perform` or row is a malformed effect, counted; a 64-step plan of local steps runs) |
| 7 | **VA-2** (ADR-0028) | VA-1 | pointer steps G-1..G-3, `await-node` G-5 | VM-4 style fixture runs; G-5 cancellation VM-6; VM-7 rerun with real `await-node` and pointer deadlines |
| 8 | **HV-1b** hover step + hover follow | VA-2, HV-1a | `hover` step executor (T2), `HoverWatch` over G-5, `report.hover_reveal` | fixture: hover → "2 new controls"; plugin `hover` with the target covered → refused; HF latency IM-5 |
| 9 | **KI-1** keys (= ADR-0028 VA-5) | VA-1 | helper v3 `keyboard` cap + `InjectKeys`, `KeySink`, expectation wiring, `[permissions.keys]`, KS-1..KS-9 for T2 | **KI-M1** inject → monitor echo p99 ≤ 5 ms on the owner's session; adversarial: Super unexpressible, Ctrl+Alt+Del/Alt+F4/Alt+Tab refused at admission and by the helper's keybinding check, focus moved to another window between checks → refused, injected keys never cancel/echo/learn, no injection while keys are held |
| 10 | **KI-2** third-party `keys` and `hover` | KI-1, HV-1b | consent and review text, KS-3 scope checks for T3 | ADR-0028 VM-5 extended: navigation between validate and inject → refused; focus in a foreign frame → refused; system scope → refused; 0 effects outside scope in 1 000 randomized runs |
| — | SN-1, LP-c | WIT-11 | ADR-0029, ADR-0030 | their own gates |

**Slice status (2026-12-19):**

| Slice | Status | Notes |
|---|---|---|
| IP-1 item focus as data | Done | manifest v3 (`[[input]]`, grant `input-policy`), `NodePolicy` in mirror node data, native evaluation in `gorca-core` (data only, no WIT bump) |
| IP-2 pass-through keys | Done | `[[pass-keys]]`, `PassIndex` compiled with the keymap, `ActivePass` grab subtraction, `hatch` flag, `input.addon_keys_toggle` (`gorca+Shift+F2`), `report.addon_keys` |
| IP-3 user input profiles | Done (unit/storage; e2e G-P3..G-P5 pending) | persistent `[[input.profile]]` parser and targeted writer (shared lock, hash check), `InputProfiles` in the settings snapshot, Site-before-App lookup and pin precedence, `FocusCause::Pinned` + pinned grab set, session suspension by `gorca+Space`, `input.profile_toggle` (write at once, confirmations, busy/timeout/refusals), `report.input_profile` + `input-pinned` earcon, `gorca input list\|reset`, explain line appended to `profiles.announce` twice; G-P1, G-P2, G-P6 unit tests; G-P3..G-P5 e2e and G-P8 latency not run |
| HV-1a hover command | Open | `AtAct::Hover`, helper flag |
| WIT-11 the bump | Done (package live) | `wit/gorca-ext-0.11/` live, 0.10 and the drafts removed; plugin host links all 0.11 interfaces and `warmup` (`docs/reports/2026-12-19-wasm-engineer-lp-c.md`) |
| R-1 residency and warm policy | Open | warm hook and residency slices of ADR-0026 §2.4.8 |
| VA-1..VA-2 (ADR-0028) | Partial | first implementation slice landed (`vactions`, manifest v3 rows, actions menu/executor, report fields); see ADR-0028 and `docs/reports/2026-12-19-wasm-engineer-adr0028-vactions.md` |
| HV-1b hover step + follow | Open | depends on VA-2 and HV-1a |
| KI-1, KI-2 `keys` / `hover` (helper v3) | Open | key injection through a helper v3 keyboard device; libei rejected on GNOME |
| SN-1, LP-c | LP-c Done (2026-12-19); SN-1 Open | WIT `extent` fact and verdict memo landed (`docs/reports/2026-12-19-wasm-engineer-lp-c.md`); synthetic nodes (ADR-0029) open |

## 11. Alternatives considered

| Alternative | Verdict |
|---|---|
| `SemFlags` bit 22 `BROWSE_ON_FOCUS` on the container | rejected (§2.3): whole-value register, policy is not semantics, cannot carry chords |
| Change the global default (NVDA's Slack exception in core) | rejected by the owner (decisions 2026-10-27) and by the principle "app polish in extensions" |
| Re-inject passed keys (NVDA `gesture.send()`) | impossible without a key injector in the hot path and against ADR-0001 K-1; a grabbed key cannot be given back on Wayland; would add an IPC round trip to every keystroke |
| Plugins bind the chords as commands and call `actions.pass-key` | needs plugin code on every keystroke (latency, KB-2 forbids unmodified T3 chords, the plugin would see every key) |
| Pass set active on focus only, or on cursor only | focus only: quick navigation out of the list would leave Up/Down with the page; cursor only: the page would get keys while its focus is elsewhere (QW-6) |
| Key injection via RemoteDesktop/libei on GNOME | rejected for now (§4.4): permanent sharing indicator and a consent dialog |
| Menu accelerators by `keys` with a printable letter | rejected: text-entry risk if focus moves; `await-node` + `invoke` is exact |
| A separate `mouse.hover` command | rejected: identical to `mouse.route_to_review` in browse mode; one command, one chord |

No bake-off: no contested performance choice; the costs are an ancestor walk and a set subtraction, gated by IM-1/IM-2.

## 12. Consequences

- The chat plugin works with data rows only after IP-1, IP-2 and HV-1a, before any WIT change.
- One more side table beside `VActs`; the browse decision gains one integer test per focus event when unused.
- ADR-0028's invariant VA-5 and ADR-0031's §2.5 row change (QW-9, QW-10 yes): third parties may inject declared keys and hover inside their scope; plans have no step or time cap (QW-13).
- `report.*` gains two fields; the keymap gains a `hatch` flag and one default chord.
- The gorca-helper gains a `keyboard` capability (owner-installed allow-list, like `pointer`).

## 13. Metrics to validate

| Id | Metric | Target |
|---|---|---|
| IM-1 | item-focus resolution per focus event (depth 64, 4 owners) | ≤ 2 µs p99; ≤ 50 ns with no policy in the document |
| IM-2 | `ActivePass` + grab recompute per cursor or focus move | ≤ 20 µs p99 |
| IM-3 | `pass_race` share at 30 ms between keys (e2e fixture) | ≤ 1 % |
| IM-4 | keypress → speech start, browse fixture, with and without policies | p99 within noise of main (< 15 ms budget unchanged) |
| IM-5 | hover → `report.hover_reveal` speech, gorca-side processing | ≤ 2 ms gorca-side; wall ≤ 1.7 s |
| IM-6 | KI-M1 key injection echo | p99 ≤ 5 ms |
| IM-7 | adversarial sets (PK and KS) | 0 forbidden chords passed or injected |

## 14. Invariants

- **IP-I1** No add-on can stop gorca from receiving a gorca-modifier chord, Tab/Shift+Tab, `browse.activate`, a
  `[keymap.global]` chord or a `hatch` command's chord.
- **IP-I2** An input policy never changes what a node is: no group, no value, invisible to selectors and plugins.
- **IP-I3** Item focus never affects editable, combo box, slider, spin, tab, radio, menu or application nodes, nor
  the Enter path; the user's toggle always wins.
- **IP-I4** Passed keys are never re-injected and never seen by the plugin.
- **IP-I5** Injected keys reach only the focused window of the plan's own scope, never as text, never as a
  compositor shortcut, and never come back to gorca as user input.
- **IP-I6** Every policy and action vanishes with its owner's source state.
- **IP-I7** (r3) A user input profile never removes a gorca-modifier chord or a `hatch` chord from any grab set; the
  mode toggle always suspends a pin; profile hosts and application names never reach a log.

## 15. Owner answers (2026-10-27; QW-5.., continuing ADR-0026's answered QW-1..QW-4)

All answered (`docs/decisions.md`, 2026-10-27). QW-13 differs from the r1 recommendation.

| Id | Question | Answer |
|---|---|---|
| QW-5 | Which focused roles may an add-on keep in browse mode (IF-1)? | as recommended: all collection items and focusable collections (list, listbox, tree, grid families); never radios, tabs, menus, fields |
| QW-6 | Pass set active when focus **and** cursor are inside the container (PK-5)? | yes |
| QW-7 | Page-wide and non-collection sets limited to Ctrl/Alt chords and F-keys (PK-4)? | yes |
| QW-8 | `report.addon_keys` default and the toggle chord | `cue`; `input.addon_keys_toggle` on `gorca+Shift+F2` in **all presets** (next to `gorca+F2` pass-next-key); r3: the command is `input.profile_toggle` and is persistent (§3.1) |
| QW-9 | Third-party `keys` steps under KS-1..KS-9? | yes |
| QW-10 | Third-party `hover` steps (pointer motion, no click; helper `pointer` cap still required)? | yes |
| QW-11 | Key backend on GNOME = helper v3 `keyboard` cap; libei only for future non-GNOME sessions? | yes |
| QW-12 | `nvda-laptop` `gorca+Shift+A` conflict | as recommended: NVDA's `review.say_all` stays; `vactions.menu` = `gorca+Ctrl+Shift+A` in `nvda-laptop` only; `report.actions_hint_cycle` unbound there |
| QW-13 | Step and time cap on plans | **changed** (owner rule: no artificial caps): no step-count limit and no whole-plan time cap; per-step deadlines, any user key, focus or cursor leaving the scope, navigation or document change, and any failed scope or tier check abort the plan (§4.1 PA-1..PA-5); the only bound is the call-size sanity check |
| QW-14 | `report.hover_reveal` default | `count` |

## 16. Changelog

- r3 (2026-10-27): owner decision: `gorca+Shift+F2` is a persistent per-site / per-app user input profile that also
  works without an add-on (§3.1 UP-1..UP-9): `addon-keys-off` where an add-on declares pass sets, else `pin-focus`
  (only gorca-modifier and `hatch` chords stay grabbed); keys by origin or application identity; stored in
  `[[input.profile]]` of the user's `gorca.toml`, written at once; precedence UP-4; `gorca+Space` suspends a pin
  for the session; `report.input_profile`; CLI `gorca input list|reset`; no host in logs. Command renamed
  `input.profile_toggle`. New slice IP-3 with gates G-P1..G-P8; IP-2 keeps its toggle state profile-ready.

- r2 (2026-10-27): Accepted. QW-5..QW-14 recorded (§15). QW-13: §4.1 rewritten as abort rules PA-1..PA-5 with no
  step or plan-time cap; `perform` and `vaction.steps` unbounded in the WIT draft apart from the PA-5 size check;
  T3 `await-node` count limit dropped; `keys` "at most 4 chords" dropped (KS-1 declared chords, PA-5); gates VM-7,
  VM-8 added to VA-1/VA-2. Conditional "if QW-9/QW-10" wording removed.
- r1 (2026-10-27): first version.
- IP-3 implementation note (2026-12-19): user input profiles landed (`docs/reports/2026-12-19-rust-engineer-ip3.md`). Deviations: `settings.explain_current` (ADR-0016 PE-4) does not exist in the core yet, so the active profile line is appended to `profiles.announce` on the second press; the CLI output strings are in the catalog (`input-cli-*`) and resolve in the default language; G-P3..G-P5 private-session e2e and G-P8 lookup measurement remain to run.
- r1 + implementation note (2026-10-27): slices IP-1 and IP-2 landed (`docs/reports/2026-10-27-adr-0032-ip1-ip2.md`). QW-8 answered: the toggle is `gorca+Shift+F2` in all four presets. Deviations: the policy is carried as `NodeData::policy` with the resolved owner's `Arc<PassSet>` (chords as normalised text), the per-document count is `WebDoc::policy_nodes()`, `hatch` is a field of `CmdSpec`, and `vactions.menu` joins the hatch list when ADR-0028 lands.
