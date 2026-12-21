// SPDX-License-Identifier: GPL-3.0-or-later
//! Object navigation over a web document mirror and across the `WebJoin` boundary
//! (ADR-0035 2.1, 2.6). Every doc-tree move reads the live `WebDoc` inside `DocRead::with`:
//! zero IPC. Native nodes that have no document mirror still walk the fused mirror through
//! [`super::objnav`].

use gorca_doc::web::{Cat, NodeFlags, WebDoc};
use gorca_model::sem::SemRole;
use gorca_model::{DocId, DocNodeId, NodeKey};

use super::ReviewNode;
use super::document::doc_class;
use super::model::ReviewLimits;
use super::objnav::{NavMove, NavSource, PresClass, StepResult, role_class};
use super::objnav::{RoleClass, step as native_step};
use crate::browse::commands::activation_target;
use crate::doc_actor::{DocDirectory, WebJoin};

/// A shared native source is a source (lets the pure walk take `&dyn NavSource`).
impl<T: NavSource + ?Sized> NavSource for &T {
    fn view(&self, k: NodeKey) -> gorca_model::Lookup<gorca_model::NodeView> {
        (**self).view(k)
    }
}

/// Bound on simple-walk loops over hostile documents.
const MAX_WALK: usize = 512;
/// Bound on the focus-target descent.
const FOCUS_SCAN: usize = 256;

/// One effective object of the review tree: a fused mirror node or a document node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum RNode {
    Native(NodeKey),
    Doc { doc: DocId, node: DocNodeId },
}

impl RNode {
    pub(crate) fn review(self) -> ReviewNode {
        match self {
            RNode::Native(k) => ReviewNode::Node(k),
            RNode::Doc { doc, node } => ReviewNode::Doc { doc, node },
        }
    }

    pub(crate) fn of(nav: ReviewNode) -> Option<Self> {
        match nav {
            ReviewNode::Node(k) => Some(RNode::Native(k)),
            ReviewNode::Doc { doc, node } => Some(RNode::Doc { doc, node }),
            ReviewNode::Desktop => None,
        }
    }
}

/// Result of one document-aware object move.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DocStep {
    Found(ReviewNode),
    Empty,
    /// A native fetch is needed (only on the mirror side of the boundary).
    Stop(super::objnav::Stop),
}

/// Everything a document object move reads. No locks are held between calls.
pub(crate) struct WalkCtx<'a> {
    pub dir: &'a dyn NavSource,
    pub docs: &'a DocDirectory,
    pub join: &'a WebJoin,
    pub simple: bool,
    pub buttons: bool,
    pub limits: ReviewLimits,
}

impl WalkCtx<'_> {
    fn doc_class(&self, d: &WebDoc, id: DocNodeId) -> PresClass {
        // `report.virtual_buttons = false` (or the feature gate off) hides a virtual button from
        // object navigation too (ADR-0028 §2.2.1).
        if !self.buttons && crate::vact::vbutton_of(d, id).is_some() {
            return PresClass::Unavailable;
        }
        if self.simple {
            doc_class(d, id)
        } else if d.is_attached(id)
            && !d
                .node(id)
                .is_some_and(|v| v.flags.contains(NodeFlags::HIDDEN))
        {
            PresClass::Content
        } else {
            PresClass::Unavailable
        }
    }

    /// The document a native node stands for, if it has a live mirror. A native node mapped to
    /// the doc root together with the document's transport root is the native document node
    /// (its first child is the doc root); every other joined node is its doc node.
    fn native_doc(&self, key: NodeKey) -> Option<(DocId, DocNodeId, bool)> {
        let (doc, node) = self.join.get(key)?;
        let h = self.docs.get(doc)?;
        let is_root = h.root == key
            || h.read.with(|d| {
                d.root().is_some_and(|r| {
                    r == node && {
                        d.node(r).is_some_and(|v| {
                            v.role == SemRole::DocumentWeb || v.role == SemRole::Document
                        })
                    }
                })
            });
        Some((doc, node, is_root))
    }

    fn native_class(&self, key: NodeKey) -> PresClass {
        match self.dir.view(key) {
            gorca_model::Lookup::Hit(v) => super::objnav::class_of_snapshot(&v.snap, true),
            gorca_model::Lookup::Miss | gorca_model::Lookup::Gone => PresClass::Unavailable,
        }
    }

    fn native_parent(&self, key: NodeKey) -> Result<Option<RNode>, super::objnav::Stop> {
        match native_step(&self.dir, key, NavMove::Parent, self.simple, self.limits) {
            StepResult::Found(k) => Ok(Some(RNode::Native(k))),
            StepResult::Empty | StepResult::Stop(super::objnav::Stop::Cap(_)) => Ok(None),
            StepResult::Stop(s @ super::objnav::Stop::Miss(_)) => Err(s),
        }
    }

    /// Effective parent (one tree edge, not a simple-walk skip).
    fn parent(&self, node: RNode) -> Result<Option<RNode>, super::objnav::Stop> {
        match node {
            RNode::Native(k) => {
                if let Some((doc, doc_node, is_root)) = self.native_doc(k)
                    && !is_root
                {
                    return self.parent(RNode::Doc {
                        doc,
                        node: doc_node,
                    });
                }
                // A native document node may be in the mirror with its doc root as its first
                // child; moving up it walks the browser mirror like any native node.
                self.native_parent(k)
            }
            RNode::Doc { doc, node } => {
                let Some(h) = self.docs.get(doc) else {
                    return Ok(None);
                };
                let res = h.read.with(|d| {
                    if let Some(p) = d.parent(node) {
                        Some(RNode::Doc { doc, node: p })
                    } else {
                        d.root()
                            .filter(|r| *r == node)
                            .map(|_| RNode::Native(h.root))
                    }
                });
                Ok(res)
            }
        }
    }

    fn doc_children(d: &WebDoc, node: DocNodeId) -> Vec<DocNodeId> {
        if d.is_attached(node) {
            d.children(node).collect()
        } else {
            Vec::new()
        }
    }

    fn class(&self, node: RNode) -> PresClass {
        match node {
            RNode::Native(k) => self.native_class(k),
            RNode::Doc { doc, node } => self.docs.get(doc).map_or(PresClass::Unavailable, |h| {
                h.read.with(|d| {
                    if d.is_attached(node) {
                        self.doc_class(d, node)
                    } else {
                        PresClass::Unavailable
                    }
                })
            }),
        }
    }

    // ---- simple walk ----------------------------------------------------------------------

    fn first_content_under(
        &self,
        d: &WebDoc,
        doc: DocId,
        node: DocNodeId,
        depth: usize,
    ) -> Option<RNode> {
        if depth > self.limits.nav_depth {
            return None;
        }
        for c in Self::doc_children(d, node) {
            let n = RNode::Doc { doc, node: c };
            match self.doc_class(d, c) {
                PresClass::Content => return Some(n),
                PresClass::Layout => {
                    if let Some(found) = self.first_content_under(d, doc, c, depth + 1) {
                        return Some(found);
                    }
                }
                PresClass::Unavailable => {}
            }
        }
        None
    }

    fn last_content_under(
        &self,
        d: &WebDoc,
        doc: DocId,
        node: DocNodeId,
        depth: usize,
    ) -> Option<RNode> {
        if depth > self.limits.nav_depth {
            return None;
        }
        for c in Self::doc_children(d, node).into_iter().rev() {
            let n = RNode::Doc { doc, node: c };
            match self.doc_class(d, c) {
                PresClass::Content => return Some(n),
                PresClass::Layout => {
                    if let Some(found) = self.last_content_under(d, doc, c, depth + 1) {
                        return Some(found);
                    }
                }
                PresClass::Unavailable => {}
            }
        }
        None
    }

    fn first_child(&self, node: RNode) -> Result<Option<RNode>, super::objnav::Stop> {
        match node {
            RNode::Native(k) => {
                if let Some((doc, doc_node, is_root)) = self.native_doc(k) {
                    if is_root {
                        // A native document node's first child is the document mirror root.
                        let Some(h) = self.docs.get(doc) else {
                            return Ok(None);
                        };
                        let root = h.read.with(WebDoc::root);
                        if let Some(root) = root {
                            let cls = h.read.with(|d| self.doc_class(d, root));
                            if cls == PresClass::Content || !self.simple {
                                return Ok(Some(RNode::Doc { doc, node: root }));
                            }
                            if let Some(h) = self.docs.get(doc) {
                                let found =
                                    h.read.with(|d| self.first_content_under(d, doc, root, 0));
                                return Ok(found);
                            }
                        }
                        return Ok(None);
                    }
                    // A joined native node is its doc node for the walks.
                    let node = RNode::Doc {
                        doc,
                        node: doc_node,
                    };
                    return self.first_child(node);
                }
                match native_step(&self.dir, k, NavMove::FirstChild, self.simple, self.limits) {
                    StepResult::Found(n) => Ok(Some(RNode::Native(n))),
                    StepResult::Empty | StepResult::Stop(super::objnav::Stop::Cap(_)) => Ok(None),
                    StepResult::Stop(s @ super::objnav::Stop::Miss(_)) => Err(s),
                }
            }
            RNode::Doc { doc, node } => {
                let Some(h) = self.docs.get(doc) else {
                    return Ok(None);
                };
                let found = h.read.with(|d| {
                    if !d.is_attached(node) {
                        return None;
                    }
                    if self.simple {
                        self.first_content_under(d, doc, node, 0)
                    } else {
                        Self::doc_children(d, node)
                            .into_iter()
                            .map(|c| RNode::Doc { doc, node: c })
                            .find(|n| self.class(*n) != PresClass::Unavailable)
                    }
                });
                Ok(found)
            }
        }
    }

    fn simple_parent(&self, node: RNode) -> Result<Option<RNode>, super::objnav::Stop> {
        let mut cur = node;
        for _ in 0..MAX_WALK {
            let Some(p) = self.parent(cur)? else {
                return Ok(None);
            };
            match p {
                RNode::Doc { doc, node } => {
                    let cls = self.docs.get(doc).map_or(PresClass::Unavailable, |h| {
                        h.read.with(|d| {
                            if d.is_attached(node) {
                                self.doc_class(d, node)
                            } else {
                                PresClass::Unavailable
                            }
                        })
                    });
                    if cls == PresClass::Content || !self.simple {
                        return Ok(Some(p));
                    }
                    if cls == PresClass::Unavailable {
                        return Ok(None);
                    }
                    cur = p;
                }
                RNode::Native(k) => {
                    let cls = self.native_class(k);
                    if cls == PresClass::Content || !self.simple {
                        return Ok(Some(p));
                    }
                    if cls == PresClass::Unavailable {
                        return Ok(None);
                    }
                    // A layout native parent climbs through the native walk.
                    return self.native_parent(k);
                }
            }
        }
        Ok(None)
    }

    /// Siblings of a doc node after (`forward`) or before it, within its parent doc node.
    fn doc_siblings(
        &self,
        h: &crate::doc_actor::DocHandle,
        doc: DocId,
        node: DocNodeId,
        forward: bool,
        depth: usize,
    ) -> Option<RNode> {
        let parent = h.read.with(|d| d.parent(node))?;
        let fold = |d: &WebDoc, p: DocNodeId| -> Option<RNode> {
            let kids: Vec<DocNodeId> = Self::doc_children(d, p);
            let i = kids.iter().position(|k| *k == node)?;
            let iter: Box<dyn Iterator<Item = DocNodeId>> = if forward {
                Box::new(kids[i + 1..].iter().copied())
            } else {
                Box::new(kids[..i].iter().rev().copied())
            };
            for s in iter {
                match self.doc_class(d, s) {
                    PresClass::Content => return Some(RNode::Doc { doc, node: s }),
                    PresClass::Layout => {
                        let inner = if forward {
                            self.first_content_under(d, doc, s, depth + 1)
                        } else {
                            self.last_content_under(d, doc, s, depth + 1)
                        };
                        if inner.is_some() {
                            return inner;
                        }
                    }
                    PresClass::Unavailable => {}
                }
            }
            None
        };
        h.read.with(|d| fold(d, parent))
    }

    fn sibling(&self, node: RNode, forward: bool) -> Result<Option<RNode>, super::objnav::Stop> {
        match node {
            RNode::Native(k) => {
                if let Some((doc, doc_node, is_root)) = self.native_doc(k) {
                    if is_root {
                        // Native document node: siblings live in the browser mirror.
                        return match native_step(
                            &self.dir,
                            k,
                            if forward {
                                NavMove::Next
                            } else {
                                NavMove::Prev
                            },
                            self.simple,
                            self.limits,
                        ) {
                            StepResult::Found(n) => Ok(Some(RNode::Native(n))),
                            StepResult::Empty | StepResult::Stop(super::objnav::Stop::Cap(_)) => {
                                Ok(None)
                            }
                            StepResult::Stop(s @ super::objnav::Stop::Miss(_)) => Err(s),
                        };
                    }
                    let _ = doc_node;
                    return self.sibling(
                        RNode::Doc {
                            doc,
                            node: doc_node,
                        },
                        forward,
                    );
                }
                match native_step(
                    &self.dir,
                    k,
                    if forward {
                        NavMove::Next
                    } else {
                        NavMove::Prev
                    },
                    self.simple,
                    self.limits,
                ) {
                    StepResult::Found(n) => Ok(Some(RNode::Native(n))),
                    StepResult::Empty | StepResult::Stop(super::objnav::Stop::Cap(_)) => Ok(None),
                    StepResult::Stop(s @ super::objnav::Stop::Miss(_)) => Err(s),
                }
            }
            RNode::Doc { doc, node } => {
                let Some(h) = self.docs.get(doc) else {
                    return Ok(None);
                };
                let mut cur = RNode::Doc { doc, node };
                for _ in 0..(self.limits.nav_depth * 4).max(4) {
                    let RNode::Doc { doc: cd, node: cn } = cur else {
                        return Ok(None);
                    };
                    let (cur_handle, is_root) = {
                        let Some(hd) = self.docs.get(cd) else {
                            return Ok(None);
                        };
                        let is_root = hd
                            .read
                            .with(|d| d.parent(cn).is_none() && d.root() == Some(cn));
                        (hd, is_root)
                    };
                    if is_root {
                        // Under the native document node the doc root has no doc sibling;
                        // effective sibling moves go to the native parent.
                        return Ok(None);
                    }
                    if let Some(s) = self.doc_siblings(&cur_handle, cd, cn, forward, 0) {
                        return Ok(Some(s));
                    }
                    // Climb through a layout parent; a content parent ends the search.
                    let Some(p) = self.parent(cur)? else {
                        return Ok(None);
                    };
                    match p {
                        RNode::Doc { doc: pd, node: pn } => {
                            let cls = self.docs.get(pd).map_or(PresClass::Unavailable, |h| {
                                h.read.with(|d| {
                                    if d.is_attached(pn) {
                                        self.doc_class(d, pn)
                                    } else {
                                        PresClass::Unavailable
                                    }
                                })
                            });
                            if cls == PresClass::Content || !self.simple {
                                return Ok(None);
                            }
                            cur = p;
                        }
                        RNode::Native(_) => return Ok(None),
                    }
                }
                let _ = h;
                Ok(None)
            }
        }
    }

    fn deepest_last(&self, node: RNode) -> RNode {
        let mut cur = node;
        for _ in 0..(self.limits.nav_depth * 4).max(4) {
            let RNode::Doc { doc, node: id } = cur else {
                break;
            };
            let Some(h) = self.docs.get(doc) else {
                break;
            };
            let next = h.read.with(|d| {
                for c in Self::doc_children(d, id).into_iter().rev() {
                    match self.doc_class(d, c) {
                        PresClass::Content => return Some(RNode::Doc { doc, node: c }),
                        PresClass::Layout => {
                            if let Some(f) = self.last_content_under(d, doc, c, 0) {
                                return Some(f);
                            }
                        }
                        PresClass::Unavailable => {}
                    }
                }
                None
            });
            match next {
                Some(n) => cur = n,
                None => break,
            }
        }
        cur
    }

    fn next_in_flow(&self, node: RNode) -> Result<Option<RNode>, super::objnav::Stop> {
        if let Some(c) = self.first_child(node)? {
            return Ok(Some(c));
        }
        let mut cur = node;
        for _ in 0..MAX_WALK {
            if let Some(s) = self.sibling(cur, true)? {
                return Ok(Some(s));
            }
            match self.simple_parent(cur)? {
                Some(p) => cur = p,
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    fn prev_in_flow(&self, node: RNode) -> Result<Option<RNode>, super::objnav::Stop> {
        if let Some(s) = self.sibling(node, false)? {
            return Ok(Some(self.deepest_last(s)));
        }
        self.simple_parent(node)
    }

    pub(crate) fn step(&self, nav: ReviewNode, mv: NavMove) -> DocStep {
        let Some(start) = RNode::of(nav) else {
            return DocStep::Empty;
        };
        let out = match mv {
            NavMove::Parent => self.simple_parent(start),
            NavMove::FirstChild => self.first_child(start),
            NavMove::Next => self.sibling(start, true),
            NavMove::Prev => self.sibling(start, false),
            NavMove::NextInFlow => self.next_in_flow(start),
            NavMove::PrevInFlow => self.prev_in_flow(start),
        };
        match out {
            Ok(Some(n)) => DocStep::Found(n.review()),
            Ok(None) => DocStep::Empty,
            Err(s) => DocStep::Stop(s),
        }
    }
}

/// The flat offset of a doc node's content start, for entering Document kind at a node.
pub(crate) fn doc_offset_of(d: &WebDoc, node: DocNodeId) -> Option<u32> {
    let base = d.offset_of(node)?;
    let start = crate::browse::cursor::content_start(d, node).unwrap_or(base);
    Some(start.min(d.text_len().saturating_sub(1)))
}

/// `review.activate` on a doc node: the node's click target, then ancestors (ADR-0035 2.6). The
/// source refuses a node with no usable action; the review layer does not guess a pointer.
pub(crate) fn activate_target(d: &WebDoc, node: DocNodeId) -> Option<DocNodeId> {
    // A synthetic node is never sent to a connector (ADR-0028 VA-6); a virtual button runs
    // its host's offered action through the core, never a click on the host.
    if crate::vact::is_synthetic(d, node) {
        return None;
    }
    activation_target(d, node)
}

/// `review.move_focus` on a doc node: the node when focusable, else the nearest focusable
/// ancestor, else the first focusable descendant; the document root itself takes focus as a
/// last resort for a document node.
pub(crate) fn focus_target(d: &WebDoc, node: DocNodeId) -> Option<DocNodeId> {
    let focusable = |id: DocNodeId| {
        !crate::vact::is_synthetic(d, id)
            && d.node(id).is_some_and(|v| {
                v.cats
                    .intersects(Cat::FOCUSABLE | Cat::FORM_FIELD | Cat::LINK)
            })
    };
    if focusable(node) {
        return Some(node);
    }
    let mut cur = node;
    for _ in 0..64 {
        let Some(p) = d.parent(cur) else {
            break;
        };
        if focusable(p) {
            return Some(p);
        }
        cur = p;
    }
    let mut stack = vec![node];
    let mut seen = 0usize;
    while let Some(n) = stack.pop() {
        seen += 1;
        if seen > FOCUS_SCAN {
            break;
        }
        if focusable(n) {
            return Some(n);
        }
        let kids: Vec<DocNodeId> = d.children(n).collect();
        stack.extend(kids.into_iter().rev());
    }
    if !crate::vact::is_synthetic(d, node)
        && (d.root() == Some(node)
            || d.node(node).is_some_and(|v| {
                matches!(
                    role_class(v.sem_ref().map_or(v.role, |e| e.sem.role)),
                    RoleClass::Content
                )
            }))
    {
        return Some(node);
    }
    None
}

/// The document of a surface (native node or doc root), for Screen kind's source selection
/// (ADR-0035 2.2): the active browse document for the surface, else the document whose
/// transport root sits under the surface, else the sole document of the surface's app.
pub(crate) fn doc_for_surface(
    join: &WebJoin,
    docs: &DocDirectory,
    active: Option<DocId>,
    app: gorca_model::AppId,
    surface: NodeKey,
    dir: &dyn NavSource,
) -> Option<DocId> {
    fn under(dir: &dyn NavSource, surface: NodeKey, node: NodeKey) -> bool {
        let mut cur = node;
        for _ in 0..64 {
            if cur == surface {
                return true;
            }
            match dir.view(cur) {
                gorca_model::Lookup::Hit(v) => match v.snap.parent() {
                    Some(p) => cur = p,
                    None => return false,
                },
                gorca_model::Lookup::Miss | gorca_model::Lookup::Gone => return false,
            }
        }
        false
    }
    if let Some(doc) = active
        && let Some(h) = docs.get(doc)
        && h.app == app
        && (h.root == surface || under(dir, surface, h.root))
    {
        return Some(doc);
    }
    if let Some(h) = docs.by_root(surface) {
        return Some(h.doc);
    }
    if let Some((doc, _)) = join.get(surface)
        && let Some(h) = docs.get(doc)
        && h.app == app
    {
        return Some(doc);
    }
    let mut found: Option<DocId> = None;
    for h in docs.all() {
        if h.app != app {
            continue;
        }
        if h.root == surface || under(dir, surface, h.root) {
            found = match found {
                Some(prev) => Some(prev.min(h.doc)),
                None => Some(h.doc),
            };
        }
    }
    found
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::Arc;
    use std::time::Instant;

    use gorca_doc::web::{DocOp, NodeFlags, NodeSpec, SubtreeSpec, channel};
    use gorca_mirror::{ApplyOrigin, MirrorWriter, mirror};
    use gorca_model::sem::SemRole;
    use gorca_model::{
        AppId, ChildList, ConnectorId, DocId, DocNodeId, Freshness, LocalId, NodeKey, NodeSnapshot,
        PropMask, Role, SnapshotBatch, StateSet,
    };
    use gorca_rt::mpsc;

    use super::*;
    use crate::directory::MirrorDirectory;
    use crate::doc_actor::{DocDirectory, DocHandle, WebJoin};
    use crate::review::model::ReviewLimits;
    use crate::review::objnav::NavMove;

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    fn nk(n: u64) -> NodeKey {
        NodeKey {
            app: app(),
            local: LocalId(n),
        }
    }

    fn snap(
        n: u64,
        role: Role,
        name: &str,
        parent: Option<u64>,
        kids: &[u64],
    ) -> Arc<NodeSnapshot> {
        Arc::new(
            NodeSnapshot::new(nk(n), Freshness::Fresh { at: Instant::now() })
                .with_name(Some(Arc::from(name)))
                .with_parent(parent.map(nk))
                .with_children(ChildList::Known(kids.iter().map(|k| nk(*k)).collect()))
                .with_have(PropMask::PRESENT | PropMask::PARENT | PropMask::CHILDREN)
                .with_test_source(
                    role,
                    StateSet::SHOWING | StateSet::VISIBLE | StateSet::FOCUSABLE,
                ),
        )
    }

    struct Fixture {
        dir: MirrorDirectory,
        _writer: MirrorWriter,
        docs: DocDirectory,
        join: WebJoin,
        root: DocNodeId,
        body: DocNodeId,
        body_text: DocNodeId,
        heading: DocNodeId,
        link: DocNodeId,
        link_text: DocNodeId,
    }

    fn fixture() -> Fixture {
        let dir = MirrorDirectory::new();
        let (mut writer, handle) = mirror();
        dir.insert(app(), &handle);
        writer.apply(
            SnapshotBatch {
                nodes: vec![
                    snap(10, Role::Window, "Browser", None, &[11, 12]),
                    snap(11, Role::DocumentWeb, "Page", Some(10), &[13]),
                    snap(12, Role::Button, "Chrome", Some(10), &[]),
                    snap(13, Role::Link, "Docs", Some(11), &[]),
                ],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        let (mut w, read) = channel(7);
        let link = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Link).name("Docs"),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Docs"),
            )],
        );
        let heading = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading)
                .level(1)
                .flags(NodeFlags::BREAK_AFTER)
                .name("Title"),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Title"),
            )],
        );
        let body = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Paragraph).flags(NodeFlags::BREAK_AFTER),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("Body text"),
            )],
        );
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Page"),
            vec![body, heading, link],
        );
        w.apply(DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(spec),
        })
        .unwrap();
        w.publish();
        let (root, body, body_text, heading, link_id, link_text) = read.with(|d| {
            let root = d.root().unwrap();
            let body = d.children(root).next().unwrap();
            let body_text = d.children(body).next().unwrap();
            let mut kids = d.children(root);
            kids.next();
            let heading = kids.next().unwrap();
            let link = kids.next().unwrap();
            let link_text = d.children(link).next().unwrap();
            (root, body, body_text, heading, link, link_text)
        });
        let docs = DocDirectory::new();
        let (ctl, _ctl_rx) = mpsc::channel(4);
        let (ev, _ev_rx) = mpsc::channel(4);
        docs.insert(DocHandle {
            doc: DocId(1),
            app: app(),
            root: nk(11),
            engine: gorca_model::WebEngine::None,
            read,
            ctl,
            events: ev,
            orphans: Arc::default(),
            repair_flag: Arc::default(),
            timeline: Arc::default(),
        });
        let join = WebJoin::new();
        join.set(nk(11), (DocId(1), root));
        join.set(nk(13), (DocId(1), link_id));
        Fixture {
            dir,
            _writer: writer,
            docs,
            join,
            root,
            body,
            body_text,
            heading,
            link: link_id,
            link_text,
        }
    }

    fn step(f: &Fixture, nav: ReviewNode, mv: NavMove, simple: bool) -> DocStep {
        let ctx = WalkCtx {
            dir: &f.dir,
            docs: &f.docs,
            join: &f.join,
            simple,
            buttons: true,
            limits: ReviewLimits::default(),
        };
        ctx.step(nav, mv)
    }

    fn doc(_f: &Fixture, node: DocNodeId) -> ReviewNode {
        ReviewNode::Doc {
            doc: DocId(1),
            node,
        }
    }

    #[test]
    fn simple_walk_skips_layout_and_crosses_the_join_both_ways() {
        let f = fixture();
        // Doc root's parent is the native document node.
        assert_eq!(
            step(&f, doc(&f, f.root), NavMove::Parent, true),
            DocStep::Found(ReviewNode::Node(nk(11)))
        );
        // A native document node's first child is the doc root.
        assert_eq!(
            step(&f, ReviewNode::Node(nk(11)), NavMove::FirstChild, true),
            DocStep::Found(doc(&f, f.root))
        );
        // The layout paragraph is skipped to its text; the next stop is the heading.
        assert_eq!(
            step(&f, doc(&f, f.root), NavMove::FirstChild, true),
            DocStep::Found(doc(&f, f.body_text))
        );
        assert_eq!(
            step(&f, doc(&f, f.body_text), NavMove::Next, true),
            DocStep::Found(doc(&f, f.heading))
        );
        assert_eq!(
            step(&f, doc(&f, f.heading), NavMove::Next, true),
            DocStep::Found(doc(&f, f.link))
        );
        assert_eq!(
            step(&f, doc(&f, f.link), NavMove::Prev, true),
            DocStep::Found(doc(&f, f.heading))
        );
        assert_eq!(
            step(&f, doc(&f, f.heading), NavMove::Prev, true),
            DocStep::Found(doc(&f, f.body_text))
        );
        // NextInFlow descends before moving to a sibling.
        assert_eq!(
            step(&f, doc(&f, f.root), NavMove::NextInFlow, true),
            DocStep::Found(doc(&f, f.body_text))
        );
        assert_eq!(
            step(&f, doc(&f, f.body_text), NavMove::NextInFlow, true),
            DocStep::Found(doc(&f, f.heading))
        );
        // Native chrome around the document still walks the mirror.
        assert_eq!(
            step(&f, ReviewNode::Node(nk(11)), NavMove::Parent, true),
            DocStep::Found(ReviewNode::Node(nk(10)))
        );
        assert_eq!(
            step(&f, ReviewNode::Node(nk(11)), NavMove::Next, true),
            DocStep::Found(ReviewNode::Node(nk(12)))
        );
        assert_eq!(
            step(&f, ReviewNode::Node(nk(10)), NavMove::FirstChild, true),
            DocStep::Found(ReviewNode::Node(nk(11)))
        );
    }

    #[test]
    fn raw_walk_includes_layout_and_a_joined_native_node_is_its_doc_node() {
        let f = fixture();
        assert_eq!(
            step(&f, doc(&f, f.root), NavMove::FirstChild, false),
            DocStep::Found(doc(&f, f.body))
        );
        // The native link key joined to the doc link walks the doc tree.
        assert_eq!(
            step(&f, ReviewNode::Node(nk(13)), NavMove::FirstChild, true),
            DocStep::Found(doc(&f, f.link_text))
        );
        assert_eq!(
            step(&f, ReviewNode::Node(nk(13)), NavMove::Parent, true),
            DocStep::Found(doc(&f, f.root))
        );
        // Synthetic doc nodes (no native key) are still navigable.
        assert_eq!(
            step(&f, doc(&f, f.link_text), NavMove::Parent, true),
            DocStep::Found(doc(&f, f.link))
        );
    }

    #[test]
    fn doc_focus_and_activation_targets_come_from_the_document_tree() {
        let f = fixture();
        let h = f.docs.get(DocId(1)).unwrap();
        h.read.with(|d| {
            assert_eq!(focus_target(d, f.link), Some(f.link));
            assert_eq!(
                focus_target(d, f.link_text),
                Some(f.link),
                "a text run targets its focusable link ancestor"
            );
            assert_eq!(activate_target(d, f.link_text), Some(f.link));
            assert_eq!(activate_target(d, f.link), Some(f.link));
        });
        // A missing document has no surface target.
        assert!(doc_for_surface(&f.join, &f.docs, Some(DocId(1)), app(), nk(10), &f.dir).is_some());
        assert!(doc_for_surface(&f.join, &f.docs, Some(DocId(1)), app(), nk(12), &f.dir).is_none());
    }
}
