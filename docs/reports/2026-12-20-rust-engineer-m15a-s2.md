# M15a S-2 — Chooser and Prompt engine with core sources

**Agent:** rust-engineer
**Date:** 2026-12-20
**Scope:** ADR-0034 §2.1–2.3, §2.5, §2.8–2.9; `docs/reports/2026-12-20-architect-m15-m21-plan.md` §S-2.
No commit was made; no live session was touched.

## What landed

### Chooser engine (`crates/gorca-core/src/chooser/`)
- `types.rs`: frozen item/page/action types, 64-item `PAGE_ITEMS`, `PREFETCH_MARGIN=8`,
  `COLD_FILTER_ITEMS=2000`, `FILTER_CHECK_EVERY=256`, `EXT_PAGE_DEADLINE=250 ms`,
  `MAX_EXT_PAGE_ITEMS=64`, `MAX_EXT_PAGE_BYTES=32 KiB`, `ChooserOut` with optional listener,
  `ChooserPageMsg { id, generation, req, result }`, `ChooserListenerHandle` and
  `ChannelChooserListener` (bounded `try_send`).
- `engine.rs`: `ChooserPhase::{Opening, Loading, Ready, Filtering, Closed}`, page cache, adjacency
  fetch, category skip of empty categories, filter generation counter, stale generation/request
  drop, provisional inline filter for cold >2000 categories with a generation-checked background
  key build, prefix-first stable ordering, coalesced held moves (`take_pending_present`), item
  validation before close; actions returned as events so the Reader closes the mode first.
  `StaticSource` is the synthetic test source.
- `fold.rs`: NFC + casefold + `ё→е`, `ß/ẞ→ss`, Turkish `İ/ı`, trailing combining marks; prefix-first
  stable matching; cancellation check every 256 keys.
- `source.rs`: `ChooserSource` trait and `ChooserRegistry` named factories.
- `present.rs`: `Reason::ListEntry` presentation built from existing FieldKinds only (`TEXT`,
  `NAME`, `STATE`, `LEVEL`, `DESCRIPTION`, `POSITION`); `PRES_IR_VERSION` unchanged; secret items
  are redactable; virtual `BrailleBackend` test proves braille regions equal speech tokens.
- `sources/commands.rs`: context-filtered command list (`BaseMode` + compiled keymap availability),
  help label, chord detail, stable command-name search key, `RunCommand`/help secondary action,
  unbound commands have no chord.
- `sources/history.rs`: speech history source (newest last, caller supplies visible entries only),
  find history source, consecutive-deduplicated capped recorder.
- `sources/mod.rs`: `ListEntry`/`ListSource` synchronous list source.
- `reader.rs`: Reader integration (open/navigate/filter/activate/cancel, actions after close under
  a new epoch, `info.where_am_i` chooser summary, async page delivery, abort cleanup and report
  gates, prompt editing/echo/history/submit/cancel, `register_chooser_source` /
  `remove_chooser_source`).

### Prompt engine (`crates/gorca-core/src/prompt.rs`)
- `PromptPhase::{Editing, Submitted { req }, Closing}`; scalar caret over grapheme clusters via
  `gorca_text::seg::char_range`/`word_range`; insert/left/right/home/end/backspace/delete/word
  delete/clear; in-memory history with saved draft, cap 100; empty/whitespace submit ignored;
  recalled line returned for whole-line speech; control characters ignored.

### Reader / command integration
- `reader.rs`: bounded `CHOOSER_QUEUE=16` channel, `ReaderMsg::ChooserPage`, `drain` batching flush,
  modal fields and dispatch.
- `runtime.rs`: channel listener installed on `Reader`, exhaustive `ChooserPage` match arm.
- `commands/{mode,keys,handlers}.rs`: mode transition cleanup/abort hooks; `Entry` and reserved
  Escape/Return/Shift+Return routing; chooser nav/filter/activate commands; learn-mode ×2 opens
  the command list; `input.command_list`, `speech.history_list`, `find.history_list`,
  `notifications.list`; `info.where_am_i` chooser bypass.
- `quick.rs`: `SpeechHistory` keeps sensitivity metadata so the chooser excludes placeholders while
  existing history review still shows “password”; typing/key echo remains excluded.
- `commands/tests.rs`: learn-mode ×2 test updated to the ADR-0034 behavior.

### Extension source port (`crates/gorca-ext-host/src/chooser.rs`)
- `ExtChooserSource` implements `ChooserSource` over `ExtChooserPort`: raw request carries ext,
  source, category, range, filter, generation, deadline; 250 ms deadline timer waits on a
  condition variable so an early reply cancels the wait; stale generation/late/crash/malformed
  (>64 items or >32 KiB) results are counted and delivered as `Timeout`/`Unavailable`/`Malformed`.
  Actions map validates items; fake host test seam (in-crate) covers contract fields, page
  conversion, late page, stale generation, crash, malformed page.

### Catalog
- Added chooser/prompt/status/abort strings to `en`/`ru` `system.msg`, `roles.msg` (`state-visited`),
  with correct plural forms (`match{n#|es}`, Russian `элемент{n#|а|ов}`,
  `совпадени{n#е|я|й}`).

## Verification

Environment: `. ./env.sh`; `CARGO_TARGET_DIR=<repo>/target`,
`CARGO_PROFILE_{DEV,TEST}_DEBUG=0`, `CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=6`.
(`/tmp` was full from another agent's target; our `/tmp` target was removed and shared target used.)

- `cargo fmt --all -- --check` — pass.
- `cargo clippy -p gorca-core -p gorca-ext-host --all-targets -- -D warnings` — pass.
  Note: `review/commands.rs` `Step::Suspend.effect` was boxed to keep clippy's
  `large_enum_variant` clean after `ReaderEffect` grew (concurrent `PreviewVoice` work). This is a
  one-line CI fix outside the S-2 list; no review behavior changed.
- `cargo test -p gorca-core --lib -- chooser:: prompt:: commands::tests::chooser_prompt commands::tests::learn_mode_toggles review::`
  — 171 passed (includes 33 chooser/prompt unit tests, 12 Reader integration tests, review suite;
  2 ignored).
- Full `cargo test -p gorca-core --lib`: 1360 passed, 6 ignored, one timing test failed under
  concurrent host load in each of two runs (`doc_actor::fuse::tests::storm::a_streaming_leaf_costs_a_bounded_number_of_fusions`
  first run; `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` second run); both
  pass together in isolation (`cargo test -p gorca-core --lib -- doc_actor::fuse::tests::...`).
  Neither touches chooser/prompt code.
- `cargo test -p gorca-i18n` — 28 pass.
- `cargo test -p gorca-ext-host --lib` — 36 pass (incl. 5 chooser port tests);
  `--test ext` — 28 pass.
- `xtask strings`, `xtask deps`, `xtask legacy` — all pass.
- CH2 echo path test (`ch2_prompt_echo_path_stays_within_the_k2_budget`): 200 insert+backspace
  samples through `Reader::handle`, p99 = 21.9 µs (debug build, host load) against the 5 ms K2
  budget; one `Speak` effect per keystroke, zero IPC effects.
- Braille equality: `chooser::present::tests::braille_equals_speech_from_the_same_pres_ir` passes.
- CH4-adjacent unit checks: speech history source excludes sensitive placeholders and typing echo;
  secret presentation is redactable.

## Remaining / handoffs

- **S-4 / extension registration:** `ExtChooserSource` and `Reader::register_chooser_source` are
  present, and `notifications.list` opens the named `"notifications"` factory, but there is no
  runtime/daemon message yet to register an `ExtChooserSource` (the WIT export is the next bump).
  The runtime must create `ExtChooserSource` over the extension port and inject it into the
  Reader; this is the open integration seam for S-4.
- **S-4/S-7:** elements list, find provider execution, copy/`CopyText`, and speech-history clipboard
  copy are intentionally not in S-2; `FindHistorySource` selection sets `last_find_query` as the
  seam for S-7.
- **Schema 4→5 updates** in daemon `config_task`/`control_server`/e2e tests were left to their
  owners/LPE as instructed; core, config, and i18n tests pass in the current tree.
- **Catalog note:** `chooser-item-unavailable` text is `item no longer available`; abort texts are
  `closed after inactivity` and `closed: the list is no longer available` per the added catalog
  entries. If product wants a “chooser” prefix, change the catalog strings only.
- No live D-Bus/AT-SPI tests were added or run for S-2; all new behavior is in-crate unit/integration
  tests (no private session needed for synthetic sources).
