// SPDX-License-Identifier: GPL-3.0-or-later
//! Pass-through key sets compiled against the effective keymap (ADR-0032 PK-1..PK-4).
//!
//! A plugin declares chord lists in its manifest. Which of them may actually be released to the
//! page is decided here, against the keymap in force, and recomputed with every keymap, preset or
//! profile change (a [`PassIndex`] is part of the compiled load). The result is a set of grab
//! chords to subtract from the browse grab set, exactly like the letters and Tab are
//! (`current_grabs`).
//!
//! The rules, in the order they are applied to each chord:
//!
//! * PK-2(a)/(b): a chord with the gorca modifier, or a bare modifier, is never passable;
//! * PK-2(c): Tab and Shift+Tab are never passable;
//! * PK-2(d)/(e)/(f): a chord bound in `[keymap.global]`, a chord of `browse.activate` (Enter,
//!   keypad Enter, Space) and a chord of any `hatch` command, wherever the user binds them;
//! * PK-4: outside a collection (a page-wide set, a container that is not a list, grid, tree,
//!   table, feed, log or toolbar) only chords with Ctrl or Alt, and F1..F24, are honoured;
//! * PK-3: a chord the browse grab set does not contain is a valid no-op.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gorca_config::ChordSpec;
use gorca_input_api::{
    Bound, Chord, ChordKey, CompiledKeymap, KeyResolver, KeysymTable, ModeKind, StaticResolver,
    TableKind,
};

use super::compile::{bound_keys, chord_key, entry_grabs, gate_of};
use super::table::CoreCmd;

/// Why a declared chord does not pass (spoken once in input help; counted in logs, never named).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PassDrop {
    /// Not a chord of the keymap syntax with a single press.
    Unparsable,
    /// PK-2(a): the gorca modifier.
    GorcaModifier,
    /// PK-2(c): Tab or Shift+Tab.
    Tab,
    /// The key name resolves to no key.
    UnknownKey,
    /// PK-2(d)/(e)/(f): global, activation or escape-hatch chord.
    Reserved,
    /// PK-4: an unmodified chord outside a collection.
    NeedsCollection,
}

/// The grab chords a pass set removes from the browse grab set.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PassGrabs {
    /// Plain chords (expanded over lock states on the wire).
    pub plain: Vec<Chord>,
    /// Exact chords (keypad).
    pub exact: Vec<Chord>,
}

impl PassGrabs {
    /// True when the set holds nothing (every chord dropped or not grabbed anyway).
    pub fn is_empty(&self) -> bool {
        self.plain.is_empty() && self.exact.is_empty()
    }

    /// Does the key `(keysym, modifiers)` belong to the set? Lock bits do not take part.
    pub fn matches(&self, keysym: u32, modifiers: gorca_input_api::Modifiers) -> bool {
        let m = modifiers.without_locks();
        self.plain
            .iter()
            .chain(&self.exact)
            .any(|c| c.keysym == keysym && c.modifiers.without_locks() == m)
    }
}

/// One set compiled: what to subtract and what was dropped.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PassCompiled {
    /// The grabs to remove.
    pub grabs: PassGrabs,
    /// The dropped chords, with the reason.
    pub dropped: Vec<(Arc<str>, PassDrop)>,
}

/// The key material pass sets are compiled against, built once per keymap load.
#[derive(Clone)]
pub struct PassIndex {
    resolver: Arc<dyn KeyResolver>,
    /// The browse grabs of each non-gorca browse binding.
    grabs: HashMap<ChordKey, PassGrabs>,
    /// Chords no add-on can release (PK-2(d)-(f)).
    reserved: HashSet<ChordKey>,
    /// The expanded grabs of every reserved binding, lock bits stripped. Grabs are matched and
    /// subtracted at the `(keysym, modifiers)` level, so a declared chord whose own expansion
    /// shares a grab with a reserved binding (a shifted or level-2 keysym, a keypad alias, another
    /// layout's keysym) is refused whatever its key name says.
    reserved_grabs: HashSet<Chord>,
}

impl std::fmt::Debug for PassIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PassIndex")
            .field("bindings", &self.grabs.len())
            .field("reserved", &self.reserved.len())
            .finish_non_exhaustive()
    }
}

impl Default for PassIndex {
    fn default() -> Self {
        Self {
            resolver: Arc::new(StaticResolver),
            grabs: HashMap::new(),
            reserved: HashSet::new(),
            reserved_grabs: HashSet::new(),
        }
    }
}

/// `f1`..`f24`.
fn is_function_key(key: &str) -> bool {
    key.strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
        && key.bytes().skip(1).all(|b| b.is_ascii_digit())
}

impl PassIndex {
    /// Index `km`: the grabs of every browse binding, and the chords that are never passable.
    pub fn build(km: &CompiledKeymap, table: &KeysymTable, resolver: Arc<dyn KeyResolver>) -> Self {
        let esc = CoreCmd::BrowseEscape.id();
        let keep = |b: &Bound| b.cmd != esc && gate_of(b).is_none();
        let active = km.active_chords(ModeKind::Browse);
        let bound = bound_keys(&active, &keep);
        let mut grabs: HashMap<ChordKey, PassGrabs> = HashMap::new();
        for (ck, _, b) in &active {
            if ck.mods.contains(gorca_input_api::Modifiers::GORCA) || !keep(b) {
                continue;
            }
            let e = entry_grabs(*ck, ModeKind::Browse, table, &bound);
            let g = grabs.entry(*ck).or_default();
            g.plain.extend(e.plain);
            g.exact.extend(e.exact);
        }
        for g in grabs.values_mut() {
            g.plain.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
            g.plain.dedup();
            g.exact.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
            g.exact.dedup();
        }
        let mut reserved: HashSet<ChordKey> = km
            .table_bindings(TableKind::Global)
            .into_iter()
            .map(|(k, _, _)| k)
            .collect();
        for mode in [ModeKind::Focus, ModeKind::Browse, ModeKind::Review] {
            for (ck, _, b) in km.active_chords(mode) {
                let Some(cmd) = CoreCmd::from_id(b.cmd) else {
                    continue;
                };
                if cmd.spec().hatch
                    || matches!(
                        cmd,
                        CoreCmd::BrowseActivate | CoreCmd::BrowseTabNext | CoreCmd::BrowseTabPrev
                    )
                {
                    reserved.insert(ck);
                }
            }
        }
        let reserved_grabs: HashSet<Chord> = reserved
            .iter()
            .filter(|ck| !ck.mods.contains(gorca_input_api::Modifiers::GORCA))
            .flat_map(|ck| {
                let e = entry_grabs(*ck, ModeKind::Browse, table, &bound);
                e.plain.into_iter().chain(e.exact)
            })
            .map(|c| Chord {
                keysym: c.keysym,
                modifiers: c.modifiers.without_locks(),
            })
            .collect();
        Self {
            resolver,
            grabs,
            reserved,
            reserved_grabs,
        }
    }

    /// Compile one declared chord list. `collection`: the container is a collection that is not
    /// the document root (PK-4).
    pub fn compile(&self, chords: &[Arc<str>], collection: bool) -> PassCompiled {
        let mut out = PassCompiled::default();
        for text in chords {
            match self.one(text, collection) {
                Ok(Some(g)) => {
                    out.grabs.plain.extend(g.plain.iter().copied());
                    out.grabs.exact.extend(g.exact.iter().copied());
                }
                Ok(None) => {}
                Err(why) => out.dropped.push((Arc::clone(text), why)),
            }
        }
        out.grabs
            .plain
            .sort_by_key(|c| (c.keysym, c.modifiers.bits()));
        out.grabs.plain.dedup();
        out.grabs
            .exact
            .sort_by_key(|c| (c.keysym, c.modifiers.bits()));
        out.grabs.exact.dedup();
        out
    }

    /// `Ok(None)`: valid, but the browse grab set does not hold it (PK-3).
    fn one(&self, text: &str, collection: bool) -> Result<Option<&PassGrabs>, PassDrop> {
        let spec = ChordSpec::parse(text).map_err(|_| PassDrop::Unparsable)?;
        // The always-dropped rules are `ChordSpec::never_passed`, which the trust review shows.
        if spec.never_passed() {
            return Err(if spec.gorca {
                PassDrop::GorcaModifier
            } else if spec.presses != 1 {
                PassDrop::Unparsable
            } else {
                PassDrop::Tab
            });
        }
        let ck = chord_key(&spec, &*self.resolver).ok_or(PassDrop::UnknownKey)?;
        if self.reserved.contains(&ck) {
            return Err(PassDrop::Reserved);
        }
        let honoured = collection || spec.mods.ctrl || spec.mods.alt || is_function_key(&spec.key);
        if !honoured {
            return Err(PassDrop::NeedsCollection);
        }
        let g = self.grabs.get(&ck);
        if let Some(g) = g
            && g.plain.iter().chain(&g.exact).any(|c| {
                self.reserved_grabs.contains(&Chord {
                    keysym: c.keysym,
                    modifiers: c.modifiers.without_locks(),
                })
            })
        {
            return Err(PassDrop::Reserved);
        }
        Ok(g)
    }
}

#[cfg(test)]
mod tests;
