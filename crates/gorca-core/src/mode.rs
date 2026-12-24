// SPDX-License-Identifier: GPL-3.0-or-later
//! Mode state machine (ADR-0001 section 7.2).
//!
//! > "Transitions come from user commands, from focus entering or leaving a document, and from
//! > editable focus inside a document (NVDA-style auto focus mode). Extensions may veto or force
//! > auto-switching. Every transition emits `SetGrabSet(mode.grab_set())`; `InputHelp` uses
//! > `GrabKeyboard`. The full table goes in `docs/design/modes.md` (open item)."
//!
//! The table is `docs/design/modes.md` section 3. `PassThrough` and `InputHelp` remember the base
//! mode they return to ([`BaseMode`], ADR-0005 5.1). TBD: the extension veto hook.

use gorca_input_api::{Chord, GrabSet, InputContext, ModeKind};
use gorca_model::{DocId, DocNodeId};

use crate::commands::RuntimeGate;

pub use crate::review::{ReviewCursor, ReviewFrom, ReviewOrigin};

/// Virtual-cursor position in a web document: a node and a scalar offset inside the node's own
/// text (browse-mode design 7.1). Replaces the scaffold `DocCursor`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WebCursor {
    pub node: DocNodeId,
    pub local: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PassScope {
    OneKey,
    UntilToggle,
}

/// Identity of an open chooser (ADR-0034 §2.1). Late messages and lane aborts carry it and are
/// dropped once the mode changed.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct ChooserId(pub u64);

/// Identity of an open prompt (ADR-0034 §2.1).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct PromptId(pub u64);

/// What a prompt asks for (ADR-0034 §2.5); the closed Phase 3 set.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PromptKind {
    Find,
}

/// Identity of an open modal mode for `Abort`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ModeId {
    Chooser(ChooserId),
    Prompt(PromptId),
}

/// Why a chooser or prompt is being aborted (ADR-0034 §2.1, MD-7).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum AbortReason {
    /// No Reader answer within one second; the input lane already committed the safe grab set.
    Stall,
    /// Five minutes without a key; a prompt is cancelled, never submitted.
    Idle,
    /// The chooser source or the prompt provider disappeared.
    SourceGone,
    /// The review/document surface the mode acted on is gone.
    SurfaceGone,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Mode {
    /// Follow system focus; keys pass through.
    Focus,
    /// Virtual cursor over the document mirror.
    Browse {
        doc: DocId,
        sticky: bool,
    },
    /// Flat/object review; terminal review (ADR-0006).
    Review {
        origin: ReviewOrigin,
        cursor: ReviewCursor,
    },
    PassThrough {
        scope: PassScope,
        resume: BaseMode,
    },
    /// Learn mode: keys are described, not executed.
    InputHelp {
        resume: BaseMode,
    },
    /// In-reader list (ADR-0034 §2.1). Never nests; `resume` is always a base mode.
    Chooser {
        id: ChooserId,
        resume: BaseMode,
    },
    /// Single-line text prompt (ADR-0034 §2.1). Never nests; `resume` is always a base mode.
    Prompt {
        id: PromptId,
        resume: BaseMode,
    },
    /// Map surface navigation (ADR-0002 §8, ADR-0039 §5.3). `resume` restores the previous base
    /// mode and position on exit; map navigation state lives in the Reader's map session.
    Map {
        resume: BaseMode,
    },
}

/// The modes `PassThrough` and `InputHelp` return to. Never nests.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BaseMode {
    Focus,
    Browse {
        doc: DocId,
        sticky: bool,
    },
    Review {
        origin: ReviewOrigin,
        cursor: ReviewCursor,
    },
}

impl BaseMode {
    fn into_mode(self) -> Mode {
        match self {
            BaseMode::Focus => Mode::Focus,
            BaseMode::Browse { doc, sticky } => Mode::Browse { doc, sticky },
            BaseMode::Review { origin, cursor } => Mode::Review { origin, cursor },
        }
    }

    pub fn kind(self) -> ModeKind {
        match self {
            BaseMode::Focus => ModeKind::Focus,
            BaseMode::Browse { .. } => ModeKind::Browse,
            BaseMode::Review { .. } => ModeKind::Review,
        }
    }
}

/// The non-gorca chords of the commands behind one runtime gate (ADR-0025 RG-1), compiled like the
/// ordinary ones. They are part of a grab set only while `ModeKeys::open_gates` has the gate's bit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatedGrabs {
    pub gate: RuntimeGate,
    /// Plain chords (expanded over the lock states on the wire).
    pub chords: Vec<Chord>,
    /// Keypad chords, exact (Num Lock off only, RG-3).
    pub exact: Vec<Chord>,
}

/// The non-gorca chords of the `hatch` commands for one mode (ADR-0032 UP-2): the pinned grab
/// set keeps exactly the gorca modifiers and these chords, even if a hatch command is rebound to
/// a chord without the gorca modifier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HatchGrabs {
    pub mode: ModeKind,
    /// Plain chords (expanded over the lock states on the wire).
    pub plain: Vec<Chord>,
    /// Keypad chords, exact.
    pub exact: Vec<Chord>,
}

/// Key material the grab sets are built from. K-1: grab sets are minimal.
#[derive(Clone, Debug, Default)]
pub struct ModeKeys {
    /// Chords of runtime-gated commands (pointer emulation), one entry per gate.
    pub gated: Vec<GatedGrabs>,
    /// Bits of the gates that are open now ([`RuntimeGate::bit`]); owned by the Reader, never by
    /// the settings snapshot.
    pub open_gates: u8,
    /// gorca's modifier keysym(s), for example Insert or Caps Lock.
    pub modifiers: Vec<u32>,
    /// Explicit command chords, expanded over the lock states on the wire.
    pub commands: Vec<Chord>,
    /// Keypad command chords, exact (Num Lock changes their keysym, K-6a, K-8a).
    pub exact: Vec<Chord>,
    /// Quick-navigation keys, grabbed only in Browse mode.
    pub quick_nav: Vec<Chord>,
    /// The bare single-letter quick-navigation chords (a subset of `quick_nav`): not grabbed
    /// while single-letter navigation is off.
    pub letters: Vec<Chord>,
    /// The chord(s) of `browse.tab_next`: grabbed (a subset of `quick_nav`) only while a target
    /// exists after the browse cursor, otherwise the key goes to the page (D-2).
    pub tab_next: Vec<Chord>,
    /// The chord(s) of `browse.tab_prev`, same rule for a target before the cursor.
    pub tab_prev: Vec<Chord>,
    /// Chords bound in the map context (`map.*`; shipped defaults live in `[keymap.map]`).
    pub map_commands: Vec<Chord>,
    /// Keypad map-context command chords, exact.
    pub map_exact: Vec<Chord>,
    /// The chord(s) that leave pass-through.
    pub pass_through_exit: Vec<Chord>,
    /// The chord(s) bound to `browse.escape`: grabbed only in auto focus mode (modes.md 2).
    pub web_escape: Vec<Chord>,
    /// What add-on pass-through key sets are compiled against (ADR-0032): rebuilt with the keymap.
    pub pass: std::sync::Arc<crate::commands::PassIndex>,
    /// The chords of `hatch` commands per mode (ADR-0032 UP-2): the pinned grab set.
    pub hatch: Vec<HatchGrabs>,
}

impl ModeKeys {
    /// ADR-0032 UP-2: the grab set of a pinned scope in mode context `ctx`: exactly the gorca
    /// modifiers and the chords of `hatch` commands. Gorca-modifier chords need no grab of their
    /// own (Mutter swallows every key while a grabbed modifier is held), and no other command is
    /// grabbed; everything else reaches the application.
    pub fn pinned_grab_set(&self, ctx: InputContext) -> GrabSet {
        let mut set = GrabSet {
            ctx,
            ..GrabSet::default()
        };
        set.modifiers.extend(self.modifiers.iter().copied());
        if let Some(h) = self.hatch.iter().find(|h| h.mode == ctx.mode) {
            set.chords.extend(h.plain.iter().copied());
            set.exact.extend(h.exact.iter().copied());
        }
        set
    }

    /// Add the chords of every open gate to `set` (modes that grab command chords only).
    fn add_open_gates(&self, set: &mut GrabSet) {
        for g in &self.gated {
            if self.open_gates & g.gate.bit() != 0 {
                set.chords.extend(g.chords.iter().copied());
                set.exact.extend(g.exact.iter().copied());
            }
        }
    }
}

impl Mode {
    /// The base mode, or `None` while a modal mode (pass-through, learn mode, chooser, prompt) is
    /// active.
    pub fn base(self) -> Option<BaseMode> {
        match self {
            Mode::Focus => Some(BaseMode::Focus),
            Mode::Browse { doc, sticky } => Some(BaseMode::Browse { doc, sticky }),
            Mode::Review { origin, cursor } => Some(BaseMode::Review { origin, cursor }),
            Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. }
            | Mode::Map { .. } => None,
        }
    }

    /// The base mode in effect, looking through every modal mode.
    pub fn resume_base(self) -> BaseMode {
        match self {
            Mode::PassThrough { resume, .. }
            | Mode::InputHelp { resume }
            | Mode::Chooser { resume, .. }
            | Mode::Prompt { resume, .. }
            | Mode::Map { resume } => resume,
            Mode::Focus => BaseMode::Focus,
            Mode::Browse { doc, sticky } => BaseMode::Browse { doc, sticky },
            Mode::Review { origin, cursor } => BaseMode::Review { origin, cursor },
        }
    }

    /// MD-6: while a chooser or prompt is open, focus changes and follow-cursor effects are
    /// tracked by the Reader but applied only once the mode closes.
    pub fn defers_follow_cursor(self) -> bool {
        matches!(self, Mode::Chooser { .. } | Mode::Prompt { .. })
    }

    /// The fieldless mirror the keymap is keyed by.
    pub fn context(self) -> InputContext {
        match self {
            Mode::Focus => InputContext::of(ModeKind::Focus),
            Mode::Browse { .. } => InputContext::of(ModeKind::Browse),
            Mode::Review { .. } => InputContext::of(ModeKind::Review),
            Mode::PassThrough { resume, .. } => InputContext {
                mode: ModeKind::PassThrough,
                resume: resume.kind(),
                id: 0,
            },
            Mode::InputHelp { resume } => InputContext {
                mode: ModeKind::InputHelp,
                resume: resume.kind(),
                id: 0,
            },
            Mode::Chooser { id, resume } => {
                InputContext::modal(ModeKind::Chooser, resume.kind(), id.0)
            }
            Mode::Prompt { id, resume } => {
                InputContext::modal(ModeKind::Prompt, resume.kind(), id.0)
            }
            Mode::Map { .. } => InputContext::of(ModeKind::Map),
        }
    }

    /// The grab set for this mode (K-1: minimal), published together with its lookup context.
    pub fn grab_set(&self, keys: &ModeKeys) -> GrabSet {
        let mut set = GrabSet {
            ctx: self.context(),
            ..GrabSet::default()
        };
        match self {
            Mode::Focus | Mode::Review { .. } => {
                set.modifiers.extend(keys.modifiers.iter().copied());
                set.chords.extend(keys.commands.iter().copied());
                set.exact.extend(keys.exact.iter().copied());
                keys.add_open_gates(&mut set);
            }
            Mode::Map { .. } => {
                set.modifiers.extend(keys.modifiers.iter().copied());
                set.chords.extend(keys.commands.iter().copied());
                set.chords.extend(keys.map_commands.iter().copied());
                set.exact.extend(keys.exact.iter().copied());
                set.exact.extend(keys.map_exact.iter().copied());
                keys.add_open_gates(&mut set);
            }
            Mode::Browse { .. } => {
                set.modifiers.extend(keys.modifiers.iter().copied());
                set.chords.extend(keys.commands.iter().copied());
                set.chords.extend(keys.quick_nav.iter().copied());
                set.exact.extend(keys.exact.iter().copied());
                keys.add_open_gates(&mut set);
            }
            // Pass-next-key: nothing is grabbed, not even the modifiers, so the next key or
            // chord reaches the application natively (ADR-0005 5.3).
            Mode::PassThrough { .. } => {
                set.chords.extend(keys.pass_through_exit.iter().copied());
            }
            // Learn mode: everything, with the modifiers kept so the double tap still works.
            // Chooser and Prompt commit the same way (ADR-0034 §2.2): the lane looks their own
            // table, the bypass list and printable entry keys up from the compiled keymap.
            Mode::InputHelp { .. } | Mode::Chooser { .. } | Mode::Prompt { .. } => {
                set.grab_all = true;
                set.modifiers.extend(keys.modifiers.iter().copied());
            }
        }
        set
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ModeMsg {
    EnterBrowse {
        doc: DocId,
    },
    ExitBrowse,
    EnterReview {
        origin: ReviewOrigin,
        cursor: ReviewCursor,
    },
    ExitReview,
    /// Enter the map surface (ADR-0002 §8): from Focus/Browse/Review the base mode is kept as
    /// the resume mode; map session state is established by the Reader.
    EnterMap,
    /// Leave the map and restore the resume base mode and position.
    ExitMap,
    StartPassThrough(PassScope),
    /// The single key went through, or the user toggled pass-through off.
    EndPassThrough,
    ToggleInputHelp,
    /// Escape, idle timeout or Reader stall: leave learn mode.
    InputHelpExit,
    /// Focus entered a document (auto browse unless the user disabled it).
    FocusEnteredDocument {
        doc: DocId,
    },
    /// Focus entered an editable control inside a document (auto focus mode, unless sticky).
    FocusEnteredEditable,
    FocusLeftDocument,
    /// Open a chooser (ADR-0034 §2.1). From Focus, Browse or Review the current base mode is
    /// kept; from InputHelp learn ends first and learn's resume is kept; from PassThrough nothing
    /// opens. MD-5: from Chooser or Prompt the open mode is replaced, with the same resume.
    OpenChooser {
        id: ChooserId,
    },
    /// Open a prompt; same resume rules as `OpenChooser`. `kind` is for the prompt engine.
    OpenPrompt {
        id: PromptId,
        kind: PromptKind,
    },
    /// Escape or `chooser.close` in Chooser: close, nothing applied.
    ChooserClose,
    /// Enter (default action) or Shift+Enter (secondary) or `chooser.activate*`: close and run
    /// the action under the new epoch. Validity is checked by the Reader before sending.
    ChooserActivate {
        secondary: bool,
    },
    /// Return or KP_Enter in Prompt: close and hand the non-empty query to the provider.
    PromptSubmit,
    /// Escape or `prompt.cancel` in Prompt: close, the draft is discarded.
    PromptCancel,
    /// Abort a modal mode (lane stall/idle, source gone, surface gone). Dropped unless `id`
    /// matches the open mode (late messages).
    Abort {
        id: ModeId,
        reason: AbortReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModeEffect {
    /// "The epoch also advances on every mode change."
    AdvanceEpoch,
    SetGrabSet(GrabSet),
}

impl Mode {
    /// Pure transition function. Returns the new mode and, when the mode changed, the effects.
    pub fn step(self, msg: ModeMsg, keys: &ModeKeys) -> (Mode, Vec<ModeEffect>) {
        let next = self.next(msg);
        if next == self {
            return (self, Vec::new());
        }
        let effects = vec![
            ModeEffect::AdvanceEpoch,
            ModeEffect::SetGrabSet(next.grab_set(keys)),
        ];
        (next, effects)
    }

    fn next(self, msg: ModeMsg) -> Mode {
        match msg {
            ModeMsg::EnterBrowse { doc } => match self {
                Mode::Focus | Mode::Browse { .. } | Mode::Review { .. } => {
                    Mode::Browse { doc, sticky: false }
                }
                Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::ExitBrowse => match self {
                Mode::Browse { .. } => Mode::Focus,
                Mode::Focus
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::EnterReview { origin, cursor } => match self {
                Mode::Focus | Mode::Browse { .. } | Mode::Review { .. } => {
                    Mode::Review { origin, cursor }
                }
                Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::ExitReview => match self {
                Mode::Review { origin, .. } => match origin.from {
                    ReviewFrom::Focus => Mode::Focus,
                    ReviewFrom::Browse { doc, sticky } => Mode::Browse { doc, sticky },
                },
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Map { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. } => self,
            },
            ModeMsg::EnterMap => match self {
                Mode::Focus | Mode::Browse { .. } | Mode::Review { .. } => Mode::Map {
                    resume: self.resume_base(),
                },
                Mode::Map { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. } => self,
            },
            ModeMsg::ExitMap => match self {
                Mode::Map { resume } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. } => self,
            },
            ModeMsg::StartPassThrough(scope) => match self {
                Mode::Focus | Mode::Browse { .. } | Mode::Review { .. } => Mode::PassThrough {
                    scope,
                    resume: self.resume_base(),
                },
                // Replaces a running pass-through; the base to return to is kept (MD-2).
                Mode::PassThrough { resume, .. } => Mode::PassThrough { scope, resume },
                Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::EndPassThrough => match self {
                Mode::PassThrough { resume, .. } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::ToggleInputHelp => match self {
                Mode::InputHelp { resume } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. } => Mode::InputHelp {
                    resume: self.resume_base(),
                },
                // A chooser, prompt or the map owns the keyboard; learn does not open over it.
                Mode::Chooser { .. } | Mode::Prompt { .. } | Mode::Map { .. } => self,
            },
            // Escape, the idle timeout and a stalled Reader (LM-3): leave learn mode, never enter.
            ModeMsg::InputHelpExit => match self {
                Mode::InputHelp { resume } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            // MD-6: focus changes are tracked while a chooser or prompt is open; the mode does
            // not change and the resume base is applied once the mode closes.
            ModeMsg::FocusEnteredDocument { doc } => match self {
                Mode::Focus => Mode::Browse { doc, sticky: false },
                Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::FocusEnteredEditable => match self {
                Mode::Browse { sticky: false, .. } => Mode::Focus,
                Mode::Browse { sticky: true, .. }
                | Mode::Focus
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::FocusLeftDocument => match self {
                Mode::Browse { .. } => Mode::Focus,
                Mode::Focus
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::OpenChooser { id } => match self {
                Mode::Focus | Mode::Browse { .. } | Mode::Review { .. } => Mode::Chooser {
                    id,
                    resume: self.resume_base(),
                },
                // Learn ends first; its own resume is kept (ADR-0034 §2.1).
                Mode::InputHelp { resume } => Mode::Chooser { id, resume },
                // MD-5: replace, same resume; no intermediate base mode.
                Mode::Chooser { resume, .. } | Mode::Prompt { resume, .. } => {
                    Mode::Chooser { id, resume }
                }
                Mode::PassThrough { .. } | Mode::Map { .. } => self,
            },
            ModeMsg::OpenPrompt { id, kind: _ } => match self {
                Mode::Focus | Mode::Browse { .. } | Mode::Review { .. } => Mode::Prompt {
                    id,
                    resume: self.resume_base(),
                },
                Mode::InputHelp { resume } => Mode::Prompt { id, resume },
                Mode::Chooser { resume, .. } | Mode::Prompt { resume, .. } => {
                    Mode::Prompt { id, resume }
                }
                Mode::PassThrough { .. } | Mode::Map { .. } => self,
            },
            ModeMsg::ChooserClose => match self {
                Mode::Chooser { resume, .. } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::PromptCancel => match self {
                Mode::Prompt { resume, .. } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::ChooserActivate { secondary: _ } => match self {
                Mode::Chooser { resume, .. } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::PromptSubmit => match self {
                Mode::Prompt { resume, .. } => resume.into_mode(),
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Map { .. } => self,
            },
            ModeMsg::Abort { id, reason } => match self {
                // The surface the mode acted on is gone: Focus is the only safe resume.
                Mode::Chooser {
                    id: current,
                    resume: _,
                } if ModeId::Chooser(current) == id && reason == AbortReason::SurfaceGone => {
                    Mode::Focus
                }
                Mode::Prompt {
                    id: current,
                    resume: _,
                } if ModeId::Prompt(current) == id && reason == AbortReason::SurfaceGone => {
                    Mode::Focus
                }
                Mode::Chooser {
                    id: current,
                    resume,
                } if ModeId::Chooser(current) == id => resume.into_mode(),
                Mode::Prompt {
                    id: current,
                    resume,
                } if ModeId::Prompt(current) == id => resume.into_mode(),
                // A wrong mode kind or a stale id after a replacement is dropped.
                Mode::Focus
                | Mode::Browse { .. }
                | Mode::Review { .. }
                | Mode::PassThrough { .. }
                | Mode::InputHelp { .. }
                | Mode::Chooser { .. }
                | Mode::Prompt { .. }
                | Mode::Map { .. } => self,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_input_api::Modifiers;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};

    const KP_INSERT: u32 = 0xff9e;

    fn keys() -> ModeKeys {
        ModeKeys {
            modifiers: vec![KP_INSERT],
            commands: vec![Chord {
                keysym: 0x68,
                modifiers: Modifiers::CONTROL,
            }],
            exact: Vec::new(),
            quick_nav: vec![Chord {
                keysym: 0x68,
                modifiers: Modifiers::empty(),
            }],
            pass_through_exit: vec![Chord {
                keysym: 0x70,
                modifiers: Modifiers::MOD1,
            }],
            web_escape: Vec::new(),
            letters: Vec::new(),
            tab_next: Vec::new(),
            tab_prev: Vec::new(),
            ..ModeKeys::default()
        }
    }

    fn node() -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(1),
        }
    }

    fn browse() -> Mode {
        Mode::Browse {
            doc: DocId(1),
            sticky: false,
        }
    }

    #[test]
    fn gated_chords_join_the_grab_set_only_while_their_gate_is_open() {
        let chord = Chord {
            keysym: 0xffaf,
            modifiers: Modifiers::empty(),
        };
        let mut k = keys();
        k.gated = vec![GatedGrabs {
            gate: RuntimeGate::Pointer,
            chords: Vec::new(),
            exact: vec![chord],
        }];
        for mode in [Mode::Focus, browse()] {
            assert!(
                !mode.grab_set(&k).exact.contains(&chord),
                "closed: {mode:?}"
            );
        }
        k.open_gates = RuntimeGate::Pointer.bit();
        for mode in [Mode::Focus, browse()] {
            let set = mode.grab_set(&k);
            assert!(set.exact.contains(&chord), "open: {mode:?}");
            assert!(!set.grab_all);
            assert_eq!(
                set.modifiers.len(),
                k.modifiers.len(),
                "modifiers unchanged"
            );
        }
        // Pass-through grabs nothing but its exit; learn mode grabs everything anyway.
        let pass = Mode::PassThrough {
            scope: PassScope::OneKey,
            resume: BaseMode::Focus,
        };
        assert!(pass.grab_set(&k).exact.is_empty());
    }

    #[test]
    fn grab_sets_are_minimal_and_mode_specific() {
        let k = keys();
        let focus = Mode::Focus.grab_set(&k);
        assert!(focus.modifiers.contains(&KP_INSERT));
        assert_eq!(focus.chords.len(), 1);

        // Quick-nav keys are grabbed only in Browse (K-1).
        let b = browse().grab_set(&k);
        assert_eq!(b.chords.len(), 2);
        assert!(b.contains(0x68, Modifiers::empty()));
        assert!(!focus.contains(0x68, Modifiers::empty()));

        let pt = Mode::PassThrough {
            scope: PassScope::OneKey,
            resume: BaseMode::Focus,
        }
        .grab_set(&k);
        assert!(
            pt.modifiers.is_empty(),
            "pass-next-key grabs nothing (ADR-0005 5.3)"
        );
        assert_eq!(pt.chords.len(), 1);

        let help = Mode::InputHelp {
            resume: BaseMode::Focus,
        }
        .grab_set(&k);
        assert!(help.grab_all);
        assert!(
            help.modifiers.contains(&KP_INSERT),
            "LM-1: modifiers stay grabbed"
        );
        assert_eq!(help.ctx.mode, ModeKind::InputHelp);
        assert_eq!(help.ctx.resume, ModeKind::Focus);
        assert_eq!(focus.ctx, InputContext::of(ModeKind::Focus));
    }

    #[test]
    fn every_real_transition_advances_the_epoch_and_sets_the_grab_set() {
        let k = keys();
        let (m, e) = Mode::Focus.step(ModeMsg::EnterBrowse { doc: DocId(1) }, &k);
        assert_eq!(m, browse());
        assert_eq!(e[0], ModeEffect::AdvanceEpoch);
        assert_eq!(e[1], ModeEffect::SetGrabSet(browse().grab_set(&k)));
    }

    #[test]
    fn no_op_transitions_emit_nothing() {
        let k = keys();
        let (m, e) = Mode::Focus.step(ModeMsg::ExitBrowse, &k);
        assert_eq!(m, Mode::Focus);
        assert!(e.is_empty());
    }

    #[test]
    fn auto_mode_switching_follows_focus_unless_sticky() {
        let k = keys();
        let (m, _) = Mode::Focus.step(ModeMsg::FocusEnteredDocument { doc: DocId(1) }, &k);
        assert_eq!(m, browse());
        let (m, _) = m.step(ModeMsg::FocusEnteredEditable, &k);
        assert_eq!(m, Mode::Focus);
        let sticky = Mode::Browse {
            doc: DocId(1),
            sticky: true,
        };
        assert_eq!(sticky.step(ModeMsg::FocusEnteredEditable, &k).0, sticky);
        assert_eq!(browse().step(ModeMsg::FocusLeftDocument, &k).0, Mode::Focus);
    }

    #[test]
    fn input_help_toggles_from_anywhere_and_blocks_other_modes() {
        let k = keys();
        for m in [
            Mode::Focus,
            browse(),
            Mode::PassThrough {
                scope: PassScope::UntilToggle,
                resume: BaseMode::Focus,
            },
        ] {
            let (h, _) = m.step(ModeMsg::ToggleInputHelp, &k);
            assert_eq!(
                h,
                Mode::InputHelp {
                    resume: m.resume_base()
                }
            );
            assert_eq!(h.step(ModeMsg::EnterBrowse { doc: DocId(1) }, &k).0, h);
            // Toggling off returns to the mode learn mode was entered from (never to Focus
            // by accident once Browse exists).
            assert_eq!(
                h.step(ModeMsg::ToggleInputHelp, &k).0,
                m.resume_base().into_mode()
            );
            assert_eq!(
                h.step(ModeMsg::InputHelpExit, &k).0,
                m.resume_base().into_mode()
            );
        }
        assert_eq!(Mode::Focus.step(ModeMsg::InputHelpExit, &k).0, Mode::Focus);
    }

    #[test]
    fn pass_through_and_learn_mode_resume_browse() {
        let k = keys();
        let (p, e) = browse().step(ModeMsg::StartPassThrough(PassScope::OneKey), &k);
        assert_eq!(e.len(), 2);
        assert_eq!(p.step(ModeMsg::EndPassThrough, &k).0, browse());
        let (h, _) = p.step(ModeMsg::ToggleInputHelp, &k);
        assert_eq!(h.step(ModeMsg::ToggleInputHelp, &k).0, browse());
        assert_eq!(h.context().resume, ModeKind::Browse);
    }

    #[test]
    fn review_and_pass_through_round_trips() {
        let k = keys();
        let rc = ReviewCursor::at(node(), crate::review::ReviewKind::Screen);
        let origin = ReviewOrigin {
            node: node().into(),
            from: ReviewFrom::Focus,
        };
        let (r, _) = Mode::Focus.step(ModeMsg::EnterReview { origin, cursor: rc }, &k);
        assert!(matches!(r, Mode::Review { .. }));
        assert_eq!(r.step(ModeMsg::ExitReview, &k).0, Mode::Focus);
        let (p, _) = r.step(ModeMsg::StartPassThrough(PassScope::OneKey), &k);
        assert_eq!(
            p,
            Mode::PassThrough {
                scope: PassScope::OneKey,
                resume: BaseMode::Review { origin, cursor: rc }
            }
        );
        assert_eq!(p.step(ModeMsg::EndPassThrough, &k).0, r);
    }

    #[test]
    fn leaving_review_returns_to_where_it_started() {
        let k = keys();
        let rc = ReviewCursor::at(node(), crate::review::ReviewKind::Object);
        let origin = ReviewOrigin {
            node: node().into(),
            from: ReviewFrom::Browse {
                doc: DocId(1),
                sticky: true,
            },
        };
        let (r, e) = browse().step(ModeMsg::EnterReview { origin, cursor: rc }, &k);
        assert_eq!(e.len(), 2, "mode change: epoch and grab set");
        let sticky = Mode::Browse {
            doc: DocId(1),
            sticky: true,
        };
        assert_eq!(r.step(ModeMsg::ExitReview, &k).0, sticky);
        // Replacing the cursor in place is not a mode change (the Reader does it directly).
        let (same, e) = r.step(ModeMsg::EnterReview { origin, cursor: rc }, &k);
        assert_eq!(same, r);
        assert!(e.is_empty());
    }

    const CHOOSER: ChooserId = ChooserId(11);
    const PROMPT: PromptId = PromptId(22);

    fn chooser(resume: BaseMode) -> Mode {
        Mode::Chooser {
            id: CHOOSER,
            resume,
        }
    }

    fn prompt(resume: BaseMode) -> Mode {
        Mode::Prompt { id: PROMPT, resume }
    }

    fn review_mode() -> Mode {
        let rc = ReviewCursor::at(node(), crate::review::ReviewKind::Screen);
        Mode::Review {
            origin: ReviewOrigin {
                node: node().into(),
                from: ReviewFrom::Focus,
            },
            cursor: rc,
        }
    }

    fn review_base() -> BaseMode {
        match review_mode() {
            Mode::Review { origin, cursor } => BaseMode::Review { origin, cursor },
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Map { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. } => unreachable!(),
        }
    }

    fn every_mode() -> Vec<Mode> {
        vec![
            Mode::Focus,
            browse(),
            review_mode(),
            Mode::PassThrough {
                scope: PassScope::OneKey,
                resume: BaseMode::Focus,
            },
            Mode::InputHelp {
                resume: BaseMode::Focus,
            },
            chooser(BaseMode::Browse {
                doc: DocId(1),
                sticky: false,
            }),
            prompt(review_base()),
        ]
    }

    fn every_msg() -> Vec<ModeMsg> {
        let rc = ReviewCursor::at(node(), crate::review::ReviewKind::Screen);
        let origin = ReviewOrigin {
            node: node().into(),
            from: ReviewFrom::Focus,
        };
        let mut out = vec![
            ModeMsg::EnterBrowse { doc: DocId(2) },
            ModeMsg::ExitBrowse,
            ModeMsg::EnterReview { origin, cursor: rc },
            ModeMsg::ExitReview,
            ModeMsg::StartPassThrough(PassScope::UntilToggle),
            ModeMsg::EndPassThrough,
            ModeMsg::ToggleInputHelp,
            ModeMsg::InputHelpExit,
            ModeMsg::FocusEnteredDocument { doc: DocId(3) },
            ModeMsg::FocusEnteredEditable,
            ModeMsg::FocusLeftDocument,
            ModeMsg::OpenChooser { id: ChooserId(99) },
            ModeMsg::OpenPrompt {
                id: PromptId(99),
                kind: PromptKind::Find,
            },
            ModeMsg::ChooserClose,
            ModeMsg::ChooserActivate { secondary: false },
            ModeMsg::ChooserActivate { secondary: true },
            ModeMsg::PromptSubmit,
            ModeMsg::PromptCancel,
        ];
        for reason in [
            AbortReason::Stall,
            AbortReason::Idle,
            AbortReason::SourceGone,
            AbortReason::SurfaceGone,
        ] {
            out.push(ModeMsg::Abort {
                id: ModeId::Chooser(CHOOSER),
                reason,
            });
            out.push(ModeMsg::Abort {
                id: ModeId::Prompt(PROMPT),
                reason,
            });
        }
        // A stale abort for an id no mode holds.
        out.push(ModeMsg::Abort {
            id: ModeId::Chooser(ChooserId(1234)),
            reason: AbortReason::Stall,
        });
        out.push(ModeMsg::Abort {
            id: ModeId::Prompt(PromptId(1234)),
            reason: AbortReason::Idle,
        });
        out
    }

    /// MD-1: every real transition from every mode advances the epoch and emits the new mode's
    /// grab set; a no-op transition emits nothing. Also checks the grab-set/context pairing for
    /// every result, including the two new modal modes.
    #[test]
    fn every_transition_from_every_mode_is_epoch_and_grab_set_or_a_noop() {
        let k = keys();
        let modes = every_mode();
        let msgs = every_msg();
        for start in modes {
            for msg in &msgs {
                let (next, fx) = start.step(*msg, &k);
                if next == start {
                    assert!(fx.is_empty(), "{start:?} + {msg:?} is a no-op with effects");
                    continue;
                }
                assert_eq!(fx.len(), 2, "{start:?} + {msg:?}: MD-1 two effects");
                assert_eq!(fx[0], ModeEffect::AdvanceEpoch, "{start:?} + {msg:?}");
                assert_eq!(
                    fx[1],
                    ModeEffect::SetGrabSet(next.grab_set(&k)),
                    "{start:?} + {msg:?}"
                );
                // Every published context describes the new mode and its base.
                let ctx = next.context();
                assert_eq!(ctx.mode, next.grab_set(&k).ctx.mode);
                assert_eq!(ctx.resume, next.resume_base().kind());
                assert_eq!(ctx.id, next.grab_set(&k).ctx.id);
            }
        }
    }

    #[test]
    fn chooser_and_prompt_grab_everything_with_their_id_in_the_context() {
        let k = keys();
        let c = chooser(BaseMode::Browse {
            doc: DocId(1),
            sticky: false,
        });
        let set = c.grab_set(&k);
        assert!(set.grab_all);
        assert!(set.modifiers.contains(&KP_INSERT), "modifiers stay grabbed");
        assert_eq!(
            set.ctx,
            InputContext::modal(ModeKind::Chooser, ModeKind::Browse, CHOOSER.0)
        );
        assert_eq!(c.base(), None);
        assert_eq!(
            c.resume_base(),
            BaseMode::Browse {
                doc: DocId(1),
                sticky: false
            }
        );
        assert!(c.defers_follow_cursor());
        let p = prompt(review_base());
        let set = p.grab_set(&k);
        assert!(set.grab_all);
        assert!(set.modifiers.contains(&KP_INSERT));
        assert_eq!(
            set.ctx,
            InputContext::modal(ModeKind::Prompt, ModeKind::Review, PROMPT.0)
        );
        assert_eq!(p.base(), None);
        assert!(p.defers_follow_cursor());
        assert!(!Mode::Focus.defers_follow_cursor());
    }

    #[test]
    fn opening_stores_the_base_mode_and_learn_mode_hands_over_its_resume() {
        let k = keys();
        let (m, fx) = browse().step(ModeMsg::OpenChooser { id: CHOOSER }, &k);
        assert_eq!(
            m,
            chooser(BaseMode::Browse {
                doc: DocId(1),
                sticky: false
            })
        );
        assert_eq!(fx.len(), 2);
        let (r, _) = review_mode().step(
            ModeMsg::OpenPrompt {
                id: PROMPT,
                kind: PromptKind::Find,
            },
            &k,
        );
        assert_eq!(r, prompt(review_base()));
        // From learn mode: learn ends first; its own resume is kept.
        let help = Mode::InputHelp {
            resume: BaseMode::Browse {
                doc: DocId(1),
                sticky: true,
            },
        };
        let (m, _) = help.step(ModeMsg::OpenChooser { id: CHOOSER }, &k);
        assert_eq!(
            m,
            chooser(BaseMode::Browse {
                doc: DocId(1),
                sticky: true
            })
        );
        // From pass-through nothing opens (the keys are the application's).
        let pass = Mode::PassThrough {
            scope: PassScope::OneKey,
            resume: BaseMode::Focus,
        };
        assert_eq!(
            pass.step(ModeMsg::OpenChooser { id: CHOOSER }, &k).1.len(),
            0
        );
        assert_eq!(
            pass.step(
                ModeMsg::OpenPrompt {
                    id: PROMPT,
                    kind: PromptKind::Find
                },
                &k
            )
            .1
            .len(),
            0
        );
    }

    #[test]
    fn chooser_and_prompt_replace_each_other_without_nesting_md5() {
        let k = keys();
        let base = BaseMode::Browse {
            doc: DocId(1),
            sticky: true,
        };
        let c = chooser(base);
        let (p, fx) = c.step(
            ModeMsg::OpenPrompt {
                id: PromptId(5),
                kind: PromptKind::Find,
            },
            &k,
        );
        assert_eq!(
            p,
            Mode::Prompt {
                id: PromptId(5),
                resume: base
            },
            "MD-5: replaced directly with the same resume"
        );
        assert_eq!(fx.len(), 2);
        let (c2, _) = p.step(ModeMsg::OpenChooser { id: ChooserId(6) }, &k);
        assert_eq!(
            c2,
            Mode::Chooser {
                id: ChooserId(6),
                resume: base
            }
        );
        // A second OpenChooser replaces the id with the same resume.
        let (c3, _) = c2.step(ModeMsg::OpenChooser { id: ChooserId(7) }, &k);
        assert_eq!(
            c3,
            Mode::Chooser {
                id: ChooserId(7),
                resume: base
            }
        );
        // The old id no longer aborts the new chooser.
        let (same, fx) = c3.step(
            ModeMsg::Abort {
                id: ModeId::Chooser(ChooserId(6)),
                reason: AbortReason::SourceGone,
            },
            &k,
        );
        assert_eq!(same, c3);
        assert!(fx.is_empty());
        // Its own id does.
        let (back, fx) = c3.step(
            ModeMsg::Abort {
                id: ModeId::Chooser(ChooserId(7)),
                reason: AbortReason::SourceGone,
            },
            &k,
        );
        assert_eq!(
            back,
            Mode::Browse {
                doc: DocId(1),
                sticky: true
            }
        );
        assert_eq!(fx.len(), 2);
    }

    #[test]
    fn every_abort_reason_closes_with_its_resume_and_a_wrong_kind_or_id_is_dropped() {
        let k = keys();
        let base = BaseMode::Browse {
            doc: DocId(1),
            sticky: false,
        };
        let c = chooser(base);
        let p = prompt(review_base());
        for reason in [
            AbortReason::Stall,
            AbortReason::Idle,
            AbortReason::SourceGone,
            AbortReason::SurfaceGone,
        ] {
            let (m, fx) = c.step(
                ModeMsg::Abort {
                    id: ModeId::Chooser(CHOOSER),
                    reason,
                },
                &k,
            );
            let want = if reason == AbortReason::SurfaceGone {
                Mode::Focus
            } else {
                base.into_mode()
            };
            assert_eq!(m, want, "{reason:?}");
            assert_eq!(fx.len(), 2, "{reason:?}: MD-1");
            let (m, _) = p.step(
                ModeMsg::Abort {
                    id: ModeId::Prompt(PROMPT),
                    reason,
                },
                &k,
            );
            let want = if reason == AbortReason::SurfaceGone {
                Mode::Focus
            } else {
                review_mode()
            };
            assert_eq!(m, want, "{reason:?}");
        }
        // Wrong kind with a matching number, and wrong id.
        let wrong_kind = ModeMsg::Abort {
            id: ModeId::Prompt(PromptId(CHOOSER.0)),
            reason: AbortReason::Stall,
        };
        assert_eq!(c.step(wrong_kind, &k).1.len(), 0);
        let wrong_id = ModeMsg::Abort {
            id: ModeId::Chooser(ChooserId(1)),
            reason: AbortReason::Idle,
        };
        assert_eq!(c.step(wrong_id, &k).1.len(), 0);
        // Abort outside a modal mode is a no-op.
        assert_eq!(
            Mode::Focus
                .step(
                    ModeMsg::Abort {
                        id: ModeId::Chooser(CHOOSER),
                        reason: AbortReason::Stall
                    },
                    &k
                )
                .1
                .len(),
            0
        );
        // A stale abort never closes a prompt after a chooser already opened.
        let (p2, _) = c.step(
            ModeMsg::OpenPrompt {
                id: PROMPT,
                kind: PromptKind::Find,
            },
            &k,
        );
        assert_eq!(p2, prompt(base));
        assert_eq!(
            p2.step(
                ModeMsg::Abort {
                    id: ModeId::Chooser(CHOOSER),
                    reason: AbortReason::Stall
                },
                &k
            )
            .1
            .len(),
            0
        );
    }

    #[test]
    fn exit_messages_only_close_their_own_mode_and_return_to_the_base() {
        let k = keys();
        let base = BaseMode::Browse {
            doc: DocId(1),
            sticky: true,
        };
        let c = chooser(base);
        let p = prompt(review_base());
        assert_eq!(c.step(ModeMsg::ChooserClose, &k).0, base.into_mode());
        assert_eq!(
            c.step(ModeMsg::ChooserActivate { secondary: false }, &k).0,
            base.into_mode()
        );
        assert_eq!(
            c.step(ModeMsg::ChooserActivate { secondary: true }, &k).0,
            base.into_mode()
        );
        assert_eq!(p.step(ModeMsg::PromptCancel, &k).0, review_mode());
        assert_eq!(p.step(ModeMsg::PromptSubmit, &k).0, review_mode());
        // Mismatched exits change nothing.
        for msg in [
            ModeMsg::PromptCancel,
            ModeMsg::PromptSubmit,
            ModeMsg::ExitReview,
            ModeMsg::ExitBrowse,
            ModeMsg::EndPassThrough,
            ModeMsg::InputHelpExit,
            ModeMsg::ToggleInputHelp,
            ModeMsg::StartPassThrough(PassScope::OneKey),
        ] {
            assert_eq!(c.step(msg, &k).0, c, "chooser + {msg:?}");
        }
        for msg in [
            ModeMsg::ChooserClose,
            ModeMsg::ChooserActivate { secondary: false },
            ModeMsg::ChooserActivate { secondary: true },
            ModeMsg::ExitReview,
            ModeMsg::ExitBrowse,
            ModeMsg::EndPassThrough,
            ModeMsg::InputHelpExit,
            ModeMsg::ToggleInputHelp,
            ModeMsg::StartPassThrough(PassScope::OneKey),
        ] {
            assert_eq!(p.step(msg, &k).0, p, "prompt + {msg:?}");
        }
    }

    /// MD-6: focus changes while a chooser or prompt is open do not switch the mode (follow
    /// effects are deferred); the resume base stays as it was and is reached on close.
    #[test]
    fn focus_changes_are_deferred_while_a_chooser_or_prompt_is_open() {
        let k = keys();
        let base = BaseMode::Browse {
            doc: DocId(1),
            sticky: false,
        };
        for m in [chooser(base), prompt(base)] {
            for msg in [
                ModeMsg::FocusEnteredDocument { doc: DocId(9) },
                ModeMsg::FocusEnteredEditable,
                ModeMsg::FocusLeftDocument,
            ] {
                let (after, fx) = m.step(msg, &k);
                assert_eq!(after, m, "{m:?} + {msg:?}: deferred");
                assert!(fx.is_empty(), "{m:?} + {msg:?}: no grab churn");
            }
        }
        // Closing restores the base captured at open, never the deferred focus.
        let (closed, _) = chooser(base).step(ModeMsg::ChooserClose, &k);
        assert_eq!(closed, browse());
    }
    #[test]
    fn map_mode_enters_from_base_modes_keeps_resume_and_blocks_nesting() {
        let k = keys();
        for base in [Mode::Focus, browse(), review_mode()] {
            let (map, fx) = base.step(ModeMsg::EnterMap, &k);
            assert_eq!(
                map,
                Mode::Map {
                    resume: base.resume_base()
                }
            );
            assert_eq!(fx[0], ModeEffect::AdvanceEpoch);
            let set = map.grab_set(&k);
            assert_eq!(set.ctx, InputContext::of(ModeKind::Map));
            assert!(set.modifiers.contains(&KP_INSERT));
            // Re-entering is a no-op; exiting restores the captured base mode.
            assert_eq!(map.step(ModeMsg::EnterMap, &k).0, map);
            assert_eq!(map.step(ModeMsg::ExitMap, &k).0, base);
        }
        // Modal modes keep the keyboard; learn does not open over the map.
        for modal in [
            Mode::PassThrough {
                scope: PassScope::OneKey,
                resume: BaseMode::Focus,
            },
            Mode::InputHelp {
                resume: BaseMode::Focus,
            },
            chooser(BaseMode::Focus),
            prompt(BaseMode::Focus),
        ] {
            assert_eq!(modal.step(ModeMsg::EnterMap, &k).0, modal);
        }
        let map = Mode::Map {
            resume: BaseMode::Focus,
        };
        for msg in [
            ModeMsg::EnterBrowse { doc: DocId(2) },
            ModeMsg::EnterReview {
                origin: ReviewOrigin {
                    node: node().into(),
                    from: ReviewFrom::Focus,
                },
                cursor: review_mode_cursor(),
            },
            ModeMsg::ToggleInputHelp,
            ModeMsg::OpenChooser { id: ChooserId(88) },
            ModeMsg::StartPassThrough(PassScope::OneKey),
        ] {
            assert_eq!(map.step(msg, &k).0, map);
        }
        // Focus changes never switch modes while the map owns the keyboard.
        for msg in [
            ModeMsg::FocusEnteredDocument { doc: DocId(3) },
            ModeMsg::FocusEnteredEditable,
            ModeMsg::FocusLeftDocument,
        ] {
            assert_eq!(map.step(msg, &k).0, map);
        }
    }

    fn review_mode_cursor() -> ReviewCursor {
        match review_mode() {
            Mode::Review { cursor, .. } => cursor,
            Mode::Focus
            | Mode::Browse { .. }
            | Mode::Map { .. }
            | Mode::PassThrough { .. }
            | Mode::InputHelp { .. }
            | Mode::Chooser { .. }
            | Mode::Prompt { .. } => unreachable!(),
        }
    }
}
