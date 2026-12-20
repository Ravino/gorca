# M21 S-13 — Text line source for object review over whole text

Date: 2026-12-21
Agent: rust-engineer
Status: implemented, unit/Reader integration tests and R2 measured; workspace gate partly blocked
by concurrent uncommitted R4 edits outside S-13 (see Verification).

## What landed

- `crates/gorca-core/src/review/text.rs` (new): `TextModel` moved out of `model.rs`, implementing
  `ReviewLines` (`LineSource::Text`) over a bounded 64-line `TextOp::AtOffset { unit: Line }`
  window.
  - Window application: contiguous line merge, gap rejection (a non-adjacent reply resets the
    window instead of inventing absolute indices), newline-terminated end detection (empty range at
    offset > 0), `u32::MAX` Bottom probe plus `start - 1` follow-up for a trailing newline, 64-line
    trim at the front, 64 KiB per-line cap, byte accounting, generation invalidation.
  - Movement: `TextStep::{Ready, Need}` over line/word/char/top/bottom/start/end; a cached move
    is pure; a miss produces `Need { offset, hint }`.
  - Prefetch: one bounded Prefetch-class request at a time (`PREFETCH_CAP = 72`), back then
    forward around the anchor, stops at window half/64 or known start/end; prefetch replies are
    silent and never disturb the cursor; cursor line index is re-synced when a backward walk
    reaches offset 0.
  - `TextModel::Debug` prints lengths only (secret text never reaches logs); search surface is
    `SearchRef::Fixed` over display lines; zones use `ZoneKind::Text` and `ZoneTarget::Node`.
- `crates/gorca-core/src/review/commands.rs`:
  - Object review over text-capable nodes uses the Text model; non-text, secret
    (`NodeSnapshot::is_sensitive` or `present::node::is_secret`), and previously failed nodes keep
    the M4a flat presentation path unchanged.
  - Interactive miss deadline 120 ms (`BudgetClass::Interactive`); cache hits emit zero IPC; reply
    handling uses cached `TextLine` and updates `ReviewPos::Object { offset, text_line: Some(i) }`.
  - Fallback on refusal/failure/timeout/budget-exhaustion: marks the node in `text_failed`, drops
    the model, resets the position, speaks flat text; later commands stay flat. App removal
    (`forget_app`) and leaving Review clear the state; navigating away drops the model.
  - Node gone (`BackendError::Gone` or tombstone): revalidates the navigator to the model surface
    root (or origin/focus), increments `review_nav_gone`, resumes without looping.
  - TX-3: `TextMsg::Edit` invalidates the window and adjusts the position line/offset; `Caret`
    re-anchors only with `review.caret_follows` and clears an unknown line hint; caret moves after
    a newline-terminated line no longer fall back to the previous line.
  - Say-all engine: `TextSayAll` queues up to `LOOK_AHEAD` (3) `SayAllChunk`s, advances on
    `LaneProgress::{Ended,Stopped}`, prefetches the next line at the window edge, stops at end,
    any key, speech stop, mode/epoch/model change; uses existing Text/presentation field kinds.
  - Reuses `ReaderEffect::TextFetch`; `ReaderMsg::Text` is intercepted before the active text
    layer (`review_text_msg`), passing non-review messages through.
- `crates/gorca-core/src/review/mod.rs`: `ReviewState` holds `text`, `text_failed` (bounded to 16
  nodes), `text_say_all`; `models_held`/`model_bytes` account for the text window; `forget_app`
  cleans up.
- `crates/gorca-core/src/review/model.rs`: re-exports `TextModel`; model dispatch test updated for
  the Text search surface.
- `crates/gorca-core/src/reader.rs`: key hook aborts say-all; Text messages and post-handle
  cleanup call the review text hooks.
- `crates/gorca-core/src/review/tests.rs`: 14 Reader-level S-13 tests covering window hit/miss/
  prefetch, zero-IPC cache moves, refusal fallback, silent-app deadline, node gone/tombstone, caret
  re-anchor on/off, caret boundary, secret masking, model drop on navigation, say-all key/speech
  stop/end, and Bottom backward reindex. `text.rs` carries 9 model tests including R2 and the
  10 000-line bounded-window walk.

## Deliberate integration boundary

`review.say_all` remains `Planned` in `commands/table.rs`, handlers and catalog (S-14a owns the
table, presets and command rows). `map_command` maps `CoreCmd::ReviewSayAll` to the internal
`RCmd::SayAll` so S-13 tests and the engine can exercise it now; S-14a can flip availability and
bindings without touching the engine.

## Verification

Run from `<repo>` with `. ./env.sh`, dedicated target dirs, debuginfo off:

- `cargo fmt --all -- --check` — pass.
- `cargo test -p gorca-core --lib review::` — **174 passed, 0 failed, 3 ignored**
  (`review::tests` + `review::text::tests` included; S-11/S-12 tests pass).
- `cargo test -p gorca-core --lib` — **1565 passed, 3 failed, 10 ignored**; the three failures are
  outside S-13 and were present with concurrent R4 edits: `chooser::s6::ch1...` (p99 6482 µs >
  5000 µs ceiling), `doc_actor::fuse::tests::a_navigation_to_another_origin...`,
  `doc_actor::fuse::tests::storm::a_streaming_leaf...`. Not touched by S-13.
- R2 Text first line (`r2_text_first_line_is_fast_and_the_window_stays_bounded`):
  debug p50 **1.001 µs**, p99 **2.207 µs**; release (debug=0, lto=false, codegen-units=16) p50
  **290 ns**, p99 **366 ns** (thresholds debug p99 ≤ 15 ms, release p99 ≤ 5 ms). The test also
  walks 10 000 lines and asserts ≤ 64 cached lines, ≤ 4 MiB, and no whole-text retention.
- `cargo run -p xtask -- strings` — pass (1137 literals, 243 allowed).
- `cargo run -p xtask -- legacy` — pass (no legacy API use).
- `cargo run -p xtask -- deps` — rules pass except **rule 14** on
  `crates/gorca-core/src/runtime.rs:1271` (`== SemRole::PasswordBox`), a concurrent R4 edit outside
  S-13.
- Workspace `cargo clippy --workspace --all-targets -- -D warnings` — blocked by concurrent R4
  change `crates/gorca-model/src/node.rs:742` (`native_secret` never used). In an isolated
  hard-linked worktree with only that non-owned dead-code allow, the concurrent mirror inference
  workaround and `runtime.rs` dead-code allow, `cargo clippy -p gorca-core --all-targets -- -D
  warnings` passes (including all new text/say-all code and tests). No S-13 lint remains.
- No private-session D-Bus flow was run: S-13 protocol and Reader behavior are covered by injected
  connector replies in the Reader tests; the actual AT-SPI `GetStringAtOffset` path is already
  exercised by the connector fakeapp and S-11/S-12 tests.

## Remaining / risks

- Workspace clippy and `xtask deps` need the concurrent R4 edits in `gorca-model/src/node.rs` and
  `gorca-core/src/runtime.rs` fixed before the full `/gate` can be green; S-13 files are clean.
- Say-all is not yet reachable from key bindings/table until S-14a; `review.where` will read the
  line index from `ReviewPos::Object { text_line: Some(i) }` when S-14a implements it.
- Text line boundaries assume the connector's existing AT-SPI semantics (ranges include the
  newline; non-adjacent offsets indicate missing lines); a connector that returns partial lines
  with gaps will cause a window reset and an extra interactive fetch rather than wrong indexing.
- `text_failed` is scoped to one Review session (cleared on leaving Review); a failing node is
  retried only after re-entering Review or an app-removal reset.
