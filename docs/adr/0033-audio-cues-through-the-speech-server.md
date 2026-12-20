# ADR-0033: Audio cues through the speech server

Status: **Accepted** (2026-10-27, implements the owner's standing decision; speech-dispatcher side
implemented and verified 2026-12-19, the voicego side is a proposal, section 6). Owner:
rust-engineer. Supersedes the "E3 `gorca-cues` sidecar" recommendation of
`docs/plan/phase-3-features.md` 7.3 (options E1/E2 are now the design; E3 is rejected, section 2).
Refines: ADR-0017's cue/sound-theme plan (M13), ADR-0001 R3 (no blocking, bounded queues).

## 1. Context

The owner's rule: every sound gorca makes goes to the speech server, voicego first. gorca never plays
audio itself: no PipeWire, no ALSA, no sidecar. Today `CueSink` has only `NullCueSink`; the Reader
already emits `ReaderEffect::Cue(CueId)` (boundary, busy) and ADR-0032 adds more.

Verified facts (details in `docs/reports/2026-10-27-voicego-sound-theme-proposal.md`):

- **voicego** has no earcon support: `SOUND_ICON <name>` is aliased to a `SPEAK` of the name
  (`refs/voicego/internal/server/session.go:820-845`, `SSIP_VERBS.md:45`). Its binary framing is SSIP
  lines in length-prefixed frames, so there is no separate native opcode to use.
- **speech-dispatcher** supports `SOUND_ICON <name>` (`refs/speech-dispatcher/src/server/parse.c:105`):
  the espeak and generic modules play the file `<SoundIconFolder>/<name>`
  (`src/modules/espeak.c:347-352`, `generic.c:421-427`), folder default `/usr/share/sounds/sound-icons/`.
  It is a message of its own at the session priority, so it plays **in the stream** after what is being
  spoken (it does not overlap). If the file is missing, espeak speaks the name as text.

## 2. Decision

1. **A cue is a speech command.** `SpeechCmd::Cue(CueId)` goes through the same lane, failover facade
   and client as speech. `gorca_speech::SpeechCueSink` (a `CueSink`) is the only sink the daemon wires;
   `NullCueSink` remains the default of a bare `Core` and the sink with `--no-cues`.
2. **Capability negotiation** is per connection, `SpeechClient::cue_support() -> CueSupport`:
   `None` (no cue is ever sent), `InStream` (queued with speech), `Overlap` (mixed over speech, a
   speech stop does not cut it). `CueSupport::caps()` gives `CueCaps { audible, overlaps_speech }`; the
   sink answers `caps()` live from the active backend.
   - voicego: probes at connect (section 6). Answer `None` on today's voicego, so cues are silent
     rather than spoken as words.
   - speech-dispatcher: `InStream` only when **all** hold (review S-1..S-3): the stock icon files exist
     in `/usr/share/sounds/sound-icons` (checked at startup, read-only); the active output module is on
     an allowlist of modules that play the file (`espeak-ng`, `espeak-ng-mbrola`, `espeak`, `piper`;
     read with `GET OUTPUT_MODULE` at connect and again after every `Configure`, because a language or
     voice change can switch the module; unknown until answered, and an unknown module means no cues; flite, pico, kali,
     openjtalk, baratinoo and cicero speak the icon's name, the `*-generic` modules and out-of-tree
     ones are unverified) and the cue is sent at `notification` priority (`SET self PRIORITY
     notification` + `SOUND_ICON` in one write). Otherwise `None`. The icon folder checked is the
     default one; a user who moved `EspeakSoundIconFolder` gets whatever the module does.
3. **Failover.** `FailoverClient::cue_support()` is the active backend's support, refreshed at every
   switch and health poll, `None` while no backend is up. A cue queued before a switch is dropped at
   flush if the new client's support is `None` (voicego without the theme would speak it); the
   facade's `stale_after` (2 s) drops old ones. Nothing replays cues after a reconnect.
4. **Cancellation = stale speech rules.** `SpeechHandle::cue` stamps the cue with the current epoch;
   the lane drops it (`cues_stale`) if the epoch advanced before it was sent (E-2). The same cue asked
   twice while waiting is one cue with the newer epoch; at most 4 cues wait (oldest dropped); the same
   cue is not sent twice within `cue_min_gap` (80 ms, a held key at a boundary); muted speech plays no
   cue. A cue already sent is not recalled: `overlap` cues are at most 2 s and not part of the speech
   queue. On speech-dispatcher a `notification` is discarded while anything speaks and dropped by any
   newer message, and `STOP self` stops a playing one, so a cue can neither delay nor outlive speech
   (the price: a cue sent right after the word it accompanies, as with `boundary = cue+say`, is
   discarded; it plays when nothing is speaking). The normal interrupt path is `STOP`, not `CANCEL`.
5. **Latency.** A cue takes the lane's wake-up path: `play` is a mutex push plus `Notify`, the lane
   sends it in the same `pump` as the speech of the same key press, after it (speech is never delayed
   by a cue), straight into the client's writer queue (one `write_all`, no ack wait). Budget: same as
   speech, p99 under 15 ms of gorca-side processing. A cue never evicts speech or a stop in a full
   writer queue: `admit` refuses a cue (`Full`, dropped) the moment the queue is full, before any
   eviction, and evicts queued cues first when something else needs room (S-4). Each client also
   refuses a cue itself when its negotiated support is `None` or the theme lacks that cue (S-6).
6. **No audio in gorca.** Nothing in this change opens an audio device or links an audio library.

## 3. Default sound theme

Names are `CueId::name()` (`boundary`, `busy`; later cues append). Wire/file mapping:

| backend | name -> sound | where the files live | who owns them |
|---|---|---|---|
| voicego (with extension) | `<name>` -> `<theme-dir>/<name>.wav` | gorca's theme dir, offered read-only with `SET self SOUND_THEME <abs-dir>` | gorca ships them |
| speech-dispatcher | `boundary` -> `percussion-12.wav` (0.129 s), `busy` -> `cembalo-10.wav` (0.122 s) | `/usr/share/sounds/sound-icons/` (module config) | the `sound-icons` package (GPL-2+); gorca only names its files and ships none, so no licence obligation arises |

speech-dispatcher modules join the icon name to their folder, so gorca cannot hand them its own short
theme; the stock files above are the shortest suitable ones (the 1.66 s `end-of-line` cello was
rejected, S-3). The limit is documented, not worked around.

The default theme is `packaging/sounds/default/{boundary,busy}.wav`: 16-bit mono 44.1 kHz, under
300 ms, **synthesised by `tools/gen-cue-sounds.py` (standard library, deterministic) and released
CC0-1.0**; no third-party sample. Install target `/usr/share/gorca/sounds/default` (packages) or
`~/.local/share/gorca/sounds/default`; `--sound-theme=DIR` and `GORCA_SOUND_THEME` override. The daemon
offers the first candidate directory that holds a WAV for every cue. gorca never writes into voicego's
directories: the server reads gorca's directory, validated server-side (section 6). A theme that lacks a cue (an older install after a new
`CueId`) plays the cues it has and silences only the missing ones (S-8).

**Installation.** Packages: `make install-sounds` to `/usr/share/gorca/sounds/default` (`DESTDIR`,
`PREFIX`). Developers: `tools/install-dev.sh` copies the in-tree `packaging/sounds/default` to
`~/.local/share/gorca/sounds/default`, which the daemon already searches, so an owner build finds it
without root (S-7). It copies rather than links because the proposed voicego refuses a symlinked
theme directory.

## 4. Rejected

- **E3 sidecar with its own PipeWire stream** (phase-3 plan 7.3): violates the standing decision (gorca
  plays no audio, one audio client: the speech server).
- **Sending `SOUND_ICON` to today's voicego**: it speaks the icon's name.
- **Absolute path or `../` trick as the SSIP icon name** to reach gorca's own files: relies on
  undocumented path joining in the module, and a missing file is spoken.
- **Cue as an utterance** (a `Verbalized::cue` on an empty text): ties the cue to speech state, the
  focus epoch survival rules and say-all bookkeeping.

## 5. Consequences

- `SpeechCmd` gains `Cue`; every client and the queue admission handle it exhaustively. `SpeechClient`
  gains a defaulted `cue_support`. `LaneConfig::cue_min_gap`, `SpeechStats::cues_*`.
- Cues are silent until voicego gains the extension or speech-dispatcher with the stock icons is the
  active backend; the lane counts why (`cues_unplayable`).
- The capital-letter icon (`Verbalized::cue`, `SpeechCaps::sound_icons`) is a separate, older path and
  is unchanged: it is still off on every real backend (see the TODO in `failover.rs`).
- Gates: tests in `gorca-output-api`, `gorca-speech` (sink, lane, failover), `gorca-speech-voicego`
  (probe against `MockSpeechServer::set_sound_theme`), `gorca-speech-ssip`, `gorca-daemon` (theme
  resolution, flags).

## 6. voicego change (proposal, not applied)

`docs/reports/2026-10-27-voicego-sound-theme-proposal.md`: `extension: SOUND_THEME` in `X-CAPABILITIES`,
`SET self SOUND_THEME <abs-dir>` answered exactly `264`, `SET self SOUND_ICON_MODE overlap|queue` answered
`265`. gorca requires the advertisement and the exact codes (a `299 OK BUT NOT IMPLEMENTED` stub or a
`410` is "not supported", S-5), `SOUND_ICON <name>` playing
`<dir>/<name>.wav` with `226`/`407`, a mixer in front of the opened sink, validation of the directory
(owner, no symlinks, size caps), tests and a 5 ms server-side budget. gorca's client is ready and
needs no change when voicego lands it.

## 7. Open points

- Owner: speech-dispatcher cues use stock icon names; should a user-level `sound-icons` override be
  documented, or is "cues off unless the stock icons exist" enough? (Default here: the latter.)
- Rate and gain of cues relative to speech (`[sounds] volume_db`, ADR plan EC-2) belong to the server
  mixer; gorca sends no gain today.

## 8. Implementation notes (2026-12-19)

- S-1..S-3 are implemented on main (review fixes `f4d135ed`, `28b73fec`, `7e2d5d54`): cues at
  `notification` priority with the short stock icons of section 3; `GET OUTPUT_MODULE` at connect
  and after every `Configure` with the allowlist; `icons_installed` gates `cue_icons`; S-4 (a
  cue never evicts queued speech) is fixed in `gorca_output_api::queue::admit`.
- Stopping/cancelling cancels cues still waiting in a gorca queue: `admit` drops queued `Cue`s on
  `Stop`, `StopAll` or `Replace` (both protocol clients and the failover facade); the speech lane
  drops waiting cues on `Mute(true)` and never pumps cues while muted.
- The older `Verbalized::cue` capital icon remains outside this path: `SsipTransportCaps`
  advertises `sound_icons = false` (as voicego and the failover facade already do), so it cannot
  send `SOUND_ICON capital` at the utterance priority ahead of `SPEAK`.
- Evidence: `crates/gorca-speech-ssip/tests/private_sd.rs` (real private speech-dispatcher
  + `sd_espeak-ng`, ALSA `null`: module detection, every short stock icon loaded, `Configure`
  module switch disables/enables cues) and `tests/speech/run_sd_cues.sh`; before/after latency in
  `docs/reports/2026-12-19-rust-engineer-cues-sd-measurements.txt` (STOP -> next speech begin
  1796-1803 ms before, 2.9-3.1 ms after, three runs). Details:
  `docs/reports/2026-12-19-rust-engineer-cues-sd.md`.
- voicego is unchanged and still answers `CueSupport::None` (its `SOUND_ICON` is a `SPEAK` of the
  name); the existing client and default theme are ready for section 6's extension.
