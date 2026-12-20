# voicego change proposal: sound theme and `SOUND_ICON` (cues through the speech server)

Date: 2026-10-27. Author: rust-engineer. For: the voicego owner. Context: gorca ADR-0033.
Nothing here was applied to `refs/voicego`; no second voicego was started. The gorca side is
implemented and waits behind a capability probe (below), so this change lights it up with no gorca
release.

## 1. What voicego does today (verified in `refs/voicego`)

- `SOUND_ICON <name>` is accepted and **aliased to a plain `SPEAK` of the name**:
  `internal/server/session.go:820-845` (`case "CHAR", "KEY", "SOUND_ICON"` -> `enqueueSpeakOpts(name,
  forcePlainText)`), documented in `SSIP_VERBS.md:45` and `:141-143` ("`226`/`407`/`431`/`433`
  sound-icon codes are not used"). The icon name is synthesised and spoken. `MsgSoundIcon` exists in
  `internal/types/types.go:124` but nothing dispatches on it.
- Error codes already defined but unused: `CodeOKSoundIconQueued = 226`, `CodeErrUnknownICON = 407`,
  `CodeErrUnknownICONSet = 433` (`internal/ssip/codes.go:31,108,132`).
- No earcon, sample or file playback anywhere. The binary transport (`BINARY_SSIP.md`,
  `internal/ssip/framing.go`) is SSIP lines in `u32`-length frames, so there is **no separate native
  opcode** to add: a new capability is a new SSIP verb or setting, in both transports at once. (The
  opcode table in `AUDIT.md:85` describes a `binproto.go` that is not in the tree.)
- Unknown `SET` variables are refused with `410 ERR INVALID PARAM` (`session.go` default arm of
  `cmdSet`), which makes a `SET` a safe capability probe.
- Audio path: engine -> `dispatch/sink.go` `sinkCache` -> one opened `pkg/api/sink.Plugin` per output
  module (`plugins/output/{alsa,jack2,null}`), driven by one triple worker at a time. Overlapping a
  cue with speech therefore needs a mixer in front of the sink handle (or a second stream); that is
  the real work of this change.

Consequence for gorca: a cue sent to today's voicego would be **spoken** ("boundary"), so gorca
sends none unless the probe in section 2 succeeds.

## 2. Proposed protocol (SSIP extension, text and binary framing alike)

0. **Advertise:** `X-CAPABILITIES` gains `extension: SOUND_THEME` (and `sound-icon-mode: overlap` /
   `queue` as supported). gorca sends nothing else unless this line is present.
1. `SET self SOUND_THEME <abs-dir>` -> exactly `264 OK SOUND THEME SET` (new code from the free
   264-298 range, `internal/ssip/codes.go:62`), or `4xx` (bad directory, e.g. a `0700` home when voicego
   runs as another user: the owner rule below then refuses it and gorca stays silent, the intended
   fallback). gorca matches `264` exactly: a stub answering `299 OK BUT NOT IMPLEMENTED` or any other
   `2xx` is "not supported". `<abs-dir>` is an absolute path
   without whitespace or control characters. The directory is **gorca's own, read-only to voicego**;
   voicego never writes there and gorca never writes into voicego's directories.
   - Validation (server side, at SET time): the path is absolute; no `..`; it and its files are owned
     by the connecting uid or root and not group/world writable; `stat` it through an `O_NOFOLLOW`
     directory fd (no symlink escape); at most 64 files.
   - Contents: `<name>.wav`, RIFF PCM 16-bit, mono or stereo, any rate; `name` matches
     `[a-z0-9-]{1,32}`; each file at most 2 s and 512 KiB. Everything is decoded once at SET time to
     the sink's format and cached in memory (per session; shared by identical dir+mtime).
     A file that fails validation is skipped and logged, not fatal.
2. `SET self SOUND_ICON_MODE overlap|queue` (default `queue`) -> exactly `265 OK SOUND ICON MODE SET`,
   or `4xx` if the server cannot mix (then gorca treats cues as in-stream).
   - `queue`: the icon is a message in the session's speech queue, played in order, like speech;
     like `overlap` it replies the single line `226` (no message id, no `701`/`702` events).
   - `overlap`: the icon is mixed into the output immediately, over any speech, and is **not**
     affected by `STOP`/`CANCEL`/`PAUSE` of speech (it is at most 2 s; the client drops stale cues
     before sending, it does not cancel playing ones).
3. `SOUND_ICON <name>`: if a theme is set and `<name>` is in it, play it and reply a single line
   `226 OK SOUND ICON PLAYED` (both modes: one line, no message id, no `701/702`
   events for icons). Unknown name: `407 ERR UNKNOWN ICON`. **No theme set: legacy behaviour
   (alias to SPEAK) is unchanged**, so Orca/spd-say users see no difference.

Why a directory instead of "upload the PCM": no large payloads over the control socket, no new frame
type, the files are inspectable, and one `SET` per connection replaces a per-cue transfer. Why not a
voicego-private theme directory: gorca must not write into voicego's trees and voicego's installation
should not need to know gorca's sounds.

## 3. Server behaviour details

- Mixing (overlap): a small fixed-point mixer in front of the opened sink handle: sum with
  saturating add, per-session gain, `-9 dB` default relative to speech. One pre-allocated mix buffer;
  no allocation on the cue path. If the sink is idle, the cue opens the stream like speech does (same
  device/rate handling). If the module is not `StreamConfigurable`, the cue is resampled at SET time
  to the open rate.
- Latency budget: `SOUND_ICON` line read -> first PCM written to the sink within the speech budget
  (gorca needs p99 under 15 ms of its own processing; voicego should add under 5 ms: lookup + copy
  of a cached buffer).
- A cue must not extend an utterance's `702 END`/`703` accounting; `STOP self` during a cue-only
  period replies as today.
- Back-pressure: at most 8 icons mixing at once; beyond that the oldest is dropped (counted).
- Observability: counters `cues_played`, `cues_dropped`, `theme_files`, `theme_rejected`.

## 4. Tests voicego should carry

1. `SET self SOUND_THEME` with a valid temp dir -> `208`; with a relative path, a path with `..`, a
   non-existent dir, a symlinked dir, a world-writable dir, a foreign-owned dir -> `4xx`, and
   `SOUND_ICON x` afterwards is still the legacy alias.
2. An old build does not advertise the extension: gorca sends no `SET` at all, and a stub that answers `299` is not support.
3. `SOUND_ICON boundary` with the theme: reply `226`, the fake sink receives exactly the decoded
   samples once, nothing is spoken (the fake engine sees no `SPEAK`).
4. `overlap`: speech in flight, `SOUND_ICON` -> samples reach the sink mixed while speech chunks keep
   flowing; `STOP self` stops speech but not the cue; `CANCEL self` likewise.
5. `queue`: the icon plays after the running utterance and `STOP self` removes it if not started.
6. Unknown icon -> `407`; oversize/odd WAV skipped; more than 8 concurrent icons -> oldest dropped.
7. Binary framing: the same verbs inside `u32` frames; fuzz the WAV decoder and the path parser.
8. Latency test: `SOUND_ICON` to first sink write under 5 ms with a null engine.

## 5. How gorca consumes it (implemented)

`VoicegoClient::connect` sends `X-CAPABILITIES`; only if it advertises `extension: SOUND_THEME` does
it send `SET self SOUND_THEME <gorca theme dir>`, which must answer exactly `264`; then `SET self
SOUND_ICON_MODE overlap` (`265` = `CueSupport::Overlap`, anything else = `CueSupport::InStream`).
Any other outcome is `CueSupport::None`: gorca never sends `SOUND_ICON` to that server, and the
client refuses a cue itself (also for a cue whose file the theme lacks). Cue names on the wire are `CueId::name()` (`boundary`, `busy`;
file `<name>.wav` in the theme). The default theme is `packaging/sounds/default/` (CC0, generated by
`tools/gen-cue-sounds.py`); the install target is `/usr/share/gorca/sounds/default` or
`~/.local/share/gorca/sounds/default`. A fake with these semantics is
`gorca_testkit::MockSpeechServer::set_sound_theme`.
