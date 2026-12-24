// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit map-source chooser (`map.source`, 0.9d0 QF-3): lets the user pick the content or
//! experience map when both are ready, while `map.open` keeps its content-first default.

use std::ops::Range;
use std::sync::Arc;

use gorca_i18n::{MsgId as M, t};

use crate::chooser::source::ChooserSource;
use crate::chooser::sources::{ListEntry, ListSource};
use crate::chooser::types::{
    ActionList, CatId, Category, ChooserAction, ChooserItem, ChooserOut, ChooserTitle,
    FoldedFilter, PageResult, TAG_MAP_SOURCE, key_tag, tagged_key,
};

/// Explicit source of a `Mode::Map` session. Content stays the `map.open` default.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum MapChoice {
    Content,
    Experience,
}

impl MapChoice {
    fn label(self) -> &'static str {
        match self {
            MapChoice::Content => t(M::ChooserTitleMap),
            MapChoice::Experience => t(M::ChooserTitleExperienceMap),
        }
    }

    const fn id(self) -> u64 {
        match self {
            MapChoice::Content => 0,
            MapChoice::Experience => 1,
        }
    }

    fn from_id(id: u64) -> Option<Self> {
        match id {
            0 => Some(MapChoice::Content),
            1 => Some(MapChoice::Experience),
            _ => None,
        }
    }
}

/// `map.source`: a small in-memory chooser over the ready map sources. Selecting an item closes
/// the chooser; the Reader then opens `Mode::Map` for that source (or falls back explicitly when
/// it vanished in between). Never reorders or auto-enables anything.
#[derive(Debug)]
pub(crate) struct MapSourceChooser {
    inner: ListSource,
    choices: Vec<MapChoice>,
}

impl MapSourceChooser {
    /// Build the chooser over the ready sources, in content-first order.
    #[must_use]
    pub(crate) fn new(choices: Vec<MapChoice>) -> Option<Self> {
        if choices.is_empty() {
            return None;
        }
        let entries: Vec<ListEntry> = choices
            .iter()
            .map(|choice| {
                let item = ChooserItem::new(
                    Arc::<str>::from(choice.label()),
                    tagged_key(TAG_MAP_SOURCE, choice.id()),
                );
                ListEntry::new(item, [ChooserAction::Activate, ChooserAction::Activate])
            })
            .collect();
        let categories = vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::MapSourceCategory),
        )];
        Some(Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::MapSourceTitle),
                categories,
                vec![entries],
            ),
            choices,
        })
    }

    fn choice_of(&self, item: &ChooserItem) -> Option<MapChoice> {
        let (tag, id) = key_tag(item.key)?;
        if tag != TAG_MAP_SOURCE {
            return None;
        }
        let choice = MapChoice::from_id(id)?;
        self.choices.contains(&choice).then_some(choice)
    }
}

impl ChooserSource for MapSourceChooser {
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
        self.choice_of(item).is_some()
    }

    fn act(
        &mut self,
        _item: &ChooserItem,
        _action: ChooserAction,
        _secondary: bool,
    ) -> Vec<crate::chooser::ChooserEffect> {
        Vec::new()
    }
}
