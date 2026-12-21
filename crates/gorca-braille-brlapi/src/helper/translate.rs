// SPDX-License-Identifier: GPL-3.0-or-later
//! Translation worker: owns liblouis, validates table overrides, translates with a bounded LRU
//! cache and latest-wins job slots (ADR-0009 sections 5.2 and 8.2).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use gorca_braille::config::{ComputerBraille, EffectiveDots};
use gorca_braille::present::{LangTag, StyleHint};
use gorca_braille::proto::{HelperNotice, LibVer};
use gorca_braille::tables::{SourceKind, TableOverride, TablePolicy, validate_table_name};
use gorca_braille::translate::{
    TranslateError, TranslateFlags, TranslateJob, TranslateOut, Translator, translate_presentation,
};

use super::louis::{LoadError, Louis};
use super::{Event, TranslateRequest, ValidateRequest, WorkerEvent, bounded_str};

/// Maximum cached translation entries (ADR-0009 section 5.2).
pub const CACHE_MAX_ENTRIES: usize = 256;
/// Maximum total cached output cells (ADR-0009 section 5.2).
pub const CACHE_MAX_CELLS: usize = 64 * 1024;
/// Wire limit for library version strings.
const MAX_LIBVER_LEN: usize = 64;

/// Cache key `(table, flags, text)` plus the cursor only when it can change translation
/// (`compbrlAtCursor`). For other flags `cursorPos` only affects the output cursor field, which
/// `translate_presentation` derives from `outputPos` anyway.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct CacheKey {
    table: String,
    flags: u32,
    text: Arc<str>,
    cursor: Option<u32>,
}

impl CacheKey {
    fn from_job(job: &TranslateJob) -> CacheKey {
        let cursor = if job.flags.contains(TranslateFlags::COMPBRL_AT_CURSOR) {
            job.cursor
        } else {
            None
        };
        CacheKey {
            table: job.table.to_string(),
            flags: job.flags.bits(),
            text: job.text.clone(),
            cursor,
        }
    }
}

#[derive(Debug)]
struct CacheEntry {
    key: CacheKey,
    out: TranslateOut,
    cells: usize,
}

/// Bounded LRU of translation outputs (256 entries, <= 64k cells).
#[derive(Debug, Default)]
pub struct TranslateCache {
    entries: Vec<CacheEntry>,
    total_cells: usize,
    hits: u64,
    misses: u64,
}

#[allow(
    dead_code,
    reason = "cache size and hit counters are used by tests and diagnostics"
)]
impl TranslateCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> TranslateCache {
        TranslateCache::default()
    }

    /// Drop all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_cells = 0;
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total cached cells.
    #[must_use]
    pub fn total_cells(&self) -> usize {
        self.total_cells
    }

    /// Cache hits since creation.
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Cache misses since creation.
    #[must_use]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// Look up a job, promoting the hit to most-recent.
    pub fn get(&mut self, job: &TranslateJob) -> Option<TranslateOut> {
        let key = CacheKey::from_job(job);
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            let entry = self.entries.remove(pos);
            let out = entry.out.clone();
            self.entries.push(entry);
            self.hits = self.hits.saturating_add(1);
            Some(out)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Insert a translation output, evicting least-recently used entries as needed.
    pub fn insert(&mut self, job: &TranslateJob, out: TranslateOut) {
        let key = CacheKey::from_job(job);
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            let old = self.entries.remove(pos);
            self.total_cells = self.total_cells.saturating_sub(old.cells);
        }
        let cells = out.cells.len();
        if cells > CACHE_MAX_CELLS {
            return;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= CACHE_MAX_ENTRIES
                || self.total_cells.saturating_add(cells) > CACHE_MAX_CELLS)
        {
            let old = self.entries.remove(0);
            self.total_cells = self.total_cells.saturating_sub(old.cells);
        }
        self.total_cells = self.total_cells.saturating_add(cells);
        self.entries.push(CacheEntry { key, out, cells });
    }
}

struct CachingTranslator<'a> {
    louis: &'a Louis,
    cache: RefCell<&'a mut TranslateCache>,
}

impl Translator for CachingTranslator<'_> {
    fn translate(&self, job: &TranslateJob) -> Result<TranslateOut, TranslateError> {
        if let Some(out) = self.cache.borrow_mut().get(job) {
            return Ok(out);
        }
        let out = self
            .louis
            .translate(&job.table, &job.text, job.flags.bits(), job.cursor)?;
        self.cache.borrow_mut().insert(job, out.clone());
        Ok(out)
    }

    fn check_table(&self, table: &str) -> bool {
        self.louis.check_table(table)
    }
}

#[derive(Default)]
struct InboxState {
    load: bool,
    validate: Option<ValidateRequest>,
    translate: Option<TranslateRequest>,
    shutdown: bool,
}

struct Inbox {
    state: Mutex<InboxState>,
    cv: Condvar,
}

/// Handle to the translation worker thread.
pub struct TranslationWorker {
    inbox: Arc<Inbox>,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TranslationWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranslationWorker")
            .field("running", &self.join.is_some())
            .finish_non_exhaustive()
    }
}

impl TranslationWorker {
    /// Spawn the worker; it loads liblouis immediately and reports `WorkerEvent::Libs`.
    pub fn spawn(events: Sender<Event>) -> TranslationWorker {
        let inbox = Arc::new(Inbox {
            state: Mutex::new(InboxState {
                load: false,
                validate: None,
                translate: None,
                shutdown: false,
            }),
            cv: Condvar::new(),
        });
        let thread_inbox = Arc::clone(&inbox);
        let join = thread::Builder::new()
            .name("gorca-brl-louis".to_owned())
            .spawn(move || run_worker(&thread_inbox, &events));
        let join = join.ok();
        TranslationWorker { inbox, join }
    }

    /// Ask the worker to (re)load liblouis and report the result.
    pub fn request_load(&self) {
        if let Ok(mut state) = self.inbox.state.lock() {
            state.load = true;
            self.inbox.cv.notify_one();
        }
    }

    /// Queue table override validation (older pending validation is superseded).
    pub fn post_validate(&self, req: ValidateRequest) {
        if let Ok(mut state) = self.inbox.state.lock() {
            state.validate = Some(req);
            self.inbox.cv.notify_one();
        }
    }

    /// Queue a translation (latest wins; older pending translation is dropped).
    pub fn post_translate(&self, req: TranslateRequest) {
        if let Ok(mut state) = self.inbox.state.lock() {
            state.translate = Some(req);
            self.inbox.cv.notify_one();
        }
    }

    /// Stop the worker and join it.
    pub fn shutdown(&mut self) {
        if let Ok(mut state) = self.inbox.state.lock() {
            state.shutdown = true;
            self.inbox.cv.notify_all();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for TranslationWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn loaded_event(louis: &Louis) -> WorkerEvent {
    WorkerEvent::Libs {
        libver: Some(LibVer::new(bounded_str(
            louis.version().as_bytes(),
            MAX_LIBVER_LEN,
        ))),
        status: Ok(()),
    }
}

fn load_error_event(err: &LoadError) -> WorkerEvent {
    WorkerEvent::Libs {
        libver: None,
        status: Err(err.reason()),
    }
}

fn run_worker(inbox: &Inbox, events: &Sender<Event>) {
    let mut translator = match Louis::load() {
        Ok(louis) => {
            let event = loaded_event(&louis);
            let _ = events.send(Event::Worker(event));
            Some(louis)
        }
        Err(err) => {
            let _ = events.send(Event::Worker(load_error_event(&err)));
            None
        }
    };
    let mut cache = TranslateCache::new();
    let mut cache_generation = 0_u64;
    let mut working = TableOverride::auto();
    let mut bad_notified: BTreeSet<String> = BTreeSet::new();

    loop {
        let (load, validate, translate) = {
            let Ok(mut state) = inbox.state.lock() else {
                break;
            };
            loop {
                if state.shutdown {
                    return;
                }
                if state.load || state.validate.is_some() || state.translate.is_some() {
                    let load = std::mem::take(&mut state.load);
                    let validate = state.validate.take();
                    let translate = state.translate.take();
                    break (load, validate, translate);
                }
                let Ok(next) = inbox.cv.wait(state) else {
                    return;
                };
                state = next;
            }
        };

        if load {
            let result = match translator {
                Some(ref existing) => loaded_event(existing),
                None => match Louis::load() {
                    Ok(louis) => {
                        let event = loaded_event(&louis);
                        translator = Some(louis);
                        event
                    }
                    Err(err) => load_error_event(&err),
                },
            };
            let _ = events.send(Event::Worker(result));
        }

        if let Some(req) = validate {
            let event = handle_validate(
                translator.as_ref(),
                &mut cache,
                &mut cache_generation,
                &mut working,
                &mut bad_notified,
                req,
            );
            let _ = events.send(Event::Worker(event));
        }

        if let Some(req) = translate {
            if req.cache_generation != cache_generation {
                cache.clear();
                cache_generation = req.cache_generation;
            }
            let translated = match translator.as_ref() {
                Some(louis) => {
                    let caching = CachingTranslator {
                        louis,
                        cache: RefCell::new(&mut cache),
                    };
                    translate_presentation(
                        &req.presentation,
                        &caching,
                        &req.policy,
                        SourceKind::Prose,
                    )
                }
                None => empty_presentation(&req.presentation),
            };
            let _ = events.send(Event::Worker(WorkerEvent::Translated {
                seq: req.seq,
                translated,
            }));
        }
    }
}

fn handle_validate(
    translator: Option<&Louis>,
    cache: &mut TranslateCache,
    cache_generation: &mut u64,
    working: &mut TableOverride,
    bad_notified: &mut BTreeSet<String>,
    req: ValidateRequest,
) -> WorkerEvent {
    if req.cache_generation != *cache_generation {
        cache.clear();
        *cache_generation = req.cache_generation;
    }
    let mut accepted = TableOverride::auto();
    let mut notices = Vec::new();
    let Some(louis) = translator else {
        return WorkerEvent::Validated {
            generation: req.generation,
            accepted: req.requested,
            notices,
            cache_generation: *cache_generation,
        };
    };
    for (lang, table) in req.requested.entries() {
        if validate_table_name(table) && louis.check_table(table) {
            let _ = accepted.put(lang, table);
            continue;
        }
        let lang_tag = LangTag::parse(lang).unwrap_or_else(|| req.ui_lang.clone());
        let fallback_entry = working
            .entries()
            .get(lang)
            .cloned()
            .or_else(|| working.lookup(&lang_tag).map(str::to_owned));
        let fallback = if let Some(prev) = fallback_entry.clone() {
            let _ = accepted.put(lang, &prev);
            prev
        } else {
            let policy = TablePolicy {
                ui_lang: req.ui_lang.clone(),
                overrides: accepted.entries().clone(),
                computer: ComputerBraille::Never,
                dots: EffectiveDots::Eight,
            };
            policy
                .resolve(&lang_tag, StyleHint::Literary, SourceKind::Prose)
                .table
        };
        if bad_notified.insert(table.clone()) {
            notices.push(HelperNotice::TableFallback {
                requested: table.clone(),
                fallback,
            });
        }
    }
    *working = accepted.clone();
    WorkerEvent::Validated {
        generation: req.generation,
        accepted,
        notices,
        cache_generation: *cache_generation,
    }
}

fn empty_presentation(
    presentation: &gorca_braille::BraillePresentation,
) -> gorca_braille::translate::TranslatedPresentation {
    gorca_braille::translate::TranslatedPresentation {
        id: presentation.id,
        epoch: presentation.epoch,
        kind: presentation.kind,
        regions: presentation
            .regions
            .iter()
            .map(|r| gorca_braille::translate::TranslatedRegion::empty(r.join))
            .collect(),
        cursor: presentation.cursor,
        selection: presentation.selection,
        withheld: presentation.withheld,
        flash: presentation.flash,
        ui_lang: presentation.ui_lang.clone(),
        stats: gorca_braille::translate::TranslateStats::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(table: &str, text: &str) -> TranslateJob {
        TranslateJob::new(table, text)
    }

    #[test]
    fn cache_evicts_by_entries_and_cells() {
        let mut cache = TranslateCache::new();
        for i in 0..300_u32 {
            let j = job("en-us-g1.ctb", &format!("line {i}"));
            cache.insert(
                &j,
                TranslateOut {
                    cells: vec![gorca_braille::Cell(1)],
                    ..TranslateOut::default()
                },
            );
        }
        assert_eq!(cache.len(), CACHE_MAX_ENTRIES);
        assert_eq!(cache.total_cells(), CACHE_MAX_ENTRIES);
        // Oldest entry was evicted; newest hits.
        let oldest = job("en-us-g1.ctb", "line 0");
        assert!(cache.get(&oldest).is_none());
        let newest = job("en-us-g1.ctb", "line 299");
        assert!(cache.get(&newest).is_some());
    }

    #[test]
    fn cache_respects_cell_cap() {
        let mut cache = TranslateCache::new();
        for i in 0..5_u32 {
            let j = job("en-us-g2.ctb", &format!("big {i}"));
            cache.insert(
                &j,
                TranslateOut {
                    cells: vec![gorca_braille::Cell(1); 20_000],
                    ..TranslateOut::default()
                },
            );
        }
        assert!(cache.total_cells() <= CACHE_MAX_CELLS);
        assert_eq!(cache.len(), 3);
        // A single entry above the cap is not cached.
        let huge = job("en-us-g2.ctb", "huge");
        cache.insert(
            &huge,
            TranslateOut {
                cells: vec![gorca_braille::Cell(1); CACHE_MAX_CELLS + 1],
                ..TranslateOut::default()
            },
        );
        assert!(cache.get(&huge).is_none());
    }

    #[test]
    fn cache_key_includes_cursor_only_for_compbrl_at_cursor() {
        let mut cache = TranslateCache::new();
        let plain = job("en-us-g2.ctb", "the").with_cursor(Some(0));
        cache.insert(
            &plain,
            TranslateOut {
                cells: vec![gorca_braille::Cell(1)],
                ..TranslateOut::default()
            },
        );
        let plain_other = job("en-us-g2.ctb", "the").with_cursor(Some(1));
        assert!(cache.get(&plain_other).is_some());

        let comp = job("en-us-g2.ctb", "the")
            .with_flags(TranslateFlags::dots_io().with(TranslateFlags::COMPBRL_AT_CURSOR))
            .with_cursor(Some(0));
        cache.insert(
            &comp,
            TranslateOut {
                cells: vec![gorca_braille::Cell(2)],
                ..TranslateOut::default()
            },
        );
        let comp_other = job("en-us-g2.ctb", "the")
            .with_flags(TranslateFlags::dots_io().with(TranslateFlags::COMPBRL_AT_CURSOR))
            .with_cursor(Some(1));
        assert!(cache.get(&comp_other).is_none());
    }

    #[test]
    fn validate_keeps_previous_table_and_emits_once() {
        // No translator: accepted is the requested override verbatim.
        let mut cache = TranslateCache::new();
        let mut generation = 0_u64;
        let mut working = TableOverride::auto();
        let mut notified = BTreeSet::new();
        let mut requested = TableOverride::auto();
        requested.put("en", "en-us-g2.ctb");
        let event = handle_validate(
            None,
            &mut cache,
            &mut generation,
            &mut working,
            &mut notified,
            ValidateRequest {
                generation: 1,
                requested,
                ui_lang: LangTag::default(),
                cache_generation: 0,
                clear_cache: false,
            },
        );
        let WorkerEvent::Validated {
            accepted, notices, ..
        } = event
        else {
            return;
        };
        assert_eq!(
            accepted.entries().get("en").map(String::as_str),
            Some("en-us-g2.ctb")
        );
        assert!(notices.is_empty());
    }
}
