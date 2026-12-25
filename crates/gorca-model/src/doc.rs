// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-data types of the web document mirror and its source boundary.
//!
//! ADR-0001 section 11 lists `DocDelta`, `DocNodeId` and friends under `gorca-doc-source-api`,
//! but also requires `gorca-doc` to be free of tokio, and `gorca-doc-source-api` needs tokio
//! channel types through `gorca-rt`. To satisfy both, the pure-data types live here and
//! `gorca-doc-source-api` re-exports them.

use std::ops::Range;
use std::sync::Arc;

use smallvec::SmallVec;

use crate::activation::Activation;
use crate::ids::LocalId;
use crate::node::{AttrMap, StateSet};
use crate::role::Role;
use crate::sem::SrcRecord;
use crate::vact::ActionClass;

/// Identifies one web document (one per document actor).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct DocId(pub u32);

/// Document-local node identity: an arena slot plus a generation that bumps when the slot is
/// freed (ADR-0003 DM-I3, AM-2). Never reused within one doc actor's life.
///
/// Only `gorca-doc` mints ids (`from_parts`); every other crate holds and compares them.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct DocNodeId {
    slot: u32,
    gen_: u32,
}

impl DocNodeId {
    /// Minted only by the `gorca-doc` arena.
    #[doc(hidden)]
    pub const fn from_parts(slot: u32, gen_: u32) -> Self {
        Self { slot, gen_ }
    }

    pub const fn slot(self) -> u32 {
        self.slot
    }

    pub const fn generation(self) -> u32 {
        self.gen_
    }

    pub const fn to_u64(self) -> u64 {
        ((self.gen_ as u64) << 32) | self.slot as u64
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "low half of the packed u64"
    )]
    pub const fn from_u64(v: u64) -> Self {
        Self {
            slot: v as u32,
            gen_: (v >> 32) as u32,
        }
    }
}

/// Source-native node identity (a DOM or backend node id, or an AT-SPI path handle).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct SrcNodeId(pub u64);

#[derive(Clone, Debug)]
pub struct SrcNode {
    pub id: SrcNodeId,
    pub role: Role,
    pub states: StateSet,
    pub name: Option<Arc<str>>,
    pub text: Option<Arc<str>>,
    pub attrs: AttrMap,
    /// Transport key of the same object, as the connector's drain computes it (`None` for
    /// synthetic text runs). It lets the doc actor build the focus join without a second
    /// channel (ADR-0003 AM-3, EF-3).
    pub local: Option<LocalId>,
    /// The node as the source's normaliser saw it (H-7: the normaliser runs in the source crate,
    /// never in the core). `None` for synthetic nodes (text runs, placeholders) and for sources
    /// that do not normalise. Shared, never mutated: the document actor feeds it to the fusion.
    pub rec: Option<Arc<SrcRecord>>,
    /// The model role of a node that has no record (a synthetic one: a text run is static text,
    /// a placeholder is unknown). Ignored when `rec` is set.
    pub synth_role: crate::SemRole,
}

impl SrcNode {
    /// An empty visible node of no known kind, standing for one the source has not delivered yet.
    pub fn placeholder(id: SrcNodeId) -> Self {
        SrcNode {
            id,
            role: Role::Unknown,
            states: StateSet::VISIBLE,
            name: None,
            text: None,
            attrs: smallvec::SmallVec::default(),
            local: None,
            rec: None,
            synth_role: crate::SemRole::Unknown,
        }
    }

    /// The model role of the node: the fused `entry`'s, else its source record's, else (a
    /// synthetic node: a text run is static text, a placeholder is unknown).
    pub fn model_role(&self, entry: Option<&crate::SemEntry>) -> crate::SemRole {
        match (entry, &self.rec) {
            (Some(e), _) => e.sem.role,
            (None, Some(r)) => r.sem.role,
            (None, None) => self.synth_role,
        }
    }

    /// The structural bits of the source's states (see [`crate::StructFlags`]): what the plugin
    /// rows and navigation read of them.
    pub fn struct_flags(&self) -> crate::StructFlags {
        crate::node::struct_flags_of(self.states)
    }

    /// The source reported the node as focusable (structure, as `visible` is; the fused flag
    /// only exists for nodes whose states the source fetched).
    pub fn is_focusable(&self) -> bool {
        self.states.contains(StateSet::FOCUSABLE)
    }

    /// The source reported the node as visible (viewport-independent: `showing` is not asked).
    pub fn is_visible(&self) -> bool {
        self.states.contains(StateSet::VISIBLE)
    }
}

/// Offsets are in the source's declared `TextUnit`; the mirror converts at apply time (IR-6).
#[derive(Clone, Debug)]
pub enum TextEdit {
    Splice { range: Range<u32>, text: Arc<str> },
    Replace(Arc<str>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocHint {
    /// The document's URL for the navigation `nav_id` (responses from an older navigation
    /// must be ignored).
    RouteChanged {
        url: Arc<str>,
        nav_id: u64,
    },
    Scrolled,
    Visited(SrcNodeId),
    /// The document belongs to a browser private/incognito window (ADR-0002 X-10) whose
    /// top-level window frame is `window`: the document and the window's chrome are secret,
    /// sticky. Emitted before the first content batch when the probe finishes within its short
    /// head start, or later when a slow probe still identifies private browsing; a source that
    /// cannot tell never emits it.
    PrivateWindow {
        window: crate::NodeKey,
    },
}

#[derive(Clone, Debug)]
pub enum DocDelta {
    /// New document or navigation.
    Reset {
        root: SrcNodeId,
        nav_id: u64,
    },
    Upsert(Vec<SrcNode>),
    /// Complete ordered child list (SL-4), so the mirror can do a keyed ordered-forest diff.
    Children {
        parent: SrcNodeId,
        children: SmallVec<[SrcNodeId; 8]>,
    },
    Text {
        node: SrcNodeId,
        edit: TextEdit,
    },
    Removed(Vec<SrcNodeId>),
    Settled {
        batch: u64,
    },
    Hint(DocHint),
}

/// Actions a source may execute (`SourceCaps::actions`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocAction {
    Focus,
    Click,
    /// A click the user confirmed by hearing what the target is: the source refuses it when the
    /// live object's name is no longer `name` (the role is checked against the mirror as for
    /// `Click`). Never skips the pre-click check.
    /// `node` is a field that holds the page focus while the user copies a selection outside it.
    /// A plain text control (`input`, `textarea`) answers Ctrl+C from its own selection, so the
    /// source moves the focus to the document; any other node is left alone.
    ReleaseField,
    ClickAnnounced {
        name: Option<std::sync::Arc<str>>,
    },
    /// An engine action of the given class (`ActionClass`): the source finds it by its action
    /// name (`Action.GetName(i)`) and runs it by its real index (ADR-0028 G-4, ADR-0040 W-1).
    Invoke(ActionClass),
    /// A source-owned activation request (ADR-0040 W-2): the source runs its fixed ladder
    /// (engine action, Web Bridge event dispatch, exact point, geometry pointer) and reports
    /// which mechanism ran.
    Activate(Activation),
    ScrollIntoView,
    /// Scroll the character at this hypertext offset of the node into view (the cursor's line
    /// inside an owner taller than the viewport, whose text runs are not objects of their own).
    ScrollToOffset(u32),
    SetCaret(u32),
    /// Select these hypertext ranges in the page (core side: ids are [`DocNodeId`]; the doc actor
    /// rewrites it to [`DocAction::SetSourceSelection`] before the source sees it).
    SetSelection(SelectionSpec<DocNodeId>),
    /// The same with the source's own node ids.
    SetSourceSelection(SelectionSpec<SrcNodeId>),
    /// Collapse the page selection set earlier (and drop extra ranges); `node` is a container
    /// that held it.
    ClearSelection,
}

/// One hypertext range of a page selection: `range` in UTF-16 units (Gecko's unit) and
/// `range_cp` in Unicode scalars (Blink's), `end` exclusive and exact. The flags say what the
/// end touches, because engines read an end offset that names an embedded child differently
/// (Firefox ends the range after a hypertext child and before an object, Blink excludes both):
/// the source adapts, the mirror stays engine-neutral.
#[allow(clippy::struct_excessive_bools)] // four independent facts about one range end
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelSpan<N> {
    pub node: N,
    pub range: Range<u32>,
    pub range_cp: Range<u32>,
    /// The last selected character is an embedded hypertext child (a link, a list item).
    pub end_on_child: bool,
    /// The last selected character is an embedded object that has no text (an image).
    pub end_on_object: bool,
    /// The character at `end` is an embedded hypertext child.
    pub child_follows: bool,
    /// The last selected character is white space (leaving it out names the same words).
    pub trim_ws: bool,
}

/// The exact atom interval as two points, for engines that take one range across objects
/// (`Document.SetTextSelections`): `(object, offset in scalars)` for the start and the end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocRange<N> {
    pub start: (N, u32),
    pub end: (N, u32),
}

/// A page selection as hypertext ranges: `spans` are exact (one range each, in document order),
/// `snap` is the single-range alternative for engines that keep one range.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionSpec<N> {
    /// The document node: the browser keeps its ranges per document, and only the document's
    /// hypertext counts and removes all of them.
    pub root: N,
    pub spans: Vec<SelSpan<N>>,
    pub snap: SelSpan<N>,
    /// The exact interval as two points (see [`DocRange`]).
    pub doc_range: DocRange<N>,
    /// Gecko cannot select this exactly (a leg ends inside a hypertext child it continues
    /// into, or several ranges are joined with no separator): the copy may differ from what
    /// was heard. The source reports `Approximate` when it applied such a plan.
    pub gecko_lossy: bool,
}

/// Fallback caret bookmark when a node no longer joins (IR-7): `(ordinal, context hash)`,
/// relocated by the NVDA-style bookmark rule.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TextAnchor {
    pub ordinal: u32,
    pub context_hash: u64,
}
