# Rust engineer: fixes for the Block 1+2 review (2026-12-19)

Source: `docs/reports/2026-12-19-reviewer-block1-2.md` (MF-1..MF-3, SF-1..SF-4, SF-3 fidelity).
No commit was made; the live session was not touched; no D-Bus/AT-SPI test was run.

## Fixes

### MF-1 — cut-over baseline reports must be tracked in git
- `xtask/src/cutover.rs:1340` (`tracked_in_git`) and `:1345` (`ancestor_of_head`): both
  `bench/results/cutover/` and `xtask/fixtures/cutover/` now go through
  `git ls-files --error-unmatch`; the baseline bypass is gone.
- Tests (`xtask/src/cutover.rs:1545,1571`): the checked-in baseline is verified with the real
  predicate and `check_reports(&repo_root())`; a temporary git repository proves that a tracked
  fixture on an ancestor of HEAD passes, an untracked report still on disk fails (file removed
  from the index), and a tracked report whose `rev` is an orphan commit (not an ancestor) fails.
- The ten baseline fixtures were staged (`git add xtask/fixtures/cutover/*.md`, still
  uncommitted) so the real predicate passes locally and the orchestrator can commit them.

### MF-2 — deferred raw keys carry their policy through the retry
- `crates/gorca-core/src/terminal.rs:105` (`DeferredKey`), `Tracked.deferred` and
  `Tracked.focus_deferred`; `term_step` (`:952`) stores each deferred `RawKey` with its key
  epoch and drains the queue when the retry resolves (`Done`, including `Unavailable`).
- The resolved step runs the same post-policy path with all drained keys:
  `term_hold_secret(&keys, ...)` (`:1138`) sees every key (sensitive masking, fail-closed echo
  when the policy is down and nothing answered, Enter/Ctrl+C/Ctrl+D end the hold),
  `silent_typed` uses `echo.typed_characters` for the pending typed keys, and
  `term_echo_deferred` (`:1110`) emits the generic key echo (`echo.typed_characters`,
  `echo.command_keys`, `key_echo_text/spoken/capital`) for a deferred key the policy did not
  claim (for example `TermKey::Other` / F1). Direct keys keep the caller's generic path.
- Regression tests in `crates/gorca-core/src/terminal/tests.rs`: deferred typed key with
  `echo.typed_characters = false`, deferred Enter/Ctrl+C/Ctrl+D clearing `secret_hold`, deferred
  F1 reaching the generic echo with `echo.command_keys`, and a session that defers then goes
  unavailable (queued key echoed fail-closed and sensitive).

### MF-3 — `Reconfirm::Pending` closes when the presentation earns protection
- `crates/gorca-core/src/present/flow.rs:768`: when a presentation closes a `Pending(node)` for
  its node, it asks the state only if protection is still unearned; otherwise it resets to
  `Reconfirm::Idle` so a later withdrawal (RV-1 without `FOCUSED`) leaves the watch,
  `reconfirm_focus` and `reconfirm_on_key` able to ask again.
- Regression test `a_pending_reconfirm_is_closed_when_the_presentation_earns_the_protection`
  drives repeated focus -> `Pending`, a FOCUSED presentation publishing protection, an RV-1
  without FOCUSED demoting, and the watch asking the state again.

### SF-4 — deferred focus resolving to an unavailable policy gets the core baseline read
- `crates/gorca-core/src/terminal.rs:981,1095`: a deferred `Focus` sets `focus_deferred`; when it
  resolves with no fetch in flight and the session is now degraded or not alive, `term_fetch`
  issues the core fallback screen read. Test:
  `a_focus_deferred_then_unavailable_still_gets_the_core_baseline_read`.

### SF-1 — localised L4 announcement
- `crates/gorca-testkit/Cargo.toml` adds the pure `gorca-i18n` dependency.
- `crates/gorca-testkit/src/b1/walk.rs:1044`: `l4_announce_ms` matches every catalog
  translation of `MsgId::AppNotResponding` (English and Russian), case-insensitively; test
  `l4_announce_matches_the_localized_russian_message` (`:1507`).

### SF-2 — missing L4 announcement and hung-focus hold
- `crates/gorca-testkit/src/b1/walk.rs:753`: `HUNG_PROBE_SETTLE_MS = 260` ms, so the walk holds
  focus on the hung app for 540 ms from `hung-start` (const assert `>= 500` ms gate budget).
- `crates/gorca-bench-b1/src/runner.rs:154`: for `B1-L4.announce`, a valid run without the
  metric contributes an infinite sample and a note (`counted as failing`); since `at_most`
  requires a finite max, one missing repeat fails the gate instead of being median-filtered.
  Test `a_missing_l4_announcement_in_one_repeat_fails_instead_of_hiding_in_the_median` (`:341`).

### SF-3 — strict fidelity tolerance aligned with the recorded ±20 %
- `tests/harness/b1/fakeapp/tests/fidelity.rs:100,166`: removed the 0.15 ms noise floor from the
  strict check; `strict_p50_ok` enforces ±20 % of the 0.5 ms probe (0.40..0.60 ms), relying on
  the three-round median. Test `strict_fidelity_tolerance_is_twenty_percent` (`:188`) rejects
  0.35/0.65 ms (±30 %) and 0.0 ms. `docs/decisions.md:86,91` already records ±20 %; no decisions
  row change was needed.

## Verification

Environment: `CARGO_TARGET_DIR=/tmp/gorca-fix-target`, `--offline`, `CARGO_BUILD_JOBS=8`,
`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0`; host memory 14 GB
available; no live session, bus or speech server touched.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | ok |
| `cargo clippy --offline --workspace --all-targets -- -D warnings` | ok |
| `cargo test --offline -p gorca-core --lib` | 1201 passed, 0 failed, 6 ignored |
| `cargo test --offline -p gorca-testkit` | 116 passed, 0 failed, 8 ignored |
| `cargo test --offline -p gorca-bench-b1` | 35 lib + 2 cli + 3 msgs passed, 0 failed |
| `cargo test --offline -p xtask` | 69 passed, 0 failed |
| `cargo test --offline -p b1-fakeapp --test fidelity strict_fidelity_tolerance_is_twenty_percent` | 1 passed (D-Bus fidelity test filtered out) |
| `cargo run --offline -p xtask -- cutover --check` | ok |
| `cargo run --offline -p xtask -- legacy` | ok (no legacy API; host feature rule ok) |
| `cargo run --offline -p xtask -- deps` | ok (47 workspace crates, 327 packages) |
| `cargo run --offline -p xtask -- strings` | ok (336 literals, 141 allowed) |

## Notes / remaining
- `git add` staged the ten cut-over baseline fixtures; they must stay in the commit.
- The real `HostTermSession` busy→Unavailable path was modeled at the core seam rather than
  rerun through the extension-host test binary (its WASM build writes to the root-disk target
  and was not needed for the code changes); `gorca-ext-host` code was not modified.
- `cargo test --workspace` and the real-D-Bus fidelity run were not rerun (disk/load; not
  needed for these targeted changes).
- The shared worked-tree has other agents' uncommitted changes; only the files listed above
  were modified by this task.
