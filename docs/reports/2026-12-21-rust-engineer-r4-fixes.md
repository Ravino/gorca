# rust-engineer R4 fixes (2026-12-21)

Scope: the three must-fix privacy/functional findings R4-1/R4-2/R4-3 plus should-fix
R4-5/R4-6/R4-8 in `gorca-model`, `gorca-mirror` and `gorca-core`.  No commit, no live
session, no D-Bus/AT-SPI private session.  Builds used
`CARGO_TARGET_DIR=/tmp/gorca-r4fix-target CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`
after `. ./env.sh`; the target dir is left for inspection.

## Fixed

### R4-1 — X-6 fetch ancestry gap fails closed (High privacy)
- `crates/gorca-core/src/runtime.rs:1313` `X6Scan`: one cumulative per-fetch node budget
  (`MAX_X6_SCAN_NODES = 2048`), memo tables for subtree-password and Shell window-ancestor
  probes, and an `exhausted` fail-closed bit.
- `runtime.rs:1492` `x6_ancestor_is_secret_in`: a missing/unreadable ancestor, a depth-cap
  stop or an exhausted budget sets `gap`; `runtime.rs:1440` `mirror_has_prompt_root` then
  scans the app's live mirror for a sticky SECRET snapshot or an X-6 prompt-root candidate
  (modal dialog, or Shell dialog/nested window) and runs the bounded structural check.
  The live scan visits at most `MAX_X6_GAP_SCAN = 1024` nodes within the shared budget and
  at most 128 candidates; it never fetches anything.  A prompt root beyond both the missing
  ancestry and the bounded scan is the documented residual.
- Sticky classification uses `snapshot_sticky_secret` (`runtime.rs:1264`), which ignores
  the releasable provisional X-5 flag so a placeholder window cannot become permanent in
  X-6.
- New mirror API: `MirrorHandle::any_live` (`crates/gorca-mirror/src/store/mod.rs:547`),
  exposed through `MirrorDirectory::any_live` (`crates/gorca-core/src/directory.rs:284`).
- Regressions `crates/gorca-core/tests/secret_x5_x6.rs:722`
  (`x6_fetch_with_missing_intermediate_parent_fails_closed`, exact canary
  `x6-gap-canary-4b7d11`) and `:770` (`x6_fetch_with_an_ordinary_app_gap_stays_visible`).

### R4-2 — provisional X-5 marks released on ordinary `Appeared` (High over-redaction)
- `crates/gorca-model/src/node.rs:355` `SecretForce { None, Provisional, Sticky }`;
  `force_provisional_secret` sets only `Provisional` and touches neither the source record
  nor the fused entry, so no sticky engine register is written; `clear_provisional_secret`
  only releases `Provisional`; `force_secret` upgrades to `Sticky`.
  `gorca-model/src/redact.rs` `is_sensitive` includes `provisional_secret`.
- `crates/gorca-core/src/app_actor.rs:464-520` separates sticky X-5 (`sensitive` or the
  dispatch latch: `force_secret`, record/entry marked) from provisional marking
  (`provisional_identity`: snapshot flag only).  Replies that arrive marked provisional
  after an ordinary `Appeared` are de-marked before entering the mirror.
- `app_actor.rs:1084-1101`: `Appeared` captures `was_provisional`; after
  `refresh_sensitive`, a resolved ordinary app calls
  `MirrorWriter::clear_provisional_secret_all` (`crates/gorca-mirror/src/store/mod.rs:1157`),
  releasing live mirror snapshots without an engine reset.  Sticky X-5 matches keep
  `force_secret` (and `force_secret_all` upgrades provisional snapshots to sticky), X-6
  entries/records and native passwords remain secret.
- The runtime dispatcher also marks provisional replies with `force_provisional_secret`
  instead of `force_secret` (`runtime.rs:1175-1220`) so the same rule applies on the direct
  fetch path; sticky X-5 and intrinsic/X-6 remain sticky.
- Regressions `secret_x5_x6.rs:794` (`before=true|after=false` for an ordinary app) and
  `:885` (`before=true|after=true` for a sensitive app, entry carries `SECRET`), plus
  mirror unit test `gorca-mirror/src/store/tests.rs:865`.
- Open document trees: documents are created by the hub only after resolved identity and
  were never marked provisional; R4-6 now notifies them when a later `Appeared` is
  sensitive.

### R4-3 — live X-5 reload masks open document plugin rows (Medium-High privacy)
- `crates/gorca-core/src/plugin_port.rs:1962` `PluginBridge::mask_all_secret` masks every
  stored row through `mask_secret` (drop text, retract derived facts, invalidate
  watches/tokens); `row()` accessor added at `:1954`.
- `crates/gorca-core/src/doc_actor/fuse.rs:396-403` `mark_sensitive_app` masks the open
  bridge rows and every URL-waiting row, applies plugin ops and re-runs fusion before the
  translator patches the mirror.  New rows continue to use `sensitive_app` in `row_of`.
- Regressions: `doc_actor/fuse.rs:2696` (open bridge rows and URL-waiting rows masked,
  derived plugin name retracted) and `doc_actor/tests.rs:1133` (open document with a loaded
  plugin: observed `Alice!` before live reload, then node/entry secret and watch no longer
  fires on a later child update).

### R4-5 — `do_fetch` identity race (Medium)
- `crates/gorca-core/src/runtime.rs:1292` `load_fetch_identity` loads
  `identity_resolved` with `Acquire` **before** the identity cell (`load_full`), matching
  the app actor's store order (`info` first, then `identity_resolved` with `Release`).
- Regression `runtime.rs:3008` stress-pairs the load over 200 interleavings and asserts a
  resolved flag is never paired with a placeholder identity.

### R4-6 — `Appeared` notifies open documents when sensitive (Medium)
- `crates/gorca-core/src/doc_registry.rs:619-630`: after inserting the updated `AppWeb`,
  when `sensitive` (matcher or sticky latch) every open document of the app receives
  `DocCtl::SensitiveChanged` at once, same path as a settings reload.
- Regression `doc_registry/tests.rs` `a_later_sensitive_appeared_notifies_an_open_document`
  (idle open document, no further batch, marked secret after `Appeared`).

### R4-8 — per-ancestor X-6 scan amplification (Low-Medium)
- Covered by `X6Scan`: a single cumulative node budget per fetch, memoized subtree-password
  and window-ancestor results, and the bounded gap fallback; the old per-ancestor
  `MAX_X6_SCAN_NODES` budget (depth × 2048) is gone from the dispatcher path.  The fuse
  writers' `has_window_ancestor` remains bounded by `MAX_DEPTH` (not measured as hot).

## Not changed / routed
- R4-4 (review chrome focus) and R4-9 (`SearchRef::Doc` empty-line/revision) live in
  `crates/gorca-core/src/review/**`, which another rust-engineer is editing for S-13;
  left untouched.  R4-9 needs the empty-document `total_lines` rule and revision check (or
  removal/routing of the unused abstraction).
- R4-7 (`tests/chooser/run_s10.sh` overlay copies) is harness/test-engineer scope.
- R4-10: ADR-0035 status stale; docs not edited; route to tech-writer.

## Verification
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean (16.4 s incremental).
- `cargo test -p gorca-core --lib`: **1568 passed, 10 ignored** (69.1 s).
  First full run had one load-sensitive failure
  `doc_actor::fuse::tests::an_origin_change_without_a_reset_closes_the_scope_and_retracts_the_facts`
  (passed alone and in the second full run; log preserved at
  `/tmp/gorca-r4fix-corelib.log`, passing log `/tmp/gorca-r4fix-corelib-2.log`).
- `cargo test -p gorca-core --test secret_x5_x6 -- --test-threads=1`: **8 passed**.
  Run in parallel 5 times clean after making the existing reload test wait for the fused
  entry (see below).
- `cargo test -p gorca-mirror --lib`: **74 passed**.
- `cargo test -p gorca-model --lib`: **44 passed**.
- `cargo test -p gorca-connector-atspi --lib`: **223 passed, 3 ignored**.
- `cargo test -p gorca-daemon`: lib **198 passed, 1 ignored** (with `ulimit -r 0`).
  `tests/b1_ic.rs`: individual cases IC-1..IC-16, IC-18..IC-23b pass/skip as expected;
  **IC-17 aborts with SIGABRT** (`/tmp/gorca-r4fix-ic-real.log`, `/tmp/gorca-r4fix-daemon.log`).
  IC-17 calls `stall_reader(1800)` (blocks all 4 runtime workers) while
  `crates/gorca-daemon/src/liveness.rs:17` `RUNTIME_STALL_ABORT = 1000 ms`; the backstop
  aborts the daemon.  These files are untouched by this change; pre-existing/unrelated.
- `cargo run -q -p xtask -- deps`: clean (deps, env, entry, strings, legacy, host feature,
  secret rule).  `xtask strings` and `xtask legacy` individually clean.

## Notes
- `secret_x5_x6::x5_live_denylist_reload_marks_running_app_tree_and_fetches` had a race:
  it checked `sem.entry` SECRET immediately after `is_sensitive` became true, while a
  Reader fetch could replace the mirror snapshot before the same pump's fusion attached
  the new entry.  The wait now checks the entry flag (and the cold-fetch node waits for
  the mirror apply); the security assertion is unchanged.
- No `unwrap`/`expect` added in non-test code; new state is an enum (`SecretForce`) and
  bounded structures only.
