// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader integration of the chooser and prompt (M15a S-2).

use std::ops::Range;
use std::sync::Mutex;
use std::time::Duration;

use gorca_input_api::{EntryKey, KeyClass, KeyEvent, KeyIntent, PressKind, ReservedKey};
use gorca_model::{AppId, ConnectorId, DocId, Epoch, LocalId, NodeKey};

use super::*;
use crate::chooser::{
    ActionList, CatId, Category, ChannelChooserListener, ChooserAction, ChooserItem, ChooserOut,
    ChooserSource, ChooserTitle, FoldedFilter, ItemKey, Page, PageResult, StaticSource,
};
use crate::mode::{
    AbortReason, ModeId, ModeMsg, PromptKind, ReviewCursor, ReviewFrom, ReviewOrigin,
};
use crate::review::ReviewKind;

fn entry_key(c: char) -> ReaderMsg {
    ReaderMsg::Key(KeyIntent {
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
        epoch: Epoch(1),
        at: Instant::now(),
    })
}

fn reserved_key(key: ReservedKey) -> ReaderMsg {
    ReaderMsg::Key(KeyIntent {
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
        epoch: Epoch(1),
        at: Instant::now(),
    })
}

pub(super) fn type_text(f: &mut Fx, text: &str) -> Vec<ReaderEffects> {
    text.chars()
        .map(|c| f.reader.handle(entry_key(c), f.now))
        .collect()
}

fn spoken_text(fx: &ReaderEffects) -> String {
    spoken(fx).join(" ")
}

#[test]
fn command_list_opens_from_focus_filters_and_runs_a_command() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::InputCommandList, 1);
    assert!(matches!(
        f.reader.mode(),
        Mode::Chooser {
            resume: BaseMode::Focus,
            ..
        }
    ));
    let said = spoken_text(&fx);
    assert!(said.contains("commands"), "{said:?}");
    assert!(said.contains("stop speech"), "{said:?}");
    // The S-2 list, the S-7 find commands, browse.elements_list, the S-9a copy commands and
    // browse.map (also available in Focus); `debug.explain_last` is implemented in debug builds
    // only (KC-10).
    let items = 176 + usize::from(cfg!(debug_assertions));
    assert!(said.contains(&format!("{items} items")), "{said:?}");
    // Filtering narrows to the time/date command.
    let fxs = type_text(&mut f, "date");
    let said = spoken_text(fxs.last().expect("last filter key"));
    assert!(said.contains("report the time"), "{said:?}");
    assert!(!said.contains("stop speech"), "{said:?}");
    assert!(said.contains("1 match"), "{said:?}");
    // Enter runs the command after closing the chooser under a new epoch.
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["14:05"]);
}

#[test]
fn command_list_reports_matches_and_chooser_status_follows_the_report_flag() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::InputCommandList, 1);
    assert!(spoken_text(&fx).contains("commands"), "{:?}", spoken(&fx));
    let mut off = fixture();
    Arc::make_mut(&mut off.reader.cmd.effective)
        .report
        .chooser_status = false;
    let fx = off.run(CoreCmd::InputCommandList, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("stop speech"), "{said:?}");
    assert!(!said.contains("items"), "status is gated: {said:?}");
    assert!(!said.contains("commands,"), "status is gated: {said:?}");
}

#[test]
fn where_am_i_in_a_chooser_reports_the_chooser_summary() {
    let mut f = fixture();
    let _ = f.run(CoreCmd::InputCommandList, 1);
    let _ = type_text(&mut f, "date");
    let fx = f.run(CoreCmd::InfoWhereAmI, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("commands"), "{said:?}");
    assert!(said.contains("1 of 1"), "{said:?}");
    assert!(said.contains("filter date"), "{said:?}");
}

#[test]
fn an_invalid_item_keeps_the_chooser_open_and_says_unavailable() {
    struct NoValidate(StaticSource, ActionList);
    impl ChooserSource for NoValidate {
        fn title(&self) -> ChooserTitle {
            self.0.title()
        }
        fn categories(&self) -> Arc<[Category]> {
            self.0.categories()
        }
        fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
            self.0.count(cat, filter)
        }
        fn page(
            &mut self,
            cat: usize,
            range: Range<usize>,
            filter: FoldedFilter,
            generation: u32,
            out: &ChooserOut,
        ) -> PageResult {
            self.0.page(cat, range, filter, generation, out)
        }
        fn actions(&self, item: &ChooserItem) -> ActionList {
            let _ = item;
            self.1.clone()
        }
        fn validate(&self, _item: &ChooserItem) -> bool {
            false
        }
    }
    let mut f = fixture();
    let actions: ActionList = [ChooserAction::RunCommand].into_iter().collect();
    let inner = StaticSource::new(
        ChooserTitle::text("test", None),
        vec![Category::new(CatId(0), ChooserTitle::text("all", None))],
        vec![vec![ChooserItem::new("item", ItemKey::Opaque(1))]],
    );
    let mut fx = ReaderEffects::new();
    f.reader
        .open_chooser_source(Box::new(NoValidate(inner, actions)), &mut fx);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert_eq!(spoken(&fx), ["item no longer available"]);
    f.reader.handle(reserved_key(ReservedKey::Cancel), f.now);
    assert_eq!(f.reader.mode(), Mode::Focus);
}

#[test]
fn idle_and_surface_gone_aborts_close_and_are_gated_by_chooser_timeout() {
    let mut f = fixture();
    let _ = f.run(CoreCmd::InputCommandList, 1);
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open");
    };
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::Idle,
        }),
        f.now,
    );
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(f.reader.chooser.is_none());
    assert_eq!(spoken(&fx), ["closed after inactivity"]);

    let mut f = fixture();
    Arc::make_mut(&mut f.reader.cmd.effective)
        .report
        .chooser_timeout = false;
    let _ = f.run(CoreCmd::InputCommandList, 1);
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open");
    };
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::Idle,
        }),
        f.now,
    );
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(spoken(&fx).is_empty(), "chooser_timeout off is silent");

    let mut f = fixture();
    let _ = f.run(CoreCmd::InputCommandList, 1);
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
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["closed: the list is no longer available"]);
}

#[test]
fn abort_revalidates_a_gone_review_origin_to_focus() {
    // ADR-0034 §2.1: an abort restores its resume only after revalidating it; a Review origin
    // that left the mirror falls back to Focus (not a dead Review).
    let mut f = fixture();
    // An application that is not in the mirror directory: its origin node lookup is Gone.
    let n = NodeKey {
        app: AppId {
            connector: ConnectorId(2),
            serial: 9,
        },
        local: LocalId(5),
    };
    let origin = ReviewOrigin {
        node: n.into(),
        from: ReviewFrom::Focus,
    };
    let cursor = ReviewCursor::at(n, ReviewKind::Screen);
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterReview { origin, cursor }),
        f.now,
    );
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    let _ = f.run(CoreCmd::InputCommandList, 1);
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open over Review");
    };
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::SourceGone,
        }),
        f.now,
    );
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["source unavailable"]);
}

#[test]
fn abort_revalidates_a_gone_browse_doc_to_focus() {
    // ADR-0034 §2.1: the Browse resume of an abort is revalidated against the live documents.
    let mut f = fixture();
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterBrowse { doc: DocId(1) }),
        f.now,
    );
    assert!(matches!(f.reader.mode(), Mode::Browse { .. }));
    let _ = f.run(CoreCmd::InputCommandList, 1);
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open over Browse");
    };
    let fx = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::Stall,
        }),
        f.now,
    );
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(spoken(&fx).is_empty(), "Stall is silent");
}

#[test]
fn speech_history_source_excludes_sensitive_and_echo_entries() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.announce("hunter2", &mut fx);
    if let Some(ReaderEffect::Speak(s)) = fx.first() {
        f.reader.text.sensitive_utt = Some(s.utterance.id);
    }
    f.reader.after_message(true, &mut fx);
    f.reader.text.sensitive_utt = None;
    let mut fx = ReaderEffects::new();
    f.reader.announce("visible", &mut fx);
    if let Some(ReaderEffect::Speak(s)) = fx.first() {
        f.reader.cmd.quick.echo_ids.push(s.utterance.id);
    }
    f.reader.after_message(true, &mut fx);
    // The secret placeholder and the typing echo are not visible to the chooser.
    assert!(f.reader.cmd.quick.history.chooser_entries().is_empty());
    let fx = f.run(CoreCmd::SpeechHistoryList, 1);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["no speech history"]);
}

fn clip_set(fx: &ReaderEffects) -> Option<(u64, String)> {
    fx.iter().find_map(|e| {
        if let ReaderEffect::Clipboard(crate::ClipboardEffect::Set { req, text, .. }) = e {
            Some((*req, text.as_str().to_owned()))
        } else {
            None
        }
    })
}

fn clip_written(req: u64) -> ReaderMsg {
    ReaderMsg::Background(crate::BackgroundMsg::Clipboard(crate::ClipboardMsg::Done {
        req,
        result: Ok(crate::ClipboardOutcome::Written),
    }))
}

#[test]
fn speech_history_source_lists_entries_and_enter_copies_the_whole_entry() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.announce("first words", &mut fx);
    f.reader.after_message(true, &mut fx);
    let mut fx = ReaderEffects::new();
    f.reader.announce("second words", &mut fx);
    f.reader.after_message(true, &mut fx);
    // The ring is listed oldest first (newest last); Enter copies the selected entry through the
    // one clipboard queue (S-9a).
    let fx = f.run(CoreCmd::SpeechHistoryList, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("first words"), "{said:?}");
    assert!(said.contains("2 items"), "{said:?}");
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert_eq!(f.reader.mode(), Mode::Focus);
    let (req, text) = clip_set(&fx).expect("a clipboard write");
    assert_eq!(text, "first words");
    let done = f.reader.handle(clip_written(req), f.now);
    assert_eq!(spoken(&done), ["copied"]);
    // Down reaches the newest entry.
    let _ = f.run(CoreCmd::SpeechHistoryList, 1);
    let fx = f.run(CoreCmd::ChooserNext, 1);
    assert!(
        spoken_text(&fx).contains("second words"),
        "{:?}",
        spoken(&fx)
    );
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    let (req, text) = clip_set(&fx).expect("a clipboard write");
    assert_eq!(text, "second words");
    let _ = f.reader.handle(clip_written(req), f.now);
}

#[test]
fn async_page_answers_deliver_through_the_channel_listener_and_stale_pages_drop() {
    struct PendingSource {
        inner: StaticSource,
        out: Arc<Mutex<Option<(u32, ChooserOut)>>>,
    }
    impl ChooserSource for PendingSource {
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
            _cat: usize,
            _range: Range<usize>,
            _filter: FoldedFilter,
            generation: u32,
            out: &ChooserOut,
        ) -> PageResult {
            *self.out.lock().unwrap() = Some((generation, out.clone()));
            PageResult::Pending
        }
        fn actions(&self, _item: &ChooserItem) -> ActionList {
            [ChooserAction::Activate].into_iter().collect()
        }
    }
    let mut f = fixture();
    let (tx, mut rx) = gorca_rt::mpsc::channel(16);
    f.reader = f
        .reader
        .with_chooser_listener(Arc::new(ChannelChooserListener::new(tx)));
    let slot = Arc::new(Mutex::new(None));
    let inner = StaticSource::new(
        ChooserTitle::Catalog(gorca_i18n::MsgId::ChooserTitleSpeechHistory),
        vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(gorca_i18n::MsgId::ChooserCategoryHistory),
        )],
        vec![vec![ChooserItem::new("only item", ItemKey::Opaque(1))]],
    );
    let mut fx = ReaderEffects::new();
    f.reader.open_chooser_source(
        Box::new(PendingSource {
            inner,
            out: Arc::clone(&slot),
        }),
        &mut fx,
    );
    assert!(spoken(&fx).is_empty(), "pending page says nothing yet");
    let (generation, out) = slot.lock().unwrap().take().unwrap();
    out.reply(
        generation,
        Ok(Page::new(
            vec![ChooserItem::new("only item", ItemKey::Opaque(1))],
            Some(1),
            false,
        )),
    );
    let msg = rx.try_recv().unwrap();
    let req = msg.req;
    let id = msg.id;
    let fx = f.reader.handle(ReaderMsg::ChooserPage(msg), f.now);
    assert!(spoken_text(&fx).contains("only item"), "{:?}", spoken(&fx));
    // A duplicate late page of the same generation is dropped without speech.
    let late = crate::chooser::ChooserPageMsg {
        id,
        generation,
        req,
        result: Ok(Page::new(
            vec![ChooserItem::new("late item", ItemKey::Opaque(1))],
            Some(1),
            false,
        )),
    };
    let fx = f.reader.handle(ReaderMsg::ChooserPage(late), f.now);
    assert!(spoken(&fx).is_empty(), "late page dropped");
    // After the mode aborts a late page is dropped too.
    let Mode::Chooser { id, .. } = f.reader.mode() else {
        panic!("chooser open");
    };
    f.reader.handle(
        ReaderMsg::Mode(ModeMsg::Abort {
            id: ModeId::Chooser(id),
            reason: AbortReason::SurfaceGone,
        }),
        f.now,
    );
    let fx = f.reader.handle(
        ReaderMsg::ChooserPage(crate::chooser::ChooserPageMsg {
            id,
            generation,
            req: req + 10,
            result: Ok(Page::new(
                vec![ChooserItem::new("late item", ItemKey::Opaque(1))],
                Some(1),
                false,
            )),
        }),
        f.now,
    );
    assert!(spoken(&fx).is_empty());
}

#[test]
fn prompt_editing_history_echo_and_empty_submit() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    assert_eq!(spoken(&fx), ["find"]);
    assert!(matches!(f.reader.mode(), Mode::Prompt { .. }));
    // Typed characters echo one at a time.
    let fx = f.reader.handle(entry_key('a'), f.now);
    assert_eq!(spoken(&fx), ["a"]);
    let fx = f.reader.handle(entry_key('b'), f.now);
    assert_eq!(spoken(&fx), ["b"]);
    assert_eq!(f.reader.prompt.as_ref().map(|p| p.buf.as_str()), Some("ab"));
    // Backspace echoes the removed character.
    let fx = f.run(CoreCmd::PromptBackspace, 1);
    assert_eq!(spoken(&fx), ["b"]);
    assert_eq!(f.reader.prompt.as_ref().map(|p| p.buf.as_str()), Some("a"));
    // Spacing only submit is ignored.
    let _ = f.run(CoreCmd::PromptClearLine, 1);
    for _ in 0..2 {
        let _ = f.reader.handle(entry_key(' '), f.now);
    }
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert!(spoken(&fx).is_empty());
    assert!(matches!(f.reader.mode(), Mode::Prompt { .. }));
    // A real submit closes and stores the query.
    let _ = f.run(CoreCmd::PromptClearLine, 1);
    for fx in type_text(&mut f, "alpha") {
        let _ = fx;
    }
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(f.reader.prompt.is_none());
    assert_eq!(f.reader.last_find_query.as_deref(), Some("alpha"));
    assert_eq!(f.reader.find_history, ["alpha"]);

    // History recall speaks the whole line, not per-character echo; next restores the draft.
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    for fx in type_text(&mut f, "dr") {
        let _ = fx;
    }
    let fx = f.run(CoreCmd::PromptHistoryPrev, 1);
    assert_eq!(spoken(&fx), ["alpha"]);
    assert_eq!(
        f.reader.prompt.as_ref().map(|p| p.buf.as_str()),
        Some("alpha")
    );
    let fx = f.run(CoreCmd::PromptHistoryNext, 1);
    assert_eq!(spoken(&fx), ["dr"]);
    assert_eq!(f.reader.prompt.as_ref().map(|p| p.buf.as_str()), Some("dr"));
    // Escape cancels and discards the draft.
    let fx = f.reader.handle(reserved_key(ReservedKey::Cancel), f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(f.reader.prompt.is_none());

    // Echo off: edits stay silent but still change the buffer.
    let _ = f.run(CoreCmd::EchoTypedCharsToggle, 1);
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    let fx = f.reader.handle(entry_key('q'), f.now);
    assert!(spoken(&fx).is_empty());
    assert_eq!(f.reader.prompt.as_ref().map(|p| p.buf.as_str()), Some("q"));
    f.reader.handle(reserved_key(ReservedKey::Cancel), f.now);
}

#[test]
fn find_history_lists_and_selection_sets_the_query_seam() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    for fx in type_text(&mut f, "first") {
        let _ = fx;
    }
    f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    for fx in type_text(&mut f, "second") {
        let _ = fx;
    }
    f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    f.reader.last_find_query = None;
    let fx = f.run(CoreCmd::FindHistoryList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(spoken_text(&fx).contains("first"), "{:?}", spoken(&fx));
    let fx = f.run(CoreCmd::ChooserNext, 1);
    assert!(spoken_text(&fx).contains("second"), "{:?}", spoken(&fx));
    let fx = f.reader.handle(reserved_key(ReservedKey::Accept), f.now);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert!(spoken(&fx).is_empty());
    assert_eq!(f.reader.last_find_query.as_deref(), Some("second"));
}

#[test]
fn a_registered_named_source_opens_through_the_notifications_command() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::NotificationsList, 1);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["source unavailable"]);
    f.reader.register_chooser_source("notifications", || {
        Box::new(StaticSource::new(
            ChooserTitle::Catalog(gorca_i18n::MsgId::ChooserTitleNotifications),
            vec![Category::new(
                CatId(0),
                ChooserTitle::Catalog(gorca_i18n::MsgId::ChooserCategoryHistory),
            )],
            vec![vec![ChooserItem::new("banner", ItemKey::Opaque(9))]],
        ))
    });
    let fx = f.run(CoreCmd::NotificationsList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(spoken_text(&fx).contains("banner"), "{:?}", spoken(&fx));
    f.reader.handle(reserved_key(ReservedKey::Cancel), f.now);
    assert!(f.reader.remove_chooser_source("notifications"));
    assert!(!f.reader.remove_chooser_source("notifications"));
}

#[test]
fn ch2_prompt_echo_path_stays_within_the_k2_budget() {
    let mut f = fixture();
    let mut fx = ReaderEffects::new();
    f.reader.open_prompt_kind(PromptKind::Find, &mut fx);
    // Warm the allocation paths, then measure insert and backspace echo through `handle`.
    for c in "warm".chars() {
        let _ = f.reader.handle(entry_key(c), f.now);
    }
    let mut samples = Vec::with_capacity(202);
    for _ in 0..200 {
        let t = Instant::now();
        let fx = f.reader.handle(entry_key('x'), f.now);
        samples.push(t.elapsed());
        assert_eq!(fx.len(), 1, "echo path has no IPC effect");
        let t = Instant::now();
        let fx = f.run(CoreCmd::PromptBackspace, 1);
        samples.push(t.elapsed());
        assert_eq!(fx.len(), 1);
    }
    samples.sort_unstable();
    let p99 = samples[samples.len() * 99 / 100];
    eprintln!("CH2 prompt echo p99 = {p99:?}");
    assert!(
        p99 < Duration::from_millis(5),
        "CH2 p99 {p99:?} exceeds the K2 5 ms budget"
    );
}
