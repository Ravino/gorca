# M15a S-6 acceptance — chooser/prompt performance, safety and tests

Run date: 2026-12-19 17:15–17:18 MSK (attempt `attempt-20261219-171510-2447146`).
Scope: `docs/reports/2026-12-20-architect-m15-m21-plan.md` §S-6 and ADR-0034.
Base commit: `dc8b628d3252b6a5985cde4ca75af544ec0bab76` (clean `git archive HEAD` snapshot plus only
the S-6 test files and the `mod s6;` line; other agents' uncommitted S-4/M14 work excluded).

## TL;DR

The suite is implemented and runs headless in a private session:
- **35 S6 metric rows: 27 PASS, 8 FAIL**; **5 of 27** in-crate S-6 test functions fail.
- Extension chooser port: **8/8 pass**; existing chooser/input support suites: **20/20 pass**
  (12 `chooser_prompt`, 5 ext-host chooser unit, 3 daemon input).
- The passing paths meet the budgets by a wide margin even in the unoptimized test profile:
  CH1 provisional p50 151 µs / p99 194 µs, refined p50 10 µs / p99 36 µs, CH2 p50 11 µs /
  p99 22 µs, K2 chooser open p50 178 µs / p99 316 µs, close 20/32 µs, abort 18/22 µs.
- The failures are product findings, not harness failures: synchronous 10k filtering, CH3 grab
  release delayed by the 1 s pump tick, Russian match-count plural, SurfaceGone resume
  revalidation, and speech-history-list self-recording.

## Environment and isolation

- Private session: `tools/private-session.sh --no-display --quiet` with `S6_REQUIRE_PRIVATE=1`
  passed through `GORCA_PASSTHROUGH`; the in-crate test `s6_private_session_isolation_holds_when_required`
  passed and verified `GORCA_PRIVATE_SESSION=1`, buses/XDG/TMPDIR under `/tmp/gorca-h.*`, no `DISPLAY`.
  `attempt-.../private-env.txt` records the private paths (e.g. `/tmp/gorca-h.mpMl04/...`).
- Build: `rustc 1.99.1`, `cargo 1.99.1`, `CARGO_BUILD_JOBS=6`, `--offline`, dedicated
  `CARGO_TARGET_DIR=/tmp/gorca-te-s6-target.*` (removed after the run), `CARGO_INCREMENTAL=0`,
  `CARGO_PROFILE_{DEV,TEST}_DEBUG=0`. **Profile is the test profile (debug assertions, opt-level 0,
  no debuginfo), not release.** All test binaries run with `--test-threads=1`.
- Host at run: 16 cores, 30 GB RAM, governor `powersave`; loadavg start `3.44 5.88 6.45`, end
  `5.46 5.78 6.32`; memory pressure start `avg10=0.00`, end `avg10=0.63`. Timings are labelled with
  this load; do not compare them as release numbers.
- Results directory:
  `docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-171510-2447146/`
  (`matrix.md`, `meta.txt`, `private-env.txt`, per-suite logs). Attempts
  `attempt-20261219-170727-2397957` (first run, separate private sessions, old summarizer) and
  `attempt-20261219-171118-2431503` (single-session runner, fixed summarizer) are preserved
  unchanged; never overwrite an attempt directory.

## Implemented suite

- `crates/gorca-core/src/chooser/s6.rs` (`#[cfg(test)] mod s6;` in `chooser/mod.rs`): 27 tests
  covering:
  - K2 budgets: chooser open/close/abort, prompt open/cancel/submit; each reports p50/p99/p99.9.
  - CH1: provisional and refined 10k-item filter paths; synchronous `ListSource` path; 2 000/2 001
    cold threshold; `match_keys` generation cancellation every 256 items; stale/latest pages; held
    move coalescing.
  - CH2: prompt insert/delete echo, 1 000 samples, one `Speak`, zero IPC; echo-off toggle.
  - CH3: lane stall (1 s) and idle (5 min) on the 1 s pump tick grid for Chooser and Prompt, safe
    Focus grab set, no modal key `PassToApp`.
  - CH4: sensitive utterance placeholder/chooser exclusion, typing echo, filter input, prompt
    history recall, redacted IR, tracing capture across the whole scenario (0 canary events).
  - Braille virtual presenter equality on `ListEntry` PresIr (en/ru, all fields, only existing
    field kinds); PresIr v1.
  - Preset/keymap matrix over nvda/orca × desktop/laptop (compiled clean, chooser/prompt tables
    identical, reserved/cancel/accept/secondary, bypass, Entry, swallow), reserved chord
    diagnostics.
  - Command list context availability and actions en/ru; speech-history and notifications
    checklists en/ru; notification absent/present source paths (S-4 content PENDING).
  - Invalid item stays open, valid `RunCommand`/secondary help after close; abort reasons; stale
    ids and late pages after abort.
  - `report.chooser_status` / `report.chooser_timeout` defaults, toggles, gating, en/ru idle speech,
    `report.position` interaction.
- `crates/gorca-ext-host/tests/chooser_port.rs`: 8 integration tests against `ExtChooserSource` with
  a fake slow/broken `ExtChooserPort`, directly and through the real `Reader` (public
  `notifications.list` hook): request contract (ext/source/category/range/filter/generation/250 ms),
  sanitization, action mapping/default, validation, exact 64-item/32 KiB boundaries, over-limit
  malformed, timeout and late reply dropped, stale generation reply/timeout dropped, unavailable
  reply, Reader stays open and says "source unavailable" on timeout/unavailable/malformed, valid
  page applied.
- `tests/chooser/{run_s6.sh,run_s6_inside.sh,summarize.py,README.md}`: clean snapshot + overlay,
  single private session, per-step logs, attempt directory and `matrix.md`. Exit codes: 0 pass,
  1 test failure, 2 build failure, 3 setup failure.

Run from repo root:

```sh
tests/chooser/run_s6.sh
```

## S6 results matrix (final attempt)

| Row | Status | Detail |
|---|---|---|
| ABORT_REASONS | PASS | Stall/Idle/SourceGone/SurfaceGone close and restore; epoch+grab set; prompt draft discarded; timeout gates idle; stale ids dropped |
| ABORT_RESUME_REVALIDATION | **FAIL** | after SurfaceGone: `Browse { doc: DocId(1) }`, expected `Focus` (ADR-0034 §2.1) |
| ASYNC_PAGE_FAILURES | PASS | timeout keeps previous page/item; >64 page rejected; valid deferred page applies |
| BRAILLE_VIRTUAL_EQUALITY | PASS | ListEntry PresIr en/ru same tokens for speech and virtual braille |
| CH1_provisional_10k | PASS | p50=151 µs, p99=194 µs, p99.9=223 µs, max=223 µs (200 samples; ceiling 5 ms / target 2 ms) |
| CH1_refined_10k | PASS | p50=10 µs, p99=36 µs, p99.9=792 µs, max=792 µs (200 samples; refined spoken 200) |
| CH1_sync_10k | **FAIL** | p50=33 862 µs, p99=36 308 µs (40 samples); synchronous `ListSource`, no background key build |
| CH2_prompt_echo | PASS | p50=11 µs, p99=22 µs, p99.9=137 µs (1 000 samples; bad_effects=0, zero IPC) |
| CH3_stall_release_Chooser | **FAIL** | delay=900 ms after 1 000 ms cut-off (alert at 2 000 ms) |
| CH3_idle_release_Chooser | **FAIL** | delay=900 ms after 300 000 ms cut-off (alert at 301 000 ms) |
| CH3_stall_release_Prompt | **FAIL** | delay=900 ms after 1 000 ms cut-off |
| CH3_idle_release_Prompt | **FAIL** | delay=900 ms after 300 000 ms cut-off |
| CH3_MODAL_KEY_ISOLATION | PASS | no modal key reaches app; safe Focus grab is non-`grab_all`, modifiers only |
| CH4_SECRET_CANARY | PASS | 0 canary in sensitive history/chooser/echo/filter/logs; captured tracing events 0 |
| K2_chooser_open | PASS | p50=178 µs, p99=316 µs, p99.9=371 µs (200 samples) |
| K2_chooser_close | PASS | p50=20 µs, p99=32 µs, p99.9=40 µs |
| K2_chooser_abort | PASS | p50=18 µs, p99=22 µs, p99.9=31 µs |
| K2_prompt_open | PASS | p50=2 µs, p99=14 µs |
| K2_prompt_cancel | PASS | p50=2 µs, p99=10 µs |
| K2_prompt_submit | PASS | p50=3 µs, p99=34 µs |
| COLD_THRESHOLD_AND_GEN_CANCEL | PASS | `match_keys` cancels stale gen every 256 items; 2 000 warm vs 2 001 cold provisional |
| STALE_PAGE_DROP_LATEST_APPLIED | PASS | g1=1 g2=2; stale page dropped (`stale_dropped=1`), latest page spoken |
| COALESCED_MOVES | PASS | 10 held `ChooserNext` messages in one drain -> one Speak for final position |
| INVALID_ITEM_AND_ACTIONS | PASS | invalid keeps open with failure speech; valid RunCommand closes then runs; secondary speaks help |
| RESERVED_CHORD_DIAG | PASS | escape/return/shift+return/kp_enter diagnosed `ReservedChord` and dropped |
| PRESET_KEYMAP_MATRIX | PASS | 4 presets × layouts compile clean; chooser/prompt tables identical; classification correct |
| REPORT_FLAGS | PASS | defaults true; toggles; status gates total/match while where_am_i stays; timeout gates idle en/ru; position respected |
| CHECKLIST_COMMAND_LIST_EN_RU | PASS | focus=121, browse=230, review=121 commands; all ru helps localized |
| CHECKLIST_SPEECH_HISTORY_EN_RU | PASS | titles/status localized; newest last; both languages |
| CH4_SPEECH_HISTORY_EXCLUSION | PASS | sensitive placeholder and typing echo absent from chooser; placeholder only in review |
| HISTORY_SELF_RECORD | **FAIL** | second open lists 3 items (`"speech history first words 1 of 3 ..."`), expected 2 |
| CHECKLIST_NOTIFICATIONS_EN_RU | PASS | absent/present localized paths; native S-4 source content PENDING |
| PRIVATE_SESSION | PASS | private bus/a11y/runtime paths under `/tmp/gorca-h.*`; no DISPLAY |

Suite totals: S-6 in-crate `22 passed; 5 failed` (27); ext-host port `8 passed; 0 failed`;
support `chooser_prompt 12/12`, ext-host chooser unit `5/5`, daemon input `3/3`.

Full generated matrix: `docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-171510-2447146/matrix.md`.

## Product bugs for owners

1. **CH3 grab release is late because the daemon pump ticks once per second** — owner: daemon
   input glue (`rust-engineer` / `linux-platform-engineer`).
   - `crates/gorca-daemon/src/input.rs:20` `const TICK: Duration = Duration::from_secs(1);`,
     `:42-43` interval, `:87-102` `lane.tick(Instant::now())` only on that tick.
     `InputLane::tick` itself is exact (`crates/gorca-input-api/src/lane.rs:746`).
   - Repro: `chooser::s6::ch3_lane_stall_and_idle_release_within_fifty_ms_of_cutoff` (lane key at
     t0+100 ms, pump ticks at t0+k·1 s): stall cut-off t0+1.1 s is noticed at t0+2 s (900 ms late);
     idle cut-off t0+300.1 s at t0+301 s (900 ms late), both Chooser and Prompt.
   - ADR-0034 §2.2 / CH3 require grab release ≤ 50 ms after cut-off. Worst-case phase gives ~1 s
     delay. Fix: drive `lane.tick` at ≤50 ms or arm a per-mode deadline timer, while keeping the
     existing safe Focus grab committed before `Abort` is delivered.

2. **CH1: >2 000-item built-in sources still filter synchronously on the Reader (no background
   key build)** — owner: `rust-engineer` (chooser source layer).
   - `crates/gorca-core/src/chooser/sources/mod.rs:125-145`: `ListSource::count` and `page` call
     `filtered()` synchronously and return `Ready`; `crates/gorca-core/src/chooser/fold.rs:51`
     `match_keys` is not called outside `fold.rs` tests; the engine cold branch
     (`crates/gorca-core/src/chooser/engine.rs:576-581`) only starts its provisional path when the
     source leaves a pending request.
   - Repro: `chooser::s6::ch1_synchronous_large_source_needs_the_background_key_build` on a 10 000
     item `ListSource`: p50 33 862 µs, p99 36 308 µs in the test profile against the 2 ms target /
     5 ms ceiling. The async cold-source path passes (provisional 151/194 µs; refined 10/36 µs).
   - ADR-0034 §2.3: categories with >2 000 items build the full key list on the cpu pool, cancel
     stale work every 256 items, keep at most one job in flight and answer with
     `ReaderMsg::ChooserPage`. Wire that path for the built-in sources (or make their `count`
     return `None` above `COLD_FILTER_ITEMS` and answer pages asynchronously).

3. **Russian match-count plural is ungrammatical** — owner: `rust-engineer` (i18n catalog).
   - `crates/gorca-i18n/catalog/ru/system.msg:255`
     `chooser-status-matches = {n} совпадени{n#|й}` (only two forms; plural index 0 picks the
     empty form, indexes 1 and 2 both pick `й`).
   - Repro: `chooser::s6::ru_match_count_plural_is_grammatical`: n=1 → `"1 совпадени"`,
     n=2 → `"2 совпадений"`, n=5 → `"5 совпадений"`; expected `1 совпадение`, `2 совпадения`,
     `5 совпадений`.
   - Fix: `chooser-status-matches = {n} совпадени{n#|е|я|й}` (same three-form pattern as
     `chooser-status-total` on line 254).

4. **Abort does not revalidate `resume`; SurfaceGone restores a gone Browse document** — owner:
   `rust-engineer` (mode/Reader).
   - `crates/gorca-core/src/mode.rs:561-569` matches `ModeMsg::Abort { id, reason: _ }` and returns
     `resume.into_mode()` without checking the reason or document liveness. ADR-0034 §2.1
     (lines 87-88, 105): abort restores `resume` after revalidating it; `Browse doc gone → Focus`,
     `Review origin gone → Focus`.
   - Repro: `chooser::s6::abort_surface_gone_revalidates_a_gone_resume`: enter Browse for
     `DocId(1)` (no live doc in the fixture), open command list, abort with `SurfaceGone`; mode is
     `Browse { doc: DocId(1), sticky: false }`, expected `Focus`. Revalidation needs access to the
     directory/doc state (Reader side), so the pure `Mode::next` may need a validated resume
     input.

5. **Opening `speech.history_list` records its own announcement in the speech-history ring** —
   owner: `rust-engineer` (chooser reader).
   - `crates/gorca-core/src/chooser/reader.rs:97-104` (`open_speech_history`) opens the chooser
     without setting `self.cmd.quick.no_history`. Key `Command` messages are recorded
     (`crates/gorca-core/src/reader.rs:859-861`), while `history_step` explicitly sets
     `self.cmd.quick.no_history = true` (`crates/gorca-core/src/quick.rs:317`) and
     `after_message` consumes it (`crates/gorca-core/src/quick.rs:386`).
   - Repro: `chooser::s6::speech_history_list_does_not_record_its_own_output`: two announced
     entries; first open shows `"history, 2 items"`; second open shows `"history, 3 items"` with
     the first list's own speech as the newest entry. The first open should not mutate the ring.
     Set `no_history` in `open_speech_history` (and check other history-list opens for the same
     self-recording).

## Test corrections during bring-up (not product findings)

- Command-list context test initially expected `review.prev_line` to be absent in Focus; the
  command table deliberately allows review commands from Focus (same as the existing
  `sources/commands.rs` test), so the assertion was removed.
- The abort Russian check was switched to `gorca_i18n::scoped(Lang::Ru)`, matching how presenters
  read the process language; a direct mutation of `cmd.file.speech.language` without
  `set_language` is not the production path.
- Speech-history en/ru checks use a fresh fixture per language so the self-recording bug above does
  not pollute the localization check; the self-recording itself has its own failing test.
- CH4 was split into a clean sensitive-utterance fixture (speech-history review placeholder only)
  and prompt/filter fixtures; `PromptHistoryPrev` explicitly recalling a user query is allowed to
  speak it (ADR-0034 §2.5, §2.8), so that recall is not counted as a sensitive leak. Log capture
  still requires zero canary occurrences across all fixtures.

## Gaps, pending work and risks

- **S-4 pending:** uncommitted S-4 work (native notification source, `ChooserEffect`,
  `TAG_NOTIFICATION`, WIT/runtime source registry) was intentionally excluded from the clean
  snapshot. The notifications checklist covers the registry absent/present paths; real native
  banner content/actions must be tested after S-4 lands. Similarly, the extension port test uses
  the public `notifications.list` hook because `Reader::open_chooser_source` is `pub(crate)` at
  this revision.
- **Profile:** all timings are debug/test-profile (`opt-level 0`, debug assertions, debuginfo off)
  under loadavg 3.4–5.5 and `powersave`. Passing margins are large, but the CH1 synchronous
  failure and CH3 numbers should be re-measured in release after fixes; CH3's 1 s tick delay is
  independent of optimization.
- **Integration coverage not built here:** the plan's private-session synthetic AT-SPI document
  app (10k-node page, X-5/X-11 terminal canaries, W4/CH5 clipboard helper) and `e2e-m8` browser
  checks were not part of this run. CH4 here covers core speech/history/chooser/echo/filter/IR/log
  paths, not a real AT-SPI password field or terminal transcript.
- **Minor risk:** `emit_chooser_present` ignores its `refined` flag
  (`crates/gorca-core/src/chooser/reader.rs:329`); refined speech currently relies on the engine
  setting `status=true`. Not failing S-6, but a dead signal worth wiring or removing.
- **Runner concurrency:** the snapshot pins HEAD + S-6 test files; once S-4 or later code is
  committed, rerun `tests/chooser/run_s6.sh` (new attempt directory) before treating the matrix as
  current.
