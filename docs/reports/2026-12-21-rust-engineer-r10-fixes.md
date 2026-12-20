# Rust engineer — R10 must-fix and should-fix changes

Date: 2026-12-21. Base: working tree on `main` (`4cbd3c96`); no commit. No live session, no
`tools/private-session.sh`, no D-Bus/AT-SPI live run. Existing results were not overwritten.

## Fixed

### R10-M1 — Gecko phantom-expanded line width counted UTF-16 units

- `crates/gorca-core/src/review/text.rs:1194` (`display_width`): for `TextUnit::Utf16Bom` the
  width is now `text.chars().count()` — characters of the phantom-expanded string the
  application returned, which are the wire offsets (ADR-0008 section 8,
  `gorca-text::units`), not `encode_utf16().count()`. GTK4/Scalar and the unused attribute
  byte unit are unchanged in behaviour (`Scalar` counts characters, `Utf8` counts bytes).
- `next_line_offset` (`:1210`) and `zone_at` use that width, so a realistic Firefox line
  `a😀\u{FEFF}b` has width 4 and source range `0..4`; a terminator-inclusive range `0..5`
  (the newline at offset 4) advances to offset 5, not 6.
- Regression: `r10_m1_gecko_phantom_expanded_lines_measure_width_in_characters`
  (`text.rs:1785`) covers both GTK4 terminator-free and GTK3 terminator-inclusive ranges,
  zone source ranges, next-line stepping and backward prefetch on the phantom-expanded
  string. The old phantom-less fixture was replaced.

### R10-S2 — remaining `i32::MAX` wire paths and clamp comments

- `crates/gorca-connector-atspi/src/text/mod.rs:47-93`: `WIRE_LIMIT = i32::MAX - 1`
  (exclusive) and `WIRE_MAX = i32::MAX - 2` (max value sent). `wire_offset` now clamps to
  `min(offset, len, WIRE_MAX)`; `wire_safe` accepts offsets `<= WIRE_MAX`; the new
  `wire_offset_checked` helper clamps larger offsets through one `CharacterCount` call and
  returns `WIRE_MAX` at most. `char_count` clamps to `WIRE_MAX` here (`:123`) and in
  `fetch/review.rs:231`.
- `crates/gorca-connector-atspi/src/fetch/review.rs:502`: `ActionReq::SetCaret` uses
  `wire_offset_checked` instead of `unwrap_or(i32::MAX)`. `visible_lines` clamps the
  app-supplied line extents range before `GetRangeExtents` (`:339-342`).
- `crates/gorca-connector-atspi/src/fetch/locate.rs:243-264`: `target_rect` uses
  `wire_offset_checked`; its character range end and `GetStringAtOffset(LINE)` returned
  extents are clamped to `0..=WIRE_MAX`.
- `crates/gorca-connector-atspi/src/text/format.rs:121`: `GetAttributeRun` uses the checked
  helper.
- `crates/gorca-core/src/review/text.rs:43`: `MAX_LINE_OFFSET = i32::MAX - 2`, matching the
  connector's strict margin; comments no longer claim values stay below `i32::MAX - 1` while
  returning it.
- Regressions: `wire_numbers_are_clamped_not_wrapped` (`text/mod.rs:307`) covers exact
  `i32::MAX`, `i32::MAX - 1`, `i32::MAX - 2`, `u32::MAX` and the `safe`/checked thresholds;
  `set_caret_clamps_pathological_offsets_to_the_text_length`
  (`fetch/review_tests.rs:360`) sends `u32::MAX`, `i32::MAX` and `i32::MAX - 1` through
  `ActionReq::SetCaret` against the fake app and verifies they succeed at the clamped length.

### R10-S3 — forward zero-width blank and leading blank

- `crates/gorca-core/src/review/text.rs:519`: interior zero-width acceptance requires the
  reply's range start to equal the queried offset and `total` with `hint < total`. `total`
  comes from an ordinary end read and survives `reset_window`, so the branch is reachable on
  the forward path without injected state.
- `prefetch_apply` (`:374-420`): backward prefetch accepts a leading zero-width blank at
  offset 0 (removed the `offset > 0` restriction) and forward prefetch accepts an interior
  blank when the known total proves it interior.
- `reset_window` (`:664`): an empty range at offset 0 is treated as the whole text only when
  no known total says there are more lines, so a leading blank with a known total stays
  navigable.
- `line_starting_at` (`:1283`) now returns zero-width blank rows too, and the say-all pump
  (`commands.rs:4167-4207`) no longer stops on them; the existing empty-text skip advances by
  `next_line_offset`, so say-all crosses cached interior GTK4 blanks without refetching.
- Regressions: `r10_s3_forward_zero_width_blank_with_known_total_and_leading_blank_prefetch`
  (`text.rs:1864`, including an unknown-total conservative check and a mismatched-offset
  check) and `r10_s3_text_say_all_crosses_an_interior_gtk4_blank_line`
  (`review/tests.rs:3644`, chunks `["a", "b"]`).

### R10-S4 — `pointer_surfaces` merge test and caps

- `crates/gorca-core/src/review/desktop.rs:21-27` documents the listing's `MAX_SURFACES = 64`
  / `MAX_CHILD_SCAN = 256` caps and that fallback non-window nodes are searched after scanned
  surfaces under the 500 ms command budget.
- `crates/gorca-core/src/runtime.rs:4057`: deterministic test
  `pointer_surfaces_merges_a_listed_window_beyond_the_live_scan_cap` puts one surface in the
  early mirror shard and the target window in shard 63 behind >4096 filler snapshots, so the
  capped live scan finds the early surface only; the desktop listing merge still returns the
  target window, deduplicated and after the scanned surface.

## Gates and commands

Dedicated build dir `/tmp/gorca-r10fix-target` (debuginfo off, jobs 8), removed after the run;
root disk stayed at 4.8 GB free. Logs are in `/tmp/gorca-r10fix-*.log`. Commands (all
`. ./env.sh`):

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test -p gorca-core --lib -- --test-threads=4` — **1645 passed, 0 failed, 10 ignored**
  (`core-lib-final.log`).
- `cargo test -p gorca-connector-atspi --lib -- --test-threads=4` — **226 passed, 0 failed,
  3 ignored** (`connector-lib.log`).
- Release targeted: `cargo test --release -p gorca-core --lib -- --test-threads=4
  review::text::tests runtime::tests::hit_review_tests r10_s3_text_say_all_crosses` — **20
  passed, 0 failed** (`core-release-final.log`); `cargo test --release -p
  gorca-connector-atspi --lib -- --test-threads=4 wire_numbers_are_clamped_not_wrapped
  set_caret_clamps_pathological_offsets_to_the_text_length` — **2 passed, 0 failed**
  (`connector-release.log`; connector source unchanged since that run).
- `cargo run -q -p xtask -- deps|strings|legacy` — deps ok (48 crates, 330 packages),
  strings ok (1218 literals, 243 allowed), legacy ok.

## Notes for tech-writer (R10-S1/R10-S5; docs not edited except this report)

- The working-tree `tests/parity/README.md` already has the corrected Chromium-only
  `say_all_on_load = false` wording; it must land with the docs sync.
- `CHANGELOG.md:84-99` still has two stale/now-imprecise statements: "R4 harness expectations
  and browser `say_all_on_load` config fixed" is listed under `8a3303cd` although the config
  change landed in `4cbd3c96`; the R9-S2 wording "Text line offsets use the app's text unit
  (UTF-16 for Firefox astral lines)" should say characters of the phantom-expanded app string
  (R10-M1) and mention the R10 fixes.
- `docs/reports/README.md` needs entries for this report (and the R10 reviewer report) when
  the docs are committed; the working-tree index has the R9/final S-17 entries but not R10.
- R10-S5 acceptance coverage remains open: the final S-17 matrix was produced from the
  `8a3303cd` snapshot, so a rebuilt private-session pass (at least GTK4, Firefox and the
  helper world) from the fixed tree is still recommended.

## Remaining / risks

- Gecko's real `GetStringAtOffset(LINE)` terminator convention and real GTK4 interior blank
  replies were not live-probed here; the synthetic tests cover both terminator conventions
  and the known-total blank cases, while unknown-total forward empty replies still mean
  end-of-text by the existing GTK4 end-probe contract.
- `locate::target_rect` clamping was verified by inspection and the shared
  `wire_offset_checked`/`wire_offset` tests; it has no dedicated fake-app test.
- `desktop::surfaces` caps (64 surfaces, 256 scanned children) and the 4096-node live scan
  remain; a window outside all of them is still missed, now documented in code.
- No commit was made; working-tree changes outside this task (`chooser_prompt.rs`, docs sync,
  agent memory) were preserved untouched.
