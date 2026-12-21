# Watch test flaky fix and combined-tree gate

Date: 2026-12-21
Agent: rust-engineer

## Fix

File: `crates/gorca-plugin-host/src/watch.rs`.

Cause: the test helper `wait()` drained queued settle callbacks *after* the test had
already triggered the change. The watcher calls `on_change(Change::Trust)` and then
`on_settled()` immediately on the same thread for a trust-file write, so the settle
could already be queued when `wait()` ran; the drain discarded it and the helper waited
5 s for a settle that would never come (`timed out waiting for trust settle`).

Change (test-only):
- `wait()` no longer drains; it waits for the next buffered settle.
- Added `drain()` and call it before triggering each change in
  `it_reports_trust_changes_package_edits_and_new_packages` (change and settle
  channels), so stale events from the previous step cannot satisfy the next wait.
- No watcher production code changed.

## Verification

Toolchain sourced with `. ./env.sh`; dedicated target `/tmp/gorca-watch-target`,
debuginfo off (`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`).

- `rustfmt --edition 2024 --check crates/gorca-plugin-host/src/watch.rs`: ok.
- `cargo test -p gorca-plugin-host --lib watch::tests`: 4 passed, 0 failed.
- Targeted stress: compiled test binary run 100 times sequentially for
  `watch::tests::it_reports_trust_changes_package_edits_and_new_packages --exact`:
  **100 iterations, 0 failures**.
- `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo xtask deps`: pass (48 crates, 330 packages; all rules ok).
- `cargo xtask strings`: pass (1230 literals, 254 allowed).
- `cargo xtask legacy`: pass (legacy + host feature rules ok).
- `cargo xtask build-ext`: pass (ext-gnome-shell and ext-vte wasm installed).
- `cargo fmt --all --check`: **fail** on pre-existing unformatted changes by other
  agents (not touched):
  - `crates/gorca-connector-atspi/src/fetch/strategy_ref_tests.rs`
  - `crates/gorca-core/src/app_actor/fuse.rs`
  - `crates/gorca-core/src/app_actor/tests/fuse_tests.rs`
  - `crates/gorca-core/src/app_actor/tests.rs`
  - `crates/gorca-mirror/src/store/tests.rs`
- `cargo test --workspace --no-fail-fast`: **fail** on combined tree:
  - `gorca-core --test secret_x5_x6` (3 of 10 failed; each 5 s timeout in
    `wait_until`, `crates/gorca-core/tests/secret_x5_x6.rs:400`):
    `x6_verified_shell_lock_prompt_shape_is_secret_at_core_pipeline`,
    `x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret`,
    `x6_fetch_with_missing_intermediate_parent_fails_closed`. Reproduced standalone
    (`cargo test -p gorca-core --test secret_x5_x6`).
  - `gorca-daemon --lib`: `plugins::tests::the_compiled_in_pin_list_has_no_malformed_line`
    (`assertion failed: !r.pins.is_empty()`, `crates/gorca-daemon/src/plugins.rs:3565`).
  - `gorca-daemon --test b1_ic`: `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
    (`left: "fifo:15", right: "none"`, `crates/gorca-daemon/src/topology.rs:1151`).

The workspace test failures are in the combined tree (wasm-engineer R3-M1 changes
present); not modified here. `watch.rs` passes in the combined tree.

## Recheck after fmt / secret_x5_x6 fixes

- `cargo fmt --all --check`: pass.
- `cargo test -p gorca-daemon --lib plugins::tests::the_compiled_in_pin_list_has_no_malformed_line`: 5/5 pass (plus initial run).
- `cargo test -p gorca-daemon --lib topology::tests::a_missing_rtkit_does_not_stop_the_arm`: 5/5 fail, `crates/gorca-daemon/src/topology.rs:1151` `left: "fifo:15", right: "none"` (note: this test lives in `--lib`, not `--test b1_ic`; the filtered b1_ic invocation runs 0 tests).
- `cargo test -p gorca-daemon --test b1_ic` (full): 3/3 fail, SIGABRT after >60 s in the invalidation suite.

## Host-dependent daemon test fixes

- `topology::tests::a_missing_rtkit_does_not_stop_the_arm`: the host has RLIMIT_RTPRIO=95, so
  `place_lane` takes the legitimate direct `SCHED_FIFO` branch (`fifo:15`). The test now re-execs
  its child (`a_missing_rtkit_child`) under `prlimit --rtprio=0` (re-exec pattern like
  `runaway_child`), forcing the missing-rtkit branch and asserting `granted="none"`, `via="-"`,
  `realtime=false` and a `no rtkit:` error. 5/5 pass on this host; CI also runs non-RT.
- `gorca-daemon --test b1_ic`: SIGABRT root cause was not RT/memory/stack: IC-17's
  `stall_reader(1_800)` deliberately blocks all four daemon tokio workers for 1.8 s, which trips
  the M11 liveness OS backstop (`RUNTIME_STALL_ABORT=1000 ms`) and calls `std::process::abort`.
  The suite tests invalidation, not the watchdog; `make_with` sets `opts.test_no_liveness = true`
  (existing test knob). Full `b1_ic`: 3 passed, 0 failed (239 s).
- `cargo test -p gorca-daemon --lib`: 209 passed, 1 ignored.
- `cargo fmt --all -- --check`: clean. `cargo clippy -p gorca-daemon --all-targets -- -D warnings`:
  clean.
