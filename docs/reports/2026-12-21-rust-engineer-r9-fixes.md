# Rust engineer — R9 must-fix and should-fix changes

Date: 2026-12-21. Base: `8a3303cd` (working tree only; no commit).

## Fixed

### R9-M1 — cached plaintext fails closed on `Miss`/`Gone` (privacy)

- `crates/gorca-core/src/review/commands.rs:3331`: `node_secret_or_gone_now` now returns true
  for `Lookup::Miss | Lookup::Gone` (and secret `Hit`). All cached-text callers (Text replies,
  say-all, selection, copy, progress, pointer rows) inherit the fail-closed rule.
  `node_secret_now` stays the unknown-new rule (`Miss`/`Gone` false) for BUG-C.
- `crates/gorca-core/src/review/model.rs:429`: `LineModel.mirror_backed` marks a model whose
  zone nodes were live mirror snapshots. Set by `build_model` (`review/build.rs:714`), the
  production terminal model (`review/terminal.rs:173`), and `Fx::model` in tests; synthetic
  builders (`cluster.rs`, `terminal.rs` helper, pointer/mouse test literals) stay false.
  `held_model` inherits the flag (`commands.rs:2491`).
- `crates/gorca-core/src/review/commands.rs:3344`: `line_secret_or_gone_now` uses the
  fail-closed helper for mirror-backed Screen/Terminal models and the BUG-C unknown rule for
  never-mirrored synthetic zones. Used by line say-all (`commands.rs:4012`) and single-line
  Screen/Terminal speech (`commands.rs:2043`, `commands.rs:2131`), which drops the cached
  model instead of speaking it.
- Regressions: `review/tests.rs`
  `r9_m1_evicted_secret_text_node_fails_closed_and_drops_cached_say_all`,
  `r9_m1_evicted_secret_screen_zone_aborts_line_say_all` (evict + tombstone),
  `r9_m1_secret_flags_fail_closed_for_gone_and_miss`,
  `r9_m1_object_copy_after_secret_eviction_is_empty`,
  `r9_m1_screen_line_review_drops_cached_plaintext_after_eviction`; the BUG-C test
  `r8_screen_say_all_ignores_unmirrored_zone_targets_and_still_aborts_known_secret` still
  passes.

### R9-M2 — exact `i32::MAX` wire offsets

- `crates/gorca-connector-atspi/src/text/mod.rs:50`: `WIRE_MAX = i32::MAX - 1`;
  `wire_offset` returns an offset only when `< WIRE_MAX`, otherwise clamps `len` to
  `WIRE_MAX`. `at_offset` (`:213`) clamps any offset `>= WIRE_MAX` through `char_count`.
  Window/selection `GetText` endpoints and `format::run` also go through the clamp helpers.
- `crates/gorca-core/src/review/text.rs:42`: `MAX_LINE_OFFSET = (i32::MAX - 1) as u32`;
  `next_line_offset` (`:1179`) and `normalize_unit` (`:1198-1203`) cap all offsets to it.
- Regressions: `wire_numbers_are_clamped_not_wrapped` (exact `i32::MAX` and margin),
  `r9_m2_next_line_offset_never_emits_i32_max` (pathological `0..i32::MAX` line and
  maximum-boundary line).

## Should-fix

- **R9-S1** `crates/gorca-connector-atspi/src/fetch/mod.rs:561-585`: one absolute 10 s
  wall-clock budget (`APP_INFO_RETRY_BUDGET`) bounds the initial call and all retries;
  per-call deadlines clamp to the budget, sleeps shorten to the remaining budget, and the task
  stops on `shutdown`/`gone` cancellation. Late identity still resolves within 10 s (normal
  GTK4 ~1.4 s). Test `identity_retry_waits_and_calls_stay_inside_one_total_budget`.
- **R9-S2** `crates/gorca-core/src/review/text.rs`: `TextModel.unit` records the app's text
  unit (plumbed by `MirrorDirectory::text_unit`, `directory.rs:34,97`; production call sites
  `commands.rs:2763,3839`). `next_line_offset` compares the wire span with width in that unit
  (UTF-16 for Gecko astral lines). Zero-width lines step past their terminator slot; backward
  prefetch caches contiguous zero-width blank rows; `locate` assigns the newline gap after a
  non-last GTK4 line to that line; interior zero-width replies are accepted when the total is
  known. Zone source ranges use the unit width. Tests
  `r9_s2_utf16_astral_lines_measure_width_in_utf16_units`,
  `r9_s2_zero_width_blank_lines_advance_and_gaps_locate`, plus the existing GTK4/GTK3 suite.
- **R9-S4** `crates/gorca-core/src/runtime.rs:2251`: `pointer_surfaces` always merges the
  desktop-listed windows into the scanned surface set (deduped), so a window outside the
  4096-node scan cap is still considered.

## Gates

- `cargo fmt --all` — clean; `cargo fmt --all -- --check` clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — pass.
- `cargo test -p gorca-connector-atspi --lib` — 225 passed, 0 failed, 3 ignored.
- `cargo test -p gorca-core --lib -- --test-threads=4` — 1643 passed, 0 failed, 10 ignored.
  A default-parallel run hit the known timing-sensitive `doc_actor::fuse::tests` flakes
  (`a_big_first_block_fuses_in_bounded_time` once, `storm::a_streaming_leaf_costs_a_bounded_number_of_fusions`
  once); both pass individually and in the 4-thread full run.
- `cargo run -q -p xtask -- deps|strings|legacy` — all ok (deps 48 crates, strings 1218
  literals, legacy clean).
- Build dir `/tmp/gorca-r9fix-target` (debuginfo off, jobs 8) removed; root disk unchanged
  (4.8 GB free).

## Files changed (beyond the three named files)

`directory.rs` (text-unit accessor), `review/model.rs|build.rs|cluster.rs|terminal.rs|pointer.rs`
(`mirror_backed` field), `runtime.rs` (pointer surfaces merge), `connector-atspi/src/text/format.rs`
(wire clamp), tests. No commit.

## Remaining / open

- Real GTK4 interior zero-width blank-line `GetStringAtOffset(LINE)` behavior was not
  live-probed. Forward navigation from an unknown total still treats an empty reply at offset
  > 0 as end-of-text (the existing GTK4 end-probe contract); interior blanks are only accepted
  when the total is known or via backward prefetch. A live GTK4 probe is needed before
  relaxing the forward end rule.
- R9-S3 (`tests/parity/r4_run.py` auto-read coverage, README) belongs to test-engineer;
  R9-S5 docs/test-key hygiene belongs to tech-writer.
