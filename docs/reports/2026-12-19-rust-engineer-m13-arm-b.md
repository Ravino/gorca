# M13 arm B: S-4 (schema/catalog) and S-5 (loader/Reader/CLI)

Date: 2026-12-19
Branch: `main` working tree (not committed)
References: `docs/adr/0017-pronunciation-and-symbol-dictionaries.md`,
`docs/reports/2026-12-19-architect-m13-plan.md`,
`docs/reports/2026-12-19-rust-engineer-m13-arm-a.md`.

## What landed

### S-4 — config schema 3, keys, profile/extension acceptance, catalog

- `crates/gorca-config` schema is now `3` with a pure v2→v3 stamping migration
  (`SCHEMA = 3`, `migrate_2_to_3`; comments and unknown keys preserved, v2 fixture
  updated, `tests/fixtures/v3.toml` added).
- New settings and classification:
  - `speech.dictionaries: bool` (Base, default `true`);
  - `[sounds]` `enabled: bool` (Base) and `mode`, `error`, `lock_keys` (`SoundMode`
    `speech | both | cue | off`, Focus/vendor), defaults and patch/save/overlay support;
  - `report.indentation` (`IndentationReport` `off | speech | tones | both`) and
    `report.progress` (`ProgressReport` `off | speech | tone | both`) on `ReportSettings`;
  - `text.tab_width: u8` range `1..=32`.
  - `settings.rs` classification matrix and `load.rs` defaults/range checks updated;
    per-key descriptions printed by `gorca config print-default`.
- Profile files accept `[[dictionary]]` / `[[rule]]` tables without PK-1 unknown-key
  rejection; settings still load when the dictionary arrays are present or malformed
  (`profiles/file.rs`, tests).
- Extension manifests parse and validate `[[dictionary]] { file, lang? }` and
  `[[symbols]] { file }`: relative paths, no `..`, regular files, ≤ 8 entries each,
  hostile shapes rejected, contributions carried on `ExtContribution` (`profiles/ext_manifest.rs`,
  312 lines of tests).
- en/ru catalog additions (`commands.msg`: dictionaries toggle and indentation/progress
  cycle help; `system.msg`: dictionaries on/off and indentation/progress level words;
  `text.msg`: `progress-percent`).

### S-5 — loader/watch, Reader integration, CLI, commands

- New loader `crates/gorca-daemon/src/dict_load.rs`: reads user
  `dictionaries/default.toml`, `dictionaries/voice-*.toml` (exact declared `voice` or
  stem fallback), profile `[[dictionary]]` arrays from already-read profile texts,
  user `symbols-*.dic`, and extension dictionary/symbol files; compiles on a blocking
  worker under a 500 ms budget with a per-file last-good cache, dirty retry, and
  per-file diagnostics. Hash/content comparison hashes only the profile `[[dictionary]]`/
  `[[rule]]` arrays so settings-only profile saves do not trigger Text recompiles.
- `crates/gorca-daemon/src/config_task.rs` watches the config dir, `profiles/` and
  `dictionaries/` (including late-created directories), applies 50 ms dictionary
  debounce (existing 100 ms settings/profile debounce kept), sends
  `SettingsMsg::Text(Arc<TextSnapshot>)` to the Reader before `SettingsMsg::Loaded`,
  and reports dictionary diagnostics through the existing settings problem path.
  `gorca config check` validates dictionary/symbol files and reports their errors.
- Reader wiring (`crates/gorca-core/src/commands/state.rs`, `handlers.rs`, `profiles.rs`,
  `table.rs`, `reader.rs`, `text/mod.rs`): stores snapshot and temporary rules, caches
  `Arc<TextRuntime>`, rebuilds scope on focus/profile/suspend/safe mode/toggle,
  implements `speech.dictionaries_toggle`, `report.indentation_cycle` and
  `report.progress_cycle` (all unbound by design and added to the command table/test
  oracles), per-segment language through `symbolize`, and passes `TextRuntime` through
  `VerbalizeOpts`. Temporary layer is supported in-memory via `set_text_temp_layer`;
  the CLI refuses `temporary` targets.
- Arm A call-site follow-ups in `gorca-core`: `present/echo.rs`, `present/flow.rs`,
  `text/mod.rs`, `commands/keys.rs`, `terminal.rs`, `browse/golden_tests.rs` adapted to
  non-`Copy` `VerbalizeOpts`, `SpeechLang`, and `TextRuntime`.
- New `crates/gorca-daemon/src/dict_cli.rs` (~3000 lines with tests):
  - `gorca dict list|check|add|remove|import|export|preview`; hand-rolled flags in
    `cli.rs`, dispatch in `main.rs` without starting the daemon; `lib.rs` re-exports.
  - Target resolution: `default`, `voice:<id>`, `profile:<id>`, `symbols:<tag>`;
    `temporary` rejected; hostile ids/paths rejected; symlinks refused.
  - NVDA TSV/rule types (0/3 anywhere, 2 word, 4 prefix, 5 suffix, 6 wildcard→regex,
    1 Python regex with `(?P<`→`(?<`, `\1`/`\g<1>`→`${1}`, literal `$`→`$$`;
    lookaround/backrefs rejected per regex rules); Orca GVariant `a{ss}` and two-column
    TSV; export NVDA/Orca; symbol tables NVDA format only.
  - Writes: `flock` on `<target>.lock` (O_NOFOLLOW, 0600), read + re-check hash before
    rename, temp + fsync + rename 0600, symlink refusal; `--force` recomputes on fresh
    text up to 3 attempts; all-or-nothing parse/guard failures leave files untouched;
    partial skipped/rejected rules accepted with diagnostics; silence guard and
    rule/output/size limits enforced; symbols import validates candidate first and
    counts unknown `@` rules.
  - `preview` traces input, each named layer, user symbol layers, shipped tables and
    punctuation/language result.
- `docs/config-reference.md` documents dictionary/symbol layout, layer order, CLI
  targets/formats/write rules, audio/indentation/progress settings, and the replaced
  `gorca config print-default` schema-3 block.

## Tests and measurements

- `gorca-config`: new tests for schema-3 key parsing/defaults/bad values, classification
  matrix, profile dictionary arrays, extension manifest arrays/validation, v2→v3
  migration; full crate run reported below.
- `gorca-daemon::dict_load`: 3 tests (default/voice/profile/symbol/extension loading,
  syntax last-good, silence guard).
- `gorca-daemon::dict_cli`: 12 tests covering NVDA/Orca import/export, wildcards,
  lookaround/backrefs, malformed lines, silence guard/hostile targets, symlinks, add/
  list/remove/profile import, concurrent hash refusal and `--force`, symbols import
  unknown/syntax, voice exact field, preview trace, check clean/error, 10k refusal,
  missing default. Test helper `run` takes `&DictCmd`; temp dirs cleaned on all paths.
- `gorca-daemon::config_task`: 23 tests including direct dictionary edit, late
  `dictionaries/` directory watch and broken-file last-good, user `symbols-*.dic` edit
  reaching the snapshot, late extension/manifest pickup, symlink/FIFO refusal.
- `gorca-core`: dictionary runtime tests in `text/tests.rs` (D1–D6 through `symbolize`,
  Base toggle, per-segment language/fallback, DR-1 Said/Capital/non-text exclusions) and
  `commands/tests/profiles.rs` (active profile and suspend, safe mode disables profile
  and extension layers, extension layers follow focused app).
- Measured in debug (`CARGO_PROFILE_DEV_DEBUG=0`):
  - 10,000-rule NVDA import refusal under the 8,192-rule cap: ~29 ms, whole-file
    untouched, message `too_many_rules:10000 (limit 8192)`;
  - 5,000-rule import accepted: ~1.7 s (debug; includes per-rule validation and lock
    write; D2 ≤ 1 s worker budget needs release measurement in S-8);
  - direct dictionary file edit reaches the snapshot: ~114 ms debug; test budget is
    250 ms debug / 100 ms release (ADR/plan release target 100 ms is not measured here).
- Dev CLI smoke test on fixtures: list, import, list, export, preview, check,
  `config check` and hostile target rejection work from a built binary.
- Gates run at final state: `cargo fmt --all`; `cargo clippy --workspace --all-targets
  -- -D warnings` (exit 0); `cargo test -p gorca-config` (176 unit + 7 migration passed);
  `cargo test -p gorca-i18n` (28 passed); `cargo test -p gorca-daemon --lib` with
  `ulimit -r 0` (128 passed; without the limit the pre-existing
  `topology::tests::a_missing_rtkit_does_not_stop_the_arm` fails because the host shell
  grants `fifo:15` through the rlimit path); `cargo test -p gorca-core --lib` (1266
  passed, 6 ignored, 1 unrelated timing flake:
  `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` took 548 ms against
  its 500 ms bound under the full parallel suite; the same test passes isolated in
  0.39 s); `cargo run -p xtask -- strings` (`ok (560 literals, 164 allowed)`);
  `cargo run -p xtask -- deps` (`47 workspace crates, 329 packages`, env/entry/strings/
  legacy/hostfeature/secret ok); `cargo run -p xtask -- legacy` (`ok`, no legacy API, no
  allowlist).
- Not completed: `cargo test --workspace` and the daemon integration suites. The
  `b1_ic` private-bus integration binary aborted with SIGABRT after more than 60 s
  running its two long cases in parallel; it is a long private-session suite unrelated
  to S-4/S-5 (its own nested cargo build and fake-app sessions), but it was not
  bisected here. No private-session M13 speech/daemon run was made in this slice; the
  loader, CLI and Reader integration are covered by in-process tests.
- Daemon test fixes made after the first full run: `input_file.rs` stale `schema = 2`
  expectation updated to schema 3, and the command-oracle tests updated for the three
  new unbound commands.

## Remaining for C and S-8

- S-6/S-7 cue work is untouched: `CueId` extension, SSIP/voicego mapping, shipped theme
  WAVs/generator, cue producers for mode/error/lock/capital/indentation/progress, and
  `sounds.enabled`/safe-mode cue gating. `SoundSettings` keys and indentation/progress
  enum words exist; producing cues from them is still to do.
- S-8 benches/tests: D1/D2/AC1/AC2b benchmarks, D2b edit-storm verification, release-mode
  D2 timing, and private-session UI/e2e checklist. The 100 ms direct-edit budget is
  asserted only in debug with a relaxed 250 ms ceiling.
- Extension contribution gating: current config-task loading treats matching installed
  extensions as contributors; enabled/faulted extension state is not part of the
  config model. `extensions_for_app` filters by `app_names` matchers, and extensions
  that rely on `verified_shell` without app-name matchers do not enter `ext_matchers`;
  `SymbolTables::build` applies extension symbol layers globally (not focused-app
  filtered). This needs an ADR-aligned decision/owner before claiming extension data
  "only for matching enabled app".
- Extension dictionaries are slotted as extension layers by contribution order; no
  per-rule provenance beyond layer labels.
- `gorca dict` partial imports intentionally write accepted rules and exit 0 with
  diagnostics (per plan: skipped/rejected reported); all-or-nothing applies to
  parse/guard/lock failures. Confirm this matches test expectations in review.
- Existing settings/profile debounce stays at 100 ms (plan says keep existing window,
  ADR wording mentions 200 ms); no behavior change was made.
- `cargo fmt --all` formatted unrelated files in the shared working tree; only the
  M13-related files listed above were functionally changed by this work.
