// SPDX-License-Identifier: GPL-3.0-or-later
//! Related chooser source over the RAM related index (ADR-0036 §3.8 R4a, §4.1, §5.2).
//!
//! One ranked list for the current node/block. Labels and roles are resolved at page time from
//! the live document/mirror (never stored in the index); secret or removed targets are skipped
//! fail-closed. Cold builds/queries return `PageResult::Pending` and the Reader retries the
//! pending page on the worker reply. Enter emits `JumpTo` after live validation.

use std::cell::Cell;
use std::ops::Range;
use std::sync::Arc;

use gorca_doc::web::{DocRead, WebDoc};
use gorca_i18n::{MsgId as M, t};
use gorca_model::{DocId, Lookup};
use gorca_represent::units::{Availability, Context};

use super::super::fold::item_matches;
use super::super::source::ChooserSource;
use super::super::types::{
    ActionList, CatId, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut,
    ChooserTitle, FoldedFilter, Page, PageError, PageResult, TAG_REPRESENT, key_tag, tagged_key,
};
use crate::browse::present::{element_detail_with_label, element_label};
use crate::directory::MirrorDirectory;
use crate::present::entry_of;
use crate::present::node::is_secret;
use crate::representation::{
    RelatedIndex, RelatedLookup, RelatedQueryLookup, RelatedRanking, ReprError,
    RepresentationRuntime, ScopeSource,
};
use crate::review::cursor::ReviewNode;
use crate::review::zone::role_word;
use crate::speakable;

/// Stable id of the single related list category.
pub(crate) const RELATED_CAT: CatId = CatId(0);

/// Live chooser source for ranked related blocks.
pub(crate) struct RelatedSource {
    runtime: RepresentationRuntime,
    source: ScopeSource,
    epoch: gorca_model::Epoch,
    availability: Availability,
    context: Context,
    dir: Arc<MirrorDirectory>,
    doc: Option<(DocId, DocRead)>,
    current: Option<ReviewNode>,
    attempted_build: Cell<bool>,
    attempted_query: Cell<bool>,
}

impl std::fmt::Debug for RelatedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelatedSource")
            .field("scope", &self.source.scope())
            .finish_non_exhaustive()
    }
}

impl RelatedSource {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        runtime: RepresentationRuntime,
        source: ScopeSource,
        epoch: gorca_model::Epoch,
        availability: Availability,
        context: Context,
        dir: Arc<MirrorDirectory>,
        doc: Option<(DocId, DocRead)>,
        current: Option<ReviewNode>,
    ) -> Self {
        Self {
            runtime,
            source,
            epoch,
            availability,
            context,
            dir,
            doc,
            current,
            attempted_build: Cell::new(false),
            attempted_query: Cell::new(false),
        }
    }

    fn report_failure(out: &ChooserOut, generation: u32, err: ReprError) -> PageResult {
        if out.listener.is_some() {
            let page_err = match err {
                ReprError::Timeout => PageError::Timeout,
                ReprError::Canceled
                | ReprError::Stale
                | ReprError::Unavailable
                | ReprError::Internal => PageError::Unavailable,
            };
            out.reply(generation, Err(page_err));
            PageResult::Pending
        } else {
            PageResult::Ready(Page::new(Vec::new(), Some(0), false))
        }
    }

    /// Obtain a ready index (peek, then request a cold build once).
    fn acquire_index(
        &self,
        out: &ChooserOut,
        generation: u32,
    ) -> Result<Arc<RelatedIndex>, PageResult> {
        match self.runtime.related_lookup(
            &self.source,
            self.epoch,
            &self.availability,
            &self.context,
        ) {
            RelatedLookup::Ready(index) => return Ok(index),
            RelatedLookup::Pending => return Err(PageResult::Pending),
            RelatedLookup::Failed(err) => return Err(Self::report_failure(out, generation, err)),
            RelatedLookup::Disabled => {
                return Err(Self::report_failure(
                    out,
                    generation,
                    ReprError::Unavailable,
                ));
            }
            RelatedLookup::Missing => {}
        }
        if self.attempted_build.replace(true) {
            return Err(Self::report_failure(
                out,
                generation,
                ReprError::Unavailable,
            ));
        }
        match self.runtime.related_lookup_or_request(
            self.source.clone(),
            self.epoch,
            &self.availability,
            &self.context,
            self.current,
        ) {
            RelatedLookup::Ready(index) => Ok(index),
            RelatedLookup::Pending => Err(PageResult::Pending),
            RelatedLookup::Failed(err) => Err(Self::report_failure(out, generation, err)),
            RelatedLookup::Missing | RelatedLookup::Disabled => Err(Self::report_failure(
                out,
                generation,
                ReprError::Unavailable,
            )),
        }
    }

    /// Obtain the warm ranking (lookup first; request one query once).
    fn acquire_ranking(
        &self,
        node_index: u32,
        out: &ChooserOut,
        generation: u32,
    ) -> Result<Arc<RelatedRanking>, PageResult> {
        match self.runtime.related_query(
            &self.source,
            self.epoch,
            &self.availability,
            &self.context,
            node_index,
        ) {
            RelatedQueryLookup::Ready(ranking) => return Ok(ranking),
            RelatedQueryLookup::Pending => return Err(PageResult::Pending),
            RelatedQueryLookup::Failed(err) => {
                if self.attempted_query.replace(true) {
                    return Err(Self::report_failure(out, generation, err));
                }
            }
            RelatedQueryLookup::Missing => {
                if self.attempted_query.replace(true) {
                    return Err(Self::report_failure(
                        out,
                        generation,
                        ReprError::Unavailable,
                    ));
                }
            }
            RelatedQueryLookup::Disabled => {
                return Err(Self::report_failure(
                    out,
                    generation,
                    ReprError::Unavailable,
                ));
            }
        }
        match self.runtime.related_query_or_request(
            &self.source,
            self.epoch,
            &self.availability,
            &self.context,
            node_index,
        ) {
            RelatedQueryLookup::Ready(ranking) => Ok(ranking),
            RelatedQueryLookup::Pending => Err(PageResult::Pending),
            RelatedQueryLookup::Failed(err) => Err(Self::report_failure(out, generation, err)),
            RelatedQueryLookup::Missing | RelatedQueryLookup::Disabled => Err(
                Self::report_failure(out, generation, ReprError::Unavailable),
            ),
        }
    }

    fn doc_item(
        &self,
        doc: DocId,
        node: gorca_model::DocNodeId,
        index: u32,
    ) -> Option<ChooserItem> {
        let (source_doc, read) = self.doc.as_ref()?;
        if *source_doc != doc {
            return None;
        }
        read.with(|d| Self::doc_item_in(d, node, index))
    }

    fn doc_item_in(d: &WebDoc, node: gorca_model::DocNodeId, index: u32) -> Option<ChooserItem> {
        let view = d.node(node)?;
        if speakable::secret(d, node) || speakable::node_is_secret(&view) {
            return None;
        }
        let label = element_label(d, node);
        let label = if label.trim().is_empty() {
            t(M::WordObject).to_owned()
        } else {
            label.to_string()
        };
        let detail = element_detail_with_label(d, node, &label)
            .filter(|d| !d.trim().is_empty())
            .map_or_else(|| role_word_from_doc(d, node), |d| d.to_string());
        let mut item = ChooserItem::new(label, tagged_key(TAG_REPRESENT, u64::from(index)));
        item.detail = Some(Arc::from(detail));
        Some(item)
    }

    fn item_for(&self, index: &RelatedIndex, node_index: u32) -> Option<ChooserItem> {
        let target = index.target(node_index)?;
        match target.node {
            ReviewNode::Doc { doc, node } => self.doc_item(doc, node, node_index),
            ReviewNode::Node(k) => {
                let Lookup::Hit(v) = self.dir.view(k) else {
                    return None;
                };
                let entry = entry_of(&v.snap);
                if is_secret(&entry, &v.snap) {
                    return None;
                }
                let role = role_word(&v.snap, false);
                let name = entry.name.as_deref().unwrap_or("").trim();
                let detail = if name.is_empty() || name == role {
                    t(M::WordObject).to_owned()
                } else {
                    role.to_owned()
                };
                let label = if name.is_empty() {
                    role.to_owned()
                } else {
                    name.to_owned()
                };
                let mut item =
                    ChooserItem::new(label, tagged_key(TAG_REPRESENT, u64::from(node_index)));
                item.detail = Some(Arc::from(detail));
                Some(item)
            }
            ReviewNode::Desktop => None,
        }
    }

    fn visible_indices(
        &self,
        index: &RelatedIndex,
        ranking: &RelatedRanking,
        filter: &FoldedFilter,
    ) -> Vec<u32> {
        ranking
            .indices
            .iter()
            .copied()
            .filter(|&node_index| {
                self.item_for(index, node_index).is_some_and(|item| {
                    item_matches(&item.label, item.detail.as_deref(), None, filter.as_str())
                })
            })
            .collect()
    }

    fn build_page(
        &self,
        index: &RelatedIndex,
        ranking: &RelatedRanking,
        range: Range<usize>,
        filter: &FoldedFilter,
    ) -> Page {
        let visible = self.visible_indices(index, ranking, filter);
        let total = visible.len();
        let start = range.start.min(total);
        let end = range.end.min(total);
        let mut items = Vec::with_capacity(end.saturating_sub(start));
        for &node_index in visible.get(start..end).unwrap_or(&[]) {
            if let Some(item) = self.item_for(index, node_index) {
                items.push(item);
            }
        }
        Page::new(items, Some(total), end < total)
    }

    fn validate_target(&self, index: &RelatedIndex, node_index: u32) -> bool {
        let Some(target) = index.target(node_index) else {
            return false;
        };
        match target.node {
            ReviewNode::Doc { doc, node } => {
                let Some((source_doc, read)) = self.doc.as_ref() else {
                    return false;
                };
                if *source_doc != doc {
                    return false;
                }
                read.with(|d| {
                    let Some(view) = d.node(node) else {
                        return false;
                    };
                    !speakable::secret(d, node) && !speakable::node_is_secret(&view)
                })
            }
            ReviewNode::Node(k) => match self.dir.view(k) {
                Lookup::Hit(v) => !is_secret(&entry_of(&v.snap), &v.snap),
                Lookup::Miss | Lookup::Gone => false,
            },
            ReviewNode::Desktop => false,
        }
    }
}

fn role_word_from_doc(d: &WebDoc, node: gorca_model::DocNodeId) -> String {
    let Some(view) = d.node(node) else {
        return t(M::WordObject).to_owned();
    };
    view.sem_ref()
        .and_then(|e| gorca_present::role_word_of(e, true))
        .map_or_else(|| t(M::WordObject), t)
        .to_owned()
}

impl ChooserSource for RelatedSource {
    fn title(&self) -> ChooserTitle {
        ChooserTitle::Catalog(M::ChooserTitleRelated)
    }

    fn categories(&self) -> Arc<[Category]> {
        Arc::from([Category::new(
            RELATED_CAT,
            ChooserTitle::Catalog(M::ChooserCategoryRelated),
        )])
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        if cat != 0 {
            return None;
        }
        let index = match self.runtime.related_peek(
            &self.source,
            self.epoch,
            &self.availability,
            &self.context,
        ) {
            RelatedLookup::Ready(index) => index,
            RelatedLookup::Pending
            | RelatedLookup::Failed(_)
            | RelatedLookup::Missing
            | RelatedLookup::Disabled => return None,
        };
        let current = self.current?;
        let node_index = index.index_of(current)?;
        let ranking = match self.runtime.related_query(
            &self.source,
            self.epoch,
            &self.availability,
            &self.context,
            node_index,
        ) {
            RelatedQueryLookup::Ready(ranking) => ranking,
            RelatedQueryLookup::Pending
            | RelatedQueryLookup::Failed(_)
            | RelatedQueryLookup::Missing
            | RelatedQueryLookup::Disabled => return None,
        };
        Some(self.visible_indices(&index, &ranking, filter).len())
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        if cat != 0 {
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        }
        let index = match self.acquire_index(out, generation) {
            Ok(index) => index,
            Err(result) => return result,
        };
        let Some(current) = self.current else {
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        };
        let Some(node_index) = index.index_of(current) else {
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        };
        if !index.has_query(node_index) {
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        }
        let ranking = match self.acquire_ranking(node_index, out, generation) {
            Ok(ranking) => ranking,
            Err(result) => return result,
        };
        PageResult::Ready(self.build_page(&index, &ranking, range, &filter))
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        match key_tag(item.key) {
            Some((TAG_REPRESENT, _)) => {
                let mut actions = ActionList::new();
                actions.push(ChooserAction::Move);
                actions
            }
            _ => ActionList::new(),
        }
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        let Some((TAG_REPRESENT, raw)) = key_tag(item.key) else {
            return false;
        };
        let Ok(node_index) = u32::try_from(raw) else {
            return false;
        };
        let Some(index) = self.field_now() else {
            return false;
        };
        self.validate_target(&index, node_index)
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
        let Some((TAG_REPRESENT, raw)) = key_tag(item.key) else {
            return Vec::new();
        };
        let Ok(node_index) = u32::try_from(raw) else {
            return Vec::new();
        };
        let Some(index) = self.field_now() else {
            return Vec::new();
        };
        if !self.validate_target(&index, node_index) {
            return Vec::new();
        }
        let Some(target) = index.target(node_index) else {
            return Vec::new();
        };
        vec![ChooserEffect::JumpTo {
            target: target.jump_target(),
        }]
    }
}

impl RelatedSource {
    fn field_now(&self) -> Option<Arc<RelatedIndex>> {
        match self
            .runtime
            .related_peek(&self.source, self.epoch, &self.availability, &self.context)
        {
            RelatedLookup::Ready(index) => Some(index),
            RelatedLookup::Pending
            | RelatedLookup::Failed(_)
            | RelatedLookup::Missing
            | RelatedLookup::Disabled => None,
        }
    }
}
