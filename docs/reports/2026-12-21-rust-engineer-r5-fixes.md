# Rust engineer — R5-1, R5-4 and R5-5 fixes

Date: 2026-12-21. No commit. No live or private D-Bus session used.
Source tree used for gates: isolated `git archive HEAD` + the five changed files at
`/tmp/gorca-re-r5-src`, because the main checkout concurrently held uncommitted
S-14 edits under `crates/gorca-core/src/review/**` that did not compile at test
time. The main checkout contains the same five files at the same content
(verified with `cmp`).

## Changed files

- `crates/gorca-core/src/app_actor.rs`
- `crates/gorca-core/src/runtime.rs`
- `crates/gorca-mirror/src/store/mod.rs`
- `crates/gorca-mirror/src/store/tests.rs`
- `crates/gorca-core/tests/secret_x5_x6.rs`

## R5-1 — placeholder `Appeared` released provisional X-5 marks (fixed)

- Moved the placeholder predicate to `app_actor::info_is_placeholder` (shared
  with the fetch dispatcher). It classifies empty or `"unknown"` toolkit, empty
  application name, and bare bus names (`:...`) as unresolved.
- `AppActor::provisional_identity` now uses that predicate, so an empty
  `Appeared` leaves the app fail-closed.
- `AppLifecycle::Appeared` in `app_actor.rs` now:
  - ignores a placeholder announcement when the identity is already resolved or
    already known non-placeholder (no downgrade);
  - accepts a placeholder only while unresolved, but never sets
    `identity_resolved` and never calls `clear_provisional_secret_all`;
  - releases provisional marks only for a non-placeholder, ordinary identity
    (`was_provisional && !placeholder && !self.sensitive`). Sticky X-5/X-6/native
    marks are untouched.
- The fetch dispatcher still reads `identity_resolved` before `info` (R4-5) and
  sees `resolved=false` with a placeholder identity after empty/placeholder
  `Appeared`, so later cold fetches remain provisionally secret.

Regressions:

- `x5_provisional_marks_survive_empty_and_placeholder_appeared`
  (`secret_x5_x6.rs`): push canary, empty `Appeared` (`""`/`""`), placeholder
  `Appeared` (`:1.76`/`"unknown"`), cold fetch during the placeholder state, then
  ordinary resolved `Appeared`; asserts secret stays true throughout the
  placeholder states, cold fetch stays secret, and marks release only after the
  ordinary identity (canary then presented visible).
- `x5_provisional_marks_stay_sticky_for_a_sensitive_appeared`: extended to send
  an empty `Appeared` before the sensitive identity and assert the mark survives
  it; sensitive identity remains sticky.
- `fetch_identity_placeholders_include_empty_and_unknown_identities` covers the
  predicate variants.

## R5-4 — truncated X-6 gap fallback failed open (fixed)

- `MirrorHandle::any_live_checked` (`gorca-mirror/src/store/mod.rs`) returns
  `(hit, truncated)`: it bounds visits to `limit` and reports `truncated` when
  the mirror's live counter proves live snapshots were left unvisited.
  `any_live` remains the hit-only wrapper for existing callers/tests.
- `mirror_has_prompt_root` (`runtime.rs`) now:
  - uses `dir.handle(app).any_live_checked(...)`;
  - sets `scan.exhausted = true` and returns `true` (fail closed) when the scan
    was truncated, the remaining budget could not cover the live scan, or more
    than `MAX_X6_GAP_CANDIDATES` candidates are seen;
  - keeps the bounded cost (no extra traversal after the bound).
- `x6_ancestor_is_secret_in` then returns `hit || scan.exhausted`, so the direct
  fetch is force-secreted.

Regressions:

- `x6_gap_fallback_fails_closed_when_the_live_scan_is_truncated` (runtime unit
  test): discovers the scan order, sets `scan.budget` below the modal root's
  position, and asserts `mirror_has_prompt_root` returns true with
  `scan.exhausted == true`; also asserts an ordinary app with more live nodes
  than the budget fails closed while a full scan returns false.
- `x6_gap_fallback_fails_closed_at_the_candidate_cap`: 130 modal candidates fail
  closed and report exhausted.
- `any_live_checked_reports_hits_and_truncation` (`gorca-mirror` tests): hit,
  truncated, exact-limit complete, and zero-limit cases.

## R5-5 — ordinary password over-redacted the gap fallback (fixed)

- Added `snapshot_app_secret_mark` (`runtime.rs`): accepts an explicit source or
  fused `SemFlags::SECRET`, or the core's sticky forced mark that is not merely
  a native password role. The gap fallback now scans for this application-wide
  mark instead of `snapshot_sticky_secret`, which treated any native
  `PasswordBox`/`PasswordEntry` as a prompt proof.
- Native password fields remain secret individually and still prove a prompt
  root inside a modal/Shell prompt dialog through
  `mirror_subtree_has_password_in`.
- Tradeoff: an X-5 app is still handled by the sticky dispatcher latch and app
  actor force-secret path; a snapshot carrying only the native password role
  plus a sticky forced flag without `SECRET` flags is no longer an app-wide
  proof. In the real fusion path X-5/X-6 force-secret sets `SECRET` on the
  record/entry, so no leak; a synthetic snapshot with only a raw forced flag and
  a native password would rely on the X-5 latch path.

Regressions:

- `x6_gap_fallback_ignores_an_ordinary_password_field`: ordinary window with a
  native password field is not a prompt root proof, while a modal dialog
  containing the same password still is.
- `x6_fetch_with_an_ordinary_password_in_app_gap_stays_visible`
  (`secret_x5_x6.rs`): ordinary app with a password field and a missing
  intermediate parent presents the fetched node visible.

## Verification

All commands from `/tmp/gorca-re-r5-src` unless noted; target
`/tmp/gorca-re-r5-target`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`.

| Command | Result |
|---|---|
| `rustfmt --edition 2024 --check` on the five changed files | ok |
| `cargo clippy --workspace --all-targets -- -D warnings` | rc 0 (49.70 s; re-run 21.73 s after log-line edit) |
| `cargo test -p gorca-core --test secret_x5_x6 -- --test-threads=1` | 10 passed, 0 failed (0.19 s) |
| `cargo test -p gorca-core --lib -- --test-threads=1` | **1575 passed, 0 failed, 10 ignored** (193.69 s) |
| `cargo test -p gorca-core --lib` (parallel, first run) | 1574 passed, 1 failed: `doc_actor::fuse::tests::storm::a_streaming_leaf_costs_a_bounded_number_of_fusions` timing check under host load (log kept) |
| Rerun that test alone | passed (0.27 s) |
| `cargo test -p gorca-core --lib` (parallel, second run) | 1573 passed, 2 failed: `chooser::s6::ch1...` p99 7302 µs > 5000 µs, and `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` 705 ms > 500 ms (logs kept) |
| Rerun those two tests alone | both passed (0.17 s, 0.43 s) |
| `cargo test -p gorca-mirror --lib` | 75 passed, 0 failed (1.22 s) |
| `cargo test -p gorca-model --lib` | 44 passed, 0 failed (0.01 s) |
| `cargo test -p gorca-connector-atspi --lib` | 223 passed, 0 failed, 3 ignored (76.93 s) |
| `cargo run -p xtask -- strings` | ok (1137 literals, 243 allowed) |
| `cargo run -p xtask -- deps` | dependency/env/entry/strings/host/secret rules pass; rc 1 only from the 10 pre-existing rule-12 cut-over fixture violations |
| `cargo run -p xtask -- legacy` | rc 1 from the same 10 pre-existing rule-12 cut-over fixture violations; no new legacy use |

Preserved logs: `/tmp/gorca-re-r5-{core-lib,core-lib-rerun,core-lib-serial,storm-retry,bigblock-retry,ch1-retry,mirror,model,connector,integration-final,deps-final,legacy-final}.log`.

Notes:

- `cargo fmt --all -- --check` cannot be used in the main worktree while the
  concurrent S-14 edits are unformatted; the five owned files pass
  `rustfmt --check` directly.
- Multi-line `tracing::debug!` macro calls put their literal on a line without
  `tracing::`, which `xtask strings` treats as user-facing prose. Log calls were
  kept on one line so no allowlist entry was needed.

## Remaining R5 findings outside these files

R5-2 (say-all secret transition), R5-3 (text Bottom trailing newline), R5-6
(surface_of cost), R5-7 (abort hook modifiers), R5-8 (review gone/non-capable
say-all), R5-9 (doc ctl full queue), R5-10 (Text search_surface / SearchRef::Doc),
R4-4, R4-7, R4-9, R4-10.
