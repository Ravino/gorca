// SPDX-License-Identifier: GPL-3.0-or-later
//! Coverage chooser source over an immutable presentation field (ADR-0036 §4.1, §5.2).
//!
//! Categories are the four precomputed status lists in the fixed order Uncovered, Partial,
//! Unknown, Covered; empty categories are omitted once the field is ready. Items resolve their
//! label/detail from the live document/mirror at page time (never from the field) and skip any
//! secret or redacted node fail-closed. A cold cache returns `PageResult::Pending`; the Reader
//! reissues the page through the engine after the worker reply.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::Arc;

use gorca_doc::web::{DocRead, WebDoc};
use gorca_i18n::{MsgId as M, msg, t};
use gorca_model::{DocId, DocNodeId, Lookup};
use gorca_represent::{COVERAGE_CATEGORIES, CoverageCategory, CoverageStatus, ReqClass};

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
    CacheLookup, ReprError, RepresentationRuntime, ScopeField, ScopeSource,
};
use crate::review::cursor::ReviewNode;
use crate::review::zone::role_word;
use crate::speakable;

/// Catalog title of one coverage category.
pub(crate) fn category_title(cat: CoverageCategory) -> M {
    match cat {
        CoverageCategory::Uncovered => M::CoverageCategoryUncovered,
        CoverageCategory::Partial => M::CoverageCategoryPartial,
        CoverageCategory::Unknown => M::CoverageCategoryUnknown,
        CoverageCategory::Covered => M::CoverageCategoryCovered,
    }
}

/// Stable id of one coverage category.
pub(crate) fn category_id(cat: CoverageCategory) -> CatId {
    CatId(match cat {
        CoverageCategory::Uncovered => 0,
        CoverageCategory::Partial => 1,
        CoverageCategory::Unknown => 2,
        CoverageCategory::Covered => 3,
    })
}

/// Catalog word of a coverage status.
pub(crate) fn status_title(status: CoverageStatus) -> M {
    match status {
        CoverageStatus::Covered => M::CoverageStatusCovered,
        CoverageStatus::Partial => M::CoverageStatusPartial,
        CoverageStatus::Uncovered => M::CoverageStatusUncovered,
        CoverageStatus::ExcludedStructural | CoverageStatus::Redacted | CoverageStatus::Unknown => {
            M::CoverageStatusUnknown
        }
    }
}

/// Catalog word of a requirement class.
pub(crate) fn class_title(class: ReqClass) -> M {
    match class {
        ReqClass::TextContent => M::CoverageClassTextContent,
        ReqClass::Code => M::CoverageClassCode,
        ReqClass::TableStructure => M::CoverageClassTableStructure,
        ReqClass::Math => M::CoverageClassMath,
        ReqClass::FigureDescribed => M::CoverageClassFigureDescribed,
        ReqClass::FigureNameOnly => M::CoverageClassFigureNameOnly,
        ReqClass::FigureUndescribed => M::CoverageClassFigureUndescribed,
        ReqClass::FallbackText => M::CoverageClassFallbackText,
        ReqClass::None => M::CoverageClassNone,
    }
}

/// Catalog word of the first edge kind of an alternative path.
pub(crate) fn relation_title(kind: gorca_graph::EdgeKind) -> M {
    match kind {
        gorca_graph::EdgeKind::Child => M::CoverageRelationChild,
        gorca_graph::EdgeKind::FlowNext => M::CoverageRelationFlowNext,
        gorca_graph::EdgeKind::LabelledBy => M::CoverageRelationLabelledBy,
        gorca_graph::EdgeKind::DescribedBy => M::CoverageRelationDescribedBy,
        gorca_graph::EdgeKind::Controls => M::CoverageRelationControls,
        gorca_graph::EdgeKind::FlowsTo => M::CoverageRelationFlowsTo,
        gorca_graph::EdgeKind::GeomBelow => M::CoverageRelationGeomBelow,
        gorca_graph::EdgeKind::GeomRightOf => M::CoverageRelationGeomRightOf,
    }
}

fn is_redacted_or_structural(status: CoverageStatus) -> bool {
    matches!(
        status,
        CoverageStatus::Redacted | CoverageStatus::ExcludedStructural
    )
}

/// Live chooser source for the current scope's coverage categories.
pub(crate) struct CoverageSource {
    runtime: RepresentationRuntime,
    source: ScopeSource,
    epoch: gorca_model::Epoch,
    availability: gorca_represent::Availability,
    context: gorca_represent::Context,
    dir: Arc<MirrorDirectory>,
    doc: Option<(DocId, DocRead)>,
    mapped: RefCell<Vec<CoverageCategory>>,
    attempted: Cell<bool>,
    /// One bounded stale-while-rebuild refresh request per open chooser source: the first
    /// lookup schedules a coalesced rebuild if the Ready field is stale; later page/category
    /// reads use `peek` and never reschedule, so a chooser timer cannot restart a rebuild loop.
    stale_refresh_requested: Cell<bool>,
}

impl std::fmt::Debug for CoverageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoverageSource")
            .field("scope", &self.source.scope())
            .field("mapped", &self.mapped.borrow().len())
            .finish_non_exhaustive()
    }
}

impl CoverageSource {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        runtime: RepresentationRuntime,
        source: ScopeSource,
        epoch: gorca_model::Epoch,
        availability: gorca_represent::Availability,
        context: gorca_represent::Context,
        dir: Arc<MirrorDirectory>,
        doc: Option<(DocId, DocRead)>,
        _current: Option<ReviewNode>,
    ) -> Self {
        Self {
            runtime,
            source,
            epoch,
            availability,
            context,
            dir,
            doc,
            mapped: RefCell::new(Vec::new()),
            attempted: Cell::new(false),
            stale_refresh_requested: Cell::new(false),
        }
    }

    pub(crate) fn field_now(&self) -> Option<Arc<ScopeField>> {
        let lookup = if self.stale_refresh_requested.replace(true) {
            self.runtime
                .peek(&self.source, self.epoch, &self.availability, &self.context)
        } else {
            self.runtime
                .peek_refresh(&self.source, self.epoch, &self.availability, &self.context)
        };
        match lookup {
            CacheLookup::Ready(field) => Some(field),
            CacheLookup::Pending
            | CacheLookup::Failed(_)
            | CacheLookup::Missing
            | CacheLookup::Disabled => None,
        }
    }

    /// Mapping of the current category indexes to coverage categories. When the field is cold
    /// all four categories are offered so the chooser opens and requests the build; once warm
    /// empty categories are omitted.
    fn compute_categories(&self) -> Arc<[Category]> {
        let field = self.field_now();
        let mut mapped = Vec::new();
        if let Some(field) = &field {
            for c in field.snapshot.summary.chooser_categories() {
                if !c.entries.is_empty() && !is_redacted_or_structural(c.status) {
                    mapped.push(c.category);
                }
            }
        } else {
            mapped.extend(COVERAGE_CATEGORIES);
        }
        self.mapped.borrow_mut().clone_from(&mapped);
        mapped
            .into_iter()
            .map(|cat| Category::new(category_id(cat), ChooserTitle::Catalog(category_title(cat))))
            .collect::<Vec<_>>()
            .into()
    }

    fn mapped_cat(&self, field: &ScopeField, idx: usize) -> Option<CoverageCategory> {
        if let Some(cat) = self.mapped.borrow().get(idx).copied() {
            return Some(cat);
        }
        // Direct unit-test calls may ask without a preceding categories() call.
        let cats = self.compute_categories();
        let _ = cats;
        let _ = field;
        self.mapped.borrow().get(idx).copied()
    }

    fn filtered_indices(
        &self,
        field: &ScopeField,
        _cat_idx: usize,
        filter: &FoldedFilter,
        list: &[u32],
    ) -> Vec<u32> {
        // Re-evaluate item_for on every count/page so a node that became secret while the
        // chooser is open is excluded from both the total and the page (SF-10).
        list.iter()
            .copied()
            .filter(|&index| {
                self.item_for(field, index).is_some_and(|item| {
                    filter.is_empty()
                        || item_matches(&item.label, item.detail.as_deref(), None, filter.as_str())
                })
            })
            .collect()
    }

    fn doc_item(
        doc: DocId,
        node: DocNodeId,
        status: CoverageStatus,
        index: u32,
        d: &WebDoc,
    ) -> Option<ChooserItem> {
        let view = d.node(node)?;
        if speakable::secret(d, node) || speakable::node_is_secret(&view) {
            return None;
        }
        let label = element_label(d, node);
        let status_word = t(status_title(status));
        let detail = match element_detail_with_label(d, node, &label) {
            Some(detail) if !detail.trim().is_empty() => {
                msg!(
                    CoverageItemDetail,
                    detail = detail.as_ref(),
                    status = status_word
                )
            }
            _ => status_word.to_owned(),
        };
        let mut item = ChooserItem::new(label, tagged_key(TAG_REPRESENT, u64::from(index)));
        item.detail = Some(Arc::from(detail));
        let _ = doc;
        Some(item)
    }

    fn item_for(&self, field: &ScopeField, index: u32) -> Option<ChooserItem> {
        let node_field = field.snapshot.node(index)?;
        let identity = field.identity(index)?;
        let status = node_field.status_enum()?;
        if identity.redacted || is_redacted_or_structural(status) {
            return None;
        }
        let target = field.target(index)?;
        match target.node {
            ReviewNode::Doc { doc, node } => {
                let (source_doc, read) = self.doc.as_ref()?;
                if *source_doc != doc {
                    return None;
                }
                read.with(|d| Self::doc_item(doc, node, status, index, d))
            }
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
                let status_word = t(status_title(status));
                let (label, detail) = if name.is_empty() {
                    (role.to_owned(), status_word.to_owned())
                } else {
                    (
                        name.to_owned(),
                        msg!(CoverageItemDetail, detail = role, status = status_word),
                    )
                };
                let mut item = ChooserItem::new(label, tagged_key(TAG_REPRESENT, u64::from(index)));
                item.detail = Some(Arc::from(detail));
                Some(item)
            }
            ReviewNode::Desktop => None,
        }
    }

    fn build_page(
        &self,
        field: &ScopeField,
        cat_idx: usize,
        range: Range<usize>,
        filter: &FoldedFilter,
    ) -> Page {
        let Some(category) = self.mapped_cat(field, cat_idx) else {
            return Page::new(Vec::new(), Some(0), false);
        };
        let list = field.snapshot.summary.list(category);
        let indices = self.filtered_indices(field, cat_idx, filter, list);
        let total = indices.len();
        let start = range.start.min(total);
        let end = range.end.min(total);
        let mut items = Vec::with_capacity(end.saturating_sub(start));
        for &index in indices.get(start..end).unwrap_or(&[]) {
            if let Some(item) = self.item_for(field, index) {
                items.push(item);
            }
        }
        Page::new(items, Some(total), end < total)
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

    fn validate_target(&self, field: &ScopeField, index: u32) -> bool {
        let Some(node_field) = field.snapshot.node(index) else {
            return false;
        };
        let Some(status) = node_field.status_enum() else {
            return false;
        };
        if is_redacted_or_structural(status) {
            return false;
        }
        let Some(identity) = field.identity(index) else {
            return false;
        };
        if identity.redacted {
            return false;
        }
        let Some(target) = field.target(index) else {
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

impl ChooserSource for CoverageSource {
    fn title(&self) -> ChooserTitle {
        ChooserTitle::Catalog(M::ChooserTitleCoverage)
    }

    fn categories(&self) -> Arc<[Category]> {
        self.compute_categories()
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        let field = self.field_now()?;
        let category = self.mapped_cat(&field, cat)?;
        let list = field.snapshot.summary.list(category);
        Some(self.filtered_indices(&field, cat, filter, list).len())
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        match self
            .runtime
            .peek(&self.source, self.epoch, &self.availability, &self.context)
        {
            CacheLookup::Ready(field) => {
                PageResult::Ready(self.build_page(&field, cat, range, &filter))
            }
            CacheLookup::Pending => PageResult::Pending,
            CacheLookup::Failed(err) => {
                if self.attempted.replace(true) {
                    return Self::report_failure(out, generation, err);
                }
                match self.runtime.lookup_or_request(
                    self.source.clone(),
                    self.epoch,
                    &self.availability,
                    &self.context,
                ) {
                    CacheLookup::Ready(field) => {
                        PageResult::Ready(self.build_page(&field, cat, range, &filter))
                    }
                    CacheLookup::Pending => PageResult::Pending,
                    CacheLookup::Failed(err) => Self::report_failure(out, generation, err),
                    CacheLookup::Missing | CacheLookup::Disabled => {
                        Self::report_failure(out, generation, ReprError::Unavailable)
                    }
                }
            }
            CacheLookup::Disabled => Self::report_failure(out, generation, ReprError::Unavailable),
            CacheLookup::Missing => {
                if self.attempted.replace(true) {
                    return Self::report_failure(out, generation, ReprError::Unavailable);
                }
                match self.runtime.lookup_or_request(
                    self.source.clone(),
                    self.epoch,
                    &self.availability,
                    &self.context,
                ) {
                    CacheLookup::Ready(field) => {
                        PageResult::Ready(self.build_page(&field, cat, range, &filter))
                    }
                    CacheLookup::Pending => PageResult::Pending,
                    CacheLookup::Failed(err) => Self::report_failure(out, generation, err),
                    CacheLookup::Missing | CacheLookup::Disabled => {
                        Self::report_failure(out, generation, ReprError::Unavailable)
                    }
                }
            }
        }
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
        let Ok(index) = u32::try_from(raw) else {
            return false;
        };
        let Some(field) = self.field_now() else {
            return false;
        };
        self.validate_target(&field, index)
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
        let Ok(index) = u32::try_from(raw) else {
            return Vec::new();
        };
        let Some(field) = self.field_now() else {
            return Vec::new();
        };
        if !self.validate_target(&field, index) {
            return Vec::new();
        }
        let Some(target) = field.target(index) else {
            return Vec::new();
        };
        vec![ChooserEffect::JumpTo {
            target: target.jump_target(),
        }]
    }
}
