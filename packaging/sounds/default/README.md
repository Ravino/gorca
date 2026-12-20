# gorca default cue theme

One `<cue>.wav` per cue name (`CueId::name()` in `crates/gorca-output-api/src/cue.rs`, 71 files):

| file(s) | cue | sound |
|---|---|---|
| `boundary.wav` | `Boundary` | 90 ms low thunk: the caret met the start or end of a line or field |
| `busy.wav` | `Busy` | two 45 ms high ticks: a search is taking long |
| `addon-keys-on.wav` | `AddonKeysOn` | 125 ms two-note step up: an add-on released its keys, the page has the arrows |
| `addon-keys-off.wav` | `AddonKeysOff` | 125 ms two-note step down: the reader has its keys again |
| `input-pinned.wav` | `InputPinned` | 185 ms three-note rise: entering a pinned site or application |
| `mode-browse.wav` | `ModeBrowse` | 140 ms two-note step down: entered browse mode |
| `mode-focus.wav` | `ModeFocus` | 140 ms two-note step up: entered focus mode |
| `error.wav` | `Error` | 204 ms two low rough pulses: an error notice |
| `actions.wav` | `Actions` | 95 ms soft bell: "has actions" hint earcon (`actions_hint = "cue"`) |
| `confirm.wav` | `Confirm` | 145 ms low falling pair: destructive warning earcon (`destructive_warning = "cue"`) |
| `lock-on.wav` | `LockOn` | 88 ms two-note rise: a lock key turned on |
| `lock-off.wav` | `LockOff` | 88 ms two-note fall: a lock key turned off |
| `capital.wav` | `Capital` | 35 ms soft blip: a capital letter spoken alone (overlapping backends only) |
| `indent-00.wav` … `indent-47.wav` | `Indent(0..=47)` | 40 ms tone, 220 Hz × 2^(step/24) (quarter-tone steps) |
| `progress-0.wav` … `progress-9.wav` | `ProgressTick(0..=9)` | 10 ms tick around 98 + percent × 5.4 Hz (10 % buckets) |

Format: RIFF/WAVE, PCM 16-bit, mono, 44100 Hz, each under 300 ms.

Licence: **CC0-1.0**. The sounds are synthesised by `tools/gen-cue-sounds.py` (standard library
only, deterministic); no third-party sample is used. Regenerate with
`python3 tools/gen-cue-sounds.py packaging/sounds/default`.

Install: `make install-sounds` puts the files in `/usr/share/gorca/sounds/default/` (packagers use
`DESTDIR`/`PREFIX`); `tools/install-dev.sh --system` copies them to
`/usr/share/gorca/sounds/default/` (`--sound-dir` overrides, mode 0644), and
`tools/install-dev.sh` copies them to `~/.local/share/gorca/sounds/default` (copied, not
linked: the speech server refuses a symlinked theme directory), so a developer build finds the
theme without root; rerun it after changing the theme. `--sound-theme=DIR` and
`GORCA_SOUND_THEME` override. gorca offers the directory to the speech server read-only (ADR-0033);
it never copies files into the server's own directories. A theme that lacks a cue plays the cues it
has. Speech-dispatcher uses its own stock `sound-icons` palette instead (ADR-0017 section 2.9):
six buckets for indentation and five for progress, all measured under 300 ms.
