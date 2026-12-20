// SPDX-License-Identifier: GPL-3.0-or-later
//! Public graph seam types (ADR-0035 §2.10, GV-1..GV-5) and the neutral node provider.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use gorca_model::{DocId, Epoch, NodeKey};

use crate::hash;

/// Maximum number of path steps kept in a [`StablePath`] (GV-1).
pub const STABLE_PATH_MAX_DEPTH: usize = 12;
/// Default node limit of one snapshot (`GraphLimits::default`).
pub const DEFAULT_MAX_NODES: usize = 50_000;
/// Maximum number of bounds-bearing nodes considered for geometric edges per snapshot
/// ("viewport-sized work only").
pub const GEOMETRY_NODE_LIMIT: usize = 512;

/// Toolkit class codes carried in [`NodeFeatures::toolkit`]. The value comes from the
/// connector-reported toolkit string, never from a guess about the application.
pub const TOOLKIT_UNKNOWN: u8 = 0;
pub const TOOLKIT_GTK: u8 = 1;
pub const TOOLKIT_QT: u8 = 2;
pub const TOOLKIT_GECKO: u8 = 3;
pub const TOOLKIT_BLINK: u8 = 4;
pub const TOOLKIT_VTE: u8 = 5;
pub const TOOLKIT_SHELL: u8 = 6;
pub const TOOLKIT_OTHER: u8 = 255;

/// Map a connector-reported toolkit name (`AppInfo::toolkit`) to a [`NodeFeatures`] code.
pub fn toolkit_code(reported: &str) -> u8 {
    let t = reported.trim().to_ascii_lowercase();
    if t.is_empty() || t == "unknown" {
        return TOOLKIT_UNKNOWN;
    }
    if t.starts_with("gtk") {
        TOOLKIT_GTK
    } else if t.starts_with("qt") {
        TOOLKIT_QT
    } else if t == "gecko" || t.contains("gecko") {
        TOOLKIT_GECKO
    } else if t.starts_with("chrom") || t.contains("blink") {
        TOOLKIT_BLINK
    } else if t.starts_with("vte") {
        TOOLKIT_VTE
    } else if t == "st" || t == "shell" || t == "gnome-shell" {
        TOOLKIT_SHELL
    } else {
        TOOLKIT_OTHER
    }
}

/// Stable application identity: the desktop id when known, else the verified executable
/// basename, else the reported application name (GV-1). Hashed with a fixed domain so it is
/// equal across gorca restarts; it carries no user text.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
#[repr(transparent)]
pub struct AppStableId(u64);

fn non_empty(s: Option<&str>) -> Option<&str> {
    let s = s?.trim();
    (!s.is_empty()).then_some(s)
}

impl AppStableId {
    /// Build the identity from the environment's facts. The first non-empty of `desktop_id`,
    /// then `exe` (its path basename, keeping `flatpak:`/`snap:` prefixes), then `app_name`.
    pub fn from_identity(desktop_id: Option<&str>, exe: Option<&str>, app_name: &str) -> Self {
        let chosen = non_empty(desktop_id)
            .or_else(|| non_empty(exe).map(|e| e.rsplit('/').next().unwrap_or(e)))
            .or_else(|| non_empty(Some(app_name)));
        match chosen {
            Some(s) => Self::from_name(s),
            None => Self::default(),
        }
    }

    /// Identity of an explicit stable string (tests, simple adapters).
    pub fn from_name(s: &str) -> Self {
        Self(hash::stable_tagged(1, b"app", s.as_bytes()))
    }

    pub const fn from_u64(v: u64) -> Self {
        Self(v)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Surface signature of a snapshot root (GV-1): app, root role code and the persistent-keyed
/// name hash. The name hash is `0` for a redacted/secret surface.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(C)]
pub struct SurfaceSig {
    pub app: AppStableId,
    pub role: u16,
    pub name_hash: u64,
}

/// One path step (GV-1): role code, index among same-role siblings, and the persistent-keyed
/// name hash (`0` for a step below a secret/redacted node or a redacted node itself).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(C)]
pub struct StableStep {
    pub role: u16,
    pub index: u16,
    pub name_hash: u32,
}

/// Stable path of one node, computed in O(depth) from the current tree (GV-1). `steps[..depth]`
/// is the root-down path below the surface root, capped at [`STABLE_PATH_MAX_DEPTH`] (a deeper
/// node keeps its first 12 steps). `depth` is saturated at `u8::MAX`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct StablePath {
    pub app: AppStableId,
    pub surface: SurfaceSig,
    pub depth: u8,
    pub steps: [StableStep; STABLE_PATH_MAX_DEPTH],
}

/// Fixed per-node feature record (ADR-0035 §2.10, GV-2), target <= 64 bytes inline.
///
/// `flags` packs structural and semantic state: bits 0..=6 are `StructFlags`, bit 7 is the
/// "states were read" bit, bits 8..=15 are selected `SemFlags` bits (see [`pack_flags`]).
///
/// For a redacted record (secret node or ancestor, X-5 sensitive app, terminal content with
/// X-7 off, or an X-11 obvious-secret line) `redacted` is true and every hash and length is
/// zero; role and structure remain.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(C)]
pub struct NodeFeatures {
    pub role: u16,
    /// Packed `StructFlags`/`SemFlags` bitset ([`pack_flags`]).
    pub flags: u16,
    pub depth: u8,
    pub toolkit: u8,
    pub redacted: bool,
    pub sibling_index: u16,
    pub child_count: u16,
    pub name_len: u16,
    pub desc_len: u16,
    pub text_len: u32,
    pub app_class: u32,
    pub sem_rev: u32,
    /// Surface-relative `[x, y, w, h]`, only when the mirror already carried bounds. No IPC.
    pub bounds: Option<[i16; 4]>,
    pub name_hash: u64,
    pub desc_hash: u64,
    /// Per-run keyed hash of the node's [`StablePath`].
    pub stable_hash: u64,
}

const _: () = assert!(std::mem::size_of::<NodeFeatures>() <= 64);

/// Pack structural and semantic bits into [`NodeFeatures::flags`].
///
/// Bits 0..=6 copy `StructFlags`; bit 7 is `struct_known`; bits 8..=15 are a fixed selection
/// of `SemFlags`: required, read-only, busy, modal, editable, visited, has-error-message and
/// synthetic.
pub fn pack_flags(struct_flags: u8, struct_known: bool, sem_flags: u32) -> u16 {
    let mut out = u16::from(struct_flags & 0x7f);
    if struct_known {
        out |= 1 << 7;
    }
    let map = [
        (gorca_model::sem::SemFlags::REQUIRED, 8u16),
        (gorca_model::sem::SemFlags::READ_ONLY, 9),
        (gorca_model::sem::SemFlags::BUSY, 10),
        (gorca_model::sem::SemFlags::MODAL, 11),
        (gorca_model::sem::SemFlags::EDITABLE, 12),
        (gorca_model::sem::SemFlags::VISITED, 13),
        (gorca_model::sem::SemFlags::HAS_ERROR_MESSAGE, 14),
        (gorca_model::sem::SemFlags::SYNTHETIC, 15),
    ];
    let sf = gorca_model::sem::SemFlags::from_bits_truncate(sem_flags);
    for (flag, bit) in map {
        if sf.contains(flag) {
            out |= 1 << bit;
        }
    }
    out
}

/// Edge kinds of a [`GraphSnapshot`] (GV-3).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
#[repr(u8)]
pub enum EdgeKind {
    #[default]
    Child = 0,
    FlowNext = 1,
    LabelledBy = 2,
    DescribedBy = 3,
    Controls = 4,
    FlowsTo = 5,
    GeomBelow = 6,
    GeomRightOf = 7,
}

impl EdgeKind {
    /// Stable JSONL name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Child => "child",
            Self::FlowNext => "flow_next",
            Self::LabelledBy => "labelled_by",
            Self::DescribedBy => "described_by",
            Self::Controls => "controls",
            Self::FlowsTo => "flows_to",
            Self::GeomBelow => "geom_below",
            Self::GeomRightOf => "geom_right_of",
        }
    }

    /// Stable ordinal used for deterministic edge sorting.
    pub const fn ordinal(self) -> u8 {
        self as u8
    }
}

/// Scope of one snapshot (GV-3).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum GraphScope {
    /// Native mirror subtree rooted at a surface node.
    Surface(NodeKey),
    /// One web document snapshot.
    Document(DocId),
    /// All current surfaces joined under the synthetic desktop scope.
    Desktop,
}

/// Caller-supplied bounds of one snapshot build.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GraphLimits {
    /// Maximum nodes in pre-order; over it the snapshot is truncated deterministically.
    pub max_nodes: usize,
    /// Include `GeomBelow`/`GeomRightOf` edges from bounds that the mirror already carries.
    pub include_geometry: bool,
}

impl Default for GraphLimits {
    fn default() -> Self {
        Self {
            max_nodes: DEFAULT_MAX_NODES,
            include_geometry: true,
        }
    }
}

/// Immutable read-only snapshot (GV-3). The graph is stored as CSR: node `i` has targets
/// `edge_targets[edge_offsets[i]..edge_offsets[i+1]]` with matching kinds in `edge_kinds`.
/// Edges are sorted by `(from, to, kind)` and deduplicated.
#[derive(Clone, Debug)]
pub struct GraphSnapshot {
    pub scope: GraphScope,
    pub built_at: Instant,
    pub epoch: Epoch,
    pub revision: u64,
    pub nodes: std::sync::Arc<[NodeFeatures]>,
    /// CSR offsets; length `nodes.len() + 1`, `edge_offsets[0] == 0`.
    pub edge_offsets: std::sync::Arc<[u32]>,
    pub edge_targets: std::sync::Arc<[u32]>,
    pub edge_kinds: std::sync::Arc<[EdgeKind]>,
    /// True when the caller's `max_nodes` cut the snapshot at a deterministic pre-order
    /// boundary.
    pub truncated: bool,
}

impl GraphSnapshot {
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edge_targets.len()
    }

    /// Outgoing edges of node `index` (empty for an out-of-range index).
    pub fn edges_of(&self, index: u32) -> impl Iterator<Item = (u32, EdgeKind)> + '_ {
        let i = index as usize;
        let (lo, hi) = if i + 1 < self.edge_offsets.len() {
            (
                self.edge_offsets[i] as usize,
                self.edge_offsets[i + 1] as usize,
            )
        } else {
            (0, 0)
        };
        self.edge_targets[lo..hi]
            .iter()
            .zip(&self.edge_kinds[lo..hi])
            .map(|(t, k)| (*t, *k))
    }

    /// Structural equality ignoring `built_at` (determinism checks).
    pub fn same_content(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.epoch == other.epoch
            && self.revision == other.revision
            && self.truncated == other.truncated
            && self.nodes == other.nodes
            && self.edge_offsets == other.edge_offsets
            && self.edge_targets == other.edge_targets
            && self.edge_kinds == other.edge_kinds
    }
}

/// Application-level graph metadata attached by an adapter (GV-2/GV-5).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GraphMeta {
    pub app: AppStableId,
    /// Connector-reported toolkit code ([`toolkit_code`]).
    pub toolkit: u8,
    /// The application matches the X-5 sensitive-app denylist.
    pub app_sensitive: bool,
}

impl GraphMeta {
    pub fn new(app: AppStableId, toolkit: u8, app_sensitive: bool) -> Self {
        Self {
            app,
            toolkit,
            app_sensitive,
        }
    }

    /// Metadata derived from a connector application description.
    pub fn from_app_info(info: &gorca_model::AppInfo, app_sensitive: bool) -> Self {
        Self {
            app: AppStableId::from_identity(None, info.exe.as_deref(), &info.app_name),
            toolkit: toolkit_code(&info.toolkit),
            app_sensitive,
        }
    }
}

/// Privacy switches of one graph build (GV-5).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Privacy {
    /// X-5: every record and path step of the application is redacted.
    pub app_sensitive: bool,
    /// X-7 user toggle: terminal content is content-eligible (still X-11 filtered) when on.
    /// Default off: terminal nodes are redacted.
    pub terminal_content_allowed: bool,
}

/// Borrowed metadata of one node handed to the builder by a [`NodeProvider`]. Text is used only
/// for lengths and X-11 detection and is never stored in a snapshot.
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeInfo<'a> {
    /// `SemRole` code.
    pub role: u16,
    /// Raw `SemFlags` bits (packed by [`pack_flags`]).
    pub sem_flags: u32,
    /// Raw `StructFlags` bits.
    pub struct_flags: u8,
    pub struct_known: bool,
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub text: Option<&'a str>,
    /// Surface-relative `[x, y, w, h]` when the mirror already carries bounds.
    pub bounds: Option<[i32; 4]>,
    pub sem_rev: u32,
    /// Explicit secret mark (password field, X-5/X-6, source `SECRET`).
    pub secret: bool,
}

/// Neutral read-only view of a tree that the builder turns into a [`GraphSnapshot`]
/// (mirror, document mirror or desktop). No method performs IPC.
pub trait NodeProvider {
    /// Node identifier used by this provider (e.g. `NodeKey`, `DocNodeId`).
    type Id: Copy + Eq + std::hash::Hash + fmt::Debug;

    /// Root of the snapshot (the surface node or document root).
    fn root(&self) -> Option<Self::Id>;

    /// Visit the children of `id` in tree order (missing/evicted children are skipped).
    fn children(&self, id: Self::Id, f: &mut dyn FnMut(Self::Id));

    /// Number of children (saturated to `u16`); may include children not visited because the
    /// mirror does not carry their snapshots.
    fn child_count(&self, id: Self::Id) -> u16;

    /// Parent in the tree; `None` for the root (and for a node whose parent is unknown).
    fn parent(&self, id: Self::Id) -> Option<Self::Id>;

    /// Index among same-role siblings (0 for the root).
    fn sibling_index(&self, id: Self::Id) -> u16;

    /// Visit the node's metadata; returns `false` when the node is gone.
    fn with_info(&self, id: Self::Id, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool;

    /// The node's role code only (used for same-role sibling counting). Adapters override it
    /// when a cheaper path exists; the default goes through [`NodeProvider::with_info`].
    fn role(&self, id: Self::Id) -> Option<u16> {
        let mut role = None;
        if self.with_info(id, &mut |info| role = Some(info.role)) {
            role
        } else {
            None
        }
    }

    /// Visit relation edges of `id` using the graph edge kinds (`LabelledBy`, `DescribedBy`,
    /// `Controls`, `FlowsTo`). Targets outside the snapshot are ignored by the builder.
    fn relations(&self, id: Self::Id, f: &mut dyn FnMut(EdgeKind, Self::Id));

    /// Stably identify the application (GV-1).
    fn app(&self) -> AppStableId;

    /// Connector-reported toolkit code ([`toolkit_code`]).
    fn toolkit(&self) -> u8;

    /// Privacy switches; the default is conservative (not X-5, terminal content off).
    fn privacy(&self) -> Privacy {
        Privacy::default()
    }

    /// Nodes covered by the pre-order X-11 obvious-secret stream (the same stream the snapshot
    /// builder feeds: root first, depth-first in `children` order, fields name, description,
    /// text). [`StablePath::of`] consults this set so a prompt/PEM window carried across
    /// siblings redacts the covered steps and their subtrees exactly like the snapshot.
    ///
    /// The default replays the pre-order stream over the tree. Adapters with a revision-keyed
    /// cache override it to stay O(1) per query; the set depends only on tree content, not on
    /// privacy switches or graph metadata.
    fn x11_covered(&self) -> Arc<HashSet<Self::Id>> {
        Arc::new(crate::privacy::x11_covered_ids(self))
    }

    /// Adapter revision (mirror or document revision).
    fn revision(&self) -> u64;
}
