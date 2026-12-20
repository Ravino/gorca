# Block 7 plan: M15a / M15 / M21 implementation slices

Date: 2026-12-20. Author: architect. Status: design complete (ADRs Proposed); this file is the
implementation hand-off for the orchestrator. It contains no code change and no commit.

Design records:

- [ADR-0034](../adr/0034-chooser-prompt-modes-lists-find-copy.md) — M15a `Mode::Chooser` /
  `Mode::Prompt`, command list, speech-history list, notification list, find history; M15 elements
  list, find, virtual copy, clipboard read, ShellHelper v4 clipboard. Amends ADR-0005, ADR-0021,
  ADR-0002 §9.1.
- [ADR-0035](../adr/0035-review-everywhere-and-graph-seams.md) — M21 review and object navigation
  everywhere (Document/Text sources, desktop root, mode cycle, M4b commands, marks), pointer
  integration with ADR-0025, graph/vector seams GV-1..GV-5. Amends ADR-0006, ADR-0002 §10,
  ADR-0025, ADR-0005, ADR-0016.
- This plan: slices, owned paths, parallel split, private-session verification, exit criteria.

Numbering note: `docs/plan/phase-3.md` §7 still calls these "ADR-0005 amendment" and "ADR-0006
amendment 2"; the missing-ADR list reserves 0009, 0012, 0014 and 0020, so the next free numbers
after 0033 were used (0034 and 0035). ADR-0002's GV amendment is carried in ADR-0035.

## 1. Ordering and dependencies

Plan rules already fixed in `docs/plan/phase-3.md` §5–§6 apply: M22b2 (browse presentation on the
fused model) precedes M15 on `browse/`; M22b3 (review/object navigation on the fused model)
precedes M21; M15a is wave 1→2 and M15/M21 are wave 2. Additional dependencies from the two ADRs:

- S-1 opens every chain (input API and core mode types).
- M15 clipboard (S-9) needs helper v4 (S-5); S-5 starts immediately and runs beside M15a.
- M21 copy marks (S-14c) need the clipboard sink from S-9; M21 itself needs M15a (chooser, JumpTo
  UI seam) and M22b3; the rest of M21 does not need M15 elements/find.
- V-Q1 (Qt `GetExtents(WINDOW)`) is a parity-matrix input, not a blocker for the design; it is
  measured in S-17 and becomes an expected-fail row if the toolkit lacks extents.
- Owner confirmations from ADR-0034 §6 (QS-1..QS-3, QF-5) and ADR-0035 §6 (persistent StablePath
  key) are non-blocking for slices that do not depend on them: QS answers are needed before S-9
  merges (its defaults are the proposed answers); the StablePath key choice is needed before S-16.
- CF-8: `gorca-config` schema changes are serialized. S-3 carries the one schema bump for all new
  `report.*` keys and profile keys of both ADRs; S-14 adds only preset rows and catalog ids.

Wave map:

```
Wave 1   S-1 ──► S-3 ──► S-2 ──► S-4 ──► S-6 (M15a done)
              └───────────────► S-5 (helper v4, parallel from day 1)
Wave 2   (after M22b2, M15a)  S-7 || S-8 || S-9a (engines) ──► browse integration order ──► S-9b ──► S-10 (M15 done)
Wave 3   (after M22b3, M15a; S-9 for marks)  S-11 ──► {S-12, S-13, S-14a, S-16} ──► S-14b/S-14c ──► S-15 ──► S-17 ──► S-18
```

## 2. Slices

Each slice lists its owner agent, owned paths (no other slice edits them in the same wave), and exit
criteria. Every implementing slice runs `/gate` before reporting; tests that touch D-Bus, AT-SPI,
GNOME Shell or helper use `/live-test` and a private session only. **No test or probe ever touches
the live desktop or live screen reader.**

### M15a

#### S-1 — Mode, lane and keymap-context contract (rust-engineer)

Owned paths: `crates/gorca-input-api/src/{keymap.rs,event.rs,grab.rs,lane.rs,lib.rs}`,
`crates/gorca-core/src/mode.rs`, `crates/gorca-core/src/commands/{spec.rs,table.rs (chooser.*/
prompt.* and bypass flags only),compile.rs,mode.rs,keys.rs}`, `crates/gorca-daemon/src/input.rs`,
`crates/gorca-config/src/settings.rs` (ContextName `Chooser`/`Prompt` and keymap parsing only),
`docs/design/modes.md` (§7 text is in this ADR hand-off; the architect updates the file now).

Depends: none. Deliverable: `Mode::{Chooser,Prompt}` with non-nesting transitions, `ModeKind`/
`TableKind`/wide `ContextMask`, `KeyClass::Entry` and `KeyIntent::Entry`, reserved Escape/Return,
per-mode `bypass`, `GrabSet` grab_all, lane `LaneAlert` stall (1 s, safe Focus grab) and idle
(5 min), generated `chooser.*`/`prompt.*` commands and default bindings compiled into
`[keymap.chooser]`/`[keymap.prompt]`, help ids, catalogue placeholders.

Exit criteria: exhaustive transition tests for every `ModeMsg` from every mode (nesting refusal,
abort reasons, deferred focus); lane classification exhaustive over four presets × two layouts ×
six modes for reserved/bypass/command/Entry/swallow; simulated stall/idle alerts release the grab
and deliver the abort; MD-1 epoch/grab assertions; `cargo fmt`, clippy `-D warnings`, workspace
tests, `xtask deps/strings/legacy`.

#### S-2 — Chooser and Prompt engine with core sources (rust-engineer)

Owned paths: `crates/gorca-core/src/chooser/**` (new: FSM, item/page/action types, source registry,
built-in command-list, speech-history and find-history sources), `crates/gorca-core/src/prompt.rs`
(new), `crates/gorca-core/src/reader.rs` (message dispatch only), `crates/gorca-core/src/commands/
handlers.rs` (command handlers), `crates/gorca-core/src/ext.rs` (registry port only),
`crates/gorca-ext-host/src/chooser.rs` (new: `ExtChooserSource` page-request port with generation
and deadline, fake-host test seam; the WIT export is added in the next bump), `crates/gorca-daemon/src/input.rs`
(only if wiring left from S-1).

Depends: S-1, S-3 (catalog ids for the new messages). Deliverable: chooser FSM (Opening / Loading /
Ready / Filtering / Closed, page cache 64 items, adjacency fetch, filter fold with `ё`→`е`, prefix
order, provisional page match + background key build > 2 000 items with generation cancellation,
category switching, invalid-item check, actions after close), prompt FSM (buffer, scalar caret,
grapheme/word commands, in-memory history, echo per `echo.typed_characters`, empty submit ignored),
`info.where_am_i` chooser summary, `input.command_list` (learn ×2 and unbound command), speech
history list, find history source, `Listener`/`ReaderMsg::ChooserPage`, extension source port
(page, late page, crash/error and malformed > 64-item page handling), `PresIr` ListEntry
presentation, report field gates `report.chooser_status`/`report.chooser_timeout`.

Exit criteria: FSM unit tests with synthetic sources (pending/ready, stale generation, cancel,
invalid key stays open, filter ordering, coalesced moves); command list context availability; speech
history excludes sensitive and typing echo; prompt editing and history tests; PresIr composing uses
only existing FieldKinds (no PresIr change); CH2 echo path on K2 budget; brailled output equals the
spoken item through the braille presenter's virtual backend. `/gate`.

#### S-3 — Config schema, report fields, presets and catalogs (rust-engineer)

Owned paths: `crates/gorca-config/**` (schema bump, four `report.*` fields
`chooser_status`, `chooser_timeout`, `find_wrap`, `find_count`; later M21 keys `review_follows`,
`review_marks` and follow keys `review.caret_follows`, `review.focus_follows`, `review.simple`,
`review.mouse_follows`; `browse.selection_model`; toggle commands; `[keymap.chooser]`/`[keymap.prompt]`
preset sections), `crates/gorca-config/presets/*.toml` (chooser/prompt bindings, report toggles
unbound, new command defaults), `crates/gorca-i18n/catalog/{en,ru}/**` (new command helps and
phrases of both ADRs; append-mostly per CF-9; generated `MsgId` code is build output, not edited).

Depends: S-1 (command names and contexts). Deliverable: one schema version bump with migration and
fixture (PR-9, CF-8); all four presets parse and compile; toggle commands exist for each new
`report.*` key; defaults `true`; profile layering accepts `report.*` and `review.*` keys per
ADR-0016.

Exit criteria: schema round-trip/migration tests; preset compilation on all presets × layouts;
report toggle tests; profile layer tests for each new key; catalog completeness (en and ru ids exist
for every new help/message); `xtask strings`; `/gate`.

#### S-4 — Notification history source in `ext-gnome-shell` (rust-engineer)

Owned paths: `extensions/ext-gnome-shell/**` (notification capture, in-memory ring with no persistence,
`ChooserSource` registration through the S-2 port, item actions: move to app/window when alive,
dismiss; Enter/Shift+Enter), `extensions/ext-gnome-shell/tests/**`.

Depends: S-2 (registry API), plus a small private-session capture spike (banners seen as Shell
AT-SPI popups or another non-invasive source; if capture is not feasible without new privileges,
the source lands in M15 with a documented reason and S-6 does not wait for it). Deliverable:
`notifications.list` source; sensitive-pattern filtering at least as strict as X-11 (never list a
banner whose text matches the obvious-secret detectors); no disk write; source answers within the
250 ms interactive page deadline or reports pending.

Exit criteria: unit tests over recorded notification fixtures (list, filter, actions, secret
exclusion, empty); private headless Shell test that a banner appears in the chooser and Enter/Escape
behave; no Shell restart; `/gate`.

#### S-5 — ShellHelper v4 clipboard (linux-platform-engineer)

Owned paths: `contrib/gnome-shell-extension/gorca-helper@gorca/**`,
`contrib/gnome-shell-extension/test-clipboard.sh` (new), `crates/gorca-shell-helper/**` (client
v4, `ClipboardOwnerChanged` signal, typed errors), `docs/platform/org.gorca.ShellHelper.md` (v4
section). Starts day 1; runs parallel with S-1..S-4.

Deliverable: additive v4 (`Ping` = 4; v3 unchanged): cap `clipboard` opt-in in the allow-list;
`SetClipboardText`, `GetClipboardText`, `ClipboardOwnerChanged` (content-free) using
`St.Clipboard`; 4 MiB call-size limit with `too-large:`; locked-session refusal; existing identity,
rate bucket and audit rules (no text in journal); never a consent dialog or indicator; no new
pointer methods. Update the platform contract document.

Exit criteria: `test-clipboard.sh` on a private headless GNOME Shell with private caller binaries:
identity/cap denial vs granted, set then get round trip (ASCII, Cyrillic, astral, 4 MiB boundary and
over), locked refusal, rate limiting, owner-change signal on another client's write, helper disable
releases nothing dangling; gorca-shell-helper unit tests for reply parsing and deadlines; no live
session; `/gate` and `/live-test` as applicable.

#### S-6 — M15a acceptance: chooser/prompt performance, safety and tests (test-engineer, perf-engineer)

Owned paths: `bench/**` or `crates/gorca-bench/**` additions, `crates/gorca-core/src/chooser/tests.rs`
(integration-level test module if separate), `crates/gorca-testkit/**` (fake source/clock helpers),
report file `docs/reports/2026-12-20-test-engineer-m15a-acceptance.md` (or later date).

Depends: S-1..S-4 (S-5 optional). Deliverable and exit criteria: CH1 filter keystroke at 10k items
→ first item spoken p99 ≤ 5 ms / 2 ms (provisional and refined paths measured separately); CH2
prompt echo K2; CH3 simulated stall/idle with a stalled Reader; CH4 secret canary across chooser
labels, filter, logs (0 occurrences); command list, speech history and notification list checklists
in en and ru; braille virtual output check; no soak. `/gate`; results kept, labelled with host load
and governor, never overwritten.

### M15 (after M22b2 and M15a)

#### S-7 — Fold, FindIndex and find flow (rust-engineer)

Owned paths: `crates/gorca-text/src/**` (`fold_search`: NFC + full case fold + `ё`→`е`; shared
segmentation helpers), `crates/gorca-core/src/find/**` (new: folded text + scalar offset map, line
starts, wrap-once search, match count, generation cancellation, `FindState`, search surface trait
implementations for doc snapshot and review model), `crates/gorca-core/src/commands/handlers.rs`
(find command handlers), `crates/gorca-core/src/browse/commands.rs` and `browse/mod.rs` (single-
writer for browse integration; see S-8/S-9a order).

Depends: S-2 (prompt), S-3 (report fields), M22b2, S-11 not needed (review surface via the existing
`LineModel` first; Document source added in S-12). Deliverable: `browse.find` prompt kind,
`browse.find_next/prev` F3, wrap once with `report.find_wrap`, match summary with
`report.find_count`, secret exclusion, review-line search for non-browse mode, pending-find cancel
rules (surface/revision/cursor), find history.

Exit criteria: unit tests for fold (NFC, ß, Turkish İ, `ё`/`е`), offset map, wrap cases (at origin,
single match, zero matches, match after wrap once), stale generation drop, cancellation on cursor
move; W5 warm p99 ≤ 5 ms / 2 ms at 100k nodes (cold reported separately); secret canary not
searchable; review-line find on a fixed LineModel; `/gate`.

#### S-8 — Elements list source and browse actions (web-a11y-engineer)

Owned paths: `crates/gorca-core/src/chooser/sources/elements.rs` (new),
`crates/gorca-core/src/browse/{elements.rs (new),present.rs,commands.rs}` (integration; browse
single-writer order with S-7/S-9a), tests.

Depends: S-2 (chooser, registry), S-3, M22b2; runs parallel with S-7 on new files, then merges its
browse glue in the agreed order. Deliverable: `Elements` source over the active doc snapshot
(headings, links, landmarks, form fields, buttons, tables; counts from the treap and `Cat::*`
indexes, labels from fused semantics, no values/secret text), page O(log n + 64), title+first item
in one utterance; Move action (browse cursor to node) and Activate (DocAction for doc nodes),
state/level/position via existing PresIr fields and ReportFlags; empty case speaks "no elements"
without opening a mode.

Exit criteria: source unit tests on a 10k-node synthetic `WebDoc` (counts, pages, labels, filter,
secret field label/value exclusion, invalid item stays open); W4 p99 ≤ 50 ms / 15 ms; browse action
tests on a synthetic doc actor; Firefox/Chromium private-session elements list checklist later in
S-10; `/gate`.

#### S-9 — Virtual selection, ClipboardSink and `info.clipboard` (rust-engineer + linux-platform-engineer)

Owned paths: **S-9a** (rust-engineer) `crates/gorca-core/src/clipboard.rs` (new: `ClipboardSink`,
`ClipText`, single queue, one in flight, latest wins), `crates/gorca-core/src/browse/copy.rs` (new:
`CopyProjection`), `browse/{mod.rs,commands.rs,selmirror.rs}` (selection model setting/toggle,
Ctrl+C command + `RuntimeGate::VirtualCopy`, browse integration), `commands/{table.rs (browse.copy,
browse.copy_as_text),compile.rs,spec.rs}`; **S-9b** (linux-platform-engineer) `crates/gorca-daemon/
src/clipboard.rs` (new: sink task wiring helper client, 500 ms write / 250 ms read deadlines,
owner-change stream), `crates/gorca-daemon/src/**` wiring, `crates/gorca-shell-helper/src/client.rs`
only if sink adapter sits there (coordinate with S-5; otherwise daemon only). Starts after S-5 and
S-1; runs parallel with S-7/S-8 until browse integration order.

Depends: S-1 (gate), S-2/S-3 (modes/config), S-5 (helper v4), owner confirmation of QS-1..QS-3
(proposed defaults in ADR-0034 §2.6).

Deliverable: `browse.selection_model` default `virtual` (seeded from profile), gorca+Shift+F10 model
toggle with updated wording, Ctrl+C gated by predicate only (Native: browser copies, optional
"copied" on owner-change; Virtual: projection through sink), `browse.copy_as_text` unbound,
`CopyProjection` deterministic and secret-free, one queue for all writers (including speech-history
copy and later review marks), `info.clipboard` read (≤ 1024 scalars full, else summary; ×2 full;
sensitive, no history/viewer/log/disk).

Exit criteria: unit tests for projection fixtures (blocks, tables, links, list items, nested inline,
password/secret nodes, empty selection), gate predicate over presets × layouts × modes × models
(SM-7), sink queue serialization/latest-wins/stale reply/deadline, `ClipText` has no Debug content,
clipboard read privacy; private-Shell helper tests SM-3..SM-6, W6 ≤ 50 ms, secret canary CH4; `/gate`.

#### S-10 — M15 acceptance: e2e-m8 P1/P2 rows and M15 gates (test-engineer, web-a11y-engineer, perf-engineer)

Owned paths: `bench/e2e/**`, `crates/gorca-bench-web/**` tests, `docs/reports/…-m15-acceptance.md`.
Depends: S-5..S-9, M8/M9 baseline. Deliverable/exit: W4/W5/W6, CH1, SM-3..SM-7 all met and recorded;
`e2e-m8` P0/P1 rows 0 GAP; the `m8_baseline.rs` expected-fail table shrinks to rows tied to
documented browser bugs; Firefox and Chromium private-session runs; chooser/prompt checklists in en
and ru; no live session; no soak. `/gate`.

### M21 (after M22b3; S-14c after S-9; S-16 after owner note or default)

#### S-11 — Review core types and model interface (rust-engineer)

Owned paths: `crates/gorca-core/src/review/{cursor.rs,model.rs,mod.rs,commands.rs,zone.rs,cluster.rs,validity.rs,replay.rs,flat.rs}`
(all review module files in this slice; single writer), ripple compile fixes in
`crates/gorca-core/src/present/**`, `crates/gorca-core/src/commands/mouse.rs`, and
`crates/gorca-core/src/commands/table.rs` (review command rewrites only), existing review tests.

Depends: M22b3; S-1/S-2 (chooser JumpTo later). Deliverable: `ReviewNode`, `ReviewKind::Document`,
`ReviewPos::Document`, `ZoneTarget`, `ReviewLines` trait, `ReviewModel::{Fixed,Doc,Text}` skeleton
(Doc/Text stubs until S-12/S-13), `LineModel` implementing `ReviewLines`, `ZoneAnchor` generalized,
three-kind mode-cycle skeleton with availability rules, existing Geometry/Terminal/mirror behaviour
preserved.

Exit criteria: all existing review tests adapted and green (R1 ≤ 3 ms on hit); trait conformance
suite compiles for `Fixed`; mode-cycle transition table with stubs (Document/Text unavailable until
their slices); no regression in object navigation; `/gate`.

#### S-12 — Document review and document object navigation (web-a11y-engineer)

Owned paths: `crates/gorca-core/src/review/document.rs` (new lazy `DocModel` over `Arc<WebDoc>`),
`crates/gorca-core/src/review/docwalk.rs` (new: `WebDoc` object navigation + `WebJoin` crossing),
`crates/gorca-core/src/review/mod.rs` + `commands.rs` (wiring only; coordinate one merge with S-11
owner), `crates/gorca-core/src/browse/**` only if a small read hook is missing (avoid).

Depends: S-11, M22b2/M22b3. Deliverable: `DocModel` (snapshot, revision validity, lazy line views
through the treap, zones with `ZoneTarget::Doc`, speech through fused doc semantics, RA-1 re-anchor
on revision change), `ReviewKind::Document` entry/exit and RV-3a rules, document object navigation
and join crossing both ways, doc actions (`DocAction::Click` for activate, `DocAction::Focus` for
move_focus), Find over Document via `ReviewLines::search_surface` (S-7), secret nodes excluded from
zones/text? (secret text never spoken as itself; password fields show role/label as in browse).

Exit criteria: unit tests with synthetic `WebDoc` (line access O(log n) content, zones, validity and
re-anchor, mode cycle into/out of Document, doc object nav and join crossing, activate/move focus
dispatch); R2 Document first line p99 ≤ 15 ms / 5 ms; zero IPC on steps (instrumented fake doc);
private Firefox/Chromium document review smoke in S-17; `/gate`.

#### S-13 — Text line source for object review over whole text (rust-engineer)

Owned paths: `crates/gorca-core/src/review/text.rs` (new: `TextModel`, 64-line `AtOffset` window,
prefetch, interaction with `TextState`/`CaretSettled`, fallback), integration hooks in
`review/commands.rs`/`model.rs` (one merge with S-11/S-12 owner), tests.

Depends: S-11; ADR-0007 text state (exists). Deliverable: line commands/top/bottom/start/end/pages/
say-all/cur word/char on text objects via `TextQuery::AtOffset` (TX-2), interactive miss deadline
120 ms, cache hit zero IPC, fallback to flat text on refusal/failure, `caret_follows` TX-3
re-anchoring, `Object{text_line: Some}` positions and `review.where` line/column.

Exit criteria: unit tests with a fake text connector (window hit/miss/prefetch, refusal fallback,
node gone, text change re-anchor, say-all abort on key/speech stop/end); R2 Text first line p99 ≤
15 ms / 5 ms; no hang on a silent app (deadline); `/gate`.

#### S-14 — M4b completion, desktop root and copy marks

Split into three sub-slices; **S-14a** and **S-14b** can run in parallel after S-11/S-12 on
different files (`review/commands.rs` vs `review/desktop.rs`/`objnav.rs`), S-14c after S-14a.

- **S-14a (rust-engineer)** — owned `crates/gorca-core/src/review/commands.rs`,
  `crates/gorca-core/src/commands/table.rs` (M4b command availability and max-press changes),
  `crates/gorca-config/presets/*.toml` (M21 rows), `crates/gorca-i18n/catalog/{en,ru}/**` (M21
  command helps and phrases);
  deliverable: `review.say_all`, `prev/next_page`,
  `above`/`below` (Geometry overlap rule; column rule for other sources), `caret_follows_toggle`,
  `focus_follows_toggle` (+ `report.review_follows`), `start/end_of_selection`,
  `info.read_window`, ×3 phonetic/codepoint via verbaliser, `review.where`, `info.caret_where`,
  `review.move_focus` ×2, `review.next_surface`/`prev_surface`, bindings in four presets (new
  shift+F9? that is 14c; here KP_Delete/shift+Delete/shift+KP_Delete and the max_press 2), en/ru
  catalog entries for these.
  Exit: unit tests over Fixed models for every command and boundary/abort; binding conflict tests
  over four presets; G4 ≤ 1 ms; private GTK/Qt/terminal smoke deferred to S-17; `/gate`.
- **S-14b (rust-engineer)** — owned `review/desktop.rs` (new desktop root,
  surface list, deterministic stacking, `ReviewNode::Desktop` reads and actions), `review/objnav.rs`
  (desktop/doc/mirror effective tree, no IPC for doc lists), `review/commands.rs` dispatch for
  `Desktop` only, `review/next_surface`; deliverable: object nav from any app root to desktop and
  back, surface stepping, desktop `object.current`, Screen unavailable on Desktop, actions no-op
  with "no location". Exit: unit tests synthetic directory + doc/native crossing; desktop root
  invariants; private Shell desktop/Shell object nav in S-17; `/gate`.
- **S-14c (rust-engineer)** — owned `review/marks.rs` (new `CopyMark`, re-anchor, range projection
  through ADR-0034's clipboard queue), `review/commands.rs` (copy command handlers), preset rows
  gorca+F9/F10/shift+F9 and `report.review_marks`; depends S-9a clipboard and S-14a. Exit: marks
  unit tests (set, re-anchor, cross-window refusal, secret drop, empty, copy exact vs projection);
  speech announcement per `report.review_marks`; private-Shell clipboard test; `/gate`.

#### S-15 — Pointer integration per review kind and source (linux-platform-engineer + rust-engineer)

Owned paths: `crates/gorca-connector-atspi/src/fetch/locate.rs` (Document/Text/Desktop rows,
terminal cell targets if missing), `crates/gorca-core/src/review/pointer.rs` (new: target map from
review cursor to `PointTarget`/DocAction, hit-test map back to review cursor),
`crates/gorca-core/src/commands/mouse.rs` (dispatch via `pointer.rs`), `crates/gorca-shell-helper`
only if a helper bug is found (no new method). Depends: S-11..S-14; existing ADR-0025 resolver.

Deliverable: `mouse.route_to_review`, `mouse.review_to_pointer`, `left/right_click_item` and
`review.activate`/`move_focus` rows for Object Node/Doc, Screen/Document positions, Terminal cells,
Desktop (no location), action-first order (DocAction, AT-SPI, then helper pointer), hit-test
deadline 250 ms, cross-surface navigator-to-mouse, no new helper method, no injection without a
user command.

Exit criteria: fake resolver unit tests for every kind/source row and fallback order; R3 private
headless Shell (AT-SPI action sent or pointer button delivered) 50 ms wall / 20 ms; docs action
first test; no live pointer synthesis; `/gate` and `/live-test`.

#### S-16 — Graph seams GV-1..GV-5 and export (rust-engineer)

Owned paths: `crates/gorca-graph/**` (new pure crate: `StablePath`, `NodeFeatures`, `GraphSnapshot`,
`EdgeKind`, `GraphScope`, `GraphLimits`, neutral node-provider trait, builders; no tokio/transport),
`crates/gorca-mirror/src/graph.rs` + `MirrorRead::graph_snapshot`, `crates/gorca-doc/src/web/graph.rs`
+ `WebDoc::graph_snapshot`, `crates/gorca-core/src/review/jump.rs` (new: `ReviewMsg::JumpTo`
handler; hook in `review/mod.rs` merged once with the S-11/S-14a owner), `crates/gorca-daemon/src/graph_export.rs`
+ CLI `gorca debug graph-export`, key
management in daemon state dir (mode 600, never logged, excluded from diagnostics). Depends: S-11
(`ReviewNode`/`JumpTo`), owner note on persistent key (default in ADR).

Deliverable: keyed StablePath computed O(depth) at depth ≤ 12; persistent resolution key + per-run
export key; fixed ≤ 64 B `NodeFeatures` from fused entries with no IPC; CSR `GraphSnapshot`
(Child, FlowNext, LabelledBy, DescribedBy, Controls, FlowsTo, GeomBelow, GeomRightOf) immutable,
epoch/revision tagged, deterministic, bounded by caller `GraphLimits` (default 50 000, truncated
flag); `JumpTo` validation; JSONL export; privacy redaction for sensitive nodes/apps/terminal/X-11;
no Reader path calls a build; no semantic model/vectors.

Exit criteria: G1 snapshot build 10k ≤ 5 ms, 100k ≤ 50 ms on cpu pool (background, recorded); G2
StablePath ≥ 95 % recall across SPA reload/restart fixtures and equality across simulated gorca
restart with the persistent key; G3 canaries 0 bytes in features/snapshot/JSONL, byte-equal export
for same input, 0 raw text, truncated limit deterministic; `JumpTo` tests valid/stale/desktop;
`xtask deps` proves `gorca-graph` has no tokio/transport and no hot-path dependency; `/gate`.

#### S-17 — Parity matrix R4 and R2/R3 measurement (test-engineer, web-a11y-engineer, linux-platform-engineer, perf-engineer)

Owned paths: `bench/parity/**` (new harness), `docs/reports/2026-12-20-parity-matrix.md` (or later
date), private-session test fixtures. Depends: S-11..S-16.

Deliverable: 40 NVDA review/object steps × {GTK3, GTK4, Qt, Electron, Shell, VTE, Firefox,
Chromium} run in a private headless session (private Shell for Shell and pointer), including
Document/Text/Screen/Object, mode cycle, follow toggles, where/caret_where, copy marks, find over
review, pointer routing and clicks. Expected-fail table only for documented toolkit bugs (Gecko
first `DoAction`, Chromium hit-test quirk, GTK4 `GrabFocus`, Qt extents if V-Q1 fails), each with
its probe/report. R2 15 ms / 5 ms, R3 50 ms / 20 ms, R4 0 GAP at P0. No live session, no soak;
results labelled and kept.

#### S-18 — Acceptance, docs and ledger (tech-writer + architect)

Owned paths: `docs/design/modes.md` (§4.3 statuses, three-kind cycle, new commands; architect
updates now), `docs/adr/0034-*.md`/`0035-*.md` status rows on acceptance, `docs/plan/phase-3.md`
ledger, `docs/decisions.md` follow-ups, user-facing checklist. Exit: every slice exit criterion
evidenced in a report; ADR-0034/0035 accepted (with owner answers recorded); M15a/M15/M21 marked
done in the ledger; no open P0 gap without an expected-fail entry and a report.

## 3. Parallel-safe split and shared files

| Group | Slices that may run concurrently | Rule |
|---|---|---|
| G1 | S-1, S-5 | Disjoint crates; S-5 touches helper extension/client and its doc only. |
| G2 | S-2, S-3 (if S-1 exposes message-id placeholders), S-4 starts after S-2, S-5 continues | S-3 owns `gorca-config` and `gorca-i18n/catalog`; S-2 owns core chooser/prompt files; no shared file. Otherwise run S-3 → S-2. |
| G3 | S-7, S-8, S-9a engines; S-9b after S-5 | New files are disjoint (`find/`, `chooser/sources/elements.rs`, `browse/copy.rs`, `clipboard.rs`, daemon `clipboard.rs`). `browse/mod.rs`, `browse/commands.rs`, `commands/table.rs` are single-writer at integration: fixed merge order **S-7 → S-8 → S-9a**; S-9b only daemon/helper client paths. |
| G4 | S-12, S-13, S-14a, S-16 after S-11 | S-12 owns `review/document.rs` + `docwalk.rs`; S-13 owns `review/text.rs`; S-16 owns `gorca-graph` + mirror/doc graph files + core `graph.rs`; S-14a owns `review/commands.rs` (single writer). S-12/S-13 make only additive hook edits to `review/model.rs`/`commands.rs` in one merge with S-11/14a owner; otherwise serialise. |
| G5 | S-14b after S-12; S-14c after S-9a + S-14a; S-15 after S-14 | S-14b owns `review/desktop.rs`/`objnav.rs`; S-14c owns `review/marks.rs`; S-15 owns `review/pointer.rs` + connector locate + `commands/mouse.rs`. S-17/S-18 after merge. |

Never run two slices editing the same file or `Cargo.toml` at once; new crates (`gorca-graph`) and
new files are the preferred way to keep parallelism. One cargo build per agent at a time; source
`. ./env.sh`; watch `free -g` and memory pressure before load/performance runs (below 4 GB available
RAM use `CARGO_BUILD_JOBS=6`).

## 4. Private-session verification

All integration and measurement work follows `/live-test` and `CLAUDE.md`:

- **Unique private session per run**: own dbus-daemon (`dbus-broker-launch` or `dbus-daemon`), own
  a11y bus, own `XDG_RUNTIME_DIR` and Wayland display for headless GNOME Shell 48; temp names carry
  the run id; teardown kills only recorded PIDs or the private process group.
- **Helper v4 and pointer**: private headless GNOME Shell with the extension from `contrib/`,
  private caller binaries for the allow-list tests, never the live helper or live
  `org.gnome.Orca.KeyboardMonitor`; no grabs, no `IsEnabled`/`ScreenReaderEnabled` changes, no
  screen capture on the live session. The live helper is hot-reloaded only by the orchestrator
  (disable/enable, no Shell restart) and only after the allow-list cap is added.
- **Apps**: synthetic AT-SPI apps (`gorca-testkit` / private bus) for 10k-node documents, large
  text, password canaries and terminal transcripts; real GTK3/GTK4/Qt/Electron/VTE/Firefox/Chromium
  in the private session for the parity matrix; fake text/connector hosts for AtOffset failure
  modes.
- **Clocks**: idle (5 min), stall (1 s), RR-1 (2 s), copy deadlines (250/500 ms) are tested with
  injected clocks where the harness supports it; no wall-clock soak is run.
- **Measurements**: host load and CPU governor recorded; failing or noisy results are kept and
  rerun alongside, never overwritten; report files under `docs/reports/` with date, conditions and
  numbers.

## 5. Acceptance summary and open items

- M15a done when S-1..S-4 and S-6 exit (S-4 notification capture may slip to M15 without blocking,
  documented).
- M15 done when S-7..S-10 exit: CH1, W4, W5, W6, SM-3..SM-7, CH4/CH5 and 0 GAP at P0/P1 in
  `e2e-m8`.
- M21 done when S-11..S-18 exit: R2, R3, R4, G1..G4, marks, desktop object nav, pointer rows.
- Open for the owner (non-blocking defaults in the ADRs): ADR-0021 QS-1..QS-3 and QF-5 in
  ADR-0034 §6; persistent vs per-run StablePath key in ADR-0035 §6; helper allow-list adds
  `"clipboard"` on the live session when the owner wants virtual copy there. QF-6 licence remains
  deferred; no pointer permission changes are requested.
