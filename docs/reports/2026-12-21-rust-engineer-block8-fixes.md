# Block 8 M15 review fixes (rust-engineer)

Date: 2026-12-21. Scope: must-fix 1–5 and relevant should-fix/nits from
`docs/reports/2026-12-21-reviewer-block8.md`, in `gorca-core` and the daemon clipboard owner
watch. No commits; private test targets only (`/tmp/gorca-b8-target`, debuginfo off).

## Fixes

### MF-1 — key release no longer cancels a pending find
- `crates/gorca-core/src/commands/keys.rs:19-24`: `find_cancel_pending()` runs only for pressed
  non-release intents. The Enter release after submitting a query no longer bumps the generation
  or clears `pending`.
- Regression tests:
  - `crates/gorca-core/src/browse/tests.rs:5722` — cold web-document find with a listener
    survives an explicit release, answers through the listener and speaks line + match count.
  - `crates/gorca-core/src/review/tests.rs:1650` — cold review find (`ReviewBuild` then worker
    job) survives its submitting key release and enters review with the expected speech.

### MF-2 — deep secret ancestry
- `crates/gorca-core/src/speakable.rs:28`: `secret()` walks to the root bounded by
  `live_len() + 1` instead of stopping after 64 ancestors.
- Tests at depths 70/512/600 cover speech (`speakable.rs:120`), find
  (`find/tests.rs:538`), copy (`browse/copy.rs:651`) and elements label/detail
  (`chooser/sources/elements.rs:1653`). No canary reaches any sink.

### MF-3 — X-11 prompt context
- `crates/gorca-core/src/find/doc.rs:84-205`: excluded (secret) nodes contribute structural
  breaks without reading secret text; a line with excluded sentinels classifies its visible
  prefix before sentinel runs as a secret prompt, arming `SecretLines` for following lines.
- `crates/gorca-core/src/find/mod.rs:363-380`: shared `SECRET_STATE_LOOKBACK_LINES` and
  fail-closed `SecretLines::force_secret_prefix()`.
- `crates/gorca-core/src/browse/copy.rs:367` and `project`: projection preserves breaks around
  skipped secret nodes and seeds `SecretLines` from preceding document lines before filtering
  the selection.
- Tests: `find/tests.rs:582`, `browse/copy.rs:671`, `browse/copy.rs:692`.

### MF-4 — elements filtering off the Reader
- `crates/gorca-core/src/chooser/sources/elements.rs`:
  - bounded filtered-order cache (`MAX_CACHED_FILTERS=8`, `MAX_CACHED_FILTER_INDICES=2M`,
    revision/query keyed; `:488-547`);
  - `Shared::filtered_page` (`:551`) performs key build/match/filtered page from an owned
    snapshot outside `DocRead::with`, with generation cancellation;
  - `page()` (`:807`) serves only a cached/ready order; any uncached query with a listener is a
    worker job (`Pending`), including small categories; listener-less fixtures keep a bounded
    synchronous path;
  - `count()` (`:793`) returns `Some` for a filtered count only from a ready cached order;
  - worker panic path now answers current + queued jobs with `PageError::Unavailable` and resets
    running/queued state;
  - `key_of_node` and `item_of_node` reuse the computed label for detail (nit 2).
- Tests: extended `a_cold_filter_builds_keys_on_a_worker_and_replies` (`:1502`), new ignored W4
  filtered latency test `w4_filtered_page_on_10k_nodes_stays_off_the_reader` (`:1961`).

### MF-5 — review find index and flat offsets
- `crates/gorca-core/src/find/flow.rs:365-430`: cold review index build with a listener is a
  `FindJobSource::Review` worker job with generation cancellation; listener-less fixtures keep
  the synchronous path. The worker returns the index for the single review cache slot.
- `crates/gorca-core/src/find/sources.rs:120-130`: worker builds review index via
  `build_review_index` with the job generation/cancel.
- `crates/gorca-core/src/review/model.rs:152-188`: `flat_starts` prefix table built once per
  `LineModel`; `find/review.rs:98` (`review_flat_at`) uses O(1) `flat_line_start`.
- Tests: `review/tests.rs:1650`; ignored large-model test
  `gates_review_find_index_build_stays_off_the_reader` (`:1706`) on a 1500-line terminal.

### Should-fix and nits
- **SF-5**: `find/mod.rs` bounds cached doc indexes (`MAX_CACHED_DOC_INDEXES=4`,
  `MAX_CACHED_DOC_SCALARS=MAX_INDEX_SCALARS`, `doc_lru`); test `find/tests.rs:655`.
- **SF-6**: `crates/gorca-daemon/src/clipboard.rs:130-207` installs the replacement owner watch
  while continuing to service the old watch (overlap), then swaps; keeps old watch on failed
  renewal; initial subscription retains backoff. New test
  `owner_watch_overlapping_renewals_keep_delivering_signals`.
- **SF-7**: backward `skip_origin=false` prefers an explicit origin match before `last_before`/
  `last_after` (`find/mod.rs:245-307`); test `find/tests.rs:439`.
- **SF-8**: `ChannelFindListener` retries `try_send` up to `DONE_SEND_TIMEOUT=100ms`, then logs,
  increments `dropped()`, and never silently drops (`find/sources.rs:182-228`); test `:319`.
- **SF-9**: `chooser/engine.rs:429` validates the item before selecting actions/action; vanished
  secondary activation yields `ItemUnavailable`; test `elements.rs:1697`.
- **SF-10**: `clipboard.rs:465` recognizes the physical C keycode, the compiled keymap's
  `browse.copy` chord, and the legacy Latin/Cyrillic keysyms; test `browse/tests.rs:6125`.
- **SF-11**: read errors map `Unavailable` to not-available and transient/failed classes to a
  new `clipboard-read-failed` catalog message (`clipboard.rs:633`; `gorca-i18n` en/ru catalogs);
  test `commands/tests/clipboard.rs:108`.
- **Nit 3**: elements worker panic path cleans up queued/current jobs.
- **Nit 2**: label computed once for key/detail.

## Verification

Environment: `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-b8-target`,
`CARGO_PROFILE_DEV_DEBUG=0`, jobs 10–14. Debug target; `/tmp` 2.1 GB free at peak, so
release-mode latency tests were not run.

- `cargo test -p gorca-core --lib --offline -- --test-threads=6`: **1500 passed, 0 failed,
  10 ignored** (70.9 s).
- `cargo test -p gorca-core --lib --offline -- --ignored --nocapture` (the two new latency
  tests, debug build):
  - W4 filtered 10k: cached count+page p50 184.5 µs, p99 227.4 µs; new-query dispatch
    p50 644 ns, p99 1.846 µs (targets 15 ms / 2 ms; ceilings 50 ms / 5 ms).
  - W4 open unfiltered 10k: p50 263.9 µs, p99 348.3 µs.
  - review cold find submit on 1500 lines: 194.5 µs (target 2 ms, ceiling 5 ms).
- `cargo test -p gorca-core --lib --offline -- chooser::`: 71 passed, 2 ignored.
- `cargo test -p gorca-core --lib --offline -- find:: browse::copy:: speakable::
  chooser::sources::elements:: chooser::engine:: commands::tests::clipboard review::tests::`:
  116 passed, 4 ignored.
- `cargo test -p gorca-i18n --offline`: 28 passed.
- `cargo test -p gorca-daemon --lib --offline clipboard::tests::`: 8 passed, 1 ignored
  (private Shell rig ignored).
- `cargo clippy -p gorca-core --lib --tests --offline -- -D warnings`: clean.
- `cargo clippy -p gorca-daemon --lib --tests --offline -- -D warnings`: clean.
- `cargo run -p xtask --offline -- deps`: dependency/environment/entry rules ok (47 crates,
  329 packages).
- `cargo run -p xtask --offline -- strings`: ok (1115 literals, 230 allowed). Added allow
  entries for new copy test fixture text and the daemon renewal debug log; changed test prompt
  to avoid a trailing space.
- `cargo run -p xtask --offline -- legacy`: legacy and host feature rules ok.

## Remaining / notes

- `cargo clippy --workspace --all-targets --offline -- -D warnings` fails only in
  `crates/gorca-bench/src/e2e/web.rs:125` (`b_u8 as u32`, two `cast_lossless` errors) — outside
  my assigned files (e2e harness owned by test-engineer); not touched.
- Full `gorca-daemon` lib tests: 197 passed, 1 failed, 1 ignored. Failure is pre-existing and
  unrelated: `topology::tests::a_missing_rtkit_does_not_stop_the_arm` (`topology.rs:1151`,
  expected `"none"`, got `"fifo:15"`); it also fails alone. Not touched.
- First full `gorca-core` run had one timing flake
  (`doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time`, 632 ms vs bound); it
  passed alone (187.7 ms) and the second full run was clean.
- Release-mode latency tests remain ignored for gate runs due to `/tmp` space; debug numbers
  above are well under target.
- `xtask strings` test-skip tracking stops at the pre-existing `'\u{FFFC}'` char literal in
  `browse/copy.rs`, which is why the new test fixture strings needed explicit allowlist entries.
- MF-10 e2e evidence and unrelated M23-0 must-fixes remain with the other agents.
