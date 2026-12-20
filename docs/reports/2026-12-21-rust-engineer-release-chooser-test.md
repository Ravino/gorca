# Release-profile chooser test fix

Date: 2026-12-21. Agent: rust-engineer. No commit; no live session.

## Decision

Keep `debug.explain_last` debug-build-only. `crates/gorca-core/src/commands/table.rs:1258-1274`
intentionally marks it `Availability::Implemented` only under `cfg!(debug_assertions)` and
`Availability::Planned(Milestone::Later)` in release, so a release keymap that binds the chord
still loads while the command stays inert and ungrabbed (ADR-0005 KC-10). The command list source
(`crates/gorca-core/src/chooser/sources/commands.rs:93-96`) lists implemented commands only, so
the Focus command list has 144 items in debug and 143 in release. The hard-coded "144 items"
expectation in `crates/gorca-core/src/commands/tests/chooser_prompt.rs:88` was a test bug.

## Fix

`crates/gorca-core/src/commands/tests/chooser_prompt.rs:86-90`: compute
`let items = 143 + usize::from(cfg!(debug_assertions));` and assert the status contains
`"{items} items"`. This matches the existing convention in
`crates/gorca-core/src/commands/spec.rs:352` (`277 + usize::from(cfg!(debug_assertions))`).
No other assertions were changed; all filter, action and history checks stay intact.

## Verification

Build env for all runs: `. ./env.sh`, dedicated `CARGO_TARGET_DIR=/tmp/gorca-relish-target`,
`CARGO_PROFILE_RELEASE_DEBUG=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`,
`CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=10`; target directory removed afterwards.

- `cargo test --release -p gorca-core --lib commands::tests::chooser_prompt` — 14 passed, 0 failed.
- `cargo test --release -p gorca-core --lib` — 1643 passed, 0 failed, 10 ignored (13.21 s). The
  S-17 acceptance failure at `chooser_prompt.rs:88` is gone.
- `cargo test -p gorca-core --lib commands::tests::chooser_prompt` (dev) — 14 passed, 0 failed.
- `cargo fmt --all -- --check` — pass.
- `cargo clippy --workspace --all-targets -- -D warnings` — pass (46.08 s).
- `cargo run -p xtask -- deps` — ok (48 workspace crates, 330 packages; env/entry/strings/legacy/
  host-feature/secret rules ok; strings 1218 literals, 243 allowed).
- `cargo run -p xtask -- strings` — ok (1218 literals, 243 allowed; no stale allow entries).
- `cargo run -p xtask -- legacy` — ok.

## R9-S5 hygiene check

- `xtask strings` reports no stale allow-list entries; `xtask/strings.allow` was not changed.
- The tracked test state keys under
  `docs/reports/2026-12-21-test-engineer-m21-s17-results/graph/state-{doc,x5}/graph-key` were left
  in place: the working tree's `docs/reports/README.md` (uncommitted docs-owner edit) adds a
  "Test-key hygiene" note explaining that they are random test-only keys kept as evidence. Not
  touched here to avoid conflicting with that docs edit.
- R9-S5's minor `graph_export.rs` existing-output mode 600 tightening is outside this brief and
  remains open.

## Remaining notes

- `docs/reports/README.md` index entry for this report was not added because the file has an
  uncommitted docs-owner edit; add it when that edit lands.
- Cleanup: `/tmp/gorca-relish-target` removed; `df /tmp` 14 GB free.
