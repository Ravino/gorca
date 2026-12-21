// SPDX-License-Identifier: GPL-3.0-or-later
//! Output boundary: speech and braille backends (ADR-0001 section 8, ADR-0009 section 3.3).
//!
//! Also the pointer boundary of ADR-0025 (`PointerSink`, `PointTarget`, `PointerAvail`).
//!
//! Responsibility (section 11): `SpeechClient`, `SpeechCmd`, `SpeechEvent`, `SpeechCaps`,
//! `Verbalized`, `BrailleOut`.
//!
//! > "gorca owns the utterance queue, epochs and cancellation. It talks to the server through
//! > `SpeechClient`, with backends voicego-native (primary) and SSIP (compatibility). No
//! > in-process synthesis."  (section 2, item 7)
//!
//! The trait must not change when the TBD-V1..V6 hooks of the voicego backend are filled in
//! (section 8.2): backend differences are expressed through [`SpeechCaps`].
//!
//! Allowed dependencies: `gorca-model`, `gorca-rt`, `thiserror`. Never a transport crate.

mod braille;
mod cue;
pub mod peer;
mod pointer;
pub mod queue;
mod speech;
pub mod track;

pub use braille::{
    Anchor, BrailleConfig, BrailleControl, BrailleKey, BrailleLink, BrailleNotice, BrailleOut,
    BraillePresentation, BrailleVerbosity, Cell, CellRoute, ComputerBraille, CursorStyle,
    DotsPolicy, HIDDEN_KEY, Join, LangTag, PanDir, PanStep, PresentId, PresentKind, ReadyInfo,
    Region, RouteDest, RouteMap, RouteSpan, Selection, StatusCells, StyleHint, UnavailableReason,
};
pub use cue::{CueCaps, CueError, CueId, CueSink, CueSupport, NullCueSink};
pub use pointer::{
    Button, ButtonAct, ChildSpace, ClickCount, ClickOpts, IfCovered, OutcomeKind, PointTarget,
    PointerAvail, PointerError, PointerOutcome, PointerPos, PointerSink, PointerWindow,
    ToplevelHint, WindowInfo,
};
pub use speech::{
    CAPITAL_PITCH_DELTA, ClientHealth, Cue, LangVoice, SpeechCaps, SpeechClient, SpeechCmd,
    SpeechErr, SpeechEvent, SubmitError, Verbalized, VoiceEntry, VoiceInventory, VoiceParams,
    VoiceRef, VoiceSetup, raised_pitch,
};
