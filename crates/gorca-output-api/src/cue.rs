// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio cues: short non-speech signals (ADR-0017 section 2.9, ADR-0033).
//!
//! A [`CueSink`] sits beside the speech client. Nothing renders sound yet: [`NullCueSink`] is the
//! placeholder that counts what was asked and plays nothing, so the Reader can already say "this
//! is a boundary" through the final seam and the sound theme (milestone M13) only has to replace
//! the sink.

use std::sync::atomic::{AtomicU64, Ordering};

/// A cue the Reader can ask for: discrete signals and the two parameterised tone families.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CueId {
    /// A movement key could not move the caret: the start or end of a line or field.
    Boundary,
    /// A search is taking long (the clickable key reading ahead on a long page): "still working",
    /// no words.
    Busy,
    /// A page's own keys are now with the page (an add-on released them, ADR-0032): the arrows
    /// and the like reach the application until the cue below says the reader has them again.
    AddonKeysOn,
    /// The reader has its keys again.
    AddonKeysOff,
    /// A site or application entered pinned focus mode (ADR-0032 UP-8).
    InputPinned,
    /// Browse mode was entered.
    ModeBrowse,
    /// Focus mode was entered.
    ModeFocus,
    /// An error notice (unavailable command, application not responding, failed search).
    Error,
    /// The node has available virtual actions (`report.actions_hint = "cue"`, ADR-0028 §2.2.1):
    /// the actions earcon, no words.
    Actions,
    /// A destructive virtual action asks for its second press (`report.destructive_warning =
    /// "cue"`, ADR-0028 VS-8): the core `confirm` earcon only, no words.
    Confirm,
    /// A lock key (Caps Lock, Num Lock, Scroll Lock) was turned on.
    LockOn,
    /// A lock key was turned off.
    LockOff,
    /// A capital letter was spoken alone (`speech.caps` includes `sound`). Only an overlapping
    /// speech backend can play it; the lane drops it everywhere else.
    Capital,
    /// An indentation tone, one quarter-tone step from 0 to 47 (ADR-0017 CU-6).
    Indent(u8),
    /// A progress tone, a 10 % bucket from 0 to 9 (ADR-0017 CU-7).
    ProgressTick(u8),
}

/// The theme names of `Indent(0..=47)`.
const INDENT_NAMES: [&str; 48] = [
    "indent-00",
    "indent-01",
    "indent-02",
    "indent-03",
    "indent-04",
    "indent-05",
    "indent-06",
    "indent-07",
    "indent-08",
    "indent-09",
    "indent-10",
    "indent-11",
    "indent-12",
    "indent-13",
    "indent-14",
    "indent-15",
    "indent-16",
    "indent-17",
    "indent-18",
    "indent-19",
    "indent-20",
    "indent-21",
    "indent-22",
    "indent-23",
    "indent-24",
    "indent-25",
    "indent-26",
    "indent-27",
    "indent-28",
    "indent-29",
    "indent-30",
    "indent-31",
    "indent-32",
    "indent-33",
    "indent-34",
    "indent-35",
    "indent-36",
    "indent-37",
    "indent-38",
    "indent-39",
    "indent-40",
    "indent-41",
    "indent-42",
    "indent-43",
    "indent-44",
    "indent-45",
    "indent-46",
    "indent-47",
];

/// The theme names of `ProgressTick(0..=9)`.
const PROGRESS_NAMES: [&str; 10] = [
    "progress-0",
    "progress-1",
    "progress-2",
    "progress-3",
    "progress-4",
    "progress-5",
    "progress-6",
    "progress-7",
    "progress-8",
    "progress-9",
];

impl CueId {
    /// Every discrete cue (the parameterised `Indent` and `ProgressTick` families are enumerated
    /// by [`CueId::kinds`]).
    pub const ALL: [CueId; 13] = [
        CueId::Boundary,
        CueId::Busy,
        CueId::AddonKeysOn,
        CueId::AddonKeysOff,
        CueId::InputPinned,
        CueId::ModeBrowse,
        CueId::ModeFocus,
        CueId::Error,
        CueId::Actions,
        CueId::Confirm,
        CueId::LockOn,
        CueId::LockOff,
        CueId::Capital,
    ];

    /// Every cue value, discrete ones first, then the 48 indent tones and the 10 progress tones.
    pub fn kinds() -> impl Iterator<Item = CueId> {
        CueId::ALL
            .into_iter()
            .chain((0..=47u8).map(CueId::Indent))
            .chain((0..=9u8).map(CueId::ProgressTick))
    }

    /// The name of the cue in a theme directory. Out-of-range parameter values clamp to the last
    /// bucket, so a hostile or corrupted value still names a real file.
    pub fn name(self) -> &'static str {
        match self {
            CueId::Boundary => "boundary",
            CueId::Busy => "busy",
            CueId::AddonKeysOn => "addon-keys-on",
            CueId::AddonKeysOff => "addon-keys-off",
            CueId::InputPinned => "input-pinned",
            CueId::ModeBrowse => "mode-browse",
            CueId::ModeFocus => "mode-focus",
            CueId::Error => "error",
            CueId::Actions => "actions",
            CueId::Confirm => "confirm",
            CueId::LockOn => "lock-on",
            CueId::LockOff => "lock-off",
            CueId::Capital => "capital",
            CueId::Indent(step) => INDENT_NAMES[usize::from(step.min(47))],
            CueId::ProgressTick(bucket) => PROGRESS_NAMES[usize::from(bucket.min(9))],
        }
    }

    /// Every theme file name, one per cue in [`CueId::kinds`].
    pub fn theme_names() -> impl Iterator<Item = &'static str> {
        CueId::kinds().map(CueId::name)
    }

    /// Whether this cue can only be played over speech (never in the speech stream): the
    /// capital earcon (ADR-0017 CU-5).
    pub fn requires_overlap(self) -> bool {
        matches!(self, CueId::Capital)
    }
}

/// How the active speech server can play a cue (negotiated per connection, see ADR-0033).
///
/// The cue path never plays audio itself: a cue is a [`crate::SpeechCmd::Cue`] to the speech
/// server, which owns the audio device. What the server offers decides what the user hears.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum CueSupport {
    /// The server plays no cue (voicego before the sound-theme extension: it would speak the
    /// icon name). Cues are dropped before the wire.
    #[default]
    None,
    /// The cue is a message in the speech stream (speech-dispatcher `SOUND_ICON`): it plays
    /// after what is being spoken, not over it.
    InStream,
    /// The cue is mixed in at once, over speech, and a stop of speech does not cut it.
    Overlap,
}

impl CueSupport {
    /// For an atomic cell.
    pub fn to_u8(self) -> u8 {
        match self {
            CueSupport::None => 0,
            CueSupport::InStream => 1,
            CueSupport::Overlap => 2,
        }
    }

    /// Inverse of [`to_u8`](Self::to_u8); an unknown value is `None` (no sound).
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => CueSupport::InStream,
            2 => CueSupport::Overlap,
            _ => CueSupport::None,
        }
    }

    /// The sink capabilities this support gives.
    pub fn caps(self) -> CueCaps {
        match self {
            CueSupport::None => CueCaps::default(),
            CueSupport::InStream => CueCaps {
                overlaps_speech: false,
                audible: true,
            },
            CueSupport::Overlap => CueCaps {
                overlaps_speech: true,
                audible: true,
            },
        }
    }
}

/// What a sink can do.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CueCaps {
    /// Cues play while speech is going on (a sidecar), rather than in the speech stream.
    pub overlaps_speech: bool,
    /// The sink renders sound at all. False for the placeholder.
    pub audible: bool,
}

/// Why a cue was not played.
#[derive(Copy, Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CueError {
    #[error("the cue queue is full")]
    Full,
    #[error("the cue sink is gone")]
    Disconnected,
}

/// Where cues go. `play` never blocks.
pub trait CueSink: Send + Sync + 'static {
    fn caps(&self) -> CueCaps;

    /// Ask for `cue` to be played soon. Never blocks; a full queue or a dead sink is an error the
    /// caller may ignore (a missed cue is not worth a stall).
    fn play(&self, cue: CueId) -> Result<(), CueError>;
}

/// The placeholder sink: plays nothing, counts requests.
#[derive(Debug, Default)]
pub struct NullCueSink {
    requested: AtomicU64,
}

impl NullCueSink {
    /// Cues asked for so far.
    pub fn requested(&self) -> u64 {
        self.requested.load(Ordering::Relaxed)
    }
}

impl CueSink for NullCueSink {
    fn caps(&self) -> CueCaps {
        CueCaps::default()
    }

    fn play(&self, _cue: CueId) -> Result<(), CueError> {
        self.requested.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_null_sink_counts_and_is_silent() {
        let s = NullCueSink::default();
        assert!(!s.caps().audible);
        for c in CueId::kinds() {
            assert_eq!(s.play(c), Ok(()));
        }
        assert_eq!(s.requested(), CueId::kinds().count() as u64);
    }

    #[test]
    fn support_maps_to_caps_and_round_trips() {
        for s in [CueSupport::None, CueSupport::InStream, CueSupport::Overlap] {
            assert_eq!(CueSupport::from_u8(s.to_u8()), s);
        }
        assert_eq!(CueSupport::from_u8(200), CueSupport::None);
        assert!(!CueSupport::None.caps().audible);
        assert!(CueSupport::InStream.caps().audible);
        assert!(!CueSupport::InStream.caps().overlaps_speech);
        assert!(CueSupport::Overlap.caps().overlaps_speech);
    }

    #[test]
    fn cue_names_are_distinct_and_cover_every_kind() {
        let names: Vec<_> = CueId::theme_names().collect();
        let kinds: Vec<_> = CueId::kinds().collect();
        assert_eq!(names.len(), kinds.len());
        assert_eq!(names.len(), CueId::ALL.len() + 48 + 10);
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
        // Every discrete kind is in ALL and has one name.
        for c in CueId::ALL {
            assert!(names.contains(&c.name()), "{c:?}");
        }
        assert_eq!(CueId::Indent(0).name(), "indent-00");
        assert_eq!(CueId::Indent(47).name(), "indent-47");
        assert_eq!(CueId::Indent(99).name(), "indent-47");
        assert_eq!(CueId::ProgressTick(0).name(), "progress-0");
        assert_eq!(CueId::ProgressTick(9).name(), "progress-9");
        assert_eq!(CueId::ProgressTick(99).name(), "progress-9");
    }

    #[test]
    fn only_the_capital_cue_requires_overlap() {
        for c in CueId::kinds() {
            assert_eq!(c.requires_overlap(), c == CueId::Capital, "{c:?}");
        }
    }
}
