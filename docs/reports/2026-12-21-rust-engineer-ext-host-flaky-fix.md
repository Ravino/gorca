# Fix flaky `gorca-ext-host` test `settings_are_per_extension_and_need_the_capability`

Date: 2026-12-21
Agent: rust-engineer
Task: release 0.2.0 CI tag run 50735416453 failed 1 of 28 tests in
`crates/gorca-ext-host --test ext`: Wasm sink received `call 2` before `call 1`.
The same commit passed on main run 50735409367.

## Root cause

`ExtHost` runs commands on `WORKERS = 2` OS threads that share one bounded job
queue (`crates/gorca-ext-host/src/host.rs:32`, `spawn_worker` at line 269, shared
`Arc<Mutex<Receiver<Job>>>`). Each command is a separate `Job::Command`
(`ExtHost::command` at line 906), and the worker executes it under the slot's
`Mutex<SlotInner>`. Two commands queued back to back can be picked up by the
two workers at the same time; the second worker can acquire the slot mutex
before the first one, so the guest runs the second invocation first and the
sink observes `call 2` before `call 1`. `std::sync::Mutex` is not FIFO, so this
is a real scheduling race in the test's assumption that two unpaced commands
are delivered in order on the sink. The host intentionally does not promise
cross-worker command ordering; the test's purpose is per-extension settings
and capability isolation, not command queue ordering.

The Native backend uses the same queue and worker pool, so it shared the race
even though only the Wasm run tripped it in CI.

## Fix

`crates/gorca-ext-host/tests/ext.rs:379`: wait for the first command's speech
(`call 1`) before issuing the second command, then wait for `call 2`. Added an
explicit `got.len() == 2` check and kept all original assertions (call 1, call
2, `calls == "2"`, `other/calls == None`). No functional assertion was weakened
and no host behaviour changed.

## Verification

Environment: `. ./env.sh`, dedicated
`CARGO_TARGET_DIR=/tmp/gorca-ext-host-target-r1`,
`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0`,
`ulimit -r 0`, tests wrapped in
`tools/private-session.sh --no-display --quiet`. No live session touched.

- `cargo fmt --all -- --check`: pass.
- `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test -p gorca-ext-host`: pass (all test binaries, including `ext`
  28 passed).
- Pre-fix reproduction attempt: 60 iterations of the exact test binary in a
  loop, 0 failures locally (the race window is narrow, consistent with the CI
  tag-only failure).
- Post-fix: 200 iterations of `settings_are_per_extension_and_need_the_capability`
  in a loop: 0 failures.
- `cargo run -p xtask -- strings`: ok (1229 literals, 253 allowed).
- `cargo run -p xtask -- legacy`: ok (no legacy API; host feature and secret
  rules ok).
- `cargo run -p xtask -- deps`: fails with 2 pre-existing rule 8 violations in
  another agent's uncommitted work in this shared worktree:
  `crates/gorca-plugin-host/src/admin.rs:1258` and `:1292` call `env::var_os(`.
  Not touched by this change.

## Notes

- The full `cargo test -p gorca-ext-host` run invokes nested `cargo build` for
  `ext-test` (`target/ext-wasm`) and refreshed `tests/ext-hostile/Cargo.lock`
  as a side effect; the incidental lockfile edit was reverted and the build
  directories were removed after verification.
- Temp target dir `/tmp/gorca-ext-host-target-r1` and
  `target/ext-wasm` were deleted after the run.
