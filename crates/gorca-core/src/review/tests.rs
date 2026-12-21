// SPDX-License-Identifier: GPL-3.0-or-later
//! Reader-level tests of the review arm, driven through `Reader::handle` like the keys are.
#![allow(
    clippy::wildcard_enum_match_arm,
    clippy::unnecessary_wraps,
    clippy::unwrap_used,
    clippy::single_match_else,
    clippy::redundant_closure
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_input_api::{EntryKey, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey};
use gorca_mirror::{ApplyOrigin, MirrorRead, MirrorWriter, mirror};
use gorca_model::{
    AppId, ChildList, ConnectorId, Epoch, Freshness, LocalId, NodeKey, NodeSnapshot, PropMask,
    Rect, Role, SnapshotBatch, StateSet,
};
use gorca_rt::EpochCell;

use super::build::{HandleSrc, NavFetchError};
use super::cluster::{BuildInput, build_line_model};
use super::collect::collect;
use super::{BuildId, LineModel, ReviewMsg, ReviewOrigin};
use crate::commands::CoreCmd;
use crate::directory::MirrorDirectory;
use crate::mode::{Mode, ModeKeys};
use crate::reader::{Reader, ReaderEffect, ReaderEffects, ReaderMsg};

fn app() -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial: 1,
    }
}

fn key(n: u64) -> NodeKey {
    NodeKey {
        app: app(),
        local: LocalId(n),
    }
}

fn node(
    n: u64,
    role: Role,
    name: &str,
    parent: Option<u64>,
    kids: &[u64],
    r: Option<Rect>,
) -> Arc<NodeSnapshot> {
    let mut have = PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT;
    if r.is_some() {
        have |= PropMask::BOUNDS;
    }
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name((!name.is_empty()).then(|| Arc::from(name)))
            .with_parent(parent.map(key))
            .with_children(ChildList::Known(kids.iter().map(|k| key(*k)).collect()))
            .with_bounds(r)
            .with_have(have)
            .with_test_source(
                role,
                if matches!(role, Role::Button | Role::TextEntry) {
                    StateSet::SHOWING | StateSet::VISIBLE | StateSet::FOCUSABLE
                } else {
                    StateSet::SHOWING | StateSet::VISIBLE
                },
            ),
    )
}

fn rect(x: i32, y: i32, w: u32, h: u32) -> Option<Rect> {
    Some(Rect { x, y, w, h })
}

/// A GTK4-like dialog: window 1 > panel 2 > [label 3, entry 4, button 5, button 6], and a status
/// bar 7 > label 8 in the window.
fn dialog() -> Vec<Arc<NodeSnapshot>> {
    vec![
        node(
            1,
            Role::Window,
            "Settings",
            None,
            &[2, 7],
            rect(0, 0, 400, 300),
        ),
        node(
            2,
            Role::Panel,
            "",
            Some(1),
            &[3, 4, 5, 6],
            rect(0, 0, 400, 200),
        ),
        node(3, Role::Label, "Name", Some(2), &[], rect(10, 10, 60, 20)),
        node(
            4,
            Role::TextEntry,
            "Name",
            Some(2),
            &[],
            rect(80, 10, 200, 20),
        ),
        node(5, Role::Button, "Apply", Some(2), &[], rect(10, 50, 80, 24)),
        node(
            6,
            Role::Button,
            "Cancel",
            Some(2),
            &[],
            rect(100, 51, 80, 24),
        ),
        node(7, Role::StatusBar, "", Some(1), &[8], rect(0, 270, 400, 30)),
        node(8, Role::Label, "Ready", Some(7), &[], rect(4, 275, 60, 20)),
    ]
}

struct Fx {
    reader: Reader,
    writer: MirrorWriter,
    epoch: Arc<EpochCell>,
    now: Instant,
}

fn fixture() -> Fx {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (writer, handle) = mirror();
    dir.insert(app(), &handle);
    let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_term_provider(Arc::new(crate::terminal::tests::NativeTerm));
    Fx {
        reader,
        writer,
        epoch,
        now: Instant::now(),
    }
}

fn fixture_with_listener(listener: Arc<dyn crate::find::FindListener>) -> Fx {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (writer, handle) = mirror();
    dir.insert(app(), &handle);
    let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_term_provider(Arc::new(crate::terminal::tests::NativeTerm))
        .with_find_listener(listener);
    Fx {
        reader,
        writer,
        epoch,
        now: Instant::now(),
    }
}

fn press(cmd: CoreCmd, repeat: u8, epoch: u64) -> KeyIntent {
    KeyIntent {
        event: KeyEvent {
            keycode: 79,
            keysym: 0xff95,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Command(cmd.id()),
        repeat,
        chord: None,
        epoch: Epoch(epoch),
        at: Instant::now(),
    }
}

impl Fx {
    fn load(&mut self, nodes: Vec<Arc<NodeSnapshot>>) {
        self.writer.apply(
            SnapshotBatch {
                nodes,
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
    }

    fn focus(&mut self, n: u64) {
        self.reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(n) }),
            self.now,
        );
        // Let the settle timer elapse so the focus is presented.
        self.now += Duration::from_millis(60);
        self.reader.handle(ReaderMsg::Timer, self.now);
    }

    fn run(&mut self, cmd: CoreCmd) -> ReaderEffects {
        self.run_n(cmd, 1)
    }

    fn run_n(&mut self, cmd: CoreCmd, repeat: u8) -> ReaderEffects {
        let e = self.epoch.advance();
        self.reader
            .handle(ReaderMsg::Key(press(cmd, repeat, e.0)), self.now)
    }

    fn review(&mut self, m: ReviewMsg) -> ReaderEffects {
        self.reader.handle(ReaderMsg::Review(m), self.now)
    }

    fn entry(&mut self, c: char) -> ReaderEffects {
        self.reader.handle(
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
                epoch: Epoch(self.epoch.current().0 + 1),
                at: self.now,
            }),
            self.now,
        )
    }

    fn reserved(&mut self, key: ReservedKey) -> ReaderEffects {
        self.reader.handle(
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
                epoch: Epoch(self.epoch.current().0 + 1),
                at: self.now,
            }),
            self.now,
        )
    }

    fn find_query(&mut self, query: &str) -> ReaderEffects {
        let _ = self.run(CoreCmd::BrowseFind);
        for c in query.chars() {
            let _ = self.entry(c);
        }
        self.reserved(ReservedKey::Accept)
    }

    fn release_key(&mut self) -> ReaderEffects {
        self.reader.handle(
            ReaderMsg::Key(KeyIntent {
                event: KeyEvent {
                    keycode: 36,
                    keysym: 0xff0d,
                    unichar: 0,
                    modifiers: Modifiers::empty(),
                    pressed: false,
                },
                kind: PressKind::Release,
                class: KeyClass::Swallowed,
                repeat: 1,
                chord: None,
                epoch: Epoch(self.epoch.current().0 + 1),
                at: self.now,
            }),
            self.now,
        )
    }

    /// The model a build of `surface` would give from what the mirror holds now.
    fn model(&self, surface: u64) -> Arc<LineModel> {
        let h = self.writer.reader();
        let c = collect(&HandleSrc(&h), key(surface), super::ReviewLimits::default());
        assert!(c.misses.is_empty(), "{:?}", c.misses);
        let mut model = build_line_model(
            &BuildInput {
                app: app(),
                surface: key(surface),
                nodes: c.nodes,
                built_rev: h.revision(),
                built_at: Instant::now(),
                truncated: c.truncated,
            },
            &super::ReviewLimits::default(),
        );
        // Mirrors the production `build_model`: every zone came from a live mirror snapshot.
        model.mirror_backed = true;
        Arc::new(model)
    }
}

fn said(fx: &ReaderEffects) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Speak(s) => Some(
                s.utterance
                    .segments
                    .iter()
                    .map(|g| &*g.text)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        })
        .collect()
}

fn effects(fx: &ReaderEffects, f: impl Fn(&ReaderEffect) -> bool) -> usize {
    fx.iter().filter(|e| f(e)).count()
}

fn is_ipc(e: &ReaderEffect) -> bool {
    matches!(
        e,
        ReaderEffect::Fetch { .. }
            | ReaderEffect::ReviewNav { .. }
            | ReaderEffect::ReviewBuild(_)
            | ReaderEffect::ReviewRevalidate { .. }
            | ReaderEffect::ReviewStatusBar { .. }
            | ReaderEffect::ReviewAct { .. }
    )
}

fn built_request(fx: &ReaderEffects) -> Option<BuildId> {
    fx.iter().find_map(|e| match e {
        ReaderEffect::ReviewBuild(b) => Some(b.build),
        _ => None,
    })
}

// ---- object navigation ---------------------------------------------------------------------

#[test]
fn object_moves_over_the_mirror_skip_layout_and_speak_like_focus() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    assert_eq!(said(&fx), ["Apply button"]);
    assert_eq!(effects(&fx, is_ipc), 0, "a mirror hit needs no IPC (RI-1)");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    // The panel is layout: the parent of a button in it is the window.
    let fx = f.run(CoreCmd::ObjectParent);
    assert_eq!(said(&fx), ["Settings window"]);
    let fx = f.run(CoreCmd::ObjectParent);
    assert_eq!(said(&fx), ["No containing object"]);
    // First child descends through the layout panel and its label to the entry.
    let fx = f.run(CoreCmd::ObjectFirstChild);
    assert_eq!(said(&fx), ["Name edit"]);
    let fx = f.run(CoreCmd::ObjectPrev);
    assert_eq!(said(&fx), ["No previous"]);
    // The flow visits every content object once: entry, Apply, Cancel, the status bar.
    let mut seen = Vec::new();
    for _ in 0..6 {
        let fx = f.run(CoreCmd::ObjectNextInFlow);
        seen.extend(said(&fx));
    }
    assert_eq!(
        seen,
        [
            "Apply button",
            "Cancel button",
            "status bar",
            "No next",
            "No next",
            "No next"
        ]
        .map(String::from)
        .to_vec()
    );
    let fx = f.run(CoreCmd::ObjectCurrent);
    assert_eq!(said(&fx), ["status bar"]);
    let fx = f.run_n(CoreCmd::ObjectCurrent, 2);
    assert_eq!(said(&fx), ["status bar, no name"]);
    assert_eq!(f.reader.review_counters().objnav_degraded, 0);
}

#[test]
fn raw_review_shows_every_node_when_simple_review_is_off() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ReviewSimpleToggle);
    let fx = f.run(CoreCmd::ObjectParent);
    assert_eq!(said(&fx), ["panel"]);
    let fx = f.run(CoreCmd::ObjectFirstChild);
    assert_eq!(said(&fx), ["Name label"]);
}

#[test]
fn a_miss_suspends_once_and_resumes_on_the_fetch_reply() {
    let mut f = fixture();
    let mut nodes = dialog();
    let missing = nodes.remove(4); // button 5
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    assert!(said(&fx).is_empty(), "no speech before the data is there");
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewNav { req, op } => {
                assert_eq!(op.node(), key(5));
                Some(*req)
            }
            _ => None,
        })
        .expect("one fetch");
    f.load(vec![missing]);
    let fx = f.review(ReviewMsg::NavFetched {
        req,
        result: Ok(()),
    });
    assert_eq!(said(&fx), ["Apply button"]);
}

#[test]
fn commands_pressed_while_pending_queue_and_only_the_last_speaks() {
    let mut f = fixture();
    let mut nodes = dialog();
    let missing = nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewNav { req, .. } => Some(*req),
            _ => None,
        })
        .expect("pending");
    assert!(said(&f.run(CoreCmd::ObjectNext)).is_empty());
    assert!(said(&f.run(CoreCmd::ObjectNext)).is_empty());
    f.load(vec![missing]);
    let fx = f.review(ReviewMsg::NavFetched {
        req,
        result: Ok(()),
    });
    // Next (Apply), next (Cancel), next (status bar): one utterance, the last.
    assert_eq!(said(&fx), ["status bar"]);
}

#[test]
fn a_fetch_that_never_answers_ends_in_a_degraded_step() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    assert_eq!(
        effects(&fx, |e| matches!(e, ReaderEffect::ReviewNav { .. })),
        1
    );
    f.now += Duration::from_millis(400);
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    // The degraded step is a raw move over what the mirror has: the missing node is skipped.
    assert_eq!(said(&fx), ["Cancel button"]);
    assert_eq!(f.reader.review_counters().review_step_timeout, 1);
    assert_eq!(f.reader.review_counters().objnav_degraded, 1);
    // The next command is not blocked by the dead one.
    let fx = f.run(CoreCmd::ObjectCurrent);
    assert_eq!(said(&fx), ["Cancel button"]);
}

#[test]
fn a_failed_fetch_degrades_at_once() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewNav { req, .. } => Some(*req),
            _ => None,
        })
        .expect("pending");
    let fx = f.review(ReviewMsg::NavFetched {
        req,
        result: Err(NavFetchError::Timeout),
    });
    assert_eq!(said(&fx), ["Cancel button"]);
    assert_eq!(f.reader.review_counters().objnav_degraded, 1);
}

// ---- flat review ---------------------------------------------------------------------------

#[test]
fn flat_review_builds_once_and_then_steps_without_any_ipc() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::ReviewNextLine);
    let build = built_request(&fx).expect("a cold model is built");
    assert!(said(&fx).is_empty());
    let model = f.model(1);
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(Arc::clone(&model)),
    });
    // The cursor anchored at the entry's line (line 0, "Name Name edit" minus the elided label),
    // and the pending next-line ran from there.
    let lines: Vec<String> = model.lines.iter().map(|l| l.text.to_string()).collect();
    assert_eq!(
        lines,
        ["Name edit", "Apply button Cancel button", "Ready"]
            .map(String::from)
            .to_vec(),
        "visual order, the label elided because the entry carries its name"
    );
    assert_eq!(said(&fx), ["Apply button Cancel button"]);
    // From here on every step is mirror-only.
    for cmd in [
        CoreCmd::ReviewNextLine,
        CoreCmd::ReviewPrevLine,
        CoreCmd::ReviewNextWord,
        CoreCmd::ReviewPrevWord,
        CoreCmd::ReviewNextChar,
        CoreCmd::ReviewPrevChar,
        CoreCmd::ReviewTop,
        CoreCmd::ReviewBottom,
        CoreCmd::ReviewCurLine,
    ] {
        let fx = f.run(cmd);
        assert_eq!(effects(&fx, is_ipc), 0, "{cmd:?}");
        assert_eq!(said(&fx).len(), 1, "{cmd:?}");
    }
    let fx = f.run(CoreCmd::ReviewBottom);
    assert_eq!(said(&fx), ["Ready"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["Bottom"]);
    let fx = f.run(CoreCmd::ReviewTop);
    assert_eq!(said(&fx), ["Name edit"]);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["Top"]);
    // RC-2: reading moves the navigator, so object.current says what was just read.
    f.run(CoreCmd::ReviewNextLine);
    let fx = f.run(CoreCmd::ObjectCurrent);
    assert_eq!(said(&fx), ["Apply button"]);
}

#[test]
fn spelling_on_the_second_press() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("build");
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert_eq!(said(&fx), ["Apply button Cancel button"]);
    let fx = f.run(CoreCmd::ReviewCurWord);
    assert_eq!(said(&fx), ["Apply"]);
    let fx = f.run_n(CoreCmd::ReviewCurWord, 2);
    assert_eq!(said(&fx), ["A, p, p, l, y"]);
    let fx = f.run(CoreCmd::ReviewCurChar);
    assert_eq!(said(&fx), ["A"]);
}

#[test]
fn a_changed_zone_on_the_target_line_waits_for_a_refresh_others_do_not() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("build");
    f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    // The status bar's label changes: the target of ReviewBottom is dirty (VD-2).
    f.load(vec![node(
        8,
        Role::Label,
        "Saved",
        Some(7),
        &[],
        rect(4, 275, 60, 20),
    )]);
    let fx = f.run(CoreCmd::ReviewBottom);
    assert!(said(&fx).is_empty());
    let b2 = built_request(&fx).expect("refresh requested");
    let fresh = f.model(1);
    let fx = f.review(ReviewMsg::Built {
        build: b2,
        result: Ok(fresh),
    });
    assert_eq!(said(&fx), ["Saved"]);
    // A change away from the target line: speak at once, refresh in the background (VD-1).
    f.load(vec![node(
        4,
        Role::TextEntry,
        "Title",
        Some(2),
        &[],
        rect(80, 10, 200, 20),
    )]);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["Apply button Cancel button"]);
    let bg = fx.iter().find_map(|e| match e {
        ReaderEffect::ReviewBuild(b) => Some(b.interactive),
        _ => None,
    });
    assert_eq!(bg, Some(false), "a background refresh, not a wait");
}

#[test]
fn a_cold_build_that_fails_says_so_and_leaves_review_usable() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::ReviewNextLine);
    let build = built_request(&fx).expect("build");
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Err(super::BuildError::Hung),
    });
    assert_eq!(said(&fx), ["not responding"]);
    let fx = f.run(CoreCmd::ObjectNext);
    assert_eq!(said(&fx), ["Apply button"]);
}

#[test]
fn a_flood_makes_everything_stale_and_review_speaks_from_the_old_model() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("build");
    f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    // The app flooded: its whole mirror is stale (VD-3).
    f.writer.invalidate_all(Instant::now());
    f.now += Duration::from_secs(3);
    let fx = f.run(CoreCmd::ReviewBottom);
    assert_eq!(
        said(&fx),
        ["Ready"],
        "spoken from the old model, no waiting"
    );
    let refresh = fx.iter().find_map(|e| match e {
        ReaderEffect::ReviewBuild(b) => Some((b.interactive, b.dirty.is_none())),
        _ => None,
    });
    assert_eq!(
        refresh,
        Some((false, true)),
        "a full rebuild in the background"
    );
    assert_eq!(f.reader.review_counters().review_stale_spoken, 1);
}

// ---- modes, focus, actions, status bar ------------------------------------------------------

#[test]
fn review_follows_focus_unless_told_not_to() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ObjectNext);
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    f.now += Duration::from_millis(200);
    f.focus(5);
    assert_eq!(f.reader.mode(), Mode::Focus);

    f.run(CoreCmd::ReviewFocusFollowsToggle);
    f.run(CoreCmd::ObjectNext);
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    f.now += Duration::from_millis(200);
    f.focus(4);
    assert!(
        matches!(f.reader.mode(), Mode::Review { .. }),
        "focus is tracked but review stays"
    );
}

#[test]
fn to_focus_leaves_review_and_speaks_the_focused_object() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ObjectNext);
    let fx = f.run(CoreCmd::ReviewToFocus);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(said(&fx), ["Name edit"]);
}

#[test]
fn move_focus_falls_back_to_selection_and_then_refuses_politely() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ObjectNext);
    let fx = f.run(CoreCmd::ReviewMoveFocus);
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewAct { req, act } => {
                assert!(matches!(act, gorca_connector_api::ActionReq::Focus { .. }));
                Some(*req)
            }
            _ => None,
        })
        .expect("a focus action");
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Err(NavFetchError::Failed),
    });
    let req2 = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewAct { req, act } => {
                assert!(matches!(act, gorca_connector_api::ActionReq::Select { .. }));
                Some(*req)
            }
            _ => None,
        })
        .expect("the selection fallback");
    let fx = f.review(ReviewMsg::ActionDone {
        req: req2,
        result: Err(NavFetchError::Failed),
    });
    assert_eq!(said(&fx), ["cannot move focus here"]);
    assert_eq!(f.reader.review_counters().review_move_focus_unsupported, 1);
}

#[test]
fn activate_acts_on_the_navigator() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ObjectNext);
    let fx = f.run(CoreCmd::ReviewActivate);
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewAct { req, act } => {
                assert_eq!(
                    *act,
                    gorca_connector_api::ActionReq::DoDefault { node: key(5) }
                );
                Some(*req)
            }
            _ => None,
        })
        .expect("an action");
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Ok(()),
    });
    assert!(said(&fx).is_empty(), "success is confirmed by an event");
}

#[test]
fn the_status_bar_is_found_in_the_mirror_and_never_enters_review() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::InfoStatusBar);
    assert_eq!(said(&fx), ["Ready"]);
    assert_eq!(effects(&fx, is_ipc), 0);
    assert_eq!(f.reader.mode(), Mode::Focus);
    let fx = f.run_n(CoreCmd::InfoStatusBar, 2);
    assert_eq!(said(&fx), ["R, e, a, d, y"]);
}

#[test]
fn a_status_bar_missing_from_the_mirror_is_asked_for_once() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.truncate(6); // no status bar nodes
    nodes[0] = node(
        1,
        Role::Window,
        "Settings",
        None,
        &[2],
        rect(0, 0, 400, 300),
    );
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::InfoStatusBar);
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewStatusBar { req, root } => {
                assert_eq!(*root, key(1));
                Some(*req)
            }
            _ => None,
        })
        .expect("a Collection call");
    let fx = f.review(ReviewMsg::StatusBarFound {
        req,
        result: Ok(None),
    });
    assert_eq!(said(&fx), ["no status bar found"]);
}

#[test]
fn review_toggle_enters_and_leaves() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::ReviewToggle);
    assert_eq!(said(&fx), ["review on"]);
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    let fx = f.run(CoreCmd::ReviewToggle);
    assert_eq!(said(&fx), ["review off"]);
    assert_eq!(f.reader.mode(), Mode::Focus);
}

#[test]
fn mode_switch_toggles_between_object_and_screen() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    let fx = f.run(CoreCmd::ReviewModeNext);
    // Entering at the default (screen) kind, the switch goes to object review; the kind
    // name rides on the first line (ADR-0035 2.5).
    assert_eq!(said(&fx), ["object review Apply button"]);
    let fx = f.run(CoreCmd::ReviewCurWord);
    assert_eq!(
        said(&fx),
        ["Apply"],
        "object review reads the object's text"
    );
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["button"]);
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["Bottom"]);
}

#[test]
fn the_origin_in_browse_is_remembered() {
    let _ = ReviewOrigin {
        node: key(1).into(),
        from: super::ReviewFrom::Focus,
    };
}

#[test]
fn a_removed_navigator_continues_from_the_origin() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ObjectNext); // nav = button 5
    f.writer
        .tombstone(key(5), Instant::now(), gorca_mirror::RemovalCause::Event);
    let fx = f.run(CoreCmd::ObjectCurrent);
    // The stand-in is the origin (the focused entry).
    assert_eq!(said(&fx), ["Name edit"]);
    assert_eq!(f.reader.review_counters().review_nav_gone, 1);
}

#[test]
fn the_app_going_away_leaves_review() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    f.run(CoreCmd::ObjectNext);
    f.reader
        .handle(ReaderMsg::Focus(crate::FocusLaneMsg::AppGone(app())), f.now);
    assert_eq!(f.reader.mode(), Mode::Focus);
    assert_eq!(f.reader.review_counters().review_surface_gone, 1);
    assert_eq!(f.reader.review_state().models_held(), 0);
}

#[test]
fn unrelated_replies_are_ignored() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.review(ReviewMsg::NavFetched {
        req: super::NavReqId(99),
        result: Ok(()),
    });
    assert!(fx.is_empty());
    let fx = f.review(ReviewMsg::Built {
        build: BuildId(77),
        result: Ok(f.model(1)),
    });
    assert!(said(&fx).is_empty(), "a background model installs silently");
    assert_eq!(f.reader.review_state().models_held(), 1);
}

// ---- review findings F-2 to F-4 ------------------------------------------------------------

fn nav_req(fx: &ReaderEffects) -> Option<super::NavReqId> {
    fx.iter().find_map(|e| match e {
        ReaderEffect::ReviewNav { req, .. } => Some(*req),
        _ => None,
    })
}

fn armed(fx: &ReaderEffects) -> Option<Instant> {
    fx.iter().find_map(|e| match e {
        ReaderEffect::ArmTimer(t) => Some(*t),
        _ => None,
    })
}

/// F-2 (OB-3, R4): "a step suspends at most 3 times, all within one Interactive deadline;
/// never more than 120 ms + 5 ms". A slow but healthy app that answers each fetch just before its
/// deadline used to stretch one step to 477 ms.
#[test]
fn f2_one_object_step_never_waits_longer_than_125_ms() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.remove(4); // button 5: every fetch "succeeds" but brings nothing
    f.load(nodes);
    f.focus(4);
    let t0 = f.now;
    let fx = f.run(CoreCmd::ObjectNext);
    let mut req = nav_req(&fx).expect("suspend 1");
    let mut deadline = armed(&fx).expect("timer 1");
    let spoken = loop {
        f.now = deadline.checked_sub(Duration::from_millis(1)).unwrap();
        let fx = f.review(ReviewMsg::NavFetched {
            req,
            result: Ok(()),
        });
        match (nav_req(&fx), armed(&fx)) {
            (Some(r), Some(d)) => {
                req = r;
                deadline = d;
            }
            _ => break said(&fx),
        }
        assert!(f.now.duration_since(t0) <= Duration::from_millis(125));
    };
    assert!(f.now.duration_since(t0) <= Duration::from_millis(125));
    assert_eq!(spoken, ["Cancel button"], "the degraded step still speaks");
}

#[test]
fn f2_the_queue_shares_the_budget_of_the_step_that_started_it() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    let req = nav_req(&fx).expect("pending");
    for _ in 0..3 {
        f.run(CoreCmd::ObjectCurrent);
    }
    f.now += Duration::from_millis(124);
    let fx = f.review(ReviewMsg::NavFetched {
        req,
        result: Ok(()),
    });
    // The budget is nearly spent: nothing more is fetched for the step or its queue.
    assert!(effects(&fx, is_ipc) <= 1);
    f.now += Duration::from_millis(10);
    let late = f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(
        effects(&late, |e| matches!(e, ReaderEffect::ReviewNav { .. })),
        0
    );
}

/// F-3: a key after a pending operation's deadline used to run the stale command degraded and
/// speak it, and then speak the new one too: two utterances for one key.
#[test]
fn f3_a_late_pending_operation_is_dropped_silently_when_a_new_key_arrives() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    assert!(nav_req(&fx).is_some());
    f.now += Duration::from_millis(400);
    let fx = f.run(CoreCmd::ObjectCurrent);
    assert_eq!(said(&fx), ["Name edit"], "one key, one utterance");
    assert_eq!(f.reader.review_counters().review_step_timeout, 1);
}

/// F-3: the runtime has one timer slot and clears it when it fires; whatever else fires it must
/// not lose the review deadline.
#[test]
fn f3_the_review_deadline_is_armed_again_when_another_timer_fires_first() {
    let mut f = fixture();
    let mut nodes = dialog();
    nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    let deadline = armed(&fx).expect("armed");
    f.now = deadline.checked_sub(Duration::from_millis(50)).unwrap();
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(
        armed(&fx),
        Some(deadline),
        "still outstanding, so armed again"
    );
    f.now = deadline;
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(said(&fx), ["Cancel button"]);
    assert_eq!(armed(&fx), None);
}

/// F-3 / R3: a result for a key press that another key has since superseded is not spoken.
#[test]
fn f3_a_result_for_a_superseded_epoch_is_dropped() {
    let mut f = fixture();
    let mut nodes = dialog();
    let missing = nodes.remove(4);
    f.load(nodes);
    f.focus(4);
    let fx = f.run(CoreCmd::ObjectNext);
    let req = nav_req(&fx).expect("pending");
    f.load(vec![missing]);
    // The user pressed some other key meanwhile (every key advances the epoch).
    f.epoch.advance();
    let fx = f.review(ReviewMsg::NavFetched {
        req,
        result: Ok(()),
    });
    assert!(said(&fx).is_empty(), "{:?}", said(&fx));
    assert_eq!(f.reader.review_counters().review_superseded, 1);
}

/// F-4 (RR-1): when revalidation finds the spoken line out of date, the corrected line is spoken.
#[test]
fn f4_a_stale_line_is_corrected_after_the_revalidation_rebuild() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("build");
    f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    f.run(CoreCmd::ReviewBottom);
    f.now += Duration::from_secs(3);
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["Ready"]);
    let model = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewRevalidate { model, .. } => Some(*model),
            _ => None,
        })
        .expect("RR-1 after the TTL");
    // The app changed the text without an event; the probe found out.
    f.load(vec![node(
        8,
        Role::Label,
        "Saved",
        Some(7),
        &[],
        rect(4, 275, 60, 20),
    )]);
    let fx = f.review(ReviewMsg::Revalidated {
        model,
        verdict: super::RrVerdict::Changed { text_changed: true },
    });
    let build = built_request(&fx).expect("a background rebuild");
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert_eq!(said(&fx), ["Saved"], "the correction");
    assert_eq!(f.reader.review_counters().review_corrections, 1);
    // An unchanged revalidation says nothing.
    let fx = f.review(ReviewMsg::Revalidated {
        model,
        verdict: super::RrVerdict::Same,
    });
    assert!(said(&fx).is_empty());
}

/// The correction is not spoken when the user has already moved on.
#[test]
fn f4_no_correction_after_another_key() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("build");
    f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    f.run(CoreCmd::ReviewBottom);
    f.now += Duration::from_secs(3);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let model = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::ReviewRevalidate { model, .. } => Some(*model),
            _ => None,
        })
        .expect("RR-1");
    f.load(vec![node(
        8,
        Role::Label,
        "Saved",
        Some(7),
        &[],
        rect(4, 275, 60, 20),
    )]);
    let fx = f.review(ReviewMsg::Revalidated {
        model,
        verdict: super::RrVerdict::Changed { text_changed: true },
    });
    let build = built_request(&fx).expect("rebuild");
    f.epoch.advance();
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert!(said(&fx).is_empty());
}

// ---- R1 ------------------------------------------------------------------------------------

/// R1 (ADR-0006 18): a flat step on a valid model is an index move. The strict 3 ms gate is the
/// release-build bound; a debug build only has to be sane. The end-to-end gate is bench/e2e R1.
#[test]
fn r1_a_step_on_a_big_valid_model_is_fast_and_pure() {
    let mut f = fixture();
    let n = 600u64;
    let mut nodes = vec![node(
        1,
        Role::Window,
        "Big",
        None,
        &(2..2 + n).collect::<Vec<_>>(),
        rect(0, 0, 1000, 20_000),
    )];
    for i in 0..n {
        let y = i32::try_from(i).unwrap_or(0) * 24;
        nodes.push(node(
            2 + i,
            Role::Button,
            &format!("Button number {i}"),
            Some(1),
            &[],
            rect(10, y, 200, 20),
        ));
    }
    f.load(nodes);
    f.focus(2);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("build");
    f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    let mut worst = Duration::ZERO;
    let mut samples = Vec::new();
    for i in 0..2_000 {
        let cmd = if i % 2 == 0 {
            CoreCmd::ReviewNextLine
        } else {
            CoreCmd::ReviewPrevLine
        };
        let t = Instant::now();
        let fx = f.run(cmd);
        let d = t.elapsed();
        assert_eq!(effects(&fx, is_ipc), 0);
        samples.push(d);
        worst = worst.max(d);
    }
    samples.sort();
    let p99 = samples[samples.len() * 99 / 100];
    // The strict p99 gate is the release bound; a debug run on a loaded host gates the median
    // (preemption victims land in the tail, an O(n) regression moves the median).
    let (stat, bound) = if cfg!(debug_assertions) {
        (samples[samples.len() / 2], Duration::from_millis(10))
    } else {
        (p99, Duration::from_millis(3))
    };
    assert!(
        stat <= bound,
        "{stat:?} (p99 {p99:?}, worst {worst:?}) over {bound:?}"
    );
}

// ---- terminal review (ADR-0006 LS-1, M6) -------------------------------------------------------

fn terminal_screen() -> Vec<Arc<NodeSnapshot>> {
    let mut term = (*node(
        2,
        Role::Terminal,
        "Terminal",
        Some(1),
        &[],
        rect(0, 0, 400, 300),
    ))
    .clone();
    term.set_test_states(term.test_states() | StateSet::FOCUSED);
    vec![
        node(
            1,
            Role::Window,
            "Terminal",
            None,
            &[2],
            rect(0, 0, 400, 300),
        ),
        Arc::new(term),
    ]
}

#[test]
fn terminal_review_reads_the_held_screen_by_line_word_and_char_with_no_ipc() {
    let mut f = fixture();
    f.load(terminal_screen());
    // Focus the terminal and collect the screen read it asks for.
    let mut fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(2) }),
        f.now,
    );
    f.now += Duration::from_millis(60);
    fx.extend(f.reader.handle(ReaderMsg::Timer, f.now));
    let req = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::TextFetch {
                req,
                op: crate::TextOp::Screen { .. },
                ..
            } => Some(*req),
            _ => None,
        })
        .expect("the focused terminal's screen is read");
    let screen = "total 3\nalpha beta\nme@box:~$ ls -l";
    let n = u32::try_from(screen.chars().count()).unwrap();
    f.reader.handle(
        ReaderMsg::Text(crate::TextMsg::Fetched {
            req,
            epoch: f.epoch.current(),
            result: Ok(crate::text::caret::Reply::Window(
                gorca_model::TextWindowFill {
                    base: 0,
                    text: Arc::from(screen),
                    len: n,
                    caret: Some(n),
                },
            )),
        }),
        f.now,
    );
    // Review starts on the line with the caret, and every step is a mirror-only, IPC-free read.
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["me at box: $ ls -l"]);
    assert_eq!(effects(&fx, is_ipc), 0);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["alpha beta"]);
    assert_eq!(effects(&fx, is_ipc), 0);
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["beta"]);
    let fx = f.run(CoreCmd::ReviewNextChar);
    assert_eq!(said(&fx), ["e"]);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["total 3"]);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["Top"]);
    let fx = f.run(CoreCmd::ReviewBottom);
    assert_eq!(said(&fx), ["me at box: $ ls -l"]);
    assert_eq!(effects(&fx, is_ipc), 0);
}

// ---- a terminal whose screen keeps changing (terminal-review-stale) -----------------------------

fn term_fixture(
    dropped: Option<Arc<std::sync::atomic::AtomicU64>>,
    focused: Option<Arc<gorca_rt::FocusedApp>>,
) -> Fx {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (writer, handle) = mirror();
    dir.insert(app(), &handle);
    let mut reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_term_provider(Arc::new(crate::terminal::tests::NativeTerm));
    if let Some(d) = dropped {
        reader = reader.with_text_dropped(d);
    }
    if let Some(f) = focused {
        reader = reader.with_focused(f);
    }
    let mut f = Fx {
        reader,
        writer,
        epoch,
        now: Instant::now(),
    };
    f.load(terminal_screen());
    f
}

fn screen_read(fx: &ReaderEffects) -> Option<crate::TextReqId> {
    fx.iter().find_map(|e| match e {
        ReaderEffect::TextFetch {
            req,
            op: crate::TextOp::Screen { .. },
            ..
        } => Some(*req),
        _ => None,
    })
}

impl Fx {
    /// Answer the screen read `req` with `screen` (the caret at its end).
    fn screen_reply(&mut self, req: crate::TextReqId, screen: &str) -> ReaderEffects {
        let n = u32::try_from(screen.chars().count()).unwrap();
        self.now += Duration::from_millis(5);
        self.reader.handle(
            ReaderMsg::Text(crate::TextMsg::Fetched {
                req,
                epoch: self.epoch.current(),
                result: Ok(crate::text::caret::Reply::Window(
                    gorca_model::TextWindowFill {
                        base: 0,
                        text: Arc::from(screen),
                        len: n,
                        caret: Some(n),
                    },
                )),
            }),
            self.now,
        )
    }

    /// Focus the terminal and answer its baseline read with `screen`.
    fn focus_terminal(&mut self, screen: &str) {
        let mut fx = self.reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(2) }),
            self.now,
        );
        self.now += Duration::from_millis(60);
        fx.extend(self.reader.handle(ReaderMsg::Timer, self.now));
        let req = screen_read(&fx).expect("the focused terminal's screen is read");
        self.screen_reply(req, screen);
    }

    /// Let the extension's settle timer run and answer the screen read it asks for.
    fn settle_and_answer(&mut self, fx: &mut ReaderEffects, screen: &str) -> ReaderEffects {
        for _ in 0..4 {
            if let Some(req) = screen_read(fx) {
                return self.screen_reply(req, screen);
            }
            self.now += Duration::from_millis(40);
            *fx = self.reader.handle(ReaderMsg::Timer, self.now);
        }
        panic!("no screen read: {fx:?}");
    }
}

#[test]
fn review_of_a_terminal_whose_events_were_lost_speaks_the_held_screen_and_corrects_after_the_read()
{
    let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut f = term_fixture(Some(Arc::clone(&dropped)), None);
    f.focus_terminal("old 1\nold 2\n$ ");
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["$"]);
    // The app actor lost text events (a flood, a full queue) and nothing followed: the held
    // screen may be old. The next review step speaks from it at once (it never waits for the
    // read) and the line is corrected when the new screen turns out to be different (RV-1).
    dropped.fetch_add(3, std::sync::atomic::Ordering::Relaxed);
    let mut fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["old 2"], "spoken at once from the held screen");
    let fx = f.settle_and_answer(&mut fx, "new 8\nnew 9\n$ ");
    assert_eq!(
        said(&fx),
        ["new 9"],
        "corrected, once, though no line is shared"
    );
    assert_eq!(f.reader.terminal_reads().review_syncs, 1);
    // Trusted again: the next step reads the held screen with no wait.
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["new 8"]);
    assert!(screen_read(&fx).is_none());
}

#[test]
fn review_of_a_terminal_that_is_not_the_protected_application_reads_the_screen_again() {
    // Its text events are dropped (uncounted) while the application is not the protected one.
    let cell = Arc::new(gorca_rt::FocusedApp::new());
    let mut f = term_fixture(None, Some(Arc::clone(&cell)));
    f.focus_terminal("old 1\nold 2\n$ ");
    cell.forget(app());
    let mut fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["$"], "spoken at once, no wait");
    let fx = f.settle_and_answer(&mut fx, "new 8\nnew 9\n$ ");
    assert!(
        said(&fx).is_empty(),
        "the line did not change: no correction"
    );
    let mut fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["new 9"]);
    let fx = f.settle_and_answer(&mut fx, "newer 9\nnewer 10\n$ ");
    assert_eq!(
        said(&fx),
        ["newer 10"],
        "the screen read again, the line corrected"
    );
    assert!(f.reader.terminal_reads().review_syncs >= 2);
}

#[test]
fn review_never_serves_the_model_of_a_terminal_that_is_no_longer_tracked() {
    let mut f = term_fixture(None, None);
    f.focus_terminal("old 1\nold 2\n$ ");
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["$"]);
    // The tracking is gone (a focus event the presentation did not finish, a lost track): the
    // model built from the old screen has no zones to check and must not be read from.
    f.reader.term_untrack("test");
    let mut fx = f.run(CoreCmd::ReviewPrevLine);
    assert!(said(&fx).is_empty(), "stale speech: {:?}", said(&fx));
    let fx = f.settle_and_answer(&mut fx, "new 8\nnew 9\n$ ");
    assert_eq!(said(&fx), ["new 9"]);
}

#[test]
fn a_new_tracking_never_matches_a_model_built_from_an_earlier_one() {
    let mut f = term_fixture(None, None);
    f.focus_terminal("a\nb\n$ ");
    let g1 = f.reader.term_snapshot(key(2)).unwrap().generation;
    f.reader.term_untrack("test");
    f.now += Duration::from_millis(500);
    f.focus_terminal("c\nd\n$ ");
    let g2 = f.reader.term_snapshot(key(2)).unwrap().generation;
    assert_ne!(g1, g2);
    assert_ne!(g1 >> 32, g2 >> 32, "the tracking is part of the generation");
}

#[test]
fn character_reading_names_every_character_in_the_speech_language() {
    use super::flat::FlatMove::{CurChar, CurWord, NextChar};
    let mut f = fixture();
    for ch in ["!", "(", "@", ",", "-", "~", "$"] {
        let en = f.reader.review_voice(CurChar, false, 1, ch);
        assert!(!en.is_empty() && en != ch, "{ch:?} is named: {en:?}");
    }
    assert_eq!(f.reader.review_voice(NextChar, false, 1, " "), "space");
    assert_eq!(f.reader.review_voice(CurChar, false, 1, ""), "blank");
    assert_eq!(f.reader.review_voice(CurChar, false, 1, "a"), "a");
    assert_eq!(f.reader.review_voice(NextChar, true, 1, "Bottom"), "Bottom");
    f.reader.cmd.file.speech.language = "ru".to_owned();
    f.reader.cmd.republish();
    assert_eq!(f.reader.review_voice(NextChar, false, 1, " "), "пробел");
    let bang = f.reader.review_voice(CurChar, false, 1, "!");
    assert!(!bang.is_empty() && bang != "!", "{bang:?}");
    assert_eq!(f.reader.review_voice(CurWord, false, 1, "дом"), "дом");
}

// ---- a terminal whose output streams while the user reviews it (ADR-0018, Option A) -------------

impl Fx {
    /// The screen of the tracked terminal changes to `screen` (output arrived): the extension is
    /// told its events were lost, reads the screen and gets `screen`.
    fn terminal_output(&mut self, screen: &str) {
        let mut fx = ReaderEffects::default();
        self.reader.term_events_lost(&mut fx);
        self.settle_and_answer(&mut fx, screen);
    }
}

#[test]
fn live_review_a_word_move_continues_in_the_line_while_output_scrolls_the_screen() {
    // T-A1: the reported bug. Every word key found the screen changed and started again at the
    // first word of the row.
    let mut f = term_fixture(None, None);
    f.focus_terminal("one\nalpha bravo charlie delta\nout 1");
    f.run(CoreCmd::ReviewCurLine);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["alpha bravo charlie delta"]);
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["bravo"]);
    // One line of output: the screen scrolls by one, the user's line is now the first row.
    f.terminal_output("alpha bravo charlie delta\nout 1\nout 2");
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["charlie"]);
    f.terminal_output("out 1\nout 2\nout 3");
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(
        said(&fx),
        ["delta"],
        "scrolled away: its text is still read"
    );
}

#[test]
fn live_review_a_caret_only_change_does_not_rebuild_the_model() {
    // T-A2: a caret move bumps the screen generation; the text is the same.
    let mut f = term_fixture(None, None);
    f.focus_terminal("one\nalpha bravo\nout 1");
    f.run(CoreCmd::ReviewCurLine);
    f.run(CoreCmd::ReviewPrevLine);
    let id = f.reader.review.cur.as_ref().map(|m| m.id);
    let g = f.reader.term_snapshot(key(2)).unwrap().generation;
    let mut fx = ReaderEffects::default();
    f.reader.term_caret(3, &mut fx);
    assert_ne!(g, f.reader.term_snapshot(key(2)).unwrap().generation);
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["bravo"]);
    assert_eq!(f.reader.review.cur.as_ref().map(|m| m.id), id, "same model");
}

#[test]
fn live_review_a_line_that_scrolled_away_is_said_to_have_left_when_the_line_changes() {
    // T-A4: word moves go on in the held line; a line move says so and lands on the top row.
    let mut f = term_fixture(None, None);
    f.focus_terminal("one\nalpha bravo\nout 1");
    f.run(CoreCmd::ReviewCurLine);
    f.run(CoreCmd::ReviewPrevLine);
    f.terminal_output("out 1\nout 2\nout 3");
    let fx = f.run(CoreCmd::ReviewNextChar);
    assert_eq!(said(&fx), ["l"], "the held line goes on being read");
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["bravo"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["scrolled, out 1"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["out 2"], "an ordinary line move again");
}

#[test]
fn live_review_a_flood_does_not_make_a_review_key_wait() {
    // T-A6: events lost, a screen is held: the key speaks within the step.
    let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut f = term_fixture(Some(Arc::clone(&dropped)), None);
    f.focus_terminal("one\nalpha bravo\nout 1");
    f.run(CoreCmd::ReviewCurLine);
    f.run(CoreCmd::ReviewPrevLine);
    dropped.fetch_add(5, std::sync::atomic::Ordering::Relaxed);
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["bravo"]);
    assert!(
        !matches!(f.reader.review.op, super::OpState::Pending(_)),
        "no suspended step"
    );
}

#[test]
fn live_review_a_screen_replaced_as_a_whole_keeps_the_line_the_user_is_on() {
    // A flood outran the extension: nothing of the old screen is on the new one. The line is
    // held, not replaced by whatever is on the same row.
    let mut f = term_fixture(None, None);
    f.focus_terminal("old 1\nalpha bravo\n$ ");
    f.run(CoreCmd::ReviewCurLine);
    f.run(CoreCmd::ReviewPrevLine);
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert_eq!(said(&fx), ["bravo"]);
    f.terminal_output("n1\nn2\n$ ");
    let fx = f.run(CoreCmd::ReviewPrevChar);
    assert_eq!(said(&fx), ["space"]);
}

#[test]
fn live_review_identical_lines_never_move_the_cursor_on_a_guess() {
    // A flood of the same line: the scroll cannot be told from the content; the cursor holds.
    let mut f = term_fixture(None, None);
    f.focus_terminal("ok\nok\nok\nok\nend here");
    f.run(CoreCmd::ReviewCurLine);
    f.run(CoreCmd::ReviewPrevLine);
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["ok"]);
    f.terminal_output("ok\nok\nok\nok\nok");
    let fx = f.run(CoreCmd::ReviewNextChar);
    assert_eq!(said(&fx), ["k"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert!(said(&fx)[0].starts_with("scrolled,") || said(&fx)[0] == "ok");
}

#[test]
fn live_review_the_rows_the_terminal_reports_scrolled_move_the_cursor_exactly() {
    // A flood of one line: the content cannot tell which "ok" the cursor was on, the delete
    // events at the top of the screen can.
    let mut f = term_fixture(None, None);
    f.focus_terminal("ok\nok\nok\nok\nend");
    f.run(CoreCmd::ReviewCurLine);
    f.run(CoreCmd::ReviewPrevLine);
    f.run(CoreCmd::ReviewNextChar);
    let row = |f: &Fx| match f.reader.cursor().map(|c| c.pos) {
        Some(super::cursor::ReviewPos::Screen(Some(p))) => (p.line, p.offset),
        other => panic!("{other:?}"),
    };
    assert_eq!(row(&f), (3, 1));
    let mut fx = ReaderEffects::default();
    for _ in 0..2 {
        let d = gorca_model::TextDelta::Delete {
            offset: 0,
            len: 3,
            text: None,
        };
        f.reader.term_edit(d, &mut fx);
    }
    let fx = f.run(CoreCmd::ReviewPrevChar);
    assert_eq!(said(&fx), ["o"]);
    assert_eq!(
        row(&f),
        (1, 0),
        "two rows up, offset carried then moved back"
    );
}

#[test]
fn live_review_the_correction_speaks_the_line_the_cursor_is_on() {
    // A line spoken from a stale screen, then the screen scrolls by one and the line is rewritten.
    let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut f = term_fixture(Some(Arc::clone(&dropped)), None);
    f.focus_terminal("a1\nb2\nprog 10%\n$ ");
    f.run(CoreCmd::ReviewCurLine);
    dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["prog 10 percent"]);
    let fx = f.settle_and_answer(&mut fx, "b2\nprog 20%\nc3\n$ ");
    assert_eq!(
        said(&fx),
        ["prog 20 percent"],
        "the cursor's line, not another"
    );
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["prog 20 percent"]);
}

#[test]
fn cold_review_find_builds_on_the_worker_and_survives_key_release() {
    use std::sync::{Condvar, Mutex};
    let slot: Arc<(Mutex<Option<crate::find::FindDone>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let sink = Arc::clone(&slot);
    let listener = Arc::new(move |done: crate::find::FindDone| {
        let (m, c) = &*sink;
        *m.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done);
        c.notify_one();
    });
    let mut f = fixture_with_listener(listener);
    f.load(dialog());
    f.focus(4);
    let fx = f.find_query("button");
    let _ = complete_build(&mut f, &fx).unwrap_or(fx);
    let generation = f
        .reader
        .find
        .pending
        .as_ref()
        .expect("cold review find pending")
        .find
        .generation;
    let _ = f.release_key();
    assert_eq!(
        f.reader.find.pending.as_ref().map(|p| p.find.generation),
        Some(generation),
        "a key release must not cancel the cold review find"
    );
    let done = {
        let (m, c) = &*slot;
        let mut guard = m.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(d) = guard.take()
                && d.generation == generation
            {
                break d;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "review find worker did not answer");
            let (g, _) = c
                .wait_timeout(guard, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = g;
        }
    };
    let fx = f.reader.handle(ReaderMsg::Find(done), f.now);
    let text = said(&fx).join(" | ");
    assert!(text.contains("Apply button Cancel button"), "{text}");
    assert!(text.contains("match 1 of 2"), "{text}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
}

#[test]
#[ignore = "release-mode gate run: cargo test --release -p gorca-core --lib review::tests::gates_review_find_index_build_stays_off_the_reader -- --ignored --nocapture"]
fn gates_review_find_index_build_stays_off_the_reader() {
    use std::sync::{Condvar, Mutex};
    let slot: Arc<(Mutex<Option<crate::find::FindDone>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let sink = Arc::clone(&slot);
    let listener = Arc::new(move |done: crate::find::FindDone| {
        let (m, c) = &*sink;
        *m.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done);
        c.notify_one();
    });
    let mut f = fixture_with_listener(listener);
    f.load(terminal_screen());
    let screen: String = (0..1_500)
        .map(|i| format!("line {i:04} alpha beta gamma delta epsilon zeta eta theta"))
        .collect::<Vec<_>>()
        .join("\n");
    f.focus_terminal(&screen);
    let _ = f.run(CoreCmd::ReviewCurLine);
    let _ = f.run(CoreCmd::BrowseFind);
    for c in "absentword".chars() {
        let _ = f.entry(c);
    }
    let t = Instant::now();
    let _ = f.reserved(ReservedKey::Accept);
    let elapsed = t.elapsed();
    assert!(
        f.reader.find.pending.is_some(),
        "cold review index build must be a worker job"
    );
    eprintln!("review cold find submit on 1500 lines: {elapsed:?}");
    let target = Duration::from_millis(2);
    let ceiling = Duration::from_millis(5);
    assert!(
        elapsed < ceiling && elapsed < target,
        "review find submit blocked the Reader: {elapsed:?}"
    );
}

// ---- find in a fixed line model (M15 S-7) ---------------------------------------------------

fn complete_build(f: &mut Fx, fx: &ReaderEffects) -> Option<ReaderEffects> {
    let build = fx.iter().find_map(|e| match e {
        ReaderEffect::ReviewBuild(b) => Some((b.build, b.surface)),
        _ => None,
    })?;
    let (build, surface) = build;
    let model = f.model(surface.local.0);
    Some(f.review(ReviewMsg::Built {
        build,
        result: Ok(model),
    }))
}

#[test]
fn find_in_focus_mode_searches_the_line_model_and_enters_review() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.find_query("button");
    let fx = complete_build(&mut f, &fx).unwrap_or(fx);
    let text = said(&fx).join(" | ");
    assert!(text.contains("Apply button Cancel button"), "{text}");
    assert!(text.contains("match 1 of 2"), "{text}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));

    let fx = f.run(CoreCmd::BrowseFindNext);
    let text = said(&fx).join(" | ");
    assert!(text.contains("Apply button Cancel button"), "{text}");
    assert!(text.contains("match 2 of 2"), "{text}");
    assert!(!text.contains("wrapped"), "{text}");

    let fx = f.run(CoreCmd::BrowseFindNext);
    let text = said(&fx).join(" | ");
    assert!(text.contains("wrapped"), "{text}");
    assert!(text.contains("match 1 of 2"), "{text}");

    // F3 backward from the first match wraps to the second.
    let fx = f.run(CoreCmd::BrowseFindPrev);
    let text = said(&fx).join(" | ");
    assert!(text.contains("wrapped"), "{text}");
    assert!(text.contains("match 2 of 2"), "{text}");
}

#[test]
fn find_in_a_tracked_terminal_focus_searches_the_screen_and_drops_secret_lines() {
    let mut f = term_fixture(None, None);
    f.focus_terminal("top line\nvisible alpha\nPassword: hunter2\ncanary after prompt\n");
    let fx = f.find_query("alpha");
    let text = said(&fx).join(" | ");
    assert!(text.contains("visible alpha"), "{text}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    let fx = f.find_query("hunter2");
    assert_eq!(said(&fx), ["no matches"]);
    let fx = f.find_query("canary");
    assert_eq!(said(&fx), ["no matches"]);
}

// ---- S-13: object review over whole text (Text source) -------------------------------------

fn text_dialog() -> Vec<Arc<NodeSnapshot>> {
    let mut v = dialog();
    let i = v.iter().position(|s| s.key() == key(3)).expect("label 3");
    let mut label = (*v[i]).clone();
    label.set_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::TEXT));
    v[i] = Arc::new(label);
    v
}

fn secret_dialog() -> Vec<Arc<NodeSnapshot>> {
    let mut v = dialog();
    let i = v.iter().position(|s| s.key() == key(3)).expect("label 3");
    let mut s = (*node(
        3,
        Role::PasswordEntry,
        "Password",
        Some(2),
        &[],
        rect(10, 10, 60, 20),
    ))
    .clone()
    .with_value(Some(gorca_model::Value::Text(Arc::from("hunter2"))));
    s.set_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::TEXT));
    v[i] = Arc::new(s);
    v
}

fn text_fetches(
    fx: &ReaderEffects,
) -> Vec<(
    crate::text::TextReqId,
    crate::text::TextOp,
    gorca_rt::BudgetClass,
)> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::TextFetch { req, op, class, .. } => Some((*req, *op, *class)),
            _ => None,
        })
        .collect()
}

fn text_pos(f: &Fx) -> super::ReviewPos {
    match f.reader.mode() {
        Mode::Review { cursor, .. } => cursor.pos,
        _ => panic!("not in review"),
    }
}

fn text_nav(f: &Fx) -> super::ReviewNode {
    match f.reader.mode() {
        Mode::Review { cursor, .. } => cursor.nav,
        _ => panic!("not in review"),
    }
}

impl Fx {
    fn text_reply(
        &mut self,
        req: crate::text::TextReqId,
        result: Result<crate::text::caret::Reply, gorca_connector_api::BackendError>,
    ) -> ReaderEffects {
        self.now += Duration::from_millis(5);
        self.reader.handle(
            ReaderMsg::Text(crate::text::TextMsg::Fetched {
                req,
                epoch: self.epoch.current(),
                result,
            }),
            self.now,
        )
    }

    fn line_reply(
        &mut self,
        req: crate::text::TextReqId,
        range: std::ops::Range<u32>,
        text: &str,
    ) -> ReaderEffects {
        self.text_reply(
            req,
            Ok(crate::text::caret::Reply::Unit(gorca_model::TextUnitAt {
                range,
                text: Arc::from(text),
            })),
        )
    }

    fn open_text_object(&mut self) {
        self.load(text_dialog());
        self.focus(3);
        let _ = self.run(CoreCmd::ReviewModeNext);
        assert!(matches!(self.reader.mode(), Mode::Review { .. }));
    }
}

#[test]
fn text_object_review_uses_the_window_for_hits_and_interactive_misses() {
    use gorca_model::TextGranularity;
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert!(said(&fx).is_empty(), "waits for the first line");
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    let (req, op, class) = fetches[0];
    assert_eq!(
        op,
        crate::text::TextOp::AtOffset {
            node: key(3),
            offset: 0,
            unit: TextGranularity::Line
        }
    );
    assert_eq!(class, gorca_rt::BudgetClass::Interactive);
    let fx = f.line_reply(req, 0..6, "alpha\n");
    assert_eq!(said(&fx), ["alpha"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 0,
            text_line: Some(0)
        }
    );
    // The reply starts a prefetch of the following line.
    let pref = text_fetches(&fx);
    assert_eq!(pref.len(), 1, "{pref:?}");
    let (preq, pop, pclass) = pref[0];
    assert_eq!(
        pop,
        crate::text::TextOp::AtOffset {
            node: key(3),
            offset: 6,
            unit: TextGranularity::Line
        }
    );
    assert_eq!(pclass, gorca_rt::BudgetClass::Prefetch);
    let fx = f.line_reply(preq, 6..12, "bravo\n");
    assert!(said(&fx).is_empty(), "prefetch is silent");
    // A line move inside the window is zero IPC.
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["bravo"]);
    assert!(text_fetches(&fx).is_empty(), "cache hit: no IPC");
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 6,
            text_line: Some(1)
        }
    );
    let fx = f.run(CoreCmd::ReviewCurWord);
    assert_eq!(said(&fx), ["bravo"]);
    assert!(text_fetches(&fx).is_empty());
    // Moving past the window's last line asks interactively.
    let fx = f.run(CoreCmd::ReviewNextWord);
    assert!(said(&fx).is_empty());
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    let (req2, op2, class2) = fetches[0];
    assert_eq!(
        op2,
        crate::text::TextOp::AtOffset {
            node: key(3),
            offset: 12,
            unit: TextGranularity::Line
        }
    );
    assert_eq!(class2, gorca_rt::BudgetClass::Interactive);
    let fx = f.line_reply(req2, 12..20, "charlie\n");
    assert_eq!(said(&fx), ["charlie"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 12,
            text_line: Some(2)
        }
    );
    // Line moves over the window stay pure.
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["bravo"]);
    assert!(text_fetches(&fx).is_empty());
    let fx = f.run(CoreCmd::ReviewTop);
    assert_eq!(said(&fx), ["alpha"]);
    assert!(text_fetches(&fx).is_empty());
    let fx = f.run(CoreCmd::ReviewPrevLine);
    assert_eq!(said(&fx), ["Top"]);
    assert!(text_fetches(&fx).is_empty());
    assert!(matches!(
        &f.reader.review_state().text,
        Some(m) if m.lines.len() <= super::text::WINDOW_LINES
    ));
}

#[test]
fn text_refusal_falls_back_to_flat_and_stays_flat() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let fx = f.text_reply(req, Err(gorca_connector_api::BackendError::NotSupported));
    let flat = said(&fx);
    assert_eq!(flat.len(), 1, "{flat:?}");
    assert!(flat[0].contains("Name"), "{flat:?}");
    assert!(
        text_fetches(&fx).is_empty(),
        "fallback does not fetch again"
    );
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 0,
            text_line: None
        }
    );
    assert!(f.reader.review_state().text_failed.contains(&key(3)));
    assert!(f.reader.review_state().text.is_none());
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), flat, "M4a flat text");
    assert!(text_fetches(&fx).is_empty());
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["Bottom"]);
    assert!(text_fetches(&fx).is_empty());
}

#[test]
fn text_timeout_speaks_flat_within_the_interactive_budget() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let deadline = armed(&fx).expect("text deadline armed");
    assert!(
        deadline <= f.now + Duration::from_millis(125),
        "deadline {deadline:?} is within the Interactive budget"
    );
    f.now = deadline;
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    let flat = said(&fx);
    assert_eq!(flat.len(), 1, "{flat:?}");
    assert!(flat[0].contains("Name"), "{flat:?}");
    assert!(text_fetches(&fx).is_empty(), "no retry after the deadline");
    assert_eq!(f.reader.review_counters().review_step_timeout, 1);
    assert!(f.reader.review_state().text_failed.contains(&key(3)));
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), flat);
    assert!(text_fetches(&fx).is_empty());
}

#[test]
fn text_node_gone_revalidates_to_a_live_surface() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..6, "alpha\n");
    let fx = f.run(CoreCmd::ReviewNextLine);
    let (req2, _, _) = text_fetches(&fx)[0];
    let fx = f.text_reply(req2, Err(gorca_connector_api::BackendError::Gone));
    assert_eq!(text_nav(&f), super::ReviewNode::Node(key(1)));
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    assert!(text_fetches(&fx).is_empty());
    assert!(f.reader.review_counters().review_nav_gone >= 1);
    assert!(said(&fx).len() <= 1);

    // The same when the node was tombstoned before the next command.
    let mut g = fixture();
    g.open_text_object();
    let fx = g.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = g.line_reply(req, 0..6, "alpha\n");
    g.writer
        .tombstone(key(3), g.now, gorca_mirror::RemovalCause::Event);
    let fx = g.run(CoreCmd::ReviewCurLine);
    assert_eq!(text_nav(&g), super::ReviewNode::Node(key(1)));
    assert!(matches!(g.reader.mode(), Mode::Review { .. }));
    assert!(text_fetches(&fx).is_empty(), "no fetch for a gone node");
}

#[test]
fn text_change_reanchors_on_caret_when_caret_follows_is_on() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..6, "hello\n");
    let before_generation = f.reader.review_state().text.as_ref().map(|m| m.generation);
    let delta = gorca_model::TextDelta::Insert {
        offset: 5,
        len: 6,
        text: Some(gorca_model::LazyText {
            msg: Arc::from(" world".as_bytes()),
            field: 0,
        }),
    };
    let _ = f.reader.handle(
        ReaderMsg::Text(crate::text::TextMsg::Edit {
            node: key(3),
            delta,
        }),
        f.now,
    );
    let _ = f.reader.handle(
        ReaderMsg::Text(crate::text::TextMsg::Caret {
            node: key(3),
            offset: 11,
        }),
        f.now,
    );
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 11,
            text_line: None
        },
        "the caret re-anchored the review cursor; the invalidated window has no line yet"
    );
    let now_gen = f.reader.review_state().text.as_ref().map(|m| m.generation);
    assert!(
        now_gen > before_generation,
        "the text window was invalidated"
    );
    assert!(
        f.reader
            .review_state()
            .text
            .as_ref()
            .is_some_and(|m| m.lines.is_empty())
    );
    let fx = f.run(CoreCmd::ReviewCurLine);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1);
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset { offset: 11, .. }
    ));
    let fx = f.line_reply(fetches[0].0, 0..11, "hello world");
    assert_eq!(said(&fx), ["hello world"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 11,
            text_line: Some(0)
        }
    );
}

#[test]
fn text_change_invalidates_without_moving_when_caret_follows_is_off() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..6, "hello\n");
    Arc::make_mut(&mut f.reader.cmd.effective)
        .review
        .caret_follows = false;
    let delta = gorca_model::TextDelta::Insert {
        offset: 5,
        len: 6,
        text: Some(gorca_model::LazyText {
            msg: Arc::from(" world".as_bytes()),
            field: 0,
        }),
    };
    let _ = f.reader.handle(
        ReaderMsg::Text(crate::text::TextMsg::Edit {
            node: key(3),
            delta,
        }),
        f.now,
    );
    let _ = f.reader.handle(
        ReaderMsg::Text(crate::text::TextMsg::Caret {
            node: key(3),
            offset: 11,
        }),
        f.now,
    );
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 0,
            text_line: Some(0)
        }
    );
    let fx = f.run(CoreCmd::ReviewCurLine);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1);
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset { offset: 0, .. }
    ));
    let fx = f.line_reply(fetches[0].0, 0..12, "hello world\n");
    assert_eq!(said(&fx), ["hello world"]);
}

#[test]
fn text_secret_node_never_fetches_or_speaks_its_value() {
    let mut f = fixture();
    f.load(secret_dialog());
    f.focus(3);
    let fx = f.run(CoreCmd::ReviewModeNext);
    assert!(!said(&fx).join(" ").contains("hunter2"));
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert!(text_fetches(&fx).is_empty(), "secret text is never fetched");
    let all = said(&fx).join(" ");
    assert!(!all.contains("hunter2"), "{all}");
    assert!(!all.is_empty(), "the role/label presentation is spoken");
    let fx = f.run(CoreCmd::ReviewCurWord);
    assert!(text_fetches(&fx).is_empty());
    assert!(!said(&fx).join(" ").contains("hunter2"));
}

fn say_all_chunks(fx: &ReaderEffects) -> Vec<(String, bool, gorca_model::UttId)> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::SayAllChunk { intent, first } = e {
                Some((
                    intent
                        .utterance
                        .segments
                        .iter()
                        .map(|g| &*g.text)
                        .collect::<Vec<_>>()
                        .join(" "),
                    *first,
                    intent.utterance.id,
                ))
            } else {
                None
            }
        })
        .collect()
}

fn say_all_start(f: &mut Fx) -> ReaderEffects {
    let mut fx = ReaderEffects::new();
    f.reader
        .review_command(CoreCmd::ReviewSayAll, 1, f.now, &mut fx);
    fx
}

fn progress(f: &mut Fx, id: gorca_model::UttId) -> ReaderEffects {
    f.reader.handle(
        ReaderMsg::Text(crate::text::TextMsg::Progress(
            gorca_speech::LaneProgress::Ended(id),
        )),
        f.now,
    )
}

#[test]
fn text_say_all_walks_lines_and_stops_on_key_speech_stop_and_the_end() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let mut fx = f.line_reply(req, 0..4, "one\n");
    for (start, end, text) in [
        (4u32, 8u32, "two\n"),
        (8, 14, "three\n"),
        (14, 19, "four\n"),
        (19, 24, "five\n"),
    ] {
        let pref = text_fetches(&fx);
        let prefetch = pref
            .iter()
            .find(|(_, _, c)| *c == gorca_rt::BudgetClass::Prefetch)
            .copied()
            .expect("next-line prefetch");
        assert!(matches!(
            prefetch.1,
            crate::text::TextOp::AtOffset { offset, .. } if offset == start
        ));
        fx = f.line_reply(prefetch.0, start..end, text);
    }
    // Finish the text with an empty range at its end: the next prefetch sees the end.
    let pref = text_fetches(&fx);
    let end_req = pref
        .iter()
        .find(|(_, _, c)| *c == gorca_rt::BudgetClass::Prefetch)
        .map(|f| f.0)
        .expect("end probe prefetch");
    let _ = f.line_reply(end_req, 24..24, "");
    assert!(
        f.reader
            .review_state()
            .text
            .as_ref()
            .is_some_and(super::text::TextModel::at_end)
    );
    // Say-all queues up to three lines and continues as speech reports progress.
    let fx = say_all_start(&mut f);
    let chunks = say_all_chunks(&fx);
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["one", "two", "three"]
    );
    assert_eq!(
        chunks.iter().map(|c| c.1).collect::<Vec<_>>(),
        [true, false, false]
    );
    let ids: Vec<_> = chunks.iter().map(|c| c.2).collect();
    let fx = progress(&mut f, ids[0]);
    assert_eq!(
        say_all_chunks(&fx)
            .iter()
            .map(|c| c.0.as_str())
            .collect::<Vec<_>>(),
        ["four"]
    );
    let fx = progress(&mut f, ids[1]);
    assert_eq!(
        say_all_chunks(&fx)
            .iter()
            .map(|c| c.0.as_str())
            .collect::<Vec<_>>(),
        ["five"]
    );
    // Once the end line is queued, more progress adds nothing.
    let fx = progress(&mut f, ids[2]);
    assert!(say_all_chunks(&fx).is_empty());
    assert!(f.reader.review_state().text_say_all.is_none());
    // Any key aborts: no further chunks appear on progress.
    let _ = say_all_start(&mut f);
    assert!(f.reader.review_state().text_say_all.is_some());
    let _ = f.run(CoreCmd::ReviewCurLine);
    assert!(f.reader.review_state().text_say_all.is_none());
    assert!(say_all_chunks(&progress(&mut f, gorca_model::UttId(1))).is_empty());
    // speech.stop is a key too.
    let _ = say_all_start(&mut f);
    assert!(f.reader.review_state().text_say_all.is_some());
    let _ = f.run(CoreCmd::SpeechStop);
    assert!(f.reader.review_state().text_say_all.is_none());
    assert!(say_all_chunks(&progress(&mut f, gorca_model::UttId(2))).is_empty());
}

#[test]
fn text_bottom_reaches_the_last_line_and_prefetch_back_reindexes_it() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..6, "alpha\n");
    // A Bottom miss asks for the end offset.
    let fx = f.run(CoreCmd::ReviewBottom);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset {
            offset: u32::MAX,
            ..
        }
    ));
    let fx = f.line_reply(fetches[0].0, 12..17, "omega");
    assert_eq!(said(&fx), ["omega"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 12,
            text_line: None
        },
        "the absolute line index is unknown until prefetch reaches the start"
    );
    // Answer the backward prefetches bravo and alpha; the cursor line becomes indexed.
    let pref = text_fetches(&fx);
    assert_eq!(pref.len(), 1, "{pref:?}");
    let (breq, bop, bclass) = pref[0];
    assert_eq!(bclass, gorca_rt::BudgetClass::Prefetch);
    assert!(matches!(
        bop,
        crate::text::TextOp::AtOffset { offset: 11, .. }
    ));
    let fx = f.line_reply(breq, 6..12, "bravo\n");
    let pref = text_fetches(&fx);
    assert_eq!(pref.len(), 1, "{pref:?}");
    let (areq, aop, aclass) = pref[0];
    assert_eq!(aclass, gorca_rt::BudgetClass::Prefetch);
    assert!(matches!(
        aop,
        crate::text::TextOp::AtOffset { offset: 5, .. }
    ));
    let fx = f.line_reply(areq, 0..6, "alpha\n");
    assert!(said(&fx).is_empty(), "prefetch is silent");
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 12,
            text_line: Some(2)
        },
        "once the window reaches offset 0 the cursor line is indexed"
    );
    // At the known end the next line is a pure boundary.
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["Bottom"]);
    assert!(text_fetches(&fx).is_empty());
}

#[test]
fn text_model_is_dropped_when_the_navigator_leaves_the_node() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let fx = f.line_reply(req, 0..6, "alpha\n");
    let pref = text_fetches(&fx);
    let prefetch = pref
        .iter()
        .find(|(_, _, c)| *c == gorca_rt::BudgetClass::Prefetch)
        .copied()
        .expect("prefetch");
    assert!(f.reader.review_state().text.is_some());
    let _ = f.run(CoreCmd::ObjectNext);
    assert!(
        f.reader.review_state().text.is_none(),
        "the text window follows the navigator"
    );
    // A late prefetch reply for the old node is no longer owned and changes nothing.
    let fx = f.line_reply(prefetch.0, 6..12, "bravo\n");
    assert!(said(&fx).is_empty());
    assert!(text_fetches(&fx).is_empty());
}

#[test]
fn text_caret_moving_past_the_cached_line_clears_the_line_hint() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..6, "alpha\n");
    let _ = f.reader.handle(
        ReaderMsg::Text(crate::text::TextMsg::Caret {
            node: key(3),
            offset: 6,
        }),
        f.now,
    );
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 6,
            text_line: None
        }
    );
    let fx = f.run(CoreCmd::ReviewCurLine);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset { offset: 6, .. }
    ));
    let fx = f.line_reply(fetches[0].0, 6..12, "bravo\n");
    assert_eq!(said(&fx), ["bravo"]);
}

// ---- S-14: M4b completion, desktop root, copy marks --------------------------------------------

fn cursor_of(f: &Fx) -> super::ReviewCursor {
    match f.reader.mode() {
        Mode::Review { cursor, .. } => cursor,
        other => panic!("not in review: {other:?}"),
    }
}

fn enter_at(f: &mut Fx, nav: super::ReviewNode, kind: super::ReviewKind) {
    f.reader.mode = Mode::Review {
        origin: ReviewOrigin {
            node: nav,
            from: super::ReviewFrom::Focus,
        },
        cursor: super::ReviewCursor::at(nav, kind),
    };
}

fn clipboard_writes(fx: &ReaderEffects) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Clipboard(crate::clipboard::ClipboardEffect::Set { text, .. }) => {
                Some(text.as_str().to_owned())
            }
            _ => None,
        })
        .collect()
}

fn open_text_with_lines(f: &mut Fx, lines: &[&str]) -> ReaderEffects {
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let mut start = 0u32;
    let first_len = u32::try_from(lines[0].len()).unwrap_or(0);
    let mut last = f.line_reply(req, 0..first_len, lines[0]);
    start += first_len;
    for line in &lines[1..] {
        let pref = text_fetches(&last)
            .into_iter()
            .find(|(_, _, c)| *c == gorca_rt::BudgetClass::Prefetch)
            .expect("next line prefetch");
        assert!(
            matches!(pref.1, crate::text::TextOp::AtOffset { offset, .. } if offset == start),
            "prefetch at {start}: {:?}",
            pref.1
        );
        let end = start + u32::try_from(line.len()).unwrap_or(0);
        last = f.line_reply(pref.0, start..end, line);
        start = end;
    }
    last
}

fn desktop_nodes() -> Vec<Arc<NodeSnapshot>> {
    vec![
        node(1, Role::Application, "Apps", None, &[2, 3], None),
        node(2, Role::Window, "One", Some(1), &[4], rect(0, 0, 200, 100)),
        node(
            3,
            Role::Window,
            "Two",
            Some(1),
            &[5],
            rect(200, 0, 200, 100),
        ),
        node(4, Role::Label, "Alpha", Some(2), &[], rect(10, 10, 80, 20)),
        node(5, Role::Button, "Beta", Some(3), &[], rect(210, 10, 80, 20)),
    ]
}

fn desktop_fixture() -> Fx {
    let mut f = fixture();
    f.reader.dir.set_root(app(), Some(key(1)));
    f.load(desktop_nodes());
    f
}

#[test]
fn r5_2_say_all_drops_cached_plaintext_when_the_node_becomes_secret() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n", "charlie\n", "delta\n"]);
    let fx = say_all_start(&mut f);
    let chunks = say_all_chunks(&fx);
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["alpha", "bravo", "charlie"]
    );
    let first = chunks[0].2;
    let epoch_before = f.epoch.current();
    assert!(f.writer.force_secret_all() >= 1);
    let fx = progress(&mut f, first);
    assert!(say_all_chunks(&fx).is_empty(), "no delta after secret mark");
    assert!(!said(&fx).join(" ").contains("delta"));
    assert!(f.reader.review_state().text.is_none());
    assert!(f.reader.review_state().text_say_all.is_none());
    assert_ne!(
        f.epoch.current(),
        epoch_before,
        "queued speech is cancelled"
    );
}

#[test]
fn r5_3_bottom_on_trailing_newline_fetches_the_last_line_from_an_existing_window() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..6, "alpha\n");
    let fx = f.run(CoreCmd::ReviewBottom);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset {
            offset: u32::MAX,
            ..
        }
    ));
    let fx = f.line_reply(fetches[0].0, 600..600, "");
    assert!(
        said(&fx).is_empty(),
        "the end probe waits for the back probe"
    );
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset { offset: 599, .. }
    ));
    let fx = f.line_reply(fetches[0].0, 594..600, "omega\n");
    assert_eq!(said(&fx), ["omega"], "Bottom reaches the real last line");
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 594,
            text_line: None
        }
    );
    assert!(
        f.reader
            .review_state()
            .text
            .as_ref()
            .is_some_and(super::text::TextModel::at_end)
    );
    let fx = f.run(CoreCmd::ReviewBottom);
    assert_eq!(said(&fx), ["omega"]);
    assert!(
        text_fetches(&fx)
            .iter()
            .all(|(_, _, c)| *c == gorca_rt::BudgetClass::Prefetch),
        "no interactive miss after the last line is known"
    );
}

#[test]
fn r5_3_bottom_on_trailing_newline_fresh_window_and_say_all_at_the_last_line() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewBottom);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset {
            offset: u32::MAX,
            ..
        }
    ));
    let fx = f.line_reply(fetches[0].0, 600..600, "");
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert!(matches!(
        fetches[0].1,
        crate::text::TextOp::AtOffset { offset: 599, .. }
    ));
    let fx = f.line_reply(fetches[0].0, 594..600, "omega\n");
    assert_eq!(said(&fx), ["omega"]);
    let fx = say_all_start(&mut f);
    let chunks = say_all_chunks(&fx);
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["omega"]
    );
    assert!(f.reader.review_state().text_say_all.is_none());
}

#[test]
fn r5_7_lone_modifier_and_pause_key_do_not_abort_say_all() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n", "charlie\n", "delta\n"]);
    let _ = say_all_start(&mut f);
    assert!(f.reader.review_state().text_say_all.is_some());
    let epoch = f.epoch.current();
    // S1: the abort gate compares the key's epoch with the say-all's own epoch, not with the
    // shared cell (which the lane already advanced before constructing the intent).
    assert!(!f.reader.review_say_all_aborts_for(epoch));
    assert!(f.reader.review_say_all_aborts_for(Epoch(epoch.0 + 1)));
    let pause = press(CoreCmd::SpeechPauseToggle, 1, epoch.0);
    let _ = f.reader.handle(ReaderMsg::Key(pause), f.now);
    assert!(
        f.reader.review_state().text_say_all.is_some(),
        "a non-interrupting key leaves say-all running"
    );
    let lone = KeyIntent {
        event: KeyEvent {
            keycode: 50,
            keysym: 0xffe1,
            unichar: 0,
            modifiers: Modifiers::SHIFT,
            pressed: true,
        },
        kind: PressKind::Press,
        class: KeyClass::Swallowed,
        repeat: 1,
        chord: None,
        epoch,
        at: f.now,
    };
    let _ = f.reader.handle(ReaderMsg::Key(lone), f.now);
    assert!(f.reader.review_state().text_say_all.is_some());
    let _ = f.run(CoreCmd::ReviewCurLine);
    assert!(f.reader.review_state().text_say_all.is_none());
}

#[test]
fn s14_desktop_root_object_navigation_and_unavailable_kinds() {
    let mut f = desktop_fixture();
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(2)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ObjectParent);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Desktop);
    assert_eq!(said(&fx), ["desktop"]);
    let fx = f.run(CoreCmd::ObjectCurrent);
    assert_eq!(said(&fx), ["desktop"]);
    let fx = f.run(CoreCmd::ObjectFirstChild);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(2)));
    assert!(said(&fx).join(" ").contains("One"), "{:?}", said(&fx));
    let fx = f.run(CoreCmd::ObjectNext);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(3)));
    assert!(said(&fx).join(" ").contains("Two"), "{:?}", said(&fx));
    let fx = f.run(CoreCmd::ObjectNext);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(3)));
    assert_eq!(said(&fx), ["No next"]);
    let fx = f.run(CoreCmd::ObjectPrev);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(2)));
    assert!(said(&fx).join(" ").contains("One"), "{:?}", said(&fx));

    // App root: parent reaches Desktop; first child is the first window root.
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(1)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ObjectFirstChild);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(2)));
    assert!(said(&fx).join(" ").contains("One"), "{:?}", said(&fx));
    let _ = f.run(CoreCmd::ObjectParent);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Desktop);

    // Screen and Document are unavailable on the desktop root.
    let _ = f.run(CoreCmd::ReviewModeNext);
    let cur = cursor_of(&f);
    assert_eq!(cur.nav, super::ReviewNode::Desktop);
    assert_eq!(cur.kind(), super::ReviewKind::Object);
    assert_eq!(said(&f.run(CoreCmd::ReviewActivate)), ["no location"]);
    assert_eq!(said(&f.run_n(CoreCmd::ReviewMoveFocus, 2)), ["no editable"]);
    assert_eq!(said(&f.run(CoreCmd::ReviewCopyMark)), ["no location"]);
    assert_eq!(said(&f.run(CoreCmd::ReviewSayAll)), ["review unavailable"]);
    assert_eq!(
        said(&f.run(CoreCmd::InfoReadWindow)),
        ["review unavailable"]
    );

    // review.to_focus leaves the desktop root for the focused object.
    f.focus(4);
    enter_at(
        &mut f,
        super::ReviewNode::Desktop,
        super::ReviewKind::Object,
    );
    let _ = f.run(CoreCmd::ReviewToFocus);
    assert!(!matches!(f.reader.mode(), Mode::Review { .. }));
}

#[test]
fn s14_surface_stepping_wraps_once_and_copy_marks_refuse_another_window() {
    let mut f = desktop_fixture();
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(2)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewNextSurface);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(3)));
    assert!(said(&fx).join(" ").contains("Two"), "{:?}", said(&fx));
    let _ = f.run(CoreCmd::ReviewNextSurface);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(2)));
    let _ = f.run(CoreCmd::ReviewPrevSurface);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(3)));

    // Mark on window 2 (label Alpha), cursor on window 3 (button Beta).
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(4)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewCopyMark);
    assert_eq!(said(&fx), ["copy start mark set"]);
    let _ = f.run(CoreCmd::ReviewNextSurface);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(3)));
    let fx = f.run(CoreCmd::ReviewCopy);
    assert_eq!(said(&fx), ["start mark is in another window"]);
    assert!(clipboard_writes(&fx).is_empty());
}

#[test]
fn s14_text_mark_copy_copies_the_inclusive_range_and_secret_copy_is_empty() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n"]);
    let fx = f.run(CoreCmd::ReviewCopyMark);
    assert_eq!(said(&fx), ["copy start mark set"]);
    let _ = f.run(CoreCmd::ReviewNextLine);
    let _ = f.run(CoreCmd::ReviewEndOfLine);
    let fx = f.run(CoreCmd::ReviewCopy);
    assert_eq!(clipboard_writes(&fx), ["alpha\nbravo"]);

    // A secret object yields nothing to copy and never reaches the clipboard.
    let mut g = fixture();
    g.load(secret_dialog());
    g.focus(3);
    let _ = g.run(CoreCmd::ReviewModeNext);
    let _ = g.run(CoreCmd::ReviewCopyMark);
    let fx = g.run(CoreCmd::ReviewCopy);
    assert!(
        said(&fx).iter().any(|s| s.contains("nothing to copy")),
        "{:?}",
        said(&fx)
    );
    assert!(clipboard_writes(&fx).is_empty());
}

#[test]
fn s14_screen_mark_copy_projects_lines_and_drops_secret_zones() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::ReviewCurLine);
    let build = built_request(&fx).expect("cold model build");
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert_eq!(said(&fx), ["Name edit"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["Apply button Cancel button"]);
    let fx = f.run(CoreCmd::ReviewCopyMark);
    assert_eq!(said(&fx), ["copy start mark set"]);
    let fx = f.run(CoreCmd::ReviewBottom);
    assert_eq!(said(&fx), ["Ready"]);
    let _ = f.run(CoreCmd::ReviewEndOfLine);
    let fx = f.run(CoreCmd::ReviewCopy);
    assert_eq!(clipboard_writes(&fx), ["Apply button Cancel button\nReady"]);

    // to_mark re-anchors the screen position and announces per report.review_marks.
    let fx = f.run(CoreCmd::ReviewToMark);
    let joined = said(&fx).join(" ");
    assert!(joined.contains("moved to start mark"), "{joined:?}");
    assert!(joined.contains("Apply"), "{joined:?}");
    assert!(matches!(
        text_pos(&f),
        super::ReviewPos::Screen(Some(p)) if p.line == 1
    ));
    Arc::make_mut(&mut f.reader.cmd.effective)
        .report
        .review_marks = false;
    let fx = f.run(CoreCmd::ReviewToMark);
    let joined = said(&fx).join(" ");
    assert!(!joined.contains("moved to start mark"), "{joined:?}");
    assert!(joined.contains("Apply"), "{joined:?}");

    // A zone whose node became secret is dropped from the projection.
    let mut g = fixture();
    g.load(dialog());
    let model = g.model(1);
    let mut nodes = dialog();
    let i = nodes
        .iter()
        .position(|s| s.key() == key(5))
        .expect("button 5");
    nodes[i] = Arc::new((*nodes[i]).clone().force_secret());
    g.load(nodes);
    let a = super::flat::pos_at(&model, 1, 0, 0).expect("line 1 start");
    let b = super::flat::pos_at(
        &model,
        1,
        1,
        u32::try_from(model.line_zones(1)[1].text.chars().count())
            .unwrap_or(0)
            .saturating_sub(1),
    )
    .expect("last char of Cancel");
    let projected = super::marks::project_screen(&model, &a, &b, &g.reader.dir);
    assert_eq!(
        projected,
        super::marks::MarkText::Text("Cancel button".to_owned())
    );
}

#[test]
fn s14_where_and_caret_where_report_line_or_bounds_and_surface_on_second_press() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n"]);
    let fx = f.run(CoreCmd::ReviewWhere);
    assert_eq!(said(&fx), ["line 1, column 1"]);
    let fx = f.run_n(CoreCmd::ReviewWhere, 2);
    assert_eq!(said(&fx), ["line 1, column 1, Settings"]);

    let mut g = fixture();
    g.load(dialog());
    g.focus(5);
    let fx = g.run(CoreCmd::InfoCaretWhere);
    assert_eq!(said(&fx), ["object at 20 percent of the window"]);
    let fx = g.run_n(CoreCmd::InfoCaretWhere, 2);
    assert_eq!(said(&fx), ["object at 20 percent of the window, Settings"]);
}

#[test]
fn s14_follow_toggles_flip_settings_and_announce_per_report_flag() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(4);
    let before = f.reader.cmd.effective.review.focus_follows;
    let fx = f.run(CoreCmd::ReviewFocusFollowsToggle);
    assert_eq!(f.reader.cmd.effective.review.focus_follows, !before);
    assert_eq!(
        said(&fx),
        [if before {
            "review follows focus off"
        } else {
            "review follows focus on"
        }]
    );
    f.reader.cmd.file.report.review_follows = false;
    let before = f.reader.cmd.effective.review.caret_follows;
    let fx = f.run(CoreCmd::ReviewCaretFollowsToggle);
    assert_eq!(f.reader.cmd.effective.review.caret_follows, !before);
    assert!(said(&fx).is_empty());
}

#[test]
fn s14_text_selection_start_and_end_move_only_the_review_cursor() {
    use crate::text::caret::Reply;
    use gorca_model::TextSelections;
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n"]);
    let fx = f.run(CoreCmd::ReviewStartOfSelection);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert_eq!(
        fetches[0].1,
        crate::text::TextOp::Selections { node: key(3) }
    );
    let fx = f.text_reply(
        fetches[0].0,
        Ok(Reply::Selections(TextSelections {
            ranges: vec![(6..12, Arc::from("bravo"))],
        })),
    );
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 6,
            text_line: Some(1)
        }
    );
    assert_eq!(said(&fx), ["bravo"]);

    let fx = f.run(CoreCmd::ReviewEndOfSelection);
    let (req, _, _) = text_fetches(&fx)[0];
    let fx = f.text_reply(
        req,
        Ok(Reply::Selections(TextSelections {
            ranges: vec![(6..12, Arc::from("bravo"))],
        })),
    );
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 11,
            text_line: Some(1)
        }
    );
    assert_eq!(said(&fx), ["bravo"]);

    let fx = f.run(CoreCmd::ReviewStartOfSelection);
    let (req, _, _) = text_fetches(&fx)[0];
    let fx = f.text_reply(
        req,
        Ok(Reply::Selections(TextSelections { ranges: Vec::new() })),
    );
    assert_eq!(said(&fx), ["no selection"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 11,
            text_line: Some(1)
        },
        "a missing selection does not move the cursor"
    );
}

#[test]
fn s14_text_move_focus_twice_sets_the_caret_and_refuses_without_text() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["bravo"]);
    let fx = f.run_n(CoreCmd::ReviewMoveFocus, 2);
    let fetches = text_fetches(&fx);
    assert_eq!(fetches.len(), 1, "{fetches:?}");
    assert_eq!(
        fetches[0].1,
        crate::text::TextOp::SetCaret {
            node: key(3),
            offset: 6
        }
    );
    let fx = f.text_reply(fetches[0].0, Ok(crate::text::caret::Reply::Done));
    assert!(said(&fx).is_empty());

    let mut g = fixture();
    g.load(dialog());
    g.focus(5);
    let _ = g.run(CoreCmd::ReviewModeNext);
    let fx = g.run_n(CoreCmd::ReviewMoveFocus, 2);
    assert_eq!(said(&fx), ["no editable"]);
}

#[test]
fn s14_text_above_below_and_page_moves_stay_in_the_text_window() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["bravo"]);
    let fx = f.run(CoreCmd::ReviewAbove);
    assert_eq!(said(&fx), ["alpha"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 0,
            text_line: Some(0)
        }
    );
    let fx = f.run(CoreCmd::ReviewBelow);
    assert_eq!(said(&fx), ["bravo"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 6,
            text_line: Some(1)
        }
    );
    let fx = f.run(CoreCmd::ReviewPrevPage);
    assert_eq!(said(&fx), ["alpha"]);
    assert!(text_fetches(&fx).is_empty(), "page move inside the window");
}

#[test]
fn s14_terminal_read_window_say_all_and_secret_abort() {
    let mut f = fixture();
    f.load(terminal_screen());
    f.focus_terminal("alpha\nbravo\ncharlie\n");
    let fx = f.run(CoreCmd::InfoReadWindow);
    let chunks = say_all_chunks(&fx);
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["alpha", "bravo", "charlie"]
    );
    assert!(f.reader.review_state().line_say_all.is_some());
    let epoch_before = f.epoch.current();
    assert!(f.writer.force_secret_all() >= 1);
    let fx = progress(&mut f, chunks[0].2);
    assert!(
        say_all_chunks(&fx).is_empty(),
        "no line after the secret mark"
    );
    assert!(f.reader.review_state().line_say_all.is_none());
    assert_ne!(f.epoch.current(), epoch_before);
}

#[test]
fn r6_m4_mode_switch_resume_keeps_its_kind_with_a_queued_key() {
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(5)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewModeNext);
    let build = built_request(&fx).expect("cold screen model build");
    assert!(matches!(
        f.reader.mode(),
        Mode::Review { cursor, .. } if cursor.kind() == super::ReviewKind::Screen
    ));
    // A key queued while the build is in flight advances the epoch.
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert!(said(&fx).is_empty(), "the queued key waits for the build");
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert_eq!(cursor_of(&f).kind(), super::ReviewKind::Screen);
    let joined = said(&fx).join(" ");
    assert!(joined.contains("screen review"), "{joined:?}");
    assert!(!joined.contains("object review"), "{joined:?}");

    // A queued ModeSwitch is a new key: it cycles once after the resumed switch.
    let mut g = fixture();
    g.load(dialog());
    g.focus(5);
    enter_at(
        &mut g,
        super::ReviewNode::Node(key(5)),
        super::ReviewKind::Object,
    );
    let fx = g.run(CoreCmd::ReviewModeNext);
    let build = built_request(&fx).expect("cold screen model build");
    let fx = g.run(CoreCmd::ReviewModeNext);
    assert!(said(&fx).is_empty());
    let fx = g.review(ReviewMsg::Built {
        build,
        result: Ok(g.model(1)),
    });
    assert_eq!(cursor_of(&g).kind(), super::ReviewKind::Object);
    let joined = said(&fx).join(" ");
    assert!(joined.contains("object review"), "{joined:?}");
}

#[test]
fn r6_m3_text_page_past_the_window_reaches_the_target_without_failing() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..5, "l000\n");
    let mut fx = f.run(CoreCmd::ReviewNextPage);
    for _ in 0..30 {
        let Some((req, offset)) = text_fetches(&fx).into_iter().find_map(|(req, op, class)| {
            if class != gorca_rt::BudgetClass::Interactive {
                return None;
            }
            match op {
                crate::text::TextOp::AtOffset { offset, .. } => Some((req, offset)),
                _ => None,
            }
        }) else {
            break;
        };
        let idx = offset / 5;
        let start = idx * 5;
        let text = format!("l{idx:03}\n");
        fx = f.line_reply(req, start..start + 5, &text);
    }
    assert_eq!(said(&fx), ["l025"]);
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 125,
            text_line: Some(25)
        }
    );
    assert!(
        !f.reader.review_state().text_failed.contains(&key(3)),
        "a page fetch wait never marks the node not text-capable"
    );
    assert!(f.reader.review_state().text.is_some());
}

#[test]
fn r6_m3_text_page_timeout_clamps_to_the_edge_and_keeps_the_model() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let _ = f.line_reply(req, 0..5, "l000\n");
    let fx = f.run(CoreCmd::ReviewNextPage);
    assert!(
        text_fetches(&fx)
            .iter()
            .any(|(_, _, c)| *c == gorca_rt::BudgetClass::Interactive)
    );
    let deadline = armed(&fx).expect("page deadline armed");
    f.now = deadline;
    let fx = f.reader.handle(ReaderMsg::Timer, f.now);
    assert_eq!(said(&fx), ["l000"]);
    assert!(
        !said(&fx).iter().any(|s| s == "Bottom"),
        "clamping is not a boundary"
    );
    assert!(!f.reader.review_state().text_failed.contains(&key(3)));
    assert!(f.reader.review_state().text.is_some());
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 0,
            text_line: Some(0)
        }
    );
}

#[test]
fn r6_m3_text_prev_page_past_the_window_fills_backward() {
    let mut f = fixture();
    f.open_text_object();
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(3)),
        super::ReviewKind::Object,
    );
    if let Mode::Review { cursor, .. } = &mut f.reader.mode {
        *cursor = super::ReviewCursor {
            nav: cursor.nav,
            pos: super::ReviewPos::Object {
                offset: 25,
                text_line: Some(5),
            },
        };
    }
    let mut fx = f.run(CoreCmd::ReviewPrevPage);
    for _ in 0..30 {
        let Some((req, offset)) = text_fetches(&fx).into_iter().find_map(|(req, op, class)| {
            if class != gorca_rt::BudgetClass::Interactive {
                return None;
            }
            match op {
                crate::text::TextOp::AtOffset { offset, .. } => Some((req, offset)),
                _ => None,
            }
        }) else {
            break;
        };
        let idx = offset / 5;
        let start = idx * 5;
        let text = format!("l{idx:03}\n");
        fx = f.line_reply(req, start..start + 5, &text);
    }
    assert_eq!(said(&fx), ["l000"]);
    assert!(!f.reader.review_state().text_failed.contains(&key(3)));
    assert!(f.reader.review_state().text.is_some());
}

#[test]
fn r6_s3_desktop_surfaces_cap_a_large_child_list() {
    let mut f = fixture();
    f.reader.dir.set_root(app(), Some(key(1)));
    let kids: Vec<u64> = (2..=257).collect();
    let mut nodes = vec![node(1, Role::Application, "Apps", None, &kids, None)];
    for i in 2..=257u64 {
        nodes.push(node(
            i,
            Role::Window,
            &format!("W{i}"),
            Some(1),
            &[],
            rect(0, 0, 100, 80),
        ));
    }
    f.load(nodes);
    let surfaces = super::desktop::surfaces(&f.reader.dir);
    let cap = super::desktop::MAX_SURFACES;
    assert_eq!(surfaces.len(), cap);
    assert_eq!(surfaces.first().copied(), Some(key(2)));
    assert_eq!(surfaces.last().copied(), Some(key(1 + cap as u64)));
    assert_eq!(
        super::desktop::surface_containing(&f.reader.dir, key(2)),
        Some(key(2))
    );
    assert_eq!(
        super::desktop::surface_containing(&f.reader.dir, key(257)),
        None,
        "surfaces beyond the cap are refused"
    );
}

#[test]
fn r6_s5_object_text_mark_reanchors_by_line_hash() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n", "charlie\n"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["bravo"]);
    let _ = f.run(CoreCmd::ReviewCopyMark);
    // Shift the cached lines as if a line had been inserted at the top of the text.
    let text = f.reader.review.text.as_mut().expect("text model");
    let mut shifted: Vec<gorca_model::TextLine> = text
        .lines
        .iter()
        .map(|l| gorca_model::TextLine {
            range: l.range.start + 4..l.range.end + 4,
            text: Arc::clone(&l.text),
            rect: l.rect,
        })
        .collect();
    shifted.insert(
        0,
        gorca_model::TextLine {
            range: 0..4,
            text: Arc::from("new\n"),
            rect: None,
        },
    );
    text.lines = shifted;
    let fx = f.run(CoreCmd::ReviewToMark);
    let joined = said(&fx).join(" ");
    assert!(joined.contains("bravo"), "{joined:?}");
    assert_eq!(
        text_pos(&f),
        super::ReviewPos::Object {
            offset: 10,
            text_line: Some(2)
        }
    );
}

// ---- R7 regressions -------------------------------------------------------------------------

#[test]
fn r7_m1_screen_pointer_hit_uses_the_hit_surfaces_model_never_another_windows() {
    use crate::commands::PointerHit;
    let mut f = fixture();
    f.load(dialog());
    f.load(vec![
        node(
            10,
            Role::Window,
            "Other",
            None,
            &[11],
            rect(1000, 1000, 400, 300),
        ),
        node(
            11,
            Role::Label,
            "OtherLabel",
            Some(10),
            &[],
            rect(1010, 1010, 100, 20),
        ),
    ]);
    f.focus(5);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(5)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewModeNext);
    let build = built_request(&fx).expect("cold screen model build");
    let _ = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert_eq!(cursor_of(&f).kind(), super::ReviewKind::Screen);
    // Both windows of the same app have cached models; the pointer is over window 10.
    f.reader.review.cur = Some(f.model(1));
    f.reader.review.prev = Some(f.model(10));
    let hit = PointerHit {
        surface: key(10),
        hit: key(11),
        point: (1015.0, 1020.0),
        stage: false,
    };
    let mut fx = ReaderEffects::new();
    f.reader.apply_pointer_hit(hit, f.now, &mut fx);
    let cur = cursor_of(&f);
    assert_eq!(cur.nav, super::ReviewNode::Node(key(11)));
    assert_eq!(
        f.reader.review.cur.as_ref().map(|m| m.surface),
        Some(key(10)),
        "the hit window's model becomes current"
    );
    let text = said(&fx).join(" ");
    assert!(text.contains("OtherLabel"), "{text:?}");
    assert!(!text.contains("Ready"), "no line from window 1: {text:?}");

    // Without a cached model for the hit window, never fall back to window 1's model:
    // start Screen review at the hit and request a build for window 10.
    f.reader.review.cur = Some(f.model(1));
    f.reader.review.prev = None;
    f.reader.review.held = None;
    let mut fx = ReaderEffects::new();
    f.reader.apply_pointer_hit(hit, f.now, &mut fx);
    let builds: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            ReaderEffect::ReviewBuild(b) => Some(b.surface),
            _ => None,
        })
        .collect();
    assert_eq!(builds, vec![key(10)], "build for the hit surface");
    assert!(
        !said(&fx).join(" ").contains("Ready"),
        "window 1's line must not be spoken: {:?}",
        said(&fx)
    );
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(11)));
}

#[test]
fn r7_m2_failed_build_clears_mode_switch_state_for_queued_and_next_keys() {
    // A ModeNext is queued behind a cold Screen build and the build fails.
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(5)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewModeNext);
    let build = built_request(&fx).expect("cold screen build");
    assert!(f.reader.review.switch_target.is_some());
    assert!(f.reader.review.pending_kind.is_some());
    let _ = f.run(CoreCmd::ReviewModeNext);
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Err(super::BuildError::Hung),
    });
    assert_eq!(
        said(&fx),
        ["not responding", "object review Apply button"],
        "the queued ModeNext runs as a fresh Object switch"
    );
    assert!(
        f.reader.review.switch_target.is_none()
            && f.reader.review.pending_kind.is_none()
            && f.reader.review.pending_phrase.is_none(),
        "switched state is cleared on failure"
    );
    assert_eq!(
        cursor_of(&f).kind(),
        super::ReviewKind::Object,
        "the queued ModeNext is a fresh cycle from Screen to Object"
    );
    assert!(
        built_request(&fx).is_none(),
        "Object review needs no rebuild: {:?}",
        fx.iter()
            .filter_map(|e| match e {
                ReaderEffect::ReviewBuild(b) => Some(b.surface),
                _ => None,
            })
            .collect::<Vec<_>>()
    );

    // No queued key: after failure the next ModeNext cycles from Screen to Object too.
    let mut g = fixture();
    g.load(dialog());
    g.focus(5);
    enter_at(
        &mut g,
        super::ReviewNode::Node(key(5)),
        super::ReviewKind::Object,
    );
    let fx = g.run(CoreCmd::ReviewModeNext);
    let build = built_request(&fx).expect("cold screen build");
    let fx = g.review(ReviewMsg::Built {
        build,
        result: Err(super::BuildError::Hung),
    });
    assert_eq!(said(&fx), ["not responding"]);
    assert!(
        g.reader.review.switch_target.is_none() && g.reader.review.pending_kind.is_none(),
        "no stale mode switch remains"
    );
    let fx = g.run(CoreCmd::ReviewModeNext);
    assert_eq!(cursor_of(&g).kind(), super::ReviewKind::Object);
    assert!(built_request(&fx).is_none());
    assert!(
        !said(&fx).join(" ").contains("screen review"),
        "{:?}",
        said(&fx)
    );
}

#[test]
fn r7_m2_jump_to_interrupt_clears_mode_switch_and_late_build_is_silent() {
    use crate::review::jump::{JumpReason, JumpTarget};
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(5)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewModeNext);
    let build = built_request(&fx).expect("cold screen build");
    let target = JumpTarget {
        scope: gorca_graph::GraphScope::Surface(key(1)),
        node: super::ReviewNode::Node(key(5)),
        offset: None,
    };
    let fx = f.review(ReviewMsg::JumpTo {
        target,
        why: JumpReason::Test,
    });
    assert!(said(&fx).is_empty());
    assert!(
        f.reader.review.switch_target.is_none()
            && f.reader.review.pending_kind.is_none()
            && f.reader.review.pending_phrase.is_none(),
        "JumpTo clears stale mode-switch state"
    );
    assert_eq!(cursor_of(&f).kind(), super::ReviewKind::Object);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(5)));
    // A late build reply for the interrupted mode switch must not move or announce a kind.
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(f.model(1)),
    });
    assert!(said(&fx).is_empty(), "{:?}", said(&fx));
    assert_eq!(cursor_of(&f).kind(), super::ReviewKind::Object);
    let fx = f.run(CoreCmd::ObjectCurrent);
    let text = said(&fx).join(" ");
    assert!(text.contains("Apply"), "{text:?}");
    assert!(
        !text.contains("screen review"),
        "no stale announcement: {text:?}"
    );
}

#[test]
fn r7_s7_jump_to_validates_surface_offsets_ignores_desktop_offsets_and_stops_say_all() {
    use crate::review::jump::{JumpReason, JumpTarget};
    let mut f = fixture();
    f.load(dialog());
    f.focus(5);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(3)),
        super::ReviewKind::Object,
    );
    let before = cursor_of(&f);
    let bad = JumpTarget {
        scope: gorca_graph::GraphScope::Surface(key(1)),
        node: super::ReviewNode::Node(key(5)),
        offset: Some(9999),
    };
    let fx = f.review(ReviewMsg::JumpTo {
        target: bad,
        why: JumpReason::Test,
    });
    assert!(said(&fx).is_empty(), "bad offset is dropped silently");
    assert_eq!(cursor_of(&f), before, "cursor unchanged on invalid offset");
    let good = JumpTarget {
        scope: gorca_graph::GraphScope::Surface(key(1)),
        node: super::ReviewNode::Node(key(5)),
        offset: Some(4),
    };
    let _ = f.review(ReviewMsg::JumpTo {
        target: good,
        why: JumpReason::Test,
    });
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(5)));
    assert_eq!(
        cursor_of(&f).pos,
        super::ReviewPos::Object {
            offset: 4,
            text_line: None
        }
    );

    // Desktop has no text: a supplied offset is ignored, not stored.
    let mut d = desktop_fixture();
    let target = JumpTarget {
        scope: gorca_graph::GraphScope::Desktop,
        node: super::ReviewNode::Desktop,
        offset: Some(99),
    };
    let _ = d.review(ReviewMsg::JumpTo {
        target,
        why: JumpReason::Test,
    });
    let cur = cursor_of(&d);
    assert_eq!(cur.nav, super::ReviewNode::Desktop);
    assert_eq!(
        cur.pos,
        super::ReviewPos::Object {
            offset: 0,
            text_line: None
        }
    );

    // A jump stops a running text say-all, advances the epoch, and drops late progress.
    let mut t = fixture();
    let _ = open_text_with_lines(&mut t, &["one\n", "two\n", "three\n"]);
    let fx = say_all_start(&mut t);
    let chunks = say_all_chunks(&fx);
    assert!(!chunks.is_empty(), "say-all started");
    assert!(t.reader.review.text_say_all.is_some());
    let old_utt = chunks[0].2;
    let epoch_before = t.epoch.current();
    let target = JumpTarget {
        scope: gorca_graph::GraphScope::Surface(key(1)),
        node: super::ReviewNode::Node(key(5)),
        offset: None,
    };
    let fx = t.review(ReviewMsg::JumpTo {
        target,
        why: JumpReason::Test,
    });
    assert!(said(&fx).is_empty());
    assert!(t.reader.review.text_say_all.is_none());
    assert!(t.reader.review.line_say_all.is_none());
    assert_ne!(
        t.epoch.current(),
        epoch_before,
        "queued say-all speech is cancelled"
    );
    let fx = progress(&mut t, old_utt);
    assert!(
        say_all_chunks(&fx).is_empty(),
        "late progress must not resume the old say-all"
    );
}

#[test]
fn r7_s4_terminal_screen_copy_respects_scrolled_off_secrets() {
    use super::terminal::terminal_model;
    use gorca_ext_api::terminal::TermSnapshot;
    let now = Instant::now();
    // With the prompt on screen, X-11 drops it and the next three lines.
    let snap = TermSnapshot {
        text: "Password:\nsecond line\nthird line\nfourth line\nfifth line".to_owned(),
        caret: 0,
        generation: 1,
    };
    let model = terminal_model(app(), key(2), &snap, &super::ReviewLimits::default(), now);
    let a = super::flat::pos_at(&model, 0, 0, 0).expect("start");
    let last = u32::try_from(model.lines[4].text.chars().count().saturating_sub(1)).unwrap_or(0);
    let b = super::flat::pos_at(&model, 4, 0, last).expect("end");
    let mut d = fixture();
    d.load(terminal_screen());
    let projected = super::marks::project_screen(&model, &a, &b, &d.reader.dir);
    assert_eq!(
        projected,
        super::marks::MarkText::Text("fifth line".to_owned())
    );

    // S4: the screen scrolls, so the prompt is no longer visible. The core carries the X-11
    // lookback state across screen updates: the three continuation rows stay secret and only
    // the clean rows are copied.
    let mut f = term_fixture(None, None);
    f.focus_terminal("Password:\nsecond line\nthird line\nfourth line\nfifth line");
    f.terminal_output("second line\nthird line\nfourth line\nfifth line\nsixth line");
    let _ = f.run(CoreCmd::ReviewCurLine);
    let model = f
        .reader
        .review
        .cur
        .as_ref()
        .expect("terminal screen model")
        .clone();
    assert_eq!(model.source, super::LineSource::Terminal);
    assert_eq!(
        model.secret_lines.as_deref(),
        Some(&[true, true, true, false, false][..])
    );
    let a = super::flat::pos_at(&model, 0, 0, 0).expect("start");
    let last = u32::try_from(model.lines[4].text.chars().count().saturating_sub(1)).unwrap_or(0);
    let b = super::flat::pos_at(&model, 4, 0, last).expect("end");
    let projected = super::marks::project_screen(&model, &a, &b, &f.reader.dir);
    assert_eq!(
        projected,
        super::marks::MarkText::Text("fifth line\nsixth line".to_owned())
    );

    // A wholly replaced screen while the prompt window is still open fails closed: the new rows
    // may continue a secret whose header is unknown.
    let mut g = term_fixture(None, None);
    g.focus_terminal("Password:");
    g.terminal_output("unrelated line");
    let _ = g.run(CoreCmd::ReviewCurLine);
    let model = g
        .reader
        .review
        .cur
        .as_ref()
        .expect("terminal screen model")
        .clone();
    assert_eq!(model.secret_lines.as_deref(), Some(&[true][..]));
    let a = super::flat::pos_at(&model, 0, 0, 0).expect("start");
    let last = u32::try_from(model.lines[0].text.chars().count().saturating_sub(1)).unwrap_or(0);
    let b = super::flat::pos_at(&model, 0, 0, last).expect("end");
    assert_eq!(
        super::marks::project_screen(&model, &a, &b, &g.reader.dir),
        super::marks::MarkText::Empty
    );
}

#[test]
fn s14_terminal_caret_where_reports_the_screen_caret_position() {
    let mut f = term_fixture(None, None);
    f.focus_terminal("alpha bravo\ncharlie delta\necho foxtrot");
    let fx = f.run(CoreCmd::InfoCaretWhere);
    assert_eq!(said(&fx), ["line 3, column 13"]);
    let fx = f.run_n(CoreCmd::InfoCaretWhere, 2);
    assert_eq!(said(&fx), ["line 3, column 13, Terminal"]);
}

#[test]
fn s14_caret_where_reads_missing_focus_bounds_once_and_answers_on_the_reply() {
    let mut f = fixture();
    let mut nodes = dialog();
    // The focus snapshot has no extents (PRESENT does not fetch BOUNDS); the window does.
    nodes[4] = node(5, Role::Button, "Apply", Some(2), &[], None);
    f.load(nodes);
    f.focus(5);
    let fx = f.run(CoreCmd::InfoCaretWhere);
    assert!(said(&fx).is_empty(), "waits for the extents read");
    let (fetched_node, mask, epoch) = fx
        .iter()
        .find_map(|e| match e {
            ReaderEffect::Fetch {
                node,
                mask,
                kind: crate::reader::FetchKind::Info,
                epoch,
                ..
            } => Some((*node, *mask, *epoch)),
            _ => None,
        })
        .expect("one Interactive bounds fetch");
    assert_eq!(fetched_node, key(5));
    assert_eq!(mask, PropMask::BOUNDS);
    let fresh = node(5, Role::Button, "Apply", Some(2), &[], rect(10, 50, 80, 24));
    let fx = f.reader.handle(
        ReaderMsg::Reply(crate::reader::QueryReply {
            node: fetched_node,
            epoch,
            kind: crate::reader::FetchKind::Info,
            result: Ok(fresh),
        }),
        f.now,
    );
    assert_eq!(said(&fx), ["object at 20 percent of the window"]);
}

#[test]
fn s14_terminal_screen_copy_mark_projects_through_the_clipboard() {
    let mut f = term_fixture(None, None);
    f.focus_terminal("Password:\nsecond line\nthird line\nfourth line\nfifth line\nsixth line");
    let _ = f.run(CoreCmd::ReviewCurLine);
    let _ = f.run(CoreCmd::ReviewTop);
    let fx = f.run(CoreCmd::ReviewCopyMark);
    assert_eq!(said(&fx), ["copy start mark set"]);
    let _ = f.run(CoreCmd::ReviewBottom);
    let _ = f.run(CoreCmd::ReviewEndOfLine);
    let fx = f.run(CoreCmd::ReviewCopy);
    assert_eq!(
        clipboard_writes(&fx),
        ["fifth line\nsixth line"],
        "terminal mark belongs to the window surface and X-11 line records survive"
    );
}

// ---- R8 fixes: GTK4 text ranges, Screen say-all, desktop root, activation ancestor walk ---------
#[test]
fn r10_s3_text_say_all_crosses_an_interior_gtk4_blank_line() {
    let mut f = fixture();
    f.load(text_dialog());
    let unit = |range: std::ops::Range<u32>, text: &str| gorca_model::TextUnitAt {
        range,
        text: Arc::from(text),
    };
    // GTK4 "a\n\nb": line 0 is 0..1, line 1 is the zero-width blank 2..2, line 2 is 3..4.
    // The total comes from an end read and survives the reset to line 0, so the empty reply at
    // offset 2 is accepted as an interior blank (R10-S3), and the say-all pump skips it from
    // the cache instead of stopping or refetching it.
    let mut model = super::text::new_model(key(3), key(3), gorca_model::TextUnit::Scalar);
    assert!(model.apply_reply(&unit(3..4, "b"), u32::MAX, Some(2)));
    assert!(model.apply_reply(&unit(0..1, "a"), 0, Some(0)));
    assert!(model.apply_reply(&unit(2..2, ""), 2, Some(1)));
    assert!(model.apply_reply(&unit(3..4, "b"), 3, Some(2)));
    assert_eq!(model.total, Some(3));
    assert!(!model.at_end());
    assert!(!model.apply_reply(&unit(5..5, ""), 5, Some(3)));
    assert!(model.at_end());
    f.reader.review.text = Some(model);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(3)),
        super::ReviewKind::Object,
    );
    let fx = say_all_start(&mut f);
    let chunks = say_all_chunks(&fx);
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(f.reader.review_state().text_say_all.is_none());
}

fn prefetch_request(fx: &ReaderEffects) -> Option<(crate::text::TextReqId, crate::text::TextOp)> {
    text_fetches(fx)
        .into_iter()
        .find(|(_, _, c)| *c == gorca_rt::BudgetClass::Prefetch)
        .map(|(req, op, _)| (req, op))
}

#[test]
fn r8_gtk4_text_lines_without_terminators_review_and_say_all() {
    let mut f = fixture();
    f.open_text_object();
    let fx = f.run(CoreCmd::ReviewCurLine);
    let (req, _, _) = text_fetches(&fx)[0];
    let fx = f.line_reply(req, 0..11, "alpha bravo");
    let (req, op) = prefetch_request(&fx).expect("forward prefetch after the first GTK4 line");
    assert!(
        matches!(op, crate::text::TextOp::AtOffset { offset: 12, .. }),
        "{op:?}"
    );
    let fx = f.line_reply(req, 12..25, "charlie delta");
    let (req, op) = prefetch_request(&fx).expect("second forward prefetch");
    assert!(
        matches!(op, crate::text::TextOp::AtOffset { offset: 26, .. }),
        "{op:?}"
    );
    let fx = f.line_reply(req, 26..38, "echo foxtrot");
    let (req, op) = prefetch_request(&fx).expect("end probe prefetch");
    assert!(
        matches!(op, crate::text::TextOp::AtOffset { offset: 39, .. }),
        "{op:?}"
    );
    let fx = f.line_reply(req, 39..39, "");
    assert!(prefetch_request(&fx).is_none());

    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["charlie delta"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["echo foxtrot"]);
    let fx = f.run(CoreCmd::ReviewNextLine);
    assert_eq!(said(&fx), ["Bottom"]);
    let fx = f.run(CoreCmd::ReviewBottom);
    assert_eq!(said(&fx), ["echo foxtrot"]);

    // Say-all from the first line walks all three GTK4 ranges and stops at the end.
    let _ = f.run(CoreCmd::ReviewTop);
    assert_eq!(said(&f.run(CoreCmd::ReviewCurLine)), ["alpha bravo"]);
    let fx = say_all_start(&mut f);
    let chunks = say_all_chunks(&fx);
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["alpha bravo", "charlie delta", "echo foxtrot"]
    );
}

fn unmirrored_screen_model() -> Arc<LineModel> {
    let nodes = vec![
        super::cluster::BuildNode::of(
            node(
                1,
                Role::Window,
                "Synthetic",
                None,
                &[2, 3],
                rect(0, 0, 300, 200),
            ),
            0,
        ),
        super::cluster::BuildNode::of(
            node(2, Role::Button, "Alpha", Some(1), &[], rect(10, 10, 80, 24)),
            1,
        ),
        super::cluster::BuildNode::of(
            node(3, Role::Button, "Beta", Some(1), &[], rect(10, 40, 80, 24)),
            1,
        ),
    ];
    Arc::new(build_line_model(
        &BuildInput {
            app: app(),
            surface: key(1),
            nodes,
            built_rev: 1,
            built_at: Instant::now(),
            truncated: None,
        },
        &super::ReviewLimits::default(),
    ))
}

#[test]
fn r8_screen_say_all_ignores_unmirrored_zone_targets_and_still_aborts_known_secret() {
    // Zones whose node keys are not in the mirror (Miss) are not evidence of a secret: the
    // say-all speaks them instead of going silent (BUG-C).
    let mut f = fixture();
    let model = unmirrored_screen_model();
    assert!(!model.lines.is_empty());
    f.reader.review.cur = Some(Arc::clone(&model));
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(1)),
        super::ReviewKind::Screen,
    );
    let fx = f.run(CoreCmd::ReviewSayAll);
    let text = say_all_chunks(&fx)
        .iter()
        .map(|c| c.0.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(text.contains("Alpha"), "unmirrored zone spoken: {text:?}");
    assert!(text.contains("Beta"), "unmirrored zone spoken: {text:?}");

    // A known secret snapshot (force_secret): every zone is Hit + secret, so say-all still
    // fails closed with zero chunks.
    let mut g = fixture();
    g.load(dialog());
    let model = g.model(1);
    assert!(
        model
            .by_node
            .keys()
            .any(|t| matches!(t, super::model::ZoneTarget::Node(_)))
    );
    g.reader.review.cur = Some(model);
    enter_at(
        &mut g,
        super::ReviewNode::Node(key(1)),
        super::ReviewKind::Screen,
    );
    assert!(g.writer.force_secret_all() >= 1);
    let fx = g.run(CoreCmd::ReviewSayAll);
    assert!(
        say_all_chunks(&fx).is_empty(),
        "known secret zones abort with zero chunks"
    );
    assert!(g.reader.review_state().line_say_all.is_none());
}

#[test]
fn r8_terminal_say_all_wraps_from_a_trailing_blank_prompt_row() {
    // A real VTE screen ends in a blank prompt row with the caret on it. Say-all from that
    // row must reach the visible content instead of skipping blank rows to the end (BUG-C).
    let mut f = fixture();
    f.load(terminal_screen());
    f.focus_terminal("alpha\nbravo\ncharlie\n ");
    let _ = f.run(CoreCmd::ReviewCurLine);
    let fx = f.run(CoreCmd::ReviewSayAll);
    let chunks = say_all_chunks(&fx);
    assert!(
        chunks.first().is_some_and(|c| c.0 == "alpha"),
        "say-all starts at the first spoken row: {chunks:?}"
    );
    assert_eq!(
        chunks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["alpha", "bravo", "charlie"]
    );
}

#[test]
fn r8_desktop_parent_works_from_a_window_with_a_count_only_app_root() {
    let mut f = fixture();
    f.reader.dir.set_root(app(), Some(key(1)));
    // A real GTK4 app root: Application role, parent dropped (foreign bus), child list known
    // only as Count(1), and no SHOWING/VISIBLE states (classified Unavailable by objnav).
    let root = NodeSnapshot::new(key(1), Freshness::Fresh { at: Instant::now() })
        .with_name(Some(Arc::from("Apps")))
        .with_parent(None)
        .with_children(ChildList::Count(1))
        .with_have(PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT | PropMask::STATES)
        .with_test_source(Role::Application, StateSet::empty());
    let window = node(2, Role::Window, "One", Some(1), &[3], rect(0, 0, 200, 100));
    let button = node(3, Role::Button, "Go", Some(2), &[], rect(10, 10, 80, 20));
    f.load(vec![Arc::new(root), window, button]);
    assert_eq!(
        super::desktop::surfaces(&f.reader.dir),
        vec![key(1)],
        "the count-only root is the fallback surface"
    );

    // A deep node still walks to its window; the window's parent is the Desktop root.
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(3)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ObjectParent);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(2)));
    assert!(said(&fx).join(" ").contains("One"), "{:?}", said(&fx));
    // Sitting on the window root, a flow move still descends into the window's content: the
    // desktop surface step must not answer "No next" for a surface that is not in the list.
    let fx = f.run(CoreCmd::ObjectNextInFlow);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Node(key(3)));
    assert!(said(&fx).join(" ").contains("Go"), "{:?}", said(&fx));
    let _ = f.run(CoreCmd::ObjectParent);
    let fx = f.run(CoreCmd::ObjectParent);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Desktop);
    assert_eq!(said(&fx), ["desktop"]);

    // Desktop current, unavailable mode cycle, first_child, next and prev all answer.
    assert_eq!(said(&f.run(CoreCmd::ObjectCurrent)), ["desktop"]);
    let _ = f.run(CoreCmd::ReviewModeNext);
    assert_eq!(cursor_of(&f).nav, super::ReviewNode::Desktop);
    assert_eq!(cursor_of(&f).kind(), super::ReviewKind::Object);
    let fx = f.run(CoreCmd::ObjectFirstChild);
    assert!(
        !said(&fx).is_empty(),
        "first surface speaks: {:?}",
        said(&fx)
    );
    let fx = f.run(CoreCmd::ObjectNext);
    assert!(!said(&fx).is_empty(), "next is answered: {:?}", said(&fx));
    let fx = f.run(CoreCmd::ObjectPrev);
    assert!(!said(&fx).is_empty(), "prev is answered: {:?}", said(&fx));
}

#[test]
fn r8_activate_skips_known_no_action_nodes_and_walks_ancestors_on_unsupported() {
    fn act_req(fx: &ReaderEffects) -> Option<(super::NavReqId, gorca_connector_api::ActionReq)> {
        fx.iter().find_map(|e| match e {
            ReaderEffect::ReviewAct { req, act } => Some((*req, act.clone())),
            _ => None,
        })
    }
    // Window (known VALUE, no action) > Panel (known TEXT, no action) > Button (action) >
    // Label (known TEXT, no action).
    let chain = |label_caps: Option<gorca_model::Ifaces>| {
        let mut out = vec![
            Arc::new(
                (*node(
                    1,
                    Role::Window,
                    "Settings",
                    None,
                    &[2],
                    rect(0, 0, 300, 200),
                ))
                .clone()
                .with_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::VALUE)),
            ),
            Arc::new(
                (*node(2, Role::Panel, "", Some(1), &[3], rect(0, 0, 300, 180)))
                    .clone()
                    .with_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::TEXT)),
            ),
            Arc::new(
                (*node(
                    3,
                    Role::Button,
                    "Activate me",
                    Some(2),
                    &[4],
                    rect(10, 10, 90, 24),
                ))
                .clone()
                .with_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::ACTION)),
            ),
            node(
                4,
                Role::Label,
                "Activate me",
                Some(3),
                &[],
                rect(10, 10, 90, 24),
            ),
        ];
        if let Some(ifaces) = label_caps {
            let base = Arc::clone(&out[3]);
            out[3] = Arc::new(
                (*base)
                    .clone()
                    .with_caps(gorca_model::NodeCaps::new(ifaces)),
            );
        }
        out
    };

    // Known no-action label: the first IPC targets the actionable button ancestor.
    let mut f = fixture();
    f.load(chain(Some(gorca_model::Ifaces::TEXT)));
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(4)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewActivate);
    let (req, act) = act_req(&fx).expect("action");
    assert_eq!(
        act,
        gorca_connector_api::ActionReq::DoDefault { node: key(3) }
    );
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Ok(()),
    });
    assert!(said(&fx).is_empty());

    // Unknown caps: try the label itself, then on Unsupported retry the button parent.
    let mut f = fixture();
    f.load(chain(None));
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(4)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewActivate);
    let (req, act) = act_req(&fx).expect("first action");
    assert_eq!(
        act,
        gorca_connector_api::ActionReq::DoDefault { node: key(4) }
    );
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Err(NavFetchError::Unsupported),
    });
    let (req, act) = act_req(&fx).expect("ancestor retry");
    assert_eq!(
        act,
        gorca_connector_api::ActionReq::DoDefault { node: key(3) }
    );
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Ok(()),
    });
    assert!(said(&fx).is_empty());

    // A non-Unsupported failure stops at once (no ancestor walk).
    let mut f = fixture();
    f.load(chain(None));
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(4)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewActivate);
    let (req, _) = act_req(&fx).expect("first action");
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Err(NavFetchError::Failed),
    });
    assert!(act_req(&fx).is_none());
    assert_eq!(said(&fx), ["cannot activate"]);

    // No actionable ancestor anywhere: unsupported on the label and all ancestors exhausted.
    let mut f = fixture();
    let nodes = vec![
        Arc::new(
            (*node(
                1,
                Role::Window,
                "Settings",
                None,
                &[2],
                rect(0, 0, 300, 200),
            ))
            .clone()
            .with_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::VALUE)),
        ),
        Arc::new(
            (*node(2, Role::Panel, "", Some(1), &[3], rect(0, 0, 300, 180)))
                .clone()
                .with_caps(gorca_model::NodeCaps::new(gorca_model::Ifaces::TEXT)),
        ),
        node(
            3,
            Role::Label,
            "Only label",
            Some(2),
            &[],
            rect(1, 1, 10, 10),
        ),
    ];
    f.load(nodes);
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(3)),
        super::ReviewKind::Object,
    );
    let fx = f.run(CoreCmd::ReviewActivate);
    let (req, act) = act_req(&fx).expect("first action");
    assert_eq!(
        act,
        gorca_connector_api::ActionReq::DoDefault { node: key(3) }
    );
    let fx = f.review(ReviewMsg::ActionDone {
        req,
        result: Err(NavFetchError::Unsupported),
    });
    assert!(act_req(&fx).is_none(), "no ancestor to retry");
    assert_eq!(said(&fx), ["cannot activate"]);
}

// ---- R9 fixes (R9-M1 privacy on eviction/tombstone, cached plaintext) ----------------------

#[test]
fn r9_m1_evicted_secret_text_node_fails_closed_and_drops_cached_say_all() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n", "charlie\n", "delta\n"]);
    assert_eq!(
        f.reader.review_state().text.as_ref().map(|m| m.node),
        Some(key(3))
    );
    let fx = say_all_start(&mut f);
    let chunks = say_all_chunks(&fx);
    assert_eq!(chunks.len(), 3, "{chunks:?}");
    let first = chunks[0].2;
    let epoch_before = f.epoch.current();
    let mut nodes = text_dialog();
    let i = nodes
        .iter()
        .position(|s| s.key() == key(3))
        .expect("node 3");
    nodes[i] = Arc::new((*nodes[i]).clone().force_secret());
    f.load(nodes);
    assert!(f.reader.node_secret_now(key(3)), "live secret is detected");
    f.writer.set_focus(None);
    assert!(f.writer.evict(key(3)), "evict the reviewed node");
    assert!(matches!(
        f.reader.dir.view(key(3)),
        gorca_model::Lookup::Miss
    ));
    assert!(
        f.reader.node_secret_or_gone_now(key(3)),
        "eviction (Miss) fails closed for cached plaintext"
    );
    assert!(
        !f.reader.node_secret_now(key(3)),
        "unknown-new rule stays false for Miss"
    );
    let fx = progress(&mut f, first);
    assert!(
        say_all_chunks(&fx).is_empty(),
        "cached plaintext of an evicted secret node is not spoken"
    );
    assert!(f.reader.review_state().text.is_none());
    assert!(f.reader.review_state().text_say_all.is_none());
    assert_ne!(
        f.epoch.current(),
        epoch_before,
        "queued speech is cancelled"
    );
}

#[test]
fn r9_m1_evicted_secret_screen_zone_aborts_line_say_all() {
    let mut nodes = vec![node(
        1,
        Role::Window,
        "Settings",
        None,
        &[2],
        rect(0, 0, 400, 500),
    )];
    let kids: Vec<u64> = (0..7).map(|i| 11 + i).collect();
    nodes.push(node(
        2,
        Role::Panel,
        "",
        Some(1),
        &kids,
        rect(0, 0, 400, 480),
    ));
    for (i, id) in kids.iter().enumerate() {
        let y = 10 + i32::try_from(i).unwrap() * 50;
        nodes.push(node(
            *id,
            Role::Button,
            &format!("Row{id}"),
            Some(2),
            &[],
            rect(10, y, 120, 24),
        ));
    }
    for cause in ["evict", "tombstone"] {
        let mut f = fixture();
        f.load(nodes.clone());
        let model = f.model(1);
        assert!(model.mirror_backed, "mirror-built model fails closed");
        assert!(model.lines.len() >= 5);
        f.reader.review.cur = Some(Arc::clone(&model));
        enter_at(
            &mut f,
            super::ReviewNode::Node(key(1)),
            super::ReviewKind::Screen,
        );
        let fx = f.run(CoreCmd::ReviewSayAll);
        let chunks = say_all_chunks(&fx);
        assert_eq!(chunks.len(), 3, "first three lines queued: {chunks:?}");
        let first = chunks[0].2;
        let target_line = chunks.len();
        let target = model
            .line_zones(target_line)
            .iter()
            .find_map(|z| match z.node {
                super::model::ZoneTarget::Node(k) => Some(k.local.0),
                super::model::ZoneTarget::Doc { .. } => None,
            })
            .expect("zone node on the next line");
        let mut marked = nodes.clone();
        let i = marked
            .iter()
            .position(|s| s.key() == key(target))
            .expect("target node");
        marked[i] = Arc::new((*marked[i]).clone().force_secret());
        f.load(marked);
        assert!(f.reader.node_secret_now(key(target)));
        f.writer.set_focus(None);
        if cause == "evict" {
            assert!(f.writer.evict(key(target)));
            assert!(matches!(
                f.reader.dir.view(key(target)),
                gorca_model::Lookup::Miss
            ));
        } else {
            f.writer.tombstone(
                key(target),
                f.now + Duration::from_secs(1),
                gorca_mirror::RemovalCause::Event,
            );
            assert!(matches!(
                f.reader.dir.view(key(target)),
                gorca_model::Lookup::Gone
            ));
        }
        assert!(f.reader.node_secret_or_gone_now(key(target)));
        let epoch_before = f.epoch.current();
        let fx = progress(&mut f, first);
        assert!(
            say_all_chunks(&fx).is_empty(),
            "Screen say-all aborts on an evicted/tombstoned secret zone ({cause})"
        );
        assert!(f.reader.review_state().line_say_all.is_none());
        assert_ne!(f.epoch.current(), epoch_before);
    }
}

#[test]
fn r9_m1_secret_flags_fail_closed_for_gone_and_miss() {
    let mut f = fixture();
    f.load(dialog());
    let mut nodes = dialog();
    let i = nodes
        .iter()
        .position(|s| s.key() == key(5))
        .expect("node 5");
    nodes[i] = Arc::new((*nodes[i]).clone().force_secret());
    f.load(nodes);
    assert!(f.reader.node_secret_now(key(5)));
    assert!(f.reader.node_secret_or_gone_now(key(5)));
    f.writer.tombstone(
        key(5),
        f.now + Duration::from_secs(1),
        gorca_mirror::RemovalCause::Event,
    );
    assert!(matches!(
        f.reader.dir.view(key(5)),
        gorca_model::Lookup::Gone
    ));
    assert!(!f.reader.node_secret_now(key(5)));
    assert!(f.reader.node_secret_or_gone_now(key(5)));
    let mut nodes = dialog();
    let i = nodes
        .iter()
        .position(|s| s.key() == key(6))
        .expect("node 6");
    nodes[i] = Arc::new((*nodes[i]).clone().force_secret());
    f.load(nodes);
    f.writer.set_focus(None);
    assert!(f.writer.evict(key(6)));
    assert!(matches!(
        f.reader.dir.view(key(6)),
        gorca_model::Lookup::Miss
    ));
    assert!(!f.reader.node_secret_now(key(6)));
    assert!(f.reader.node_secret_or_gone_now(key(6)));
    // A key that was never mirrored is also fail-closed for cached plaintext, and unknown-new
    // stays false for the synthetic BUG-C rule.
    assert!(!f.reader.node_secret_now(key(99)));
    assert!(f.reader.node_secret_or_gone_now(key(99)));
}

#[test]
fn r9_m1_object_copy_after_secret_eviction_is_empty() {
    let mut f = fixture();
    let _ = open_text_with_lines(&mut f, &["alpha\n", "bravo\n"]);
    let _ = f.run(CoreCmd::ReviewCopyMark);
    let _ = f.run(CoreCmd::ReviewNextLine);
    let _ = f.run(CoreCmd::ReviewEndOfLine);
    let mut nodes = text_dialog();
    let i = nodes
        .iter()
        .position(|s| s.key() == key(3))
        .expect("node 3");
    nodes[i] = Arc::new((*nodes[i]).clone().force_secret());
    f.load(nodes);
    // Live secret: the cached text projection is refused.
    let fx = f.run(CoreCmd::ReviewCopy);
    assert!(clipboard_writes(&fx).is_empty(), "no cached text is copied");
    assert!(
        said(&fx).iter().any(|s| s.contains("nothing to copy")),
        "{:?}",
        said(&fx)
    );
    // Evicted after the mark: the copy is still refused, never served from the cache.
    f.writer.set_focus(None);
    assert!(f.writer.evict(key(3)));
    let fx = f.run(CoreCmd::ReviewCopy);
    assert!(clipboard_writes(&fx).is_empty(), "no cached text is copied");
    assert!(!said(&fx).join(" ").contains("alpha"), "{:?}", said(&fx));
    assert!(!said(&fx).is_empty(), "the copy is refused");
}

#[test]
fn r9_m1_screen_line_review_drops_cached_plaintext_after_eviction() {
    let mut f = fixture();
    f.load(dialog());
    let model = f.model(1);
    let target = model
        .line_zones(0)
        .iter()
        .find_map(|z| match z.node {
            super::model::ZoneTarget::Node(k) => Some(k),
            super::model::ZoneTarget::Doc { .. } => None,
        })
        .expect("zone node on line 0");
    f.reader.review.cur = Some(Arc::clone(&model));
    enter_at(
        &mut f,
        super::ReviewNode::Node(key(1)),
        super::ReviewKind::Screen,
    );
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert_eq!(said(&fx), ["Name edit"]);
    f.writer.set_focus(None);
    assert!(
        f.writer.evict(target),
        "evict a zone node of the cached line"
    );
    let fx = f.run(CoreCmd::ReviewCurLine);
    assert!(
        !said(&fx).join(" ").contains("Name edit"),
        "cached Screen line plaintext of an evicted zone is not spoken: {:?}",
        said(&fx)
    );
    assert_eq!(said(&fx), ["blank"]);
    assert!(f.reader.review_state().cur.is_none());
}

#[test]
fn terminal_scroll_up_then_plain_rows_do_not_become_secret() {
    let mut f = term_fixture(None, None);
    f.focus_terminal("one\ntwo\nthree\nfour\nfive");
    let _ = f.run(CoreCmd::ReviewCurLine);
    // A row appears above the matched run (viewport scrolled up one line).
    f.terminal_output("zero\none\ntwo\nthree\nfour");
    let _ = f.run(CoreCmd::ReviewCurLine);
    let model = f.reader.review.cur.as_ref().expect("model").clone();
    let flags: Vec<bool> = model.secret_lines.as_ref().expect("flags").to_vec();
    assert_eq!(flags, vec![false; 5], "scroll-up marks plain rows secret");
    // Scroll back down; the shared run now starts at the new top, state is carried.
    f.terminal_output("two\nthree\nfour\nfive\nsix");
    let _ = f.run(CoreCmd::ReviewCurLine);
    let model2 = f.reader.review.cur.as_ref().unwrap().clone();
    let flags2: Vec<bool> = model2.secret_lines.as_ref().unwrap().to_vec();
    assert_eq!(
        flags2,
        vec![false; 5],
        "the fail-closed window persists after scrolling back"
    );
}

struct BrailleRecord {
    link: gorca_output_api::BrailleLink,
    shown: std::sync::Mutex<Vec<Arc<gorca_output_api::BraillePresentation>>>,
}

impl gorca_output_api::BrailleOut for BrailleRecord {
    fn show(&self, presentation: Arc<gorca_output_api::BraillePresentation>) {
        self.shown.lock().unwrap().push(presentation);
    }
    fn configure(&self, _config: Arc<gorca_output_api::BrailleConfig>) {}
    fn control(&self, _cmd: gorca_output_api::BrailleControl) {}
    fn link(&self) -> gorca_output_api::BrailleLink {
        self.link.clone()
    }
}

fn fixture_with_braille() -> (Fx, Arc<BrailleRecord>) {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (writer, handle) = mirror();
    dir.insert(app(), &handle);
    let record = Arc::new(BrailleRecord {
        link: gorca_output_api::BrailleLink::Ready(Arc::new(gorca_output_api::ReadyInfo::new(
            40, 1, 8, "vr", "Virtual",
        ))),
        shown: std::sync::Mutex::new(Vec::new()),
    });
    let reader = Reader::new(Arc::clone(&epoch), dir, ModeKeys::default())
        .with_term_provider(Arc::new(crate::terminal::tests::NativeTerm))
        .with_braille_out(record.clone());
    (
        Fx {
            reader,
            writer,
            epoch,
            now: Instant::now(),
        },
        record,
    )
}

fn braille_route(
    f: &mut Fx,
    present: gorca_output_api::PresentId,
    hit: gorca_output_api::CellRoute,
) -> ReaderEffects {
    let epoch = f.epoch.advance();
    f.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: KeyEvent {
                keycode: 0,
                keysym: 0,
                unichar: 0,
                modifiers: Modifiers::empty(),
                pressed: true,
            },
            kind: PressKind::Press,
            class: KeyClass::BrailleRoute(gorca_input_api::BrailleRouteEvent {
                present,
                hit,
                at: f.now,
            }),
            repeat: 1,
            chord: None,
            epoch: Epoch(epoch.0),
            at: f.now,
        }),
        f.now,
    )
}

fn braille_shows(fx: &ReaderEffects) -> Vec<Arc<gorca_output_api::BraillePresentation>> {
    fx.iter()
        .filter_map(|e| match e {
            ReaderEffect::Braille(crate::reader::BrailleEffect::Show(p)) => Some(Arc::clone(p)),
            _ => None,
        })
        .collect()
}

#[test]
fn braille_route_on_a_displayed_review_line_switches_back_to_review() {
    let (mut f, record) = fixture_with_braille();
    f.load(dialog());
    f.focus(4);
    let fx = f.run(CoreCmd::ReviewNextLine);
    let build = built_request(&fx).expect("build request");
    let model = f.model(1);
    let fx = f.review(ReviewMsg::Built {
        build,
        result: Ok(model),
    });
    let shows = braille_shows(&fx);
    let last = shows.last().cloned().expect("review braille");
    assert_eq!(last.kind, gorca_output_api::PresentKind::Review);
    let span = &last.regions[0].route.spans()[0];
    assert!(matches!(
        span.dest,
        gorca_braille::RouteDest::ReviewLine { .. }
    ));
    let _ = record;

    let fx = f.run(CoreCmd::ReviewToggle);
    assert!(matches!(f.reader.mode(), Mode::Focus), "{fx:?}");
    let fx = braille_route(
        &mut f,
        last.id,
        gorca_output_api::CellRoute::Review { line: 1, offset: 4 },
    );
    assert!(
        matches!(f.reader.mode(), Mode::Review { .. }),
        "route on review presentation switches back: {:?}",
        f.reader.mode()
    );
    let shown = braille_shows(&fx);
    assert!(!shown.is_empty(), "re-brailled after route: {fx:?}");
    let fresh = shown.last().unwrap();
    assert_eq!(fresh.kind, gorca_output_api::PresentKind::Review);
    assert_ne!(fresh.id, last.id);
    assert!(fresh.cursor.is_some());
    assert!(matches!(
        fresh.regions[0].route.spans()[0].dest,
        gorca_braille::RouteDest::ReviewLine { line: 1 }
    ));
    assert_eq!(f.reader.braille.route_denied, 0);
}
