# Rust engineer: M13 review fixes (2026-12-19)

Addressed all must-fix and should-fix findings of `docs/reports/2026-12-19-reviewer-m13.md` in the owned files. No commit, no live session; all D-Bus/AT-SPI tests were not run because no test in this batch touches the live bus. Verification used the shared workspace sources with `CARGO_TARGET_DIR=/tmp/rust-m13-fix`, `CARGO_INCREMENTAL=0`, debuginfo off and `ulimit -r 0`.

## Must-fix

- **MF-1 (D2 precedence):** `active_user_profiles()` now iterates the fold result in reverse (most-specific-first); `DictScope` gets that order. Regression test `more_specific_profile_dictionary_layer_wins_over_a_generic_one` in `crates/gorca-core/src/commands/tests/profiles.rs`.
- **MF-2 (S2 symbol scope):** `SymbolLayer.extension` identifies extension layers; `SymbolTables::select` rebuilds parsed tables from `DictScope` (safe mode = shipped only, otherwise user + matching enabled extension ids). `TextRuntime` stores the scoped tables. Runtime and handler wiring updated. Tests in `crates/gorca-speech/src/symbols.rs` (`symbol_layers_are_scoped_by_extension_safe_mode_and_dictionaries_toggle`), `crates/gorca-speech/src/pipeline.rs` (`runtime_symbols_follow_the_scope_safe_mode_and_extension_selection`), and `commands/tests/profiles.rs` (`symbol_layers_follow_the_focused_application_and_extension_state`, `safe_mode_uses_shipped_symbol_tables_only_and_dictionaries_off_keeps_symbols`).
- **MF-3 (U+FFFC):** `process_runs` handles object-only input before normalization/blank handling for every `How`; tests `object_only_input_says_object_for_every_how` in `crates/gorca-speech/src/pipeline.rs` and `reader_symbolize_says_object_for_object_only_mark_with_a_runtime` in profiles tests.
- **MF-4 (extension read cap):** `dict_load` reads each extension reference with `remaining+1` bounded bytes, dedupes refs per section, enforces the 8-file limit and shared 1 MiB per-extension budget before UTF-8 decoding, and drops all partial data for an over-budget extension with one note. Tests in `crates/gorca-daemon/src/dict_load.rs` (`extension_reads_are_bounded_deduplicated_and_reject_whole`, `symlinks_and_fifos_are_never_read_or_blocked`).

## Should-fix

- **SF-1:** direct cue producers now gate through the central reader/runtime check (`cues_available`, sounds.enabled, safe mode); tests in `text/tests.rs`, `browse/tests/{input_profile_tests,policy_tests,web_gap_tests}.rs` and `commands/tests/cues.rs`.
- **SF-2:** `ExtState {Active,Disabled,Faulted,Unloaded}` flows through `ExtContribution`, `ExtLayers.states`, `BaseLayers.ext_states`; profile runtime filters inactive extensions for D5/S2.
- **SF-3:** `TextLoader` is shared as `Arc<Mutex<_>>`; timed-out compile jobs stay tracked with hash, are not restarted, and finish/apply on the next refresh. Test `a_timed_out_dictionary_compile_keeps_the_loader_and_is_not_restarted`.
- **SF-4:** profile CLI edits lock `<settings>.lock` (same file as daemon); test `profile_edits_take_the_shared_settings_lock`.
- **SF-5:** `AwaitWrite::{Done,TaskFailed,Cancelled,Unknown}` with commit wait + cancel budget; test `await_write_bounds_a_committing_job_and_reports_unknown`.
- **SF-6:** progress path owns only parsed percentages; non-percent/removed values reset the tracker and fall through to generic change speech. Test `state_change_progress_speech_keeps_non_percent_and_missing_values`.
- **SF-7:** late `DocNotice::Site` resolves/latches the deferred default, applies `WebEv::DefaultMode`, and immediately speaks the mode word/cue; test `a_late_site_notice_applies_the_deferred_focus_default_and_announces`.
- **SF-8:** read errors retain last-good layers (user default, voice, user symbols, extension dict/symbol), mark retry, and recover; tests `transient_read_errors_keep_last_good_layers_and_recover`, `dictionary_read_errors_are_retried_and_recover_in_reload`.
- **SF-9:** ShellHelper coalesces concurrent first lookups in `_pendingAuth`, cancels on sender-gone/stop, and closes pidfds on every failure path; `node --check` passes.
- **SF-10:** imports are all-or-nothing with per-line skipped/rejected diagnostics and target untouched; test `import_is_all_or_nothing_with_per_line_diagnostics`.
- **SF-11:** readers use `NOFOLLOW|NONBLOCK` + `fstat` regular check; settings locks and backups refuse symlinks/FIFOs; atomic temp names use `create_new`; tests in `dict_cli`, `input_file`, `dict_load`.
- **SF-12:** cue priority/coalescing in `feedback.rs`, single cue per step in text/terminal/browse/held-window paths; tests in `feedback.rs`, `window.rs`, `cues.rs`, browse tests.

Minor: `gorca-speech-ssip/src/lower.rs` maps LockOn to a distinct gummy-cat icon; test checks discrete cues have distinct canonical audio when icon files exist. `config-reference.md` and `settings.rs` describe `speech.dictionaries = false` leaving shipped dictionaries/symbol tables active.

## Verification

- `cargo fmt --all -- --check`: clean.
- `cargo test -p gorca-core --lib`: **1291 passed, 0 failed, 6 ignored** (includes all new regression tests).
- `cargo test -p gorca-config --lib`: **176 passed**.
- `cargo test -p gorca-speech --lib`: **141 passed**.
- `cargo test -p gorca-speech-ssip`: **45 passed** (private-sd ignored).
- `cargo test -p gorca-daemon --lib`: **145 passed** (includes all new config_task/dict_load/dict_cli/input_file tests).
- `cargo clippy --no-deps -p gorca-speech -p gorca-speech-ssip -p gorca-config -p gorca-daemon --all-targets -- -D warnings`: clean for all owned crates.
- `cargo clippy --workspace --all-targets -- -D warnings`: blocked only by concurrent foreign WIP `crates/gorca-daemon/src/plugins.rs:1888` (`unnecessary_wraps`); earlier foreign warnings in `gorca-present/src/compose.rs`, `gorca-core/src/vact.rs`, `doc_actor/translate.rs`, `plugin_port.rs` were fixed by other agents during the run. No error was reported in an owned file.
- `cargo run -p xtask -- deps`: dependency, environment, entry rules OK.
- `cargo run -p xtask -- strings`: OK (572 literals, 170 allowed).
- `cargo run -p xtask -- legacy`: OK; host-feature and secret rules OK.

## Notes / residual risk

- No automated JS test harness exists for `contrib/gnome-shell-extension`; SF-9 is covered by `node --check` and review of `_identityFor`/`_pendingAuth`.
- Under parallel load in a temporary verification copy, `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` once exceeded its bound (631 ms); it passed in the final main-repo run. This is a pre-existing timing-sensitive test, unrelated to M13 changes.
- No live-session or private-session D-Bus test was needed for these changes.

## Follow-up gate note (2026-12-19, later)

Fixed the remaining workspace-clippy warning in `crates/gorca-daemon/src/plugins.rs:1888`: `core_step` now returns `gorca_model::VActStep` directly (every `VStep` variant maps infallibly) and `vacts_of` collects its steps without an `Option`/`let ... else`. Re-ran the full gate with `/tmp/rust-m13-fix`:

- `cargo clippy --workspace --all-targets -- -D warnings`: **ok** (exit 0, 35s).
- `cargo test -p gorca-daemon --lib`: **145 passed, 0 failed**.
- `cargo fmt --all -- --check`: clean.
- `xtask deps`, `strings` (572 literals, 170 allowed), `legacy`: **ok**.

The earlier workspace-clippy blocker is resolved; the report's remaining section is superseded by this note.
