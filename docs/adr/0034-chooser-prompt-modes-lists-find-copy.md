# ADR-0034: In-reader Chooser and Prompt modes; browse lists, find and clipboard

- **Status:** Proposed (r1, 2026-12-20; amended r1.1, 2026-12-21: chooser WIT export shipped).
  Implementation status (2026-12-21/22): M15a S-1..S-6 and M15 S-7..S-10 landed (chooser/prompt
  modes, engine and core sources, config schema 5, `gorca:ext@0.5.0` `chooser` export and
  `ext-gnome-shell` notification history, ShellHelper v4 clipboard; fold/FindIndex find flow with
  X-11 filtering, elements list, virtual selection with `CopyProjection`, the clipboard sink queue
  and `info.clipboard`, S-10 acceptance; reports 2026-12-20 rust-engineer m15a s13/s2/s4, lpe m15a
  s5/s6-fixes, test-engineer m15a s6, block7 fixes; 2026-12-21 rust-engineer m15 s7/s9a, lpe m15
  s9b, web-engineer m15 s8, test-engineer m15 s10 final, and the Block 8 / R3..R8 fixes). Schema 6
  adds `[security] sensitive_apps` (X-5) and X-6 marks modal prompt subtrees secret. S-10 final
  acceptance passes M8-EL 7/7 in both browsers, M8-RD 26/26, W4 p99 43.2 µs, W5 p99 1.016 ms,
  W6 sink p99 24.8 ms, CH4 X-5/X-6 PASS and 0 SKIP rows. Remaining: X-10 private windows not
  detected, a `RD.sa.stop` Firefox flake (1/5 under load), the live helper `clipboard` cap and a
  combined real-Shell + browser run are owner-side, and the full e2e-m8 corpus was not rerun
  (`docs/reports/2026-12-21-test-engineer-m15-s10-final.md`). M15 closure stands after the
  post-S-10 fixes; the parity harness now lives in `tests/parity/`. Owner confirmation of
  QS-1..QS-3 and QF-5 (§6) is still pending; the ADR stays Proposed. The extension `chooser` export is on the
  legacy 0.5.0 interface; WIT 0.11 still has no list or menu-source export.
- **Date:** 2026-12-20
- **Deciders:** architect; owner for QS-1..QS-3 and QF-5 (section 6)
- **Amends:** ADR-0005 (two new modes `Mode::Chooser` / `Mode::Prompt`, their transitions and grab sets;
  keymap contexts `chooser` / `prompt`; new commands and bindings; `bypass` rule), ADR-0002 §9.1
  (`Mode::Find` is Prompt + Chooser, not a third mode; GV-4 candidates use the same UI), ADR-0021
  (advances S1/S2: ShellHelper v4 clipboard cap and methods, `ClipboardSink`, `CopyProjection`,
  Ctrl+C grab predicate; proposes answers to QS-1..QS-3), ADR-0016 (four new `report.*` keys; the
  `browse.selection_model` profile key), ADR-0010 (catalog ids for chooser, prompt, find).
- **Related:** ADR-0001 (R3, K-1, actors, deadlines), ADR-0003 (doc mirror, `WebDoc`), ADR-0007 (typed
  echo, sensitive utterances), ADR-0017 (phonetic ×3 through the verbaliser), ADR-0022 (PresIr, one
  presentation pipeline), ADR-0026 (WIT 0.11, no WIT bump here), ADR-0028/0032 (extension effects,
  input policy), ADR-0029/0030 (virtual nodes, list/set positions), ADR-0033 (cues),
  `docs/platform/org.gorca.ShellHelper.md` (v4), `refs/gnome-shell/js/ui/shellEntry.js:73,88`.
- **Milestones:** M15a (`Mode::Chooser`, `Mode::Prompt`, command list, speech-history list,
  notification list) and M15 (elements list, find, virtual selection copy, clipboard read).
- **WIT:** `gorca:ext@0.5.0` adds the legacy extension `chooser` export (`sources`, `page`, `act`,
  `notice`; section 2.9). `gorca:ext@0.11.0` (the plugin world) is unchanged and still has no chooser
  export; the core seam and `ExtChooserSource` host port keep the two worlds separate.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-20 | Proposed. Block 7 design for M15a/M15; aligns with ADR-0021 S1/S2; renumbers the plan's "ADR-0005 amendment" to ADR-0034. |
| r1.1 | 2026-12-21 | Block 7 review fixes: the extension chooser export shipped in `gorca:ext@0.5.0` (not WIT 0.11); section 2.9 updated with the shipped host port and title sanitisation/resolution. |

## 1. Context

**Why.** M15a and M15 give the reader its own list and text-entry UI: an elements list, find in page,
command list, speech history and notification list, find history, copy and clipboard read. The
decision of record for the list form is `docs/plan/phase-3-features.md` §5 (C1 spoken in-reader list
recommended, C2 GTK dialog, C3 hybrid) and §5.2–§5.4 (CH-1..CH-5, find, clipboard K1/K3). The
owner's rule of 2026-10-26 is binding: every new spoken announcement is a per-field `report.*` key
(ADR-0028 §2.2.1), global and per profile, bundled in presets, with a quick toggle; silencing a
field never removes behaviour. The owner also ruled out artificial step or time caps: behaviour is
bounded by per-step deadlines, abort keys and call-size sanity limits only.

**Prior art (verified or already recorded by the plan).**

- NVDA puts its elements list in a GTK dialog (`refs/nvda/source/browseMode.py:1454`), with Move to
  and Activate as the two actions (`browseMode.py:1570`); find moves a virtual cursor
  (`refs/nvda/source/cursorManager.py:324,357,375`); the mouse and keyboard can copy the last
  utterance (`globalCommands.py:~5566,5589`). Orca uses a GTK list and its own dialogs, and uses
  `Gtk.Clipboard`/`GPaste`/`Klipper` for clipboard access (`docs/reports/selection-modes-architecture.md`).
- Wayland limits a dialog: a background process lacks an activation token (P-13), a window steals
  focus and makes the browser refire document events, and showing 10k items over D-Bus takes
  100–300 ms. An in-reader list needs no window, no activation and no IPC on the hot path.
- Mutter 48 offers no data-control protocol to a background client; `St.Clipboard` inside the Shell
  (`refs/gnome-shell/js/ui/shellEntry.js:73,88`) is the only working writer without a consent dialog,
  reachable through `org.gorca.ShellHelper` (v3 today, pointer and activate caps; no clipboard
  method yet).
- What exists on `main` (verified 2026-12-20): `Mode` has `Focus`, `Browse`, `Review`,
  `PassThrough`, `InputHelp`; the compiled keymap has four tables (`Global`, `Focus`, `Browse`,
  `Review`); `InputHelp` already runs under `GrabKeyboard` with a lane-enforced 1 s Reader-stall
  cut-off and a 60 s idle exit (ADR-0005 LM-3); speech history exists as an in-memory ring
  (`crates/gorca-core/src/quick.rs`, cap 100); the doc mirror holds `WebDoc` with a treap over lines/
  characters/ranks (`Cat::*` indexes, `count`/`kth`, `read_text`, `offset_of`/`at_offset`) and a
  lock-free `DocRead` snapshot; browse S0 selection mirroring exists with `SelectionModel::Native`
  as the default; no `Chooser`, `Prompt`, find index, `ClipboardSink`, or helper clipboard method
  exists. ADR-0021 is Proposed; ADR-0025 (pointer) is Accepted and implemented.

## 2. Decision

### 2.1 Two new modes, never nested

```rust
pub enum Mode {
    /* … Focus, Browse, Review, PassThrough, InputHelp … */
    Chooser { id: ChooserId, resume: BaseMode },
    Prompt  { id: PromptId,  resume: BaseMode },
}
pub struct ChooserId(pub u64);
pub struct PromptId(pub u64);
```

- `BaseMode` is unchanged (`Focus`, `Browse{doc, sticky}`, `Review{origin, cursor}`). `resume` is
  always a base mode; `Chooser` and `Prompt` never carry each other.
- **Opening** from Focus, Browse or Review stores that base mode and leaves its state untouched (the
  browse cursor, the review cursor and marks stay where they were). From `InputHelp` (the command
  list, IH-2) learn mode ends first and `resume` is learn's own `resume`. From `PassThrough` nothing
  opens (the keys are the app's).
- **Closing** restores `resume` with its cursor. If an action asks for another Chooser or Prompt
  (for example an extension menu item that opens a prompt), the current mode closes and the next
  opens directly with the same `resume`; there is no intermediate base mode and no nested state.
- **Abort** (lane stall, idle timeout, source invalid, surface gone) restores `resume` after
  revalidating it; a non-submitted prompt or an unapplied chooser action is discarded.
- **Focus while open.** MD-3 still holds: focus and review-surface state are tracked. Follow-cursor
  effects (`review.focus_follows`, `review.caret_follows`, browse auto-focus exit) are **deferred**
  until the mode closes, then applied once against the latest focus, so the list cannot be pulled
  out from under the user. With `GrabKeyboard`, focus normally changes only from outside gorca.
- Every transition advances the epoch and emits `SetGrabSet { set, ctx }` (MD-1). `Chooser` and
  `Prompt` publish `InputContext { mode: Chooser|Prompt, resume: kind(resume) }`.

| From | Event | To | Notes |
|---|---|---|---|
| Focus, Browse, Review | `OpenChooser { source, resume }` | `Chooser{id, resume}` | `grab_all` + modifiers; first page requested; title and first item per W4 |
| Focus, Browse, Review | `OpenPrompt { kind, resume }` | `Prompt{id, resume}` | `grab_all` + modifiers; prompt title spoken; no page |
| InputHelp | learn toggle ×2 / `input.command_list` | `Chooser{id, resume: learn.resume}` | learn ends; command list source |
| Chooser | `Enter` on an item / `chooser.activate_secondary` | `resume` (or next mode if the action opens one) | action effect runs after the mode closes, with the new epoch |
| Prompt | `prompt.submit` (non-empty) | `resume` | query goes to the prompt provider as an effect; empty submit is ignored |
| Chooser, Prompt | `chooser.close` / `prompt.cancel` (Escape, reserved) | `resume` | nothing applied; prompt draft discarded |
| Chooser, Prompt | `Abort { reason }` (`Stall`, `Idle`, `SourceGone`, `SurfaceGone`) | `resume` | `Idle` and `SurfaceGone` are announced; `Stall` only after the lane already released the grab |
| any | `Mode::abort` from `ReviewSurfaceGone` etc. | as above | resume revalidated: Browse doc gone → Focus; Review origin gone → Focus |

### 2.2 Input lane: `GrabKeyboard`, reserved keys, `Entry`

- `ModeKind` gains `Chooser` and `Prompt`. `GrabSet` is `grab_all = true` with the modifiers grabbed
  as in `InputHelp` (LM-1): `ModLatch` keeps working, CapsLock does not toggle on a single tap, and
  the double gorca tap keeps the LM-5 path (it never becomes filter or prompt text).
- **Key classes.** In these two modes the lane checks, in order:
  1. Reserved fixed keys, never rebindable: Escape = `chooser.close` / `prompt.cancel`; Return and
     KP_Enter = `prompt.submit` (in Prompt) or `chooser.activate` (in Chooser); Shift+Return =
     `chooser.activate_secondary`. A conflict with a user binding is a settings diagnostic, not a
     silent override.
  2. Bypass commands (a `bypass` flag per mode replacing the boolean `input_help_bypass`):
     `speech.stop` works in both modes (LM-4); `info.where_am_i` (gorca+Tab) works in Chooser and
     reports the chooser status (section 2.8). Nothing else bypasses; a global chord not bound in
     the mode's own table is swallowed, never executed against the app or settings.
  3. The compiled table of the mode's context (`TableKind::Chooser` / `TableKind::Prompt`): chords
     bound to `chooser.*` / `prompt.*` commands.
  4. Otherwise a **printable key** — no Ctrl/Alt/Super/Gorca modifier, unichar present and not a
     control character — is delivered as `KeyClass::Entry`, `KeyIntent::Entry(EntryKey)` with the
     keysym, keycode, modifiers, `unichar: char` and `repeat` flag. This is the only raw input the
     two modes accept. Any other key is swallowed.
- **Contexts.** `ContextName` and `TableKind` gain `Chooser` and `Prompt`; `ContextMask` widens to
  `u16`; `ContextMask::ANY` is all six contexts. Presets get `[keymap.chooser]` and
  `[keymap.prompt]`. The global table is **not** used in these modes except the bypass list above.
- **Commands.** `CoreCmd` gains `chooser.next`, `chooser.prev`, `chooser.page_down`,
  `chooser.page_up`, `chooser.first`, `chooser.last`, `chooser.category_next`,
  `chooser.category_prev`, `chooser.activate`, `chooser.activate_secondary`, `chooser.backspace`,
  `chooser.delete_word`, `chooser.clear_filter`; `prompt.history_prev`, `prompt.history_next`,
  `prompt.cursor_left`, `prompt.cursor_right`, `prompt.cursor_home`, `prompt.cursor_end`,
  `prompt.backspace`, `prompt.delete_char`, `prompt.delete_word`, `prompt.clear_line`. All are
  `Availability::Implemented` in M15a, with help ids; Escape/Return stay reserved and are not
  commands. `input.command_list`, `speech.history_list`, `notifications.list`, `find.history_list`
  are unbound in the four presets and listed in the command list (Orca presets already use
  `gorca+h` for learn mode; nothing is taken from the user's muscle memory).
- **Safety (CH-2).** The input lane enforces both cut-offs and owns the grab release:
  - **Stall**: no Reader answer to a mode key for 1 s. The lane immediately commits the safe Focus
    grab set (as for LM-3), then sends `ControlMsg::Mode(Abort { id, reason: Stall })`. No key can
    be stuck in a dead chooser or prompt.
  - **Idle**: 300 s (5 min) without a key. The lane commits the safe Focus grab set, sends
    `Abort { id, reason: Idle }`; the Reader closes the mode and speaks the "closed after
    inactivity" message governed by `report.chooser_timeout`. A prompt is cancelled, never
    submitted.
  - Late messages carry `id` and are dropped after the mode changed.
- **Key repeat** moves as the lane delivers it; the Reader coalesces pending moves and speaks only
  the latest position once the mailbox is drained (section 2.10).

### 2.3 Chooser state, items, sources

```rust
pub struct ChooserItem {
    pub label: Arc<str>,
    pub detail: Option<Arc<str>>,     // URL, shortcut, role description (same fields as focus)
    pub lang: Option<Arc<str>>,
    pub key: ItemKey,                 // Node(NodeKey) | Doc { doc: DocId, node: DocNodeId } | Opaque(u64)
    pub level: Option<u8>,            // heading level
    pub state: ItemState,             // visited, checked, expanded, selected, current, secret-stripped
}
pub enum ItemKey { Node(NodeKey), Doc { doc: DocId, node: DocNodeId }, Opaque(u64) }
pub enum ChooserAction { Move, Activate, CopyText, RunCommand, ActivateSecondary, ExtEffect(u16), None }
```

A source offers categories; each category is a lazily produced, ordered list of items with a known
or unknown total:

```rust
pub trait ChooserSource: Send {
    fn title(&self) -> ChooserTitle;                 // catalog MsgId, or text + lang for extensions
    fn categories(&self) -> Arc<[Category]>;         // title + stable CatId
    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize>;
    fn page(&mut self, cat: usize, range: Range<usize>, filter: FoldedFilter,
            gen: u32, out: &ChooserOut) -> PageResult;   // Ready(page) | Pending
    fn actions(&self, item: &ChooserItem) -> SmallVec<[ChooserAction; 2]>; // [default, secondary]
}
pub struct Page { pub items: Arc<[ChooserItem]>, pub total: Option<usize>, pub more: bool }
```

- **Built-in sources** return synchronously on the Reader when they are in-memory and cheap; a
  source that may be slow returns `Pending` and answers with `ReaderMsg::ChooserPage { id, gen, req,
  result }`. Exactly as in ADR-0001 R3, the Reader never awaits a source.
- **Page size** is `PAGE_ITEMS = 64` (a call-size sanity limit; the total is reported separately, so
  "item 3 of 4000" needs no materialisation of 4000 items). The chooser keeps the current page and
  fetches the adjacent page when the cursor enters the last/first 8 items. For built-in indexed
  sources (doc mirror, command table, history ring) a page is O(log n + page) from the existing
  index.
- **Filter.** Case-folded with Unicode NFC and `ё`→`е` (the shared `gorca_text::fold_search`
  function, also used by find). Matching is substring, prefix matches first, stable within a group.
  The filter persists when switching category. Filter characters are not echoed: the first match
  spoken (or "no matches", a primary outcome) confirms them; gorca+Tab reads the active filter.
  - Category keys (case keys, labels, totals) are materialised once per open. The first page is
    always produced immediately on the Reader from the index (or from the current page's labels
    while keys are cold). If the category has `> 2_000` items the full key list is built on the cpu
    pool; each new keystroke increments `gen`, cancels the in-flight job (the worker checks an
    atomic generation every 256 items), and drops any result whose generation is stale. At most one
    filter job is in flight and only the latest query is queued.
  - **Provisional first speech.** For a cold large category the current page is filtered inline
    and its first match is spoken at once; the full-category result replaces it when the latest
    generation arrives, saying the new first match and, if `report.chooser_status` is on, the match
    count. This is how CH1 (5 ms / 2 ms at 10k items) is met: the first utterance never waits for
    the worker.
- **Categories and navigation.** Up/Down, Prior/Next (page), Home/End, Tab/Right and Shift+Tab/Left
  switch category, skipping categories that are empty (or have no matches under the active
  filter). Enter runs the default action, Shift+Enter the secondary action. Escape closes with no
  action. When the last page is reached and Down is pressed nothing moves and no word is spoken
  (position is already known).
- **Actions** are validated against the current mirror/doc snapshot before the mode closes
  (`ItemKey` still present and not defunct); if invalid, the chooser stays open and says "item no
  longer available" (failure text, exempt). Valid actions close the mode and run as Reader
  effects under the new epoch:
  - `Move` (elements list default): moves the browse cursor to the doc node's flat position, then
    speaks the line through the normal browse path.
  - `Activate` (elements list secondary, links/buttons/fields): doc nodes run through the doc actor
    (`DocAction::Click`/`Focus`); native nodes through the AT-SPI action path or the ADR-0025
    action-first path; the same rules as browse activation.
  - `CopyText`: the text through the clipboard path (§2.6).
  - `RunCommand`: closes the mode, restores `resume`, dispatches the command with a new epoch
    (IH-2); a second press (Shift+Enter) speaks the command's help only.
  - `ExtEffect`: an extension action is a step list in the closed effect set (ADR-0028/0032, ≤ 64
    steps), executed by the same executor; the extension never runs on the Reader.
- **Sources in M15a and M15** (the registry is core-owned; each source implements
  `ChooserSource`):
  - command list (`input.command_list` / learn ×2): every command available in the resume context
    with chord and help; filter; Enter runs, Shift+Enter speaks help;
  - speech history (`speech.history_list`): the existing ring, newest last, typing/key echo and
    sensitive utterances already excluded; Enter copies (M15), speech only before that;
  - notification history (`notifications.list`): the native `ext-gnome-shell` records banners in
    memory (no persistence) and registers this source; Enter moves to the notification's
    app/window if alive and dismisses via the source's act, Shift+Enter copies its text (M15);
  - find history (`find.history_list`): previous queries of this run (section 2.5);
  - elements list (`browse.elements_list`, M15): section 2.4.
  - The sources listed in `docs/plan/phase-3-features.md` §5.2 that depend on M18/M19 (voices,
    profiles, dictionaries, extension menus) register through the same registry when they land;
    nothing in the chooser changes for them.

### 2.4 Elements list over the document mirror (M15)

- Command `browse.elements_list` (gorca+F7 in all four presets) opens Chooser with the `Elements`
  source over the active browse document's `DocRead` snapshot. No AT-SPI call is made to build it.
- Categories, in order: headings, links, landmarks, form fields, buttons, tables. Empty categories
  are hidden; if every category is empty the command speaks "no elements" and no mode opens.
  Counts come from the `WebDoc` treap and `Cat::*` bits (`Cat::HEADING`, `LINK`, `LANDMARK`,
  `FORM_FIELD`, `EDIT`, `BUTTON`, `COMBOBOX`, `CHECKBOX`, `RADIO`, `SLIDER_SPIN`, `LISTBOX`,
  `TABLE`, …); labels come from each node's name/text through the fused semantics (M22b2), never
  from a value or from a secret node.
- Default action is Move (to the node's line and character in the document flat text; the browse
  cursor then speaks the line as usual). Secondary action is Activate for links, buttons and form
  fields (Activate on a field focuses it), and absent for headings/landmarks/tables. The item's
  state field speaks visited/checked/expanded; heading level and table column/row counts use the
  existing fields and report flags.
- The source reads the current document with `DocRead::with` per request and records the revision
  it saw; it never holds an `Arc<WebDoc>` for the chooser's lifetime (a long-held snapshot forces
  the mirror writer onto its clone fallback on the next page update). A page request is O(log n +
  page) on the Reader; the first page (headings, or the first non-empty category) is spoken as one
  utterance with the title (W4). Items carry doc node ids: if a page update advances the revision
  while the chooser is open, the current page stays as shown and the next page or filter request
  reads the new snapshot; a Move/Activate action validates the doc node id in the current snapshot
  and fails cleanly if it is gone (the chooser stays open).

### 2.5 Prompt and Find (M15)

```rust
pub enum PromptKind { Find }            // closed Phase 3 set; future kinds register like sources
pub struct PromptState {
    pub id: PromptId, pub kind: PromptKind,
    pub buf: String, pub caret: usize,  // scalar index, gorca-text grapheme moves
    pub history: HistoryCursor,         // entries, position, saved draft
    pub phase: PromptPhase,             // Editing | Submitted { req } | Closing
}
```

- Single-line buffer with a scalar caret; Left/Right/Home/End, BackSpace/Delete, Ctrl+BackSpace
  and Ctrl+U are the `prompt.*` commands; any printable `EntryKey` inserts at the caret. Behaviour on
  the grapheme or word boundaries is `gorca-text` (the same segmentation as text editing). Echo of
  inserted or deleted characters follows `echo.typed_characters`; history recall (Up/Down) speaks
  the whole recalled line. There is no length cap: memory is bounded by what the user typed in this
  run, and history is in memory only (never persisted; search terms are private, PR-8).
- On submit, the prompt closes at once and the query becomes a pending find effect. The result
  arrives as a message; it is applied only if the surface, document revision and cursor are still
  the ones the query started from. Any cursor move, mode change or document reload cancels the
  pending find (stale result dropped); F3 then starts from the new position. This keeps a slow cold
  index from teleporting the cursor later.
- **`browse.find`** (gorca+Ctrl+F) opens `Prompt { kind: Find }` with the resume base mode.
  **`browse.find_next` / `browse.find_prev`** (gorca+F3 / gorca+Shift+F3) repeat the last query.
  - In Browse, the search surface is the active document's flat text from the virtual cursor
    (forward) or before it (backward). The `FindIndex` is built lazily per document revision from
    one `DocRead::snapshot()` taken only for the build: folded text + a scalar map from folded
    index to original scalar offset (one `u32` per folded scalar), plus line starts. It is computed
    on the cpu pool and the snapshot is released when the build ends, so no long-lived `Arc<WebDoc>`
    is held; one index per document is cached and released on revision change or document close. A
    warm `find_next` scans the folded text with `memchr`/`memmem` (inline on the Reader when the
    folded text is ≤ `MAX_WINDOW_CHARS` (16k, the existing call-size limit), otherwise on the cpu
    pool with generation drop); a match maps back through the offset map to the doc position and
    moves the browse cursor there, speaking that line (W5: 5 ms / 2 ms warm at 100k nodes).
  - Outside Browse, the search surface is the current review line model (geometry, terminal,
    document or text; ADR-0035): the same fold and scan over the model's lines; a match moves the
    review cursor to the line and character and enters/stays in Review. If the resume is Focus and
    no screen model exists yet, the existing review build runs off the Reader; the result applies
    when ready.
  - **Wrap once.** A search runs from the origin to the end, then from the start to the origin; if
    the match is in the wrapped part it says "wrapped" (governed by `report.find_wrap`) before the
    line; if there is no match in either part, it says "no matches" (primary outcome). The match
    at the exact origin is not returned to a repeat that would wrap onto itself.
  - Each match speaks the matched line with the match focused and, when `report.find_count` is on,
    "match N of M" when M is known (computed for the current query by the same scan; with nothing
    known the count phrase is omitted). The query is folded once and compared against the folded
    text; Unicode NFC, full case folding, `ё`→`е`. Matching is plain substring, no regex.
  - Secret text is not searchable and cannot be revealed by a match (section 2.7). A terminal
    line dropped by X-11 and terminal content with X-7 off are not in the search surface.
- Submitting a query appends it to the in-memory find history (identical consecutive query not
  duplicated); `find.history_list` offers them in Chooser, Enter reruns the find from the current
  surface.

### 2.6 Virtual selection, copy and clipboard (M15)

This ADR adopts ADR-0021 S1/S2 for M15 and proposes the answers to its open questions:

- **QS-1** (toggle scope): the current browser application for this run; persistent defaults come
  from the ADR-0016 profile layer.
- **QS-2** (default when S2 ships): `virtual` once the ShellHelper sink is available; `native` is
  still one toggle away and remains the mode where a page's own copy is wanted. The model is stored
  per browse run (`BrowseState.model`) and seeded from the profile key `browse.selection_model`.
- **QS-3**: Ctrl+C is grabbed for the whole virtual browse state, not only while a range exists.

Implementation contract:

- **`browse.native_selection_toggle`** (gorca+Shift+F10, existing preset chord) switches the model;
  the wording changes from "page selection"/"virtual selection" to the two models (catalog text
  updated). `Native` keeps the S0 mirroring exactly as shipped; `Virtual` never writes the page
  selection.
- **Ctrl+C** is bound to a new `browse.copy` command in the Browse context with a new runtime gate
  `RuntimeGate::VirtualCopy`. The compiled chord is only active when the Reader has the gate open,
  i.e. `mode == Browse ∧ model == Virtual ∧ focus is the browse document`; otherwise Ctrl+C is not
  grabbed and the browser handles it. In `Native`, if the helper's owner-change signal arrives
  within 500 ms of an unswallowed Ctrl+C, gorca says "copied" (governed by
  `editing.announce_clipboard`); in `Virtual`, the same phrase follows a successful sink write.
  `browse.copy_as_text` (unbound in presets, in the command list) runs the virtual copy in either
  model.
- **`CopyProjection(VRange, snapshot)`** is a pure function in `gorca-core/src/browse/copy.rs`. It
  walks the selected doc range in reading order: inline text is concatenated as written, block
  boundaries and table rows become `\n` (cells in a row separated by `\t`), embedded line breaks are
  preserved, generated names of controls are included only when they are the node's whole text
  contribution, and nodes marked sensitive contribute nothing (their text and a line break that
  would create only for them). The result is deterministic for a snapshot and range. It never
  includes `sensitive` nodes, password fields, or terminal content under X-11; if the projection
  is empty, "no selection" is said and no sink call is made.
- **`ClipboardSink`** (core trait, ADR-0021 §2.4): `set_text(req, ClipText)` and an owner-change
  stream; backends are `ShellHelperClipboard` (wired by the daemon over `gorca-shell-helper`) and
  `Null`. `ClipText` is a newtype with no `Debug` content and no logging. Every writer — core copy,
  speech-history copy, review copy marks (ADR-0035) and extension `clipboard.write` effects — goes
  through the Reader's one queue: at most one write in flight, newest supersedes older, stale
  replies are ignored, 500 ms deadline per write (ADR-0021 I-3/I-4). On success "copied" per
  `editing.announce_clipboard`; failure says "copy failed" (failure text, exempt). Strings above the
  helper call-size limit (4 MiB UTF-8, the existing D-Bus message sanity bound) fail with
  `too-large:` and no partial write.
- **`org.gorca.ShellHelper` v4** (additive; `Ping` returns 4; v3 methods unchanged):
  - cap `clipboard`, opt-in in the allow-list, never granted implicitly;
  - `SetClipboardText(s text)` via `St.Clipboard.set_text` (`St.ClipboardType.CLIPBOARD`), bounded
    by the 4 MiB call-size limit; `GetClipboardText() -> s` reading `text/plain; charset=utf-8`
    with the same limit; both refuse while the session is locked, under the existing caller
    identity (pidfd + exe + cgroup) and rate buckets; errors use the existing prefixes plus
    `too-large:`;
  - a `ClipboardOwnerChanged` signal on the helper object when the clipboard owner changes; the
    helper watches the St.Clipboard owner-change and emits no content. If a Shell version does not
    expose the owner-change signal, the signal is simply never emitted (the feature degrades to no
    "copied" confirmation in Native); this is verified on a private Shell, not guessed.
  - No new pointer methods (ADR-0025 v2 stands). Without the helper, the cap or the service, the
    sink is unavailable and virtual copy says "clipboard not available" (failure text).
- **Clipboard read (`info.clipboard`, gorca+C)**: one read request through the same sink queue on
  an explicit command, 250 ms deadline. Up to 1024 scalars are spoken in full; a longer clipboard
  speaks "clipboard: N lines, M characters". Pressing again within the multi-press window (×2)
  reads and speaks the whole text, interruptible as any speech (no cap; speech is cancellable).
  Whatever was read is marked sensitive speech: never in speech history, the speech viewer,
  diagnostics or logs, and discarded after the request. "Empty clipboard" is a primary outcome;
  failures are exempt text.
- **Sensitive utterances** are never copied (`speech.copy_last` refuses, ADR-0007); speech history
  items marked sensitive are absent. **Never cleared**: gorca only replaces the clipboard when the
  user asks to copy; a sink failure leaves the old clipboard intact.

### 2.7 Secrets, privacy and logs

- **Secret sources** are the existing ones: `NodeSnapshot::is_sensitive`, `native_secret`,
  `SemEntry.taint`, `FieldFlags::SECRET`/`IrFlags::SECRET`, ADR-0002 X-5 sensitive apps, X-6 modal
  prompt subtrees, X-11 obvious-secret lines, and terminal content with X-7 off.
- Rules:
  - **S-1** Chooser sources never put text of a sensitive node into a label or detail. A password
    field appears in the elements list as its label and role ("password field"), never its value.
  - **S-2** Find indexes and search surfaces exclude sensitive nodes and X-11 lines; a query cannot
    match and therefore cannot reveal them (no "match in a hidden line").
  - **S-3** `CopyProjection` drops sensitive nodes; speech-history copy refuses sensitive
    utterances; if only sensitive content was selected, nothing is written and "nothing to copy"
    is said (security text, exempt).
  - **S-4** Clipboard text read by `info.clipboard` is sensitive: no logs, no history, no viewer,
    no disk; prompt queries and chooser filters are never logged either.
  - **S-5** Speech history copy never stores a copy of clipboard content; copy marks are in-memory
    only.
  - **S-6** Extension-provided item text is plain text (no markup), single-line labels, control
    characters stripped, bounded by the extension effect text limit (32 KiB per call); over-limit
    pages are rejected as malformed, never truncated mid-item.
  - **S-7** X-5/X-6 apps: the elements list still lists roles and names exposed by the mirror, but
    no value and no find index is built for their text; copy drops sensitive text as above.
- No clipboard text, query, filter or item label is logged; a log redaction test scans all daemon
  logs for canaries.

### 2.8 Speech, braille and report fields

- Chooser items are presented through `gorca-present-ir` with `Reason::ListEntry` (7) and existing
  field kinds only: `NAME` (label), `ROLE`, `STATE`, `LEVEL`, `DESCRIPTION` (detail: URL, shortcut,
  role description), `POSITION` (item index and total), `TEXT` (matched text when find is involved
  later). No new core `Reason` or `FieldKind`; no PresIr version bump. The same composer and
  `ReportFlags` as focus/browse are used, so `report.position`, `report.descriptions`,
  `report.shortcuts`, `report.heading_levels`, `report.links_visited` and the rest apply with no
  parallel verbosity system. Extension-defined kinds use `FieldKind::EXT_BASE` if ever needed, not
  a core code. `IrFlags::SECRET`/`redacted()` keeps secret text out of any accidental path.
- The composed utterance goes to the existing speech presenter (cancellable, epoch-tagged) and to
  the braille presenter from the same PresIr (spoken and brailled, IH-5); there is no braille-only
  path. An item's `lang` sets the language field so a Russian item gets the Russian voice.
- New `report.*` fields (bool, default `true`; global and per-profile via ADR-0016, bundled in all
  presets; quick toggle command unbound in presets; off silences only the field, the action is
  unchanged):

| Key | Default | Field | Quick toggle |
|---|---|---|---|
| `report.chooser_status` | `true` | the match count after an asynchronous filter refinement and the category total when a list opens; gorca+Tab status remains available and speaks the full summary | `report.chooser_status_toggle` |
| `report.chooser_timeout` | `true` | "closed after inactivity" when the 5 min idle cut-off closes Chooser or Prompt | `report.chooser_timeout_toggle` |
| `report.find_wrap` | `true` | "wrapped" before a match found after wrapping once | `report.find_wrap_toggle` |
| `report.find_count` | `true` | "match N of M" appended to a find result | `report.find_count_toggle` |

- Exempt from the report-field rule (primary outcomes or security/failure text): item label/role
  speech, "no matches"/"no elements"/"nothing to copy"/"empty clipboard", "item no longer
  available", "clipboard not available"/"copy failed", the gorca+Tab status answer, the prompt
  title and typed-character echo (governed by `echo.typed_characters`), and recalled prompt history.

### 2.9 Extensions as sources

- The chooser knows only `ChooserSource` and `ChooserRegistry`. Native first-party extension crates
  (`ext-gnome-shell` now; `ext-vte` later) register a source at startup through the registry; it
  runs in-process and returns `Pending` if it wants to defer work.
- The legacy extension world adds the `chooser` export in `gorca:ext@0.5.0`
  (`crates/gorca-ext-api/wit/gorca-ext.wit`: `sources`, `page`, `act`, `notice`). WASM plugin
  extensions under WIT 0.11 (`wit/gorca-ext-0.11/`) still have no list or menu-source export; the
  internal host port `ExtChooserSource` in `gorca-ext-host` bridges both: a page request is sent to
  the extension's actor carrying `{ ext, source, category, range, filter, gen, deadline }`; the
  actor replies with a page message; the Reader only sees `ChooserPage` messages with the
  generation check and the 250 ms interactive deadline; a late page is dropped and the chooser says
  "source unavailable", keeping its previous page. A trapping plugin yields the same result and
  cannot block or crash the Reader (ADR-0026). Extension effects from an item are data step lists
  executed by the core executor, never plugin code on the Reader.
- Extension titles, categories, page labels and details are data at the host boundary: own-catalog
  message references are resolved at render (`ChooserTitle::ExtMsg`), foreign/oversized/empty
  references fall back, plain text is control-character sanitised and length-capped, and source and
  category counts are capped. Native and WASM sources expose the same localized title and category
  texts (`ext-gnome-shell`: "notifications" / "history").

### 2.10 Cancellation, backpressure and failure modes

- **Cancellation is by epoch and generation.** Closing a mode, a newer filter query, a newer find,
  a newer copy and a newer page request each supersede older ones; stale messages are dropped by
  `id`/`gen`/`req`. At most one cpu-pool filter job, one find job and one clipboard write are in
  flight; the mailbox never accumulates superseded work.
- **Speech.** List navigation uses interrupt speech; coalesced moves mean held Down/Up speaks only
  the item the cursor rests on. `speech.stop` (bypass) stops speech without leaving the mode.
- **Source failures.** `Pending` that times out or returns an error leaves the chooser open with
  its previous page and says "source unavailable" (failure text); built-in sources answer
  synchronously and have no failure path beyond an invalidated document, which behaves as an
  invalid item on Enter. A source that produces a page with more than 64 items is malformed: the
  whole page is rejected and counted, never truncated (the page size is a call-size limit).
- **Reader stall.** The lane releases the grab after 1 s (section 2.2); the watchdog still covers a
  stalled lane itself (ADR-0001 §6.6). When the Reader recovers it processes `Abort`, restores
  `resume` and sends the new grab set.
- **Idle.** 5 min: grab released by the lane first, then the mode closes; no stuck keyboard even if
  the Reader is slow.
- **Mode invariants.**
  - CH-A1 `Chooser` and `Prompt` never nest; `resume` is a base mode.
  - CH-A2 While one is open, the only globals that execute are `speech.stop` and (Chooser only)
    `info.where_am_i`; no other key reaches the app except the modifiers' `ModLatch` path.
  - CH-A3 Every close (normal, cancel, abort, stall, idle) advances the epoch and restores the
    resume grab set; the lane has already released the grab on stall/idle.
  - CH-A4 An action is applied only after the mode closes and only when its item key still
    validates; a source never mutates core state directly.
  - CH-A5 No hot-path operation (chooser page/move/filter, prompt edit/history, warm find, copy
    projection) performs IPC; the only IPC paths are copying to the clipboard (500 ms), reading
    the clipboard (250 ms), the cold text fetch for review find, and extension source pages.
  - CH-A6 Sensitive text never enters a label, index, search surface, projection, copy or log.

## 3. Alternatives considered

| Alternative | Why not |
|---|---|
| C2 GTK dialog per list (NVDA/Orca) | Wayland activation token missing from a background daemon (P-13); focus churn re-fires browser events and endangers the virtual cursor; 100–300 ms to show and 10k items over D-Bus; invisible on braille without a second path. A read-only helper window in Phase 4 can be added on top; it is not the Phase 3 UI. |
| C3 hybrid now | Duplicates the state and the actions before any user has asked for the window. Deferred. |
| A third `Mode::Find` (ADR-0002 §9.1) | Find is one prompt kind; a separate mode would duplicate prompt editing, history, echo and safety. ADR-0002's `Mode::Find` is replaced by Prompt + Chooser. |
| Hard-coded key grammar instead of chooser/prompt keymap tables | Inconsistent with ADR-0005 (commands are named, described in help, discoverable in the command list) and makes user adjustments impossible. The tables add one context each and cost no hot-path work; reserved Escape/Return stay fixed. |
| List built from AT-SPI `Collection`/`GetMatches` at open | An IPC round trip per category, variable toolkit support and hangs on large pages; the doc mirror already has the indexes in memory (zero IPC). The mirror is the source. |
| Eager `FindIndex` / match list for every query | Eager index on document open wastes memory and CPU for pages never searched; storing all match positions for a one-letter query is O(text) worst-case memory. Lazy folded text + on-demand scan with prefix/wrap gives W5 without that. |
| Regex find | Not in the feature set, needs engine + timeout/backtracking rules; plain folded substring is deterministic and fast. Regex can be a later prompt kind. |
| Native selection only (K3) | No clipboard writer, but loses what the user heard, page side effects and Gecko/Chromium selection gaps; K3 remains the `Native` model toggle. |
| K2 Wayland data-control / K4 RD clipboard without Start | K2 not offered by Mutter 48; K4 unverified and tied to a session object; K1 (ShellHelper) is already the trusted allow-listed path for capture, pointer and activation, and keeps one threat model. K4 stays a possible later fallback behind the same `ClipboardSink`. |
| Clipboard per copy via new helper connection | Each write must go through the single queue with one in flight and deadlines; a fresh connection per copy adds latency and races. |
| Persisting find/prompt history | Search queries are private (PR-8); in-memory per-run history is enough and leaves nothing on disk. |
| Synchronous host call from the Reader into a plugin for extension sources | Violates R3 and crash isolation; a stuck plugin would freeze the reader. Message page requests with generation and deadline are the only safe shape. |

## 4. Consequences

- **Core.** New modules `gorca-core/src/chooser/` (state machine, item/page types, registry, built-in
  sources), `gorca-core/src/prompt.rs`, `gorca-core/src/find/` (fold usage, index, wrap, review
  surface), `gorca-core/src/browse/copy.rs`, `gorca-core/src/clipboard.rs` (sink trait, queue,
  `ClipText`); `gorca-text` gains the shared `fold_search` and grapheme/word edit helpers used by
  prompt editing. `Mode`, `ModeMsg`, `ModeEffect`, `ModeState` and the transition tests change;
  `ReaderMsg` gains chooser page, find, copy and clipboard-result messages; `ReaderEffect` gains
  chooser page requests for extension sources, clipboard set/get, and find start. `CoreCmd` grows
  the chooser/prompt commands plus `browse.copy`, `browse.copy_as_text`, `input.command_list`,
  `speech.history_list`, `notifications.list`, `find.history_list`.
- **Input lane.** `gorca-input-api` gains two `ModeKind`s, two `TableKind`s, widened `ContextMask`,
  `KeyClass::Entry` / `KeyIntent::Entry`, per-mode `bypass`, and generalized `LaneAlert` for stall
  and idle in both modes; `gorca-daemon/src/input.rs` sends the abort message and commits the safe
  Focus set. All existing lane tests are extended exhaustively over presets × layouts × modes.
- **Daemon and helper.** `gorca-daemon` wires `ClipboardSink` to the helper client and adds the
  clipboard task with its queue and deadline; `gorca-shell-helper` and the GNOME Shell extension
  gain v4 clipboard methods, cap and owner-change signal; `docs/platform/org.gorca.ShellHelper.md`
  is updated to v4. No new pointer method; no change to ADR-0025's virtual pointer.
- **Config and docs.** `gorca-config` schema gains the four `report.*` keys with toggle commands,
  `browse.selection_model`, and `keymap.chooser` / `keymap.prompt` contexts; all four presets get
  the new bindings and bindings for the chooser/prompt tables; catalogs `en` and `ru` get the new
  messages; `docs/design/modes.md` gains the two modes, rows in the transition table, grab sets
  and key tables. One schema bump, serialized per CF-8.
- **ADR-0021.** S1/S2 are implemented by M15; its QS-1..QS-3 are answered as proposed in §2.6. On
  owner confirmation the orchestrator moves ADR-0021 to Accepted (and records the rows).
- **Not changed.** PresIr v1 (no new reason/field codes); FUSE model and ADR-0022 pipeline; WIT
  0.11; pointer/ADR-0025 commands; ADR-0007 editing state machine.
- **Risks carried.** The helper v4 `ClipboardOwnerChanged` signal depends on what `St.Clipboard`
  exposes on GNOME 48.7 (probe on a private Shell; if absent only Native "copied" confirmation is
  lost). The live helper needs the owner's allow-list to add `clipboard` and the orchestrator's
  disable/enable hot reload; until then tests and owner runs use Native or no confirmation.
  Notification capture by `ext-gnome-shell` needs its own spike (banners may be visible only as
  Shell AT-SPI popups); if it slips, the notification source lands in M15, not M15a, and nothing
  else depends on it.

## 5. Metrics, gates and test plan

Gates (p99 gorca-side unless stated; Phase 3 §2.1 rules; CH1/W4/W5/W6 are the plan's own):

| Id | Stimulus → end | Target / ceiling | Scope |
|---|---|---|---|
| **CH1** | chooser filter keystroke at 10k items → first item spoken (provisional page match counts) | 5 ms / 2 ms | M15a/M15 |
| **CH2** | prompt keystroke (insert/delete) → typed-character echo spoken | K2 budget, zero IPC | M15a |
| **W4** | elements list open on a 10k-node page → first item spoken | 50 ms / 15 ms | M15 |
| **W5** | find in page, next match at 100k nodes (warm index) | 5 ms / 2 ms | M15 |
| **W6** | virtual copy of a 10k-character range → clipboard owned (private Shell) | ≤ 50 ms wall | M15 |
| **SM-3..SM-7** | ADR-0021 model B rig + grab predicate | as in ADR-0021 §5 | M15 |
| **CH3** | lane stall (1 s) and idle (5 min, injectable clock) in Chooser/Prompt with a stuck or slow Reader | grab released by lane ≤ 50 ms after the cut-off; safe Focus set committed; mode closes on Reader recovery; no key reaches the app | M15a |
| **CH4** | secret canary in password field, X-11 terminal line and X-5 app across chooser labels, filter, find index/results, copy projection, logs, speech history | 0 occurrences in every output and 0 canary bytes in logs | M15 |
| **CH5** | `info.clipboard` read on 10k chars and 4 MiB boundary | first speech ≤ 250 ms p99 + IPC; over 4 MiB fails cleanly; no history/log/viewer entry | M15 |

**Unit tests (in-crate, no D-Bus).** Mode transitions exhaustive (every message from every mode,
nested-open refusal, abort reasons, deferred focus); lane classification exhaustive over the four
presets × two layouts × six modes for reserved/bypass/table/Entry/swallow, including Ctrl/Alt/Gorca
modifiers not becoming Entry; chooser FSM with synthetic sources (page pending/ready, stale
generation drop, cancel while pending, invalid item key stays open, filter prefix ordering,
category skipping, coalesced held moves); prompt FSM (cursor on graphemes, word delete, history
draft recall, empty submit, echo flags); fold tests (NFC, ß, Turkish İ, `ё`/`е`); find index mapping
and wrap (match at origin, single match, zero matches, match after wrap once); `CopyProjection`
fixtures (blocks, tables, links, list items, nested inline, secret nodes, empty selection); clipboard
queue (one in flight, latest wins, stale reply, deadline, `ClipText` has no Debug content);
adapter tests for command list (context availability), speech history (sensitive excluded), find
history; extension source fake host (page, late page, crash, malformed over-64 page).

**Integration tests (private-session only).** A synthetic AT-SPI document app in a private headless
bus with a 10k-node page, a large text, a password field canary and a terminal transcript canary:
W4/CH1/CH3/CH4/CH5; a fake helper proving the helper-client queue and `ClipboardSink` error mapping;
the real helper v4 on a private headless GNOME Shell (`contrib/gnome-shell-extension/test-clipboard.sh`
with private caller binaries) for cap enforcement, set/get, owner-change, locked session, rate and
4 MiB boundary; `e2e-m8` Firefox/Chromium in private session for gorca+F7 elements list, gorca+Ctrl+F
find, Shift+arrows + Ctrl+C virtual copy equals projection, gorca+Shift+F10 switching to Native,
`info.clipboard`, and the shrinking expected-fail table; braille virtual output receives the same
chooser item and prompt echo as speech.

**Measured:** CH1 at 10k items with warm and cold key lists; W4 10k nodes; W5 100k nodes warm and
cold (cold reported separately, not gated as W5); W6 with the private Shell helper; CH2 echo path.
Results are stored under `bench/` or `docs/reports/` with host load and governor noted; no test runs
on the live session and no long soak is added.

## 6. Owner questions and status

- **QS-1..QS-3 + QF-5 (one confirmation).** Adopt the proposed answers in §2.6 (app-run toggle;
  `virtual` default when S2 ships; Ctrl+C grabbed for the whole virtual browse state) and the
  spoken in-reader list of QF-5 (window for sighted helpers deferred to Phase 4). These are the
  plan's recommended defaults; confirmation unblocks the M15 clipboard slice without changing this
  ADR.
- **Helper clipboard cap (operational).** The owner's live allow-list gains `"clipboard"` in the
  `caps` array and the helper is reloaded (disable/enable; no Shell restart); until then the owner
  build runs without virtual copy to the clipboard and all tests use a private Shell.
- No other questions. QF-6 licence remains deferred; no pointer permission is added by this ADR.
