# Audio cues on the speech-dispatcher backend (ADR-0033 S-1..S-3)

Date: 2026-12-19. Author: rust-engineer. Owner decision: use speech-dispatcher for cues now,
voicego later over the protocol-compatible `SOUND_THEME` extension.

## TL;DR

Main already contained the S-1..S-3 review fixes (commits `f4d135ed`, `28b73fec`, `7e2d5d54`):
`notification` priority + short stock icons, `GET OUTPUT_MODULE` allowlist with re-read after
`Configure`, and a short stock icon for every `CueId`. I audited them against the review and the
real server, then closed the remaining gaps in the brief: pending cues now die with any stop,
replace or mute; the old capital icon path is explicitly off on SSIP; the stock-icon/mapping
check is tested against a real private speech-dispatcher; and the before/after latency is
measured and preserved. Voicego is unchanged and still silent for cues.

## Root cause S-1..S-3 (from `docs/reports/2026-10-27-audio-cues-review.md`)

- **S-1 (High) — queued cue delays the next utterance.** `SpeechCmd::Cue` lowered to a bare
  `SOUND_ICON` and inherited whatever priority the previous `SPEAK` set. Navigation speech is
  usually `important`; speech-dispatcher queues `important` messages forever and `STOP self` only
  stops the message that is playing. A 1.66 s `end-of-line` cello queued behind the utterance
  played after `STOP self`, delaying the next utterance by that amount (and a cue sent at
  `text` priority raced with `stop_priority_except_first`).
- **S-2 (High) — a missing file is spoken as the icon name.** The old check only tested that
  `/usr/share/sounds/sound-icons/*` existed; the active SD output module decides whether
  `SOUND_ICON` plays a file or speaks the name as text (`espeak-ng`, `espeak-ng-mbrola`, `espeak`,
  `piper` play it; `flite`, `pico`, `kali`, `openjtalk`, `baratinoo`, `cicero` speak it; generic
  and out-of-tree modules are unverified). A language/module `Configure` can switch the module
  server-side, so the module must be queried at connect and after every `Configure`.
- **S-3 (Medium) — poor stock icon choice.** `boundary -> end-of-line` (1.66 s) and
  `busy -> message` (0.308 s) violated the under-300 ms goal; `sound-icons` is GPL-2+ but gorca
  only names files it does not ship.

## Verified already fixed on main

- `crates/gorca-speech-ssip/src/lower.rs`: `Cue` lowers to `SET self PRIORITY notification` +
  `SOUND_ICON <short stock icon>`; `ssip_icon` maps all four `CueId`s to short stock files
  (`percussion-12.wav` 0.129 s, `cembalo-10.wav` 0.122 s, `cembalo-3.wav` 0.131 s,
  `cembalo-11.wav` 0.170 s); `module_plays_icons` allowlist; `icons_installed`.
- `crates/gorca-speech-ssip/src/lib.rs`: connect-time `GET OUTPUT_MODULE`, module clear + query
  after every `Configure`, `cue_support()` only `InStream` with icons enabled and an allowed
  module; client-side refusal of cues when `None`.
- `crates/gorca-speech/src/lane.rs`: epoch staleness, dedupe-with-newer-epoch, 80 ms gap, 4-cue
  cap, speech-before-cue pump, mute check in `cue()`.
- `crates/gorca-output-api/src/queue.rs`: S-4 already fixed (a cue never evicts queued speech;
  a full queue refuses the cue first).
- `packaging/sounds/default`: all four cue WAVs; `tools/install-dev.sh` copies (not symlinks) the
  theme; daemon `resolve_sound_theme` is per-cue and offered to voicego only.

## Changes in this pass

1. **Stopping/cancelling cancels pending cues.**
   - `crates/gorca-output-api/src/queue.rs`: `admit` now drops queued `Cue`s on an incoming
     `Stop`, `StopAll` or `Replace` (the latter carries a `STOP`). Applies to both protocol
     clients and the failover queue through the shared admission function. A cue queued after
     the stop is kept. Tests: `a_stop_cancels_queued_cues`, `a_stop_all_cancels_queued_cues`,
     `a_replace_cancels_queued_cues_and_fits_without_evicting_speech`; integration test in
     `crates/gorca-output-api/tests/cue_admission.rs`.
   - `crates/gorca-speech/src/lane.rs`: `SpeechHandle::control(Mute(true))` clears waiting lane
     cues and counts them `cues_unplayable`; `pump_cues` also refuses to send while muted (race
     defence). Test in `crates/gorca-speech/src/cue.rs`:
     `a_cue_waiting_when_speech_is_muted_does_not_play`.
   - `crates/gorca-speech-ssip/src/lib.rs`: tests `a_stop_drops_a_waiting_cue_before_the_wire`,
     `a_stop_all_drops_a_waiting_cue_before_the_wire`,
     `a_replace_drops_a_waiting_cue_before_the_wire` (hold `230`, queue cue+stop, assert no
     `SOUND_ICON` reaches the server).
2. **Old capital icon path cannot leak at speech priority.**
   - `crates/gorca-speech-ssip/src/lower.rs`: `SsipTransportCaps::caps().sound_icons = false`.
     The older `Verbalized::cue` path lowers to `SOUND_ICON capital` at the utterance priority
     ahead of `SPEAK`, not through the checked short-icon/notification path; standalone cues use
     `SpeechCmd::Cue` + `cue_support()`. Test asserts the cap.
   - Updated the stale TODO comment in `crates/gorca-speech/src/failover.rs` and the
     `SpeechCaps::sound_icons` doc in `crates/gorca-output-api/src/speech.rs` to say the older
     path is off on every real backend.
3. **Real speech-dispatcher coverage (private session).**
   - `crates/gorca-speech-ssip/tests/private_sd.rs` (ignored by default; refuses outside
     `tools/private-session.sh`): starts its own `speech-dispatcher` with a private socket,
     config and log, `sd_espeak-ng` + ALSA `null`. Verifies `GET OUTPUT_MODULE` gives
     `InStream`, every `CueId` makes the module request its short stock icon
     (`percussion-12.wav`, etc.), switching to `dummy` makes `cue_support() == None` and the
     client refuses cues, switching back re-enables cues, and plain `Speak` still works.
   - `tests/speech/run_sd_cues.sh` runs that ignored test plus the latency probe below inside one
     `tools/private-session.sh --no-display --quiet` session.

## Verification

- `cargo fmt --all -- --check`: pass.
- `cargo clippy -p gorca-output-api -p gorca-speech -p gorca-speech-ssip -p gorca-speech-voicego --all-targets -- -D warnings`: pass.
- `cargo test -p gorca-output-api -p gorca-speech -p gorca-speech-ssip -p gorca-speech-voicego`
  (dedicated `/tmp/gorca-target-cues`): all pass — output-api 31 + 2, speech 95 + 7, ssip 40
  (+1 ignored `private_sd`), voicego 24 (+1 ignored `real_voicegod`).
- `cargo run -p xtask -- deps`, `-- strings`, `-- legacy`: all pass (`dependency rules: ok`,
  `environment rule: ok`, `entry rule: ok`, `xtask strings: ok (408 literals, 153 allowed)`,
  `legacy rule: ok`).
- `tests/speech/run_sd_cues.sh` inside a private session: `private_sd` passed; latency probe
  passed three consecutive runs. Raw results and conditions in
  `docs/reports/2026-12-19-rust-engineer-cues-sd-measurements.txt`: before wire (cue inherits
  `important`, `end-of-line`) STOP -> next speech begin **1796.1–1803.2 ms** (median 1801.6 ms);
  after wire (`notification`, `percussion-12.wav`) **2.9–3.1 ms** (median 2.9 ms), cue discarded
  (no BEGIN/END). The probe uses `sd_generic` with a 2 s synth command so queue timing is
  observable; `espeak-ng` with ALSA `null` finishes audio too fast to pace a queue, which is why
  the module check and the queue-timing probe are separate.

## Default theme and speech-dispatcher

Per ADR-0033 §3 the speech-dispatcher module joins `SOUND_ICON <name>` to its own icon folder
(`/usr/share/sounds/sound-icons`), so gorca cannot hand it `packaging/sounds/default/*.wav`;
the `../`/absolute-path workaround is rejected by the ADR. The default theme therefore works on
speech-dispatcher by the checked cue-presence mapping: every `CueId` in the default theme has a
short stock icon in `ssip_icon`, all checked by `icons_installed` before `cue_icons` is enabled,
and the real-server test confirms each one loads in `sd_espeak-ng`. The shipped WAVs themselves
are offered only to voicego. On a host without the `sound-icons` package, or with an unknown /
non-playing module, `cue_support()` stays `None` and cues are silently skipped.

## Voicego gap (unchanged)

No voicego code was changed. Today's voicego aliases `SOUND_ICON` to a `SPEAK` of the name, so
`gorca-speech-voicego` probes `X-CAPABILITIES` + exact `264`/`265` codes and answers
`CueSupport::None`; cues are silent there. When voicego implements the proposed `SOUND_THEME`
extension (ADR-0033 §6), the existing client and the default theme directory are already wired.

## Risks / remaining

- Stock icons are an all-or-nothing prerequisite (`icons_installed` checks all four); a host
  with an older partial `sound-icons` package gets no SD cues rather than partial cues. This is
  the conservative ADR §2.2 rule; voicego's per-cue theme check remains per-cue.
- The non-allowlisted module check is based on source and mock tests; the real-SD test covers
  `espeak-ng` and `dummy` on installed modules only. `generic` is excluded by the ADR allowlist.
- S-1 trade-off remains per ADR: a cue sent right after its word while anything speaks
  (e.g. `boundary = cue+say`) is discarded by speech-dispatcher at `notification` priority.
- Latency probe numbers are from a quiet private-dispatcher test on this host (governor
  `powersave`, load ~2–4); the ~3 ms after value is SD queue/reply overhead, not gorca-side
  processing. No live desktop/bus/audio device was touched; all private-session runs used the
  script's default live-bus verification.
