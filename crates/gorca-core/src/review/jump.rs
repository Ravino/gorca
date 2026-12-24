// SPDX-License-Identifier: GPL-3.0-or-later
//! GV-4 jump targets: `ReviewMsg::JumpTo` validation and cursor placement.
//!
//! A feature (find, a graph query, an extension, tests) asks the Reader to place the review
//! cursor at a node or text offset inside a surface, a document or the synthetic desktop root.
//! The surface/document and target node are validated against the live mirrors first; an invalid
//! target is dropped without speech. The caller owns its own result speech.

use gorca_graph::GraphScope;
use gorca_model::{DocId, DocNodeId, Lookup, NodeKey};

use super::Reader;
use super::cursor::{ReviewCursor, ReviewFrom, ReviewNode, ReviewOrigin, ReviewPos};
use super::docwalk::doc_offset_of;
use crate::reader::ReaderEffects;

/// Why a jump was requested (GV-4). Carried for callers and tests; the Reader's response is
/// identical for every reason.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum JumpReason {
    Find,
    Graph,
    Extension,
    Test,
}

/// A validated-able request to move the review cursor (GV-4).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct JumpTarget {
    /// Where the node lives: a surface subtree, a web document or the desktop root.
    pub scope: GraphScope,
    /// The node to move to.
    pub node: ReviewNode,
    /// Optional text offset inside the node (flat document offset for a Document target;
    /// object text offset for a native node).
    pub offset: Option<u32>,
}

/// A prepared jump: the new cursor and, for a Document target, the browse cursor update.
#[derive(Copy, Clone, Debug)]
struct Prepared {
    cursor: ReviewCursor,
    browse: Option<(DocId, DocNodeId, u32)>,
}

impl Reader {
    /// Handle a GV-4 jump message. Invalid targets (unknown surface/doc, removed node, scope and
    /// node mismatch, bad offset) are dropped with no speech and no state change.
    pub(crate) fn review_jump_to(
        &mut self,
        target: JumpTarget,
        _why: JumpReason,
        fx: &mut ReaderEffects,
    ) -> bool {
        let Some(prepared) = self.prepare_jump(&target) else {
            return false;
        };
        if let Some((doc, node, off)) = prepared.browse {
            let now = self.now;
            self.web_set_cursor(doc, crate::mode::WebCursor { node, local: 0 }, off, now);
        }
        // A jump interrupts any pending step: drop its switch target and announcements, and
        // cancel a running say-all (its queued chunks would speak the old position).
        let had_say_all = self.review.text_say_all.is_some() || self.review.line_say_all.is_some();
        self.review.text_say_all = None;
        self.review.line_say_all = None;
        if had_say_all {
            self.epoch.advance();
        }
        self.abandon_pending();
        match self.mode {
            crate::mode::Mode::Review { .. } => self.set_cursor(prepared.cursor),
            crate::mode::Mode::Focus => {
                let origin = ReviewOrigin {
                    node: prepared.cursor.nav,
                    from: ReviewFrom::Focus,
                };
                self.on_mode(
                    crate::mode::ModeMsg::EnterReview {
                        origin,
                        cursor: prepared.cursor,
                    },
                    fx,
                );
            }
            crate::mode::Mode::Browse { doc, sticky } => {
                let origin = ReviewOrigin {
                    node: prepared.cursor.nav,
                    from: ReviewFrom::Browse { doc, sticky },
                };
                self.on_mode(
                    crate::mode::ModeMsg::EnterReview {
                        origin,
                        cursor: prepared.cursor,
                    },
                    fx,
                );
            }
            crate::mode::Mode::PassThrough { .. }
            | crate::mode::Mode::InputHelp { .. }
            | crate::mode::Mode::Chooser { .. }
            | crate::mode::Mode::Prompt { .. }
            | crate::mode::Mode::Map { .. } => {}
        }
        true
    }

    fn prepare_jump(&mut self, target: &JumpTarget) -> Option<Prepared> {
        match target.scope {
            GraphScope::Surface(surface) => {
                let ReviewNode::Node(node) = target.node else {
                    return None;
                };
                if !self.surface_contains(surface, node) {
                    return None;
                }
                let offset = match target.offset {
                    Some(off) => {
                        let Lookup::Hit(v) = self.dir.view(node) else {
                            return None;
                        };
                        let text = super::zone::flat_text(&v.snap);
                        let len = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
                        if off >= len {
                            return None;
                        }
                        off
                    }
                    None => 0,
                };
                let cursor = ReviewCursor {
                    nav: ReviewNode::Node(node),
                    pos: ReviewPos::Object {
                        offset,
                        text_line: None,
                    },
                };
                Some(Prepared {
                    cursor,
                    browse: None,
                })
            }
            GraphScope::Document(doc) => {
                let ReviewNode::Doc {
                    doc: node_doc,
                    node,
                } = target.node
                else {
                    return None;
                };
                if node_doc != doc {
                    return None;
                }
                let web = self.web.as_ref()?;
                let h = web.docs.get(doc)?;
                let node_ok = h.read.with(|d| d.node(node).is_some());
                if !node_ok {
                    return None;
                }
                let model = self.doc_model_for(doc)?;
                let pos = match target.offset {
                    Some(off) => {
                        let ok = model.with_doc(|d| off < d.text_len());
                        if !ok {
                            return None;
                        }
                        Some(model.pos_for_flat(off)?)
                    }
                    None => Self::doc_anchor_pos_for_jump(&model, node),
                };
                let browse_off = match pos {
                    Some(p) => model.flat_origin(&p),
                    None => model.with_doc(|d| doc_offset_of(d, node).unwrap_or(0)),
                };
                let cursor = ReviewCursor {
                    nav: ReviewNode::Doc { doc, node },
                    pos: ReviewPos::Document(pos),
                };
                Some(Prepared {
                    cursor,
                    browse: Some((doc, node, browse_off)),
                })
            }
            GraphScope::Desktop => {
                if target.node != ReviewNode::Desktop {
                    return None;
                }
                // The synthetic desktop root has no text content: a supplied offset is ignored.
                Some(Prepared {
                    cursor: ReviewCursor {
                        nav: ReviewNode::Desktop,
                        pos: ReviewPos::Object {
                            offset: 0,
                            text_line: None,
                        },
                    },
                    browse: None,
                })
            }
        }
    }

    /// Whether `surface` is a live mirror node and `node` is live inside its subtree.
    fn surface_contains(&self, surface: NodeKey, node: NodeKey) -> bool {
        if !matches!(self.dir.view(surface), Lookup::Hit(_)) {
            return false;
        }
        if !matches!(self.dir.view(node), Lookup::Hit(_)) {
            return false;
        }
        if surface == node {
            return true;
        }
        if node.app != surface.app {
            return false;
        }
        let mut cur = node;
        for _ in 0..1024 {
            let Lookup::Hit(v) = self.dir.view(cur) else {
                return false;
            };
            let Some(parent) = v.snap.parent() else {
                return false;
            };
            if parent == surface {
                return matches!(self.dir.view(parent), Lookup::Hit(_));
            }
            if !matches!(self.dir.view(parent), Lookup::Hit(_)) {
                return false;
            }
            cur = parent;
        }
        false
    }

    fn doc_anchor_pos_for_jump(model: &super::DocModel, node: DocNodeId) -> Option<super::FlatPos> {
        let off = model.with_doc(|d| doc_offset_of(d, node).unwrap_or(0));
        model.pos_for_flat(off).or_else(|| model.pos_for_flat(0))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::wildcard_enum_match_arm)]

    use std::sync::Arc;
    use std::time::Instant;

    use gorca_doc::web::ops::DocOp;
    use gorca_doc::web::{DocRead, DocWriter, NodeSpec, SubtreeSpec, WebDoc, channel_from};
    use gorca_graph::GraphScope;
    use gorca_model::sem::{SemEntry, SemRole, Semantics};
    use gorca_model::{
        AppId, ChildList, ConnectorId, DocId, DocNodeId, Freshness, LocalId, NodeKey, NodeSem,
        NodeSnapshot, PropMask,
    };
    use gorca_rt::EpochCell;
    use gorca_rt::mpsc as rt_mpsc;

    use super::super::ReviewMsg;
    use super::*;
    use crate::directory::MirrorDirectory;
    use crate::doc_actor::{DocDirectory, DocHandle, WebJoin};
    use crate::mode::{Mode, ModeKeys, WebCursor};
    use crate::reader::{Reader, ReaderEffect, ReaderMsg};
    use gorca_mirror::{ApplyOrigin, MirrorWriter, mirror};

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    fn key(n: u64) -> NodeKey {
        NodeKey {
            app: app(),
            local: LocalId(n),
        }
    }

    fn snap(
        n: u64,
        role: SemRole,
        name: &str,
        parent: Option<u64>,
        kids: &[u64],
    ) -> Arc<NodeSnapshot> {
        let mut have = PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT;
        if parent.is_none() {
            have.remove(PropMask::PARENT);
        }
        let entry = Arc::new(SemEntry {
            sem: Semantics {
                role,
                ..Default::default()
            },
            name: (!name.is_empty()).then(|| Arc::from(name)),
            ..Default::default()
        });
        Arc::new(
            NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
                .with_name((!name.is_empty()).then(|| Arc::from(name)))
                .with_parent(parent.map(key))
                .with_children(ChildList::Known(kids.iter().map(|k| key(*k)).collect()))
                .with_have(have)
                .with_sem(NodeSem {
                    rec: None,
                    entry: Some(entry),
                }),
        )
    }

    fn focus_tree() -> (Arc<MirrorDirectory>, MirrorWriter, Reader, Arc<EpochCell>) {
        let epoch = Arc::new(EpochCell::new());
        let dir = Arc::new(MirrorDirectory::new());
        let (mut writer, handle) = mirror();
        dir.insert(app(), &handle);
        writer.apply(
            gorca_model::SnapshotBatch {
                nodes: vec![
                    snap(1, SemRole::Window, "Settings", None, &[2, 3]),
                    snap(2, SemRole::Region, "Panel", Some(1), &[4, 5]),
                    snap(3, SemRole::Window, "Other", None, &[6]),
                    snap(4, SemRole::StaticText, "Name", Some(2), &[]),
                    snap(5, SemRole::Button, "Apply", Some(2), &[]),
                    snap(6, SemRole::Button, "Go", Some(3), &[]),
                ],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        let reader = Reader::new(Arc::clone(&epoch), Arc::clone(&dir), ModeKeys::default());
        (dir, writer, reader, epoch)
    }

    fn jump(reader: &mut Reader, target: JumpTarget, now: Instant) -> crate::reader::ReaderEffects {
        reader.handle(
            ReaderMsg::Review(ReviewMsg::JumpTo {
                target,
                why: JumpReason::Test,
            }),
            now,
        )
    }

    #[test]
    fn surface_jump_is_validated_and_stale_is_dropped_silently() {
        let (_dir, _writer, mut reader, _epoch) = focus_tree();
        let now = Instant::now();
        let target = JumpTarget {
            scope: GraphScope::Surface(key(1)),
            node: ReviewNode::Node(key(5)),
            offset: Some(4),
        };
        let fx = jump(&mut reader, target, now);
        match reader.mode() {
            Mode::Review { cursor, .. } => {
                assert_eq!(cursor.nav, ReviewNode::Node(key(5)));
                assert_eq!(
                    cursor.pos,
                    ReviewPos::Object {
                        offset: 4,
                        text_line: None
                    }
                );
                assert_eq!(cursor.kind(), super::super::ReviewKind::Object);
            }
            other => panic!("not in review: {other:?}"),
        }
        assert!(!fx.iter().any(|e| matches!(e, ReaderEffect::Speak(_))));

        // Stale node: unknown key inside a live surface. Nothing moves and nothing is said.
        let before = reader.mode();
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Surface(key(1)),
                node: ReviewNode::Node(key(99)),
                offset: None,
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);

        // Wrong surface: node 6 is under window 3, not under surface 1.
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Surface(key(1)),
                node: ReviewNode::Node(key(6)),
                offset: None,
            },
            now,
        );
        // Node 6 IS under surface 1 in the tree (node 6's parent 3 is a child of 1? No: 3 has
        // parent None). Window 3 is a top-level surface, so node 6 is not under surface 1.
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);

        // Scope/node kind mismatch: Desktop node with a Surface scope is invalid.
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Surface(key(1)),
                node: ReviewNode::Desktop,
                offset: None,
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);
    }

    #[test]
    fn desktop_jump_moves_to_the_synthetic_root_and_rejects_wrong_kind() {
        let (_dir, _writer, mut reader, _epoch) = focus_tree();
        let now = Instant::now();
        let _ = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Surface(key(1)),
                node: ReviewNode::Node(key(4)),
                offset: None,
            },
            now,
        );
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Desktop,
                node: ReviewNode::Desktop,
                offset: None,
            },
            now,
        );
        match reader.mode() {
            Mode::Review { cursor, .. } => {
                assert_eq!(cursor.nav, ReviewNode::Desktop);
                assert_eq!(cursor.kind(), super::super::ReviewKind::Object);
            }
            other => panic!("not in review: {other:?}"),
        }
        assert!(fx.is_empty(), "in-review jump does not change mode");
        let before = reader.mode();
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Desktop,
                node: ReviewNode::Node(key(4)),
                offset: None,
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);
    }

    fn web_doc() -> (
        Reader,
        MirrorWriter,
        Arc<DocDirectory>,
        Arc<WebJoin>,
        DocId,
        DocNodeId,
        DocNodeId,
    ) {
        let epoch = Arc::new(EpochCell::new());
        let dir = Arc::new(MirrorDirectory::new());
        let (mut writer, handle) = mirror();
        dir.insert(app(), &handle);
        writer.apply(
            gorca_model::SnapshotBatch {
                nodes: vec![snap(100, SemRole::DocumentWeb, "Page", None, &[])],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        let mut doc = WebDoc::new(7);
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text("Hello")),
                SubtreeSpec::leaf(NodeSpec::new(SemRole::Button).name("Go")),
            ],
        );
        doc.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(spec),
        })
        .expect("insert");
        let ids: Vec<DocNodeId> = doc.preorder().collect();
        let text_id = ids[1];
        let button_id = ids[2];
        let (mut dw, read): (DocWriter, DocRead) = channel_from(doc);
        dw.publish();
        let docs = Arc::new(DocDirectory::new());
        let join = Arc::new(WebJoin::new());
        let (ctl_tx, _ctl_rx) = rt_mpsc::channel(8);
        let (ev_tx, _ev_rx) = rt_mpsc::channel(8);
        docs.insert(DocHandle {
            doc: DocId(1),
            app: app(),
            root: key(100),
            engine: gorca_model::WebEngine::Gecko,
            read,
            ctl: ctl_tx,
            events: ev_tx,
            orphans: Arc::default(),
            repair_flag: Arc::default(),
            timeline: Arc::default(),
        });
        join.set(key(101), (DocId(1), text_id));
        join.set(key(102), (DocId(1), button_id));
        let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
            .with_web(Arc::clone(&docs), Arc::clone(&join));
        (reader, writer, docs, join, DocId(1), text_id, button_id)
    }

    #[test]
    fn document_jump_validates_and_moves_browse_cursor() {
        let (mut reader, _writer, _docs, _join, doc, text_id, button_id) = web_doc();
        let now = Instant::now();
        reader.web.as_mut().expect("web").mode = crate::browse::WebMode::Browse {
            doc,
            cur: WebCursor {
                node: text_id,
                local: 0,
            },
            scope: crate::browse::Scope::Document,
            sticky: false,
        };
        // Valid jump without an offset: document review at the button node, browse cursor moves.
        let _ = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Document(doc),
                node: ReviewNode::Doc {
                    doc,
                    node: button_id,
                },
                offset: None,
            },
            now,
        );
        match reader.mode() {
            Mode::Review { cursor, .. } => {
                assert_eq!(
                    cursor.nav,
                    ReviewNode::Doc {
                        doc,
                        node: button_id
                    }
                );
                assert!(matches!(cursor.pos, ReviewPos::Document(Some(_))));
                assert_eq!(cursor.kind(), super::super::ReviewKind::Document);
            }
            other => panic!("not in review: {other:?}"),
        }
        // Browse cursor followed the target (even though the mode is Review now).
        match &reader.web.as_ref().expect("web").mode {
            crate::browse::WebMode::Browse { cur, .. } => {
                assert_eq!(cur.node, button_id);
            }
            other => panic!("not browse: {other:?}"),
        }
        // Valid with an offset inside the document text.
        let _ = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Document(doc),
                node: ReviewNode::Doc { doc, node: text_id },
                offset: Some(0),
            },
            now,
        );
        match reader.mode() {
            Mode::Review { cursor, .. } => {
                assert_eq!(cursor.nav, ReviewNode::Doc { doc, node: text_id });
                assert!(matches!(cursor.pos, ReviewPos::Document(Some(_))));
            }
            other => panic!("not in review: {other:?}"),
        }
        let before = reader.mode();
        // Out-of-range offset dropped.
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Document(doc),
                node: ReviewNode::Doc { doc, node: text_id },
                offset: Some(9_999),
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);
        // Stale node id dropped.
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Document(doc),
                node: ReviewNode::Doc {
                    doc,
                    node: DocNodeId::from_parts(9_999, 0),
                },
                offset: None,
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);
        // Unknown document dropped.
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Document(DocId(77)),
                node: ReviewNode::Doc {
                    doc: DocId(77),
                    node: button_id,
                },
                offset: None,
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);
        // Scope/doc mismatch dropped.
        let fx = jump(
            &mut reader,
            JumpTarget {
                scope: GraphScope::Document(doc),
                node: ReviewNode::Doc {
                    doc: DocId(77),
                    node: button_id,
                },
                offset: None,
            },
            now,
        );
        assert!(fx.is_empty());
        assert_eq!(reader.mode(), before);
    }

    #[allow(dead_code)]
    fn _unused(_: &MirrorDirectory, _: &DocDirectory, _: &WebJoin, _: &MirrorWriter) {}
}
