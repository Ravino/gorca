// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests the Reader sends to the pointer sink and the replies that come back as messages
//! (ADR-0025 EX-1: the Reader never does pointer I/O; ADR-0001 R3: results are messages).

use gorca_model::NodeKey;
use gorca_output_api::{Button, ButtonAct, IfCovered, PointerError, PointerOutcome, PointerPos};

/// Correlates a request with its reply.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct PtrReqId(pub u64);

/// What to do at the pointer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PointerOp {
    /// `Click` or `DoubleClick` of a button at the current position.
    Click(Button, ButtonAct),
    /// Hold a button down (drag lock).
    Press(Button),
    Release(Button),
    /// Release everything this caller holds.
    ReleaseAll,
    /// Read the pointer position.
    Position,
    /// Hit-test the window under the pointer and map it back to the review cursor
    /// (`mouse.review_to_pointer`, ADR-0025 MO-6). Read-only: nothing is injected.
    Hit,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PointerReq {
    pub id: PtrReqId,
    pub op: PointerOp,
}

/// What to do at a located node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AtAct {
    /// Move the pointer there (route the mouse to the review position).
    Move,
    /// Move and click in one compositor turn.
    Click(Button),
    /// Move and double click in one compositor turn (ADR-0028 G-1).
    DoubleClick(Button),
    /// Move without a button (ADR-0028 `hover`).
    Hover,
}

/// Which accessibility action an item click tries before the pointer (ADR-0025 2.6, Orca's order).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ItemAction {
    /// `click press jump open activate`.
    Click,
    /// `show-context-menu menu`.
    ContextMenu,
}

/// Where the pointer aims inside the located node (ADR-0028 G-2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PointerAim {
    /// The centre of the node's visible rectangle.
    Centre,
    /// A point in 1/1000 of the node's visible rectangle.
    At { x: u16, y: u16 },
    /// Inside the node's visible rectangle and outside this descendant's visible rectangle.
    Outside { node: NodeKey },
}

impl From<PointerAim> for gorca_connector_api::LocateAim {
    fn from(a: PointerAim) -> Self {
        match a {
            PointerAim::Centre => Self::Centre,
            PointerAim::At { x, y } => Self::At { x, y },
            PointerAim::Outside { node } => Self::Outside { node },
        }
    }
}

/// A node (or one character of its text) to put the pointer on. The runtime asks the node's app for
/// the target (`BackendOp::Locate`) and then the pointer sink; both calls carry deadlines and the
/// answer is a [`PointerReply`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PointerAtReq {
    pub id: PtrReqId,
    pub node: NodeKey,
    /// A scalar offset in the node's text, for a character target.
    pub offset: Option<u32>,
    pub act: AtAct,
    pub aim: PointerAim,
    pub if_covered: IfCovered,
    /// Item clicks: try this action in the node's own application first; only when it has none, use the
    /// pointer (`mouse.item_click = action_first`). `None`: the pointer only.
    pub item: Option<ItemAction>,
    /// The browse Enter fallback (a click nobody aimed): when the node has no location it is scrolled
    /// into view once and located again; the location must be stable across two reads and strict (the
    /// active window, the application's hit test, an error refuses); the pointer is put back where
    /// it was; success is silent (the page's reaction is the feedback).
    pub fallback: bool,
    /// The fallback is dropped (`PointerError::Stale`) when it would act after this instant: the
    /// Enter that asked is no longer current.
    pub not_after: Option<std::time::Instant>,
}

/// The surface hit under the pointer (`mouse.review_to_pointer`). `point` is in the surface's
/// AT-SPI coordinate space (stage coordinates for the Shell surface, `stage` true).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct PointerHit {
    /// The surface root the hit belongs to.
    pub surface: NodeKey,
    /// The native node the application's hit test answered.
    pub hit: NodeKey,
    pub point: (f64, f64),
    /// The point is in stage coordinates (Shell UI, no app window).
    pub stage: bool,
}

/// A successful pointer call.
#[derive(Clone, Debug, PartialEq)]
pub enum PointerDone {
    Outcome(PointerOutcome),
    /// The click was done by the application's own action: no pointer was involved.
    Acted,
    Released(u32),
    Pos(PointerPos),
    /// The hit-test answer of `PointerOp::Hit`.
    Hit(Option<PointerHit>),
}

/// The answer to a [`PointerReq`], sent to the Reader as `ControlMsg::PointerReply`.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerReply {
    pub id: PtrReqId,
    pub result: Result<PointerDone, PointerError>,
}
