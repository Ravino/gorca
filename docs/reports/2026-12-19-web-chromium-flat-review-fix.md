# Chromium flat review: Phase 2 close-out check and Firefox M8-FLS setup fix (2026-12-19)

## Result

The four deterministic Chromium failures from Phase 2 acceptance (`docs/reports/phase2-acceptance.md`,
"Failing gates" item 3) are already fixed on current `main` (`8259c9d4`): no product change is needed.
The acceptance run was built at `1308ae05` (2026-10-18 03:09), before the Chromium flat-review branch
(`43c7fea2`, `635f0f8b`, `5ad1bd2d`) was merged at `15:05` as `eb6edfbf`. The same acceptance report's
re-acceptance section (`9aabf7f6`) records `m9 Chromium m8 PASS a1, 46 rows`.

Verified on current `main`: Chromium `M8-FL` 11/11 and `M8-FLS` 3/3, 3 repeats each. While checking
parity I found a separate, deterministic Firefox failure of `M8-FLS` (3/3 failing repeats on `main`)
and fixed its stale test setup; both engines now pass 3/3.

## Root cause (what Chromium exposes and what gorca does with it)

Before `eb6edfbf`, Chromium flat review differed in real product ways (details in
`docs/reports/chromium-flat-review.md`):

1. **Text extents frame.** Blink's `Text.GetRangeExtents(.., WINDOW)` and `GetOffsetAtPoint(.., WINDOW)`
   are relative to the web content viewport (`y - 143` in the 1280x800 rig), while
   `Component.GetExtents(WINDOW)` is window-relative. Screen-review zones were clustered 143 px above
   their nodes, scrambling rows and current-line positions. Fix: `Toolkit::text_extents_use_screen_coords`
   (`crates/gorca-connector-atspi/src/toolkit.rs:193`) makes `Caller::set_text_screen_coords`
   (`fetch/caller.rs:88`, set in `fetch/mod.rs:337`) ask Blink `Text` in `SCREEN` coordinates.
2. **Repeated static leaves.** Chromium exposes every text run as a `static` child repeating the
   parent's hypertext. Fix: `Toolkit::text_leaf_children_repeat_parent_text` (`toolkit.rs:183`) ->
   `EditQuirks::text_leaves_repeat_parent` -> `ReviewIo::static_leaves_repeat`
   (`crates/gorca-core/src/runtime.rs:1353`, `1585`); `review/collect.rs` skips such leaves.
3. **Named container row.** A container's name zone sat at the centre of its rectangle, putting
   "M8 News article document" between unrelated rows. Fix: `cluster::name_strip`
   (`review/cluster.rs:324`) places it on the first child's row.
4. **Busy / timeout / paging.** `lines_of` retries only `Busy` (`review/build.rs:509`), a timeout
   marks the model `Truncated(Deadline)` without retries, and child pagination is budgeted with a
   validated resume (`partial_pages`, `expand` at `review/build.rs:215-350`).

Part of the old failure was also the corpus itself: at `1308ae05` the M8 expectations encoded
Firefox's accidental layout (`"Account menu"` on the document row, `"bullet Politics link"`,
`"Final heading marker"` as bottom because Firefox had dropped trailing rows). `5ad1bd2d` replaced
them with the fixed-height `tests/web/m8/pages/flat.html` and engine-neutral row assertions
(`crates/gorca-bench/src/e2e/m8_steps.rs:1005-1055`).

## Additional finding and the only change: Firefox M8-FLS setup

On current `main`, Firefox `M8-FLS` failed deterministically (3 of 3 repeats, trace run `ff-fls-trace`):
`FLS.bottom` heard `"Filler paragraph number 15"`, `FLS.up` `"Filler paragraph number 14"`, `FLS.up2`
`"Filler paragraph number 13"`. The review trace showed lines `Long page start` .. `Filler paragraph
number 15` at y=106..781: the page was at the **top**, not the end.

Cause: `top("FLS.top")` focuses the document and presses Ctrl+Home. Since the cursor-follow scroll
landed (2026-10-24, `aa51e4d7`/`e1ba6992`, LP-6), a browse-cursor move scrolls the page to the cursor
(`web_set_cursor` arms `scroll_due`, `browse/commands.rs:3564-3592`), so Ctrl+Home scrolls Firefox's
page back to the top, undoing `longscroll.html`'s opening `scrollIntoView({block:"end"})`. Chromium's
scroll request did not move the page, which hid the problem there; the existing LP report already
listed `FLS.*` as pre-existing (`docs/reports/2026-10-27-adr-0030-lp-a-b.md:49-51`).

Fix (test setup only, product behaviour is correct): add `pos("FLS.end", ctrl(END))` after
`top("FLS.top")` in `crates/gorca-bench/src/e2e/m8_steps.rs:1036-1043` so the browse cursor moves to
the end and the page follows it before the model is built.

## Verification

Harness note: `bench/` is a dangling symlink to the absent offload mount, so `tests/web/m8/run_m8.sh`
cannot write its results dir. I ran an identical copy of the runner in `/tmp` with only the result
paths moved to `/tmp/gorca-wa-chr/results/` (no repo `bench/` recreated). Inputs were current `main`
`8259c9d4`; reader `gorca 8259c9d4` (clean copy of `target/release/gorca`, `--impersonate-orca`);
`e2e-m8` built from the edited `m8_steps.rs`; private headless gnome-shell + private a11y bus;
Chromium `156.0.8078.108`, `GORCA_M9_AT=isenabled`; Firefox `153.8.0esr`.

| run | engine | scenario | repeats | result |
|---|---|---|---|---|
| `chr-fl-before` (before `FLS.end`) | Chromium | M8-FL / M8-FLS | 3 | 11/11 PASS, 3/3 PASS |
| `chr-fl-after` (after `FLS.end`) | Chromium | M8-FL / M8-FLS | 3 | 11/11 PASS, 3/3 PASS |
| `ff-fls-trace` (before `FLS.end`) | Firefox | M8-FLS | 1 | 0/3 FAIL (top-of-page lines) |
| `ff-fl-check` (before `FLS.end`, load 18) | Firefox | M8-FL / M8-FLS | 3 | FL 1 repeat chrome-only (load flake), FLS 0/3 FAIL |
| `ff-fls-fix` (after `FLS.end`) | Firefox | M8-FLS | 3 | 3/3 PASS |
| `ff-fl-after` (after `FLS.end`, load 5-11) | Firefox | M8-FL / M8-FLS | 3 | 11/11 PASS, 3/3 PASS |

Other checks:

- `cargo fmt --all --check`: OK.
- `cargo test -p gorca-bench --lib -- e2e::web::m8`: 10 passed, 0 failed (includes
  `step_ids_are_unique_and_scenarios_are_consistent`, `setup_steps_are_not_judged`).
- `cargo clippy -p gorca-bench --all-targets -- -D warnings`: FAILS on another agent's concurrent
  uncommitted `crates/gorca-bench/src/e2e/m3.rs` (`uninlined_format_args` at lines 1443 and 1466),
  not on `m8_steps.rs`. Workspace clippy/test were not completed for that reason and because the
  root filesystem was at 100% (12 KiB free) during concurrent agent builds; I removed the rebuildable
  `target/debug/incremental` cache (1.2 GB freed) to finish verification. No test/bench result was
  deleted.
- `cargo run -p xtask -- strings`: OK. `xtask legacy` / `deps`: fail with 10 "no committed PASS
  report" cut-over violations because `bench/results/cutover/` is on the missing offload mount;
  environmental, unrelated to this change.

## Remaining risks

- The Blink screen-coordinate quirk still assumes the toplevel origin is (0,0) (native Wayland);
  Electron/XWayland with a non-zero window origin could shift text rows (known L-1 in
  `docs/reports/chromium-flat-review-verify.md`).
- Firefox `M8-FL` produced one chrome-only repeat under host load 18 (`ff-fl-check`); it passed 3/3
  at load 5-11 (`ff-fl-after`). Load-induced timing flake, not investigated further.
- `docs/reports/2026-12-18-architect-anamnesis-roadmap.md` lines 72, 202 and 438 still list Chromium
  M8-FL/FLS as failing/open; that is stale relative to `eb6edfbf` and this run.
- Full workspace gate (clippy/test) not completed because of the concurrent dirty `m3.rs` and disk
  pressure; only fmt, the touched crate's e2e-m8 unit tests and xtask strings ran clean.
