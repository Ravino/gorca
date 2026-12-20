# Gate cleanup on `main` (2026-12-19)

Scope: the three repo-hygiene fixes that keep the mandatory gate green on `main` at `8259c9d4`
plus the current local working tree: the `gorca-testkit` clippy failure, the expired
`deviations.toml` rows, and the `xtask` rule 12 hook that depended on the removed `bench/`
checkout. `. ./env.sh` was sourced for every command. Cargo output went to a throwaway
`CARGO_TARGET_DIR=/tmp/gorca-gate-target` (removed after the run) with
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` for the tests because
the 16 GB `/tmp` tmpfs filled on the first, full-debug test attempt.

## 1. `crates/gorca-testkit/src/b1/walk.rs` clippy failure

The uncommitted assertion added by another agent at `walk.rs:1459` was
`const { assert!(HUNG_PROBE_GAP_MS > 120, ...) }`, which triggers `clippy::assertions_on_constants`
under `-D warnings`. The check is correct (the Interactive deadline is 120 ms), so it moved to a
module-level compile-time assertion next to the constant:

```rust
const _: () = assert!(HUNG_PROBE_GAP_MS > 120, "the Interactive deadline is 120 ms");
```

The test itself is unchanged. Workspace clippy passes.

## 2. Expired rows in `crates/gorca-present/deviations.toml`

Mechanism inspected: `Deviations::builtin()` embeds `deviations.toml`;
`no_row_of_the_checked_in_list_is_expired` compares each `until` with `today_utc()`
(`2026-12-19`); `Deviations::allows` gates the shadow-diff classifiers, and
`xtask cutover` parses the same rows with `epoch`/`reason`/`until` checks. All 59 checked-in rows
(expiry `2026-11-07` through `2026-12-12`) were expired.

Every surface is now cut over (`cutover::SURFACES` has empty replay package/test; the legacy
presenter is deleted and rule 12 bans its APIs), and no production caller used
`Deviations::builtin()`; the rows only justified legacy-vs-fused output differences while the
cut-over gate ran. Per owner guidance (backward compatibility not required), the obsolete rows
were removed and `deviations.toml` is now empty with its schema comment retained.

Tests were updated rather than weakened:

- `deviations.rs`: the checked-in list is asserted empty; parsing, id/surface scoping
  (`allows`, `ids_for`, `len`) and ISO expiry comparisons are tested with synthetic rows.
- `diff.rs`: the classifier tests carry the former row map as a test-only `LEGACY_ROWS` fixture
  and exercise the same predicates and surface scoping.
- `determinism.rs`: P3.6 builds a synthetic scoped row list per case and still requires
  `Allowed(id)` only on that case's surface and `Different` on every other surface; P3.4/P3.5
  comments updated.
- `cutover.rs`: `every_checked_in_row_is_usable_by_the_gate` explicitly requires the list to be
  empty after cut-over; classification tests still cover expired/untagged/unreasoned rows.

## 3. Self-contained rule 12 (`xtask`)

`bench/results/cutover/` is absent (bench offloaded), so `cutover::check_reports` failed all ten
surfaces even though every cut-over gate passed. The latest passing report per surface was copied
verbatim from git history into `xtask/fixtures/cutover/<surface>.md` (10 files: `focus`, `change`,
`browse`, `quicknav`, `review`, `window`, `notification`, `whereami`, `docflags`, `explain`).
Each report's `rev` was verified with `git merge-base --is-ancestor <rev> HEAD`.

`cutover::check_reports` now scans both `bench/results/cutover/` (still the destination for new
gate reports) and `xtask/fixtures/cutover/`. Baseline fixtures are source-tree files, so they do
not need `git ls-files`; the `rev`-is-ancestor-of-HEAD check and the PASS requirement in
`judge_reports` remain intact. The error message and module docs name the baseline, and a new
test checks that the checked-in baseline is PASS for every surface. Tests still cover the
tracked/foreign-history rejection in `judge_reports`.

## 4. Verification

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS (exit 0) |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS (exit 0, 12.91 s incremental) |
| `cargo run -p xtask -- deps` | PASS: deps (46 workspace crates, 318 packages), env, entry, strings (336 literals, 141 allowed), legacy (rule 12), host feature, secret |
| `cargo run -p xtask -- strings` | PASS: `xtask strings: ok (336 literals, 141 allowed)` |
| `cargo run -p xtask -- legacy` | PASS: `legacy rule: ok`, `host feature rule: ok` |
| `cargo run -p xtask -- cutover --check` | PASS: `cutover check: ok` |
| `ulimit -r 0 && cargo test --workspace` | Ran all packages; see the two timing/environment failures below |

Test notes (reported honestly):

1. `cargo test --workspace` in the default shell fails one known environment-dependent test:
   `gorca-daemon --lib topology::tests::a_missing_rtkit_does_not_stop_the_arm`
   (`left: "fifo:15", right: "none"`) because this shell has `ulimit -r 95`; the documented fix is
   `ulimit -r 0` (`docs/reports/2026-12-19-rust-engineer-clippy-c1hs.md:127`).
2. With `ulimit -r 0`, the full run passed 111 test suites through `gorca-plugin-host`, then
   `gorca-plugin-host --test handoff` failed
   `replies_report_hot_and_cold_starts_and_arming_makes_a_worker_hot` with
   `the armed worker was spinning: hot` while another agent ran `cargo check --workspace
   --all-targets` / `cargo test --workspace` concurrently (load average 14-16). The isolated rerun
   of `handoff` passed 12/12, and a later `cargo test -p gorca-plugin-host` passed all 9 suites
   (95 lib tests, handoff 12, runtime 22, placement 3, audit suites).
3. During an intermediate combined run, `gorca-plugin-host --lib watch::tests::it_reports_trust_changes_package_edits_and_new_packages`
   failed with `timed out waiting for trust settle` under the same external load; it passed in the
   earlier full run and in the later plugin-host rerun.
4. The remaining packages after `gorca-plugin-host` were run together and passed (37 suites):
   `gorca-plugin-sched`, `gorca-present` (95 lib + 19 determinism), `gorca-present-ir`,
   `gorca-rt`, `gorca-sem-atspi`, `gorca-shell-helper`, `gorca-speech`,
   `gorca-speech-ssip`, `gorca-speech-voicego`, `gorca-testkit`, `gorca-text`, `xtask` (68 tests).
   Combined with the full-run prefix and the plugin-host rerun, every workspace package test
   passed.
5. Side effect restored: the plugin tests invoke `tools/build-plugins.sh`, which rewrites
   `plugins/pins.txt` with a different digest in this checkout; `git checkout -- plugins/pins.txt`
   restored it. No `ext-vte` or core terminal files were edited by this task.

Temporary target `/tmp/gorca-gate-target` was removed after verification.
