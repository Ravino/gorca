# M15 S-7 — Fold, FindIndex and find flow (rust-engineer)

Run date: 2026-12-19 (report path per plan: 2026-12-21). No commits made; no live
session touched; all builds used a dedicated target outside the repo.

## Landed

- **Shared folding** (`crates/gorca-text/src/fold.rs`): NFC + full case fold + `ё`→`е`,
  plus `FoldedText` with a per-folded-scalar original scalar offset map. The chooser
  filter (`crates/gorca-core/src/chooser/fold.rs`) now delegates to this shared function.
- **Lazy `FindIndex`** (`crates/gorca-core/src/find/`): folded text keys, scalar offset map,
  line starts, wrap-once scan (`memchr::memmem` non-overlapping), ordinal/total counts,
  generation cancellation, inline scan up to 16k folded scalars and background scan above
  that; 8M-scalar cap with `truncated` (total omitted).
- **Document surface** (`find/doc.rs`, `find/sources.rs`): index built from one
  `DocRead::snapshot()` taken only during the build; the snapshot is dropped before search
  and reply. Secret document nodes are replaced by NUL sentinels without reading their text;
  X-11-style lines (password prompts and following lines, PEM blocks, token prefixes/JWTs,
  credential assignments, long high-entropy runs) are excluded. One cached index per
  document revision is released on `DocNotice::Changed`/`Gone`.
- **Review surface** (`find/review.rs`, `review/commands.rs`): find over the current
  `LineModel` (geometry, terminal, document, text) in Focus/Review; a cold model uses the
  existing review build; tracked terminal screens build from the held screen without IPC.
  Review cache is keyed by `(ModelId, terminal secret_hold)`, so a hold-off index is never
  used while the fail-closed hold is on and a hold index is rebuilt when it clears.
- **Flow** (`find/flow.rs`, `reader.rs`, `runtime.rs`, `browse/commands.rs`): `browse.find`
  opens `Prompt{Find}`; submit records in-memory history and starts a pending find;
  `browse.find_next/prev` (F3/Shift+F3) repeat from the current position; history Enter
  reruns from the current surface; results validate mode, surface, revision and cursor;
  any key/focus/mode change or doc revision cancels pending work (generation bump).
  Match speech says "wrapped" (when `report.find_wrap`) and `match N of M` (when
  `report.find_count` and M is known); zero/no-query outcomes are spoken. `browse.find*`
  are `Implemented`; the old S-2 command-list count test was updated 122→125.
- **i18n**: en/ru `find-wrapped`, `find-match-count`, `find-no-matches`, `find-no-query` in
  `crates/gorca-i18n/catalog/{en,ru}/system.msg`.
- **Tests**: fold/map/wrap/single/zero/truncation/stale generation in `find/tests.rs`;
  browse find prompt/F3/wrap/flags/quick-nav/history/async cancellation/revision/C-4
  secret canary in `browse/tests.rs`; review fixed-model and tracked-terminal find in
  `review/tests.rs`; private-session run of the find flow tests; ignored release W5 test in
  `find/latency_tests.rs`.

## Verification

All commands ran from `<repo>` after `. ./env.sh` with
`CARGO_TARGET_DIR=/tmp/gorca-s7-target` (removed afterwards).

| Check | Result |
|---|---|
| `cargo fmt -p gorca-core -p gorca-text` | clean |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` | pass |
| `cargo test -p gorca-core -p gorca-text -p gorca-i18n --offline` | pass |
| `tools/private-session.sh --no-display -- cargo test -p gorca-core --lib --offline find_ -- --test-threads=2` | 13 passed, 0 failed, 1 ignored (W5) |
| `cargo run -p xtask --offline -- deps` | all rules ok |
| `cargo run -p xtask --offline -- strings` | ok (1092 literals, 211 allowed) |
| `cargo run -p xtask --offline -- legacy` | ok |
| W5 release ignored test | pass, numbers below |

### W5 (100k nodes, warm index)

Command:
`cargo test --release -p gorca-core --lib find::latency_tests --offline -- --ignored --nocapture`

Output:

```
W5 100k nodes: folded 1194312 scalars (1194312 orig), cold build 135.18211ms
W5 warm find next: p50 908.702µs p99 1.028253ms; prev: p50 905.117µs p99 1.01197ms
```

- Gate: p99 ≤ 5 ms ceiling (target 2 ms). Met for both directions; cold build reported
  separately (not gated), 135 ms for ~1.19M folded scalars.
- Conditions: governor `powersave`, load average 4.54 (20:18 MSK); results are not a quiet-host
  measurement. The test is `#[ignore]`; rerun on a quiet host with the command above.

## Risks / open questions

- `crates/gorca-bench/src/e2e/m8_steps.rs:605` still marks the `EL.find` step as an
  expected failure because `browse.find` was `Planned(M7)`. The e2e/bench owner (S-10)
  should update that expectation and run the Firefox/Chromium find e2e.
- S-7's own exit criteria are unit/perf/safety tests; no D-Bus/AT-SPI integration test was
  in S-7's planned paths. CH4's full cross-sink private-session canary sweep and e2e-m8
  find remain S-10 acceptance work. Find surfaces themselves are canary-tested at unit and
  flow level, and the find flow tests were run inside `private-session.sh --no-display`.
- The X-11 filter is the documented conservative subset; over-marking lines is accepted
  for recall. Untracked terminals (no held screen) stay silent for find until a review
  step tracks the screen; tracked terminals are covered.
- Four internal X-11 literal patterns were added to `xtask/strings.allow` (not speech).
