// SPDX-License-Identifier: GPL-3.0-or-later
//! Command metadata (ADR-0005 3.1): the static spec of every command and the name table.

use std::collections::HashMap;
use std::sync::OnceLock;

use gorca_config::ContextName;
use gorca_input_api::CmdId;

use super::table::{COUNT, CoreCmd, SPECS};

/// The milestone that implements a declared command.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Milestone {
    M3,
    M4,
    M5,
    M6,
    M7,
    M8,
    Later,
}

impl Milestone {
    pub fn name(self) -> &'static str {
        match self {
            Milestone::M3 => "M3",
            Milestone::M4 => "M4",
            Milestone::M5 => "M5",
            Milestone::M6 => "M6",
            Milestone::M7 => "M7",
            Milestone::M8 => "M8",
            Milestone::Later => "later",
        }
    }
}

/// `Planned` commands are bound in presets but inert: not grabbed, learn mode says "not
/// available yet" (KC-10).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Availability {
    Implemented,
    Planned(Milestone),
}

/// A runtime condition under which a command's non-gorca chords are grabbed (ADR-0025 RG-1). Static
/// availability stays `Implemented | Planned`; the grab compiler splits each mode's chords into
/// always-on and one set per gate, and the Reader adds a gate's set while the gate is open.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RuntimeGate {
    /// Pointer emulation: the helper is usable and `mouse.enabled` is on.
    Pointer,
    /// Virtual copy: `mode == Browse`, the selection model is `Virtual` and the focus is the
    /// browse document (ADR-0021 SM-7, ADR-0034 §2.6). Only Ctrl+C (`browse.copy`) uses it.
    VirtualCopy,
    /// Experimental preview coverage commands: effective `experimental.representation` on.
    Preview,
    /// Reserved related index (0.6c): `representation && related`.
    Related,
    /// Reserved summaries: `representation && related && summaries`.
    Summaries,
    /// Reserved experience map: `experience && experience_map`.
    ExperienceMap,
    /// Reserved content map: `representation && semantic_graph && map_surface`.
    Map,
}

impl RuntimeGate {
    pub const ALL: [RuntimeGate; 7] = [
        RuntimeGate::Pointer,
        RuntimeGate::VirtualCopy,
        RuntimeGate::Preview,
        RuntimeGate::Related,
        RuntimeGate::Summaries,
        RuntimeGate::ExperienceMap,
        RuntimeGate::Map,
    ];

    pub const fn bit(self) -> u8 {
        match self {
            RuntimeGate::Pointer => 0b1,
            RuntimeGate::VirtualCopy => 0b10,
            RuntimeGate::Preview => 0b100,
            RuntimeGate::Related => 0b1000,
            RuntimeGate::Summaries => 0b10000,
            RuntimeGate::ExperienceMap => 0b10_0000,
            RuntimeGate::Map => 0b100_0000,
        }
    }

    /// Whether this gate is a preview gate (its closed sentence is "preview disabled").
    pub const fn is_preview(self) -> bool {
        matches!(
            self,
            RuntimeGate::Preview
                | RuntimeGate::Related
                | RuntimeGate::Summaries
                | RuntimeGate::ExperienceMap
                | RuntimeGate::Map
        )
    }
}

/// The keymap contexts a command may be bound in (KC-8). Wide enough for the six contexts
/// (ADR-0034 §2.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ContextMask(u16);

impl ContextMask {
    pub const ANY: ContextMask = ContextMask(0b111_1111);
    pub const BROWSE_ONLY: ContextMask = ContextMask(0b00_0100);
    /// Browse and Review (ADR-0039 §7): map commands, never Focus/Chooser/Prompt.
    pub const BROWSE_REVIEW: ContextMask = ContextMask(0b00_1100);
    /// Focus, Browse and Review (ADR-0036 §4.1): preview commands, never Chooser/Prompt.
    pub const FOCUS_BROWSE_REVIEW: ContextMask = ContextMask(0b00_1110);
    pub const CHOOSER_ONLY: ContextMask = ContextMask(0b01_0000);
    pub const PROMPT_ONLY: ContextMask = ContextMask(0b10_0000);
    /// Map mode only (ADR-0002 §8.2, ADR-0039 §7).
    pub const MAP_ONLY: ContextMask = ContextMask(0b100_0000);
    /// Focus, Browse, Review and Map (open map from any navigation base).
    pub const FOCUS_BROWSE_REVIEW_MAP: ContextMask = ContextMask(0b100_1110);

    /// The mask allowing exactly `ctxs` (extension commands declare theirs in the manifest).
    pub fn of(ctxs: &[ContextName]) -> ContextMask {
        let mut bits = 0u16;
        for c in ctxs {
            bits |= bit(*c);
        }
        ContextMask(bits)
    }

    pub fn allows(self, ctx: ContextName) -> bool {
        self.0 & bit(ctx) != 0
    }
}

const fn bit(ctx: ContextName) -> u16 {
    match ctx {
        ContextName::Global => 0b00_0001,
        ContextName::Focus => 0b00_0010,
        ContextName::Browse => 0b00_0100,
        ContextName::Review => 0b00_1000,
        ContextName::Chooser => 0b01_0000,
        ContextName::Prompt => 0b10_0000,
        ContextName::Map => 0b100_0000,
    }
}

#[derive(Copy, Clone, Debug)]
pub struct CmdSpec {
    pub cmd: CoreCmd,
    /// Stable TOML name, for example `speech.rate_up`.
    pub name: &'static str,
    pub available: Availability,
    pub contexts: ContextMask,
    /// Highest press count the command distinguishes.
    pub max_press: u8,
    /// K-3: pressing the chord advances the epoch (default true).
    pub interrupts: bool,
    /// Modal modes in which the command runs unchanged even though their own table does not bind
    /// it (ADR-0034 §2.2).
    pub bypass: gorca_input_api::Bypass,
    /// Learn-mode description (catalog `cmd-<name>`).
    pub help: gorca_i18n::MsgId,
    /// The runtime gate of this command's non-gorca chords, if any (RG-1). `None`: grabbed whenever
    /// the command is implemented (KM-1).
    pub gate: Option<RuntimeGate>,
    /// An escape hatch (ADR-0032 PK-2(f)): whatever chord the user binds it to, no add-on can
    /// release the chord to the page, so the user always has a way out of a page's keys.
    pub hatch: bool,
}

impl CmdSpec {
    /// The learn-mode description in the UI language.
    pub fn help_text(&self) -> &'static str {
        gorca_i18n::t(self.help)
    }
}

impl CoreCmd {
    pub fn id(self) -> CmdId {
        CmdId(self as u32)
    }

    pub fn spec(self) -> &'static CmdSpec {
        &SPECS[self as usize]
    }

    pub fn name(self) -> &'static str {
        self.spec().name
    }

    pub fn from_id(id: CmdId) -> Option<CoreCmd> {
        let i = usize::try_from(id.0).ok()?;
        CoreCmd::ALL.get(i).copied()
    }

    pub fn is_implemented(self) -> bool {
        self.spec().available == Availability::Implemented
    }

    /// Voice settings and review moves repeat while the key is held (ADR-0006 RS-3: a held
    /// review key keeps moving, NVDA parity; the input lane debounces the rate).
    pub fn repeatable(self) -> bool {
        matches!(
            self,
            CoreCmd::ReviewPrevLine
                | CoreCmd::ReviewNextLine
                | CoreCmd::ReviewPrevWord
                | CoreCmd::ReviewNextWord
                | CoreCmd::ReviewPrevChar
                | CoreCmd::ReviewNextChar
                | CoreCmd::ObjectNext
                | CoreCmd::ObjectPrev
                | CoreCmd::ObjectNextInFlow
                | CoreCmd::ObjectPrevInFlow
                | CoreCmd::BrowseCursorNextLine
                | CoreCmd::BrowseCursorPrevLine
                | CoreCmd::BrowseCursorNextChar
                | CoreCmd::BrowseCursorPrevChar
                | CoreCmd::BrowseCursorNextWord
                | CoreCmd::BrowseCursorPrevWord
                | CoreCmd::BrowseCursorPageUp
                | CoreCmd::BrowseCursorPageDown
                | CoreCmd::BrowseCursorNextParagraph
                | CoreCmd::BrowseCursorPrevParagraph
                | CoreCmd::BrowseCursorNextSentence
                | CoreCmd::BrowseCursorPrevSentence
                | CoreCmd::BrowseSelectNextChar
                | CoreCmd::BrowseSelectPrevChar
                | CoreCmd::BrowseSelectNextWord
                | CoreCmd::BrowseSelectPrevWord
                | CoreCmd::BrowseSelectNextLine
                | CoreCmd::BrowseSelectPrevLine
                | CoreCmd::BrowseSelectPageUp
                | CoreCmd::BrowseSelectPageDown
                | CoreCmd::SpeechRingInc
                | CoreCmd::SpeechRingDec
                | CoreCmd::SpeechRingIncLarge
                | CoreCmd::SpeechRingDecLarge
                | CoreCmd::SpeechRateUp
                | CoreCmd::SpeechRateDown
                | CoreCmd::SpeechPitchUp
                | CoreCmd::SpeechPitchDown
                | CoreCmd::SpeechVolumeUp
                | CoreCmd::SpeechVolumeDown
                | CoreCmd::ChooserNext
                | CoreCmd::ChooserPrev
                | CoreCmd::ChooserPageDown
                | CoreCmd::ChooserPageUp
                | CoreCmd::ChooserCategoryNext
                | CoreCmd::ChooserCategoryPrev
                | CoreCmd::ChooserBackspace
                | CoreCmd::ChooserDeleteWord
                | CoreCmd::PromptHistoryPrev
                | CoreCmd::PromptHistoryNext
                | CoreCmd::PromptCursorLeft
                | CoreCmd::PromptCursorRight
                | CoreCmd::PromptBackspace
                | CoreCmd::PromptDeleteChar
                | CoreCmd::PromptDeleteWord
        )
    }
}

/// Why a command name cannot be bound in a keymap context (ADR-0037 §4.5).
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BindTargetError {
    /// No core or installed extension command has this name.
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    /// The resolved command is not allowed in the requested context.
    #[error("command is not allowed in this context")]
    ContextNotAllowed,
}

fn bind_target_mask(
    name: &str,
    table: &CommandTable,
    ext: Option<&crate::ext::ExtCommands>,
) -> Option<ContextMask> {
    if let Some(cmd) = table.by_name(name) {
        return Some(cmd.spec().contexts);
    }
    ext.and_then(|e| e.by_name(name))
        .map(|(_, spec)| spec.contexts)
}

fn validate_bind_target_in(
    name: &str,
    ctx: ContextName,
    table: &CommandTable,
    ext: Option<&crate::ext::ExtCommands>,
) -> Result<(), BindTargetError> {
    let Some(mask) = bind_target_mask(name, table, ext) else {
        return Err(BindTargetError::UnknownCommand(name.to_owned()));
    };
    if mask.allows(ctx) {
        Ok(())
    } else {
        Err(BindTargetError::ContextNotAllowed)
    }
}

/// Resolve `name` against the core command table and the installed extension commands and check
/// that it may be bound in `ctx`. Unknown names and disallowed contexts are refused before any
/// config edit is planned or written (ADR-0037 §4.5).
///
/// # Errors
/// [`BindTargetError::UnknownCommand`] or [`BindTargetError::ContextNotAllowed`].
pub fn validate_bind_target(name: &str, ctx: ContextName) -> Result<(), BindTargetError> {
    validate_bind_target_in(
        name,
        ctx,
        CommandTable::get(),
        crate::ext::ExtCommands::installed(),
    )
}

/// Name lookup. Built once; commands never change at run time in M1 (extensions add theirs in M5).
#[derive(Debug)]
pub struct CommandTable {
    by_name: HashMap<&'static str, CoreCmd>,
}

impl CommandTable {
    pub fn get() -> &'static CommandTable {
        static T: OnceLock<CommandTable> = OnceLock::new();
        T.get_or_init(|| CommandTable {
            by_name: SPECS.iter().map(|s| (s.name, s.cmd)).collect(),
        })
    }

    pub fn by_name(&self, name: &str) -> Option<CoreCmd> {
        self.by_name.get(name).copied()
    }

    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.by_name.keys().copied()
    }

    pub fn len(&self) -> usize {
        COUNT
    }

    pub fn is_empty(&self) -> bool {
        COUNT == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_a_consistent_spec() {
        for (i, c) in CoreCmd::ALL.iter().enumerate() {
            assert_eq!(*c as usize, i, "discriminants are dense");
            let s = c.spec();
            assert_eq!(s.cmd, *c);
            assert!(
                !s.help_text().is_empty() && !s.name.is_empty(),
                "{}",
                s.name
            );
            assert!((1..=3).contains(&s.max_press));
            assert_eq!(CoreCmd::from_id(c.id()), Some(*c));
            assert_eq!(CommandTable::get().by_name(s.name), Some(*c));
        }
        assert_eq!(CommandTable::get().len(), CoreCmd::ALL.len());
        assert_eq!(CoreCmd::from_id(CmdId(u32::MAX)), None);
    }

    #[test]
    fn bind_target_validation_accepts_only_known_commands_in_allowed_contexts() {
        let table = CommandTable::get();
        assert_eq!(
            bind_target_mask("info.coverage", table, None).map(|m| m.allows(ContextName::Focus)),
            Some(true)
        );
        assert_eq!(
            bind_target_mask("info.coverage", table, None).map(|m| m.allows(ContextName::Global)),
            Some(false)
        );
        assert!(bind_target_mask("no.such.command", table, None).is_none());
        let mut ext = crate::ext::ExtCommands::new();
        ext.register(crate::ext::ExtCmdSpec {
            name: "ext.demo.choose".to_owned(),
            ext: "demo".to_owned(),
            local: 1,
            help: "demo".to_owned(),
            contexts: ContextMask::CHOOSER_ONLY,
            max_press: 1,
            interrupts: true,
        })
        .expect("register");
        let ext_mask = bind_target_mask("ext.demo.choose", table, Some(&ext)).expect("ext");
        assert!(ext_mask.allows(ContextName::Chooser));
        assert!(!ext_mask.allows(ContextName::Global));
        assert_eq!(
            validate_bind_target("info.coverage", ContextName::Focus),
            Ok(())
        );
        assert_eq!(
            validate_bind_target("info.coverage", ContextName::Global),
            Err(BindTargetError::ContextNotAllowed)
        );
        assert_eq!(
            validate_bind_target("no.such.command", ContextName::Focus),
            Err(BindTargetError::UnknownCommand(
                "no.such.command".to_owned()
            ))
        );
        assert_eq!(
            validate_bind_target_in("ext.demo.choose", ContextName::Chooser, table, Some(&ext)),
            Ok(())
        );
        assert_eq!(
            validate_bind_target_in("ext.demo.choose", ContextName::Global, table, Some(&ext)),
            Err(BindTargetError::ContextNotAllowed)
        );
        assert_eq!(
            validate_bind_target_in("ext.demo.choose", ContextName::Focus, table, None),
            Err(BindTargetError::UnknownCommand(
                "ext.demo.choose".to_owned()
            ))
        );
    }

    #[test]
    fn names_are_unique_dotted_lowercase() {
        let mut seen = std::collections::HashSet::new();
        for s in &SPECS {
            assert!(seen.insert(s.name), "{}", s.name);
            assert!(s.name.contains('.') && s.name == s.name.to_ascii_lowercase());
        }
    }

    #[test]
    fn m1_m3_and_m4a_commands_are_exactly_the_implemented_ones() {
        let impl_names: Vec<_> = SPECS
            .iter()
            .filter(|s| s.available == Availability::Implemented)
            .map(|s| s.name)
            .collect();
        assert!(impl_names.contains(&"info.where_am_i"));
        assert!(impl_names.contains(&"settings.save"));
        // M4a: object navigation, line/word/char/top/bottom review, focus and activation.
        assert!(impl_names.contains(&"review.cur_line"));
        assert!(impl_names.contains(&"object.next_in_flow"));
        assert!(impl_names.contains(&"info.status_bar"));
        // M21 (ADR-0035): M4b review completion, desktop object navigation and copy marks.
        assert!(impl_names.contains(&"review.say_all"), "M21");
        assert!(impl_names.contains(&"review.above"), "M21");
        assert!(impl_names.contains(&"review.where"), "M21");
        assert!(impl_names.contains(&"info.caret_where"), "M21");
        assert!(impl_names.contains(&"review.to_mark"), "M21");
        assert!(impl_names.contains(&"review.next_surface"), "M21");
        assert!(impl_names.contains(&"review.prev_surface"), "M21");
        // M7a: browse mode on static pages (cursor keys, H/1-6/K and the other quick-nav letters
        // with a default binding in every preset, Enter, toggle, Escape in focus mode).
        assert!(impl_names.contains(&"browse.cursor_next_line"));
        assert!(impl_names.contains(&"browse.escape"));
        assert!(impl_names.contains(&"quicknav.next.heading3"));
        assert!(
            impl_names.contains(&"quicknav.next.heading7")
                && impl_names.contains(&"quicknav.prev.heading9"),
            "M7: heading levels 7 to 9 are quick-nav categories too"
        );
        assert!(impl_names.contains(&"quicknav.next.slider"));
        assert!(impl_names.contains(&"quicknav.next.reference"));
        assert!(impl_names.contains(&"browse.refresh"));
        assert!(impl_names.contains(&"gorca.quit"));
        assert!(impl_names.contains(&"quicknav.next.frame"), "M7b");
        assert!(impl_names.contains(&"quicknav.prev.article"), "M7b");
        // M15 S-7: find in the document and its next/previous repeats.
        assert!(impl_names.contains(&"browse.find"), "S-7");
        assert!(impl_names.contains(&"browse.find_next"), "S-7");
        assert!(impl_names.contains(&"browse.find_prev"), "S-7");
        // M3: caret and text commands, selection, say-all and the punctuation cycle.
        assert!(impl_names.contains(&"text.say_all"));
        assert!(impl_names.contains(&"info.selection"));
        assert!(impl_names.contains(&"info.formatting"));
        // `debug.explain_last` is implemented in dev builds only.
        // M21 (ADR-0025): the ten `mouse.*` commands are implemented as the runtime-gated shell.
        assert!(impl_names.contains(&"mouse.left_click"));
        assert!(
            impl_names.contains(&"input.profile_toggle"),
            "ADR-0032 IP-2"
        );
        // M14a: `browse.save_mode_default` joined the implemented commands.
        // M13 (ADR-0017): the dictionaries toggle and the indentation/progress cycles.
        assert!(impl_names.contains(&"speech.dictionaries_toggle"));
        assert!(impl_names.contains(&"report.indentation_cycle"));
        assert!(impl_names.contains(&"report.progress_cycle"));
        // M15a (ADR-0034) and M21 config (ADR-0035): chooser, prompt, list and report toggle
        // commands joined the implemented set.
        assert!(impl_names.contains(&"chooser.next"));
        assert!(
            !impl_names.contains(&"prompt.submit"),
            "Return stays reserved, not a command"
        );
        assert!(impl_names.contains(&"input.command_list"));
        assert!(impl_names.contains(&"report.chooser_status_toggle"));
        assert!(impl_names.contains(&"report.review_marks_toggle"));
        // S-9a: `browse.copy`, `browse.copy_as_text`, `info.clipboard` and `speech.copy_last`.
        assert!(impl_names.contains(&"browse.copy"));
        assert!(impl_names.contains(&"browse.copy_as_text"));
        // ADR-0039 §7: explicit experience and map commands.
        assert!(impl_names.contains(&"info.suggestions"));
        assert!(impl_names.contains(&"browse.map"));
        assert!(impl_names.contains(&"browse.experience_map"));
        assert!(impl_names.contains(&"experience.reset"));
        assert!(impl_names.contains(&"map.source"));
        assert!(impl_names.contains(&"onboarding.start"));
        assert!(impl_names.contains(&"onboarding.reset"));
        assert!(impl_names.contains(&"onboarding.status"));
        assert!(impl_names.contains(&"info.clipboard"));
        assert!(impl_names.contains(&"speech.copy_last"));
        // ADR-0009 M10: the seven braille commands.
        assert!(impl_names.contains(&"braille.pan_left"));
        assert!(impl_names.contains(&"braille.pan_right"));
        assert!(impl_names.contains(&"braille.pan_left_half"));
        assert!(impl_names.contains(&"braille.pan_right_half"));
        assert!(impl_names.contains(&"braille.pan_left_cell"));
        assert!(impl_names.contains(&"braille.pan_right_cell"));
        assert!(impl_names.contains(&"braille.refresh"));
        // Block C: the M7 quick-nav, info, refresh, live-toggle and quit commands are
        // implemented too; only the release-only `debug.explain_last` is ever planned.
        assert_eq!(impl_names.len(), 355 + usize::from(cfg!(debug_assertions)));
    }

    #[test]
    fn context_masks() {
        assert!(ContextMask::ANY.allows(ContextName::Review));
        assert!(ContextMask::BROWSE_ONLY.allows(ContextName::Browse));
        assert!(!ContextMask::BROWSE_ONLY.allows(ContextName::Focus));
    }
}
