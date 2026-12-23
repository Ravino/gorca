// SPDX-License-Identifier: GPL-3.0-or-later
//! Suggestion chooser sources (ADR-0039 §7): `info.suggestions` ordered by the deterministic
//! experience policy (baseline order when off/cold) with an optional explain reason per item,
//! and the `experience.reset` scope/all confirmation chooser.

use std::ops::Range;
use std::sync::Arc;

use gorca_config::ContextName;
use gorca_i18n::MsgId as M;
use gorca_input_api::CmdId;

use super::{ListEntry, ListSource};
use crate::chooser::source::ChooserSource;
use crate::chooser::types::{
    ActionList, CatId, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut,
    ChooserTitle, FoldedFilter, PageResult, TAG_COMMAND, TAG_EXPERIENCE_RESET, key_tag, tagged_key,
};
use crate::commands::CoreCmd;

/// One suggestion in baseline order or adaptive order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuggestionEntry {
    pub cmd: CoreCmd,
    /// Localized explain wording; `None` for cold-start/baseline items.
    pub reason: Option<Arc<str>>,
}

/// `info.suggestions`: a static snapshot of the context-appropriate navigation commands in the
/// order chosen by the enabled policy. Enter runs through the validated `RunCommand` effect;
/// Shift+Enter speaks the command help.
pub struct SuggestionsSource {
    inner: ListSource,
    context: ContextName,
    commands: Vec<CoreCmd>,
    adaptive: bool,
}

impl std::fmt::Debug for SuggestionsSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SuggestionsSource")
            .field("inner", &self.inner)
            .field("context", &self.context)
            .field("adaptive", &self.adaptive)
            .field("commands", &self.commands)
            .finish()
    }
}

impl SuggestionsSource {
    /// Build the source from entries already ordered by the policy (at most 16).
    #[must_use]
    pub fn new(
        context: ContextName,
        entries: Vec<SuggestionEntry>,
        adaptive: bool,
        announce_adaptive: bool,
    ) -> Self {
        let mut commands = Vec::with_capacity(entries.len());
        let mut list_entries = Vec::with_capacity(entries.len());
        for entry in entries {
            let spec = entry.cmd.spec();
            let mut item = ChooserItem::new(
                Arc::<str>::from(spec.help_text()),
                tagged_key(TAG_COMMAND, u64::from(entry.cmd.id().0)),
            );
            if let Some(reason) = entry.reason {
                item = item.with_detail(reason);
            }
            list_entries.push(
                ListEntry::new(item, [ChooserAction::RunCommand, ChooserAction::RunCommand])
                    .with_search(spec.name),
            );
            commands.push(entry.cmd);
        }
        let title = if adaptive && announce_adaptive {
            M::ChooserTitleSuggestionsAdaptive
        } else {
            M::ChooserTitleSuggestions
        };
        let categories = vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::ChooserCategorySuggestions),
        )];
        Self {
            inner: ListSource::new(ChooserTitle::Catalog(title), categories, vec![list_entries]),
            context,
            commands,
            adaptive,
        }
    }

    /// Whether the order came from a non-cold heuristic prediction.
    #[must_use]
    pub fn is_adaptive(&self) -> bool {
        self.adaptive
    }

    /// Commands in the order they are listed.
    #[must_use]
    pub fn commands(&self) -> &[CoreCmd] {
        &self.commands
    }

    /// The command an item key stands for.
    #[must_use]
    pub fn command_of(&self, item: &ChooserItem) -> Option<CoreCmd> {
        let (tag, id) = key_tag(item.key)?;
        if tag != TAG_COMMAND {
            return None;
        }
        let id = u32::try_from(id).ok()?;
        let cmd = CoreCmd::from_id(CmdId(id))?;
        self.commands.contains(&cmd).then_some(cmd)
    }
}

impl ChooserSource for SuggestionsSource {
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
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        self.inner.page(cat, range, filter, generation, out)
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.inner.actions(item)
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        let Some(cmd) = self.command_of(item) else {
            return false;
        };
        let spec = cmd.spec();
        cmd.is_implemented() && spec.contexts.allows(self.context)
    }

    fn act(
        &mut self,
        item: &ChooserItem,
        _action: ChooserAction,
        _secondary: bool,
    ) -> Vec<ChooserEffect> {
        self.command_of(item).map_or_else(Vec::new, |cmd| {
            vec![ChooserEffect::RunCommand { command: cmd.id() }]
        })
    }
}

/// `experience.reset`: choose between resetting the current scope and all scopes. The chooser
/// is the confirmation; Escape cancels without touching data.
pub struct ResetSource {
    inner: ListSource,
}

impl std::fmt::Debug for ResetSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResetSource").finish_non_exhaustive()
    }
}

impl ResetSource {
    #[must_use]
    pub fn new() -> Self {
        let entries = vec![
            ListEntry::new(
                ChooserItem::new(
                    Arc::<str>::from(gorca_i18n::t(M::ExperienceResetScope)),
                    tagged_key(TAG_EXPERIENCE_RESET, 0),
                ),
                [ChooserAction::Activate, ChooserAction::Activate],
            ),
            ListEntry::new(
                ChooserItem::new(
                    Arc::<str>::from(gorca_i18n::t(M::ExperienceResetAll)),
                    tagged_key(TAG_EXPERIENCE_RESET, 1),
                ),
                [ChooserAction::Activate, ChooserAction::Activate],
            ),
        ];
        let categories = vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::ExperienceResetCategory),
        )];
        Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::ExperienceResetTitle),
                categories,
                vec![entries],
            ),
        }
    }
}

impl Default for ResetSource {
    fn default() -> Self {
        Self::new()
    }
}

impl ChooserSource for ResetSource {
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
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        self.inner.page(cat, range, filter, generation, out)
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.inner.actions(item)
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        matches!(key_tag(item.key), Some((tag, id)) if tag == TAG_EXPERIENCE_RESET && id <= 1)
    }
}
