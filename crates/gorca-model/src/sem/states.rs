// SPDX-License-Identifier: GPL-3.0-or-later
//! Tri-state enums, flags and small value types of `Semantics` (ADR-0022 section 2.1).
//!
//! Mutually exclusive states are unrepresentable (SM-2). "Unknown" is **not** a variant: it is
//! a clear bit in `SemEntry.known` (ADR-0022 section 2.3), so these enums carry only observed
//! values and the first variant of each is the default/"not applicable" value.

use std::num::NonZeroU32;
use std::sync::Arc;

use bitflags::bitflags;

use super::coded::coded_enum;
use crate::event::Politeness;
use crate::ids::NodeKey;

coded_enum! {
    /// `aria-checked` on checkbox, radio, menuitemcheckbox, switch, option.
    pub enum Check: u8 {
        NotCheckable = 0 => "na",
        Off = 1 => "off",
        On = 2 => "on",
        Mixed = 3 => "mixed",
    }
}

coded_enum! {
    /// `aria-pressed` (toggle buttons).
    pub enum Press: u8 {
        NotToggle = 0 => "na",
        Off = 1 => "off",
        On = 2 => "on",
        Mixed = 3 => "mixed",
    }
}

coded_enum! {
    /// `aria-expanded`.
    pub enum Expand: u8 {
        NotExpandable = 0 => "na",
        Collapsed = 1 => "collapsed",
        Expanded = 2 => "expanded",
    }
}

coded_enum! {
    /// `aria-selected`.
    pub enum Select: u8 {
        NotSelectable = 0 => "na",
        Off = 1 => "off",
        On = 2 => "on",
    }
}

coded_enum! {
    /// `aria-current`.
    pub enum Current: u8 {
        No = 0 => "no",
        True = 1 => "true",
        Page = 2 => "page",
        Step = 3 => "step",
        Location = 4 => "location",
        Date = 5 => "date",
        Time = 6 => "time",
    }
}

coded_enum! {
    /// `aria-invalid`.
    pub enum Invalid: u8 {
        No = 0 => "no",
        True = 1 => "true",
        Grammar = 2 => "grammar",
        Spelling = 3 => "spelling",
    }
}

coded_enum! {
    /// `aria-haspopup`.
    pub enum Popup: u8 {
        No = 0 => "no",
        Menu = 1 => "menu",
        Listbox = 2 => "listbox",
        Tree = 3 => "tree",
        Grid = 4 => "grid",
        Dialog = 5 => "dialog",
    }
}

coded_enum! {
    /// Availability. Static content is `NotApplicable`, never "unavailable" (SM-5).
    pub enum Avail: u8 {
        NotApplicable = 0 => "na",
        Enabled = 1 => "enabled",
        Disabled = 2 => "disabled",
    }
}

coded_enum! {
    /// Where the accessible name came from.
    pub enum NameFrom: u8 {
        None = 0 => "none",
        Content = 1 => "content",
        Author = 2 => "author",
        Placeholder = 3 => "placeholder",
    }
}

coded_enum! {
    /// `aria-orientation`.
    pub enum Orientation: u8 {
        NotApplicable = 0 => "na",
        Horizontal = 1 => "horizontal",
        Vertical = 2 => "vertical",
    }
}

coded_enum! {
    /// `aria-sort`.
    pub enum Sort: u8 {
        None = 0 => "none",
        Ascending = 1 => "ascending",
        Descending = 2 => "descending",
        Other = 3 => "other",
    }
}

coded_enum! {
    /// Where a set position came from (SM-6).
    pub enum PosSrc: u8 {
        Author = 0 => "author",
        Engine = 1 => "engine",
        Computed = 2 => "computed",
    }
}

bitflags! {
    /// Boolean semantic flags (group `flags`).
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
    pub struct SemFlags: u32 {
        const REQUIRED = 1 << 0;
        const READ_ONLY = 1 << 1;
        const BUSY = 1 << 2;
        const MODAL = 1 << 3;
        const MULTISELECTABLE = 1 << 4;
        const MULTILINE = 1 << 5;
        const VISITED = 1 << 6;
        const FOCUSABLE = 1 << 7;
        const EDITABLE = 1 << 8;
        const HAS_DETAILS = 1 << 9;
        const HAS_ERROR_MESSAGE = 1 << 10;
        const ACTIVE_DESCENDANT_HOST = 1 << 11;
        const ATOMIC_PRESENTATION = 1 << 12;
        const LAYOUT_TABLE = 1 << 13;
        const SELECTION_FOLLOWS_FOCUS = 1 << 14;
        /// Node owned by a fact, not by a real accessible (ADR-0024 section 2.3.5). Reserved;
        /// the key space and the flag exist, the machinery is M24.
        const SYNTHETIC = 1 << 15;
        /// The role came from the author's ARIA token (`role="..."`), not from the element or
        /// the engine. Browse mode announces some containers and items only then.
        const ROLE_AUTHORED = 1 << 16;
        /// An explicit `aria-live=off` (or a timer or marquee role): a boundary that mutes the
        /// enclosing live region, which an absent `Live` cannot say (absent means "not a
        /// region", and the walk up would reach the parent's polite region).
        const LIVE_OFF = 1 << 18;
        /// The engine reported a block-level CSS `display` (`block`, `list-item`, `table`, ...).
        const DISPLAY_BLOCK = 1 << 19;
        /// The engine reported an inline-level CSS `display`. Neither display bit: the engine
        /// reported none, and the role decides.
        const DISPLAY_INLINE = 1 << 20;
        /// The engine calls this text a label (the AT-SPI `label` role): the caption of a control
        /// or a line of dialog text, said with the control and not as a stop of its own. The model
        /// has one `StaticText` role for it and for the engine's static text; object review keeps
        /// a label out of its stops (ADR-0006 5.1) and reaches its text through flat review.
        const TEXT_LABEL = 1 << 17;
        /// The source says this is a secret field (the toolkit's password entry), whatever role
        /// fusion settles on: an author's token or a quirk may turn the fused role into a text
        /// box, and the text must stay unspoken, unlogged and unmirrored. Every sink asks the one
        /// helper (`gorca_present::is_secret_entry`, `gorca_model::is_secret_node`).
        const SECRET = 1 << 21;
        /// The node owns a click handler: the engine's default action name is `click` (Gecko and
        /// Blink alike; a link says `jump`, a button `press`, and a descendant of a click owner
        /// `clickAncestor`, which is not this). A fact of the action name, not of the states.
        const CLICKABLE = 1 << 22;
        /// Whether the node owns a click handler is not known yet and is read on demand (the
        /// quick navigation to the next clickable asks for the paragraphs and headings ahead):
        /// the document source leaves their action unread on purpose, which is not "none".
        const ACTION_UNKNOWN = 1 << 23;
        /// Existence patch: a plugin's `facts.hide` marks the node (and its observed subtree)
        /// hidden from browse, quick navigation and review (ADR-0022 section 2.9, ADR-0026
        /// CR-4). Not a source state; the fused patch layer sets it.
        const HIDDEN = 1 << 24;
    }
}

bitflags! {
    /// `aria-relevant`.
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
    pub struct Relevant: u8 {
        const ADDITIONS = 1 << 0;
        const REMOVALS = 1 << 1;
        const TEXT = 1 << 2;
    }
}

/// Position in a set. `size` is `None` when unknown (`aria-setsize=-1`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SetPos {
    pub pos: u32,
    pub size: Option<NonZeroU32>,
    pub src: PosSrc,
}

/// Position in a grid (1-based by convention; spans of at least 1). On a table, grid or tree
/// grid node the same record is the *declared size*: `row` and `col` are `aria-rowcount` and
/// `aria-colcount` (0 = not given), the spans are 1.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct GridPos {
    pub row: u32,
    pub col: u32,
    pub row_span: u16,
    pub col_span: u16,
}

/// Live-region properties. An absent `Live` (the `Option` in `Semantics`) means `off`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Live {
    pub politeness: Politeness,
    pub atomic: bool,
    pub relevant: Relevant,
    pub root: bool,
}

/// Rare strings, shared: one `Arc` per node that has any. Equality compares **contents**
/// (derived `PartialEq` through `Arc<SemText>`), never pointers, so two nodes with equal
/// descriptions held in different allocations are equal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SemText {
    /// Accessible description (`aria-description`, `aria-describedby` text).
    pub description: Option<Arc<str>>,
    /// `aria-roledescription`, capped at 64 scalars by the normaliser.
    pub role_description: Option<Arc<str>>,
    pub error_text: Option<Arc<str>>,
    pub placeholder: Option<Arc<str>>,
    pub key_shortcuts: Option<Arc<str>>,
    /// `aria-valuetext` / GTK valuetext.
    pub value_text: Option<Arc<str>>,
    /// `aria-colindextext` (part of the `grid` group).
    pub col_index_text: Option<Arc<str>>,
    /// `aria-rowindextext` (part of the `grid` group).
    pub row_index_text: Option<Arc<str>>,
    /// First `aria-details` target, read on demand.
    pub details_target: Option<NodeKey>,
    /// The destination of a link (`href`/`url`), capped like any page string.
    pub link_destination: Option<Arc<str>>,
    /// The HTML `id` of the node, when the source reported one: the page's own name for the
    /// object, stable across the re-renders that replace the object (a virtual list reuses
    /// objects, not ids). Set by the engine from the primary's reported id, not by a register.
    pub dom_id: Option<Arc<str>>,
}

impl SemText {
    /// Heap bytes of this block and every string it owns, `Arc` headers included (the mirror
    /// budget charges semantic data by this, so a hostile page cannot hide text in it).
    pub fn heap_bytes(&self) -> usize {
        const HDR: usize = 2 * size_of::<usize>();
        let strs = [
            &self.description,
            &self.role_description,
            &self.error_text,
            &self.placeholder,
            &self.key_shortcuts,
            &self.value_text,
            &self.col_index_text,
            &self.row_index_text,
            &self.link_destination,
            &self.dom_id,
        ];
        HDR + size_of::<SemText>()
            + strs
                .iter()
                .map(|s| s.as_deref().map_or(0, |s| HDR + s.len()))
                .sum::<usize>()
    }

    /// True when every field is empty (the caller then stores `None` instead of an `Arc`).
    pub fn is_empty(&self) -> bool {
        self.description.is_none()
            && self.role_description.is_none()
            && self.error_text.is_none()
            && self.placeholder.is_none()
            && self.key_shortcuts.is_none()
            && self.value_text.is_none()
            && self.col_index_text.is_none()
            && self.row_index_text.is_none()
            && self.details_target.is_none()
            && self.link_destination.is_none()
            && self.dom_id.is_none()
    }
}
