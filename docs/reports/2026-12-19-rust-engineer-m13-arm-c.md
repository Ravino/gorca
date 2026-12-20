# M13 arm C — cues, cue producers and reporting (S-6, S-7)

Date: 2026-12-19. Agent: rust-engineer. Scope: `docs/reports/2026-12-19-architect-m13-plan.md`
S-6 and S-7, following ADR-0017 §2.9 (CU-1..CU-9) and ADR-0033. S-8 (benches, e2e, review,
docs) was not part of this arm. No commit.

## TL;DR

S-6 and S-7 are implemented and tested. `CueId` grows from 5 to 11 discrete kinds plus 48
`Indent` and 10 `ProgressTick` values (69 names), with stock-icon mapping, voicego theme
membership, capital overlap gating, the CC0 theme regenerated (69 WAVs) and the daemon/default
theme checks updated. The Reader now owns one cue/word decision path (`feedback.rs`) and a
progress tracker (`progress.rs`), wired for lock keys, errors, mode words, capitals,
indentation (text line, terminal line, review line bounds, browse line) and progress (focused
progress bars/meters, Shell level read-back). Cues always emit after the word in the same
Reader step; default settings still speak exactly the old words.

## What landed

### S-6: cue ids, backends, theme

- `crates/gorca-output-api/src/cue.rs`
  - `CueId::{ModeBrowse, ModeFocus, Error, LockOn, LockOff, Capital, Indent(u8),
    ProgressTick(u8)}`; `ALL` is the 11 discrete kinds; `kinds()` yields 11 + 48 + 10 = 69
    values; `name()` clamps out-of-range steps/buckets; `theme_names()` yields every file
    name; `bit()` removed; `requires_overlap()` is true for `Capital` only.
- `crates/gorca-speech-ssip/src/{lower.rs, lib.rs}`
  - `ssip_icon(cue) -> Option<&'static str>`: discrete cues use distinct measured short stock
    files (`mode-browse` `percussion-10.wav`, `mode-focus` `chord-7.wav`, `error`
    `cockchafer-gentleman-1.wav`, `lock-on` `left-round-bracket`, `lock-off`
    `percussion-28.wav`; the five older cues unchanged); `Capital` has no icon (refused on
    InStream by `submit`). `Indent` quantises 48 steps to 6 stock files, `ProgressTick` 10
    buckets to 5 stock files (all distinct, measured < 300 ms). `icons_installed` checks the
    unique set of files the table names. `lower(Cue)` still emits
    `SET self PRIORITY notification` + `SOUND_ICON` and is unchanged for standalone cues.
  - The host `sound-icons` files `capital`, `empty-text`, `hash`, `left-round-bracket` have no
    `.wav` suffix; the measured fixture uses the exact names.
- `crates/gorca-speech-voicego/src/lib.rs`
  - `theme_cues` default is `CueId::kinds()`; the client keeps a `HashSet<CueId>` (exact
    membership, no u32 bitmask); `submit` refuses cues when support is `None`, the cue is not
    in the theme, or the cue requires overlap on a non-overlap backend.
- `crates/gorca-speech/src/lane.rs`
  - `pump_cues` drops a cue when support is `None` or the cue requires overlap and support is
    not `Overlap` (previous queue/dedup/gap/epoch/mute rules intact).
- `crates/gorca-daemon/src/lib.rs`
  - `resolve_sound_theme` filters `CueId::kinds()`; the default-theme test iterates
    `theme_names()`, checks unique names, 16-bit mono WAV header/data length < 26 460 bytes
    (< 300 ms at 44.1 kHz), peak/RMS bounds and every file present.
- `tools/gen-cue-sounds.py`, `packaging/sounds/default/*.wav` (69), `README.md`
  - Generator adds `mode-browse`, `mode-focus`, `error`, `lock-on`, `lock-off`, `capital`,
    `indent-00..47` (40 ms, 220 Hz x 2^(step/24)), `progress-0..9` (10 ms ticks); regenerated
    the stock theme deterministically (CC0) and documented every file in the README.

### S-7: cue producers and reporting

- `crates/gorca-text/src/indent.rs` (+ export in `gorca-text/src/lib.rs`)
  - `indent::measure(line, tab_width) -> Indent { columns, spaces, tabs, blank }`: leading
    space = 1, leading tab = `tab_width.max(1)`, blank = trimmed-empty, saturating arithmetic.
- `crates/gorca-core/src/feedback.rs` (new)
  - Pure plans `sound_plan`, `indent_plan`, `progress_plan` over `SoundMode`,
    `IndentationReport`, `ProgressReport` and cue availability; `cues_available(enabled,
    safe_mode, sink_audible)` implements CU-4 (sink `audible`, `sounds.enabled`, safe mode,
    `--no-cues` via the silent sink). `cue`/`both` and `tones`/`tone` fall back to speech;
    `off` stays silent; columns > 72 always use speech in `tones`/`both`.
  - Reader helpers: `mode_announce`, `capital_cue`, `emit_sound`, `say_error`,
    `announce_error`, `emit_sound_message`, `indent_notice`, `indent_for_focus`,
    `indent_for_node`, `say_with_indent`, `indent_phrase` (existing catalog
    `text-indent-spaces`/`text-indent-tabs`, en/ru plural rules).
  - `IndentState`/`IndentScope`: state keyed by source, focus node, document and mode kind
    (reset also on focus changes), change-only, blank lines ignored, zero updates state
    silently, `Indent(min(columns, 47))` tone; > 72 columns speech.
- `crates/gorca-core/src/progress.rs` (new)
  - `parse_percent`: leading ASCII integer 0..=100; accepts `50`, `50%`, `50 %`,
    `25 percent`, `25 процентов`; rejects negative, >100, non-ASCII digits and decimal parts
    (`50.5%`, `50,5%`). `ProgressTracker`: per-node last percent and 1 s gap, forget on value
    loss, reset on focus change; `Reader::progress_observe`/`emit_progress`.
- Reader wiring (`reader.rs`, `runtime.rs`, `lib.rs`): `cues: CueSlot` installed via
  `Reader::with_cues(Arc<dyn CueSink>)` (runtime passes `shared.cues`; default is the silent
  slot so unit tests fall back to words); `indent` and `progress` state.
- Producers:
  - Lock keys (`quick.rs observe_locks`): existing words under `sounds.lock_keys` +
    `LockOn`/`LockOff`.
  - Errors (`commands/handlers.rs`, `commands/profiles.rs`, `commands/mouse.rs`,
    `browse/commands.rs`, `review/commands.rs`, `text/mod.rs`, `present/flow.rs`):
    `CommandNotAvailable`, `NoFocus`, `FocusGone`,
    `WindowTitleUnavailable`, `AppNotResponding` (including focus machine
    `AnnounceNotResponding`, preserving `Message` priority), `SettingsSaveFailed`,
    `DiagnosticsFailed`, pointer errors, quicknav no-result, text-layer unavailable notices;
    `CueId::Error` per `sounds.error`, words preserved at default.
  - Mode words (`browse/commands.rs`, `present/flow.rs`): `ModeBrowse`/`ModeFocus` per
    `sounds.mode`; word omitted in cue-only mode; cue emitted in the same step (after speech);
    no-repeat/TTL/rotation logic preserved; cue-only with no items emits the cue alone.
  - Capitals (`commands/keys.rs`, `text/mod.rs`, `terminal.rs`, `browse/commands.rs`,
    `present/flow.rs`): `CueId::Capital` in the same step as the capital char utterance when
    `speech.caps` includes `sound`; lane/client drop it unless `Overlap`; no cue when cues are
    unavailable/safe mode.
  - Indentation: native text line unit (`text/mod.rs`), terminal line (`terminal.rs`
    `TermAction::Say` and `term_say_unit`, not for sensitive/secret), review flat and held line
    bounds (`review/commands.rs`), browse line moves (`browse/commands.rs` Outcome line;
    selection speech excluded). Phrase precedes the line, tone follows the speech.
  - Progress: focused `ProgressBar`/`Meter` fused value changes in `on_state_reply` (owns
    value-change reporting when `report.progress != off`, rate-limited, resets on focus/node/
    app loss); Shell `BackgroundMsg::LevelChanged` read-back in `on_level_read` (value segment
    leading percent; when reporting is on and a percent parses, the tracker report owns the
    announcement; unknown/non-percent policy output keeps its existing speech).
- No catalog additions were needed; `report.indentation_cycle` and `report.progress_cycle`
  handlers/table entries were already in the workspace from arm B and remain tested.

## Verification

Environment: `. ./env.sh`, `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6`, dedicated `CARGO_TARGET_DIR=/tmp/gorca-m13c-target`
(removed after the run).

- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo run -p xtask -- deps`: ok (47 workspace crates; strings 560 literals, legacy ok,
  host-feature/secret ok); `strings` and `legacy`: ok.
- `cargo test -p gorca-core --lib`: 1290 passed, 0 failed, 6 ignored (includes new
  `feedback`, `progress`, `commands::tests::cues`, focused progress-bar and Shell level
  tests). One earlier full run hit the known timing-sensitive
  `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` (575.4 ms bound under
  load); it passed alone (0.41 s) and in the final full run.
- `cargo test -p gorca-core --test pipeline --test pointer`: 7 + 8 passed.
- `cargo test -p gorca-output-api -p gorca-text -p gorca-speech -p gorca-speech-ssip
  -p gorca-speech-voicego`: 31+2, 63+9, 137+27+7, 45, 29 passed; only ignored tests skipped
  (private/measurement).
- `cargo test -p gorca-daemon --lib` with `ulimit -r 0`: 135 passed.
- Private session: `tests/speech/run_sd_cues.sh` (inside `tools/private-session.sh
  --no-display`) — `private_sd` 1 passed (all 69 cue kinds: 68 accepted on InStream with the
  stock icon requested in the espeak log, `Capital` refused; dummy module disables cues and
  re-enabling restores them); `sd_cue_latency.py` — before priority fix 1808.1 ms STOP to next
  speech, after fix 3.7 ms (cue begin 1.5 ms, cue end 1807.6 ms in the old order).
- Unit evidence for "no cue delays speech": `lane.rs`
  `a_cue_never_delays_the_speech_of_the_same_step` (Speak command precedes Cue in the same
  step) and `the_capital_cue_is_dropped_on_instream_and_played_on_overlap`; new Reader tests
  assert speech effect order before cue for lock/error/mode/capital/indent/progress.

## Remaining / not done

- S-8 items (D1/D2/AC1/AC2b benches, daemon e2e cue scenario, docs/checklist, reviewer round)
  are outside arm C.
- Say-all chunk indentation is not hooked; S-7's hook list names text line unit, review line
  bounds, terminal line and browse line (all done). Object-text review navigation is also not
  hooked (flat/held screen line bounds are).
- Extension enabled/faulted state and focused-app symbol filtering are not part of arm C's
  slices (arm B's report lists them as open).
- No ADR-0017 edit: its slice table records owners, not status, and was left factual.

## Risks / open questions

- With `report.progress` on and a parsable level value, the Shell OSD policy's own name/value
  speech is replaced by the tracker report (tone-only speaks nothing; speech/both speaks the
  localized percentage). If the owner wants "Volume, 25 percent" preserved in speech mode,
  the policy name should be merged into the progress utterance.
- A single Reader event can carry two `ReaderEffect::Cue` values when two producers coincide
  (e.g. a mode cue plus an indentation tone on the same browse line). Each is a single cue
  effect; the lane's 80 ms gap may drop the second. Capital and mode cue are coalesced to the
  mode cue in browse/focus speech steps.
- `capital_cue` requires an audible cue sink and cue dispatch (safe mode/`sounds.enabled` off
  suppresses it); on InStream the lane and SSIP client drop it, so the only audible capital
  cue is a future `Overlap` backend (voicego theme), as ADR CU-5 specifies.
