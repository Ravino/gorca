# Review: audio cues through the speech server (ADR-0033)

- Branch `worktree-agent-a65f5ceb205343c40`, commit `08e3e82f` (base `8d2d9d46`).
- Reviewer, round 1, 2026-10-27.
- **Verdict: MERGE AFTER FIXES.** The voicego side is safe: a cue is never spoken there. The
  speech-dispatcher path is not. On a stock Debian host (this one: `sound-icons` 0.1-8, SD 0.12,
  `espeak-ng`) it turns the default `editing.boundary = cue` into a 1.66 s cello that sits in the
  speech queue. That queued cello delays the next utterance, and with a different module it is spoken
  as the words "end of line". Fix S-1 to S-3 before merge, or ship with SD cues off (`None`)
  and follow up.

## Gates (rerun on 08e3e82f, shared review target)

- `cargo fmt --all -- --check`: pass.
- `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test -p gorca-output-api -p gorca-speech -p gorca-speech-ssip -p gorca-speech-voicego -p gorca-daemon -p gorca-testkit`:
  every unit and integration test passes, including all new cue tests and `b1_ic`. The command
  exits 1 only because the `gorca-daemon` doctests fail with `error[E0463]: can't find crate for
  ...` (22 errors). This is the known environmental failure of the shared review target, where
  several same-name rlibs confuse rustdoc. The branch does not touch any doctest. Not rerun in a
  clean target.
- `cargo run -p xtask -- deps`, `strings`, `legacy`: all pass (exit 0).

## Findings, ranked

### S-1 (High): speech-dispatcher cue inherits the priority of the last speech and delays the next utterance

`crates/gorca-speech-ssip/src/lower.rs:139-140`. `SpeechCmd::Cue` lowers to a bare
`SOUND_ICON <name>` with no `SET self PRIORITY`. The message therefore takes whatever priority the
previous `SPEAK` set. Most navigation speech in core uses `Prio::Interrupt` (38 non-test uses in
`gorca-core/src`), which the SSIP client sends as `important`.

Under `important`, speech-dispatcher queues messages in order and never drops one because a newer
message arrives (`refs/speech-dispatcher/src/server/speaking.c:993-998`, `resolve_priorities`).
gorca's interrupt path is `Replace`, which lowers to `STOP self` + `SPEAK` (`lower.rs:131-134`).
`STOP self` stops only the message that is playing (`speaking.c:433-461`, `speaking_stop`); queued
messages stay. Scenario:

1. Press 1 reaches a boundary and the line is re-read (or another utterance is still playing).
   The client sends `SET PRIORITY important`, then `SPEAK X`, then `SOUND_ICON end-of-line`, which
   joins the important queue.
2. Press 2 comes before X ends. `STOP self` stops X, the queued cue starts, and `SPEAK Y` waits
   behind it.
3. `end-of-line` is `violoncello-7.wav`, **1.661 s** long (measured on this host). Y starts up to
   1.66 s late. The epoch rule cannot help, because the cue was already on the wire.

Under `text` the outcome is a race. `stop_priority_except_first(TEXT)` (`speaking.c:941-966`)
drops the queued cue when the next text message arrives, unless the speaking thread has already
dequeued it. This is the same mechanism as the dead capital icon (see capital-indication review).

The ADR's claim that "InStream cues are removed by `CANCEL self` like queued speech" (ADR-0033 2.4)
is true only for `StopAll`. The normal interrupt path never sends `CANCEL`.

**Fix:** lower `Cue` as `SET self PRIORITY notification` + `SOUND_ICON` in the same write. No
restore is needed, because every `Speak` lowering sets its own priority first (`lower.rs:100-103`).
In SD, a `notification` message is discarded if anything is speaking
(`speaking.c:1015-1019`). Any newer text, message or important message empties the notification
queue and stops a playing notification through `output_stop` (`stop_priority`, `speaking.c:861-876`).
That is exactly "a cue never delays speech". The trade-off: with `boundary = cue+say`, the cue is
sent after the word, so it is discarded. Either accept that, or send the cue first for SD. Pin it with a mock-level test of the line sequence, and with one private-SD
run that mutes the audio (a null sink) and counts module events. If that run is not possible
before merge, keep `CueSupport::None` for SD.

### S-2 (High): "stock icons exist" does not prevent spoken words; the output module decides

Owner ruling requested, see section "Owner question".

`crates/gorca-daemon/src/lib.rs:243-249` and `lower.rs:551-553` check only that the files exist
in `/usr/share/sounds/sound-icons`. Whether `SOUND_ICON` plays a file or speaks the name is decided
by the active SD output module:

- plays the file: `espeak`/`espeak-ng` (`modules/espeak.c:347-352` with `uri_callback`
  `:869-879`; it speaks the name if the file is missing), `generic` (`generic.c:421-427`), `piper`
  (`piper.cpp:286-298`; it speaks the name if the file is not found), `ibmtts`, `festival`, `ivona`;
- **speaks the name as text**: `flite.c:198`, `pico.c:458-515` (the type switch is commented out),
  `kali.cpp:130`, `openjtalk.c:128`, `baratinoo.c:450-472` (default arm), `cicero.c:272`
  (forces `SPD_MSGTYPE_TEXT`). Out-of-tree modules (rhvoice, voxin) are unverified.

The daemon sets `SET self OUTPUT_MODULE` itself (`Configure`), so it knows the module. Also,
`EspeakSoundIconFolder` and `GenericSoundIconFolder` are configurable. gorca checks the default
folder, not the configured one.

**Fix:** report `InStream` only when the configured module is on an allowlist (`espeak-ng`,
`espeak-ng-mbrola`, `espeak`, `generic`, `piper`), **and** the files exist. If the module is
unknown or default-resolved, report `None`, or read it with `GET OUTPUT_MODULE` at connect.
Recompute the support on every `Configure`.

### S-3 (Medium): the stock icon mapping is a poor fit (1.66 s cello for a boundary)

`lower.rs:542-547` maps `boundary` to `end-of-line` (1.661 s) and `busy` to `message`
(`cymbaly-1`, 0.308 s). The ADR wants cues under 300 ms. SD icon names are plain file names, so
any shorter stock file works. Candidates measured on this host: `empty-text` (gummy-cat-2, 0.159 s),
`cembalo-10.wav` (0.122 s), `percussion-12.wav` (0.129 s). The `sound-icons` package is
GPL-2+ (`/usr/share/doc/sound-icons/copyright`). gorca only names the files and never ships them,
so it adds no licence obligation. State that in the ADR.

### S-4 (Medium): a cue into a full writer queue evicts queued speech

`crates/gorca-output-api/src/queue.rs:64-82`. The eviction loop runs for **any** incoming
command once `q.len() >= cap`. It drops every queued plain `Speak` and demotes `Replace`s before
the type check at `:88`. An incoming `Cue` therefore evicts up to 4 queued speaks (reported
`Stopped`) and takes their place.

Measured with the probe `docs/reports/2026-10-27-audio-cues-review-probes.patch`:
`admit(q = [Speak 1..4], Cue(Boundary), cap 4)` returns
`Ok([UttId(1), UttId(2), UttId(3), UttId(4)])` and leaves the queue as `[Cue(Boundary)]`.

This contradicts ADR-0033 2.5 ("a cue never evicts speech"). The same pre-existing behaviour
applies to `SetParams`/`Pause`, but a cue is fire-and-forget and much more frequent.

**Fix:** at the top of `admit`, `if matches!(item, Cue) && q.len() >= cap { return Err(Full) }`.
Optionally drop an older queued cue first. Add the probe as a unit test.

### S-5 (Medium): the voicego probe accepts any `2xx`; voicego already answers `299 OK BUT NOT IMPLEMENTED`

`crates/gorca-speech-voicego/src/lib.rs:656-668` (`setting_accepted`: `buf.first() == Some(&b'2')`).
voicego's `cmdSet` already returns `299 OK BUT NOT IMPLEMENTED -- DOES NOTHING` for `HISTORY`
(`refs/voicego/internal/server/session.go`, `cmdSet` `case "HISTORY"`; `internal/ssip/codes.go:93`).
A future voicego that stubs `SOUND_THEME` the same way would pass the probe. gorca would then send
`SOUND_ICON boundary` while the legacy alias is still active (session.go:820-845), and the server
would speak "boundary".

**Fix:** accept only the exact success code the proposal defines. Better: also require
`extension: SOUND_THEME` in `X-CAPABILITIES`, which is voicego's existing capability-discovery
verb (`session.go` `cmdXCapabilities`, `SSIP_VERBS.md:197`).

### S-6 (Low): the voicego client sends `SOUND_ICON` even when it negotiated `None`

`lib.rs:679` encodes `Cue` unconditionally. Today, only the lane's `support == None` check and the
failover drain check (`failover.rs:609-613`) stand between a direct `submit(Cue)` and a spoken
icon name. Defence in depth: `VoicegoClient::submit` (and `SsipClient`) should drop or refuse `Cue`
when their own `cue_support()` is `None`. This costs one branch.

### S-7 (Low): `cue_min_gap` and `CUE_CAPACITY` are gorca-side only; in-stream backends still accumulate

With `InStream`, every cue that passes the 80 ms gap becomes a queued SD message (12 per second
with a held key). With S-1 fixed (`notification`), SD drops them itself. Without that fix they
pile up behind speech. Resolved by S-1.

### S-8 (Low): no install path for the default theme

`tools/install-dev.sh` does not install `packaging/sounds/default`, and nothing else does.
`resolve_sound_theme` therefore finds nothing on the owner's build unless `--sound-theme` points
into the repo. This is harmless today (voicego answers 410), but needed before the voicego
extension lands. A theme also becomes "incomplete", and all cues go off, as soon as ADR-0032 adds
a `CueId` that an older installed theme lacks. Consider a per-file check, which voicego's `407`
already handles.

### S-9 (Info): behaviour flips with failover

With the default `auto` backend, cues are silent on voicego (410) and become audible SD icons
only while voicego is down. This is correct per the rule, but surprising. Log it once at switch,
which the existing failover notice could carry.

## Verified as correct

- **No spoken cue on today's voicego.** `SET self SOUND_THEME <dir>` falls into the default arm of
  `cmdSet` → `410 ERR INVALID PARAM` (`refs/voicego/internal/server/session.go:907-1080`, voicego
  `d049868`). The probe is silent, mutates no session state, and voicego has no per-client error
  budget. `SOUND_ICON` is never sent after a refusal (lane drop plus failover drain drop).
  The mock models exactly this (`speech_server.rs:447-470`).
- The probe runs under the connect deadline (`with_deadline`). A timeout fails the connect, which
  failover handles, so the probe cannot block.
- Failover: `cue_support` is stored before `set_health` in `activated` (`failover.rs:480-485`). A cue
  queued before a switch is dropped at drain if the new client is `None`. Nothing replays cues. The
  test covers voicego(None) → ssip(InStream) → voicego(None).
- Epoch rule, dedupe-with-newer-epoch, mute, the bounded 4-slot cue queue and the 80 ms gap are
  correct and tested. `pump_cues` runs after intents are fed, so on atomic-replace backends the
  speech of the same press goes first. Exception: in `Replacing` state, the `Tick` that sends the
  new speech runs after `pump_cues` (`lane.rs:574-584`). This matters only for
  non-atomic-replace backends, none of which ships today.
- Tracker: `225`/`226`/`4xx` answers to `SOUND_ICON` all pop the `Simple` expectation
  (`track.rs:91-140`). SD 7xx events for icon messages land in the bounded `early` ring (16) and
  are harmless.
- Sounds: `python3 -I tools/gen-cue-sounds.py` reproduces both WAVs byte for byte. They are
  16-bit mono 44.1 kHz, 0.090 s and 0.200 s, CC0 with the script as source, with no third-party
  sample. The theme dir is only read (`is_file`), and only offered to voicego.

## ADR-0033 quality

The ADR is clear and well scoped. Corrections needed:

1. 2.4: "`InStream` cues are removed by `CANCEL self`" is misleading. The interrupt path is `STOP`
   (S-1).
2. 2.2: "only when the stock icons exist" must add the module allowlist (S-2) and the explicit
   priority (S-1).
3. 3: the mapping table needs the durations and the GPL-2+ note for `sound-icons` (S-3).
4. 2.5: "a cue never evicts speech" is false as implemented (S-4).

## voicego proposal: implementable?

Mostly yes: verbs, validation, mixer location and tests are concrete. Gaps to close before
handing it over:

1. Use voicego's extension conventions. Advertise it in `X-CAPABILITIES` (`extension: SOUND_THEME`,
   `sound-icon-mode: overlap|queue`). Consider the `X-` verb namespace that `session.go` reserves
   for extensions instead of new `SET` variables.
2. Reply codes: `208` is already `CodeOKClientNameSet`. Assign dedicated codes from the free
   264–298 range (`codes.go:62`) and say gorca matches them exactly (S-5).
3. "queue mode *may* reply 226": pick one. If queue mode returns `225` with a message id and
   emits 7xx events, say so, because the client tracker treats it differently.
4. The directory owner rule ("connecting uid or root") rejects a theme under a `0700` home when
   voicego runs as a service user (`allowed_peer_uids`). State that the server then answers 4xx and
   gorca stays silent, which is the intended fallback.
5. Overlap gain and `STOP` immunity are specified. Also specify `PAUSE` behaviour.

## Owner question: "speech-dispatcher cues only when the stock icons exist"

**Ruling: the rule is necessary but not sufficient. Keep it, and require all three conditions:**

1. the icon files exist (as now);
2. the active output module is one that plays files (allowlist, S-2);
3. the cue is sent at `notification` priority with short stock icons (S-1, S-3).

If (2) or (3) cannot be ensured, speech-dispatcher gets `CueSupport::None`. A silent cue costs
nothing, but a spoken "end of line" or a 1.66 s delay breaks the latency goal. No user-level
`sound-icons` override needs documenting: the module joins the name to its folder, so the
override is the module's own `*SoundIconFolder` setting. That is user configuration of SD, not
gorca's.

## Probes

- `crates/gorca-output-api/tests/zz_probe_cue.rs` (removed after the run; kept as
  `docs/reports/2026-10-27-audio-cues-review-probes.patch`): `admit` with 4 queued speaks and an incoming `Cue`.
- Source reading only for SD behaviour. No private speech-dispatcher was started, because it
  would play on the live audio device. The S-1 timing is therefore derived from source, not measured.

## Round 2 (f4d135ed): MERGE AFTER ONE FIX

Gates on f4d135ed: fmt, clippy (`-D warnings`) on the touched crates, the lib tests of
gorca-output-api, gorca-speech, gorca-speech-ssip, gorca-speech-voicego, gorca-testkit and
gorca-daemon, and xtask deps/strings/legacy all pass.

Status of each finding:
- **S-4: NOT fixed.** `queue.rs` is unchanged from 08e3e82f. The claim that `admit` already covers
  it is false. Rerunning `docs/reports/2026-10-27-audio-cues-review-probes.patch` on f4d135ed
  still prints `Ok([UttId(1), UttId(2), UttId(3), UttId(4)])` with queue `[Cue(Boundary)]`: an
  incoming cue evicts four queued speaks. The new client-side refusal runs only when
  `cue_support == None`, so a playable cue still reaches `admit`. Fix as proposed: `Cue` with
  `q.len() >= cap` returns `Err(Full)` before the eviction loop. Add the probe as a unit test.
- **S-1: fixed for the right reason.** The cue lowers to `SET self PRIORITY notification` +
  `SOUND_ICON` regardless of the utterance priority (the test uses `Prio::Interrupt`).
- **S-2: fixed.** `GET OUTPUT_MODULE` is sent at connect under the deadline, and its
  `251-<module>` answer matches SD (`parse.c:1041-1043`). The allowlist is espeak-ng,
  espeak-ng-mbrola, espeak and piper; generic is excluded. `Configure` updates the module.
  Residual (low): `SET LANGUAGE` can switch the module server-side through `LanguageDefaultModule`
  (`set.c:244-266`) without gorca knowing. Re-`GET` after a language change, or accept the
  residual.
- **S-3: fixed.** The icons are `percussion-12.wav` (0.129 s) and `cembalo-10.wav` (0.122 s),
  both present on this host.
- **S-5: fixed.** The probe requires `extension: SOUND_THEME` in `X-CAPABILITIES` (one binary
  frame per multi-line reply, as `replyMulti` sends it) and the exact codes 264 and 265. A 299
  stub is tested as `None`. Today's voicego answers 281 without the extension, so nothing more
  is sent.
- **S-6: fixed.** Both clients refuse a `Cue` when their support is `None`. voicego also refuses
  cues that are not in its theme set.
- **S-8: fixed, with one new risk (low).** `tools/install-dev.sh` installs the theme as a
  **symlink**, but the proposal's server rule rejects symlinked directories (`O_NOFOLLOW`). Once
  voicego implements that rule, the dev install answers 4xx and plays no cues (silent, not
  spoken). Copy the files instead of linking.
- S-7 is resolved by S-1. S-9 is unchanged (info only).
