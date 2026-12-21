// SPDX-License-Identifier: GPL-3.0-or-later
//! Braille output boundary (ADR-0009 sections 3.3, 6.1): the non-blocking `BrailleOut` trait
//! and the presentation DTOs re-exported from `gorca-braille`.

use std::sync::Arc;

pub use gorca_braille::{
    Anchor, BrailleConfig, BrailleControl, BrailleKey, BraillePresentation, BrailleVerbosity, Cell,
    CellRoute, ComputerBraille, CursorStyle, DotsPolicy, HIDDEN_KEY, Join, LangTag, PanDir,
    PanStep, PresentId, PresentKind, ReadyInfo, Region, RouteDest, RouteMap, RouteSpan, Selection,
    StatusCells, StyleHint, UnavailableReason,
};

/// A notice forwarded from the braille service to the Reader (ADR-0009 §6, §9).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrailleNotice {
    /// The display was lost for longer than the grace period.
    DisplayLost,
    /// The display reconnected after a display-lost notice.
    DisplayConnected,
    /// Braille became unavailable after having been ready.
    Unavailable,
    /// A requested table failed validation and the previous (or fallback) table is used.
    TableFallback {
        /// Requested table name.
        requested: String,
        /// Effective fallback table name.
        fallback: String,
    },
}

/// Link state snapshot returned by [`BrailleOut::link`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrailleLink {
    /// Braille disabled (`braille.enabled = false`).
    Disabled,
    /// Libraries missing or ABI unsupported.
    Unavailable,
    /// Helper enabled, not yet Ready (spawning, connecting or disconnected).
    Waiting,
    /// Display ready with the reported hardware information.
    Ready(Arc<ReadyInfo>),
    /// Display was Ready and was lost; reconnecting.
    Lost,
}

impl BrailleLink {
    /// True when the link is Ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(self, BrailleLink::Ready(_))
    }
}

/// The daemon-side braille output. Every method must return immediately and never block
/// (ADR-0001 R3, ADR-0009 invariant B-1).
pub trait BrailleOut: Send + Sync + 'static {
    /// Latest presentation wins. Never blocks; on overflow the oldest queued presentation is
    /// dropped and counted.
    fn show(&self, presentation: Arc<BraillePresentation>);
    /// Latest configuration wins. Never blocks.
    fn configure(&self, config: Arc<BrailleConfig>);
    /// Pan/refresh; never blocks, never advances the epoch.
    fn control(&self, cmd: BrailleControl);
    /// Cheap atomic snapshot, one load on the Reader path.
    fn link(&self) -> BrailleLink;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_ready_predicate_matches_the_ready_variant_only() {
        let info = Arc::new(ReadyInfo::new(40, 1, 8, "vr", "Virtual"));
        assert!(BrailleLink::Ready(info).is_ready());
        assert!(!BrailleLink::Disabled.is_ready());
        assert!(!BrailleLink::Unavailable.is_ready());
        assert!(!BrailleLink::Waiting.is_ready());
        assert!(!BrailleLink::Lost.is_ready());
    }
}
