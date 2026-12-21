// SPDX-License-Identifier: GPL-3.0-or-later
//! App-local `(TreeId, NodeId)` to `LocalId` interning (ADR-0014 section 5.2, N-3).
//!
//! `LocalId(0)` is reserved for the connector-owned synthetic application root and never appears
//! in the table; tree node serials start at 1 and are never reused within an application scope.
//! A removed pair is evicted: seeing the same `(TreeId, NodeId)` again after its node was
//! removed is a new object and receives a new `LocalId` (no key is ever revived, I-1).
//!
//! The mapping is a hash table keyed by the pair, never a packed shift of the two ids (64-bit
//! ids would collide).

use std::collections::HashMap;
use std::fmt;

use gorca_model::LocalId;

use crate::contract::{NodeId, TreeId};
use crate::state::UpdateError;

/// The synthetic application root's reserved local id.
pub const APP_ROOT_LOCAL: LocalId = LocalId(0);

/// App-local intern table of live `(TreeId, NodeId)` pairs.
#[derive(Clone, Default)]
pub struct Interner {
    next: u64,
    active: HashMap<(TreeId, NodeId), LocalId>,
}

impl fmt::Debug for Interner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interner")
            .field("live", &self.active.len())
            .field("next_serial", &self.next)
            .finish()
    }
}

impl Interner {
    /// A fresh app-scope interner; tree node serials start at 1.
    pub fn new() -> Interner {
        Interner {
            next: 1,
            active: HashMap::new(),
        }
    }

    /// The next serial that will be assigned (always at least 1).
    pub fn next_serial(&self) -> u64 {
        self.next.max(1)
    }

    /// Number of live interned pairs.
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// True when no pair is live.
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// The live `LocalId` of a pair, if its node is alive.
    pub fn lookup(&self, tree: TreeId, node: NodeId) -> Option<LocalId> {
        self.active.get(&(tree, node)).copied()
    }

    /// Intern a pair: an existing pair keeps its `LocalId`; a fresh pair gets the next serial.
    pub fn intern(&mut self, tree: TreeId, node: NodeId) -> Result<LocalId, UpdateError> {
        if let Some(local) = self.lookup(tree, node) {
            return Ok(local);
        }
        let serial = self.next.max(1);
        let next = serial
            .checked_add(1)
            .ok_or(UpdateError::IdentitySpaceExhausted)?;
        let local = LocalId(serial);
        self.next = next;
        self.active.insert((tree, node), local);
        Ok(local)
    }

    /// Tombstone a removed pair; returns its `LocalId` when it was live. A later intern of the
    /// same pair gets a fresh serial.
    pub fn remove(&mut self, tree: TreeId, node: NodeId) -> Option<LocalId> {
        self.active.remove(&(tree, node))
    }

    /// Tombstone every live pair of a tree, returning their `LocalId`s sorted ascending.
    pub fn remove_tree(&mut self, tree: TreeId) -> Vec<LocalId> {
        let mut removed: Vec<((TreeId, NodeId), LocalId)> = self
            .active
            .iter()
            .filter(|((t, _), _)| *t == tree)
            .map(|(k, v)| (*k, *v))
            .collect();
        removed.sort_by_key(|(_, l)| *l);
        let mut out = Vec::with_capacity(removed.len());
        for (k, l) in removed {
            self.active.remove(&k);
            out.push(l);
        }
        out
    }

    /// Apply a committed plan's pair mutations (crate-internal).
    pub(crate) fn commit_plan(
        &mut self,
        remove: &[(TreeId, NodeId)],
        add: &[(TreeId, NodeId, LocalId)],
        next_serial: u64,
    ) {
        for pair in remove {
            self.active.remove(pair);
        }
        for &(tree, node, local) in add {
            self.active.insert((tree, node), local);
        }
        self.next = next_serial.max(self.next).max(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serials_start_at_one_and_never_reuse_after_remove() {
        let mut i = Interner::new();
        assert_eq!(i.intern(TreeId(1), NodeId(7)), Ok(LocalId(1)));
        assert_eq!(i.intern(TreeId(1), NodeId(8)), Ok(LocalId(2)));
        assert_eq!(i.intern(TreeId(1), NodeId(7)), Ok(LocalId(1)));
        assert_eq!(i.remove(TreeId(1), NodeId(7)), Some(LocalId(1)));
        assert_eq!(i.lookup(TreeId(1), NodeId(7)), None);
        // Same pair after removal: a new object, a new serial (never revived).
        assert_eq!(i.intern(TreeId(1), NodeId(7)), Ok(LocalId(3)));
        // Root LocalId(0) is never assigned.
        assert_ne!(i.lookup(TreeId(1), NodeId(7)), Some(APP_ROOT_LOCAL));
    }

    #[test]
    fn pair_ids_are_not_packed_into_bits() {
        let mut i = Interner::new();
        let a = i.intern(TreeId(1), NodeId(2)).expect("a");
        let b = i.intern(TreeId(2), NodeId(1)).expect("b");
        assert_ne!(a, b);
        let c = i.intern(TreeId(1 << 40), NodeId(5)).expect("c");
        let d = i.intern(TreeId(5), NodeId(1 << 40)).expect("d");
        assert_ne!(c, d);
    }
}
