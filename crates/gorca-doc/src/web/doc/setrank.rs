// SPDX-License-Identifier: GPL-3.0-or-later
//! Signed-weight set rank on the document treap (ADR-0030 section 2.7, design A;
//! `docs/reports/list-position-math.md` section 2.1; reference model and vectors in
//! `tools/research/list_position/`).
//!
//! Every treap node has a weight `w`: `+1` for a visible list item (`Cat::LIST_ITEM`), `-c(L)` for
//! a visible list `L` (`Cat::LIST`) that owns `c(L)` items, `0` otherwise. The document root is a
//! sentinel list that owns every item with no list ancestor. The treap summary carries `wsum` and
//! `wmax` (the maximum non-empty prefix sum).
//!
//! * **Invariant W.** For every list `L`, the sum of `w` over `L`'s subtree *excluding* `L` is
//!   `c(L)`. Hence the sum over the whole document is 0, and the sum over a detached subtree is the
//!   number of items it exports to the list it will be attached under.
//! * **Rank.** For an item `x` owned by `L`: `rank(x) = wincl(x) - wincl(L)`, where `wincl(n)` is the
//!   sum of `w` over every node up to and including `n` in document order.
//! * **Select.** The k-th item of `L` is the first position after `L` whose prefix sum reaches
//!   `wincl(L) + k + 1`; the `wmax` summary finds it in O(log n).
//! * **Updates.** An operation changes the weight of O(1) nodes (the node, its old owner and its new
//!   owner), each at O(log n) treap cost plus an O(D) walk up the tree to find an owner.

use std::collections::HashMap;

use gorca_model::DocNodeId;

use super::{NIL, SetKind, WebDoc};
use crate::web::cats::Cat;

impl WebDoc {
    // ---------------------------------------------------------------- kinds and owners

    pub(super) fn set_kind(&self, s: u32) -> SetKind {
        if s == self.root {
            return SetKind::List;
        }
        let own = self.tn[s as usize].own;
        if own & Cat::LIST.0 != 0 {
            SetKind::List
        } else if own & Cat::LIST_ITEM.0 != 0 {
            SetKind::Item
        } else {
            SetKind::Other
        }
    }

    /// Nearest list strictly above `x` in its tree (the root sentinel at worst for an attached
    /// node, `NIL` inside a detached subtree with no list above `x`).
    pub(super) fn owner_above(&self, x: u32) -> u32 {
        let mut p = self.slots[x as usize].parent;
        while p != NIL {
            if self.set_kind(p) == SetKind::List {
                return p;
            }
            p = self.slots[p as usize].parent;
        }
        NIL
    }

    // ---------------------------------------------------------------- weights

    /// Sum of `w` over every node up to and including `x` in `x`'s treap.
    pub(super) fn wincl(&self, x: u32) -> i32 {
        let n = &self.tn[x as usize];
        let mut s = n.w
            + if n.l == NIL {
                0
            } else {
                self.tn[n.l as usize].wsum
            };
        let mut cur = x;
        loop {
            let p = self.tn[cur as usize].up;
            if p == NIL {
                return s;
            }
            let pn = &self.tn[p as usize];
            if pn.r == cur {
                s += pn.w
                    + if pn.l == NIL {
                        0
                    } else {
                        self.tn[pn.l as usize].wsum
                    };
            }
            cur = p;
        }
    }

    /// Set a node's weight and refresh the summaries above it.
    pub(super) fn set_w(&mut self, x: u32, v: i32) {
        if self.tn[x as usize].w == v {
            return;
        }
        self.tn[x as usize].w = v;
        self.pull_path(x);
    }

    /// The owner `o` gained (`delta > 0`) or lost items: `c(o) += delta`, `w(o) = -c(o)`.
    pub(super) fn bump(&mut self, o: u32, delta: i32) {
        if o == NIL || delta == 0 {
            return;
        }
        let w = self.tn[o as usize].w - delta;
        self.set_w(o, w);
    }

    /// Weights of a freshly created subtree (`nodes` in preorder, linked among themselves, the
    /// top not linked to its parent yet), before its treap is built. Returns the number of items
    /// the subtree exports to the list above it. `top_is_root`: the top becomes the document
    /// root (a sentinel list).
    pub(crate) fn init_weights(&mut self, nodes: &[u32], top_is_root: bool) -> i32 {
        let mut exported = 0;
        let mut stack: Vec<(u32, u32)> = Vec::new();
        for (i, &x) in nodes.iter().enumerate() {
            let parent = self.slots[x as usize].parent;
            while let Some(&(n, _)) = stack.last() {
                if n == parent {
                    break;
                }
                stack.pop();
            }
            let owner = stack.last().map_or(NIL, |&(_, o)| o);
            let own = self.tn[x as usize].own;
            let kind = if (i == 0 && top_is_root) || own & Cat::LIST.0 != 0 {
                SetKind::List
            } else if own & Cat::LIST_ITEM.0 != 0 {
                SetKind::Item
            } else {
                SetKind::Other
            };
            match kind {
                SetKind::Item => {
                    self.tn[x as usize].w = 1;
                    if owner == NIL {
                        exported += 1;
                    } else {
                        self.tn[owner as usize].w -= 1;
                    }
                }
                SetKind::List | SetKind::Other => {}
            }
            stack.push((x, if kind == SetKind::List { x } else { owner }));
        }
        exported
    }

    /// The node's kind changed from `old` to `new` (a role patch, a hide toggle): move the
    /// weights of the node and its owner.
    pub(super) fn reweigh(&mut self, s: u32, old: SetKind, new: SetKind) {
        let o = self.owner_above(s);
        match old {
            SetKind::Item => {
                self.set_w(s, 0);
                self.bump(o, -1);
            }
            SetKind::List => {
                let c = -self.tn[s as usize].w;
                self.set_w(s, 0);
                self.bump(o, c);
            }
            SetKind::Other => {}
        }
        match new {
            SetKind::Item => {
                self.set_w(s, 1);
                self.bump(o, 1);
            }
            SetKind::List => {
                let end = self.last_desc(s);
                let inside = self.wincl(end) - self.wincl(s);
                self.set_w(s, -inside);
                self.bump(o, -inside);
            }
            SetKind::Other => {}
        }
    }

    // ---------------------------------------------------------------- queries

    /// The nearest list ancestor of the list item `id`, and `id`'s 1-based position among that
    /// list's items (document order, nested lists excluded). `None` for a node that is not a
    /// visible list item, one with no list above it (the document root is not reported) and a
    /// node outside the document tree. O(log n + D).
    pub fn list_rank(&self, id: DocNodeId) -> Option<(DocNodeId, u32)> {
        let s = self.resolve_attached(id).ok()?;
        if self.set_kind(s) != SetKind::Item {
            return None;
        }
        let o = self.owner_above(s);
        if o == NIL || o == self.root {
            return None;
        }
        let p = self.wincl(s) - self.wincl(o);
        Some((self.id_of(o), u32::try_from(p).ok()?))
    }

    /// The nearest list above `id` (never the document root), for any attached node. O(D).
    pub fn list_owner(&self, id: DocNodeId) -> Option<DocNodeId> {
        let s = self.resolve_attached(id).ok()?;
        let o = self.owner_above(s);
        (o != NIL && o != self.root).then(|| self.id_of(o))
    }

    /// The number of visible list items the list `id` owns, in O(1). `None` for a node that is not
    /// a visible list and for the document root.
    pub fn list_count(&self, id: DocNodeId) -> Option<u32> {
        let s = self.resolve_attached(id).ok()?;
        if s == self.root || self.set_kind(s) != SetKind::List {
            return None;
        }
        u32::try_from(-self.tn[s as usize].w).ok()
    }

    /// The `k`-th (0-based) item the list `list` owns. O(log n).
    pub fn list_kth(&self, list: DocNodeId, k: u32) -> Option<DocNodeId> {
        let s = self.resolve_attached(list).ok()?;
        if s == self.root || self.set_kind(s) != SetKind::List {
            return None;
        }
        let c = u32::try_from(-self.tn[s as usize].w).ok()?;
        if k >= c {
            return None;
        }
        let lo = self.rank_of(s) + 1;
        let target = self.wincl(s) + i32::try_from(k).ok()? + 1;
        let t = self.first_reach(self.troot, 0, 0, lo, target)?;
        Some(self.id_of(t))
    }

    /// First node at position `>= lo` whose inclusive prefix sum reaches `target`. `acc` is the
    /// sum of everything before this subtree, `off` its first position.
    fn first_reach(&self, t: u32, off: u32, acc: i32, lo: u32, target: i32) -> Option<u32> {
        if t == NIL {
            return None;
        }
        let n = &self.tn[t as usize];
        if off + n.size <= lo {
            return None;
        }
        if off >= lo && acc + n.wmax < target {
            return None;
        }
        let ls = self.size(n.l);
        if let Some(x) = self.first_reach(n.l, off, acc, lo, target) {
            return Some(x);
        }
        let accl = acc
            + if n.l == NIL {
                0
            } else {
                self.tn[n.l as usize].wsum
            };
        let here = accl + n.w;
        let p = off + ls;
        if p >= lo && here >= target {
            return Some(t);
        }
        self.first_reach(n.r, p + 1, here, lo, target)
    }

    // ---------------------------------------------------------------- invariants

    /// Check the weight invariants of one tree (`pre` in preorder, summaries already checked for
    /// the other fields): every weight matches the tree (`+1` item, `0` other, `-c(L)` for a list
    /// that owns `c(L)` items by nearest-list ownership), the summaries match, and the treap sum
    /// is 0 for the document, or the number of exported items for a detached subtree.
    pub(super) fn validate_weights(
        &self,
        pre: &[u32],
        troot: u32,
        main: bool,
    ) -> Result<(), String> {
        let mut owned: HashMap<u32, i32> = HashMap::new();
        let mut exported = 0i32;
        let mut stack: Vec<(u32, u32)> = Vec::new();
        for &x in pre {
            let parent = self.slots[x as usize].parent;
            while let Some(&(n, _)) = stack.last() {
                if n == parent {
                    break;
                }
                stack.pop();
            }
            let owner = stack.last().map_or(NIL, |&(_, o)| o);
            let kind = if main && x == self.root {
                SetKind::List
            } else {
                self.set_kind(x)
            };
            if kind == SetKind::Item {
                if owner == NIL {
                    exported += 1;
                } else {
                    *owned.entry(owner).or_insert(0) += 1;
                }
            }
            stack.push((x, if kind == SetKind::List { x } else { owner }));
            if kind == SetKind::List {
                owned.entry(x).or_insert(0);
            }
        }
        for &x in pre {
            let w = self.tn[x as usize].w;
            let want = match self.set_kind(x) {
                SetKind::Item => 1,
                SetKind::List => -owned.get(&x).copied().unwrap_or(0),
                SetKind::Other => 0,
            };
            if w != want {
                return Err(format!("weight {w} at {x}, expected {want}"));
            }
            let n = &self.tn[x as usize];
            let (mut sm, mut mx) = (0i32, i32::MIN);
            if n.l != NIL {
                sm = self.tn[n.l as usize].wsum;
                mx = self.tn[n.l as usize].wmax;
            }
            sm += n.w;
            mx = mx.max(sm);
            if n.r != NIL {
                mx = mx.max(sm + self.tn[n.r as usize].wmax);
                sm += self.tn[n.r as usize].wsum;
            }
            if sm != n.wsum || mx != n.wmax {
                return Err(format!("stale weight summary at {x}"));
            }
        }
        let total = self.tn[troot as usize].wsum;
        let want = if main { 0 } else { exported };
        if total != want {
            return Err(format!("weight sum {total}, expected {want} (main={main})"));
        }
        Ok(())
    }
}
