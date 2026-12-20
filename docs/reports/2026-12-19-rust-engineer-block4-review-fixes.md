# Rust engineer: Block 4 review fixes (MF-2, MF-3, SF-1..SF-5)

Date: 2026-12-19. Scope: `docs/reports/2026-12-19-reviewer-block4.md` must-fix and should-fix
findings in the config daemon, plugin port, speech lane, site URL tracking and mode-default
latch. MF-1 (`gorca-diag` redactor) was already fixed by LPE and was not touched. No commit was
made; the live session/buses were not touched; the settings GUI app was not touched.

## Fixes

- **MF-2 (profile duplicate index).** `crates/gorca-config/src/save.rs:358` `edit_input_profiles`
  now maps the surviving last duplicate to `last - dead.len()` after removing the earlier
  duplicates, so `Set` updates the retained row and never an unrelated following table.
  Regression tests cover duplicate rows with an unrelated row after them, the reverse shape
  (update lost at the tail), and a normal non-duplicate update.
- **MF-3 (locked input-profile writer migration).**
  `crates/gorca-daemon/src/input_file.rs:209,218` now reads raw bytes, decodes strictly
  (`EditError::NotUtf8` on invalid UTF-8, the file is left unchanged), keeps `upgraded_from`
  from `gorca_config::edit_input_profiles`, and writes `<file>.bak-v<N>` with the original bytes
  (`create_new`, 0600, fsync) before the atomic replace when a schema 1 or 2 file migrates to
  schema 3. Both `gorca input reset` and `ConfigRequest::SaveInputProfile` use this path.
  Tests: schema-1 CLI reset writes `.bak-v1` (0600) and schema 3; schema-2 edit writes
  `.bak-v2`; non-ASCII comments survive; invalid UTF-8 is refused without changing the file;
  daemon `SaveInputProfile` keeps `.bak-v1` and migrates to schema 3 (H4-style).
- **SF-1 (shared lock, unique temp, timed-out writes).** `input_file.rs` now exposes
  `lock_settings` (`<settings>.lock`, canonicalized, 0600), `replace_atomic` (unique
  `.gorca-tmp-<pid>-<seq>` created with `create_new`/0600, existing mode preserved, fsync+rename,
  dir fsync) and a `CommitGate` deadline gate. `config_task.rs:972,1181,1253` runs every global,
  profile-file and input-profile write under the same lock; `save` / `write_step` / input edits
  read, hash-check, back up and replace in one blocking transaction with a 2 s deadline. On
  timeout the gate either cancels before any mutation (no write can land after `Failed`) or
  awaits the already-committing job and reports its real outcome (`await_write`,
  `config_task.rs:449`). Tests: a `SaveInputProfile` blocked on the lock past the deadline
  returns `Failed` and the file stays unchanged after release; `Save` waits for the lock held by
  another writer; a symlink at the old fixed `.gorca-tmp` name is not followed.
- **SF-2 (plugin extent claim ownership).** `crates/gorca-core/src/plugin_port.rs:607,1192,1809`
  stores an `ExtentClaim { owner, target }` per `(node, plugin)`; `drop_token` retires a claim
  only when the dropping token's target still owns it. Extent effects go through the same
  `owned_by(node, target, reads, targets)` filter as facts and attach to the owning target;
  admissions (`stats.extents`) and explicit withdrawals (`stats.extent_withdrawn`) are counted
  separately. Tests: stale token drop leaves a newer claim of the same plugin alive, an extent
  on an unread node is refused, explicit withdrawal is counted apart, existing cap/owner/secret
  tests updated and passing.
- **SF-3 (M12 continuation + cue clearing).** `crates/gorca-speech/src/lane.rs:586,639,668,925`:
  a non-final `Ended` first runs `pump()` so queued intents/EpochAdvanced/stops are handled
  before a continuation is considered, and `send_next_part` re-checks `u.is_valid(epoch)` and
  drops a stale continuation. `exec` for `Stop`, `Replace` (stop part) and `StopAll` clears
  queued cues through the stopped utterance's epoch (StopAll clears all), preserving cues of a
  newer epoch and counting dropped cues in `cues_unplayable`. Tests: epoch advance before a
  part's `Ended` sends no second part; same-epoch Replace, Paused-epoch Stop and Paused-interrupt
  StopAll drop queued cues; a new-epoch cue survives the Replace of the old utterance.
- **SF-4 (site URL navigation id).** `gorca_model::DocHint::RouteChanged` now carries `nav_id`.
  `source.rs:867` binds each URL job to the navigation it was started for and drops/refetches an
  answer from an older navigation; `Pusher` stamps hints with the reset's nav id. Doc actor
  `track_site` (`doc_actor/mod.rs:498`) and `FuseStage::apply` (`doc_actor/fuse.rs:609`) apply
  reset/route deltas in batch order and ignore URL hints whose nav id differs from the current
  navigation. Test: a stale URL hint for navigation 1 after a reset to navigation 2 is ignored,
  and the navigation-2 URL is accepted.
- **SF-5 (mode_default latch vs. site URL).** `crates/gorca-core/src/commands/profiles.rs:602`
  no longer caches `doc_mode_default` while the document has no site facts and the profile set
  contains site profiles; the latch is taken once the site is known (or immediately when no site
  profile can match), preserving DL-1 afterwards. Test: first focus before `DocNotice::Site`
  returns Browse without latching, the following site notice resolves Focus, and a later profile
  load keeps the latched Focus.

## Verification

All commands ran after `. ./env.sh` with a dedicated `CARGO_TARGET_DIR=/tmp/rust-block4-target`
(removed afterwards), `CARGO_PROFILE_{DEV,TEST}_DEBUG=0`, `CARGO_INCREMENTAL=0`,
`CARGO_BUILD_JOBS=6`, `ulimit -r 0`.

- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- Tests:
  - `gorca-config` lib 176 + migration 7: PASS.
  - `gorca-core` lib: standalone rerun 1272 passed, 0 failed, 6 ignored (64.55 s). `pipeline`
    7 + `pointer` 8: PASS. Two combined runs each had one timing-sensitive failure in
    `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` under load (the first was
    not named by the filtered output; the workspace run named it); rerun alone passed with
    `first run 133.9 ms` against the 500 ms bound.
  - `gorca-speech` lib 135, `dict` 27, `stack` 7, `m12_lang_private` 1 ignored: PASS.
  - `gorca-doc-source-atspi` lib 59 + `fake_peer` 48: PASS.
  - `gorca-daemon` lib 135: PASS (including all new config/input tests and topology).
  - `cargo test --workspace --lib`: all other crates passed (e.g. connector-atspi 220, ext-vte
    106, bench 66, bench-b1 35; the core flake above is the only failure in the run).
- `cargo run -p xtask -- deps`: ok (47 crates, 329 packages; env/entry/strings/legacy/host
  feature/secret rules ok). `strings`: 560 literals, 164 allowed. `legacy`: ok.

## Remaining / notes

- The workspace lib run had one host-load timing flake in the pre-existing 20k-node fuse stage
  test (`first` run bound 500 ms); the test changed only by the extra per-delta match in
  `FuseStage::apply` (one `Reset` + 20k-node `Upsert` + list deltas, negligible) and passes alone
  at 133.9 ms.
- No D-Bus/AT-SPI live test was needed: no new D-Bus surface was added and the source's fake
  peer suite is p2p/no daemon. Private-session harnesses were not rerun.
- The `browse.mode_default` latch is deferred only while a document has no site facts and the
  loaded profile set has site profiles; a document whose source never reports a URL will keep
  re-evaluating until a site notice arrives (the accepted trade-off from the review).
