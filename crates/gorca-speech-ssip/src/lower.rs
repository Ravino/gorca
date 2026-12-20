// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure SSIP lowering: command lines, dot-stuffed data blocks, handshake, capabilities.

use gorca_model::Prio;
use gorca_output_api::{CueId, SpeechCaps, SpeechCmd, VoiceParams, VoiceRef, raised_pitch};

/// S-3: the writer queue holds 4 commands.
pub const WRITER_QUEUE: usize = 4;
/// Event channel bound (section 8.3).
pub const EVENT_QUEUE: usize = 128;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SsipTransportCaps;

impl SsipTransportCaps {
    /// `atomic_replace = false`, `max_in_flight = 1` (section 8.2). Ids are emulated.
    ///
    /// `sound_icons` is false: the older `Verbalized::cue` path sends `SOUND_ICON capital` at
    /// the utterance priority ahead of `SPEAK`, which speech-dispatcher drops or (with a missing
    /// file) speaks as a word, and `capital` is not in the checked short-icon set. Standalone
    /// cues go through [`SpeechCmd::Cue`] and [`crate::SsipClient::cue_support`].
    pub fn caps() -> SpeechCaps {
        SpeechCaps {
            atomic_replace: false,
            utterance_ids: true,
            max_in_flight: 1,
            index_marks: true,
            audio_progress: false,
            ssml: true,
            sound_icons: false,
        }
    }
}

/// The folder speech-dispatcher's espeak and generic modules play sound icons from, by default
/// (`EspeakSoundIconFolder`, `GenericSoundIconFolder` in their module configuration). It belongs
/// to the `sound-icons` package; gorca only reads it.
pub const SSIP_ICON_DIR: &str = "/usr/share/sounds/sound-icons";

/// The six short stock files of the InStream indentation palette (ADR-0017 CU-2), lowest bucket
/// first. Each is a distinct measured file under 300 ms; the 48 quarter-tone steps are quantised
/// to these six buckets.
const INDENT_ICONS: [&str; 6] = [
    "empty-text",
    "gummy-cat-2.wav",
    "percussion-50.wav",
    "hash",
    "chord-7.wav",
    "cockchafer-gentleman-1.wav",
];

/// The five short stock files of the InStream progress palette (ADR-0017 CU-2), 0 % to 100 % in
/// 10 % buckets (two buckets share one file).
const PROGRESS_ICONS: [&str; 5] = [
    "percussion-10.wav",
    "empty-text",
    "percussion-50.wav",
    "hash",
    "left-round-bracket",
];

/// The speech-dispatcher sound icon that stands for `cue`: a file of [`SSIP_ICON_DIR`] (the
/// `sound-icons` package). speech-dispatcher joins the name to its folder, so gorca cannot hand
/// it a file of its own (its short theme is for voicego); the shortest suitable stock files are
/// used instead: `percussion-12.wav` (0.129 s) for a boundary, `cembalo-10.wav` (0.122 s) for
/// "busy", `cembalo-3.wav` (0.131 s) and `cembalo-11.wav` (0.170 s) for the add-on keys going to
/// the page and coming back (ADR-0032), `percussion-50.wav` (0.215 s) for actions, and
/// `cymbaly-1.wav` (0.307 s; the shortest unused distinct stock file, within the 0.35 s adapter
/// ceiling but 7 ms over the 0.30 s target) for a destructive confirmation, and further distinct
/// short files for mode, error and lock changes. The parameterised tones are quantised to a small
/// palette: 6 buckets for `Indent` and
/// 5 for `ProgressTick`. `None` is `Capital`, which only an overlapping backend may play
/// (ADR-0017 CU-5). The package is GPL-2+; gorca only names its files and ships none of them.
pub fn ssip_icon(cue: CueId) -> Option<&'static str> {
    Some(match cue {
        CueId::Boundary => "percussion-12.wav",
        CueId::Busy => "cembalo-10.wav",
        CueId::AddonKeysOn => "cembalo-3.wav",
        CueId::AddonKeysOff => "cembalo-11.wav",
        CueId::InputPinned => "pisk-up.wav",
        CueId::ModeBrowse => "percussion-10.wav",
        CueId::ModeFocus => "chord-7.wav",
        CueId::Error => "cockchafer-gentleman-1.wav",
        CueId::Actions => "percussion-50.wav",
        CueId::Confirm => "cymbaly-1.wav",
        CueId::LockOn => "gummy-cat-2.wav",
        CueId::LockOff => "percussion-28.wav",
        CueId::Capital => return None,
        CueId::Indent(step) => INDENT_ICONS[usize::from(step.min(47)) * INDENT_ICONS.len() / 48],
        CueId::ProgressTick(bucket) => PROGRESS_ICONS[usize::from(bucket.min(9)) / 2],
    })
}

/// The output modules that play a sound-icon file (espeak: `<audio src=...>`, piper: the file
/// itself, `refs/speech-dispatcher/src/modules/espeak.c:347-352`, `piper.cpp:286-298`). The
/// others speak the icon's name as text (flite, pico, kali, openjtalk, baratinoo, cicero) or are
/// unverified (the `*-generic` modules run a configurable play command; rhvoice, voxin are
/// out of tree), so they get no cues.
pub fn module_plays_icons(module: &str) -> bool {
    matches!(
        module.trim().to_ascii_lowercase().as_str(),
        "espeak-ng" | "espeak-ng-mbrola" | "espeak" | "piper"
    )
}

/// Whether every unique icon file the cue table names is in `dir`. A module that cannot load the
/// file speaks the icon name as text, so cues are only enabled when the files are there.
pub fn icons_installed(dir: &std::path::Path) -> bool {
    let mut files = std::collections::HashSet::new();
    for cue in CueId::kinds() {
        if let Some(icon) = ssip_icon(cue) {
            files.insert(icon);
        }
    }
    files.into_iter().all(|f| dir.join(f).is_file())
}

/// One item for the socket writer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SsipOut {
    /// A command line, CRLF-terminated.
    Line(String),
    /// The body after `SPEAK`: dot-stuffed and ended by `.` on its own line.
    Data(String),
}

/// A value that can be put after `SET self <PARAM>` on one line: non-empty and no control
/// characters (a newline would start another SSIP command).
pub(crate) fn parameter_ok(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_control)
}

fn priority_name(p: Prio) -> &'static str {
    match p {
        Prio::Interrupt => "important",
        Prio::Message => "message",
        Prio::Text => "text",
        Prio::Progress => "progress",
        Prio::Notification => "notification",
    }
}

/// Dot-stuff and terminate the body (RFC 821 style, as SSIP does). Newlines are normalised
/// to CRLF; lone CR are dropped.
pub fn data_block(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}

/// Lower a command to SSIP items, to be written back to back (pipelined, no waiting for acks).
///
/// `prio` is the priority class of the utterance; `SpeechCmd::Speak` does not carry it, so the
/// caller passes the one it recorded for the id.
///
/// `base_pitch` is the pitch last set on the connection (wire scale): a text with a
/// `pitch_delta` is spoken with `SET self PITCH base+delta` before `SPEAK` and the base pitch is
/// set again right after the body (the server captures the settings at `SPEAK`, so the change
/// affects this message only).
pub fn lower(cmd: &SpeechCmd, prio: Prio, base_pitch: i8) -> Vec<SsipOut> {
    match cmd {
        SpeechCmd::Speak {
            text, voice, marks, ..
        } => {
            let mut out = Vec::with_capacity(5);
            out.push(SsipOut::Line(format!(
                "SET self PRIORITY {}\r\n",
                priority_name(prio)
            )));
            if let Some(lang) = text.lang.as_deref().filter(|l| parameter_ok(l)) {
                out.push(SsipOut::Line(format!("SET self LANGUAGE {lang}\r\n")));
            }
            if let VoiceRef::Named(name) = voice
                && parameter_ok(name)
            {
                out.push(SsipOut::Line(format!(
                    "SET self SYNTHESIS_VOICE {name}\r\n"
                )));
            }
            if *marks {
                out.push(SsipOut::Line("SET self SSML_MODE on\r\n".to_owned()));
            }
            // The cue is its own queued message ahead of the text: `225` for it is answered by a
            // `Simple` expectation and its events carry an id nobody tracks.
            if let Some(cue) = text.cue {
                out.push(SsipOut::Line(format!("SOUND_ICON {}\r\n", cue.icon_name())));
            }
            let raised = raised_pitch(base_pitch, text.pitch_delta);
            if let Some(p) = raised {
                out.push(SsipOut::Line(format!("SET self PITCH {p}\r\n")));
            }
            out.push(SsipOut::Line("SPEAK\r\n".to_owned()));
            out.push(SsipOut::Data(data_block(&text.text)));
            if raised.is_some() {
                out.push(SsipOut::Line(format!("SET self PITCH {base_pitch}\r\n")));
            }
            out
        }
        SpeechCmd::Replace { then, .. } => {
            let mut out = vec![SsipOut::Line("STOP self\r\n".to_owned())];
            out.extend(lower(then, prio, base_pitch));
            out
        }
        SpeechCmd::Stop { .. } => vec![SsipOut::Line("STOP self\r\n".to_owned())],
        // CANCEL also discards what the server queued; STOP ends only the current message.
        SpeechCmd::StopAll => vec![SsipOut::Line("CANCEL self\r\n".to_owned())],
        SpeechCmd::Pause => vec![SsipOut::Line("PAUSE self\r\n".to_owned())],
        SpeechCmd::Resume => vec![SsipOut::Line("RESUME self\r\n".to_owned())],
        // `notification` priority, always: speech-dispatcher discards a notification while
        // anything is speaking and drops a queued one when any other message arrives, so a cue
        // can never delay or outlive the speech after it (a cue at `important` would queue
        // behind `STOP self` and play 1.6 s of cello before the next utterance). Every
        // `Speak` sets its own priority first, so nothing needs restoring. Each line is answered
        // by a `Simple` expectation.
        SpeechCmd::Cue(cue) => match ssip_icon(*cue) {
            Some(icon) => vec![
                SsipOut::Line(format!(
                    "SET self PRIORITY {}\r\n",
                    priority_name(Prio::Notification)
                )),
                SsipOut::Line(format!("SOUND_ICON {icon}\r\n")),
            ],
            // `Capital` needs an overlapping backend and the lane drops it on InStream; a
            // direct call must not put a file the table does not advertise on the wire.
            None => Vec::new(),
        },
        SpeechCmd::SetParams(VoiceParams {
            rate,
            pitch,
            volume,
        }) => vec![
            SsipOut::Line(format!("SET self RATE {rate}\r\n")),
            SsipOut::Line(format!("SET self PITCH {pitch}\r\n")),
            SsipOut::Line(format!("SET self VOLUME {volume}\r\n")),
        ],
        SpeechCmd::Configure(setup) => setup
            .ssip_lines()
            .into_iter()
            .map(|l| SsipOut::Line(format!("{l}\r\n")))
            .collect(),
    }
}

/// Handshake lines sent once after connecting (`docs/platform/ssip-speech-dispatcher.md`).
pub fn handshake(client_name: &str) -> Vec<SsipOut> {
    vec![
        SsipOut::Line(format!("SET self CLIENT_NAME {client_name}\r\n")),
        SsipOut::Line("SET self NOTIFICATION all on\r\n".to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::UttId;
    use gorca_output_api::{Cue, Verbalized, VoiceSetup};
    use std::sync::Arc;

    fn speak(text: &str) -> SpeechCmd {
        SpeechCmd::Speak {
            id: UttId(1),
            text: Verbalized {
                text: Arc::from(text),
                lang: None,
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Default,
            marks: false,
        }
    }

    fn lines(out: &[SsipOut]) -> Vec<&str> {
        out.iter()
            .map(|o| match o {
                SsipOut::Line(s) | SsipOut::Data(s) => s.as_str(),
            })
            .collect()
    }

    #[test]
    fn speak_sets_priority_then_speaks_and_sends_the_body() {
        let out = lower(&speak("hello"), Prio::Text, 0);
        assert_eq!(
            lines(&out),
            ["SET self PRIORITY text\r\n", "SPEAK\r\n", "hello\r\n.\r\n"]
        );
    }

    #[test]
    fn a_speak_can_override_language_and_voice_for_that_message() {
        let cmd = SpeechCmd::Speak {
            id: UttId(9),
            text: Verbalized {
                text: Arc::from("hello"),
                lang: Some(Arc::from("en")),
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Named(Arc::from("en-us")),
            marks: false,
        };
        assert_eq!(
            lines(&lower(&cmd, Prio::Text, 0)),
            [
                "SET self PRIORITY text\r\n",
                "SET self LANGUAGE en\r\n",
                "SET self SYNTHESIS_VOICE en-us\r\n",
                "SPEAK\r\n",
                "hello\r\n.\r\n"
            ]
        );
        // A value with a control character could start another SSIP command and is not sent.
        let bad = SpeechCmd::Speak {
            id: UttId(10),
            text: Verbalized {
                text: Arc::from("x"),
                lang: Some(Arc::from("en\nSTOP")),
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Named(Arc::from("bad\r")),
            marks: false,
        };
        assert_eq!(
            lines(&lower(&bad, Prio::Text, 0)),
            ["SET self PRIORITY text\r\n", "SPEAK\r\n", "x\r\n.\r\n"]
        );
    }

    #[test]
    fn a_capital_is_spoken_with_a_raised_pitch_and_the_base_restored_after_the_body() {
        let cmd = SpeechCmd::Speak {
            id: UttId(3),
            text: Verbalized {
                text: Arc::from("A"),
                lang: None,
                pitch_delta: 30,
                cue: None,
            },
            voice: VoiceRef::Default,
            marks: false,
        };
        let out = lower(&cmd, Prio::Interrupt, 10);
        assert_eq!(
            lines(&out),
            [
                "SET self PRIORITY important\r\n",
                "SET self PITCH 40\r\n",
                "SPEAK\r\n",
                "A\r\n.\r\n",
                "SET self PITCH 10\r\n"
            ]
        );
        assert_eq!(raised_pitch(0, 0), None);
    }

    fn capital(delta: i8, cue: Option<Cue>) -> SpeechCmd {
        SpeechCmd::Speak {
            id: UttId(4),
            text: Verbalized {
                text: Arc::from("B"),
                lang: None,
                pitch_delta: delta,
                cue,
            },
            voice: VoiceRef::Default,
            marks: false,
        }
    }

    #[test]
    fn a_capital_at_the_top_of_the_pitch_range_goes_below_the_base() {
        // The user's configured pitch 100 is wire 100: a clamped raise would be no change.
        let out = lower(&capital(30, None), Prio::Text, 100);
        assert_eq!(
            lines(&out),
            [
                "SET self PRIORITY text\r\n",
                "SET self PITCH 70\r\n",
                "SPEAK\r\n",
                "B\r\n.\r\n",
                "SET self PITCH 100\r\n"
            ]
        );
    }

    #[test]
    fn a_standalone_cue_is_a_notification_with_a_short_stock_icon() {
        for c in CueId::kinds() {
            let out = lower(&SpeechCmd::Cue(c), Prio::Interrupt, 0);
            if let Some(icon) = ssip_icon(c) {
                let want = format!("SOUND_ICON {icon}\r\n");
                assert_eq!(
                    lines(&out),
                    ["SET self PRIORITY notification\r\n", want.as_str()],
                    "{c:?}"
                );
            } else {
                assert_eq!(c, CueId::Capital);
                assert!(out.is_empty(), "{c:?}");
            }
        }
        assert_eq!(ssip_icon(CueId::Boundary), Some("percussion-12.wav"));
    }

    #[test]
    fn every_discrete_cue_has_its_own_icon_file_name() {
        let mut names: Vec<_> = CueId::ALL.iter().filter_map(|c| ssip_icon(*c)).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        assert_eq!(
            count,
            CueId::ALL.len() - 1,
            "every discrete cue but Capital"
        );
    }

    /// Measured stock icons (ADR-0017 section 1, 2026-12-19): file name and duration in
    /// milliseconds. Every mapped icon must be listed; the 300 ms target has no unused distinct
    /// short enough file for `Confirm`, so `cymbaly-1.wav` (307 ms) is the documented exception
    /// held to the 350 ms ceiling.
    const MEASURED_SHORT_ICONS: &[(&str, u32)] = &[
        ("capital", 35),
        ("percussion-10.wav", 35),
        ("cembalo-10.wav", 122),
        ("percussion-12.wav", 129),
        ("cembalo-3.wav", 131),
        ("empty-text", 159),
        ("gummy-cat-2.wav", 159),
        ("cembalo-11.wav", 170),
        ("percussion-50.wav", 215),
        ("chord-7.wav", 231),
        ("pisk-up.wav", 256),
        ("left-round-bracket", 256),
        ("percussion-28.wav", 259),
        ("hash", 259),
        ("cockchafer-gentleman-1.wav", 277),
        // 7 ms over the 300 ms guide: the only unused distinct stock file left (message is a
        // symlink to it; all shorter files are already taken by the other discrete cues).
        ("cymbaly-1.wav", 307),
    ];

    #[test]
    fn every_mapped_icon_is_measured_short_and_the_palettes_are_distinct() {
        let mut used = std::collections::HashSet::new();
        for c in CueId::kinds() {
            let Some(icon) = ssip_icon(c) else {
                continue;
            };
            let Some(&(_, ms)) = MEASURED_SHORT_ICONS.iter().find(|(f, _)| *f == icon) else {
                panic!("{c:?} maps to unmeasured {icon}");
            };
            assert!(ms < 350, "{icon} {ms} ms");
            used.insert(icon);
        }
        assert!(
            used.len() >= 14,
            "the palettes use the measured short files"
        );
        // Discrete cues must be audibly distinct: no two may resolve to the same stock audio
        // file (several names in sound-icons are symlink aliases, e.g. left-round-bracket ->
        // pisk-up.wav; the palettes may reuse a tone, the discrete cues do not).
        let dir = std::path::Path::new(SSIP_ICON_DIR);
        if dir.is_dir() {
            let mut audio = std::collections::HashMap::new();
            for c in CueId::kinds() {
                if matches!(
                    c,
                    CueId::Indent(_) | CueId::ProgressTick(_) | CueId::Capital
                ) {
                    continue;
                }
                let Some(icon) = ssip_icon(c) else { continue };
                let real = std::fs::canonicalize(dir.join(icon)).unwrap_or_else(|_| dir.join(icon));
                if let Some(prev) = audio.insert(real, c) {
                    panic!("{c:?} and {prev:?} share audio for {icon}");
                }
            }
        }
        let mut indent: Vec<_> = (0..=47u8)
            .map(|s| ssip_icon(CueId::Indent(s)).expect("indent icon"))
            .collect();
        let all = indent.len();
        indent.sort_unstable();
        indent.dedup();
        assert_eq!(indent.len(), 6, "six indent buckets");
        assert_eq!(all, 48);
        let mut progress: Vec<_> = (0..=9u8)
            .map(|p| ssip_icon(CueId::ProgressTick(p)).expect("progress icon"))
            .collect();
        let all = progress.len();
        progress.sort_unstable();
        progress.dedup();
        assert_eq!(progress.len(), 5, "five progress buckets");
        assert_eq!(all, 10);
    }

    #[test]
    fn tone_quantisation_is_monotonic_and_in_range() {
        let mut last = 0usize;
        for step in 0..=47u8 {
            let b = usize::from(step) * 6 / 48;
            assert!(b >= last && b < 6, "step {step} bucket {b}");
            last = b;
        }
        assert_eq!(ssip_icon(CueId::Indent(47)), ssip_icon(CueId::Indent(40)));
        assert_eq!(
            ssip_icon(CueId::ProgressTick(0)),
            ssip_icon(CueId::ProgressTick(1))
        );
        assert_ne!(
            ssip_icon(CueId::ProgressTick(0)),
            ssip_icon(CueId::ProgressTick(9))
        );
        // Out-of-range values clamp instead of panicking.
        assert_eq!(ssip_icon(CueId::Indent(255)), ssip_icon(CueId::Indent(47)));
        assert_eq!(
            ssip_icon(CueId::ProgressTick(255)),
            ssip_icon(CueId::ProgressTick(9))
        );
    }

    #[test]
    fn only_modules_that_play_the_file_get_cues() {
        for m in [
            "espeak-ng",
            "ESPEAK-NG",
            "espeak-ng-mbrola",
            "espeak",
            "piper",
        ] {
            assert!(module_plays_icons(m), "{m}");
        }
        for m in [
            "flite",
            "pico",
            "rhvoice",
            "voxin",
            "baratinoo",
            "espeak-ng-generic",
            "",
        ] {
            assert!(!module_plays_icons(m), "{m}");
        }
    }

    #[test]
    fn icons_are_installed_only_when_every_file_is_there() {
        let d = std::env::temp_dir().join(format!("gs-icons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(!icons_installed(&d));
        let mut files: Vec<_> = CueId::kinds()
            .filter_map(ssip_icon)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        files.sort_unstable();
        let last = files.pop().expect("icons");
        for f in files {
            std::fs::write(d.join(f), b"x").unwrap();
            assert!(!icons_installed(&d), "after {f}");
        }
        std::fs::write(d.join(last), b"x").unwrap();
        assert!(icons_installed(&d));
        assert!(!icons_installed(&d.join("missing")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cue_is_a_sound_icon_ahead_of_the_text() {
        let out = lower(&capital(0, Some(Cue::Capital)), Prio::Text, 0);
        assert_eq!(
            lines(&out),
            [
                "SET self PRIORITY text\r\n",
                "SOUND_ICON capital\r\n",
                "SPEAK\r\n",
                "B\r\n.\r\n"
            ]
        );
        // With a pitch change too: the icon, then the raised text, then the base again.
        let out = lower(&capital(30, Some(Cue::Capital)), Prio::Text, 0);
        assert_eq!(
            lines(&out),
            [
                "SET self PRIORITY text\r\n",
                "SOUND_ICON capital\r\n",
                "SET self PITCH 30\r\n",
                "SPEAK\r\n",
                "B\r\n.\r\n",
                "SET self PITCH 0\r\n"
            ]
        );
    }

    #[test]
    fn a_replacing_capital_restores_the_base_pitch_as_its_last_line() {
        // The raise and the restore are one lowered unit: whatever the server does with the
        // STOP, the pitch cannot stay raised.
        let cmd = SpeechCmd::Replace {
            stop: UttId(1),
            then: Box::new(capital(30, None)),
        };
        let out = lower(&cmd, Prio::Interrupt, 20);
        let l = lines(&out);
        assert_eq!(l.first(), Some(&"STOP self\r\n"));
        assert_eq!(l.last(), Some(&"SET self PITCH 20\r\n"));
        assert!(l.contains(&"SET self PITCH 50\r\n"));
    }

    #[test]
    fn replace_is_stop_plus_speak_pipelined() {
        let cmd = SpeechCmd::Replace {
            stop: UttId(1),
            then: Box::new(speak("new")),
        };
        let out = lower(&cmd, Prio::Interrupt, 0);
        assert_eq!(
            lines(&out),
            [
                "STOP self\r\n",
                "SET self PRIORITY important\r\n",
                "SPEAK\r\n",
                "new\r\n.\r\n"
            ]
        );
    }

    #[test]
    fn named_voice_and_marks_are_selected_before_speak() {
        let cmd = SpeechCmd::Speak {
            id: UttId(2),
            text: Verbalized {
                text: Arc::from("x"),
                lang: None,
                pitch_delta: 0,
                cue: None,
            },
            voice: VoiceRef::Named(Arc::from("male1")),
            marks: true,
        };
        let out = lower(&cmd, Prio::Message, 0);
        let l = lines(&out);
        assert!(l.contains(&"SET self SYNTHESIS_VOICE male1\r\n"));
        assert!(l.contains(&"SET self SSML_MODE on\r\n"));
        assert_eq!(l[l.len() - 2], "SPEAK\r\n");
    }

    #[test]
    fn control_commands() {
        assert_eq!(
            lines(&lower(&SpeechCmd::Stop { id: UttId(1) }, Prio::Text, 0)),
            ["STOP self\r\n"]
        );
        assert_eq!(
            lines(&lower(&SpeechCmd::StopAll, Prio::Text, 0)),
            ["CANCEL self\r\n"]
        );
        assert_eq!(
            lines(&lower(&SpeechCmd::Pause, Prio::Text, 0)),
            ["PAUSE self\r\n"]
        );
        assert_eq!(
            lines(&lower(&SpeechCmd::Resume, Prio::Text, 0)),
            ["RESUME self\r\n"]
        );
        let p = SpeechCmd::SetParams(VoiceParams {
            rate: -10,
            pitch: 0,
            volume: 50,
        });
        assert_eq!(
            lines(&lower(&p, Prio::Text, 0)),
            [
                "SET self RATE -10\r\n",
                "SET self PITCH 0\r\n",
                "SET self VOLUME 50\r\n"
            ]
        );
    }

    #[test]
    fn configure_sets_module_then_language_then_voice_and_skips_empty() {
        let full = SpeechCmd::Configure(VoiceSetup {
            language: Arc::from("ru"),
            output_module: Arc::from("espeak-ng"),
            voice: Arc::from("ru"),
            ..VoiceSetup::default()
        });
        assert_eq!(
            lines(&lower(&full, Prio::Text, 0)),
            [
                "SET self OUTPUT_MODULE espeak-ng\r\n",
                "SET self LANGUAGE ru\r\n",
                "SET self SYNTHESIS_VOICE ru\r\n",
                "SET self PUNCTUATION none\r\n"
            ]
        );
        let lang = SpeechCmd::Configure(VoiceSetup {
            language: Arc::from("ru"),
            ..VoiceSetup::default()
        });
        assert_eq!(
            lines(&lower(&lang, Prio::Text, 0)),
            ["SET self LANGUAGE ru\r\n", "SET self PUNCTUATION none\r\n"]
        );
        // gorca verbalises symbols itself: the server never reads punctuation, whatever is set.
        assert_eq!(
            lines(&lower(
                &SpeechCmd::Configure(VoiceSetup::default()),
                Prio::Text,
                0
            )),
            ["SET self PUNCTUATION none\r\n"]
        );
    }

    #[test]
    fn body_is_dot_stuffed_and_cannot_end_the_message_early() {
        assert_eq!(data_block(".\nline\r\n.x"), "..\r\nline\r\n..x\r\n.\r\n");
        assert_eq!(data_block(""), "\r\n.\r\n");
    }

    #[test]
    fn priorities_map_to_ssip_names() {
        let names: Vec<_> = [
            Prio::Interrupt,
            Prio::Message,
            Prio::Text,
            Prio::Progress,
            Prio::Notification,
        ]
        .into_iter()
        .map(priority_name)
        .collect();
        assert_eq!(
            names,
            ["important", "message", "text", "progress", "notification"]
        );
    }

    #[test]
    fn caps_match_the_adr() {
        let caps = SsipTransportCaps::caps();
        assert!(!caps.atomic_replace);
        assert_eq!(caps.max_in_flight, 1);
        assert!(caps.utterance_ids);
        assert!(
            !caps.sound_icons,
            "the old capital icon path is off on SSIP"
        );
    }

    #[test]
    fn handshake_enables_notifications() {
        let h = handshake("gorca:gorca:main");
        assert_eq!(lines(&h)[1], "SET self NOTIFICATION all on\r\n");
    }
}
