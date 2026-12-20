# Rust engineer — R6 review fixes for S-14 review files

Date: 2026-12-21. No commit. No live session, no private-session or D-Bus run.
Working tree: `<repo>` shared with concurrent S-15 pointer work (`review/commands.rs`
carries pointer additions; no pointer/mouse or shell-helper files were edited by this slice)
and S-16 graph crates.

## Must-fix fixes

### M1 — Text copy X-11 context across window boundaries (`review/marks.rs`, `review/text.rs`)

- `SecretLines` now derives `Clone` (`find/mod.rs`).
- `TextModel` carries `secret_prefix: Option<SecretLines>`: the X-11 classifier state after
  all lines before the cached window.
  - A window whose first line starts at offset 0 sets the default prefix state.
  - Forward slides (`pop_front`) advance the prefix through the removed line.
  - A fresh window fetched at offset > 0, or a front insertion whose predecessor was not
    known, leaves the prefix `None`.
  - `marks::project_text` fails closed (`MarkText::Empty`) when the prefix is unknown instead
    of starting a fresh filter at the window start; with a carried prefix it drops prompt/PEM
    continuations correctly and still copies later non-secret lines.
- Tests (`review/marks.rs::tests::r6_m1_text_copy_drops_prompt_following_lines_and_fails_closed_after_window_slide`):
  in-window `Password:` + `hunter2`, fresh window starting at `hunter2` (probe M1 shape),
  and a 65-line forward slide that keeps `hunter2` secret and later copies `line004`.
- Residual documented in `project_text`/`project_screen` comments and below: a terminal
  `LineModel` contains only the visible rows, so a prompt/PEM header that scrolled off the
  terminal screen cannot be replayed by the core.

### M2 — Document reverse copy endpoints (`review/marks.rs`)

- `doc_range` now uses both mark and cursor as inclusive characters:
  `lo = min(a, c)`, `hi = max(a, c) + 1`, clamped to text length; empty when `lo >= hi`.
- Test through `ReviewCopy` with a fresh fixture per case
  (`review/commands.rs::tests::r6_m2_document_reverse_copy_is_inclusive_at_both_ends`):
  forward `Body`, reverse `off+3 -> off` `Body`, `off+2 -> off` `Bod`, `off+3 -> off+1`
  `ody`, adjacent reverse `dy`, same character `o`.

### M3 — Text page moves at the cached-window edge (`review/text.rs`, `review/commands.rs`)

- Page moves no longer consume the 3-suspension `nav_suspensions` cap or call
  `text_fallback`/`mark_text_failed` for a fetch wait. They may fetch up to
  `LINES_PER_PAGE` (25) lines one per interactive reply; when the step budget is spent or
  the 25-line span is reached they clamp to the cached edge with
  `TextModel::page_clamp(forward)` (non-boundary, text model kept).
- Page-edge interactive fetches do not cancel the prefetch (the reply path may still
  refresh it).
- Tests (`review/tests.rs`):
  `r6_m3_text_page_past_the_window_reaches_the_target_without_failing` (NextPage to line
  25 with one-line replies), `r6_m3_text_page_timeout_clamps_to_the_edge_and_keeps_the_model`
  (timer timeout keeps text model, no `text_failed`, no "Bottom"),
  `r6_m3_text_prev_page_past_the_window_fills_backward` (PrevPage back to line 0).

### M4 — Mode switch resume with a queued key (`review/commands.rs`)

- `exec_mode_switch` reuses the suspended `switch_target` regardless of the epoch advanced
  by a queued key; `switch_target` is cleared whenever a step finishes (both `exec` and
  `finish_queue`, plus `attach_pending`), so a queued `ModeSwitch` is a fresh cycle.
- Test (`review/tests.rs::r6_m4_mode_switch_resume_keeps_its_kind_with_a_queued_key`):
  cold Object -> Screen build with queued `ReviewCurLine` resumes Screen and announces
  "screen review"; queued `ReviewModeNext` resumes Screen then cycles once to Object.

## Should-fix items

- **S1 (fixed):** `Review::review_say_all_aborts_for(epoch)` compares a pressed key's epoch
  with each say-all state's own epoch; `reader.rs` now uses it instead of
  `k.epoch > self.epoch.current()` (always false with the shared lane cell). `r5_7` asserts
  the gate directly for the same and advanced epoch.
- **S2 (fixed):** `follow_toggle` captures the `apply_change` profile note, republishes, uses
  the effective post-change value for the on/off word and speaks through `confirm_noted`
  (`pub(crate)`), matching other toggles. Profile test
  `commands::tests::profiles::r6_s2_review_follows_toggle_speaks_the_profile_note_and_held_state`.
- **S3 (fixed):** desktop `surfaces()` stops scanning a Known child list after
  `MAX_CHILD_SCAN = MAX_SURFACES * 4` (256) views and caps output at 64; `step` computes
  `surfaces()` once per node move. Test `r6_s3_desktop_surfaces_cap_a_large_child_list`
  (256 window children, cap 64, beyond-cap `surface_containing` is `None`).
- **S4 (fixed):** `line_say_all_pump` skips at most `SAY_ALL_BLANK_SCAN = 64` blank lines per
  call, then arms a 1 ms timer; `review_timer` resumes the pump. No dedicated large-blank
  timing test was added.
- **S5 (fixed, partially tested):** `CopyMark` carries `column`; `doc_mark_pos` uses
  `doc_pos_at_column` after a hash search; existing document re-anchor test now marks column
  5 and asserts it survives. Object Text marks re-anchor through the cached `TextModel` by
  `line_hash` (`object_mark_offset`), covered by
  `r6_s5_object_text_mark_reanchors_by_line_hash`. Screen `to_mark` now also searches
  `review.held`; no separate held-model test.
- **S6:** R5-9/R5-10/R5-8 dead-origin test/R4-7/R4-10 remain open (not in these files).
- **S7:** Missing tests now added for M1-M4, S1 gate, S2 profiles, S3, S5 Object Text and
  Document column; still missing: large-blank S4 timing, Screen secret-line projection via
  `project_screen`, Document line say-all secret transition, Screen held `to_mark`.

## Verification

Environment: `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-r6-target`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`; target removed after runs.
Logs under `/tmp/gorca-r6-*.log`.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean (final run after all edits, `/tmp/gorca-r6-clippy2.log`) |
| `cargo test -p gorca-core --lib review::` | 212 passed, 0 failed, 3 ignored (`/tmp/gorca-r6-review3.log`) |
| `cargo test -p gorca-core --lib r6_` | 9 passed (4 must-fix, S2, S3, 3 M3; `/tmp/gorca-r6-tests3.log`), plus S5 test passed alone (`/tmp/gorca-r6-s5.log`) |
| `cargo test -p gorca-core --lib commands::tests::profiles::` | 42 passed (`/tmp/gorca-r6-profiles.log`) |
| `cargo test -p gorca-core --lib` | 1616 passed, 1 failed unrelated timing test `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` (561 ms under parallel load); rerun alone passed in 0.54 s (`/tmp/gorca-r6-core-lib.log`, `/tmp/gorca-r6-fuse-rerun.log`); run before the last test-only additions, review suite rerun after them |
| `cargo test -p gorca-core --test secret_x5_x6` | 10 passed (`/tmp/gorca-r6-x5x6.log`) |
| `cargo run -p xtask -- strings` | ok: 1187 literals, 243 allowed |
| `cargo run -p xtask -- deps` | all rules ok (48 workspace crates) |
| `cargo run -p xtask -- legacy` | ok, no legacy API, no allowlist |

## Remaining / open

- M1 terminal-screen lookback (header scrolled off visible rows) is documented fail-open limit
  in the core, not fixed; would need connector lookback or treating all terminal copies as
  unknown when rows scrolled.
- S4 has no timing test; S5 Screen `held` to_mark and Document line say-all secret transition
  lack dedicated tests.
- Full workspace tests were not rerun (S-15/S-16 WIP in shared worktree); core, review,
  profiles, secret integration, clippy and xtask were run.
