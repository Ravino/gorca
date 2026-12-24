// SPDX-License-Identifier: GPL-3.0-or-later
//! Built-in chooser sources: command list, speech history and find history (M15a; ADR-0034 §2.3).

pub mod commands;
pub mod coverage;
pub mod elements;
pub mod experience_map;
pub mod history;
pub mod map;
pub mod related;
pub mod suggestions;

use std::collections::HashMap;
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use smallvec::SmallVec;

use super::fold::{filter_fold, item_matches, match_keys};
use super::source::ChooserSource;
use super::types::{
    ActionList, COLD_FILTER_ITEMS, Category, ChooserAction, ChooserItem, ChooserOut, ChooserTitle,
    FILTER_CHECK_EVERY, FoldedFilter, ItemKey, PAGE_ITEMS, Page, PageResult,
};

/// One entry of a small in-memory list source.
#[derive(Clone, Debug)]
pub struct ListEntry {
    pub item: ChooserItem,
    /// Extra searchable text (for example a command's stable name).
    pub search: Option<Arc<str>>,
    pub actions: ActionList,
}

impl ListEntry {
    pub fn new(item: ChooserItem, actions: impl IntoIterator<Item = ChooserAction>) -> Self {
        Self {
            item,
            search: None,
            actions: actions.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn with_search(mut self, search: impl Into<Arc<str>>) -> Self {
        self.search = Some(search.into());
        self
    }
}

/// A fully in-memory list source. Used by the core sources and by tests. Small categories are
/// filtered synchronously; above [`COLD_FILTER_ITEMS`] the key list is built and matched on a
/// background worker with generation cancellation (ADR-0034 §2.3, CH1).
#[derive(Debug)]
pub struct ListSource {
    data: Arc<ListData>,
    bg: Arc<ListBg>,
}

#[derive(Debug)]
struct ListData {
    title: ChooserTitle,
    categories: Arc<[Category]>,
    entries: Vec<Vec<ListEntry>>,
    actions: HashMap<ItemKey, ActionList>,
    /// Folded search keys per category, materialised once by the background worker.
    keys: Vec<Mutex<Option<Arc<Vec<String>>>>>,
}

#[derive(Debug)]
struct ListBg {
    generation: AtomicU32,
    state: Mutex<BgState>,
}

#[derive(Debug, Default)]
struct BgState {
    running: bool,
    queued: Option<FilterJob>,
}

#[derive(Debug)]
struct FilterJob {
    cat: usize,
    range: Range<usize>,
    query: FoldedFilter,
    generation: u32,
    out: ChooserOut,
}

impl ListBg {
    fn new() -> Self {
        Self {
            generation: AtomicU32::new(0),
            state: Mutex::new(BgState::default()),
        }
    }
}

impl Clone for ListSource {
    fn clone(&self) -> Self {
        Self {
            data: Arc::clone(&self.data),
            bg: Arc::new(ListBg::new()),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folded key of one list entry: label, detail and extra search text separated by NUL so
/// `match_keys`' substring test covers exactly `item_matches`' fields (a filter never holds a
/// control character). The label stays first, so `match_keys` sees a label prefix at index 0.
fn list_entry_key(entry: &ListEntry) -> String {
    let label = filter_fold(&entry.item.label);
    let detail = entry
        .item
        .detail
        .as_deref()
        .map(filter_fold)
        .unwrap_or_default();
    let search = entry.search.as_deref().map(filter_fold).unwrap_or_default();
    let mut key = String::with_capacity(label.len() + detail.len() + search.len() + 2);
    key.push_str(&label);
    key.push('\0');
    key.push_str(&detail);
    key.push('\0');
    key.push_str(&search);
    key
}

fn cat_keys(
    data: &ListData,
    cat: usize,
    generation: u32,
    cancel: Option<&AtomicU32>,
) -> Option<Arc<Vec<String>>> {
    let slot = data.keys.get(cat)?;
    {
        let guard = lock(slot);
        if let Some(keys) = guard.as_ref() {
            return Some(Arc::clone(keys));
        }
    }
    let entries = data.entries.get(cat)?;
    let mut keys = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        if i % FILTER_CHECK_EVERY == 0
            && cancel.is_some_and(|g| g.load(Ordering::Relaxed) != generation)
        {
            return None;
        }
        keys.push(list_entry_key(entry));
    }
    let keys = Arc::new(keys);
    let mut guard = lock(slot);
    if let Some(existing) = guard.as_ref() {
        return Some(Arc::clone(existing));
    }
    *guard = Some(Arc::clone(&keys));
    Some(keys)
}

/// Build one page from the materialised keys. `None` means the job was cancelled by a newer
/// generation (checked every [`FILTER_CHECK_EVERY`] items).
fn page_from_keys(
    entries: &[ListEntry],
    keys: &[String],
    query: &str,
    generation: u32,
    latest: Option<&AtomicU32>,
    range: Range<usize>,
) -> Option<Page> {
    let order = match_keys(keys, query, generation, latest)?;
    // Rebuild the exact `filtered` order: prefix matches (label or search text) first, stable in
    // entry order, then the remaining matches in entry order.
    let mut matched = vec![false; entries.len()];
    for &i in &order {
        if let Some(hit) = matched.get_mut(i) {
            *hit = true;
        }
    }
    let mut prefix = Vec::with_capacity(order.len());
    let mut other = Vec::new();
    for (i, hit) in matched.iter().enumerate() {
        if !hit {
            continue;
        }
        if i % FILTER_CHECK_EVERY == 0
            && latest.is_some_and(|g| g.load(Ordering::Relaxed) != generation)
        {
            return None;
        }
        let key = keys.get(i)?;
        let starts = key.starts_with(query)
            || key
                .rsplit('\0')
                .next()
                .is_some_and(|search| search.starts_with(query));
        if starts {
            prefix.push(i);
        } else {
            other.push(i);
        }
    }
    prefix.extend(other);
    let total = prefix.len();
    let start = range.start.min(total);
    let end = range.end.min(total).min(start.saturating_add(PAGE_ITEMS));
    let items: Vec<ChooserItem> = prefix[start..end]
        .iter()
        .filter_map(|&i| entries.get(i).map(|e| e.item.clone()))
        .collect();
    Some(Page::new(items, Some(total), end < total))
}

/// Match the category keys for one background job and build its page. `None` means the job was
/// cancelled by a newer generation (checked every [`FILTER_CHECK_EVERY`] items).
fn run_job(data: &ListData, latest: &AtomicU32, job: &FilterJob) -> Option<Page> {
    let entries = data.entries.get(job.cat)?;
    let keys = cat_keys(data, job.cat, job.generation, Some(latest))?;
    page_from_keys(
        entries,
        keys.as_ref(),
        job.query.as_str(),
        job.generation,
        Some(latest),
        job.range.clone(),
    )
}

/// A cold filter with no listener has nowhere to deliver a background answer (SF-6). It uses
/// the same materialised key list and matcher synchronously so the result order and caps match
/// the worker exactly; the first call pays for the key build and later calls reuse it.
fn sync_cold_page(
    data: &ListData,
    cat: usize,
    range: Range<usize>,
    query: &FoldedFilter,
) -> Option<Page> {
    let entries = data.entries.get(cat)?;
    let keys = cat_keys(data, cat, 0, None)?;
    page_from_keys(entries, keys.as_ref(), query.as_str(), 0, None, range)
}

fn worker_loop(data: &ListData, bg: &ListBg, first: FilterJob) {
    let mut job = first;
    loop {
        if let Some(page) = run_job(data, &bg.generation, &job)
            && bg.generation.load(Ordering::Relaxed) == job.generation
        {
            job.out.reply(job.generation, Ok(page));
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

fn spawn_worker(data: Arc<ListData>, bg: Arc<ListBg>, job: FilterJob) {
    let bg_panic = Arc::clone(&bg);
    let bg_spawn = Arc::clone(&bg);
    let work = move || {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            worker_loop(&data, &bg, job);
        }));
        if result.is_err() {
            // A panicked worker must not wedge the source in `running = true`.
            lock(&bg_panic.state).running = false;
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        drop(handle.spawn_blocking(work));
    } else if let Err(e) = std::thread::Builder::new()
        .name("gorca-chooser-filter".to_owned())
        .spawn(work)
    {
        tracing::warn!(error = %e, "chooser filter worker could not spawn");
        lock(&bg_spawn.state).running = false;
    }
}

impl ListSource {
    pub fn new(
        title: ChooserTitle,
        categories: Vec<Category>,
        entries: Vec<Vec<ListEntry>>,
    ) -> Self {
        let mut actions = HashMap::new();
        for list in &entries {
            for entry in list {
                actions
                    .entry(entry.item.key)
                    .or_insert_with(|| entry.actions.clone());
            }
        }
        let keys = entries.iter().map(|_| Mutex::new(None)).collect();
        Self {
            data: Arc::new(ListData {
                title,
                categories: categories.into(),
                entries,
                actions,
                keys,
            }),
            bg: Arc::new(ListBg::new()),
        }
    }

    fn category_entries(&self, cat: usize) -> &[ListEntry] {
        self.data.entries.get(cat).map_or(&[], Vec::as_slice)
    }

    fn is_cold(&self, cat: usize) -> bool {
        self.category_entries(cat).len() > COLD_FILTER_ITEMS
    }

    fn filtered(&self, cat: usize, filter: &FoldedFilter) -> Vec<&ListEntry> {
        let entries = self.category_entries(cat);
        if filter.is_empty() {
            return entries.iter().collect();
        }
        let q = filter.as_str();
        let mut prefix = Vec::new();
        let mut other = Vec::new();
        for entry in entries {
            if !item_matches(
                &entry.item.label,
                entry.item.detail.as_deref(),
                entry.search.as_deref(),
                q,
            ) {
                continue;
            }
            let starts = filter_fold(&entry.item.label).starts_with(q)
                || entry
                    .search
                    .as_deref()
                    .is_some_and(|s| filter_fold(s).starts_with(q));
            if starts {
                prefix.push(entry);
            } else {
                other.push(entry);
            }
        }
        prefix.extend(other);
        prefix
    }

    fn submit(&self, job: FilterJob) {
        self.bg.generation.store(job.generation, Ordering::Relaxed);
        let mut st = lock(&self.bg.state);
        if st.running {
            // At most one job runs; only the latest query waits behind it.
            st.queued = Some(job);
            return;
        }
        st.running = true;
        drop(st);
        spawn_worker(Arc::clone(&self.data), Arc::clone(&self.bg), job);
    }

    /// The entries of a category (for tests and adapters).
    pub fn entries(&self, cat: usize) -> &[ListEntry] {
        self.category_entries(cat)
    }
}

impl ChooserSource for ListSource {
    fn title(&self) -> ChooserTitle {
        self.data.title.clone()
    }

    fn categories(&self) -> Arc<[Category]> {
        Arc::clone(&self.data.categories)
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        if filter.is_empty() {
            return Some(self.category_entries(cat).len());
        }
        if self.is_cold(cat) {
            // The full key list is built asynchronously; the engine probes the cold branch and
            // speaks a provisional match from the current page meanwhile.
            return None;
        }
        Some(self.filtered(cat, filter).len())
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        if !filter.is_empty() && self.is_cold(cat) {
            if out.listener.is_some() {
                self.submit(FilterJob {
                    cat,
                    range,
                    query: filter,
                    generation,
                    out: out.clone(),
                });
                return PageResult::Pending;
            }
            // A cold filter needs somewhere to deliver a background answer. A caller without
            // a listener gets the exact same page computed synchronously (SF-6).
            if let Some(page) = sync_cold_page(&self.data, cat, range, &filter) {
                return PageResult::Ready(page);
            }
            return PageResult::Ready(Page::new(Vec::new(), Some(0), false));
        }
        let filtered = self.filtered(cat, &filter);
        let total = filtered.len();
        let start = range.start.min(total);
        let end = range.end.min(total).min(start.saturating_add(PAGE_ITEMS));
        let items: Vec<ChooserItem> = filtered[start..end]
            .iter()
            .map(|e| e.item.clone())
            .collect();
        PageResult::Ready(Page::new(items, Some(total), end < total))
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.data
            .actions
            .get(&item.key)
            .cloned()
            .unwrap_or_else(|| {
                let mut a: ActionList = SmallVec::new();
                a.push(ChooserAction::Activate);
                a
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chooser::types::{CatId, ChooserPageListener, ChooserPageMsg};
    use crate::mode::ChooserId;
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    fn entries(n: usize) -> Vec<ListEntry> {
        (0..n)
            .map(|i| {
                ListEntry::new(
                    ChooserItem::new(format!("item {i:04}"), ItemKey::Opaque(i as u64)),
                    [ChooserAction::Activate],
                )
            })
            .collect()
    }

    fn source(list: Vec<ListEntry>) -> ListSource {
        ListSource::new(
            ChooserTitle::text("test", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![list],
        )
    }

    #[test]
    fn a_small_list_source_keeps_the_synchronous_fast_path() {
        let mut s = source(entries(10));
        let filter = FoldedFilter::new("item 000");
        assert_eq!(s.count(0, &FoldedFilter::default()), Some(10));
        assert_eq!(s.count(0, &filter), Some(10));
        let out = ChooserOut::new(ChooserId(1), 1, None);
        let PageResult::Ready(page) = s.page(0, 0..64, filter, 1, &out) else {
            panic!("small list filters synchronously");
        };
        assert_eq!(page.items.len(), 10);
        assert_eq!(page.total, Some(10));
    }

    #[test]
    fn a_large_list_source_builds_keys_in_the_background_with_exact_matching() {
        let mut list = entries(2_100);
        // Label prefix, search prefix, plain substring and a detail match, in entry order with
        // the search-prefix at 0 (before the label-prefix) to check the stable group order.
        list[0] = ListEntry::new(
            ChooserItem::new("beta zero", ItemKey::Opaque(0)),
            [ChooserAction::Activate],
        )
        .with_search("target");
        list[1] = ListEntry::new(
            ChooserItem::new("target one", ItemKey::Opaque(1)),
            [ChooserAction::Activate],
        );
        list[2] = ListEntry::new(
            ChooserItem::new("xx target", ItemKey::Opaque(2)),
            [ChooserAction::Activate],
        );
        list[3] = ListEntry::new(
            ChooserItem::new("gamma", ItemKey::Opaque(3)).with_detail("the target"),
            [ChooserAction::Activate],
        );
        let mut s = source(list);
        assert_eq!(s.count(0, &FoldedFilter::default()), Some(2_100));
        assert_eq!(
            s.count(0, &FoldedFilter::new("targ")),
            None,
            "a cold category answers counts asynchronously"
        );
        let got = Arc::new((Mutex::new(None::<ChooserPageMsg>), Condvar::new()));
        let sink = Arc::clone(&got);
        let listener: Arc<dyn ChooserPageListener> = Arc::new(move |msg: ChooserPageMsg| {
            let mut slot = lock(&sink.0);
            *slot = Some(msg);
            sink.1.notify_one();
        });
        let out = ChooserOut::new(ChooserId(7), 9, Some(listener));
        let res = s.page(0, 0..64, FoldedFilter::new("targ"), 3, &out);
        assert!(matches!(res, PageResult::Pending));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut slot = lock(&got.0);
        while slot.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "background page answer timed out");
            let (guard, _) = got
                .1
                .wait_timeout(slot, left)
                .unwrap_or_else(PoisonError::into_inner);
            slot = guard;
        }
        let msg = slot.take().expect("page answer");
        assert_eq!((msg.id, msg.req, msg.generation), (ChooserId(7), 9, 3));
        let page = msg.result.expect("page");
        assert_eq!(page.total, Some(4));
        let labels: Vec<&str> = page.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(labels, ["beta zero", "target one", "xx target", "gamma"]);
    }

    #[test]
    fn a_cold_filter_without_a_listener_answers_synchronously() {
        let mut list = entries(2_100);
        list[5] = ListEntry::new(
            ChooserItem::new("target five", ItemKey::Opaque(5)),
            [ChooserAction::Activate],
        );
        let mut s = source(list);
        let out = ChooserOut::new(ChooserId(1), 1, None);
        let res = s.page(0, 0..64, FoldedFilter::new("target"), 1, &out);
        let PageResult::Ready(page) = res else {
            panic!("no-listener cold filter must not stay pending");
        };
        assert_eq!(page.total, Some(1));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].label.as_ref(), "target five");
        assert!(!page.more);
    }
}
