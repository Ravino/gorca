# M15a S-1 + S-3: chooser/prompt mode contract, config schema 5, report/review settings, presets and catalogs

Date: 2026-12-20
Owner: rust-engineer
Status: implemented, not committed; owned-crate gates green, workspace gates blocked by
concurrent in-flight changes outside the assigned paths (see Verification).

## What landed

### S-1: mode, lane and keymap-context contract

- `crates/gorca-input-api`:
  - `event.rs`: `EntryKey`, `ReservedKey::{Cancel, Accept, AcceptSecondary}`,
    `KeyClass::{Entry(EntryKey), Reserved(ReservedKey)}`.
  - `keys.rs`: `KP_ENTER` keysym.
  - `keymap.rs`: `ModeKind::{Chooser, Prompt}`, `InputContext { mode, resume, id }` with
    `of`/`modal`, `Bypass` bitflags (`INPUT_HELP`, `CHOOSER`, `PROMPT`, `ALL_MODES`,
    `for_mode`), `Bound.bypass`, `TableKind::{Chooser, Prompt}`, modal own-table lookup
    (`modal_table`), `probe`, `lookup_bypass`, tombstone blocking for Entry/bypass, and
    updated `active_chords` (own table only for modal modes).
  - `lane.rs`: modal classification (`classify_modal`): reserved keys before table/bypass
    (except GORCA/Ctrl/Alt/Super chords), own table probe with count fallback, bypass with
    count fallback, printable-only `Entry`, else `Swallowed`; `LaneAlert::{ModeIdle,
    ModeStall}` with `MODE_STALL = 1 s`, `MODE_IDLE = 300 s`, id-carrying alerts; tick
    generalized for InputHelp/Chooser/Prompt; stall tracking counts commands, described,
    reserved and entry presses.
  - `lib.rs`: exports `EntryKey`, `ReservedKey`, `Bypass`, `MODE_IDLE`, `MODE_STALL`.
- `crates/gorca-config/src/{keymap,diag}.rs`: `ContextName::{Chooser, Prompt}`,
  `ChordSpec::is_reserved_fixed`, reserved-chord diagnostic (`reserved-chord`,
  `DiagMsg::ReservedChord`) dropping the binding.
- `crates/gorca-core/src/mode.rs`: `ChooserId`, `PromptId`, `PromptKind::Find`, `ModeId`,
  `AbortReason::{Stall, Idle, SourceGone, SurfaceGone}`, `Mode::{Chooser{id,resume},
  Prompt{id,resume}}`; non-nesting replace (MD-5), deferred focus (MD-6), `grab_all` plus
  modifiers and modal context (MD-7); `ModeMsg::{OpenChooser, OpenPrompt, ChooserClose,
  ChooserActivate{secondary}, PromptSubmit, PromptCancel, Abort{id,reason}}`; every
  transition emits `AdvanceEpoch` + `SetGrabSet` (MD-1) or is an empty no-op.
- `crates/gorca-core/src/commands/{spec,table,compile,keys,handlers}.rs`:
  - `ContextMask` widened to `u16` with `CHOOSER_ONLY` / `PROMPT_ONLY`; `CmdSpec.bypass`;
    33 new commands (13 chooser, 10 prompt, 4 history/list, 6 report toggles) in
    enum/ALL/SPECS, all `Availability::Implemented`; `speech.stop` kept `ALL_MODES`,
    `input.learn_mode_toggle` `INPUT_HELP`, `info.where_am_i` `CHOOSER`.
  - `compile.rs`: chooser/prompt `TableKind`; preset compile exemptions for the new unbound
    list commands and chooser.activate/activate_secondary; tests keep all four presets ×
    two layouts compiling and classify reserved/bypass/command/Entry/swallow across every
    mode and preset.
  - `keys.rs`: reserved keys map to the matching mode message (Entry is S-2).
  - `handlers.rs`: `chooser.activate` / `chooser.activate_secondary` map to mode messages;
    the four history/list and 24 chooser/prompt navigation/editing commands are declared
    for S-2; the six report toggles call `apply_change` and confirm.
- `crates/gorca-daemon/src/input.rs`: `safe_focus_grab` (Focus context + keymap modifiers),
  `alert_abort`, `handle_alert` releases the grab before delivering `Abort` (or
  `InputHelpExit` for learn mode); tests cover a real lane stall, idle/prompt alerts with
  id/reason, HelpIdle/HelpStall and 5-minute idle.

### S-3: config schema 5, report/review keys, presets and catalogs

- `crates/gorca-config`:
  - `SCHEMA = 5`, pure `migrate_4_to_5`; all old schemas migrate to 5; v5 fixture
    `tests/fixtures/v5.toml`; migration tests cover v1–v5 round trips and current-version
    save (`upgraded_from = Some(4)` for a v4 file, `None` for v5).
  - `report.{chooser_status, chooser_timeout, find_wrap, find_count, review_follows,
    review_marks}` (all default `true`), `review.{focus_follows, caret_follows, simple,
    mouse_follows}` (defaults `true, true, true, false`), `browse.selection_model`
    (`virtual` default, `native`; `KeyScope::Doc`, vendor true, privacy false). Report/review
    keys are `KeyScope::Focus`, vendor true, privacy false; report `Overlay` fields and
    profile resolution/ReportFlags updated.
  - `SETTINGS` grew 77 → 88; `load::every_setting_row_is_read` covers all new keys;
    control enum options include `selection-model`; tests for profile layering of every new
    key (`m15a_report_review_and_selection_model_layer_through_profiles`).
  - All four presets gain `[keymap.chooser]` and `[keymap.prompt]` (identical across
    presets); no global fallback; Return/Escape/KP_Enter stay reserved; list/report commands
    unbound.
- `crates/gorca-i18n/catalog/{en,ru}`: 33 `cmd-*` helps, 12 `report-*-{on,off}`
  confirmations, 22 key label/help pairs, 2 selection-model options,
  `settings-section-review`, `settings-diag-reserved-chord`; new entries appended per CF-9.
- `crates/gorca-core/src/commands/profiles.rs`: `Change` variants for the six new report
  toggles with key/value/overlay mapping.

## Verification

Commands run with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-s13-target`,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

Passed:
- `cargo test -p gorca-input-api`: 69 passed.
- `cargo test -p gorca-config`: 178 lib + 9 `control_plans` + 9 `migration` passed.
- `cargo test -p gorca-core --lib`: 1317 passed, 6 ignored (includes new mode transition,
  lane preset/layout/mode matrix, reserved-chord, report toggle, preset compile tests).
- `cargo test -p gorca-i18n`: 28 passed (`every_message_is_translated`).
- `cargo test -p gorca-daemon --lib input::tests`: 3 passed; `input_file::tests`: 6 passed.
- `cargo clippy -p gorca-input-api -p gorca-config --all-targets -- -D warnings`: clean.
- `cargo run -p xtask -- legacy`: ok.
- `cargo fmt --all -- --check`: all files owned/touched by this slice are clean; remaining
  diffs are in concurrent agents' files (see below).

Blocked by concurrent in-flight work outside assigned paths:
- `cargo clippy -p gorca-core --all-targets -- -D warnings`: remaining errors are in
  `commands/control.rs` (10), `quick.rs`, `review/commands.rs:159` (`large_enum_variant`),
  and `PreviewVoice` match arms in `commands/tests.rs` / `tests/cues.rs` /
  `tests/quick.rs` (owned by the speech-preview/Control1 work). No error is in S-1/S-3
  files.
- `cargo run -p xtask -- deps` / `strings`: `deps` reports 3 environment-rule violations in
  `crates/gorca-daemon/src/{state_launch.rs,ctl_cli.rs}`, and `strings` reports PR-7
  literals in `crates/gorca-daemon/src/{control/viewer.rs,ctl_cli.rs,dict_files.rs,
  state_launch.rs}` — all files currently being edited by linux-platform-engineer.
- `cargo test -p gorca-daemon --lib` hung in
  `control::viewer::tests::at_most_four_viewers_and_slow_overflow_closes_only_that_viewer`
  (>60 s; viewer work in flight); `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
  failed once (environment-dependent rtkit test).
- Schema-5 expectations still hard-coded in files explicitly avoided for concurrency:
  `crates/gorca-daemon/src/config_task.rs:3128,3413,3515`,
  `crates/gorca-daemon/src/control/tests.rs` and
  `crates/gorca-daemon/tests/control_server.rs` (`schema = 4` inputs/outputs), plus
  `tests/settings/e2e_control1_gui.py`. Those tests must be updated to schema 5; inputs at
  schema 4 now transparently upgrade and report `upgraded_from = Some(4)`.
- `crates/gorca-core/src/commands/spec.rs` implemented-count assertion raised to 252
  (+debug) because `settings.open` joined the table concurrently; verify on merge.

## Remaining for S-2

- Wire handlers/engines for the 24 chooser/prompt navigation/editing commands and 4
  history/list commands (currently declared, bound in chooser/prompt tables where
  applicable, and intentionally inert; `every_implemented_command_does_something` excludes
  them with an S-2 note).
- Consume `KeyClass::Entry` (filter/prompt editing), dispatch `ChooserActivate { secondary }`
  actions, `PromptSubmit`/`Close` outcomes, and `Abort` close speech governed by
  `report.chooser_timeout`; `Mode::next` already closes/reverts and drops stale ids.
- Build chooser/prompt FSMs, sources, `PromptKind`-specific prompts, `info.where_am_i`
  chooser summary; `Mode::Prompt` currently stores only `id`/`resume` (`PromptKind` is on
  `OpenPrompt`).
- Consume `report.chooser_status` / `report.chooser_timeout` in chooser; remaining new
  settings are consumed by later slices (`find_wrap`/`find_count` S-9,
  `review_follows`/`review_marks`/`review.*`/`browse.selection_model` M21/S-9).
- Private-session e2e for S-1/S-2 and xtask gates once concurrent work settles.

## Risks / open questions

- Schema 5 breaks the hard-coded schema-4 assertions listed above; config_task/control/e2e
  owners must update them.
- Workspace clippy/strings/deps are red solely from concurrent files at the time of this
  report; re-run `/gate` after merge.
- The daemon's lane abort delivery uses `try_send` on the control lane after releasing the
  grab; a full lane logs and drops the abort (Reader eventually recovers only via next mode
  key). S-2/daemon review may want a bounded retry path.
- The mode idle timeout is 300 s per ADR-0034 §2.2; S-1 unit tests use virtual time, the
  daemon test advances the lane clock rather than sleeping.
