// SPDX-License-Identifier: GPL-3.0-or-later
//! Input policy rows of the plugin port (ADR-0032 sections 2.2 and 3): what a plugin declared
//! with `[[input]]`, and the pure function that turns the declarations of one node into the
//! [`NodePolicy`] the document actor publishes.
//!
//! Rows are evaluated natively by the writer (no guest code, PM-2): a row `on = { watch = N }`
//! applies to the nodes the plugin's `[[watch]]` selector `N` matches, a row `on = "page"` to the
//! root of the document. The declaration belongs to the plugin's source and disappears with it.

use std::sync::Arc;

use gorca_model::{ItemFocus, NodePolicy, PassSet};

/// Where a row applies.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InputOn {
    /// Nodes matched by the plugin's `[[watch]]` selector with this id.
    Watch(u16),
    /// The root of every document of the plugin's scope.
    Page,
}

/// One validated `[[input]]` row of a plugin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputDecl {
    /// Where it applies.
    pub on: InputOn,
    /// The item-focus rule ([`ItemFocus::Inherit`]: none).
    pub items: ItemFocus,
    /// The pass set attached, if any.
    pub pass: Option<Arc<PassSet>>,
}

/// One declaration with the facts precedence needs.
#[derive(Copy, Clone, Debug)]
pub struct Candidate<'a> {
    /// The owner's plugin id (orders ties: "then plugin id order").
    pub owner: &'a str,
    /// First-party before third-party (IF-4, PK-8).
    pub first_party: bool,
    /// The declaration.
    pub decl: &'a InputDecl,
}

/// The policy of a node from every declaration that applies to it (IF-4, PK-8).
///
/// Items: first-party rules beat third-party ones; within a tier `Core` beats `Browse` (the
/// conservative answer when two add-ons disagree); then plugin id order. Pass set: the first
/// declaration with a set in the order first-party, then plugin id. `None` when the declarations
/// say nothing, so the writer never publishes an empty policy.
pub fn resolve<'a>(declared: impl Iterator<Item = Candidate<'a>>) -> Option<NodePolicy> {
    let mut items: Option<(Rank<'_>, ItemFocus)> = None;
    let mut pass: Option<((bool, &str), &Arc<PassSet>)> = None;
    for c in declared {
        let tier = !c.first_party;
        match c.decl.items {
            ItemFocus::Inherit => {}
            it @ (ItemFocus::Browse | ItemFocus::Core) => {
                let rank = Rank {
                    tier,
                    browse: it == ItemFocus::Browse,
                    owner: c.owner,
                };
                if items.as_ref().is_none_or(|(r, _)| rank < *r) {
                    items = Some((rank, it));
                }
            }
        }
        if let Some(set) = &c.decl.pass {
            let key = (tier, c.owner);
            if pass.as_ref().is_none_or(|(k, _)| key < *k) {
                pass = Some((key, set));
            }
        }
    }
    let p = NodePolicy {
        items: items.map_or(ItemFocus::Inherit, |(_, i)| i),
        pass: pass.map(|(_, s)| Arc::clone(s)),
    };
    (!p.is_empty()).then_some(p)
}

/// Orders item rules: tier, then `Core` before `Browse`, then plugin id.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Rank<'a> {
    tier: bool,
    browse: bool,
    owner: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(owner: &str, id: u8) -> Arc<PassSet> {
        Arc::new(PassSet {
            owner: Arc::from(owner),
            id,
            chords: Arc::from(vec![Arc::from("up")]),
        })
    }

    fn decl(items: ItemFocus, pass: Option<Arc<PassSet>>) -> InputDecl {
        InputDecl {
            on: InputOn::Page,
            items,
            pass,
        }
    }

    fn cand<'a>(owner: &'a str, first_party: bool, decl: &'a InputDecl) -> Candidate<'a> {
        Candidate {
            owner,
            first_party,
            decl,
        }
    }

    #[test]
    fn nothing_declared_publishes_nothing() {
        assert_eq!(resolve(std::iter::empty()), None);
        let d = decl(ItemFocus::Inherit, None);
        assert_eq!(resolve([cand("a.b", false, &d)].into_iter()), None);
    }

    #[test]
    fn if_4_first_party_then_core_beats_browse_then_plugin_id() {
        let browse = decl(ItemFocus::Browse, None);
        let core = decl(ItemFocus::Core, None);
        // Within a tier Core beats Browse, whatever the order.
        let r = resolve([cand("a.a", false, &browse), cand("b.b", false, &core)].into_iter());
        assert_eq!(r.map(|p| p.items), Some(ItemFocus::Core));
        let r = resolve([cand("b.b", false, &core), cand("a.a", false, &browse)].into_iter());
        assert_eq!(r.map(|p| p.items), Some(ItemFocus::Core));
        // First-party beats third-party even against Core.
        let r = resolve([cand("z.z", false, &core), cand("gorca.x", true, &browse)].into_iter());
        assert_eq!(r.map(|p| p.items), Some(ItemFocus::Browse));
        // Equal rules: the result is the same value (plugin id order only breaks the tie).
        let r = resolve([cand("b.b", false, &browse), cand("a.a", false, &browse)].into_iter());
        assert_eq!(r.map(|p| p.items), Some(ItemFocus::Browse));
    }

    #[test]
    fn pk_8_the_pass_set_of_the_first_party_then_the_lowest_plugin_id_wins() {
        let sa = decl(ItemFocus::Inherit, Some(set("A", 1)));
        let sb = decl(ItemFocus::Inherit, Some(set("B", 2)));
        let sf = decl(ItemFocus::Inherit, Some(set("F", 3)));
        let r = resolve([cand("b.b", false, &sb), cand("a.a", false, &sa)].into_iter());
        assert_eq!(r.and_then(|p| p.pass).map(|s| s.id), Some(1));
        let r = resolve([cand("a.a", false, &sa), cand("gorca.f", true, &sf)].into_iter());
        assert_eq!(r.and_then(|p| p.pass).map(|s| s.id), Some(3));
        // Sets never merge: one set, not a union.
        let r = resolve([cand("a.a", false, &sa), cand("b.b", false, &sb)].into_iter());
        assert_eq!(r.and_then(|p| p.pass).map(|s| s.chords.len()), Some(1));
    }

    #[test]
    fn items_and_pass_resolve_independently() {
        let a = decl(ItemFocus::Browse, None);
        let b = decl(ItemFocus::Inherit, Some(set("B", 2)));
        let r = resolve([cand("a.a", false, &a), cand("b.b", false, &b)].into_iter());
        let r = r.expect("policy");
        assert_eq!(r.items, ItemFocus::Browse);
        assert_eq!(r.pass.map(|s| s.id), Some(2));
    }
}
