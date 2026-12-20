// SPDX-License-Identifier: GPL-3.0-or-later
//! Review cursor types (ADR-0006 3, ADR-0035 2.1). All `Copy`, so `Mode` stays `Copy`.

use gorca_model::{DocId, DocNodeId, NodeKey};

use super::model::ZoneTarget;

/// Unique per model build within a process; never reused.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ModelId(pub u64);

/// Identifies one model build request.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct BuildId(pub u64);

/// Identifies one navigation fetch or action request.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct NavReqId(pub u64);

/// Where `ExitReview` returns to (modes.md section 3, never Review).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ReviewFrom {
    Focus,
    Browse { doc: DocId, sticky: bool },
}

/// One navigable review object (ADR-0035 2.1): a mirror node, a document-mirror node, or the
/// reserved synthetic desktop root. It is never written into the mirror and never sent to a
/// connector.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum ReviewNode {
    /// A node of the application mirror.
    Node(NodeKey),
    /// A node of a web document mirror (ADR-0003).
    Doc { doc: DocId, node: DocNodeId },
    /// The synthetic desktop root: its children are the surfaces in stacking order.
    Desktop,
}

impl ReviewNode {
    /// The native mirror key, for the operations that need one (`None` for doc and desktop).
    pub const fn node(self) -> Option<NodeKey> {
        match self {
            Self::Node(k) => Some(k),
            Self::Doc { .. } | Self::Desktop => None,
        }
    }

    pub const fn is_desktop(self) -> bool {
        matches!(self, Self::Desktop)
    }

    pub const fn is_doc(self) -> bool {
        matches!(self, Self::Doc { .. })
    }
}

impl From<NodeKey> for ReviewNode {
    fn from(k: NodeKey) -> Self {
        Self::Node(k)
    }
}

impl From<ZoneTarget> for ReviewNode {
    fn from(t: ZoneTarget) -> Self {
        match t {
            ZoneTarget::Node(k) => Self::Node(k),
            ZoneTarget::Doc { doc, node } => Self::Doc { doc, node },
        }
    }
}

impl TryFrom<ReviewNode> for ZoneTarget {
    type Error = ();

    fn try_from(n: ReviewNode) -> Result<Self, Self::Error> {
        match n {
            ReviewNode::Node(k) => Ok(Self::Node(k)),
            ReviewNode::Doc { doc, node } => Ok(Self::Doc { doc, node }),
            ReviewNode::Desktop => Err(()),
        }
    }
}

/// The node the user was on when review started, and where review returns to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ReviewOrigin {
    pub node: ReviewNode,
    pub from: ReviewFrom,
}

/// Review kinds (ADR-0006 2.1, ADR-0035 2.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ReviewKind {
    Object,
    Document,
    Screen,
}

impl ReviewKind {
    /// The spoken kind name (ADR-0035 2.5).
    pub fn label(self) -> &'static str {
        match self {
            ReviewKind::Object => gorca_i18n::t(gorca_i18n::MsgId::ReviewKindObject),
            ReviewKind::Document => gorca_i18n::t(gorca_i18n::MsgId::ReviewKindDocument),
            ReviewKind::Screen => gorca_i18n::t(gorca_i18n::MsgId::ReviewKindScreen),
        }
    }
}

/// Which review kinds a navigator can use (ADR-0035 2.5, RE-1). Object review is always
/// available: the cursor never falls into a state with no kind at all.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KindAvail {
    /// A document mirror exists for the current surface and node.
    pub document: bool,
    /// Screen review needs a line source; the synthetic desktop root has none (RV-5).
    pub screen: bool,
}

impl KindAvail {
    /// Availability at `nav`; `has_document` is whether a document mirror serves the surface
    /// (S-12 supplies the lookup; until then the caller passes `false`).
    pub const fn of(nav: ReviewNode, has_document: bool) -> Self {
        match nav {
            ReviewNode::Desktop => Self {
                document: false,
                screen: false,
            },
            ReviewNode::Node(_) => Self {
                document: has_document,
                screen: true,
            },
            ReviewNode::Doc { .. } => Self {
                document: true,
                screen: true,
            },
        }
    }

    pub const fn has(self, kind: ReviewKind) -> bool {
        match kind {
            ReviewKind::Object => true,
            ReviewKind::Document => self.document,
            ReviewKind::Screen => self.screen,
        }
    }
}

/// Direction of the mode cycle.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CycleDir {
    Next,
    Prev,
}

/// The next kind in Object -> Document -> Screen -> Object (reverse for `Prev`), skipping the
/// kinds `avail` does not grant (ADR-0035 2.5). Always returns a kind `avail` grants.
pub const fn cycle_kind(cur: ReviewKind, dir: CycleDir, avail: KindAvail) -> ReviewKind {
    let order = [ReviewKind::Object, ReviewKind::Document, ReviewKind::Screen];
    let start = match cur {
        ReviewKind::Object => 0,
        ReviewKind::Document => 1,
        ReviewKind::Screen => 2,
    };
    let mut step: usize = 1;
    while step <= 3 {
        let idx = match dir {
            CycleDir::Next => (start + step) % 3,
            CycleDir::Prev => (start + 3 - step) % 3,
        };
        let k = order[idx];
        if avail.has(k) {
            return k;
        }
        step += 1;
    }
    ReviewKind::Object
}

/// Re-anchoring key used when a newer model replaces the one a position belongs to (RA-1).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ZoneAnchor {
    pub node: ZoneTarget,
    pub src_start: u32,
    pub y_mid: i32,
    /// [`hash_line`] of the line's text: a terminal position follows its content, not its row.
    pub line_hash: u64,
}

/// FNV-1a over the trailing-space-trimmed text of a line: cheap, and a collision only costs a
/// wrong guess of where a scrolled line went (ADR-0018).
pub fn hash_line(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.trim_end().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A position inside a line model.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FlatPos {
    pub model: ModelId,
    pub line: u32,
    pub zone: u16,
    /// Unicode scalar offset inside the zone text (TU-1).
    pub offset: u32,
    pub anchor: ZoneAnchor,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ReviewPos {
    /// Object review. M4a: the navigator's presentation text; `text_line` is set for a Text
    /// line source (ADR-0035 2.4).
    Object { offset: u32, text_line: Option<u32> },
    /// Screen (flat) review over a line model. `None` = not anchored yet.
    Screen(Option<FlatPos>),
    /// Document review over the browse document mirror. `None` = not anchored yet.
    Document(Option<FlatPos>),
}

/// NVDA's navigator object plus the reading position.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ReviewCursor {
    /// Always set; a native node may read `Gone` (ADR-0006 13).
    pub nav: ReviewNode,
    pub pos: ReviewPos,
}

impl ReviewCursor {
    pub fn kind(&self) -> ReviewKind {
        match self.pos {
            ReviewPos::Object { .. } => ReviewKind::Object,
            ReviewPos::Screen(_) => ReviewKind::Screen,
            ReviewPos::Document(_) => ReviewKind::Document,
        }
    }

    /// A fresh cursor of `kind` at `nav`.
    pub fn at(nav: impl Into<ReviewNode>, kind: ReviewKind) -> Self {
        Self {
            nav: nav.into(),
            pos: match kind {
                ReviewKind::Object => ReviewPos::Object {
                    offset: 0,
                    text_line: None,
                },
                ReviewKind::Screen => ReviewPos::Screen(None),
                ReviewKind::Document => ReviewPos::Document(None),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::{AppId, ConnectorId, LocalId};

    fn node() -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(1),
        }
    }

    #[test]
    fn a_fresh_cursor_has_the_requested_kind() {
        for kind in [ReviewKind::Object, ReviewKind::Screen, ReviewKind::Document] {
            assert_eq!(ReviewCursor::at(node(), kind).kind(), kind);
        }
    }

    #[test]
    fn review_nodes_convert_to_and_from_zone_targets() {
        let k = node();
        let r = ReviewNode::from(k);
        assert_eq!(r.node(), Some(k));
        assert_eq!(ZoneTarget::try_from(r), Ok(ZoneTarget::Node(k)));
        let doc = ReviewNode::Doc {
            doc: DocId(3),
            node: DocNodeId::from_parts(4, 5),
        };
        assert_eq!(doc.node(), None);
        assert!(doc.is_doc());
        assert_eq!(
            ZoneTarget::try_from(doc),
            Ok(ZoneTarget::Doc {
                doc: DocId(3),
                node: DocNodeId::from_parts(4, 5),
            })
        );
        let back = ReviewNode::from(ZoneTarget::Doc {
            doc: DocId(3),
            node: DocNodeId::from_parts(4, 5),
        });
        assert_eq!(back, doc);
        assert_eq!(ZoneTarget::try_from(ReviewNode::Desktop), Err(()));
        assert!(ReviewNode::Desktop.is_desktop());
    }

    #[test]
    fn the_cycle_skips_unavailable_kinds() {
        let full = KindAvail {
            document: true,
            screen: true,
        };
        // Object -> Document -> Screen -> Object and the reverse.
        assert_eq!(
            cycle_kind(ReviewKind::Object, CycleDir::Next, full),
            ReviewKind::Document
        );
        assert_eq!(
            cycle_kind(ReviewKind::Document, CycleDir::Next, full),
            ReviewKind::Screen
        );
        assert_eq!(
            cycle_kind(ReviewKind::Screen, CycleDir::Next, full),
            ReviewKind::Object
        );
        assert_eq!(
            cycle_kind(ReviewKind::Object, CycleDir::Prev, full),
            ReviewKind::Screen
        );
        assert_eq!(
            cycle_kind(ReviewKind::Screen, CycleDir::Prev, full),
            ReviewKind::Document
        );
        assert_eq!(
            cycle_kind(ReviewKind::Document, CycleDir::Prev, full),
            ReviewKind::Object
        );

        // The S-11 stub: no document mirror, so Object <-> Screen for both directions.
        let stub = KindAvail {
            document: false,
            screen: true,
        };
        assert_eq!(
            cycle_kind(ReviewKind::Object, CycleDir::Next, stub),
            ReviewKind::Screen
        );
        assert_eq!(
            cycle_kind(ReviewKind::Screen, CycleDir::Next, stub),
            ReviewKind::Object
        );
        assert_eq!(
            cycle_kind(ReviewKind::Object, CycleDir::Prev, stub),
            ReviewKind::Screen
        );
        assert_eq!(
            cycle_kind(ReviewKind::Screen, CycleDir::Prev, stub),
            ReviewKind::Object
        );
        assert_eq!(
            cycle_kind(ReviewKind::Document, CycleDir::Next, stub),
            ReviewKind::Screen
        );
        assert_eq!(
            cycle_kind(ReviewKind::Document, CycleDir::Prev, stub),
            ReviewKind::Object
        );
    }

    #[test]
    fn the_transition_table_is_exhaustive_over_kinds_directions_and_availability() {
        let kinds = [ReviewKind::Object, ReviewKind::Document, ReviewKind::Screen];
        let dirs = [CycleDir::Next, CycleDir::Prev];
        for document in [false, true] {
            for screen in [false, true] {
                let avail = KindAvail { document, screen };
                for cur in kinds {
                    for dir in dirs {
                        let got = cycle_kind(cur, dir, avail);
                        let expected = match (cur, dir) {
                            (ReviewKind::Object, CycleDir::Next) => {
                                if document {
                                    ReviewKind::Document
                                } else if screen {
                                    ReviewKind::Screen
                                } else {
                                    ReviewKind::Object
                                }
                            }
                            (ReviewKind::Object, CycleDir::Prev) => {
                                if screen {
                                    ReviewKind::Screen
                                } else if document {
                                    ReviewKind::Document
                                } else {
                                    ReviewKind::Object
                                }
                            }
                            (ReviewKind::Document, CycleDir::Next) => {
                                if screen {
                                    ReviewKind::Screen
                                } else {
                                    ReviewKind::Object
                                }
                            }
                            (ReviewKind::Document, CycleDir::Prev)
                            | (ReviewKind::Screen, CycleDir::Next) => ReviewKind::Object,
                            (ReviewKind::Screen, CycleDir::Prev) => {
                                if document {
                                    ReviewKind::Document
                                } else {
                                    ReviewKind::Object
                                }
                            }
                        };
                        assert_eq!(got, expected, "{cur:?} {dir:?} {avail:?}");
                        assert!(avail.has(got), "{cur:?} {dir:?} {avail:?} -> unavailable");
                    }
                }
            }
        }
    }

    #[test]
    fn desktop_has_object_only_and_doc_nodes_have_document() {
        let desktop = KindAvail::of(ReviewNode::Desktop, true);
        assert!(!desktop.document && !desktop.screen && desktop.has(ReviewKind::Object));
        let native = KindAvail::of(ReviewNode::Node(node()), false);
        assert!(!native.document && native.screen);
        let native_doc = KindAvail::of(ReviewNode::Node(node()), true);
        assert!(native_doc.document && native_doc.screen);
        let doc = KindAvail::of(
            ReviewNode::Doc {
                doc: DocId(1),
                node: DocNodeId::from_parts(1, 1),
            },
            false,
        );
        assert!(doc.document && doc.screen);
        // On the desktop every move stays on object review.
        for cur in [ReviewKind::Object, ReviewKind::Document, ReviewKind::Screen] {
            for dir in [CycleDir::Next, CycleDir::Prev] {
                assert_eq!(cycle_kind(cur, dir, desktop), ReviewKind::Object);
            }
        }
    }
}
