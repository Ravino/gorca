# Block 7 review fixes — `2026-12-21-reviewer-block7.md`

Date: 2026-12-21. Base: `b075f934` plus the working-tree Block 7 fixes (not committed, per the
brief). All D-Bus/AT-SPI/Shell verification ran through `tools/private-session.sh` or
`tests/shell/run_shell.sh`; the live session was never touched. Raw results are preserved under
`docs/reports/2026-12-21-rust-engineer-block7-fixes-results/`.

## Must-fix findings

### MF-1 — pure profile rename/delete lost on Save

- `crates/gorca-core/src/commands/profiles.rs`: one save-note path now includes
  `deltas.renamed`, `deltas.deleted` and created profiles, not only key deltas; manual
  `profiles_save` (`settings.save`) uses the same condition as Control1 `Root.Save`, so a pure
  rename or delete emits `ConfigRequest::SaveProfiles` instead of "nothing to save".
- `crates/gorca-config/src/control.rs`: `dirty_map` names renamed/created/deleted profiles with
  an empty key list, so `save-pending` guards see profile-level pending work.
- Tests: `control1_rename_only_is_saved_by_the_manual_save_command`,
  `control1_rename_only_is_saved_by_control_save_silently`,
  `control1_delete_only_is_saved_and_schedules_the_file_deletion` in
  `crates/gorca-core/src/commands/tests/profiles.rs`; updated
  `crates/gorca-config/tests/control_plans.rs` (deleted/created/renamed ids in `dirty_map`).
  The existing `a_pure_profile_rename_without_key_edits_is_written_by_save` also passes.

### MF-2 — safe-mode global Save failed

- `crates/gorca-daemon/src/lib.rs` / `wire.rs`: safe mode keeps the real global config path and
  the config task loads the global file (`ConfigSource::safe_mode`); profiles, dictionaries,
  symbols, extensions and plugins stay off, and profile/content/pin mutations remain refused with
  `Error.Unavailable("safe mode")` per ADR-0011 §2.9.
- `crates/gorca-daemon/src/config_task.rs`: safe-mode save writes the global file and leaves
  profile files alone.
- Tests: Reader-level
  `safe_mode_control1_saves_global_settings_and_refuses_profile_mutations`
  (`crates/gorca-core/src/commands/tests/profiles.rs`) and config-task test
  `safe_mode_loads_the_global_file_ignores_profiles_and_saves_global_settings`
  (`crates/gorca-daemon/src/config_task.rs`). Real-daemon e2e addition in
  `tests/settings/e2e_control1_gui.py` ("safe mode allows a global Set", "safe mode global Save
  writes gorca.toml and leaves profiles alone") passes in the final protocol run.
- Docs: ADR-0011 §2.9, ADR-0013 §2.5/H6 and the M14 S-3/S-4/S-5 report correction now agree on
  the global-only safe-mode write path.

### MF-3 — raw encoded extension chooser titles/categories and native/WASM mismatch

- `crates/gorca-ext-host/src/chooser.rs`: `ext_title` resolves own-namespace
  `gorca_i18n::ext` references (`ChooserTitle::ExtMsg`), rejects foreign namespaces, sanitises
  controls and caps plain text at `MAX_CHOOSER_TITLE_CHARS`; page labels/details/lang are capped
  (`MAX_EXT_PAGE_LABEL_CHARS=512`, `MAX_EXT_PAGE_DETAIL_CHARS=1024`,
  `MAX_EXT_PAGE_LANG_CHARS=64`). Source names/categories are capped
  (`MAX_CHOOSER_SOURCES_PER_EXT=16`, `MAX_CHOOSER_CATEGORIES=32`,
  `MAX_CHOOSER_NAME_CHARS=64`, `MAX_EXT_TITLE_RAW_BYTES=4096`).
- `crates/gorca-ext-host/src/host.rs`: native sources use the same `ext_title` boundary as WASM,
  so both backends produce resolved/sanitised/capped `ChooserTitle`s.
- Tests: `extension_titles_are_bounded_sanitized_and_resolved_in_their_namespace`,
  `page_labels_and_details_are_capped_and_controls_stripped`, and
  `source_and_category_counts_and_titles_are_bounded`; `s4_chooser.rs` asserts en/ru rendered
  title and category on both native and WASM; `chooser_port.rs` limit test updated to the caps.
- Real private-headless-Shell rerun (final tree, final binary and WASM components):
  - native: 5/5 checks (`s4-shell-native-final/s4-shell.json`, banner 121.7 ms);
  - WASM `ext-gnome-shell`: 5/5 checks (`s4-shell-wasm-final/s4-shell.json`, banner 122.6 ms;
    chooser title/category rendered `notifications` / `history`, Enter leaves `no matches`).
    `s4-shell-wasm-final/daemon.log` is empty (no warnings); the native run shows only the
    expected installed `/usr/local/lib/gorca/extensions/ext-vte` 0.4.0 warning.

### MF-4 — Control1 content edits spoke "settings reloaded"

- `crates/gorca-daemon/src/config_task.rs` publishes `LoadCause::ContentEdit` for forced
  self-writes; `crates/gorca-core/src/commands/handlers.rs` (and handler state) suppresses the
  reload announcement for `ContentEdit` while keeping `FileChanged` announced.
- Tests: `a_content_edit_reload_is_silent_and_an_external_change_still_announces`
  (`crates/gorca-core/src/commands/tests.rs`) and
  `a_content_edit_publishes_content_edit_and_a_later_external_edit_is_file_changed`
  (`crates/gorca-daemon/src/config_task.rs`), covering keymap and dictionary edits.

## Should-fix findings

- **SF-1** `crates/gorca-core/src/chooser/engine.rs`: deferred navigation survives page
  resolution and `summary().no_matches` is reported only when the chooser is `Ready`, not during
  loading. Regression tests in `chooser/engine.rs`.
- **SF-2** `crates/gorca-input-api/src/lane.rs`: modal stall timing returns to the ack reference
  rather than starting a premature stall after a late ack; tests updated.
- **SF-3** `crates/gorca-daemon/src/control/wire.rs`: dictionary rule reads use a bounded
  4-permit blocking pool with explicit `Busy`/`Failed`/`Timeout`; import fd reads use `AsyncFd`
  on non-blocking pipes/sockets so timeout drops and closes the fd (regular files use a bounded
  blocking read). Tests `a_never_ready_pipe_times_out_and_closes_its_fd` (CLOEXEC pipes) and
  `pipe_bytes_are_read_up_to_the_limit`.
- **SF-4** `crates/gorca-daemon/src/control/mod.rs`: `Speech.Voices` filters current,
  configured and backend voices by requested/configured language; `Dictionaries.Preview` applies
  the requested application's profile and extension matches. Tests in
  `control/tests.rs` (`profiles_commands_cues_voices_extensions_and_content_lists`,
  `dictionaries_preview_applies_the_layers_of_the_requested_app`).
- **SF-5** `crates/gorca-core/src/plugin_port.rs`, `doc_actor/translate.rs`: the 64-container
  writer bound is per owner/scope across every parent (manifest and guest declarations), depth
  rejects/counts across observed parents, and the limit is counted. Existing tests
  `the_sixty_four_container_owner_bound_spans_every_parent` and
  `synthetic_depth_counts_ancestor_containers_across_observed_parents` pass.
- **SF-6** `crates/gorca-core/src/chooser/sources/mod.rs`: a cold `ListSource` filter with no
  listener answers synchronously using the materialised key list and `match_keys` (same order as
  the worker), never `Pending` forever; key build is cached across calls. Test
  `a_cold_filter_without_a_listener_answers_synchronously`; S6 `CH1_sync_10k` passes
  (`p50=1376 µs`, `p99=1428 µs` isolated).
- **SF-7** `crates/gorca-ext-host/src/chooser.rs`, `host.rs`: deadline uses a tokio timer task
  inside the Reader runtime (bounded thread fallback outside); a spawn failure times out
  immediately; `find_slot` sorts application ids deterministically; failed `act` delivery is
  counted, logged and surfaces a localized `ChooserSourceUnavailable`; notices skipped on busy/
  unavailable slots increment `notices_skipped`; chooser source enumeration is cached once at
  host build instead of running on the Reader lane.
- **SF-8** `crates/gorca-daemon/src/lib.rs`, `plugins.rs`, `doc_actor/mod.rs`, `doc_actor/fuse.rs`:
  `report.synthetic_structure` reaches the live plugin service and open bridges through
  `StructureChanged`/`sync_structure_enabled`. Tests in `commands/tests.rs`
  (`the_synthetic_structure_toggle_reaches_the_plugin_service_live`) and `doc_actor/fuse.rs`
  (`a_live_structure_toggle_is_applied_to_the_open_bridge`).
- **SF-9** `crates/gorca-daemon/src/control/mod.rs`: `Extensions.List` moves plugin scanning to
  `spawn_blocking` with a 200 ms deadline and deterministic `Failed`/`Timeout`; tests updated for
  async.
- **SF-10** WIT/ADR/report coherence: ADR-0034 status/§2.9/changelog, ADR-0026 0.4.0 freeze
  superseded, ADR-0029 default OFF/live toggle, WIT `gorca-ext-0.11/structure.wit` header,
  ADR-0011/0013 safe-mode wording, `docs/decisions.md` row, and correction notes in the M14
  S-3/S-4/S-5 and M15a S-4/S-6 reports.

## Verification (final working tree)

All commands ran with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-target-block7`,
`CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0`, and `ulimit -r 0`
for daemon/topology tests. The dedicated target and `/tmp/gorca-ext-block7*` were removed after the
runs; results below are preserved.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean (log: `clippy.log`) |
| `cargo test -p gorca-core --lib` | 1416 passed, 0 failed, 6 ignored |
| `cargo test -p gorca-daemon --lib` | 189 passed, 0 failed |
| `cargo test -p gorca-config --all-targets` | passed |
| `cargo test -p gorca-input-api --all-targets` | 70 passed |
| `cargo test -p gorca-ext-host --all-targets` | passed (incl. `s4_chooser` 2, `chooser_port`, `shipped`, `term`) |
| `cargo test -p gorca-plugin-host --all-targets` | passed (25 plugin tests plus suites) |
| `tools/private-session.sh --no-display --quiet -- cargo test -p gorca-daemon --test control_server` | 17 passed (`control1-private-final/control_server.log`) |
| S6 matrix in private session on current tree | 35 PASS rows, 64 passed, 0 failed (`s6-working-tree-final/matrix.md`) |
| `e2e_control1_gui.py --scenario protocol --out e2e-protocol-final` | PASS 181, FAIL 0, BLOCKED 0, INFO 8 |
| `shell_notifications.py` via `run_shell.sh` | native 5/5 (`s4-shell-native-final`), WASM 5/5 (`s4-shell-wasm-final`) |
| `cargo run -p xtask -- deps` | ok |
| `cargo run -p xtask -- strings` | ok (1088 literals, 207 allowed) |
| `cargo run -p xtask -- legacy` | ok |
| `cargo run -p xtask -- cutover --check` | ok |

Binary provenance for the final protocol/S4 runs:
`e2e-protocol-final/binary.sha256` (base commit `b075f934` + working-tree fixes; no new commit).
The S6 artifact is against the uncommitted working tree at `b075f934`, not a new commit; the
historical `attempt-20261219-181229-2619449` remains untouched.

## Remaining / risks

- Nits N-1, N-3, N-4 and N-5 from the review were not addressed (notification relative-time/NFC
  detail, prompt abort wording, viewer `LINE_MAX` language cap, `Commands.Bind` unknown-command
  validation); N-2 (`no_matches` while loading) is covered by SF-1.
- `gui-safemode` and the other GUI scenarios were not rerun; the real-daemon `protocol` scenario
  covers safe-mode global Save/refusals, and the core/config-task tests cover the real config
  path.
- SF-3 regular-file reads still use `spawn_blocking` with a timeout; bounded permits prevent
  unbounded thread growth, and the pipe/socket leak path is fixed with `AsyncFd` cancellation.
- S6 matrix was run inside a private session on the current working tree rather than through
  `run_s6.sh`'s clean `git archive HEAD` snapshot (the fixes are intentionally uncommitted).
