// SPDX-License-Identifier: GPL-3.0-or-later
//! The internal AccessKit-tree update contract v1 (ADR-0014 section 4).
//!
//! The contract is ours, versioned and independent of any upstream AccessKit crate version. It
//! carries the semantic content of a tree update: complete node records, ordered child lists,
//! implicit removals, focus, geometry, actions and text containers. Text runs are never nodes
//! (N-3); a text container owns its flattened [`TextData`].
//!
//! Privacy: every `Debug` implementation in this module redacts text-bearing fields to their
//! scalar/byte counts (PR-3); connector logs must never print labels, values, descriptions, text
//! or accessible ids.

use std::fmt;
use std::ops::Range;

/// Wire contract version spoken by this crate (the framing header in the connector carries it).
pub const CONTRACT_VERSION: u16 = 1;

/// Reserved `TreeId` for the synthetic application root (rejected on the wire).
pub const RESERVED_TREE_ID: u64 = 0;

/// A producer-local tree identifier (a window or surface of one application scope). `TreeId(0)`
/// is reserved for the synthetic application root and never appears in a `TreeUpdate`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct TreeId(pub u64);

/// A node identifier, unique within one tree lifetime.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct NodeId(pub u64);

// ---------------------------------------------------------------------------------------------
// State bits (closed u64 mask; unknown bits are ignored and counted)
// ---------------------------------------------------------------------------------------------

/// The `FOCUSED` contract state bit.
pub const STATE_FOCUSED: u64 = 1 << 0;
/// The `FOCUSABLE` contract state bit.
pub const STATE_FOCUSABLE: u64 = 1 << 1;
/// The `DISABLED` contract state bit.
pub const STATE_DISABLED: u64 = 1 << 2;
/// The `HIDDEN` contract state bit.
pub const STATE_HIDDEN: u64 = 1 << 3;
/// The `SELECTED` contract state bit.
pub const STATE_SELECTED: u64 = 1 << 4;
/// The `TOGGLED` contract state bit (the tri-state value lives in `props.toggled`).
pub const STATE_TOGGLED: u64 = 1 << 5;
/// The `EXPANDED` contract state bit.
pub const STATE_EXPANDED: u64 = 1 << 6;
/// The `COLLAPSED` contract state bit.
pub const STATE_COLLAPSED: u64 = 1 << 7;
/// The `READ_ONLY` contract state bit.
pub const STATE_READ_ONLY: u64 = 1 << 8;
/// The `REQUIRED` contract state bit.
pub const STATE_REQUIRED: u64 = 1 << 9;
/// The `INVALID` contract state bit.
pub const STATE_INVALID: u64 = 1 << 10;
/// The `BUSY` contract state bit.
pub const STATE_BUSY: u64 = 1 << 11;
/// The `MODAL` contract state bit.
pub const STATE_MODAL: u64 = 1 << 12;
/// The `MULTILINE` contract state bit.
pub const STATE_MULTILINE: u64 = 1 << 13;
/// The `HAS_POPUP` contract state bit.
pub const STATE_HAS_POPUP: u64 = 1 << 14;
/// The `ACTIVE` contract state bit.
pub const STATE_ACTIVE: u64 = 1 << 15;
/// The `VISITED` contract state bit.
pub const STATE_VISITED: u64 = 1 << 16;
/// The `OFFSCREEN` contract state bit.
pub const STATE_OFFSCREEN: u64 = 1 << 17;
/// The `MIXED` contract state bit (the alternative tri-state carrier for `TOGGLED`).
pub const STATE_MIXED: u64 = 1 << 18;
/// The `SELECTABLE` contract state bit.
pub const STATE_SELECTABLE: u64 = 1 << 19;
/// The `TRANSIENT` contract state bit.
pub const STATE_TRANSIENT: u64 = 1 << 20;
/// The `MANAGES_DESCENDANTS` contract state bit.
pub const STATE_MANAGES_DESCENDANTS: u64 = 1 << 21;

/// Every contract state bit defined by v1. Unknown bits are dropped and counted per update.
pub const KNOWN_STATE_MASK: u64 = STATE_FOCUSED
    | STATE_FOCUSABLE
    | STATE_DISABLED
    | STATE_HIDDEN
    | STATE_SELECTED
    | STATE_TOGGLED
    | STATE_EXPANDED
    | STATE_COLLAPSED
    | STATE_READ_ONLY
    | STATE_REQUIRED
    | STATE_INVALID
    | STATE_BUSY
    | STATE_MODAL
    | STATE_MULTILINE
    | STATE_HAS_POPUP
    | STATE_ACTIVE
    | STATE_VISITED
    | STATE_OFFSCREEN
    | STATE_MIXED
    | STATE_SELECTABLE
    | STATE_TRANSIENT
    | STATE_MANAGES_DESCENDANTS;

// ---------------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------------

/// Canonical action verbs of contract v1 (the list in ADR-0014 section 4.2, plus `select` for
/// the role-dependent selection action of section 6.6).
pub const KNOWN_ACTIONS: &[&str] = &[
    "click",
    "focus",
    "blur",
    "expand",
    "collapse",
    "increment",
    "decrement",
    "scroll_into_view",
    "set_value",
    "set_text_selection",
    "show_context_menu",
    "select",
];

/// The prefix of a diagnostic-only custom action. Custom actions are never executed.
pub const CUSTOM_ACTION_PREFIX: &str = "custom:";

/// True when `name` is one of the canonical executable action verbs.
pub fn is_known_action(name: &str) -> bool {
    KNOWN_ACTIONS.contains(&name)
}

// ---------------------------------------------------------------------------------------------
// Enumerated properties
// ---------------------------------------------------------------------------------------------

/// `props.orientation`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

/// `props.sort`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Sort {
    #[default]
    None,
    Ascending,
    Descending,
    Other,
}

/// `props.current`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Current {
    #[default]
    No,
    True,
    Page,
    Step,
    Location,
    Date,
    Time,
}

/// `props.invalid` (the `INVALID` state carries the boolean, this carries the kind).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum InvalidKind {
    True,
    Grammar,
    Spelling,
}

/// `props.has_popup`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PopupKind {
    Menu,
    Listbox,
    Tree,
    Grid,
    Dialog,
}

/// The tri-state of a toggled control.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Toggled {
    Off,
    On,
    Mixed,
}

/// `props.expanded` when the state bits alone do not say it.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Expanded {
    Collapsed,
    Expanded,
}

/// Live-region politeness. `Off` is an explicit `aria-live=off` (muting an ancestor region).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum LivePoliteness {
    Off,
    Polite,
    Assertive,
}

/// `aria-relevant` tokens as booleans (an absent field is Unknown, not false).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct LiveRelevant {
    pub additions: bool,
    pub removals: bool,
    pub text: bool,
}

/// The kernel of `props.live`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct LiveProps {
    pub politeness: LivePoliteness,
    pub atomic: bool,
    pub relevant: LiveRelevant,
    pub root: bool,
}

/// Where the source says the accessible name came from.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum NameFromKind {
    None,
    Content,
    Author,
    Placeholder,
}

// ---------------------------------------------------------------------------------------------
// Geometry and values
// ---------------------------------------------------------------------------------------------

/// A rectangle in physical pixels relative to the tree root.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A node value: a numeric range or text.
#[derive(Clone, PartialEq)]
pub enum ValueData {
    Range {
        current: f64,
        min: f64,
        max: f64,
        step: Option<f64>,
    },
    Text(String),
}

impl fmt::Debug for ValueData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueData::Range {
                current,
                min,
                max,
                step,
            } => f
                .debug_struct("ValueData::Range")
                .field("current", current)
                .field("min", min)
                .field("max", max)
                .field("step", step)
                .finish(),
            ValueData::Text(s) => f
                .debug_struct("ValueData::Text")
                .field("chars", &s.chars().count())
                .finish(),
        }
    }
}

/// One visual line of a text container: a scalar range, its text and optional physical bounds.
#[derive(Clone, PartialEq)]
pub struct TextLine {
    pub range: Range<u32>,
    pub text: String,
    pub bounds: Option<RectF>,
}

impl fmt::Debug for TextLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextLine")
            .field("range", &self.range)
            .field("chars", &self.text.chars().count())
            .field("bounds", &self.bounds)
            .finish()
    }
}

/// The flattened text of one container node (TU-1: all offsets are Unicode scalar offsets).
#[derive(Clone, Default, PartialEq)]
pub struct TextData {
    pub value: String,
    pub word_starts: Option<Vec<u32>>,
    pub caret: Option<u32>,
    pub selections: Vec<Range<u32>>,
    pub lines: Option<Vec<TextLine>>,
}

impl fmt::Debug for TextData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextData")
            .field("chars", &self.value.chars().count())
            .field(
                "word_starts",
                &self.word_starts.as_ref().map_or(0, Vec::len),
            )
            .field("caret", &self.caret)
            .field("selections", &self.selections)
            .field("lines", &self.lines.as_ref().map_or(0, Vec::len))
            .finish()
    }
}

impl TextData {
    /// Length in Unicode scalar values.
    pub fn scalar_len(&self) -> u32 {
        u32::try_from(self.value.chars().count()).unwrap_or(u32::MAX)
    }

    /// The caret offset clamped to this text's scalar length.
    pub fn clamped_caret(&self) -> Option<u32> {
        let len = self.scalar_len();
        self.caret.map(|c| c.min(len))
    }
}

// ---------------------------------------------------------------------------------------------
// Node properties and node record
// ---------------------------------------------------------------------------------------------

/// Optional semantic properties of a node. An absent property is **Unknown**, not false.
#[derive(Clone, Default, PartialEq)]
pub struct NodeProps {
    pub orientation: Option<Orientation>,
    pub level: Option<u32>,
    pub pos_in_set: Option<u32>,
    pub set_size: Option<u32>,
    pub row: Option<u32>,
    pub column: Option<u32>,
    pub row_span: Option<u32>,
    pub column_span: Option<u32>,
    pub sort: Option<Sort>,
    pub live: Option<LiveProps>,
    pub current: Option<Current>,
    pub invalid: Option<InvalidKind>,
    pub has_popup: Option<PopupKind>,
    pub toggled: Option<Toggled>,
    pub expanded: Option<Expanded>,
    pub keyshortcuts: Option<String>,
    pub placeholder: Option<String>,
    pub role_description: Option<String>,
    pub value_text: Option<String>,
    pub name_from: Option<NameFromKind>,
    pub multiselectable: Option<bool>,
    pub secret: Option<bool>,
}

impl fmt::Debug for NodeProps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeProps")
            .field("orientation", &self.orientation)
            .field("level", &self.level)
            .field("pos_in_set", &self.pos_in_set)
            .field("set_size", &self.set_size)
            .field("row", &self.row)
            .field("column", &self.column)
            .field("row_span", &self.row_span)
            .field("column_span", &self.column_span)
            .field("sort", &self.sort)
            .field("live", &self.live)
            .field("current", &self.current)
            .field("invalid", &self.invalid)
            .field("has_popup", &self.has_popup)
            .field("toggled", &self.toggled)
            .field("expanded", &self.expanded)
            .field(
                "keyshortcuts",
                &self.keyshortcuts.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "placeholder",
                &self.placeholder.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "role_description",
                &self.role_description.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "value_text",
                &self.value_text.as_ref().map(|s| s.chars().count()),
            )
            .field("name_from", &self.name_from)
            .field("multiselectable", &self.multiselectable)
            .field("secret", &self.secret)
            .finish()
    }
}

/// One complete node record: an update replaces every field of the node (ADR-0014 V-9).
#[derive(Clone, PartialEq)]
pub struct NodeUpdate {
    pub id: NodeId,
    /// Canonical contract role name (e.g. `button`, `check_box`).
    pub role: String,
    /// Contract state bits (`KNOWN_STATE_MASK`).
    pub states: u64,
    /// Unknown state names from the wire (ignored and counted like unknown mask bits).
    pub unknown_state_names: u32,
    pub label: Option<String>,
    pub description: Option<String>,
    pub value: Option<ValueData>,
    /// Physical pixels relative to the tree root.
    pub bounds: Option<RectF>,
    /// The complete ordered child list (may be empty).
    pub children: Vec<NodeId>,
    /// Canonical action verbs and `custom:<name>` diagnostics.
    pub actions: Vec<String>,
    /// Present on a text container; text runs are flattened into it and never nodes.
    pub text: Option<TextData>,
    pub props: NodeProps,
    /// The author-provided DOM/HTML id, only when the source has one.
    pub accessible_id: Option<String>,
}

impl NodeUpdate {
    /// A node with only an id, a role name and empty optional fields.
    pub fn new(id: NodeId, role: &str) -> NodeUpdate {
        NodeUpdate {
            id,
            role: role.to_owned(),
            states: 0,
            unknown_state_names: 0,
            label: None,
            description: None,
            value: None,
            bounds: None,
            children: Vec::new(),
            actions: Vec::new(),
            text: None,
            props: NodeProps::default(),
            accessible_id: None,
        }
    }
}

impl fmt::Debug for NodeUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeUpdate")
            .field("id", &self.id)
            .field("role_chars", &self.role.chars().count())
            .field("states", &format_args!("{:#x}", self.states))
            .field("unknown_state_names", &self.unknown_state_names)
            .field(
                "label_chars",
                &self.label.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "description_chars",
                &self.description.as_ref().map(|s| s.chars().count()),
            )
            .field("value", &self.value)
            .field("bounds", &self.bounds)
            .field("children", &self.children)
            .field("actions", &self.actions.len())
            .field("text", &self.text)
            .field("props", &self.props)
            .field(
                "accessible_id_chars",
                &self.accessible_id.as_ref().map(|s| s.chars().count()),
            )
            .finish()
    }
}

/// Toplevel window geometry in global logical pixels and its title (untrusted text).
#[derive(Clone, PartialEq)]
pub struct WindowInfo {
    pub title: String,
    pub origin: (f64, f64),
    pub size: (f64, f64),
    pub active: bool,
}

impl fmt::Debug for WindowInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowInfo")
            .field("title_chars", &self.title.chars().count())
            .field("origin", &self.origin)
            .field("size", &self.size)
            .field("active", &self.active)
            .finish()
    }
}

/// Tree metadata. Required on the first update of a tree; may repeat metadata later.
#[derive(Clone, PartialEq)]
pub struct TreeInfo {
    pub id: TreeId,
    pub root: NodeId,
    /// Self-reported claim, untrusted (display/privacy matcher only).
    pub app_name: Option<String>,
    /// Self-reported claim, untrusted (profile hint and web-engine hint).
    pub toolkit: Option<String>,
    pub window: Option<WindowInfo>,
    /// Physical px per logical px; default 1.0; finite in `[0.1, 16]`.
    pub scale: Option<f64>,
    /// True: `nodes` is the complete tree; unreferenced nodes are removed.
    pub full: bool,
}

impl fmt::Debug for TreeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeInfo")
            .field("id", &self.id)
            .field("root", &self.root)
            .field(
                "app_name_chars",
                &self.app_name.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "toolkit_chars",
                &self.toolkit.as_ref().map(|s| s.chars().count()),
            )
            .field("window", &self.window)
            .field("scale", &self.scale)
            .field("full", &self.full)
            .finish()
    }
}

/// One tree update frame: complete node records, the tree's focus and optional early tombstones.
///
/// `tree` names the target tree. It is required on the first update of a tree; once a tree is
/// active, a later update of the same tree may omit it (the state's active tree receives it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeUpdate {
    pub tree: Option<TreeInfo>,
    pub nodes: Vec<NodeUpdate>,
    /// `Some(node)` = this tree's focused node; `None` = this tree has no focus.
    pub focus: Option<NodeId>,
    /// Optional early tombstone; unreachable nodes are removed too.
    pub removed: Vec<NodeId>,
}

impl TreeUpdate {
    /// An update targeting `tree` with no nodes.
    pub fn new(tree: Option<TreeInfo>, nodes: Vec<NodeUpdate>) -> TreeUpdate {
        TreeUpdate {
            tree,
            nodes,
            focus: None,
            removed: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Limits (V-1, V-2, V-6, V-7 and the string caps of section 4.2)
// ---------------------------------------------------------------------------------------------

/// Fixed memory/size bounds of contract v1 (ADR-0014 section 4.3 and 4.2). Tests may lower them.
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    /// V-1: maximum encoded frame payload in bytes (64 MiB).
    pub max_frame_bytes: usize,
    /// V-1: maximum `nodes` records in one update.
    pub max_update_nodes: usize,
    /// V-1: maximum live nodes in one tree.
    pub max_tree_nodes: usize,
    /// Maximum live trees in one application scope.
    pub max_trees: usize,
    /// Maximum live nodes across every tree of one application scope.
    pub max_total_nodes: usize,
    /// Maximum live text bytes across every tree of one application scope.
    pub max_total_text_bytes: usize,
    /// V-1: maximum reachable depth from the root.
    pub max_depth: usize,
    pub max_label_bytes: usize,
    pub max_description_bytes: usize,
    pub max_value_text_bytes: usize,
    pub max_role_description_bytes: usize,
    pub max_accessible_id_bytes: usize,
    pub max_role_bytes: usize,
    pub max_action_bytes: usize,
    pub max_actions_per_node: usize,
    pub max_keyshortcut_bytes: usize,
    pub max_placeholder_bytes: usize,
    pub max_window_string_bytes: usize,
    /// Cap for a container's flattened text (frame bound is the outer guard).
    pub max_text_bytes: usize,
    pub max_text_lines: usize,
    pub max_selections: usize,
    /// V-2: minimum scale.
    pub min_scale: f64,
    /// V-2: maximum scale.
    pub max_scale: f64,
    /// V-2: window origin/size coordinate magnitude bound (±1e7).
    pub max_window_coord: f64,
    /// V-6: bounds magnitude bound (2^30).
    pub max_bounds: f64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_frame_bytes: 64 * 1024 * 1024,
            max_update_nodes: 200_000,
            max_tree_nodes: 500_000,
            max_trees: 32,
            max_total_nodes: 500_000,
            max_total_text_bytes: 64 * 1024 * 1024,
            max_depth: 512,
            max_label_bytes: 1024,
            max_description_bytes: 1024,
            max_value_text_bytes: 1024,
            max_role_description_bytes: 64,
            max_accessible_id_bytes: 256,
            max_role_bytes: 64,
            max_action_bytes: 64,
            max_actions_per_node: 256,
            max_keyshortcut_bytes: 1024,
            max_placeholder_bytes: 1024,
            max_window_string_bytes: 1024,
            max_text_bytes: 16 * 1024 * 1024,
            max_text_lines: 10_000,
            max_selections: 1024,
            min_scale: 0.1,
            max_scale: 16.0,
            max_window_coord: 1.0e7,
            max_bounds: 1_073_741_824.0,
        }
    }
}

/// The declared capability flags of the AccessKit-tree source (ADR-0014 section 6.1). The core
/// reads them as data; capability flags never gate core invariants.
#[allow(clippy::struct_excessive_bools)] // independent capability flags of ADR-0014 section 6.1
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AccessKitCaps {
    pub full_update: bool,
    pub incremental: bool,
    pub bounds: bool,
    pub actions: bool,
    pub text: bool,
    pub value: bool,
    pub selection: bool,
    pub live: bool,
    pub accessible_id: bool,
    /// X-10 private-window detection; false in 0.5 (fail-closed in the core).
    pub private_window_detection: bool,
}

/// X-10 capability constant: AccessKit has no private-window detection in 0.5.
pub const PRIVATE_WINDOW_DETECTION: bool = false;

impl Default for AccessKitCaps {
    fn default() -> AccessKitCaps {
        AccessKitCaps {
            full_update: true,
            incremental: true,
            bounds: true,
            actions: true,
            text: true,
            value: true,
            selection: true,
            live: true,
            accessible_id: true,
            private_window_detection: PRIVATE_WINDOW_DETECTION,
        }
    }
}
