// SPDX-License-Identifier: GPL-3.0-or-later
//! Elements-list chooser source over the active document mirror (ADR-0034 §2.4, M15 S-8).
//!
//! Categories: headings, links, landmarks, form fields, buttons and tables, in that order; empty
//! categories are omitted. Counts and pages come from the `WebDoc` treap category indexes in
//! `DocRead::with`; no AT-SPI call is made and no `Arc<WebDoc>` is held for the life of the
//! chooser. Labels and details are read from each node's fused entry
//! ([`crate::browse::present::element_label`]); a field's value and the text or detail of a secret
//! node never enter an item. Filtering folds with the shared `fold_search`; a filter query is
//! derived on a background worker with generation cancellation and bounded cached orders.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, PoisonError};

use gorca_doc::web::{Cat, DocRead, WebDoc};
use gorca_i18n::MsgId as M;
use gorca_model::sem::{Check, Current, Expand, Select, SemFlags};
use gorca_model::{DocId, DocNodeId};

use super::super::fold::{filter_fold, match_keys};
use super::super::source::ChooserSource;
use super::super::types::{
    ActionList, CatId, Category, ChooserAction, ChooserItem, ChooserOut, ChooserTitle,
    FILTER_CHECK_EVERY, FoldedFilter, ItemKey, ItemState, PAGE_ITEMS, Page, PageError, PageResult,
};
use crate::browse::present::{element_detail_with_label, element_label};
use crate::hints::{HintEntry, HintGroup, HintValue, PluginHints};

/// The element categories, in display order (ADR-0034 §2.4).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ElementCat {
    Headings,
    Links,
    Landmarks,
    FormFields,
    Buttons,
    Tables,
}

impl ElementCat {
    /// Every category, in display order.
    pub const ALL: [ElementCat; 6] = [
        ElementCat::Headings,
        ElementCat::Links,
        ElementCat::Landmarks,
        ElementCat::FormFields,
        ElementCat::Buttons,
        ElementCat::Tables,
    ];

    const fn index(self) -> usize {
        match self {
            ElementCat::Headings => 0,
            ElementCat::Links => 1,
            ElementCat::Landmarks => 2,
            ElementCat::FormFields => 3,
            ElementCat::Buttons => 4,
            ElementCat::Tables => 5,
        }
    }

    pub fn title(self) -> M {
        match self {
            ElementCat::Headings => M::ChooserCategoryHeadings,
            ElementCat::Links => M::ChooserCategoryLinks,
            ElementCat::Landmarks => M::ChooserCategoryLandmarks,
            ElementCat::FormFields => M::ChooserCategoryFormFields,
            ElementCat::Buttons => M::ChooserCategoryButtons,
            ElementCat::Tables => M::ChooserCategoryTables,
        }
    }
}

/// A 0-based rank for the treap selectors; ranks beyond `u32::MAX` cannot exist in a `WebDoc`.
fn rank(k: usize) -> u32 {
    u32::try_from(k).unwrap_or(u32::MAX)
}

fn is_button(d: &WebDoc, id: DocNodeId) -> bool {
    d.node(id).is_some_and(|v| v.cats.intersects(Cat::BUTTON))
}

/// A virtual control (button or checkable) silenced by `report.virtual_buttons = false` (or the
/// feature gate off): it stays out of the elements list when `include_virtual` is false.
fn is_hidden_control(d: &WebDoc, id: DocNodeId, include_virtual: bool) -> bool {
    !include_virtual && crate::vact::vbutton_of(d, id).is_some()
}

/// Count hidden virtual checkables (form fields) in document order; buttons have their own
/// category.
fn hidden_controls_total(d: &WebDoc, include_virtual: bool) -> usize {
    if include_virtual {
        return 0;
    }
    let mut n = 0usize;
    let mut cur = d.first_of(Cat::CHECKBOX);
    while let Some(id) = cur {
        if is_hidden_control(d, id, include_virtual) {
            n = n.saturating_add(1);
        }
        cur = d.next(id, Cat::CHECKBOX);
    }
    n
}

/// Hidden virtual checkables at or before `node` in document order.
fn hidden_controls_prefix(d: &WebDoc, node: DocNodeId, include_virtual: bool) -> usize {
    if include_virtual {
        return 0;
    }
    let mut n = 0usize;
    let mut cur = d.first_of(Cat::CHECKBOX);
    while let Some(id) = cur {
        if is_hidden_control(d, id, include_virtual) {
            match d.cmp_order(id, node) {
                Some(Ordering::Less) => n = n.saturating_add(1),
                Some(Ordering::Equal) => {
                    n = n.saturating_add(1);
                    break;
                }
                _ => break,
            }
        }
        cur = d.next(id, Cat::CHECKBOX);
    }
    n
}

/// Number of nodes in a category, from the treap's ranked counters. Form fields exclude buttons
/// (buttons have their own category; every `Cat::BUTTON` node also carries `Cat::FORM_FIELD`).
fn cat_total(d: &WebDoc, cat: ElementCat, include_virtual: bool) -> usize {
    let n = |c: Cat| d.count(c).unwrap_or(0) as usize;
    match cat {
        ElementCat::Headings => n(Cat::HEADING),
        ElementCat::Links => n(Cat::LINK),
        ElementCat::Landmarks => n(Cat::LANDMARK).saturating_add(n(Cat::REGION)),
        ElementCat::FormFields => n(Cat::FORM_FIELD)
            .saturating_sub(n(Cat::BUTTON))
            .saturating_sub(hidden_controls_total(d, include_virtual)),
        ElementCat::Buttons if include_virtual => n(Cat::BUTTON),
        ElementCat::Buttons => {
            let mut total = 0usize;
            let mut cur = d.first_of(Cat::BUTTON);
            while let Some(id) = cur {
                if !is_hidden_control(d, id, include_virtual) {
                    total = total.saturating_add(1);
                }
                cur = d.next(id, Cat::BUTTON);
            }
            total
        }
        ElementCat::Tables => n(Cat::TABLE),
    }
}

/// The k-th node of the sorted union of two ranked single-bit categories (landmarks are
/// `LANDMARK | REGION`; the two bits are exclusive in `cats_of`). O(log n) selections.
fn kth_union(d: &WebDoc, a: Cat, b: Cat, k: usize) -> Option<DocNodeId> {
    let na = d.count(a)? as usize;
    let nb = d.count(b)? as usize;
    if k >= na.saturating_add(nb) {
        return None;
    }
    let before = |i: usize| -> bool {
        // True when `i` elements of `a` can precede the k-th element: a[i-1] < b[k-i].
        let j = k - i;
        if i == 0 || j == nb {
            return true;
        }
        let (Some(x), Some(y)) = (d.kth(a, rank(i - 1)), d.kth(b, rank(j))) else {
            return true;
        };
        d.cmp_order(x, y) == Some(Ordering::Less)
    };
    let mut lo = k.saturating_sub(nb);
    let mut hi = k.min(na);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if before(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let i = lo;
    let j = k - i;
    match (d.kth(a, rank(i)), d.kth(b, rank(j))) {
        (Some(x), Some(y)) => Some(if d.cmp_order(x, y) == Some(Ordering::Less) {
            x
        } else {
            y
        }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// Number of buttons strictly before `node` in document order (binary search over the ranked
/// `BUTTON` index).
fn buttons_before(d: &WebDoc, node: DocNodeId, nb: usize) -> Option<usize> {
    let (mut lo, mut hi) = (0usize, nb);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let b = d.kth(Cat::BUTTON, rank(mid))?;
        if d.cmp_order(b, node) == Some(Ordering::Less) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(lo)
}

/// Number of shown form fields among the first `i + 1` nodes of `Cat::FORM_FIELD`.
fn form_prefix(d: &WebDoc, nb: usize, i: usize, include_virtual: bool) -> Option<usize> {
    let node = d.kth(Cat::FORM_FIELD, rank(i))?;
    let before = buttons_before(d, node, nb)?;
    let at_button = usize::from(is_button(d, node));
    let hidden = hidden_controls_prefix(d, node, include_virtual);
    Some((i + 1).saturating_sub(before + at_button + hidden))
}

/// The k-th shown form field (document order), by binary search over the ranked `FORM_FIELD`
/// sequence. Virtual checkables are filtered when `include_virtual` is false.
fn kth_form_field(d: &WebDoc, k: usize, include_virtual: bool) -> Option<DocNodeId> {
    let na = d.count(Cat::FORM_FIELD)? as usize;
    let nb = d.count(Cat::BUTTON)? as usize;
    let total = na
        .saturating_sub(nb)
        .saturating_sub(hidden_controls_total(d, include_virtual));
    if k >= total {
        return None;
    }
    let (mut lo, mut hi) = (0usize, na);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let count = form_prefix(d, nb, mid, include_virtual)?;
        if count > k {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let node = d.kth(Cat::FORM_FIELD, rank(lo))?;
    (!is_button(d, node) && !is_hidden_control(d, node, include_virtual)).then_some(node)
}

/// Nodes of `cat` in document order for `[start, end)`: one O(log n) seek, then `next` walking.
fn collect_range(
    d: &WebDoc,
    cat: ElementCat,
    start: usize,
    end: usize,
    include_virtual: bool,
) -> Vec<DocNodeId> {
    let mut out = Vec::with_capacity(end.saturating_sub(start));
    if start >= end {
        return out;
    }
    if cat == ElementCat::Buttons && !include_virtual {
        let mut index = 0usize;
        let mut cur = d.first_of(Cat::BUTTON);
        while let Some(id) = cur {
            if !is_hidden_control(d, id, include_virtual) {
                if index >= start && out.len() < end - start {
                    out.push(id);
                }
                index = index.saturating_add(1);
                if index >= end {
                    break;
                }
            }
            cur = d.next(id, Cat::BUTTON);
        }
        return out;
    }
    let single = match cat {
        ElementCat::Headings => Some(Cat::HEADING),
        ElementCat::Links => Some(Cat::LINK),
        ElementCat::Buttons => Some(Cat::BUTTON),
        ElementCat::Tables => Some(Cat::TABLE),
        ElementCat::Landmarks | ElementCat::FormFields => None,
    };
    if let Some(c) = single {
        let Some(first) = d.kth(c, rank(start)) else {
            return out;
        };
        out.push(first);
        let mut cur = first;
        while out.len() < end - start {
            let Some(n) = d.next(cur, c) else {
                break;
            };
            out.push(n);
            cur = n;
        }
        return out;
    }
    let first = match cat {
        ElementCat::Landmarks => kth_union(d, Cat::LANDMARK, Cat::REGION, start),
        ElementCat::FormFields => kth_form_field(d, start, include_virtual),
        ElementCat::Headings | ElementCat::Links | ElementCat::Buttons | ElementCat::Tables => None,
    };
    let Some(first) = first else {
        return out;
    };
    out.push(first);
    let mask = match cat {
        ElementCat::Landmarks => Cat::ANY_LANDMARK,
        ElementCat::FormFields => Cat::FORM_FIELD,
        ElementCat::Headings | ElementCat::Links | ElementCat::Buttons | ElementCat::Tables => {
            return out;
        }
    };
    let mut cur = first;
    while out.len() < end - start {
        let mut next = d.next(cur, mask);
        if cat == ElementCat::FormFields {
            while let Some(n) = next {
                if !is_button(d, n) && !is_hidden_control(d, n, include_virtual) {
                    break;
                }
                next = d.next(n, Cat::FORM_FIELD);
            }
        }
        let Some(n) = next else {
            break;
        };
        out.push(n);
        cur = n;
    }
    out
}

fn cancelled(cancel: Option<&AtomicU32>, generation: u32) -> bool {
    cancel.is_some_and(|g| g.load(AtomicOrdering::Relaxed) != generation)
}

/// Every node of `cat` in document order, checking generation cancellation every
/// [`FILTER_CHECK_EVERY`] items when `cancel` is given.
fn all_nodes(
    d: &WebDoc,
    cat: ElementCat,
    generation: u32,
    cancel: Option<&AtomicU32>,
    include_virtual: bool,
) -> Option<Vec<DocNodeId>> {
    let total = cat_total(d, cat, include_virtual);
    let mut out = Vec::with_capacity(total);
    let check = |i: usize| -> bool {
        !i.is_multiple_of(FILTER_CHECK_EVERY) || !cancelled(cancel, generation)
    };
    match cat {
        ElementCat::Headings | ElementCat::Links | ElementCat::Buttons | ElementCat::Tables => {
            let c = match cat {
                ElementCat::Headings => Cat::HEADING,
                ElementCat::Links => Cat::LINK,
                ElementCat::Buttons => Cat::BUTTON,
                ElementCat::Tables => Cat::TABLE,
                ElementCat::Landmarks | ElementCat::FormFields => return Some(out),
            };
            let mut cur = d.first_of(c);
            while let Some(id) = cur {
                if !check(out.len()) {
                    return None;
                }
                if !is_hidden_control(d, id, include_virtual) {
                    out.push(id);
                }
                cur = d.next(id, c);
            }
        }
        ElementCat::Landmarks => {
            let mut cur = d.first_of(Cat::ANY_LANDMARK);
            while let Some(id) = cur {
                if !check(out.len()) {
                    return None;
                }
                out.push(id);
                cur = d.next(id, Cat::ANY_LANDMARK);
            }
        }
        ElementCat::FormFields => {
            let mut cur = d.first_of(Cat::FORM_FIELD);
            while let Some(id) = cur {
                if !check(out.len()) {
                    return None;
                }
                if !is_button(d, id) && !is_hidden_control(d, id, include_virtual) {
                    out.push(id);
                }
                cur = d.next(id, Cat::FORM_FIELD);
            }
        }
    }
    Some(out)
}

/// The folded search key of one node: label and detail, NUL-separated (the same shape the list
/// source uses; the label stays first so a label prefix is a key prefix).
fn key_of_node(d: &WebDoc, id: DocNodeId) -> String {
    let label = element_label(d, id);
    let detail = element_detail_with_label(d, id, &label);
    let mut key = filter_fold(&label);
    if let Some(detail) = detail {
        key.push('\0');
        key.push_str(&filter_fold(&detail));
    }
    key
}

fn item_state(d: &WebDoc, id: DocNodeId) -> Option<ItemState> {
    let v = d.node(id)?;
    let secret = crate::speakable::node_is_secret(&v) || crate::speakable::secret(d, id);
    let mut state = ItemState {
        secret_stripped: secret,
        ..ItemState::default()
    };
    let node_visited = v.flags.contains(gorca_doc::web::NodeFlags::VISITED)
        || v.cats.intersects(Cat::LINK_VISITED);
    if let Some(e) = v.sem_ref() {
        state.visited = e.sem.flags.contains(SemFlags::VISITED) || node_visited;
        state.checked = matches!(e.sem.check, Check::On | Check::Mixed);
        state.expanded = e.sem.expand == Expand::Expanded;
        state.selected = e.sem.select == Select::On;
        state.current = e.sem.current != Current::No;
    } else {
        state.visited = node_visited;
    }
    Some(state)
}

fn hint_detail(d: &WebDoc, id: DocNodeId, hints: Option<&PluginHints>) -> Option<String> {
    let hints = hints?;
    let v = d.node(id)?;
    // Fail closed: a secret node (including X-5 sensitive apps and X-10 private windows) never
    // exposes plugin annotations or hint provenance in the elements list.
    if crate::speakable::node_is_secret(&v) || crate::speakable::secret(d, id) {
        return None;
    }
    let src = v.data.as_ref()?.src?;
    let entries = hints.lookup(src);
    if entries.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let annotation = hints
        .annotation(src, HintGroup::DescriptionAnnotation)
        .or_else(|| hints.annotation(src, HintGroup::ImageAltAnnotation));
    if let Some(HintEntry {
        value: HintValue::Text(text),
        source,
        hedged,
        ..
    }) = annotation
    {
        let source = source.split('#').next().unwrap_or(source.as_ref());
        parts.push(if hedged {
            gorca_i18n::msg!(
                AnnotationUnverifiedSource,
                source = source,
                text = text.as_ref()
            )
        } else {
            gorca_i18n::msg!(AnnotationFromSource, source = source, text = text.as_ref())
        });
    }
    let nav = hints
        .best_nav(src, HintGroup::NavQuicknavHint)
        .or_else(|| hints.best_nav(src, HintGroup::NavLandmarkHint));
    if let Some(HintEntry { source, hedged, .. }) = nav {
        let source = source.split('#').next().unwrap_or(source.as_ref());
        parts.push(if hedged {
            gorca_i18n::msg!(HintUnverifiedSource, source = source)
        } else {
            gorca_i18n::msg!(HintFromSource, source = source)
        });
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn item_of_node(
    d: &WebDoc,
    doc: DocId,
    cat: ElementCat,
    id: DocNodeId,
    hints: Option<&PluginHints>,
) -> Option<ChooserItem> {
    let v = d.node(id)?;
    let label = element_label(d, id);
    let detail = element_detail_with_label(d, id, &label);
    let hint = hint_detail(d, id, hints);
    let mut item = ChooserItem::new(label, ItemKey::Doc { doc, node: id });
    let detail = match (detail, hint) {
        (Some(detail), Some(hint)) => {
            let mut combined = String::with_capacity(detail.len() + hint.len() + 2);
            combined.push_str(&detail);
            combined.push_str("; ");
            combined.push_str(&hint);
            Some(combined)
        }
        (Some(detail), None) => Some(detail.to_string()),
        (None, Some(hint)) => Some(hint),
        (None, None) => None,
    };
    if let Some(detail) = detail {
        item = item.with_detail(detail);
    }
    if cat == ElementCat::Headings {
        let level = v.sem_ref().map_or(v.level, |e| {
            if e.sem.level > 0 {
                e.sem.level
            } else {
                v.level
            }
        });
        if (1..=6).contains(&level) {
            item = item.with_level(level);
        }
    }
    Some(item.with_state(item_state(d, id)?))
}

fn unfiltered_page(
    d: &WebDoc,
    doc: DocId,
    cat: ElementCat,
    range: Range<usize>,
    include_virtual: bool,
    hints: Option<&PluginHints>,
) -> Page {
    let total = cat_total(d, cat, include_virtual);
    let start = range.start.min(total);
    let end = range.end.min(total).min(start.saturating_add(PAGE_ITEMS));
    let nodes = collect_range(d, cat, start, end, include_virtual);
    let items: Vec<ChooserItem> = nodes
        .iter()
        .filter_map(|id| item_of_node(d, doc, cat, *id, hints))
        .collect();
    Page::new(items, Some(total), end < total)
}

#[derive(Debug)]
struct CatKeys {
    rev: u64,
    nodes: Arc<Vec<DocNodeId>>,
    keys: Arc<Vec<String>>,
}

#[derive(Debug, Default)]
struct BgState {
    running: bool,
    queued: Option<FilterJob>,
}

#[derive(Debug)]
struct FilterBg {
    generation: AtomicU32,
    state: Mutex<BgState>,
}

#[derive(Debug)]
struct FilterJob {
    kind: ElementCat,
    range: Range<usize>,
    query: FoldedFilter,
    generation: u32,
    out: ChooserOut,
    lang: gorca_i18n::Lang,
}

/// Bounds of the ready filtered-order cache; orders are keyed by document revision and query so
/// an unchanged query is answered in O(page) without rescanning the key list on the Reader.
const MAX_CACHED_FILTERS: usize = 8;
const MAX_CACHED_FILTER_INDICES: usize = 2_000_000;

#[derive(Debug)]
struct CachedFilter {
    kind: ElementCat,
    rev: u64,
    query: FoldedFilter,
    keys: Arc<CatKeys>,
    order: Arc<Vec<usize>>,
}

#[derive(Debug, Default)]
struct FilterCache {
    entries: VecDeque<CachedFilter>,
    indices: usize,
}

#[derive(Debug)]
struct Shared {
    doc: DocId,
    read: DocRead,
    include_virtual: bool,
    hints: Option<Arc<PluginHints>>,
    keys: Mutex<[Option<Arc<CatKeys>>; 6]>,
    filter_cache: Mutex<FilterCache>,
    bg: Arc<FilterBg>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn build_keys_cancellable(
    d: &WebDoc,
    kind: ElementCat,
    generation: u32,
    cancel: Option<&AtomicU32>,
    include_virtual: bool,
) -> Option<Arc<CatKeys>> {
    let rev = d.revision();
    let nodes = all_nodes(d, kind, generation, cancel, include_virtual)?;
    let mut keys = Vec::with_capacity(nodes.len());
    for (i, id) in nodes.iter().enumerate() {
        if i.is_multiple_of(FILTER_CHECK_EVERY) && cancelled(cancel, generation) {
            return None;
        }
        keys.push(key_of_node(d, *id));
    }
    Some(Arc::new(CatKeys {
        rev,
        nodes: Arc::new(nodes),
        keys: Arc::new(keys),
    }))
}

impl Shared {
    fn cached_keys(&self, kind: ElementCat, rev: u64) -> Option<Arc<CatKeys>> {
        let guard = lock(&self.keys);
        guard[kind.index()]
            .as_ref()
            .filter(|c| c.rev == rev)
            .map(Arc::clone)
    }

    fn store_keys(&self, kind: ElementCat, rev: u64, keys: Arc<CatKeys>) -> Arc<CatKeys> {
        let mut guard = lock(&self.keys);
        if let Some(existing) = guard[kind.index()].as_ref()
            && existing.rev == rev
        {
            return Arc::clone(existing);
        }
        guard[kind.index()] = Some(Arc::clone(&keys));
        keys
    }

    fn cached_filter(
        &self,
        kind: ElementCat,
        rev: u64,
        query: &str,
    ) -> Option<(Arc<CatKeys>, Arc<Vec<usize>>)> {
        let cache = lock(&self.filter_cache);
        cache
            .entries
            .iter()
            .find(|e| e.kind == kind && e.rev == rev && e.query.as_str() == query)
            .map(|e| (Arc::clone(&e.keys), Arc::clone(&e.order)))
    }

    fn store_filter(
        &self,
        kind: ElementCat,
        rev: u64,
        query: FoldedFilter,
        keys: Arc<CatKeys>,
        order: Arc<Vec<usize>>,
    ) {
        if order.len() > MAX_CACHED_FILTER_INDICES {
            return;
        }
        let mut guard = lock(&self.filter_cache);
        let FilterCache { entries, indices } = &mut *guard;
        // Entries of an older revision can never be used again: drop them first.
        entries.retain(|e| {
            let keep = e.rev == rev;
            if !keep {
                *indices = indices.saturating_sub(e.order.len());
            }
            keep
        });
        if let Some(pos) = entries
            .iter()
            .position(|e| e.kind == kind && e.query.as_str() == query.as_str())
            && let Some(old) = entries.remove(pos)
        {
            *indices = indices.saturating_sub(old.order.len());
        }
        *indices = indices.saturating_add(order.len());
        entries.push_back(CachedFilter {
            kind,
            rev,
            query,
            keys,
            order,
        });
        while entries.len() > 1
            && (entries.len() > MAX_CACHED_FILTERS || *indices > MAX_CACHED_FILTER_INDICES)
        {
            if let Some(old) = entries.pop_front() {
                *indices = indices.saturating_sub(old.order.len());
            }
        }
    }

    /// Build the key list if needed and derive the filtered page order for `query`. All the
    /// heavy work happens on the caller's snapshot outside `DocRead::with`; `cancel` is checked
    /// by the key build and match every `FILTER_CHECK_EVERY` items.
    #[allow(clippy::too_many_arguments)]
    fn filtered_page(
        &self,
        doc: &WebDoc,
        kind: ElementCat,
        rev: u64,
        query: &FoldedFilter,
        range: Range<usize>,
        generation: u32,
        cancel: Option<&AtomicU32>,
    ) -> Option<Page> {
        if let Some((keys, order)) = self.cached_filter(kind, rev, query.as_str()) {
            return Some(page_from_order(
                doc,
                self.doc,
                kind,
                &keys,
                &order,
                range,
                self.hints.as_deref(),
            ));
        }
        let keys = if let Some(keys) = self.cached_keys(kind, rev) {
            keys
        } else {
            let built =
                build_keys_cancellable(doc, kind, generation, cancel, self.include_virtual)?;
            self.store_keys(kind, rev, built)
        };
        let order = Arc::new(match_keys(&keys.keys, query.as_str(), generation, cancel)?);
        self.store_filter(
            kind,
            rev,
            query.clone(),
            Arc::clone(&keys),
            Arc::clone(&order),
        );
        Some(page_from_order(
            doc,
            self.doc,
            kind,
            &keys,
            &order,
            range,
            self.hints.as_deref(),
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn page_from_order(
    d: &WebDoc,
    doc: DocId,
    kind: ElementCat,
    keys: &CatKeys,
    order: &[usize],
    range: Range<usize>,
    hints: Option<&PluginHints>,
) -> Page {
    let total = order.len();
    let start = range.start.min(total);
    let end = range.end.min(total).min(start.saturating_add(PAGE_ITEMS));
    let items: Vec<ChooserItem> = order[start..end]
        .iter()
        .filter_map(|&i| {
            let node = *keys.nodes.get(i)?;
            item_of_node(d, doc, kind, node, hints)
        })
        .collect();
    Page::new(items, Some(total), end < total)
}

/// One background filter job. The snapshot is released before the reply is delivered.
fn run_job(shared: &Shared, job: &FilterJob, cancel: Option<&AtomicU32>) -> Option<Page> {
    let _lang = gorca_i18n::scoped(job.lang);
    let doc = shared.read.snapshot();
    let rev = doc.revision();
    shared.filtered_page(
        &doc,
        job.kind,
        rev,
        &job.query,
        job.range.clone(),
        job.generation,
        cancel,
    )
}

fn worker_loop(shared: &Shared, bg: &FilterBg, first: FilterJob) {
    let mut job = first;
    loop {
        let ok = std::panic::catch_unwind(AssertUnwindSafe(|| {
            if bg.generation.load(AtomicOrdering::Relaxed) == job.generation
                && let Some(page) = run_job(shared, &job, Some(&bg.generation))
                && bg.generation.load(AtomicOrdering::Relaxed) == job.generation
            {
                job.out.reply(job.generation, Ok(page));
            }
        }));
        if ok.is_err() {
            tracing::warn!("elements filter worker panicked; replying unavailable");
            job.out.reply(job.generation, Err(PageError::Unavailable));
            let queued = {
                let mut st = lock(&bg.state);
                st.running = false;
                st.queued.take()
            };
            if let Some(q) = queued {
                q.out.reply(q.generation, Err(PageError::Unavailable));
            }
            return;
        }
        let next = {
            let mut st = lock(&bg.state);
            if let Some(queued) = st.queued.take() {
                Some(queued)
            } else {
                st.running = false;
                None
            }
        };
        match next {
            Some(next) => job = next,
            None => return,
        }
    }
}

fn spawn_worker(shared: Arc<Shared>, bg: Arc<FilterBg>, job: FilterJob) {
    let bg_panic = Arc::clone(&bg);
    let bg_spawn = Arc::clone(&bg);
    let work = move || {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            worker_loop(&shared, &bg, job);
        }));
        if result.is_err() {
            let queued = {
                let mut st = lock(&bg_panic.state);
                st.running = false;
                st.queued.take()
            };
            if let Some(q) = queued {
                q.out.reply(q.generation, Err(PageError::Unavailable));
            }
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        drop(handle.spawn_blocking(work));
    } else if let Err(e) = std::thread::Builder::new()
        .name("gorca-elements-filter".to_owned())
        .spawn(work)
    {
        tracing::warn!(error = %e, "elements filter worker could not spawn");
        lock(&bg_spawn.state).running = false;
    }
}

/// The elements-list source over one document (ADR-0034 §2.4).
pub struct ElementsSource {
    shared: Arc<Shared>,
    /// Non-empty categories at open, in display order; `cat` indexes passed to the engine index
    /// this list.
    kinds: Vec<ElementCat>,
    categories: Arc<[Category]>,
    title: ChooserTitle,
}

impl std::fmt::Debug for ElementsSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElementsSource")
            .field("doc", &self.shared.doc)
            .field("kinds", &self.kinds)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl ElementsSource {
    /// Open over `doc`'s current snapshot. Empty categories are omitted; if every category is
    /// empty the source has no categories and [`Self::is_empty`] is true.
    pub fn new(doc: DocId, read: DocRead) -> Self {
        Self::with_virtual_buttons(doc, read, true)
    }

    /// Like [`Self::new`], with virtual buttons included only when `include_virtual` is true
    /// (`report.virtual_buttons` and `[vactions] enabled`, ADR-0028 §2.2.1).
    pub fn with_virtual_buttons(doc: DocId, read: DocRead, include_virtual: bool) -> Self {
        Self::with_virtual_buttons_and_hints(doc, read, include_virtual, None)
    }

    /// Like [`Self::with_virtual_buttons`], with advisory plugin hints/annotations (explicit
    /// chooser provenance only; they never change observed labels or categories).
    pub fn with_virtual_buttons_and_hints(
        doc: DocId,
        read: DocRead,
        include_virtual: bool,
        hints: Option<Arc<PluginHints>>,
    ) -> Self {
        let shared = Arc::new(Shared {
            doc,
            read,
            include_virtual,
            hints,
            keys: Mutex::new(std::array::from_fn(|_| None)),
            filter_cache: Mutex::new(FilterCache::default()),
            bg: Arc::new(FilterBg {
                generation: AtomicU32::new(0),
                state: Mutex::new(BgState::default()),
            }),
        });
        let mut kinds = Vec::new();
        let mut categories = Vec::new();
        shared.read.with(|d| {
            for cat in ElementCat::ALL {
                if cat_total(d, cat, include_virtual) > 0 {
                    kinds.push(cat);
                    categories.push(Category::new(
                        CatId(u32::try_from(cat.index()).unwrap_or(0)),
                        ChooserTitle::Catalog(cat.title()),
                    ));
                }
            }
        });
        Self {
            shared,
            kinds,
            categories: categories.into(),
            title: ChooserTitle::Catalog(M::ChooserTitleElements),
        }
    }

    /// True when the document has no element in any category.
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// The node count of `cat` in the current snapshot (tests and diagnostics).
    pub fn total(&self, cat: ElementCat) -> usize {
        self.shared
            .read
            .with(|d| cat_total(d, cat, self.shared.include_virtual))
    }

    /// The categories this source offered at open.
    pub fn kinds(&self) -> &[ElementCat] {
        &self.kinds
    }

    /// The node id of the `index`-th item of `cat` in the current snapshot (tests).
    pub fn node_at(&self, cat: usize, index: usize) -> Option<DocNodeId> {
        let kind = *self.kinds.get(cat)?;
        self.shared.read.with(|d| {
            collect_range(
                d,
                kind,
                index,
                index.saturating_add(1),
                self.shared.include_virtual,
            )
            .into_iter()
            .next()
        })
    }

    fn submit(&self, job: FilterJob) {
        self.shared
            .bg
            .generation
            .store(job.generation, AtomicOrdering::Relaxed);
        let mut st = lock(&self.shared.bg.state);
        if st.running {
            st.queued = Some(job);
            return;
        }
        st.running = true;
        drop(st);
        spawn_worker(Arc::clone(&self.shared), Arc::clone(&self.shared.bg), job);
    }
}

impl ChooserSource for ElementsSource {
    fn title(&self) -> ChooserTitle {
        self.title.clone()
    }

    fn categories(&self) -> Arc<[Category]> {
        Arc::clone(&self.categories)
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        let kind = *self.kinds.get(cat)?;
        let shared = &self.shared;
        if filter.is_empty() {
            return Some(
                shared
                    .read
                    .with(|d| cat_total(d, kind, shared.include_virtual)),
            );
        }
        // A filtered count is served only from a ready result for the current revision: the
        // Reader never scans the key list.
        let rev = shared.read.with(WebDoc::revision);
        shared
            .cached_filter(kind, rev, filter.as_str())
            .map(|(_, order)| order.len())
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        let Some(&kind) = self.kinds.get(cat) else {
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        };
        if filter.is_empty() {
            return PageResult::Ready(self.shared.read.with(|d| {
                unfiltered_page(
                    d,
                    self.shared.doc,
                    kind,
                    range,
                    self.shared.include_virtual,
                    self.shared.hints.as_deref(),
                )
            }));
        }
        // Work from an owned snapshot, never inside the `DocRead` read guard.
        let snapshot = self.shared.read.snapshot();
        let rev = snapshot.revision();
        if let Some((keys, order)) = self.shared.cached_filter(kind, rev, filter.as_str()) {
            return PageResult::Ready(page_from_order(
                &snapshot,
                self.shared.doc,
                kind,
                &keys,
                &order,
                range,
                self.shared.hints.as_deref(),
            ));
        }
        // Production (listener installed) never scans keys on the Reader, not even a small
        // category: every uncached query is derived on the worker.
        if out.listener.is_some() {
            self.submit(FilterJob {
                kind,
                range,
                query: filter,
                generation,
                out: out.clone(),
                lang: gorca_i18n::language(),
            });
            return PageResult::Pending;
        }
        // A listener-less caller (test fixtures) computes from the owned snapshot outside the
        // read guard; production requests always use the background worker above.
        match self
            .shared
            .filtered_page(&snapshot, kind, rev, &filter, range, generation, None)
        {
            Some(page) => PageResult::Ready(page),
            None => PageResult::Ready(Page::new(Vec::new(), Some(0), false)),
        }
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        let mut actions = ActionList::new();
        let ItemKey::Doc { doc, node } = item.key else {
            return actions;
        };
        if doc != self.shared.doc {
            return actions;
        }
        actions.push(ChooserAction::Move);
        let activate = self.shared.read.with(|d| {
            d.is_attached(node)
                && d.node(node)
                    .is_some_and(|v| v.cats.intersects(Cat::LINK | Cat::FORM_FIELD | Cat::BUTTON))
        });
        if activate {
            actions.push(ChooserAction::Activate);
        }
        actions
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        let ItemKey::Doc { doc, node } = item.key else {
            return false;
        };
        doc == self.shared.doc && self.shared.read.with(|d| d.is_attached(node))
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex, PoisonError};

    use gorca_doc::web::{
        Cat, DocOp, DocRead, DocWriter, NodeData, NodeFlags, NodeSpec, SubtreeSpec, channel,
    };
    use gorca_i18n::{Lang, MsgId, t_in};
    use gorca_model::sem::{Check, SemEntry, SemFlags, SemRole};
    use gorca_model::{DocId, Value};
    use gorca_present::IrFlags;

    use super::*;
    use crate::chooser::engine::{Chooser, ChooserEvent, ChooserPhase};
    use crate::chooser::filter_fold;
    use crate::chooser::present::{EntryText, ListReport, present_entry};
    use crate::chooser::source::ChooserSource;
    use crate::chooser::types::{
        ChooserAction, ChooserItem, ChooserOut, ChooserPageListener, ChooserPageMsg, Page,
        PageResult,
    };
    use crate::mode::ChooserId;

    fn sem_data(
        role: SemRole,
        name: Option<&str>,
        flags: SemFlags,
        level: u8,
        check: Check,
    ) -> Arc<NodeData> {
        let mut e = SemEntry::default();
        e.sem.role = role;
        e.sem.level = level;
        e.sem.flags = flags;
        e.sem.check = check;
        if let Some(n) = name {
            e.name = Some(Arc::from(n));
        }
        Arc::new(NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        })
    }

    fn leaf_text(role: SemRole, text: &str) -> SubtreeSpec {
        SubtreeSpec::leaf(NodeSpec::new(role).text(text))
    }

    fn text_node(role: SemRole, name: &str) -> SubtreeSpec {
        SubtreeSpec::with_children(
            NodeSpec::new(role).name(name).data(sem_data(
                role,
                Some(name),
                SemFlags::empty(),
                0,
                Check::NotCheckable,
            )),
            vec![leaf_text(SemRole::StaticText, name)],
        )
    }

    fn sample_spec() -> SubtreeSpec {
        let heading = |name: &str, level: u8| {
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Heading)
                    .level(level)
                    .name(name)
                    .data(sem_data(
                        SemRole::Heading,
                        Some(name),
                        SemFlags::empty(),
                        level,
                        Check::NotCheckable,
                    )),
                vec![leaf_text(SemRole::StaticText, name)],
            )
        };
        let link = |name: &str, visited: bool| {
            let flags = if visited {
                SemFlags::VISITED
            } else {
                SemFlags::empty()
            };
            let nf = if visited {
                NodeFlags::VISITED
            } else {
                NodeFlags::NONE
            };
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Link)
                    .name(name)
                    .flags(nf)
                    .data(sem_data(
                        SemRole::Link,
                        Some(name),
                        flags | SemFlags::FOCUSABLE,
                        0,
                        Check::NotCheckable,
                    )),
                vec![leaf_text(SemRole::StaticText, name)],
            )
        };
        let landmark = |role: SemRole, name: &str, flags: NodeFlags| {
            SubtreeSpec::with_children(
                NodeSpec::new(role).name(name).flags(flags).data(sem_data(
                    role,
                    Some(name),
                    SemFlags::empty(),
                    0,
                    Check::NotCheckable,
                )),
                Vec::new(),
            )
        };
        let secret = {
            let mut e = SemEntry::default();
            e.sem.role = SemRole::PasswordBox;
            e.sem.flags = SemFlags::SECRET | SemFlags::FOCUSABLE | SemFlags::EDITABLE;
            e.name = Some(Arc::from("Password"));
            let data = NodeData {
                sem: Some(Arc::new(e)),
                value: Some(Value::Text(Arc::from("hunter2"))),
                ..NodeData::default()
            };
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::PasswordBox)
                    .name("Password")
                    .data(Arc::new(data)),
                vec![leaf_text(SemRole::StaticText, "hunter2")],
            )
        };
        let table = {
            let cell = |t: &str| {
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Cell).data(sem_data(
                        SemRole::Cell,
                        None,
                        SemFlags::empty(),
                        0,
                        Check::NotCheckable,
                    )),
                    vec![leaf_text(SemRole::StaticText, t)],
                )
            };
            SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Table).data(sem_data(
                    SemRole::Table,
                    None,
                    SemFlags::empty(),
                    0,
                    Check::NotCheckable,
                )),
                vec![SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Row).data(sem_data(
                        SemRole::Row,
                        None,
                        SemFlags::empty(),
                        0,
                        Check::NotCheckable,
                    )),
                    vec![cell("A"), cell("B")],
                )],
            )
        };
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Doc"),
            vec![
                heading("Welcome", 1),
                heading("Details", 2),
                link("Docs", true),
                link("Ёлка", false),
                link("Елка", false),
                landmark(SemRole::Navigation, "Site nav", NodeFlags::NONE),
                landmark(SemRole::Region, "Sidebar", NodeFlags::REGION),
                text_node(SemRole::TextBox, "Search"),
                secret,
                text_node(SemRole::Checkbox, "Exact"),
                text_node(SemRole::Button, "Go"),
                table,
            ],
        )
    }

    fn doc_from(spec: SubtreeSpec) -> (DocWriter, DocRead) {
        let (mut writer, read) = channel(9);
        assert!(
            writer
                .apply(DocOp::InsertSubtree {
                    parent: None,
                    before: None,
                    subtree: Arc::new(spec),
                })
                .is_ok()
        );
        writer.publish();
        (writer, read)
    }

    fn page(src: &mut ElementsSource, cat: usize, filter: FoldedFilter) -> Page {
        let out = ChooserOut::new(ChooserId(1), 1, None);
        match src.page(cat, 0..PAGE_ITEMS, filter, 0, &out) {
            PageResult::Ready(page) => page,
            PageResult::Pending => panic!("synchronous page expected"),
        }
    }

    fn kind_index(src: &ElementsSource, kind: ElementCat) -> usize {
        src.kinds()
            .iter()
            .position(|k| *k == kind)
            .unwrap_or_else(|| panic!("category {kind:?} missing"))
    }

    fn folded(query: &str) -> FoldedFilter {
        FoldedFilter::new(filter_fold(query))
    }

    #[test]
    fn categories_counts_labels_actions_and_secret_exclusion() {
        let (_writer, read) = doc_from(sample_spec());
        let mut src = ElementsSource::new(DocId(1), read);
        assert!(!src.is_empty());
        assert_eq!(
            src.kinds(),
            &[
                ElementCat::Headings,
                ElementCat::Links,
                ElementCat::Landmarks,
                ElementCat::FormFields,
                ElementCat::Buttons,
                ElementCat::Tables,
            ]
        );
        assert_eq!(src.total(ElementCat::Headings), 2);
        assert_eq!(src.total(ElementCat::Links), 3);
        assert_eq!(src.total(ElementCat::Landmarks), 2);
        assert_eq!(src.total(ElementCat::FormFields), 3, "buttons excluded");
        assert_eq!(src.total(ElementCat::Buttons), 1);
        assert_eq!(src.total(ElementCat::Tables), 1);

        assert_eq!(src.title().rendered(Lang::En).as_ref(), "elements list");
        assert_eq!(
            t_in(Lang::Ru, MsgId::ChooserTitleElements),
            "список элементов"
        );
        let titles: Vec<Arc<str>> = src
            .categories()
            .iter()
            .map(|c| c.title.rendered(Lang::En))
            .collect();
        let titles: Vec<&str> = titles.iter().map(AsRef::as_ref).collect();
        assert_eq!(
            titles,
            [
                "headings",
                "links",
                "landmarks",
                "form fields",
                "buttons",
                "tables"
            ]
        );

        // Headings: label, level, position and actions.
        let cat_headings = kind_index(&src, ElementCat::Headings);
        let headings = page(&mut src, cat_headings, FoldedFilter::default());
        assert_eq!(headings.total, Some(2));
        assert!(!headings.more);
        assert_eq!(headings.items.len(), 2);
        assert_eq!(headings.items[0].label.as_ref(), "Welcome");
        assert_eq!(headings.items[0].level, Some(1));
        assert_eq!(headings.items[1].label.as_ref(), "Details");
        assert_eq!(headings.items[1].level, Some(2));
        assert_eq!(
            src.actions(&headings.items[0]).as_slice(),
            &[ChooserAction::Move]
        );

        // Links: visited state, Activate secondary, label from fused semantics.
        let cat_links = kind_index(&src, ElementCat::Links);
        let links = page(&mut src, cat_links, FoldedFilter::default());
        let link_labels: Vec<&str> = links.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(link_labels, ["Docs", "Ёлка", "Елка"]);
        assert!(links.items[0].state.visited);
        assert!(!links.items[1].state.visited);
        assert_eq!(
            src.actions(&links.items[0]).as_slice(),
            &[ChooserAction::Move, ChooserAction::Activate]
        );

        // Landmarks: both ranked bits merged in document order.
        let cat_landmarks = kind_index(&src, ElementCat::Landmarks);
        let landmarks = page(&mut src, cat_landmarks, FoldedFilter::default());
        let names: Vec<&str> = landmarks.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(names, ["Site nav", "Sidebar"]);
        assert_eq!(
            landmarks.items[0].detail.as_deref(),
            Some("navigation landmark")
        );
        assert_eq!(landmarks.items[1].detail.as_deref(), Some("region"));
        assert_eq!(
            src.actions(&landmarks.items[0]).as_slice(),
            &[ChooserAction::Move]
        );

        // Form fields exclude the button; the password field carries label and role, never value.
        let cat_fields = kind_index(&src, ElementCat::FormFields);
        let fields = page(&mut src, cat_fields, FoldedFilter::default());
        let labels: Vec<&str> = fields.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(labels, ["Search", "Password", "Exact"]);
        assert_eq!(fields.items[0].detail.as_deref(), Some("edit"));
        let password = &fields.items[1];
        assert_eq!(password.label.as_ref(), "Password");
        assert_eq!(password.detail.as_deref(), Some("password field"));
        assert!(password.state.secret_stripped);
        let presentation = present_entry(
            password,
            (Some(2), Some(3)),
            ListReport::default(),
            &EntryText::default(),
            Lang::En,
            false,
        );
        let said = presentation.text();
        assert!(said.contains("Password"), "{said:?}");
        assert!(said.contains("password field"), "{said:?}");
        assert!(!said.contains("hunter2"), "{said:?}");
        assert!(presentation.ir.flags.contains(IrFlags::SECRET));
        assert!(
            presentation
                .ir
                .of_kind(gorca_present::FieldKind::NAME)
                .all(gorca_present::Field::is_secret)
        );
        assert!(
            !format!("{:?}", fields.items[1]).contains("hunter2"),
            "the item shape never carries the value"
        );
        assert_eq!(
            src.actions(password).as_slice(),
            &[ChooserAction::Move, ChooserAction::Activate]
        );

        // Buttons and tables.
        let cat_buttons = kind_index(&src, ElementCat::Buttons);
        let buttons = page(&mut src, cat_buttons, FoldedFilter::default());
        assert_eq!(buttons.items[0].label.as_ref(), "Go");
        assert_eq!(buttons.items[0].detail.as_deref(), Some("button"));
        let cat_tables = kind_index(&src, ElementCat::Tables);
        let tables = page(&mut src, cat_tables, FoldedFilter::default());
        assert_eq!(tables.items[0].label.as_ref(), "table");
        assert!(
            tables.items[0]
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("2 columns") && d.contains("1 row")),
            "{:?}",
            tables.items[0].detail
        );
        assert_eq!(
            src.actions(&tables.items[0]).as_slice(),
            &[ChooserAction::Move]
        );
    }

    #[test]
    fn filters_fold_case_and_yo_and_search_detail() {
        let (_writer, read) = doc_from(sample_spec());
        let mut src = ElementsSource::new(DocId(1), read);
        let links = kind_index(&src, ElementCat::Links);
        let filter = folded("елка");
        assert_eq!(
            src.count(links, &filter),
            None,
            "a filtered count is asynchronous until the result is ready"
        );
        let got = page(&mut src, links, filter.clone());
        assert_eq!(src.count(links, &filter), Some(2));
        let names: Vec<&str> = got.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(names, ["Ёлка", "Елка"]);

        let fields = kind_index(&src, ElementCat::FormFields);
        let filter = folded("edit");
        assert_eq!(src.count(fields, &filter), None);
        let got = page(&mut src, fields, filter.clone());
        assert_eq!(src.count(fields, &filter), Some(1));
        assert_eq!(got.items[0].label.as_ref(), "Search");

        let headings = kind_index(&src, ElementCat::Headings);
        let filter = folded("det");
        assert_eq!(src.count(headings, &filter), None);
        let got = page(&mut src, headings, filter.clone());
        assert_eq!(src.count(headings, &filter), Some(1));
        assert_eq!(got.items[0].label.as_ref(), "Details");
    }

    #[test]
    fn revision_change_refreshes_counts_and_cached_keys() {
        let (mut writer, read) = doc_from(sample_spec());
        let root = read.with(|d| d.root().expect("root"));
        let mut src = ElementsSource::new(DocId(1), read);
        let headings = kind_index(&src, ElementCat::Headings);
        let filter = folded("det");
        assert_eq!(src.count(headings, &filter), None);
        let before = page(&mut src, headings, filter.clone());
        assert_eq!(src.count(headings, &filter), Some(1));
        assert_eq!(before.items[0].label.as_ref(), "Details");

        let added = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading)
                .level(3)
                .name("Detour")
                .data(sem_data(
                    SemRole::Heading,
                    Some("Detour"),
                    SemFlags::empty(),
                    3,
                    Check::NotCheckable,
                )),
            vec![leaf_text(SemRole::StaticText, "Detour")],
        );
        assert!(
            writer
                .apply(DocOp::InsertSubtree {
                    parent: Some(root),
                    before: None,
                    subtree: Arc::new(added),
                })
                .is_ok()
        );
        writer.publish();
        assert_eq!(src.total(ElementCat::Headings), 3);
        assert_eq!(src.count(headings, &filter), None, "new revision is cold");
        let after = page(&mut src, headings, filter.clone());
        assert_eq!(src.count(headings, &filter), Some(2));
        let labels: Vec<&str> = after.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(labels, ["Details", "Detour"]);
        assert_eq!(after.items[1].level, Some(3));
        let unfiltered = page(&mut src, headings, FoldedFilter::default());
        assert_eq!(unfiltered.total, Some(3));
    }

    #[test]
    fn empty_document_has_no_categories_and_says_nothing_to_open() {
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Empty"),
            vec![SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Paragraph),
                vec![leaf_text(SemRole::StaticText, "Just text")],
            )],
        );
        let (_writer, read) = doc_from(spec);
        let src = ElementsSource::new(DocId(1), read);
        assert!(src.is_empty());
        assert!(src.kinds().is_empty());
        assert!(src.categories().is_empty());
    }

    #[test]
    fn an_invalid_item_keeps_the_chooser_open() {
        let (mut writer, read) = doc_from(sample_spec());
        let src = ElementsSource::new(DocId(1), read.clone());
        let (mut chooser, events) = Chooser::open(ChooserId(3), Box::new(src), None);
        assert!(matches!(
            events.first(),
            Some(ChooserEvent::Present { title: true, .. })
        ));
        let ItemKey::Doc { node, .. } = chooser.current_item().expect("item").key else {
            panic!("doc key expected");
        };
        assert!(writer.apply(DocOp::RemoveSubtree { id: node }).is_ok());
        writer.publish();
        assert_eq!(chooser.activate(false), Some(ChooserEvent::ItemUnavailable));
        assert_ne!(chooser.phase(), ChooserPhase::Closed);
        let item = chooser.current_item().expect("item").clone();
        assert_eq!(
            chooser.source().actions(&item).as_slice(),
            &[ChooserAction::Move]
        );
        assert!(!chooser.source().validate(&item));
    }

    #[test]
    fn ten_thousand_node_page_counts_pages_and_labels() {
        let spec =
            crate::doc_actor::legacy_sem_tests::fuse_spec(gorca_doc::web::synth::page(10_000, 5));
        let (_writer, read) = doc_from(spec);
        let d = read.snapshot();
        let total_read = d.live_len();
        let headings_n = d.count(Cat::HEADING).unwrap_or(0) as usize;
        let links_n = d.count(Cat::LINK).unwrap_or(0) as usize;
        let landmarks_n =
            (d.count(Cat::LANDMARK).unwrap_or(0) + d.count(Cat::REGION).unwrap_or(0)) as usize;
        let fields_n = d.count(Cat::FORM_FIELD).unwrap_or(0) as usize
            - d.count(Cat::BUTTON).unwrap_or(0) as usize;
        let buttons_n = d.count(Cat::BUTTON).unwrap_or(0) as usize;
        let tables_n = d.count(Cat::TABLE).unwrap_or(0) as usize;
        drop(d);
        assert!(total_read >= 10_000, "{total_read}");
        let mut src = ElementsSource::new(DocId(1), read);
        assert_eq!(src.total(ElementCat::Headings), headings_n);
        assert_eq!(src.total(ElementCat::Links), links_n);
        assert_eq!(src.total(ElementCat::Landmarks), landmarks_n);
        assert_eq!(src.total(ElementCat::FormFields), fields_n);
        assert_eq!(src.total(ElementCat::Buttons), buttons_n);
        assert_eq!(src.total(ElementCat::Tables), tables_n);
        assert!(headings_n > 64 && links_n > 64 && landmarks_n > 0 && fields_n > 0);
        assert!(buttons_n > 0 && tables_n > 0);

        let headings = kind_index(&src, ElementCat::Headings);
        let first = page(&mut src, headings, FoldedFilter::default());
        assert_eq!(first.items.len(), PAGE_ITEMS);
        assert_eq!(first.total, Some(headings_n));
        assert!(first.more);
        assert!(first.items.iter().all(|i| !i.label.is_empty()));
        assert!(first.items.iter().all(|i| {
            i.level.is_some_and(|l| (1..=4).contains(&l))
                && matches!(i.key, ItemKey::Doc { doc: DocId(1), .. })
        }));
        let out = ChooserOut::new(ChooserId(2), 5, None);
        let PageResult::Ready(second) =
            src.page(headings, 64..128, FoldedFilter::default(), 0, &out)
        else {
            panic!("second page expected")
        };
        assert_eq!(second.items.len(), PAGE_ITEMS);
        let first_keys: Vec<ItemKey> = first.items.iter().map(|i| i.key).collect();
        assert!(second.items.iter().all(|i| !first_keys.contains(&i.key)));
        let mut keys: Vec<ItemKey> = first
            .items
            .iter()
            .chain(second.items.iter())
            .map(|i| i.key)
            .collect();
        keys.sort_by_key(|k| format!("{k:?}"));
        keys.dedup();
        assert_eq!(keys.len(), PAGE_ITEMS * 2);

        // A small category filters synchronously and folds the query.
        let filter = folded("section");
        let matches = page(&mut src, headings, filter.clone());
        assert_eq!(matches.total, src.count(headings, &filter));
        assert!(matches.items.iter().all(|i| i.label.as_ref() == "section"));
    }

    #[test]
    fn ten_thousand_nodes_secret_field_and_invalid_item() {
        let mut spec = gorca_doc::web::synth::page(10_000, 5);
        let mut e = SemEntry::default();
        e.sem.role = SemRole::PasswordBox;
        e.sem.flags = SemFlags::SECRET | SemFlags::FOCUSABLE | SemFlags::EDITABLE;
        e.name = Some(Arc::from("Password"));
        let data = NodeData {
            sem: Some(Arc::new(e)),
            value: Some(Value::Text(Arc::from("hunter2"))),
            ..NodeData::default()
        };
        spec.children.push(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox)
                .name("Password")
                .data(Arc::new(data)),
            vec![leaf_text(SemRole::StaticText, "hunter2")],
        ));
        let spec = crate::doc_actor::legacy_sem_tests::fuse_spec(spec);
        let (mut writer, read) = doc_from(spec);
        assert!(read.with(gorca_doc::web::WebDoc::live_len) >= 10_000);
        let mut src = ElementsSource::new(DocId(1), read);
        let fields = kind_index(&src, ElementCat::FormFields);
        let filter = folded("password");
        let got = page(&mut src, fields, filter);
        assert_eq!(got.total, Some(1));
        let password = &got.items[0];
        assert_eq!(password.label.as_ref(), "Password");
        assert_eq!(password.detail.as_deref(), Some("password field"));
        assert!(password.state.secret_stripped);
        let presentation = present_entry(
            password,
            (Some(1), Some(1)),
            ListReport::default(),
            &EntryText::default(),
            Lang::En,
            false,
        );
        let said = presentation.text();
        assert!(!said.contains("hunter2"), "{said:?}");
        assert!(presentation.ir.flags.contains(IrFlags::SECRET));

        // A node removed while the chooser is open fails validation and keeps it open.
        let (mut chooser, events) = Chooser::open(ChooserId(5), Box::new(src), None);
        assert!(matches!(
            events.first(),
            Some(ChooserEvent::Present { title: true, .. })
        ));
        let ItemKey::Doc { node, .. } = chooser.current_item().expect("item").key else {
            panic!("doc key expected");
        };
        assert!(writer.apply(DocOp::RemoveSubtree { id: node }).is_ok());
        writer.publish();
        assert_eq!(chooser.activate(false), Some(ChooserEvent::ItemUnavailable));
        assert_ne!(chooser.phase(), ChooserPhase::Closed);
    }

    #[test]
    fn a_cold_filter_builds_keys_on_a_worker_and_replies() {
        let links: Vec<SubtreeSpec> = (0..2_100)
            .map(|i| {
                let label = if i == 2_099 {
                    format!("target {i}")
                } else {
                    format!("item {i:04}")
                };
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Link).name(&label).data(sem_data(
                        SemRole::Link,
                        Some(&label),
                        SemFlags::FOCUSABLE,
                        0,
                        Check::NotCheckable,
                    )),
                    vec![leaf_text(SemRole::StaticText, &label)],
                )
            })
            .collect();
        let spec =
            SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb).name("Links"), links);
        let (_writer, read) = doc_from(spec);
        let mut src = ElementsSource::new(DocId(1), read);
        let cat = kind_index(&src, ElementCat::Links);
        assert_eq!(src.total(ElementCat::Links), 2_100);
        let filter = folded("target");
        assert_eq!(src.count(cat, &filter), None, "cold count is asynchronous");

        let got = Arc::new((Mutex::new(None::<ChooserPageMsg>), Condvar::new()));
        let sink = Arc::clone(&got);
        let listener: Arc<dyn ChooserPageListener> = Arc::new(move |msg: ChooserPageMsg| {
            let mut slot = sink.0.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some(msg);
            sink.1.notify_one();
        });
        let out = ChooserOut::new(ChooserId(4), 7, Some(listener));
        let res = src.page(cat, 0..PAGE_ITEMS, filter.clone(), 5, &out);
        assert!(matches!(res, PageResult::Pending));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut slot = got.0.lock().unwrap_or_else(PoisonError::into_inner);
        while slot.is_none() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "background filter timed out");
            let (guard, _) = got
                .1
                .wait_timeout(slot, left)
                .unwrap_or_else(PoisonError::into_inner);
            slot = guard;
        }
        let msg = slot.take().expect("reply");
        assert_eq!((msg.id, msg.req, msg.generation), (ChooserId(4), 7, 5));
        let page = msg.result.expect("page");
        assert_eq!(page.total, Some(1));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].label.as_ref(), "target 2099");
        drop(slot);
        // The built key list is reused, and the ready result answers count/page without a scan.
        assert_eq!(src.count(cat, &filter), Some(1));
        let again = page_of(&mut src, cat, filter.clone());
        assert_eq!(again.items[0].label.as_ref(), "target 2099");

        // A different query with the keys cached must still go to the background worker: the
        // Reader must not scan the prepared key list synchronously.
        let filter2 = folded("item");
        assert_eq!(
            src.count(cat, &filter2),
            None,
            "a new query has no ready result yet"
        );
        let res2 = src.page(cat, 0..PAGE_ITEMS, filter2.clone(), 6, &out);
        assert!(
            matches!(res2, PageResult::Pending),
            "cached keys for a new query must be filtered off the Reader"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut slot = got.0.lock().unwrap_or_else(PoisonError::into_inner);
        while slot.is_none() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "second background filter timed out");
            let (guard, _) = got
                .1
                .wait_timeout(slot, left)
                .unwrap_or_else(PoisonError::into_inner);
            slot = guard;
        }
        let msg2 = slot.take().expect("second reply");
        assert_eq!(msg2.generation, 6);
        let page2 = msg2.result.expect("page");
        assert_eq!(page2.total, Some(2_099));
        assert_eq!(page2.items[0].label.as_ref(), "item 0000");
        assert_eq!(src.count(cat, &filter2), Some(2_099));
        assert_eq!(src.count(cat, &filter), Some(1));
    }

    fn page_of(src: &mut ElementsSource, cat: usize, filter: FoldedFilter) -> Page {
        let out = ChooserOut::new(ChooserId(4), 8, None);
        match src.page(cat, 0..PAGE_ITEMS, filter, 6, &out) {
            PageResult::Ready(page) => page,
            PageResult::Pending => panic!("cached keys must answer synchronously"),
        }
    }

    #[test]
    fn items_use_only_existing_list_field_kinds() {
        let (_writer, read) = doc_from(sample_spec());
        let mut src = ElementsSource::new(DocId(1), read);
        let cat = kind_index(&src, ElementCat::Headings);
        let item: ChooserItem = page(&mut src, cat, FoldedFilter::default()).items[0].clone();
        let p = present_entry(
            &item,
            (Some(1), Some(2)),
            ListReport::default(),
            &EntryText {
                title: Some(Arc::from("elements list")),
                status: Some(Arc::from("headings, 2 items")),
            },
            Lang::En,
            false,
        );
        assert!(p.uses_only_existing_kinds());
        let said = p.text();
        assert!(said.contains("elements list"), "{said:?}");
        assert!(said.contains("Welcome"), "{said:?}");
        assert!(said.contains("level 1"), "{said:?}");
        assert!(said.contains("1 of 2"), "{said:?}");
        assert!(said.contains("headings, 2 items"), "{said:?}");

        // Report flags gate the existing fields: no level, position or description when off.
        let quiet = ListReport {
            position: false,
            descriptions: false,
            heading_levels: false,
            links_visited: false,
            list_item_count: false,
        };
        let q = present_entry(
            &item,
            (Some(1), Some(2)),
            quiet,
            &EntryText::default(),
            Lang::En,
            false,
        );
        let said = q.text();
        assert!(said.contains("Welcome"), "{said:?}");
        assert!(!said.contains("level 1"), "{said:?}");
        assert!(!said.contains("1 of 2"), "{said:?}");
    }

    #[test]
    fn a_deeply_nested_secret_label_and_detail_never_contain_the_canary() {
        let mut e = SemEntry::default();
        e.sem.role = SemRole::PasswordBox;
        e.sem.flags = SemFlags::SECRET | SemFlags::FOCUSABLE;
        e.name = Some(Arc::from("Password"));
        let data = NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        };
        let heading = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading).level(1),
            vec![leaf_text(SemRole::StaticText, "label-canary")],
        );
        let field = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox)
                .name("Password")
                .data(Arc::new(data)),
            vec![heading],
        );
        let mut nested = field;
        for _ in 0..70 {
            nested = SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), vec![nested]);
        }
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Deep secret"),
            vec![nested],
        );
        let (_writer, read) = doc_from(spec);
        let snap = read.snapshot();
        let id = snap
            .preorder()
            .find(|id| snap.node(*id).is_some_and(|v| v.role == SemRole::Heading))
            .expect("heading under the secret field");
        assert!(crate::speakable::secret(&snap, id));
        let label = element_label(&snap, id);
        let detail = crate::browse::present::element_detail(&snap, id);
        assert!(!label.contains("canary"), "label {label:?}");
        assert!(
            detail.as_deref().is_none_or(|d| !d.contains("canary")),
            "detail {detail:?}"
        );
    }

    #[test]
    fn x5_sensitive_app_deep_labels_keep_exposed_names_but_never_the_canary() {
        for depth in [70usize, 512] {
            let mut nested = SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Heading).level(1).data(sem_data(
                    SemRole::Heading,
                    None,
                    SemFlags::SECRET | SemFlags::FOCUSABLE,
                    1,
                    Check::NotCheckable,
                )),
                vec![leaf_text(SemRole::StaticText, "x5-elements-canary")],
            );
            for _ in 0..depth {
                nested = SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Generic).data(sem_data(
                        SemRole::Generic,
                        None,
                        SemFlags::SECRET,
                        0,
                        Check::NotCheckable,
                    )),
                    vec![nested],
                );
            }
            let exposed = SubtreeSpec::with_children(
                NodeSpec::new(SemRole::Button)
                    .name("Vault Unlock")
                    .data(sem_data(
                        SemRole::Button,
                        Some("Vault Unlock"),
                        SemFlags::SECRET | SemFlags::FOCUSABLE,
                        0,
                        Check::NotCheckable,
                    )),
                vec![leaf_text(SemRole::StaticText, "x5-button-canary")],
            );
            let spec = SubtreeSpec::with_children(
                NodeSpec::new(SemRole::DocumentWeb)
                    .name("Vault")
                    .data(sem_data(
                        SemRole::DocumentWeb,
                        Some("Vault"),
                        SemFlags::SECRET,
                        0,
                        Check::NotCheckable,
                    )),
                vec![nested, exposed],
            );
            let (_writer, read) = doc_from(spec);
            let snap = read.snapshot();
            let heading = snap
                .preorder()
                .find(|id| snap.node(*id).is_some_and(|v| v.role == SemRole::Heading))
                .expect("heading under the X-5 subtree");
            let label = element_label(&snap, heading);
            let detail = crate::browse::present::element_detail(&snap, heading);
            assert!(!label.contains("canary"), "depth {depth}: label {label:?}");
            assert!(
                detail.as_deref().is_none_or(|d| !d.contains("canary")),
                "depth {depth}: detail {detail:?}"
            );
            assert_eq!(label.as_ref(), "heading", "depth {depth}");
            assert!(crate::speakable::secret(&snap, heading), "depth {depth}");

            // S-7: a name exposed by the mirror stays in the list, with the actual role and the
            // item marked secret; the filter cannot reach the hidden text.
            let mut src = ElementsSource::new(DocId(1), read.clone());
            let cat = kind_index(&src, ElementCat::Buttons);
            let all = page(&mut src, cat, FoldedFilter::default());
            assert_eq!(all.items.len(), 1, "depth {depth}");
            assert_eq!(all.items[0].label.as_ref(), "Vault Unlock");
            assert_eq!(all.items[0].detail.as_deref(), Some("button"));
            assert!(all.items[0].state.secret_stripped);
            let none = page(&mut src, cat, folded("canary"));
            assert!(
                none.items.is_empty(),
                "depth {depth}: canary reachable by filter"
            );
            let found = page(&mut src, cat, folded("vault"));
            assert_eq!(
                found.items.len(),
                1,
                "depth {depth}: exposed name searchable"
            );
        }
    }

    #[test]
    fn a_vanished_item_reports_unavailable_for_the_secondary_action_too() {
        let link = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Link)
                .name("Gone link")
                .data(sem_data(
                    SemRole::Link,
                    Some("Gone link"),
                    SemFlags::FOCUSABLE,
                    0,
                    Check::NotCheckable,
                )),
            vec![leaf_text(SemRole::StaticText, "Gone link")],
        );
        let spec = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Links"),
            vec![link],
        );
        let (mut writer, read) = doc_from(spec);
        let src = ElementsSource::new(DocId(1), read);
        let (mut chooser, _events) = Chooser::open(ChooserId(6), Box::new(src), None);
        let item = chooser.current_item().expect("link item").clone();
        assert_eq!(
            chooser.source().actions(&item).as_slice(),
            &[ChooserAction::Move, ChooserAction::Activate]
        );
        let ItemKey::Doc { node, .. } = item.key else {
            panic!("doc key expected");
        };
        assert!(writer.apply(DocOp::RemoveSubtree { id: node }).is_ok());
        writer.publish();
        assert_eq!(
            chooser.source().actions(&item).as_slice(),
            &[ChooserAction::Move]
        );
        assert_eq!(
            chooser.activate(true),
            Some(ChooserEvent::ItemUnavailable),
            "Shift+Enter on a vanished item must not be silent"
        );
        assert_ne!(chooser.phase(), ChooserPhase::Closed);
    }
}

/// W4: elements list open on a 10k-node page -> first item spoken. Run in release:
/// `cargo test --release -p gorca-core --lib chooser::sources::elements::w4_latency -- --ignored --nocapture`
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
mod w4_latency {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gorca_doc::web::{
        DocOp, DocWriter, NodeFlags, NodeSpec, SubtreeSpec, WebDoc, channel, synth,
    };
    use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey};
    use gorca_model::sem::SemRole;
    use gorca_model::{AppId, ConnectorId, DocId, Epoch, LocalId, NodeKey};
    use gorca_rt::{EpochCell, mpsc};

    use crate::browse::WebMode;
    use crate::commands::CoreCmd;
    use crate::directory::MirrorDirectory;
    use crate::doc_actor::{DocDirectory, DocHandle, DocNotice, WebJoin};
    use crate::mode::{Mode, ModeKeys};
    use crate::reader::{Reader, ReaderEffect, ReaderEffects, ReaderMsg};

    fn app() -> AppId {
        AppId {
            connector: ConnectorId(1),
            serial: 1,
        }
    }

    struct Bench {
        reader: Reader,
        writer: DocWriter,
        epoch: u64,
        now: Instant,
    }

    fn build(nodes: usize) -> Bench {
        let docs = Arc::new(DocDirectory::new());
        let join = Arc::new(WebJoin::new());
        let (mut writer, read) = channel(11);
        let spec = crate::doc_actor::legacy_sem_tests::fuse_spec(synth::page(nodes, 5));
        writer
            .apply(DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(spec),
            })
            .unwrap();
        writer.publish();
        let (ctl, _ctl_rx) = mpsc::channel(4);
        let (ev, _ev_rx) = mpsc::channel(4);
        let root = read.with(WebDoc::root).unwrap();
        docs.insert(DocHandle {
            doc: DocId(1),
            app: app(),
            root: NodeKey {
                app: app(),
                local: LocalId(1),
            },
            engine: gorca_model::WebEngine::None,
            read,
            ctl,
            events: ev,
            orphans: Arc::default(),
            repair_flag: Arc::default(),
            timeline: Arc::default(),
        });
        let epoch = Arc::new(EpochCell::new());
        let dir = Arc::new(MirrorDirectory::new());
        let mut reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
            .with_web(Arc::clone(&docs), Arc::clone(&join));
        let now = Instant::now();
        reader.handle(ReaderMsg::Doc(DocNotice::WebApp { app: app() }), now);
        join.set(
            NodeKey {
                app: app(),
                local: LocalId(1),
            },
            (DocId(1), root),
        );
        reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged {
                node: NodeKey {
                    app: app(),
                    local: LocalId(1),
                },
            }),
            now,
        );
        assert!(matches!(reader.web_mode(), WebMode::Browse { .. }));
        Bench {
            reader,
            writer,
            epoch: epoch.current().0,
            now,
        }
    }

    fn key_msg(class: KeyClass, at: Instant, epoch: u64) -> ReaderMsg {
        ReaderMsg::Key(KeyIntent {
            event: KeyEvent {
                keycode: 1,
                keysym: 1,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            class,
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at,
            epoch: Epoch(epoch),
        })
    }

    fn spoken_text(fx: &ReaderEffects) -> String {
        fx.iter()
            .filter_map(|e| {
                if let ReaderEffect::Speak(s) = e {
                    Some(
                        s.utterance
                            .segments
                            .iter()
                            .map(|g| &*g.text)
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }

    fn pct(v: &mut [Duration], p: f64) -> Duration {
        v.sort_unstable();
        let i = ((v.len() as f64 * p).ceil() as usize).clamp(1, v.len()) - 1;
        v[i]
    }

    #[test]
    #[ignore = "release-mode gate run: cargo test --release -p gorca-core --lib chooser::sources::elements::w4_latency -- --ignored --nocapture"]
    fn w4_elements_list_open_on_10k_nodes_to_first_item() {
        let mut b = build(10_000);
        assert!(b.writer.doc().len() >= 10_000, "{}", b.writer.doc().len());
        // One untimed open checks the utterance carries the title and the first item.
        b.now += Duration::from_millis(5);
        b.epoch += 1;
        let fx = b.reader.handle(
            key_msg(
                KeyClass::Command(CoreCmd::BrowseElementsList.id()),
                b.now,
                b.epoch,
            ),
            b.now,
        );
        let said = spoken_text(&fx);
        assert!(said.contains("elements list"), "{said}");
        assert!(said.contains("section"), "{said}");
        assert!(said.contains("headings,"), "{said}");
        b.now += Duration::from_millis(5);
        b.epoch += 1;
        let _ = b.reader.handle(
            key_msg(KeyClass::Reserved(ReservedKey::Cancel), b.now, b.epoch),
            b.now,
        );
        assert!(matches!(b.reader.mode(), Mode::Browse { .. }));

        let mut times = Vec::with_capacity(400);
        for _ in 0..400 {
            b.now += Duration::from_millis(1);
            b.epoch += 1;
            let t = Instant::now();
            let fx = b.reader.handle(
                key_msg(
                    KeyClass::Command(CoreCmd::BrowseElementsList.id()),
                    b.now,
                    b.epoch,
                ),
                b.now,
            );
            let d = t.elapsed();
            assert!(matches!(b.reader.mode(), Mode::Chooser { .. }));
            assert!(!spoken_text(&fx).is_empty(), "no speech on open");
            times.push(d);
            b.now += Duration::from_millis(1);
            b.epoch += 1;
            let _ = b.reader.handle(
                key_msg(KeyClass::Reserved(ReservedKey::Cancel), b.now, b.epoch),
                b.now,
            );
            assert!(matches!(b.reader.mode(), Mode::Browse { .. }));
        }
        let p50 = pct(&mut times, 0.5);
        let p99 = pct(&mut times, 0.99);
        eprintln!(
            "W4 10k nodes elements open -> first item: p50 {p50:?} p99 {p99:?} (ceiling 50 ms, target 15 ms)"
        );
        let target = Duration::from_millis(15);
        let ceiling = Duration::from_millis(50);
        assert!(
            p99 < ceiling,
            "W4 ceiling exceeded: p99 {p99:?} >= {ceiling:?}"
        );
        assert!(p99 < target, "W4 target missed: p99 {p99:?} >= {target:?}");
    }

    #[test]
    #[ignore = "release-mode gate run: cargo test --release -p gorca-core --lib chooser::sources::elements::w4_latency -- --ignored --nocapture"]
    fn w4_filtered_page_on_10k_nodes_stays_off_the_reader() {
        use std::sync::{Condvar, Mutex};

        use crate::chooser::filter_fold;
        use crate::chooser::source::ChooserSource;
        use crate::chooser::types::{
            ChooserOut, ChooserPageListener, ChooserPageMsg, FoldedFilter, PAGE_ITEMS, PageResult,
        };
        use crate::mode::ChooserId;

        let (mut writer, read) = channel(11);
        let headings: Vec<SubtreeSpec> = (0..10_000)
            .map(|i| {
                let label = format!("section {i:04}");
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Heading)
                        .level(1)
                        .flags(NodeFlags::BREAK_AFTER)
                        .name(&label)
                        .sig(i + 1),
                    vec![SubtreeSpec::leaf(
                        NodeSpec::new(SemRole::StaticText).text(&label),
                    )],
                )
            })
            .collect();
        let spec = crate::doc_actor::legacy_sem_tests::fuse_spec(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb).name("Doc"),
            headings,
        ));
        writer
            .apply(DocOp::InsertSubtree {
                parent: None,
                before: None,
                subtree: Arc::new(spec),
            })
            .unwrap();
        writer.publish();
        let mut src = super::ElementsSource::new(DocId(1), read);
        let cat = src
            .kinds()
            .iter()
            .position(|k| *k == super::ElementCat::Headings)
            .expect("headings category");
        let query = FoldedFilter::new(filter_fold("section"));
        let slot: Arc<(Mutex<Option<ChooserPageMsg>>, Condvar)> =
            Arc::new((Mutex::new(None), Condvar::new()));
        let sink = Arc::clone(&slot);
        let listener: Arc<dyn ChooserPageListener> = Arc::new(move |msg: ChooserPageMsg| {
            let mut g = sink
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *g = Some(msg);
            sink.1.notify_one();
        });
        let out = ChooserOut::new(ChooserId(70), 1, Some(listener));
        assert!(matches!(
            src.page(cat, 0..PAGE_ITEMS, query.clone(), 1, &out),
            PageResult::Pending
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut g = slot
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while g.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "cold filter timed out");
            let (next, _) = slot
                .1
                .wait_timeout(g, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g = next;
        }
        let first = g.take().expect("first reply");
        assert_eq!(first.generation, 1);
        let total = first.result.expect("page").total.expect("total");
        drop(g);
        assert!(total > 64, "{total}");

        // Ready results: count and page are O(1)/O(page), never a full key scan.
        let mut cached = Vec::with_capacity(200);
        for _ in 0..200 {
            let t = Instant::now();
            assert_eq!(src.count(cat, &query), Some(total));
            let page = match src.page(cat, 0..PAGE_ITEMS, query.clone(), 1, &out) {
                PageResult::Ready(page) => page,
                PageResult::Pending => panic!("cached result must be ready"),
            };
            assert_eq!(page.items.len(), PAGE_ITEMS);
            cached.push(t.elapsed());
        }
        // A new query with cached keys only dispatches to the worker and returns Pending.
        let mut fresh = Vec::with_capacity(200);
        for i in 0..200u32 {
            let filter = FoldedFilter::new(filter_fold(&format!("nomatch {i}")));
            let t = Instant::now();
            let res = src.page(cat, 0..PAGE_ITEMS, filter.clone(), 2 + i, &out);
            assert!(matches!(res, PageResult::Pending));
            let elapsed = t.elapsed();
            assert_eq!(src.count(cat, &filter), None);
            fresh.push(elapsed);
        }
        let c50 = pct(&mut cached, 0.5);
        let c99 = pct(&mut cached, 0.99);
        let f50 = pct(&mut fresh, 0.5);
        let f99 = pct(&mut fresh, 0.99);
        eprintln!(
            "W4 filtered 10k: cached count+page p50 {c50:?} p99 {c99:?}; new-query dispatch p50 {f50:?} p99 {f99:?}"
        );
        let target = Duration::from_millis(15);
        let ceiling = Duration::from_millis(50);
        assert!(c99 < ceiling && c99 < target, "cached page {c99:?}");
        let dispatch_target = Duration::from_millis(2);
        let dispatch_ceiling = Duration::from_millis(5);
        assert!(
            f99 < dispatch_ceiling && f99 < dispatch_target,
            "new-query dispatch {f99:?}"
        );
    }
}

#[cfg(test)]
mod hint_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::Arc;

    use gorca_doc::web::{DocOp, NodeData, NodeSpec, SubtreeSpec, channel};
    use gorca_model::DocId;
    use gorca_model::sem::{SemEntry, SemFlags, SemRole, TrustTier};

    use super::super::super::source::ChooserSource;
    use super::super::super::types::{ChooserOut, FoldedFilter, PAGE_ITEMS, PageResult};
    use super::*;
    use crate::hints::{HintEntry, HintGroup, HintValue, NavHint, PluginHints};
    use crate::mode::ChooserId;
    use gorca_model::SrcNodeId;

    #[test]
    fn element_detail_appends_attributed_hints_without_changing_label_or_order() {
        let mut e = SemEntry::default();
        e.sem.role = SemRole::Link;
        e.sem.flags = SemFlags::FOCUSABLE;
        e.name = Some(Arc::from("Details"));
        let src = SrcNodeId(7);
        let data = Arc::new(NodeData {
            src: Some(src),
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        });
        let root = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Link).name("Details").data(data),
                    vec![SubtreeSpec::leaf(
                        NodeSpec::new(SemRole::StaticText).text("Details"),
                    )],
                ),
                SubtreeSpec::with_children(
                    NodeSpec::new(SemRole::Link).name("Other"),
                    vec![SubtreeSpec::leaf(
                        NodeSpec::new(SemRole::StaticText).text("Other"),
                    )],
                ),
            ],
        );
        let (mut writer, read) = channel(9);
        assert!(
            writer
                .apply(DocOp::InsertSubtree {
                    parent: None,
                    before: None,
                    subtree: Arc::new(root),
                })
                .is_ok()
        );
        writer.publish();
        let hints = Arc::new(PluginHints::new());
        hints.set(
            src,
            HintEntry {
                group: HintGroup::DescriptionAnnotation,
                value: HintValue::Text(Arc::from("generated description")),
                source: Arc::from("p0"),
                tier: TrustTier::T3Untrusted,
                p_milli: 500,
                hedged: true,
            },
        );
        hints.set(
            src,
            HintEntry {
                group: HintGroup::NavLandmarkHint,
                value: HintValue::Nav(NavHint {
                    class_code: 8,
                    priority_milli: 400,
                    confidence_milli: 950,
                }),
                source: Arc::from("p1"),
                tier: TrustTier::T2FirstParty,
                p_milli: 850,
                hedged: false,
            },
        );
        let mut src_chooser =
            ElementsSource::with_virtual_buttons_and_hints(DocId(1), read, true, Some(hints));
        let cat = src_chooser
            .kinds()
            .iter()
            .position(|k| *k == ElementCat::Links)
            .expect("links category");
        let out = ChooserOut::new(ChooserId(1), 1, None);
        let PageResult::Ready(page) =
            src_chooser.page(cat, 0..PAGE_ITEMS, FoldedFilter::default(), 0, &out)
        else {
            panic!("synchronous page");
        };
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].label.as_ref(), "Details");
        assert_eq!(page.items[1].label.as_ref(), "Other");
        let detail = page.items[0].detail.as_deref().expect("hint detail");
        assert!(
            detail.contains("unverified annotation from p0: generated description"),
            "{detail:?}"
        );
        assert!(detail.contains("plugin hint from p1"), "{detail:?}");
        assert!(page.items[1].detail.is_none(), "no hint on the other link");
    }

    #[test]
    fn secret_nodes_never_expose_hint_or_annotation_details() {
        let mut e = SemEntry::default();
        e.sem.role = SemRole::PasswordBox;
        e.sem.flags = SemFlags::SECRET | SemFlags::FOCUSABLE;
        e.name = Some(Arc::from("Password"));
        let src = SrcNodeId(9);
        let data = Arc::new(NodeData {
            src: Some(src),
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        });
        let root = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![SubtreeSpec::with_children(
                NodeSpec::new(SemRole::PasswordBox)
                    .name("Password")
                    .data(data),
                vec![SubtreeSpec::leaf(
                    NodeSpec::new(SemRole::StaticText).text("secret-text"),
                )],
            )],
        );
        let (mut writer, read) = channel(11);
        assert!(
            writer
                .apply(DocOp::InsertSubtree {
                    parent: None,
                    before: None,
                    subtree: Arc::new(root),
                })
                .is_ok()
        );
        writer.publish();
        let hints = Arc::new(PluginHints::new());
        hints.set(
            src,
            HintEntry {
                group: HintGroup::DescriptionAnnotation,
                value: HintValue::Text(Arc::from("annotation-canary")),
                source: Arc::from("p0"),
                tier: TrustTier::T3Untrusted,
                p_milli: 500,
                hedged: true,
            },
        );
        let mut src_chooser =
            ElementsSource::with_virtual_buttons_and_hints(DocId(1), read, true, Some(hints));
        let cat = src_chooser
            .kinds()
            .iter()
            .position(|k| *k == ElementCat::FormFields)
            .expect("form fields category");
        let out = ChooserOut::new(ChooserId(1), 1, None);
        let PageResult::Ready(page) =
            src_chooser.page(cat, 0..PAGE_ITEMS, FoldedFilter::default(), 0, &out)
        else {
            panic!("synchronous page");
        };
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.label.as_ref(), "Password");
        assert_eq!(item.detail.as_deref(), Some("password field"));
        assert!(item.state.secret_stripped);
        assert!(
            !item
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("annotation-canary") || d.contains("p0"))
        );
    }
}
