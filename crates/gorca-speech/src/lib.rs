// SPDX-License-Identifier: GPL-3.0-or-later
//! SpeechQueue state machine, speech lane logic and verbalizer.
//!
//! Responsibility (ADR-0001 section 11): "`SpeechQueue` SM, speech lane, verbalizer
//! (punctuation, symbols, dicts)". Sections 7.4 and 8.1. M13 adds the pure dictionary and
//! symbol pipeline (ADR-0017).
//!
//! > "S-1 gorca is the queue authority. The server holds at most `caps.max_in_flight`
//! > utterances ... All other queued speech lives in gorca."
//! > "S-2 The validity check (E-2) runs at send time and on every transition."
//! > "S-3 No speech command ever blocks the speech lane."
//!
//! The state machine is a pure `SpeechState::step(self, msg, ctx) -> (Self, effects)` with an
//! exhaustive `match` and no wildcard arm. [`SpeechQueue`] wraps it with the bounded FIFO.
//!
//! Allowed dependencies: `gorca-model`, `gorca-rt`, `gorca-output-api`, `gorca-text`,
//! `gorca-i18n`. Never a concrete backend (`gorca-speech-*`).
#![deny(clippy::wildcard_enum_match_arm)]

mod backend;
mod cue;
pub mod dict;
mod failover;
#[cfg(test)]
mod fake;
mod lane;
pub mod lang;
pub mod pipeline;
mod queue;
mod state;
pub mod symbols;
pub mod tap;
mod verbalize;

pub use backend::{BackendConnectError, FnBackend, SpeechBackend};
pub use cue::SpeechCueSink;
pub use failover::{FailoverClient, FailoverConfig, FailoverMode, FailoverNotice, FailoverStats};
pub use lane::{LaneConfig, LaneProgress, SpeechControl, SpeechHandle, SpeechLane, SpeechStats};
pub use lang::{LangPlan, MAX_PARTS, MIN_SCRIPT_RUN, SpeechRun, normalize_tag, split_runs};
pub use pipeline::{DictScope, ExtId, ProfileDictId, TextRuntime, TextSnapshot, apply_to_text};
pub use queue::{FIFO_CAPACITY, SpeechQueue};
pub use state::{
    REPLACE_DEADLINE, SpeechEffect, SpeechMsg, SpeechState, StepCtx, UttMeta, backoff,
};
pub use symbols::{
    Lang, SpeechLang, SymDiagKind, SymbolDiag, SymbolLayer, SymbolLayers, SymbolTables, Table,
    Table as SymbolTable,
};
pub use verbalize::{CapitalFx, Caps, How, Punct, VerbalizeOpts, Verbalizer};
