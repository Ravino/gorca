#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::items_after_statements,
    clippy::needless_range_loop,
    clippy::format_push_string
)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! Pass sets against the effective keymap: PK-2, PK-3, PK-4 on the built-in presets, and G-2a, the
//! property test over random keymaps and random sets.

use std::collections::HashSet;

use gorca_config::{ChordSpec, Presets, load};
use gorca_input_api::{
    Chord, ChordKey, InputContext, ModeKind, Modifiers, StaticResolver, TableKind,
};

use super::*;
use crate::CommandTable;
use crate::commands::compile::{
    PlatformFacts, bound_keys, chord_key, compile, entry_grabs, gorca_modifiers, hatch_grabs,
};
use crate::mode::ModeKeys;

fn index_of(text: Option<&str>) -> (PassIndex, CompiledKeymap) {
    let l = load(text, &Presets::builtin());
    let c = compile(&l, &PlatformFacts::default(), &StaticResolver);
    let facts = PlatformFacts::default();
    let idx = PassIndex::build(&c.keymap, &facts.keysyms, Arc::new(StaticResolver));
    (idx, c.keymap)
}

fn texts(v: &[&str]) -> Vec<Arc<str>> {
    v.iter().map(|s| Arc::from(*s)).collect()
}

fn keysyms(g: &PassGrabs) -> Vec<u32> {
    g.plain.iter().chain(&g.exact).map(|c| c.keysym).collect()
}

const UP: u32 = 0xff52;
const DOWN: u32 = 0xff54;

#[test]
fn up_and_down_pass_inside_a_collection_and_not_page_wide() {
    for preset in ["orca", "nvda"] {
        let (idx, _) = index_of(Some(&format!("[keyboard]\npreset = \"{preset}\"\n")));
        let c = idx.compile(&texts(&["up", "down"]), true);
        assert!(c.dropped.is_empty(), "{preset}: {:?}", c.dropped);
        let k = keysyms(&c.grabs);
        assert!(k.contains(&UP) && k.contains(&DOWN), "{preset}: {k:x?}");
        // PK-4: the same set on a page-wide declaration is dropped chord by chord.
        let c = idx.compile(&texts(&["up", "down"]), false);
        assert!(c.grabs.is_empty());
        assert_eq!(c.dropped.len(), 2);
        assert!(
            c.dropped
                .iter()
                .all(|(_, w)| *w == PassDrop::NeedsCollection)
        );
    }
}

#[test]
fn alt_chords_and_function_keys_are_honoured_page_wide() {
    let (idx, _) = index_of(Some("[keyboard]\npreset = \"nvda\"\n"));
    let c = idx.compile(&texts(&["alt+up", "alt+down"]), false);
    assert!(c.dropped.is_empty(), "{:?}", c.dropped);
    assert!(!c.grabs.is_empty(), "the NVDA presets grab Alt+Up/Down");
    // PK-3: Ctrl+K and Ctrl+Shift+L are not grabbed in browse mode, so passing them is valid and
    // changes nothing; F-keys and Alt chords are allowed page-wide even when nothing is bound.
    let c = idx.compile(
        &texts(&["ctrl+k", "ctrl+shift+l", "f6", "alt+shift+down"]),
        false,
    );
    assert!(c.dropped.is_empty(), "{:?}", c.dropped);
    // An unmodified key is not (PK-4).
    let c = idx.compile(&texts(&["h", "home", "shift+up"]), false);
    assert_eq!(c.dropped.len(), 3);
    assert!(c.grabs.is_empty());
}

#[test]
fn pk_2_never_passable_chords_are_dropped_in_every_container() {
    let (idx, _) = index_of(None);
    let never: [(&str, PassDrop); 7] = [
        ("gorca+x", PassDrop::GorcaModifier),
        ("gorca+ctrl+up", PassDrop::GorcaModifier),
        ("tab", PassDrop::Tab),
        ("shift+tab", PassDrop::Tab),
        // browse.activate: Enter, keypad Enter, Space (PK-2(e)).
        ("enter", PassDrop::Reserved),
        ("kp_enter", PassDrop::Reserved),
        ("space", PassDrop::Reserved),
    ];
    for collection in [false, true] {
        for (chord, why) in never {
            let c = idx.compile(&texts(&[chord]), collection);
            assert!(c.grabs.is_empty(), "{chord}");
            assert_eq!(c.dropped.len(), 1, "{chord} collection={collection}");
            // Outside a collection an unmodified reserved key may be reported as that first.
            let got = c.dropped[0].1;
            assert!(
                got == why || (!collection && got == PassDrop::NeedsCollection),
                "{chord}: {got:?}"
            );
        }
    }
    // A bare modifier is not even a chord.
    let c = idx.compile(&texts(&["shift_l", "control_l", ""]), true);
    assert_eq!(c.dropped.len(), 3);
    assert!(c.dropped.iter().all(|(_, w)| *w == PassDrop::Unparsable));
}

#[test]
fn chords_the_user_binds_to_globals_and_escape_hatches_are_never_passable() {
    // The user moves the hatch commands and binds a global command to a plain Alt chord.
    let text = "[keymap.global]\n\"ctrl+alt+h\" = \"speech.rate_up\"\n\
                \"ctrl+alt+j\" = \"input.pass_next_key\"\n\
                [keymap.browse]\n\"ctrl+alt+k\" = \"browse.toggle\"\n\"ctrl+alt+l\" = \"input.profile_toggle\"\n\
                \"ctrl+alt+m\" = \"input.learn_mode_toggle\"\n\"ctrl+alt+n\" = \"input.sleep_toggle\"\n\
                \"ctrl+alt+o\" = \"speech.stop\"\n\"ctrl+alt+p\" = \"browse.activate\"\n\
                \"ctrl+alt+q\" = \"browse.cursor_next_line\"\n";
    let l = load(Some(text), &Presets::builtin());
    let c = compile(&l, &PlatformFacts::default(), &StaticResolver);
    assert!(
        l.diags.is_empty() && c.diags.is_empty(),
        "{:?} {:?}",
        l.diags,
        c.diags
    );
    let (idx, _) = index_of(Some(text));
    for chord in [
        "ctrl+alt+h",
        "ctrl+alt+j",
        "ctrl+alt+k",
        "ctrl+alt+l",
        "ctrl+alt+m",
        "ctrl+alt+n",
        "ctrl+alt+o",
        "ctrl+alt+p",
    ] {
        let c = idx.compile(&texts(&[chord]), true);
        assert_eq!(c.dropped.len(), 1, "{chord} is reserved");
        assert_eq!(c.dropped[0].1, PassDrop::Reserved, "{chord}");
        assert!(c.grabs.is_empty(), "{chord}");
    }
    // An ordinary browse binding on a user chord passes.
    let c = idx.compile(&texts(&["ctrl+alt+q"]), false);
    assert!(c.dropped.is_empty());
    assert!(!c.grabs.is_empty());
}

#[test]
fn the_hatch_flag_is_on_exactly_the_documented_commands() {
    let hatch: Vec<&str> = CoreCmd::ALL
        .iter()
        .filter(|c| c.spec().hatch)
        .map(|c| c.name())
        .collect();
    assert_eq!(
        hatch,
        [
            "speech.stop",
            "input.learn_mode_toggle",
            "input.pass_next_key",
            "input.sleep_toggle",
            "browse.toggle",
            "input.profile_toggle",
            "vactions.menu"
        ]
    );
}

/// The trust review tags a chord "ignored" with `ChordSpec::never_passed`; the enforcer must drop
/// exactly those for the static reasons, and never tag as ignored a chord it can pass.
#[test]
fn the_review_tag_agrees_with_the_enforcer() {
    let (idx, _) = index_of(None);
    let chords = [
        "up",
        "down",
        "alt+up",
        "alt+shift+down",
        "ctrl+k",
        "ctrl+shift+l",
        "f6",
        "enter",
        "ctrl+enter",
        "shift+space",
        "space",
        "tab",
        "shift+tab",
        "ctrl+tab",
        "gorca+h",
        "gorca+ctrl+up",
        "up*2",
        "escape",
        "kp_enter",
        "home",
        "page_down",
    ];
    for c in chords {
        let tagged = ChordSpec::parse(c).is_ok_and(|s| s.never_passed());
        for collection in [false, true] {
            let got = idx.compile(&texts(&[c]), collection);
            let static_drop = got.dropped.iter().any(|(_, w)| {
                matches!(
                    w,
                    PassDrop::GorcaModifier | PassDrop::Tab | PassDrop::Unparsable
                )
            });
            assert_eq!(
                tagged, static_drop,
                "{c} collection={collection}: {:?}",
                got.dropped
            );
        }
    }
    // The ones the old guess list marked that really can pass in some keymap or container.
    for c in ["ctrl+enter", "shift+space", "ctrl+tab"] {
        let got = idx.compile(&texts(&[c]), true);
        assert!(
            got.dropped
                .iter()
                .all(|(_, w)| *w != PassDrop::GorcaModifier),
            "{c}"
        );
    }
}

/// A reserved binding on a keysym (the "sym" key reference) and a passable binding on the physical
/// key that types the same keysym: the declared chord's key name is not the reserved one, but its
/// expansion shares a grab with it, so it is refused (the check works at the grab level, like the
/// subtraction).
#[test]
fn a_declared_chord_whose_expansion_overlaps_a_reserved_grab_is_refused() {
    use gorca_input_api::{Bound, KeyRef, Modifiers};
    let bound = |cmd: CoreCmd| Bound {
        cmd: cmd.id(),
        active: true,
        repeatable: false,
        max_press: 1,
        bypass: gorca_input_api::Bypass::empty(),
        interrupts: true,
    };
    let mut km = CompiledKeymap::new(vec![0xff63]);
    // Reserved: speech.stop (an escape hatch) on the keysym `a`, in the global table.
    km.insert(
        TableKind::Global,
        ChordKey {
            mods: Modifiers::empty(),
            key: KeyRef::Sym(0x61),
        },
        1,
        Some(bound(CoreCmd::SpeechStop)),
    );
    // Passable: a quick-navigation command on the physical key A (code 38).
    km.insert(
        TableKind::Browse,
        ChordKey {
            mods: Modifiers::empty(),
            key: KeyRef::Code(38),
        },
        1,
        Some(bound(CoreCmd::QuicknavNextArticle)),
    );
    let idx = PassIndex::build(&km, &KeysymTable::us(), Arc::new(StaticResolver));
    let c = idx.compile(&texts(&["a"]), true);
    assert!(c.grabs.is_empty(), "{:?}", c.grabs);
    assert_eq!(c.dropped.len(), 1);
    assert_eq!(c.dropped[0].1, PassDrop::Reserved);
    // Without the reserved binding the same chord passes.
    let mut km2 = CompiledKeymap::new(vec![0xff63]);
    km2.insert(
        TableKind::Browse,
        ChordKey {
            mods: Modifiers::empty(),
            key: KeyRef::Code(38),
        },
        1,
        Some(bound(CoreCmd::QuicknavNextArticle)),
    );
    let idx = PassIndex::build(&km2, &KeysymTable::us(), Arc::new(StaticResolver));
    let c = idx.compile(&texts(&["a"]), true);
    assert!(c.dropped.is_empty() && !c.grabs.is_empty());
}

// ---- G-2a ----------------------------------------------------------------------------------

struct Xs(u64);
impl Xs {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const KEYS: &[&str] = &[
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "page_up",
    "page_down",
    "tab",
    "enter",
    "space",
    "escape",
    "kp_enter",
    "a",
    "b",
    "h",
    "j",
    "k",
    "l",
    "1",
    "2",
    "f1",
    "f2",
    "f6",
    "f12",
    "f24",
    "comma",
    "period",
    "backspace",
    "delete",
];

fn random_chord(r: &mut Xs, allow_gorca: bool) -> String {
    let mut s = String::new();
    if allow_gorca && r.below(4) == 0 {
        s.push_str("gorca+");
    }
    for m in ["ctrl+", "alt+", "shift+"] {
        if r.below(3) == 0 {
            s.push_str(m);
        }
    }
    s.push_str(r.pick(KEYS));
    s
}

fn random_keymap(r: &mut Xs) -> String {
    random_keymap_with(r, "")
}

/// A random user keymap layered over the preset with `extra_global` added to `[keymap.global]`.
fn random_keymap_with(r: &mut Xs, extra_global: &str) -> String {
    let names: Vec<&str> = CommandTable::get().names().collect();
    let mut t = String::new();
    for ctx in ["global", "focus", "browse", "review"] {
        t.push_str(&format!("[keymap.{ctx}]\n"));
        let mut seen = HashSet::new();
        for _ in 0..r.below(25) {
            let chord = random_chord(r, true);
            if !seen.insert(chord.clone()) {
                continue;
            }
            let cmd = if r.below(9) == 0 {
                String::new()
            } else {
                (*r.pick(&names)).to_owned()
            };
            if cmd.is_empty() {
                t.push_str(&format!("\"{chord}\" = false\n"));
            } else {
                t.push_str(&format!("\"{chord}\" = \"{cmd}\"\n"));
            }
        }
        if ctx == "global" {
            t.push_str(extra_global);
        }
    }
    t
}

/// The grabs of every chord PK-2(d)-(f) forbids, computed without the index.
fn forbidden_grabs(km: &CompiledKeymap, table: &KeysymTable) -> Vec<(ChordKey, Vec<Chord>)> {
    let active = km.active_chords(ModeKind::Browse);
    let bound = bound_keys(&active, &|b: &Bound| {
        b.cmd != CoreCmd::BrowseEscape.id() && super::gate_of(b).is_none()
    });
    let mut keys: HashSet<ChordKey> = km
        .table_bindings(TableKind::Global)
        .into_iter()
        .map(|(k, _, _)| k)
        .collect();
    for mode in [ModeKind::Focus, ModeKind::Browse, ModeKind::Review] {
        for (ck, _, b) in km.active_chords(mode) {
            let c = CoreCmd::from_id(b.cmd).unwrap();
            if c.spec().hatch
                || matches!(
                    c,
                    CoreCmd::BrowseActivate | CoreCmd::BrowseTabNext | CoreCmd::BrowseTabPrev
                )
            {
                keys.insert(ck);
            }
        }
    }
    keys.into_iter()
        .map(|ck| {
            let e = entry_grabs(ck, ModeKind::Browse, table, &bound);
            (ck, e.plain.into_iter().chain(e.exact).collect())
        })
        .collect()
}

/// G-2e on the compile side: any string a manifest could carry compiles to a drop or a set, never
/// a panic (`GORCA_FUZZ_SECS`, default 3 s).
#[test]
fn g_2e_fuzz_the_compile_of_arbitrary_chord_text() {
    // 3 s in the suite; the 120 s gate run edits this constant (the core reads no environment).
    let secs: u64 = 3;
    let (idx, _) = index_of(None);
    let mut r = Xs(0xDEAD_BEEF_CAFE_F00D);
    let start = std::time::Instant::now();
    let mut n = 0u64;
    while start.elapsed().as_secs() < secs {
        let len = r.below(30);
        let s: String = (0..len)
            .filter_map(|_| char::from_u32(u32::try_from(r.next() % 0x3000).unwrap_or(0)))
            .collect();
        let chords: Vec<Arc<str>> =
            vec![Arc::from(s.as_str()), Arc::from(random_chord(&mut r, true))];
        let c = idx.compile(&chords, r.below(2) == 0);
        assert!(c.dropped.len() <= 2);
        n += 1;
    }
    eprintln!("G-2e compile: {n} sets in {secs} s");
}

// ---- G-P2 ----------------------------------------------------------------------------------

/// The chords the pinned grab set is made of, computed without `hatch_grabs`: the non-gorca
/// active bindings of `hatch` commands in `mode`, expanded like any other grab.
fn reference_hatch_grabs(
    km: &CompiledKeymap,
    mode: ModeKind,
    table: &KeysymTable,
) -> (Vec<Chord>, Vec<Chord>) {
    let hatch =
        |b: &gorca_input_api::Bound| CoreCmd::from_id(b.cmd).is_some_and(|c| c.spec().hatch);
    let active = km.active_chords(mode);
    let bound = bound_keys(&active, &hatch);
    let mut plain = Vec::new();
    let mut exact = Vec::new();
    for (ck, _, b) in active {
        if ck.mods.contains(Modifiers::GORCA) || !hatch(&b) {
            continue;
        }
        let e = entry_grabs(ck, mode, table, &bound);
        plain.extend(e.plain);
        exact.extend(e.exact);
    }
    plain.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
    plain.dedup();
    exact.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
    exact.dedup();
    (plain, exact)
}

const MANDATORY_HATCH: [(&str, &str); 3] = [
    ("ctrl+alt+shift+f13", "browse.toggle"),
    ("ctrl+alt+shift+f14", "input.pass_next_key"),
    ("ctrl+alt+shift+f15", "input.profile_toggle"),
];

fn assert_pinned_set(
    l: &gorca_config::Loaded,
    c: &crate::commands::compile::Compiled,
    table: &KeysymTable,
    label: &str,
) {
    let expected_mods: HashSet<u32> = gorca_modifiers(&l.settings, &PlatformFacts::default())
        .0
        .into_iter()
        .collect();
    let keys = ModeKeys {
        modifiers: expected_mods.iter().copied().collect(),
        hatch: hatch_grabs(&c.keymap, table),
        ..ModeKeys::default()
    };
    for mode in [ModeKind::Focus, ModeKind::Browse, ModeKind::Review] {
        let set = keys.pinned_grab_set(InputContext::of(mode));
        assert_eq!(set.ctx, InputContext::of(mode), "{label} {mode:?}");
        assert!(!set.grab_all, "{label} {mode:?}");
        assert_eq!(set.modifiers, expected_mods, "{label} {mode:?}");
        let (plain, exact) = reference_hatch_grabs(&c.keymap, mode, table);
        let plain: HashSet<Chord> = plain.into_iter().collect();
        let exact: HashSet<Chord> = exact.into_iter().collect();
        assert_eq!(
            set.chords, plain,
            "{label} {mode:?}: exactly the hatch chords"
        );
        assert_eq!(
            set.exact, exact,
            "{label} {mode:?}: exactly the keypad hatch chords"
        );
        // Every gorca-modifier chord is covered by the grabbed modifiers; every non-gorca
        // binding of a mandatory hatch command is in the set.
        let active = c.keymap.active_chords(mode);
        let bound = bound_keys(&active, &|b: &gorca_input_api::Bound| {
            CoreCmd::from_id(b.cmd).is_some_and(|cmd| cmd.spec().hatch)
        });
        for (cmd_chord, want) in MANDATORY_HATCH {
            let mut found = false;
            for (ck, _, b) in &active {
                let Some(cmd) = CoreCmd::from_id(b.cmd) else {
                    continue;
                };
                if cmd.name() != want {
                    continue;
                }
                found = true;
                if ck.mods.contains(Modifiers::GORCA) {
                    assert!(
                        !expected_mods.is_empty(),
                        "{label} {mode:?}: {cmd_chord} needs the gorca modifier grabbed"
                    );
                } else {
                    let e = entry_grabs(*ck, mode, table, &bound);
                    for g in e.plain {
                        assert!(
                            set.chords.contains(&g),
                            "{label} {mode:?}: mandatory {cmd_chord} lost {g:?}"
                        );
                    }
                    for g in e.exact {
                        assert!(
                            set.exact.contains(&g),
                            "{label} {mode:?}: mandatory keypad {cmd_chord} lost {g:?}"
                        );
                    }
                }
            }
            assert!(found, "{label} {mode:?}: {cmd_chord} is bound");
        }
    }
}

/// G-P2: over the four presets and 10^4 random keymaps, the pinned grab set is exactly the gorca
/// modifiers plus the non-gorca hatch chords (gorca-modifier chords are covered by the grabbed
/// modifiers), and always contains the three mandatory escape hatches.
#[test]
fn g_p2_the_pinned_grab_set_is_exactly_modifiers_and_hatch_chords() {
    let table = KeysymTable::us();
    let platform = PlatformFacts {
        keysyms: table.clone(),
        ..PlatformFacts::default()
    };
    let mut mandatory = String::new();
    for (chord, cmd) in MANDATORY_HATCH {
        use std::fmt::Write as _;
        let _ = writeln!(mandatory, "\"{chord}\" = \"{cmd}\"");
    }
    let mut r = Xs(0x243F_6A88_85A3_08D3);
    let mut done = 0u64;
    let start = std::time::Instant::now();
    for (preset, layout) in [
        ("orca", "desktop"),
        ("orca", "laptop"),
        ("nvda", "desktop"),
        ("nvda", "laptop"),
    ] {
        let head = format!("[keyboard]\npreset = \"{preset}\"\nlayout = \"{layout}\"\n");
        // The unchanged preset: every mandatory hatch chord is a gorca-modifier chord.
        let l = load(Some(&head), &Presets::builtin());
        let c = compile(&l, &platform, &StaticResolver);
        assert!(
            l.diags.is_empty() && c.diags.is_empty(),
            "{preset} {layout}"
        );
        assert_pinned_set(&l, &c, &table, &format!("{preset}-{layout}"));
        // 2500 random keymaps per preset (10^4 in all), with the three mandatory commands
        // bound to fresh non-gorca chords so no random tombstone can remove them.
        for _ in 0..2500 {
            let text = format!("{head}{}", random_keymap_with(&mut r, &mandatory));
            let l = load(Some(&text), &Presets::builtin());
            let c = compile(&l, &platform, &StaticResolver);
            assert_pinned_set(&l, &c, &table, &format!("{preset}-{layout}"));
            done += 1;
        }
    }
    assert_eq!(done, 10_000);
    eprintln!(
        "G-P2 pinned grab set: {done} keymaps in {:.1} s",
        start.elapsed().as_secs_f64()
    );
}

/// The Russian layout on the letter row and a few punctuation keys (what the key types there),
/// with the case pairs.
fn add_ru(t: &mut KeysymTable) {
    // evdev+8 codes of q w e r t y u i o p, then a s d f g h j k l, then z x c v b n m.
    let low = [
        0x6ca, 0x6c3, 0x6d5, 0x6cb, 0x6c5, 0x6ce, 0x6c7, 0x6db, 0x6dd,
        0x6da, // й ц у к е н г ш щ з
        0x6c6, 0x6d9, 0x6d7, 0x6c1, 0x6d0, 0x6d2, 0x6cf, 0x6cc,
        0x6c4, // ф ы в а п р о л д
        0x6d1, 0x6de, 0x6d3, 0x6cd, 0x6c9, 0x6d4, 0x6d8, // я ч с м и т ь
    ];
    let codes: [u16; 26] = [
        24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 38, 39, 40, 41, 42, 43, 44, 45, 46, 52, 53, 54, 55,
        56, 57, 58,
    ];
    for (i, code) in codes.iter().take(low.len()).enumerate() {
        t.insert(*code, false, low[i]);
        t.insert(*code, true, low[i] - 0x20);
        t.insert_case_pair(low[i], low[i] - 0x20);
    }
    // Shift+2 types a double quote, Shift+3 a numero sign on the Russian layout.
    t.insert(11, true, 0x22);
    t.insert(12, true, 0xad0);
}

/// German: Y and Z swap, umlauts on the punctuation keys, the shifted digit row differs. AltGr
/// levels are not part of the table (a grab is never offered for them).
fn add_de(t: &mut KeysymTable) {
    t.insert(29, false, 0x7a);
    t.insert(29, true, 0x5a);
    t.insert(52, false, 0x79);
    t.insert(52, true, 0x59);
    t.insert(47, false, 0xf6);
    t.insert(47, true, 0xd6);
    t.insert(48, false, 0xe4);
    t.insert(48, true, 0xc4);
    t.insert(34, false, 0xfc);
    t.insert(34, true, 0xdc);
    t.insert(11, true, 0x22);
    t.insert(12, true, 0xa7);
    t.insert(13, true, 0x24);
    t.insert_case_pair(0xf6, 0xd6);
    t.insert_case_pair(0xe4, 0xc4);
    t.insert_case_pair(0xfc, 0xdc);
}

fn layout_table(which: &str) -> KeysymTable {
    let mut t = KeysymTable::us();
    match which {
        "us" => {}
        "ru" => add_ru(&mut t),
        "de" => add_de(&mut t),
        // A two-layout switch: the union of what the configured sources type.
        "ru+de" => {
            add_ru(&mut t);
            add_de(&mut t);
        }
        other => panic!("no layout {other}"),
    }
    t
}

#[test]
fn g_2a_no_pk_2_chord_ever_leaves_a_grab_set_and_pk_4_holds_over_random_keymaps_and_sets() {
    g_2a_over("us", 200);
}

/// R-7: the same property on the Russian table, a German one (AltGr levels are never grabbed) and
/// a two-layout switch.
#[test]
fn g_2a_holds_on_the_russian_german_and_two_layout_tables() {
    for which in ["ru", "de", "ru+de"] {
        g_2a_over(which, 50);
    }
}

fn g_2a_over(which: &str, keymaps: u64) {
    let table = layout_table(which);
    let platform = PlatformFacts {
        keysyms: table.clone(),
        ..PlatformFacts::default()
    };
    let mut r = Xs(0x2545_F491_4F6C_DD1D);
    let mut cases = 0u64;
    let mut passed = 0u64;
    let mut reserved = 0u64;
    for _ in 0..keymaps {
        let text = random_keymap(&mut r);
        let l = load(Some(&text), &Presets::builtin());
        let c = compile(&l, &platform, &StaticResolver);
        let idx = PassIndex::build(&c.keymap, &table, Arc::new(StaticResolver));
        let forbidden = forbidden_grabs(&c.keymap, &table);
        for _ in 0..500 {
            let n = 1 + r.below(16);
            let chords: Vec<Arc<str>> = (0..n)
                .map(|_| {
                    let gorca = r.below(5) == 0;
                    Arc::from(random_chord(&mut r, gorca))
                })
                .collect();
            let collection = r.below(2) == 0;
            let got = idx.compile(&chords, collection);
            cases += 1;
            passed += u64::from(!got.grabs.is_empty());
            reserved += got
                .dropped
                .iter()
                .filter(|(_, w)| *w == PassDrop::Reserved)
                .count() as u64;
            for (ck, grabs) in &forbidden {
                for g in grabs {
                    assert!(
                        !got.grabs.plain.contains(g) && !got.grabs.exact.contains(g),
                        "a PK-2 chord left the grab set: {ck:?} {g:?} (keymap {text:?}, set {chords:?})"
                    );
                }
            }
            // PK-4, chord by chord, and monotonic in `collection`.
            for ch in &chords {
                let one = idx.compile(std::slice::from_ref(ch), false);
                if !one.grabs.is_empty() {
                    let spec = ChordSpec::parse(ch).unwrap();
                    assert!(
                        spec.mods.ctrl || spec.mods.alt || is_function_key(&spec.key),
                        "{ch} passed page-wide"
                    );
                }
                let wide = idx.compile(std::slice::from_ref(ch), true);
                for g in one.grabs.plain.iter().chain(&one.grabs.exact) {
                    assert!(wide.grabs.plain.contains(g) || wide.grabs.exact.contains(g));
                }
                // A resolved key never maps to a gorca-modified grab.
                if let Ok(spec) = ChordSpec::parse(ch)
                    && spec.gorca
                {
                    assert!(one.grabs.is_empty() && wide.grabs.is_empty());
                    let _ = chord_key(&spec, &StaticResolver);
                }
            }
        }
    }
    assert_eq!(cases, keymaps * 500);
    assert!(
        passed > keymaps * 5,
        "{which}: the generator reaches the passing case: {passed}"
    );
    assert!(
        reserved > keymaps * 5,
        "{which}: and the reserved case: {reserved}"
    );
}
