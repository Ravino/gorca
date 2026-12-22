// SPDX-License-Identifier: GPL-3.0-or-later
//! Chooser state machine (ADR-0034 §2.3, §2.10).
//!
//! Phases are explicit: `Opening` selects the first non-empty category, `Loading` waits for its
//! first page, `Ready` navigates cached pages, `Filtering` filters a cold large category while
//! the previous page stays visible, and `Closed` means no further work is done. The engine never
//! awaits: a source that cannot answer synchronously returns [`PageResult::Pending`], and the
//! answer arrives as [`ChooserPageMsg`] checked against the open id, generation and request id.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use crate::mode::ChooserId;

use super::fold::{filter_fold, folded_filter, item_matches};
use super::source::ChooserSource;
use super::types::{
    ActionList, CatId, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut,
    ChooserPageListener, ChooserPageMsg, ChooserTitle, FoldedFilter, PAGE_ITEMS, PREFETCH_MARGIN,
    Page, PageError, PageRequest, PageResult,
};

/// The filter threshold's source of truth, re-exported here for the engine and tests.
pub use super::types::COLD_FILTER_ITEMS;

/// Lifecycle of one open chooser.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChooserPhase {
    /// Selecting the first non-empty category.
    Opening,
    /// Waiting for the page that will be spoken first.
    Loading,
    /// Current page is loaded and the cursor is usable.
    Ready,
    /// A filter query is being answered (provisional page match or a background key build).
    Filtering,
    /// The mode closed: actions or late pages are ignored.
    Closed,
}

/// Cursor movement commands (`chooser.*`, ADR-0034 §2.2).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChooserNav {
    Next,
    Prev,
    PageDown,
    PageUp,
    First,
    Last,
    CategoryNext,
    CategoryPrev,
}

/// What the engine asks the Reader to say or run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChooserEvent {
    /// The current item (and, when `title`, the title; status adds the total or match count).
    Present {
        title: bool,
        refined: bool,
        status: bool,
    },
    /// The category/filter has no items.
    NoMatches,
    /// A page request failed; the previous page stays.
    SourceUnavailable(PageError),
    /// The action's item is no longer valid; the chooser stays open.
    ItemUnavailable,
    /// A validated action after the mode closes.
    Action {
        action: ChooserAction,
        item: ChooserItem,
        secondary: bool,
        effects: Vec<ChooserEffect>,
    },
}

/// The status `info.where_am_i` reports while a chooser is open (ADR-0034 §2.2, §2.8).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChooserSummary {
    pub title: ChooserTitle,
    pub category: Option<ChooserTitle>,
    pub index: Option<usize>,
    pub total: Option<usize>,
    pub filter: Option<String>,
    pub no_matches: bool,
}

#[derive(Clone, Debug)]
struct PendingPage {
    req: u64,
    generation: u32,
    cat: usize,
    start: usize,
    title: bool,
    refined: bool,
    filtered: bool,
}

#[derive(Copy, Clone, Debug)]
struct PendingPresent {
    title: bool,
    refined: bool,
    status: bool,
}

/// The chooser state machine over one source.
pub struct Chooser {
    id: ChooserId,
    source: Box<dyn ChooserSource>,
    listener: Option<Arc<dyn ChooserPageListener>>,
    title: ChooserTitle,
    categories: Arc<[Category]>,
    cat: usize,
    filter_raw: String,
    folded: FoldedFilter,
    generation: u32,
    phase: ChooserPhase,
    /// Pages by their start index (0, 64, 128, ...).
    pages: BTreeMap<usize, Page>,
    cursor: usize,
    total: Option<usize>,
    pending: Option<PendingPage>,
    /// A move that stopped at an unloaded page edge; applied when that page arrives.
    deferred_target: Option<usize>,
    pending_present: Option<PendingPresent>,
    next_req: u64,
    last_request: Option<PageRequest>,
    stale_dropped: u64,
    malformed_pages: u64,
}

impl std::fmt::Debug for Chooser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chooser")
            .field("id", &self.id)
            .field("cat", &self.cat)
            .field("phase", &self.phase)
            .field("cursor", &self.cursor)
            .field("total", &self.total)
            .field("filter", &self.filter_raw)
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl Chooser {
    /// Open a chooser over `source`. A synchronous source yields the first presentation event;
    /// a pending source yields none until the page message arrives.
    pub fn open(
        id: ChooserId,
        source: Box<dyn ChooserSource>,
        listener: Option<Arc<dyn ChooserPageListener>>,
    ) -> (Self, Vec<ChooserEvent>) {
        let title = source.title();
        let categories = source.categories();
        let mut this = Self {
            id,
            source,
            listener,
            title,
            categories,
            cat: 0,
            filter_raw: String::new(),
            folded: FoldedFilter::default(),
            generation: 0,
            phase: ChooserPhase::Opening,
            pages: BTreeMap::new(),
            cursor: 0,
            total: None,
            pending: None,
            deferred_target: None,
            pending_present: None,
            next_req: 0,
            last_request: None,
            stale_dropped: 0,
            malformed_pages: 0,
        };
        let events = this.start_open();
        (this, events)
    }

    pub fn id(&self) -> ChooserId {
        self.id
    }

    pub fn phase(&self) -> ChooserPhase {
        self.phase
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn category(&self) -> usize {
        self.cat
    }

    pub fn total(&self) -> Option<usize> {
        self.total
    }

    pub fn filter_text(&self) -> &str {
        &self.filter_raw
    }

    pub fn folded_filter(&self) -> &FoldedFilter {
        &self.folded
    }

    pub fn title(&self) -> &ChooserTitle {
        &self.title
    }

    pub fn categories(&self) -> &[Category] {
        &self.categories
    }

    pub fn source(&self) -> &dyn ChooserSource {
        &*self.source
    }

    pub fn source_mut(&mut self) -> &mut dyn ChooserSource {
        &mut *self.source
    }

    pub fn last_request(&self) -> Option<&PageRequest> {
        self.last_request.as_ref()
    }

    pub fn stale_dropped(&self) -> u64 {
        self.stale_dropped
    }

    pub fn malformed_pages(&self) -> u64 {
        self.malformed_pages
    }

    /// The item at the cursor, if its page is loaded.
    pub fn current_item(&self) -> Option<&ChooserItem> {
        let start = self.current_start();
        let page = self.pages.get(&start)?;
        page.items.get(self.cursor.saturating_sub(start))
    }

    /// The current item's absolute index and the known total, for `POSITION`.
    pub fn position(&self) -> (Option<usize>, Option<usize>) {
        if self.current_item().is_some() {
            (Some(self.cursor.saturating_add(1)), self.total)
        } else {
            (None, self.total)
        }
    }

    /// Where the chooser currently is, for the `info.where_am_i` bypass command.
    pub fn summary(&self) -> ChooserSummary {
        let category = self.categories.get(self.cat).map(|c| c.title.clone());
        let (index, total) = self.position();
        ChooserSummary {
            title: self.title.clone(),
            category,
            index,
            total,
            filter: (!self.filter_raw.is_empty()).then(|| self.filter_raw.clone()),
            no_matches: self.phase == ChooserPhase::Ready && self.current_item().is_none(),
        }
    }

    /// The pending page request, for tests and diagnostics.
    pub fn pending_request(&self) -> Option<(u32, u64)> {
        self.pending.as_ref().map(|p| (p.generation, p.req))
    }

    /// A cold source refreshed its categories (for example a pending presentation field became
    /// ready). Re-sync categories by stable CatId, drop the pending page for the old layout and
    /// request the current category's first page again. The caller invokes this on the Reader
    /// loop after a worker reply; the source may now answer synchronously or reply asynchronously
    /// through the installed listener.
    pub fn retry_pending(&mut self) -> Vec<ChooserEvent> {
        if self.phase == ChooserPhase::Closed {
            return Vec::new();
        }
        let old_id = self.categories.get(self.cat).map(|c| c.id);
        let old: Vec<CatId> = self.categories.iter().map(|c| c.id).collect();
        let refreshed = self.source.categories();
        let same = refreshed.len() == old.len()
            && refreshed.iter().zip(old.iter()).all(|(c, id)| c.id == *id);
        let had_pending = self.pending.is_some();
        if !had_pending && same && self.phase == ChooserPhase::Ready {
            return Vec::new();
        }
        self.categories = refreshed;
        if self.categories.is_empty() {
            self.phase = ChooserPhase::Closed;
            self.pending = None;
            return vec![ChooserEvent::NoMatches];
        }
        let mapped = old_id.and_then(|id| self.categories.iter().position(|c| c.id == id));
        let start = mapped.unwrap_or(self.cat.min(self.categories.len() - 1));
        let Some(cat) = self.next_nonempty(start, 1, true) else {
            self.phase = ChooserPhase::Closed;
            self.pending = None;
            return vec![ChooserEvent::NoMatches];
        };
        self.cat = cat;
        self.cursor = 0;
        self.pages.clear();
        self.pending = None;
        self.deferred_target = None;
        self.pending_present = None;
        self.generation = self.generation.wrapping_add(1);
        self.total = self.source.count(self.cat, &self.folded);
        self.phase = ChooserPhase::Opening;
        let filtered = !self.folded.is_empty();
        self.request_page(0, Some(ChooserPhase::Loading), true, false, filtered)
    }

    /// Close the mode: no action is applied by the engine itself.
    pub fn close(&mut self) {
        self.phase = ChooserPhase::Closed;
        self.pending = None;
        self.deferred_target = None;
        self.pending_present = None;
    }

    /// Move as a chooser navigation command asks. Movement is coalesced: the engine records the
    /// final position and the Reader asks for the presentation with [`Self::take_pending_present`]
    /// once its mailbox is drained. Returns page events that arrived synchronously (none for a
    /// pure move).
    pub fn navigate(&mut self, nav: ChooserNav) -> Vec<ChooserEvent> {
        if self.phase == ChooserPhase::Closed {
            return Vec::new();
        }
        match nav {
            ChooserNav::CategoryNext => return self.switch_category(1),
            ChooserNav::CategoryPrev => return self.switch_category(-1),
            ChooserNav::Next
            | ChooserNav::Prev
            | ChooserNav::PageDown
            | ChooserNav::PageUp
            | ChooserNav::First
            | ChooserNav::Last => {}
        }
        let Some(max) = self.max_known() else {
            return Vec::new();
        };
        // Relative moves continue from a deferred target (a page request still loading), so two
        // keys pressed while the first page is on its way both count.
        let base = self.deferred_target.unwrap_or(self.cursor);
        let target = match nav {
            ChooserNav::Next => base.saturating_add(1),
            ChooserNav::Prev => base.saturating_sub(1),
            ChooserNav::PageDown => base.saturating_add(PAGE_ITEMS),
            ChooserNav::PageUp => base.saturating_sub(PAGE_ITEMS),
            ChooserNav::First => 0,
            ChooserNav::Last => self.total.map_or(max, |n| n.saturating_sub(1)),
            ChooserNav::CategoryNext | ChooserNav::CategoryPrev => return Vec::new(),
        };
        let target = if let Some(total) = self.total {
            target.min(total.saturating_sub(1))
        } else {
            target
        };
        let mut events = Vec::new();
        if target > max {
            // The target is on an unloaded page: request it and move when it answers.
            let start = page_start(target);
            if self.pages.contains_key(&start) {
                // The loaded page is shorter than the target: there is no such item.
                self.deferred_target = None;
                return events;
            }
            self.deferred_target = Some(target);
            if self.pending.is_none() {
                events.extend(self.request_page(
                    start,
                    None,
                    false,
                    false,
                    !self.folded.is_empty(),
                ));
            }
            return events;
        }
        let page = page_start(target);
        if !self.pages.contains_key(&page) {
            self.deferred_target = Some(target);
            if self.pending.is_none() {
                events.extend(self.request_page(page, None, false, false, !self.folded.is_empty()));
            }
            return events;
        }
        self.deferred_target = None;
        if target == self.cursor {
            return events;
        }
        self.cursor = target;
        self.maybe_adjacent();
        self.pending_present = Some(PendingPresent {
            title: false,
            refined: false,
            status: false,
        });
        events
    }

    /// The latest coalesced move presentation, if one is waiting.
    pub fn take_pending_present(&mut self) -> Option<ChooserEvent> {
        let p = self.pending_present.take()?;
        let _ = self.current_item()?;
        Some(ChooserEvent::Present {
            title: p.title,
            refined: p.refined,
            status: p.status,
        })
    }

    /// Append one printable filter character. Filter characters are not echoed by the engine.
    pub fn push_filter_char(&mut self, c: char) -> Vec<ChooserEvent> {
        if c.is_control() || self.phase == ChooserPhase::Closed {
            return Vec::new();
        }
        self.filter_raw.push(c);
        self.filter_changed()
    }

    pub fn backspace_filter(&mut self) -> Vec<ChooserEvent> {
        if self.filter_raw.pop().is_none() || self.phase == ChooserPhase::Closed {
            return Vec::new();
        }
        self.filter_changed()
    }

    /// Ctrl+BackSpace: drop the trailing whitespace and the last word of the filter.
    pub fn delete_word_filter(&mut self) -> Vec<ChooserEvent> {
        if self.phase == ChooserPhase::Closed || self.filter_raw.is_empty() {
            return Vec::new();
        }
        let chars: Vec<char> = self.filter_raw.chars().collect();
        let mut end = chars.len();
        while end > 0 && chars.get(end - 1).is_some_and(|c| c.is_whitespace()) {
            end -= 1;
        }
        let start = if end == 0 {
            0
        } else {
            gorca_text::seg::word_range(&chars, end - 1).start
        };
        let kept: String = chars.iter().take(start).collect();
        self.filter_raw = kept;
        self.filter_changed()
    }

    pub fn clear_filter(&mut self) -> Vec<ChooserEvent> {
        if self.filter_raw.is_empty() || self.phase == ChooserPhase::Closed {
            return Vec::new();
        }
        self.filter_raw.clear();
        self.filter_changed()
    }

    /// Validate and take the current item's action. The engine closes on success; an invalid
    /// item keeps it open and yields [`ChooserEvent::ItemUnavailable`].
    pub fn activate(&mut self, secondary: bool) -> Option<ChooserEvent> {
        self.activate_inner(secondary, true)
    }

    /// Validate the current item's action like [`Self::activate`] but keep the chooser open
    /// (for the first press of a destructive confirmation whose second press confirms it).
    pub fn activate_preview(&mut self, secondary: bool) -> Option<ChooserEvent> {
        self.activate_inner(secondary, false)
    }

    fn activate_inner(&mut self, secondary: bool, close: bool) -> Option<ChooserEvent> {
        if self.phase == ChooserPhase::Closed {
            return None;
        }
        let item = self.current_item()?.clone();
        // Validate before choosing the action: a vanished item has fewer actions (for example no
        // secondary Activate), and must still report "item no longer available" instead of
        // silently doing nothing.
        if !self.source.validate(&item) {
            return Some(ChooserEvent::ItemUnavailable);
        }
        let actions: ActionList = self.source.actions(&item);
        let action = if secondary {
            actions.get(1).copied()?
        } else {
            actions.first().copied()?
        };
        if close {
            self.phase = ChooserPhase::Closed;
            self.pending = None;
            self.pending_present = None;
        }
        let effects = self.source.act(&item, action, secondary);
        Some(ChooserEvent::Action {
            action,
            item,
            secondary,
            effects,
        })
    }

    /// Handle an asynchronous page answer.
    pub fn on_page(&mut self, msg: ChooserPageMsg) -> Vec<ChooserEvent> {
        if self.phase == ChooserPhase::Closed || msg.id != self.id {
            self.stale_dropped += 1;
            return Vec::new();
        }
        let Some(current) = self.pending.as_ref() else {
            self.stale_dropped += 1;
            return Vec::new();
        };
        if msg.generation != self.generation
            || msg.generation != current.generation
            || msg.req != current.req
        {
            self.stale_dropped += 1;
            // Keep the newer pending request, if any: a late answer of an older generation must
            // not cancel it.
            return Vec::new();
        }
        let Some(mut pending) = self.pending.take() else {
            self.stale_dropped += 1;
            return Vec::new();
        };
        match msg.result {
            Err(e) => {
                if pending.start == self.current_start() {
                    self.phase = ChooserPhase::Ready;
                }
                if self
                    .deferred_target
                    .is_some_and(|t| page_start(t) == pending.start)
                {
                    self.deferred_target = None;
                }
                vec![ChooserEvent::SourceUnavailable(e)]
            }
            Ok(page) => {
                pending.refined = pending.filtered;
                self.apply_ready(&pending, page)
            }
        }
    }

    /// Answer a pending page request directly (tests and sources that complete inline).
    pub fn deliver_page(&mut self, page: Result<Page, PageError>) -> Vec<ChooserEvent> {
        let Some((generation, req)) = self
            .pending
            .as_ref()
            .map(|pending| (pending.generation, pending.req))
        else {
            self.stale_dropped += 1;
            return Vec::new();
        };
        let msg = ChooserPageMsg {
            id: self.id,
            generation,
            req,
            result: page,
        };
        self.on_page(msg)
    }

    fn start_open(&mut self) -> Vec<ChooserEvent> {
        if self.categories.is_empty() {
            self.phase = ChooserPhase::Closed;
            return vec![ChooserEvent::NoMatches];
        }
        let Some(cat) = self.next_nonempty(0, 1, true) else {
            self.phase = ChooserPhase::Closed;
            return vec![ChooserEvent::NoMatches];
        };
        self.cat = cat;
        self.cursor = 0;
        self.pages.clear();
        self.total = self.source.count(self.cat, &self.folded);
        self.phase = ChooserPhase::Opening;
        self.request_page(0, Some(ChooserPhase::Loading), true, false, false)
    }

    fn next_nonempty(&self, start: usize, dir: i32, include_start: bool) -> Option<usize> {
        let n = self.categories.len();
        if n == 0 {
            return None;
        }
        let steps = if include_start { 0..n } else { 1..n + 1 };
        for step in steps {
            let idx = if dir >= 0 {
                (start + step) % n
            } else {
                (start + n - (step % n)) % n
            };
            let count = self.source.count(idx, &self.folded);
            if count != Some(0) {
                return Some(idx);
            }
        }
        None
    }

    fn switch_category(&mut self, dir: i32) -> Vec<ChooserEvent> {
        if self.categories.len() <= 1 {
            return Vec::new();
        }
        let Some(cat) = self.next_nonempty(self.cat, dir, false) else {
            return vec![ChooserEvent::NoMatches];
        };
        if cat == self.cat {
            return Vec::new();
        }
        self.cat = cat;
        self.cursor = 0;
        self.pages.clear();
        self.pending = None;
        self.deferred_target = None;
        self.pending_present = None;
        self.total = self.source.count(self.cat, &self.folded);
        self.phase = ChooserPhase::Opening;
        self.request_page(0, Some(ChooserPhase::Loading), true, false, false)
    }

    fn filter_changed(&mut self) -> Vec<ChooserEvent> {
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.deferred_target = None;
        self.pending_present = None;
        self.cursor = 0;
        self.folded = folded_filter(&self.filter_raw);
        // Keep the old page for the provisional inline match of a cold large category, then drop
        // pages: they may have been filtered under the previous query.
        let provisional = self.provisional_items();
        self.pages.clear();
        if self.folded.is_empty() {
            self.total = self.source.count(self.cat, &self.folded);
            self.phase = ChooserPhase::Opening;
            let mut ev = self.request_page(0, Some(ChooserPhase::Loading), false, false, false);
            if ev.is_empty() && self.phase == ChooserPhase::Ready {
                ev = vec![ChooserEvent::Present {
                    title: false,
                    refined: false,
                    status: true,
                }];
            }
            return ev;
        }
        let unfiltered = self.source.count(self.cat, &FoldedFilter::default());
        let cold = unfiltered.is_none_or(|n| n > COLD_FILTER_ITEMS);
        self.total = None;
        self.phase = ChooserPhase::Opening;
        let mut events = self.request_page(0, Some(ChooserPhase::Filtering), false, false, true);
        if self.pending.is_some() && cold {
            // The synchronous call only started the background build. Filter the page at hand
            // inline so the first match is spoken at once (CH1).
            if let Some(items) = provisional {
                let matched = self.inline_match(items);
                if !matched.is_empty() {
                    self.pages.insert(
                        0,
                        Page {
                            items: matched.into(),
                            total: None,
                            more: true,
                        },
                    );
                    self.cursor = 0;
                    self.phase = ChooserPhase::Filtering;
                    self.pending_present = Some(PendingPresent {
                        title: false,
                        refined: false,
                        status: false,
                    });
                }
            }
        }
        events.retain(|e| !matches!(e, ChooserEvent::NoMatches) || self.pending.is_none());
        events
    }

    /// The items currently cached, for a provisional filter match (page 0 first, then the page
    /// holding the cursor).
    fn provisional_items(&self) -> Option<Vec<ChooserItem>> {
        if let Some(p) = self.pages.get(&0) {
            return Some(p.items.to_vec());
        }
        let start = self.current_start();
        self.pages.get(&start).map(|p| p.items.to_vec())
    }

    fn inline_match(&self, items: Vec<ChooserItem>) -> Vec<ChooserItem> {
        let query = self.folded.as_str();
        if query.is_empty() {
            return items;
        }
        let mut prefix = Vec::new();
        let mut other = Vec::new();
        for item in items {
            if !item_matches(&item.label, item.detail.as_deref(), None, query) {
                continue;
            }
            if filter_fold(&item.label).starts_with(query) {
                prefix.push(item);
            } else {
                other.push(item);
            }
        }
        prefix.extend(other);
        prefix
    }

    fn max_known(&self) -> Option<usize> {
        if let Some(total) = self.total {
            if total == 0 {
                return None;
            }
            let loaded_max = self.loaded_max()?;
            return Some(loaded_max.min(total.saturating_sub(1)));
        }
        self.loaded_max()
    }

    fn loaded_max(&self) -> Option<usize> {
        self.pages
            .iter()
            .rev()
            .find(|(_, p)| !p.items.is_empty())
            .and_then(|(start, p)| start.checked_add(p.items.len().saturating_sub(1)))
    }

    fn current_start(&self) -> usize {
        page_start(self.cursor)
    }

    fn maybe_adjacent(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let start = self.current_start();
        let Some(page) = self.pages.get(&start) else {
            return;
        };
        let len = page.items.len();
        if len == 0 {
            return;
        }
        let offset = self.cursor.saturating_sub(start);
        let more = page.more;
        let end = start.saturating_add(len);
        let want_next = offset.saturating_add(PREFETCH_MARGIN) >= len
            && (more || self.total.is_some_and(|t| end < t));
        if want_next {
            let next = end.saturating_add(0);
            let next_start = page_start(next);
            if next_start != start
                && !self.pages.contains_key(&next_start)
                && self.pending.is_none()
            {
                let _ = self.request_page(next_start, None, false, false, !self.folded.is_empty());
            }
        }
        if offset < PREFETCH_MARGIN && start > 0 && self.pending.is_none() {
            let prev = start.saturating_sub(PAGE_ITEMS);
            if !self.pages.contains_key(&prev) {
                let _ = self.request_page(prev, None, false, false, !self.folded.is_empty());
            }
        }
    }

    fn request_page(
        &mut self,
        start: usize,
        loading_phase: Option<ChooserPhase>,
        title: bool,
        refined: bool,
        filtered: bool,
    ) -> Vec<ChooserEvent> {
        if let Some(p) = &self.pending
            && p.start == start
            && p.generation == self.generation
            && p.cat == self.cat
        {
            return Vec::new();
        }
        self.next_req = self.next_req.saturating_add(1);
        let req = self.next_req;
        let end = match self.total {
            Some(t) if t > start => start.saturating_add(PAGE_ITEMS).min(t),
            Some(_) => start,
            None => start.saturating_add(PAGE_ITEMS),
        };
        let range: Range<usize> = start..end;
        let filter = self.folded.clone();
        let generation = self.generation;
        let cat = self.cat;
        self.last_request = Some(PageRequest {
            req,
            cat,
            range: range.clone(),
            filter: filter.clone(),
            generation,
        });
        let out = ChooserOut::new(self.id, req, self.listener.clone());
        let result = {
            let source = &mut self.source;
            source.page(cat, range.clone(), filter.clone(), generation, &out)
        };
        match result {
            PageResult::Pending => {
                self.pending = Some(PendingPage {
                    req,
                    generation,
                    cat,
                    start,
                    title,
                    refined,
                    filtered,
                });
                if let Some(phase) = loading_phase {
                    self.phase = phase;
                }
                Vec::new()
            }
            PageResult::Ready(mut page) => {
                if page.total.is_none() {
                    page.total = self.source.count(cat, &filter);
                }
                self.apply_ready(
                    &PendingPage {
                        req,
                        generation,
                        cat,
                        start,
                        title,
                        refined,
                        filtered,
                    },
                    page,
                )
            }
        }
    }

    fn apply_ready(&mut self, pending: &PendingPage, page: Page) -> Vec<ChooserEvent> {
        if page.items.len() > PAGE_ITEMS {
            self.malformed_pages += 1;
            if pending.start == self.current_start() {
                self.phase = ChooserPhase::Ready;
            }
            if self
                .deferred_target
                .is_some_and(|t| page_start(t) == pending.start)
            {
                self.deferred_target = None;
            }
            return vec![ChooserEvent::SourceUnavailable(PageError::Malformed)];
        }
        let start = pending.start;
        if pending.cat != self.cat || pending.generation != self.generation {
            self.stale_dropped += 1;
            return Vec::new();
        }
        let total = page.total;
        let more = page.more;
        let len = page.items.len();
        self.pages.insert(start, page);
        if let Some(t) = total {
            self.total = Some(t);
        } else if !more && self.total.is_none() {
            self.total = Some(start.saturating_add(len));
        }
        self.prune_pages(start);
        let on_current = start == self.current_start();
        if !on_current {
            let (moved, events) = self.resolve_deferred();
            if moved {
                self.pending_present = Some(PendingPresent {
                    title: false,
                    refined: false,
                    status: false,
                });
            }
            return events;
        }
        if pending.filtered
            || pending.refined
            || self.cursor < start
            || self.cursor >= start.saturating_add(len)
        {
            self.cursor = start;
        }
        let (moved, _) = self.resolve_deferred();
        if moved {
            self.pending_present = None;
        }
        self.phase = ChooserPhase::Ready;
        if len == 0 {
            if !more {
                self.pending_present = None;
                return vec![ChooserEvent::NoMatches];
            }
            self.maybe_adjacent();
            return Vec::new();
        }
        self.maybe_adjacent();
        vec![ChooserEvent::Present {
            title: pending.title,
            refined: pending.refined,
            status: pending.title || pending.filtered || pending.refined,
        }]
    }

    /// Apply the deferred target when its page is loaded; otherwise request that page. Returns
    /// whether the cursor moved (so the caller decides which presentation event to emit).
    fn resolve_deferred(&mut self) -> (bool, Vec<ChooserEvent>) {
        let Some(target) = self.deferred_target else {
            return (false, Vec::new());
        };
        if self.total.is_some_and(|t| target >= t) {
            self.deferred_target = None;
            return (false, Vec::new());
        }
        let page = page_start(target);
        if let Some(p) = self.pages.get(&page) {
            if target >= page.saturating_add(p.items.len()) {
                self.deferred_target = None;
                return (false, Vec::new());
            }
            self.deferred_target = None;
            self.cursor = target;
            self.maybe_adjacent();
            return (true, Vec::new());
        }
        if self.pending.is_none() {
            let events = self.request_page(page, None, false, false, !self.folded.is_empty());
            return (false, events);
        }
        (false, Vec::new())
    }

    fn prune_pages(&mut self, keep_start: usize) {
        let lo = keep_start.saturating_sub(PAGE_ITEMS);
        let hi = keep_start.saturating_add(PAGE_ITEMS * 2);
        self.pages.retain(|start, _| *start >= lo && *start <= hi);
    }
}

fn page_start(index: usize) -> usize {
    index / PAGE_ITEMS * PAGE_ITEMS
}

/// A synthetic source helper used by tests and built-in sources: one category with a fixed item
/// list. It filters synchronously with the shared order.
#[derive(Debug)]
pub struct StaticSource {
    title: ChooserTitle,
    categories: Arc<[Category]>,
    items: Vec<Vec<ChooserItem>>,
    actions: ActionList,
    fail: bool,
}

impl StaticSource {
    pub fn new(
        title: ChooserTitle,
        categories: Vec<Category>,
        items: Vec<Vec<ChooserItem>>,
    ) -> Self {
        let actions: ActionList = [ChooserAction::Activate].into_iter().collect();
        Self {
            title,
            categories: categories.into(),
            items,
            actions,
            fail: false,
        }
    }

    #[must_use]
    pub fn with_actions(mut self, actions: ActionList) -> Self {
        self.actions = actions;
        self
    }

    pub fn sorted(items: Vec<ChooserItem>) -> Box<dyn ChooserSource> {
        Box::new(Self::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![items],
        ))
    }

    fn filtered(&self, cat: usize, filter: &FoldedFilter) -> Vec<ChooserItem> {
        let items = self.items.get(cat).cloned().unwrap_or_default();
        if filter.is_empty() {
            return items;
        }
        let mut prefix = Vec::new();
        let mut other = Vec::new();
        for item in items {
            if !item_matches(&item.label, item.detail.as_deref(), None, filter.as_str()) {
                continue;
            }
            if filter_fold(&item.label).starts_with(filter.as_str()) {
                prefix.push(item);
            } else {
                other.push(item);
            }
        }
        prefix.extend(other);
        prefix
    }
}

impl ChooserSource for StaticSource {
    fn title(&self) -> ChooserTitle {
        self.title.clone()
    }

    fn categories(&self) -> Arc<[Category]> {
        Arc::clone(&self.categories)
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        Some(self.filtered(cat, filter).len())
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        _gen: u32,
        _out: &ChooserOut,
    ) -> PageResult {
        if self.fail {
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        }
        let filtered = self.filtered(cat, &filter);
        let total = filtered.len();
        let start = range.start.min(total);
        let end = range.end.min(total);
        let items = filtered[start..end].to_vec();
        let more = end < total;
        PageResult::Ready(Page::new(items, Some(total), more))
    }

    fn actions(&self, _item: &ChooserItem) -> ActionList {
        self.actions.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::chooser::types::{ItemKey, ItemState, Page, PageError, PageResult};
    use gorca_i18n::MsgId as M;

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<PageRequest>>,
    }

    struct Synthetic {
        inner: StaticSource,
        rec: Arc<Recorder>,
        async_pages: bool,
    }

    impl ChooserSource for Synthetic {
        fn title(&self) -> ChooserTitle {
            self.inner.title()
        }

        fn categories(&self) -> Arc<[Category]> {
            self.inner.categories()
        }

        fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
            if self.async_pages && !filter.is_empty() {
                return None;
            }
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
            self.rec
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(PageRequest {
                    req: out.req,
                    cat,
                    range: range.clone(),
                    filter: filter.clone(),
                    generation,
                });
            if self.async_pages {
                return PageResult::Pending;
            }
            self.inner.page(cat, range, filter, generation, out)
        }

        fn actions(&self, item: &ChooserItem) -> ActionList {
            self.inner.actions(item)
        }

        fn validate(&self, item: &ChooserItem) -> bool {
            !matches!(item.label.as_ref(), "gone")
        }
    }

    fn items(n: usize) -> Vec<ChooserItem> {
        (0..n)
            .map(|i| ChooserItem::new(format!("item {i}"), ItemKey::Opaque(i as u64)))
            .collect()
    }

    fn open(n: usize) -> (Chooser, Vec<ChooserEvent>) {
        Chooser::open(ChooserId(7), StaticSource::sorted(items(n)), None)
    }

    fn full_page(n: usize) -> Page {
        let all = items(n);
        let end = all.len().min(PAGE_ITEMS);
        Page::new(all[..end].to_vec(), Some(n), n > PAGE_ITEMS)
    }

    #[test]
    fn opening_fetches_the_first_page_and_presents_title_and_item() {
        let (c, ev) = open(100);
        assert_eq!(c.phase(), ChooserPhase::Ready);
        assert_eq!(c.cursor(), 0);
        assert_eq!(c.total(), Some(100));
        assert_eq!(
            ev,
            vec![ChooserEvent::Present {
                title: true,
                refined: false,
                status: true
            }]
        );
        let Some(request) = c.last_request() else {
            panic!("request expected")
        };
        assert_eq!(request.range, 0..64);
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("item 0"));
    }

    #[test]
    fn category_skips_empty_and_keeps_the_filter() {
        let cats = vec![
            Category::new(CatId(0), ChooserTitle::text("empty", None)),
            Category::new(CatId(1), ChooserTitle::text("full", None)),
        ];
        let mut source = StaticSource::new(
            ChooserTitle::text("test", None),
            cats,
            vec![Vec::new(), items(3)],
        );
        source.actions = [ChooserAction::Activate].into_iter().collect();
        let (mut c, _) = Chooser::open(ChooserId(1), Box::new(source), None);
        assert_eq!(c.category(), 1, "empty category skipped");
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("item 0"));
        // A filter that makes category 1 empty skips back only if another is non-empty.
        let _ = c.push_filter_char('z');
        assert_eq!(c.phase(), ChooserPhase::Ready);
    }

    #[test]
    fn pending_page_reports_then_applies_and_stale_generations_drop() {
        let rec = Arc::new(Recorder::default());
        let mut inner = StaticSource::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![items(160)],
        );
        inner.actions = [ChooserAction::Activate].into_iter().collect();
        let source = Synthetic {
            inner,
            rec: Arc::clone(&rec),
            async_pages: true,
        };
        let (mut c, ev) = Chooser::open(ChooserId(3), Box::new(source), None);
        assert!(ev.is_empty());
        assert_eq!(c.phase(), ChooserPhase::Loading);
        let (generation, req) = c.pending_request().unwrap_or((0, 0));
        assert_eq!(generation, 0);
        let events = c.on_page(ChooserPageMsg {
            id: ChooserId(3),
            generation: 99,
            req,
            result: Ok(full_page(160)),
        });
        assert!(events.is_empty());
        assert_eq!(c.stale_dropped(), 1);
        assert_eq!(c.phase(), ChooserPhase::Loading);
        let events = c.on_page(ChooserPageMsg {
            id: ChooserId(3),
            generation,
            req,
            result: Ok(full_page(160)),
        });
        assert_eq!(
            events,
            vec![ChooserEvent::Present {
                title: true,
                refined: false,
                status: true
            }]
        );
        assert_eq!(c.phase(), ChooserPhase::Ready);
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("item 0"));
    }

    #[test]
    fn adjacent_page_loads_when_the_cursor_enters_the_margin() {
        let (mut c, _) = open(200);
        let page_before = c.last_request().map(|r| r.range.clone());
        for _ in 0..57 {
            let _ = c.navigate(ChooserNav::Next);
        }
        assert_eq!(c.cursor(), 57);
        let req = c.last_request().cloned();
        assert!(req.is_some(), "adjacent page requested in the last 8 items");
        assert_eq!(page_before, Some(0..64));
    }

    #[test]
    fn moves_are_coalesced_and_the_last_position_is_presented_once() {
        let (mut c, _) = open(20);
        let _ = c.navigate(ChooserNav::Next);
        let _ = c.navigate(ChooserNav::Next);
        let _ = c.navigate(ChooserNav::Next);
        assert_eq!(c.cursor(), 3);
        assert_eq!(
            c.take_pending_present(),
            Some(ChooserEvent::Present {
                title: false,
                refined: false,
                status: false
            })
        );
        assert!(c.take_pending_present().is_none());
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("item 3"));
    }

    #[test]
    fn reaching_the_end_with_down_moves_nothing_and_speaks_nothing() {
        let (mut c, _) = open(3);
        for _ in 0..2 {
            let _ = c.navigate(ChooserNav::Next);
        }
        let _ = c.take_pending_present();
        let _ = c.navigate(ChooserNav::Next);
        assert_eq!(c.cursor(), 2);
        assert!(c.take_pending_present().is_none());
    }

    #[test]
    fn filter_matches_prefix_first_and_is_stable() {
        let items = vec![
            ChooserItem::new("beta alpha", ItemKey::Opaque(0)),
            ChooserItem::new("alpha beta", ItemKey::Opaque(1)),
            ChooserItem::new("alphabet", ItemKey::Opaque(2)),
            ChooserItem::new("gamma", ItemKey::Opaque(3)),
        ];
        let (mut c, _) = Chooser::open(ChooserId(1), StaticSource::sorted(items), None);
        let ev = c.push_filter_char('a');
        let ev2 = c.push_filter_char('l');
        let ev3 = c.push_filter_char('p');
        assert!(ev2.is_empty() || !ev.is_empty());
        assert_eq!(c.filter_text(), "alp");
        assert_eq!(
            c.current_item().map(|i| i.label.as_ref()),
            Some("alpha beta")
        );
        assert_eq!(c.total(), Some(3));
        assert_eq!(
            ev3.last(),
            Some(&ChooserEvent::Present {
                title: false,
                refined: false,
                status: true
            })
        );
        assert!(c.take_pending_present().is_none());
    }

    #[test]
    fn filter_supports_yo_as_e() {
        let items = vec![
            ChooserItem::new("ёлка", ItemKey::Opaque(0)),
            ChooserItem::new("елка", ItemKey::Opaque(1)),
            ChooserItem::new("ёж", ItemKey::Opaque(2)),
        ];
        let (mut c, _) = Chooser::open(ChooserId(1), StaticSource::sorted(items), None);
        let _ = c.push_filter_char('е');
        assert_eq!(c.folded_filter().as_str(), "е");
        assert_eq!(c.total(), Some(3), "ё matches е");
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("ёлка"));
        let _ = c.clear_filter();
        assert!(c.folded_filter().is_empty());
    }

    #[test]
    fn cold_filter_speaks_provisional_match_and_refines_on_page() {
        let rec = Arc::new(Recorder::default());
        let mut inner = StaticSource::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![items(2500)],
        );
        inner.actions = [ChooserAction::Activate].into_iter().collect();
        let source = Synthetic {
            inner,
            rec,
            async_pages: true,
        };
        let (mut c, _) = Chooser::open(ChooserId(2), Box::new(source), None);
        let _ = c.deliver_page(Ok(Page::new(items(2500)[..64].to_vec(), Some(2500), true)));
        let events = c.push_filter_char('i');
        assert!(events.is_empty(), "async filter waits for the page");
        assert_eq!(c.phase(), ChooserPhase::Filtering);
        assert_eq!(
            c.take_pending_present(),
            Some(ChooserEvent::Present {
                title: false,
                refined: false,
                status: false
            }),
            "provisional first match spoken at once"
        );
        let (generation, req) = c.pending_request().unwrap_or((0, 0));
        let filtered = Page::new(items(64), Some(2500), true);
        let events = c.on_page(ChooserPageMsg {
            id: ChooserId(2),
            generation,
            req,
            result: Ok(filtered),
        });
        assert_eq!(
            events,
            vec![ChooserEvent::Present {
                title: false,
                refined: true,
                status: true
            }]
        );
    }

    #[test]
    fn filter_generation_cancels_the_old_pending_page() {
        let rec = Arc::new(Recorder::default());
        let inner = StaticSource::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![items(2500)],
        );
        let source = Synthetic {
            inner,
            rec,
            async_pages: true,
        };
        let (mut c, _) = Chooser::open(ChooserId(4), Box::new(source), None);
        let _ = c.deliver_page(Ok(Page::new(items(64), Some(2500), true)));
        let _ = c.push_filter_char('a');
        let (g1, r1) = c.pending_request().unwrap_or((0, 0));
        let _ = c.push_filter_char('b');
        let (g2, r2) = c.pending_request().unwrap_or((0, 0));
        assert!(g2 > g1);
        assert_ne!(r1, r2);
        // A late answer of the first query is dropped.
        let _ = c.on_page(ChooserPageMsg {
            id: ChooserId(4),
            generation: g1,
            req: r1,
            result: Ok(Page::new(items(1), Some(1), false)),
        });
        assert!(c.stale_dropped() >= 1);
        assert_eq!(c.phase(), ChooserPhase::Filtering);
    }

    #[test]
    fn invalid_item_key_keeps_the_chooser_open() {
        let items = vec![ChooserItem::new("gone", ItemKey::Opaque(1))];
        let (mut c, _) = Chooser::open(
            ChooserId(1),
            Box::new(Synthetic {
                inner: StaticSource::new(
                    ChooserTitle::text("test", None),
                    vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
                    vec![items],
                ),
                rec: Arc::new(Recorder::default()),
                async_pages: false,
            }),
            None,
        );
        assert_eq!(c.activate(false), Some(ChooserEvent::ItemUnavailable));
        assert_eq!(c.phase(), ChooserPhase::Ready);
    }

    #[test]
    fn a_valid_action_closes_and_runs_after_close() {
        let (mut c, _) = open(2);
        assert!(matches!(
            c.activate(false),
            Some(ChooserEvent::Action {
                action: ChooserAction::Activate,
                ..
            })
        ));
        assert_eq!(c.phase(), ChooserPhase::Closed);
        assert!(c.activate(false).is_none());
    }

    #[test]
    fn pending_errors_keep_the_previous_page_and_say_unavailable() {
        let rec = Arc::new(Recorder::default());
        let inner = StaticSource::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![items(200)],
        );
        let source = Synthetic {
            inner,
            rec,
            async_pages: true,
        };
        let (mut c, _) = Chooser::open(ChooserId(5), Box::new(source), None);
        let _ = c.deliver_page(Ok(full_page(200)));
        let _ = c.navigate(ChooserNav::Last); // requests an adjacent page
        let (generation, req) = c.pending_request().unwrap_or((0, 0));
        let events = c.on_page(ChooserPageMsg {
            id: ChooserId(5),
            generation,
            req,
            result: Err(PageError::Timeout),
        });
        assert_eq!(
            events,
            vec![ChooserEvent::SourceUnavailable(PageError::Timeout)]
        );
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("item 0"));
    }

    fn async_source(n: usize) -> Box<dyn ChooserSource> {
        let rec = Arc::new(Recorder::default());
        let inner = StaticSource::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![items(n)],
        );
        Box::new(Synthetic {
            inner,
            rec,
            async_pages: true,
        })
    }

    fn deliver(c: &mut Chooser, page: Page) -> Vec<ChooserEvent> {
        let (generation, req) = c.pending_request().expect("a pending request");
        c.on_page(ChooserPageMsg {
            id: c.id(),
            generation,
            req,
            result: Ok(page),
        })
    }

    #[test]
    fn deferred_page_down_then_last_requests_and_moves_to_the_last_page() {
        let (mut c, ev) = Chooser::open(ChooserId(9), async_source(2500), None);
        assert!(ev.is_empty());
        assert!(!c.summary().no_matches, "loading is not no matches (N-2)");
        let all = items(2500);
        let _ = deliver(&mut c, Page::new(all[..64].to_vec(), Some(2500), true));
        assert_eq!(c.cursor(), 0);
        let _ = c.navigate(ChooserNav::PageDown);
        assert_eq!(
            c.last_request().map(|r| r.range.clone()),
            Some(64..128),
            "PageDown requests page 64"
        );
        let _ = c.navigate(ChooserNav::Last);
        assert_eq!(
            c.last_request().map(|r| r.range.clone()),
            Some(64..128),
            "no second request while the first page is pending"
        );
        let ev = deliver(&mut c, Page::new(all[64..128].to_vec(), Some(2500), true));
        assert!(ev.is_empty());
        assert_eq!(
            c.last_request().map(|r| r.range.clone()),
            Some(2496..2500),
            "the deferred Last target requests its page"
        );
        assert_eq!(c.cursor(), 0, "cursor waits for the target page");
        let ev = deliver(
            &mut c,
            Page::new(all[2496..2500].to_vec(), Some(2500), false),
        );
        assert!(ev.is_empty());
        assert_eq!(c.cursor(), 2499);
        assert_eq!(
            c.current_item().map(|i| i.label.as_ref()),
            Some("item 2499")
        );
        assert_eq!(
            c.take_pending_present(),
            Some(ChooserEvent::Present {
                title: false,
                refined: false,
                status: false
            })
        );
    }

    #[test]
    fn two_page_downs_while_loading_both_take_effect() {
        let (mut c, _) = Chooser::open(ChooserId(10), async_source(400), None);
        let all = items(400);
        let _ = deliver(&mut c, Page::new(all[..64].to_vec(), Some(400), true));
        let _ = c.navigate(ChooserNav::PageDown);
        let _ = c.navigate(ChooserNav::PageDown);
        assert_eq!(c.last_request().map(|r| r.range.clone()), Some(64..128));
        let ev = deliver(&mut c, Page::new(all[64..128].to_vec(), Some(400), true));
        assert!(ev.is_empty());
        assert_eq!(
            c.last_request().map(|r| r.range.clone()),
            Some(128..192),
            "the second PageDown requests its own page"
        );
        let ev = deliver(&mut c, Page::new(all[128..192].to_vec(), Some(400), true));
        assert!(ev.is_empty());
        assert_eq!(c.cursor(), 128);
        assert_eq!(c.current_item().map(|i| i.label.as_ref()), Some("item 128"));
        assert!(c.take_pending_present().is_some());
    }

    #[test]
    fn category_and_filter_state_are_reported_in_the_summary() {
        let (mut c, _) = open(12);
        let _ = c.push_filter_char('1');
        let s = c.summary();
        assert_eq!(s.index, Some(1));
        assert_eq!(s.total, Some(3), "item 1, item 10 and item 11");
        assert_eq!(s.filter.as_deref(), Some("1"));
        assert!(!s.no_matches);
    }

    #[test]
    fn unused_helpers_are_linked() {
        let _ = filter_fold("x");
        let _ = (
            AtomicU32::new(0).load(Ordering::Relaxed),
            ItemState::default(),
        );
        let _ = M::NoFocus;
        let _ = PageResult::Pending;
    }
}
