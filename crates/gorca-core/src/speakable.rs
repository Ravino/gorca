// SPDX-License-Identifier: GPL-3.0-or-later
//! The one way browse mode reads the text of a document range for speech, and the one question
//! "is this node a secret field" for document nodes. The text under a secret field (a toolkit
//! password entry, whatever role the fusion settled on) is never spoken, by character, word, line,
//! say-all, selection or find: [`text_in`] masks it. Rule 12 (`raw-text-in`) bans `.text_in(` in
//! the speech paths of `browse/` and `doc_actor/live.rs`, so a new path cannot skip it.

use gorca_doc::web::{NodeView, WebDoc};
use gorca_model::DocNodeId;

/// What a secret character is read as: a bullet, in place, so offsets stay the document's.
const MASK: char = '\u{2022}';

/// Whether a document node is a secret field: its fused entry says so (the role or the source's
/// mark), or, without an entry, its role. Every sink of browse mode asks this.
pub(crate) fn node_is_secret(v: &NodeView<'_>) -> bool {
    v.sem().as_deref().map_or_else(
        || gorca_present::is_secret_role(v.role),
        gorca_present::is_secret_entry,
    )
}

/// Whether `id` or an ancestor is a secret field (its text is never read, mirrored or copied).
///
/// The walk reaches the root: documents allow [`gorca_doc_source_api::limits::MAX_DEPTH`] (512)
/// levels, and a fixed shallow cap would let a secret subtree leak below it. The node count is an
/// upper bound of any parent chain in a tree, so the loop is bounded by the live document size.
pub(crate) fn secret(d: &WebDoc, id: DocNodeId) -> bool {
    let mut cur = Some(id);
    let mut remaining = d.live_len().saturating_add(1);
    while let Some(n) = cur {
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        if d.node(n).is_some_and(|v| node_is_secret(&v)) {
            return true;
        }
        cur = d.parent(n);
    }
    false
}

/// The text of the flat range `[a, b)` as it may be spoken: the text of a secret node, or of a node
/// under one, is replaced by bullets of the same length.
pub(crate) fn text_in(d: &WebDoc, a: u32, b: u32) -> String {
    let t = d.text_in(a, b);
    if t.is_empty() {
        return t;
    }
    let Some((n0, local0)) = d.at_offset(a) else {
        return t;
    };
    let mut masked: Option<Vec<char>> = None;
    let mut off = a - local0.min(a);
    for id in d.preorder_from(n0) {
        if off >= b {
            break;
        }
        let own = d.own_len(id).unwrap_or(0);
        let (lo, hi) = (a.max(off), b.min(off + own));
        if lo < hi && secret(d, id) {
            let cs = masked.get_or_insert_with(|| t.chars().collect());
            for i in lo..hi {
                if let Some(c) = cs.get_mut((i - a) as usize) {
                    *c = MASK;
                }
            }
        }
        off += own;
    }
    masked.map_or(t, |cs| cs.into_iter().collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::Arc;

    use gorca_doc::web::{DocOp, NodeData, NodeSpec, SubtreeSpec, WebDoc};
    use gorca_model::sem::{SemEntry, SemFlags, SemRole};

    use super::*;

    fn deep_secret_doc(depth: usize) -> WebDoc {
        let mut e = SemEntry::default();
        e.sem.role = SemRole::PasswordBox;
        e.sem.flags |= SemFlags::SECRET;
        e.name = Some(Arc::from("Password"));
        let data = NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        };
        let mut nested = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox)
                .name("Password")
                .data(Arc::new(data)),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text("speech-canary"),
            )],
        );
        for _ in 0..depth {
            nested = SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), vec![nested]);
        }
        let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), vec![nested]);
        let mut d = WebDoc::new(31);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(root),
            })
            .is_ok()
        );
        d
    }

    #[test]
    fn deep_secret_ancestry_is_found_and_masked_in_speech() {
        for depth in [70usize, 512, 600] {
            let d = deep_secret_doc(depth);
            let mut found = None;
            let mut off = 0u32;
            for id in d.preorder() {
                if d.node(id).and_then(|v| v.text) == Some("speech-canary") {
                    found = Some((id, off));
                    break;
                }
                off = off.saturating_add(d.own_len(id).unwrap_or(0));
            }
            let (id, start) = found.unwrap_or_else(|| panic!("depth {depth}: text node"));
            assert!(secret(&d, id), "depth {depth}");
            let spoken = text_in(&d, start, start + 13);
            assert_eq!(spoken, "\u{2022}".repeat(13), "depth {depth}");
            assert!(!spoken.contains("canary"));
        }
    }

    fn x5_sensitive_doc(depth: usize) -> WebDoc {
        let secret = |role: SemRole| {
            let mut e = SemEntry::default();
            e.sem.role = role;
            e.sem.flags |= SemFlags::SECRET;
            Arc::new(NodeData {
                sem: Some(Arc::new(e)),
                ..NodeData::default()
            })
        };
        let mut nested = SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText)
                .text("x5-speech-canary")
                .data(secret(SemRole::StaticText)),
        );
        for _ in 0..depth {
            nested = SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Generic).data(secret(SemRole::Generic)),
                vec![nested],
            );
        }
        let root = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).data(secret(SemRole::DocumentWeb)),
            vec![nested],
        );
        let mut d = WebDoc::new(37);
        assert!(
            d.apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(root),
            })
            .is_ok()
        );
        d
    }

    #[test]
    fn x5_sensitive_document_masks_deep_text_in_speech() {
        for depth in [70usize, 512] {
            let d = x5_sensitive_doc(depth);
            let (id, start) = d
                .preorder()
                .find_map(|id| {
                    let off = d.offset_of(id)?;
                    (d.node(id).and_then(|v| v.text) == Some("x5-speech-canary"))
                        .then_some((id, off))
                })
                .expect("x5 canary node");
            assert!(secret(&d, id), "depth {depth}");
            let spoken = text_in(&d, start, start + 16);
            assert_eq!(spoken, "\u{2022}".repeat(16), "depth {depth}: {spoken:?}");
        }
    }
}
