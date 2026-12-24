// SPDX-License-Identifier: GPL-3.0-or-later
//! Experience-map chooser source (ADR-0039 §4.5, §7): non-empty context-SOM cells in row-major
//! order with localized mode/role/command labels and counts (no user text, no vectors). Enter
//! runs the cell's top command through the validated `RunCommand` path.

use std::ops::Range;
use std::sync::Arc;

use gorca_i18n::MsgId as M;
use gorca_input_api::CmdId;

use super::{ListEntry, ListSource};
use crate::chooser::source::ChooserSource;
use crate::chooser::sources::map::MAX_MAP_CELLS;
use crate::chooser::types::{
    ActionList, CatId, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut,
    ChooserTitle, FoldedFilter, PageResult, TAG_EXPERIENCE_MAP, key_tag, tagged_key,
};
use crate::commands::CoreCmd;
use crate::experience::ExperienceMapSnapshot;
use crate::map::{Lens, experience_cell_label};

struct CellView {
    label: String,
    command: Option<u16>,
}

/// Live chooser source over one immutable experience-map generation.
pub struct ExperienceMapSource {
    inner: ListSource,
    cells: Vec<CellView>,
}

impl std::fmt::Debug for ExperienceMapSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExperienceMapSource")
            .field("cells", &self.cells.len())
            .finish_non_exhaustive()
    }
}

impl ExperienceMapSource {
    /// Build the chooser items from one published snapshot. `None` when the map has no cell.
    #[must_use]
    pub(crate) fn new(snapshot: &ExperienceMapSnapshot) -> Option<Self> {
        let state = &snapshot.state;
        let mut cells = Vec::new();
        let mut entries = Vec::new();
        for cell in state.non_empty_cells().take(MAX_MAP_CELLS) {
            let label = experience_cell_label(state, cell, Lens::Mixed);
            let command = state
                .top_command(cell)
                .map(|(id, _)| id)
                .filter(|id| *id != 0 && CoreCmd::from_id(CmdId(u32::from(*id))).is_some());
            let ordinal = u64::try_from(cells.len()).unwrap_or(u64::MAX);
            let item = ChooserItem::new(
                Arc::<str>::from(label.clone()),
                tagged_key(TAG_EXPERIENCE_MAP, ordinal),
            );
            entries.push(ListEntry::new(
                item,
                [ChooserAction::Move, ChooserAction::Move],
            ));
            cells.push(CellView { label, command });
        }
        if cells.is_empty() {
            return None;
        }
        let categories = vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::ChooserCategoryExperienceMap),
        )];
        Some(Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::ChooserTitleExperienceMap),
                categories,
                vec![entries],
            ),
            cells,
        })
    }

    fn cell_of(&self, item: &ChooserItem) -> Option<&CellView> {
        let (tag, raw) = key_tag(item.key)?;
        if tag != TAG_EXPERIENCE_MAP {
            return None;
        }
        let index = usize::try_from(raw).ok()?;
        self.cells.get(index)
    }
}

impl ChooserSource for ExperienceMapSource {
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
        self.cell_of(item).is_some()
    }

    fn act(
        &mut self,
        item: &ChooserItem,
        action: ChooserAction,
        secondary: bool,
    ) -> Vec<ChooserEffect> {
        if secondary || action != ChooserAction::Move {
            return Vec::new();
        }
        let Some(cell) = self.cell_of(item) else {
            return Vec::new();
        };
        match cell.command {
            Some(command) => vec![ChooserEffect::RunCommand {
                command: CmdId(u32::from(command)),
            }],
            None => vec![ChooserEffect::Speak(Arc::<str>::from(cell.label.clone()))],
        }
    }
}
