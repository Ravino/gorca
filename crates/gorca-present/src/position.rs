// SPDX-License-Identifier: GPL-3.0-or-later
//! List and set positions (ADR-0030): the resolver every surface asks.
//!
//! Sources declare (`SetPos` in the fused entry, from `posinset` / `setsize`), the core counts
//! (the document mirror's signed-weight index, or the parent's child list for native widgets), and
//! this module decides which of the two is said (section 2.3), whether a total may be said at all
//! (section 2.4) and what the field looks like (section 2.5). It is pure: it takes plain values
//! and reads no mirror, no snapshot and no IPC (ADR-0022 SM-6), so the same item gives the same
//! answer on every surface (LP-7).

use std::num::NonZeroU32;

use gorca_i18n::MsgId as M;
use gorca_model::sem::{Group, PosSrc, SetPos};

use crate::ir::{Arg, Content, Field, FieldKind, Origin, RowId};

/// Rule row of the position field.
pub const ROW_POSITION: RowId = RowId(9);

/// How much of a list the core may claim to know (ADR-0030 section 2.4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ListExtent {
    /// Computed over a list the core knows to be whole.
    Complete(u32),
    /// The source's own total (author or engine `setsize`).
    Declared(u32),
    /// The list may be longer than what is rendered, or the source said so: no total is said.
    OpenEnded,
    /// The mirror does not hold the whole list yet: no total, and nothing is said about the item.
    Pending,
}

impl ListExtent {
    /// The total a list entry or an item may say (LP-2): only `Declared` and `Complete`.
    pub const fn total(self) -> Option<u32> {
        match self {
            ListExtent::Complete(n) | ListExtent::Declared(n) => Some(n),
            ListExtent::OpenEnded | ListExtent::Pending => None,
        }
    }
}

/// The answer for one item: its position (if any) and what is known about its list.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PosAnswer {
    /// 1-based position in the set.
    pub pos: Option<u32>,
    pub extent: ListExtent,
    /// Where `pos` came from; `Computed` never appears in a `SemEntry` (LP-3).
    pub src: PosSrc,
}

/// What an item says about its position (the words behind the field).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PosWords {
    /// "3 of 30".
    OfTotal { at: u32, of: u32 },
    /// "item 3": a declared position of a list whose size is not known.
    ItemOnly { at: u32 },
}

impl PosAnswer {
    /// The words, or `None` when saying anything would be a claim the core cannot back: a
    /// computed position in an open-ended list is a window index (ADR-0030 section 2.4).
    pub const fn words(&self) -> Option<PosWords> {
        let Some(at) = self.pos else { return None };
        match self.extent {
            ListExtent::Complete(of) | ListExtent::Declared(of) => {
                Some(PosWords::OfTotal { at, of })
            }
            ListExtent::OpenEnded => match self.src {
                PosSrc::Computed => None,
                PosSrc::Author | PosSrc::Engine => Some(PosWords::ItemOnly { at }),
            },
            ListExtent::Pending => None,
        }
    }

    /// The position field (`FieldKind::POSITION`), last in an utterance.
    pub fn field(&self) -> Option<Field> {
        let content = match self.words()? {
            PosWords::OfTotal { at, of } => Content::msg(
                M::InfoPosition,
                vec![Arg::num("at", i64::from(at)), Arg::num("of", i64::from(of))],
            ),
            PosWords::ItemOnly { at } => {
                Content::msg(M::PositionNoTotal, vec![Arg::num("at", i64::from(at))])
            }
        };
        Some(Field::new(
            FieldKind::POSITION,
            content,
            Origin {
                row: ROW_POSITION,
                group: Group::SetPos.slot(),
                via: 0,
            },
        ))
    }
}

/// What the core counted for an item (the document index, or the parent's child list).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent facts, one per bit of the call site
pub struct SetFacts {
    /// 1-based position among the items its nearest list owns.
    pub pos: u32,
    /// Number of items the list owns.
    pub size: u32,
    /// The mirror does not hold the whole list yet.
    pub pending: bool,
    /// The list is known to be open-ended (a plugin's `extent` fact, a suspect list).
    pub open_ended: bool,
    /// RL-1: the declared values of the list agree with each other (ADR-0030 section 2.4).
    pub declared_consistent: bool,
    /// The item's role or its list's role is not the observed one (a patch, a hide, a synthetic
    /// level): a declared `posinset` no longer describes this tree (LP-5).
    pub structure_patched: bool,
}

/// Resolve the position of one item (ADR-0030 section 2.3, precedence per field).
///
/// 1. A declared position is used while the structure is unpatched and the declared values are
///    consistent.
/// 2. A declared size survives a patched structure while it is consistent; a declared position
///    does not.
/// 3. Everything else is computed.
///
/// `None` when neither side has a position.
pub fn resolve_position(declared: Option<SetPos>, facts: Option<SetFacts>) -> Option<PosAnswer> {
    // Validation (ADR-0022 PR-4): a position starts at 1; a size smaller than the position is
    // dropped.
    let declared = declared.filter(|d| d.pos >= 1).map(|d| SetPos {
        size: d.size.filter(|n| n.get() >= d.pos),
        ..d
    });
    let declared_ok = facts.is_none_or(|f| f.declared_consistent);
    let declared_pos =
        declared.filter(|_| declared_ok && facts.is_none_or(|f| !f.structure_patched));
    let declared_size: Option<NonZeroU32> = declared.filter(|_| declared_ok).and_then(|d| d.size);

    let (pos, src) = match (declared_pos, facts) {
        (Some(d), _) => (d.pos, d.src),
        (None, Some(f)) => (f.pos, PosSrc::Computed),
        (None, None) => return None,
    };
    let open = facts.is_some_and(|f| f.open_ended);
    let extent = if open {
        ListExtent::OpenEnded
    } else if let Some(n) = declared_size {
        ListExtent::Declared(n.get())
    } else if declared_pos.is_some() {
        // A declared position with no declared size: the list may be a window of something bigger.
        ListExtent::OpenEnded
    } else {
        match facts {
            Some(f) if f.pending => ListExtent::Pending,
            Some(f) => ListExtent::Complete(f.size),
            None => ListExtent::OpenEnded,
        }
    };
    Some(PosAnswer {
        pos: Some(pos),
        extent,
        src,
    })
}

/// RL-1 for one item against its neighbours in the list (document order): the declared sizes
/// agree where present, a size is at least the largest position, and positions are distinct and
/// increase. Items with no declared position are skipped (nothing to compare).
pub fn declared_consistent(item: SetPos, prev: Option<SetPos>, next: Option<SetPos>) -> bool {
    let size_ok = |a: SetPos, b: SetPos| match (a.size, b.size) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    };
    let fits = |s: SetPos| s.size.is_none_or(|n| n.get() >= s.pos);
    if !fits(item) {
        return false;
    }
    if let Some(p) = prev
        && !(p.pos < item.pos && size_ok(p, item) && fits(p))
    {
        return false;
    }
    if let Some(n) = next
        && !(item.pos < n.pos && size_ok(item, n) && fits(n))
    {
        return false;
    }
    true
}

/// RL-1 against the two ends of the list: the declared sizes agree with the first and the last
/// member's, and the position lies between theirs. The neighbour check alone cannot see a list
/// whose declared values change halfway (an engine that counts wrapped items per wrapper), and
/// the answer must not depend on which item was asked first (LP-7).
pub fn span_consistent(item: SetPos, first: Option<SetPos>, last: Option<SetPos>) -> bool {
    let size_ok = |a: SetPos, b: SetPos| match (a.size, b.size) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    };
    if let Some(f) = first
        && !(f.pos <= item.pos && size_ok(f, item))
    {
        return false;
    }
    if let Some(l) = last
        && !(item.pos <= l.pos && size_ok(item, l))
    {
        return false;
    }
    true
}

/// The extent of a list for its entry count (browse, quick navigation to a list) and for the
/// items' totals.
///
/// `declared_size`: the `setsize` the list's first rendered member carries (after RL-1).
pub fn list_extent(
    count: u32,
    declared_size: Option<NonZeroU32>,
    declared_consistent: bool,
    open_ended: bool,
    pending: bool,
) -> ListExtent {
    if open_ended {
        ListExtent::OpenEnded
    } else if let Some(n) = declared_size.filter(|_| declared_consistent) {
        ListExtent::Declared(n.get())
    } else if pending {
        ListExtent::Pending
    } else {
        ListExtent::Complete(count)
    }
}

/// The count a list entry says ("list with 5 items"), or `None` for a plain "list" (Q-2: an
/// unknown size is just "list", no extra wording).
pub const fn entry_count(extent: ListExtent) -> Option<u32> {
    extent.total()
}

/// One lookup of what the core knows about a set, implemented by the document mirror and by the
/// application actor's node store (ADR-0030 section 2.3). No IPC (ADR-0022 SM-6): an unknown
/// answer is no answer.
pub trait SetIndex {
    /// A handle to an item or a list in the implementor's store.
    type Node: Copy;
    /// The position answer of an item. O(log n + D) for the document index.
    fn item_pos(&self, item: Self::Node) -> Option<PosAnswer>;
    /// What the core knows about the size of a list. O(1) for the document index.
    fn extent(&self, list: Self::Node) -> ListExtent;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp(pos: u32, size: u32, src: PosSrc) -> SetPos {
        SetPos {
            pos,
            size: NonZeroU32::new(size),
            src,
        }
    }

    fn facts(pos: u32, size: u32) -> SetFacts {
        SetFacts {
            pos,
            size,
            pending: false,
            open_ended: false,
            declared_consistent: true,
            structure_patched: false,
        }
    }

    #[test]
    fn a_declared_position_wins_while_the_structure_is_unpatched() {
        let a = resolve_position(Some(sp(1003, 30000, PosSrc::Author)), Some(facts(3, 40)));
        assert_eq!(
            a,
            Some(PosAnswer {
                pos: Some(1003),
                extent: ListExtent::Declared(30000),
                src: PosSrc::Author
            })
        );
        assert_eq!(
            a.and_then(|a| a.words()),
            Some(PosWords::OfTotal {
                at: 1003,
                of: 30000
            })
        );
    }

    #[test]
    fn a_patched_structure_drops_the_declared_position_but_keeps_a_consistent_size() {
        let mut f = facts(2, 5);
        f.structure_patched = true;
        let a = resolve_position(Some(sp(9, 12, PosSrc::Engine)), Some(f)).unwrap();
        assert_eq!(a.pos, Some(2));
        assert_eq!(a.src, PosSrc::Computed);
        assert_eq!(a.extent, ListExtent::Declared(12));
    }

    #[test]
    fn inconsistent_declared_values_are_ignored_entirely() {
        let mut f = facts(2, 5);
        f.declared_consistent = false;
        let a = resolve_position(Some(sp(9, 12, PosSrc::Engine)), Some(f)).unwrap();
        assert_eq!(
            (a.pos, a.extent, a.src),
            (Some(2), ListExtent::Complete(5), PosSrc::Computed)
        );
    }

    #[test]
    fn nothing_declared_is_computed_and_complete() {
        let a = resolve_position(None, Some(facts(3, 30))).unwrap();
        assert_eq!(a.words(), Some(PosWords::OfTotal { at: 3, of: 30 }));
        assert_eq!(a.src, PosSrc::Computed);
        assert_eq!(resolve_position(None, None), None);
    }

    #[test]
    fn an_open_ended_list_says_no_computed_position_and_no_total() {
        let mut f = facts(3, 40);
        f.open_ended = true;
        let a = resolve_position(None, Some(f)).unwrap();
        assert_eq!(a.extent, ListExtent::OpenEnded);
        assert_eq!(a.words(), None, "a window index is not said (LP-2)");
        assert_eq!(a.field(), None);
        // A declared position of an open list is said as "item p".
        let b = resolve_position(Some(sp(1003, 0, PosSrc::Author)), Some(f)).unwrap();
        assert_eq!(b.words(), Some(PosWords::ItemOnly { at: 1003 }));
    }

    #[test]
    fn a_declared_position_with_no_size_never_borrows_the_window_count() {
        // aria-posinset=1003 on a 40-item window: "1003 of 40" would be a lie.
        let a = resolve_position(Some(sp(1003, 0, PosSrc::Author)), Some(facts(3, 40))).unwrap();
        assert_eq!(a.extent, ListExtent::OpenEnded);
        assert_eq!(a.words(), Some(PosWords::ItemOnly { at: 1003 }));
    }

    #[test]
    fn a_size_smaller_than_the_position_is_dropped_and_position_zero_is_not_declared() {
        let a = resolve_position(Some(sp(9, 5, PosSrc::Engine)), Some(facts(9, 20))).unwrap();
        assert_eq!(a.pos, Some(9));
        // The declared size 5 < 9 is dropped; the position is declared, so no computed total.
        assert_eq!(a.extent, ListExtent::OpenEnded);
        let z = resolve_position(Some(sp(0, 5, PosSrc::Engine)), Some(facts(2, 5))).unwrap();
        assert_eq!(z.pos, Some(2));
        assert_eq!(z.src, PosSrc::Computed);
    }

    #[test]
    fn a_pending_list_says_nothing_about_the_item() {
        let mut f = facts(2, 5);
        f.pending = true;
        let a = resolve_position(None, Some(f)).unwrap();
        assert_eq!(a.extent, ListExtent::Pending);
        assert_eq!(a.words(), None);
        assert_eq!(entry_count(a.extent), None);
    }

    #[test]
    fn a_declared_item_without_any_count_is_item_only() {
        let a = resolve_position(Some(sp(4, 0, PosSrc::Engine)), None).unwrap();
        assert_eq!(a.words(), Some(PosWords::ItemOnly { at: 4 }));
        let b = resolve_position(Some(sp(4, 9, PosSrc::Engine)), None).unwrap();
        assert_eq!(b.words(), Some(PosWords::OfTotal { at: 4, of: 9 }));
    }

    #[test]
    fn rl1_neighbours_must_agree() {
        let a = sp(2, 10, PosSrc::Author);
        assert!(declared_consistent(
            a,
            Some(sp(1, 10, PosSrc::Author)),
            Some(sp(3, 10, PosSrc::Author))
        ));
        assert!(
            !declared_consistent(a, Some(sp(2, 10, PosSrc::Author)), None),
            "duplicate"
        );
        assert!(
            !declared_consistent(a, None, Some(sp(1, 10, PosSrc::Author))),
            "decreasing"
        );
        assert!(
            !declared_consistent(a, Some(sp(1, 11, PosSrc::Author)), None),
            "size disagrees"
        );
        assert!(
            !declared_consistent(sp(11, 10, PosSrc::Author), None, None),
            "size below position"
        );
        assert!(declared_consistent(
            sp(2, 0, PosSrc::Author),
            Some(sp(1, 10, PosSrc::Author)),
            None
        ));
    }

    #[test]
    fn rl1_ends_of_the_list_catch_a_change_halfway() {
        let me = sp(2, 3, PosSrc::Engine);
        let first = Some(sp(1, 3, PosSrc::Engine));
        assert!(span_consistent(me, first, Some(sp(3, 3, PosSrc::Engine))));
        // The last member declares another size: the engine counted a wrapper apart.
        assert!(!span_consistent(me, first, Some(sp(4, 4, PosSrc::Engine))));
        assert!(
            !span_consistent(me, Some(sp(3, 3, PosSrc::Engine)), None),
            "first is after"
        );
        assert!(span_consistent(me, None, None));
    }

    #[test]
    fn list_extent_follows_the_rules() {
        let n = NonZeroU32::new(30000);
        assert_eq!(
            list_extent(40, n, true, false, false),
            ListExtent::Declared(30000)
        );
        assert_eq!(
            list_extent(40, n, false, false, false),
            ListExtent::Complete(40)
        );
        assert_eq!(
            list_extent(40, None, true, true, false),
            ListExtent::OpenEnded
        );
        assert_eq!(
            list_extent(40, None, true, false, true),
            ListExtent::Pending
        );
        assert_eq!(entry_count(ListExtent::Complete(40)), Some(40));
        assert_eq!(entry_count(ListExtent::OpenEnded), None);
    }

    #[test]
    fn the_field_is_a_position_field_with_catalog_words() {
        let f = resolve_position(None, Some(facts(3, 30)))
            .unwrap()
            .field()
            .unwrap();
        assert_eq!(f.kind, FieldKind::POSITION);
        assert_eq!(f.content.msg_key(), Some("info-position"));
        let g = resolve_position(Some(sp(7, 0, PosSrc::Author)), None)
            .unwrap()
            .field()
            .unwrap();
        assert_eq!(g.content.msg_key(), Some("position-no-total"));
    }
}
