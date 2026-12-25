// SPDX-License-Identifier: GPL-3.0-or-later
//! The command layer (ADR-0005): the closed command set, the keymap compiler, and the Reader's
//! `Key`, `Mode` and `Control` arms.
//!
//! Commands run as Reader messages whose results are speech intents and effects (R3). The input
//! lane (`gorca-input-api`) classifies keys against the [`compile`]d keymap and hands the Reader
//! a [`gorca_input_api::KeyIntent`]; [`handlers`] executes it.

mod compile;
pub(crate) mod control;
mod diag;
mod handlers;
mod holds;
pub(crate) mod info;
mod input_profile;
mod keys;
mod mode;
mod mouse;
pub(crate) use mouse::{DocClickPending, Pending};
mod passkeys;
mod pointer_gate;
mod pointer_req;
pub(crate) mod profiles;
mod spec;
mod state;
mod table;

pub use compile::{
    Compiled, PlatformFacts, browse_grabs, chord_grabs, command_id, compile, compile_with,
    escape_grabs, gated_chord_grabs, gorca_modifiers, grab_collisions, hatch_grabs, lane_settings,
    letter_grabs, tab_grabs,
};
pub use diag::{
    ACCESSKIT_SOURCE, ATSPI_SOURCE, ExplainReport, SegLine, SourceDirectory, SourceEntry,
    explain_utterance, explain_utterance_for, set_explain_text,
};
pub use handlers::PASS_TIMEOUT;
pub use input_profile::{DecisionLayer, PrecedenceDecision, PrecedenceFacts, precedence};
pub use passkeys::{PassCompiled, PassDrop, PassGrabs, PassIndex};
pub use pointer_gate::{GateOut, OPEN_AFTER, PointerGate, PointerMsg};
pub use pointer_req::{
    AtAct, ItemAction, PointerAim, PointerAtReq, PointerDone, PointerHit, PointerOp, PointerReply,
    PointerReq, PtrReqId,
};
pub use profiles::prewarm;
pub use spec::{
    Availability, BindTargetError, CmdSpec, CommandTable, ContextMask, Milestone, RuntimeGate,
    validate_bind_target,
};
pub(crate) use state::CmdState;
pub use state::{
    CapitalLevels, ConfigRequest, ControlMsg, ControlOp, ControlReply, ControlRequest,
    ControlWireDiag, DaemonRequest, DiagNotice, InputNotice, InputProfileOutcome,
    InputProfileSaved, LoadCause, LoadedSettings, LocalTime, PluginNotice, PrewarmEntries,
    PrewarmRequest, ProfileFocus, ProfileSaveOutcome, ProfilesSaved, SaveInputProfile, SaveKind,
    SaveProfiles, SaveResult, SettingsMsg, SpeechCtl, StartupNotice, SystemWallClock, VoiceLevels,
    WallClock,
};
pub use table::CoreCmd;

#[cfg(test)]
mod tests;
