# M23-0 fact runtime — Block 8 re-review fixes (MF-R2-1, SF-R2-1)

Date: 2026-12-21
Scope: `crates/gorca-fact-api` only (`src/runtime.rs`, `src/state.rs`, `tests/runtime.rs`,
`examples/m23_bench.rs`). No commit, no live session, no files outside this crate touched.
Temporary build directories under `/tmp` were removed after the measurements.

## Fixed

### MF-R2-1 — wide quarantine now applies per stable identity; `process_fact` fails closed

- `runtime.rs`: removed `effect_target`, which ignored `BookChange.identity` and mapped every
  change of a peer to the lowest attached source at that scope. `apply_book_event` now resolves
  each `BookChange` with `change.identity`/`change.scope`, returning every attachment whose
  registered `StableIdentity` equals `change.identity` at that scope (aliases sharing one
  identity under several `SourceId`s are all returned), sorted by `(SourceId, Scope)`. Effects,
  `last_coarse`, port close/open, timers, cancellation, queued/parked cleanup and notices are
  applied to every affected attachment. No peer-only fallback remains.
- `runtime.rs` `process_fact`: liveness now requires both the cached coarse state and the
  session book's state for `(identity, scope)` to say facts may win. A stale cache cannot admit
  a quarantined identity.
- `state.rs`: `SourceBook` interns stable identities into compact `IdentityKey` handles; state
  keys are `(IdentityKey, Scope)`. Handles are refcounted by state entries and released (and
  reused) when the last state is evicted/forgotten, keeping the table bounded. The runtime stores
  the handle on each `Attachment`, so the per-fact book check is O(1) without cloning or hashing
  the identity strings. `attach` interns only after validation and the scope-cap check.
- Regression tests:
  - `tests/runtime.rs::wide_quarantine_updates_every_source_sharing_peer_and_scope`: two named
    sources `ext.a`/`ext.b` share peer `pkg` and scope `s1`; `ext.a` is also attached to `s2`/`s3`
    and triggers wide quarantine. Asserts both states become `Quarantined`, `ext.a` and `ext.b`
    ports close, `ext.b`'s queued fact is dropped, its post-wide valid offer is rejected
    (`PortClosed`) with no events, and wide-stage event order is identical across attachment
    orders.
  - `runtime.rs::tests::process_fact_fails_closed_for_a_quarantined_identity`: forces the stale
    coarse cache live after quarantine and asserts `process_fact` drops a valid fact with no
    events.
  - `state.rs::tests::tracking_is_bounded_across_navigations`: additionally asserts interned
    identity handles are released when states are purged/forgotten.

### SF-R2-1 — tombstone accounting is O(1) amortized / bounded

- `ScopeRegs` now keeps:
  - an incremental `live` counter (O(1) `live_len` for `admit_with` and `health`);
  - `reg.slot` into `keys`, making `remove` / `pop_entry` O(1) (no linear `keys` scan);
  - a `BinaryHeap<TombEntry>` ordered by `(ttl_deadline, expiry sequence)` with lazy
    validation (`expires_sent` + `tombstone_seq`), so `trim_tombstones` pops the earliest
    deadline in O(log n), never scans the map, and compacts stale heap entries when they exceed
    a bounded budget.
- `finish_admitted` goes through `ScopeRegs::store`, one map lookup per fact for both updates
  and inserts (removed the extra `get`/`get_mut` lookups added by the first draft).
- `ScopeRegs::len` (physical entries) semantics audited: it remains only for
  `diagnostics.pending_purges` and `wheel_limit`; live register counts use the incremental
  counter, and purge emptiness/pop use `is_empty`/`pop_entry`.
- Tests/bench:
  - `runtime.rs::tests::scope_regs_live_counter_and_bounded_tombstones` (live/revive/trim).
  - `tests/runtime.rs::mass_expired_tombstones_keep_live_counts_at_the_t2_ceiling`:
    three 16,384-register T2 waves with mass expiry between waves; checks live counts 16384/0,
    no `RegisterCap` rejections, and no pending purges.
  - New `m23_bench` mode `tombstone` (`M23_TOMBSTONE_CAP`, default 16384) measuring offer+admit
    in wave 2 (cap live + cap tombstones), health at 2x entries, and wave 3 with trimming.

## Verification

Environment: `CARGO_TARGET_DIR=/tmp/gorca-wasm-m23-r2{,-rel}`,
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_BUILD_JOBS=6` for the release run, pinned toolchain via
`. ./env.sh`.

- `cargo fmt -p gorca-fact-api -- --check`: exit 0. (`cargo fmt --all -- --check` still reports
  concurrent uncommitted edits in `crates/gorca-config/**`, not touched here.)
- `cargo clippy -p gorca-fact-api -p gorca-plugin-host -p gorca-fuse -p gorca-model
  --all-targets --offline -- -D warnings`: clean.
- `cargo test -p gorca-fact-api -p gorca-plugin-host -p gorca-fuse -p gorca-model --offline
  --lib --tests -- --test-threads=6`: all green.
  - gorca-fact-api: 53 lib, 4 `fuse_runtime`, 26 `runtime`.
  - gorca-plugin-host: 103 lib, 4 `audit_12a`, 3 `audit_12a_r2`, 2 `audit_12bc`,
    1 passed/1 ignored `audit_12bc_r2`, 12 `handoff`, 3 `placement`, 25 `runtime`.
  - gorca-fuse: 68 lib, computed 4, determinism 10, ivm 46, oracle 2, props 18, rare_groups 5.
  - gorca-model: 44 lib, fuse_fixture_registry 4.
  - Under heavy concurrent load one `handoff` run failed
    `replies_report_hot_and_cold_starts_and_arming_makes_a_worker_hot`; rerun alone and with
    `--test-threads=1` passed (12/12), and the final combined run passed 12/12.
- Release bench (`M23_ONLY=admit,tombstone cargo run --release -p gorca-fact-api --example
  m23_bench`, loadavg 8.40/6.25/5.30, governor powersave):
  - M-14 20,000 facts: per-fact offer+admit p50 766 ns, p95 935 ns, p99 1029 ns; offer p99
    172 ns; one-fact pump p99 817 ns; pump slice wall p99 49.7 µs, reported p99 49 µs.
  - SF-R2-1 tombstone cap=16384, waves admitted 16384/16384/16384, final registers 16384:
    wave2 offer+admit p50 709 ns, p95 842 ns, p99 970 ns; health at 2x entries p50 189 ns,
    p99 360 ns (mean 202 ns); wave3 trim offer+admit p50 1077 ns, p95 1313 ns, p99 1688 ns.
  - For comparison, the pre-fix debug probe reported 13.1 µs/fact at 1024 registers and
    16.7 µs/health call; the new implementation is flat across the T2 ceiling and health is
    ~200 ns at 32K entries on the loaded host.
- `cargo run -p xtask -- deps`, `strings`, `legacy`: dependency/environment/entry/host-feature
  rules pass; the workspace gate fails only on concurrent working-tree files outside this
  scope:
  - `xtask strings` PR-7 literals in `crates/gorca-core/src/browse/copy.rs` test data
    (lines 875-1028).
  - `xtask legacy` rule 12 in `crates/gorca-core/src/doc_actor/fuse.rs` (lines 618, 631, 632)
    and rule 14 secret checks at line 618.
  No `gorca-fact-api` strings/legacy violations.

## Remaining / risks

- The release M-14 p99 outcome (1029 ns vs the 1 µs target) was measured at loadavg 8.4 with the
  powersave governor; p50 is 766 ns vs 716 ns in the original quiet-ish run. Re-run on a quiet
  host to confirm the p99 gate before wiring M23 into core/daemon.
- `M23` is still not production-wired; the new two-source regression test documents the
  quarantine contract to carry into the wiring.
- MF-R2-2/MF-R2-3/MF-R2-4 and the non-fact-api should-fixes remain outside this task.
