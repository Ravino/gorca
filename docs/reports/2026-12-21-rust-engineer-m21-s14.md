# Rust engineer — M21 S-14 (M4b completion, desktop root, copy marks)

Date: 2026-12-21. No commit. No live session, no private-session or D-Bus run.
Working tree: `<repo>` (shared with concurrent R5-1/R5-4/R5-5 edits by another agent;
those files are not part of this slice).

## What landed

### S-14a — M4b commands and completion

- `crates/gorca-core/src/commands/table.rs`: all M4b/M21 commands are
  `Availability::Implemented`; `review.move_focus`, `review.where` and
  `info.caret_where` have `max_press: 2`; dense `COUNT` is 316 (277 implemented).
  `commands/spec.rs` count test, `commands/compile.rs` preset tests,
  `commands/tests.rs` learn help and chooser command-list count updated.
- `crates/gorca-core/src/commands/handlers.rs`: review command arm dispatches
  page moves, selection start/end, copy marks/copy, above/below, where/caret
  where, surface stepping, read_window and caret/focus follow toggles;
  `speech.stop` aborts running say-all state.
- `crates/gorca-core/src/review/commands.rs`:
  - `review.say_all` over Text (existing), Document and Screen line sources and
    over object text; chunked per line with `LOOK_AHEAD = 3`, lane progress,
    epoch cancellation, key/mode/speech.stop abort, blank lines skipped.
  - `info.read_window` over Document from the top, or the cursor surface's Screen
    model from the top.
  - `review.prev_page`/`next_page` and `above`/`below` wired through every
    source; Text follows the Document/Flat column/page rules (page clamp within
    the cached window; boundary only at the actual end).
  - `review.focus_follows_toggle` / `caret_follows_toggle` flip the effective
    setting through `Change::ReviewFocusFollows`/`ReviewCaretFollows`, republish
    and announce according to `report.review_follows`.
  - `review.start_of_selection` / `end_of_selection` move only the review cursor:
    Document uses the browse virtual selection `sel` (same document only), Text
    sends `TextQuery::Selections`; empty/none speaks "no selection".
  - `review.where` (line/column on Text/Document/Screen; bounds percentage for
    Object; ×2 appends surface label and Document title) and `info.caret_where`
    (tracked caret line/column else focus bounds; ×2 surface label).
  - `review.move_focus` ×2: Text sends `TextOp::SetCaret`; Document moves the
    browse cursor (`web_set_cursor`); Desktop/unsupported says "no editable".
  - `review.next_surface` / `prev_surface` step sibling surface roots once with
    wrap, preserving the review kind when available.
  - Mode-change kind announcement: pending kind rides as a leading Text segment
    on the first utterance of the step with the mode cue after it; a `Suspend`
    keeps the announcement pending across the resume; `switch_target` prevents
    the resumed mode switch from cycling again.
  - `report.review_marks` phrases ("copy start mark set", "moved to start mark")
    are attached through `pending_phrase` on the first speech.
- `crates/gorca-config/presets/*.toml`: new bindings for all four presets
  (where/caret_where new chords per ADR, shift+F9 to_mark, copy marks, selection,
  read_window, carets/follows, page moves; Orca presets bind above/below;
  NVDA above/below remain unbound by design). `commands/compile.rs` tests cover
  conflict-free compilation and the extension-default chord moved to
  `gorca+alt+f9` to avoid the new `gorca+shift+f9` review.to_mark binding.
- `crates/gorca-i18n/catalog/{en,ru}/{review,commands}.msg`: new M21 command
  helps and review phrases, including `review-no-selection`.

### S-14b — desktop root and object navigation

- `crates/gorca-core/src/directory.rs`: `app_roots_ordered()` and recording of
  application roots in deterministic appearance order (`surface_order`).
- `crates/gorca-core/src/review/desktop.rs` (new): desktop surfaces in
  directory order (application root expanded to top-level Window/Dialog/Alert/
  AlertDialog/Popover roots, capped at 64), `parent_is_desktop`, sibling
  `step_surface`, `surface_containing`, and `step`:
  - app/window surface root `object.parent` -> `ReviewNode::Desktop`;
  - on `Desktop`, first_child/next/prev walk surfaces; parent is empty;
  - `object.first_child` on an app root falls through to its first window root;
  - Desktop never enters the mirror and is never sent to a connector.
- `crates/gorca-core/src/review/commands.rs`: `ObjectCurrent` on Desktop says
  "desktop" (×2 spells it); mode switch on Desktop stays Object (Screen and
  Document unavailable); `activate`, `move_focus` ×2 and `copy_mark` on Desktop
  say "no location"/"no editable"; `say_all`/`read_window` say review
  unavailable; `review.to_focus` leaves Desktop for the focused object;
  `review.next_surface` steps across the directory surfaces.

### S-14c — copy marks

- `crates/gorca-core/src/review/marks.rs` (new): in-memory anchor-only
  `CopyMark { surface, app, target, offset, line_hash, model }`, `MarkText`,
  `project_screen` (X-11 secret lines and sensitive/secret native zones dropped,
  reading-order inclusive range, block newlines), `project_doc` (browse copy
  projection inside `DocView`), `project_text` (X-11 secret lines dropped,
  inclusive scalar range, newline between distinct lines), `screen_mark_pos`
  (hash-first re-anchor), `line_column`, `doc_range`; size cap is
  `MAX_CLIP_BYTES`.
- `crates/gorca-core/src/review/commands.rs`: `review.copy_mark` sets the mark at
  the current cursor (Document, Screen, Text/Object; no location on Desktop);
  `review.to_mark` re-anchors and moves the cursor (adopting Document revision,
  same-model offset only while the saved line hash matches, then RA-1 hash
  search/fallback), announcing per
  `report.review_marks`; `review.copy` projects Text/Document/Screen ranges and
  cross-checks surface/app (other window -> "start mark is in another window"),
  drops the mark when gone, sends text through the existing ADR-0034/0021
  `copy_text_to_clipboard` queue, and speaks "nothing to copy"/"copy failed"
  without a sink call on empty/too-large. `ReviewState::forget_app` drops the
  mark by app.

### Review fixes in these files

- **R5-2 (privacy, fixed):** review say-all re-checks node secrecy per line/chunk
  (`node_secret_now`, fail-closed on Miss/Gone) on `review_text_after`, each
  pump, progress, and fetch reply; a secret transition drops the cached
  `TextModel`/say-all/pending text operation, advances the epoch to cancel
  already-queued chunks, and (for line sources) aborts the line say-all and
  drops matching cached models. Non-capable say-all drops cached text; secret
  nodes speak blank instead of cached plaintext. Tests:
  `r5_2_say_all_drops_cached_plaintext_when_the_node_becomes_secret`,
  `s14_terminal_read_window_say_all_and_secret_abort`.
- **R5-3 (functional, fixed):** `TextModel::apply_reply` no longer sets
  `end_reached` on an empty `u32::MAX` probe before the back-probe resolves;
  `edge_step(Bottom)` checks `probe_back` first; a probed last line is treated as
  the end (`end_reached`, window reset). Tests:
  `r5_3_bottom_on_trailing_newline_fetches_the_last_line_from_an_existing_window`,
  `r5_3_bottom_on_trailing_newline_fresh_window_and_say_all_at_the_last_line`.
- **R5-6 (fixed):** Text object review/say-all reuse the cached model's `surface`
  instead of walking `surface_of` on every move.
- **R5-7 (fixed):** `Reader::handle` aborts say-all only for pressed keys whose
  epoch advanced past current; lone modifiers and `speech.pause_toggle` no longer
  clear say-all state. Test:
  `r5_7_lone_modifier_and_pause_key_do_not_abort_say_all`.
- **R5-8 (partially fixed):** non-capable `exec_say_all` drops cached text;
  `review_text_gone` falls back to the live origin/current focus when there is no
  live surface of its own (same fallback as `doc_lost`). No separate regression
  test for the dead-surface origin path.
- **R5-10 (not fixed, latent):** `TextModel::search_surface` still returns the
  cached window as `SearchRef::Fixed` with window-local indices; no production
  caller uses it. `SearchRef::Doc` was fixed under R4-9.
- **R4-4 (fixed):** `review_focus_changed` uses `focus_doc_ref` restricted to
  joined nodes, document roots and their native descendants (16 parent hops);
  browser chrome focus leaves the cursor unchanged. Test:
  `r4_4_chrome_focus_keeps_the_review_cursor_and_a_doc_root_switches`.
- **R4-9 (fixed):** `SearchRef::Doc::line_count` is 0 for an empty document
  (`text_len == 0`), and `read_line` refuses lines after the snapshot revision
  moved or when the document is empty. Test extended in
  `a_doc_model_hooks_the_live_document_lazily_through_doc_read_with`.

## Verification

Environment: `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-s14-target`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`; target removed after runs,
logs kept under `/tmp/gorca-s14-*.log`.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test -p gorca-core -p gorca-config -p gorca-i18n` (after the final `doc_mark_pos` edit) | all passed (gorca-core lib: 1592 passed, 0 failed, 10 ignored; secret_x5_x6: 10 passed; config and i18n passed; log `/tmp/gorca-s14-touched-tests.log`) |
| `cargo test -p gorca-core --lib review::` (after the final edit) | 191 passed, 0 failed, 3 ignored (`/tmp/gorca-s14-review-tests.log`) |
| `cargo test --workspace` (before the final `doc_mark_pos` edit) | all crates except `gorca-daemon` passed; `gorca-daemon` lib: 196 passed, 2 failed (`control::wire::tests::a_never_ready_pipe_times_out_and_closes_its_fd` flaky under parallel load, passed alone; `topology::tests::a_missing_rtkit_does_not_stop_the_arm` fails in this host environment: `fifo:15` vs `none` because RT placement succeeds; log `/tmp/gorca-s14-tests.log`) |
| `cargo test --workspace --exclude gorca-daemon` (before the final edit) | all passed, 180 `test result: ok` suites, 0 failures (`/tmp/gorca-s14-tests-rest.log`) |
| `cargo run -p xtask -- strings` | ok: 1137 literals, 243 allowed (`/tmp/gorca-s14-xtask-strings.log`) |
| `cargo run -p xtask -- deps` | ok: dependency, environment, entry, strings, legacy, host feature and secret rules all ok (`/tmp/gorca-s14-xtask-deps.log`) |
| `cargo run -p xtask -- legacy` | ok: no legacy API, no allowlist (`/tmp/gorca-s14-xtask-legacy.log`) |

New review tests added in `crates/gorca-core/src/review/tests.rs` and
`review/commands.rs` cover: desktop root invariants, surface stepping and
cross-window copy refusal, document mark re-anchor after an edit, Text/Screen
mark copy projection and secret drop, to_mark re-anchoring and report gating,
where/caret_where, follow toggles,
Text/Document selection, move_focus ×2, page/above/below, line say-all/read_window
with key and Stopped abort, R5-2/R5-3/R5-7 regressions and R4-4.

## Remaining / deferred

- No private headless-Shell clipboard/review test was run (task forbade live
  sessions; the existing `tests/clipboard/run_private.sh` checks the S-9b daemon
  sink against the ShellHelper v4 rig, not review copy handlers, and needs a
  Shell rig run). Deferred to S-17 / a private-Shell smoke.
- Desktop Qt/Shell surfaces and real Shell stacking order are only unit-tested
  with a synthetic directory (role expansion from application roots to window
  roots); private Shell desktop/Shell object nav remains S-17.
- R5-1/R5-4/R5-5 live in `app_actor.rs`/`runtime.rs`/`gorca-mirror` and are
  covered by the other engineer's report, not this slice.
- ADR-0035 status block (R4-10) was not edited.
