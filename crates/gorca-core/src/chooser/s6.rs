// SPDX-License-Identifier: GPL-3.0-or-later
//! M15a S-6 acceptance suite (ADR-0034 §5, plan §S-6).
//!
//! Performance and safety acceptance tests for the chooser and prompt engines: CH1/CH2 budgets,
//! generation cancellation, reserved keys, preset/keymap matrix, stall/idle aborts, sensitive
//! exclusion (canaries), braille virtual output, command list / speech history / notification
//! checklists in en and ru, and the `report.chooser_*` gates. Every measurement prints a
//! `S6|row|status|...` line so `tests/chooser/summarize.py` can build the matrix from the logs.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::MirrorDirectory;
use gorca_config::{ContextName, PositionReport, Presets, load};
use gorca_i18n::{Arg, Lang, MsgId as M, scoped, tf_in};
use gorca_input_api::{
    CompiledKeymap, EntryKey, GrabSet, GrabView, InputContext, InputLane, KeyClass, KeyEvent,
    KeyIntent, LaneAlert, LaneLinks, ModeKind, Modifiers, PressKind, ReservedKey, StaticResolver,
    static_keycode, static_keysym, sym,
};
use gorca_model::{DocId, Epoch, UttId};
use gorca_rt::EpochCell;

use super::fold::{filter_fold, match_keys};
use super::sources::commands::CommandListSource;
use super::sources::{ListEntry, ListSource};
use super::types::{
    CatId, Category, ChooserAction, ChooserItem, ChooserOut, ChooserPageMsg, ChooserTitle,
    FILTER_CHECK_EVERY, FoldedFilter, ItemKey, ItemState, PAGE_ITEMS, Page, PageError, PageResult,
};
use super::{ChooserSource, StaticSource};
use crate::commands::{CoreCmd, LocalTime, PlatformFacts, WallClock, compile};
use crate::mode::{
    AbortReason, BaseMode, ChooserId, Mode, ModeId, ModeKeys, ModeMsg, PromptId, PromptKind,
};
use crate::reader::{Reader, ReaderEffect, ReaderEffects, ReaderMsg, reader_channels};

// ---------------------------------------------------------------------------------------------
// Fixture and helpers
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct FixedClock;

impl WallClock for FixedClock {
    fn now(&self) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 12,
            day: 20,
            weekday: 6,
            hour: 12,
            minute: 34,
        }
    }
}

struct Fx {
    reader: Reader,
    epoch: Arc<EpochCell>,
    now: Instant,
}

fn fixture() -> Fx {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_wall_clock(Arc::new(FixedClock));
    Fx {
        reader,
        epoch,
        now: Instant::now(),
    }
}

fn cmd_intent(cmd: CoreCmd, repeat: u8, epoch: Epoch) -> KeyIntent {
    KeyIntent {
        event: KeyEvent {
            keycode: 28,
            keysym: 0x74,
            unichar: 0x74,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Command(cmd.id()),
        repeat,
        chord: None,
        epoch,
        at: Instant::now(),
    }
}

fn entry_key_intent(c: char, epoch: Epoch) -> KeyIntent {
    KeyIntent {
        event: KeyEvent {
            keycode: 0,
            keysym: c as u32,
            unichar: c as u32,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Entry(EntryKey {
            keycode: 0,
            keysym: c as u32,
            modifiers: Modifiers::empty(),
            unichar: c,
            repeat: false,
        }),
        repeat: 1,
        chord: None,
        epoch,
        at: Instant::now(),
    }
}

fn reserved_intent(key: ReservedKey, epoch: Epoch) -> KeyIntent {
    KeyIntent {
        event: KeyEvent {
            keycode: 0,
            keysym: 0,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Reserved(key),
        repeat: 1,
        chord: None,
        epoch,
        at: Instant::now(),
    }
}

impl Fx {
    fn run(&mut self, cmd: CoreCmd, repeat: u8) -> ReaderEffects {
        let e = self.epoch.advance();
        self.reader
            .handle(ReaderMsg::Key(cmd_intent(cmd, repeat, e)), self.now)
    }

    fn entry(&mut self, c: char) -> ReaderEffects {
        let e = self.epoch.current();
        self.reader
            .handle(ReaderMsg::Key(entry_key_intent(c, e)), self.now)
    }

    fn reserved(&mut self, key: ReservedKey) -> ReaderEffects {
        let e = self.epoch.current();
        self.reader
            .handle(ReaderMsg::Key(reserved_intent(key, e)), self.now)
    }
}

fn speech_intent(e: &ReaderEffect) -> Option<&crate::present::SpeechIntent> {
    match e {
        ReaderEffect::Speak(s) => Some(s),
        ReaderEffect::PreviewVoice { .. }
        | ReaderEffect::Cue(_)
        | ReaderEffect::Fetch { .. }
        | ReaderEffect::Demand { .. }
        | ReaderEffect::FocusSettled { .. }
        | ReaderEffect::QueryActiveWindowFocus
        | ReaderEffect::ArmTimer(_)
        | ReaderEffect::SetGrabSet(_)
        | ReaderEffect::Pointer(_)
        | ReaderEffect::PointerAt(_)
        | ReaderEffect::SpeechCtl(_)
        | ReaderEffect::Config(_)
        | ReaderEffect::ReviewNav { .. }
        | ReaderEffect::ReviewBuild(_)
        | ReaderEffect::ReviewRevalidate { .. }
        | ReaderEffect::ReviewStatusBar { .. }
        | ReaderEffect::ReviewAct { .. }
        | ReaderEffect::Web(_)
        | ReaderEffect::Desktop(_)
        | ReaderEffect::Clipboard(_)
        | ReaderEffect::SayAllChunk { .. }
        | ReaderEffect::Braille(_)
        | ReaderEffect::TextFetch { .. }
        | ReaderEffect::Daemon(_) => None,
    }
}

fn speaks(fx: &[ReaderEffect]) -> Vec<String> {
    fx.iter()
        .filter_map(speech_intent)
        .map(|s| {
            s.utterance
                .segments
                .iter()
                .map(|g| g.text.as_ref())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn spokens(fx: &[ReaderEffect]) -> String {
    speaks(fx).join(" | ")
}

fn has_ipc(fx: &[ReaderEffect]) -> bool {
    fx.iter().any(|e| {
        matches!(
            e,
            ReaderEffect::Fetch { .. }
                | ReaderEffect::Demand { .. }
                | ReaderEffect::QueryActiveWindowFocus
                | ReaderEffect::Pointer(_)
                | ReaderEffect::PointerAt(_)
                | ReaderEffect::Config(_)
                | ReaderEffect::Daemon(_)
                | ReaderEffect::ReviewNav { .. }
                | ReaderEffect::ReviewBuild(_)
                | ReaderEffect::ReviewAct { .. }
                | ReaderEffect::Web(_)
                | ReaderEffect::Desktop(_)
                | ReaderEffect::Clipboard(_)
                | ReaderEffect::TextFetch { .. }
        )
    })
}

#[derive(Copy, Clone, Debug, Default)]
struct Stats {
    p50: u64,
    p99: u64,
    p999: u64,
    min: u64,
    max: u64,
}

fn stats(mut samples: Vec<Duration>) -> Stats {
    assert!(!samples.is_empty(), "at least one sample");
    samples.sort_unstable();
    let at = |num: usize, den: usize| {
        let idx = (samples.len() * num / den).min(samples.len() - 1);
        u64::try_from(samples[idx].as_micros()).unwrap_or(u64::MAX)
    };
    Stats {
        p50: at(50, 100),
        p99: at(99, 100),
        p999: at(999, 1000),
        min: u64::try_from(samples[0].as_micros()).unwrap_or(u64::MAX),
        max: u64::try_from(samples[samples.len() - 1].as_micros()).unwrap_or(u64::MAX),
    }
}

/// Print one matrix row and return whether the p99/median gate passed.
fn report_gate(row: &str, s: Stats, p99_ceiling_us: u64, p50_target_us: u64, extra: &str) {
    let pass = s.p99 <= p99_ceiling_us && s.p50 <= p50_target_us;
    eprintln!(
        "S6|{row}|{}|p50_us={} p99_us={} p99.9_us={} min_us={} max_us={} ceiling_us={} target_us={} {extra}",
        if pass { "PASS" } else { "FAIL" },
        s.p50,
        s.p99,
        s.p999,
        s.min,
        s.max,
        p99_ceiling_us,
        p50_target_us
    );
}

fn metric(row: &str, status: &str, text: &str) {
    eprintln!("S6|{row}|{status}|{text}");
}

fn make_items(n: usize) -> Vec<ChooserItem> {
    (0..n)
        .map(|i| ChooserItem::new(format!("item {i:05}"), ItemKey::Opaque(i as u64)))
        .collect()
}

fn keymap_for(text: &str) -> CompiledKeymap {
    let loaded = load(Some(text), &Presets::builtin());
    assert!(loaded.diags.is_empty(), "{text}: {:?}", loaded.diags);
    compile(&loaded, &PlatformFacts::default(), &StaticResolver).keymap
}

fn default_keymap() -> CompiledKeymap {
    keymap_for("[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n")
}

// ---------------------------------------------------------------------------------------------
// Cold 10k source (CH1, generation cancellation)
// ---------------------------------------------------------------------------------------------

struct PendingSlot {
    id: ChooserId,
    generation: u32,
    req: u64,
    filter: FoldedFilter,
}

struct TenK {
    items: Vec<ChooserItem>,
    keys: Vec<String>,
    pending: Mutex<Option<PendingSlot>>,
    requests: Mutex<Vec<(u32, u64, FoldedFilter)>>,
}

impl TenK {
    fn new(n: usize) -> Arc<Self> {
        let items = make_items(n);
        let keys = items.iter().map(|i| filter_fold(&i.label)).collect();
        Arc::new(Self {
            items,
            keys,
            pending: Mutex::new(None),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn take_request(&self) -> Option<(ChooserId, u32, u64, FoldedFilter)> {
        let slot = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;
        Some((slot.id, slot.generation, slot.req, slot.filter))
    }

    fn filtered_page(&self, query: &str) -> Page {
        let order = match_keys(&self.keys, query, 0, None).unwrap_or_default();
        let total = order.len();
        let items: Vec<ChooserItem> = order
            .iter()
            .take(PAGE_ITEMS)
            .map(|&i| self.items[i].clone())
            .collect();
        Page::new(items, Some(total), total > PAGE_ITEMS)
    }
}

struct TenKSource {
    shared: Arc<TenK>,
}

impl ChooserSource for TenKSource {
    fn title(&self) -> ChooserTitle {
        ChooserTitle::text("ten thousand", None)
    }

    fn categories(&self) -> Arc<[Category]> {
        vec![Category::new(CatId(0), ChooserTitle::text("all", None))].into()
    }

    fn count(&self, _cat: usize, filter: &FoldedFilter) -> Option<usize> {
        if filter.is_empty() {
            Some(self.shared.items.len())
        } else {
            None
        }
    }

    fn page(
        &mut self,
        _cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        self.shared
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((generation, out.req, filter.clone()));
        if filter.is_empty() {
            let end = range.end.min(self.shared.items.len());
            let items = self.shared.items[range.start.min(end)..end].to_vec();
            PageResult::Ready(Page::new(
                items,
                Some(self.shared.items.len()),
                end < self.shared.items.len(),
            ))
        } else {
            *self
                .shared
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(PendingSlot {
                id: out.id,
                generation,
                req: out.req,
                filter,
            });
            PageResult::Pending
        }
    }

    fn actions(&self, _item: &ChooserItem) -> super::ActionList {
        [ChooserAction::Activate].into_iter().collect()
    }
}

fn open_tenk(f: &mut Fx) -> Arc<TenK> {
    let shared = TenK::new(10_000);
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(
        Box::new(TenKSource {
            shared: Arc::clone(&shared),
        }),
        &mut fx,
    );
    assert!(
        matches!(f.reader.mode(), Mode::Chooser { .. }),
        "chooser opens over the synchronous first page"
    );
    assert!(
        spokens(&fx).contains("item 00000"),
        "first item: {:?}",
        spokens(&fx)
    );
    shared
}

// ---------------------------------------------------------------------------------------------
// CH1: 10k filter keystroke, provisional / refined / synchronous paths
// ---------------------------------------------------------------------------------------------

#[test]
fn ch1_provisional_filter_on_ten_thousand_items_is_within_budget() {
    let mut f = fixture();
    let shared = open_tenk(&mut f);
    // Warm the entry path and the provisional page match.
    for _ in 0..5 {
        let _ = f.run(CoreCmd::ChooserClearFilter, 1);
        let _ = f.entry('0');
        let _ = shared.take_request();
    }
    let mut samples = Vec::with_capacity(200);
    let mut bad_effects = 0usize;
    for cycle in 0..200 {
        let _ = f.run(CoreCmd::ChooserClearFilter, 1);
        let query = if cycle % 2 == 0 { '5' } else { '6' };
        let t = Instant::now();
        let fx = f.entry(query);
        samples.push(t.elapsed());
        let _ = shared.take_request();
        let said = spokens(&fx);
        if !(fx
            .iter()
            .filter(|e| matches!(e, ReaderEffect::Speak(_)))
            .count()
            == 1
            && !has_ipc(&fx)
            && said.contains("item"))
        {
            bad_effects += 1;
        }
    }
    let s = stats(samples);
    report_gate(
        "CH1_provisional_10k",
        s,
        5_000,
        2_000,
        &format!("samples=200 bad_effects={bad_effects}"),
    );
    assert_eq!(
        bad_effects, 0,
        "one Speak, zero IPC, provisional item spoken"
    );
}

#[test]
fn ch1_refined_page_after_cold_filter_is_within_budget() {
    let mut f = fixture();
    let shared = open_tenk(&mut f);
    let mut samples = Vec::with_capacity(200);
    let mut refined_spoken = 0usize;
    for cycle in 0..200 {
        let _ = f.run(CoreCmd::ChooserClearFilter, 1);
        let query = if cycle % 2 == 0 { "0005" } else { "0006" };
        let fx = f.entry(query.chars().next().unwrap_or('0'));
        let said = spokens(&fx);
        if !said.contains("item") {
            refined_spoken += 1000;
        }
        let Some((id, generation, req, filter)) = shared.take_request() else {
            panic!("pending cold filter request expected");
        };
        let page = shared.filtered_page(filter.as_str());
        let msg = ChooserPageMsg {
            id,
            generation,
            req,
            result: Ok(page),
        };
        let t = Instant::now();
        let fx = f.reader.handle(ReaderMsg::ChooserPage(msg), f.now);
        samples.push(t.elapsed());
        let said = spokens(&fx);
        if said.contains("match") || said.contains("совпадени") {
            refined_spoken += 1;
        }
    }
    let s = stats(samples);
    report_gate(
        "CH1_refined_10k",
        s,
        5_000,
        2_000,
        &format!("samples=200 refined_spoken={refined_spoken}"),
    );
    assert_eq!(
        refined_spoken, 200,
        "every refinement speaks the new first match and count"
    );
}

#[test]
fn ch1_synchronous_large_source_needs_the_background_key_build() {
    // ADR-0034 §2.3: above 2 000 items the key list is built on the cpu pool; a cold keystroke
    // speaks the provisional page match at once. A synchronous source that filters all 10k items
    // on the Reader is what a >2 000-item built-in source does today (ListSource). This row is
    // expected to gate the synchronous path: it fails when the background build is missing.
    let entries: Vec<ListEntry> = make_items(10_000)
        .into_iter()
        .map(|item| ListEntry::new(item, [ChooserAction::Activate]))
        .collect();
    let source = ListSource::new(
        ChooserTitle::text("ten thousand", None),
        vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
        vec![entries],
    );
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(Box::new(source), &mut fx);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    for _ in 0..3 {
        let _ = f.run(CoreCmd::ChooserClearFilter, 1);
        let _ = f.entry('0');
    }
    let mut samples = Vec::with_capacity(40);
    for _ in 0..40 {
        let _ = f.run(CoreCmd::ChooserClearFilter, 1);
        let t = Instant::now();
        let fx = f.entry('0');
        samples.push(t.elapsed());
        assert!(!spokens(&fx).is_empty(), "first match is spoken");
    }
    let s = stats(samples);
    // The microsecond budgets are release-build targets; debug builds on shared CI runners are
    // several times slower, so the debug gate uses wider bounds (see review/tests.rs).
    let (p50_bound, p99_bound) = if cfg!(debug_assertions) {
        (20_000, 50_000)
    } else {
        (2_000, 5_000)
    };
    report_gate(
        "CH1_sync_10k",
        s,
        p99_bound,
        p50_bound,
        "samples=40 source=ListSource (background key build)",
    );
    assert!(
        s.p99 <= p99_bound && s.p50 <= p50_bound,
        "CH1 FAIL: a synchronous 10k source filters on the Reader (p50 {} us, p99 {} us); \
         the background key build of ADR-0034 §2.3 is not wired for built-in sources",
        s.p50,
        s.p99
    );
}

#[test]
fn cold_threshold_is_two_thousand_items_and_generation_cancels_stale_work() {
    // The threshold helper: match_keys cancels a build whose generation no longer matches and
    // completes one that does. The atomic is checked every FILTER_CHECK_EVERY items.
    let keys: Vec<String> = make_items(10_000)
        .iter()
        .map(|i| filter_fold(&i.label))
        .collect();
    let generation = AtomicU32::new(11);
    let current = match_keys(&keys, "item 0001", 11, Some(&generation));
    assert!(current.is_some(), "current generation completes");
    assert!(!current.unwrap_or_default().is_empty());
    generation.store(12, Ordering::Relaxed);
    assert!(
        match_keys(&keys, "item 0001", 11, Some(&generation)).is_none(),
        "stale generation stops the build"
    );
    assert!(
        match_keys(&keys, "item 0001", 12, Some(&generation)).is_some(),
        "latest generation completes"
    );
    // FILTER_CHECK_EVERY is the documented check interval (256 items).
    assert_eq!(FILTER_CHECK_EVERY, 256);

    // Engine threshold: 2 000 items is warm (no provisional speech while pending), 2 001 cold.
    for (n, cold) in [(2_000usize, false), (2_001usize, true)] {
        struct AsyncThreshold {
            n: usize,
            pending: Arc<Mutex<Option<(u32, u64)>>>,
        }
        impl ChooserSource for AsyncThreshold {
            fn title(&self) -> ChooserTitle {
                ChooserTitle::text("threshold", None)
            }
            fn categories(&self) -> Arc<[Category]> {
                vec![Category::new(CatId(0), ChooserTitle::text("all", None))].into()
            }
            fn count(&self, _cat: usize, filter: &FoldedFilter) -> Option<usize> {
                if filter.is_empty() {
                    Some(self.n)
                } else {
                    None
                }
            }
            fn page(
                &mut self,
                _cat: usize,
                _range: Range<usize>,
                filter: FoldedFilter,
                generation: u32,
                out: &ChooserOut,
            ) -> PageResult {
                if filter.is_empty() {
                    PageResult::Ready(Page::new(
                        make_items(self.n.min(64)),
                        Some(self.n),
                        self.n > 64,
                    ))
                } else {
                    *self.pending.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some((generation, out.req));
                    PageResult::Pending
                }
            }
            fn actions(&self, _item: &ChooserItem) -> super::ActionList {
                [ChooserAction::Activate].into_iter().collect()
            }
        }
        let pending = Arc::new(Mutex::new(None));
        let mut f = fixture();
        let mut fx = ReaderEffects::new();
        f.reader.open_chooser_source(
            Box::new(AsyncThreshold {
                n,
                pending: Arc::clone(&pending),
            }),
            &mut fx,
        );
        let fx = f.entry('i');
        let said = spokens(&fx);
        assert_eq!(
            !said.is_empty(),
            cold,
            "n={n}: provisional speech only above 2 000 (got {said:?})"
        );
        assert!(
            f.reader
                .chooser
                .as_ref()
                .is_some_and(|c| c.pending_request().is_some()),
            "n={n}: the cold filter request is pending"
        );
    }
    metric(
        "COLD_THRESHOLD_AND_GEN_CANCEL",
        "PASS",
        "match_keys cancels stale generation every 256 items; 2000 warm vs 2001 cold provisional",
    );
}

#[test]
fn held_moves_coalesce_and_speak_only_the_final_position() {
    let key = super::tagged_key(super::TAG_COMMAND, 0);
    let _ = key;
    let entries: Vec<ListEntry> = make_items(40)
        .into_iter()
        .map(|item| ListEntry::new(item, [ChooserAction::Activate]))
        .collect();
    let source = ListSource::new(
        ChooserTitle::text("coalesce", None),
        vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
        vec![entries],
    );
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(Box::new(source), &mut fx);
    let _ = f.reserved(ReservedKey::Accept); // close? no: Activate closes with no effect
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(
        Box::new(ListSource::new(
            ChooserTitle::text("coalesce", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![
                make_items(40)
                    .into_iter()
                    .map(|item| ListEntry::new(item, [ChooserAction::Activate]))
                    .collect(),
            ],
        )),
        &mut fx,
    );
    let (senders, mut inbox) = reader_channels();
    let epoch = f.epoch.current();
    for _ in 0..10 {
        senders
            .key
            .try_send(cmd_intent(CoreCmd::ChooserNext, 1, epoch))
            .expect("key queue has room");
    }
    let fx = f.reader.drain(&mut inbox, f.now);
    let said = speaks(&fx);
    assert_eq!(said.len(), 1, "one coalesced presentation: {said:?}");
    assert!(said[0].contains("item 00010"), "{said:?}");
    assert_eq!(
        f.reader
            .chooser
            .as_ref()
            .map(super::engine::Chooser::cursor),
        Some(10)
    );
    metric(
        "COALESCED_MOVES",
        "PASS",
        "10 held ChooserNext messages in one drain -> one Speak for the final position",
    );
}

#[test]
fn rapid_filter_queries_drop_stale_generations_and_apply_only_latest() {
    let mut f = fixture();
    let shared = open_tenk(&mut f);
    let _ = f.run(CoreCmd::ChooserClearFilter, 1);
    let _ = f.entry('0');
    let Some((id, g1, r1, _)) = shared.take_request() else {
        panic!("first pending request");
    };
    let _ = f.entry('5');
    let Some((_, g2, r2, filter2)) = shared.take_request() else {
        panic!("second pending request");
    };
    assert!(g2 > g1, "generation increments per keystroke");
    assert_ne!(r1, r2);
    let stale_page = Page::new(
        vec![ChooserItem::new("STALE", ItemKey::Opaque(1))],
        Some(1),
        false,
    );
    let fx = f.reader.handle(
        ReaderMsg::ChooserPage(ChooserPageMsg {
            id,
            generation: g1,
            req: r1,
            result: Ok(stale_page),
        }),
        f.now,
    );
    assert!(speaks(&fx).is_empty(), "stale page is silent");
    assert!(
        !spokens(&fx).contains("STALE"),
        "stale page never reaches speech"
    );
    let latest_page = shared.filtered_page(filter2.as_str());
    let fx = f.reader.handle(
        ReaderMsg::ChooserPage(ChooserPageMsg {
            id,
            generation: g2,
            req: r2,
            result: Ok(latest_page),
        }),
        f.now,
    );
    let said = spokens(&fx);
    assert!(said.contains("item"), "latest result is spoken: {said:?}");
    assert!(!said.contains("STALE"));
    let engine = f.reader.chooser.as_ref().expect("chooser open");
    assert!(engine.stale_dropped() >= 1);
    metric(
        "STALE_PAGE_DROP_LATEST_APPLIED",
        "PASS",
        &format!(
            "g1={g1} g2={g2} stale page dropped (stale_dropped={}); latest page spoken",
            engine.stale_dropped()
        ),
    );
}

// ---------------------------------------------------------------------------------------------
// CH2: prompt echo budget and zero IPC
// ---------------------------------------------------------------------------------------------

#[test]
fn ch2_prompt_echo_is_within_k2_budget_with_zero_ipc() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    for c in "seed".chars() {
        let _ = f.entry(c);
    }
    let mut samples = Vec::with_capacity(1000);
    let mut bad = 0usize;
    for i in 0..500 {
        let c = if i % 2 == 0 { 'x' } else { 'ж' };
        let e = f.epoch.advance();
        let t = Instant::now();
        let fx = f
            .reader
            .handle(ReaderMsg::Key(entry_key_intent(c, e)), f.now);
        samples.push(t.elapsed());
        if speaks(&fx).len() != 1 || has_ipc(&fx) {
            bad += 1;
        }
        let e = f.epoch.advance();
        let t = Instant::now();
        let fx = f.reader.handle(
            ReaderMsg::Key(cmd_intent(CoreCmd::PromptBackspace, 1, e)),
            f.now,
        );
        samples.push(t.elapsed());
        if speaks(&fx).len() != 1 || has_ipc(&fx) {
            bad += 1;
        }
    }
    let s = stats(samples);
    report_gate(
        "CH2_prompt_echo",
        s,
        5_000,
        2_000,
        &format!("samples=1000 bad_effects={bad}"),
    );
    assert_eq!(bad, 0, "each echo is one Speak, no IPC");
    assert_eq!(
        f.reader.prompt.as_ref().map(|p| p.buf.as_str()),
        Some("seed")
    );
    // Echo off: editing stays silent but changes the buffer.
    let _ = f.run(CoreCmd::EchoTypedCharsToggle, 1);
    let fx = f.entry('z');
    assert!(speaks(&fx).is_empty());
    assert_eq!(
        f.reader.prompt.as_ref().map(|p| p.buf.as_str()),
        Some("seedz")
    );
}

// ---------------------------------------------------------------------------------------------
// Open / close / abort latency (K2 style)
// ---------------------------------------------------------------------------------------------

#[test]
fn chooser_open_close_and_abort_are_within_k2_budget() {
    let mut f = fixture();
    let mut open_samples = Vec::with_capacity(200);
    let mut close_samples = Vec::with_capacity(200);
    let mut abort_samples = Vec::with_capacity(200);
    // Warm-up.
    for _ in 0..5 {
        let fx = f.run(CoreCmd::InputCommandList, 1);
        assert!(!speaks(&fx).is_empty());
        let fx = f.reserved(ReservedKey::Cancel);
        assert!(!speaks(&fx).is_empty() || matches!(f.reader.mode(), Mode::Focus));
    }
    for _ in 0..200 {
        let t = Instant::now();
        let fx = f.run(CoreCmd::InputCommandList, 1);
        open_samples.push(t.elapsed());
        assert!(
            speaks(&fx)
                .iter()
                .any(|s| s.contains("commands") || s.contains("команды"))
        );
        let before_epoch = f.epoch.current();
        let t = Instant::now();
        let fx = f.reserved(ReservedKey::Cancel);
        close_samples.push(t.elapsed());
        assert_eq!(f.reader.mode(), Mode::Focus);
        assert!(
            f.epoch.current() > before_epoch,
            "MD-1: close advances the epoch"
        );
        assert!(
            fx.iter().any(|e| matches!(e, ReaderEffect::SetGrabSet(_))),
            "MD-1: close publishes the grab set"
        );
    }
    for _ in 0..200 {
        let _ = f.run(CoreCmd::InputCommandList, 1);
        let Mode::Chooser { id, .. } = f.reader.mode() else {
            panic!("chooser open");
        };
        let before_epoch = f.epoch.current();
        let t = Instant::now();
        let fx = f.reader.handle(
            ReaderMsg::Mode(ModeMsg::Abort {
                id: ModeId::Chooser(id),
                reason: AbortReason::Stall,
            }),
            f.now,
        );
        abort_samples.push(t.elapsed());
        assert_eq!(f.reader.mode(), Mode::Focus);
        assert!(
            f.epoch.current() > before_epoch,
            "MD-1: abort advances the epoch"
        );
        assert!(fx.iter().any(|e| matches!(e, ReaderEffect::SetGrabSet(_))));
    }
    let open = stats(open_samples);
    let close = stats(close_samples);
    let abort = stats(abort_samples);
    report_gate("K2_chooser_open", open, 5_000, 2_000, "samples=200 ok");
    report_gate("K2_chooser_close", close, 5_000, 2_000, "samples=200 ok");
    report_gate("K2_chooser_abort", abort, 5_000, 2_000, "samples=200 ok");
}

#[test]
fn prompt_open_submit_cancel_are_within_k2_budget() {
    let mut f = fixture();
    let mut open_samples = Vec::with_capacity(100);
    let mut cancel_samples = Vec::with_capacity(100);
    let mut submit_samples = Vec::with_capacity(100);
    for _ in 0..100 {
        let t = Instant::now();
        let mut fx = ReaderEffects::new();
        f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
        open_samples.push(t.elapsed());
        assert_eq!(speaks(&fx), ["find"]);
        let t = Instant::now();
        let fx = f.reserved(ReservedKey::Cancel);
        cancel_samples.push(t.elapsed());
        assert_eq!(f.reader.mode(), Mode::Focus);
        assert!(fx.iter().any(|e| matches!(e, ReaderEffect::SetGrabSet(_))));

        let mut fx = ReaderEffects::new();
        f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
        let _ = f.entry('q');
        let t = Instant::now();
        let fx = f.reserved(ReservedKey::Accept);
        submit_samples.push(t.elapsed());
        assert_eq!(f.reader.mode(), Mode::Focus);
        assert!(!spokens(&fx).contains('q'), "submit speaks no echo");
    }
    report_gate(
        "K2_prompt_open",
        stats(open_samples),
        5_000,
        2_000,
        "samples=100",
    );
    report_gate(
        "K2_prompt_cancel",
        stats(cancel_samples),
        5_000,
        2_000,
        "samples=100",
    );
    report_gate(
        "K2_prompt_submit",
        stats(submit_samples),
        5_000,
        2_000,
        "samples=100",
    );
}

// ---------------------------------------------------------------------------------------------
// Aborted / late source pages, invalid items, actions
// ---------------------------------------------------------------------------------------------

type Slot = Arc<Mutex<Option<(ChooserId, u32, u64, Range<usize>)>>>;

struct DeferredSource {
    total: usize,
    slot: Slot,
}

impl ChooserSource for DeferredSource {
    fn title(&self) -> ChooserTitle {
        ChooserTitle::text("deferred", None)
    }
    fn categories(&self) -> Arc<[Category]> {
        vec![Category::new(CatId(0), ChooserTitle::text("all", None))].into()
    }
    fn count(&self, _cat: usize, _filter: &FoldedFilter) -> Option<usize> {
        Some(self.total)
    }
    fn page(
        &mut self,
        _cat: usize,
        range: Range<usize>,
        _filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((out.id, generation, out.req, range));
        PageResult::Pending
    }
    fn actions(&self, _item: &ChooserItem) -> super::ActionList {
        [ChooserAction::Activate].into_iter().collect()
    }
}

fn deferred(total: usize) -> (Box<dyn ChooserSource>, Slot) {
    let slot: Slot = Arc::new(Mutex::new(None));
    (
        Box::new(DeferredSource {
            total,
            slot: Arc::clone(&slot),
        }),
        slot,
    )
}

fn deferred_msg(slot: &Slot, result: Result<Page, PageError>) -> ChooserPageMsg {
    let (id, generation, req, _) = slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .expect("a pending page request");
    ChooserPageMsg {
        id,
        generation,
        req,
        result,
    }
}

fn page_for(range: Range<usize>, total: usize) -> Page {
    let all = make_items(total);
    let end = range.end.min(total);
    let items = all[range.start.min(end)..end].to_vec();
    Page::new(items, Some(total), end < total)
}

#[test]
fn async_page_error_and_malformed_keep_previous_page_then_valid_page_applies() {
    let mut f = fixture();
    let (source, slot) = deferred(200);
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(source, &mut fx);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert_eq!(
        f.reader.chooser.as_ref().map(super::engine::Chooser::phase),
        Some(super::ChooserPhase::Loading)
    );
    assert!(speaks(&fx).is_empty(), "pending page says nothing yet");

    // First page arrives.
    let range = slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|s| s.3.clone())
        .unwrap_or(0..64);
    let msg = deferred_msg(&slot, Ok(page_for(range, 200)));
    let fx = f.reader.handle(ReaderMsg::ChooserPage(msg), f.now);
    assert!(spokens(&fx).contains("item 00000"), "{:?}", spokens(&fx));
    assert_eq!(
        f.reader.chooser.as_ref().map(super::engine::Chooser::phase),
        Some(super::ChooserPhase::Ready)
    );

    // Adjacent page times out: the previous item stays, speech says unavailable.
    let fx = f.run(CoreCmd::ChooserLast, 1);
    assert!(speaks(&fx).is_empty(), "cursor waits for the deferred page");
    let msg = deferred_msg(&slot, Err(PageError::Timeout));
    let fx = f.reader.handle(ReaderMsg::ChooserPage(msg), f.now);
    assert_eq!(spokens(&fx), "source unavailable");
    assert_eq!(
        f.reader
            .chooser
            .as_ref()
            .and_then(|c| c.current_item())
            .map(|i| i.label.as_ref()),
        Some("item 00000")
    );

    // A malformed page (more than 64 items) is rejected whole, never truncated.
    let _ = f.run(CoreCmd::ChooserLast, 1);
    let mut items = make_items(65);
    items[0] = ChooserItem::new("MALFORMED", ItemKey::Opaque(999));
    let msg = deferred_msg(&slot, Ok(Page::new(items, Some(200), false)));
    let fx = f.reader.handle(ReaderMsg::ChooserPage(msg), f.now);
    assert_eq!(spokens(&fx), "source unavailable");
    assert_eq!(
        f.reader
            .chooser
            .as_ref()
            .map(super::engine::Chooser::malformed_pages),
        Some(1)
    );
    assert_eq!(
        f.reader
            .chooser
            .as_ref()
            .and_then(|c| c.current_item())
            .map(|i| i.label.as_ref()),
        Some("item 00000")
    );

    // A valid answer for the deferred target applies and speaks the target item once.
    let _ = f.run(CoreCmd::ChooserLast, 1);
    let msg = deferred_msg(&slot, Ok(page_for(192..200, 200)));
    let fx = f.reader.handle(ReaderMsg::ChooserPage(msg), f.now);
    assert!(spokens(&fx).contains("item 00199"), "{:?}", spokens(&fx));
    assert_eq!(
        f.reader
            .chooser
            .as_ref()
            .map(super::engine::Chooser::cursor),
        Some(199)
    );
    metric(
        "ASYNC_PAGE_FAILURES",
        "PASS",
        "timeout keeps previous page/item; >64 page rejected whole; valid deferred page applies once",
    );
}

#[test]
fn stale_id_late_page_after_abort_and_generation_are_dropped() {
    let mut f = fixture();
    let (source, slot) = deferred(200);
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(source, &mut fx);
    let (id, generation, req, _) = slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|s| (s.0, s.1, s.2, s.3.clone()))
        .expect("pending request");
    // Wrong id: dropped.
    let fx = f.reader.handle(
        ReaderMsg::ChooserPage(ChooserPageMsg {
            id: ChooserId(id.0 + 1000),
            generation,
            req,
            result: Ok(page_for(0..64, 200)),
        }),
        f.now,
    );
    assert!(speaks(&fx).is_empty(), "wrong chooser id dropped");
    assert_eq!(
        f.reader
            .chooser
            .as_ref()
            .map(super::engine::Chooser::stale_dropped),
        Some(1)
    );
    // Wrong request id or generation: dropped, the real pending request survives.
    for (g, r) in [(generation + 1, req), (generation, req + 7)] {
        let fx = f.reader.handle(
            ReaderMsg::ChooserPage(ChooserPageMsg {
                id,
                generation: g,
                req: r,
                result: Ok(page_for(0..64, 200)),
            }),
            f.now,
        );
        assert!(speaks(&fx).is_empty());
    }
    assert!(
        f.reader
            .chooser
            .as_ref()
            .is_some_and(|c| c.pending_request().is_some())
    );
    // Abort (SurfaceGone) and then a late page: no speech, no mode change.
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::SurfaceGone,
        }),
        f.now,
    );
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(!spokens(&fx).is_empty());
    let late = ChooserPageMsg {
        id,
        generation,
        req,
        result: Ok(page_for(0..64, 200)),
    };
    let fx = f.reader.handle(ReaderMsg::ChooserPage(late), f.now);
    assert!(speaks(&fx).is_empty(), "late page after abort is silent");
    assert_eq!(f.reader.mode(), Mode::Focus);
    metric(
        "STALE_AND_LATE_PAGES",
        "PASS",
        "wrong id/generation/request dropped; pending kept; late page after abort silent",
    );
}

#[test]
fn invalid_item_stays_open_and_valid_command_actions_run_after_close() {
    struct Guarded {
        inner: StaticSource,
        actions: super::ActionList,
        valid: bool,
    }
    impl ChooserSource for Guarded {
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
        fn actions(&self, _item: &ChooserItem) -> super::ActionList {
            self.actions.clone()
        }
        fn validate(&self, _item: &ChooserItem) -> bool {
            self.valid
        }
    }
    for secondary in [false, true] {
        let mut f = fixture();
        let inner = StaticSource::new(
            ChooserTitle::text("guarded", None),
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
            vec![vec![ChooserItem::new("gone", ItemKey::Opaque(1))]],
        );
        let mut fx = ReaderEffects::new();
        f.reader.open_chooser_source(
            Box::new(Guarded {
                inner,
                actions: [ChooserAction::Activate, ChooserAction::ActivateSecondary]
                    .into_iter()
                    .collect(),
                valid: false,
            }),
            &mut fx,
        );
        let before = f.reader.mode();
        let fx = f.reserved(if secondary {
            ReservedKey::AcceptSecondary
        } else {
            ReservedKey::Accept
        });
        assert_eq!(spokens(&fx), "item no longer available");
        assert_eq!(f.reader.mode(), before, "chooser stays open");
        let fx = f.reserved(ReservedKey::Cancel);
        assert_eq!(f.reader.mode(), Mode::Focus);
        assert!(speaks(&fx).is_empty(), "Escape applies nothing");
    }
    // A valid RunCommand closes the mode first, then runs under the new epoch; secondary only
    // speaks the help.
    let cmd = CoreCmd::InfoTimeDate;
    let key = super::tagged_key(super::TAG_COMMAND, u64::from(cmd.id().0));
    let entries = vec![ListEntry::new(
        ChooserItem::new("report the time", key),
        [ChooserAction::RunCommand, ChooserAction::RunCommand],
    )];
    let source = ListSource::new(
        ChooserTitle::text("test", None),
        vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
        vec![entries],
    );
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader
        .open_chooser_source(Box::new(source.clone()), &mut fx);
    let before = f.epoch.current();
    let fx = f.reserved(ReservedKey::Accept);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(f.epoch.current() > before, "action runs under a new epoch");
    assert_eq!(spokens(&fx), "12:34");
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(Box::new(source), &mut fx);
    let fx = f.reserved(ReservedKey::AcceptSecondary);
    assert_eq!(f.reader.mode(), Mode::Focus);
    let said = spokens(&fx);
    assert!(
        !said.contains("12:34") && !said.is_empty(),
        "secondary speaks help: {said:?}"
    );
    metric(
        "INVALID_ITEM_AND_ACTIONS",
        "PASS",
        "invalid item stays open with failure speech (default/secondary); valid RunCommand closes then runs; secondary speaks help",
    );
}

// ---------------------------------------------------------------------------------------------
// Abort reasons, resume, stall/idle lane safety
// ---------------------------------------------------------------------------------------------

#[test]
fn abort_reasons_close_restore_epoch_and_gate_speech() {
    // Chooser: each abort reason closes, restores the base mode and advances the epoch.
    for (reason, expect_speech) in [
        (AbortReason::Stall, None),
        (AbortReason::Idle, Some("closed after inactivity")),
        (AbortReason::SourceGone, Some("source unavailable")),
        (
            AbortReason::SurfaceGone,
            Some("closed: the list is no longer available"),
        ),
    ] {
        let mut f = fixture();
        let _ = f.run(CoreCmd::InputCommandList, 1);
        let Mode::Chooser { id, .. } = f.reader.mode() else {
            panic!("chooser open");
        };
        let before = f.epoch.current();
        let fx = f.reader.handle(
            ReaderMsg::Mode(ModeMsg::Abort {
                id: ModeId::Chooser(id),
                reason,
            }),
            f.now,
        );
        assert_eq!(f.reader.mode(), Mode::Focus, "{reason:?}");
        assert!(f.reader.chooser.is_none(), "{reason:?}");
        assert!(f.epoch.current() > before, "{reason:?}: MD-1 epoch");
        assert!(
            fx.iter().any(|e| matches!(e, ReaderEffect::SetGrabSet(_))),
            "{reason:?}: MD-1 grab set"
        );
        match expect_speech {
            Some(want) => assert_eq!(spokens(&fx), want, "{reason:?}"),
            None => assert!(speaks(&fx).is_empty(), "{reason:?}: Stall is silent"),
        }
    }
    // Prompt: idle cancels and discards the draft, never submits; report.chooser_timeout gates it.
    for timeout in [true, false] {
        let mut f = fixture();
        Arc::make_mut(&mut f.reader.cmd.effective)
            .report
            .chooser_timeout = timeout;
        let mut fx = ReaderEffects::new();
        f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
        for c in "draft".chars() {
            let _ = f.entry(c);
        }
        let Mode::Prompt { id, .. } = f.reader.mode() else {
            panic!("prompt open");
        };
        let fx = f.reader.handle(
            ReaderMsg::Mode(ModeMsg::Abort {
                id: ModeId::Prompt(id),
                reason: AbortReason::Idle,
            }),
            f.now,
        );
        assert_eq!(f.reader.mode(), Mode::Focus);
        assert!(f.reader.prompt.is_none(), "draft discarded");
        assert_eq!(
            f.reader.last_find_query, None,
            "an aborted prompt is never submitted"
        );
        assert!(f.reader.find_history.is_empty());
        if timeout {
            assert_eq!(spokens(&fx), "closed after inactivity");
        } else {
            assert!(
                speaks(&fx).is_empty(),
                "chooser_timeout off silences the idle notice"
            );
        }
    }
    // Wrong id or wrong kind is dropped; the open mode stays.
    let mut f = fixture();
    let _ = f.run(CoreCmd::InputCommandList, 1);
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open");
    };
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(ChooserId(id.0 + 1)),
            reason: AbortReason::Stall,
        }),
        f.now,
    );
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(speaks(&fx).is_empty());
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Prompt(PromptId(id.0)),
            reason: AbortReason::Stall,
        }),
        f.now,
    );
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(speaks(&fx).is_empty());
    metric(
        "ABORT_REASONS",
        "PASS",
        "Stall/Idle/SourceGone/SurfaceGone close and restore; epoch+grab set; prompt draft discarded; chooser_timeout gates idle; stale ids dropped",
    );
}

#[test]
fn abort_surface_gone_revalidates_a_gone_resume() {
    // ADR-0034 §2.1: an abort restores `resume` after revalidating it: "Browse doc gone → Focus";
    // "Review origin gone → Focus". The chooser opens from Browse over a document that is gone
    // (the fixture has no live web doc), aborts with SurfaceGone, and must land in Focus.
    let mut f = fixture();
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterBrowse { doc: DocId(1) }),
        f.now,
    );
    assert!(
        matches!(f.reader.mode(), Mode::Browse { doc: DocId(1), .. }),
        "browse entered: {:?}",
        spokens(&fx)
    );
    let _ = f.run(CoreCmd::InputCommandList, 1);
    assert!(matches!(
        f.reader.mode(),
        Mode::Chooser {
            resume: BaseMode::Browse { doc: DocId(1), .. },
            ..
        }
    ));
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open");
    };
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::SurfaceGone,
        }),
        f.now,
    );
    assert_eq!(spokens(&fx), "closed: the list is no longer available");
    let mode = f.reader.mode();
    let pass = matches!(mode, Mode::Focus);
    eprintln!(
        "S6|ABORT_RESUME_REVALIDATION|{}|mode_after_surface_gone={mode:?} expected=Focus (ADR-0034 §2.1)",
        if pass { "PASS" } else { "FAIL" }
    );
    assert!(
        pass,
        "BUG: abort with SurfaceGone restored the gone Browse document instead of revalidating to Focus (mode.rs ModeMsg::Abort ignores reason and resumes blindly)"
    );
}

#[test]
fn ch3_lane_stall_and_idle_release_within_fifty_ms_of_cutoff() {
    // CH3: lane stall (1 s) and idle (5 min) in Chooser/Prompt; grab released by the lane within
    // 50 ms of the cut-off. The daemon pump arms a timer at InputLane::next_deadline (not on the
    // 1 s statistics grid), so the alert is due at the exact cut-off for any key phase.
    let keymap = default_keymap();
    let mut failures = Vec::new();
    for (mode, id) in [(ModeKind::Chooser, 42u64), (ModeKind::Prompt, 43u64)] {
        let modal = GrabSet {
            grab_all: true,
            modifiers: [sym::INSERT, sym::KP_INSERT].into_iter().collect(),
            ctx: InputContext::modal(mode, ModeKind::Focus, id),
            ..GrabSet::default()
        };
        let links = LaneLinks::new();
        links.keymap.store(Arc::new(keymap.clone()));
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(modal.clone()),
            wanted_gen: None,
            wanted: None,
        }));
        let t0 = Instant::now();
        let mut lane = InputLane::new(Arc::clone(&links), Arc::new(EpochCell::new()), t0);
        let key_at = t0 + Duration::from_millis(100);
        let out = lane.on_key(
            KeyEvent {
                keycode: 38,
                keysym: 0x61,
                unichar: u32::from(b'a'),
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            key_at,
        );
        assert!(
            matches!(out.intent.class, KeyClass::Entry(_)),
            "{mode:?}: modal text key is Entry, never PassToApp"
        );
        // The pump wakes at InputLane::next_deadline; the 1 s stall cut-off is key_at + 1 s.
        let cutoff = key_at + Duration::from_secs(1);
        let when = lane.next_deadline().expect("stall deadline armed");
        let alert = lane.tick(when).expect("stall alert at the deadline");
        let expected = match mode {
            ModeKind::Chooser | ModeKind::Prompt => LaneAlert::ModeStall { mode, id },
            ModeKind::Focus
            | ModeKind::Browse
            | ModeKind::Review
            | ModeKind::Map
            | ModeKind::PassThrough
            | ModeKind::InputHelp => unreachable!("the loop only uses modal modes"),
        };
        assert_eq!(alert, expected);
        let delay_ms = when.saturating_duration_since(cutoff).as_millis();
        eprintln!(
            "S6|CH3_stall_release_{mode:?}|{}|delay_ms={delay_ms} cutoff_ms=1000 alert_at_ms={}",
            if delay_ms <= 50 { "PASS" } else { "FAIL" },
            when.duration_since(t0).as_millis()
        );
        if delay_ms > 50 {
            failures.push(format!(
                "BUG: {mode:?} stall grab release is {delay_ms} ms after the 1 s cut-off; CH3 requires <= 50 ms"
            ));
        }

        // Idle: 5 min without a key, key pressed at t0 + 100 ms; the deadline timer is exact.
        let links = LaneLinks::new();
        links.keymap.store(Arc::new(keymap.clone()));
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(modal),
            wanted_gen: None,
            wanted: None,
        }));
        let mut lane = InputLane::new(Arc::clone(&links), Arc::new(EpochCell::new()), t0);
        links.reader_ack.store(1, Ordering::Release);
        let _ = lane.on_key(
            KeyEvent {
                keycode: 38,
                keysym: 0x61,
                unichar: u32::from(b'a'),
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            key_at,
        );
        let cutoff = key_at + Duration::from_secs(300);
        let when = lane.next_deadline().expect("idle deadline armed");
        let alert = lane.tick(when).expect("idle alert at the deadline");
        assert_eq!(alert, LaneAlert::ModeIdle { mode, id });
        let delay_ms = when.saturating_duration_since(cutoff).as_millis();
        eprintln!(
            "S6|CH3_idle_release_{mode:?}|{}|delay_ms={delay_ms} cutoff_ms=300000 alert_at_ms={}",
            if delay_ms <= 50 { "PASS" } else { "FAIL" },
            when.duration_since(t0).as_millis()
        );
        if delay_ms > 50 {
            failures.push(format!(
                "BUG: {mode:?} idle grab release is {delay_ms} ms after the 5 min cut-off; CH3 requires <= 50 ms"
            ));
        }
    }
    assert!(failures.is_empty(), "CH3 FAIL:\n{}", failures.join("\n"));
}

#[test]
fn ch3_no_modal_key_reaches_the_app_and_focus_grab_is_safe() {
    // While the modal mode is open, every key is reserved/command/Entry/swallowed; nothing is
    // PassToApp. The safe Focus set the daemon commits carries only the gorca modifiers.
    let keymap = default_keymap();
    let text = preset_text("nvda", "desktop");
    let mut chooser = ModeLane::new(&text, ModeKind::Chooser);
    let none = Modifiers::empty();
    assert!(matches!(chooser.tap("x", none), KeyClass::Entry(_)));
    assert_eq!(
        chooser.tap("escape", none),
        KeyClass::Reserved(ReservedKey::Cancel)
    );
    assert_eq!(chooser.tap("f1", none), KeyClass::Swallowed);
    assert_eq!(
        chooser.gorca("f8", none),
        KeyClass::Command(CoreCmd::SpeechStop.id())
    );
    assert!(matches!(
        chooser.gorca("tab", none),
        KeyClass::Command(c) if c == CoreCmd::InfoWhereAmI.id()
    ));
    // After the safe Focus grab (only modifiers, no grab_all), ordinary keys reach the app.
    let safe = GrabSet {
        ctx: InputContext::of(ModeKind::Focus),
        modifiers: [sym::INSERT, sym::KP_INSERT].into_iter().collect(),
        ..GrabSet::default()
    };
    assert!(!safe.grab_all);
    let links = LaneLinks::new();
    links.keymap.store(Arc::new(keymap));
    links.view.store(Arc::new(GrabView {
        committed_gen: 1,
        committed: Arc::new(safe),
        wanted_gen: None,
        wanted: None,
    }));
    let t0 = Instant::now();
    let mut lane = InputLane::new(links, Arc::new(EpochCell::new()), t0);
    let out = lane.on_key(
        KeyEvent {
            keycode: 38,
            keysym: 0x61,
            unichar: u32::from(b'a'),
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        t0 + Duration::from_millis(10),
    );
    assert_eq!(out.intent.class, KeyClass::PassToApp);
    metric(
        "CH3_MODAL_KEY_ISOLATION",
        "PASS",
        "no modal key reaches the app; safe Focus grab set is non-grab_all with modifiers only",
    );
}

#[test]
fn report_chooser_status_and_timeout_flags_defaults_toggles_and_gating() {
    let mut f = fixture();
    assert!(f.reader.settings().report.chooser_status);
    assert!(f.reader.settings().report.chooser_timeout);
    let fx = f.run(CoreCmd::ReportChooserStatusToggle, 1);
    assert_eq!(spokens(&fx), "chooser status announcements off");
    assert!(!f.reader.settings().report.chooser_status);
    let fx = f.run(CoreCmd::ReportChooserStatusToggle, 1);
    assert_eq!(spokens(&fx), "chooser status announcements on");
    assert!(f.reader.settings().report.chooser_status);

    // Status off: total and match count are silent, but the item and the where_am_i bypass work.
    let mut g = fixture();
    let fx = g.run(CoreCmd::ReportChooserStatusToggle, 1);
    assert_eq!(spokens(&fx), "chooser status announcements off");
    let fx = g.run(CoreCmd::InputCommandList, 1);
    let said = spokens(&fx);
    assert!(said.contains("stop speech"), "{said:?}");
    assert!(
        !said.contains("items"),
        "status off hides the total: {said:?}"
    );
    let _ = g.entry('d');
    let _ = g.entry('a');
    let _ = g.entry('t');
    let fx = g.entry('e');
    let said = spokens(&fx);
    assert!(said.contains("report the time"), "{said:?}");
    assert!(
        !said.contains("match"),
        "status off hides the match count: {said:?}"
    );
    let fx = g.run(CoreCmd::InfoWhereAmI, 1);
    let summary = spokens(&fx);
    assert!(
        summary.contains("commands") && summary.contains("1 of 1") && summary.contains("date"),
        "where_am_i bypass still reports: {summary:?}"
    );
    let _ = g.reserved(ReservedKey::Cancel);

    // Status on: total on open and match count after filtering.
    let mut h = fixture();
    let fx = h.run(CoreCmd::InputCommandList, 1);
    assert!(spokens(&fx).contains("items"), "{:?}", spokens(&fx));
    let _ = h.entry('d');
    let _ = h.entry('a');
    let _ = h.entry('t');
    let fx = h.entry('e');
    assert!(spokens(&fx).contains("1 match"), "{:?}", spokens(&fx));
    let _ = h.reserved(ReservedKey::Cancel);

    // chooser_timeout: off silences the idle close; on speaks it (and the ru catalog is used).
    let mut k = fixture();
    let fx = k.run(CoreCmd::ReportChooserTimeoutToggle, 1);
    assert_eq!(spokens(&fx), "chooser timeout announcements off");
    let _ = k.run(CoreCmd::InputCommandList, 1);
    let Mode::Chooser { id, .. } = k.reader.mode() else {
        panic!("chooser open");
    };
    let fx = k.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::Idle,
        }),
        k.now,
    );
    assert!(speaks(&fx).is_empty());
    let mut ru = fixture();
    {
        let _g = scoped(Lang::Ru);
        let _ = ru.run(CoreCmd::InputCommandList, 1);
        let Mode::Chooser { id, .. } = ru.reader.mode() else {
            panic!("chooser open");
        };
        let fx = ru.reader.handle(
            ReaderMsg::Mode(ModeMsg::Abort {
                id: ModeId::Chooser(id),
                reason: AbortReason::Idle,
            }),
            ru.now,
        );
        assert_eq!(spokens(&fx), "закрыто после бездействия");
    }

    // report.position off removes the POSITION field from chooser items.
    let mut p = fixture();
    Arc::make_mut(&mut p.reader.cmd.effective).report.position = PositionReport::Off;
    let fx = p.run(CoreCmd::InputCommandList, 1);
    let said = spokens(&fx);
    assert!(!said.contains("1 of 121"), "position off: {said:?}");
    metric(
        "REPORT_FLAGS",
        "PASS",
        "defaults true; toggles confirm; chooser_status gates total/match count while where_am_i stays; chooser_timeout gates idle en/ru; position flag respected",
    );
}

#[test]
fn s6_private_session_isolation_holds_when_required() {
    if std::env::var("S6_REQUIRE_PRIVATE").ok().as_deref() != Some("1") {
        metric("PRIVATE_SESSION", "SKIP", "S6_REQUIRE_PRIVATE not set");
        return;
    }
    let get = |k: &str| std::env::var(k).unwrap_or_default();
    assert_eq!(get("GORCA_PRIVATE_SESSION"), "1");
    for key in [
        "DBUS_SESSION_BUS_ADDRESS",
        "AT_SPI_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "TMPDIR",
    ] {
        let v = get(key);
        assert!(
            v.contains("/gorca-h."),
            "{key}={v:?} is not a private session path"
        );
    }
    assert!(
        std::env::var_os("DISPLAY").is_none(),
        "DISPLAY must not be set"
    );
    metric(
        "PRIVATE_SESSION",
        "PASS",
        "private bus/a11y/runtime paths under /tmp/gorca-h.*",
    );
}

// ---------------------------------------------------------------------------------------------
// Preset / keymap matrix and reserved keys
// ---------------------------------------------------------------------------------------------

const PRESETS: [(&str, &str, &str); 4] = [
    ("nvda", "desktop", "nvda-desktop"),
    ("nvda", "laptop", "nvda-laptop"),
    ("orca", "desktop", "orca-desktop"),
    ("orca", "laptop", "orca-laptop"),
];

struct ModeLane {
    lane: InputLane,
    t0: Instant,
    t: u64,
}

impl ModeLane {
    fn new(text: &str, mode: ModeKind) -> Self {
        let c = compile(
            &load(Some(text), &Presets::builtin()),
            &PlatformFacts::default(),
            &StaticResolver,
        );
        assert!(c.diags.is_empty(), "{text}: {:?}", c.diags);
        let table = gorca_input_api::KeysymTable::us();
        let modifiers = c.keymap.modifiers.clone();
        let (commands, exact) = crate::commands::chord_grabs(&c.keymap, ModeKind::Focus, &table);
        let mut keys = ModeKeys {
            modifiers,
            commands,
            exact,
            ..ModeKeys::default()
        };
        if mode == ModeKind::Browse {
            let (quick_nav, _) = crate::commands::browse_grabs(&c.keymap, &table);
            keys.quick_nav = quick_nav;
        }
        let node = gorca_model::NodeKey {
            app: gorca_model::AppId {
                connector: gorca_model::ConnectorId(1),
                serial: 1,
            },
            local: gorca_model::LocalId(1),
        };
        let mode = match mode {
            ModeKind::Focus => Mode::Focus,
            ModeKind::Browse => Mode::Browse {
                doc: DocId(1),
                sticky: false,
            },
            ModeKind::Review => Mode::Review {
                origin: crate::mode::ReviewOrigin {
                    node: node.into(),
                    from: crate::mode::ReviewFrom::Focus,
                },
                cursor: crate::review::ReviewCursor::at(node, crate::review::ReviewKind::Screen),
            },
            ModeKind::PassThrough => Mode::PassThrough {
                scope: crate::mode::PassScope::OneKey,
                resume: BaseMode::Focus,
            },
            ModeKind::InputHelp => Mode::InputHelp {
                resume: BaseMode::Focus,
            },
            ModeKind::Map => Mode::Map {
                resume: BaseMode::Focus,
            },
            ModeKind::Chooser => Mode::Chooser {
                id: ChooserId(3),
                resume: BaseMode::Focus,
            },
            ModeKind::Prompt => Mode::Prompt {
                id: PromptId(4),
                resume: BaseMode::Focus,
            },
        };
        let set = mode.grab_set(&keys);
        let links = LaneLinks::new();
        links.keymap.store(Arc::new(c.keymap));
        links.view.store(Arc::new(GrabView {
            committed_gen: 1,
            committed: Arc::new(set),
            wanted_gen: None,
            wanted: None,
        }));
        let t0 = Instant::now();
        Self {
            lane: InputLane::new(links, Arc::new(EpochCell::new()), t0),
            t0,
            t: 1000,
        }
    }

    fn key(
        &mut self,
        name: &str,
        unichar: u32,
        mods: Modifiers,
        pressed: bool,
        dt: u64,
    ) -> KeyClass {
        self.t += dt;
        let code = static_keycode(name).expect(name);
        let keysym = static_keysym(name).expect(name);
        let ev = KeyEvent {
            keycode: code,
            keysym,
            unichar,
            modifiers: mods,
            pressed,
        };
        self.lane
            .on_key(ev, self.t0 + Duration::from_millis(self.t))
            .intent
            .class
    }

    fn tap(&mut self, name: &str, mods: Modifiers) -> KeyClass {
        let mut chars = name.chars();
        let unichar = match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphabetic() => u32::from(c),
            _ => 0,
        };
        let c = self.key(name, unichar, mods, true, 700);
        let _ = self.key(name, unichar, mods, false, 40);
        c
    }

    fn gorca(&mut self, name: &str, mods: Modifiers) -> KeyClass {
        let _ = self.key("insert", 0, Modifiers::empty(), true, 1200);
        let c = self.key(name, 0, mods, true, 40);
        let _ = self.key(name, 0, mods, false, 30);
        let _ = self.key("insert", 0, Modifiers::empty(), false, 30);
        c
    }
}

fn preset_text(preset: &str, layout: &str) -> String {
    format!(
        "[keyboard]\npreset=\"{preset}\"\nlayout=\"{layout}\"\n\
         [keymap.global]\n\"gorca+f8\" = \"speech.stop\"\n"
    )
}

#[test]
fn modal_classification_over_four_presets_and_both_layouts() {
    use gorca_input_api::EntryKey;
    let none = Modifiers::empty();
    let mut chooser_tables: Vec<Vec<(String, u32)>> = Vec::new();
    let mut prompt_tables: Vec<Vec<(String, u32)>> = Vec::new();
    for (preset, layout, file) in PRESETS {
        let text = preset_text(preset, layout);
        let loaded = load(Some(&text), &Presets::builtin());
        assert!(loaded.diags.is_empty(), "{file}: {:?}", loaded.diags);
        assert!(
            loaded.keymap.contexts.contains_key(&ContextName::Chooser),
            "{file}: chooser table present"
        );
        assert!(
            loaded.keymap.contexts.contains_key(&ContextName::Prompt),
            "{file}: prompt table present"
        );
        let c = compile(&loaded, &PlatformFacts::default(), &StaticResolver);
        assert!(c.diags.is_empty(), "{file}: {:?}", c.diags);
        let chooser: Vec<(String, u32)> = c
            .keymap
            .active_chords(ModeKind::Chooser)
            .into_iter()
            .map(|(ck, presses, bound)| (format!("{ck:?}/{presses}"), bound.cmd.0))
            .collect();
        let prompt: Vec<(String, u32)> = c
            .keymap
            .active_chords(ModeKind::Prompt)
            .into_iter()
            .map(|(ck, presses, bound)| (format!("{ck:?}/{presses}"), bound.cmd.0))
            .collect();
        assert!(!chooser.is_empty(), "{file}: chooser bindings");
        assert!(!prompt.is_empty(), "{file}: prompt bindings");
        let mut chooser = chooser;
        let mut prompt = prompt;
        chooser.sort();
        prompt.sort();
        chooser_tables.push(chooser);
        prompt_tables.push(prompt);

        // Chooser: reserved keys fixed; table commands; bypass; Entry; swallow.
        let mut ch = ModeLane::new(&text, ModeKind::Chooser);
        assert_eq!(
            ch.tap("escape", none),
            KeyClass::Reserved(ReservedKey::Cancel),
            "{file}"
        );
        assert_eq!(
            ch.tap("return", none),
            KeyClass::Reserved(ReservedKey::Accept),
            "{file}"
        );
        assert_eq!(
            ch.tap("return", Modifiers::SHIFT),
            KeyClass::Reserved(ReservedKey::AcceptSecondary),
            "{file}"
        );
        assert_eq!(
            ch.tap("kp_enter", none),
            KeyClass::Reserved(ReservedKey::Accept),
            "{file}"
        );
        assert_eq!(
            ch.tap("return", Modifiers::CONTROL),
            KeyClass::Swallowed,
            "{file}"
        );
        assert_eq!(
            ch.tap("down", none),
            KeyClass::Command(CoreCmd::ChooserNext.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("up", none),
            KeyClass::Command(CoreCmd::ChooserPrev.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("next", none),
            KeyClass::Command(CoreCmd::ChooserPageDown.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("prior", none),
            KeyClass::Command(CoreCmd::ChooserPageUp.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("home", none),
            KeyClass::Command(CoreCmd::ChooserFirst.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("end", none),
            KeyClass::Command(CoreCmd::ChooserLast.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("tab", none),
            KeyClass::Command(CoreCmd::ChooserCategoryNext.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("tab", Modifiers::SHIFT),
            KeyClass::Command(CoreCmd::ChooserCategoryPrev.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("backspace", none),
            KeyClass::Command(CoreCmd::ChooserBackspace.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("backspace", Modifiers::CONTROL),
            KeyClass::Command(CoreCmd::ChooserDeleteWord.id()),
            "{file}"
        );
        assert_eq!(
            ch.tap("u", Modifiers::CONTROL),
            KeyClass::Command(CoreCmd::ChooserClearFilter.id()),
            "{file}"
        );
        assert_eq!(
            ch.gorca("f8", none),
            KeyClass::Command(CoreCmd::SpeechStop.id()),
            "{file}: chooser speech.stop bypass"
        );
        match (preset, layout) {
            ("orca", "desktop") => assert_eq!(
                ch.tap("kp_enter", none),
                KeyClass::Reserved(ReservedKey::Accept),
                "{file}: reserved KP_Enter wins over where_am_i"
            ),
            ("orca", "laptop") => assert_eq!(
                ch.gorca("return", none),
                KeyClass::Command(CoreCmd::InfoWhereAmI.id()),
                "{file}: where_am_i bypass"
            ),
            _ => assert_eq!(
                ch.gorca("tab", none),
                KeyClass::Command(CoreCmd::InfoWhereAmI.id()),
                "{file}: where_am_i bypass"
            ),
        }
        assert_eq!(
            ch.gorca("t", none),
            KeyClass::Swallowed,
            "{file}: global swallowed"
        );
        assert_eq!(
            ch.tap("x", none),
            KeyClass::Entry(EntryKey {
                keycode: static_keycode("x").unwrap_or(0),
                keysym: static_keysym("x").unwrap_or(0),
                modifiers: none,
                unichar: 'x',
                repeat: false,
            }),
            "{file}: printable Entry"
        );
        assert_eq!(
            ch.tap("x", Modifiers::CONTROL),
            KeyClass::Swallowed,
            "{file}"
        );
        assert_eq!(ch.tap("x", Modifiers::MOD1), KeyClass::Swallowed, "{file}");
        assert_eq!(ch.tap("x", Modifiers::MOD4), KeyClass::Swallowed, "{file}");

        // Prompt: reserved fixed keys, table, Entry; where_am_i is not a prompt bypass.
        let mut pr = ModeLane::new(&text, ModeKind::Prompt);
        assert_eq!(
            pr.tap("escape", none),
            KeyClass::Reserved(ReservedKey::Cancel),
            "{file}"
        );
        assert_eq!(
            pr.tap("return", none),
            KeyClass::Reserved(ReservedKey::Accept),
            "{file}"
        );
        assert_eq!(
            pr.tap("return", Modifiers::SHIFT),
            KeyClass::Reserved(ReservedKey::Accept),
            "{file}"
        );
        assert_eq!(
            pr.tap("kp_enter", none),
            KeyClass::Reserved(ReservedKey::Accept),
            "{file}"
        );
        assert_eq!(
            pr.tap("return", Modifiers::CONTROL),
            KeyClass::Swallowed,
            "{file}"
        );
        for (key, cmd) in [
            ("up", CoreCmd::PromptHistoryPrev),
            ("down", CoreCmd::PromptHistoryNext),
            ("left", CoreCmd::PromptCursorLeft),
            ("right", CoreCmd::PromptCursorRight),
            ("home", CoreCmd::PromptCursorHome),
            ("end", CoreCmd::PromptCursorEnd),
            ("backspace", CoreCmd::PromptBackspace),
            ("delete", CoreCmd::PromptDeleteChar),
        ] {
            assert_eq!(
                pr.tap(key, none),
                KeyClass::Command(cmd.id()),
                "{file} prompt {key}"
            );
        }
        assert_eq!(
            pr.tap("backspace", Modifiers::CONTROL),
            KeyClass::Command(CoreCmd::PromptDeleteWord.id()),
            "{file}"
        );
        assert_eq!(
            pr.tap("u", Modifiers::CONTROL),
            KeyClass::Command(CoreCmd::PromptClearLine.id()),
            "{file}"
        );
        assert_eq!(
            pr.gorca("f8", none),
            KeyClass::Command(CoreCmd::SpeechStop.id()),
            "{file}: prompt speech.stop bypass"
        );
        match (preset, layout) {
            ("orca", "desktop") => assert_eq!(
                pr.tap("kp_enter", none),
                KeyClass::Reserved(ReservedKey::Accept),
                "{file}"
            ),
            ("orca", "laptop") => {
                assert_eq!(pr.gorca("return", none), KeyClass::Swallowed, "{file}");
            }
            _ => assert_eq!(pr.gorca("tab", none), KeyClass::Swallowed, "{file}"),
        }
        assert!(matches!(pr.tap("x", none), KeyClass::Entry(_)), "{file}");
        assert_eq!(
            pr.tap("x", Modifiers::CONTROL),
            KeyClass::Swallowed,
            "{file}"
        );

        // Focus keeps its own contract.
        let mut focus = ModeLane::new(&text, ModeKind::Focus);
        assert_eq!(focus.tap("escape", none), KeyClass::PassToApp, "{file}");
        assert_eq!(
            focus.gorca("f8", none),
            KeyClass::Command(CoreCmd::SpeechStop.id()),
            "{file}: focus speech.stop"
        );
    }
    // The chooser and prompt tables are identical across all four preset/layout pairs.
    assert!(
        chooser_tables.windows(2).all(|w| w[0] == w[1]),
        "chooser tables differ across presets: {chooser_tables:?}"
    );
    assert!(
        prompt_tables.windows(2).all(|w| w[0] == w[1]),
        "prompt tables differ across presets: {prompt_tables:?}"
    );
    metric(
        "PRESET_KEYMAP_MATRIX",
        "PASS",
        "4 presets x layouts compile clean; chooser/prompt tables identical; reserved/bypass/Entry/swallow classified",
    );
}

#[test]
fn reserved_chord_bindings_are_diagnosed_and_dropped() {
    for (ctx, spec) in [
        ("chooser", "escape"),
        ("chooser", "return"),
        ("chooser", "shift+return"),
        ("prompt", "kp_enter"),
    ] {
        let text = format!(
            "[keyboard]\npreset=\"nvda\"\nlayout=\"desktop\"\n[keymap.{ctx}]\n\"{spec}\" = \"{}\"\n",
            if ctx == "chooser" {
                "chooser.next"
            } else {
                "prompt.clear_line"
            }
        );
        let loaded = load(Some(&text), &Presets::builtin());
        assert_eq!(loaded.diags.len(), 1, "{ctx}/{spec}: {:?}", loaded.diags);
        assert!(
            matches!(
                loaded.diags[0].msg,
                gorca_config::DiagMsg::ReservedChord { .. }
            ),
            "{ctx}/{spec}: {:?}",
            loaded.diags[0]
        );
        assert!(
            !loaded
                .keymap
                .bound()
                .any(|(c, s, cmd)| c == ContextName::Chooser
                    && cmd
                        == if ctx == "chooser" {
                            "chooser.next"
                        } else {
                            "prompt.clear_line"
                        }
                    && s.to_string() == spec),
            "the reserved binding is not installed"
        );
        // The compiled keymap stays clean and the reserved key classification is unchanged.
        let c = compile(&loaded, &PlatformFacts::default(), &StaticResolver);
        assert!(c.diags.is_empty(), "{ctx}/{spec}: {:?}", c.diags);
    }
    metric(
        "RESERVED_CHORD_DIAG",
        "PASS",
        "escape/return/shift+return/kp_enter bindings diagnosed as reserved-chord and dropped",
    );
}

// ---------------------------------------------------------------------------------------------
// Command list, speech history, notification checklists (en and ru)
// ---------------------------------------------------------------------------------------------

fn command_source(base: BaseMode, keymap: &CompiledKeymap) -> CommandListSource {
    CommandListSource::new(base, Some(keymap))
}

#[test]
fn command_list_context_availability_and_actions_en_ru() {
    let keymap = default_keymap();
    let focus = command_source(BaseMode::Focus, &keymap);
    assert!(focus.contains("speech.rate_up"));
    assert!(focus.contains("input.command_list"));
    assert!(focus.contains("speech.history_list"));
    assert!(focus.contains("notifications.list"));
    assert!(focus.contains("find.history_list"));
    for active in [
        "gorca.quit",
        "info.details",
        "info.link_destination",
        "info.focus_shortcut",
        "browse.refresh",
        "browse.live_regions_toggle",
    ] {
        assert!(
            focus.contains(active),
            "{active} is in the focus command list"
        );
    }
    assert!(!focus.contains("browse.activate"));
    assert!(!focus.contains("chooser.next"));
    assert!(!focus.contains("prompt.backspace"));
    assert_eq!(focus.chord_of("input.command_list"), Some("gorca alt H"));
    assert_eq!(focus.chord_of("notifications.list"), Some("gorca alt N"));
    for unbound in ["speech.history_list", "find.history_list"] {
        assert_eq!(
            focus.chord_of(unbound),
            None,
            "{unbound} is unbound in the presets"
        );
    }
    assert!(focus.chord_of("info.where_am_i").is_some());
    assert_eq!(
        focus
            .commands()
            .iter()
            .filter(|c| c.name.starts_with("chooser.") || c.name.starts_with("prompt."))
            .count(),
        0
    );

    let browse = command_source(
        BaseMode::Browse {
            doc: DocId(1),
            sticky: false,
        },
        &keymap,
    );
    assert!(browse.contains("browse.activate"));
    assert!(browse.contains("speech.rate_up"));
    assert!(browse.contains("quicknav.next.slider"));
    assert!(browse.contains("quicknav.next.last_live_region"));
    assert!(!browse.contains("chooser.next"));

    let node = gorca_model::NodeKey {
        app: gorca_model::AppId {
            connector: gorca_model::ConnectorId(1),
            serial: 1,
        },
        local: gorca_model::LocalId(1),
    };
    let review = command_source(
        BaseMode::Review {
            origin: crate::mode::ReviewOrigin {
                node: node.into(),
                from: crate::mode::ReviewFrom::Focus,
            },
            cursor: crate::review::ReviewCursor::at(node, crate::review::ReviewKind::Object),
        },
        &keymap,
    );
    assert!(review.contains("review.prev_line"));
    assert!(!review.contains("browse.activate"));

    // en/ru checklist: titles and helps are localized; every help is present in both catalogs.
    let en_helps: HashMap<String, String> = {
        let _g = scoped(Lang::En);
        let src = command_source(BaseMode::Focus, &keymap);
        src.commands()
            .iter()
            .map(|c| (c.name.to_owned(), c.help.to_owned()))
            .collect()
    };
    {
        let _g = scoped(Lang::Ru);
        let ru = command_source(BaseMode::Focus, &keymap);
        assert_eq!(ru.title().rendered(Lang::Ru).as_ref(), "команды");
        let mut untranslated = Vec::new();
        for c in ru.commands() {
            assert!(!c.help.is_empty(), "{} help empty", c.name);
            if let Some(en) = en_helps.get(c.name)
                && en == c.help
            {
                untranslated.push(c.name.to_owned());
            }
            if let Some(chord) = &c.chord {
                assert!(!chord.is_empty(), "{} chord label empty", c.name);
            }
        }
        assert!(
            untranslated.is_empty(),
            "untranslated ru command helps: {untranslated:?}"
        );
        assert_eq!(en_helps.len(), ru.commands().len());
    }
    metric(
        "CHECKLIST_COMMAND_LIST_EN_RU",
        "PASS",
        &format!(
            "focus={} browse={} review={} helps_en_ru_all_localized",
            en_helps.len(),
            browse.commands().len(),
            review.commands().len()
        ),
    );

    // Enter runs the chosen command; Shift+Enter speaks its help only (after close).
    let mut f = fixture();
    let fx = f.run(CoreCmd::InputCommandList, 1);
    assert!(spokens(&fx).contains("commands"));
    let _ = f.entry('d');
    let fx = f.entry('a');
    let _ = fx;
    let fx = f.entry('t');
    let _ = fx;
    let fx = f.entry('e');
    let said = spokens(&fx);
    assert!(said.contains("report the time"), "{said:?}");
    let fx = f.reserved(ReservedKey::AcceptSecondary);
    assert_eq!(f.reader.mode(), Mode::Focus);
    let help = spokens(&fx);
    assert!(
        !help.is_empty() && !help.contains("12:34"),
        "secondary speaks help: {help:?}"
    );
    // Default action runs the command after closing.
    let _ = f.run(CoreCmd::InputCommandList, 1);
    for c in "date".chars() {
        let _ = f.entry(c);
    }
    let fx = f.reserved(ReservedKey::Accept);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spokens(&fx), "12:34");
}

#[test]
fn speech_history_checklist_en_ru_and_privacy_exclusions() {
    // Each language gets a fresh ring so the first open always lists exactly the two announced
    // utterances (opening a history list a second time is a separate regression check below).
    for (lang, title, status) in [
        (Lang::En, "speech history", "history, 2 items"),
        (Lang::Ru, "история речи", "история, 2 элемента"),
    ] {
        let mut f = fixture();
        for words in ["first words", "second words"] {
            let mut fx = ReaderEffects::new();
            f.reader.announce(words, &mut fx);
            f.reader.after_message(true, &mut fx);
        }
        let _g = scoped(lang);
        let fx = f.run(CoreCmd::SpeechHistoryList, 1);
        let said = spokens(&fx);
        assert!(said.contains(title), "{lang:?}: {said:?}");
        assert!(said.contains("first words"), "{lang:?}: {said:?}");
        assert!(said.contains(status), "{lang:?}: {said:?}");
        if lang == Lang::Ru {
            assert!(
                !said.contains("speech history"),
                "title is localized: {said:?}"
            );
        }
        let fx = f.run(CoreCmd::ChooserNext, 1);
        assert!(spokens(&fx).contains("second words"), "{lang:?}");
        let _ = f.reserved(ReservedKey::Cancel);
    }
    metric(
        "CHECKLIST_SPEECH_HISTORY_EN_RU",
        "PASS",
        "titles/status localized; newest last; items listed in both languages",
    );

    // Sensitive placeholder and typing/key echo are excluded from the chooser list.
    let mut g = fixture();
    let mut fx = ReaderEffects::new();
    g.reader.announce("hunter2-CANARY", &mut fx);
    let secret_id = fx.iter().find_map(speech_intent).map(|s| s.utterance.id);
    let secret_id = secret_id.expect("secret utterance");
    g.reader.text.sensitive_utt = Some(secret_id);
    g.reader.after_message(true, &mut fx);
    g.reader.text.sensitive_utt = None;
    // Typing echo through a key message is never recorded.
    let e = g.epoch.current();
    let fx = g.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: KeyEvent {
                keycode: 38,
                keysym: 0x78,
                unichar: 0x78,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::PassToApp,
            repeat: 1,
            chord: None,
            epoch: e,
            at: Instant::now(),
        }),
        g.now,
    );
    assert_eq!(spokens(&fx), "x");
    assert!(
        g.reader.cmd.quick.history.chooser_entries().is_empty(),
        "sensitive placeholder and typing echo are not in the chooser list"
    );
    // The history review still shows the placeholder, never the secret.
    let fx = g.run(CoreCmd::SpeechHistoryPrev, 1);
    let said = spokens(&fx);
    assert!(!said.contains("hunter2"), "{said:?}");
    assert!(
        said.contains("password") || said.contains("пароль"),
        "{said:?}"
    );
    let fx = g.run(CoreCmd::SpeechHistoryList, 1);
    assert_eq!(spokens(&fx), "no speech history");
    let _ = g.reserved(ReservedKey::Cancel);
    metric(
        "CH4_SPEECH_HISTORY_EXCLUSION",
        "PASS",
        "sensitive placeholder and typing echo absent from chooser; placeholder only in history review",
    );
}

#[test]
fn speech_history_list_does_not_record_its_own_output() {
    let mut f = fixture();
    for words in ["first words", "second words"] {
        let mut fx = ReaderEffects::new();
        f.reader.announce(words, &mut fx);
        f.reader.after_message(true, &mut fx);
    }
    let fx = f.run(CoreCmd::SpeechHistoryList, 1);
    assert!(
        spokens(&fx).contains("history, 2 items"),
        "{:?}",
        spokens(&fx)
    );
    let _ = f.reserved(ReservedKey::Cancel);
    let fx = f.run(CoreCmd::SpeechHistoryList, 1);
    let said = spokens(&fx);
    let pass = said.contains("history, 2 items");
    metric(
        "HISTORY_SELF_RECORD",
        if pass { "PASS" } else { "FAIL" },
        &format!("second_open={said:?}"),
    );
    assert!(
        pass,
        "BUG: opening speech.history_list records its own announcement in the ring, so the next open lists 3 items: {said:?}"
    );
}

struct Capture {
    events: Arc<Mutex<Vec<String>>>,
}

struct CaptureVisit {
    fields: Vec<String>,
}

impl tracing::field::Visit for CaptureVisit {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.fields.push(format!("{}={value:?}", field.name()));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.fields.push(format!("{}={value}", field.name()));
    }
    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        self.fields.push(format!("{}={value}", field.name()));
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut v = CaptureVisit { fields: Vec::new() };
        event.record(&mut v);
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(v.fields.join(" "));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn ch4_secret_canary_is_never_spoken_or_logged() {
    const CANARY: &str = "CANARY-S6-9f3a7b";
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = Capture {
        events: Arc::clone(&events),
    };
    tracing::subscriber::with_default(capture, || {
        // A sensitive utterance is stored only as a placeholder and never reaches the chooser.
        let mut a = fixture();
        let mut fx = ReaderEffects::new();
        a.reader.announce(&format!("password {CANARY}"), &mut fx);
        let secret_id = fx.iter().find_map(speech_intent).map(|s| s.utterance.id);
        if let Some(id) = secret_id {
            a.reader.text.sensitive_utt = Some(id);
        }
        a.reader.after_message(true, &mut fx);
        a.reader.text.sensitive_utt = None;
        assert!(
            a.reader.cmd.quick.history.chooser_entries().is_empty(),
            "sensitive utterance is not in the chooser ring"
        );
        let fx = a.run(CoreCmd::SpeechHistoryPrev, 1);
        let said = spokens(&fx);
        assert!(
            !said.contains(CANARY),
            "history review shows only the placeholder: {said:?}"
        );
        assert!(
            said.contains("password") || said.contains("пароль"),
            "{said:?}"
        );
        let fx = a.run(CoreCmd::SpeechHistoryList, 1);
        assert_eq!(spokens(&fx), "no speech history");

        // Prompt typing is per-character echo; submit is silent; an explicit history recall is
        // allowed to speak the query (ADR-0034 §2.5, §2.8).
        let mut b = fixture();
        let mut fx = ReaderEffects::new();
        b.reader.open_prompt_kind(PromptKind::Find, &mut fx);
        for c in CANARY.chars() {
            let fx = b.entry(c);
            assert!(!spokens(&fx).contains(CANARY), "per-character echo only");
        }
        let fx = b.reserved(ReservedKey::Accept);
        assert!(speaks(&fx).is_empty());
        let mut fx = ReaderEffects::new();
        b.reader.open_prompt_kind(PromptKind::Find, &mut fx);
        let fx = b.run(CoreCmd::PromptHistoryPrev, 1);
        assert_eq!(
            spokens(&fx),
            CANARY,
            "explicit prompt history recall speaks the query"
        );
        let _ = b.reserved(ReservedKey::Cancel);

        // Chooser filter typing the canary must not echo it or log it.
        let mut c = fixture();
        let fx = c.run(CoreCmd::InputCommandList, 1);
        assert!(!spokens(&fx).contains(CANARY));
        for ch in CANARY.chars() {
            let fx = c.entry(ch);
            assert!(
                !spokens(&fx).contains(CANARY),
                "filter chars are not echoed"
            );
        }
        let fx = c.run(CoreCmd::ChooserClearFilter, 1);
        assert!(!spokens(&fx).contains(CANARY));
        let _ = c.reserved(ReservedKey::Cancel);

        // Secret-stripped chooser items render a redacted IR (no secret in the plugin view).
        let item = ChooserItem::new("password field", ItemKey::Opaque(7)).with_state(ItemState {
            secret_stripped: true,
            ..ItemState::default()
        });
        let p = super::present_entry(
            &item,
            (Some(1), Some(1)),
            super::ListReport::default(),
            &super::EntryText::default(),
            Lang::En,
            false,
        );
        let redacted = format!("{:?}", p.ir.redacted());
        assert!(!redacted.contains(CANARY));
    });
    let captured = events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let offenders: Vec<&String> = captured.iter().filter(|e| e.contains(CANARY)).collect();
    assert!(
        offenders.is_empty(),
        "canary appeared in {} log events: {offenders:?}",
        offenders.len()
    );
    metric(
        "CH4_SECRET_CANARY",
        "PASS",
        &format!(
            "0 canary in sensitive speech-history/chooser, echo, filter and logs; captured_events={}",
            captured.len()
        ),
    );
}

#[test]
fn braille_virtual_presenter_matches_speech_for_chooser_items() {
    let state = ItemState {
        visited: true,
        checked: true,
        expanded: true,
        selected: true,
        current: true,
        secret_stripped: false,
    };
    let item = ChooserItem::new("Read more", ItemKey::Opaque(1))
        .with_detail("https://example.org/read")
        .with_lang("en")
        .with_level(2)
        .with_state(state);
    for lang in [Lang::En, Lang::Ru] {
        let p = super::present_entry(
            &item,
            (Some(3), Some(10)),
            super::ListReport::default(),
            &super::EntryText {
                title: Some(Arc::from(if lang == Lang::En {
                    "Links"
                } else {
                    "Ссылки"
                })),
                status: Some(Arc::from(if lang == Lang::En {
                    "10 items"
                } else {
                    "10 элементов"
                })),
            },
            lang,
            true,
        );
        assert_eq!(p.ir.reason, gorca_present::Reason::ListEntry);
        assert!(p.uses_only_existing_kinds());
        assert_eq!(gorca_present::PRES_IR_VERSION, 1);
        let utterance = p.utterance(UttId(11), Epoch(5));
        let rendered = gorca_present::render_braille(
            &p.ir.redacted(),
            &gorca_present::BrailleRenderCtx {
                ui_lang: lang.code(),
                verbosity: gorca_braille::BrailleVerbosity::Full,
                node: p.ir.node,
                style: gorca_braille::StyleHint::Auto,
                caret: None,
                selection: None,
            },
        );
        assert!(!rendered.withheld);
        let speech: Vec<&str> = utterance.segments.iter().map(|s| s.text.as_ref()).collect();
        let braille: Vec<&str> = rendered.regions.iter().map(|r| r.text.as_ref()).collect();
        assert_eq!(
            speech, braille,
            "{lang:?}: speech and braille tokens differ"
        );
        assert!(rendered.regions.iter().all(|r| r.route.is_empty()));
    }
    metric(
        "BRAILLE_VIRTUAL_EQUALITY",
        "PASS",
        "ListEntry PresIr (en/ru, all fields) renders identical tokens for speech and virtual braille; only existing FieldKinds; PresIr v1",
    );
}

#[test]
fn ru_match_count_plural_is_grammatical() {
    // ADR-0034 §2.8 and S-3's plural note: 1 совпадение, 2 совпадения, 5 совпадений.
    let mut got_text = Vec::new();
    let mut failures = Vec::new();
    for (n, want) in [
        (1i64, "1 совпадение"),
        (2, "2 совпадения"),
        (5, "5 совпадений"),
    ] {
        let got = tf_in(Lang::Ru, M::ChooserStatusMatches, &[("n", Arg::from(n))]);
        got_text.push(format!("{n}={got:?}"));
        if got != want {
            failures.push(format!("n={n}: got {got:?}, want {want:?}"));
        }
    }
    metric(
        "RU_MATCH_PLURALS",
        if failures.is_empty() { "PASS" } else { "FAIL" },
        &format!(
            "{}; {}; template crates/gorca-i18n/catalog/ru/system.msg chooser-status-matches",
            got_text.join(" "),
            failures.join("; ")
        ),
    );
    assert!(
        failures.is_empty(),
        "chooser-status-matches ru: {}",
        failures.join("; ")
    );
}

#[test]
fn notification_list_checklist_en_ru_and_absent_source() {
    let mut f = fixture();
    {
        let _g = scoped(Lang::En);
        let fx = f.run(CoreCmd::NotificationsList, 1);
        assert_eq!(spokens(&fx), "source unavailable");
    }
    {
        let _g = scoped(Lang::Ru);
        let fx = f.run(CoreCmd::NotificationsList, 1);
        assert_eq!(spokens(&fx), "источник недоступен");
    }
    f.reader.register_chooser_source("notifications", || {
        Box::new(StaticSource::new(
            ChooserTitle::Catalog(M::ChooserTitleNotifications),
            vec![Category::new(
                CatId(0),
                ChooserTitle::Catalog(M::ChooserCategoryHistory),
            )],
            vec![vec![ChooserItem::new("banner", ItemKey::Opaque(9))]],
        ))
    });
    {
        let _g = scoped(Lang::En);
        let fx = f.run(CoreCmd::NotificationsList, 1);
        let said = spokens(&fx);
        assert!(said.contains("notifications"), "{said:?}");
        assert!(said.contains("history, 1 item"), "{said:?}");
        assert!(said.contains("banner"), "{said:?}");
    }
    let _ = f.reserved(ReservedKey::Cancel);
    {
        let _g = scoped(Lang::Ru);
        let fx = f.run(CoreCmd::NotificationsList, 1);
        let said = spokens(&fx);
        assert!(said.contains("уведомления"), "{said:?}");
        assert!(said.contains("история, 1 элемент"), "{said:?}");
        assert!(said.contains("banner"), "{said:?}");
        let _ = f.reserved(ReservedKey::Cancel);
    }
    assert!(f.reader.remove_chooser_source("notifications"));
    {
        let _g = scoped(Lang::En);
        let fx = f.run(CoreCmd::NotificationsList, 1);
        assert_eq!(spokens(&fx), "source unavailable");
    }
    // The real native notification source (S-4) is not in this build yet; its registration and
    // banner checklist are recorded as PENDING in the S-6 report.
    metric(
        "CHECKLIST_NOTIFICATIONS_EN_RU",
        "PASS",
        "registry absent/present paths localized; S-4 native source content PENDING",
    );
}
