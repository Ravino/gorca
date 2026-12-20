# Speech language regression fix (owner report, 2026-12-20)

Author: rust-engineer. Scope: M12 per-segment language/voice regression on current main
(`980d3d15`): lines with mixed scripts stop after the first chunk, full say-all/line reading
misses the tail, and English/other-language runs are pronounced with the wrong voice ("as if
Greek") even though the owner configured no per-language voices.

## Root causes

### (a) Mixed-script line cuts off after the first part — voicego events were never subscribed

Current voicego (`/www/voicego`, production build `v0.0.0-20261219221648-34a0a50d8326`)
starts every session with notification mask 0, the same default as speech-dispatcher:
`internal/types/notification.go` (`NotifyMask` zero value), and the mask is snapshotted per
message at SPEAK admission (`internal/server/session.go`). `VoicegoClient::connect` sent only
`SET self CLIENT_NAME ...` and never `SET self NOTIFICATION all on`. Therefore no `701 BEGIN`,
`702 END`, `703 CANCELED` or 700 index-mark events arrived.

M12 splits mixed-script text into several `Speak`s under one utterance id, and the speech lane
waits for `Ended(id)` of each part before sending the next (`send_next_part`). With no `702`
event the first part was spoken and the rest of the utterance stayed pending forever; say-all
also waits for progress events, so its remaining chunks and tail were never spoken.

Pre-fix reproduction against a private `voicegod` (ALSA null sink, owner-like line): the raw
client received only `Accepted(UttId(1))` and then timeouts; the lane recorded one resolved
`Speak`. The mock speech server had masked this by emitting 7xx events unconditionally.

### (b) Wrong language/voice — auto-switch was on by default with no configured voices

`SpeechSettings::default()` had `auto_switch: true` (`crates/gorca-config/src/settings.rs:765`)
while the owner has no `[speech] voices` entries. `LangPlan::resolve_tag` still returned
`lang: Some("en")` for Latin runs, so SSIP/voicego sent `SET self LANGUAGE en` and voicego
resolved the stock espeak-ng fallback `English (Caribbean)` (`resolved_lang=en-029`) instead
of the configured Russian voice. That unexpected voice is what the owner perceived as "Greek".
There was also no way to request a configured voice without an unmapped `SET LANGUAGE`.

An empty base value restored after a named-voice segment was another wire bug: SSIP kept the
empty trailing value, but voicego splits arguments with `strings.Fields`, so
`SET self SYNTHESIS_VOICE ` (trailing space) was rejected as a missing parameter. voicego
expects `SET self SYNTHESIS_VOICE ""`, which its `unquote` turns into the empty value (server
default).

## Fix

- **Restore pre-M12 default behavior** (`crates/gorca-config/src/settings.rs`,
  `crates/gorca-config/src/load.rs`, catalogs, `docs/config-reference.md`, ADR-0010 known
  gap): `speech.auto_switch` now defaults to `false`. With `auto_switch = true`, a language
  switches only when a matching `[speech] voices` entry exists; unmapped languages keep the
  configured language/voice and never send `SET LANGUAGE`. With no configured voices the
  utterance is exactly one `Speak` as before M12.
- **Correct script/tag mapping** (`crates/gorca-speech/src/lang.rs`): Latin maps to `en`,
  Cyrillic to `ru`, Greek (`el`/`grc`/`gre` and Greek Unicode ranges) to `el`; Latin text
  never maps to Greek, and a Greek run without a configured Greek voice stays on the default
  setup. Adjacent runs with equal lane overrides merge into one `Speak`, preserving every
  character (also at `MAX_PARTS`).
- **Voicego handshake and empty restore** (`crates/gorca-speech-voicego/src/lib.rs`): the
  connect handshake now sends `SET self CLIENT_NAME ...` and `SET self NOTIFICATION all on`
  and expects `208` then `220`; empty base `LANGUAGE`/`SYNTHESIS_VOICE` restores are sent as
  `""`. Mock voicego in `crates/gorca-testkit/src/speech_server.rs` now starts unsubscribed
  and gates `701`/`702`/`703` on the connection's `NOTIFICATION` mask, so a missing
  subscription fails tests instead of being hidden.
- **Regression coverage**: owner-line preservation and one-Speak checks in
  `crates/gorca-speech/src/lang.rs`, `crates/gorca-speech/src/lane.rs` and
  `crates/gorca-speech/tests/m12_lang_private.rs`; voicego handshake/restore tests;
  real private speech-dispatcher test in `crates/gorca-speech-ssip/tests/private_sd.rs`;
  real voicego language/restore test in
  `crates/gorca-speech-voicego/tests/real_voicegod.rs`; updated
  `docs/platform/voicego-protocol.md`.

## Verification

- Pre-fix: reproduced the owner-like scenario on a private `voicegod` (only one SPEAK; no
  events after `Accepted`); real private speech-dispatcher probe accepted all parts.
- Post-fix real private voicego (ALSA null, owner-like `"Gorca "` / `"hello "` / `"мир"`):
  handshake logged `SET self CLIENT_NAME` and `SET self NOTIFICATION all on`; all three parts
  received `Started`+`Ended`; `SET self SYNTHESIS_VOICE ""` restored the next part to
  `resolved_voice=Russian resolved_lang=ru`.
- Post-fix real private speech-dispatcher (`private_sd`): all three language parts ended and
  the espeak-ng log contained `Gorca`, `hello` and `мир` with base restore.
- Private-session mock lane tests `m12_lang_private` 2/2: mixed-language configured parts and
  owner-line one-plain-Speak with no configured voices (voicego and SSIP).
- Per-crate tests (no live session): `gorca-config` 182 lib + 11 control plans + 10 migration;
  `gorca-speech` 144 lib + 27 dict + 7 stack (+2 ignored private); `gorca-speech-ssip` 45 lib
  (+2 ignored private); `gorca-speech-voicego` 29 lib (+2 ignored private); `gorca-testkit`
  116 lib before the final fmt. `gorca-core --lib`: 1645 passed, 10 ignored with
  `RUST_TEST_THREADS=4`. With the wrapper's default 14 threads the same run hit four
  load-sensitive timing flakes (`ch1_synchronous_large_source...`, two doc-actor fuse time
  bounds and `a_third_party_never_sees_across_a_frame_boundary`); each failed test passed
  individually and the full suite passed at 4 threads. None is touched by this patch.
- Real private voicego test `language_parts_finish_and_restore_the_configured_setup`: 1 passed
  (new test); real private speech-dispatcher test
  `a_real_speech_dispatcher_completes_mixed_language_parts_and_restores_the_base`: 1 passed.
- Gates: `cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets -- -D
  warnings` clean (48 workspace crates); `xtask deps` ok (330 packages, 48 crates, 1218
  literals / 243 allowed, legacy ok, host feature ok, secret rule ok); `xtask strings` ok;
  `xtask legacy` ok.
- Toolchain: `/tmp/rs-work/go.sh` wrapper exporting the project-local `.toolchain` and
  `CARGO_TARGET_DIR=/tmp/rs-work/target`, dev/test debuginfo disabled; no live session access
  (private-session.sh `--no-display --quiet` for socket tests; real voicegod on a private
  socket with ALSA null).

## Risks / open questions

- Owner's running daemon binary and installed gorca must be rebuilt/reinstalled (LPE step)
  and then restarted by the owner; this patch is source-only.
- The owner's saved config has no `auto_switch` key; the new default false takes effect after
  restart. Users who explicitly set `auto_switch = true` now need `voices` entries for
  languages they want switched.
- voicego notification behavior was verified against the current local production build
  (`34a0a50d8326`); older voicego builds that ignore `SET NOTIFICATION` treat the new
  handshake as accepted only if they reply `220` to it, which the documented protocol says
  they do.
