# M21 S-11 — Review core types and model interface

Date: 2026-12-21. Author: rust-engineer. Scope: Block 9 / M21 slice S-11 from
`docs/reports/2026-12-20-architect-m15-m21-plan.md` §M21 S-11 and
`docs/adr/0035-review-everywhere-and-graph-seams.md` §2.1–2.5. No commit. No live session.

## What landed

- **Cursor types** (`crates/gorca-core/src/review/cursor.rs`):
  - `ReviewNode::{Node(NodeKey), Doc { doc: DocId, node: DocNodeId }, Desktop}` with
    `node()`/`is_desktop()`/`is_doc()`, `From<NodeKey>`, `From<ZoneTarget>` and
    `TryFrom<ReviewNode> for ZoneTarget` (Desktop is not a zone target).
  - `ReviewKind::Document`; `ReviewPos::Document(Option<FlatPos>)`; `ReviewCursor.nav:
    ReviewNode`; `ReviewOrigin.node: ReviewNode`; `ReviewCursor::at(impl Into<ReviewNode>, kind)`.
    `ReviewKind::label()` returns the en/ru kind names added to the catalogs.
  - `KindAvail { document, screen }` and `KindAvail::of(nav, has_document)` (`Desktop` = object
    only; `Doc` = document + screen) plus `CycleDir` and `cycle_kind` implementing
    Object → Document → Screen → Object (reverse for prev), skipping unavailable kinds and always
    returning a granted kind (Object is always granted).
  - `ZoneAnchor.node` generalized to `ZoneTarget`.
- **Model interface** (`crates/gorca-core/src/review/model.rs`):
  - `ZoneTarget::{Node, Doc}`; `Zone.node` and `LineModel.by_node` keyed by `ZoneTarget`.
  - `LineSource::Text`.
  - `ReviewLines` trait (`source`, `line_count`, `line`, `zone_at`, `line_of`,
    `search_surface`) with `LineView`, `ZoneRef`, `LineRef`, `SearchRef`
    (`Fixed { source, lines }`, lazy `Doc { doc, read, revision }` reading via
    `DocRead::with`).
  - `ReviewModel::{Fixed(Arc<LineModel>), Doc(DocModel), Text(TextModel)}` with
    `model_id()` and a `ReviewLines` impl dispatching to all three sources.
  - `LineModel` implements `ReviewLines` (line text/placement, scalar→zone lookup with clamping,
    target→line lookup, fixed search surface).
  - `DocModel` skeleton per ADR-0035 §2.3: `{ doc, app, surface, read: DocRead, seen_rev,
    model }`, `new` captures the live revision without holding a snapshot, `with_doc` runs a
    closure inside `DocRead::with`, `live_revision`/`is_valid` (revision equality)/
    `adopt_revision`. `ReviewLines` for `DocModel` is a stub (zero lines, no zones); its
    `search_surface` already returns the lazy `SearchRef::Doc`.
  - `TextModel` field skeleton per ADR-0035 §2.4 with an empty `ReviewLines` stub.
- **Commands** (`crates/gorca-core/src/review/commands.rs`):
  - Mode switch now uses `cycle_kind` with `Reader::kind_avail` (currently `KindAvail::of(nav,
    false)`: Document unavailable until S-12, so Object ↔ Screen behaviour and all existing
    review tests are unchanged).
  - Cursor/`ReviewNode` adaptation through `live_nav_or_say`, `anchor_for_nav`/`anchor_for_target`,
    `flat_pos`, RC-2 nav update, dirty-target/revalidation probes, app-gone/focus checks and
    `find_pick_review_model`. Non-Node navigators and `ReviewPos::Document` answer
    `review unavailable` / fall back to Object until their slices land.
- **Ripple compile fixes** (required by `ReviewNode`/`ZoneTarget`):
  - `crates/gorca-core/src/commands/mouse.rs` (`review_target`: native Node/Screen rows only;
    Document/Desktop/Doc rows return no location until S-15).
  - `crates/gorca-core/src/commands/mode.rs` (abort revalidation of a Review origin:
    Node = mirror `Gone`, Doc = document live check, Desktop = always live).
  - `crates/gorca-core/src/find/flow.rs`, `find/review.rs` (native Node find kept; Document
    arms added; `.into()` for ReviewNode/ZoneTarget).
  - `crates/gorca-core/src/lib.rs` re-exports the new API types.
  - Test-only `.into()` for `ReviewOrigin.node`: `mode.rs`, `commands/compile.rs`,
    `commands/tests/chooser_prompt.rs`, `text/tests.rs`, `terminal/tests.rs`,
    `chooser/s6.rs`, `chooser/sources/commands.rs`, `review/tests.rs`.
  - Review internals updated for `ZoneTarget`: `cluster.rs`, `terminal.rs`, `flat.rs`,
    `build_tests.rs`.
- **i18n**: `review-kind-object`, `review-kind-document`, `review-kind-screen` in
  `crates/gorca-i18n/catalog/{en,ru}/review.msg`.

## Tests added

- `review::cursor::tests`: node↔zone-target conversions, cycle skip rules, exhaustive
  kinds × directions × availability transition table, Desktop object-only and Doc availability.
- `review::model::tests`: `ReviewLines` conformance suite over `&dyn ReviewLines` / Fixed
  (source, line_count, line view, scalar→zone with clamping, `line_of`, `SearchRef::Fixed`);
  `ReviewModel` dispatch for Fixed/Doc/Text; lazy `DocModel` over `DocRead::with` (validity by
  revision equality, unpublished ops invisible, publish invalidates, `adopt_revision`, lazy
  `SearchRef::Doc` line reads).

No `PresIr` `FieldKind` changes. No Graph (GV-1..5) types added (S-16).

## Verification

Environment: `. ./env.sh`; `CARGO_TARGET_DIR=/tmp/gorca-s11-target`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0` (tmpfs). Release run:
`CARGO_TARGET_DIR=/tmp/gorca-s11-release` with `CARGO_PROFILE_RELEASE_LTO=off`,
`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`, `CARGO_PROFILE_RELEASE_DEBUG=0` (noisy host, parallel
S-10 work running).

- `cargo fmt --all` (workspace formatted).
- `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test -p gorca-core --lib`: 1526 passed / 0 failed / 10 ignored on the first run; a
  second run hit the unrelated timing test
  `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` (767 ms under concurrent
  load); rerun alone: 1 passed (0.43 s). The earlier run kept in this report; not overwritten.
- `cargo test -p gorca-core --lib review::`: all review tests passed (140+ tests, including
  existing object/terminal/flat tests and the new suites).
- `cargo test -p gorca-i18n`: 28 passed / 0 failed (catalog completeness/translation).
- Release R1: `cargo test --release -p gorca-core --lib
  review::tests::r1_a_step_on_a_big_valid_model_is_fast_and_pure`: pass (asserts p99 ≤ 3 ms;
  test wall 0.01 s).
- `cargo run -p xtask -- deps`: pass (47 crates, 329 packages; env/entry/strings/legacy/host
  feature/secret rules ok).
- `cargo run -p xtask -- strings`: pass (1135 literals, 242 allowed).
- `cargo run -p xtask -- legacy`: pass (no legacy API use).

## Remaining for S-12..S-18

- **S-12**: replace `DocModel`'s empty `ReviewLines` stub with treap line views/zones and
  fused doc semantics; add `review/document.rs` + `docwalk.rs`; make `Reader::kind_avail`
  consult live documents (currently stub `false`); RV-3a entry/exit rules; document object nav
  and `WebJoin` crossing. `SearchRef::Doc` and `DocModel::with_doc` are ready to use.
- **S-13**: fill `TextModel` 64-line `AtOffset` window, prefetch, fallback and caret follow;
  route Object `text_line: Some` line commands through it.
- **S-14a**: M4b commands, bindings and catalog M21 phrases; wire kind announcement using
  `ReviewKind::label()` plus `sounds.mode` (not wired in the S-11 skeleton).
- **S-14b**: Desktop root reads, surface list and desktop/document object navigation;
  non-Node navigators currently answer `review unavailable` instead of acting.
- **S-14c**: copy marks and range projection through the clipboard sink.
- **S-15**: Document/Text/Desktop pointer rows in `review_target`/pointer resolver (currently
  `None`).
- **S-16**: Graph seams GV-1..GV-5 (`gorca-graph`, snapshots, `JumpTo`, export); `ReviewNode`
  and `ZoneTarget` are the shared identity types.
- **S-17/S-18**: parity matrix, R2/R3 measurements, acceptance and ADR/ledger sign-off.

## Risks / open questions

- **Ripple files beyond the S-11 owned list**: `lib.rs`, `commands/mode.rs`, `find/flow.rs`,
  `find/review.rs`, `mode.rs`, `text/tests.rs`, `terminal/tests.rs`, `commands/compile.rs`,
  `commands/tests/chooser_prompt.rs`, `chooser/s6.rs`, `chooser/sources/commands.rs`, and
  `review/{terminal.rs,build_tests.rs}` were changed only for the `ReviewNode`/`ZoneTarget`
  compile ripple; merge with S-12/S-13/S-14 owners must keep those small.
- **Kind announcement** is prepared (`ReviewKind::label()`, en/ru catalog keys) but speech
  attachment and `sounds.mode` cue remain S-12/S-14a.
- **R1 release run** used LTO off/codegen units 16 to keep the build under tmpfs/time; the
  strict p99 ≤ 3 ms assertion passed.
- **DocModel/TextModel stub placement**: they live in `review/model.rs`; S-12/S-13 may move or
  re-export them from `review/document.rs`/`review/text.rs` without changing the model enum.
- The unrelated `doc_actor::fuse` timing test is load-sensitive under concurrent agents; result
  recorded above, no code touched in that area.
