// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca-braille`: the pure braille model (ADR-0009).
//!
//! No tokio, no threads, no I/O, no FFI and no connector types. The crate holds the 8-dot cell
//! model, presentation/region/route DTOs, configuration enums, the verified table registry and
//! policy, canonical braille keys, the translation seam (built-in identity/computer-braille
//! translator for 0.4a; liblouis implements [`translate::Translator`] in the helper in 0.4b),
//! pure layout (wrapping, viewport, cursor/selection indicators, status cells, routing), the
//! link/flash state machines and the bounded helper protocol codec.

#![deny(clippy::wildcard_enum_match_arm)]
#![allow(
    clippy::cast_possible_truncation,
    reason = "dot masks, cell and display indices are bounded and validated before conversion"
)]

pub mod cell;
pub mod config;
pub mod keys;
pub mod layout;
pub mod present;
pub mod proto;
pub mod state;
pub mod tables;
pub mod translate;

pub use cell::Cell;
pub use config::{
    BrailleConfig, BrailleVerbosity, ComputerBraille, CursorStyle, DotsPolicy, EffectiveDots,
    StatusCells,
};
pub use keys::{BrailleControl, BrailleKey, PanDir, PanStep};
pub use layout::{
    BrailleMode, CursorOut, DisplayInfo, Frame, LayoutPolicy, StatusLayout, Viewport,
};
pub use present::{
    ABBREV_KEY_PREFIX, Anchor, BraillePresentation, CellRoute, HIDDEN_KEY, Join, LangTag,
    PresentId, PresentKind, Region, RouteDest, RouteMap, RouteSpan, Selection, StyleHint,
    UNBOUND_KEY, abbrev_key, abbreviatable, role_word,
};
pub use state::{
    FLASH_MS, FrameAction, FrameEvent, FrameState, LinkAction, LinkEvent, LinkState, LinkWire,
    ReadyInfo, UnavailableReason, backoff_ms, frame_step, link_step,
};
pub use tables::{
    BrailleKind, SourceKind, TableChoice, TableEntry, TableOverride, TablePolicy, TableRegistry,
};
pub use translate::{
    IdentityTranslator, TranslateError, TranslateFlags, TranslateJob, TranslateOut, TranslateStats,
    TranslatedPresentation, TranslatedRegion, Translator, translate_presentation,
};
