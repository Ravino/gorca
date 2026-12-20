# Block 6 review fixes: M13 SF-2, M13 SF-10, M16 and related should-fix items

Date: 2026-12-20
Owner: rust-engineer
Status: implemented, not committed; workspace-wide gates blocked by concurrent agent WIP (see Verification).

## Changes

### M13 SF-2 / MF-7: real extension state reaches D5/S2 gating

- `crates/gorca-config/src/profiles/ext_manifest.rs`: `ExtState` now defaults to `Unloaded`; parsing a
  manifest alone never marks it active.
- `crates/gorca-daemon/src/config_task.rs`:
  - `ExtStateSource` maps each manifest source in `ext_dir` to the state produced by the real
    extension host and carries the plugin trust file path.
  - `from_host` / `from_reports` map `ExtHost::reports()` and `extension_names()`:
    load error → `Faulted`, skipped-by-policy → `Disabled`, loaded → `Active`; an unseen manifest
    or a host that failed to build stays `Unloaded`/`Faulted`.
  - `read_ext_dir` applies the state to every contribution and feeds package `manifest.toml`
    entries through `package_manifest_state`: trust record absent/unusable → `Unloaded`,
    `enabled = false` → `Disabled`, manifest hash or full package digest mismatch/invalid layout →
    `Faulted`, matching digest → `Active`.
  - State bytes participate in the extension content hash (`hash_buf`), so a state change
    republishes the profile/text scope even when manifest bytes are unchanged.
  - The settings watcher treats a `.toml` next to `gorca.toml` (including `plugin-trust.toml`)
    as a reload trigger.
- `crates/gorca-daemon/src/wire.rs` / `lib.rs`: `wire_ext` returns the `ExtStateSource` built from
  the real `ExtHost`; `wire_config` passes it (plus `opts.plugins.trust_file`) into the config task.
- Tests:
  - `config_task::tests::extension_states_come_from_the_extension_host_reports` uses a real
    `ExtHost` with a skipped extension and a broken manifest, plus the report mapping for the
    active branch.
  - `config_task::tests::extension_state_from_the_production_source_gates_dictionary_and_symbol_layers`
    runs `read_ext_dir` + `dict_load::read_raw` through `ExtStateSource` for active, disabled,
    faulted and unloaded states and checks D5/S2 layers only appear for `Active`.
  - `config_task::tests::package_manifest_states_follow_the_trust_record_and_digest` covers
    untrusted, disabled and mismatched trusted packages.
  - `gorca-core`/`dict_load` tests that build manifests directly now set `ExtState::Active` where
    they expect an active extension.

### M13 MF-8: symbol imports refuse unknown rules all-or-nothing

- `crates/gorca-daemon/src/dict_cli.rs`: `run_import_symbols` now refuses the import when
  `unknown > 0` (exit failure, diagnostic on stderr, target file never written).
- `symbols_import_refuses_unknown_and_syntax_errors_all_or_nothing` replaces the old test and
  covers no-target creation, byte-for-byte untouched existing target, clean import, syntax refusal
  and Orca refusal.

### M16 MF-15, SF-23, SF-24

- `extensions/ext-vte/src/session.rs`:
  - Replaced `list_below` with `rows_below` and explicit `menu_below` state. A menu is recorded
    only when the complete key's redraw changes or creates rows below the cursor line; unrelated
    rows below the prompt never trigger menu handling. The state is cleared by non-menu keys and
    when the menu rows disappear; `recalled` and the candidate branch require it.
  - `placeholder_at` now accepts only Unicode combining marks (Mn/Mc/Me table) instead of every
    non-alphanumeric scalar, so literal `<00b0>`/`<0020>` text is read as written.
  - Fish continuation indentation is stripped only for a `>`-shaped prompt; right prompts adjacent
    to command text are trimmed by a non-whitespace bracket/brace marker guard.
- Tests:
  - `session/tests.rs`: completion menu selection now presses Tab first; new history-with-status/
    async-output test, literal placeholder test, adjacent right-prompt test; fish-indent test
    distinguishes fish shape from genuine leading spaces.
  - `extensions/ext-vte/tests/m16_replay.rs`: synthetic replay fixture
    `history_recall_works_with_a_status_row_or_output_below_the_prompt` for a status row and
    asynchronous output below the prompt, raw and collapsed deliveries.
  - All M16 replay fixtures (25 passed, 1 ignored diagnostic) pass.

### M13 SF-10: typed outcome-unknown writes

- `crates/gorca-core/src/commands/state.rs`: added `SaveResult::OutcomeUnknown`,
  `InputProfileOutcome::OutcomeUnknown`, `ProfileSaveOutcome::OutcomeUnknown { done }`.
- `crates/gorca-daemon/src/input_file.rs`: added `EditError::OutcomeUnknown`.
- `crates/gorca-daemon/src/config_task.rs`:
  - `save_tx_outcome` / `input_profile_tx_outcome` preserve `AwaitWrite::Unknown`; `save` sends
    `SaveResult::OutcomeUnknown`; `save_input_profile` sends `InputProfileOutcome::OutcomeUnknown`;
    profile saves map `StepError::CommitUnknown` to `ProfileSaveOutcome::OutcomeUnknown`.
- Reader protocol (`handlers.rs`, `input_profile.rs`, `profiles.rs`): speaks the new
  `settings-save-unknown` message from en/ru catalogs. Tests cover all three outcome paths in
  `commands::tests` and `config_task` (`save_outcome_unknown_stays_typed_on_the_save_and_input_profile_paths`).
- The tree has no Rust `Control1` server yet; the typed results are ready for the control/GUI
  boundary when it lands.

### M13 SF-11: persistent dictionary read error backoff

- `crates/gorca-daemon/src/config_task.rs`: `State` tracks consecutive read failures and
  `text_retry_at`; backoff is 3 s, 6 s, 12 s … capped at 300 s. `reload_with` distinguishes retry
  attempts and clears the failure/backoff on success. The retry tick uses `text_retry_wanted`, so a
  failed read (including its dirty compile flag) does not trigger a full reload every 3 s.
- Test `a_persistent_dictionary_read_error_backs_off_instead_of_reloading_every_tick` exercises
  failure, growing backoff, no immediate retry, and recovery.
- `xtask/strings.allow` gained the new profile-save log line (log text, not speech).

## Verification

All builds used `. ./env.sh` and a dedicated `/tmp` target with debug info off
(`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`) due the root disk budget; the target
directory was removed afterwards.

- `cargo test -p ext-vte`: 115 unit, fuzz, 25 M16 replay (1 ignored diagnostic), 2 replay tests
  passed.
- `cargo test -p gorca-core --lib commands::tests`: 138 passed.
- `cargo test -p gorca-daemon --lib`: 150 passed; 1 environmental failure
  `topology::tests::a_missing_rtkit_does_not_stop_the_arm` (`fifo:15` vs `none`, known `ulimit -r`
  environment issue). All new daemon tests passed.
- `cargo test -p gorca-config --lib profiles::`: 92 passed.
- `cargo fmt`: rustfmt `--check` passes for every file touched in this task.
- `cargo clippy -p gorca-config -p ext-vte --all-targets -- -D warnings`: passed.
- `cargo clippy -p gorca-daemon --all-targets --no-deps -- -D warnings`: library passes; blocked on
  concurrent WIP in `crates/gorca-daemon/tests/util/mod.rs` (`no_effect_replace`).
- `cargo clippy --workspace --all-targets -- -D warnings`: blocked by concurrent WIP in
  `crates/gorca-core/src/vact.rs` and `crates/gorca-core/src/plugin_port.rs` (11 lib + 1 test
  errors, none in the files changed here).
- Full `gorca-core` lib: 1295 passed; 7 failures in `browse::tests::vaction_tests` (concurrent
  vaction WIP).
- Full `gorca-config` lib: 173 passed; 3 failures from the concurrent `vactions` settings section
  (`settings.rs`, `load.rs`), outside this task.
- `cargo run -p xtask -- deps`, `strings`, `legacy`: all pass.
- No commit was made.

## Residuals / risks

- Extension runtime faults after startup (three-strike slot disable inside `ExtHost`) are not
  exposed per extension by `gorca-ext-host`; `ExtStateSource` reflects the load reports at startup.
  Wiring live slot disable state needs an `ExtHost` state API (avoided here to stay out of the
  concurrent ext-host/plugin-host work).
- Plugin package manifests are evaluated when present in `ext_dir`; packages living only in the
  user/first-party plugin directories are still not part of the config profile scan. A trust file
  outside the settings directory is not watched by the config task.
- Adjacent right-prompt trimming uses a bracket/brace marker heuristic; a command with such a
  token immediately right of the caret can still be shortened when the terminal line is re-read.
- Stale v1 manifest/plugin runtime failures belong to the concurrent wasm/plugin work and were not
  changed here.
