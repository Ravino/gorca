// SPDX-License-Identifier: GPL-3.0-or-later
//! The compiled keymap and the types the input lane looks chords up with (ADR-0005 4.1, 5.2).
//!
//! `gorca-core` compiles a `ResolvedKeymap` (chord and command names) into this immutable,
//! O(1)-lookup form and publishes it with `ArcSwap`; the input lane only ever loads it.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use arc_swap::ArcSwap;

use crate::braille::BrailleKey;
use crate::event::{CmdId, Modifiers};
use crate::grab::GrabSet;

/// Fieldless mirror of the Reader's `Mode`: what the keymap is keyed by.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ModeKind {
    #[default]
    Focus,
    Browse,
    Review,
    PassThrough,
    InputHelp,
    /// In-reader list (ADR-0034).
    Chooser,
    /// Single-line text prompt (ADR-0034).
    Prompt,
    /// Map surface navigation (ADR-0002 §8, ADR-0039 §5.3).
    Map,
}

/// Lookup context published with every grab set (ADR-0005 5.2).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct InputContext {
    pub mode: ModeKind,
    /// The base mode to return to; equals `mode` unless it is a modal mode (`PassThrough`,
    /// `InputHelp`, `Chooser`, `Prompt`).
    pub resume: ModeKind,
    /// The open chooser or prompt id while `mode` is `Chooser` or `Prompt`; 0 otherwise. The
    /// lane carries it into `Abort` so a late abort is dropped after the mode changed.
    pub id: u64,
}

impl InputContext {
    pub const fn of(mode: ModeKind) -> Self {
        Self {
            mode,
            resume: mode,
            id: 0,
        }
    }

    pub const fn modal(mode: ModeKind, resume: ModeKind, id: u64) -> Self {
        Self { mode, resume, id }
    }
}

/// A physical key (K-8). `Sym` is the fallback when no keymap is available. `Brl` is a braille
/// display key (ADR-0009 §10.2), only looked up by [`CompiledKeymap::lookup_braille`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum KeyRef {
    Code(u16),
    Sym(u32),
    Brl(BrailleKey),
}

/// Chord identity used for lookup. Lock bits never take part (K-6).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ChordKey {
    /// Includes the virtual `GORCA` bit, excludes the locks.
    pub mods: Modifiers,
    pub key: KeyRef,
}

bitflags::bitflags! {
    /// Modal modes in which a bound command still runs unchanged (ADR-0034 §2.2): replacing the
    /// single `input_help_bypass` flag.
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
    pub struct Bypass: u8 {
        const INPUT_HELP = 1 << 0;
        const CHOOSER    = 1 << 1;
        const PROMPT     = 1 << 2;
    }
}

impl Bypass {
    /// Learn mode, chooser and prompt: `speech.stop`.
    pub const ALL_MODES: Bypass = Bypass::INPUT_HELP
        .union(Bypass::CHOOSER)
        .union(Bypass::PROMPT);

    /// The modes this bypass applies to, empty for an ordinary command.
    pub const fn for_mode(mode: ModeKind) -> Bypass {
        match mode {
            ModeKind::InputHelp => Bypass::INPUT_HELP,
            ModeKind::Chooser => Bypass::CHOOSER,
            ModeKind::Prompt => Bypass::PROMPT,
            ModeKind::Focus
            | ModeKind::Browse
            | ModeKind::Review
            | ModeKind::PassThrough
            | ModeKind::Map => Bypass::empty(),
        }
    }
}

/// What a keymap entry does.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Bound {
    pub cmd: CmdId,
    /// Implemented: executes and is grabbed. Planned commands are bound but inert (KC-10).
    pub active: bool,
    /// Autorepeat runs the command again (voice settings).
    pub repeatable: bool,
    /// Highest press count the command distinguishes (1 to 3).
    pub max_press: u8,
    /// Modal modes in which the command runs even though the mode's own table does not bind it.
    pub bypass: Bypass,
    /// K-3: pressing the chord cancels stale speech.
    pub interrupts: bool,
}

/// Where a table applies (ADR-0005 5.2). App contexts arrive with extensions (M5).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TableKind {
    Global,
    Focus,
    Browse,
    Review,
    Chooser,
    Prompt,
    Map,
}

impl TableKind {
    const fn index(self) -> usize {
        match self {
            TableKind::Global => 0,
            TableKind::Focus => 1,
            TableKind::Browse => 2,
            TableKind::Review => 3,
            TableKind::Chooser => 4,
            TableKind::Prompt => 5,
            TableKind::Map => 6,
        }
    }
}

type Table = HashMap<(ChordKey, u8), Option<Bound>>;

/// Immutable chord tables. A `None` entry is a tombstone (KC-3): it blocks fall-through.
#[derive(Clone, Debug, Default)]
pub struct CompiledKeymap {
    tables: [Table; 7],
    /// Braille general layers split as in ADR-0009 §10.3: user file and shipped presets.
    braille_user: [Table; 7],
    braille_preset: [Table; 7],
    /// Per-display-driver braille tables (`brl:<driver>`), keyed by lower-case driver code.
    driver_tables: BTreeMap<Box<str>, [Table; 7]>,
    /// Keysyms of the gorca modifiers in effect (CapsLock may have been dropped).
    pub modifiers: Vec<u32>,
    /// Commands the lane itself triggers.
    pub stop: Option<CmdId>,
    pub pause: Option<CmdId>,
    pub learn_toggle: Option<CmdId>,
}

impl CompiledKeymap {
    pub fn new(modifiers: Vec<u32>) -> Self {
        Self {
            modifiers,
            ..Self::default()
        }
    }

    pub fn insert(&mut self, table: TableKind, key: ChordKey, presses: u8, b: Option<Bound>) {
        self.tables[table.index()].insert((key, presses), b);
    }

    /// Insert one user-layer braille general binding (ADR-0009 §10.3).
    pub fn insert_braille_user(
        &mut self,
        table: TableKind,
        key: ChordKey,
        presses: u8,
        b: Option<Bound>,
    ) {
        self.braille_user[table.index()].insert((key, presses), b);
    }

    /// Insert one preset-layer braille general binding (keyboard preset plus braille preset).
    pub fn insert_braille_preset(
        &mut self,
        table: TableKind,
        key: ChordKey,
        presses: u8,
        b: Option<Bound>,
    ) {
        self.braille_preset[table.index()].insert((key, presses), b);
    }

    /// Insert one binding into a per-driver braille layer (`brl:<driver>`).
    pub fn insert_driver(
        &mut self,
        driver: &str,
        table: TableKind,
        key: ChordKey,
        presses: u8,
        b: Option<Bound>,
    ) {
        self.driver_tables.entry(Box::from(driver)).or_default()[table.index()]
            .insert((key, presses), b);
    }

    /// Driver codes with a braille table layer.
    pub fn driver_codes(&self) -> impl Iterator<Item = &str> {
        self.driver_tables.keys().map(AsRef::as_ref)
    }

    /// Probe one table group with ADR-0009 §10.3 semantics: context then global (modal modes:
    /// own context only). Any entry, tombstone included, decides for the group.
    #[allow(clippy::option_option)] // outer "found", inner tombstone
    fn probe_group(
        tables: &[Table; 7],
        mode: ModeKind,
        key: ChordKey,
        presses: u8,
    ) -> Option<Option<Bound>> {
        if let Some(t) = modal_table(mode) {
            return tables[t.index()].get(&(key, presses)).copied();
        }
        let specific = specific_table(mode);
        if let Some(found) = tables[specific.index()].get(&(key, presses)) {
            return Some(*found);
        }
        tables[TableKind::Global.index()]
            .get(&(key, presses))
            .copied()
    }

    /// Braille lookup with driver layering (ADR-0009 §10.3): driver D context, driver D global,
    /// user general context, user general global, preset general context, preset general global.
    /// A tombstone ends the search.
    #[allow(clippy::option_option)] // outer "found", inner tombstone
    pub fn probe_braille(
        &self,
        mode: ModeKind,
        key: ChordKey,
        presses: u8,
        driver: Option<&str>,
    ) -> Option<Option<Bound>> {
        let driver_tables = driver.and_then(|d| self.driver_tables.get(d));
        for tables in [
            driver_tables,
            Some(&self.braille_user),
            Some(&self.braille_preset),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(found) = Self::probe_group(tables, mode, key, presses) {
                return Some(found);
            }
        }
        None
    }

    /// [`Self::probe_braille`] flattened: `None` when unbound or tombstoned.
    pub fn lookup_braille(
        &self,
        mode: ModeKind,
        key: ChordKey,
        presses: u8,
        driver: Option<&str>,
    ) -> Option<Bound> {
        self.probe_braille(mode, key, presses, driver).flatten()
    }

    /// Global bypass binding for braille chords in modal modes (ADR-0009 §10.2).
    pub fn lookup_braille_bypass(
        &self,
        mode: ModeKind,
        key: ChordKey,
        presses: u8,
        driver: Option<&str>,
    ) -> Option<Bound> {
        let wanted = Bypass::for_mode(mode);
        if wanted.is_empty() {
            return None;
        }
        let driver_tables = driver.and_then(|d| self.driver_tables.get(d));
        for tables in [
            driver_tables,
            Some(&self.braille_user),
            Some(&self.braille_preset),
        ]
        .into_iter()
        .flatten()
        {
            match tables[TableKind::Global.index()].get(&(key, presses)) {
                Some(Some(b)) if b.bypass.contains(wanted) => return Some(*b),
                Some(_) => return None,
                None => {}
            }
        }
        None
    }

    /// Every active braille general binding of `mode` (user layer over preset), for command-list
    /// display (ADR-0009 §10.4). Chords with the `BRAILLE` bit never enter grab sets.
    pub fn active_braille_chords(&self, mode: ModeKind) -> Vec<(ChordKey, u8, Bound)> {
        let specific = specific_table(mode);
        let kinds: &[TableKind] = if modal_table(mode).is_some() {
            &[specific]
        } else {
            &[specific, TableKind::Global]
        };
        let mut out = Vec::new();
        for &kind in kinds {
            // Merge user over preset for this table; a tombstone in either layer decides.
            let mut keys = std::collections::HashSet::<(ChordKey, u8)>::new();
            for ((k, p), b) in self.braille_user[kind.index()]
                .iter()
                .chain(self.braille_preset[kind.index()].iter())
            {
                if k.mods.contains(Modifiers::BRAILLE)
                    && keys.insert((*k, *p))
                    && let Some(b) = b
                    && b.active
                {
                    out.push((*k, *p, *b));
                }
            }
        }
        out
    }

    #[allow(clippy::option_option)] // the outer Option is "found", the inner one a tombstone
    fn find(&self, order: [TableKind; 2], key: ChordKey, presses: u8) -> Option<Option<Bound>> {
        order
            .iter()
            .find_map(|t| self.tables[t.index()].get(&(key, presses)).copied())
    }

    /// `(mode, *)` then `(global, *)`; the first hit wins, a tombstone ends the search. `Chooser`
    /// and `Prompt` consult only their own table: the global table is not used in those modes
    /// except through [`Self::lookup_bypass`] (ADR-0034 §2.2).
    pub fn lookup(&self, mode: ModeKind, key: ChordKey, presses: u8) -> Option<Bound> {
        self.probe(mode, key, presses).flatten()
    }

    /// [`Self::lookup`] without flattening: `None` is "no entry at all", `Some(None)` a tombstone
    /// (KC-3), which blocks fall-through (and, in a modal mode, entry and bypass).
    #[allow(clippy::option_option)] // outer "found", inner tombstone
    pub fn probe(&self, mode: ModeKind, key: ChordKey, presses: u8) -> Option<Option<Bound>> {
        if let Some(table) = modal_table(mode) {
            return self.tables[table.index()].get(&(key, presses)).copied();
        }
        let specific = specific_table(mode);
        self.find([specific, TableKind::Global], key, presses)
    }

    /// A global binding that bypasses the open modal mode (`speech.stop` in all modal modes,
    /// `info.where_am_i` in `Chooser`), ADR-0034 §2.2.
    pub fn lookup_bypass(&self, mode: ModeKind, key: ChordKey, presses: u8) -> Option<Bound> {
        let wanted = Bypass::for_mode(mode);
        if wanted.is_empty() {
            return None;
        }
        self.tables[TableKind::Global.index()]
            .get(&(key, presses))
            .copied()
            .flatten()
            .filter(|b| b.bypass.contains(wanted))
    }

    /// Every chord bound in `mode`, for building grab sets: implemented bindings only (K-1).
    pub fn active_chords(&self, mode: ModeKind) -> Vec<(ChordKey, u8, Bound)> {
        let specific = specific_table(mode);
        let mut out = Vec::new();
        // Modal modes grab the whole keyboard; their own table is the only lookup source.
        let tables: &[TableKind] = if modal_table(mode).is_some() {
            &[specific]
        } else {
            &[specific, TableKind::Global]
        };
        for &kind in tables {
            for ((k, p), b) in &self.tables[kind.index()] {
                // K-12: braille chords never produce Mutter grabs or keysym matching.
                if k.mods.contains(Modifiers::BRAILLE) || matches!(k.key, KeyRef::Brl(_)) {
                    continue;
                }
                // A more specific table's entry (even a tombstone) hides the global one.
                if kind == TableKind::Global
                    && self.tables[specific.index()].contains_key(&(*k, *p))
                {
                    continue;
                }
                if let Some(b) = b
                    && b.active
                {
                    out.push((*k, *p, *b));
                }
            }
        }
        out
    }

    /// Every entry of one table (`None`: a tombstone), with no fall-through to another table and
    /// whether or not the command is implemented. For rules that ask "is this chord bound at all".
    pub fn table_bindings(&self, table: TableKind) -> Vec<(ChordKey, u8, Option<Bound>)> {
        self.tables[table.index()]
            .iter()
            .map(|((k, p), b)| (*k, *p, *b))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.tables.iter().map(HashMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub(crate) const fn modal_table(mode: ModeKind) -> Option<TableKind> {
    match mode {
        ModeKind::Chooser => Some(TableKind::Chooser),
        ModeKind::Prompt => Some(TableKind::Prompt),
        ModeKind::Focus
        | ModeKind::Browse
        | ModeKind::Review
        | ModeKind::PassThrough
        | ModeKind::InputHelp
        | ModeKind::Map => None,
    }
}

const fn specific_table(mode: ModeKind) -> TableKind {
    match mode {
        ModeKind::Browse => TableKind::Browse,
        ModeKind::Review => TableKind::Review,
        ModeKind::Chooser => TableKind::Chooser,
        ModeKind::Prompt => TableKind::Prompt,
        ModeKind::Map => TableKind::Map,
        ModeKind::Focus | ModeKind::PassThrough | ModeKind::InputHelp => TableKind::Focus,
    }
}

/// The grab sets as the key source sees them, published for the input lane.
#[derive(Clone, Debug, Default)]
pub struct GrabView {
    pub committed_gen: u32,
    pub committed: Arc<GrabSet>,
    pub wanted_gen: Option<u32>,
    pub wanted: Option<Arc<GrabSet>>,
}

/// Settings the lane reads on every key (wait-free), swapped by the config task.
#[derive(Clone, Debug)]
pub struct LaneSettings {
    pub multi_press_ms: u32,
    /// Half-width of the uncertainty band around `repeat_delay` (ADR-0005 4.3).
    pub double_tap_guard_ms: u32,
    /// GNOME's keyboard repeat delay, which Mutter's first-click rule compares with.
    pub repeat_delay_ms: u32,
    pub interrupt_on_keys: bool,
    pub stop_speech_on_control: bool,
    pub pause_speech_on_shift: bool,
}

impl Default for LaneSettings {
    fn default() -> Self {
        Self {
            multi_press_ms: 500,
            double_tap_guard_ms: 15,
            repeat_delay_ms: 500,
            interrupt_on_keys: true,
            stop_speech_on_control: true,
            pause_speech_on_shift: true,
        }
    }
}

/// Everything the lane reads from other tasks. All cells are single-writer, wait-free to load.
#[derive(Debug, Default)]
pub struct LaneLinks {
    pub keymap: ArcSwap<CompiledKeymap>,
    pub settings: ArcSwap<LaneSettings>,
    pub view: ArcSwap<GrabView>,
    /// Key intents the Reader has handled: the lane's evidence that the Reader is alive while
    /// learn mode holds the keyboard (LM-3).
    pub reader_ack: std::sync::atomic::AtomicU64,
    /// Woken when `view` is republished: the input pump arms the modal stall/idle deadline from
    /// the committed mode, so a new modal mode must arm it without waiting for another key.
    pub view_notify: gorca_rt::Notify,
    /// Bumped by the key source whenever its connection to the keyboard manager starts or ends:
    /// Mutter's key state is unknown across that boundary, so the lane forgets its own (F3).
    pub session: std::sync::atomic::AtomicU64,
}

impl LaneLinks {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ck(code: u16) -> ChordKey {
        ChordKey {
            mods: Modifiers::GORCA,
            key: KeyRef::Code(code),
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    fn b(n: u32) -> Option<Bound> {
        Some(Bound {
            cmd: CmdId(n),
            active: true,
            repeatable: false,
            max_press: 1,
            bypass: Bypass::empty(),
            interrupts: true,
        })
    }

    #[test]
    fn specific_table_wins_and_tombstones_block_fall_through() {
        let mut k = CompiledKeymap::default();
        k.insert(TableKind::Global, ck(1), 1, b(1));
        k.insert(TableKind::Global, ck(2), 1, b(2));
        k.insert(TableKind::Browse, ck(1), 1, b(10));
        k.insert(TableKind::Browse, ck(2), 1, None);
        assert_eq!(
            k.lookup(ModeKind::Focus, ck(1), 1).map(|b| b.cmd),
            Some(CmdId(1))
        );
        assert_eq!(
            k.lookup(ModeKind::Browse, ck(1), 1).map(|b| b.cmd),
            Some(CmdId(10))
        );
        assert_eq!(k.lookup(ModeKind::Browse, ck(2), 1), None);
        assert_eq!(
            k.lookup(ModeKind::Review, ck(2), 1).map(|b| b.cmd),
            Some(CmdId(2))
        );
        assert_eq!(
            k.lookup(ModeKind::Focus, ck(1), 2),
            None,
            "press count is part of the key"
        );
    }

    #[test]
    fn modal_tables_ignore_global_except_bypass_and_tombstones_block_entry() {
        let mut k = CompiledKeymap::default();
        k.insert(TableKind::Global, ck(1), 1, b(1));
        k.insert(
            TableKind::Global,
            ck(2),
            1,
            Some(Bound {
                bypass: Bypass::CHOOSER,
                ..b(2).unwrap()
            }),
        );
        k.insert(TableKind::Chooser, ck(3), 1, b(30));
        k.insert(TableKind::Chooser, ck(4), 1, None);
        k.insert(TableKind::Prompt, ck(5), 1, b(50));
        // Global is not consulted by lookup in the modal modes.
        assert!(k.lookup(ModeKind::Chooser, ck(1), 1).is_none());
        assert!(k.lookup(ModeKind::Prompt, ck(1), 1).is_none());
        assert_eq!(
            k.lookup(ModeKind::Chooser, ck(3), 1).map(|b| b.cmd),
            Some(CmdId(30))
        );
        assert_eq!(
            k.lookup(ModeKind::Prompt, ck(5), 1).map(|b| b.cmd),
            Some(CmdId(50))
        );
        assert_eq!(k.probe(ModeKind::Chooser, ck(4), 1), Some(None));
        // Bypass is the only global path into a modal mode.
        assert_eq!(
            k.lookup_bypass(ModeKind::Chooser, ck(2), 1).map(|b| b.cmd),
            Some(CmdId(2))
        );
        assert!(k.lookup_bypass(ModeKind::Prompt, ck(2), 1).is_none());
        assert!(k.lookup_bypass(ModeKind::InputHelp, ck(2), 1).is_none());
        let chooser: Vec<_> = k
            .active_chords(ModeKind::Chooser)
            .into_iter()
            .map(|(_, _, b)| b.cmd)
            .collect();
        assert_eq!(chooser, vec![CmdId(30)], "own table only");
    }

    fn bk(key: BrailleKey) -> ChordKey {
        ChordKey {
            mods: Modifiers::BRAILLE,
            key: KeyRef::Brl(key),
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    fn bb(n: u32, bypass: Bypass) -> Option<Bound> {
        Some(Bound {
            cmd: CmdId(n),
            active: true,
            repeatable: false,
            max_press: 1,
            bypass,
            interrupts: false,
        })
    }

    #[test]
    fn braille_lookup_precedence_and_tombstones() {
        let mut k = CompiledKeymap::default();
        let pan = bk(BrailleKey::PanLeft);
        let top = bk(BrailleKey::Top);
        let refresh = bk(BrailleKey::Refresh);
        // Precedence: driver ctx > driver global > user ctx > user global > preset ctx > preset global.
        k.insert_braille_preset(TableKind::Global, pan, 1, bb(1, Bypass::empty()));
        k.insert_braille_preset(TableKind::Browse, pan, 1, bb(2, Bypass::empty()));
        k.insert_braille_user(TableKind::Global, pan, 1, bb(3, Bypass::empty()));
        k.insert_braille_user(TableKind::Browse, pan, 1, bb(4, Bypass::empty()));
        k.insert_driver("vr", TableKind::Global, pan, 1, bb(5, Bypass::empty()));
        k.insert_driver("vr", TableKind::Browse, pan, 1, bb(6, Bypass::empty()));
        let cmd = |b: Option<Bound>| b.map(|b| b.cmd);
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Focus, pan, 1, Some("vr"))),
            Some(CmdId(5))
        );
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Browse, pan, 1, Some("vr"))),
            Some(CmdId(6))
        );
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Browse, pan, 1, None)),
            Some(CmdId(4))
        );
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Focus, pan, 1, Some("bm"))),
            Some(CmdId(3))
        );

        // A driver global binding beats a user context binding (driver group first).
        k.insert_driver("bm", TableKind::Global, pan, 1, bb(7, Bypass::empty()));
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Browse, pan, 1, Some("bm"))),
            Some(CmdId(7))
        );

        // A user tombstone in global stops fall-through to preset context/global.
        k.insert_braille_user(TableKind::Global, top, 1, None);
        k.insert_braille_preset(TableKind::Browse, top, 1, bb(8, Bypass::empty()));
        k.insert_braille_preset(TableKind::Global, top, 1, bb(9, Bypass::empty()));
        assert_eq!(k.lookup_braille(ModeKind::Browse, top, 1, None), None);
        assert_eq!(k.probe_braille(ModeKind::Browse, top, 1, None), Some(None));

        // A driver tombstone in its context blocks its global and the general layers.
        k.insert_driver("vr", TableKind::Browse, refresh, 1, None);
        k.insert_driver("vr", TableKind::Global, refresh, 1, bb(10, Bypass::empty()));
        k.insert_braille_user(TableKind::Global, refresh, 1, bb(11, Bypass::empty()));
        assert_eq!(
            k.lookup_braille(ModeKind::Browse, refresh, 1, Some("vr")),
            None
        );
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Focus, refresh, 1, Some("vr"))),
            Some(CmdId(10))
        );
        assert_eq!(
            cmd(k.lookup_braille(ModeKind::Browse, refresh, 1, Some("bm"))),
            Some(CmdId(11))
        );
    }

    #[test]
    fn braille_modal_modes_use_own_context_and_bypass() {
        let mut k = CompiledKeymap::default();
        let line = bk(BrailleKey::LineDown);
        let pan = bk(BrailleKey::PanLeft);
        k.insert_braille_preset(TableKind::Chooser, line, 1, bb(20, Bypass::empty()));
        k.insert_braille_user(TableKind::Global, line, 1, bb(21, Bypass::empty()));
        k.insert_braille_preset(
            TableKind::Global,
            pan,
            1,
            bb(22, Bypass::CHOOSER.union(Bypass::PROMPT)),
        );
        // The user global binding is not consulted by own-table lookup in a modal mode.
        assert_eq!(
            k.lookup_braille(ModeKind::Chooser, line, 1, None)
                .map(|b| b.cmd),
            Some(CmdId(20))
        );
        assert_eq!(k.lookup_braille(ModeKind::Prompt, line, 1, None), None);
        // Bypass reads the global table, driver and user layers first.
        assert_eq!(
            k.lookup_braille_bypass(ModeKind::Chooser, pan, 1, None)
                .map(|b| b.cmd),
            Some(CmdId(22))
        );
        let mut tomb = CompiledKeymap::default();
        tomb.insert_braille_preset(
            TableKind::Global,
            pan,
            1,
            bb(22, Bypass::CHOOSER | Bypass::PROMPT),
        );
        tomb.insert_braille_user(TableKind::Global, pan, 1, None);
        assert!(
            tomb.lookup_braille_bypass(ModeKind::Chooser, pan, 1, None)
                .is_none()
        );
    }

    #[test]
    fn active_chords_filter_braille_and_braille_list_exists() {
        let mut k = CompiledKeymap::default();
        k.insert(TableKind::Global, ck(1), 1, b(1));
        let pan = bk(BrailleKey::PanLeft);
        k.insert(TableKind::Global, pan, 1, bb(2, Bypass::empty()));
        k.insert_braille_preset(TableKind::Global, pan, 1, bb(2, Bypass::empty()));
        assert_eq!(k.active_chords(ModeKind::Focus).len(), 1, "K-12");
        assert_eq!(k.active_braille_chords(ModeKind::Focus).len(), 1);
        assert_eq!(k.active_braille_chords(ModeKind::Focus)[0].0, pan);
        assert!(k.driver_codes().next().is_none());
    }

    #[test]
    fn active_chords_hide_shadowed_and_inert_entries() {
        let mut k = CompiledKeymap::default();
        k.insert(TableKind::Global, ck(1), 1, b(1));
        k.insert(TableKind::Global, ck(2), 1, b(2));
        k.insert(
            TableKind::Global,
            ck(3),
            1,
            Some(Bound {
                active: false,
                ..b(3).unwrap()
            }),
        );
        k.insert(TableKind::Browse, ck(2), 1, None);
        let focus: Vec<_> = k
            .active_chords(ModeKind::Focus)
            .iter()
            .map(|c| c.2.cmd)
            .collect();
        assert_eq!(focus.len(), 2);
        let browse: Vec<_> = k
            .active_chords(ModeKind::Browse)
            .iter()
            .map(|c| c.2.cmd)
            .collect();
        assert_eq!(browse, vec![CmdId(1)]);
    }
}
