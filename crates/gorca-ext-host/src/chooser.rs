// SPDX-License-Identifier: GPL-3.0-or-later
//! Extension chooser source adapter (ADR-0034 §2.9).
//!
//! The core sees only a [`ChooserSource`]. This adapter turns its page calls into raw requests
//! for an extension actor (`ExtChooserPort`), enforces the 250 ms interactive deadline and the
//! generation check, rejects malformed or oversized pages, and delivers the result through the
//! `ChooserOut` listener (the Reader's `ReaderMsg::ChooserPage`). The WIT 0.5 `chooser` export
//! enumerates an extension's sources; `host.rs` wraps them in bounded, sanitized titles and the
//! fake host below drives the unit tests.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use gorca_core::chooser::ext::{
    ExtActRequest, ExtChooserPort, ExtItem, ExtItemAction, ExtItemState, ExtPage, ExtPageReply,
    ExtPageRequest, ExtReplySink,
};
use gorca_core::chooser::{
    ActionList, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut, ChooserSource,
    ChooserTitle, EXT_PAGE_DEADLINE, FoldedFilter, ItemKey, ItemState, MAX_CHOOSER_TITLE_CHARS,
    MAX_EXT_PAGE_BYTES, MAX_EXT_PAGE_ITEMS, Page, PageError, PageResult,
};
use gorca_ext_api as api;
use gorca_model::AppId;

use crate::host::AppExts;
use crate::slot::Job;

/// Counters of the extension source adapter (diagnostics and tests).
#[derive(Debug, Default)]
pub struct ExtChooserCounters {
    pub requests: AtomicU64,
    pub pages: AtomicU64,
    pub timeouts: AtomicU64,
    pub late_dropped: AtomicU64,
    pub stale_dropped: AtomicU64,
    pub malformed_pages: AtomicU64,
    pub unavailable: AtomicU64,
    /// Item actions dropped because the port reported no slot or a full queue.
    pub actions_failed: AtomicU64,
}

/// One extension source served through the host port.
pub struct ExtChooserSource {
    ext: Arc<str>,
    source: Arc<str>,
    title: ChooserTitle,
    categories: Arc<[Category]>,
    port: Arc<dyn ExtChooserPort>,
    deadline: Duration,
    latest_gen: Arc<AtomicU32>,
    actions: Arc<Mutex<HashMap<ItemKey, ActionList>>>,
    counters: Arc<ExtChooserCounters>,
}

impl std::fmt::Debug for ExtChooserSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtChooserSource")
            .field("ext", &self.ext)
            .field("source", &self.source)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl ExtChooserSource {
    pub fn new(
        ext: impl Into<Arc<str>>,
        source: impl Into<Arc<str>>,
        title: ChooserTitle,
        categories: Vec<Category>,
        port: Arc<dyn ExtChooserPort>,
    ) -> Self {
        Self {
            ext: ext.into(),
            source: source.into(),
            title,
            categories: categories.into(),
            port,
            deadline: EXT_PAGE_DEADLINE,
            latest_gen: Arc::new(AtomicU32::new(0)),
            actions: Arc::new(Mutex::new(HashMap::new())),
            counters: Arc::new(ExtChooserCounters::default()),
        }
    }

    /// Shorten the deadline in a test (production uses [`EXT_PAGE_DEADLINE`]).
    #[must_use]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    pub fn counters(&self) -> &Arc<ExtChooserCounters> {
        &self.counters
    }
}

/// Longest item label accepted from an extension page (characters).
pub(crate) const MAX_EXT_PAGE_LABEL_CHARS: usize = 512;
/// Longest item detail accepted from an extension page (characters).
pub(crate) const MAX_EXT_PAGE_DETAIL_CHARS: usize = 1024;
/// Longest item language tag accepted from an extension page (characters).
pub(crate) const MAX_EXT_PAGE_LANG_CHARS: usize = 64;
/// Longest raw source/category title accepted from `list_sources` (bytes).
pub(crate) const MAX_EXT_TITLE_RAW_BYTES: usize = 4096;
/// Most chooser sources one extension may register.
pub(crate) const MAX_CHOOSER_SOURCES_PER_EXT: usize = 16;
/// Most categories one chooser source may offer.
pub(crate) const MAX_CHOOSER_CATEGORIES: usize = 32;
/// Most characters of an extension chooser source name.
pub(crate) const MAX_CHOOSER_NAME_CHARS: usize = 64;

/// Strip control characters, trim and cut to `max_chars`.
pub(crate) fn clean_chars(text: &str, max_chars: usize) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    cleaned.trim().chars().take(max_chars).collect()
}

fn sanitize_bounded(text: &str, max_chars: usize) -> String {
    clean_chars(text, max_chars)
}

/// A source/category name from an extension: own-namespace message references stay references
/// (resolved in the UI language at render), plain text is sanitized and capped; anything empty,
/// foreign or over the raw limit falls back to `fallback`.
pub(crate) fn ext_title(ns: &str, raw: &str, fallback: ChooserTitle) -> ChooserTitle {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > MAX_EXT_TITLE_RAW_BYTES {
        return fallback;
    }
    if gorca_i18n::ext::is_reference(raw) {
        if gorca_i18n::ext::restrict_to(raw, ns).is_empty() {
            return fallback;
        }
        let cleaned: String = raw
            .chars()
            .filter(|&c| matches!(c, '\u{1e}' | '\u{1f}') || !c.is_control())
            .collect();
        if cleaned.is_empty() {
            return fallback;
        }
        ChooserTitle::ExtMsg {
            ns: Arc::from(ns),
            text: Arc::from(cleaned),
        }
    } else {
        let text = clean_chars(raw, MAX_CHOOSER_TITLE_CHARS);
        if text.is_empty() {
            fallback
        } else {
            ChooserTitle::text(text, None)
        }
    }
}

fn map_action(action: ExtItemAction) -> ChooserAction {
    match action {
        ExtItemAction::Move => ChooserAction::Move,
        ExtItemAction::Activate => ChooserAction::Activate,
        ExtItemAction::CopyText => ChooserAction::CopyText,
        ExtItemAction::RunCommand => ChooserAction::RunCommand,
        ExtItemAction::ActivateSecondary => ChooserAction::ActivateSecondary,
        ExtItemAction::ExtEffect(id) => ChooserAction::ExtEffect(id),
        ExtItemAction::None => ChooserAction::None,
    }
}

impl ChooserSource for ExtChooserSource {
    fn title(&self) -> ChooserTitle {
        self.title.clone()
    }

    fn categories(&self) -> Arc<[Category]> {
        Arc::clone(&self.categories)
    }

    fn count(&self, _cat: usize, _filter: &FoldedFilter) -> Option<usize> {
        None
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        self.latest_gen.store(generation, Ordering::Release);
        self.counters.requests.fetch_add(1, Ordering::Relaxed);
        let category = u32::try_from(cat).unwrap_or(u32::MAX);
        let start = u32::try_from(range.start).unwrap_or(u32::MAX);
        let end = u32::try_from(range.end).unwrap_or(u32::MAX);
        let deadline_at = Instant::now().checked_add(self.deadline);
        let req = ExtPageRequest {
            ext: Arc::clone(&self.ext),
            source: Arc::clone(&self.source),
            category,
            range: start..end,
            filter,
            generation,
            deadline: self.deadline,
        };
        // The reply closure shares only the counters, generation and listener; it never owns
        // the source or the Reader.
        let shared = ReplyShared {
            latest_gen: Arc::clone(&self.latest_gen),
            actions: Arc::clone(&self.actions),
            counters: Arc::clone(&self.counters),
            ext: Arc::clone(&self.ext),
            source: Arc::clone(&self.source),
            out: out.clone(),
            generation,
            deadline_at,
        };
        shared.start(self.port.as_ref(), req);
        PageResult::Pending
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&item.key)
            .cloned()
            .unwrap_or_else(|| {
                let mut a: ActionList = smallvec_action();
                a.push(ChooserAction::Activate);
                a
            })
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        self.actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&item.key)
    }

    fn act(
        &mut self,
        item: &ChooserItem,
        _action: ChooserAction,
        secondary: bool,
    ) -> Vec<ChooserEffect> {
        let ItemKey::Opaque(key) = item.key else {
            return Vec::new();
        };
        if !self.validate(item) {
            return Vec::new();
        }
        if let Err(e) = self.port.act(ExtActRequest {
            ext: Arc::clone(&self.ext),
            source: Arc::clone(&self.source),
            key,
            secondary,
        }) {
            self.counters.actions_failed.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                ext = %self.ext,
                source = %self.source,
                error = e,
                "extension chooser action not delivered"
            );
            // The action was refused before reaching the extension (no live app slot or a
            // bounded queue was full): surface it instead of dropping it silently (SF-7).
            return vec![ChooserEffect::Speak(Arc::from(gorca_i18n::t(
                gorca_i18n::MsgId::ChooserSourceUnavailable,
            )))];
        }
        // Extension effects travel back through the host sink (BackgroundMsg::ChooserEffects);
        // the Reader never waits for the extension actor here.
        Vec::new()
    }
}

fn smallvec_action() -> ActionList {
    ActionList::new()
}

type ReplyGate = Arc<(Mutex<bool>, std::sync::Condvar)>;

/// Fire the deadline once unless the reply already won the gate.
fn fire_timer(shared: &ReplyShared, gate: &ReplyGate) {
    let (lock, _) = &**gate;
    let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if *done {
        return;
    }
    *done = true;
    drop(done);
    shared.timeout();
}

struct ReplyShared {
    latest_gen: Arc<AtomicU32>,
    actions: Arc<Mutex<HashMap<ItemKey, ActionList>>>,
    counters: Arc<ExtChooserCounters>,
    ext: Arc<str>,
    source: Arc<str>,
    out: ChooserOut,
    generation: u32,
    deadline_at: Option<Instant>,
}

impl ReplyShared {
    fn start(self, port: &dyn ExtChooserPort, req: ExtPageRequest) {
        let shared = Arc::new(self);
        let gate: ReplyGate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        {
            let shared = Arc::clone(&shared);
            let gate = Arc::clone(&gate);
            let reply: ExtReplySink = Box::new(move |reply| {
                let (lock, cv) = &*gate;
                let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
                if *done {
                    shared.counters.late_dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                *done = true;
                drop(done);
                cv.notify_all();
                shared.finish(reply);
            });
            port.request(req, reply);
        }
        let done = *gate.0.lock().unwrap_or_else(PoisonError::into_inner);
        if done {
            return;
        }
        let Some(deadline) = shared.deadline_at else {
            return;
        };
        let shared_for_timer = Arc::clone(&shared);
        let gate_for_timer = Arc::clone(&gate);
        let shared_on_fail = Arc::clone(&shared);
        // Inside the Reader's runtime the deadline is one tokio timer task (no OS thread per
        // page request); outside one (tests, plain callers) a bounded timer thread waits on the
        // gate. A timer that cannot be armed answers Timeout immediately rather than leaving the
        // chooser Pending for good (SF-7).
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                fire_timer(&shared_for_timer, &gate_for_timer);
            });
            drop(task);
            return;
        }
        #[allow(clippy::disallowed_methods)]
        let spawned = std::thread::Builder::new()
            .name("ext-chooser-deadline".to_owned())
            .spawn(move || {
                let (lock, cv) = &*gate_for_timer;
                let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
                while !*done {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait = deadline.saturating_duration_since(now);
                    let (guard, _) = cv
                        .wait_timeout(done, wait)
                        .unwrap_or_else(PoisonError::into_inner);
                    done = guard;
                }
                if *done {
                    return;
                }
                *done = true;
                drop(done);
                shared_for_timer.timeout();
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "chooser deadline timer could not be armed; timing out");
            fire_timer(&shared_on_fail, &gate);
        }
    }

    fn timeout(&self) {
        self.counters.timeouts.fetch_add(1, Ordering::Relaxed);
        self.counters.late_dropped.fetch_add(1, Ordering::Relaxed);
        if self.latest_gen.load(Ordering::Acquire) != self.generation {
            self.counters.stale_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.out.reply(self.generation, Err(PageError::Timeout));
    }

    fn finish(&self, reply: ExtPageReply) {
        if self.latest_gen.load(Ordering::Acquire) != self.generation {
            self.counters.stale_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let late = self.deadline_at.is_some_and(|at| Instant::now() >= at);
        if late {
            self.counters.timeouts.fetch_add(1, Ordering::Relaxed);
            self.counters.late_dropped.fetch_add(1, Ordering::Relaxed);
            self.out.reply(self.generation, Err(PageError::Timeout));
            return;
        }
        match reply {
            ExtPageReply::Unavailable(reason) => {
                tracing::debug!(ext = %self.ext, source = %self.source, reason = %reason, "extension chooser source unavailable");
                self.counters.unavailable.fetch_add(1, Ordering::Relaxed);
                self.out.reply(self.generation, Err(PageError::Unavailable));
            }
            ExtPageReply::Page(raw) => {
                let converted = convert_raw(raw, &self.counters);
                match converted {
                    Ok((page, acts)) => {
                        self.counters.pages.fetch_add(1, Ordering::Relaxed);
                        self.actions
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .extend(acts);
                        self.out.reply(self.generation, Ok(page));
                    }
                    Err(e) => self.out.reply(self.generation, Err(e)),
                }
            }
        }
    }
}

fn convert_raw(
    raw: ExtPage,
    counters: &Arc<ExtChooserCounters>,
) -> Result<(Page, Vec<(ItemKey, ActionList)>), PageError> {
    if raw.items.len() > MAX_EXT_PAGE_ITEMS {
        counters.malformed_pages.fetch_add(1, Ordering::Relaxed);
        return Err(PageError::Malformed);
    }
    let mut bytes = 0usize;
    for item in &raw.items {
        bytes = bytes
            .saturating_add(item.label.len())
            .saturating_add(item.detail.as_deref().map_or(0, str::len))
            .saturating_add(item.lang.as_deref().map_or(0, str::len));
    }
    if bytes > MAX_EXT_PAGE_BYTES {
        counters.malformed_pages.fetch_add(1, Ordering::Relaxed);
        return Err(PageError::Malformed);
    }
    let mut items = Vec::with_capacity(raw.items.len());
    let mut actions = Vec::with_capacity(raw.items.len());
    for raw_item in raw.items {
        let label = sanitize_bounded(&raw_item.label, MAX_EXT_PAGE_LABEL_CHARS);
        let detail = raw_item
            .detail
            .as_deref()
            .map(|d| sanitize_bounded(d, MAX_EXT_PAGE_DETAIL_CHARS));
        let lang = raw_item
            .lang
            .as_deref()
            .map(|l| sanitize_bounded(l, MAX_EXT_PAGE_LANG_CHARS))
            .filter(|l| !l.is_empty())
            .map(Arc::<str>::from);
        let key = ItemKey::Opaque(raw_item.key);
        let state = ItemState {
            visited: raw_item.state.visited,
            checked: raw_item.state.checked,
            expanded: raw_item.state.expanded,
            selected: raw_item.state.selected,
            current: raw_item.state.current,
            secret_stripped: raw_item.state.secret_stripped,
        };
        let mut item = ChooserItem::new(Arc::<str>::from(label), key).with_state(state);
        if let Some(d) = detail {
            item = item.with_detail(Arc::from(d));
        }
        if let Some(l) = lang {
            item = item.with_lang(l);
        }
        if let Some(level) = raw_item.level {
            item = item.with_level(level);
        }
        let acts: ActionList = if raw_item.actions.is_empty() {
            [ChooserAction::Activate].into_iter().collect()
        } else {
            raw_item.actions.iter().copied().map(map_action).collect()
        };
        actions.push((key, acts));
        items.push(item);
    }
    Ok((
        Page {
            items: items.into(),
            total: raw.total,
            more: raw.more,
        },
        actions,
    ))
}

/// Production host port: routes page requests and actions to an active slot of the extension
/// through the bounded worker queue. It never runs extension code on the caller's thread.
pub(crate) struct HostChooserPort {
    ext: Arc<str>,
    apps: Arc<RwLock<HashMap<AppId, Arc<AppExts>>>>,
    tx: SyncSender<Job>,
}

impl HostChooserPort {
    pub(crate) fn new(
        ext: Arc<str>,
        apps: Arc<RwLock<HashMap<AppId, Arc<AppExts>>>>,
        tx: SyncSender<Job>,
    ) -> Self {
        Self { ext, apps, tx }
    }

    /// The live slot this source talks to: deterministic by application id (sorted) and then
    /// manifest order, never HashMap iteration order.
    fn find_slot(&self) -> Option<Arc<crate::Slot>> {
        let apps = self.apps.read().unwrap_or_else(PoisonError::into_inner);
        let mut ids: Vec<AppId> = apps.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(ae) = apps.get(&id) else { continue };
            if let Some(slot) = ae
                .slots()
                .iter()
                .find(|s| s.name() == &*self.ext && s.health() == crate::InstanceHealth::Active)
            {
                return Some(Arc::clone(slot));
            }
        }
        None
    }
}

impl ExtChooserPort for HostChooserPort {
    fn request(&self, req: ExtPageRequest, reply: ExtReplySink) {
        let Some(slot) = self.find_slot() else {
            reply(ExtPageReply::Unavailable(
                "no live application for the extension".to_owned(),
            ));
            return;
        };
        let deadline_ms = u32::try_from(req.deadline.as_millis()).unwrap_or(250);
        let api_req = api::ListPageRequest {
            source: req.source.to_string(),
            category: req.category,
            start: req.range.start,
            end: req.range.end,
            filter: req.filter.as_str().to_owned(),
            generation: req.generation,
            deadline_ms,
        };
        let job = Job::ChooserPage {
            slot,
            req: api_req,
            reply,
        };
        if let Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) =
            self.tx.try_send(job)
            && let Job::ChooserPage { reply, .. } = job
        {
            reply(ExtPageReply::Unavailable(
                "extension worker queue is full".to_owned(),
            ));
        }
    }

    fn act(&self, req: ExtActRequest) -> Result<(), &'static str> {
        let Some(slot) = self.find_slot() else {
            return Err("no live application for the extension");
        };
        let api_req = api::ListActRequest {
            source: req.source.to_string(),
            key: req.key,
            secondary: req.secondary,
        };
        match self.tx.try_send(Job::ChooserAct { slot, req: api_req }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                Err("extension worker queue is full")
            }
        }
    }
}

/// Convert an extension chooser reply into the core raw page shape.
pub(crate) fn api_page_to_core(reply: api::ListPageReply) -> ExtPageReply {
    match reply {
        api::ListPageReply::Unavailable(reason) => ExtPageReply::Unavailable(reason),
        api::ListPageReply::Page(page) => ExtPageReply::Page(ExtPage {
            items: page
                .items
                .into_iter()
                .map(|i| ExtItem {
                    label: i.label,
                    detail: i.detail,
                    lang: i.lang,
                    key: i.key,
                    level: i.level,
                    state: ExtItemState {
                        visited: i.state.visited,
                        checked: i.state.checked,
                        expanded: i.state.expanded,
                        selected: i.state.selected,
                        current: i.state.current,
                        secret_stripped: i.state.secret_stripped,
                    },
                    actions: i
                        .actions
                        .into_iter()
                        .map(|a| match a {
                            api::ListItemAction::Move => ExtItemAction::Move,
                            api::ListItemAction::Activate => ExtItemAction::Activate,
                            api::ListItemAction::CopyText => ExtItemAction::CopyText,
                            api::ListItemAction::RunCommand => ExtItemAction::RunCommand,
                            api::ListItemAction::ActivateSecondary => {
                                ExtItemAction::ActivateSecondary
                            }
                            api::ListItemAction::ExtEffect(id) => ExtItemAction::ExtEffect(id),
                            api::ListItemAction::None => ExtItemAction::None,
                        })
                        .collect(),
                })
                .collect(),
            total: page.total.and_then(|t| usize::try_from(t).ok()),
            more: page.more,
        }),
    }
}

/// Convert extension effects into the core effect values the Reader executes.
pub(crate) fn api_effects_to_core(effects: Vec<api::ListEffect>) -> Vec<ChooserEffect> {
    effects
        .into_iter()
        .map(|e| match e {
            api::ListEffect::MoveTo { app, window } => ChooserEffect::MoveTo {
                app: app.into(),
                window: window.and_then(crate::convert::key_from_ext),
            },
            api::ListEffect::CopyText(text) => ChooserEffect::CopyText(text.into()),
            api::ListEffect::Speak(text) => ChooserEffect::Speak(text.into()),
        })
        .collect()
}

/// Test/fake extension actor: records requests and lets the test answer them later.
#[cfg(test)]
pub(crate) struct FakeHost {
    requests: Mutex<Vec<(ExtPageRequest, ExtReplySink)>>,
    fail_act: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl FakeHost {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            fail_act: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(crate) fn fail_act(&self) {
        self.fail_act.store(true, Ordering::Relaxed);
    }

    pub(crate) fn take(&self) -> Option<(ExtPageRequest, ExtReplySink)> {
        let mut reqs = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        if reqs.is_empty() {
            None
        } else {
            Some(reqs.remove(0))
        }
    }
}

#[cfg(test)]
impl ExtChooserPort for FakeHost {
    fn request(&self, req: ExtPageRequest, reply: ExtReplySink) {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((req, reply));
    }

    fn act(&self, _req: ExtActRequest) -> Result<(), &'static str> {
        if self.fail_act.load(Ordering::Relaxed) {
            Err("scripted action failure")
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_core::ChooserId;
    use gorca_core::chooser::ChooserPageListener;
    use gorca_core::chooser::types::{CatId, ChooserPageMsg};
    use gorca_i18n::MsgId as M;

    #[derive(Default)]
    struct Collector {
        msgs: Mutex<Vec<ChooserPageMsg>>,
    }

    impl ChooserPageListener for Collector {
        fn page(&self, msg: ChooserPageMsg) {
            self.msgs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(msg);
        }
    }

    impl Collector {
        fn take(&self) -> Vec<ChooserPageMsg> {
            std::mem::take(&mut *self.msgs.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    fn source(host: Arc<FakeHost>, deadline: Duration) -> ExtChooserSource {
        ExtChooserSource::new(
            "ext-test",
            "items",
            ChooserTitle::Catalog(M::ChooserTitleCommandList),
            vec![Category::new(
                CatId(0),
                ChooserTitle::Catalog(M::ChooserCategoryHistory),
            )],
            host,
        )
        .with_deadline(deadline)
    }

    fn item(label: &str, key: u64) -> gorca_core::chooser::ext::ExtItem {
        gorca_core::chooser::ext::ExtItem {
            label: label.to_owned(),
            detail: Some("detail".to_owned()),
            lang: None,
            key,
            level: Some(2),
            state: gorca_core::chooser::ext::ExtItemState::default(),
            actions: vec![ExtItemAction::Activate, ExtItemAction::ExtEffect(7)],
        }
    }

    #[test]
    fn request_carries_the_contract_fields_and_a_page_reply_is_converted() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_secs(5));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 4, Some(collector.clone()));
        let r = src.page(2, 64..128, FoldedFilter::new("qu"), 9, &out);
        assert_eq!(r, PageResult::Pending);
        let Some((req, reply)) = host.take() else {
            panic!("request expected")
        };
        assert_eq!(req.ext.as_ref(), "ext-test");
        assert_eq!(req.source.as_ref(), "items");
        assert_eq!(req.category, 2);
        assert_eq!(req.range, 64..128);
        assert_eq!(req.filter.as_str(), "qu");
        assert_eq!(req.generation, 9);
        assert_eq!(req.deadline, Duration::from_secs(5));
        reply(ExtPageReply::Page(ExtPage {
            items: vec![item("First\nitem", 10), item("Second", 11)],
            total: Some(2),
            more: false,
        }));
        let msgs = collector.take();
        assert_eq!(msgs.len(), 1);
        let msg = &msgs[0];
        assert_eq!((msg.id, msg.generation, msg.req), (ChooserId(1), 9, 4));
        let Ok(page) = &msg.result else {
            panic!("page expected: {:?}", msg.result)
        };
        assert_eq!(page.items[0].label.as_ref(), "Firstitem");
        assert_eq!(page.total, Some(2));
        let item0 = &page.items[0];
        assert_eq!(
            src.actions(item0).as_slice(),
            [ChooserAction::Activate, ChooserAction::ExtEffect(7)]
        );
        assert!(src.validate(item0));
        assert_eq!(src.counters().pages.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn extension_titles_are_bounded_sanitized_and_resolved_in_their_namespace() {
        gorca_i18n::ext::register("titles-a", gorca_i18n::Lang::En, "title = notifications\n");
        let fallback = ChooserTitle::text("fallback", None);
        let own = ext_title(
            "titles-a",
            &gorca_i18n::ext::encode("titles-a", "title", &[]),
            fallback.clone(),
        );
        assert!(matches!(own, ChooserTitle::ExtMsg { .. }));
        assert_eq!(own.rendered(gorca_i18n::Lang::En).as_ref(), "notifications");
        // A reference into another namespace never renders.
        let foreign = ext_title(
            "titles-a",
            &gorca_i18n::ext::encode("titles-b", "title", &[]),
            fallback.clone(),
        );
        assert_eq!(foreign, fallback, "a foreign reference falls back");
        // Plain text: controls stripped, trimmed, clipped.
        let dirty = format!("  a\u{7}b\n{}\u{1b}", "x".repeat(600));
        let plain = ext_title("titles-a", &dirty, fallback.clone());
        let rendered = plain.rendered(gorca_i18n::Lang::En);
        assert_eq!(rendered.chars().count(), MAX_CHOOSER_TITLE_CHARS);
        assert!(rendered.starts_with("abx"));
        assert!(!rendered.chars().any(char::is_control));
        // Empty and oversized raw titles fall back.
        assert_eq!(ext_title("titles-a", "   ", fallback.clone()), fallback);
        let huge = "y".repeat(MAX_EXT_TITLE_RAW_BYTES + 1);
        assert_eq!(ext_title("titles-a", &huge, fallback.clone()), fallback);
        // Own-namespace references with controls in their arguments are cleaned.
        let evil = format!(
            "{}\u{7}",
            gorca_i18n::ext::encode("titles-a", "title", &[("n", "x")])
        );
        let cleaned = ext_title("titles-a", &evil, fallback);
        assert_eq!(
            cleaned.rendered(gorca_i18n::Lang::En).as_ref(),
            "notifications"
        );
    }

    #[test]
    fn page_labels_and_details_are_capped_and_controls_stripped() {
        let counters = Arc::new(ExtChooserCounters::default());
        let long_label = format!("\u{7}{}x", "L".repeat(MAX_EXT_PAGE_LABEL_CHARS + 20));
        let long_detail = "D".repeat(MAX_EXT_PAGE_DETAIL_CHARS + 20);
        let raw = ExtPage {
            items: vec![ExtItem {
                key: 1,
                label: long_label,
                detail: Some(long_detail),
                lang: Some("x".repeat(MAX_EXT_PAGE_LANG_CHARS + 10)),
                level: None,
                state: ExtItemState::default(),
                actions: Vec::new(),
            }],
            total: Some(1),
            more: false,
        };
        let (page, _) = convert_raw(raw, &counters).expect("page");
        let item = &page.items[0];
        assert_eq!(item.label.chars().count(), MAX_EXT_PAGE_LABEL_CHARS);
        assert!(item.label.starts_with('L'));
        assert_eq!(
            item.detail.as_deref().map(|d| d.chars().count()),
            Some(MAX_EXT_PAGE_DETAIL_CHARS)
        );
        assert_eq!(
            item.lang.as_deref().map(|l| l.chars().count()),
            Some(MAX_EXT_PAGE_LANG_CHARS)
        );
    }

    #[test]
    fn late_page_is_dropped_and_timeout_is_reported() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_millis(10));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
        let _ = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
        let Some((_, reply)) = host.take() else {
            panic!("request expected")
        };
        #[allow(clippy::disallowed_methods)] // a bounded wait for the timer thread in a unit test
        std::thread::sleep(Duration::from_millis(35));
        let msgs = collector.take();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].result, Err(PageError::Timeout));
        // The actor finally answers: ignored, counted late.
        reply(ExtPageReply::Page(ExtPage {
            items: vec![item("late", 1)],
            total: Some(1),
            more: false,
        }));
        assert!(collector.take().is_empty());
        let c = src.counters();
        assert!(c.timeouts.load(Ordering::Relaxed) >= 1);
        assert!(c.late_dropped.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn a_stale_generation_reply_is_dropped() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_secs(5));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
        let _ = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
        let Some((_, old_reply)) = host.take() else {
            panic!("request expected")
        };
        let _ = src.page(0, 0..64, FoldedFilter::new("a"), 2, &out);
        old_reply(ExtPageReply::Page(ExtPage {
            items: vec![item("old", 1)],
            total: Some(1),
            more: false,
        }));
        assert!(collector.take().is_empty());
        assert!(src.counters().stale_dropped.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn crash_reports_unavailable() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_secs(5));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
        let _ = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
        let Some((_, reply)) = host.take() else {
            panic!("request expected")
        };
        reply(ExtPageReply::Unavailable("trap".to_owned()));
        let msgs = collector.take();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].result, Err(PageError::Unavailable));
        assert_eq!(src.counters().unavailable.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_page_over_64_items_or_32_kib_is_malformed() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_secs(5));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
        let _ = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
        let Some((_, reply)) = host.take() else {
            panic!("request expected")
        };
        let many: Vec<_> = (0..65).map(|i| item(&format!("i{i}"), i)).collect();
        reply(ExtPageReply::Page(ExtPage {
            items: many,
            total: None,
            more: false,
        }));
        let msgs = collector.take();
        assert_eq!(msgs[0].result, Err(PageError::Malformed));
        assert_eq!(src.counters().malformed_pages.load(Ordering::Relaxed), 1);

        let _ = src.page(0, 0..64, FoldedFilter::default(), 3, &out);
        let Some((_, reply)) = host.take() else {
            panic!("request expected")
        };
        let big = "x".repeat(MAX_EXT_PAGE_BYTES + 1);
        reply(ExtPageReply::Page(ExtPage {
            items: vec![gorca_core::chooser::ext::ExtItem {
                label: big,
                detail: None,
                lang: None,
                key: 1,
                level: None,
                state: gorca_core::chooser::ext::ExtItemState::default(),
                actions: Vec::new(),
            }],
            total: Some(1),
            more: false,
        }));
        let msgs = collector.take();
        assert_eq!(msgs[0].result, Err(PageError::Malformed));
        assert_eq!(src.counters().malformed_pages.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_dropped_action_is_counted_and_logged_as_a_diagnostic() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_secs(5));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
        let _ = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
        let Some((_, reply)) = host.take() else {
            panic!("request expected")
        };
        reply(ExtPageReply::Page(ExtPage {
            items: vec![item("row", 7)],
            total: Some(1),
            more: false,
        }));
        let Ok(page) = &collector.take()[0].result else {
            panic!("page expected")
        };
        let row = page.items[0].clone();
        host.fail_act();
        let fx = src.act(&row, ChooserAction::Activate, false);
        assert!(
            matches!(fx.as_slice(), [ChooserEffect::Speak(t)] if !t.is_empty()),
            "a refused action speaks the source-unavailable diagnostic: {fx:?}"
        );
        assert_eq!(src.counters().actions_failed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn host_port_act_without_a_live_application_reports_an_error() {
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let port = HostChooserPort::new(
            Arc::from("ext-test"),
            Arc::new(RwLock::new(HashMap::new())),
            tx,
        );
        let err = port
            .act(ExtActRequest {
                ext: Arc::from("ext-test"),
                source: Arc::from("items"),
                key: 1,
                secondary: false,
            })
            .expect_err("no app slot");
        assert!(err.contains("no live application"));
    }

    #[tokio::test]
    async fn the_deadline_uses_a_tokio_timer_inside_a_runtime() {
        let host = FakeHost::new();
        let mut src = source(Arc::clone(&host), Duration::from_millis(10));
        let collector = Arc::new(Collector::default());
        let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
        let _ = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
        let _request = host.take().expect("request expected");
        tokio::time::sleep(Duration::from_millis(40)).await;
        let msgs = collector.take();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].result, Err(PageError::Timeout));
        assert!(src.counters().timeouts.load(Ordering::Relaxed) >= 1);
    }
}
