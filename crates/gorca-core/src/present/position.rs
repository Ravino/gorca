// SPDX-License-Identifier: GPL-3.0-or-later
//! The Reader's side of ADR-0030: gather what the core counted for an item and hand it to the
//! resolver in `gorca-present`. Web items are counted by the document mirror's signed-weight
//! index (`WebDoc::list_rank` / `list_count` / `list_kth`, O(log n)); native items by their
//! parent's child list (bounded, no IPC: an unknown answer is no answer, ADR-0022 SM-6).
//!
//! The verdict on a list's declared values is decided once per list ([`ListVerdict`]) and used by
//! the list entry and by every item of it, so one list never says two totals or two numberings.

use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroU32;
use std::sync::Mutex;

use gorca_doc::web::{Cat, DocNodeId, WebDoc};
use gorca_model::sem::{Group, ProvCode, SemEntry, SemFlags, SemRole, SetPos};
use gorca_model::{ChildList, DocId, NodeKey, NodeSnapshot};
use gorca_present::{ListExtent, PosAnswer, SetFacts, SetIndex, list_extent, resolve_position};

use crate::nodekind::role_of;
use crate::reader::Reader;

/// Parents with more children than this get no counted position for the non-list families
/// (ADR-0030 section 2.3). Item-only parents (list, listbox, tree) use the index in the parent
/// and the child count beyond it, which cost nothing.
const NATIVE_MEMBER_CAP: usize = 256;

/// A list with more members than this is judged on a sample (the first and last
/// [`SAMPLE_ENDS`], and an even stride between): the verdict is still one per list.
const VERDICT_FULL: u32 = 4096;
const SAMPLE_ENDS: u32 = 1024;
const SAMPLE_STRIDE_COUNT: u32 = 2048;

/// A role patch, a user override or a synthetic node made the role: a declared `posinset` was
/// written for the engine's tree and not for this one (LP-5).
fn role_patched(e: &SemEntry) -> bool {
    matches!(
        e.prov.get(Group::Role),
        Some(ProvCode::Patch | ProvCode::User)
    ) || e.sem.flags.contains(SemFlags::SYNTHETIC)
}

/// The position the source declared. Plugins never send numbers (LP-1): a position whose
/// provenance is a patch or an inference is not the source's and is not used.
fn declared_pos(e: &SemEntry) -> Option<SetPos> {
    match e.prov.get(Group::SetPos) {
        Some(
            ProvCode::Patch | ProvCode::Inferred | ProvCode::Derived | ProvCode::DerivedTainted,
        ) => None,
        Some(_) | None => e.sem.pos,
    }
}

fn declared_of(d: &WebDoc, id: DocNodeId) -> Option<SetPos> {
    d.sem_of(id).and_then(declared_pos)
}

/// What the whole list says about its declared values (RL-1) and its structure (LP-5), decided
/// once and used by the list entry and by every item.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent verdicts, one per bit of the call site
pub(crate) struct ListVerdict {
    /// Number of items the list owns.
    pub count: u32,
    /// The declared values agree across the list: one size, positions strictly increasing, the
    /// size not below the largest position.
    pub declared_ok: bool,
    /// The list or any member has a role that is not the observed one (patch, user, synthetic).
    pub patched: bool,
    /// The one declared size, if any member declared one.
    pub size: Option<NonZeroU32>,
    /// Positions are declared and no size is: the items may be a window of a longer list.
    pub windowed: bool,
    /// RL-2/RL-3: the list is open-ended (plugin `extent`, a suspect list, or role `Feed`).
    pub open_ended: bool,
    /// RL-3/RL-4: the suspicion itself, remembered per list identity for the session.
    pub suspect: bool,
}

/// Indices of the members to judge: all of them, or a sample for a very long list.
fn sample(count: u32) -> impl Iterator<Item = u32> {
    let full = count <= VERDICT_FULL;
    let stride = (count / SAMPLE_STRIDE_COUNT).max(1);
    (0..count)
        .filter(move |k| full || *k < SAMPLE_ENDS || *k >= count - SAMPLE_ENDS || *k % stride == 0)
}

/// The verdict on a list. `None` for a node that is not a visible list.
pub(crate) fn list_verdict(d: &WebDoc, list: DocNodeId) -> Option<ListVerdict> {
    let count = d.list_count(list)?;
    let list_entry = d.sem_of(list);
    let mut patched = list_entry.is_some_and(role_patched);
    // RL-3: role Feed is open-ended; a plugin's `extent = open-ended` (RL-2) is open-ended; the
    // document actor's churn suspicion (RL-3) is too.
    let mut suspect = list_entry.is_some_and(|e| e.sem.role == SemRole::Feed);
    let extent = d
        .node(list)
        .and_then(|v| v.data)
        .and_then(|m| m.extent.as_deref());
    let plugin_open = extent.is_some_and(|e| e.open_ended.is_some());
    if extent.is_some_and(|e| e.suspect) {
        suspect = true;
    }
    let mut ok = true;
    let mut size: Option<NonZeroU32> = None;
    let mut any_pos = false;
    let mut last_pos = 0u32;
    let mut first_pos: Option<u32> = None;
    for k in sample(count) {
        let Some(m) = d.list_kth(list, k) else {
            continue;
        };
        let e = d.sem_of(m);
        patched |= e.is_some_and(role_patched);
        let Some(sp) = e.and_then(declared_pos) else {
            continue;
        };
        any_pos = true;
        if first_pos.is_none() {
            first_pos = Some(sp.pos);
        }
        // RL-3: a declared total larger than the rendered members is a window, not the list.
        if sp.size.is_some_and(|n| n.get() > count) {
            suspect = true;
        }
        ok &= sp.pos > last_pos;
        last_pos = sp.pos;
        if let Some(n) = sp.size {
            ok &= size.is_none_or(|s| s == n) && n.get() >= sp.pos;
            size = Some(n);
        }
    }
    // RL-3: the first rendered posinset greater than 1 means the beginning is not rendered.
    if first_pos.is_some_and(|p| p > 1) {
        suspect = true;
    }
    ok &= size.is_none_or(|n| n.get() >= last_pos);
    Some(ListVerdict {
        count,
        declared_ok: ok,
        patched,
        size,
        windowed: ok && any_pos && size.is_none(),
        open_ended: plugin_open || suspect,
        suspect,
    })
}

/// The extent a verdict gives the list and every item of it.
fn verdict_extent(v: &ListVerdict) -> ListExtent {
    list_extent(
        v.count,
        v.size,
        v.declared_ok,
        v.open_ended || v.windowed,
        false,
    )
}

/// List identities whose RL-3 suspicion is remembered for the session (ADR-0030 RL-4): origin
/// hash and list signature hash. Bounded FIFO.
#[derive(Debug, Default)]
struct MemoState {
    verdicts: HashMap<(DocId, DocNodeId), CacheEntry>,
    order: VecDeque<((DocId, DocNodeId), u64)>,
    seq: u64,
    suspects: HashSet<(u64, u64)>,
    suspect_order: VecDeque<(u64, u64)>,
}

#[derive(Copy, Clone, Debug)]
struct CacheEntry {
    epoch: u64,
    seq: u64,
    verdict: ListVerdict,
}

/// Verdicts by document and list, valid while the list's own verdict generation is unchanged
/// (ADR-0030; per-list invalidation so an edit storm elsewhere does not recompute it), plus the
/// session's RL-4 suspicion memory keyed by origin and list signature.
#[derive(Debug, Default)]
pub(crate) struct VerdictMemo(Mutex<MemoState>);

/// Bounded LRU of list verdicts. A page with many lists no longer clears the whole cache.
const VERDICT_CAP: usize = 256;
/// Bounded session memory of suspect list identities (RL-4).
const SUSPECT_CAP: usize = 1024;

fn fnv_hash(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The RL-4 identity of a web list: document origin and list signature. The signature is the
/// role/tag/class path from the nearest landmark ancestor down to the list (the ADR-0029 anchor
/// of a synthetic list is not built yet and falls back to this path).
fn list_identity(d: &WebDoc, list: DocNodeId, origin: Option<&str>) -> (u64, u64) {
    let mut oh = 0xcbf2_9ce4_8422_2325u64;
    if let Some(o) = origin {
        oh = fnv_hash(oh, b"origin:");
        oh = fnv_hash(oh, o.as_bytes());
    } else {
        oh = fnv_hash(oh, b"no-origin");
    }
    let mut chain: Vec<DocNodeId> = Vec::with_capacity(16);
    let mut cur = Some(list);
    while let Some(id) = cur {
        if chain.len() >= 32 {
            break;
        }
        let Some(v) = d.node(id) else { break };
        chain.push(id);
        let role = d.sem_of(id).map_or(v.role, |e| e.sem.role);
        if v.cats.intersects(Cat::LANDMARK)
            || matches!(role, SemRole::Document | SemRole::DocumentWeb)
        {
            break;
        }
        cur = d.parent(id);
    }
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for id in chain.iter().rev() {
        let Some(v) = d.node(*id) else { continue };
        let role = d.sem_of(*id).map_or(v.role, |e| e.sem.role);
        h = fnv_hash(h, &role.code().to_le_bytes());
        let (tag, class_hash) = v
            .data
            .as_ref()
            .map_or(("", 0), |m| (m.basis.tag.as_str(), m.basis.class_hash));
        h = fnv_hash(h, tag.as_bytes());
        h = fnv_hash(h, &class_hash.to_le_bytes());
        h = fnv_hash(h, b"/");
    }
    (oh, h)
}

impl MemoState {
    fn touch(&mut self, key: (DocId, DocNodeId), epoch: u64, v: ListVerdict) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        self.verdicts.insert(
            key,
            CacheEntry {
                epoch,
                seq,
                verdict: v,
            },
        );
        self.order.push_back((key, seq));
        while self.verdicts.len() > VERDICT_CAP {
            let Some((k, s)) = self.order.pop_front() else {
                break;
            };
            if self.verdicts.get(&k).is_some_and(|e| e.seq == s) {
                self.verdicts.remove(&k);
            }
        }
        if self.order.len() > VERDICT_CAP * 4 {
            let mut items: Vec<((DocId, DocNodeId), u64)> =
                self.verdicts.iter().map(|(k, e)| (*k, e.seq)).collect();
            items.sort_unstable_by_key(|(_, s)| *s);
            self.order = items.into_iter().collect();
        }
    }

    fn remember(&mut self, ident: (u64, u64)) {
        if self.suspects.insert(ident) {
            self.suspect_order.push_back(ident);
            while self.suspects.len() > SUSPECT_CAP {
                let Some(old) = self.suspect_order.pop_front() else {
                    break;
                };
                if !self.suspect_order.contains(&old) {
                    self.suspects.remove(&old);
                }
            }
        }
    }
}

/// A Reader-scoped position lookup for the browse presenter: the session memo (verdict cache
/// and RL-4 memory) plus the document and its origin.
#[derive(Clone, Copy)]
pub(crate) struct PositionLookup<'a> {
    pub memo: &'a VerdictMemo,
    pub doc: DocId,
    pub origin: Option<&'a str>,
}

impl PositionLookup<'_> {
    pub(crate) fn item_answer(&self, d: &WebDoc, id: DocNodeId) -> Option<PosAnswer> {
        web_item_answer_with(d, id, |d, list| {
            self.memo.get(self.doc, d, list, self.origin)
        })
    }

    pub(crate) fn list_extent(&self, d: &WebDoc, id: DocNodeId) -> Option<ListExtent> {
        web_list_extent_with(d, id, self.memo, self.doc, self.origin)
    }
}

impl VerdictMemo {
    /// The verdict for `list`, computed once per list generation and remembering RL-4 suspicion
    /// across documents of the session. `origin` is the document's origin (RL-4 identity).
    pub(crate) fn get(
        &self,
        doc: DocId,
        d: &WebDoc,
        list: DocNodeId,
        origin: Option<&str>,
    ) -> Option<ListVerdict> {
        let epoch = d.list_epoch(list)?;
        let ident = list_identity(d, list, origin);
        let key = (doc, list);
        {
            let mut st = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(e) = st.verdicts.get(&key).copied()
                && e.epoch == epoch
            {
                let mut v = e.verdict;
                if !v.suspect && st.suspects.contains(&ident) {
                    v.suspect = true;
                    v.open_ended = true;
                    st.touch(key, epoch, v);
                } else {
                    st.touch(key, epoch, v);
                }
                return Some(v);
            }
        }
        let mut v = list_verdict(d, list)?;
        let mut st = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.suspects.contains(&ident) {
            v.suspect = true;
            v.open_ended = true;
        } else if v.suspect {
            st.remember(ident);
        }
        st.touch(key, epoch, v);
        Some(v)
    }
}

/// The set a node belongs to when it is not a counted list member: items of one family are
/// counted together, anything else between them (separators, wrappers) is crossed (ADR-0030
/// section 2.3 table).
fn family(role: SemRole) -> Option<u8> {
    const FAMILIES: [(u8, &[SemRole]); 7] = [
        (1, &[SemRole::ListItem]),
        (2, &[SemRole::Option]),
        (
            3,
            &[
                SemRole::MenuItem,
                SemRole::MenuItemCheckbox,
                SemRole::MenuItemRadio,
            ],
        ),
        (4, &[SemRole::Tab]),
        (5, &[SemRole::TreeItem]),
        (6, &[SemRole::Radio]),
        (7, &[SemRole::Article]),
    ];
    FAMILIES
        .iter()
        .find_map(|(id, roles)| roles.contains(&role).then_some(*id))
}

/// Same set: same family, and for tree items the same level.
fn same_set(a: &SemEntry, b: &SemEntry) -> bool {
    let fa = family(a.sem.role);
    fa.is_some()
        && fa == family(b.sem.role)
        && (a.sem.role != SemRole::TreeItem || a.sem.level == b.sem.level)
}

/// Is `id` inside a role=Feed ancestor? (RL-3: the role Feed makes its list suspect.)
fn under_feed(d: &WebDoc, id: DocNodeId) -> bool {
    let mut cur = d.parent(id);
    let mut n = 0;
    while let Some(x) = cur {
        if d.sem_of(x).is_some_and(|e| e.sem.role == SemRole::Feed) {
            return true;
        }
        if n > 512 {
            break;
        }
        cur = d.parent(x);
        n += 1;
    }
    false
}

/// Declared values of a web node that is not a counted list member (a tab, a menu item, a tree
/// item, a radio, an article, or a list item outside every list), with a count over the parent's
/// children for the families when nothing was declared (bounded).
fn web_other_answer(d: &WebDoc, id: DocNodeId) -> Option<PosAnswer> {
    let e = d.sem_of(id)?;
    let declared = declared_pos(e);
    // RL-3: an Article of a role=Feed belongs to a suspect list (no DOM total and no computed
    // index): the declared posinset survives as "item p" only.
    if e.sem.role == SemRole::Article && under_feed(d, id) {
        let declared = declared.filter(|d| d.pos >= 1);
        declared?;
        return resolve_position(
            declared,
            Some(SetFacts {
                pos: 0,
                size: 0,
                pending: false,
                open_ended: true,
                declared_consistent: true,
                structure_patched: role_patched(e),
            }),
        );
    }
    let counted = family(e.sem.role)
        .filter(|f| *f > 2) // list items and options are counted by the index or not at all
        .and_then(|_| {
            let parent = d.parent(id)?;
            if d.child_count(parent)? as usize > NATIVE_MEMBER_CAP {
                return None;
            }
            let (mut pos, mut size) = (0u32, 0u32);
            for c in d.children(parent) {
                if d.sem_of(c).is_some_and(|ce| same_set(e, ce)) {
                    size += 1;
                    if c == id {
                        pos = size;
                    }
                }
            }
            (pos > 0).then_some(SetFacts {
                pos,
                size,
                pending: false,
                open_ended: false,
                declared_consistent: true,
                structure_patched: role_patched(e),
            })
        });
    resolve_position(declared, counted)
}

/// The position answer of a web node, with the list verdict supplied by `verdict` (the Reader
/// memoises it per document revision). A counted list member gets the count and the list's
/// declared values by the one verdict of its list; any other node keeps its declared values.
fn web_item_answer_with(
    d: &WebDoc,
    id: DocNodeId,
    verdict: impl FnOnce(&WebDoc, DocNodeId) -> Option<ListVerdict>,
) -> Option<PosAnswer> {
    let Some((owner, pos)) = d.list_rank(id) else {
        return web_other_answer(d, id);
    };
    let v = verdict(d, owner)?;
    let usable = v.declared_ok;
    // One list, one total: the declared size of the list stands for every item of it.
    let declared = declared_of(d, id).map(|me| SetPos {
        size: if usable {
            v.size.filter(|n| n.get() >= me.pos)
        } else {
            me.size
        },
        ..me
    });
    let ans = resolve_position(
        declared,
        Some(SetFacts {
            pos,
            size: v.count,
            // The mirror has no coverage signal yet: a mirrored list is taken as whole.
            pending: false,
            // A plugin `extent` claim and RL-3/RL-4 suspicion (LP-c).
            open_ended: v.open_ended || v.windowed,
            declared_consistent: usable,
            structure_patched: v.patched,
        }),
    )?;
    // An item that declared nothing still says the list's total (one decision per list).
    Some(PosAnswer {
        extent: verdict_extent(&v),
        ..ans
    })
}

/// The position answer of a web node (see [`web_item_answer_with`]), without a memo.
pub(crate) fn web_item_answer(d: &WebDoc, id: DocNodeId) -> Option<PosAnswer> {
    web_item_answer_with(d, id, list_verdict)
}

/// What the core knows about the size of a web list, for its entry count. `None` for a node that
/// is not a visible list.
pub(crate) fn web_list_extent(d: &WebDoc, list: DocNodeId) -> Option<ListExtent> {
    list_verdict(d, list).map(|v| verdict_extent(&v))
}

/// [`web_list_extent`] through the session memo (per-list cache and RL-4 memory).
pub(crate) fn web_list_extent_with(
    d: &WebDoc,
    list: DocNodeId,
    memo: &VerdictMemo,
    doc: DocId,
    origin: Option<&str>,
) -> Option<ListExtent> {
    memo.get(doc, d, list, origin).map(|v| verdict_extent(&v))
}

/// The document mirror as a [`SetIndex`] (ADR-0030 section 2.3).
#[cfg_attr(not(test), allow(dead_code))] // the trait adapter; the Reader memoises through `web_item_answer_with`
pub(crate) struct WebIndex<'a>(pub &'a WebDoc);

impl SetIndex for WebIndex<'_> {
    type Node = DocNodeId;

    fn item_pos(&self, item: DocNodeId) -> Option<PosAnswer> {
        web_item_answer(self.0, item)
    }

    fn extent(&self, list: DocNodeId) -> ListExtent {
        web_list_extent(self.0, list).unwrap_or(ListExtent::OpenEnded)
    }
}

/// Parents that hold only items: Orca's shortcut (index in the parent, child count) applies when
/// the siblings' roles are not cached, or when the parent is too long to count roles
/// (`ax_utilities.py` set members).
fn item_only_parent(role: SemRole) -> bool {
    matches!(role, SemRole::List | SemRole::Listbox | SemRole::Tree)
}

/// Index in the parent and child count for an item of an item-only parent, from the parent's
/// child list alone. The answer of the pre-ADR where-am-I, kept for the case where no sibling is
/// known (a list whose rows are not cached), as ADR-0030 section 2.4 says.
pub(crate) fn shortcut_answer(parent: &NodeSnapshot, child: NodeKey) -> Option<PosAnswer> {
    if !item_only_parent(role_of(parent)) {
        return None;
    }
    let ChildList::Known(list) = parent.children() else {
        return None;
    };
    let at = list.iter().position(|k| *k == child)?;
    resolve_position(None, shortcut_facts(at, list.len()))
}

fn shortcut_facts(at: usize, len: usize) -> Option<SetFacts> {
    Some(SetFacts {
        pos: u32::try_from(at + 1).ok()?,
        size: u32::try_from(len).ok()?,
        pending: false,
        open_ended: false,
        declared_consistent: true,
        structure_patched: false,
    })
}

impl Reader {
    /// The position of `snap` in its set, by the ADR-0030 resolver: the document mirror's count
    /// for a web node, the parent's child list for a native one, the source's own declaration
    /// where the structure is not ours to count. `None` when the node has no position to say.
    pub(crate) fn position_of(&self, snap: &NodeSnapshot) -> Option<PosAnswer> {
        let key = snap.key();
        if let Some(b) = self.web.as_ref()
            && let Some((doc, id)) = b.join.get(key)
            && let Some(h) = b.docs.get(doc)
        {
            let origin = b.doc_sites.get(&doc).map(|s| s.origin.as_ref());
            return h.read.with(|d| {
                web_item_answer_with(d, id, |d, list| self.pos_memo.get(doc, d, list, origin))
            });
        }
        let entry = self.fused_entry(snap);
        let declared = declared_pos(&entry);
        let facts = self.native_facts(snap, &entry);
        resolve_position(declared, facts)
    }

    /// What the parent's child list says about a native item.
    fn native_facts(&self, snap: &NodeSnapshot, entry: &SemEntry) -> Option<SetFacts> {
        family(entry.sem.role)?;
        let parent = self.dir.lookup(snap.parent()?).hit()?;
        let ChildList::Known(list) = parent.children() else {
            return None;
        };
        let at = list.iter().position(|k| *k == snap.key())?;
        if list.len() > NATIVE_MEMBER_CAP {
            // Too many siblings to read their roles: an item-only parent still has an exact
            // index and count; anything else says nothing rather than cutting off silently.
            return item_only_parent(role_of(&parent))
                .then(|| shortcut_facts(at, list.len()))
                .flatten();
        }
        // Count the siblings of the same set. A sibling the mirror does not know makes the count
        // unreliable, except in an item-only parent (Orca's shortcut).
        let mut pos = 0u32;
        let mut size = 0u32;
        for (i, k) in list.iter().enumerate() {
            let Some(sib) = self.dir.lookup(*k).hit() else {
                return item_only_parent(role_of(&parent))
                    .then(|| shortcut_facts(at, list.len()))
                    .flatten();
            };
            if same_set(entry, &crate::present::entry_of(&sib)) {
                size += 1;
                if i <= at {
                    pos += 1;
                }
            }
        }
        Some(SetFacts {
            pos,
            size,
            pending: false,
            open_ended: false,
            declared_consistent: true,
            structure_patched: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU32;
    use std::sync::Arc;

    use gorca_doc::web::{DocOp, NodeData, NodeSpec, PropsPatch, SubtreeSpec};
    use gorca_model::sem::PosSrc;
    use gorca_model::{DocId, ExtentOwner, NodeExtent};
    use gorca_present::PosWords;

    fn entry(role: SemRole, pos: Option<(u32, u32)>, patched: bool) -> Arc<NodeData> {
        let mut e = SemEntry::default();
        e.sem.role = role;
        e.sem.pos = pos.map(|(p, n)| SetPos {
            pos: p,
            size: NonZeroU32::new(n),
            src: PosSrc::Author,
        });
        if patched {
            e.prov.set(Group::Role, ProvCode::Patch);
        } else {
            e.prov.set(Group::Role, ProvCode::ObservedPrimary);
        }
        Arc::new(NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        })
    }

    fn item(pos: Option<(u32, u32)>) -> SubtreeSpec {
        SubtreeSpec::leaf(NodeSpec::new(SemRole::ListItem).data(entry(
            SemRole::ListItem,
            pos,
            false,
        )))
    }

    fn list(kids: Vec<SubtreeSpec>) -> SubtreeSpec {
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::List).data(entry(SemRole::List, None, false)),
            kids,
        )
    }

    fn list_with(kids: Vec<SubtreeSpec>, extent: Option<NodeExtent>) -> SubtreeSpec {
        let e = entry(SemRole::List, None, false);
        let data = NodeData {
            sem: e.sem.clone(),
            extent: extent.map(Arc::new),
            ..(*e).clone()
        };
        SubtreeSpec::with_children(NodeSpec::new(SemRole::List).data(Arc::new(data)), kids)
    }

    fn item_as(role: SemRole, pos: Option<(u32, u32)>) -> SubtreeSpec {
        SubtreeSpec::leaf(NodeSpec::new(role).data(entry(role, pos, false)))
    }

    fn wrapper(kids: Vec<SubtreeSpec>) -> SubtreeSpec {
        SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), kids)
    }

    /// A document `root > [spec]`; returns the doc and the preorder ids.
    fn doc_of(spec: SubtreeSpec) -> (WebDoc, Vec<DocNodeId>) {
        let mut d = WebDoc::new(1);
        let root = d
            .apply(&DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(SubtreeSpec::leaf(NodeSpec::new(SemRole::Document))),
            })
            .unwrap()
            .created[0];
        let out = d
            .apply(&DocOp::InsertSubtree {
                parent: Some(root),
                before: None,
                subtree: Arc::new(spec),
            })
            .unwrap();
        (d, out.created)
    }

    fn words(d: &WebDoc, id: DocNodeId) -> Option<PosWords> {
        web_item_answer(d, id).and_then(|a| a.words())
    }

    #[test]
    fn undeclared_items_behind_wrappers_are_counted_in_their_nearest_list() {
        let (d, ids) = doc_of(list(vec![
            wrapper(vec![item(None), item(None)]),
            item(None),
        ]));
        // ids: 0 list, 1 div, 2 item, 3 item, 4 item
        assert_eq!(words(&d, ids[2]), Some(PosWords::OfTotal { at: 1, of: 3 }));
        assert_eq!(words(&d, ids[3]), Some(PosWords::OfTotal { at: 2, of: 3 }));
        assert_eq!(words(&d, ids[4]), Some(PosWords::OfTotal { at: 3, of: 3 }));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::Complete(3)));
        assert_eq!(WebIndex(&d).extent(ids[0]), ListExtent::Complete(3));
        assert_eq!(words(&d, ids[1]), None, "a wrapper is not an item");
    }

    #[test]
    fn nested_lists_are_their_own_sets() {
        let (d, ids) = doc_of(list(vec![
            item(None),
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::ListItem).data(entry(SemRole::ListItem, None, false)),
                vec![list(vec![item(None), item(None)])],
            ),
        ]));
        // ids: 0 list, 1 item, 2 item (holds), 3 list, 4 item, 5 item
        assert_eq!(words(&d, ids[2]), Some(PosWords::OfTotal { at: 2, of: 2 }));
        assert_eq!(words(&d, ids[5]), Some(PosWords::OfTotal { at: 2, of: 2 }));
        assert_eq!(web_list_extent(&d, ids[3]), Some(ListExtent::Complete(2)));
    }

    #[test]
    fn an_author_s_consistent_declaration_is_kept_and_gives_the_total() {
        // The whole declared list is rendered (three items, setsize 3): RL-1 holds and RL-3
        // suspects nothing, so the declared total and positions are said.
        let (d, ids) = doc_of(list(vec![
            item(Some((1, 3))),
            item(Some((2, 3))),
            item(Some((3, 3))),
        ]));
        assert_eq!(words(&d, ids[1]), Some(PosWords::OfTotal { at: 1, of: 3 }));
        assert_eq!(words(&d, ids[3]), Some(PosWords::OfTotal { at: 3, of: 3 }));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::Declared(3)));
    }

    #[test]
    fn a_declared_total_larger_than_the_rendered_members_is_open_ended() {
        // RL-3: two rendered items declare 1003..1004 of 30000. The list is suspect, hence
        // OpenEnded: the item says the declared posinset only ("item 1003"), never a total.
        let (d, ids) = doc_of(list(vec![
            item(Some((1003, 30000))),
            item(Some((1004, 30000))),
        ]));
        assert_eq!(words(&d, ids[1]), Some(PosWords::ItemOnly { at: 1003 }));
        assert_eq!(words(&d, ids[2]), Some(PosWords::ItemOnly { at: 1004 }));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::OpenEnded));
        let v = list_verdict(&d, ids[0]).unwrap();
        assert!(v.suspect && v.open_ended);
    }

    #[test]
    fn an_inconsistent_declaration_is_ignored_in_favour_of_the_count() {
        // RL-1: two identical positions cannot be trusted. The declared size equals the rendered
        // count and the first position is 1, so RL-3 does not suspect the list.
        let (d, ids) = doc_of(list(vec![item(Some((1, 2))), item(Some((1, 2)))]));
        assert_eq!(words(&d, ids[1]), Some(PosWords::OfTotal { at: 1, of: 2 }));
        assert_eq!(words(&d, ids[2]), Some(PosWords::OfTotal { at: 2, of: 2 }));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::Complete(2)));
    }

    #[test]
    fn a_size_that_changes_halfway_down_the_list_is_caught_from_every_item() {
        // An engine that counts a wrapped item apart: 3 of 3 for the first three, 4 of 4 for the
        // last. The neighbours of the second item agree, but its answer must not depend on
        // which item was asked first.
        let (d, ids) = doc_of(list(vec![
            item(Some((1, 3))),
            item(Some((2, 3))),
            item(Some((3, 3))),
            item(Some((4, 4))),
        ]));
        for (k, at) in [(1usize, 1u32), (2, 2), (3, 3), (4, 4)] {
            assert_eq!(
                words(&d, ids[k]),
                Some(PosWords::OfTotal { at, of: 4 }),
                "item {k}"
            );
        }
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::Complete(4)));
    }

    #[test]
    fn a_windowed_list_with_positions_but_no_size_says_item_p_and_no_count() {
        let (d, ids) = doc_of(list(vec![item(Some((1003, 0))), item(Some((1004, 0)))]));
        assert_eq!(words(&d, ids[1]), Some(PosWords::ItemOnly { at: 1003 }));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::OpenEnded));
    }

    #[test]
    fn a_role_patch_makes_the_declared_position_stale_but_the_size_survives() {
        // The declared list is the whole rendered list (12 items of 12), so RL-3 suspects
        // nothing; a plugin re-roled the second item, so its declared position is stale while
        // the declared size still stands (ADR-0030 section 2.3 steps 1 and 2 per list).
        let kids: Vec<SubtreeSpec> = (1..=12u32).map(|p| item(Some((p, 12)))).collect();
        let (mut d, ids) = doc_of(list(kids));
        d.apply(&DocOp::SetProps {
            id: ids[2],
            patch: PropsPatch {
                data: Some(Some(entry(SemRole::ListItem, Some((2, 12)), true))),
                ..PropsPatch::default()
            },
        })
        .unwrap();
        assert_eq!(words(&d, ids[1]), Some(PosWords::OfTotal { at: 1, of: 12 }));
        assert_eq!(words(&d, ids[2]), Some(PosWords::OfTotal { at: 2, of: 12 }));
    }

    #[test]
    fn an_item_outside_every_list_has_no_position() {
        let (d, ids) = doc_of(wrapper(vec![item(None)]));
        assert_eq!(web_item_answer(&d, ids[1]), None);
        assert_eq!(web_list_extent(&d, ids[0]), None);
    }
    // ---------------------------------------------------------------- review probes (ADR-0030 LP-a/b)

    #[test]
    fn probe_r1_a_patched_sibling_must_not_split_one_list_into_two_numberings() {
        // ADR-0030 section 2.3 step 1: a declared posinset is used only while the owner list's
        // struct_patched counter is 0. One re-roled member therefore turns the whole list to the
        // computed numbering: the user hears consecutive positions, never "9 of 12" then "2 of 12".
        // The declared list is the whole rendered list (3 items of 3) so RL-3 does not apply.
        let (mut d, ids) = doc_of(list(vec![
            item(Some((1, 3))),
            item(Some((2, 3))),
            item(Some((3, 3))),
        ]));
        d.apply(&DocOp::SetProps {
            id: ids[2],
            patch: PropsPatch {
                data: Some(Some(entry(SemRole::ListItem, Some((2, 3)), true))),
                ..PropsPatch::default()
            },
        })
        .unwrap();
        let a = words(&d, ids[1]);
        let b = words(&d, ids[2]);
        let c = words(&d, ids[3]);
        let at = |w: Option<PosWords>| match w {
            Some(PosWords::OfTotal { at, .. } | PosWords::ItemOnly { at }) => at,
            None => 0,
        };
        assert!(
            at(a) < at(b) && at(b) < at(c) && at(b) == at(a) + 1 && at(c) == at(b) + 1,
            "consecutive items must say consecutive positions: {a:?}, {b:?}, {c:?}"
        );
    }

    #[test]
    fn probe_r2_one_odd_size_in_the_middle_must_not_give_two_totals_in_one_list() {
        // RL-1: "every rendered member that carries a setsize carries the same value", and a
        // failed check marks the whole list decl_inconsistent. The branch only compares an item
        // with its neighbours and the two ends, so items 1, 2, 4, 5 keep "x of 9" and item 3
        // (inconsistent with its neighbours) falls back to the count: "3 of 5".
        let (d, ids) = doc_of(list(vec![
            item(Some((1, 9))),
            item(Some((2, 9))),
            item(Some((3, 4))),
            item(Some((4, 9))),
            item(Some((5, 9))),
        ]));
        let totals: Vec<Option<u32>> = (1..=5)
            .map(|k| match words(&d, ids[k]) {
                Some(PosWords::OfTotal { of, .. }) => Some(of),
                _ => None,
            })
            .collect();
        assert!(
            totals.windows(2).all(|w| w[0] == w[1]),
            "one list, one total: {totals:?}"
        );
    }

    #[test]
    fn probe_r3_list_entry_and_items_must_agree_on_whether_a_total_is_known() {
        // Declared positions without sizes that are inconsistent (decreasing): the items fall
        // back to the count and say "1 of 2", "2 of 2", but the list entry treats the list as
        // windowed and says just "list". LP-7 / LP-2: the entry and its items disagree.
        let (d, ids) = doc_of(list(vec![item(Some((5, 0))), item(Some((3, 0)))]));
        let item_total = match words(&d, ids[1]) {
            Some(PosWords::OfTotal { of, .. }) => Some(of),
            _ => None,
        };
        let entry_total = web_list_extent(&d, ids[0]).and_then(ListExtent::total);
        assert_eq!(item_total, entry_total, "entry and items must agree");
    }

    #[test]
    fn probe_r4_a_web_tab_keeps_its_declared_position() {
        // ADR-0030 section 2.3: the non-list families (tabs, menu items, tree items, radios) keep
        // their declared values. `Reader::position_of` returns the web index's answer for every
        // node of a mirrored document and never falls back to `sem.pos`, so a Gecko/Chromium tab
        // that declares "2 of 4" says nothing in focus mode and in where-am-I (main's where-am-I
        // said the index in the parent's child list).
        let tab = |p: u32| {
            SubtreeSpec::leaf(NodeSpec::new(SemRole::Tab).data(entry(
                SemRole::Tab,
                Some((p, 4)),
                false,
            )))
        };
        let (d, ids) = doc_of(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::TabList).data(entry(SemRole::TabList, None, false)),
            vec![tab(1), tab(2), tab(3), tab(4)],
        ));
        assert!(
            declared_of(&d, ids[2]).is_some(),
            "the source declared 2 of 4"
        );
        assert_eq!(
            WebIndex(&d).item_pos(ids[2]).and_then(|a| a.words()),
            Some(PosWords::OfTotal { at: 2, of: 4 }),
            "the web path of position_of must keep a declared position of a non-list family"
        );
    }

    #[test]
    fn a_position_that_a_plugin_patched_in_is_not_the_sources_and_is_ignored() {
        // LP-1 / R-7: provenance Patch on the setpos group means a plugin wrote it.
        let mut e = SemEntry::default();
        e.sem.role = SemRole::ListItem;
        e.sem.pos = Some(SetPos {
            pos: 77,
            size: NonZeroU32::new(99),
            src: PosSrc::Author,
        });
        e.prov.set(Group::Role, ProvCode::ObservedPrimary);
        e.prov.set(Group::SetPos, ProvCode::Patch);
        let forged = SubtreeSpec::leaf(NodeSpec::new(SemRole::ListItem).data(Arc::new(NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        })));
        let (d, ids) = doc_of(list(vec![forged, item(None)]));
        assert_eq!(words(&d, ids[1]), Some(PosWords::OfTotal { at: 1, of: 2 }));
    }

    #[test]
    fn menu_items_and_tree_items_without_a_declaration_are_counted_among_their_siblings() {
        let mi = |n: &str| {
            SubtreeSpec::leaf(NodeSpec::new(SemRole::MenuItem).name(n).data(entry(
                SemRole::MenuItem,
                None,
                false,
            )))
        };
        let (d, ids) = doc_of(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Menu).data(entry(SemRole::Menu, None, false)),
            vec![mi("a"), mi("b"), mi("c")],
        ));
        assert_eq!(words(&d, ids[2]), Some(PosWords::OfTotal { at: 2, of: 3 }));
        // Tree items count within their own level only.
        let ti = |lvl: u8, kids: Vec<SubtreeSpec>| {
            let mut e = SemEntry::default();
            e.sem.role = SemRole::TreeItem;
            e.sem.level = lvl;
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::TreeItem).data(Arc::new(NodeData {
                    sem: Some(Arc::new(e)),
                    ..NodeData::default()
                })),
                kids,
            )
        };
        let (d, ids) = doc_of(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Tree),
            vec![ti(1, vec![]), ti(2, vec![]), ti(1, vec![])],
        ));
        assert_eq!(words(&d, ids[3]), Some(PosWords::OfTotal { at: 2, of: 2 }));
    }

    #[test]
    fn a_list_judged_on_a_sample_still_has_one_verdict() {
        // 5000 items, one odd size near the middle (not in the sample ends): the verdict is
        // decided once, so every item and the entry agree whatever the verdict is.
        let kids: Vec<SubtreeSpec> = (1..=5000u32).map(|p| item(Some((p, 5000)))).collect();
        let (d, ids) = doc_of(list(kids));
        let entry_total = web_list_extent(&d, ids[0]).and_then(ListExtent::total);
        for k in [1usize, 2500, 5000] {
            let t = match words(&d, ids[k]) {
                Some(PosWords::OfTotal { of, .. }) => Some(of),
                _ => None,
            };
            assert_eq!(t, entry_total, "item {k}");
        }
        assert_eq!(entry_total, Some(5000));
    }
    // ---------------------------------------------------------------- LP-c: extent, RL-2..RL-4

    fn owner(name: &str, tainted: bool) -> ExtentOwner {
        ExtentOwner {
            owner: Arc::from(name),
            tainted,
        }
    }

    #[test]
    fn a_plugins_open_ended_claim_withholds_a_computed_index_and_the_count() {
        // RL-2: a T2/T3-trusted plugin says the list is virtual. Undeclared items would be
        // counted "1 of 2"; under the claim the list is OpenEnded and a computed index (a window
        // index) is not said at all.
        let extent = NodeExtent {
            open_ended: Some(owner("telegram-web", false)),
            suspect: false,
        };
        let (d, ids) = doc_of(list_with(
            vec![item(None), item(None)],
            Some(extent.clone()),
        ));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::OpenEnded));
        assert_eq!(words(&d, ids[1]), None);
        assert_eq!(words(&d, ids[2]), None);
        let v = list_verdict(&d, ids[0]).unwrap();
        assert!(v.open_ended && !v.suspect);

        // The plugin withdraws (`extent = unknown`): the core counts again.
        let (d2, ids2) = doc_of(list_with(vec![item(None), item(None)], None));
        assert_eq!(web_list_extent(&d2, ids2[0]), Some(ListExtent::Complete(2)));
        assert_eq!(
            words(&d2, ids2[1]),
            Some(PosWords::OfTotal { at: 1, of: 2 })
        );
    }

    #[test]
    fn a_plugins_open_ended_claim_keeps_the_authors_declared_posinset_only() {
        // RL-2 with RL-1: declared positions survive as "item p" (no total) when the list is
        // open-ended by a plugin.
        let extent = NodeExtent {
            open_ended: Some(owner("telegram-web", true)),
            suspect: false,
        };
        let (d, ids) = doc_of(list_with(
            vec![item(Some((1, 2))), item(Some((2, 2)))],
            Some(extent),
        ));
        assert_eq!(words(&d, ids[1]), Some(PosWords::ItemOnly { at: 1 }));
        assert_eq!(words(&d, ids[2]), Some(PosWords::ItemOnly { at: 2 }));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::OpenEnded));
    }

    #[test]
    fn an_actor_churn_suspicion_marks_the_list_open_ended() {
        // RL-3 churn: the document actor marks the list suspect after a scroll-attributed
        // end-of-list episode. A computed index is withheld; a declared posinset stays.
        let extent = NodeExtent {
            open_ended: None,
            suspect: true,
        };
        let (d, ids) = doc_of(list_with(vec![item(None), item(None)], Some(extent)));
        assert_eq!(web_list_extent(&d, ids[0]), Some(ListExtent::OpenEnded));
        assert_eq!(words(&d, ids[1]), None);
        let v = list_verdict(&d, ids[0]).unwrap();
        assert!(v.open_ended && v.suspect);
    }

    #[test]
    fn a_feed_is_always_open_ended_and_never_counts_its_articles() {
        // RL-3: the role Feed is suspect, hence OpenEnded regardless of the declarations: an
        // Article under a Feed says its declared posinset only, never a total or a computed index.
        let feed = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Feed).data(entry(SemRole::Feed, None, false)),
            vec![
                item_as(SemRole::Article, Some((1, 3))),
                item_as(SemRole::Article, Some((2, 3))),
                item_as(SemRole::Article, None),
            ],
        );
        let (d, ids) = doc_of(feed);
        assert_eq!(words(&d, ids[1]), Some(PosWords::ItemOnly { at: 1 }));
        assert_eq!(words(&d, ids[2]), Some(PosWords::ItemOnly { at: 2 }));
        assert_eq!(
            words(&d, ids[3]),
            None,
            "a computed index of a feed is withheld"
        );
        assert_eq!(
            web_item_answer(&d, ids[1]).map(|a| a.extent),
            Some(ListExtent::OpenEnded)
        );
    }

    #[test]
    fn a_rendered_posinset_above_one_suspects_the_list() {
        // RL-3: the first rendered posinset is 2 even though no setsize is declared: the window
        // starts in the middle, so the list is suspect.
        let (d, ids) = doc_of(list(vec![item(Some((2, 0))), item(Some((3, 0)))]));
        let v = list_verdict(&d, ids[0]).unwrap();
        assert!(v.suspect && v.open_ended);
        assert_eq!(words(&d, ids[1]), Some(PosWords::ItemOnly { at: 2 }));
    }

    #[test]
    fn rl4_suspicion_is_remembered_per_origin_and_list_signature() {
        // RL-4: a list that was suspected once stays OpenEnded for the session, across documents
        // of the same origin with the same role/tag/class path, and not for another origin.
        let extent = NodeExtent {
            open_ended: None,
            suspect: true,
        };
        let (d1, ids1) = doc_of(list_with(vec![item(None), item(None)], Some(extent)));
        let memo = VerdictMemo::default();
        let v1 = memo
            .get(DocId(1), &d1, ids1[0], Some("https://example.org"))
            .unwrap();
        assert!(v1.suspect && v1.open_ended);

        let (d2, ids2) = doc_of(list(vec![item(None), item(None)]));
        let v2 = memo
            .get(DocId(2), &d2, ids2[0], Some("https://example.org"))
            .unwrap();
        assert!(
            v2.suspect && v2.open_ended,
            "same origin + signature remembers"
        );
        let v3 = memo
            .get(DocId(3), &d2, ids2[0], Some("https://other.org"))
            .unwrap();
        assert!(!v3.suspect && !v3.open_ended, "another origin starts fresh");
        assert_eq!(v3.count, 2);
    }

    #[test]
    fn the_verdict_cache_is_bounded_and_per_list() {
        // The cache holds at most VERDICT_CAP lists (LRU); an edit to one list invalidates only
        // that list's generation, and e=list_verdict recomputes it.
        let memo = VerdictMemo::default();
        for i in 0..(u32::try_from(VERDICT_CAP).unwrap() + 20) {
            let (d, ids) = doc_of(list(vec![item(None)]));
            let v = memo
                .get(DocId(i), &d, ids[0], Some("https://example.org"))
                .unwrap();
            assert_eq!(v.count, 1);
        }
        assert!(memo.0.lock().unwrap().verdicts.len() <= VERDICT_CAP);

        let (mut d, ids) = doc_of(wrapper(vec![
            list(vec![item(None)]),
            list(vec![item(None), item(None)]),
        ]));
        let memo = VerdictMemo::default();
        assert_eq!(memo.get(DocId(10), &d, ids[1], None).unwrap().count, 1);
        assert_eq!(memo.get(DocId(10), &d, ids[3], None).unwrap().count, 2);
        let e1 = d.list_epoch(ids[1]);
        d.apply(&DocOp::InsertSubtree {
            parent: Some(ids[3]),
            before: None,
            subtree: Arc::new(item(None)),
        })
        .unwrap();
        assert_eq!(
            d.list_epoch(ids[1]),
            e1,
            "an unrelated list edit keeps the epoch"
        );
        assert_eq!(memo.get(DocId(10), &d, ids[3], None).unwrap().count, 3);
        assert_eq!(memo.get(DocId(10), &d, ids[1], None).unwrap().count, 1);
    }

    #[test]
    fn a_sample_verdict_keeps_the_entry_and_every_item_in_agreement() {
        // A declared size outside the sampled positions (the list is huge) does not produce two
        // different totals: the verdict is the list's, never the item's own declaration.
        let kids: Vec<SubtreeSpec> = (1..=5000u32)
            .map(|p| {
                if p == 1502 {
                    item(Some((p, 4)))
                } else {
                    item(Some((p, 5000)))
                }
            })
            .collect();
        let (d, ids) = doc_of(list(kids));
        let entry_total = web_list_extent(&d, ids[0]).and_then(ListExtent::total);
        assert_eq!(entry_total, Some(5000));
        for k in [1usize, 1502, 2500, 5000] {
            let t = match words(&d, ids[k]) {
                Some(PosWords::OfTotal { of, .. }) => Some(of),
                _ => None,
            };
            assert_eq!(t, entry_total, "item {k}");
        }
    }
}
