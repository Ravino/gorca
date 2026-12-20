# ADR-0035: Review and object navigation everywhere, pointer integration, and graph seams

- **Status:** Proposed (r1, 2026-12-20). Implementation status (2026-12-21/22): S-11..S-17
  landed: review core types and model interface (`ReviewNode`, `ReviewKind::Document`,
  `ZoneTarget`, `ReviewLines`, `ReviewModel`, lazy `DocRead` hook, three-kind mode cycle);
  lazy document review and document object navigation across `WebJoin`; the `Text` line source
  over a bounded `AtOffset` window; M4b completion, desktop root and copy marks; pointer
  integration per review kind and source (no new helper method or cap); the read-only graph
  seams GV-1..GV-5 (`gorca-graph` crate, `StablePath`, `NodeFeatures`, CSR `GraphSnapshot`,
  `ReviewMsg::JumpTo`, `gorca debug graph-export`); S-17 parity matrix and acceptance fixes
  (commit `8a3303cd`: GTK4 identity retry, text line ranges, offset clamp, activate ancestor
  walk, Screen say-all, desktop root, VTE say-all, NVDA desktop above/below, and one pre-order
  X-11 stream for graph snapshots and stable paths). Final S-17 acceptance on clean `8a3303cd`
  (`docs/reports/2026-12-21-test-engineer-m21-s17-final.md`): R1 p99 2.143 µs, R2 Document p99
  199.725 µs / Text 373 ns, R3 click 6.03 ms wall, G1 10k median 2.404 / p99 3.115 ms and 100k
  median 22.465 / p99 23.511 ms, G2 recall 96.7%, G3 byte-equal 2601 B CLI exports, G4 p99
  0.0007/0.0033 ms, CH4 clean; GTK3 64/64, GTK4 64/64, Firefox 44/44, Chromium 44/44, helper
  world 17/17; VTE (18/21) and Shell (20/22) keep pre-existing gaps; Qt5 is blocked by the
  missing AT-SPI bridge in the Debian package (V-Q1 unmeasured) and Electron is absent. R9
  review fixes in `73109d73` close R9-M1 (cached plaintext fail-closed on `Miss`/`Gone`) and
  R9-M2 (exact `i32::MAX` wire offsets), plus S1/S2/S4; R9-S3 makes the R4 harness write
  `say_all_on_load = false` for Chromium only. R10 review fixes in `980d3d15` correct R9-S2
  (Gecko phantom-expanded line widths count characters of the wire string, R10-M1), clamp wire
  offsets to `WIRE_MAX = i32::MAX - 2` (R10-S2), handle forward/leading zero-width blanks and
  say-all over interior GTK4 blanks (R10-S3) and cover the `pointer_surfaces` merge with a
  regression test (R10-S4); the release-profile `chooser_prompt` test is fixed. The R10-S5
  recheck on clean `980d3d15` (`docs/reports/2026-12-21-test-engineer-r10-recheck.md`) passed
  GTK4 64/64, Firefox/Chromium 44/44, helper 17/17, release R10 regressions and a live Gecko
  astral probe (terminator-free `LINE` range width 4). S-18
  (acceptance/docs) is still pending. Known
  open items: the live `gorca debug graph-export` source is still a fixture seam (daemon control
  request vs fixture seam undecided); the persistent-vs-per-run key split needs owner confirmation
  (§6); cross-node X-11 stream semantics await architect confirmation; terminal copy/lookback
  remain fail-open (R8-S2/S4); no full daemon AT-SPI hit-test round trip was run; the AT-SPI
  connector never sets `pid_is_proxy`; terminal row/column mapping uses the visible-line grid;
  R4-4, R4-7, R5-9, R5-10 and R8-S6 carried items remain open; live GTK4 interior blank replies
  are unprobed (R10-S3); the R10-S4 runtime test was not rerun in the recheck (unit-covered);
  desktop pointer surface caps stay at 64 surfaces / 256 scanned children per app root;
  `graph_export` existing-output mode-600 tightening is minor open. Reports:
  `docs/reports/2026-12-21-rust-engineer-m21-s11.md`, `-s13.md`, `-s14.md`, `-s16.md`,
  `-s17-fixes.md`, `-r9-fixes.md`, `-r10-fixes.md`, `-release-chooser-test.md`,
  `2026-12-21-web-engineer-m21-s12.md`,
  `2026-12-21-lpe-m21-s15.md`, `-s17-helper-fixes.md`,
  `2026-12-21-test-engineer-m21-s17.md`, `-s17-final.md`, `-r10-recheck.md`,
  `-parity-harness-move.md`,
  `2026-12-21-reviewer-r5.md`..`-r10.md`, `2026-12-21-wasm-engineer-r8-graph-fixes.md`; the
  parity harness is tracked in `tests/parity/`. S-3 of the Block 7 plan already added the
  schema-5 `review.*` keys and `browse.selection_model` defaults so later slices do not bump the
  schema again. The ADR stays Proposed until acceptance (S-18).
- **Date:** 2026-12-20
- **Deciders:** architect; owner for the `report.*` fields and the StablePath key note (section 6)
- **Amends:** ADR-0006 (review and object navigation: a third review kind `Document`, a fourth line
  source `Text`, lazy document models, the mode cycle, M4b completion, new commands and bindings,
  desktop/app-root object navigation, pointer targets per source), ADR-0002 (§9.1 find over the
  review model; GV-1..GV-5 graph seams, stable identity, label-memory keying), ADR-0005 (new
  commands and bindings; review context mode words), ADR-0025 (confirms its command names as the
  canonical ones; adds the review-kind/source rows of pointer routing; no new helper method),
  ADR-0021 (copy marks use its `ClipboardSink` and projection rules), ADR-0018 (terminal source
  unchanged; cells are addressed for pointer routing), ADR-0016 (follow toggles as profile keys;
  two new `report.*` keys), ADR-0029/0030 (virtual nodes in object navigation and screen lines),
  ADR-0032 (input profiles, mouse follow seam).
- **Related:** ADR-0003 (doc mirror), ADR-0007 (text/caret, TX-3), ADR-0022/0024 (fused model and
  facts; M22b3 precedes M21), ADR-0034 (ClipboardSink, Prompt/Chooser, find over review),
  `docs/plan/phase-3-features.md` §9 and §10, `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md`
  §3.1/§4.3, `docs/reports/selection-modes-architecture.md`, `refs/nvda/source/review.py:83-190`,
  `refs/nvda/source/treeInterceptorHandler.py:148-175`, `refs/nvda/source/globalCommands.py:1584-1632,1694-1730,4137-4188`.
- **Milestone:** M21. Depends on M15a (chooser), M15 (clipboard/selection), M22b3 (fused object
  navigation), and on V-Q1 for Qt extents; no WIT bump.
- **Supersedes:** the pointer *options* table of `docs/plan/phase-3-features.md` §9.4 where it still
  offers M-D as a fallback; the pointer architecture is ADR-0025's (helper virtual pointer, no
  portal backend).

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-20 | Proposed. Block 7 design for M21: review completeness (ADR-0006 amendment 2) and graph/vector seams (GV-1..GV-5, ADR-0002 amendment). Renumbers the plan's "ADR-0006 amendment 2" to ADR-0035. |

## 1. Context

**Why.** The user requirement of 2026-10-17 is that flat review, object navigation and mouse routing
work at NVDA parity in web content, every GTK/Qt/Electron window, the Shell and the terminal, with
NVDA's numpad and laptop layouts. Review must work everywhere, not only where an AT-SPI geometry
model happened to build. The same layer is the only place a future graph/vector navigator can hang
from, so the data it needs is exposed now, read-only, without building any semantic feature.

**What exists on `main` (verified 2026-12-20).**

- ADR-0006 M4a: one `ReviewCursor { nav: NodeKey, pos: Object | Screen }`; profile and state;
  object navigation over mirror reads with ≤ 3 bounded fetches (OB-1..OB-5); `LineModel` for
  `LineSource::{Geometry, Terminal, Document}`; validity by mirror revision, zone hash and RR-1
  TTL; `review.mode_next/prev` toggle Object ↔ Screen; say-all, page moves, above/below, caret
  follow, selection start/end, copy marks, ×3 phonetic/codepoint (beyond fallback), `info.read_window`
  are declared `Planned` (M4b). `LineSource::Document` exists as a variant only.
- Object navigation walks the mirror per app and never leaves the app root (ADR-0006 §5.2);
  moving to the desktop/app list, desktop root objects, and web-document objects are open.
- Terminal review is ADR-0018 content-anchored and implemented (M6). Text/caret is ADR-0007, whose
  `TextQuery::AtOffset` exists and was always intended for object review over whole texts (TX-2).
- Pointer emulation is ADR-0025, Accepted and implemented as of 2026-10-19: helper v2 Clutter
  virtual pointer (`PointerMove`, `PointerClickAt`, `PointerButton`, `PointerRelease`, `GetPointer`,
  allow-listed pidfd identity), AT-SPI action first for item clicks, `mouse.left_click`,
  `right_click`, `middle_click`, `left_click_item`, `right_click_item`, `left_lock_toggle`,
  `right_lock_toggle`, `route_to_review`, `review_to_pointer`, `say_position`, with MI-1..MI-9,
  MO-4 hold release and MP-1..MP-3 (already implemented; `commands/table.rs` shows them
  `Implemented`). What is missing is that review has only Object/Screen over native nodes, so
  document nodes, text-object positions and desktop roots have no defined pointer target or source.
- The fused model (ADR-0022/0024) carries `SemEntry` (role, flags, name, description, text) in the
  mirror; `WebDoc` carries the document tree, texts and line/character treaps with O(log n)
  navigation; M22b2/b3 translate browse and review presentation to the fused semantics before
  M15/M21 (Phase 3 plan §5). Graph/vector seams do not exist (`StablePath`, `NodeFeatures`,
  `GraphSnapshot`, `JumpTo` are absent).

## 2. Decision

### 2.1 One cursor, three kinds, explicit node identity

```rust
pub enum ReviewNode {
    Node(NodeKey),                            // mirror node
    Doc { doc: DocId, node: DocNodeId },      // document-mirror node
    Desktop,                                  // synthetic desktop root
}
pub enum ReviewKind { Object, Document, Screen }
pub enum ReviewPos {
    Object   { offset: u32, text_line: Option<u32> }, // object review; text_line = line of a Text source
    Screen(Option<FlatPos>),                          // flat lines over Geometry, Terminal or Document
    Document(Option<FlatPos>),                        // browse-document line review
}
pub struct ReviewCursor { pub nav: ReviewNode, pub pos: ReviewPos }
pub struct ReviewOrigin { pub node: ReviewNode, pub from: ReviewFrom }
```

- The cursor is still **one** NVDA-style navigator plus reading position; `kind()` is the variant of
  `pos`. Object, Document and Screen are views of the same cursor, so `RI-1..RI-6` (ADR-0006 §14)
  hold unchanged.
- `Zone.node` becomes `ZoneTarget = ReviewNode` (minus the desktop root); `ZoneAnchor.node`,
  `FlatPos.anchor` and `by_node` indexes are keyed by it. `FlatPos.model: ModelId` carries a new id
  when a document snapshot or text window is rebuilt. Existing Geometry, Terminal and mirror code
  keeps `Node(NodeKey)`; only the type is generalised.
- **Desktop root** is the reserved synthetic node `ReviewNode::Desktop`. It is never written into
  the mirror and never sent to a connector: `NavSource` overlays it for reads. Its children are the
  current surfaces (each app's top-level window roots and the Shell's surfaces, in deterministic
  stacking order from the directory); every surface root's parent is `Desktop`. Pointer actions on
  it have "no location". Screen review of `Desktop` does not exist (RV-5: no cross-window screen).
- **Object identity crossing**: `WebJoin` maps a native `NodeKey` to `(DocId, DocNodeId)` and back
  (`WebJoin::get`, `WebJoin::key_of`). A native document node's first child in object navigation is
  the doc root when a mirror exists; a doc node's parent at the doc root is the native document
  node; doc nodes without a native key (synthetic) still exist and are navigable; any operation
  needing a native key (AT-SPI action, pointer locate) reports "no location" instead of guessing.

### 2.2 Four line sources, one model interface

`LineSource` gains `Text`; all four sources feed one interface so every review command behaves the
same:

```rust
pub trait ReviewLines: Send + Sync {
    fn source(&self) -> LineSource;
    fn line_count(&self) -> usize;                 // known total, or the cached window for Text
    fn line(&self, i: u32) -> Option<LineView>;    // text, zones, placement; cheap on hit
    fn zone_at(&self, i: u32, scalar: u32) -> Option<ZoneRef>;
    fn line_of(&self, target: &ZoneTarget) -> Option<LineRef>;
    fn search_surface(&self) -> Option<SearchRef>; // flat text for find (ADR-0034 §2.5)
}

pub enum ReviewModel {
    Fixed(Arc<LineModel>),   // Geometry, Terminal, and the Text window model
    Doc(DocModel),           // lazy over the live DocRead (section 2.3); no long-held snapshot
    Text(TextModel),         // lazy AtOffset window over one node (section 2.4)
}
```

| Source | Kind | Built from | Validity | Cost on hit |
|---|---|---|---|---|
| **Geometry** | Screen | existing `GeomBuild` (extents, visible lines) | mirror rev + zone hash + RR-1 2 s TTL | zero IPC |
| **Terminal** | Screen | existing ADR-0018 screen snapshot (content-anchored) | snapshot generation | zero IPC |
| **Document** | Screen and Document | `DocRead` snapshot (`Arc<WebDoc>`), lazy line view | document revision equality | zero IPC |
| **Text** | Object (`text_line: Some`) and Screen fallback for a text-only surface | `TextQuery::AtOffset` lines in a 64-line window per navigator | node alive + text generation; re-anchor by line hash | zero IPC in window, one fetch on miss |

- **Source selection for Screen.** Terminal surfaces use `Terminal`. A surface with a live document
  mirror (the active browse document for the surface, or the sole top-level document under it in
  `WebJoin`) uses `Document`; otherwise Geometry. This is the Electron/Chromium rule of RV-3: a web
  document is reviewed from its mirror even when the native tree is thin, and an Electron window
  whose content is not a document falls back to geometry. A multi-document surface picks the
  document containing focus, else the one under the pointer, else the first visible top-level
  document.
- **Words and characters** in every source use `gorca-text` segmentation (TU-1..TU-4), so review of
  a web line, a terminal row, a dialog line and a text object moves identically (RV-2). ×2 spells
  and ×3 uses the phonetic/code-point verbaliser (TX-1; M3/M13).
- **Speech identity.** Every source speaks through the same presentation pipeline (ADR-0022) with
  Reason::Review and the existing `ReportFlags`: a Document line is composed from the doc node
  semantics exactly as browse composes it; a Text line from the node's text lines; a geometry line
  from its zones. There is no second wording for review.

### 2.3 Document review (lazy over `WebDoc`)

- Entering `ReviewKind::Document` records the document's `DocRead` handle and revision — no IPC, no
  model build, no long-lived `Arc<WebDoc>` (holding one across commands would force the mirror
  writer onto its clone fallback on every page update). The cursor starts at the browse cursor's
  flat position (from Browse) or at the navigator's doc node (from Object on a doc node), else at
  document start.
- `DocModel` holds `{ doc: DocId, app: AppId, surface: NodeKey, read: DocRead, seen_rev: u64,
  model: ModelId }`. Each command reads the current document inside `DocRead::with` for the
  duration of that call (no await inside) and produces lines, line text and zones on demand through
  the existing treap (`line_of`, `line_range`, `read_text`, `offset_of`/`at_offset`,
  `subtree_text_range`): O(log n) plus the line's own text. The Reader caches the current
  `LineView` (one line, its `Arc<str>` and zones) so a held command is a hit; there is no eager
  materialisation of a 100k-node document. At most the current line view survives a revision
  change, and any cached line is dropped as soon as the revision differs.
- A **zone** on a document line is `ZoneTarget::Doc` for a doc node's text or whole object, with
  `ZoneKind::{Text, Object, Name}` as on other sources. Rendering text uses the doc node semantics
  (M22b2) so a heading, link, form field or table cell is spoken as in browse.
- **Validity** is revision equality against the live document: if `doc.revision() == model.seen_rev`
  the cached line view is valid with no IPC and no hash check. When the revision differs, the
  position re-anchors on the next command by `(doc node, text offset, line hash)` (RA-1) — the
  node's new line if it survives, otherwise the line nearest the anchored offset — and `seen_rev`
  and the line cache are updated. Document close or navigation to another document makes Document
  unavailable (section 2.5).
- **Document object navigation** walks `WebDoc` parents/children/siblings and the `WebJoin` boundary
  (§2.1), with zero IPC. `object.current`, parent/child/sibling/flow moves, `review.activate`,
  `review.where` work over doc nodes as over native ones; `review.activate` uses `DocAction::Click`
  (then ancestors, NVDA GC:1862-1903).
- `review.next_surface` (new, gorca-specific, unbound in presets) moves the cursor to the next
  surface's root in the same kind when available (Document on a web surface, otherwise Object or
  Screen), wrapping once; `review.prev_surface` is its shift. It is the surface step RV-5 allows in
  place of cross-window screen review.

### 2.4 Text source: object review over whole text

- When the navigator is a text-bearing node (its connector capabilities include a text interface)
  and the kind is Object, line commands (`prev/cur/next_line`, `top`, `bottom`, `start/end_of_line`,
  pages, say-all) read the node's **Text** model instead of the single-line presentation string:
  `LineSource::Text`, `ReviewPos::Object { offset, text_line: Some(i) }`.
- `TextModel { node, app, surface, generation, base_line: u32, base_offset: u32, lines:
  Vec<TextLine>, total: Option<u32>, cache: ModelId }` fetches `TextQuery::AtOffset { node, offset,
  granularity: Line }` (TX-2) with `BudgetClass::Prefetch` for neighbours and the responsive class
  for a miss the user is waiting on. The window holds 64 lines around the position (the existing
  TX-2 bound); a move inside it is zero IPC, a move past either edge requests the adjacent window and
  prefetches the other side. The first line on entering is fetched once; if the connector refuses
  `AtOffset` or the call fails, the model silently falls back to the node's flat presentation text
  (M4a behaviour) and marks the node as not text-capable for this navigator, so a broken app never
  traps line commands.
- Lines have scalar ranges in the node; word/character moves and `cur_*` read from the cached line
  text with `gorca-text`; `start/end_of_selection` uses `TextQuery::Selections` (section 2.7).
  `review.say_all` walks lines forward through the window, fetching the next window as it reaches
  the edge, and stops at the end, on any user key, mode change or `speech.stop` — no time cap.
- **Failure modes.** Node gone → navigator revalidates as in ADR-0006 §13 (nearest live ancestor or
  surface root). Text changes (typing) while reviewing: a `TextMsg::CaretSettled` re-anchors when
  `review.caret_follows` is on (TX-3), otherwise a text-changed event invalidates the window and the
  next command fetches around the current line anchor. A missed deadline speaks the node's flat
  text line or "not responding" per ADR-0006 (OB-4 style), never nothing.
- A single-text surface (a terminal-less text view with no geometry) may use Text as its Screen
  source when Geometry has no usable extents; this is only a fallback and never replaces Terminal
  or Document.

### 2.5 Mode cycle, follow rules, defaults

- `review.mode_next` / `review.mode_prev` cycle **Object → Document → Screen → Object** (reverse for
  prev), skipping kinds that are unavailable: Document is unavailable with no document mirror for
  the current surface; Screen is available for any surface with a model source (Geometry as last
  resort), and unavailable on `Desktop`. If the current kind becomes unavailable (document closed,
  navigated away, navigator moved to a non-document node), the cursor falls back to Object (or
  Screen if it came from Screen) and no extra failure sentence is needed beyond the speech of the
  new position.
- **RV-3a rules** (NVDA `review.py:83-190`, `api.py:317-354`, `treeInterceptorHandler.py:148-175`):
  - entering Review from Browse starts in Document when a document mirror exists, else Screen;
  - a caret move inside browse mode switches Review to Document;
  - entering Focus mode with `review.focus_follows` on forces Object;
  - `review.to_focus` returns to the base mode (existing);
  - an unavailable kind is skipped by the cycle and never entered by a follow.
- **Kind announcement.** Switching kind speaks the kind name ("object review", "document review",
  "screen review") and optionally plays the mode cue through the existing `sounds.mode` path (word,
  cue, both, off), attached to the first line spoken; no parallel setting and no new report field.
- **Follow toggles** (per-profile keys, RV-4): `review.focus_follows` (default on),
  `review.caret_follows` (default on), `review.simple` (default on), `review.mouse_follows` (default
  off; seam only, Phase 4). `review.focus_follows_toggle` (gorca+7) and
  `review.caret_follows_toggle` (gorca+6) flip the effective value for the profile/session exactly as
  the existing setting toggles do, and announce the new state governed by `report.review_follows`.
  Deferred follow events while Chooser/Prompt is open are applied once on close (ADR-0034 §2.1).
- **Plain object review** (`review.simple = false`) walks the raw mirror/doc tree, including layout
  nodes, unchanged in behaviour.

### 2.6 Object navigation on every surface

- **Web documents.** With a live doc mirror, object navigation uses the `WebDoc` tree lazily (no
  IPC); with no mirror (a browser whose document is not mirrored, or the browser chrome) it walks
  the mirror. Crossing the document boundary uses `WebJoin` both ways (§2.1). `object.next/prev` and
  in-flow moves are pre-order over the effective tree (doc tree inside the document, mirror outside).
- **Desktop and apps.** From an app root, `object.parent` reaches `ReviewNode::Desktop`;
  `object.first_child` / `next` / `prev` on the desktop walk surfaces; `object.current` says
  "desktop"; `object.first_child` on a surface root gives its first window root; `review.to_focus`
  on `Desktop` goes to the focused object; Screen kind on Desktop is unavailable. Moving across
  surfaces is object navigation only; screen review remains one surface at a time (RV-5).
- **Every surface** means: GTK3/GTK4 windows and dialogs, Qt windows (V-Q1), Electron/Chromium
  (document mirror or native tree), Firefox (document mirror; chrome via native tree), the Shell
  (native Shell tree; geometry with stage-coordinate normalisation), VTE terminals (native tree;
  terminal content via Terminal source), and the desktop root. A surface whose mirror has no
  children yet still yields its root object so the user is never in a cursor with no object.
- **Actions** in object review: `review.activate` tries the current node's action, then walks up
  ancestors (NVDA GC:1862-1903): doc node → `DocAction::Click`; native node → AT-SPI action; text
  node → Text action; if none, "no action". `review.move_focus` tries, in order: `DocAction::Focus`
  for doc nodes; `Component.GrabFocus` (when the connector reports support); `Action` "activate"/
  "focus" on the nearest focusable ancestor; `Text.SetCaretOffset` for text nodes; finally the
  ADR-0025 action-first item click when mouse emulation is enabled and a pointer target exists.
  Its **×2 press** moves the caret to the review position (NVDA `review.updateCaret`):
  `Text.SetCaretOffset` at the review offset in a text object, the browse cursor in Document, the
  virtual cursor in Browse; otherwise boundary word "no editable". `review.to_focus` in Document
  moves focus into the document at the review position (via browse cursor and `DocAction::Focus` on
  the node when focusable).
- The navigator never leaves the desktop root; `review.to_focus` returns to the focused surface.

### 2.7 M4b completion, new commands and bindings

All commands below become `Availability::Implemented`; the presets already bind most of them
(`crates/gorca-config/presets/*.toml`). New bindings are conflict-checked against all four presets.

| Command | Behaviour | Desktop / laptop binding |
|---|---|---|
| `review.say_all` | speak from the cursor to the end of the current model (Text/Document/Screen) or through the object's full text lines; chunked per line, epoch-cancelled, aborts on any key, mode change or `speech.stop`; no time cap | KP_Add / gorca+Shift+A (existing) |
| `review.prev_page` / `next_page` | move one page of lines (25 lines, the browse page constant) within the model; boundary word at the ends | gorca+Prior/Next / gorca+Shift+Prior/Next (existing) |
| `review.above` / `below` | Geometry: previous/next line zone with the largest x overlap (ADR-0006 §11); Terminal/Document/Text: previous/next line at the same scalar column, clamped; Object without a line model: boundary word | NVDA desktop `gorca+alt+kp_left/right`; Orca presets (desktop `gorca+kp_left/right`, laptop `gorca+ctrl+j/l`); NVDA laptop unbound |
| `review.start_of_selection` / `end_of_selection` | move the cursor to the start/end of the current selection: `TextQuery::Selections` in a text object, virtual selection in Document/Browse; boundary "no selection" when none | gorca+Alt+Home / End (existing) |
| `review.caret_follows_toggle`, `review.focus_follows_toggle` | flip the follow setting; state announced per `report.review_follows` | gorca+6 / gorca+7 (existing) |
| `review.copy_mark` | set the copy start mark at the review cursor (in memory, per surface) | gorca+F9 (existing) |
| `review.to_mark` | move the review cursor to the start mark, re-anchored like RA-1; "start mark is gone" if invalid | **gorca+Shift+F9** (new) |
| `review.copy` | copy the text from the start mark to the cursor through the ADR-0034 clipboard path (section 2.8) | gorca+F10 (existing) |
| `info.read_window` | say-all over the Screen model from the top of the surface; in Document kind over the document from its top; abort rules as say-all | gorca+B (existing) |
| `review.where` (×2) | report the review location: "line 3, column 12" on a line source; "object at 40 % of the window" from bounds (no bounds: "no location"); ×2 adds surface/window and, in Document, page title | **gorca+Shift+KP_Delete** / **gorca+Shift+Delete** (new) |
| `info.caret_where` (×2) | report the caret/focus location the same way, from Text caret offsets or focus bounds | **gorca+KP_Delete** / **gorca+Delete** (new) |
| `review.move_focus` ×2 | move the caret to the review cursor (section 2.6) | existing chord, max press 2 |
| `review.next_surface` / `review.prev_surface` | step the cursor to the next/previous surface root, wrapping once | unbound, in command list |
| `review.activate`, `review.to_focus`, `review.toggle` | existing, extended to Document/Text/Desktop as above | existing |

- `review.where` and `info.caret_where` are explicit command answers (like `info.where_am_i`), not
  automatic fields, so they have no `report.*` key; boundary/failure sentences ("no location", "no
  editable", "start mark is gone") are primary outcomes and exempt. The two new automatic
  announcements are report fields:

| Key | Default | Field | Quick toggle |
|---|---|---|---|
| `report.review_follows` | `true` | "caret follows review on/off", "focus follows review on/off" after the toggle | `report.review_follows_toggle` |
| `report.review_marks` | `true` | "copy start mark set", "moved to start mark" | `report.review_marks_toggle` |

  Both are bool, global and per-profile (ADR-0016), bundled in the four presets; off silences only
  the phrase. Kind names on mode change follow `sounds.mode`, not a report field.

### 2.8 Copy marks and selection review

- The **start mark** `CopyMark { surface, app, target: ZoneTarget, offset: u32, line_hash: u64,
  model: Option<ModelId> }` is in memory only; it is dropped when its app or surface goes away, and
  replaced by a new `review.copy_mark`. No mark content is logged; it holds an anchor, never text.
- `review.copy` builds the range between the mark and the current cursor in reading order (min to
  max, including the character under the cursor at the far end). Same surface/source only: a mark in
  another window gives "start mark is in another window"; in Document the range is over the doc
  snapshot, in Geometry/Terminal over line zones, in Text over the text object's offsets. The text
  is projected with the same rules as ADR-0021 `CopyProjection`/ADR-0034: block boundaries become
  newlines, secret nodes and X-11 lines are dropped, nothing is copied from a sensitive field, and
  empty result says "nothing to copy" with no sink call. Copy goes through the one `ClipboardSink`
  queue (500 ms deadline, one in flight, latest wins); "copied" per `editing.announce_clipboard`.
- `review.start_of_selection`/`end_of_selection` only move the cursor to the current selection's
  ends; they never modify the application's selection. In Document they use the browse virtual
  selection (`VRange`); in Text the app's `TextQuery::Selections`; in other sources there is no
  selection and the boundary word is spoken.

### 2.9 Pointer and mouse integration (ADR-0025 remains the design)

- **Canonical names are ADR-0025's**, already implemented. The features table's aliases map onto
  them and no duplicate commands are added:

| Features §9.2 name | Canonical command (ADR-0025) |
|---|---|
| `mouse.to_navigator`, `mouse.to_review` | `mouse.route_to_review` |
| `mouse.navigator_to_mouse` | `mouse.review_to_pointer` |
| `mouse.left_lock`, `mouse.right_lock` | `mouse.left_lock_toggle`, `mouse.right_lock_toggle` |
| `mouse.left_click`, `right_click` | same (implemented) |
| `mouse.tracking_toggle` | Phase 4 seam only (`review.mouse_follows` key reserved) |

- **Pointer target for every review position** (`mouse.route_to_review`), using the ADR-0025
  resolver and helper v2 virtual pointer; AT-SPI action first, pointer only when there is no action
  or the user asked for a real pointer:
  - Object `Node`: node centre, or character/cell offset for `Object{text_line/offset}` on a Text
    source (`BackendOp::Locate { node, offset }`), existing behaviour;
  - Object `Doc`: map through `WebJoin::key_of` to a native key and locate there; synthetic doc
    nodes have "no location";
  - Screen/Document `FlatPos`: resolve the zone at the position — mirror zone → locate node/offset;
    doc zone → join then locate; text zone → locate offset; geometry zone uses its existing rect;
  - Terminal: row/column cell rectangle from the terminal model plus surface extents, mapped to the
    surface-relative point the resolver already produces;
  - `Desktop`: "no location"; never injects at stage coordinates for it.
- **Position from pointer** (`mouse.review_to_pointer`): the helper gives the window and
  window-relative point (`GetPointer`); gorca hit-tests that surface with
  `Component.GetAccessibleAtPoint(WINDOW)` (250 ms deadline). The hit node becomes the navigator:
  Document kind maps a hit native node through `WebJoin::get` to its doc node; Object kind uses the
  native node (or doc node when in a document); Screen kind moves to the line/zone under the point
  (bridge to the surface's model, switching surfaces if the pointer is over another window, within
  the one-surface rule); Terminal maps the point to row/column. A hit on Shell UI resolves the Shell
  surface. If hit testing times out or returns nothing, the position is unchanged and "no location"
  is said (failure text).
- **Clicks and activate.** `mouse.left_click_item`/`right_click_item` keep the ADR-0025 order
  (application action first, pointer fallback, one `ScrollTo` retry for item clicks). For doc nodes
  the "application action" is `DocAction::Click` for left click and, for right click, the joined
  native node's `ContextMenu` action (DocAction has no context-menu operation); if neither exists,
  the pointer fallback locates via the join. `review.activate` on a doc node is `DocAction::Click`
  then ancestors. The helper's 125 s hold backstop, MI-1..MI-9, MP-1..MP-3 apply unchanged; locked
  buttons still announce on focus change and release on focus-window change, `speech.stop` ×2 and
  restart.
- **No helper change** for M21: v2 pointer methods and the v3 activate cap are what exists; the v4
  clipboard additions belong to ADR-0034. No portal or remote-desktop backend is built (ADR-0025
  §8). All pointer tests run on a private headless Shell only.

### 2.10 Graph and vector seams (GV-1..GV-5, no semantic model)

Phase 3 builds **no** semantic/vector feature and no graph actor. It exposes read-only data and a
jump entry point so a later feature can be added without touching the core. The concrete contract
follows `docs/plan/phase-3-features.md` §10 and the math report §3.1/§4.3:

```rust
// new pure crate gorca-graph (no tokio, no transport); types used by mirror and doc adapters
pub struct AppStableId(/* env: desktop id, else exe basename */);
pub struct SurfaceSig { pub app: AppStableId, pub role: u16, pub name_hash: u64 }
pub struct StableStep { pub role: u16, pub index: u16, pub name_hash: u32 } // index among same-role siblings
pub struct StablePath { pub app: AppStableId, pub surface: SurfaceSig,
                        pub depth: u8, pub steps: [StableStep; 12] }

pub struct NodeFeatures {                 // fixed record, target <= 64 bytes inline
    pub role: u16, pub flags: u16,        // SemRole code, SemFlags/StructState bitset
    pub depth: u8, pub sibling_index: u16, pub child_count: u16,
    pub name_len: u16, pub desc_len: u16, pub text_len: u32,
    pub name_hash: u64, pub desc_hash: u64, pub stable_hash: u64,
    pub toolkit: u8, pub app_class: u32, pub sem_rev: u32,
    pub bounds: Option<[i16; 4]>,         // surface-relative, only when already in the mirror; no IPC
}
pub enum EdgeKind { Child, FlowNext, LabelledBy, DescribedBy, Controls, FlowsTo, GeomBelow, GeomRightOf }
pub struct GraphSnapshot {
    pub scope: GraphScope, pub built_at: Instant, pub epoch: Epoch, pub revision: u64,
    pub nodes: Arc<[NodeFeatures]>,
    pub edge_offsets: Arc<[u32]>,         // CSR, len nodes + 1
    pub edge_targets: Arc<[u32]>,
    pub edge_kinds: Arc<[EdgeKind]>,
    pub truncated: bool,                  // over the caller's limits
}
pub struct GraphLimits { pub max_nodes: usize, pub include_geometry: bool } // default max_nodes 50_000
pub enum GraphScope { Surface(NodeKey), Document(DocId), Desktop } // NodeKey = the surface root (ADR-0006)
pub enum JumpReason { Find, Graph, Extension, Test }
pub struct JumpTarget { pub scope: GraphScope, pub node: ReviewNode, pub offset: Option<u32> }
```

- **GV-1 Stable identity.** `StablePath` is computed in O(depth) from the current tree (mirror or
  `WebDoc`) by walking parents: role, same-role sibling index and a name hash per step, capped at
  12 steps (a deeper node keys on its first 12). Steps below a secret node hash nothing (`0`).
  Name hashes for **resolution** use a persistent random install key stored under the state
  directory (`mode 600`), so `StablePath` equality survives a gorca restart and feeds ADR-0002 label
  memory; the key never leaves the daemon. Every hash placed in `NodeFeatures` or in an export is
  recomputed with a **per-run** key, so exported data does not carry the persistent key's hashes and
  cannot be correlated across runs (clarifies GV-5; section 6 notes the trade-off for the owner).
  Best-effort app-restart recall: a path matches when all steps and the surface signature match;
  the graph export test measures the ≥ 95 % recall target on SPA reload/restart fixtures.
- **GV-2 Feature record.** Extracted from the fused `SemEntry` in the mirror (or the doc node's
  semantics) with **no IPC**: role, state/flags bitset, name/description lengths and keyed hashes,
  text length, depth, child count, sibling index, surface-relative bounds only when the mirror
  already has them, toolkit and app class (connector-reported, not guessed), `sem_rev`. Vectors and
  embeddings are not here; text itself is not stored.
- **GV-3 Snapshot API.** Read-only:
  - `MirrorRead::graph_snapshot(&self, surface: NodeKey, limits: GraphLimits) -> GraphSnapshot`
    (native mirror subtree rooted at a surface node) implemented in `gorca-mirror` using
    `gorca-graph`;
  - `WebDoc::graph_snapshot(&self, limits: GraphLimits) -> GraphSnapshot` for a document snapshot
    (`Document` scope), and a `Desktop` scope joining surface roots.
  Edges: `Child` from the tree; `FlowNext` to the pre-order successor; relation edges from the
  mirror's relations (`LabelledBy`, `DescribedBy`, `Controls`, `FlowsTo`); `GeomBelow` and
  `GeomRightOf` between adjacent zones/lines when bounds are known (nearest by vertical then
  horizontal overlap; viewport-sized work only). CSR with `u32` indices; deterministic order (pre-
  order node indices, edges sorted by `(from, to, kind)`); immutable `Arc`; tagged with scope,
  revision and epoch. Building is pure CPU over an existing snapshot and is **never called on the
  Reader**: callers (the debug CLI now; a future feature actor) run it on the cpu pool. The
  call-size sanity limit is `max_nodes` (default 50 000, caller-supplied); over it the snapshot is
  truncated at a deterministic pre-order boundary with `truncated = true` — a limit on one
  snapshot, never on navigation.
  - `gorca debug graph-export [--scope surface:<id>|doc:<id>|desktop] [--format jsonl]` writes the
    snapshot as JSONL (one node line, one edge line, deterministic byte-equal for the same input)
    to stdout or a file; it is read-only and runs in a short-lived process path, not in the Reader.
- **GV-4 Jump target.** `ReviewMsg::JumpTo { target: JumpTarget, why: JumpReason }` (delivered as
  `ReaderMsg::Review`) moves the review cursor (and browse cursor for a Document target) to a node/offset after validating
  that the surface/document and node still exist; invalid targets are dropped with no speech (a
  feature that asked is responsible for its own result speech). `Mode::Chooser` is the result UI:
  future candidates are a Chooser source whose Enter emits `JumpTo`; no new UI code. No semantic
  feature, index, embedding or `VectorIndex` is built in Phase 3.
- **GV-5 Privacy.** Canary rule: no text, name or description of a sensitive node, of an X-5
  sensitive app, or of terminal content (with X-7 off or matching X-11) is present in any
  `NodeFeatures`, `GraphSnapshot` or JSONL export — such records carry zero hashes and zero
  lengths and a redacted bit; role/structure may remain for navigation. No raw text is ever stored
  in a snapshot or export (hashes, lengths, geometry only). Exported hashes use the per-run key.
  Tests plant canaries in a password field, a terminal line, an X-5 app and an X-11 prompt and scan
  every output for zero canary bytes.

### 2.11 Toolkit gaps as data (RV-3)

The core never branches on a toolkit name; the connector reports capabilities and coordinate
spaces as data, exactly as `SourceCaps`/`BackendOp::Locate` do in ADR-0025:

| Toolkit / surface | Reality | Handling |
|---|---|---|
| GTK4 editables and many widgets | no `GetRangeExtents` for text (F-3); `GrabFocus` NotSupported | Text source via `AtOffset`; Screen falls back to Text for text-only surfaces; `move_focus` falls through to ancestors / SetCaretOffset / pointer |
| GTK3 / GTK4 windows, dialogs | window-relative extents, geometry works | Geometry source; existing `GeomBuild` |
| Qt | `GetExtents(WINDOW)` support to verify (V-Q1); missing extents degrade to tree order | connector reports extents availability; geometry uses tree order when > 50 % missing (GX-2); object navigation always works |
| Electron / Chromium | device-pixel child rectangles (connector quirk already in ADR-0025 locate); thin native tree when no doc mirror | Document source when a mirror exists, else Geometry; Chromium hit-test quirk stays in the connector locate/resolve path |
| Firefox | rich document mirror; Gecko `DoAction` first-press quirk (ADR-0025 §15.2) | Document source; object navigation on doc tree; action-first quirk stays documented, no retry that could double-toggle |
| Shell (St) | stage coordinates are global; Shell app extents may be stage-based | connector normalises to surface-relative (subtract the surface's own extents origin) and reports `CoordSpace::Stage`; geometry and pointer targets are surface-relative; Desktop/Shell objects walk the Shell tree |
| VTE terminal | terminal screen snapshot; cells from terminal grid | Terminal source unchanged (ADR-0018); pointer cell rects from model + extents |

### 2.12 Failure modes, cancellation and invariants

- **At most one review operation pending** (RS-1); results arrive by message with req/epoch and are
  dropped when stale (RS-2/RS-3). Document and Text hits, object navigation over doc/mirror and
  copy-mark anchoring are synchronous and never suspend; cold Text windows and review builds run
  off the Reader under the existing Interactive deadline (120 ms) and Prefetch class, degrade to
  flat text per §2.4, and never block.
- **Backpressure.** Held keys coalesce to the latest move and speak only the final position;
  `say_all`/`read_window` push one line at a time through the normal speech lane and stop when the
  epoch changes or speech is cancelled; there is no queue of pending lines. Graph snapshot builds
  are not on the Reader path and are replaced latest-wins by callers.
- **Invariants.**
  - RE-1 one cursor, three kinds; `kind()` is the position variant; mode cycle skips unavailable
    kinds; fallback never leaves the user without a cursor.
  - RE-2 Document and Text hits are zero-IPC; Document validity is revision equality; Text validity
    is node alive + text generation; Geometry/Terminal validity unchanged.
  - RE-3 coordinates never leave a surface: connector normalises to surface-relative; desktop root
    and cross-window screen review have no pointer or line model.
  - RE-4 object navigation crosses `WebJoin` at document boundaries and reaches `Desktop` from any
    app root; it never asks a connector for a child list it already has in `WebDoc`.
  - RE-5 pointer actions are ADR-0025's: AT-SPI/DocAction first, helper pointer only as fallback or
    on explicit request; no injection without a user command (MI-1); no helper method added here.
  - RE-6 graph snapshots are read-only, immutable, bounded by the caller's limit, deterministic,
    keyed/redacted as in GV-5; no text bytes in a snapshot; no semantic model exists.
  - RE-7 new automatic speech is a `report.*` field (`report.review_follows`, `report.review_marks`)
    or uses the existing `sounds.mode` path; toggling a field never changes behaviour.

## 3. Alternatives considered

| Alternative | Why not |
|---|---|
| Separate review cursors per kind, or separate flat/object cursors (NVDA has a navigator object and a review position) | One cursor with an explicit `ReviewPos` and `ReviewNode` keeps RI-1..RI-6, one re-anchoring rule, one keymap and one pointer target; NVDA's `review.py` semantics are reproduced as kinds of the one cursor. |
| Eager Document `LineModel` built on entering Document (walk all nodes, collect zones) | Hundreds of milliseconds and megabytes on 100k-node documents; the `WebDoc` treap already answers line queries in O(log n). Lazy snapshot is O(1) to enter (R2). |
| Document review through AT-SPI text/selection/extents | Slow, toolkit-dependent, and impossible where the mirror is richer than the native tree (synthetic nodes, windowless Chromium); the snapshot is in memory. |
| `Text` source via `GetText` whole-text window instead of `AtOffset` lines | Gets the toolkit's own line boundaries, which is what a user sees; `GetText` loses wrapping and line semantics and can be several MB. `AtOffset` is the contract TX-2 already reserved. |
| Cross-window screen review (NVDA Windows display model) | No Wayland global display model; RV-5 keeps screen review per surface and adds object navigation across surfaces, `review.next_surface` and the desktop root instead. |
| Pointer design repeated here (M-B helper, M-D portal fallback) | ADR-0025 already decided and implemented it; splitting the design across two ADRs would create two owners for the same guards. This ADR only defines the review-kind/source rows of the existing resolver. |
| Build a graph store/actor, embeddings or a vector index now | Phase 3 has no semantic consumer; an actor would be dead weight and a privacy surface. Read-only snapshots and `JumpTo` are exactly the seams the Phase 4 feature needs; nothing else is added. |
| Per-session key for **all** hashes including `StablePath` | It would break ADR-0002 label memory and stable identity across gorca restarts. Persistent install key for resolution, per-run key for records/exports is the split that keeps both promises. |
| Include text or raw names in exports to help research | Violates GV-5 and the canary rule; lengths + keyed hashes + geometry are enough for graph research, and a user-run export can still count features. |

## 4. Consequences

- **Review module.** `crates/gorca-core/src/review/` changes: `cursor.rs` (`ReviewNode`,
  `ReviewKind::Document`, `ReviewPos::Document`, `ZoneAnchor` target), `model.rs` (`LineSource::Text`,
  `ZoneTarget`, `ReviewLines`, `ReviewModel`, `DocModel`/`TextModel`), `commands.rs` (three-kind
  cycle, new commands, desktop/doc dispatch), `objnav.rs` (doc tree + desktop root + `WebJoin`
  crossing, fused `SemEntry` source after M22b3), `validity.rs`, `cluster.rs`, plus new
  `document.rs`, `text.rs`, `desktop.rs`, `graph.rs` (Reader side `JumpTo`). `commands/mouse.rs` and
  the connector `fetch/locate.rs` gain the Document/Text/Desktop rows; `models` in tests follow.
- **Commands/config/presets.** New commands `review.where`, `info.caret_where`, `review.to_mark`,
  `review.next_surface`, `review.prev_surface`; `review.move_focus` max_press 2; M4b commands flip
  to `Implemented`; bindings listed in §2.7 added to all four presets (new delete and Shift+F9
  chords; unbound surface commands listed in the command list). `gorca-config` gains
  `report.review_follows`, `report.review_marks` (with toggles) and the profile keys
  `review.focus_follows`, `review.caret_follows`, `review.simple`, `review.mouse_follows`; one
  schema bump serialized per CF-8 (shared with ADR-0034's config slice). Catalogs en/ru get the new
  command helps and phrases.
- **Graph crate.** New pure crate `crates/gorca-graph/` (types and builders over a neutral node
  provider; no tokio/transport). `gorca-mirror` gains `MirrorRead::graph_snapshot`; `gorca-doc`
  gains `WebDoc::graph_snapshot`; `gorca-core` gains `ReviewMsg::JumpTo`; the CLI gains
  `gorca debug graph-export`. Persistent install key management lives in the daemon state dir
  (mode 600, created once, never logged, excluded from diagnostics bundles). No dependency from the
  Reader or any hot path into graph building.
- **ADR-0006 / ADR-0002 / ADR-0005.** Amended by this ADR; their section numbers stay valid where
  not contradicted (ADR-0006 plug-in points TX-2/LS-2 are now implemented as written; TX-3 lands
  here). `docs/design/modes.md` gains §4.3 status changes, the three-kind cycle and the new
  commands/bindings (shared with the ADR-0034 update).
- **Dependencies and ordering.** M22b3 (fused review/object nav) precedes this work; M15's
  clipboard sink precedes copy marks; M15a precedes the `JumpTo` chooser use. V-Q1 (Qt extents)
  and the parity matrix decide whether a Qt row is a gap or a documented toolkit bug, not the core
  design.
- **Risks.** `AtOffset` behaviour differs across toolkits (GTK3, GTK4, Gecko, Qt); the fallback to
  flat text is the safety net and R-parity will show where the floor is. Document line zone
  construction must stay O(line) and not walk the whole tree per key — the adapter caches the
  current line and uses treap boundaries. Gecko/Chromium first-action quirks remain documented
  expected-fails, not retries. The persistent StablePath key adds one small state file; the owner
  may prefer per-run keying (section 6). Notification/source work from ADR-0034 is independent.

## 5. Metrics, gates and tests

| Id | Stimulus → end | Target / ceiling | Scope |
|---|---|---|---|
| **R1** (have) | review step on a valid model → SPEAK | 3 ms p99 | all sources on hit |
| **R2** | `review.mode_next` to Document or to Text → first line spoken | 15 ms / 5 ms | M21 |
| **R3** | `mouse.left_click` on the navigator → AT-SPI/DocAction sent or pointer button delivered (private Shell) | 50 ms wall / 20 ms | M21 (existing ADR-0025 gate) |
| **R4** | review parity matrix: 40 NVDA review/object steps × {GTK3, GTK4, Qt, Electron, Shell, VTE, Firefox, Chromium} | 0 GAP on P0 rows; expected-fail only for documented toolkit bugs | M21 |
| **G1** | `graph_snapshot` 10k nodes / 100k nodes on cpu pool | ≤ 5 ms / ≤ 50 ms (background; never on Reader) | GV seam |
| **G2** | StablePath recall on SPA reload/app-restart fixtures | ≥ 95 % of surviving logical nodes; O(depth) per node | GV-1 |
| **G3** | JSONL export canary + determinism | 0 canary bytes (password, X-11, X-5, terminal X-7 off); byte-equal for same input; 0 raw text | GV-5 |
| **G4** | `review.where` / `info.caret_where` calculation on a held line | ≤ 1 ms gorca-side | M21 |

**Unit tests.** `ReviewLines` conformance suite run against all four sources (line access, zone
lookup, word/char spans, anchors, line_of, search surface); mode-cycle table exhaustive over kinds ×
availability × entry source (Browse caret move, Focus follows, Document close, desktop); Document
model validity/rebuild/re-anchor on revision change with synthetic `WebDoc`; Text windowing (hit,
edge fetch, refusal fallback, prefetch, node gone); object navigation across `WebJoin` both ways and
on desktop root/surfaces (deterministic stacking, unavailable surface); all M4b commands (say-all
abort on key/speech stop/end, pages at boundaries, above/below overlap and column rules, selection
start/end, read_window from top); marks (set, re-anchor, cross-window refusal, secret drop, empty);
pointer target table per kind/source with a fake resolver (no injection); `review.where` column/
percentage math; GV unit tests (StablePath equality across a simulated restart with persistent key
vs different per-run export hashes; feature record fields/lengths; CSR edge kinds; truncation at
limit deterministic; canary redaction; JSONL byte determinism). All keymap bindings conflict-checked
over the four presets.

**Integration tests (private-session only).** 40-step parity matrix (R4) on real apps in a private
headless session: GTK3 and GTK4 test apps, a Qt app (V-Q1), Electron/Chromium, Shell (private
headless shell), VTE, Firefox, Chromium; rows cover object nav, document review, screen review,
text object review, find over review (ADR-0034), marks/copy, mode cycle, follow toggles, and pointer
routing/clicks on a private Shell (R3). Expected-fail table lists only documented toolkit bugs
(Gecko first `DoAction`, Chromium hit-test quirk, GTK4 `GrabFocus`, Qt extents if V-Q1 fails) with
the probe/report that documents each. Graph export fixture test from a private-shell/app capture
with planted canaries (G1–G3, measured on the cpu pool with load and governor recorded). No test
touches the live session; no soak is added; measured results are kept, labelled and never
overwritten.

## 6. Owner questions and status

- **StablePath key (one note).** This ADR uses a persistent random key (state dir, mode 600) for
  `StablePath` name hashes so stable identity and label memory survive gorca restarts, and a
  per-run key for all exported `NodeFeatures`/JSONL hashes so exports cannot be correlated across
  runs. Confirm this split; the alternative is per-run hashing everywhere, which drops restart
  stability and label memory across restarts. Implementation note (2026-12-21): the long-lived
  daemon keeps a random per-run key, while the short-lived `gorca debug graph-export` CLI derives
  a deterministic per-run export key from the persistent state-dir key so repeated G3 CLI exports
  are byte-equal; this trade-off is pending the owner's confirmation and is isolated in
  `export_per_run_key`.
- **`report.review_follows` and `report.review_marks`** follow the owner's report-field rule; no
  other new automatic announcement exists. Explicit command outputs (`review.where`,
  `info.caret_where`, `info.read_window`) and boundary/failure text are exempt.
- No other questions. QF-5/QF-6 and ADR-0021 QS-1..QS-3 are handled in ADR-0034; pointer via the
  helper was already approved in ADR-0025 and is implemented.
