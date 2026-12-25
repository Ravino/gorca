// SPDX-License-Identifier: GPL-3.0-or-later
//! The command list source (`input.command_list`, ADR-0034 §2.3; IH-2).
//!
//! Every implemented command available in the resume context is listed with its chord and help.
//! Enter runs the command after the chooser closes; Shift+Enter speaks the help only.

use std::collections::HashMap;
use std::sync::Arc;

use gorca_config::ContextName;
use gorca_i18n::MsgId as M;
use gorca_input_api::{
    ChordKey, CmdId, CompiledKeymap, KeyRef, ModeKind, Modifiers, keysym_of_code, spoken_key_name,
};

use super::{ListEntry, ListSource};
use crate::chooser::source::ChooserSource;
use crate::chooser::types::{
    ActionList, CatId, Category, ChooserAction, ChooserItem, ChooserTitle, FoldedFilter,
    TAG_COMMAND, tagged_key,
};
use crate::commands::CoreCmd;
use crate::mode::BaseMode;

fn context_of(base: BaseMode) -> (ModeKind, ContextName) {
    match base {
        BaseMode::Focus => (ModeKind::Focus, ContextName::Focus),
        BaseMode::Browse { .. } => (ModeKind::Browse, ContextName::Browse),
        BaseMode::Review { .. } => (ModeKind::Review, ContextName::Review),
    }
}

fn chord_label(ck: ChordKey, presses: u8) -> String {
    let mut parts: Vec<String> = Vec::new();
    if ck.mods.contains(Modifiers::GORCA) {
        parts.push(gorca_i18n::t(M::ModGorca).to_owned());
    }
    if ck.mods.contains(Modifiers::CONTROL) {
        parts.push(gorca_i18n::t(M::ModControl).to_owned());
    }
    if ck.mods.contains(Modifiers::MOD1) {
        parts.push(gorca_i18n::t(M::ModAlt).to_owned());
    }
    if ck.mods.contains(Modifiers::MOD4) {
        parts.push(gorca_i18n::t(M::ModSuper).to_owned());
    }
    if ck.mods.contains(Modifiers::SHIFT) {
        parts.push(gorca_i18n::t(M::ModShift).to_owned());
    }
    let key = match ck.key {
        KeyRef::Sym(sym) => spoken_key_name(sym, sym),
        KeyRef::Code(code) => keysym_of_code(code).map_or_else(
            || gorca_i18n::msg!(KeyUnknown, code = i64::from(code)),
            |sym| spoken_key_name(sym, sym),
        ),
        KeyRef::Brl(key) => {
            let mut text = key.chord();
            if presses > 1 {
                text.push(' ');
                text.push_str(gorca_i18n::t(M::KeyAgain));
            }
            return text;
        }
    };
    parts.push(key);
    let mut text = parts.join(" ");
    if presses > 1 {
        text.push(' ');
        text.push_str(gorca_i18n::t(M::KeyAgain));
    }
    text
}

/// One listed command (tests and adapters).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandItem {
    pub cmd: CoreCmd,
    pub name: &'static str,
    pub help: &'static str,
    pub chord: Option<Arc<str>>,
}

/// The command list source over `CoreCmd` in the resume context.
#[derive(Clone, Debug)]
pub struct CommandListSource {
    inner: ListSource,
    commands: Vec<CommandItem>,
}

impl CommandListSource {
    pub fn new(base: BaseMode, keymap: Option<&CompiledKeymap>) -> Self {
        let (mode, ctx) = context_of(base);
        let mut chords: HashMap<CmdId, (u8, ChordKey, String)> = HashMap::new();
        if let Some(km) = keymap {
            let chords_iter = km
                .active_chords(mode)
                .into_iter()
                .chain(km.active_braille_chords(mode));
            for (ck, presses, bound) in chords_iter {
                let label = chord_label(ck, presses);
                let candidate = (presses, ck, label);
                match chords.get(&bound.cmd) {
                    Some(old) if (old.0, old.1) <= (candidate.0, candidate.1) => {}
                    _ => {
                        chords.insert(bound.cmd, candidate);
                    }
                }
            }
        }
        let mut commands = Vec::new();
        let mut entries = Vec::new();
        for cmd in CoreCmd::ALL {
            let spec = cmd.spec();
            if !cmd.is_implemented() || !spec.contexts.allows(ctx) {
                continue;
            }
            let chord = chords
                .get(&cmd.id())
                .map(|(_, _, s)| Arc::<str>::from(s.as_str()));
            let item = ChooserItem::new(
                Arc::<str>::from(spec.help_text()),
                tagged_key(TAG_COMMAND, u64::from(cmd.id().0)),
            );
            let item = match &chord {
                Some(c) => item.with_detail(Arc::clone(c)),
                None => item,
            };
            entries.push(
                ListEntry::new(item, [ChooserAction::RunCommand, ChooserAction::RunCommand])
                    .with_search(spec.name),
            );
            commands.push(CommandItem {
                cmd,
                name: spec.name,
                help: spec.help_text(),
                chord,
            });
        }
        let categories = vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::ChooserCategoryCommands),
        )];
        Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::ChooserTitleCommandList),
                categories,
                vec![entries],
            ),
            commands,
        }
    }

    pub fn commands(&self) -> &[CommandItem] {
        &self.commands
    }

    pub fn contains(&self, name: &str) -> bool {
        self.commands.iter().any(|c| c.name == name)
    }

    pub fn chord_of(&self, name: &str) -> Option<&str> {
        self.commands
            .iter()
            .find(|c| c.name == name)
            .and_then(|c| c.chord.as_deref())
    }

    /// The command an item key stands for.
    pub fn command_of(&self, item: &ChooserItem) -> Option<CoreCmd> {
        let (tag, id) = crate::chooser::types::key_tag(item.key)?;
        if tag != TAG_COMMAND {
            return None;
        }
        let id = u32::try_from(id).ok()?;
        CoreCmd::from_id(CmdId(id))
    }
}

impl ChooserSource for CommandListSource {
    fn title(&self) -> ChooserTitle {
        self.inner.title()
    }

    fn categories(&self) -> Arc<[Category]> {
        self.inner.categories()
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        self.inner.count(cat, filter)
    }

    fn page(
        &mut self,
        cat: usize,
        range: std::ops::Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &crate::chooser::types::ChooserOut,
    ) -> crate::chooser::types::PageResult {
        self.inner.page(cat, range, filter, generation, out)
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.inner.actions(item)
    }
}

#[cfg(test)]
mod tests {
    use gorca_config::{Presets, load};
    use gorca_input_api::StaticResolver;

    use super::*;
    use crate::chooser::types::{FoldedFilter, PageResult};
    use crate::commands::{PlatformFacts, compile};

    fn keymap() -> CompiledKeymap {
        let loaded = load(Some(""), &Presets::builtin());
        compile(&loaded, &PlatformFacts::default(), &StaticResolver).keymap
    }

    fn source(base: BaseMode) -> CommandListSource {
        CommandListSource::new(base, Some(&keymap()))
    }

    #[test]
    fn command_list_offers_only_commands_available_in_the_resume_context() {
        let focus = source(BaseMode::Focus);
        assert!(focus.contains("speech.rate_up"));
        assert!(focus.contains("input.command_list"));
        assert!(focus.contains("find.history_list"));
        assert!(
            !focus.contains("browse.activate"),
            "browse-only command is not offered in focus"
        );
        assert!(!focus.contains("chooser.next"));

        let browse = source(BaseMode::Browse {
            doc: gorca_model::DocId(1),
            sticky: false,
        });
        assert!(browse.contains("browse.activate"));
        assert!(browse.contains("speech.rate_up"));

        let node = gorca_model::NodeKey {
            app: gorca_model::AppId {
                connector: gorca_model::ConnectorId(1),
                serial: 1,
            },
            local: gorca_model::LocalId(1),
        };
        let review = source(BaseMode::Review {
            origin: crate::mode::ReviewOrigin {
                node: node.into(),
                from: crate::mode::ReviewFrom::Focus,
            },
            cursor: crate::review::ReviewCursor::at(node, crate::review::ReviewKind::Object),
        });
        assert!(review.contains("review.prev_line"));
        assert!(!review.contains("browse.activate"));
    }

    #[test]
    fn commands_have_help_filterable_by_name_or_chord_and_run_actions() {
        let mut src = source(BaseMode::Focus);
        let out = crate::chooser::types::ChooserOut::new(crate::mode::ChooserId(1), 1, None);
        let Some(PageResult::Ready(page)) =
            Some(src.page(0, 0..64, FoldedFilter::new("rate"), 1, &out))
        else {
            panic!("page expected")
        };
        assert!(!page.items.is_empty());
        assert!(page.items.iter().any(|i| i.label.contains("rate")));
        let all: Vec<ChooserItem> = src
            .page(0, 0..1024, FoldedFilter::default(), 1, &out)
            .into_page()
            .map(|p| p.items.to_vec())
            .unwrap_or_default();
        let cmd = all
            .iter()
            .find(|i| {
                src.command_of(i)
                    .is_some_and(|c| c.name() == "speech.rate_up")
            })
            .cloned();
        assert!(cmd.is_some());
        if let Some(item) = cmd {
            assert_eq!(
                src.actions(&item).as_slice(),
                [ChooserAction::RunCommand, ChooserAction::RunCommand]
            );
        }
        // The searchable stable name matches too.
        let Some(PageResult::Ready(name_page)) =
            Some(src.page(0, 0..256, FoldedFilter::new("rate_up"), 1, &out))
        else {
            panic!("page expected")
        };
        assert!(
            !name_page.items.is_empty(),
            "filter matches the command name"
        );
    }

    #[test]
    fn unbound_commands_have_no_chord_detail() {
        let src = source(BaseMode::Focus);
        assert!(src.contains("speech.history_list"));
        assert_eq!(src.chord_of("speech.history_list"), None);
        assert!(src.chord_of("input.command_list").is_some());
        assert!(src.chord_of("info.where_am_i").is_some());
    }

    trait PageExt {
        fn into_page(self) -> Option<crate::chooser::types::Page>;
    }

    impl PageExt for PageResult {
        fn into_page(self) -> Option<crate::chooser::types::Page> {
            match self {
                PageResult::Ready(p) => Some(p),
                PageResult::Pending => None,
            }
        }
    }
}
