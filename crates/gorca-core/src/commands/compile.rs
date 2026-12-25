// SPDX-License-Identifier: GPL-3.0-or-later
//! Keymap compilation (ADR-0005 7.1, 7.5): chord and command names to O(1) lookup tables, plus
//! the platform facts that change which keys are usable (U-1, 8.1).

use gorca_config::{ChordSpec, ContextName, Diag, DiagMsg, Loaded, Settings, did_you_mean};
use gorca_input_api::{
    Bound, Chord, ChordKey, CmdId, CompiledKeymap, KeyRef, KeyResolver, KeysymTable, LaneSettings,
    ModeKind, Modifiers, TableKind, keypad_digit_keysym, keysym_of_code, modifier_keysym, sym,
};

use super::spec::{CommandTable, RuntimeGate};
use super::table::CoreCmd;
use crate::ext::{ExtCmdSpec, ExtCommands};

/// Facts about the desktop that the daemon probes (ADR-0005 8.1). Plain values: nothing here
/// reads the environment or settings (the daemon's `main` does, and passes the results in).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformFacts {
    /// GNOME's keyboard repeat delay (Mutter's double-tap window).
    pub repeat_delay_ms: u32,
    /// `org.gnome.desktop.input-sources xkb-options`, comma separated.
    pub xkb_options: String,
    /// 24-hour clock (`org.gnome.desktop.interface clock-format`).
    pub clock_24h: bool,
    /// What the keys of the configured input sources type (K-8b). Empty means US only.
    pub keysyms: KeysymTable,
}

impl Default for PlatformFacts {
    fn default() -> Self {
        Self {
            repeat_delay_ms: 500,
            xkb_options: String::new(),
            clock_24h: true,
            keysyms: KeysymTable::us(),
        }
    }
}

impl PlatformFacts {
    /// An XKB option makes Caps Lock switch the layout (`grp:*caps*`) or turns the key into
    /// something else (`caps:*`), so it cannot also be the gorca key (U-1).
    pub fn caps_switches_layout(&self) -> bool {
        self.options().any(|o| {
            ((o.starts_with("grp:") || o.starts_with("ctrl:")) && o.contains("caps"))
                || o.starts_with("caps:")
        })
    }

    /// A lone Shift tap switches the layout, so it cannot also pause speech (4.6).
    pub fn shift_switches_layout(&self) -> bool {
        self.options().any(|o| {
            matches!(
                o,
                "grp:lshift_toggle" | "grp:rshift_toggle" | "grp:shifts_toggle"
            )
        })
    }

    fn options(&self) -> impl Iterator<Item = &str> {
        self.xkb_options
            .split(',')
            .map(str::trim)
            .filter(|o| !o.is_empty())
    }
}

/// Everything compiled from one load.
#[derive(Debug)]
pub struct Compiled {
    pub keymap: CompiledKeymap,
    pub lane: LaneSettings,
    /// Problems found while mapping names (KC-8, KC-9, unknown keys).
    pub diags: Vec<Diag>,
    /// Caps Lock was dropped as a gorca key because it switches the layout (U-1): say it once.
    pub caps_lock_dropped: bool,
}

/// The gorca modifier keysyms in effect, and whether Caps Lock was dropped.
pub fn gorca_modifiers(settings: &Settings, facts: &PlatformFacts) -> (Vec<u32>, bool) {
    let drop_caps = settings.keyboard.caps_lock_layout_guard && facts.caps_switches_layout();
    let mut dropped = false;
    let mut out = Vec::new();
    for name in &settings.keyboard.modifiers {
        let Some(ks) = modifier_keysym(name) else {
            continue;
        };
        if drop_caps && ks == sym::CAPS_LOCK {
            dropped = true;
            continue;
        }
        if !out.contains(&ks) {
            out.push(ks);
        }
    }
    (out, dropped)
}

pub fn lane_settings(settings: &Settings, facts: &PlatformFacts) -> LaneSettings {
    use gorca_config::InterruptPolicy;
    LaneSettings {
        multi_press_ms: settings.keyboard.multi_press_ms,
        double_tap_guard_ms: settings.keyboard.double_tap_guard_ms,
        repeat_delay_ms: facts.repeat_delay_ms,
        interrupt_on_keys: settings.keyboard.interrupt == InterruptPolicy::NonModifier,
        stop_speech_on_control: settings.keyboard.stop_speech_on_control,
        pause_speech_on_shift: settings.keyboard.pause_speech_on_shift
            && !facts.shift_switches_layout(),
    }
}

fn table_kind(ctx: ContextName) -> TableKind {
    match ctx {
        ContextName::Global => TableKind::Global,
        ContextName::Focus => TableKind::Focus,
        ContextName::Browse => TableKind::Browse,
        ContextName::Review => TableKind::Review,
        ContextName::Chooser => TableKind::Chooser,
        ContextName::Prompt => TableKind::Prompt,
        ContextName::Map => TableKind::Map,
    }
}

pub(super) fn chord_key(spec: &ChordSpec, resolver: &dyn KeyResolver) -> Option<ChordKey> {
    if spec.braille {
        let key = spec.key.parse::<gorca_braille::BrailleKey>().ok()?;
        return Some(ChordKey {
            mods: Modifiers::BRAILLE,
            key: KeyRef::Brl(key),
        });
    }
    let key = resolver.resolve(&spec.key)?;
    let mut mods = Modifiers::empty();
    if spec.gorca {
        mods |= Modifiers::GORCA;
    }
    if spec.mods.ctrl {
        mods |= Modifiers::CONTROL;
    }
    if spec.mods.alt {
        mods |= Modifiers::MOD1;
    }
    if spec.mods.shift {
        mods |= Modifiers::SHIFT;
    }
    if spec.mods.super_ {
        mods |= Modifiers::MOD4;
    }
    Some(ChordKey { mods, key })
}

fn bound_of(cmd: CoreCmd) -> Bound {
    let s = cmd.spec();
    Bound {
        cmd: cmd.id(),
        active: cmd.is_implemented(),
        repeatable: cmd.repeatable(),
        max_press: s.max_press,
        bypass: s.bypass,
        interrupts: s.interrupts,
    }
}

/// A command name that does not resolve to a usable binding in `ctx`.
enum BindingError {
    Unknown { suggestion: Option<String> },
    WrongContext,
}

/// Resolve a command name to its bound entry (shared by every keymap layer).
fn lookup_binding(
    name: &str,
    ctx: ContextName,
    table: &CommandTable,
    ext: Option<&ExtCommands>,
) -> Result<Bound, BindingError> {
    let resolved = match table.by_name(name) {
        Some(cmd) => Some((cmd.spec().contexts, bound_of(cmd))),
        None => ext
            .and_then(|e| e.by_name(name))
            .map(|(id, s)| (s.contexts, ext_bound(id, s))),
    };
    let Some((contexts, bound)) = resolved else {
        let mut candidates: Vec<&str> = table.names().collect();
        candidates.extend(ext.into_iter().flat_map(ExtCommands::names));
        return Err(BindingError::Unknown {
            suggestion: did_you_mean(name, candidates),
        });
    };
    if !contexts.allows(ctx) {
        return Err(BindingError::WrongContext);
    }
    Ok(bound)
}

fn ext_bound(id: CmdId, s: &ExtCmdSpec) -> Bound {
    Bound {
        cmd: id,
        active: true,
        repeatable: false,
        max_press: s.max_press,
        bypass: gorca_input_api::Bypass::empty(),
        interrupts: s.interrupts,
    }
}

/// The chords taken so far, by resolved identity.
#[derive(Default)]
struct Mentioned {
    resolved: std::collections::HashSet<(ChordKey, u8)>,
    unresolved: std::collections::HashSet<ChordSpec>,
}

impl Mentioned {
    /// False when an equivalent chord was already present.
    fn insert(&mut self, spec: &ChordSpec, resolver: &dyn KeyResolver) -> bool {
        match chord_key(spec, resolver) {
            Some(k) => self.resolved.insert((k, spec.presses)),
            None => self.unresolved.insert(spec.clone()),
        }
    }

    /// Reserve the presses a binding owns beyond its own: a command with `max_press = m` bound at
    /// `(chord, p)` also answers presses `p + 1..=m` (the input lane looks an explicit
    /// `(chord, n)` up first and falls back to the lower press with a repeat count), so an
    /// extension chord at any of those presses would replace them.
    fn reserve_presses(&mut self, spec: &ChordSpec, max_press: u8, resolver: &dyn KeyResolver) {
        let Some(k) = chord_key(spec, resolver) else {
            return;
        };
        for n in spec.presses.saturating_add(1)..=max_press {
            self.resolved.insert((k, n));
        }
    }
}

/// Compile a loaded configuration for the input lane, with the extension commands installed for
/// the process (`ExtCommands::install`).
pub fn compile(loaded: &Loaded, facts: &PlatformFacts, resolver: &dyn KeyResolver) -> Compiled {
    compile_with(loaded, facts, resolver, ExtCommands::installed())
}

/// [`compile`] with an explicit extension registry (tests).
pub fn compile_with(
    loaded: &Loaded,
    facts: &PlatformFacts,
    resolver: &dyn KeyResolver,
    ext: Option<&ExtCommands>,
) -> Compiled {
    let table = CommandTable::get();
    // Chords the preset or the user mention in *any* context: a context table is consulted before
    // `global`, so an extension chord in `focus` would shadow a core `global` binding of the
    // same chord. Precedence is user > core preset > extension.
    //
    // Chords are compared by what the resolver makes of them (key, modifiers, press count), not
    // by the key name as written: `enter`/`return`, `page_up`/`prior`, `kp_1`/`kp_end` are one
    // key. A chord whose key name does not resolve cannot bind anything, so it is compared by
    // spelling only to keep the diagnostics deterministic.
    let mut mentioned = Mentioned::default();
    let (mods, caps_lock_dropped) = gorca_modifiers(&loaded.settings, facts);
    let mut km = CompiledKeymap::new(mods);
    let mut diags = Vec::new();
    for (ctx, chords) in &loaded.keymap.contexts {
        for (spec, binding) in chords {
            mentioned.insert(spec, resolver);
            let path = format!("keymap.{}.\"{spec}\"", ctx.name());
            let Some(key) = chord_key(spec, resolver) else {
                diags.push(Diag::error(
                    path,
                    None,
                    DiagMsg::BadChord {
                        chord: spec.to_string(),
                        reason: "unknown key name",
                    },
                ));
                continue;
            };
            let bound = match binding {
                None => None,
                Some(name) => match lookup_binding(name, *ctx, table, ext) {
                    Ok(bound) => Some(bound),
                    Err(BindingError::Unknown { suggestion }) => {
                        diags.push(Diag::error(
                            path,
                            None,
                            DiagMsg::UnknownCommand {
                                command: name.clone(),
                                suggestion,
                            },
                        ));
                        continue;
                    }
                    Err(BindingError::WrongContext) => {
                        diags.push(Diag::error(
                            path,
                            None,
                            DiagMsg::WrongContext {
                                command: name.clone(),
                                context: ctx.name(),
                            },
                        ));
                        continue;
                    }
                },
            };
            if let Some(b) = &bound {
                mentioned.reserve_presses(spec, b.max_press, resolver);
            }
            km.insert(table_kind(*ctx), key, spec.presses, bound);
        }
    }
    // Braille general layers for `lookup_braille`: user file and shipped presets separately,
    // so the cross-layer precedence of ADR-0009 §10.3 is preserved. Validation already happened
    // in the merged pass above.
    for (user, contexts) in [
        (true, &loaded.keymap.user_contexts),
        (false, &loaded.keymap.preset_contexts),
    ] {
        for (ctx, chords) in contexts {
            for (spec, binding) in chords {
                if !spec.braille {
                    continue;
                }
                let Some(key) = chord_key(spec, resolver) else {
                    continue;
                };
                let bound = match binding {
                    None => None,
                    Some(name) => match lookup_binding(name, *ctx, table, ext) {
                        Ok(b) => Some(b),
                        Err(_) => continue,
                    },
                };
                if user {
                    km.insert_braille_user(table_kind(*ctx), key, spec.presses, bound);
                } else {
                    km.insert_braille_preset(table_kind(*ctx), key, spec.presses, bound);
                }
            }
        }
    }
    // Per-display-driver braille tables (`[keymap."brl:<driver>".<context>]`, ADR-0009 §10.3).
    for (driver, contexts) in &loaded.keymap.drivers {
        for (ctx, chords) in contexts {
            let ctx_path = format!("brl:{driver}.{}", ctx.name());
            for (spec, binding) in chords {
                let path = format!("keymap.{ctx_path}.\"{spec}\"");
                if !spec.braille {
                    diags.push(Diag::error(
                        path,
                        None,
                        DiagMsg::BadChord {
                            chord: spec.to_string(),
                            reason: "a braille driver table accepts only brl+ chords",
                        },
                    ));
                    continue;
                }
                let Some(key) = chord_key(spec, resolver) else {
                    diags.push(Diag::error(
                        path,
                        None,
                        DiagMsg::BadChord {
                            chord: spec.to_string(),
                            reason: "unknown braille key name",
                        },
                    ));
                    continue;
                };
                let bound = match binding {
                    None => None,
                    Some(name) => match lookup_binding(name, *ctx, table, ext) {
                        Ok(bound) => Some(bound),
                        Err(BindingError::Unknown { suggestion }) => {
                            diags.push(Diag::error(
                                path,
                                None,
                                DiagMsg::UnknownCommand {
                                    command: name.clone(),
                                    suggestion,
                                },
                            ));
                            continue;
                        }
                        Err(BindingError::WrongContext) => {
                            diags.push(Diag::error(
                                path,
                                None,
                                DiagMsg::WrongContext {
                                    command: name.clone(),
                                    context: ctx.name(),
                                },
                            ));
                            continue;
                        }
                    },
                };
                km.insert_driver(driver, table_kind(*ctx), key, spec.presses, bound);
            }
        }
    }
    // Extension default chords (ADR-0001 section 10): never over a chord the preset or the user
    // mentioned, tombstones included.
    if let Some(ext) = ext {
        for (ctx, chord, id, spec) in ext.default_bindings() {
            if chord.braille {
                diags.push(Diag::error(
                    format!("extension `{}` default chord `{chord}`", spec.ext),
                    None,
                    DiagMsg::BadChord {
                        chord: chord.to_string(),
                        reason: "braille chords are core and user bindings only",
                    },
                ));
                continue;
            }
            if !mentioned.insert(chord, resolver) {
                // Taken by the preset, the user (a tombstone counts) or an earlier extension.
                tracing::warn!(
                    ext = %spec.ext,
                    command = %spec.name,
                    %chord,
                    "extension default chord not bound: the chord is already in use"
                );
                continue;
            }
            let Some(key) = chord_key(chord, resolver) else {
                diags.push(Diag::error(
                    format!("extension `{}` default chord `{chord}`", spec.ext),
                    None,
                    DiagMsg::BadChord {
                        chord: chord.to_string(),
                        reason: "unknown key name",
                    },
                ));
                continue;
            };
            km.insert(
                table_kind(ctx),
                key,
                chord.presses,
                Some(ext_bound(id, spec)),
            );
        }
    }
    km.stop = Some(CoreCmd::SpeechStop.id());
    km.pause = Some(CoreCmd::SpeechPauseToggle.id());
    km.learn_toggle = Some(CoreCmd::InputLearnModeToggle.id());
    Compiled {
        keymap: km,
        lane: lane_settings(&loaded.settings, facts),
        diags,
        caps_lock_dropped,
    }
}

/// The keystroke grabs the non-gorca chords of `mode` need (ADR-0005 K-8a, K-6a, K-8b; ADR-0006 11).
///
/// Chords with the gorca modifier need no grab of their own: Mutter swallows every key while a
/// grabbed modifier is held (KM-4). Every other implemented chord is compiled from
/// `(keycode, mods)` into the keysyms and state Mutter will see. Mutter matches the keysym the
/// *active layout* produced, so a physical key is grabbed under every keysym it types in any
/// configured layout (`table`, K-8b): `h` and `Cyrillic_er` for the quick-navigation key H. Returns
/// `(plain, exact)`: plain chords are expanded over the Caps Lock and Num Lock states on the wire;
/// keypad chords are exact, because the keysym of a keypad key depends on Num Lock and Mutter
/// matches the exact keysym and state (platform check V-1, 2026-10-14):
///
/// | Num Lock | plain `KP7` | `Shift+KP7` |
/// |---|---|---|
/// | off | `(KP_Home, 0)`, grabbed | `(KP_Home, Shift)`, grabbed |
/// | on | `(KP_7, Mod2)`, **not** grabbed: the digit reaches the app | `(KP_Home, Shift+Mod2)`, **not** grabbed |
///
/// Each grabbed variant also exists with Caps Lock set.
pub fn chord_grabs(
    km: &CompiledKeymap,
    mode: ModeKind,
    table: &KeysymTable,
) -> (Vec<Chord>, Vec<Chord>) {
    let g = grabs_where(km, mode, table, |b| gate_of(b).is_none());
    (g.plain, g.exact)
}

/// The runtime gate of a bound command, if it has one (ADR-0025 RG-1).
pub(super) fn gate_of(b: &Bound) -> Option<RuntimeGate> {
    CoreCmd::from_id(b.cmd).and_then(|c| c.spec().gate)
}

/// The non-gorca chords of the commands behind `gate` (RG-1), `(plain, exact)`, compiled exactly
/// like [`chord_grabs`]. They are grabbed only while the gate is open. Keypad chords are exact and
/// Num Lock off only (RG-3): `KP_Divide` and `KP_Multiply` have one keysym in both Num Lock states,
/// so the `(KP_Divide, 0)` grab plus its Caps Lock variant never matches with Num Lock on.
pub fn gated_chord_grabs(
    km: &CompiledKeymap,
    mode: ModeKind,
    table: &KeysymTable,
    gate: RuntimeGate,
) -> (Vec<Chord>, Vec<Chord>) {
    let g = grabs_where(km, mode, table, |b| gate_of(b) == Some(gate));
    (g.plain, g.exact)
}

/// The grabs of the browse keymap (browse design 7.4): `(plain, exact)` chords for every active
/// browse binding except Escape, which is grabbed only in auto focus mode.
pub fn browse_grabs(km: &CompiledKeymap, table: &KeysymTable) -> (Vec<Chord>, Vec<Chord>) {
    let esc = CoreCmd::BrowseEscape.id();
    let g = grabs_where(km, ModeKind::Browse, table, |b| {
        b.cmd != esc && gate_of(b).is_none()
    });
    (g.plain, g.exact)
}

/// The bare single-letter navigation chords: the quick-navigation and container commands, which
/// `browse.single_letter_toggle` releases to the page.
pub fn letter_grabs(km: &CompiledKeymap, table: &KeysymTable) -> Vec<Chord> {
    let g = grabs_where(km, ModeKind::Browse, table, |b| {
        let name = CoreCmd::from_id(b.cmd).map_or("", |c| c.name());
        name.starts_with("quicknav.") || name.starts_with("browse.container_")
    });
    g.plain
}

/// The chords of `browse.tab_next` and `browse.tab_prev` (D-2): grabbed only while the browse
/// cursor has a focusable target in that direction (the Reader decides, from the mirror).
pub fn tab_grabs(km: &CompiledKeymap, table: &KeysymTable) -> (Vec<Chord>, Vec<Chord>) {
    let of = |name: &'static str| {
        grabs_where(km, ModeKind::Browse, table, |b| {
            CoreCmd::from_id(b.cmd).is_some_and(|c| c.name() == name)
        })
        .plain
    };
    (of("browse.tab_next"), of("browse.tab_prev"))
}

/// ADR-0032 UP-2: the non-gorca chords of every `hatch` command, per mode, for the pinned grab
/// set. A hatch command rebound to a chord without the gorca modifier stays grabbed there; the
/// gorca-modifier chords are covered by the grabbed modifiers.
pub fn hatch_grabs(km: &CompiledKeymap, table: &KeysymTable) -> Vec<crate::mode::HatchGrabs> {
    use crate::mode::HatchGrabs;
    [ModeKind::Focus, ModeKind::Browse, ModeKind::Review]
        .into_iter()
        .map(|mode| {
            let g = grabs_where(km, mode, table, |b| {
                CoreCmd::from_id(b.cmd).is_some_and(|c| c.spec().hatch)
            });
            HatchGrabs {
                mode,
                plain: g.plain,
                exact: g.exact,
            }
        })
        .collect()
}

/// The chords bound to `browse.escape`, for the auto-focus-mode grab set.
pub fn escape_grabs(km: &CompiledKeymap, table: &KeysymTable) -> Vec<Chord> {
    let esc = CoreCmd::BrowseEscape.id();
    grabs_where(km, ModeKind::Browse, table, |b| b.cmd == esc).plain
}

/// Grabs the layout union left out because the keysym is also typed by a different, unbound
/// key of another layout (K-8b): grabbing it would swallow that key for the application.
pub fn grab_collisions(km: &CompiledKeymap, mode: ModeKind, table: &KeysymTable) -> Vec<Chord> {
    grabs_where(km, mode, table, |_| true).dropped
}

/// The result of one grab computation.
struct Grabs {
    plain: Vec<Chord>,
    exact: Vec<Chord>,
    dropped: Vec<Chord>,
}

fn grabs_where(
    km: &CompiledKeymap,
    mode: ModeKind,
    table: &KeysymTable,
    keep: impl Fn(&Bound) -> bool,
) -> Grabs {
    let mut plain: Vec<Chord> = Vec::new();
    let mut exact: Vec<Chord> = Vec::new();
    let mut dropped: Vec<Chord> = Vec::new();
    let active = km.active_chords(mode);
    let bound = bound_keys(&active, &keep);
    for (ck, _, bound_cmd) in active {
        if ck.mods.contains(Modifiers::GORCA) || !keep(&bound_cmd) {
            continue;
        }
        let e = entry_grabs(ck, mode, table, &bound);
        plain.extend(e.plain);
        exact.extend(e.exact);
        dropped.extend(e.dropped);
    }
    plain.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
    plain.dedup();
    exact.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
    exact.dedup();
    dropped.sort_by_key(|c| (c.keysym, c.modifiers.bits()));
    dropped.dedup();
    Grabs {
        plain,
        exact,
        dropped,
    }
}

/// The physical keys this mode binds (with their Shift level): a keysym of another layout that
/// lands on one of them is safe to grab, the lane resolves it by keycode.
pub(super) fn bound_keys(
    active: &[(ChordKey, u8, Bound)],
    keep: &impl Fn(&Bound) -> bool,
) -> std::collections::HashSet<(u16, bool)> {
    active
        .iter()
        .filter(|(ck, _, b)| !ck.mods.contains(Modifiers::GORCA) && keep(b))
        .filter_map(|(ck, _, _)| match ck.key {
            KeyRef::Code(c) => Some((c, ck.mods.without_locks().contains(Modifiers::SHIFT))),
            KeyRef::Sym(_) | KeyRef::Brl(_) => None,
        })
        .collect()
}

/// The grabs of one binding.
#[derive(Default)]
pub(super) struct EntryGrabs {
    pub(super) plain: Vec<Chord>,
    pub(super) exact: Vec<Chord>,
    pub(super) dropped: Vec<Chord>,
}

pub(super) fn entry_grabs(
    ck: ChordKey,
    mode: ModeKind,
    table: &KeysymTable,
    bound: &std::collections::HashSet<(u16, bool)>,
) -> EntryGrabs {
    let mut out = EntryGrabs::default();
    let mods = ck.mods.without_locks();
    let shift = mods.contains(Modifiers::SHIFT);
    let (code, code_sym, sym_direct) = match ck.key {
        KeyRef::Code(code) => (Some(code), keysym_of_code(code), None),
        KeyRef::Sym(s) => (None, None, Some(s)),
        KeyRef::Brl(_) => return out,
    };
    if let Some(s) = sym_direct {
        for keysym in std::iter::once(s).chain(table.case_partner(s)) {
            out.plain.push(Chord {
                keysym,
                modifiers: mods,
            });
        }
        return out;
    }
    let Some(nav) = code_sym else { return out };
    let operator = (0xffaa..=0xffaf).contains(&nav) || nav == 0xff8d;
    if operator {
        // The keysym does not depend on Num Lock; K-6a still leaves the Num Lock-on states
        // alone, so the keypad types normally while Num Lock is on.
        for lock in [Modifiers::empty(), Modifiers::LOCK] {
            out.exact.push(Chord {
                keysym: nav,
                modifiers: mods | lock,
            });
        }
    } else if keypad_digit_keysym(nav).is_some() {
        // Num Lock off only (K-6a, KM-2): with Num Lock on the keypad types digits into the
        // application, so `(KP_7, Mod2)` and the like are never grabbed. Shift does not change
        // the keysym (V-1): `Shift+KP7` is `(KP_Home, Shift)`.
        for lock in [Modifiers::empty(), Modifiers::LOCK] {
            out.exact.push(Chord {
                keysym: nav,
                modifiers: mods | lock,
            });
        }
    } else {
        // What the key types with or without Shift in every configured layout; a letter with
        // Shift types the capital, the digit row its symbol. The lane still matches by keycode.
        let Some(code) = code else { return out };
        let baseline = KeysymTable::us_sym(code, shift).unwrap_or(nav);
        let mut syms = table.syms(code, shift);
        if !syms.contains(&baseline) {
            syms.push(baseline);
        }
        // Caps Lock swaps the case of a letter key (`h` arrives as `H`, `Shift+H` as `h`) and
        // Mutter matches the keysym exactly: grab both cases, so single-letter navigation
        // works with Caps Lock on (the lane matches by keycode and ignores the lock bits).
        let partners: Vec<u32> = syms.iter().filter_map(|s| table.case_partner(*s)).collect();
        for p in partners {
            if !syms.contains(&p) {
                syms.push(p);
            }
        }
        for keysym in syms {
            // Browse mode swallows the unbound keys it shares a keysym with: in browse mode
            // no key is typed text (the fields switch to focus mode, which grabs none of
            // these), and Shift+2 on the Russian layout (a double quote, also typed by
            // Shift+apostrophe on the US layout) must stay a quick-navigation key.
            if keysym != baseline
                && mode != ModeKind::Browse
                && let Some(other) = table.typed_elsewhere(code, shift, keysym)
                && !bound.contains(&(other, shift))
            {
                out.dropped.push(Chord {
                    keysym,
                    modifiers: mods,
                });
                continue;
            }
            out.plain.push(Chord {
                keysym,
                modifiers: mods,
            });
        }
    }
    out
}

/// The command a chord is bound to in a context, by name (tests and learn-mode helpers).
pub fn command_id(name: &str) -> Option<CmdId> {
    CommandTable::get().by_name(name).map(CoreCmd::id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_config::{Presets, load};
    use gorca_input_api::{Chord, KeyRef, ModeKind, StaticResolver, static_keycode};

    pub(super) fn compiled(text: &str) -> Compiled {
        compile(
            &load(Some(text), &Presets::builtin()),
            &PlatformFacts::default(),
            &StaticResolver,
        )
    }

    fn ext_registry() -> ExtCommands {
        use super::super::spec::ContextMask;
        let mut r = ExtCommands::new();
        for (name, local) in [("ext.t.hello", 1), ("ext.t.other", 2)] {
            r.register(ExtCmdSpec {
                name: name.to_owned(),
                ext: "t".to_owned(),
                local,
                help: "h".to_owned(),
                contexts: ContextMask::of(&[ContextName::Focus]),
                max_press: 1,
                interrupts: true,
            })
            .unwrap();
        }
        r.bind(ContextName::Focus, "gorca+alt+f9", "ext.t.hello")
            .unwrap();
        // A default that collides with a chord the user binds elsewhere must lose.
        r.bind(ContextName::Focus, "gorca+f11", "ext.t.other")
            .unwrap();
        r
    }

    fn compiled_ext(text: &str, ext: &ExtCommands) -> Compiled {
        compile_with(
            &load(Some(text), &Presets::builtin()),
            &PlatformFacts::default(),
            &StaticResolver,
            Some(ext),
        )
    }

    #[test]
    fn extension_defaults_merge_without_overriding_the_user_or_the_preset() {
        let ext = ext_registry();
        let c = compiled_ext("", &ext);
        let hello = ext.by_name("ext.t.hello").unwrap().0;
        let b = c
            .keymap
            .lookup(ModeKind::Focus, key(true, Modifiers::MOD1, "f9"), 1)
            .expect("the default chord is bound");
        assert_eq!(b.cmd, hello);
        assert!(b.active);
        assert!(c.diags.is_empty(), "{:?}", c.diags);
        // The user's tombstone for the same chord wins over the extension's default.
        let c = compiled_ext("[keymap.focus]\n\"gorca+alt+f9\" = \"\"\n", &ext);
        assert!(
            c.keymap
                .lookup(ModeKind::Focus, key(true, Modifiers::MOD1, "f9"), 1)
                .is_none()
        );
    }

    #[test]
    fn an_extension_default_never_shadows_a_binding_of_another_context() {
        let ext = ext_registry();
        // The user binds gorca+f11 in `global`; the extension default is in `focus`, which is
        // consulted first, so it would shadow the user's binding. It must not be installed.
        let c = compiled_ext("[keymap.global]\n\"gorca+f11\" = \"speech.stop\"\n", &ext);
        let b = c
            .keymap
            .lookup(ModeKind::Focus, key(true, Modifiers::empty(), "f11"), 1)
            .expect("the user's binding stays");
        assert_eq!(b.cmd, CoreCmd::SpeechStop.id());
    }

    #[test]
    fn two_extensions_claiming_one_chord_first_wins() {
        use super::super::spec::ContextMask;
        let mut r = ExtCommands::new();
        for (name, ext) in [("ext.a.go", "a"), ("ext.b.go", "b")] {
            r.register(ExtCmdSpec {
                name: name.to_owned(),
                ext: ext.to_owned(),
                local: 1,
                help: "h".to_owned(),
                contexts: ContextMask::of(&[ContextName::Focus]),
                max_press: 1,
                interrupts: true,
            })
            .unwrap();
            r.bind(ContextName::Focus, "gorca+f8", name).unwrap();
        }
        let c = compiled_ext("", &r);
        let first = r.by_name("ext.a.go").unwrap().0;
        assert_eq!(
            c.keymap
                .lookup(ModeKind::Focus, key(true, Modifiers::empty(), "f8"), 1)
                .map(|b| b.cmd),
            Some(first)
        );
    }

    #[test]
    fn users_bind_extension_commands_by_name_and_typos_get_a_suggestion() {
        let ext = ext_registry();
        let c = compiled_ext("[keymap.focus]\n\"gorca+f10\" = \"ext.t.other\"\n", &ext);
        let other = ext.by_name("ext.t.other").unwrap().0;
        assert_eq!(
            c.keymap
                .lookup(ModeKind::Focus, key(true, Modifiers::empty(), "f10"), 1)
                .map(|b| b.cmd),
            Some(other)
        );
        let c = compiled_ext("[keymap.focus]\n\"gorca+f10\" = \"ext.t.helo\"\n", &ext);
        let text = c.diags.iter().map(ToString::to_string).collect::<String>();
        assert!(text.contains("ext.t.hello"), "{text}");
        // Not in this context.
        let c = compiled_ext("[keymap.review]\n\"gorca+f10\" = \"ext.t.hello\"\n", &ext);
        assert!(!c.diags.is_empty());
    }

    fn key(gorca: bool, mods: Modifiers, name: &str) -> ChordKey {
        ChordKey {
            mods: mods
                | if gorca {
                    Modifiers::GORCA
                } else {
                    Modifiers::empty()
                },
            key: KeyRef::Code(static_keycode(name).unwrap()),
        }
    }

    /// Every shipped preset maps to commands without a single diagnostic.
    #[test]
    fn every_preset_compiles_clean() {
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let c = compiled(&format!(
                    "[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n"
                ));
                assert!(c.diags.is_empty(), "{preset} {layout}: {:?}", c.diags);
                assert!(c.keymap.len() > 100);
            }
        }
    }

    /// Ctrl+C and the other clipboard and undo shortcuts of applications are never grabbed, in
    /// any mode, preset, layout or keyboard layout (a Cyrillic keysym included): the grab set
    /// would swallow them before the application sees them. Ctrl alone is never a grabbed
    /// modifier either (it is only watched for "stop speech"). Learn mode (`grab_all`) is the
    /// one deliberate exception and is not a chord set.
    #[test]
    fn app_clipboard_shortcuts_are_never_grabbed_and_ctrl_is_not_a_grab_modifier() {
        let keys = ["c", "x", "v", "z", "y", "insert", "delete"];
        let table = us_ru();
        let mut protected: Vec<u32> = Vec::new();
        for name in keys {
            let code = static_keycode(name).expect(name);
            for shift in [false, true] {
                protected.extend(table.syms(code, shift));
                protected.extend(KeysymTable::us_sym(code, shift));
            }
        }
        // The Russian layout types Cyrillic on the C and V keys (es, em): the keysym tables of
        // a real session do, so cover them explicitly as well.
        for (code, lower, upper) in [(46, 0x6d3, 0x6f3), (47, 0x6d7, 0x6f7)] {
            let mut t = KeysymTable::us();
            t.insert(code, false, lower);
            t.insert(code, true, upper);
            for shift in [false, true] {
                protected.extend(t.syms(code, shift));
            }
        }
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let c = compiled(&format!(
                    "[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n"
                ));
                let loaded = load(
                    Some(&format!(
                        "[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n"
                    )),
                    &Presets::builtin(),
                );
                let (mods, _) = gorca_modifiers(&loaded.settings, &PlatformFacts::default());
                // Control_L, Control_R
                assert!(
                    !mods.iter().any(|m| matches!(*m, 0xffe3 | 0xffe4)),
                    "Ctrl must not be a gorca modifier: {mods:x?}"
                );
                for mode in [ModeKind::Focus, ModeKind::Review, ModeKind::Browse] {
                    // Ctrl+C in Browse is the runtime-gated `browse.copy` (VirtualCopy); every
                    // other chord is always-on and must never take an application shortcut.
                    let g = grabs_where(&c.keymap, mode, &table, |b| gate_of(b).is_none());
                    for ch in g.plain.iter().chain(g.exact.iter()) {
                        let m = ch.modifiers.without_locks();
                        let ctrl_only = m.contains(Modifiers::CONTROL)
                            && !m.intersects(Modifiers::MOD1 | Modifiers::MOD4);
                        assert!(
                            !(ctrl_only && protected.contains(&ch.keysym)),
                            "{preset} {layout} {mode:?}: grabs {:#x} with {m:?}, an application \
                             shortcut",
                            ch.keysym
                        );
                    }
                }
                // The only gated application shortcut is Ctrl+C for virtual copy, in Browse.
                for mode in [ModeKind::Focus, ModeKind::Review, ModeKind::Browse] {
                    let (plain, exact) =
                        gated_chord_grabs(&c.keymap, mode, &table, RuntimeGate::VirtualCopy);
                    if mode == ModeKind::Browse {
                        assert!(!plain.is_empty() || !exact.is_empty(), "{preset} {layout}");
                        for ch in plain.iter().chain(exact.iter()) {
                            let m = ch.modifiers.without_locks();
                            assert!(m.contains(Modifiers::CONTROL), "{preset}: {ch:?}");
                            assert!(
                                protected.contains(&ch.keysym),
                                "{preset}: unexpected gated keysym {:#x}",
                                ch.keysym
                            );
                        }
                    } else {
                        assert!(
                            plain.is_empty() && exact.is_empty(),
                            "{preset} {layout} {mode:?}"
                        );
                    }
                }
            }
        }
    }

    /// The preset oracle (docs/design/modes.md 5): both presets bind every M1 command that has a
    /// chord in the source screen reader. Watched gestures (stop, pause) have none.
    #[test]
    fn presets_bind_every_m1_chord_command() {
        // `profiles.suspend` is unbound by design (ADR-0016 section 2.5a): a command-list item.
        let chordless = [
            CoreCmd::SpeechStop,
            CoreCmd::SpeechPauseToggle,
            CoreCmd::ProfilesSuspend,
            // ADR-0034 §2.2: Return and Shift+Return are reserved fixed keys, not table chords;
            // these two commands exist for the command list and for extra user bindings.
            CoreCmd::ChooserActivate,
            CoreCmd::ChooserActivateSecondary,
        ];
        let direct = [
            CoreCmd::SpeechRateUp,
            CoreCmd::SpeechRateDown,
            CoreCmd::SpeechPitchUp,
            CoreCmd::SpeechPitchDown,
            CoreCmd::SpeechVolumeUp,
            CoreCmd::SpeechVolumeDown,
        ];
        for text in ["", "[keyboard]\npreset=\"orca\"\n"] {
            let l = load(Some(text), &Presets::builtin());
            let bound: std::collections::HashSet<&str> =
                l.keymap.bound().map(|(_, _, c)| c).collect();
            for cmd in CoreCmd::ALL {
                if !cmd.is_implemented() || chordless.contains(&cmd) {
                    continue;
                }
                if direct.contains(&cmd)
                    || (text.contains("orca") && cmd.name().starts_with("speech.ring_"))
                {
                    // Unbound in the presets by design (modes.md 4.2, 5).
                    assert!(!bound.contains(cmd.name()), "{}", cmd.name());
                    continue;
                }
                // Commands the source screen reader has no chord for (modes.md 4.3, 5): NVDA has
                // no review toggle, Orca has no mode switch, focus move or flow moves.
                // M3: both source readers read the character, word and line under the caret
                // with the review keys, so the `text.say_*` and `text.spell_*` commands have no
                // chord of their own; Orca has no punctuation cycle or current-line chord either.
                if cmd.name().starts_with("text.say_c")
                    || cmd.name().starts_with("text.say_w")
                    || cmd.name().starts_with("text.say_l")
                    || cmd.name().starts_with("text.spell_")
                {
                    continue;
                }
                let by_design: &[&str] = if text.contains("orca") {
                    &[
                        "info.current_line",
                        "speech.punctuation_cycle",
                        "review.simple_toggle",
                        "review.mode_next",
                        "review.mode_prev",
                        "review.to_focus",
                        "review.move_focus",
                        "review.start_of_line",
                        "object.next_in_flow",
                        "object.prev_in_flow",
                        // Orca has no key for frames.
                        "quicknav.next.frame",
                        "quicknav.prev.frame",
                        // Neither source reader binds articles by default.
                        "quicknav.next.article",
                        "quicknav.prev.article",
                        // NVDA-only browse keys: Orca has no virtual buffer (spec D-10).
                        "quicknav.next.not_link_block",
                        "quicknav.prev.not_link_block",
                        "quicknav.next.annotation",
                        "quicknav.prev.annotation",
                        "quicknav.next.error",
                        "quicknav.prev.error",
                        "quicknav.next.paragraph",
                        "quicknav.prev.paragraph",
                        "browse.container_start",
                        "browse.container_end",
                        "browse.single_letter_toggle",
                        "browse.cursor_next_paragraph",
                        "browse.cursor_prev_paragraph",
                        "browse.cursor_next_sentence",
                        "browse.cursor_prev_sentence",
                        "browse.select_next_char",
                        "browse.select_prev_char",
                        "browse.select_next_word",
                        "browse.select_prev_word",
                        "browse.select_next_line",
                        "browse.select_prev_line",
                        "browse.select_line_start",
                        "browse.select_line_end",
                        "browse.select_top",
                        "browse.select_bottom",
                        "browse.select_page_up",
                        "browse.select_page_down",
                        "browse.select_all",
                        // Orca leaves Tab to the application and has no native selection mode.
                        "browse.tab_next",
                        "browse.tab_prev",
                        "browse.native_selection_toggle",
                        // S-9a: Orca has no copy-last or clipboard-read chord (NVDA binds
                        // gorca+ctrl+x and gorca+c).
                        "speech.copy_last",
                        "info.clipboard",
                        // S-8: the elements list has no Orca chord (NVDA binds gorca+F7).
                        "browse.elements_list",
                        // Orca presets have no find chords (their find stays a command-list
                        // item); NVDA binds gorca+Ctrl+F and F3.
                        "browse.find",
                        "browse.find_next",
                        "browse.find_prev",
                        // Orca moves cell by cell and reads a row or a column; it has no
                        // first/last row or column and no say-all of a row.
                        "table.first_row",
                        "table.last_row",
                        "table.first_column",
                        "table.last_column",
                        "table.say_all_row",
                        "table.say_all_column",
                        // Block C quick nav categories ship unbound in the Orca presets.
                        "quicknav.next.slider",
                        "quicknav.prev.slider",
                        "quicknav.next.grouping",
                        "quicknav.prev.grouping",
                        "quicknav.next.tab",
                        "quicknav.prev.tab",
                        "quicknav.next.figure",
                        "quicknav.prev.figure",
                        "quicknav.next.menu_item",
                        "quicknav.prev.menu_item",
                        "quicknav.next.toggle_button",
                        "quicknav.prev.toggle_button",
                        "quicknav.next.progress_bar",
                        "quicknav.prev.progress_bar",
                        "quicknav.next.math",
                        "quicknav.prev.math",
                        "quicknav.next.live_region",
                        "quicknav.prev.live_region",
                        "quicknav.next.last_live_region",
                        "quicknav.prev.last_live_region",
                        "quicknav.next.same_style",
                        "quicknav.prev.same_style",
                        "quicknav.next.different_style",
                        "quicknav.prev.different_style",
                        "quicknav.next.reference",
                        "quicknav.prev.reference",
                        "quicknav.next.heading7",
                        "quicknav.prev.heading7",
                        "quicknav.next.heading8",
                        "quicknav.prev.heading8",
                        "quicknav.next.heading9",
                        "quicknav.prev.heading9",
                        "info.focus_shortcut",
                        "info.link_destination",
                        "info.details",
                        "gorca.quit",
                        "browse.refresh",
                    ]
                } else {
                    &[
                        "review.simple_toggle",
                        "review.toggle",
                        "quicknav.next.article",
                        "quicknav.prev.article",
                        // Block C quick nav categories fit the NVDA base keys; they ship unbound.
                        "quicknav.next.slider",
                        "quicknav.prev.slider",
                        "quicknav.next.grouping",
                        "quicknav.prev.grouping",
                        "quicknav.next.tab",
                        "quicknav.prev.tab",
                        "quicknav.next.figure",
                        "quicknav.prev.figure",
                        "quicknav.next.menu_item",
                        "quicknav.prev.menu_item",
                        "quicknav.next.toggle_button",
                        "quicknav.prev.toggle_button",
                        "quicknav.next.progress_bar",
                        "quicknav.prev.progress_bar",
                        "quicknav.next.math",
                        "quicknav.prev.math",
                        "quicknav.next.live_region",
                        "quicknav.prev.live_region",
                        "quicknav.next.last_live_region",
                        "quicknav.prev.last_live_region",
                        "quicknav.next.same_style",
                        "quicknav.prev.same_style",
                        "quicknav.next.different_style",
                        "quicknav.prev.different_style",
                        "quicknav.next.reference",
                        "quicknav.prev.reference",
                    ]
                };
                // ADR-0025 QM-1: the middle click and the Orca-style item clicks ship unbound.
                let mouse_unbound = [
                    "mouse.middle_click",
                    "mouse.left_click_item",
                    "mouse.right_click_item",
                    // ADR-0030 section 2.5: the position and list-count quick toggles ship unbound.
                    "report.position_cycle",
                    "report.list_item_count_toggle",
                    // M11: the report quick toggles ship unbound (ADR-0013 section 2.7).
                    "report.restart_toggle",
                    "report.safe_mode_toggle",
                    "report.diagnostics_toggle",
                    // M13 (ADR-0017 section 2.8): the dictionaries toggle and the indentation
                    // and progress cycles ship unbound; they are command-list items.
                    "speech.dictionaries_toggle",
                    "report.indentation_cycle",
                    "report.progress_cycle",
                    // ADR-0028 §2.2.1: the virtual-action commands ship unbound by default.
                    "vactions.primary",
                    "report.virtual_buttons_toggle",
                    "report.synthetic_structure_toggle",
                    // ADR-0034 §2.2: these list commands ship unbound in all four presets and
                    // are listed in the command list.
                    "speech.history_list",
                    "find.history_list",
                    // ADR-0034 §2.8 / ADR-0035 §2.7: the new report quick toggles ship unbound
                    // like the existing ones.
                    "report.chooser_status_toggle",
                    "report.chooser_timeout_toggle",
                    "report.find_wrap_toggle",
                    "report.find_count_toggle",
                    "report.review_follows_toggle",
                    "report.review_marks_toggle",
                    // S-9a: `browse.copy_as_text` ships unbound in every preset (command list).
                    "browse.copy_as_text",
                    // M21: surface stepping ships unbound in every preset (command list).
                    "review.next_surface",
                    "review.prev_surface",
                    // ADR-0039 §7 report quick toggles ship unbound by default.
                    "report.suggestions_adaptive_toggle",
                    "report.map_fallback_toggle",
                    "report.map_partial_toggle",
                    "report.experience_reset_toggle",
                    "report.experience_unavailable_toggle",
                    "report.map_cell_toggle",
                    // ADR-0012 §2.9: reset and status are explicit CLI/chooser entry points;
                    // `onboarding.start` is bound in focus/browse/review.
                    "onboarding.reset",
                    "onboarding.status",
                ];
                if by_design.contains(&cmd.name()) || mouse_unbound.contains(&cmd.name()) {
                    continue;
                }
                assert!(
                    bound.contains(cmd.name()),
                    "{} unbound in {text:?}",
                    cmd.name()
                );
            }
        }
    }

    /// Owner-approved quick-access defaults (2026-12-25): every preset binds the feature
    /// commands in their allowed contexts, with no duplicate or invalid bindings.
    #[test]
    fn presets_bind_quick_access_commands_in_allowed_contexts() {
        use gorca_config::ContextName;
        let focus = [
            ("gorca+alt+c", "info.coverage"),
            ("gorca+alt+l", "browse.coverage_list"),
            ("gorca+alt+a", "browse.coverage_alternative"),
            ("gorca+alt+r", "browse.related"),
            ("gorca+alt+s", "info.suggestions"),
            ("gorca+alt+e", "browse.experience_map"),
            ("gorca+alt+g", "browse.gist"),
            ("gorca+alt+n", "notifications.list"),
            ("gorca+alt+h", "input.command_list"),
            ("gorca+alt+o", "onboarding.start"),
            ("gorca+alt+x", "experience.reset"),
            ("gorca+alt+shift+m", "map.open"),
            ("gorca+alt+shift+s", "map.source"),
        ];
        let browse = [
            ("gorca+alt+c", "info.coverage"),
            ("gorca+alt+l", "browse.coverage_list"),
            ("gorca+alt+a", "browse.coverage_alternative"),
            ("gorca+alt+r", "browse.related"),
            ("gorca+alt+m", "browse.map"),
            ("gorca+alt+s", "info.suggestions"),
            ("gorca+alt+e", "browse.experience_map"),
            ("gorca+alt+g", "browse.gist"),
            ("gorca+alt+n", "notifications.list"),
            ("gorca+alt+h", "input.command_list"),
            ("gorca+alt+o", "onboarding.start"),
            ("gorca+alt+x", "experience.reset"),
            ("gorca+alt+shift+m", "map.open"),
            ("gorca+alt+shift+s", "map.source"),
        ];
        let review = browse;
        let map = [("q", "map.exit"), ("gorca+alt+shift+m", "map.exit")];
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
                let l = load(Some(&text), &Presets::builtin());
                assert!(
                    l.diags.is_empty(),
                    "{preset}/{layout}: duplicate or invalid binding: {:?}",
                    l.diags
                );
                let c = compiled(&text);
                assert!(
                    c.diags.is_empty(),
                    "{preset}/{layout}: invalid command or context: {:?}",
                    c.diags
                );
                let check = |ctx: ContextName, want: &[(&str, &str)]| {
                    let table = l.keymap.table(ctx).unwrap_or_else(|| panic!("{ctx:?}"));
                    for (chord, cmd) in want {
                        let spec = gorca_config::ChordSpec::parse(chord).expect(chord);
                        assert_eq!(
                            table.get(&spec).and_then(|b| b.as_deref()),
                            Some(*cmd),
                            "{preset}/{layout} {ctx:?} {chord}"
                        );
                    }
                };
                check(ContextName::Focus, &focus);
                check(ContextName::Browse, &browse);
                check(ContextName::Review, &review);
                check(ContextName::Map, &map);
                // browse.map is not allowed in focus; it must not appear there.
                let focus_table = l.keymap.table(ContextName::Focus).unwrap();
                let m = gorca_config::ChordSpec::parse("gorca+alt+m").unwrap();
                assert!(!focus_table.contains_key(&m) || focus_table[&m].is_none());
                // The actions menu and hint cycle are bound in every preset without duplicates.
                let g = l.keymap.table(ContextName::Global).unwrap();
                let hint = gorca_config::ChordSpec::parse("gorca+ctrl+shift+a").unwrap();
                assert_eq!(
                    g.get(&hint).and_then(|b| b.as_deref()),
                    Some("report.actions_hint_cycle"),
                    "{preset}/{layout}"
                );
                let menu_chord = if preset == "nvda" && layout == "laptop" {
                    "gorca+ctrl+alt+a"
                } else {
                    "gorca+shift+a"
                };
                let menu = gorca_config::ChordSpec::parse(menu_chord).unwrap();
                assert_eq!(
                    g.get(&menu).and_then(|b| b.as_deref()),
                    Some("vactions.menu"),
                    "{preset}/{layout}"
                );
            }
        }
    }

    #[test]
    fn nvda_desktop_where_am_i_is_gorca_tab_and_m7_info_commands_are_active() {
        let c = compiled("");
        let b = c
            .keymap
            .lookup(ModeKind::Focus, key(true, Modifiers::empty(), "tab"), 1)
            .unwrap();
        assert_eq!(b.cmd, CoreCmd::InfoWhereAmI.id());
        assert!(b.active);
        let implemented = c
            .keymap
            .lookup(ModeKind::Focus, key(true, Modifiers::empty(), "b"), 1)
            .unwrap();
        assert_eq!(implemented.cmd, CoreCmd::InfoReadWindow.id());
        assert!(implemented.active, "M21: read window is implemented");
        let shortcut = c
            .keymap
            .lookup(ModeKind::Focus, key(false, Modifiers::SHIFT, "kp_down"), 1)
            .unwrap();
        assert_eq!(shortcut.cmd, CoreCmd::InfoFocusShortcut.id());
        assert!(
            shortcut.active,
            "M7: the focus-shortcut command is implemented"
        );
        // Only implemented chords are grabbed (K-1).
        assert!(
            c.keymap
                .active_chords(ModeKind::Focus)
                .iter()
                .all(|(_, _, b)| b.active)
        );
    }

    #[test]
    fn user_bindings_unknown_names_and_wrong_contexts_are_diagnosed() {
        let c = compiled(
            "[keymap.global]\n\"gorca+w\" = \"info.window_titel\"\n\"gorca+u\" = \"quicknav.next.heading\"\n\"gorca+F9\" = \"info.time_date\"\n",
        );
        assert_eq!(c.diags.len(), 2, "{:?}", c.diags);
        assert!(
            c.diags[0]
                .to_string()
                .contains("did you mean `info.window_title`")
                || c.diags[1]
                    .to_string()
                    .contains("did you mean `info.window_title`")
        );
        let b = c
            .keymap
            .lookup(ModeKind::Focus, key(true, Modifiers::empty(), "f9"), 1)
            .unwrap();
        assert_eq!(b.cmd, CoreCmd::InfoTimeDate.id());
    }

    #[test]
    fn caps_lock_is_dropped_when_it_switches_the_layout() {
        let l = load(None, &Presets::builtin());
        let (mods, dropped) = gorca_modifiers(&l.settings, &PlatformFacts::default());
        assert_eq!(mods, vec![sym::INSERT, sym::KP_INSERT, sym::CAPS_LOCK]);
        assert!(!dropped);
        let facts = PlatformFacts {
            xkb_options: "ctrl:nocaps, grp:caps_toggle".into(),
            ..PlatformFacts::default()
        };
        let (mods, dropped) = gorca_modifiers(&l.settings, &facts);
        assert_eq!(mods, vec![sym::INSERT, sym::KP_INSERT]);
        assert!(dropped);
        // The guard can be switched off.
        let l2 = load(
            Some("[keyboard]\ncaps_lock_layout_guard = false\n"),
            &Presets::builtin(),
        );
        assert_eq!(gorca_modifiers(&l2.settings, &facts).0.len(), 3);
        // Caps remapped to something else is no gorca key either.
        let remap = PlatformFacts {
            xkb_options: "caps:ctrl_modifier".into(),
            ..PlatformFacts::default()
        };
        assert!(remap.caps_switches_layout());
        assert!(
            PlatformFacts {
                xkb_options: "ctrl:nocaps".into(),
                ..PlatformFacts::default()
            }
            .caps_switches_layout()
        );
        assert!(
            !PlatformFacts {
                xkb_options: "lv3:ralt_switch".into(),
                ..PlatformFacts::default()
            }
            .caps_switches_layout()
        );
    }

    #[test]
    fn shift_tap_pause_is_disabled_by_shift_layout_toggles() {
        let s = Settings::default();
        assert!(lane_settings(&s, &PlatformFacts::default()).pause_speech_on_shift);
        let facts = PlatformFacts {
            xkb_options: "grp:shifts_toggle".into(),
            ..PlatformFacts::default()
        };
        assert!(!lane_settings(&s, &facts).pause_speech_on_shift);
        let alt = PlatformFacts {
            xkb_options: "grp:alt_shift_toggle".into(),
            ..PlatformFacts::default()
        };
        assert!(lane_settings(&s, &alt).pause_speech_on_shift);
    }

    fn grabs(text: &str) -> (Vec<Chord>, Vec<Chord>) {
        let c = compiled(text);
        chord_grabs(&c.keymap, ModeKind::Focus, &KeysymTable::us())
    }

    const KP_HOME: u32 = 0xff95;
    const KP_7: u32 = 0xffb7;
    const KP_UP: u32 = 0xff97;
    const KP_8: u32 = 0xffb8;
    const KP_ADD: u32 = 0xffab;

    fn has(set: &[Chord], keysym: u32, mods: Modifiers) -> bool {
        set.contains(&Chord {
            keysym,
            modifiers: mods,
        })
    }

    /// V-1 (2026-10-14): Shift does not change a keypad keysym; Num Lock does. Mutter matches the
    /// exact keysym and state. F-1 (review): only the Num Lock off pairs are grabbed, so the digits
    /// reach applications while Num Lock is on (K-6a, KM-2).
    #[test]
    fn desktop_keypad_review_keys_are_grabbed_for_num_lock_off_only() {
        let (plain, exact) = grabs("");
        // KP7 = review.prev_line.
        assert!(has(&exact, KP_HOME, Modifiers::empty()));
        assert!(has(&exact, KP_HOME, Modifiers::LOCK));
        // Shift+KP7 = review.top: KP_Home with Shift.
        assert!(has(&exact, KP_HOME, Modifiers::SHIFT));
        // F-1: nothing with Num Lock on (Mod2) is grabbed, whatever the keysym.
        assert!(
            !exact.iter().any(|c| c.modifiers.contains(Modifiers::MOD2)),
            "Num Lock on must type digits: {exact:?}"
        );
        assert!(!exact.iter().any(|c| c.keysym == KP_7 || c.keysym == KP_8));
        assert!(has(&exact, KP_UP, Modifiers::empty()));
        // M4b: KP_Add is review.say_all, grabbed with Num Lock off only.
        assert!(has(&exact, KP_ADD, Modifiers::empty()));
        // gorca chords need no grab of their own.
        assert!(plain.is_empty(), "{plain:?}");
    }

    /// F-1 end to end through the Mutter model: with Num Lock on, `KP7` is `(KP_7, Mod2)`, which is
    /// not grabbed, so it is not swallowed and reaches the application; with Num Lock off it is
    /// grabbed.
    #[test]
    fn a_digit_typed_with_num_lock_on_reaches_the_application() {
        use gorca_input_api::{Ev, Replica};
        let (plain, exact) = grabs("");
        let mut set = gorca_input_api::GrabSet::default();
        set.chords.extend(plain);
        set.exact.extend(exact);
        let ev = |keysym, state: Modifiers| Ev {
            keysym,
            pressed: true,
            repeat: false,
            state,
            time_ms: 1_000,
        };
        let mut r = Replica::default();
        assert!(
            !r.step(&ev(KP_7, Modifiers::MOD2), &set, false).swallowed,
            "the digit reaches the app"
        );
        assert!(
            !r.step(
                &ev(KP_HOME, Modifiers::SHIFT | Modifiers::MOD2),
                &set,
                false
            )
            .swallowed,
            "Home reaches the app"
        );
        let mut r = Replica::default();
        assert!(
            r.step(&ev(KP_HOME, Modifiers::empty()), &set, false)
                .swallowed
        );
    }

    #[test]
    fn the_wire_form_of_a_keypad_chord_has_only_num_lock_off_pairs() {
        let (plain, exact) = grabs("");
        let mut set = gorca_input_api::GrabSet::default();
        set.chords.extend(plain);
        set.exact.extend(exact);
        let (_, strokes) = set.to_wire();
        let shift = Modifiers::SHIFT.bits();
        let mod2 = Modifiers::MOD2.bits();
        assert!(strokes.contains(&(KP_HOME, 0)));
        assert!(strokes.contains(&(KP_HOME, shift)));
        assert!(
            !strokes.iter().any(|(_, m)| m & mod2 != 0),
            "no Num Lock on grab on the wire"
        );
        assert!(set.contains(KP_HOME, Modifiers::empty()));
        assert!(
            !set.contains(KP_7, Modifiers::MOD2),
            "KP_7 with Num Lock on is the app's"
        );
    }

    /// F-6: a held review key keeps moving; the lane only runs repeats of `repeatable` commands.
    #[test]
    fn held_review_moves_repeat_and_one_shot_commands_do_not() {
        let c = compiled("");
        let b = c
            .keymap
            .lookup(
                ModeKind::Focus,
                key(false, Modifiers::empty(), "kp_prior"),
                1,
            )
            .unwrap();
        assert_eq!(b.cmd, CoreCmd::ReviewNextLine.id());
        assert!(b.repeatable && b.active);
        let top = c
            .keymap
            .lookup(ModeKind::Focus, key(false, Modifiers::SHIFT, "kp_prior"), 1)
            .unwrap();
        assert!(!top.repeatable, "review.bottom is one-shot");
        assert!(!CoreCmd::ObjectCurrent.repeatable());
        assert!(!CoreCmd::ReviewActivate.repeatable());
    }

    #[test]
    fn laptop_layouts_and_gorca_chords_grab_nothing_extra() {
        let (plain, exact) = grabs("[keyboard]\nlayout=\"laptop\"\n");
        assert!(plain.is_empty() && exact.is_empty());
    }

    #[test]
    fn the_orca_desktop_preset_grabs_its_bare_keypad_keys() {
        let (_, exact) = grabs("[keyboard]\npreset=\"orca\"\n");
        // review.toggle is KP_Subtract; KP_Home is review.prev_line.
        assert!(exact.iter().any(|c| c.keysym == KP_HOME));
    }

    const KP_DIVIDE: u32 = 0xffaf;
    const KP_MULTIPLY: u32 = 0xffaa;

    fn gated(text: &str) -> (Vec<Chord>, Vec<Chord>) {
        let c = compiled(text);
        gated_chord_grabs(
            &c.keymap,
            ModeKind::Focus,
            &KeysymTable::us(),
            RuntimeGate::Pointer,
        )
    }

    #[test]
    fn desktop_presets_gate_the_keypad_mouse_chords_num_lock_off_only() {
        for preset in ["nvda", "orca"] {
            let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"desktop\"\n");
            let (plain, exact) = gated(&text);
            assert!(plain.is_empty(), "{preset}: keypad chords are exact");
            // KP_Divide and KP_Multiply, plain and with Shift, each with and without Caps Lock.
            let mut want: Vec<(u32, Modifiers)> = Vec::new();
            for sym in [KP_DIVIDE, KP_MULTIPLY] {
                for m in [Modifiers::empty(), Modifiers::SHIFT] {
                    for lock in [Modifiers::empty(), Modifiers::LOCK] {
                        want.push((sym, m | lock));
                    }
                }
            }
            for (sym, m) in &want {
                assert!(
                    exact.iter().any(|c| c.keysym == *sym && c.modifiers == *m),
                    "{preset}: missing {sym:#x} {m:?}"
                );
            }
            assert_eq!(exact.len(), want.len(), "{preset}: {exact:?}");
            // RG-3: never a Num Lock (Mod2) variant, so with Num Lock on the keypad types.
            assert!(
                exact.iter().all(|c| !c.modifiers.contains(Modifiers::MOD2)),
                "{preset}: no Num Lock variant is grabbed"
            );
            // The ordinary grab set must not contain them: they are grabbed only while the gate is open.
            let c = compiled(&text);
            let (_, always) = chord_grabs(&c.keymap, ModeKind::Focus, &KeysymTable::us());
            assert!(
                always
                    .iter()
                    .all(|c| c.keysym != KP_DIVIDE && c.keysym != KP_MULTIPLY),
                "{preset}: gated chords leaked into the always-on set"
            );
            let (qn, _) = browse_grabs(&c.keymap, &KeysymTable::us());
            assert!(
                qn.iter()
                    .all(|c| c.keysym != KP_DIVIDE && c.keysym != KP_MULTIPLY)
            );
        }
    }

    #[test]
    fn laptop_presets_have_no_gated_grab() {
        for preset in ["nvda", "orca"] {
            let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"laptop\"\n");
            let (plain, exact) = gated(&text);
            assert!(
                plain.is_empty() && exact.is_empty(),
                "{preset}: gorca+ chords need no grab (KM-4)"
            );
        }
    }

    #[test]
    fn every_gated_command_is_a_mouse_or_copy_command_and_presets_bind_them_conflict_free() {
        for c in CoreCmd::ALL {
            match c.spec().gate {
                Some(RuntimeGate::Pointer) => {
                    assert!(c.name().starts_with("mouse."), "{}", c.name());
                    assert!(c.is_implemented());
                }
                Some(RuntimeGate::VirtualCopy) => {
                    assert_eq!(c.name(), "browse.copy");
                    assert!(c.is_implemented());
                }
                Some(RuntimeGate::Preview) => {
                    assert!(
                        c.name().starts_with("info.coverage")
                            || c.name().starts_with("browse.coverage")
                    );
                    assert!(c.is_implemented());
                }
                Some(RuntimeGate::Related | RuntimeGate::Summaries) => {
                    assert!(matches!(c.name(), "browse.related" | "browse.gist"));
                }
                Some(RuntimeGate::ExperienceMap) => {
                    assert_eq!(c.name(), "browse.experience_map");
                }
                Some(RuntimeGate::Map) => {
                    assert_eq!(c.name(), "browse.map");
                }
                None => {}
            }
        }
        // Loading each preset reports no diagnostic (no duplicate or unknown chord, KC checks).
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
                let c = compiled(&text);
                assert!(c.diags.is_empty(), "{preset}/{layout}: {:?}", c.diags);
            }
        }
    }

    #[test]
    fn explicit_press_counts_are_compiled() {
        let c = compiled("[keyboard]\npreset=\"orca\"\n");
        let k = ChordKey {
            mods: Modifiers::GORCA,
            key: KeyRef::Code(static_keycode("kp_enter").unwrap()),
        };
        assert_eq!(
            c.keymap.lookup(ModeKind::Focus, k, 1).unwrap().cmd,
            CoreCmd::InfoWindowTitle.id()
        );
        assert_eq!(
            c.keymap.lookup(ModeKind::Focus, k, 2).unwrap().cmd,
            CoreCmd::InfoStatusBar.id()
        );
    }

    #[test]
    fn browse_grabs_cover_letters_shifted_digits_and_leave_escape_to_focus_mode() {
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let (plain, _exact) = browse_grabs(&c.keymap, &KeysymTable::us());
        let has =
            |sym: u32, m: Modifiers| plain.iter().any(|ch| ch.keysym == sym && ch.modifiers == m);
        assert!(has(0x68, Modifiers::empty()), "h");
        assert!(has(0x48, Modifiers::SHIFT), "Shift+h arrives as H");
        assert!(has(0x32, Modifiers::empty()), "2");
        assert!(has(0x40, Modifiers::SHIFT), "Shift+2 arrives as @");
        assert!(has(0xff54, Modifiers::empty()), "Down");
        assert!(
            has(0xff54, Modifiers::CONTROL) || has(0xff53, Modifiers::CONTROL),
            "Ctrl+arrows"
        );
        assert!(
            !has(0xff1b, Modifiers::empty()),
            "Escape only in focus mode"
        );
        assert!(
            escape_grabs(&c.keymap, &KeysymTable::us())
                .iter()
                .any(|ch| ch.keysym == 0xff1b && ch.modifiers.is_empty())
        );
    }

    /// A table as libxkbcommon would build it for `us` + `ru` (the letters of the home rows and
    /// the digit row that the tests need).
    pub(super) fn us_ru() -> KeysymTable {
        let mut t = KeysymTable::us();
        // Physical H, J, K: Cyrillic er, o, el and their capitals.
        for (code, lower, upper) in [(43, 0x6d2, 0x6f2), (44, 0x6cf, 0x6ef), (45, 0x6cc, 0x6ec)] {
            t.insert(code, false, lower);
            t.insert(code, true, upper);
        }
        // Russian Shift+6 types a colon, Shift+4 a semicolon.
        t.insert(15, true, 0x3a);
        t.insert(13, true, 0x3b);
        for (lower, upper) in [(0x6d2, 0x6f2), (0x6cf, 0x6ef), (0x6cc, 0x6ec)] {
            t.insert_case_pair(lower, upper);
        }
        t
    }

    /// The browse grab set as Mutter would see it: `SetKeyGrabs` with the compiled chords.
    fn browse_set(table: &KeysymTable) -> gorca_input_api::GrabSet {
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let (plain, exact) = browse_grabs(&c.keymap, table);
        let mut set = gorca_input_api::GrabSet::default();
        set.modifiers.extend([sym::INSERT, sym::KP_INSERT]);
        set.chords.extend(plain);
        set.exact.extend(exact);
        set
    }

    fn swallowed(set: &gorca_input_api::GrabSet, keysym: u32, state: Modifiers) -> bool {
        use gorca_input_api::{Ev, Replica};
        let ev = Ev {
            keysym,
            pressed: true,
            repeat: false,
            state,
            time_ms: 1_000,
        };
        // Mutter's exact-match rule on the wire form, not only the lane's lock-blind lookup.
        let (_, strokes) = set.to_wire();
        let wire = strokes.contains(&(keysym, state.bits()));
        assert_eq!(
            wire,
            Replica::default().step(&ev, set, false).swallowed,
            "the model and the wire form agree on {keysym:#x} {state:?}"
        );
        wire
    }

    /// Caps Lock on: XKB types `H` for the bare key and `h` for Shift+H, and Mutter matches the
    /// keysym exactly, so the quick-navigation grab needs both cases (NVDA parity: Caps Lock is
    /// not Shift for single-letter commands).
    #[test]
    fn caps_lock_does_not_break_the_single_letter_quick_navigation_grabs() {
        let set = browse_set(&KeysymTable::us());
        let lock = Modifiers::LOCK;
        for (what, keysym, state) in [
            ("h", 0x68, Modifiers::empty()),
            ("Shift+h", 0x48, Modifiers::SHIFT),
            ("h, Caps Lock", 0x48, lock),
            ("Shift+h, Caps Lock", 0x68, Modifiers::SHIFT | lock),
            ("h, Num Lock and Caps Lock", 0x48, lock | Modifiers::MOD2),
            ("e, Caps Lock", 0x45, lock),
            ("Shift+e, Caps Lock", 0x65, Modifiers::SHIFT | lock),
        ] {
            assert!(swallowed(&set, keysym, state), "{what} is a grabbed key");
        }
        // Keys without case are unchanged by Caps Lock.
        assert!(swallowed(&set, 0x32, lock), "2 with Caps Lock");
        assert!(swallowed(&set, 0x40, Modifiers::SHIFT | lock), "Shift+2");
    }

    /// Caps Lock is not Shift: through the lane, over the Browse grab set and the real keymap, `H`
    /// with the lock goes to the next heading and `Shift+H` (arriving as lower case `h`) to the
    /// previous one, exactly as with the lock off.
    #[test]
    fn caps_lock_does_not_invert_the_quick_navigation_direction() {
        use gorca_input_api::{GrabView, KeyClass, LaneLinks};
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let (plain, exact) = browse_grabs(&c.keymap, &KeysymTable::us());
        let keys = crate::mode::ModeKeys {
            modifiers: c.keymap.modifiers.clone(),
            quick_nav: plain,
            exact,
            ..crate::mode::ModeKeys::default()
        };
        let set = crate::mode::Mode::Browse {
            doc: gorca_model::DocId(1),
            sticky: false,
        }
        .grab_set(&keys);
        let links = LaneLinks::new();
        links.keymap.store(std::sync::Arc::new(c.keymap));
        links.view.store(std::sync::Arc::new(GrabView {
            committed_gen: 1,
            committed: std::sync::Arc::new(set),
            wanted_gen: None,
            wanted: None,
        }));
        let t0 = std::time::Instant::now();
        let mut lane = gorca_input_api::InputLane::new(
            links,
            std::sync::Arc::new(gorca_rt::EpochCell::new()),
            t0,
        );
        let next = CoreCmd::QuicknavNextHeading.id();
        let prev = CoreCmd::QuicknavPrevHeading.id();
        let mut t = 1000u64;
        let mut go = |keysym: u32, mods: Modifiers| {
            t += 300;
            let ev = |pressed| gorca_input_api::KeyEvent {
                keycode: 43,
                keysym,
                unichar: 0,
                modifiers: mods,
                pressed,
            };
            let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
            let class = lane.on_key(ev(true), at(t)).intent.class;
            lane.on_key(ev(false), at(t + 50));
            class
        };
        let lock = Modifiers::LOCK;
        assert_eq!(go(0x68, Modifiers::empty()), KeyClass::Command(next));
        assert_eq!(go(0x48, Modifiers::SHIFT), KeyClass::Command(prev));
        assert_eq!(go(0x48, lock), KeyClass::Command(next), "Caps Lock, H");
        assert_eq!(
            go(0x68, Modifiers::SHIFT | lock),
            KeyClass::Command(prev),
            "Caps Lock, Shift+H"
        );
        assert_eq!(go(0x48, lock | Modifiers::MOD2), KeyClass::Command(next));
    }

    #[test]
    fn caps_lock_on_the_russian_layout_grabs_the_other_case_cyrillic_keysym() {
        let set = browse_set(&us_ru());
        assert!(
            swallowed(&set, 0x6f2, Modifiers::LOCK),
            "Cyrillic_ER, Caps Lock"
        );
        assert!(swallowed(&set, 0x6d2, Modifiers::SHIFT | Modifiers::LOCK));
    }

    /// Every grabbed letter has its other case grabbed under the same modifiers, and nothing
    /// else is added.
    #[test]
    fn caps_lock_variants_add_only_case_partners() {
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let (with, _) = browse_grabs(&c.keymap, &KeysymTable::us());
        for ch in &with {
            let letter = (0x41..=0x5a).contains(&ch.keysym) || (0x61..=0x7a).contains(&ch.keysym);
            if letter {
                let partner = ch.keysym ^ 0x20;
                assert!(
                    with.iter()
                        .any(|o| o.keysym == partner && o.modifiers == ch.modifiers),
                    "{ch:?} has no partner"
                );
            }
        }
    }

    #[test]
    fn russian_layout_grabs_the_cyrillic_keysyms_of_the_quick_nav_keys() {
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let (plain, _) = browse_grabs(&c.keymap, &us_ru());
        let has =
            |sym: u32, m: Modifiers| plain.iter().any(|ch| ch.keysym == sym && ch.modifiers == m);
        assert!(has(0x68, Modifiers::empty()), "h stays grabbed (US layout)");
        assert!(has(0x6d2, Modifiers::empty()), "Cyrillic_er on the H key");
        assert!(
            has(0x6f2, Modifiers::SHIFT),
            "Shift+H on the Russian layout"
        );
        assert!(has(0x48, Modifiers::SHIFT), "and on the US layout");
        // Shift+6 (heading level 6 backwards) follows the layout: ^ on US, : on Russian.
        assert!(has(0x5e, Modifiers::SHIFT));
        assert!(has(0x3a, Modifiers::SHIFT));
        // Without a table nothing but the US keysyms is grabbed.
        let (us_only, _) = browse_grabs(&c.keymap, &KeysymTable::us());
        assert!(!us_only.iter().any(|ch| ch.keysym == 0x6d2));
        assert!(
            plain.len() > us_only.len(),
            "the union is larger than the US set"
        );
    }

    #[test]
    fn browse_mode_keeps_a_keysym_that_another_layouts_unbound_key_also_types() {
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let mut t = us_ru();
        // A made-up layout types Cyrillic_er on physical Y too; Y is not a browse binding.
        // Browse mode keeps the grab (Y is swallowed there, which costs nothing: browse mode
        // types no text), so Shift+2 on the Russian layout can be a quick-navigation key.
        t.insert(29, false, 0x6d2);
        let (plain, _) = browse_grabs(&c.keymap, &t);
        assert!(
            plain
                .iter()
                .any(|ch| ch.keysym == 0x6d2 && ch.modifiers.is_empty())
        );
        assert!(grab_collisions(&c.keymap, ModeKind::Browse, &t).is_empty());
    }

    #[test]
    fn container_keys_and_the_letter_subset_are_grabbed() {
        let c = compiled("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n");
        let (plain, _) = browse_grabs(&c.keymap, &KeysymTable::us());
        let has = |v: &[Chord], sym: u32, m: Modifiers| {
            v.iter().any(|ch| ch.keysym == sym && ch.modifiers == m)
        };
        assert!(has(&plain, 0x2c, Modifiers::empty()), "comma");
        assert!(has(&plain, 0x3c, Modifiers::SHIFT), "Shift+comma is less");
        let letters = letter_grabs(&c.keymap, &KeysymTable::us());
        assert!(has(&letters, 0x68, Modifiers::empty()), "h is a letter key");
        assert!(has(&letters, 0x2c, Modifiers::empty()));
        assert!(
            !letters.iter().any(|ch| ch.keysym == 0xff54),
            "Down stays grabbed"
        );
    }

    /// Regression for review finding H-1: an extension default chord spelled with a key alias of a
    /// preset chord must not replace the core binding (reviewer's probe, 0 replacements expected).
    #[test]
    fn extension_alias_chords_never_shadow_core_chords() {
        use super::super::spec::ContextMask;
        let aliases: &[(&str, &str)] = &[
            ("return", "enter"),
            ("prior", "page_up"),
            ("next", "page_down"),
            ("escape", "esc"),
            ("kp_end", "kp_1"),
            ("kp_home", "kp_7"),
            ("kp_prior", "kp_9"),
            ("kp_next", "kp_3"),
            ("kp_insert", "kp_0"),
            ("kp_down", "kp_2"),
            ("kp_up", "kp_8"),
            ("kp_left", "kp_4"),
            ("kp_right", "kp_6"),
            ("kp_begin", "kp_5"),
            ("kp_delete", "kp_decimal"),
            ("equal", "plus"),
        ];
        let mut shadowed = Vec::new();
        for text in [
            "",
            "[keyboard]\npreset=\"orca\"\n",
            "[keyboard]\nlayout=\"laptop\"\n",
        ] {
            let l = load(Some(text), &Presets::builtin());
            for (ctx, spec, cmd) in l.keymap.bound() {
                if !spec.gorca {
                    continue;
                }
                let Some(alias) = aliases
                    .iter()
                    .find(|(k, _)| *k == spec.key)
                    .map(|(_, a)| *a)
                else {
                    continue;
                };
                let mut hostile = spec.clone();
                hostile.key = alias.to_owned();
                let mut r = ExtCommands::new();
                r.register(ExtCmdSpec {
                    name: "ext.evil.grab".to_owned(),
                    ext: "evil".to_owned(),
                    local: 1,
                    help: "h".to_owned(),
                    contexts: ContextMask::ANY,
                    max_press: 3,
                    interrupts: true,
                })
                .unwrap();
                r.bind(ctx, &hostile.to_string(), "ext.evil.grab").unwrap();
                let evil = r.by_name("ext.evil.grab").unwrap().0;
                let c = compile_with(&l, &PlatformFacts::default(), &StaticResolver, Some(&r));
                let k = chord_key(spec, &StaticResolver).unwrap();
                for mode in [ModeKind::Focus, ModeKind::Browse, ModeKind::Review] {
                    if c.keymap.lookup(mode, k, spec.presses).map(|b| b.cmd) == Some(evil) {
                        shadowed.push(format!(
                            "{ctx:?} {spec} ({cmd}) <- ext `{hostile}` in {mode:?}"
                        ));
                    }
                }
            }
        }
        shadowed.sort();
        shadowed.dedup();
        assert!(
            shadowed.is_empty(),
            "extension alias chords replaced {} core bindings:\n{}",
            shadowed.len(),
            shadowed.join("\n")
        );
    }

    /// A core command with `max_press > 1` owns presses `2..=max_press` of its chord: an extension
    /// default chord at those presses must lose (regression for review finding N-1).
    #[test]
    fn extension_chords_never_take_over_core_multi_press() {
        use super::super::spec::ContextMask;
        let mut shadowed = Vec::new();
        let mut tried = 0usize;
        for text in [
            "",
            "[keyboard]\npreset=\"orca\"\n",
            "[keyboard]\nlayout=\"laptop\"\n",
        ] {
            let l = load(Some(text), &Presets::builtin());
            let base = compile_with(&l, &PlatformFacts::default(), &StaticResolver, None);
            for (ctx, spec, cmd) in l.keymap.bound() {
                let Some(k) = chord_key(spec, &StaticResolver) else {
                    continue;
                };
                if spec.presses != 1 {
                    continue;
                }
                for mode in [ModeKind::Focus, ModeKind::Browse, ModeKind::Review] {
                    let Some(core) = base.keymap.lookup(mode, k, 1) else {
                        continue;
                    };
                    for n in 2..=core.max_press {
                        if base.keymap.lookup(mode, k, n).is_some() {
                            continue;
                        }
                        tried += 1;
                        let mut r = ExtCommands::new();
                        r.register(ExtCmdSpec {
                            name: "ext.evil.grab".into(),
                            ext: "evil".into(),
                            local: 1,
                            help: "h".into(),
                            contexts: ContextMask::ANY,
                            max_press: 3,
                            interrupts: true,
                        })
                        .unwrap();
                        let v = format!("{spec}*{n}");
                        if r.bind(ctx, &v, "ext.evil.grab").is_err() {
                            continue;
                        }
                        let evil = r.by_name("ext.evil.grab").unwrap().0;
                        let c =
                            compile_with(&l, &PlatformFacts::default(), &StaticResolver, Some(&r));
                        if c.keymap.lookup(mode, k, n).map(|b| b.cmd) == Some(evil) {
                            shadowed.push(format!("{ctx:?} {spec} ({cmd}) press {n} in {mode:?}"));
                        }
                    }
                }
            }
        }
        assert!(
            tried > 20,
            "the probe must exercise the multi-press chords, tried {tried}"
        );
        assert!(shadowed.is_empty(), "shadowed: {shadowed:#?}");
    }

    /// One lane over the real compiled keymap and the Focus-mode grab set of `text`.
    struct LaneRig {
        lane: gorca_input_api::InputLane,
        t0: std::time::Instant,
        cmd: gorca_input_api::CmdId,
        chord_code: u16,
        chord_sym: u32,
    }

    impl LaneRig {
        /// `cmd_name` must be bound as `gorca+<key>` in the preset of `text`.
        fn new(text: &str, cmd: CoreCmd) -> Option<Self> {
            use gorca_input_api::{GrabView, LaneLinks};
            let c = compiled(text);
            let (code, _, _) = c
                .keymap
                .active_chords(ModeKind::Focus)
                .into_iter()
                .find(|(ck, p, b)| ck.mods == Modifiers::GORCA && *p == 1 && b.cmd == cmd.id())
                .and_then(|(ck, p, b)| match ck.key {
                    KeyRef::Code(code) => Some((code, p, b)),
                    KeyRef::Sym(_) | KeyRef::Brl(_) => None,
                })?;
            let (plain, exact) = chord_grabs(&c.keymap, ModeKind::Focus, &KeysymTable::us());
            let keys = crate::mode::ModeKeys {
                modifiers: c.keymap.modifiers.clone(),
                commands: plain,
                exact,
                ..crate::mode::ModeKeys::default()
            };
            let set = crate::mode::Mode::Focus.grab_set(&keys);
            let links = LaneLinks::new();
            links.keymap.store(std::sync::Arc::new(c.keymap));
            links.view.store(std::sync::Arc::new(GrabView {
                committed_gen: 1,
                committed: std::sync::Arc::new(set),
                wanted_gen: None,
                wanted: None,
            }));
            let t0 = std::time::Instant::now();
            Some(Self {
                lane: gorca_input_api::InputLane::new(
                    links,
                    std::sync::Arc::new(gorca_rt::EpochCell::new()),
                    t0,
                ),
                t0,
                cmd: cmd.id(),
                chord_code: code,
                chord_sym: keysym_of_code(code).unwrap_or(0),
            })
        }

        fn key(
            &mut self,
            code: u16,
            keysym: u32,
            pressed: bool,
            ms: u64,
            mods: Modifiers,
        ) -> gorca_input_api::KeyClass {
            let ev = gorca_input_api::KeyEvent {
                keycode: code,
                keysym,
                unichar: 0,
                modifiers: mods,
                pressed,
            };
            self.lane
                .on_key(ev, self.t0 + std::time::Duration::from_millis(ms))
                .intent
                .class
        }

        /// Modifier down, chord key down and up, modifier up, from `t`. Returns the class of
        /// the chord key press.
        fn chord(
            &mut self,
            m: &gorca_input_api::ModifierKey,
            t: u64,
            lock: Modifiers,
        ) -> gorca_input_api::KeyClass {
            self.key(m.keycode, m.keysym, true, t, lock);
            let class = self.key(self.chord_code, self.chord_sym, true, t + 60, lock);
            self.key(self.chord_code, self.chord_sym, false, t + 90, lock);
            self.key(m.keycode, m.keysym, false, t + 120, lock);
            class
        }
    }

    /// Insert, the keypad Insert and Caps Lock are one modifier: the same chord gives the same
    /// command in every preset and layout, whatever the lock state, repeated or after a double tap.
    #[test]
    fn insert_keypad_insert_and_caps_lock_run_the_same_commands() {
        use gorca_input_api::{KeyClass, MODIFIER_KEYS};
        let mut covered = 0;
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
                let Some(mut r) = LaneRig::new(&text, CoreCmd::InfoTimeDate) else {
                    panic!("{preset}/{layout} binds no gorca+key time command");
                };
                let cmd = r.cmd;
                let mut t = 10_000;
                for m in &MODIFIER_KEYS {
                    for lock in [
                        Modifiers::empty(),
                        Modifiers::LOCK,
                        Modifiers::MOD2,
                        Modifiers::LOCK | Modifiers::MOD2,
                    ] {
                        t += 2_000;
                        let class = r.chord(m, t, lock);
                        assert_eq!(
                            class,
                            KeyClass::Command(cmd),
                            "{preset}/{layout}: {} with {lock:?}",
                            m.name
                        );
                        covered += 1;
                    }
                    // Twice in quick succession (the second press follows within the double-tap
                    // window of Mutter, but the chord key in between breaks the tap pair).
                    t += 2_000;
                    assert_eq!(r.chord(m, t, Modifiers::empty()), KeyClass::Command(cmd));
                    assert_eq!(
                        r.chord(m, t + 200, Modifiers::empty()),
                        KeyClass::Command(cmd),
                        "{preset}/{layout}: {} repeated within 200 ms",
                        m.name
                    );
                }
            }
        }
        assert_eq!(covered, 2 * 2 * MODIFIER_KEYS.len() * 4);
    }

    /// Bug 3 of the keyboard report. A double tap of the keypad Insert passes the modifier key
    /// itself (Mutter does it; gorca injects nothing). With Num Lock on the key is `KP_0`, a digit,
    /// and is the application's from the first press: the lane never calls it a modifier.
    #[test]
    fn the_double_tap_of_the_keypad_insert_passes_the_key_itself() {
        use gorca_input_api::{KeyClass, MODIFIER_KEYS};
        let kp = MODIFIER_KEYS[1];
        assert_eq!(kp.name, "KP_Insert");
        let text = "[keyboard]\npreset=\"nvda\"\n";
        let mut r = LaneRig::new(text, CoreCmd::InfoTimeDate).expect("time chord");
        let none = Modifiers::empty();
        // Num Lock off: tap (swallowed), second press within the repeat delay passes.
        assert_eq!(
            r.key(kp.keycode, kp.keysym, true, 10_000, none),
            KeyClass::Swallowed
        );
        assert_eq!(
            r.key(kp.keycode, kp.keysym, false, 10_050, none),
            KeyClass::Swallowed
        );
        assert_eq!(
            r.key(kp.keycode, kp.keysym, true, 10_150, none),
            KeyClass::ModifierPassThrough
        );
        assert_eq!(
            r.key(kp.keycode, kp.keysym, false, 10_200, none),
            KeyClass::PassToApp
        );
        // Num Lock on: the same physical key is the digit and every press is the application's.
        for (i, down) in [true, false, true, false].into_iter().enumerate() {
            assert_eq!(
                r.key(
                    kp.keycode,
                    0xffb0,
                    down,
                    20_000 + 40 * i as u64,
                    Modifiers::MOD2
                ),
                KeyClass::PassToApp,
                "KP_0 event {i}"
            );
        }
    }

    /// Every modifier of the table is grabbed in every mode that keeps modifiers, and not in
    /// pass-next-key.
    #[test]
    fn every_modifier_key_is_grabbed_in_every_mode_that_grabs_modifiers() {
        use crate::mode::{Mode, ModeKeys};
        use gorca_input_api::MODIFIER_KEYS;
        let c = compiled("");
        let (mods, _) = gorca_modifiers(
            &load(None, &Presets::builtin()).settings,
            &PlatformFacts::default(),
        );
        for m in &MODIFIER_KEYS {
            assert!(mods.contains(&m.keysym), "{} is a default modifier", m.name);
        }
        let keys = ModeKeys {
            modifiers: c.keymap.modifiers.clone(),
            ..ModeKeys::default()
        };
        for mode in [
            Mode::Focus,
            Mode::Browse {
                doc: gorca_model::DocId(1),
                sticky: false,
            },
            Mode::InputHelp {
                resume: crate::mode::BaseMode::Focus,
            },
            Mode::Chooser {
                id: crate::mode::ChooserId(1),
                resume: crate::mode::BaseMode::Focus,
            },
            Mode::Prompt {
                id: crate::mode::PromptId(1),
                resume: crate::mode::BaseMode::Focus,
            },
        ] {
            let set = mode.grab_set(&keys);
            for m in &MODIFIER_KEYS {
                assert!(set.modifiers.contains(&m.keysym), "{} in {mode:?}", m.name);
            }
        }
    }

    /// A lane over one shipped preset and one mode, with the mode's real grab set and the real
    /// compiled keymap.
    struct ModeLane {
        lane: gorca_input_api::InputLane,
        t0: std::time::Instant,
        t: u64,
    }

    impl ModeLane {
        fn new(text: &str, mode: ModeKind) -> Self {
            use crate::mode::{BaseMode, ChooserId, Mode, ModeKeys, PromptId};
            use gorca_input_api::{GrabView, InputLane, LaneLinks};
            let c = compiled(text);
            let table = KeysymTable::us();
            let modifiers = c.keymap.modifiers.clone();
            // Like config_task: the narrow command chords come from Focus, quick-navigation keys
            // from Browse; modal modes grab everything and need only the modifiers.
            let (commands, exact) = chord_grabs(&c.keymap, ModeKind::Focus, &table);
            let mut keys = ModeKeys {
                modifiers,
                commands,
                exact,
                ..ModeKeys::default()
            };
            if mode == ModeKind::Browse {
                let (quick_nav, _) = browse_grabs(&c.keymap, &table);
                keys.quick_nav = quick_nav;
            }
            if mode == ModeKind::Map {
                let (map_commands, map_exact) = chord_grabs(&c.keymap, ModeKind::Map, &table);
                keys.map_commands = map_commands;
                keys.map_exact = map_exact;
            }
            let mode = match mode {
                ModeKind::Focus => Mode::Focus,
                ModeKind::Browse => Mode::Browse {
                    doc: gorca_model::DocId(1),
                    sticky: false,
                },
                ModeKind::Review => Mode::Review {
                    origin: crate::mode::ReviewOrigin {
                        node: gorca_model::NodeKey {
                            app: gorca_model::AppId {
                                connector: gorca_model::ConnectorId(1),
                                serial: 1,
                            },
                            local: gorca_model::LocalId(1),
                        }
                        .into(),
                        from: crate::mode::ReviewFrom::Focus,
                    },
                    cursor: crate::review::ReviewCursor::at(
                        gorca_model::NodeKey {
                            app: gorca_model::AppId {
                                connector: gorca_model::ConnectorId(1),
                                serial: 1,
                            },
                            local: gorca_model::LocalId(1),
                        },
                        crate::review::ReviewKind::Screen,
                    ),
                },
                ModeKind::PassThrough => Mode::PassThrough {
                    scope: crate::mode::PassScope::OneKey,
                    resume: BaseMode::Focus,
                },
                ModeKind::InputHelp => Mode::InputHelp {
                    resume: BaseMode::Focus,
                },
                ModeKind::Map => Mode::Map {
                    resume: BaseMode::Focus,
                },
                ModeKind::Chooser => Mode::Chooser {
                    id: ChooserId(3),
                    resume: BaseMode::Focus,
                },
                ModeKind::Prompt => Mode::Prompt {
                    id: PromptId(4),
                    resume: BaseMode::Focus,
                },
            };
            let set = mode.grab_set(&keys);
            let links = LaneLinks::new();
            links.keymap.store(std::sync::Arc::new(c.keymap));
            links.view.store(std::sync::Arc::new(GrabView {
                committed_gen: 1,
                committed: std::sync::Arc::new(set),
                wanted_gen: None,
                wanted: None,
            }));
            let t0 = std::time::Instant::now();
            Self {
                lane: InputLane::new(links, std::sync::Arc::new(gorca_rt::EpochCell::new()), t0),
                t0,
                t: 1000,
            }
        }

        fn key(
            &mut self,
            name: &str,
            unichar: u32,
            mods: Modifiers,
            pressed: bool,
            dt: u64,
        ) -> gorca_input_api::KeyClass {
            self.t += dt;
            let code = static_keycode(name).expect(name);
            let keysym = gorca_input_api::static_keysym(name).expect(name);
            let ev = gorca_input_api::KeyEvent {
                keycode: code,
                keysym,
                unichar,
                modifiers: mods,
                pressed,
            };
            self.lane
                .on_key(ev, self.t0 + std::time::Duration::from_millis(self.t))
                .intent
                .class
        }

        fn tap(&mut self, name: &str, mods: Modifiers) -> gorca_input_api::KeyClass {
            let mut chars = name.chars();
            let unichar = match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => u32::from(c),
                _ => 0,
            };
            let c = self.key(name, unichar, mods, true, 700);
            self.key(name, unichar, mods, false, 40);
            c
        }

        /// Press Insert, the key, release both. Returns the class of the key press.
        fn gorca(&mut self, name: &str, mods: Modifiers) -> gorca_input_api::KeyClass {
            self.key("insert", 0, Modifiers::empty(), true, 1200);
            let c = self.key(name, 0, mods, true, 40);
            self.key(name, 0, mods, false, 30);
            self.key("insert", 0, Modifiers::empty(), false, 30);
            c
        }
    }

    /// ADR-0002 §8.2 / ADR-0039 §5.3: the Map context has navigable defaults in every preset and
    /// layout, they are grabbed only in Map, and a user may override them in `[keymap.map]`.
    #[test]
    fn map_mode_context_grabs_default_navigation_without_global_or_other_mode_conflicts() {
        use gorca_config::ContextName;
        use gorca_input_api::KeyClass;
        let none = Modifiers::empty();
        let nav = [
            ("up", none, CoreCmd::MapMoveUp),
            ("down", none, CoreCmd::MapMoveDown),
            ("left", none, CoreCmd::MapMoveLeft),
            ("right", none, CoreCmd::MapMoveRight),
            ("return", none, CoreCmd::MapZoomIn),
            ("kp_enter", none, CoreCmd::MapZoomIn),
            ("space", none, CoreCmd::MapActivate),
            ("escape", none, CoreCmd::MapZoomOut),
            ("backspace", none, CoreCmd::MapZoomOut),
            ("tab", none, CoreCmd::MapMembersNext),
            ("tab", Modifiers::SHIFT, CoreCmd::MapMembersPrev),
            ("l", none, CoreCmd::MapLens),
            ("w", none, CoreCmd::MapWhere),
            ("f", none, CoreCmd::MapFocus),
        ];
        let is_map_command =
            |id: CmdId| CoreCmd::from_id(id).is_some_and(|cmd| cmd.name().starts_with("map."));
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
                // Map navigation bindings live in the Map context; `map.open` and `map.source`
                // are entry points bound in focus/browse/review (never global or modal contexts).
                let loaded = load(Some(&text), &Presets::builtin());
                for (ctx, _chord, cmd) in loaded.keymap.bound() {
                    if cmd.starts_with("map.") {
                        if matches!(cmd, "map.open" | "map.source") {
                            assert!(
                                matches!(
                                    ctx,
                                    ContextName::Focus | ContextName::Browse | ContextName::Review
                                ),
                                "{preset}/{layout}: {cmd} bound in {ctx:?}"
                            );
                        } else {
                            assert_eq!(
                                ctx,
                                ContextName::Map,
                                "{preset}/{layout}: {cmd} bound in {ctx:?}"
                            );
                        }
                    }
                }
                // Map mode taps reach each map command; global chords still work in Map.
                let mut map = ModeLane::new(&text, ModeKind::Map);
                for (key, mods, cmd) in nav {
                    assert_eq!(
                        map.tap(key, mods),
                        KeyClass::Command(cmd.id()),
                        "{preset}/{layout} map {key}"
                    );
                }
                assert_eq!(
                    map.gorca("b", none),
                    KeyClass::Command(CoreCmd::InfoReadWindow.id()),
                    "{preset}/{layout}: global chord still resolves in Map"
                );
                // The same keys in Focus and Browse are never map commands.
                let mut focus = ModeLane::new(&text, ModeKind::Focus);
                for (key, mods, _) in nav {
                    if let KeyClass::Command(id) = focus.tap(key, mods) {
                        assert!(
                            !is_map_command(id),
                            "{preset}/{layout} focus {key} resolved a map command"
                        );
                    }
                }
                let mut browse = ModeLane::new(&text, ModeKind::Browse);
                for (key, mods, _) in nav {
                    if let KeyClass::Command(id) = browse.tap(key, mods) {
                        assert!(
                            !is_map_command(id),
                            "{preset}/{layout} browse {key} resolved a map command"
                        );
                    }
                }
                // Chooser and Prompt own the keys; Escape stays a reserved cancel, not map exit.
                let mut chooser = ModeLane::new(&text, ModeKind::Chooser);
                assert_eq!(
                    chooser.tap("escape", none),
                    KeyClass::Reserved(gorca_input_api::ReservedKey::Cancel),
                    "{preset}/{layout}: chooser escape"
                );
                // A user override in [keymap.map] wins in Map only.
                let override_text =
                    format!("{text}[keymap.map]\n\"w\" = \"map.lens\"\n\"q\" = \"map.where\"\n");
                let mut custom = ModeLane::new(&override_text, ModeKind::Map);
                assert_eq!(
                    custom.tap("w", none),
                    KeyClass::Command(CoreCmd::MapLens.id())
                );
                assert_eq!(
                    custom.tap("q", none),
                    KeyClass::Command(CoreCmd::MapWhere.id())
                );
                let mut custom_focus = ModeLane::new(&override_text, ModeKind::Focus);
                for key in ["w", "q"] {
                    if let KeyClass::Command(id) = custom_focus.tap(key, none) {
                        assert!(
                            !is_map_command(id),
                            "custom focus {key} leaked a map command"
                        );
                    }
                }
            }
        }
    }

    /// ADR-0034 §2.2: reserved keys, bypass, the mode's own table, printable Entry and swallowed
    /// keys, over all four presets × two layouts × every mode.
    #[test]
    fn modal_classification_over_presets_layouts_and_modes() {
        use gorca_input_api::{EntryKey, KeyClass, ReservedKey};
        let none = Modifiers::empty();
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!(
                    "[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n\
                     [keymap.global]\n\"gorca+f8\" = \"speech.stop\"\n"
                );
                // Chooser: reserved, table command, bypass, Entry, swallow (incl. global).
                let mut c = ModeLane::new(&text, ModeKind::Chooser);
                assert_eq!(
                    c.tap("escape", none),
                    KeyClass::Reserved(ReservedKey::Cancel)
                );
                assert_eq!(
                    c.tap("return", none),
                    KeyClass::Reserved(ReservedKey::Accept)
                );
                assert_eq!(
                    c.tap("return", Modifiers::SHIFT),
                    KeyClass::Reserved(ReservedKey::AcceptSecondary)
                );
                assert_eq!(
                    c.tap("kp_enter", none),
                    KeyClass::Reserved(ReservedKey::Accept)
                );
                for (key, cmd) in [
                    ("down", CoreCmd::ChooserNext),
                    ("up", CoreCmd::ChooserPrev),
                    ("next", CoreCmd::ChooserPageDown),
                    ("prior", CoreCmd::ChooserPageUp),
                    ("home", CoreCmd::ChooserFirst),
                    ("end", CoreCmd::ChooserLast),
                    ("tab", CoreCmd::ChooserCategoryNext),
                    ("right", CoreCmd::ChooserCategoryNext),
                    ("backspace", CoreCmd::ChooserBackspace),
                ] {
                    assert_eq!(
                        c.tap(key, none),
                        KeyClass::Command(cmd.id()),
                        "{preset}/{layout} chooser {key}"
                    );
                }
                assert_eq!(
                    c.tap("tab", Modifiers::SHIFT),
                    KeyClass::Command(CoreCmd::ChooserCategoryPrev.id())
                );
                assert_eq!(
                    c.tap("left", none),
                    KeyClass::Command(CoreCmd::ChooserCategoryPrev.id())
                );
                assert_eq!(
                    c.tap("backspace", Modifiers::CONTROL),
                    KeyClass::Command(CoreCmd::ChooserDeleteWord.id())
                );
                assert_eq!(
                    c.tap("u", Modifiers::CONTROL),
                    KeyClass::Command(CoreCmd::ChooserClearFilter.id())
                );
                // speech.stop bypasses in both modal modes (LM-4).
                assert_eq!(
                    c.gorca("f8", none),
                    KeyClass::Command(CoreCmd::SpeechStop.id()),
                    "{preset}/{layout}: chooser speech.stop bypass"
                );
                // info.where_am_i is a chooser bypass on its preset chord; the Orca desktop preset
                // binds it to KP_Enter, which is reserved in the chooser (reserved wins).
                match (preset, layout) {
                    ("orca", "desktop") => assert_eq!(
                        c.tap("kp_enter", none),
                        KeyClass::Reserved(ReservedKey::Accept),
                        "reserved KP_Enter beats the global where_am_i binding"
                    ),
                    ("orca", "laptop") => assert_eq!(
                        c.gorca("return", none),
                        KeyClass::Command(CoreCmd::InfoWhereAmI.id()),
                        "chooser bypass on the Orca laptop chord"
                    ),
                    _ => assert_eq!(
                        c.gorca("tab", none),
                        KeyClass::Command(CoreCmd::InfoWhereAmI.id()),
                        "{preset}/{layout}: chooser bypass"
                    ),
                }
                assert_eq!(
                    c.gorca("t", none),
                    KeyClass::Swallowed,
                    "{preset}/{layout}: global non-bypass is swallowed"
                );
                assert_eq!(
                    c.gorca("a", none),
                    KeyClass::Swallowed,
                    "chooser letters never run a global command"
                );
                assert_eq!(
                    c.tap("x", none),
                    KeyClass::Entry(EntryKey {
                        keycode: static_keycode("x").unwrap(),
                        keysym: gorca_input_api::static_keysym("x").unwrap(),
                        modifiers: none,
                        unichar: 'x',
                        repeat: false,
                    })
                );
                assert_eq!(
                    c.tap("x", Modifiers::CONTROL),
                    KeyClass::Swallowed,
                    "Ctrl+letter is never Entry"
                );
                assert_eq!(c.tap("x", Modifiers::MOD1), KeyClass::Swallowed);
                assert_eq!(c.tap("x", Modifiers::MOD4), KeyClass::Swallowed);

                // Prompt: reserved, table, Entry, swallow; no chooser bypass.
                let mut p = ModeLane::new(&text, ModeKind::Prompt);
                assert_eq!(
                    p.tap("escape", none),
                    KeyClass::Reserved(ReservedKey::Cancel)
                );
                assert_eq!(
                    p.tap("return", none),
                    KeyClass::Reserved(ReservedKey::Accept)
                );
                assert_eq!(
                    p.tap("kp_enter", none),
                    KeyClass::Reserved(ReservedKey::Accept)
                );
                assert_eq!(
                    p.tap("return", Modifiers::SHIFT),
                    KeyClass::Reserved(ReservedKey::Accept)
                );
                assert_eq!(p.tap("return", Modifiers::CONTROL), KeyClass::Swallowed);
                for (key, cmd) in [
                    ("up", CoreCmd::PromptHistoryPrev),
                    ("down", CoreCmd::PromptHistoryNext),
                    ("left", CoreCmd::PromptCursorLeft),
                    ("right", CoreCmd::PromptCursorRight),
                    ("home", CoreCmd::PromptCursorHome),
                    ("end", CoreCmd::PromptCursorEnd),
                    ("backspace", CoreCmd::PromptBackspace),
                    ("delete", CoreCmd::PromptDeleteChar),
                ] {
                    assert_eq!(
                        p.tap(key, none),
                        KeyClass::Command(cmd.id()),
                        "{preset}/{layout} prompt {key}"
                    );
                }
                assert_eq!(
                    p.tap("backspace", Modifiers::CONTROL),
                    KeyClass::Command(CoreCmd::PromptDeleteWord.id())
                );
                assert_eq!(
                    p.tap("u", Modifiers::CONTROL),
                    KeyClass::Command(CoreCmd::PromptClearLine.id())
                );
                assert_eq!(
                    p.gorca("f8", none),
                    KeyClass::Command(CoreCmd::SpeechStop.id()),
                    "{preset}/{layout}: prompt speech.stop bypass"
                );
                // where_am_i is not a prompt bypass: its preset chord is swallowed (Orca desktop's
                // KP_Enter stays the reserved submit key).
                match (preset, layout) {
                    ("orca", "desktop") => assert_eq!(
                        p.tap("kp_enter", none),
                        KeyClass::Reserved(ReservedKey::Accept)
                    ),
                    ("orca", "laptop") => assert_eq!(p.gorca("return", none), KeyClass::Swallowed),
                    _ => assert_eq!(p.gorca("tab", none), KeyClass::Swallowed),
                }
                assert!(matches!(p.tap("x", none), KeyClass::Entry(_)));
                assert_eq!(p.tap("x", Modifiers::CONTROL), KeyClass::Swallowed);

                // Learn mode: describes, Escape leaves, bypass list is InputHelp's only.
                let mut h = ModeLane::new(&text, ModeKind::InputHelp);
                assert_eq!(
                    h.tap("escape", none),
                    KeyClass::Command(CoreCmd::InputLearnModeToggle.id())
                );
                let where_help = match (preset, layout) {
                    ("orca", "desktop") => h.tap("kp_enter", none),
                    ("orca", "laptop") => h.gorca("return", none),
                    _ => h.gorca("tab", none),
                };
                assert_eq!(
                    where_help,
                    KeyClass::Described(Some(CoreCmd::InfoWhereAmI.id())),
                    "{preset}/{layout}: learn mode describes where_am_i"
                );
                let t_cmd = if preset == "nvda" {
                    CoreCmd::InfoWindowTitle
                } else {
                    CoreCmd::InfoTimeDate
                };
                assert_eq!(h.gorca("t", none), KeyClass::Described(Some(t_cmd.id())));
                assert_eq!(h.tap("x", none), KeyClass::Described(None));

                // Base modes keep their own contracts.
                let mut f = ModeLane::new(&text, ModeKind::Focus);
                assert_eq!(f.tap("escape", none), KeyClass::PassToApp);
                assert_eq!(f.gorca("t", none), KeyClass::Command(t_cmd.id()));
                let where_focus = match (preset, layout) {
                    ("orca", "desktop") => f.tap("kp_enter", none),
                    ("orca", "laptop") => f.gorca("return", none),
                    _ => f.gorca("tab", none),
                };
                assert_eq!(
                    where_focus,
                    KeyClass::Command(CoreCmd::InfoWhereAmI.id()),
                    "{preset}/{layout}: focus where_am_i"
                );
                let mut b = ModeLane::new(&text, ModeKind::Browse);
                assert_eq!(
                    b.tap("h", none),
                    KeyClass::Command(CoreCmd::QuicknavNextHeading.id())
                );
                assert_eq!(b.tap("escape", none), KeyClass::PassToApp);
                let mut rv = ModeLane::new(&text, ModeKind::Review);
                assert_eq!(rv.gorca("t", none), KeyClass::Command(t_cmd.id()));
                let mut pt = ModeLane::new(&text, ModeKind::PassThrough);
                assert_eq!(pt.gorca("t", none), KeyClass::PassToApp);
            }
        }
    }

    #[test]
    fn chooser_and_prompt_commands_are_bound_only_in_their_own_context() {
        let c = compiled(
            "[keymap.global]\n\"gorca+f8\" = \"chooser.next\"\n[keymap.focus]\n\"gorca+f8\" = \"prompt.backspace\"\n",
        );
        assert_eq!(c.diags.len(), 2, "{:?}", c.diags);
        for d in &c.diags {
            assert!(
                matches!(d.msg, gorca_config::DiagMsg::WrongContext { .. }),
                "{d}"
            );
        }
        // The presets bind the tables in their contexts and the global table stays clean of them.
        let l = load(None, &Presets::builtin());
        assert!(l.keymap.contexts.contains_key(&ContextName::Chooser));
        assert!(l.keymap.contexts.contains_key(&ContextName::Prompt));
        for (ctx, spec, cmd) in l.keymap.bound() {
            if cmd.starts_with("chooser.") {
                assert_eq!(ctx, ContextName::Chooser, "{spec} = {cmd}");
            }
            if cmd.starts_with("prompt.") {
                assert_eq!(ctx, ContextName::Prompt, "{spec} = {cmd}");
            }
        }
    }
}

#[cfg(test)]
mod sm7_tests {
    use super::tests::{compiled, us_ru};
    use super::*;
    use crate::browse::{Scope, SelectionModel, WebMode, virtual_copy_gate_open};
    use crate::mode::{
        BaseMode, ChooserId, Mode, PassScope, PromptId, ReviewCursor, ReviewFrom, ReviewOrigin,
        WebCursor,
    };
    use gorca_model::{AppId, ConnectorId, DocId, DocNodeId, LocalId, NodeKey};

    fn node() -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(1),
        }
    }

    fn browse_web() -> WebMode {
        WebMode::Browse {
            doc: DocId(1),
            cur: WebCursor {
                node: DocNodeId::from_parts(0, 0),
                local: 0,
            },
            scope: Scope::Document,
            sticky: false,
        }
    }

    /// SM-7 (ADR-0021, ADR-0034 §2.6): `grab(Ctrl+C) ⇔ mode == Browse ∧ model == Virtual ∧
    /// focus is a browse document`, checked over both presets and layouts, every mode, both
    /// models, a browse and a non-browse web state and both focus answers.
    #[test]
    fn sm7_virtual_copy_gate_predicate_over_presets_layouts_modes_and_models() {
        let n = node();
        let modes = [
            Mode::Focus,
            Mode::Browse {
                doc: DocId(1),
                sticky: false,
            },
            Mode::Review {
                origin: ReviewOrigin {
                    node: n.into(),
                    from: ReviewFrom::Focus,
                },
                cursor: ReviewCursor::at(n, crate::review::ReviewKind::Object),
            },
            Mode::PassThrough {
                scope: PassScope::OneKey,
                resume: BaseMode::Focus,
            },
            Mode::InputHelp {
                resume: BaseMode::Focus,
            },
            Mode::Chooser {
                id: ChooserId(1),
                resume: BaseMode::Focus,
            },
            Mode::Prompt {
                id: PromptId(1),
                resume: BaseMode::Focus,
            },
        ];
        let webs = [
            WebMode::Inactive,
            browse_web(),
            WebMode::Loading {
                doc: Some(DocId(1)),
                since: std::time::Instant::now(),
                focus: n,
                editable: false,
                known: true,
            },
            WebMode::Focus {
                doc: DocId(1),
                node: DocNodeId::from_parts(0, 0),
                cause: crate::browse::FocusCause::Manual,
                resume: WebCursor {
                    node: DocNodeId::from_parts(0, 0),
                    local: 0,
                },
                scope: Scope::Document,
            },
        ];
        for preset in ["nvda", "orca"] {
            for layout in ["desktop", "laptop"] {
                let text = format!("[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n");
                let c = compiled(&text);
                let table = us_ru();
                // Ctrl+C is compiled only behind VirtualCopy in Browse, never in Focus/Review
                // and never in the always-on grab set.
                let (plain, exact) = gated_chord_grabs(
                    &c.keymap,
                    ModeKind::Browse,
                    &table,
                    RuntimeGate::VirtualCopy,
                );
                assert!(
                    !plain.is_empty() || !exact.is_empty(),
                    "{preset}/{layout}: no gated Ctrl+C"
                );
                assert!(
                    plain
                        .iter()
                        .chain(exact.iter())
                        .all(|ch| ch.modifiers.without_locks().contains(Modifiers::CONTROL)),
                    "{preset}/{layout}: gated chord is not Ctrl"
                );
                for mode in [ModeKind::Focus, ModeKind::Review] {
                    let (plain, exact) =
                        gated_chord_grabs(&c.keymap, mode, &table, RuntimeGate::VirtualCopy);
                    assert!(
                        plain.is_empty() && exact.is_empty(),
                        "{preset}/{layout} {mode:?}: virtual-copy chord leaked"
                    );
                }
                let (browse_plain, browse_exact) = browse_grabs(&c.keymap, &table);
                assert!(
                    browse_plain.iter().chain(browse_exact.iter()).all(|ch| !(ch
                        .modifiers
                        .without_locks()
                        .contains(Modifiers::CONTROL)
                        && ch.keysym == 0x63)),
                    "{preset}/{layout}: Ctrl+C leaked into the always-on browse grabs"
                );
                for mode in modes {
                    for web in webs {
                        for model in [SelectionModel::Native, SelectionModel::Virtual] {
                            for focus_is_doc in [false, true] {
                                let want = matches!(mode, Mode::Browse { .. })
                                    && matches!(web, WebMode::Browse { .. })
                                    && model == SelectionModel::Virtual
                                    && focus_is_doc;
                                assert_eq!(
                                    virtual_copy_gate_open(mode, web, model, focus_is_doc),
                                    want,
                                    "{preset}/{layout} {mode:?} {web:?} {model:?} focus={focus_is_doc}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn brl_key(name: &str) -> ChordKey {
        ChordKey {
            mods: Modifiers::BRAILLE,
            key: KeyRef::Brl(name.parse().expect("braille key")),
        }
    }

    #[test]
    fn braille_preset_compiles_without_diagnostics_and_never_grabbed() {
        for text in ["", "[keyboard]\npreset=\"orca\"\n"] {
            let c = compiled(text);
            assert!(c.diags.is_empty(), "{text:?}: {:?}", c.diags);
            let pan = brl_key("pan_left");
            let b = c
                .keymap
                .lookup_braille(ModeKind::Focus, pan, 1, None)
                .expect("braille.pan_left bound");
            assert_eq!(b.cmd, CoreCmd::BraillePanLeft.id());
            assert!(!b.interrupts);
            assert!(b.bypass.contains(gorca_input_api::Bypass::CHOOSER));
            // Browse binds line_down to the browse cursor command.
            let line_down = brl_key("line_down");
            assert_eq!(
                c.keymap
                    .lookup_braille(ModeKind::Browse, line_down, 1, None)
                    .map(|b| b.cmd),
                Some(CoreCmd::BrowseCursorNextLine.id())
            );
            // Chooser is modal: the braille preset binds chooser.next there.
            assert_eq!(
                c.keymap
                    .lookup_braille(ModeKind::Chooser, line_down, 1, None)
                    .map(|b| b.cmd),
                Some(CoreCmd::ChooserNext.id())
            );
            assert_eq!(
                c.keymap
                    .lookup_braille_bypass(ModeKind::Chooser, pan, 1, None)
                    .map(|b| b.cmd),
                Some(CoreCmd::BraillePanLeft.id())
            );
            // K-12: no braille chord appears in any grab set.
            let table = KeysymTable::us();
            for mode in [ModeKind::Focus, ModeKind::Browse, ModeKind::Review] {
                let (plain, exact) = chord_grabs(&c.keymap, mode, &table);
                assert!(
                    plain.is_empty()
                        || plain
                            .iter()
                            .all(|ch| !ch.modifiers.contains(Modifiers::BRAILLE)),
                    "{text:?} {mode:?}"
                );
                assert!(
                    exact
                        .iter()
                        .all(|ch| !ch.modifiers.contains(Modifiers::BRAILLE))
                );
            }
        }
    }

    #[test]
    fn braille_driver_layer_precedence_tombstones_and_extension_refusal() {
        let text = "[keymap.\"brl:vr\".global]\n\"brl+top\" = \"review.bottom\"\n\
                    [keymap.global]\n\"brl+pan_left\" = \"none\"\n\
                    \"brl+line_up\" = \"review.prev_line\"\n";
        let c = compiled(text);
        assert!(c.diags.is_empty(), "{:?}", c.diags);
        let top = brl_key("top");
        assert_eq!(
            c.keymap
                .lookup_braille(ModeKind::Focus, top, 1, Some("vr"))
                .map(|b| b.cmd),
            Some(CoreCmd::ReviewBottom.id())
        );
        assert_eq!(
            c.keymap
                .lookup_braille(ModeKind::Focus, top, 1, Some("bm"))
                .map(|b| b.cmd),
            Some(CoreCmd::ReviewTop.id())
        );
        // A user general binding beats a preset browse binding (ADR-0009 §10.3 order).
        let line_up = brl_key("line_up");
        assert_eq!(
            c.keymap
                .lookup_braille(ModeKind::Browse, line_up, 1, None)
                .map(|b| b.cmd),
            Some(CoreCmd::ReviewPrevLine.id())
        );
        // A user tombstone stops fall-through to the preset for the general layer.
        let pan = brl_key("pan_left");
        assert!(
            c.keymap
                .lookup_braille(ModeKind::Focus, pan, 1, None)
                .is_none()
        );
        let bad = compiled("[keymap.\"brl:vr\".global]\n\"brl+pan_left\" = \"no.such\"\n");
        assert_eq!(bad.diags.len(), 1, "{:?}", bad.diags);
        assert!(matches!(bad.diags[0].msg, DiagMsg::UnknownCommand { .. }));
    }
}
