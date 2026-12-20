# M12: per-segment voice switching by `lang` (2026-12-19, rust-engineer)

## What landed

The speech path now speaks each run of an utterance with its own language and voice, using the
existing `Verbalized.lang` / `VoiceRef::Named` fields and the shipped speech contracts (no PresIr,
verbaliser, lane state-machine or cue redesign).

* **Language/voice plan and segmentation** (`crates/gorca-speech/src/lang.rs`):
  `LangPlan` is built once from `VoiceSetup` and cached by the lane (rebuilt only on
  `SpeechControl::SetVoice`), so the hot path does no configuration parsing. `runs()` splits an
  utterance into contiguous `SpeechRun`s:
  * an explicit `Segment.lang`, else the utterance `lang`, else the configured default language
    (`speech.language`, or the locale value the daemon already fills in) decides the language;
  * untagged text is split by script: Cyrillic and Latin letter runs of at least
    `MIN_SCRIPT_RUN = 2` letters switch to `ru` / `en`; neutral characters (spaces, punctuation,
    digits, symbols, combining marks) stay with the run before them, and single-letter runs do
    not flap the voice. Non-Latin/Cyrillic scripts are left in the current language;
  * adjacent runs with the same resolution merge, hostile alternation is capped at
    `MAX_PARTS = 16` (remaining text joins the last run), and `auto_switch = false` always yields
    one run identical to the previous joined text;
  * a language's voice comes from `speech.voices` by exact normalized tag, then primary subtag;
    a language without an entry still sets the language on the server and falls back to the
    configured default voice (`VoiceRef::Default`); a voice equal to the default adds no
    override. Overrides are `None` when the language only differs by region from the default.
* **Metadata plumbing**: `gorca_model::Segment` carries an optional content language through
  `with_lang(Option<&str>)` / `lang() -> Option<Arc<str>>`. The tag is held as a 4-byte
  process-interned `LangTag` (cap 1024) so `Segment` keeps its 24-byte layout and `Utterance`
  stays 168 bytes (the alternative `Option<Arc<str>>` field grew `Utterance` to 224 bytes and
  tripped `large_enum_variant` in two unrelated core enums). `gorca_present::Token` carries
  `lang` resolved from PresIr `Field.lang` through `RenderOpts::lang_tags` (`LangTags`); core
  `segments_of`/`utterance_of` propagate token language. `render`'s other literal token sites
  were updated. No producer sets `Field.lang` yet (see Remaining).
* **Lane sequencing** (`crates/gorca-speech/src/lane.rs`): an utterance's parts all use the same
  `UttId` and one SPEAK in flight at a time. The first part goes out as the normal
  `Speak`/`Replace`; when a non-final part's `Ended` arrives, the lane sends the next part without
  reporting/finishing the utterance. `Started`/`Ended` progress (say-all) report once for the
  whole utterance; `Stop`, `Replace`, `StopAll`, `Discard`, client failures and transport loss
  clear the pending remainder; `stats.spoken` counts the utterance once. `SpeechQueue`,
  `MsgTracker` and the clients keep their one-SPEAK-per-command contracts.
* **SSIP client** (`crates/gorca-speech-ssip`): `lower()` emits `SET self LANGUAGE <tag>` and
  `SET self SYNTHESIS_VOICE <name>` (only non-empty values without control characters) before
  `SPEAK`. The client remembers the base language/voice from `Configure` and appends the restore
  lines after the dot-terminated body (the same post-body mechanism as the capital pitch
  restore), so the server snapshots the override for this message only.
* **voicego client** (`crates/gorca-speech-voicego`): voicego has no per-SPEAK parameter block;
  the client pipelines `SET LANGUAGE` / `SYNTHESIS_VOICE` ahead of `SPEAK` in the same write
  (voicego snapshots settings when the SPEAK data frame arrives) and writes the base restore
  frames after the data frame. Unknown voices/languages are silently substituted by voicego, and
  ordering across different (engine, voice) triples is not guaranteed; this is why the lane sends
  one part at a time. An empty configured base voice/language is restored as an empty SET value
  (documented in the client module docs), which resets the server to its default for that item.
* **Settings** (`crates/gorca-config`, `crates/gorca-daemon/src/config_task.rs`):
  * `[speech] auto_switch = true` (bool, default on, per roadmap Q5(a));
  * `[speech] voices = []` (list of `"lang=voice"` entries; tags normalized lower-case with `-`,
    up to 32 entries; invalid entries keep the default list with a diagnostic);
  * `config_task::voice_setup` maps both plus the existing language/output module/voice into
    `VoiceSetup` (`LangVoice` list, `auto_switch`), and `docs/config-reference.md` documents them.
  * `SETTINGS` grows from 61 to 63 rows; the schema-table tests, round-trip tests, defaults and
    commented defaults are updated.
* **i18n**: no new spoken strings were introduced; settings descriptions stay English as agreed
  for M14.
* **Tests**:
  * `gorca-speech::lang`: mixed scripts, explicit tags, voice map and primary fallback, missing
    voice fallback, equal-voice suppression, single-letter no-flap, code/URLs, auto-switch off,
    malformed tags, description separator, `MAX_PARTS` cap, utterance `lang`.
  * `gorca-speech::lane`: multi-part sequencing under one id, replace mid-utterance, say-all
    progress once.
  * SSIP lower/client and voicego client: wire order of overrides/restores; empty base voice
    restore; control-character rejection.
  * `gorca-present::render`: `Field.lang` -> `Token.lang` through `LangTags`.
  * `gorca-config`: voices/auto_switch parsing and invalid entries.
  * Private session (fake speech server): `crates/gorca-speech/tests/m12_lang_private.rs`, run by
    `tests/speech/run_m12_lang.sh`, exercises lane -> `VoicegoClient`/`SsipClient` ->
    `MockSpeechServer` for a mixed Russian/English utterance, checking spoken texts and wire order
    of overrides and restores.

## Verification

* `cargo fmt --all -- --check`: clean.
* Targeted `cargo test` (model, output-api, present, config, speech, speech-ssip, speech-voicego):
  all passed (config 173, speech lib 113, present 112, ssip 43, voicego 26, model 39, output-api
  31, plus integration tests).
* Private session: `tests/speech/run_m12_lang.sh` passed
  (`per_language_parts_go_through_voicego_and_ssip`), including a rerun after the final compact
  `LangTag` change.
* `cargo run -p xtask -- deps`: ok (47 workspace crates, 327 packages; env/entry/strings/legacy/
  host feature/secret rules all ok). `xtask strings` ok (422 literals, 162 allowed); `xtask legacy`
  ok (all rerun after the final model change).
* `cargo clippy --workspace --all-targets -- -D warnings`: clean on the final run (after the
  compact `LangTag` layout; a foreign `gorca-doc` clippy failure was seen in an earlier run while
  that crate was being edited by another agent and was absent on the final run).
* Workspace `cargo test --workspace --no-fail-fast` (with `CARGO_PROFILE_TEST_DEBUG=0`, because
  the default debug build filled the 16 GiB `/tmp` tmpfs): 189 test targets ran; only two
  unrelated `gorca-daemon` targets failed, and both reproduce in isolation:
  * `--lib`: `topology::tests::a_missing_rtkit_does_not_stop_the_arm` expects `granted = "none"`
    but this host has `ulimit -r 95`, so `SCHED_FIFO` succeeds and reports `fifo:15`;
  * `--test b1_ic`: abort via the new (untracked, foreign) `liveness.rs` watchdog; the test and
    `gorca-testkit::b1::real` are modified foreign WIP. It also aborted with `--test-threads=1`
    on retry.
  All M12 crates and tests passed in that run. Earlier full workspace runs hit load-sensitive
  `gorca-core` failures (`browse::golden_tests`, then `doc_actor::fuse::tests`) during other
  agents' compile/load; each passed on rerun (`cargo test -p gorca-core --lib`: 1261 passed,
  0 failed).

## Remaining / limits

* **Content-language producer**: PresIr `Field.lang`, `LangTags` and `Token.lang` are ready, and
  the core propagates a rendered token's language to `Segment.lang`, but no producer in the web
  mirror/doc/sem connector sets `Field.lang` yet. Browse items (`browse::present::Item`) do not
  carry a token language; untagged text is covered by script detection. Wiring language through
  the web/doc source remains with the web/AT-SPI producer work.
* **Unconfigured language voice**: fallback is the configured `[speech] voice` (or the server
  default when it is empty), not a server-selected voice per language. If the configured default
  voice is language-specific, give other languages entries in `speech.voices` or leave `voice`
  empty.
* **Empty base voice reset**: the clients now send an empty restore value after an override when
  the configured base is empty. Private SSIP probe on speech-dispatcher 0.12.0 accepted
  `SET self SYNTHESIS_VOICE ` and `SET self LANGUAGE ` (trailing-space empty) with `209 OK VOICE
  SET` / `201 OK LANGUAGE SET`; voicego treats an unknown/empty voice as the language's catalog
  default. If a server rejects the empty SET, it falls back to the previous voice for later
  parts; the lane cannot verify that without a voice GET (SSIP `GET SYNTHESIS_VOICE` returned
  `514 ERR PARAMETER INVALID`).
* **Single-letter runs in mixed text** stay with the current run by design (the plan's minimum
  run length to avoid flapping); single-character utterances of a script other than the default
  therefore stay in the default voice.
* No commit was made.
