// SPDX-License-Identifier: GPL-3.0-or-later
//! Extension chooser source port acceptance tests (ADR-0034 §2.9, §2.7 S-6, plan §S-6).
//!
//! A fake extension actor (`ExtChooserPort`) stands in for a slow or broken extension. These
//! integration tests drive the public [`ExtChooserSource`] adapter directly and through the real
//! [`Reader`] (`notifications.list` is the public named-source hook at this revision): the 250 ms
//! interactive deadline, late and stale pages, crash/unavailable, malformed over-64-item and
//! over-32-KiB pages, label sanitization, action mapping and validation.
#![allow(
    clippy::pedantic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gorca_core::chooser::ext::{
    ExtChooserPort, ExtItem, ExtItemAction, ExtItemState, ExtPage, ExtPageReply, ExtPageRequest,
    ExtReplySink,
};
use gorca_core::chooser::{
    CatId, Category, ChooserAction, ChooserOut, ChooserPageListener, ChooserPageMsg, ChooserSource,
    ChooserTitle, EXT_PAGE_DEADLINE, FoldedFilter, ItemKey, MAX_EXT_PAGE_BYTES, MAX_EXT_PAGE_ITEMS,
    PageError, PageResult,
};
use gorca_core::{
    ChooserId, CoreCmd, MirrorDirectory, Mode, ModeKeys, Reader, ReaderEffect, ReaderMsg,
};
use gorca_ext_host::{ExtChooserCounters, ExtChooserSource};
use gorca_input_api::{KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey};
use gorca_model::Epoch;
use gorca_rt::EpochCell;

// ---------------------------------------------------------------------------------------------
// Fake host and listener
// ---------------------------------------------------------------------------------------------

struct ScriptedHost {
    queued: Mutex<VecDeque<(ExtPageRequest, ExtReplySink)>>,
}

impl ScriptedHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queued: Mutex::new(VecDeque::new()),
        })
    }

    fn take(&self) -> Option<(ExtPageRequest, ExtReplySink)> {
        self.queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    fn pending(&self) -> usize {
        self.queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl ExtChooserPort for ScriptedHost {
    fn request(&self, req: ExtPageRequest, reply: ExtReplySink) {
        self.queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back((req, reply));
    }
}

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

    fn wait_for(&self, n: usize, timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self
                .msgs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
                >= n
            {
                return true;
            }
            if start.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn title() -> ChooserTitle {
    ChooserTitle::text("extension items", None)
}

fn categories() -> Vec<Category> {
    vec![
        Category::new(CatId(0), ChooserTitle::text("all", None)),
        Category::new(CatId(1), ChooserTitle::text("recent", None)),
    ]
}

fn source(host: Arc<ScriptedHost>) -> ExtChooserSource {
    ExtChooserSource::new(
        "ext-test",
        "items",
        title(),
        categories(),
        host as Arc<dyn ExtChooserPort>,
    )
}

fn item(label: &str, key: u64) -> ExtItem {
    ExtItem {
        label: label.to_owned(),
        detail: Some("detail".to_owned()),
        lang: None,
        key,
        level: Some(2),
        state: ExtItemState::default(),
        actions: vec![ExtItemAction::Activate, ExtItemAction::ExtEffect(7)],
    }
}

fn page_of(items: Vec<ExtItem>) -> ExtPage {
    ExtPage {
        total: Some(items.len()),
        more: false,
        items,
    }
}

/// Ask for one page and answer it synchronously through the fake host.
fn round_trip(
    src: &mut ExtChooserSource,
    host: &ScriptedHost,
    out: &ChooserOut,
    collector: &Collector,
    generation: u32,
    reply: ExtPageReply,
) -> ChooserPageMsg {
    let result = src.page(0, 0..64, FoldedFilter::default(), generation, out);
    assert_eq!(result, PageResult::Pending);
    let (req, sink) = host.take().expect("request expected");
    assert_eq!(req.generation, generation);
    sink(reply);
    let mut msgs = collector.take();
    assert_eq!(msgs.len(), 1, "one page answer expected");
    msgs.remove(0)
}

// ---------------------------------------------------------------------------------------------
// Adapter contract
// ---------------------------------------------------------------------------------------------

#[test]
fn page_request_contract_and_sanitized_reply_with_actions() {
    assert_eq!(EXT_PAGE_DEADLINE, Duration::from_millis(250));
    assert_eq!(MAX_EXT_PAGE_ITEMS, 64);
    assert_eq!(MAX_EXT_PAGE_BYTES, 32 * 1024);

    let host = ScriptedHost::new();
    let mut src = source(Arc::clone(&host));
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 4, Some(collector.clone()));
    let result = src.page(1, 64..128, FoldedFilter::new("qu"), 9, &out);
    assert_eq!(result, PageResult::Pending);

    let (req, reply) = host.take().expect("request expected");
    assert_eq!(req.ext.as_ref(), "ext-test");
    assert_eq!(req.source.as_ref(), "items");
    assert_eq!(req.category, 1);
    assert_eq!(req.range, 64..128);
    assert_eq!(req.filter.as_str(), "qu");
    assert_eq!(req.generation, 9);
    assert_eq!(req.deadline, EXT_PAGE_DEADLINE);
    assert_eq!(src.counters().requests.load(Ordering::Relaxed), 1);

    let mut first = item("  First\nitem\t ", 10);
    first.detail = Some("de\ntail".to_owned());
    first.lang = Some(" ru ".to_owned());
    first.level = Some(3);
    first.state = ExtItemState {
        checked: true,
        current: true,
        ..ExtItemState::default()
    };
    let mut second = item("Second", 11);
    second.detail = None;
    second.lang = Some("  ".to_owned());
    second.level = None;
    second.state = ExtItemState::default();
    second.actions.clear();
    reply(ExtPageReply::Page(ExtPage {
        items: vec![first, second],
        total: Some(2),
        more: false,
    }));

    let msgs = collector.take();
    assert_eq!(msgs.len(), 1);
    let msg = &msgs[0];
    assert_eq!((msg.id, msg.generation, msg.req), (ChooserId(1), 9, 4));
    let Ok(page) = &msg.result else {
        panic!("page expected: {:?}", msg.result);
    };
    assert_eq!(page.total, Some(2));
    assert!(!page.more);
    assert_eq!(page.items.len(), 2);

    let first_item = &page.items[0];
    assert_eq!(first_item.label.as_ref(), "Firstitem");
    assert_eq!(
        first_item.detail.as_ref().map(AsRef::as_ref),
        Some("detail")
    );
    assert_eq!(first_item.lang.as_deref(), Some("ru"));
    assert_eq!(first_item.level, Some(3));
    assert_eq!(first_item.key, ItemKey::Opaque(10));
    assert!(first_item.state.checked && first_item.state.current);
    assert_eq!(
        src.actions(first_item).as_slice(),
        [ChooserAction::Activate, ChooserAction::ExtEffect(7)]
    );
    assert!(src.validate(first_item));

    let second_item = &page.items[1];
    assert_eq!(second_item.label.as_ref(), "Second");
    assert_eq!(second_item.detail, None);
    assert_eq!(second_item.lang, None);
    assert_eq!(
        src.actions(second_item).as_slice(),
        [ChooserAction::Activate]
    );
    assert!(src.validate(second_item));

    let unknown = gorca_core::chooser::ChooserItem::new("ghost", ItemKey::Opaque(999));
    assert!(!src.validate(&unknown));
    assert_eq!(src.actions(&unknown).as_slice(), [ChooserAction::Activate]);
    assert_eq!(src.title(), title());
    assert_eq!(src.categories().len(), 2);
    assert_eq!(src.count(0, &FoldedFilter::default()), None);
    let c = src.counters();
    assert_eq!(c.pages.load(Ordering::Relaxed), 1);
    assert_eq!(c.malformed_pages.load(Ordering::Relaxed), 0);
    assert_eq!(c.timeouts.load(Ordering::Relaxed), 0);
    assert_eq!(c.unavailable.load(Ordering::Relaxed), 0);
}

#[test]
fn exact_page_limits_pass_and_over_limit_pages_are_malformed() {
    let host = ScriptedHost::new();
    let mut src = source(Arc::clone(&host));
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));

    // Exactly 64 items and exactly 32 KiB are accepted.
    let sixty_four: Vec<_> = (0..64u64).map(|i| item("a", i)).collect();
    let msg = round_trip(
        &mut src,
        &host,
        &out,
        &collector,
        1,
        ExtPageReply::Page(ExtPage {
            items: sixty_four,
            total: Some(64),
            more: false,
        }),
    );
    let Ok(page) = msg.result else {
        panic!("64-item page accepted: {:?}", msg.result);
    };
    assert_eq!(page.items.len(), 64);

    // 32 KiB exact: 64 items of the 512-character label cap (the raw byte cap still accepts it).
    let exact_label = "a".repeat(512);
    let exact_items: Vec<_> = (0..64_u64)
        .map(|i| ExtItem {
            label: exact_label.clone(),
            detail: None,
            lang: None,
            key: i + 1,
            level: None,
            state: ExtItemState::default(),
            actions: Vec::new(),
        })
        .collect();
    let msg = round_trip(
        &mut src,
        &host,
        &out,
        &collector,
        2,
        ExtPageReply::Page(ExtPage {
            items: exact_items,
            total: Some(64),
            more: false,
        }),
    );
    let Ok(page) = msg.result else {
        panic!("exact 32 KiB page accepted: {:?}", msg.result);
    };
    assert_eq!(page.items.len(), MAX_EXT_PAGE_ITEMS);
    assert_eq!(page.items[0].label.as_ref().len(), 512);

    // 65 items: rejected whole, never truncated mid-item.
    let sixty_five: Vec<_> = (0..65u64).map(|i| item(&format!("i{i}"), i)).collect();
    let msg = round_trip(
        &mut src,
        &host,
        &out,
        &collector,
        3,
        ExtPageReply::Page(ExtPage {
            items: sixty_five,
            total: None,
            more: false,
        }),
    );
    assert_eq!(msg.result, Err(PageError::Malformed));

    // 32 KiB + 1 byte in the raw fields: rejected whole (labels are capped at 512 characters,
    // so the excess comes from the details).
    let over: Vec<_> = (0..64_u64)
        .map(|i| ExtItem {
            label: "x".repeat(512),
            detail: Some("y".to_owned()),
            lang: None,
            key: i + 1,
            level: None,
            state: ExtItemState::default(),
            actions: Vec::new(),
        })
        .collect();
    let msg = round_trip(
        &mut src,
        &host,
        &out,
        &collector,
        4,
        ExtPageReply::Page(ExtPage {
            items: over,
            total: Some(64),
            more: false,
        }),
    );
    assert_eq!(msg.result, Err(PageError::Malformed));
    let c = src.counters();
    assert_eq!(c.malformed_pages.load(Ordering::Relaxed), 2);
    assert_eq!(c.pages.load(Ordering::Relaxed), 2);
}

#[test]
fn slow_host_times_out_and_late_reply_is_dropped() {
    let host = ScriptedHost::new();
    let deadline = Duration::from_millis(30);
    let mut src = source(Arc::clone(&host)).with_deadline(deadline);
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
    let start = Instant::now();
    let result = src.page(0, 0..64, FoldedFilter::default(), 1, &out);
    assert_eq!(result, PageResult::Pending);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "page() must return without waiting for the extension actor"
    );
    let (req, late_reply) = host.take().expect("request expected");
    assert_eq!(req.deadline, deadline);
    assert!(collector.take().is_empty(), "no answer before the timeout");

    assert!(
        collector.wait_for(1, Duration::from_secs(2)),
        "the deadline timer must deliver a timeout"
    );
    assert!(start.elapsed() >= deadline);
    let msgs = collector.take();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].generation, 1);
    assert_eq!(msgs[0].result, Err(PageError::Timeout));

    // The actor finally answers: the gate drops it, the listener stays silent.
    late_reply(ExtPageReply::Page(page_of(vec![item("late", 1)])));
    std::thread::sleep(Duration::from_millis(20));
    assert!(
        collector.take().is_empty(),
        "a page after the timeout must never reach the chooser"
    );
    let c = src.counters();
    assert_eq!(c.timeouts.load(Ordering::Relaxed), 1);
    assert!(c.late_dropped.load(Ordering::Relaxed) >= 1);
    assert_eq!(c.pages.load(Ordering::Relaxed), 0);
}

#[test]
fn stale_generation_reply_and_stale_timeout_are_dropped() {
    // A reply of an older generation while a newer generation is in flight is dropped.
    let host = ScriptedHost::new();
    let mut src = source(Arc::clone(&host));
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
    assert_eq!(
        src.page(0, 0..64, FoldedFilter::default(), 1, &out),
        PageResult::Pending
    );
    let (req1, reply1) = host.take().expect("gen 1 request");
    assert_eq!(
        src.page(0, 0..64, FoldedFilter::new("a"), 2, &out),
        PageResult::Pending
    );
    let (req2, reply2) = host.take().expect("gen 2 request");
    assert_eq!((req1.generation, req2.generation), (1, 2));
    assert_eq!(req2.filter.as_str(), "a");

    reply1(ExtPageReply::Page(page_of(vec![item("old", 1)])));
    assert!(
        collector.take().is_empty(),
        "stale generation reply dropped"
    );
    assert!(src.counters().stale_dropped.load(Ordering::Relaxed) >= 1);
    reply2(ExtPageReply::Page(page_of(vec![item("new", 2)])));
    let msgs = collector.take();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].generation, 2);
    assert!(matches!(&msgs[0].result, Ok(p) if p.items[0].label.as_ref() == "new"));

    // The timeout of a superseded request is dropped too; the latest generation still answers.
    let host = ScriptedHost::new();
    let deadline = Duration::from_millis(25);
    let mut src = source(Arc::clone(&host)).with_deadline(deadline);
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(2), 1, Some(collector.clone()));
    assert_eq!(
        src.page(0, 0..64, FoldedFilter::default(), 1, &out),
        PageResult::Pending
    );
    let (_req1, _never_answered) = host.take().expect("gen 1 request");
    assert_eq!(
        src.page(0, 0..64, FoldedFilter::new("b"), 2, &out),
        PageResult::Pending
    );
    let (req2, reply2) = host.take().expect("gen 2 request");
    assert_eq!(req2.generation, 2);
    reply2(ExtPageReply::Page(page_of(vec![item("fresh", 3)])));
    let msgs = collector.take();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].generation, 2);
    assert!(msgs[0].result.is_ok());
    // The superseded generation 1 timer fires after its deadline: dropped, no second answer.
    std::thread::sleep(deadline + Duration::from_millis(30));
    assert!(
        collector.take().is_empty(),
        "a stale generation timeout must not error the current page"
    );
    assert!(src.counters().stale_dropped.load(Ordering::Relaxed) >= 1);
}

#[test]
fn unavailable_reply_maps_to_page_error_unavailable() {
    let host = ScriptedHost::new();
    let mut src = source(Arc::clone(&host));
    let collector = Arc::new(Collector::default());
    let out = ChooserOut::new(ChooserId(1), 1, Some(collector.clone()));
    let msg = round_trip(
        &mut src,
        &host,
        &out,
        &collector,
        1,
        ExtPageReply::Unavailable("trap: extension faulted".to_owned()),
    );
    assert_eq!(msg.result, Err(PageError::Unavailable));
    assert_eq!(src.counters().unavailable.load(Ordering::Relaxed), 1);
    assert_eq!(src.counters().pages.load(Ordering::Relaxed), 0);
}

// ---------------------------------------------------------------------------------------------
// End-to-end through the real Reader (public named-source hook)
// ---------------------------------------------------------------------------------------------

fn key(cmd: CoreCmd, epoch: Epoch) -> KeyIntent {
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
        repeat: 1,
        chord: None,
        epoch,
        at: Instant::now(),
    }
}

fn cancel_key(epoch: Epoch) -> KeyIntent {
    KeyIntent {
        event: KeyEvent {
            keycode: 0,
            keysym: 0,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Reserved(ReservedKey::Cancel),
        repeat: 1,
        chord: None,
        epoch,
        at: Instant::now(),
    }
}

fn spoken(fx: &[ReaderEffect]) -> String {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Speak(s) => Some(
                s.utterance
                    .segments
                    .iter()
                    .map(|g| g.text.as_ref())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

struct Rig {
    reader: Reader,
    epoch: Arc<EpochCell>,
    host: Arc<ScriptedHost>,
    collector: Arc<Collector>,
    counters: Arc<Mutex<Option<Arc<ExtChooserCounters>>>>,
}

impl Rig {
    fn new(deadline: Duration) -> Self {
        let epoch = Arc::new(EpochCell::new());
        let host = ScriptedHost::new();
        let collector = Arc::new(Collector::default());
        let mut reader = Reader::new(
            Arc::clone(&epoch),
            Arc::new(MirrorDirectory::new()),
            ModeKeys::default(),
        )
        .with_chooser_listener(collector.clone());
        let counters: Arc<Mutex<Option<Arc<ExtChooserCounters>>>> = Arc::new(Mutex::new(None));
        let port: Arc<dyn ExtChooserPort> = host.clone();
        let slot = Arc::clone(&counters);
        reader.register_chooser_source("notifications", move || {
            let src = ExtChooserSource::new(
                "ext-test",
                "items",
                title(),
                categories(),
                Arc::clone(&port),
            )
            .with_deadline(deadline);
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(src.counters()));
            Box::new(src)
        });
        Self {
            reader,
            epoch,
            host,
            collector,
            counters,
        }
    }

    fn open(&mut self) -> Vec<ReaderEffect> {
        let e = self.epoch.advance();
        self.reader
            .handle(
                ReaderMsg::Key(key(CoreCmd::NotificationsList, e)),
                Instant::now(),
            )
            .to_vec()
    }

    fn deliver(&mut self, msg: ChooserPageMsg) -> Vec<ReaderEffect> {
        self.reader
            .handle(ReaderMsg::ChooserPage(msg), Instant::now())
            .to_vec()
    }

    fn cancel(&mut self) -> Vec<ReaderEffect> {
        let e = self.epoch.current();
        self.reader
            .handle(ReaderMsg::Key(cancel_key(e)), Instant::now())
            .to_vec()
    }

    fn counters(&self) -> Arc<ExtChooserCounters> {
        self.counters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .expect("source created on open")
    }
}

#[test]
fn reader_slow_host_times_out_without_blocking_and_keeps_chooser_open() {
    let deadline = Duration::from_millis(40);
    let mut rig = Rig::new(deadline);
    let fx = rig.open();
    assert!(matches!(rig.reader.mode(), Mode::Chooser { .. }), "{fx:?}");
    assert_eq!(
        rig.host.pending(),
        1,
        "the extension actor received the page request"
    );
    assert!(
        rig.collector.take().is_empty(),
        "the Reader returned while the host held the reply"
    );

    let (req, late_reply) = rig.host.take().expect("request expected");
    assert_eq!(req.deadline, deadline);
    assert_eq!(req.ext.as_ref(), "ext-test");
    assert_eq!(req.source.as_ref(), "items");
    assert_eq!(req.category, 0);
    assert_eq!(req.range, 0..64);
    assert!(req.filter.is_empty());

    assert!(
        rig.collector.wait_for(1, Duration::from_secs(2)),
        "the 40 ms deadline must time out the page"
    );
    let mut msgs = rig.collector.take();
    assert_eq!(msgs.len(), 1);
    let timeout = msgs.remove(0);
    assert_eq!(timeout.result, Err(PageError::Timeout));

    let fx = rig.deliver(timeout);
    assert_eq!(spoken(&fx), "source unavailable");
    assert!(
        matches!(rig.reader.mode(), Mode::Chooser { .. }),
        "a failed first page keeps the chooser open with its failure speech"
    );

    // The actor finally answers after the deadline: never applied, no new page to the Reader.
    late_reply(ExtPageReply::Page(page_of(vec![item("late", 1)])));
    std::thread::sleep(Duration::from_millis(20));
    assert!(rig.collector.take().is_empty());
    let counters = rig.counters();
    assert_eq!(counters.timeouts.load(Ordering::Relaxed), 1);
    assert!(counters.late_dropped.load(Ordering::Relaxed) >= 1);
    assert_eq!(counters.pages.load(Ordering::Relaxed), 0);

    let fx = rig.cancel();
    assert_eq!(rig.reader.mode(), Mode::Focus);
    assert!(
        !spoken(&fx).contains("late"),
        "the late page was never presented: {:?}",
        spoken(&fx)
    );
}

#[test]
fn reader_broken_and_malformed_hosts_speak_unavailable_and_stay_open() {
    // A crashed/disabled extension: Unavailable maps to the failure speech and keeps the mode.
    let mut broken = Rig::new(Duration::from_millis(250));
    let _ = broken.open();
    let (req, reply) = broken.host.take().expect("request expected");
    assert_eq!(req.deadline, EXT_PAGE_DEADLINE);
    reply(ExtPageReply::Unavailable("trap".to_owned()));
    let mut msgs = broken.collector.take();
    assert_eq!(msgs.len(), 1);
    let msg = msgs.remove(0);
    assert_eq!(msg.result, Err(PageError::Unavailable));
    let fx = broken.deliver(msg);
    assert_eq!(spoken(&fx), "source unavailable");
    assert!(matches!(broken.reader.mode(), Mode::Chooser { .. }));
    let _ = broken.cancel();
    assert_eq!(broken.reader.mode(), Mode::Focus);
    assert_eq!(broken.counters().unavailable.load(Ordering::Relaxed), 1);

    // An extension returning a malformed (>64 item) page: rejected whole, same clean failure.
    let mut malformed = Rig::new(Duration::from_millis(250));
    let _ = malformed.open();
    let (req, reply) = malformed.host.take().expect("request expected");
    assert_eq!(req.generation, 0, "a fresh chooser opens at generation 0");
    let too_many: Vec<_> = (0..65u64).map(|i| item(&format!("i{i}"), i)).collect();
    reply(ExtPageReply::Page(ExtPage {
        items: too_many,
        total: Some(65),
        more: false,
    }));
    let mut msgs = malformed.collector.take();
    assert_eq!(msgs.len(), 1);
    let msg = msgs.remove(0);
    assert_eq!(msg.result, Err(PageError::Malformed));
    let fx = malformed.deliver(msg);
    assert_eq!(spoken(&fx), "source unavailable");
    assert!(matches!(malformed.reader.mode(), Mode::Chooser { .. }));
    assert_eq!(
        malformed.counters().malformed_pages.load(Ordering::Relaxed),
        1
    );
    let _ = malformed.cancel();
    assert_eq!(malformed.reader.mode(), Mode::Focus);
}

#[test]
fn reader_applies_a_valid_ext_page_and_uses_the_adapter_actions() {
    let mut rig = Rig::new(Duration::from_millis(250));
    let _ = rig.open();
    let (req, reply) = rig.host.take().expect("request expected");
    assert_eq!(req.generation, 0, "a fresh chooser opens at generation 0");
    assert!(matches!(rig.reader.mode(), Mode::Chooser { .. }));
    reply(ExtPageReply::Page(ExtPage {
        items: vec![item("notes", 1), item("second", 2)],
        total: Some(2),
        more: false,
    }));
    let mut msgs = rig.collector.take();
    assert_eq!(msgs.len(), 1);
    let msg = msgs.remove(0);
    assert_eq!(msg.generation, 0);
    let Ok(p) = &msg.result else {
        panic!("page expected: {:?}", msg.result);
    };
    assert_eq!(p.items.len(), 2);
    assert_eq!(p.items[0].label.as_ref(), "notes");
    let fx = rig.deliver(msg);
    let said = spoken(&fx);
    assert!(said.contains("notes"), "first item spoken: {said:?}");
    assert!(matches!(rig.reader.mode(), Mode::Chooser { .. }));
    let c = rig.counters();
    assert_eq!(c.pages.load(Ordering::Relaxed), 1);
    let _ = rig.cancel();
    assert_eq!(rig.reader.mode(), Mode::Focus);
}
