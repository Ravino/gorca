// SPDX-License-Identifier: GPL-3.0-or-later
//! The flat-review line model (ADR-0006 3, 6, ADR-0035 2.2): an immutable `Arc<LineModel>` per
//! surface, the [`ReviewLines`] interface shared by all four sources, and the lazy
//! [`ReviewModel`] skeleton (Document/Text stubs until S-12/S-13).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gorca_doc::web::DocRead;
#[cfg(test)]
use gorca_doc::web::WebDoc;
use gorca_model::{AppId, DocId, DocNodeId, NodeKey, Rect, TextLine};
use smallvec::SmallVec;

use super::cursor::ModelId;

pub use super::document::DocModel;
pub use super::text::TextModel;

/// Hostile-input bounds of ADR-0006 6.8 and 5.3.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ReviewLimits {
    /// Nodes visited by one model build.
    pub nodes_per_build: usize,
    /// Zones per model.
    pub zones: usize,
    /// Text bytes per model.
    pub text_bytes: usize,
    /// `VisibleLines` per text node.
    pub lines_per_node: u16,
    pub bytes_per_node: u32,
    /// Nodes visited by one object-navigation step (OB-1).
    pub nav_visits: usize,
    /// Layout descent depth of one step (OB-2).
    pub nav_depth: usize,
    /// Suspensions of one step (OB-3).
    pub nav_suspensions: u8,
    /// Reviews fetches in flight per app.
    pub in_flight: usize,
}

impl Default for ReviewLimits {
    fn default() -> Self {
        Self {
            nodes_per_build: 4_096,
            zones: 2_048,
            text_bytes: 512 * 1024,
            lines_per_node: 200,
            bytes_per_node: 64 * 1024,
            nav_visits: 512,
            nav_depth: 32,
            nav_suspensions: 3,
            in_flight: 8,
        }
    }
}

/// Why a model is not the whole surface.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TruncWhy {
    NodeCap,
    ZoneCap,
    TextCap,
    Deadline,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Completeness {
    Complete,
    Truncated(TruncWhy),
    /// More than half of the zones have no extents: one line per zone in tree order (GX-2).
    GeometryFallback,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LineSource {
    Geometry,
    Terminal,
    Document,
    /// Object review over a whole text node (`TextQuery::AtOffset`, ADR-0035 2.4; S-13).
    Text,
}

/// The target of a zone, flat position anchor or `by_node` index (ADR-0035 2.1). It is the
/// navigable [`super::cursor::ReviewNode`] without the desktop root, which has no line model.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum ZoneTarget {
    /// A node of the application mirror.
    Node(NodeKey),
    /// A node of a web document mirror.
    Doc { doc: DocId, node: DocNodeId },
}

impl ZoneTarget {
    /// The native mirror key, if this target is a mirror node.
    pub const fn node(self) -> Option<NodeKey> {
        match self {
            Self::Node(k) => Some(k),
            Self::Doc { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ZoneKind {
    /// A visual line of a text node; `src` is its scalar range in the node's text.
    Text { src: Range<u32> },
    /// A whole object: name, value, role word.
    Object,
    /// The name of a container, spoken before its content (rule 3).
    Name,
}

#[derive(Clone, Debug)]
pub struct Zone {
    pub node: ZoneTarget,
    pub kind: ZoneKind,
    /// What is spoken for this zone.
    pub text: Arc<str>,
    /// Surface-relative; `None` = synthetic placement (GX-1).
    pub rect: Option<Rect>,
    /// The node's accessible name, for object zones (label elision, rule 4).
    pub name: Option<Arc<str>>,
    /// The zone is the text of a label: dropped when a control on its line carries the same name.
    pub label_like: bool,
}

impl Zone {
    pub fn src_start(&self) -> u32 {
        match &self.kind {
            ZoneKind::Text { src } => src.start,
            ZoneKind::Object | ZoneKind::Name => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Line {
    pub zones: Range<u32>,
    pub top: i32,
    pub bottom: i32,
    /// The zone texts joined by a single space (CL-4); "blank" is applied at speech time.
    pub text: Arc<str>,
}

/// One line as any of the four review sources presents it (ADR-0035 2.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineView {
    /// The line's text (zones joined by a space, CL-4).
    pub text: Arc<str>,
    /// Zones on the line.
    pub zones: u16,
    pub top: i32,
    pub bottom: i32,
}

/// The zone at a scalar position of a line, as the [`ReviewLines`] interface reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ZoneRef {
    pub target: ZoneTarget,
    pub kind: ZoneKind,
    pub text: Arc<str>,
    /// Zone index within the line.
    pub zone: u16,
    /// Scalar offset inside the zone text.
    pub offset: u32,
}

impl ZoneRef {
    pub fn src_start(&self) -> u32 {
        match &self.kind {
            ZoneKind::Text { src } => src.start,
            ZoneKind::Object | ZoneKind::Name => 0,
        }
    }
}

/// Where a zone target sits in the model: line and zone within the line.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LineRef {
    pub line: u32,
    pub zone: u16,
}

/// The flat text a find runs over (ADR-0034 2.5, ADR-0035 2.2).
#[derive(Clone, Debug)]
pub enum SearchRef {
    /// Lines already in memory (Geometry, Terminal, and the Text window).
    Fixed {
        source: LineSource,
        lines: Arc<[Arc<str>]>,
    },
    /// A live document snapshot, read lazily inside `DocRead::with` (ADR-0035 2.3; S-12).
    Doc {
        doc: DocId,
        read: DocRead,
        revision: u64,
    },
}

impl SearchRef {
    pub fn source(&self) -> LineSource {
        match self {
            Self::Fixed { source, .. } => *source,
            Self::Doc { .. } => LineSource::Document,
        }
    }

    pub fn line_count(&self) -> usize {
        match self {
            Self::Fixed { lines, .. } => lines.len(),
            Self::Doc { read, .. } => read.with(|d| {
                // An empty document has no lines (DocModel total_lines), even though the
                // document snapshot still reports its single empty line.
                if d.text_len() == 0 {
                    0
                } else {
                    usize::try_from(d.line_count()).unwrap_or(usize::MAX)
                }
            }),
        }
    }

    /// Put line `line` (0-based) into `out`, cleared first; `false` when out of range.
    pub fn read_line(&self, line: u32, out: &mut String) -> bool {
        out.clear();
        match self {
            Self::Fixed { lines, .. } => {
                let Some(text) = usize::try_from(line).ok().and_then(|i| lines.get(i)) else {
                    return false;
                };
                out.push_str(text);
                true
            }
            Self::Doc { read, revision, .. } => read.with(|d| {
                // A line from a different document revision is not the line find searched.
                if d.revision() != *revision || d.text_len() == 0 {
                    return false;
                }
                let Some(start) = d.line_start(line) else {
                    return false;
                };
                let (s, e) = d.line_range(start);
                // A secret field's text is never part of the search surface (ADR-0035
                // 2.3, X-5/X-6): `text_in` masks it with bullets and leaves other text alone.
                out.push_str(&crate::speakable::text_in(d, s, e));
                true
            }),
        }
    }
}

/// The one line-source interface every review command works through (ADR-0035 2.2).
pub trait ReviewLines: Send + Sync {
    fn source(&self) -> LineSource;
    /// Known total, or the cached window for Text.
    fn line_count(&self) -> usize;
    /// Text, zones and placement of line `i`; cheap on a hit.
    fn line(&self, i: u32) -> Option<LineView>;
    /// The zone at scalar position `scalar` of line `i`.
    fn zone_at(&self, i: u32, scalar: u32) -> Option<ZoneRef>;
    /// The line and zone of `target`, when the target contributes to the model.
    fn line_of(&self, target: &ZoneTarget) -> Option<LineRef>;
    /// Flat text for find (ADR-0034 2.5).
    fn search_surface(&self) -> Option<SearchRef>;
}

/// The model serving one review cursor (ADR-0035 2.2).
#[derive(Clone, Debug)]
pub enum ReviewModel {
    /// Geometry, Terminal, and the Text window model.
    Fixed(Arc<LineModel>),
    /// Lazy over the live `DocRead`; no long-held snapshot.
    Doc(DocModel),
    /// Lazy `AtOffset` window over one text node.
    Text(TextModel),
}

impl ReviewModel {
    pub fn model_id(&self) -> ModelId {
        match self {
            Self::Fixed(m) => m.id,
            Self::Doc(d) => d.model,
            Self::Text(t) => t.cache,
        }
    }
}

impl ReviewLines for LineModel {
    fn source(&self) -> LineSource {
        self.source
    }

    fn line_count(&self) -> usize {
        self.lines.len()
    }

    fn line(&self, i: u32) -> Option<LineView> {
        let l = self.lines.get(usize::try_from(i).ok()?)?;
        Some(LineView {
            text: Arc::clone(&l.text),
            zones: u16::try_from(l.zones.end.saturating_sub(l.zones.start)).unwrap_or(u16::MAX),
            top: l.top,
            bottom: l.bottom,
        })
    }

    fn zone_at(&self, i: u32, scalar: u32) -> Option<ZoneRef> {
        let zones = self.line_zones(usize::try_from(i).ok()?);
        let mut cur = 0u32;
        for (idx, z) in zones.iter().enumerate() {
            let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
            let end = cur.saturating_add(len);
            if scalar < end || idx + 1 == zones.len() {
                return Some(ZoneRef {
                    target: z.node,
                    kind: z.kind.clone(),
                    text: Arc::clone(&z.text),
                    zone: u16::try_from(idx).ok()?,
                    offset: scalar.saturating_sub(cur).min(len.saturating_sub(1)),
                });
            }
            cur = end.saturating_add(1);
        }
        None
    }

    fn line_of(&self, target: &ZoneTarget) -> Option<LineRef> {
        let first = *self.by_node.get(target)?.first()?;
        let (line, zone) = self.locate(first)?;
        Some(LineRef { line, zone })
    }

    fn search_surface(&self) -> Option<SearchRef> {
        let lines: Vec<Arc<str>> = self.lines.iter().map(|l| Arc::clone(&l.text)).collect();
        Some(SearchRef::Fixed {
            source: self.source,
            lines: Arc::from(lines),
        })
    }
}

impl ReviewLines for ReviewModel {
    fn source(&self) -> LineSource {
        match self {
            Self::Fixed(m) => m.source(),
            Self::Doc(d) => d.source(),
            Self::Text(t) => t.source(),
        }
    }

    fn line_count(&self) -> usize {
        match self {
            Self::Fixed(m) => m.line_count(),
            Self::Doc(d) => d.line_count(),
            Self::Text(t) => t.line_count(),
        }
    }

    fn line(&self, i: u32) -> Option<LineView> {
        match self {
            Self::Fixed(m) => m.line(i),
            Self::Doc(d) => d.line(i),
            Self::Text(t) => t.line(i),
        }
    }

    fn zone_at(&self, i: u32, scalar: u32) -> Option<ZoneRef> {
        match self {
            Self::Fixed(m) => m.zone_at(i, scalar),
            Self::Doc(d) => d.zone_at(i, scalar),
            Self::Text(t) => t.zone_at(i, scalar),
        }
    }

    fn line_of(&self, target: &ZoneTarget) -> Option<LineRef> {
        match self {
            Self::Fixed(m) => m.line_of(target),
            Self::Doc(d) => d.line_of(target),
            Self::Text(t) => t.line_of(target),
        }
    }

    fn search_surface(&self) -> Option<SearchRef> {
        match self {
            Self::Fixed(m) => m.search_surface(),
            Self::Doc(d) => d.search_surface(),
            Self::Text(t) => t.search_surface(),
        }
    }
}

/// What the validity check compares per distinct node (ADR-0006 6.5).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NodeCheck {
    pub node: NodeKey,
    pub hash: u64,
    /// The node's own extents as the app reported them (not a text line's), for RR-1 (F-5).
    pub rect: Option<Rect>,
}

#[derive(Debug)]
pub struct LineModel {
    pub id: ModelId,
    pub app: AppId,
    pub surface: NodeKey,
    pub source: LineSource,
    pub lines: Box<[Line]>,
    pub zones: Box<[Zone]>,
    pub by_node: HashMap<ZoneTarget, SmallVec<[u32; 2]>>,
    /// One entry per distinct node that contributed a zone.
    pub checks: Box<[NodeCheck]>,
    /// The visible lines of each text node, for incremental refreshes.
    pub texts: HashMap<NodeKey, Arc<[TextLine]>>,
    /// `MirrorRead::revision()` when the build read the mirror.
    pub built_rev: u64,
    pub built_at: Instant,
    pub completeness: Completeness,
    /// The rectangle text lines were asked for; revalidation uses the same one (F-5).
    pub clip: Rect,
    /// Whether every zone node was a live mirror snapshot when the model was built (a
    /// mirror-sourced model). A zone that reads `Miss`/`Gone` later was evicted or tombstoned
    /// after its plaintext was cached, so the cached text of that zone fails closed (R9-M1).
    /// Pure and synthetic builders start `false`: a never-mirrored zone carries no secret
    /// evidence and keeps speaking (BUG-C).
    pub mirror_backed: bool,
    /// The line the caret is on, for a model of a screen that has one (a terminal, LS-1):
    /// where flat review starts.
    pub focus_line: Option<u32>,
    /// Terminal screen rows classified secret by the X-11 filter carried across screen updates
    /// (fail-closed lookback, S4). One flag per line; `None` for non-terminal models, where
    /// projection classifies from the model's own top.
    pub secret_lines: Option<Box<[bool]>>,
    /// Flat scalar offset where each line's text starts (`line` text followed by one newline):
    /// built once with the model so find origin/validation never walks all earlier lines.
    pub(crate) flat_starts: Box<[u32]>,
}

/// Prefix flat scalar offsets of `lines`: each line is `text` followed by one newline.
pub(crate) fn flat_line_starts(lines: &[Line]) -> Box<[u32]> {
    let mut out = Vec::with_capacity(lines.len());
    let mut acc = 0u32;
    for line in lines {
        out.push(acc);
        let len = u32::try_from(line.text.chars().count()).unwrap_or(u32::MAX);
        acc = acc.saturating_add(len).saturating_add(1);
    }
    out.into_boxed_slice()
}

static NEXT_MODEL: AtomicU64 = AtomicU64::new(1);

/// A fresh process-unique model id.
pub fn next_model_id() -> ModelId {
    ModelId(NEXT_MODEL.fetch_add(1, Ordering::Relaxed))
}

impl LineModel {
    /// The zones of `line`.
    pub fn line_zones(&self, line: usize) -> &[Zone] {
        let Some(l) = self.lines.get(line) else {
            return &[];
        };
        self.zones
            .get(l.zones.start as usize..l.zones.end as usize)
            .unwrap_or(&[])
    }

    /// Whether `node` contributes a zone to the model.
    pub fn contains_node(&self, node: NodeKey) -> bool {
        self.by_node.contains_key(&ZoneTarget::Node(node))
    }

    /// Flat scalar offset where `line` starts in the review coordinate.
    pub fn flat_line_start(&self, line: usize) -> Option<u32> {
        self.flat_starts.get(line).copied()
    }

    /// Line index and zone index within the line of the global zone `z`.
    pub fn locate(&self, z: u32) -> Option<(u32, u16)> {
        let idx = self
            .lines
            .partition_point(|l| l.zones.end <= z)
            .min(self.lines.len());
        let l = self.lines.get(idx)?;
        if !l.zones.contains(&z) {
            return None;
        }
        let line = u32::try_from(idx).ok()?;
        let zone = u16::try_from(z - l.zones.start).ok()?;
        Some((line, zone))
    }

    /// The extents recorded for `node` when the model was built.
    pub fn node_rect(&self, node: NodeKey) -> Option<Rect> {
        let i = self.checks.binary_search_by_key(&node, |c| c.node).ok()?;
        self.checks.get(i)?.rect
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Approximate footprint for the `RI-4` counters.
    pub fn bytes(&self) -> usize {
        let z: usize = self
            .zones
            .iter()
            .map(|z| std::mem::size_of::<Zone>() + z.text.len())
            .sum();
        let l: usize = self
            .lines
            .iter()
            .map(|l| std::mem::size_of::<Line>() + l.text.len())
            .sum();
        z + l
            + self.checks.len() * std::mem::size_of::<NodeCheck>()
            + self.by_node.len() * 48
            + self
                .texts
                .values()
                .map(|t| t.iter().map(|x| x.text.len() + 48).sum::<usize>())
                .sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use gorca_doc::web::cats::{NodeSpec, SubtreeSpec};
    use gorca_doc::web::{DocOp, channel};
    use gorca_model::sem::SemRole;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey, PropMask, Rect, Role};

    use super::super::cluster::{BuildInput, BuildNode, build_line_model};
    use super::super::collect::testsrc::{key, snap};
    use super::*;

    fn fixed_model() -> LineModel {
        let mut root = snap(1, Role::Window, "W", None, &[2, 3]);
        root.set_bounds(Some(Rect {
            x: 0,
            y: 0,
            w: 400,
            h: 300,
        }));
        root.set_have(root.have() | PropMask::BOUNDS);
        let mut a = snap(2, Role::Button, "Save", Some(1), &[]);
        a.set_bounds(Some(Rect {
            x: 0,
            y: 0,
            w: 60,
            h: 20,
        }));
        a.set_have(a.have() | PropMask::BOUNDS);
        let mut b = snap(3, Role::Button, "Cancel", Some(1), &[]);
        b.set_bounds(Some(Rect {
            x: 80,
            y: 0,
            w: 70,
            h: 20,
        }));
        b.set_have(b.have() | PropMask::BOUNDS);
        let nodes = [root, a, b]
            .into_iter()
            .zip([0u16, 1, 1])
            .map(|(s, depth)| BuildNode {
                snap: Arc::new(s),
                web: false,
                depth,
                lines: None,
            })
            .collect();
        build_line_model(
            &BuildInput {
                app: key(1).app,
                surface: key(1),
                nodes,
                built_rev: 3,
                built_at: Instant::now(),
                truncated: None,
            },
            &ReviewLimits::default(),
        )
    }

    #[test]
    fn the_trait_conformance_suite_holds_for_fixed() {
        let model = fixed_model();
        let lines: &dyn ReviewLines = &model;
        assert_eq!(lines.source(), LineSource::Geometry);
        assert_eq!(lines.line_count(), model.lines.len());
        assert!(!model.is_empty());
        let l0 = lines.line(0).expect("line 0");
        assert_eq!(l0.text, model.lines[0].text);
        assert_eq!(l0.top, model.lines[0].top);
        assert_eq!(l0.bottom, model.lines[0].bottom);
        assert_eq!(
            usize::from(l0.zones),
            model.line_zones(0).len(),
            "zone count matches the line"
        );
        assert!(lines.line(u32::MAX).is_none());

        // Scalar lookup maps within the line's zone-joined text.
        let zs = model.line_zones(0);
        assert!(zs.len() >= 2, "two buttons on one line");
        let z0 = lines.zone_at(0, 0).expect("zone at 0");
        assert_eq!(z0.zone, 0);
        assert_eq!(z0.offset, 0);
        assert_eq!(z0.target, zs[0].node);
        let first_len = u32::try_from(z0.text.chars().count()).unwrap_or(0);
        // The scalar right after the separating space falls into the second zone.
        let z1 = lines
            .zone_at(0, first_len + 1)
            .expect("zone after the space");
        assert_eq!(z1.zone, 1);
        assert_eq!(z1.offset, 0);
        assert_eq!(z1.target, zs[1].node);
        // The last scalar of the line clamps into the last zone.
        let last = lines.zone_at(0, u32::MAX).expect("last zone");
        assert_eq!(usize::from(last.zone), zs.len() - 1);
        assert!(lines.zone_at(99, 0).is_none());

        // Target lookup.
        let lr = lines.line_of(&zs[1].node).expect("target on line 0");
        assert_eq!((lr.line, lr.zone), (0, 1));
        assert!(lines.line_of(&ZoneTarget::Node(key(99))).is_none());

        // The search surface carries the same lines.
        let s = lines.search_surface().expect("fixed search surface");
        assert_eq!(s.source(), LineSource::Geometry);
        assert_eq!(s.line_count(), model.lines.len());
        let mut out = String::new();
        assert!(s.read_line(0, &mut out));
        assert_eq!(out, &*model.lines[0].text);
        assert!(!s.read_line(99, &mut out));
    }

    #[test]
    fn the_review_model_dispatches_the_trait_to_all_three_sources() {
        let fixed = ReviewModel::Fixed(Arc::new(fixed_model()));
        assert_eq!(fixed.source(), LineSource::Geometry);
        assert_eq!(fixed.line_count(), 1);
        assert!(fixed.line(0).is_some());
        let id = fixed.model_id();
        let lines = fixed.search_surface().expect("search");
        assert_eq!(lines.line_count(), 1);

        let (_w, read) = channel(1);
        let doc = ReviewModel::Doc(DocModel::new(
            DocId(1),
            key(1).app,
            key(1),
            read,
            ModelId(id.0 + 100),
        ));
        assert_eq!(doc.source(), LineSource::Document);
        assert_eq!(doc.line_count(), 0);
        assert!(doc.line(0).is_none());
        assert!(matches!(doc.search_surface(), Some(SearchRef::Doc { .. })));

        let text = ReviewModel::Text(TextModel::new(
            key(4),
            key(4).app,
            key(1),
            ModelId(id.0 + 200),
        ));
        assert_eq!(text.source(), LineSource::Text);
        assert_eq!(text.line_count(), 0);
        assert!(text.line(0).is_none());
        let search = text.search_surface().expect("fixed search surface");
        assert_eq!(search.source(), LineSource::Text);
        assert_eq!(search.line_count(), 0);
        assert_eq!(text.model_id(), ModelId(id.0 + 200));
    }

    #[test]
    fn a_doc_model_hooks_the_live_document_lazily_through_doc_read_with() {
        let (mut w, read) = channel(7);
        let app = AppId {
            connector: ConnectorId(1),
            serial: 1,
        };
        let surface = NodeKey {
            app,
            local: LocalId(1),
        };
        let mut m = DocModel::new(DocId(5), app, surface, read, ModelId(9));
        assert!(m.is_valid(), "a new model is at the live revision");
        assert_eq!(m.with_doc(WebDoc::len), 0);
        assert_eq!(m.live_revision(), m.seen_rev);
        // R4-9: an empty document has no search lines even though WebDoc reports one empty line.
        let mut empty_out = String::new();
        let empty_search = m.search_surface().expect("doc search surface");
        assert_eq!(empty_search.line_count(), 0);
        assert!(!empty_search.read_line(0, &mut empty_out));

        let root = SubtreeSpec::leaf(NodeSpec::new(SemRole::DocumentWeb).text("alpha\nbeta"));
        w.apply(DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .expect("insert");
        assert!(
            m.is_valid(),
            "unpublished ops do not change the live document"
        );
        w.publish();

        assert_eq!(m.seen_rev, 0, "the model kept the revision it started at");
        assert_eq!(m.live_revision(), 1, "the published document moved on");
        assert!(!m.is_valid(), "revision equality is the validity rule");
        assert_eq!(m.with_doc(WebDoc::len), 1);

        let search = m.search_surface().expect("doc search surface");
        assert_eq!(search.source(), LineSource::Document);
        assert_eq!(search.line_count(), 2);
        let mut out = String::new();
        // R4-9: a line is read only at the revision the search indexed.
        assert!(!search.read_line(0, &mut out));
        assert!(m.adopt_revision(), "the revision changed");
        assert_eq!(m.seen_rev, 1);
        assert!(m.is_valid());
        assert!(!m.adopt_revision(), "unchanged after adopting");
        let search = m.search_surface().expect("doc search surface");
        assert!(search.read_line(0, &mut out));
        assert_eq!(out, "alpha");
        assert!(search.read_line(1, &mut out));
        assert_eq!(out, "beta");
        assert!(!search.read_line(2, &mut out));
    }
}
