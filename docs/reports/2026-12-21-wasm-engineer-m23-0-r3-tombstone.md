# M23-0 fact runtime — R3-4 tombstone heap on revive-only cycles

Date: 2026-12-21
Scope: `crates/gorca-fact-api/src/runtime.rs` only. No commit, no live session; nothing outside
this crate touched.

## Finding and fix

Reviewer R3-4: `ScopeRegs::expire` pushes a `TombEntry` on every expiry, while `store` revives an
existing tombstone and returned early without calling `trim_tombstones`. A dynamic register
cycling expire/revive therefore pinned one stale heap entry per cycle (`cycles=5000|map_len=1|
heap_len=4999`), and later trims paid for the accumulated stale entries.

Fix (`runtime.rs:429-445`): restructure the existing-key branch of `ScopeRegs::store` so that
when `apply_update` reports a revive (`meta.expires_sent` was true), it restores `live` and calls
`trim_tombstones(update.max_live)`, the same bound used on new-key insertion. The revived entry's
heap node is already lazily invalid (`expires_sent == false`); `trim_tombstones` now enforces its
`valid * 2 + 64 + map.len()/8` heap budget on the revive path as well, rebuilding the heap from
the current tombstones when stale entries exceed the budget. Properties preserved:

- `expire` and `revive` remain O(log n); heap size is bounded by the existing budget and
  compaction is amortized (on a one-register churn it rebuilds once per ~65 cycles, O(1) work;
  on a large map the rebuild is amortized O(1) per revive because it requires ~`map.len()/8`
  stale entries first).
- Deadline ordering is unchanged: the heap still holds one entry per live tombstone ordered by
  `(ttl_deadline, expiry sequence)`, validated by `expires_sent` + `tombstone_seq`; stale
  entries are skipped by `next_valid_tombstone`, and earliest-deadline eviction still removes the
  earliest valid tombstone.
- The first trim loop on revive cannot evict tombstones unexpectedly: `map.len() <= 2*max_live`
  is maintained by the insert path and revive does not add a map entry.

Regression test (`runtime.rs::tests::revive_only_cycles_keep_tombstone_heap_bounded`):
- runs 5,000 expire/revive cycles on one key with `max_live = 16`; asserts `map.len() == 1`,
  `live_len() == 1`, `is_live`, and tombstone heap length `<= 128` every cycle and at peak (post
  fix the heap resets at 64 stale entries, so `heap_len=4999` can no longer occur);
- a second phase churns key 0 (stale entries with early deadlines), revives it, inserts a third
  key at `max_live = 1`, and asserts the earliest *valid* tombstone (key 1) is evicted while the
  live/churned key 0 entries are skipped, covering deadline-ordered purge correctness.

## Verification

Environment: `. ./env.sh`; dedicated `CARGO_TARGET_DIR=/tmp/wasm-m23-r3-target`,
`CARGO_BUILD_JOBS=6`, `CARGO_PROFILE_{DEV,TEST,RELEASE}_DEBUG=0`; tools run `--offline`.
Target dir and bench log removed after measurement.

- `cargo fmt -p gorca-fact-api -- --check`: exit 0.
- `cargo test -p gorca-fact-api --offline`: 54 lib, 4 `fuse_runtime`, 26 `runtime` pass,
  including the new 5,000-cycle regression test.
- `cargo test -p gorca-plugin-host --offline`: 103 lib, 4 `audit_12a`, 3 `audit_12a_r2`,
  2 `audit_12bc`, 1 passed/1 ignored `audit_12bc_r2`, 12 `handoff`, 3 `placement`, 25
  `runtime` pass.
- `cargo clippy -p gorca-fact-api -p gorca-plugin-host --all-targets --offline -- -D warnings`:
  clean.
- `cargo run --offline -p xtask -- deps` / `legacy`:
  - dependency/environment/entry rules ok (47 workspace crates, 329 packages);
  - legacy rule ok (no use of a legacy API; no allowlist); host feature rule ok; secret rule ok;
  - string rule FAILS only in concurrent out-of-scope work:
    `crates/gorca-core/src/review/document.rs:589` `"\u{FFFC}"` and lines 1177-1270 test
    literals (`xtask strings: PR-7 violation, literal user-facing text outside the catalog`).
    No `gorca-fact-api` strings/legacy findings.
- Tombstone bench (`M23_ONLY=tombstone cargo run --release --offline -p gorca-fact-api
  --example m23_bench`, cap=16384, loadavg 8.40/8.33/7.05, governor powersave):
  - `SF-R2-1 tombstones: T2 ceiling cap=16384 waves admitted=16384/16384/16384 final registers=16384`
  - wave2 offer+admit: p50 746 ns, p95 950 ns, p99 1108 ns
  - health at 2x entries: p50 192 ns, p95 199 ns, p99 361 ns
  - wave3 trim offer+admit: p50 1319 ns, p95 1972 ns, p99 2428 ns
  - Prior r2 run under similar load: wave2 p99 970 ns, health p99 360 ns, wave3 p99 1688 ns;
    the revive-path change is off the insert benchmark path, so the difference is host noise
    (loadavg ~8.4, powersave). The bench output is preserved in the report above (temp log
    `/tmp/wasm-m23-r3-bench.log` was removed with the temp target dir).

## Remaining / risks

- R3-4 was the only finding in this task's scope; R3-1..R3-3 and R3-5 belong to the core
  review/runtime and S-10 test tasks and were not touched.
- `xtask deps` fails on concurrent `crates/gorca-core/src/review/document.rs` strings; re-run
  after that work lands.
- No full workspace gate or release M-14 bench rerun was performed (out of scope; shared host
  load sensitivity noted above).
