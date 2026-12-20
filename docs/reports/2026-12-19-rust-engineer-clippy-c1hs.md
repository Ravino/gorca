# Release clippy and C1hs flake: root cause and diagnostics (2026-12-19)

Base: `main` `8259c9d4` plus the local changes in this task. Host: Debian 13, 16 CPUs, 30 GB RAM,
live desktop running; every e2e run below used `tests/harness/run-isolated.sh` (private session and
a11y buses, private runtime dir), never the live session. Raw outputs and reader logs:
`docs/reports/2026-12-19-rust-engineer-c1hs-results/`.

## 1. Release-profile clippy

`docs/reports/phase2-acceptance.md` item 6 reported `cargo clippy --release` failing at
`crates/gorca-mirror/src/store/mod.rs` (`debug_check(&self)` unused `self` with
`debug_assertions` off). At this base commit `be7e37f6d` had already added
`#[cfg_attr(not(debug_assertions), allow(clippy::unused_self))]`; the first run of
`cargo clippy --workspace --all-targets --release -- -D warnings` on the untouched base finished
clean in 30.24 s. The acceptance report entry is stale for this tree.

The allow is now replaced with proper gating: `debug_check` and its five call sites
(`crates/gorca-mirror/src/store/mod.rs:834,1133,1181,1239,1328`; definition at `1403`) are `#[cfg(debug_assertions)]`,
so release builds contain no debug invariant check and no lint allow. Dev tests still run the
invariant check after every mutation of a small mirror.

Workspace-wide clippy (dev and release) after the edit is currently blocked by an uncommitted change
outside this task's paths: `crates/gorca-testkit/src/b1/walk.rs:1459` (`assertions_on_constants`,
`assert!(HUNG_PROBE_GAP_MS > 120)`, added by another agent's working tree; it is not in `HEAD`).
The owned crates pass both profiles (see Gate below).

## 2. C1hs lost flake

### Scenario and stimulus

`crates/gorca-bench/src/e2e/m3.rs:448` (`c1hs` -> `c1h_run`, line 466): 1200 iterations of a RIGHT
key press through `fake_mutter.py` and an application `text-caret-moved` event on node `long`,
8-16 ms apart, while the 50k events/s storm runs on another application. A probe is credited when
its expected character is SPEAKed in `[t_key_i, t_key_{i+1})` (`score`, `m3.rs:263`); p99 gate 4 ms,
`lost <= 0` on the worst repeat.

### Commands and measurements

Invocation used for all stress runs:

```sh
tests/harness/run-isolated.sh <repo>/target/release/e2e run \
  --label c1hs-burn8-a --repeats 10 --only C1hs \
  --reader daemon:<repo>/target/release/gorca,--impersonate-orca \
  --reader-env GORCA_M3=1 --out <dir>
```

with 8 threads of `target/release/gorca-hog --threads 8 --secs 520` started in the same shell.

| run | load (loadavg at rounds) | repeats | repeats with lost > 0 | lost values | p99 (median, min-max) |
|---|---|---|---|---|---|
| baseline, no hogs (`20261218T210943Z`) | 4.4 | 1 | 0 | 0 | 0.812 ms |
| `burn8-a` | 3.4 -> 21.7 | 10 | 5 | 3, 1, 1, 1, 2 (8 total) | 4.14 (2.50-7.47) ms FAIL |
| `burn8-b` (diagnostic build) | 6.9 -> 11.9 | 5 | 0 | 0 | 2.66 (2.26-3.20) ms PASS |

`burn8-b` ran after the host load dropped; the flake needs a descheduling stall longer than the
inter-key gap, so it is load-dependent, as the earlier 0 of 80 at load 10-14 and 6 of 20 under 8
busy loops already showed.

### Root causes (two distinct mechanisms, no lost-key race)

1. **Late speech vs the sampling boundary (6 of the 8 lost probes).** `score` closes probe i's
   window at the *next key's emit time* (`t_key_{i+1}`); the latency itself is measured from the
   app caret emit (`t_ev_i`). Under CPU contention `t_ev_i -> SPEAK` rose to 11-21 ms while the
   harness interval shrinks to 9-20 ms when the app's emit is delayed. The character is spoken,
   just after the next key, and is counted lost. Examples from `burn8-a` notes:
   - lost #873 `q`: emit +1.46 ms, next key +12.34 ms, SPEAK `q` +13.59 ms (12.1 ms after emit);
   - lost #331 `u`: SPEAK +14.51 ms, next key +14.05 ms (0.46 ms late);
   - lost #664 `p`: SPEAK +21.61 ms, next key +20.27 ms (21.1 ms after emit).
   Under this load the p99 gate also fails (4.14 ms), so the latency is real; the `lost` count
   misattributes late-but-spoken characters when only a few happen.

2. **Caret coalescing in the focused app's stalled ingress (2 of the 8 lost probes).** Per-app
   ingress coalesces `CaretMoved` last-writer-wins per node (ADR-0001 R-2, ADR-0007 EV-1). When
   the text app's actor is descheduled for longer than the inter-key gap, two caret events land in
   one drain and the older is dropped before the Reader ever sees it. Evidence: lost #933 `y` and
   lost #67 `q` have no SPEAK at all around the key, and their two repeats are exactly the ones
   whose shutdown counters show fewer caret presentations than keys:
   `keys_seen: 1200`, `window_hits: 1199`, `caret_correlated: 1199, caret_uncorrelated: 0`
   (round 4) and `window_hits: 1199, caret_correlated: 1198, caret_uncorrelated: 1` (round 7),
   while all other repeats had `window_hits: 1200`. This is a designed supersession at the
   coalescer, not a lost key or a Reader race.

3. **Conservation checks rule out the input lane, queues and speech lane.** In all 10 `burn8-a`
   repeats: `keys_seen: 1200`, `events_dropped: 0`, `TextCounters.fetches: 2` (warm-up only),
   `utterances` 1232/1233 in core and the same `spoken` in the speech lane; `stale_dropped`,
   `superseded`, `inbox_dropped`, `muted_dropped`, `submit_failed` are all 0 (`replaced` 0 or 1);
   no WARN/ERROR line in any reader log; the key lane never logged a full channel. Core
   `stale_dropped` ~30-33 is focus query replies, not text.

The original acceptance event (5 of 1200 lost, consecutive, 60+ ms gap) matches mechanism 2: a
stall across five probes folds the intermediate carets/keys into the newest, and the older
characters are superseded. No product loss of the current key/caret was found.

### Changes made

- `crates/gorca-bench/src/e2e/m3.rs`: `lost_notes` now appends `; late: spoken X ms after the
  next key` or `; absent: no SPEAK of it around the key`, so the next failure is classified
  without guessing. Unit tests `a_speak_at_or_after_the_next_key_is_lost_and_reported_late` and
  `a_missing_speak_is_reported_absent` pin the `[t_key_i, t_key_{i+1})` boundary and the labels.
- `crates/gorca-core/src/app_actor.rs`, `runtime.rs`: `AppRoute.coalesced` counts ingress records
  folded for the focused application; `CoreStats`/`CoreStatsSnapshot` exposes the total as
  `coalesced` in the shutdown `core stats` line (background storm coalescing is excluded). Test
  `caret_events_coalesced_before_a_pump_keep_only_the_newest_and_are_counted` in
  `crates/gorca-core/src/app_actor/tests.rs` proves two carets in one batch forward only the
  newest and report `coalesced = 1`.
- No change to the caret state machine or speech lane: both already match ADR-0007 (CR-1 one
  slot, stale speech cancelled/superseded); the loss is either the harness window or intentional
  ingress coalescing under a stall.

### Remaining risk / possible follow-up

- To eliminate mechanism 2 under CPU starvation, `CaretMoved` for the focused editable node would
  have to be ordered rather than last-writer-wins in `gorca-ingress` (or routed losslessly ahead
  of coalescing). That is an ADR-0001 R-2 / ADR-0007 EV-1 change in a crate outside this task's
  owned paths; not done here.
- Mechanism 1 means `lost` can count a late-but-spoken character when the emit-to-SPEAK latency
  crosses the next key. The gate was deliberately not relaxed (acceptance item 3); the new
  `late`/`absent` label makes the distinction explicit.
- `burn8-b` had zero lost at load 7-12; the rate under extreme load remains load-dependent.

## Gate

Run from `<repo>` with `. ./env.sh`; build artifacts in a private tmpfs target
(`CARGO_TARGET_DIR=/tmp/rust-engineer-target`, `CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0`) because the shared root filesystem was full
during this session. `ulimit -r` is 95 in this shell; the topology test
`a_missing_rtkit_does_not_stop_the_arm` expects no direct FIFO grant and fails with `fifo:15`
unless the test command runs with `ulimit -r 0` (lowering the soft limit is safe; the test passed
with it).

| command | result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | BLOCKED by foreign uncommitted `crates/gorca-testkit/src/b1/walk.rs:1459` (`assertions_on_constants`); `--workspace --exclude gorca-testkit --all-targets -- -D warnings` PASS (29.75 s) |
| `cargo clippy --workspace --all-targets --release -- -D warnings` | base HEAD PASS (30.24 s); after the edit BLOCKED by the same `gorca-testkit` test target; `--workspace --exclude gorca-testkit --release` PASS (37.56 s) and `-p gorca-mirror -p gorca-core -p gorca-bench --release` PASS (16.61 s) |
| `cargo test --workspace` | 1 failure, pre-existing and outside owned paths: `gorca-present` `deviations::tests::no_row_of_the_checked_in_list_is_expired` (`crates/gorca-present/src/deviations.rs:158`, today 2026-12-18, 59 rows in `deviations.toml` expired); `cargo test --workspace --exclude gorca-present` PASS (181 `test result: ok`, 0 failed) |
| `cargo test -p gorca-mirror -p gorca-core -p gorca-bench` | PASS (incl. 1192 core lib tests, new app-actor coalescing test, 2 new m3 harness tests) |
| `cargo run -p xtask -- strings` | PASS (336 literals, 141 allowed) |
| `cargo run -p xtask -- deps` / `legacy` | FAIL only rule 12: 10 cut-over PASS reports are under `bench/results/cutover/`, and `bench` is a symlink to the missing `/www/templehouse/data/offload/a11y` mount (known environment state); no other rule failed |
| `cargo xtask build-ext` | not run: no extension, WIT or plugin-surface change |

Note: `cargo test --workspace` runs `tools/build-plugins.sh`, which rewrote `plugins/pins.txt`
(tracked); that side effect was reverted to `HEAD` (wasm digest changed by the rebuild, not a
source change). The `late`/`absent` diagnostic and the coalescing counter are the only product
changes; no caret or speech behavior changed.
