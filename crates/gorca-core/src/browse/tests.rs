#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_doc::web::{DocWriter, channel};
use gorca_doc_source_api::web_attrs;
use gorca_input_api::{
    Chord, EntryKey, KeyClass, KeyEvent, KeyIntent, Modifiers, PressKind, ReservedKey,
};
use gorca_mirror::{ApplyOrigin, MirrorWriter, mirror};
use gorca_model::{
    AppId, ConnectorId, DocDelta, DocId, DocNodeId, Epoch, Freshness, LocalId, NodeKey,
    NodeSnapshot, Role, SnapshotBatch, SrcNode, SrcNodeId, StateSet, WebEngine,
};
use gorca_rt::{EpochCell, mpsc};

use super::*;
use crate::WebEffect;
use crate::commands::CoreCmd;
use crate::directory::MirrorDirectory;
use crate::doc_actor::translate::Translator;
use crate::doc_actor::{DocCtl, DocHandle, DocNotice, SelOutcome};
use crate::mode::{Mode, ModeKeys};
use crate::reader::{Reader, ReaderEffect, ReaderEffects, ReaderMsg};
use gorca_model::DocAction;

fn app() -> AppId {
    AppId {
        connector: ConnectorId(1),
        serial: 1,
    }
}

fn nk(n: u64) -> NodeKey {
    NodeKey {
        app: app(),
        local: LocalId(n),
    }
}

fn nid(n: u32) -> DocNodeId {
    DocNodeId::from_parts(n, 0)
}

fn cur(n: u32) -> WebCursor {
    WebCursor {
        node: nid(n),
        local: 0,
    }
}

// ---------------------------------------------------------------------------------------------
// The pure state machine

fn browse(doc: u32, n: u32) -> WebMode {
    WebMode::Browse {
        doc: DocId(doc),
        cur: cur(n),
        scope: Scope::Document,
        sticky: false,
    }
}

fn focus(doc: u32, n: u32, cause: FocusCause) -> WebMode {
    WebMode::Focus {
        doc: DocId(doc),
        node: nid(n),
        cause,
        resume: cur(n),
        scope: Scope::Document,
    }
}

fn focus_in(doc: u32, n: u32, passes: bool) -> WebEv {
    WebEv::FocusIn {
        doc: DocId(doc),
        node: nid(n),
        passes,
        application: false,
        default: gorca_config::ModeDefault::Browse,
        pinned: false,
    }
}

#[test]
fn entering_a_document_announces_the_mode_and_placing_follows_the_focus() {
    let (m, fx) = step(WebMode::Inactive, focus_in(1, 5, false));
    assert_eq!(m, browse(1, 5));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Browse)]);
    // A field switches to focus mode on entry.
    let (m, fx) = step(WebMode::Inactive, focus_in(1, 6, true));
    assert_eq!(m, focus(1, 6, FocusCause::Auto));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Focus)]);
}

#[test]
fn tab_between_a_link_and_a_field_switches_modes_and_only_then_speaks_the_word() {
    let (m, fx) = step(browse(1, 5), focus_in(1, 6, false));
    assert_eq!(m, browse(1, 6));
    assert!(fx.is_empty(), "same kind: no word");
    let (m, fx) = step(m, focus_in(1, 7, true));
    assert_eq!(m, focus(1, 7, FocusCause::Auto));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Focus)]);
    // Tab on to a link: back to browse mode.
    let (m, fx) = step(m, focus_in(1, 8, false));
    assert_eq!(m, browse(1, 8));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Browse)]);
}

#[test]
fn escape_leaves_auto_focus_mode_only() {
    let m = focus(1, 7, FocusCause::Auto);
    assert!(m.escape_grabbed());
    let (m, fx) = step(m, WebEv::Escape);
    assert_eq!(m, browse(1, 7));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Browse)]);
    assert!(!m.escape_grabbed());
    let (m2, fx) = step(m, WebEv::Escape);
    assert_eq!(m2, m, "browse mode: nothing to leave");
    assert!(fx.is_empty());
    for cause in [FocusCause::Manual, FocusCause::Application] {
        let f = focus(1, 7, cause);
        assert!(!f.escape_grabbed());
        assert_eq!(
            step(f, WebEv::Escape).0,
            f,
            "Escape is not ours in {cause:?}"
        );
    }
}

#[test]
fn the_toggle_is_manual_focus_mode_and_sticky_until_toggled_again() {
    let (m, fx) = step(
        browse(1, 5),
        WebEv::Toggle {
            focusable: Some(nid(4)),
            root: nid(0),
        },
    );
    assert_eq!(
        m,
        WebMode::Focus {
            doc: DocId(1),
            node: nid(4),
            cause: FocusCause::Manual,
            resume: cur(5),
            scope: Scope::Document
        }
    );
    assert_eq!(
        fx.as_slice(),
        [
            WebFx::Announce(ModeWord::Focus),
            WebFx::FocusNode(DocId(1), nid(4))
        ]
    );
    // Focus moving inside the document keeps manual focus mode.
    let (m, fx) = step(m, focus_in(1, 9, false));
    assert!(matches!(
        m,
        WebMode::Focus {
            cause: FocusCause::Manual,
            ..
        }
    ));
    assert!(fx.is_empty());
    let (m, fx) = step(
        m,
        WebEv::Toggle {
            focusable: None,
            root: nid(0),
        },
    );
    assert!(matches!(m, WebMode::Browse { .. }));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Browse)]);
}

#[test]
fn role_application_is_left_only_by_the_toggle() {
    let (m, _) = step(
        browse(1, 1),
        WebEv::FocusIn {
            doc: DocId(1),
            node: nid(2),
            passes: false,
            application: true,
            default: gorca_config::ModeDefault::Browse,
            pinned: false,
        },
    );
    assert!(matches!(
        m,
        WebMode::Focus {
            cause: FocusCause::Application,
            ..
        }
    ));
    assert_eq!(step(m, WebEv::Escape).0, m);
    let (still, _) = step(m, focus_in(1, 3, false));
    assert!(matches!(
        still,
        WebMode::Focus {
            cause: FocusCause::Application,
            ..
        }
    ));
}

#[test]
fn activation_on_a_field_enters_focus_mode_and_focuses_it() {
    let (m, fx) = step(
        browse(1, 5),
        WebEv::Activate {
            node: nid(7),
            passes: true,
        },
    );
    assert_eq!(m, focus(1, 7, FocusCause::Auto).with_resume(cur(5)));
    assert!(fx.contains(&WebFx::FocusNode(DocId(1), nid(7))));
    let (same, fx) = step(
        browse(1, 5),
        WebEv::Activate {
            node: nid(7),
            passes: false,
        },
    );
    assert_eq!(same, browse(1, 5));
    assert!(fx.is_empty());
}

trait WithResume {
    fn with_resume(self, r: WebCursor) -> Self;
}

impl WithResume for WebMode {
    fn with_resume(self, r: WebCursor) -> Self {
        match self {
            WebMode::Focus {
                doc,
                node,
                cause,
                scope,
                ..
            } => WebMode::Focus {
                doc,
                node,
                cause,
                resume: r,
                scope,
            },
            other @ (WebMode::Inactive | WebMode::Loading { .. } | WebMode::Browse { .. }) => other,
        }
    }
}

#[test]
fn loading_waits_for_the_document_and_resolves_to_browse_or_focus() {
    let now = Instant::now();
    let pending = WebEv::FocusPending {
        focus: nk(9),
        editable: false,
        known: true,
        now,
    };
    let (m, fx) = step(WebMode::Inactive, pending);
    assert!(matches!(m, WebMode::Loading { .. }));
    assert_eq!(fx.as_slice(), [WebFx::Ensure(nk(9))]);
    // The same focus again does not ask twice.
    let (m2, fx) = step(m, pending);
    assert_eq!(m2, m);
    assert!(fx.is_empty());
    // The page arrives without a focus node: browse from the top.
    let (b, fx) = step(
        m,
        WebEv::FirstUseful {
            doc: DocId(2),
            focus: None,
            top: nid(0),
            default: gorca_config::ModeDefault::Browse,
            pinned: false,
        },
    );
    assert_eq!(b, browse(2, 0));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Browse)]);
    // The page arrives with an editable focus: focus mode.
    let (f, _) = step(
        m,
        WebEv::FirstUseful {
            doc: DocId(2),
            focus: Some((nid(3), true)),
            top: nid(0),
            default: gorca_config::ModeDefault::Browse,
            pinned: false,
        },
    );
    assert_eq!(f, focus(2, 3, FocusCause::Auto));
    // No document: back to inactive, but only for the node that asked.
    assert_eq!(
        step(m, WebEv::NoDocument { focus: nk(9) }).0,
        WebMode::Inactive
    );
    assert_eq!(step(m, WebEv::NoDocument { focus: nk(1) }).0, m);
}

#[test]
fn mode_default_focus_starts_a_loading_document_in_manual_focus_mode() {
    let now = Instant::now();
    let (m, _) = step(
        WebMode::Inactive,
        WebEv::FocusPending {
            focus: nk(9),
            editable: false,
            known: true,
            now,
        },
    );
    // No focused node in the document: the root becomes the focus target, sticky (Manual).
    let (f, fx) = step(
        m,
        WebEv::FirstUseful {
            doc: DocId(2),
            focus: None,
            top: nid(4),
            default: gorca_config::ModeDefault::Focus,
            pinned: false,
        },
    );
    assert_eq!(f, focus(2, 4, FocusCause::Manual));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Focus)]);
    // With a focused node that node is kept, whatever the editable flag says.
    let (f, fx) = step(
        m,
        WebEv::FirstUseful {
            doc: DocId(2),
            focus: Some((nid(3), false)),
            top: nid(4),
            default: gorca_config::ModeDefault::Focus,
            pinned: false,
        },
    );
    assert_eq!(f, focus(2, 3, FocusCause::Manual));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Focus)]);
    // Escape leaves manual focus mode only through the user toggle, not through the default.
    let (m, fx) = step(f, WebEv::Escape);
    assert_eq!(m, f);
    assert!(fx.is_empty());
}

#[test]
fn mode_default_focus_applies_when_focus_enters_a_fresh_document() {
    // A fresh document (from Inactive) starts in sticky focus mode when its default says so.
    let (f, fx) = step(
        WebMode::Inactive,
        WebEv::FocusIn {
            doc: DocId(1),
            node: nid(5),
            passes: false,
            application: false,
            default: gorca_config::ModeDefault::Focus,
            pinned: false,
        },
    );
    assert_eq!(f, focus(1, 5, FocusCause::Manual));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Focus)]);
    // A document already being browsed keeps the session mode: a return to it is not a first
    // focus, even if a stale value is passed.
    let (b, fx) = step(
        browse(1, 5),
        WebEv::FocusIn {
            doc: DocId(1),
            node: nid(6),
            passes: false,
            application: false,
            default: gorca_config::ModeDefault::Focus,
            pinned: false,
        },
    );
    assert_eq!(b, browse(1, 6));
    assert!(fx.is_empty());
    // Role application keeps its own cause.
    let (a, _) = step(
        WebMode::Inactive,
        WebEv::FocusIn {
            doc: DocId(1),
            node: nid(5),
            passes: false,
            application: true,
            default: gorca_config::ModeDefault::Focus,
            pinned: false,
        },
    );
    assert_eq!(a, focus(1, 5, FocusCause::Application));
}

#[test]
fn an_editable_loading_focus_is_already_focus_mode_and_says_so_once() {
    let now = Instant::now();
    let (m, fx) = step(
        browse(1, 5),
        WebEv::FocusPending {
            focus: nk(9),
            editable: true,
            known: true,
            now,
        },
    );
    assert_eq!(
        fx.as_slice(),
        [WebFx::Announce(ModeWord::Focus), WebFx::Ensure(nk(9))]
    );
    let (f, fx) = step(
        m,
        WebEv::FirstUseful {
            doc: DocId(1),
            focus: Some((nid(3), true)),
            top: nid(0),
            default: gorca_config::ModeDefault::Browse,
            pinned: false,
        },
    );
    assert_eq!(f, focus(1, 3, FocusCause::Auto));
    assert!(fx.is_empty(), "already announced while loading");
}

#[test]
fn leaving_and_losing_documents() {
    assert_eq!(step(browse(1, 5), WebEv::FocusAway).0, WebMode::Inactive);
    assert_eq!(
        step(
            focus(1, 5, FocusCause::Auto),
            WebEv::DocGone { doc: DocId(1) }
        )
        .0,
        WebMode::Inactive
    );
    assert_eq!(
        step(browse(1, 5), WebEv::DocGone { doc: DocId(2) }).0,
        browse(1, 5)
    );
    let (b, fx) = step(
        focus(1, 5, FocusCause::Auto),
        WebEv::FocusRemoved { fallback: cur(2) },
    );
    assert_eq!(b, browse(1, 2));
    assert_eq!(fx.as_slice(), [WebFx::Announce(ModeWord::Browse)]);
}

// ---------------------------------------------------------------------------------------------
// The Reader over a real mirror

fn src(id: u64, role: Role, local: Option<u64>) -> SrcNode {
    SrcNode {
        id: SrcNodeId(id),
        role,
        states: StateSet::VISIBLE | StateSet::SHOWING | StateSet::ENABLED,
        name: None,
        text: None,
        attrs: smallvec::SmallVec::default(),
        local: local.map(LocalId),
        rec: None,
        synth_role: gorca_model::testing::sem_role(role),
    }
}

fn block(mut n: SrcNode) -> SrcNode {
    n.attrs.push((web_attrs::DISPLAY, Arc::from("block")));
    n
}

fn run(id: u64, t: &str) -> SrcNode {
    let mut n = src(id, Role::StaticText, None);
    n.text = Some(Arc::from(t));
    n
}

fn kids(parent: u64, ks: &[u64]) -> DocDelta {
    DocDelta::Children {
        parent: SrcNodeId(parent),
        children: ks.iter().map(|k| SrcNodeId(*k)).collect(),
    }
}

/// body "Test page"(1) ->
///   h1(2) "Welcome"
///   p(4) "Read " a(6) "the docs" " now."
///   h2(9) "Details"
///   p(11) "Last line"
///   p(13) [edit(14, editable)]
fn page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Test page"));
    let mut h1 = block(src(2, Role::Heading, Some(1002)));
    h1.attrs.push((web_attrs::LEVEL, Arc::from("1")));
    let mut h2 = block(src(9, Role::Heading, Some(1009)));
    h2.attrs.push((web_attrs::LEVEL, Arc::from("2")));
    let mut link = src(6, Role::Link, Some(1006));
    link.states |= StateSet::FOCUSABLE;
    let mut edit = src(14, Role::TextEntry, Some(1014));
    edit.states |= StateSet::FOCUSABLE | StateSet::EDITABLE;
    edit.name = Some(Arc::from("Name"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            body,
            h1,
            run(3, "Welcome"),
            block(src(4, Role::Paragraph, Some(1004))),
            run(5, "Read "),
            link,
            run(7, "the docs"),
            run(8, " now."),
            h2,
            run(10, "Details"),
            block(src(11, Role::Paragraph, Some(1011))),
            run(12, "Last line"),
            block(src(13, Role::Paragraph, Some(1013))),
            edit,
        ]),
        kids(1, &[2, 4, 9, 11, 13]),
        kids(2, &[3]),
        kids(4, &[5, 6, 8]),
        kids(6, &[7]),
        kids(9, &[10]),
        kids(11, &[12]),
        kids(13, &[14]),
        DocDelta::Settled { batch: 1 },
    ]
}

/// body "Find page"(1) ->
///   h1(2) "Top heading"
///   p(4) "First alpha line"
///   p(8) "Second alpha line"
///   p(12) "Third beta line"
///   h2(16) "Final heading"
fn find_page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Find page"));
    let mut h1 = block(src(2, Role::Heading, Some(1002)));
    h1.attrs.push((web_attrs::LEVEL, Arc::from("1")));
    let mut h2 = block(src(16, Role::Heading, Some(1016)));
    h2.attrs.push((web_attrs::LEVEL, Arc::from("2")));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![
            body,
            h1,
            run(3, "Top heading"),
            block(src(4, Role::Paragraph, Some(1004))),
            run(5, "First alpha line"),
            block(src(8, Role::Paragraph, Some(1008))),
            run(9, "Second alpha line"),
            block(src(12, Role::Paragraph, Some(1012))),
            run(13, "Third beta line"),
            h2,
            run(17, "Final heading"),
        ]),
        kids(1, &[2, 4, 8, 12, 16]),
        kids(2, &[3]),
        kids(4, &[5]),
        kids(8, &[9]),
        kids(12, &[13]),
        kids(16, &[17]),
        DocDelta::Settled { batch: 1 },
    ]
}

struct Rig {
    reader: Reader,
    docs: Arc<DocDirectory>,
    join: Arc<WebJoin>,
    writer: DocWriter,
    tr: Translator,
    mirror: MirrorWriter,
    epoch: Arc<EpochCell>,
    ctl: mpsc::Receiver<DocCtl>,
    now: Instant,
}

fn snap(local: u64, role: Role, name: &str, states: StateSet) -> Arc<NodeSnapshot> {
    Arc::new(
        NodeSnapshot::new(nk(local), Freshness::Fresh { at: Instant::now() })
            .with_name(Some(Arc::from(name)))
            .with_have(gorca_model::PropMask::PRESENT)
            .with_test_source(role, states),
    )
}

fn escape_chord() -> Chord {
    Chord {
        keysym: 0xff1b,
        modifiers: Modifiers::empty(),
    }
}

fn rig() -> Rig {
    rig_with(page())
}

fn rig_with(page: Vec<DocDelta>) -> Rig {
    rig_with_engine(page, WebEngine::None)
}

fn rig_with_engine(page: Vec<DocDelta>, eng: WebEngine) -> Rig {
    rig_build(page, eng, None)
}

fn rig_build(
    page: Vec<DocDelta>,
    eng: WebEngine,
    listener: Option<Arc<dyn crate::find::FindListener>>,
) -> Rig {
    rig_build_with(page, eng, listener, None)
}

fn rig_build_with(
    page: Vec<DocDelta>,
    eng: WebEngine,
    listener: Option<Arc<dyn crate::find::FindListener>>,
    braille: Option<Arc<dyn gorca_output_api::BrailleOut>>,
) -> Rig {
    let epoch = Arc::new(EpochCell::new());
    let dir = Arc::new(MirrorDirectory::new());
    let (mut mw, handle) = mirror();
    dir.insert(app(), &handle);
    mw.apply(
        SnapshotBatch {
            nodes: vec![
                snap(1006, Role::Link, "the docs", StateSet::FOCUSABLE),
                snap(
                    1014,
                    Role::TextEntry,
                    "Name",
                    StateSet::EDITABLE | StateSet::FOCUSABLE,
                ),
                snap(1002, Role::Heading, "Welcome", StateSet::empty()),
                snap(2000, Role::Button, "Chrome", StateSet::FOCUSABLE),
                snap(1001, Role::DocumentWeb, "Test page", StateSet::FOCUSABLE),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let docs = Arc::new(DocDirectory::new());
    let join = Arc::new(WebJoin::new());
    let (mut writer, read) = channel(7);
    let mut tr = Translator::new();
    let out = tr.apply(&mut writer, page).unwrap();
    writer.publish();
    for (l, id) in out.join_add {
        join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(1), id),
        );
    }
    let (ctl_tx, ctl) = mpsc::channel(16);
    let (ev_tx, _ev) = mpsc::channel(16);
    docs.insert(DocHandle {
        doc: DocId(1),
        app: app(),
        root: nk(1001),
        engine: eng,
        read,
        ctl: ctl_tx,
        events: ev_tx,
        orphans: Arc::default(),
        repair_flag: Arc::default(),
        timeline: Arc::default(),
    });
    let keys = ModeKeys {
        web_escape: vec![escape_chord()],
        ..ModeKeys::default()
    };
    let mut reader =
        Reader::new(Arc::clone(&epoch), dir, keys).with_web(Arc::clone(&docs), Arc::clone(&join));
    if let Some(listener) = listener {
        reader = reader.with_find_listener(listener);
    }
    if let Some(out) = braille {
        reader = reader.with_braille_out(out);
    }
    // The M7a scenarios read line by line; page auto-read has its own tests below.
    Arc::make_mut(&mut reader.cmd.effective)
        .browse
        .say_all_on_load = false;
    let now = Instant::now();
    reader.handle(ReaderMsg::Doc(DocNotice::WebApp { app: app() }), now);
    Rig {
        reader,
        docs,
        join,
        writer,
        tr,
        mirror: mw,
        epoch,
        ctl,
        now,
    }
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

fn rig_with_braille() -> (Rig, Arc<BrailleRecord>) {
    let record = Arc::new(BrailleRecord {
        link: gorca_output_api::BrailleLink::Ready(Arc::new(gorca_output_api::ReadyInfo::new(
            40, 1, 8, "vr", "Virtual",
        ))),
        shown: std::sync::Mutex::new(Vec::new()),
    });
    let rig = rig_build_with(
        page(),
        WebEngine::None,
        None,
        Some(Arc::clone(&record) as Arc<dyn gorca_output_api::BrailleOut>),
    );
    (rig, record)
}

fn braille_shows(fx: &ReaderEffects) -> Vec<Arc<gorca_output_api::BraillePresentation>> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Braille(crate::reader::BrailleEffect::Show(p)) = e {
                Some(Arc::clone(p))
            } else {
                None
            }
        })
        .collect()
}

fn braille_route(
    r: &mut Rig,
    present: gorca_output_api::PresentId,
    hit: gorca_output_api::CellRoute,
) -> ReaderEffects {
    r.now += Duration::from_millis(50);
    let epoch = r.epoch.advance();
    let ev = KeyEvent {
        keycode: 0,
        keysym: 0,
        unichar: 0,
        modifiers: Modifiers::empty(),
        pressed: true,
    };
    r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: ev,
            class: KeyClass::BrailleRoute(gorca_input_api::BrailleRouteEvent {
                present,
                hit,
                at: r.now,
            }),
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch,
        }),
        r.now,
    )
}

fn spoken(fx: &ReaderEffects) -> Vec<String> {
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
        .collect()
}

fn effects_web(fx: &ReaderEffects) -> Vec<WebEffect> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Web(w) = e {
                Some(w.clone())
            } else {
                None
            }
        })
        .collect()
}

impl Rig {
    fn focus(&mut self, local: u64) -> ReaderEffects {
        self.now += Duration::from_millis(200);
        self.reader.handle(
            ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: nk(local) }),
            self.now,
        )
    }

    fn key(&mut self, cmd: CoreCmd) -> ReaderEffects {
        self.now += Duration::from_millis(50);
        let ev = KeyEvent {
            keycode: 1,
            keysym: 1,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        };
        self.reader.handle(
            ReaderMsg::Key(KeyIntent {
                event: ev,
                class: KeyClass::Command(cmd.id()),
                kind: PressKind::Press,
                repeat: 1,
                chord: None,
                at: self.now,
                epoch: Epoch(self.epoch.current().0 + 1),
            }),
            self.now,
        )
    }

    fn mode(&self) -> WebMode {
        self.reader.web_mode()
    }

    fn entry(&mut self, c: char) -> ReaderEffects {
        self.now += Duration::from_millis(50);
        let ev = KeyEvent {
            keycode: 0,
            keysym: c as u32,
            unichar: c as u32,
            modifiers: Modifiers::empty(),
            pressed: true,
        };
        self.reader.handle(
            ReaderMsg::Key(KeyIntent {
                event: ev,
                class: KeyClass::Entry(EntryKey {
                    keycode: 0,
                    keysym: c as u32,
                    modifiers: Modifiers::empty(),
                    unichar: c,
                    repeat: false,
                }),
                kind: PressKind::Press,
                repeat: 1,
                chord: None,
                at: self.now,
                epoch: Epoch(self.epoch.current().0 + 1),
            }),
            self.now,
        )
    }

    fn reserved(&mut self, key: ReservedKey) -> ReaderEffects {
        self.now += Duration::from_millis(50);
        let ev = KeyEvent {
            keycode: 0,
            keysym: 0,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: true,
        };
        self.reader.handle(
            ReaderMsg::Key(KeyIntent {
                event: ev,
                class: KeyClass::Reserved(key),
                kind: PressKind::Press,
                repeat: 1,
                chord: None,
                at: self.now,
                epoch: Epoch(self.epoch.current().0 + 1),
            }),
            self.now,
        )
    }

    /// Type a query into an open prompt and accept it; returns the effects of the accept.
    fn find_query(&mut self, query: &str) -> ReaderEffects {
        let _ = self.key(CoreCmd::BrowseFind);
        for c in query.chars() {
            let _ = self.entry(c);
        }
        self.reserved(ReservedKey::Accept)
    }

    /// The release of a key (the lane delivers Release for every press).
    fn release_key(&mut self) -> ReaderEffects {
        self.now += Duration::from_millis(50);
        let ev = KeyEvent {
            keycode: 36,
            keysym: 0xff0d,
            unichar: 0,
            modifiers: Modifiers::empty(),
            pressed: false,
        };
        self.reader.handle(
            ReaderMsg::Key(KeyIntent {
                event: ev,
                class: KeyClass::Swallowed,
                kind: PressKind::Release,
                repeat: 1,
                chord: None,
                at: self.now,
                epoch: Epoch(self.epoch.current().0 + 1),
            }),
            self.now,
        )
    }
}

#[test]
fn focus_on_a_link_enters_browse_mode_with_the_word_on_the_focus_speech() {
    let mut r = rig();
    let fx = r.focus(1006);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    // The first document the focus enters leads with its title.
    assert_eq!(spoken(&fx), ["browse mode Test page the docs link"]);
    assert!(
        effects_web(&fx)
            .iter()
            .any(|w| matches!(w, WebEffect::Activity { awake: true, .. })),
        "the active document is woken"
    );
    // Focus on the same kind of node again: no word.
    let fx = r.focus(1002);
    assert_eq!(spoken(&fx), ["Welcome heading level 1"]);
}

#[test]
fn focus_on_an_edit_field_enters_focus_mode_and_grabs_escape() {
    let mut r = rig();
    let fx = r.focus(1014);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Auto,
            ..
        }
    ));
    assert_eq!(r.reader.mode(), Mode::Focus);
    assert_eq!(spoken(&fx), ["focus mode Test page Name edit"]);
    let grabs: Vec<_> = fx
        .iter()
        .filter_map(|e| {
            if let ReaderEffect::SetGrabSet(g) = e {
                Some(g.clone())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(grabs.len(), 1, "one grab set for the transition");
    assert!(
        grabs[0].contains(0xff1b, Modifiers::empty()),
        "Escape is grabbed"
    );
    assert_eq!(grabs[0].ctx.mode, gorca_input_api::ModeKind::Browse);
    // Escape returns to browse mode, says so, and reads the line of the field.
    let fx = r.key(CoreCmd::BrowseEscape);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert_eq!(
        r.reader.mode().context().mode,
        gorca_input_api::ModeKind::Browse
    );
    let said = spoken(&fx);
    assert_eq!(said.len(), 1);
    assert!(said[0].starts_with("browse mode"), "{said:?}");
    let last = fx.iter().rev().find_map(|e| {
        if let ReaderEffect::SetGrabSet(g) = e {
            Some(g.clone())
        } else {
            None
        }
    });
    assert!(last.is_some_and(|g| !g.contains(0xff1b, Modifiers::empty())));
}

#[test]
fn arrow_keys_read_lines_characters_and_words_without_ipc() {
    let mut r = rig();
    r.focus(1002);
    // The cursor starts on the heading's line.
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(
        spoken(&fx),
        ["Read visited link the docs now."].map(|s| s.replace("visited ", ""))
    );
    let fx = r.key(CoreCmd::BrowseCursorNextChar);
    assert_eq!(spoken(&fx), ["e"]);
    let fx = r.key(CoreCmd::BrowseCursorNextWord);
    assert_eq!(spoken(&fx), ["link the"].map(String::from));
    let fx = r.key(CoreCmd::BrowseCursorPrevLine);
    assert_eq!(spoken(&fx), ["heading level 1 Welcome"]);
    let fx = r.key(CoreCmd::BrowseCursorPrevLine);
    assert_eq!(spoken(&fx), ["top"]);
    let fx = r.key(CoreCmd::BrowseCursorBottom);
    assert_eq!(spoken(&fx), ["Name edit blank"]);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(spoken(&fx), ["bottom"]);
    let fx = r.key(CoreCmd::BrowseCursorTop);
    assert_eq!(spoken(&fx), ["heading level 1 Welcome"]);
    // Nothing above issued a fetch or any request: reading is zero IPC.
    // (The rig has no connector; a fetch effect would show up in `fx`.)
}

#[test]
fn quick_navigation_speaks_the_target_with_its_role_and_never_wraps() {
    let mut r = rig();
    r.focus(1002);
    let fx = r.key(CoreCmd::QuicknavNextHeading);
    assert_eq!(spoken(&fx), ["heading level 2 Details"]);
    let fx = r.key(CoreCmd::QuicknavNextHeading);
    assert_eq!(spoken(&fx), ["no next heading"]);
    let fx = r.key(CoreCmd::QuicknavPrevHeading);
    assert_eq!(spoken(&fx), ["heading level 1 Welcome"]);
    let fx = r.key(CoreCmd::QuicknavPrevHeading);
    assert_eq!(spoken(&fx), ["no previous heading"]);
    let fx = r.key(CoreCmd::QuicknavNextHeading2);
    assert_eq!(spoken(&fx), ["heading level 2 Details"]);
    let fx = r.key(CoreCmd::QuicknavNextLink);
    assert_eq!(
        spoken(&fx),
        ["no next link"],
        "the link is above the cursor"
    );
    let fx = r.key(CoreCmd::QuicknavPrevLink);
    assert_eq!(spoken(&fx), ["link the docs"]);
    // Quick navigation never changes the mode.
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    // Moving by a quick-nav key schedules a debounced scroll of the target.
    assert!(
        r.reader
            .web
            .as_ref()
            .is_some_and(|w| w.scroll_due.is_some())
    );
}

#[test]
fn enter_on_a_link_clicks_it_and_on_a_field_enters_focus_mode() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseActivate);
    let acts = effects_web(&fx);
    assert!(
        acts.iter().any(|a| matches!(
            a,
            WebEffect::Act {
                act: DocAction::Activate(act),
                ..
            } if act.intent == gorca_model::ActivateIntent::Primary
        )),
        "{acts:?}"
    );
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    // On a field: `E` finds it without switching, Enter switches and focuses it.
    r.key(CoreCmd::QuicknavNextEdit);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "quick nav never switches"
    );
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Auto,
            ..
        }
    ));
    assert!(effects_web(&fx).iter().any(|a| matches!(
        a,
        WebEffect::Act {
            act: DocAction::Focus,
            ..
        }
    )));
}

#[test]
fn the_toggle_switches_between_the_modes_and_speaks_them() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Manual,
            ..
        }
    ));
    assert_eq!(spoken(&fx), ["focus mode"]);
    assert!(effects_web(&fx).iter().any(|a| matches!(
        a,
        WebEffect::Act {
            act: DocAction::Focus,
            ..
        }
    )));
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    let said = spoken(&fx);
    assert!(said[0].starts_with("browse mode"), "{said:?}");
}

/// A messenger-style page: the page's focus sits on a node the mirror does not mark focusable (a
/// roving `tabindex` row). gorca+Space makes the focus mode sticky, says so, and neither says
/// "not in a web page" nor moves the focus to the document (Firefox and Chromium alike).
#[test]
fn the_toggle_on_a_page_focus_the_mirror_does_not_know_as_focusable_keeps_the_focus() {
    let mut r = rig();
    // Heading 1002: joined to the document, no FOCUSABLE state in the mirror.
    r.focus(1002);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(matches!(
        r.mode(),
        WebMode::Focus {
            cause: FocusCause::Manual,
            ..
        }
    ));
    assert_eq!(spoken(&fx), ["focus mode"]);
    assert!(
        !effects_web(&fx).iter().any(|a| matches!(
            a,
            WebEffect::Act {
                act: DocAction::Focus,
                ..
            }
        )),
        "the page focus stays where the page put it"
    );
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert!(spoken(&fx)[0].starts_with("browse mode"));
}

#[test]
fn focus_in_the_browser_chrome_leaves_browse_mode_and_asks_for_the_document() {
    let mut r = rig();
    r.focus(1006);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    // A node of the web application that no document knows: chrome or a new node.
    let fx = r.focus(2000);
    assert!(matches!(r.mode(), WebMode::Loading { .. }));
    // The grabs are held for a moment (a page that re-renders moves the focus onto unmirrored
    // nodes all the time); when the wait is not over by then, browse keys are not grabbed.
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }), "held");
    r.now += Duration::from_millis(500);
    r.reader.handle(ReaderMsg::Timer, r.now);
    assert_eq!(
        r.reader.mode(),
        Mode::Focus,
        "browse keys are not grabbed while unsure"
    );
    assert!(
        effects_web(&fx)
            .iter()
            .any(|a| matches!(a, WebEffect::Ensure { focus } if *focus == nk(2000)))
    );
    // The registry says there is no document there.
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    assert_eq!(r.mode(), WebMode::Inactive);
}

/// Firefox focuses the container that hosts the page when its window is activated. The
/// registry finds the document below it; gorca+Space then works at once, without waiting out
/// the loading grace, and does not answer "not in a web page".
#[test]
fn the_toggle_on_the_container_that_hosts_the_page_works_before_the_grace_runs_out() {
    let mut r = rig();
    r.focus(1006);
    r.focus(2000); // the host container: no document above it
    assert!(matches!(r.mode(), WebMode::Loading { .. }));
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::InDocument {
            focus: nk(2000),
            doc: DocId(1),
        }),
        r.now,
    );
    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Manual,
                ..
            }
        ),
        "{:?} {:?}",
        r.mode(),
        spoken(&fx)
    );
    assert!(!spoken(&fx).iter().any(|w| w.contains("not in a web page")));
}

#[test]
fn a_node_of_another_application_leaves_web_mode() {
    let mut r = rig();
    r.focus(1006);
    r.now += Duration::from_millis(200);
    r.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged {
            node: NodeKey {
                app: AppId {
                    connector: ConnectorId(1),
                    serial: 2,
                },
                local: LocalId(5),
            },
        }),
        r.now,
    );
    assert_eq!(r.mode(), WebMode::Inactive);
    assert_eq!(r.reader.mode(), Mode::Focus);
}

#[test]
fn a_new_document_in_the_focused_application_is_adopted_with_title_and_first_line() {
    let mut r = rig();
    r.focus(2000); // chrome: Loading
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    assert_eq!(r.mode(), WebMode::Inactive);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::FirstUseful {
            doc: DocId(1),
            app: app(),
        }),
        r.now,
    );
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert_eq!(
        spoken(&fx),
        ["browse mode Test page heading level 1 Welcome"]
    );
}

#[test]
fn a_gone_document_returns_to_inactive_and_unregisters_the_cursor() {
    let mut r = rig();
    r.focus(1006);
    r.reader
        .handle(ReaderMsg::Doc(DocNotice::Gone { doc: DocId(1) }), r.now);
    assert_eq!(r.mode(), WebMode::Inactive);
    assert_eq!(r.reader.mode(), Mode::Focus);
}

#[test]
fn edits_under_the_cursor_do_not_strand_it() {
    let mut r = rig();
    r.focus(1006);
    r.key(CoreCmd::BrowseCursorNextLine);
    // The page drops the paragraph the cursor is in.
    r.tr.apply(
        &mut r.writer,
        vec![
            kids(1, &[2, 9, 11, 13]),
            DocDelta::Removed(vec![
                SrcNodeId(4),
                SrcNodeId(5),
                SrcNodeId(6),
                SrcNodeId(7),
                SrcNodeId(8),
            ]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    let said = spoken(&fx);
    assert_eq!(said.len(), 1, "{said:?}");
    let _ = (&r.join, &r.docs, &mut r.mirror, &mut r.ctl);
}

#[test]
fn coming_back_to_a_document_reads_its_title_and_the_line_where_the_cursor_was() {
    let mut r = rig();
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(spoken(&fx), ["Read link the docs now."]);
    // Away to the browser chrome and back to the document itself (a tab switch).
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    assert_eq!(r.mode(), WebMode::Inactive);
    r.now += Duration::from_secs(3); // a tab switch takes a moment: this is not a re-render bounce
    let fx = r.focus(1001);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert_eq!(
        spoken(&fx),
        ["browse mode Test page document Read link the docs now."]
    );
}

#[test]
fn the_first_focus_on_a_document_starts_at_its_first_line() {
    let mut r = rig();
    let fx = r.focus(1001);
    assert_eq!(
        spoken(&fx),
        ["browse mode Test page document heading level 1 Welcome"]
    );
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(spoken(&fx), ["Read link the docs now."]);
}

// ---- reviewer probes turned into regression tests (M7a review: H2, M3, M4) ---------------

/// H2: a focused field the mirror does not know yet must never become browse mode.
#[test]
fn a_cold_unknown_focus_stays_loading_with_the_grabs_off() {
    let mut r = rig();
    r.focus(3000); // not in the desktop mirror, not in the join
    assert!(matches!(r.mode(), WebMode::Loading { known: false, .. }));
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::InDocument {
            focus: nk(3000),
            doc: DocId(1),
        }),
        r.now,
    );
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(
                3000,
                Role::TextEntry,
                "Search",
                StateSet::EDITABLE | StateSet::FOCUSABLE,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.now += Duration::from_millis(1100);
    r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(
        matches!(r.mode(), WebMode::Loading { .. }),
        "still waiting, got {:?}",
        r.mode()
    );
    assert!(
        !matches!(r.reader.mode(), Mode::Browse { .. }),
        "browse grabs must stay off while the focus may be a field"
    );
}

/// The focus was cold when it arrived (no snapshot yet, `known: false`) and the snapshot that
/// came later says it is a link, not a field: the page must not stay in `Loading` with the grabs
/// off (letters typed into the page, Enter handed to the page). Only a new focus event used to
/// end it, so a page that does not move focus again (Telegram Web A's chat list after a refresh)
/// stayed silent for browse keys.
#[test]
fn a_cold_focus_that_turns_out_not_to_be_a_field_ends_in_browse_mode() {
    let mut r = rig();
    r.focus(3000);
    assert!(matches!(r.mode(), WebMode::Loading { known: false, .. }));
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::InDocument {
            focus: nk(3000),
            doc: DocId(1),
        }),
        r.now,
    );
    // The snapshot of the focused node arrives late: a plain link.
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(3000, Role::Link, "Chat", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.now += Duration::from_millis(1100);
    r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "a focused link is browsed, got {:?}",
        r.mode()
    );
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
}

#[test]
fn a_better_reading_of_the_pending_focus_is_kept() {
    let now = Instant::now();
    let pending = |editable, known| WebEv::FocusPending {
        focus: nk(9),
        editable,
        known,
        now,
    };
    let (m, _) = step(WebMode::Inactive, pending(false, false));
    let (m, _) = step(m, pending(true, true));
    assert!(matches!(
        m,
        WebMode::Loading {
            editable: true,
            known: true,
            ..
        }
    ));
    // A later, vaguer reading does not erase it.
    let (m, _) = step(m, pending(false, false));
    assert!(matches!(
        m,
        WebMode::Loading {
            editable: true,
            known: true,
            ..
        }
    ));
}

fn page2_root_only() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(5001)));
    body.name = Some(Arc::from("Second"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![body]),
        DocDelta::Settled { batch: 1 },
    ]
}

fn page2_rest() -> Vec<DocDelta> {
    vec![
        DocDelta::Upsert(vec![
            block(src(2, Role::Paragraph, Some(5002))),
            run(3, "First line of the second page"),
        ]),
        kids(1, &[2]),
        kids(2, &[3]),
        DocDelta::Settled { batch: 2 },
    ]
}

/// Enter on a link: the new document's first publish holds the root only; the first line is
/// spoken when the content arrives (M4).
fn navigate_to_a_page_that_builds_progressively(
    r: &mut Rig,
) -> (Vec<String>, Translator, DocWriter) {
    r.focus(1006);
    r.key(CoreCmd::BrowseCursorNextLine);
    let (mut w2, read2) = channel(9);
    let mut t2 = Translator::new();
    let out = t2.apply(&mut w2, page2_root_only()).unwrap();
    w2.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(2), id),
        );
    }
    let (ctl_tx, _ctl2) = mpsc::channel(16);
    let (ev_tx, _ev2) = mpsc::channel(16);
    r.docs.insert(DocHandle {
        doc: DocId(2),
        app: app(),
        root: nk(5001),
        engine: gorca_model::WebEngine::None,
        read: read2,
        ctl: ctl_tx,
        events: ev_tx,
        orphans: Arc::default(),
        repair_flag: Arc::default(),
        timeline: Arc::default(),
    });
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::FirstUseful {
            doc: DocId(2),
            app: app(),
        }),
        r.now,
    );
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(5001, Role::DocumentWeb, "Second", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx_focus = r.focus(5001);
    (spoken(&fx_focus), t2, w2)
}

fn deliver_page2_rest(r: &mut Rig, t2: &mut Translator, w2: &mut DocWriter) -> Vec<String> {
    let out = t2.apply(w2, page2_rest()).unwrap();
    w2.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(2), id),
        );
    }
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(2),
            rev: 2,
        }),
        r.now,
    );
    spoken(&fx)
}

#[test]
fn the_first_line_of_a_page_that_builds_after_focus_is_spoken_when_it_arrives() {
    let mut r = rig();
    let (at_focus, mut t2, mut w2) = navigate_to_a_page_that_builds_progressively(&mut r);
    assert!(!at_focus.iter().any(|s| s.contains("First line")));
    r.now += Duration::from_millis(300);
    let late = deliver_page2_rest(&mut r, &mut t2, &mut w2);
    assert!(
        late.iter().any(|s| s.contains("First line")),
        "the first line was not spoken: {late:?}"
    );
}

#[test]
fn a_late_first_line_is_dropped_after_a_key_or_a_stale_wait() {
    // A key was pressed first: the user is already reading.
    let mut r = rig();
    let (_, mut t2, mut w2) = navigate_to_a_page_that_builds_progressively(&mut r);
    r.key(CoreCmd::BrowseCursorNextLine);
    let late = deliver_page2_rest(&mut r, &mut t2, &mut w2);
    assert!(!late.iter().any(|s| s.contains("First line")), "{late:?}");
    // Content that arrives long after the focus is not announced out of the blue.
    let mut r = rig();
    let (_, mut t2, mut w2) = navigate_to_a_page_that_builds_progressively(&mut r);
    r.now += Duration::from_secs(3);
    let late = deliver_page2_rest(&mut r, &mut t2, &mut w2);
    assert!(!late.iter().any(|s| s.contains("First line")), "{late:?}");
}

/// M3: the document vanished and its Gone notice never arrived: the next browse key gives the
/// keys back instead of swallowing them.
#[test]
fn browse_keys_on_a_vanished_document_hand_the_keyboard_back() {
    let mut r = rig();
    r.focus(1006);
    r.docs.remove(DocId(1));
    r.key(CoreCmd::QuicknavNextHeading);
    assert!(
        !matches!(r.reader.mode(), Mode::Browse { .. }),
        "browse grabs must be released, mode {:?}",
        r.reader.mode()
    );
    assert!(matches!(
        r.mode(),
        WebMode::Inactive | WebMode::Loading { .. }
    ));
}

// ---- integration with the M3 text layer ---------------------------------------------------

/// Say-selection belongs to the native text layer; in browse mode the document owns reading,
/// so it refuses with a short cue and starts no text work.
#[test]
fn say_selection_refuses_cleanly_in_browse_mode() {
    let mut r = rig();
    r.focus(1006);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    let fx = r.key(CoreCmd::InfoSelection);
    assert_eq!(spoken(&fx), ["not available in this mode"]);
    assert!(
        !fx.iter().any(|e| matches!(
            e,
            ReaderEffect::SayAllChunk { .. } | ReaderEffect::TextFetch { .. }
        )),
        "started text work"
    );
}

// ---- M7b: say-all and page auto-read ------------------------------------------------------

fn chunks(fx: &ReaderEffects) -> Vec<(String, bool)> {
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
                ))
            } else {
                None
            }
        })
        .collect()
}

fn chunk_ids(fx: &ReaderEffects) -> Vec<gorca_model::UttId> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::SayAllChunk { intent, .. } = e {
                Some(intent.utterance.id)
            } else {
                None
            }
        })
        .collect()
}

fn progress(r: &mut Rig, p: gorca_speech::LaneProgress) -> ReaderEffects {
    r.reader
        .handle(ReaderMsg::Text(crate::text::TextMsg::Progress(p)), r.now)
}

/// The cursor's flat offset.
fn cursor_off(r: &Rig) -> u32 {
    let WebMode::Browse { doc, cur, .. } = r.mode() else {
        panic!("not browsing: {:?}", r.mode());
    };
    r.docs
        .get(doc)
        .unwrap()
        .read
        .with(|d| cursor::offset_of(d, cur).unwrap())
}

#[test]
fn say_all_in_browse_mode_reads_the_page_in_chunks_as_the_line_presenter_speaks_it() {
    let mut r = rig();
    r.focus(1006); // the link: browse mode, cursor in "Read the docs now."
    let fx = r.key(CoreCmd::TextSayAll);
    let c = chunks(&fx);
    assert!(!c.is_empty(), "{fx:?}");
    assert!(c[0].1, "the first chunk interrupts");
    assert!(
        c[0].0.contains("link") && c[0].0.contains("the docs"),
        "objects are spoken by role and name: {c:?}"
    );
    assert!(
        c.iter()
            .any(|(t, _)| t.contains("heading level 2") && t.contains("Details")),
        "headings are announced: {c:?}"
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, ReaderEffect::TextFetch { .. }))
    );
    assert!(
        matches!(
            r.reader.text.say_all,
            crate::text::say_all::SayAll::Running(_)
        ),
        "running"
    );
}

#[test]
fn the_virtual_cursor_follows_the_chunk_the_server_starts() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::TextSayAll);
    let ids = chunk_ids(&fx);
    assert!(ids.len() >= 2, "{fx:?}");
    let start = cursor_off(&r);
    let _ = progress(&mut r, gorca_speech::LaneProgress::Started(ids[0]));
    let _ = progress(&mut r, gorca_speech::LaneProgress::Ended(ids[0]));
    let fx = progress(&mut r, gorca_speech::LaneProgress::Started(ids[1]));
    let after = cursor_off(&r);
    assert!(
        after > start,
        "the cursor moved on with the reading: {start} -> {after}"
    );
    // Scrolling is asked for after the pause, not on every chunk.
    assert!(effects_web(&fx).is_empty());
    // A key stops the reading where it is: the next move starts at the chunk being read.
    let _ = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(matches!(
        r.reader.text.say_all,
        crate::text::say_all::SayAll::Idle
    ));
    assert!(cursor_off(&r) >= after);
}

#[test]
fn a_reading_that_reaches_the_end_stops_quietly() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.key(CoreCmd::TextSayAll);
    let mut all = chunk_ids(&fx);
    // Keep the server fed until the reading has nothing left to submit.
    let mut done = 0;
    while done < all.len() && done < 50 {
        let id = all[done];
        let _ = progress(&mut r, gorca_speech::LaneProgress::Started(id));
        let fx = progress(&mut r, gorca_speech::LaneProgress::Ended(id));
        all.extend(chunk_ids(&fx));
        done += 1;
    }
    assert!(matches!(
        r.reader.text.say_all,
        crate::text::say_all::SayAll::Idle
    ));
    assert!(done >= 3, "the page has several chunks");
}

fn first_publish(r: &mut Rig) -> ReaderEffects {
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::FirstUseful {
            doc: DocId(1),
            app: app(),
        }),
        r.now,
    )
}

fn auto_read_on(r: &mut Rig) {
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .say_all_on_load = true;
}

fn into_chrome(r: &mut Rig) {
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
}

#[test]
fn a_loaded_page_speaks_its_title_and_then_reads_itself() {
    let mut r = rig();
    auto_read_on(&mut r);
    into_chrome(&mut r);
    let _ = r
        .reader
        .handle(ReaderMsg::Doc(DocNotice::Loaded { node: nk(1001) }), r.now);
    let fx = first_publish(&mut r);
    assert_eq!(spoken(&fx), ["browse mode Test page"], "title only");
    let c = chunks(&fx);
    assert!(!c.is_empty(), "the page starts reading: {fx:?}");
    assert!(!c[0].1, "queued behind the title, it does not cut it off");
    assert!(
        c[0].0.contains("heading level 1") && c[0].0.contains("Welcome"),
        "{c:?}"
    );
}

#[test]
fn a_page_that_loads_after_its_first_publish_starts_reading_at_load_complete() {
    let mut r = rig();
    auto_read_on(&mut r);
    into_chrome(&mut r);
    let fx = first_publish(&mut r);
    assert_eq!(spoken(&fx), ["browse mode Test page"]);
    assert!(chunks(&fx).is_empty(), "not loaded yet");
    let fx = r
        .reader
        .handle(ReaderMsg::Doc(DocNotice::Loaded { node: nk(1001) }), r.now);
    assert!(!chunks(&fx).is_empty(), "load-complete starts it: {fx:?}");
}

#[test]
fn a_page_whose_load_complete_never_comes_reads_itself_after_a_moment() {
    let mut r = rig();
    auto_read_on(&mut r);
    into_chrome(&mut r);
    let fx = first_publish(&mut r);
    assert!(
        arms(&fx).len() == 1,
        "the wait is bounded by a timer: {fx:?}"
    );
    r.now += Duration::from_millis(2000);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(!chunks(&fx).is_empty(), "{fx:?}");
}

#[test]
fn a_key_before_load_complete_cancels_the_auto_read() {
    let mut r = rig();
    auto_read_on(&mut r);
    into_chrome(&mut r);
    let _ = first_publish(&mut r);
    let _ = r.key(CoreCmd::BrowseCursorNextLine);
    let fx = r
        .reader
        .handle(ReaderMsg::Doc(DocNotice::Loaded { node: nk(1001) }), r.now);
    assert!(chunks(&fx).is_empty(), "the user already took over: {fx:?}");
    r.now += Duration::from_millis(3000);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(chunks(&fx).is_empty(), "{fx:?}");
}

#[test]
fn auto_read_can_be_switched_off_and_then_the_first_line_is_spoken_as_before() {
    let mut r = rig();
    into_chrome(&mut r);
    let _ = r
        .reader
        .handle(ReaderMsg::Doc(DocNotice::Loaded { node: nk(1001) }), r.now);
    let fx = first_publish(&mut r);
    assert_eq!(
        spoken(&fx),
        ["browse mode Test page heading level 1 Welcome"]
    );
    assert!(chunks(&fx).is_empty());
}

// ---- re-review: timers (N1) and the Firefox typing path (N5) -------------------------------

fn type_a(r: &mut Rig) -> ReaderEffects {
    r.now += Duration::from_millis(50);
    let ev = KeyEvent {
        keycode: 38,
        keysym: 0x61,
        unichar: 'a' as u32,
        modifiers: Modifiers::empty(),
        pressed: true,
    };
    r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: ev,
            class: KeyClass::PassToApp,
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch: Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    )
}

fn arms(fx: &ReaderEffects) -> Vec<Instant> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::ArmTimer(t) = e {
                Some(*t)
            } else {
                None
            }
        })
        .collect()
}

/// N5: the real Firefox path. The app counts UTF-16 units; the caret layer follows them as
/// they are (M3b), owns the typed key and speaks the letter once.
#[test]
fn a_firefox_field_is_echoed_once_by_the_caret_layer() {
    let mut r = rig();
    r.reader
        .dir
        .set_text_unit(app(), gorca_model::TextUnit::Utf16Bom);
    r.focus(1014);
    assert!(
        r.reader.text.caret.tracked().is_some(),
        "the caret layer tracks the field"
    );
    let fx = type_a(&mut r);
    assert_eq!(spoken(&fx), ["a"]);
}

/// N1: a timer that fires for another subsystem before a settling focus is due must arm the
/// focus deadline again.
#[test]
fn an_early_timer_keeps_the_focus_settle_deadline_armed() {
    let mut r = rig();
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(4000, Role::MenuItem, "Open", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(1006);
    let fx = r.focus(4000);
    let due = arms(&fx);
    assert!(spoken(&fx).is_empty() && !due.is_empty());
    let early = r.now + Duration::from_millis(5);
    let fx = r.reader.handle(ReaderMsg::Timer, early);
    assert!(spoken(&fx).is_empty());
    let rearm = arms(&fx);
    let settle = *due.iter().min().unwrap_or(&r.now);
    assert!(
        rearm.contains(&settle),
        "the settle deadline {due:?} was not armed again: {rearm:?}"
    );
    let fx = r.reader.handle(ReaderMsg::Timer, settle);
    assert!(
        spoken(&fx).iter().any(|s| s.contains("Open menu item")),
        "{:?}",
        spoken(&fx)
    );
}

/// N1, end to end in the Reader: Down arms the scroll debounce (150 ms); a menu opens inside
/// that window; the debounce timer fires first; the menu item is still spoken.
#[test]
fn a_menu_opened_within_the_scroll_debounce_is_spoken() {
    let mut r = rig();
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(4000, Role::MenuItem, "Open", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(1006);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    let scroll = arms(&fx);
    assert!(!scroll.is_empty(), "Down arms the scroll debounce");
    let fx = r.focus(4000);
    let settle = arms(&fx);
    assert!(!settle.is_empty());
    // The runtime wakes the Reader for the earlier deadline first.
    let first = *scroll.iter().chain(settle.iter()).min().unwrap_or(&r.now);
    let fx = r.reader.handle(ReaderMsg::Timer, first);
    let mut said = spoken(&fx);
    for t in arms(&fx) {
        said.extend(spoken(&r.reader.handle(ReaderMsg::Timer, t)));
    }
    assert!(
        said.iter().any(|s| s.contains("Open")),
        "the menu item was never spoken: {said:?}"
    );
}

/// N1: the same for the browse `Loading` grace.
#[test]
fn a_known_non_field_focus_in_the_document_is_browsed_without_waiting_out_the_grace() {
    let mut r = rig();
    // In the mirror (so its snapshot is known and not a field) but not in the document join.
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(3001, Role::Link, "late", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(3001);
    assert!(matches!(r.mode(), WebMode::Loading { known: true, .. }));
    let early = r.now + Duration::from_millis(100);
    // The document says the focus is in it, the focus is known not to be a field and the mirror
    // does not hold it: browse mode starts at once, not after the grace.
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::InDocument {
            focus: nk(3001),
            doc: DocId(1),
        }),
        early,
    );
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "a known non-field focus in the document is browsed without waiting out the grace, got {:?}",
        r.mode()
    );
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
}

/// `browse.mode_default = "focus"`: a document that becomes browsable enters sticky focus
/// mode and keeps the focused node (ADR-0016 DL-1, PE-7).
#[test]
fn mode_default_focus_applies_when_the_document_becomes_browsable() {
    let mut r = rig();
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .mode_default = gorca_config::ModeDefault::Focus;
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(3001, Role::Link, "late", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(3001);
    assert!(matches!(r.mode(), WebMode::Loading { known: true, .. }));
    let early = r.now + Duration::from_millis(100);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::InDocument {
            focus: nk(3001),
            doc: DocId(1),
        }),
        early,
    );
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Manual,
                ..
            }
        ),
        "mode_default focus is sticky focus mode, got {:?}",
        r.mode()
    );
}

/// `browse.mode_default = "focus"` also applies when the focus first enters a built document.
#[test]
fn mode_default_focus_applies_when_focus_enters_a_document() {
    let mut r = rig();
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .mode_default = gorca_config::ModeDefault::Focus;
    r.focus(1006);
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Manual,
                ..
            }
        ),
        "mode_default focus is sticky focus mode, got {:?}",
        r.mode()
    );
}

/// A page load adopted while its application has the focus starts in the default mode too.
#[test]
fn mode_default_focus_applies_when_a_page_is_adopted_from_inactive() {
    let mut r = rig();
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .mode_default = gorca_config::ModeDefault::Focus;
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::FirstUseful {
            doc: DocId(1),
            app: app(),
        }),
        r.now,
    );
    assert!(
        matches!(
            r.mode(),
            WebMode::Focus {
                cause: FocusCause::Manual,
                ..
            }
        ),
        "adopted document starts in mode_default focus, got {:?}",
        r.mode()
    );
}

// ---- re-review N2: a focus whose fetch fails is never silent -------------------------------

fn fetch_epoch(fx: &ReaderEffects) -> Option<Epoch> {
    fx.iter().find_map(|e| {
        if let ReaderEffect::Fetch { epoch, .. } = e {
            Some(*epoch)
        } else {
            None
        }
    })
}

fn failed_reply(node: NodeKey, epoch: Epoch) -> ReaderMsg {
    ReaderMsg::Reply(crate::QueryReply {
        node,
        epoch,
        kind: crate::FetchKind::Focus,
        result: Err(gorca_connector_api::BackendError::Timeout),
    })
}

#[test]
fn a_web_focus_whose_fetch_times_out_is_spoken_from_the_document_mirror() {
    let mut r = rig();
    // 1009 is in the document join but not in the B-1 mirror: the focus needs a fetch.
    let fx = r.focus(1009);
    let epoch = fetch_epoch(&fx).expect("a focus fetch");
    let fx = r.reader.handle(failed_reply(nk(1009), epoch), r.now);
    let said = spoken(&fx);
    assert!(!said.is_empty(), "the focus stayed silent");
    assert!(said.iter().any(|s| s.contains("heading")), "{said:?}");
}

#[test]
fn a_native_focus_whose_fetch_fails_is_retried_once_and_then_says_unknown() {
    let mut r = rig();
    // 7777 is nowhere: not in the mirror and not in a document.
    let fx = r.focus(7777);
    let epoch = fetch_epoch(&fx).expect("a focus fetch");
    let fx = r.reader.handle(failed_reply(nk(7777), epoch), r.now);
    assert!(fetch_epoch(&fx).is_some(), "one more try");
    assert!(spoken(&fx).is_empty());
    let fx = r.reader.handle(failed_reply(nk(7777), epoch), r.now);
    assert_eq!(spoken(&fx), ["unknown"]);
}

// ---- M7b: Escape passes through an open popup ------------------------------------------------

fn last_grab(fx: &ReaderEffects) -> Option<gorca_input_api::GrabSet> {
    fx.iter().rev().find_map(|e| {
        if let ReaderEffect::SetGrabSet(g) = e {
            Some(g.clone())
        } else {
            None
        }
    })
}

/// The field changes its `expanded` state in the page and the mirror says so.
fn set_expanded(r: &mut Rig, on: bool) -> ReaderEffects {
    let mut edit = src(14, Role::TextEntry, Some(1014));
    edit.states |= StateSet::FOCUSABLE | StateSet::EDITABLE;
    if on {
        edit.states |= StateSet::EXPANDED;
    }
    r.tr.apply(&mut r.writer, vec![DocDelta::Upsert(vec![edit])])
        .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 9,
        }),
        r.now,
    )
}

#[test]
fn escape_belongs_to_the_page_while_the_field_has_a_popup_open() {
    let mut r = rig();
    let fx = r.focus(1014);
    assert!(last_grab(&fx).is_some_and(|g| g.contains(0xff1b, Modifiers::empty())));
    // The drop-down opens: Escape is released so the page can close it.
    let fx = set_expanded(&mut r, true);
    let g = last_grab(&fx).expect("the grab set is republished");
    assert!(
        !g.contains(0xff1b, Modifiers::empty()),
        "Escape is the page's now"
    );
    assert!(
        matches!(r.mode(), WebMode::Focus { .. }),
        "still focus mode"
    );
    // It closes: the next Escape returns to browse mode.
    let fx = set_expanded(&mut r, false);
    let g = last_grab(&fx).expect("the grab set is republished");
    assert!(g.contains(0xff1b, Modifiers::empty()));
    let fx = r.key(CoreCmd::BrowseEscape);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert!(spoken(&fx)[0].starts_with("browse mode"));
}

#[test]
fn a_field_that_is_open_when_it_gets_the_focus_does_not_grab_escape() {
    let mut r = rig();
    // The field is expanded before the focus arrives.
    let _ = set_expanded(&mut r, true);
    let fx = r.focus(1014);
    assert!(matches!(r.mode(), WebMode::Focus { .. }));
    let g = last_grab(&fx).expect("a grab set for the transition");
    assert!(!g.contains(0xff1b, Modifiers::empty()));
}

// ---- M7b: frame and article quick navigation ---------------------------------------------------

#[test]
fn quick_navigation_finds_articles_and_frames_and_names_them() {
    let mut r = rig();
    r.focus(1002);
    let mut article = block(src(20, Role::Paragraph, None));
    article.attrs.push((web_attrs::TAG, Arc::from("article")));
    article
        .attrs
        .push((web_attrs::XML_ROLES, Arc::from("article")));
    let mut frame = block(src(30, Role::DocumentWeb, None));
    frame.name = Some(Arc::from("Ad frame"));
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![
                article,
                run(21, "An article text"),
                frame,
                run(31, "Inside the frame"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 20, 30]),
            kids(20, &[21]),
            kids(30, &[31]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    let fx = r.key(CoreCmd::QuicknavNextArticle);
    assert_eq!(spoken(&fx), ["article An article text"]);
    let fx = r.key(CoreCmd::QuicknavNextArticle);
    assert_eq!(spoken(&fx), ["no next article"]);
    let fx = r.key(CoreCmd::QuicknavNextFrame);
    assert_eq!(spoken(&fx), ["frame Ad frame Inside the frame"]);
    let fx = r.key(CoreCmd::QuicknavNextFrame);
    assert_eq!(spoken(&fx), ["no next frame"]);
    let fx = r.key(CoreCmd::QuicknavPrevArticle);
    assert_eq!(spoken(&fx), ["article An article text"]);
    let fx = r.key(CoreCmd::QuicknavPrevFrame);
    assert_eq!(spoken(&fx), ["no previous frame"]);
}

/// A frame document (a nested `DocumentWeb`, local 1030) joined to the page of the rig.
fn with_frame(r: &mut Rig) {
    r.focus(1002);
    let mut frame = block(src(30, Role::DocumentWeb, Some(1030)));
    frame.name = Some(Arc::from("Ad frame"));
    let out =
        r.tr.apply(
            &mut r.writer,
            vec![
                DocDelta::Upsert(vec![frame, run(31, "Inside the frame")]),
                kids(1, &[2, 4, 9, 11, 13, 30]),
                kids(30, &[31]),
                DocDelta::Settled { batch: 2 },
            ],
        )
        .unwrap();
    r.writer.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(1), id),
        );
    }
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(
                1030,
                Role::DocumentWeb,
                "Ad frame",
                StateSet::FOCUSABLE,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
}

#[test]
fn a_frame_document_on_the_way_to_its_content_stays_silent() {
    // Chromium focuses the frame's document, then the link inside it: one announcement.
    let mut r = rig();
    with_frame(&mut r);
    let fx = r.focus(1030);
    assert!(
        spoken(&fx).is_empty(),
        "the frame stop is deferred: {:?}",
        spoken(&fx)
    );
    let fx = r.focus(1006);
    assert_eq!(spoken(&fx), ["the docs link"]);
    r.now += Duration::from_millis(400);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(
        spoken(&fx).is_empty(),
        "the deferred frame speech is cancelled: {:?}",
        spoken(&fx)
    );
}

#[test]
fn a_tab_stop_on_a_frame_document_is_announced_when_nothing_follows() {
    // Firefox stops Tab on the frame document itself: the stop speaks the frame (L-1).
    let mut r = rig();
    with_frame(&mut r);
    let fx = r.focus(1030);
    assert!(spoken(&fx).is_empty());
    r.now += Duration::from_millis(400);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    let said = spoken(&fx);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("Ad frame"),
        "the frame title is spoken: {said:?}"
    );
}

#[test]
fn the_load_complete_of_another_document_does_not_start_the_read() {
    // Review F-8: an iframe (or another tab) of the same browser finished loading a moment
    // ago; the page that is still loading must wait for its own load-complete.
    let mut r = rig();
    auto_read_on(&mut r);
    into_chrome(&mut r);
    let _ = r
        .reader
        .handle(ReaderMsg::Doc(DocNotice::Loaded { node: nk(7777) }), r.now);
    let fx = first_publish(&mut r);
    assert_eq!(spoken(&fx), ["browse mode Test page"]);
    assert!(
        chunks(&fx).is_empty(),
        "another document's load-complete read this page: {fx:?}"
    );
}

// ---- M8: containers, selection, single-letter toggle, out-of announcements -------------------

/// The page with a two-item list between "Details" and "Last line".
fn with_list(r: &mut Rig) {
    r.focus(1002);
    let list = block(src(40, Role::List, None));
    let li1 = block(src(41, Role::ListItem, None));
    let li2 = block(src(43, Role::ListItem, None));
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![list, li1, run(42, "One"), li2, run(44, "Two")]),
            kids(1, &[2, 4, 9, 40, 11, 13]),
            kids(40, &[41, 43]),
            kids(41, &[42]),
            kids(43, &[44]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
}

#[test]
fn comma_jumps_past_the_end_of_the_container_and_shift_comma_back_to_its_start() {
    let mut r = rig();
    with_list(&mut r);
    // Outside any container.
    let fx = r.key(CoreCmd::BrowseContainerEnd);
    assert_eq!(spoken(&fx), ["Not in a container"]);
    let fx = r.key(CoreCmd::QuicknavNextList);
    assert_eq!(spoken(&fx)[0], "list with 2 items One");
    // Past the end: the line after the list, and the exit is announced.
    let fx = r.key(CoreCmd::BrowseContainerEnd);
    assert_eq!(spoken(&fx), ["out of list Last line"]);
    // Back inside, then to the start of the list.
    let _ = r.key(CoreCmd::QuicknavPrevList);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert_eq!(spoken(&fx), ["Two"]);
    let fx = r.key(CoreCmd::BrowseContainerStart);
    assert_eq!(spoken(&fx), ["One"], "already inside: not announced again");
}

#[test]
fn single_letter_navigation_toggles_and_releases_the_bare_keys() {
    let mut r = rig();
    r.focus(1002);
    let h = Chord {
        keysym: 0x68,
        modifiers: Modifiers::empty(),
    };
    let down = Chord {
        keysym: 0xff54,
        modifiers: Modifiers::empty(),
    };
    r.reader.keys.letters = vec![h];
    r.reader.keys.quick_nav = vec![h, down];
    let fx = r.key(CoreCmd::BrowseSingleLetterToggle);
    assert_eq!(spoken(&fx), ["single letter navigation off"]);
    let g = last_grab(&fx).expect("the grab set is republished");
    assert!(!g.contains(0x68, Modifiers::empty()), "H goes to the page");
    assert!(g.contains(0xff54, Modifiers::empty()), "Down stays ours");
    let fx = r.key(CoreCmd::BrowseSingleLetterToggle);
    assert_eq!(spoken(&fx), ["single letter navigation on"]);
    let g = last_grab(&fx).expect("the grab set is republished");
    assert!(g.contains(0x68, Modifiers::empty()));
}

#[test]
fn shift_arrows_select_and_unselect_and_a_plain_move_clears() {
    let mut r = rig();
    r.focus(1002);
    let fx = r.key(CoreCmd::BrowseSelectNextChar);
    assert_eq!(spoken(&fx), ["W selected"]);
    let fx = r.key(CoreCmd::BrowseSelectNextChar);
    assert_eq!(spoken(&fx), ["e selected"]);
    let fx = r.key(CoreCmd::BrowseSelectPrevChar);
    assert_eq!(spoken(&fx), ["e unselected"]);
    assert!(r.reader.web.as_ref().is_some_and(|w| w.sel.is_some()));
    let _ = r.key(CoreCmd::BrowseCursorNextChar);
    assert!(r.reader.web.as_ref().is_some_and(|w| w.sel.is_none()));
    let fx = r.key(CoreCmd::BrowseSelectAll);
    assert_eq!(spoken(&fx), ["all selected"]);
}

#[test]
fn a_field_that_gets_the_focus_with_its_help_text_is_not_mistaken_for_a_dialog() {
    // The dialog lead is by node: a focus in the same document without a dialog says nothing.
    let mut r = rig();
    r.focus(1002);
    let fx = r.focus(1014);
    assert!(!spoken(&fx).iter().any(|s| s.contains("dialog")));
}

// ---- review round 1: H-1 (D-2 Tab) and M-5 (native selection) ---------------------------------

fn tab_chord() -> Chord {
    Chord {
        keysym: 0xff09,
        modifiers: Modifiers::empty(),
    }
}

fn shift_tab_chord() -> Chord {
    Chord {
        keysym: 0xfe20,
        modifiers: Modifiers::SHIFT,
    }
}

/// A rig whose document root is FOCUSABLE as Gecko reports it and whose keys know the Tab chords.
fn tab_rig() -> Rig {
    let mut r = rig();
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Test page"));
    body.states |= StateSet::FOCUSABLE;
    r.tr.apply(
        &mut r.writer,
        vec![DocDelta::Upsert(vec![body]), DocDelta::Settled { batch: 2 }],
    )
    .unwrap();
    r.writer.publish();
    r.reader.keys.quick_nav = vec![tab_chord(), shift_tab_chord()];
    r.reader.keys.tab_next = vec![tab_chord()];
    r.reader.keys.tab_prev = vec![shift_tab_chord()];
    // The S0 selection-mirroring tests keep the native model explicit; the default and the
    // virtual copy are covered by their own S-9a tests.
    if let Some(b) = r.reader.web.as_mut() {
        b.model = SelectionModel::Native;
    }
    r
}

fn acts(fx: &ReaderEffects) -> Vec<(DocAction, DocNodeId)> {
    effects_web(fx)
        .iter()
        .filter_map(|w| match w {
            WebEffect::Act { node, act, .. } | WebEffect::Select { node, act, .. } => {
                Some((act.clone(), *node))
            }
            WebEffect::Ensure { .. }
            | WebEffect::Activity { .. }
            | WebEffect::ProbeActions { .. }
            | WebEffect::SecretWindow { .. }
            | WebEffect::Relatch { .. }
            | WebEffect::Label { .. } => None,
        })
        .collect()
}

fn last_grabs(fx: &ReaderEffects) -> Option<gorca_input_api::GrabSet> {
    fx.iter().rev().find_map(|e| {
        if let ReaderEffect::SetGrabSet(g) = e {
            Some(g.clone())
        } else {
            None
        }
    })
}

/// Let the debounced cursor timers run (scroll, tab availability).
fn settle(r: &mut Rig) -> ReaderEffects {
    r.now += Duration::from_millis(300);
    r.reader.handle(ReaderMsg::Timer, r.now)
}

#[test]
fn reading_never_sets_a_page_caret_or_moves_focus() {
    // H-1: the caret-follow substitute is gone: Down, K and the timers send only scrolls.
    let mut r = tab_rig();
    r.focus(1002);
    let mut all = acts(&settle(&mut r));
    for cmd in [
        CoreCmd::BrowseCursorNextLine,
        CoreCmd::QuicknavNextLink,
        CoreCmd::BrowseCursorNextLine,
        CoreCmd::BrowseCursorNextChar,
    ] {
        let fx = r.key(cmd);
        all.extend(acts(&fx));
        all.extend(acts(&settle(&mut r)));
    }
    assert!(!all.is_empty(), "the scrolls still go out");
    assert!(
        all.iter()
            .all(|(a, _)| matches!(a, DocAction::ScrollIntoView | DocAction::ScrollToOffset(_))),
        "reading only scrolls: {all:?}"
    );
}

#[test]
fn tab_focuses_the_next_focusable_after_the_cursor_and_shift_tab_the_previous() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    let link = r.join.get(nk(1006)).unwrap().1;
    let edit = r.join.get(nk(1014)).unwrap().1;
    // From the heading: the link comes first, never the document root.
    let fx = r.key(CoreCmd::BrowseTabNext);
    assert_eq!(acts(&fx), [(DocAction::Focus, link)]);
    // The cursor moves with a plain read to the last line: the edit is next.
    for _ in 0..3 {
        r.key(CoreCmd::BrowseCursorNextLine);
    }
    let fx = r.key(CoreCmd::BrowseTabNext);
    assert_eq!(acts(&fx), [(DocAction::Focus, edit)]);
    // Shift+Tab from the same place goes back to the link, never to the document.
    let fx = r.key(CoreCmd::BrowseTabPrev);
    assert_eq!(acts(&fx), [(DocAction::Focus, link)]);
}

#[test]
fn tab_is_grabbed_only_in_the_directions_that_have_a_target() {
    let mut r = tab_rig();
    let fx = r.focus(1002);
    let g = last_grabs(&fx).expect("browse mode sets the grabs");
    assert!(
        g.contains(0xff09, Modifiers::empty()),
        "a target after the heading"
    );
    assert!(
        !g.contains(0xfe20, Modifiers::SHIFT),
        "nothing focusable before the heading: Shift+Tab goes to the page"
    );
    // Past the last focusable (the edit): Tab is released, Shift+Tab comes back.
    for _ in 0..6 {
        r.key(CoreCmd::BrowseCursorNextLine);
    }
    let fx = settle(&mut r);
    let g = last_grabs(&fx).expect("the grab set follows the cursor");
    assert!(!g.contains(0xff09, Modifiers::empty()));
    assert!(g.contains(0xfe20, Modifiers::SHIFT));
    // A grab that went stale says so instead of staying silent.
    let fx = r.key(CoreCmd::BrowseTabNext);
    assert!(acts(&fx).is_empty());
    assert_eq!(spoken(&fx), ["no next focusable element"]);
}

/// The first `SetSelection` the effects carry: its exact spans as `(range)` per container.
fn selections(fx: &ReaderEffects) -> Vec<gorca_model::SelectionSpec<DocNodeId>> {
    acts(fx)
        .into_iter()
        .filter_map(|(a, _)| match a {
            DocAction::SetSelection(spec) => Some(spec),
            DocAction::Focus
            | DocAction::Click
            | DocAction::ClickAnnounced { .. }
            | DocAction::Invoke(_)
            | DocAction::Activate(_)
            | DocAction::ReleaseField
            | DocAction::ScrollIntoView
            | DocAction::ScrollToOffset(_)
            | DocAction::SetCaret(_)
            | DocAction::SetSourceSelection(_)
            | DocAction::ClearSelection => None,
        })
        .collect()
}

fn cleared(fx: &ReaderEffects) -> bool {
    acts(fx)
        .iter()
        .any(|(a, _)| matches!(a, DocAction::ClearSelection))
}

#[test]
fn the_page_selection_follows_the_virtual_one_so_the_browsers_ctrl_c_copies_it() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::BrowseCursorTop);
    // A held Shift+Right sets the page selection once, after the debounce.
    let mut early = Vec::new();
    for _ in 0..3 {
        early.extend(selections(&r.key(CoreCmd::BrowseSelectNextChar)));
    }
    assert!(early.is_empty(), "nothing before the debounce: {early:?}");
    let sel = selections(&settle(&mut r));
    assert_eq!(sel.len(), 1, "{sel:?}");
    assert_eq!(sel[0].spans.len(), 1);
    assert_eq!(sel[0].spans[0].range, 0..3, "Wel");
    // A plain move drops the virtual range, so the page's selection is cleared.
    r.key(CoreCmd::BrowseCursorNextLine);
    assert!(cleared(&settle(&mut r)), "no stale page selection");
    // gorca+Shift+F10 switches to the virtual selection: the page is left alone.
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    assert_eq!(spoken(&fx), ["virtual selection"]);
    r.key(CoreCmd::BrowseCursorTop);
    r.key(CoreCmd::BrowseSelectNextChar);
    assert!(selections(&settle(&mut r)).is_empty());
    // Back to the page selection: the document is probed first, and "page selection" is said
    // only when the probe succeeds (S-4).
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    assert!(
        spoken(&fx).is_empty(),
        "nothing is claimed before the probe answers"
    );
    let req = last_select_req(&fx).expect("a probe");
    let fx = r
        .reader
        .handle(selection_done(req, SelOutcome::Done), r.now);
    assert_eq!(spoken(&fx), ["native selection"]);
}

fn control_down(r: &mut Rig) -> ReaderEffects {
    let ev = KeyEvent {
        keycode: 37,
        keysym: 0xffe3,
        unichar: 0,
        modifiers: Modifiers::CONTROL,
        pressed: true,
    };
    r.reader.handle(
        ReaderMsg::Key(KeyIntent {
            event: ev,
            class: KeyClass::PassToApp,
            kind: PressKind::Press,
            repeat: 1,
            chord: None,
            at: r.now,
            epoch: Epoch(r.epoch.current().0 + 1),
        }),
        r.now,
    )
}

fn released(fx: &ReaderEffects) -> bool {
    acts(fx)
        .iter()
        .any(|(a, _)| matches!(a, DocAction::ReleaseField))
}

#[test]
fn the_field_is_released_only_when_control_goes_down_with_a_selection_outside_it() {
    let mut r = tab_rig();
    // The user was in the name field and left focus mode with Escape: the page focus stays there.
    r.focus(1014);
    r.key(CoreCmd::BrowseEscape);
    r.key(CoreCmd::BrowseCursorTop);
    // Control with no selection does nothing.
    assert!(!released(&control_down(&mut r)));
    // Plain selection moves (the mirror included) never touch the field's focus.
    let mut fx = Vec::new();
    for _ in 0..3 {
        fx.push(r.key(CoreCmd::BrowseSelectNextChar));
    }
    fx.push(settle(&mut r));
    assert!(!fx.iter().any(released), "no blur on selection moves");
    assert!(!selections(fx.last().expect("settled")).is_empty());
    // Control down with a selection outside the field: release it, once the browser could copy.
    let fx = control_down(&mut r);
    assert!(released(&fx), "{:?}", acts(&fx));
}

#[test]
fn control_does_not_release_a_field_that_holds_the_selection_or_a_non_field_focus() {
    let mut r = tab_rig();
    r.focus(1006);
    r.key(CoreCmd::BrowseCursorTop);
    r.key(CoreCmd::BrowseSelectNextChar);
    settle(&mut r);
    assert!(!released(&control_down(&mut r)), "the focus is on a link");
}

fn last_select_req(fx: &ReaderEffects) -> Option<u32> {
    effects_web(fx).into_iter().rev().find_map(|w| match w {
        WebEffect::Select { req, .. } => Some(req),
        WebEffect::Ensure { .. }
        | WebEffect::Activity { .. }
        | WebEffect::ProbeActions { .. }
        | WebEffect::SecretWindow { .. }
        | WebEffect::Relatch { .. }
        | WebEffect::Label { .. }
        | WebEffect::Act { .. } => None,
    })
}

fn selection_done(req: u32, outcome: SelOutcome) -> ReaderMsg {
    ReaderMsg::Doc(DocNotice::SelectionDone {
        doc: DocId(1),
        req,
        outcome,
    })
}

#[test]
fn a_document_that_cannot_select_keeps_the_virtual_selection_and_says_so() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::BrowseNativeSelectionToggle);
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    let req = last_select_req(&fx).expect("a probe");
    let fx = r
        .reader
        .handle(selection_done(req, SelOutcome::NotSupported), r.now);
    assert_eq!(spoken(&fx), ["native selection not available here"]);
    // Still virtual: a selection writes nothing to the page.
    r.key(CoreCmd::BrowseCursorTop);
    r.key(CoreCmd::BrowseSelectNextChar);
    assert!(selections(&settle(&mut r)).is_empty());
}

#[test]
fn a_mirror_that_fails_is_known_and_a_stale_answer_is_ignored() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::BrowseCursorTop);
    r.key(CoreCmd::BrowseSelectNextChar);
    let fx = settle(&mut r);
    let req = last_select_req(&fx).expect("a mirror request");
    // An answer for an older request changes nothing.
    let stale = r.reader.handle(
        selection_done(req.wrapping_sub(1), SelOutcome::Failed),
        r.now,
    );
    assert!(spoken(&stale).is_empty());
    let fx = r
        .reader
        .handle(selection_done(req, SelOutcome::Failed), r.now);
    assert_eq!(spoken(&fx), ["native selection not set"]);
}

#[test]
fn select_all_mirrors_the_whole_text_and_never_a_clipboard_write() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::BrowseSelectAll);
    let sel = selections(&settle(&mut r));
    assert_eq!(sel.len(), 1);
    // The whole text is whole blocks at both ends: one range on the document, from the heading
    // through the last paragraph (an end that names a child includes it).
    let spans = &sel[0].spans;
    assert_eq!(spans.len(), 1, "{spans:?}");
    assert_eq!(spans[0].range, 0..4);
}

#[test]
fn shift_end_and_select_all_include_the_last_character_and_shift_left_takes_back_one() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::BrowseCursorTop);
    // Shift+End selects the whole first line, "Welcome": the last character is inside.
    let fx = r.key(CoreCmd::BrowseSelectLineEnd);
    assert!(
        spoken(&fx).iter().any(|s| s.contains("Welcome")),
        "{:?}",
        spoken(&fx)
    );
    let sel = selections(&settle(&mut r));
    assert_eq!(sel[0].spans[0].range, 0..7, "Welcome");
    // Shift+Left takes back exactly the last character.
    r.key(CoreCmd::BrowseSelectPrevChar);
    let sel = selections(&settle(&mut r));
    assert_eq!(sel[0].spans[0].range, 0..6, "Welcom");
    // Ctrl+A, then Shift+Left: the whole text minus the last character.
    r.key(CoreCmd::BrowseSelectAll);
    settle(&mut r);
    let len = r
        .docs
        .get(DocId(1))
        .expect("document")
        .read
        .with(gorca_doc::web::WebDoc::text_len);
    let sel = |r: &Rig| r.reader.web.as_ref().and_then(|b| b.sel);
    assert_eq!(
        sel(&r),
        Some((0, len)),
        "the whole text, last character included"
    );
    r.key(CoreCmd::BrowseSelectPrevChar);
    assert_eq!(sel(&r), Some((0, len - 1)), "one character less");
}

/// The text a plan selects, read back from the mirror the way the browser would join it.
fn plan_of(
    r: &Rig,
    from_text: &str,
    from_local: u32,
    to_text: &str,
    to_local: u32,
) -> super::selmirror::Plan {
    r.docs.get(DocId(1)).expect("document").read.with(|d| {
        let find = |t: &str| {
            d.preorder()
                .find(|id| d.node(*id).is_some_and(|v| v.text == Some(t)))
                .expect(t)
        };
        let lo = d.offset_of(find(from_text)).expect("offset") + from_local;
        let hi = d.offset_of(find(to_text)).expect("offset") + to_local;
        super::selmirror::plan(d, lo, hi).expect("a plan")
    })
}

fn ranges(p: &super::selmirror::Plan) -> Vec<std::ops::Range<u32>> {
    p.spans.iter().map(|s| s.range.clone()).collect()
}

#[test]
fn a_range_inside_one_container_is_one_exact_span_across_a_link() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    // "ead the docs n" of "Read " + link("the docs") + " now.": hypertext "Read \u{fffc} now."
    let p = plan_of(&r, "Read ", 1, " now.", 3);
    assert_eq!(ranges(&p), vec![1..9]);
    assert_eq!(p.snap.range, 1..9);
}

#[test]
fn a_range_across_blocks_is_exact_legs_and_has_a_rounded_out_alternative() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    // From "lcome" of the heading to "Read" of the paragraph: tail, head.
    let p = plan_of(&r, "Welcome", 2, "Read ", 3);
    assert_eq!(ranges(&p), vec![2..7, 0..3]);
    // The alternative is one range on the document, whole children at the nested ends.
    assert_eq!(p.snap.range, 0..2);
    assert!(p.snap.end_on_child);
    // To "Last" of the last paragraph: the blocks between ride in one range.
    let p = plan_of(&r, "Welcome", 2, "Last line", 4);
    assert_eq!(ranges(&p), vec![2..7, 1..3, 0..4]);
}

#[test]
fn a_range_that_ends_at_a_link_says_so_and_a_space_before_it_can_be_left_out() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    // "Read " is followed by the link: the span is exact (0..5) and tells the source that a
    // child follows and that the last character is white space; the source decides.
    let p = plan_of(&r, "Read ", 0, "Read ", 5);
    assert_eq!(ranges(&p), vec![0..5]);
    // A caller that must not start in the first leaf's container plans again from its end.
    let at = r.docs.get(DocId(1)).expect("document").read.with(|d| {
        let id = d
            .preorder()
            .find(|id| d.node(*id).is_some_and(|v| v.text == Some("Read ")))
            .expect("run");
        d.offset_of(id).expect("offset")
    });
    assert_eq!(p.first_end, at + 5);
    assert!(p.spans[0].child_follows && p.spans[0].trim_ws && !p.spans[0].end_on_child);
}

#[test]
fn a_selection_that_starts_inside_a_link_is_cleared_not_mirrored() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::QuicknavNextLink);
    settle(&mut r);
    r.key(CoreCmd::BrowseSelectNextChar);
    r.key(CoreCmd::BrowseSelectNextChar);
    let fx = settle(&mut r);
    assert!(
        selections(&fx).is_empty(),
        "no selection that would focus the link"
    );
}

// ---- selection mapping vectors (docs/reports/selection-mapping-math.md V2..V8, S-7) ------------

/// A document from nodes and parent -> children edges (ids as in `src`).
fn doc_of(nodes: Vec<SrcNode>, edges: &[(u64, &[u64])]) -> gorca_doc::web::DocRead {
    let (mut w, read) = channel(11);
    let mut tr = Translator::new();
    let mut deltas = vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(nodes),
    ];
    deltas.extend(edges.iter().map(|(p, ks)| kids(*p, ks)));
    deltas.push(DocDelta::Settled { batch: 1 });
    tr.apply(&mut w, deltas).unwrap();
    w.publish();
    read
}

fn root() -> SrcNode {
    block(src(1, Role::DocumentWeb, Some(1001)))
}

/// The flat offset `local` scalars into the first node whose text is `text`, or of the image.
fn flat_at(d: &gorca_doc::web::WebDoc, text: &str, local: u32) -> u32 {
    let id = d
        .preorder()
        .find(|id| {
            d.node(*id).is_some_and(|v| {
                if text.is_empty() {
                    v.role == gorca_model::SemRole::Img
                } else {
                    v.text == Some(text)
                }
            })
        })
        .expect(text);
    let lead = u32::from(d.node(id).is_some_and(|v| {
        v.flags.contains(gorca_doc::web::NodeFlags::BREAK_BEFORE)
            || v.flags.contains(gorca_doc::web::NodeFlags::CELL_SEP)
    }));
    d.offset_of(id).expect("offset") + lead + local
}

#[test]
fn v2_a_range_into_a_link_keeps_the_space_where_two_legs_meet() {
    // "See " + link("link text") + " end": the copy of "See li" must not become "Seeli".
    let read = doc_of(
        vec![
            root(),
            block(src(2, Role::Paragraph, Some(1002))),
            run(3, "See "),
            src(4, Role::Link, Some(1004)),
            run(5, "link text"),
            run(6, " end"),
        ],
        &[(1, &[2]), (2, &[3, 4, 6]), (4, &[5])],
    );
    let p = read.with(|d| {
        super::selmirror::plan(d, flat_at(d, "See ", 0), flat_at(d, "link text", 2)).expect("plan")
    });
    assert_eq!(p.spans.len(), 2, "{:?}", p.spans);
    assert_eq!(p.spans[0].range, 0..4);
    assert!(p.spans[0].child_follows);
    assert!(
        !p.spans[0].trim_ws,
        "the space before the link is real text here"
    );
    assert_eq!(p.spans[1].range, 0..2);
    assert!(
        p.gecko_lossy,
        "Gecko takes the whole link: the source reports it"
    );
}

#[test]
fn v3_a_range_into_a_nested_list_is_the_item_tail_and_the_nested_head_only() {
    let read = doc_of(
        vec![
            root(),
            src(2, Role::List, Some(1002)),
            src(3, Role::ListItem, Some(1003)),
            run(4, "Item"),
            src(5, Role::List, Some(1005)),
            src(6, Role::ListItem, Some(1006)),
            run(7, "nested"),
        ],
        &[(1, &[2]), (2, &[3]), (3, &[4, 5]), (5, &[6]), (6, &[7])],
    );
    let p = read.with(|d| {
        super::selmirror::plan(d, flat_at(d, "Item", 2), flat_at(d, "nested", 3)).expect("plan")
    });
    let r: Vec<_> = p.spans.iter().map(|s| s.range.clone()).collect();
    assert_eq!(r, vec![2..4, 0..3], "no whole sub-list, nothing twice");
    assert!(p.gecko_lossy);
}

#[test]
fn v6_a_range_that_ends_on_an_image_includes_it() {
    let read = doc_of(
        vec![
            root(),
            block(src(2, Role::Paragraph, Some(1002))),
            run(3, "Logo "),
            src(4, Role::Image, Some(1004)),
            block(src(5, Role::Paragraph, Some(1005))),
            run(6, "Next"),
        ],
        &[(1, &[2, 5]), (2, &[3, 4]), (5, &[6])],
    );
    let p = read.with(|d| {
        super::selmirror::plan(d, flat_at(d, "Logo ", 0), flat_at(d, "", 0) + 1).expect("plan")
    });
    assert_eq!(p.spans.len(), 1);
    assert_eq!(p.spans[0].range, 0..6, "five letters and the image");
    assert!(p.spans[0].end_on_object && !p.spans[0].end_on_child);
    // Ending after the image is exact for Gecko (it is not hypertext); at the very end of the
    // container the engine may refuse it, which the plan reports as lossy.
    assert_eq!(crate::browse::selmirror::tests_gecko_end(&p.spans[0]), 6);
    assert!(p.gecko_lossy);
}

#[test]
fn v7_a_range_of_only_an_image_is_planned() {
    let read = doc_of(
        vec![
            root(),
            block(src(2, Role::Paragraph, Some(1002))),
            run(3, "a "),
            src(4, Role::Image, Some(1004)),
            run(5, " b"),
        ],
        &[(1, &[2]), (2, &[3, 4, 5])],
    );
    let p = read.with(|d| {
        let at = flat_at(d, "", 0);
        super::selmirror::plan(d, at, at + 1).expect("plan")
    });
    assert_eq!(p.spans.len(), 1);
    assert_eq!(p.spans[0].range, 2..3);
}

#[test]
fn v8_blink_offsets_are_scalars_and_gecko_offsets_are_utf16() {
    let read = doc_of(
        vec![
            root(),
            block(src(2, Role::Paragraph, Some(1002))),
            run(3, "x\u{1F600}y alpha"),
        ],
        &[(1, &[2]), (2, &[3])],
    );
    let p = read.with(|d| {
        super::selmirror::plan(
            d,
            flat_at(d, "x\u{1F600}y alpha", 4),
            flat_at(d, "x\u{1F600}y alpha", 9),
        )
        .expect("plan")
    });
    assert_eq!(p.spans[0].range, 5..10, "UTF-16: the emoji takes two units");
    assert_eq!(p.spans[0].range_cp, 4..9, "scalars");
    assert_eq!(p.doc_range.start.1, 4);
    assert_eq!(p.doc_range.end.1, 9);
}

#[test]
fn r3_a_range_that_grows_into_a_link_does_not_start_a_leg_inside_the_link() {
    // "• " + link("First link") + " after": Shift+Right x4 from the start ends inside the link.
    let mut link = src(4, Role::Link, Some(1004));
    link.states |= StateSet::FOCUSABLE;
    let read = doc_of(
        vec![
            root(),
            block(src(2, Role::ListItem, Some(1002))),
            run(3, "\u{2022} "),
            link,
            run(5, "First link"),
            run(6, " after"),
        ],
        &[(1, &[2]), (2, &[3, 4, 6]), (4, &[5])],
    );
    let risky = |d: &gorca_doc::web::WebDoc, n: DocNodeId| {
        d.node(n)
            .is_some_and(|v| v.cats.intersects(gorca_doc::web::Cat::FOCUSABLE))
            && Some(n) != d.root()
    };
    let p = read.with(|d| {
        super::selmirror::plan_with(
            d,
            flat_at(d, "\u{2022} ", 0),
            flat_at(d, "First link", 3),
            &risky,
        )
        .expect("plan")
    });
    // The head leg inside the link would focus it: it is left out, the leg before it ends in
    // front of the link (the engine takes the link whole) and the plan says it is lossy.
    assert_eq!(p.spans.len(), 1, "{:?}", p.spans);
    assert_eq!(p.spans[0].range, 0..2);
    assert!(p.spans[0].child_follows && p.gecko_lossy);
}

#[test]
fn s7_text_of_a_password_field_is_never_mirrored_even_when_the_range_starts_inside_it() {
    let read = doc_of(
        vec![
            root(),
            block(src(2, Role::Paragraph, Some(1002))),
            run(3, "pre "),
            src(4, Role::PasswordEntry, Some(1004)),
            run(5, "secret"),
            run(6, " post"),
        ],
        &[(1, &[2]), (2, &[3, 4, 6]), (4, &[5])],
    );
    read.with(|d| {
        // Starting inside the field: nothing.
        assert!(
            super::selmirror::plan(d, flat_at(d, "secret", 1), flat_at(d, " post", 3)).is_none()
        );
        // Spanning it: the range stops before the field.
        let p =
            super::selmirror::plan(d, flat_at(d, "pre ", 0), flat_at(d, " post", 3)).expect("plan");
        assert_eq!(p.spans.last().expect("a span").range.end, 4);
    });
}

#[test]
fn a_selection_starting_in_a_link_is_not_mirrored_because_the_browser_would_focus_it() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    let link_container = r.docs.get(DocId(1)).expect("document").read.with(|d| {
        let run = d
            .preorder()
            .find(|id| d.node(*id).is_some_and(|v| v.text == Some("the docs")))
            .expect("run");
        let lo = d.offset_of(run).expect("offset");
        let p = super::selmirror::plan(d, lo, lo + 3).expect("a plan");
        (p.start_container, d.parent(run))
    });
    assert_eq!(Some(link_container.0), link_container.1);
}

// ---- review round 1: M-4 live speech expires and spends the owner's budget ---------------------

fn live_msg(text: &str, assertive: bool) -> ReaderMsg {
    ReaderMsg::Doc(DocNotice::Live {
        doc: DocId(1),
        msg: crate::doc_actor::live::LiveMsg {
            text: Arc::from(text),
            assertive,
            region: None,
        },
    })
}

fn speak_utts(fx: &ReaderEffects) -> Vec<gorca_model::Utterance> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Speak(s) = e {
                Some(s.utterance.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn live_speech_carries_the_adr_ttl_and_a_flood_spends_only_its_owners_budget() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    let fx = r.reader.handle(live_msg("polite news", false), r.now);
    let u = speak_utts(&fx);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].ttl_secs, 5);
    let fx = r.reader.handle(live_msg("alert news", true), r.now);
    assert_eq!(speak_utts(&fx)[0].ttl_secs, 10);
    // A flood in one instant: the owner's speech bucket (burst 3) lets a few through and holds
    // only the newest of the rest; nothing near the 32-entry speech FIFO is ever produced.
    let mut spoken_now = 0;
    for i in 0..200 {
        let fx = r
            .reader
            .handle(live_msg(&format!("flood {i}"), false), r.now);
        spoken_now += speak_utts(&fx).len();
    }
    assert!(
        spoken_now <= 4,
        "a flood spoke {spoken_now} messages at once"
    );
}

// ---- m8 re-review (round 2) regressions ------------------------------------------------------

fn tab_pair(g: &gorca_input_api::GrabSet) -> (bool, bool) {
    (
        g.contains(0xff09, Modifiers::empty()),
        g.contains(0xfe20, Modifiers::SHIFT),
    )
}

/// The Tab grabs of the newest pushed set, or the last one seen.
fn track(last: &mut Option<gorca_input_api::GrabSet>, fx: &ReaderEffects) {
    if let Some(g) = last_grabs(fx) {
        *last = Some(g);
    }
}

#[test]
fn r2_the_tab_grabs_follow_the_live_targets_after_a_foreign_grab_push() {
    let mut r = tab_rig();
    let mut last = None;
    track(&mut last, &r.focus(1002));
    track(&mut last, &r.key(CoreCmd::BrowseCursorNextLine));
    track(&mut last, &r.key(CoreCmd::BrowseCursorTop));
    track(&mut last, &settle(&mut r));
    assert_eq!(
        tab_pair(last.as_ref().unwrap()),
        (true, false),
        "at the heading"
    );
    track(&mut last, &r.focus(1014)); // focus mode on the edit
    track(&mut last, &r.key(CoreCmd::BrowseEscape)); // browse at the edit: pushed by the mode change
    track(&mut last, &settle(&mut r));
    r.now += Duration::from_secs(5);
    track(&mut last, &r.key(CoreCmd::BrowseCursorTop));
    track(&mut last, &settle(&mut r));
    let g = last.unwrap();
    assert_eq!(
        r.reader.web_tab_targets(),
        (true, false),
        "the live targets at the top"
    );
    assert_eq!(
        tab_pair(&g),
        (true, false),
        "the grabs follow them, not a stale cache"
    );
}

#[test]
fn r4_shift_tab_inside_a_focusable_container_finds_the_link_before_the_cursor() {
    let mut r = tab_rig();
    let mut p = block(src(4, Role::Paragraph, Some(1004)));
    p.states |= StateSet::FOCUSABLE;
    r.tr.apply(
        &mut r.writer,
        vec![DocDelta::Upsert(vec![p]), DocDelta::Settled { batch: 3 }],
    )
    .unwrap();
    r.writer.publish();
    r.focus(1002);
    settle(&mut r);
    r.key(CoreCmd::BrowseCursorNextLine);
    for _ in 0..16 {
        r.key(CoreCmd::BrowseCursorNextChar);
    }
    let link = r.join.get(nk(1006)).unwrap().1;
    let fx = r.key(CoreCmd::BrowseTabPrev);
    assert_eq!(acts(&fx), [(DocAction::Focus, link)], "{:?}", spoken(&fx));
}

#[test]
fn r5_tab_belongs_to_the_browser_after_a_focus_driven_move_and_inside_the_focused_node() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    assert!(r.reader.web_tab_targets().0, "from the heading Tab is ours");
    // The browser focuses the link (our Tab, or its own): the cursor came from a focus change.
    let fx = r.focus(1006);
    assert_eq!(r.reader.web_tab_targets(), (false, false));
    // The grab set follows at once, not at the next scroll timer.
    let g = last_grabs(&fx).expect("the focus move pushes the grab set");
    assert_eq!(tab_pair(&g), (false, false));
    let _ = settle(&mut r);
    // Any cursor move of our own ends it: the cursor is no longer on the focused node.
    r.key(CoreCmd::BrowseCursorNextLine);
    r.key(CoreCmd::BrowseCursorNextLine);
    let _ = settle(&mut r);
    assert_ne!(r.reader.web_tab_targets(), (false, false));
}

#[test]
fn r3_an_alert_waiting_for_the_budget_is_not_replaced_by_polite_news() {
    let mut r = tab_rig();
    r.focus(1002);
    settle(&mut r);
    let mut said = Vec::new();
    for m in ["news 1", "news 2", "news 3"] {
        said.extend(spoken(&r.reader.handle(live_msg(m, false), r.now)));
    }
    r.now += Duration::from_millis(20);
    said.extend(spoken(
        &r.reader
            .handle(live_msg("ALERT payment failed", true), r.now),
    ));
    r.now += Duration::from_millis(20);
    said.extend(spoken(&r.reader.handle(live_msg("news 4", false), r.now)));
    for _ in 0..20 {
        r.now += Duration::from_millis(200);
        said.extend(spoken(&r.reader.handle(ReaderMsg::Timer, r.now)));
    }
    assert!(
        said.iter().any(|s| s.contains("ALERT payment failed")),
        "the alert is spoken: {said:?}"
    );
    assert!(
        said.iter().any(|s| s.contains("news 4")),
        "polite coalescing keeps the newest: {said:?}"
    );
}

#[test]
fn r6_native_selection_toggle_outside_a_web_page_says_it_is_unavailable() {
    let mut r = rig();
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    assert_eq!(
        spoken(&fx),
        ["native selection is only available on web pages"]
    );
}

// ---- degraded state: a web application that is not browsing resolves its focus at a key -----

#[test]
fn a_key_after_a_failed_document_lookup_asks_again_and_the_page_comes_back() {
    let mut r = rig();
    r.focus(1006);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    // The popup closed, the focus is on a node no document knows yet, and the lookup failed:
    // the web layer is inactive and the keys are passed on (the key echo says "enter").
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    assert_eq!(r.mode(), WebMode::Inactive);
    assert_eq!(r.reader.mode(), Mode::Focus);
    // One key is enough to ask again.
    let fx = type_a(&mut r);
    assert!(
        effects_web(&fx)
            .iter()
            .any(|a| matches!(a, WebEffect::Ensure { focus } if *focus == nk(2000))),
        "{fx:?}"
    );
    assert!(matches!(r.mode(), WebMode::Loading { .. }));
    assert_eq!(
        r.reader.web.as_ref().map(|b| b.counters.key_resyncs),
        Some(1)
    );
    // The document answers: browse mode is back.
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::FirstUseful {
            doc: DocId(1),
            app: app(),
        }),
        r.now,
    );
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
}

#[test]
fn a_key_while_the_document_is_still_unknown_asks_for_it_again_at_most_twice_a_second() {
    let mut r = rig();
    r.focus(2000);
    assert!(matches!(r.mode(), WebMode::Loading { .. }));
    let asks = |fx: &ReaderEffects| {
        effects_web(fx)
            .iter()
            .filter(|a| matches!(a, WebEffect::Ensure { focus } if *focus == nk(2000)))
            .count()
    };
    let first = type_a(&mut r);
    assert_eq!(asks(&first), 1, "the lookup is asked again");
    let second = type_a(&mut r);
    assert_eq!(asks(&second), 0, "rate limited");
    r.now += Duration::from_millis(600);
    let third = type_a(&mut r);
    assert_eq!(asks(&third), 1);
}

#[test]
fn a_key_in_a_browsing_page_resolves_nothing() {
    let mut r = rig();
    r.focus(1006);
    type_a(&mut r);
    assert_eq!(
        r.reader.web.as_ref().map(|b| b.counters.key_resyncs),
        Some(0)
    );
}

// ---- tab switches: the page title leads when the focus enters another document ------------------

/// A second copy of the test page (local ids + 2000, titled `title`), registered as document 2.
fn add_second_doc(r: &mut Rig, title: &str) {
    let joins = add_second_doc_unjoined(r, title);
    join_second_doc(r, joins);
}

fn join_second_doc(r: &mut Rig, joins: Vec<(LocalId, DocNodeId)>) {
    for (l, id) in joins {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(2), id),
        );
    }
}

/// The second document, published but not yet joined to the nodes of the focus events.
fn add_second_doc_unjoined(r: &mut Rig, title: &str) -> Vec<(LocalId, DocNodeId)> {
    let mut deltas = page();
    for d in &mut deltas {
        if let DocDelta::Upsert(nodes) = d {
            for n in nodes.iter_mut() {
                n.local = n.local.map(|l| LocalId(l.0 + 2000));
                if n.id == SrcNodeId(1) {
                    n.name = Some(Arc::from(title));
                }
            }
        }
    }
    let (mut writer, read) = channel(9);
    let mut tr = Translator::new();
    let out = tr.apply(&mut writer, deltas).unwrap();
    writer.publish();
    let joins = out.join_add;
    let (ctl_tx, _ctl) = mpsc::channel(16);
    let (ev_tx, _ev) = mpsc::channel(16);
    r.docs.insert(DocHandle {
        doc: DocId(2),
        app: app(),
        root: nk(3001),
        engine: gorca_model::WebEngine::None,
        read,
        ctl: ctl_tx,
        events: ev_tx,
        orphans: Arc::default(),
        repair_flag: Arc::default(),
        timeline: Arc::default(),
    });
    std::mem::forget(writer);
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![
                snap(3006, Role::Link, "the docs", StateSet::FOCUSABLE),
                snap(3002, Role::Heading, "Welcome", StateSet::empty()),
                snap(3001, Role::DocumentWeb, title, StateSet::FOCUSABLE),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    joins
}

#[test]
fn a_tab_switch_onto_a_link_leads_with_the_new_page_title_once() {
    let mut r = rig();
    add_second_doc(&mut r, "Second page");
    r.focus(1006);
    let fx = r.focus(1002);
    assert_eq!(
        spoken(&fx),
        ["Welcome heading level 1"],
        "same document: no title"
    );
    // The browser focuses the link the other tab had focused (no event for the document).
    let fx = r.focus(3006);
    assert_eq!(spoken(&fx), ["Second page the docs link"]);
    let fx = r.focus(3002);
    assert_eq!(
        spoken(&fx),
        ["Welcome heading level 1"],
        "the title leads only once"
    );
    // And back, with the chrome in between: the first page is announced again.
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    let fx = r.focus(1006);
    assert_eq!(spoken(&fx), ["browse mode Test page the docs link"]);
}

#[test]
fn leaving_to_the_chrome_and_returning_to_the_same_page_does_not_repeat_its_title() {
    let mut r = rig();
    r.focus(1006);
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    let fx = r.focus(1006);
    assert!(
        !spoken(&fx).iter().any(|s| s.contains("Test page")),
        "{:?}",
        spoken(&fx)
    );
}

#[test]
fn the_first_visit_of_a_tab_resolves_with_its_title_and_the_focused_node_in_one_piece() {
    let mut r = rig();
    r.focus(1006);
    let joins = add_second_doc_unjoined(&mut r, "Second page");
    // The browser focuses a link in a tab whose document we have not built yet.
    let fx = r.focus(3006);
    assert!(matches!(r.mode(), WebMode::Loading { .. }));
    assert!(!spoken(&fx).iter().any(|s| s.contains("Second page")));
    join_second_doc(&mut r, joins);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::FirstUseful {
            doc: DocId(2),
            app: app(),
        }),
        r.now,
    );
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    let said = spoken(&fx);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("Second page"), "{said:?}");
    assert!(said[0].contains("the docs link"), "{said:?}");
}

fn child_of(parent: u64, mut n: NodeSnapshot) -> Arc<NodeSnapshot> {
    n.set_parent(Some(nk(parent)));
    Arc::new(n)
}

#[test]
fn a_focus_in_the_browsers_own_interface_neither_waits_for_a_document_nor_says_a_mode_word() {
    let mut r = rig();
    // Application > window > toolbar > editable combo box (the address bar), all in the cache.
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![
                (*snap(5000, Role::Application, "Firefox", StateSet::empty()))
                    .clone()
                    .into(),
                child_of(
                    5000,
                    (*snap(5001, Role::Window, "Firefox", StateSet::empty())).clone(),
                ),
                child_of(
                    5001,
                    (*snap(5002, Role::Toolbar, "", StateSet::empty())).clone(),
                ),
                child_of(
                    5002,
                    (*snap(
                        5003,
                        Role::ComboBox,
                        "Search or enter address",
                        StateSet::EDITABLE | StateSet::FOCUSABLE,
                    ))
                    .clone(),
                ),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(1006); // browsing a page first
    let fx = r.focus(5003);
    assert_eq!(r.mode(), WebMode::Inactive);
    assert!(
        !spoken(&fx)
            .iter()
            .any(|s| s.contains("focus mode") || s.contains("browse mode")),
        "{:?}",
        spoken(&fx)
    );
}

#[test]
fn focus_falling_to_the_document_keeps_the_cursor_and_enter_still_clicks_the_item() {
    let mut r = rig();
    r.focus(1006);
    let before = r.mode();
    assert!(matches!(before, WebMode::Browse { .. }));
    // The page re-rendered its list under the focused link: the browser parks the focus on the
    // document. Nothing is announced and the cursor does not go to the top of the page.
    let fx = r.focus(1001);
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
    assert_eq!(r.mode(), before);
    let fx = r.key(CoreCmd::BrowseActivate);
    let acts = effects_web(&fx);
    assert!(
        acts.iter().any(|a| matches!(
            a,
            WebEffect::Act {
                act: DocAction::Activate(act),
                ..
            } if act.intent == gorca_model::ActivateIntent::Primary
        )),
        "{acts:?}"
    );
}

#[test]
fn a_failed_click_is_said_never_silent() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionFailed {
            doc: DocId(1),
            node: nid(5),
            gone: true,
        }),
        r.now,
    );
    assert_eq!(spoken(&fx), ["that item is gone"]);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionFailed {
            doc: DocId(1),
            node: nid(5),
            gone: false,
        }),
        r.now,
    );
    assert_eq!(spoken(&fx), ["can't activate that"]);
    // Another document's failure is not ours to speak.
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionFailed {
            doc: DocId(9),
            node: nid(5),
            gone: true,
        }),
        r.now,
    );
    assert!(spoken(&fx).is_empty());
}

/// The page drops the paragraph (and the link) the cursor is in.
fn drop_cursor_paragraph(r: &mut Rig, rev: u64) {
    r.tr.apply(
        &mut r.writer,
        vec![
            kids(1, &[2, 9, 11, 13]),
            DocDelta::Removed(vec![
                SrcNodeId(4),
                SrcNodeId(5),
                SrcNodeId(6),
                SrcNodeId(7),
                SrcNodeId(8),
            ]),
            DocDelta::Settled { batch: rev },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
}

#[test]
fn a_document_focus_after_the_cursor_node_vanished_is_announced_as_before() {
    let mut r = rig();
    r.focus(1006);
    // A route change: the view holding the cursor is replaced, then the browser parks the focus
    // on the document. The cursor was moved by position restore, so this is a new place.
    drop_cursor_paragraph(&mut r, 2);
    let fx = r.focus(1001);
    assert!(!spoken(&fx).is_empty(), "the document is announced");
}

#[test]
fn enter_after_the_cursor_item_vanished_says_the_new_item_before_clicking() {
    let mut r = rig();
    r.focus(1006);
    drop_cursor_paragraph(&mut r, 2);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        effects_web(&fx)
            .iter()
            .all(|a| !matches!(a, WebEffect::Act { .. })),
        "the first Enter only says where the cursor is"
    );
    assert!(!spoken(&fx).is_empty(), "the new item is spoken");
    // Moving on and activating again clicks as usual (the announcement is one-shot).
    let fx = r.key(CoreCmd::BrowseActivate);
    // The cursor now sits on plain text: nothing to click, and nothing is announced twice.
    assert!(spoken(&fx).is_empty(), "the announcement is one-shot");
}

fn click_of(fx: &ReaderEffects) -> bool {
    effects_web(fx).iter().any(|a| {
        matches!(
            a,
            WebEffect::Act {
                act: DocAction::Activate(act),
                ..
            } if act.intent == gorca_model::ActivateIntent::Primary
        )
    })
}

/// The page re-uses the link node for another item (new name and text).
fn relabel_link(r: &mut Rig, name: &str, rev: u64) {
    let mut link = src(6, Role::Link, Some(1006));
    link.states |= StateSet::FOCUSABLE;
    link.name = Some(Arc::from(name));
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![link, run(7, name)]),
            DocDelta::Settled { batch: rev },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
}

/// Turn the page's link node into another kind of control, before anything is clicked.
fn make_control(r: &mut Rig, role: Role, name: &str, st: StateSet, rev: u64) {
    let mut n = src(6, role, Some(1006));
    n.states |= StateSet::FOCUSABLE | st;
    n.name = Some(Arc::from(name));
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![n, run(7, name)]),
            DocDelta::Settled { batch: rev },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
}

#[test]
fn a_toggle_relabelled_after_the_users_own_click_clicks_again() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Play", StateSet::empty(), 3);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    make_control(&mut r, Role::Button, "Pause", StateSet::PRESSED, 4);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        click_of(&fx),
        "second Enter on the user's own toggle clicks"
    );
}

#[test]
fn the_clicked_control_changing_role_is_displacement_and_costs_the_click() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Play", StateSet::empty(), 3);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    // Same node, but now a different kind of control: not the toggle the user pressed.
    make_control(&mut r, Role::Link, "Buy now", StateSet::empty(), 4);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        !click_of(&fx),
        "an unseen control is announced, not clicked"
    );
    assert!(!spoken(&fx).is_empty());
}

#[test]
fn a_link_relabel_after_a_click_is_displacement() {
    let mut r = rig();
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    relabel_link(&mut r, "Elsewhere", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx));
}

#[test]
fn a_different_node_swapped_in_within_the_window_is_displacement() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Play", StateSet::empty(), 3);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    // The page removes the control and the cursor settles on content that was never read.
    drop_cursor_paragraph(&mut r, 4);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx));
    assert!(!spoken(&fx).is_empty(), "the new place is announced");
}

#[test]
fn a_late_relabel_of_the_clicked_toggle_is_displacement() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Play", StateSet::empty(), 3);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    r.now += super::CARET_FOLLOW + Duration::from_millis(50);
    make_control(&mut r, Role::Button, "Pause", StateSet::PRESSED, 4);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        !click_of(&fx),
        "outside the window the change is not the click's answer"
    );
}

#[test]
fn a_swap_after_a_focus_placement_is_announced_not_clicked() {
    let mut r = rig();
    r.focus(1006);
    relabel_link(&mut r, "Dave", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx), "the unseen item is not clicked");
    assert!(!spoken(&fx).is_empty(), "it is spoken instead");
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
}

/// The announced name an activation of these effects carries (`None` when absent).
fn click_announced_name(fx: &ReaderEffects) -> Option<Arc<str>> {
    effects_web(fx).iter().find_map(|a| {
        if let WebEffect::Act {
            act: DocAction::Activate(act),
            ..
        } = a
        {
            act.announced_name.clone()
        } else {
            None
        }
    })
}

#[test]
fn a_row_rewritten_after_it_was_announced_is_announced_again_never_clicked() {
    let mut r = rig();
    r.focus(1006);
    relabel_link(&mut r, "Dave, typing", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx), "the first Enter announces the change");
    // The page rewrites the same row before the second Enter: that name was never heard.
    relabel_link(&mut r, "Dave, online", 4);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx) && click_announced_name(&fx).is_none());
    assert!(!spoken(&fx).is_empty(), "the new name is announced");
    // It stays: the third Enter clicks what was just said, naming it to the source.
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(click_of(&fx), "an unchanged row clicks");
}

#[test]
fn the_armed_enter_clicks_only_the_announced_target_and_tells_the_source() {
    let mut r = rig();
    r.focus(1006);
    relabel_link(&mut r, "Dave, typing", 3);
    assert!(!click_of(&r.key(CoreCmd::BrowseActivate)));
    // A rewrite that leaves the target's role and name as announced (another part of the line).
    let mut link = src(6, Role::Link, Some(1006));
    link.states |= StateSet::FOCUSABLE;
    link.name = Some(Arc::from("Dave, typing"));
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![link, run(7, "Dave, typing 12:01")]),
            DocDelta::Settled { batch: 4 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 4,
        }),
        r.now,
    );
    let fx = r.key(CoreCmd::BrowseActivate);
    assert_eq!(
        click_announced_name(&fx),
        Some(Arc::from("Dave, typing")),
        "the source is told what was said"
    );
}

#[test]
fn a_role_change_after_the_announcement_is_never_clicked() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Reply", StateSet::empty(), 3);
    r.focus(1006);
    make_control(&mut r, Role::Button, "Delete", StateSet::empty(), 4);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx) && !spoken(&fx).is_empty(), "announced");
    make_control(&mut r, Role::Link, "Buy now", StateSet::empty(), 5);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx) && click_announced_name(&fx).is_none());
    assert!(!spoken(&fx).is_empty());
    assert!(
        r.reader
            .web
            .as_ref()
            .is_some_and(|b| b.armed_click.is_none()),
        "a role change is announced, not armed"
    );
}

#[test]
fn a_displacement_is_spent_by_moving_the_cursor() {
    let mut r = rig();
    r.focus(1006);
    drop_cursor_paragraph(&mut r, 2);
    r.key(CoreCmd::BrowseCursorNextLine);
    r.key(CoreCmd::BrowseCursorPrevLine);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        spoken(&fx).is_empty(),
        "Enter does not re-announce after the user moved"
    );
    assert!(r.reader.web.as_ref().is_some_and(|b| b.displaced.is_none()));
}

#[test]
fn a_relabel_to_another_action_without_a_state_flip_is_announced_not_clicked() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Delete", StateSet::empty(), 2);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    make_control(&mut r, Role::Button, "Confirm delete", StateSet::empty(), 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx), "an unseen action is never clicked blind");
    assert!(!spoken(&fx).is_empty(), "it is announced instead");
}

// ---- CHR-0: B-2 (re-join the focus after a repair), act only on what was spoken ---------------

fn grace_rig() -> Rig {
    let mut r = rig();
    // In the mirror (so its snapshot is known and not a field) but not in the document join.
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(3001, Role::Link, "late", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(3001);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::InDocument {
            focus: nk(3001),
            doc: DocId(1),
        }),
        r.now,
    );
    // The loading grace runs out: browse mode starts at the top of the page.
    r.now += Duration::from_millis(1300);
    r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    r
}

/// The page grows a link whose transport key is 3001 (the focus that waited).
fn mirror_the_late_link(r: &mut Rig, rev: u64) -> ReaderEffects {
    let mut link = src(15, Role::Link, Some(3001));
    link.states |= StateSet::FOCUSABLE;
    let out =
        r.tr.apply(
            &mut r.writer,
            vec![
                DocDelta::Upsert(vec![link, run(16, "late")]),
                kids(1, &[2, 4, 9, 11, 13, 15]),
                kids(15, &[16]),
                DocDelta::Settled { batch: rev },
            ],
        )
        .unwrap();
    r.writer.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(1), id),
        );
    }
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    )
}

/// The browse cursor's node.
fn cursor_node(r: &Rig) -> DocNodeId {
    let WebMode::Browse { cur, .. } = r.mode() else {
        panic!("not in browse mode: {:?}", r.mode());
    };
    cur.node
}

#[test]
fn a_repair_that_mirrors_the_focus_after_the_grace_joins_it() {
    let mut r = grace_rig();
    let at_top = cursor_node(&r);
    let fx = mirror_the_late_link(&mut r, 2);
    let (_, id) = r.join.get(nk(3001)).expect("joined");
    let node = cursor_node(&r);
    assert_ne!(node, at_top, "the cursor left the top of the page");
    // The cursor is on the link's text (the content start of the focused node).
    let inside = r
        .docs
        .get(DocId(1))
        .unwrap()
        .read
        .with(|d| node == id || d.parent(node) == Some(id));
    assert!(inside, "the cursor is in the focused link");
    // The focus utterance of this node went out when the focus arrived: the join does not repeat it.
    assert!(
        !spoken(&fx).iter().any(|s| s.contains("late")),
        "{:?}",
        spoken(&fx)
    );
}

#[test]
fn a_cursor_the_user_moved_is_not_taken_back_by_a_late_repair() {
    let mut r = grace_rig();
    // The user moves on (a browse command): the fallback is spent.
    r.key(CoreCmd::BrowseCursorNextLine);
    let before = cursor_node(&r);
    mirror_the_late_link(&mut r, 2);
    assert_eq!(cursor_node(&r), before);
}

#[test]
fn a_displaced_click_says_the_item_changed_and_clicks_nothing() {
    let mut r = rig();
    r.focus(1006);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionDisplaced {
            doc: DocId(1),
            node: nid(5),
            now: None,
        }),
        r.now,
    );
    assert_eq!(spoken(&fx), ["that item changed"]);
    assert!(
        effects_web(&fx)
            .iter()
            .all(|a| !matches!(a, WebEffect::Act { .. }))
    );
    // Another document's refusal is not ours to speak.
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionDisplaced {
            doc: DocId(9),
            node: nid(5),
            now: None,
        }),
        r.now,
    );
    assert!(spoken(&fx).is_empty());
}

// ---- review F-3 / F-7 ---------------------------------------------------------------------

/// The link at 1006 becomes a button called `name` with the visible text `text`.
fn relabel_button(r: &mut Rig, name: &str, text: &str, rev: u64) {
    let mut n = src(6, Role::Button, Some(1006));
    n.states |= StateSet::FOCUSABLE;
    n.name = Some(Arc::from(name));
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![n, run(7, text)]),
            DocDelta::Settled { batch: rev },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed { doc: DocId(1), rev }),
        r.now,
    );
}

fn refuse_click(r: &mut Rig, now: &str) -> ReaderEffects {
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionDisplaced {
            doc: DocId(1),
            node: nid(5),
            now: Some(Arc::from(now)),
        }),
        r.now,
    )
}

#[test]
fn a_refused_click_speaks_the_new_name_and_the_next_enter_acts_on_it_after_a_name_only_change() {
    let mut r = rig();
    relabel_button(&mut r, "Delete message from Bob", "Delete", 2);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    let fx = refuse_click(&mut r, "Delete message from Alice");
    assert_eq!(
        spoken(&fx),
        ["that item changed: Delete message from Alice"]
    );
    // The refresh lands: same visible text, new name.
    relabel_button(&mut r, "Delete message from Alice", "Delete", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(click_of(&fx), "the name was said, the Enter acts on it");
}

#[test]
fn a_refused_click_whose_visible_text_changed_needs_no_extra_enter() {
    let mut r = rig();
    relabel_button(&mut r, "Reply", "Reply", 2);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    refuse_click(&mut r, "Forward");
    relabel_button(&mut r, "Forward", "Forward", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(click_of(&fx), "{:?}", spoken(&fx));
}

#[test]
fn a_late_repair_does_not_move_the_cursor_after_the_rejoin_window() {
    let mut r = grace_rig();
    let at_top = cursor_node(&r);
    // Longer than the window: the user is doing something else by now.
    r.now += super::GRACE_REJOIN_WINDOW + Duration::from_secs(1);
    mirror_the_late_link(&mut r, 2);
    assert_eq!(cursor_node(&r), at_top);
}

#[test]
fn a_second_change_after_the_announcement_is_announced_again_not_clicked() {
    let mut r = rig();
    relabel_button(&mut r, "Delete message from Bob", "Delete", 2);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    refuse_click(&mut r, "Delete message from Alice");
    // The page re-uses the row again before the Enter: not what was spoken.
    relabel_button(&mut r, "Delete message from Carol", "Delete", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        !click_of(&fx),
        "clicked an object whose name was never said"
    );
    assert!(!spoken(&fx).is_empty(), "the new object is announced");
}

#[test]
fn a_refusal_without_a_name_gives_no_bypass() {
    let mut r = rig();
    relabel_button(&mut r, "Reply", "Reply", 2);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionDisplaced {
            doc: DocId(1),
            node: nid(5),
            now: None,
        }),
        r.now,
    );
    assert_eq!(spoken(&fx), ["that item changed"]);
    relabel_button(&mut r, "Forward", "Forward", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx), "nothing was said about the new object");
}

#[test]
fn an_announcement_expires() {
    let mut r = rig();
    relabel_button(&mut r, "Delete message from Bob", "Delete", 2);
    r.focus(1006);
    assert!(click_of(&r.key(CoreCmd::BrowseActivate)));
    refuse_click(&mut r, "Delete message from Alice");
    r.now += super::ANNOUNCE_WINDOW + Duration::from_secs(1);
    relabel_button(&mut r, "Delete message from Alice", "Delete", 3);
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx), "a late refresh is a new change");
}

// ---------------------------------------------------------------------------------------------
// Pointer routing follows the browse cursor, never the focus

/// Put the browse cursor on the document node that came from source node `src_id`.
fn place_cursor(r: &mut Rig, src_id: u64) {
    let node = r
        .reader
        .web
        .as_ref()
        .unwrap()
        .docs
        .get(DocId(1))
        .unwrap()
        .read
        .with(|d| {
            d.preorder()
                .find(|n| {
                    d.node(*n)
                        .and_then(|v| v.data)
                        .is_some_and(|m| m.src == Some(SrcNodeId(src_id)))
                })
                .unwrap()
        });
    let b = r.reader.web.as_mut().unwrap();
    b.mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor { node, local: 0 },
        scope: Scope::Document,
        sticky: false,
    };
}

#[test]
fn a_run_inside_a_link_routes_to_the_link_not_the_focus() {
    let mut r = rig();
    r.focus(1002);
    place_cursor(&mut r, 7);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    assert_eq!(r.reader.review_target(), Some((nk(1006), None)));
}

#[test]
fn a_keyless_run_under_a_paragraph_has_no_target() {
    let mut r = rig();
    r.focus(1002);
    place_cursor(&mut r, 5);
    assert_eq!(r.reader.review_target(), None);
}

#[test]
fn the_cursor_on_the_document_has_no_target() {
    let mut r = rig();
    r.focus(1002);
    place_cursor(&mut r, 1);
    assert_eq!(r.reader.review_target(), None);
}

#[test]
fn the_cursor_on_a_button_routes_to_the_button() {
    let mut r = rig();
    make_control(&mut r, Role::Button, "Play", StateSet::empty(), 3);
    r.focus(1002);
    place_cursor(&mut r, 6);
    assert_eq!(r.reader.review_target(), Some((nk(1006), None)));
    place_cursor(&mut r, 7);
    assert_eq!(r.reader.review_target(), Some((nk(1006), None)));
}

#[test]
fn a_run_inside_a_heading_routes_to_the_heading() {
    let mut r = rig();
    r.focus(1006);
    place_cursor(&mut r, 3);
    assert_eq!(r.reader.review_target(), Some((nk(1002), None)));
}

#[test]
fn focus_mode_review_target_is_the_focus_node() {
    let mut r = rig();
    r.focus(1014);
    assert!(matches!(r.reader.mode(), Mode::Focus));
    assert_eq!(r.reader.review_target(), Some((nk(1014), None)));
}

#[test]
fn browse_review_target_is_none_when_the_lookup_fails() {
    let mut r = rig();
    r.focus(1006);
    assert!(r.reader.review_target().is_some());
    // The document is gone from the directory: no fallback to the focus node.
    if let Some(b) = r.reader.web.as_ref() {
        b.docs.remove(DocId(1));
    }
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    assert_eq!(r.reader.review_target(), None);
}

/// a1: the page closes the pane the cursor is in (Telegram: Escape on an open chat). The cursor
/// re-anchors to the nearest surviving container, not to the end of the document, and Tab is
/// offered again from there (the grab set is re-synced; a stale grab ate Tab for good).
#[test]
fn a_removed_pane_under_the_cursor_re_anchors_to_the_surviving_container() {
    let mut r = rig();

    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![
                block(src(20, Role::Paragraph, Some(1020))),
                run(22, "Head"),
                block(src(25, Role::Panel, Some(1025))),
                run(26, "Tail two"),
                block(src(21, Role::Panel, Some(1021))),
                run(23, "Deep text"),
                block(src(27, Role::Panel, Some(1027))),
                run(28, "Sibling after"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 20]),
            kids(20, &[22, 25, 21, 27]),
            kids(27, &[28]),
            kids(25, &[26]),
            kids(21, &[23]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    r.focus(1006);
    let mut said = Vec::new();
    for _ in 0..12 {
        said = spoken(&r.key(CoreCmd::BrowseCursorNextLine));
        if said.iter().any(|s| s.contains("Deep text")) {
            break;
        }
    }
    assert!(said.iter().any(|s| s.contains("Deep text")), "{said:?}");
    settle(&mut r);
    // The page removes the inner panel; the cursor's node is gone, the text shrank.
    r.tr.apply(
        &mut r.writer,
        vec![
            kids(20, &[22, 25, 27]),
            DocDelta::Removed(vec![SrcNodeId(21), SrcNodeId(23)]),
            DocDelta::Settled { batch: 3 },
        ],
    )
    .unwrap();
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 3,
        }),
        r.now,
    );
    assert!(
        spoken(&fx).is_empty(),
        "re-anchoring is silent: {:?}",
        spoken(&fx)
    );
    let WebMode::Browse { doc, cur, .. } = r.mode() else {
        panic!("not browsing");
    };
    let stay = r.tr.id_of(SrcNodeId(28)).expect("Sibling after");
    let attached = r
        .docs
        .get(doc)
        .unwrap()
        .read
        .with(|d| d.is_attached(cur.node));
    assert!(attached, "the cursor is on a live node");
    assert_eq!(
        cur.node, stay,
        "the first line after the removed node, not the end of the document"
    );
    // Tab with no focusable left after the cursor still acts in the page: it focuses the
    // document instead of handing the key to the browser chrome.
    let root = r
        .docs
        .get(doc)
        .unwrap()
        .read
        .with(gorca_doc::web::WebDoc::root)
        .expect("root");
    let fx = r.key(CoreCmd::BrowseTabNext);
    assert_eq!(acts(&fx), [(DocAction::Focus, root)]);
}

/// a1 review: the page re-renders the whole pane under new ids (the ancestors the cursor knew
/// are gone too). The cursor still ends on a live node, silently, and keeps working.
#[test]
fn a_re_rendered_pane_with_new_ids_leaves_the_cursor_on_a_live_node() {
    let mut r = rig();
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![
                block(src(20, Role::Paragraph, Some(1020))),
                block(src(21, Role::Panel, Some(1021))),
                run(23, "Old text"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 20]),
            kids(20, &[21]),
            kids(21, &[23]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    r.focus(1006);
    let mut said = Vec::new();
    for _ in 0..12 {
        said = spoken(&r.key(CoreCmd::BrowseCursorNextLine));
        if said.iter().any(|s| s.contains("Old text")) {
            break;
        }
    }
    assert!(said.iter().any(|s| s.contains("Old text")), "{said:?}");
    // New ids for the pane and its content; the old ones are removed.
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![
                block(src(30, Role::Paragraph, Some(1030))),
                run(31, "New"),
            ]),
            kids(1, &[2, 4, 9, 11, 13, 30]),
            kids(30, &[31]),
            DocDelta::Removed(vec![SrcNodeId(20), SrcNodeId(21), SrcNodeId(23)]),
            DocDelta::Settled { batch: 3 },
        ],
    )
    .unwrap();
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 3,
        }),
        r.now,
    );
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
    let WebMode::Browse { doc, cur, .. } = r.mode() else {
        panic!("not browsing");
    };
    let attached = r
        .docs
        .get(doc)
        .unwrap()
        .read
        .with(|d| d.is_attached(cur.node));
    assert!(attached, "the cursor is on a live node");
    assert!(!spoken(&r.key(CoreCmd::BrowseCursorPrevLine)).is_empty());
}

/// a2 review: the cursor on a text run scrolls its owner to the cursor's character, not the whole
/// owner (an owner taller than the viewport would jump to an edge).
#[test]
fn a_cursor_on_a_run_scrolls_the_owner_to_its_character() {
    let mut r = rig();
    r.focus(1006);
    r.key(CoreCmd::BrowseCursorNextLine);
    let said = acts(&settle(&mut r));
    let h2 = r.tr.id_of(SrcNodeId(9)).expect("h2");
    assert!(
        said.contains(&(DocAction::ScrollToOffset(0), h2)),
        "{said:?}"
    );
    assert!(
        !said
            .iter()
            .any(|(a, _)| matches!(a, DocAction::ScrollIntoView))
    );
}

/// a2: "loading" only when the text actually grows after an edge hit that followed our scroll
/// request; a static page keeps saying top/bottom, and the cue is said once per edge visit.
#[test]
fn loading_is_said_only_when_the_list_grows_after_the_edge() {
    let mut r = rig();
    r.focus(1002);
    r.key(CoreCmd::BrowseCursorNextLine);
    settle(&mut r);
    // Static page: the scroll fired a moment ago, the edge is still just "top".
    r.key(CoreCmd::BrowseCursorPrevLine);
    for _ in 0..3 {
        assert_eq!(spoken(&r.key(CoreCmd::BrowseCursorPrevLine)), ["top"]);
    }
    // A page that does not grow says nothing more.
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 1,
        }),
        r.now,
    );
    // Growing list: a move and a fresh scroll request, an edge, then older items arrive.
    r.key(CoreCmd::BrowseCursorNextLine);
    settle(&mut r);
    r.key(CoreCmd::BrowseCursorPrevLine);
    assert_eq!(spoken(&r.key(CoreCmd::BrowseCursorPrevLine)), ["top"]);
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![
                block(src(20, Role::Paragraph, Some(1020))),
                run(21, "Older"),
            ]),
            kids(1, &[20, 2, 4, 9, 11, 13]),
            kids(20, &[21]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    assert_eq!(spoken(&fx), ["loading"]);
    // Once per edge visit.
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 3,
        }),
        r.now,
    );
    assert!(spoken(&fx).is_empty());
}

/// A fusion stage's answer for a test: the entry of each node, by source id.
struct DomIds(std::collections::HashMap<SrcNodeId, Arc<gorca_model::sem::SemEntry>>);

impl crate::doc_actor::fuse::SemLookup for DomIds {
    fn sem(&self, src: SrcNodeId) -> Option<Arc<gorca_model::sem::SemEntry>> {
        self.0.get(&src).cloned()
    }
}

/// a2: the item is tracked by its DOM id, not the row object: the page re-renders the item under
/// new ids (a virtual list reusing rows) and the cursor follows it.
#[test]
fn the_cursor_follows_its_item_by_dom_id_across_a_re_render() {
    let mut r = rig();
    // The fused entries carry the DOM id (the engine stamps it from the source's record).
    let sems = |nodes: &[SrcNode]| {
        DomIds(
            nodes
                .iter()
                .filter_map(|n| {
                    let dom = n.attrs.iter().find(|(k, _)| *k == web_attrs::DOM_ID)?;
                    let mut e = gorca_model::sem::SemEntry::default();
                    e.sem.role = gorca_model::testing::sem_role(n.role);
                    e.sem.text = Some(Arc::new(gorca_model::sem::SemText {
                        dom_id: Some(Arc::clone(&dom.1)),
                        ..gorca_model::sem::SemText::default()
                    }));
                    Some((n.id, Arc::new(e)))
                })
                .collect(),
        )
    };
    let item = |id: u64, local: u64, dom: &str, t: &str, rid: u64| {
        let mut p = block(src(id, Role::Paragraph, Some(local)));
        p.attrs.push((web_attrs::DOM_ID, Arc::from(dom)));
        vec![p, run(rid, t)]
    };
    let mut up = item(20, 1020, "msg-1", "First message", 21);
    up.extend(item(22, 1022, "msg-2", "Second message", 23));
    let lookup = sems(&up);
    r.tr.apply_fused(
        &mut r.writer,
        vec![
            DocDelta::Upsert(up),
            kids(1, &[2, 4, 9, 11, 13, 20, 22]),
            kids(20, &[21]),
            kids(22, &[23]),
            DocDelta::Settled { batch: 2 },
        ],
        &lookup,
        &[],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    r.focus(1006);
    let mut said = Vec::new();
    for _ in 0..14 {
        said = spoken(&r.key(CoreCmd::BrowseCursorNextLine));
        if said.iter().any(|s| s.contains("Second message")) {
            break;
        }
    }
    assert!(
        said.iter().any(|s| s.contains("Second message")),
        "{said:?}"
    );
    settle(&mut r);
    let tracked = r.reader.web.as_ref().and_then(|b| b.cursor_item.clone());
    assert!(
        tracked.is_some(),
        "the cursor's item is tracked by its DOM id"
    );
    // Re-render: both items come back under new ids and a new first item is prepended.
    let mut up = item(30, 1030, "msg-0", "Older message", 31);
    up.extend(item(32, 1032, "msg-1", "First message", 33));
    up.extend(item(34, 1034, "msg-2", "Second message", 35));
    let lookup = sems(&up);
    r.tr.apply_fused(
        &mut r.writer,
        vec![
            DocDelta::Upsert(up),
            kids(1, &[2, 4, 9, 11, 13, 30, 32, 34]),
            kids(30, &[31]),
            kids(32, &[33]),
            kids(34, &[35]),
            DocDelta::Removed(vec![
                SrcNodeId(20),
                SrcNodeId(21),
                SrcNodeId(22),
                SrcNodeId(23),
            ]),
            DocDelta::Settled { batch: 3 },
        ],
        &lookup,
        &[],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 3,
        }),
        r.now,
    );
    let WebMode::Browse { doc, cur, .. } = r.mode() else {
        panic!("not browsing");
    };
    let text = r
        .docs
        .get(doc)
        .unwrap()
        .read
        .with(|d| d.node(cur.node).and_then(|v| v.text.map(str::to_owned)));
    assert_eq!(text.as_deref(), Some("Second message"));
}

// ---- a toolkit password entry stays secret when the fusion settles on a text box -------------

/// body > p > ["pre ", a text box the source marks secret (fused role `TextBox`), whose value and
/// text are "hunter2", " post"].
fn toolkit_password_doc() -> gorca_doc::web::WebDoc {
    use gorca_doc::web::{NodeData, NodeFlags, NodeSpec, SubtreeSpec, WebDoc};
    use gorca_model::sem::{SemEntry, SemFlags, SemRole};
    let mut e = SemEntry::default();
    e.sem.role = SemRole::TextBox;
    e.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    e.name = Some(Arc::from("Password"));
    let data = NodeData {
        value: Some(gorca_model::Value::Text(Arc::from("hunter2"))),
        sem: Some(Arc::new(e)),
        ..NodeData::default()
    };
    let blk = NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE;
    let field = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::TextBox)
            .name("Password")
            .data(Arc::new(data)),
        vec![SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text("hunter2"),
        )],
    );
    let para = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::Paragraph).flags(blk),
        vec![
            SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text("pre ")),
            field,
            SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text(" post")),
        ],
    );
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), vec![para]);
    let mut d = WebDoc::new(3);
    assert!(
        d.apply(&gorca_doc::web::DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .is_ok()
    );
    d
}

#[test]
fn a_toolkit_password_entry_with_a_fused_text_box_role_is_secret_in_every_browse_sink() {
    let d = toolkit_password_doc();
    let field = d
        .preorder()
        .find(|id| d.node(*id).is_some_and(|v| v.name == Some("Password")))
        .expect("field");
    // The one helper says so, from the source's mark and not from the fused role.
    let v = d.node(field).expect("node");
    assert_eq!(v.role, gorca_model::sem::SemRole::TextBox);
    assert!(crate::speakable::node_is_secret(&v));
    // Quick navigation and the browse description never carry the value or the text under the field.
    let said = format!("{:?}", super::present::describe_node(&d, field));
    assert!(!said.contains("hunter2"), "{said}");
    // The selection mirror stops before the field and never copies it.
    let lo = d
        .preorder()
        .find(|id| d.node(*id).is_some_and(|v| v.text == Some("pre ")))
        .and_then(|id| d.offset_of(id))
        .expect("start");
    let hi = d
        .preorder()
        .find(|id| d.node(*id).is_some_and(|v| v.text == Some(" post")))
        .and_then(|id| d.offset_of(id))
        .expect("end")
        + 3;
    let p = super::selmirror::plan(&d, lo, hi).expect("a plan");
    assert_eq!(p.spans.last().expect("a span").range.end, 4);
    // The focus snapshot carries no value, and it is sensitive.
    let snap = super::commands::focus_snapshot_of_for_test(&d, field).expect("snapshot");
    assert!(snap.value().is_none());
    assert!(snap.is_sensitive());
}

/// Reviewer audit (M22c part 2): line reading and say-all describe a flat range; the text the
/// mirror holds under a secret field must not be in it either.
#[test]
fn audit_line_reading_never_speaks_the_text_under_a_secret_field() {
    let d = toolkit_password_doc();
    let lo = d
        .preorder()
        .find(|id| d.node(*id).is_some_and(|v| v.text == Some("pre ")))
        .and_then(|id| d.offset_of(id))
        .expect("start");
    let hi = d
        .preorder()
        .find(|id| d.node(*id).is_some_and(|v| v.text == Some(" post")))
        .and_then(|id| d.offset_of(id))
        .expect("end")
        + 5;
    let said = format!("{:?}", super::present::describe(&d, lo, hi));
    assert!(!said.contains("hunter2"), "{said}");
}

#[test]
fn reading_a_character_of_a_secret_field_never_speaks_a_plaintext_char() {
    let d = toolkit_password_doc();
    let run = d
        .preorder()
        .find(|id| d.node(*id).is_some_and(|v| v.text == Some("hunter2")))
        .expect("the text under the field");
    let at = d.offset_of(run).expect("offset");
    for o in at..at + 7 {
        let items = super::commands::single_char(&d, &(o..o + 1), None);
        let said = format!("{items:?}");
        for plain in ["h", "u", "n", "t", "e", "r", "2"] {
            assert!(!said.contains(&format!("\"{plain}\"")), "{said}");
        }
    }
    // The shared accessor masks the range, and only that range.
    assert_eq!(
        crate::speakable::text_in(&d, at, at + 7),
        "\u{2022}".repeat(7)
    );
    let around = crate::speakable::text_in(&d, at - 4, at + 12);
    assert!(
        around.starts_with("pre ") && !around.contains("hunter2"),
        "{around}"
    );
}

// ---- plugin roles around a focused link (the Telegram chat list) --------------------------

struct PluginFacts(
    std::cell::RefCell<std::collections::HashMap<SrcNodeId, Arc<gorca_model::sem::SemEntry>>>,
);

impl crate::doc_actor::fuse::SemLookup for PluginFacts {
    fn sem(&self, id: SrcNodeId) -> Option<Arc<gorca_model::sem::SemEntry>> {
        self.0.borrow().get(&id).cloned()
    }
}

fn plugin_entry(
    role: gorca_model::sem::SemRole,
    focusable: bool,
) -> Arc<gorca_model::sem::SemEntry> {
    let mut e = gorca_model::sem::SemEntry::default();
    e.sem.role = role;
    if focusable {
        e.sem.flags |= gorca_model::sem::SemFlags::FOCUSABLE;
    }
    Arc::new(e)
}

/// body(1) -> block(2) -> focusable block(3, the chat list) -> block(4, the row wrapper) ->
/// focusable link(5, locals 3005) -> run(6): the shape of the live Telegram chat list.
fn chat_list_page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Chats"));
    let mut list = block(src(3, Role::Paragraph, Some(3003)));
    list.states |= StateSet::FOCUSABLE;
    let mut link = src(5, Role::Link, Some(3005));
    link.states |= StateSet::FOCUSABLE;
    link.name = Some(Arc::from("Ross 05:05"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 2,
        },
        DocDelta::Upsert(vec![
            body,
            block(src(2, Role::Paragraph, None)),
            list,
            block(src(4, Role::Paragraph, None)),
            link,
            run(6, "Ross 05:05"),
        ]),
        kids(1, &[2]),
        kids(2, &[3]),
        kids(3, &[4]),
        kids(4, &[5]),
        kids(5, &[6]),
        DocDelta::Settled { batch: 2 },
    ]
}

fn install_chat_list(
    r: &mut Rig,
    facts: &dyn crate::doc_actor::fuse::SemLookup,
    changed: &[SrcNodeId],
    page: Vec<DocDelta>,
) {
    let out =
        r.tr.apply_fused(&mut r.writer, page, facts, changed)
            .unwrap();
    r.writer.publish();
    for (l, id) in out.join_add {
        r.join.set(
            NodeKey {
                app: app(),
                local: l,
            },
            (DocId(1), id),
        );
    }
}

fn assert_enter_clicks_the_link(r: &mut Rig, what: &str) {
    let fx = r.focus(3005);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "{what}: focus on the link keeps browse mode, got {:?}",
        r.mode()
    );
    let fx2 = r.key(CoreCmd::BrowseActivate);
    let acts = effects_web(&fx2);
    assert!(
        acts.iter().any(|a| matches!(
            a,
            WebEffect::Act {
                act: DocAction::Activate(act),
                ..
            } if act.intent == gorca_model::ActivateIntent::Primary
        )),
        "{what}: Enter clicks the focused link: {acts:?} (focus said {:?})",
        spoken(&fx)
    );
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "{what}: still browse mode after Enter"
    );
}

#[test]
fn a_plugin_list_around_a_focused_link_keeps_browse_mode_and_enter_activates_the_link() {
    use gorca_model::sem::SemRole;
    let mut r = rig();
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![
                snap(3005, Role::Link, "Ross 05:05", StateSet::FOCUSABLE),
                snap(3003, Role::Paragraph, "", StateSet::FOCUSABLE),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let facts = PluginFacts(std::cell::RefCell::new(std::collections::HashMap::new()));
    install_chat_list(&mut r, &facts, &[], chat_list_page());
    assert_enter_clicks_the_link(&mut r, "before the facts");

    // The plugin's facts arrive: a navigation landmark, a (focusable) list, a list item wrapper.
    {
        let mut m = facts.0.borrow_mut();
        m.insert(SrcNodeId(2), plugin_entry(SemRole::Navigation, false));
        m.insert(SrcNodeId(3), plugin_entry(SemRole::List, true));
        m.insert(SrcNodeId(4), plugin_entry(SemRole::ListItem, false));
    }
    install_chat_list(
        &mut r,
        &facts,
        &[SrcNodeId(2), SrcNodeId(3), SrcNodeId(4)],
        Vec::new(),
    );
    r.focus(3003);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "focus on the focusable list container stays browse mode, got {:?}",
        r.mode()
    );
    assert_enter_clicks_the_link(&mut r, "after the facts");

    // The plugin's roles are what quick navigation finds and speaks.
    r.focus(1001);
    let fx = r.key(CoreCmd::QuicknavNextList);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("list"), "L finds the plugin list: {said}");
    let fx = r.key(CoreCmd::QuicknavNextListItem);
    let said = spoken(&fx).join(" | ");
    assert!(
        said.contains("list item"),
        "I finds the row wrapper: {said}"
    );
    let fx = r.key(CoreCmd::QuicknavNextLandmark);
    let said = spoken(&fx).join(" | ");
    assert!(
        said.contains("navigation") || said.contains("landmark"),
        "D finds the navigation landmark: {said}"
    );

    // A full rebuild of the document (a reload) with the facts already known.
    install_chat_list(&mut r, &facts, &[], chat_list_page());
    r.focus(3003);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "focus on the list after a rebuild, got {:?}",
        r.mode()
    );
    assert_enter_clicks_the_link(&mut r, "after a rebuild");
}

/// A plugin that claims Link on a bare sender-name span: quick navigation finds it and says
/// the name once, the way a real link is said (the span's name comes from its content).
#[test]
fn a_plugin_link_over_a_name_span_holds_the_name_once() {
    use gorca_model::sem::SemRole;
    let mut r = rig();
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(3007, Role::Paragraph, "", StateSet::empty())],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let facts = PluginFacts(std::cell::RefCell::new(std::collections::HashMap::new()));
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Chat"));
    let page = vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 2,
        },
        DocDelta::Upsert(vec![
            body,
            block(src(2, Role::Paragraph, None)),
            src(3, Role::Paragraph, Some(3007)),
            run(4, "Ross"),
        ]),
        kids(1, &[2]),
        kids(2, &[3]),
        kids(3, &[4]),
        DocDelta::Settled { batch: 2 },
    ];
    install_chat_list(&mut r, &facts, &[], page);
    // The plugin's fact arrives after the page (the live order).
    facts
        .0
        .borrow_mut()
        .insert(SrcNodeId(3), plugin_entry(SemRole::Link, false));
    install_chat_list(&mut r, &facts, &[SrcNodeId(3)], Vec::new());
    // The name exists once: as the content under the link. The link node itself carries no
    // name of its own, so the buffer cannot say it twice (once as a name, once as content).
    r.docs.get(DocId(1)).expect("document").read.with(|d| {
        let mut links = 0;
        let mut ross = 0;
        for id in d.preorder() {
            let v = d.node(id).expect("node");
            if v.role == gorca_model::sem::SemRole::Link {
                links += 1;
                assert!(v.name.is_none_or(str::is_empty), "{:?}", v.name);
            }
            if v.text == Some("Ross") {
                ross += 1;
            }
        }
        assert_eq!((links, ross), (1, 1));
    });
}

// ---- review probes (web-refresh-keys): the browse-grab hold vs a real move into a field ------

/// IR-3: a focus known to be a field (here a password box the mirror has not joined yet) must
/// release the browse grabs at once; the hold is for "unknown or known non-field" foci only.
#[test]
fn probe_review_hold_never_covers_a_focus_known_to_be_a_password_field() {
    let mut r = rig();
    r.focus(1006);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(
                3050,
                Role::PasswordEntry,
                "Password",
                StateSet::EDITABLE | StateSet::FOCUSABLE,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(3050);
    assert!(matches!(
        r.mode(),
        WebMode::Loading {
            editable: true,
            known: true,
            ..
        }
    ));
    assert_eq!(
        r.reader.mode(),
        Mode::Focus,
        "browse grabs kept on a known password field: typed letters become browse commands"
    );
}

/// The same for a plain edit field the user Tabs or clicks into while the page re-renders.
#[test]
fn probe_review_hold_never_covers_a_focus_known_to_be_an_edit_field() {
    let mut r = rig();
    r.focus(1006);
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(
                3051,
                Role::TextEntry,
                "Message",
                StateSet::EDITABLE | StateSet::FOCUSABLE,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    r.focus(3051);
    assert_eq!(
        r.reader.mode(),
        Mode::Focus,
        "browse grabs kept on a known edit field"
    );
}

/// A cold focus (no snapshot) whose snapshot then says "field" at the next timer tick: the hold
/// must end on that reading, not run out its 400 ms.
#[test]
fn probe_review_cold_focus_that_turns_out_a_field_ends_the_hold_at_once() {
    let mut r = rig();
    r.focus(1006);
    r.focus(3052);
    assert!(matches!(r.mode(), WebMode::Loading { known: false, .. }));
    assert!(
        matches!(r.reader.mode(), Mode::Browse { .. }),
        "held (by design)"
    );
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(
                3052,
                Role::TextEntry,
                "Message",
                StateSet::EDITABLE | StateSet::FOCUSABLE,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    // Any wake before the hold ends (another subsystem's timer, 100 ms in).
    r.now += Duration::from_millis(100);
    r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(
        matches!(r.mode(), WebMode::Loading { editable: true, .. }),
        "{:?}",
        r.mode()
    );
    assert_eq!(r.reader.mode(), Mode::Focus, "known field, hold still on");
}

/// A known non-field focus in the document browses at once with the cursor on the document top.
/// Enter pressed then, before the mirror holds the focused button (a dialog's OK), is meant for
/// that button: it waits for the cursor to join the focus and then clicks it.
#[test]
fn enter_before_the_focused_node_is_mirrored_waits_for_it_and_then_clicks() {
    let mut r = grace_rig();
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(!click_of(&fx), "nothing to click yet");
    assert!(
        r.reader
            .web
            .as_ref()
            .is_some_and(|b| b.deferred_enter.is_some())
    );
    // The mirror catches up with the focused node: the cursor joins it and the Enter acts.
    let fx = mirror_the_late_link(&mut r, 2);
    assert!(
        click_of(&fx),
        "the deferred Enter clicks the focused link: {:?}",
        spoken(&fx)
    );
    assert!(
        r.reader
            .web
            .as_ref()
            .is_some_and(|b| b.deferred_enter.is_none())
    );
}

#[test]
fn a_deferred_enter_whose_focus_never_arrives_says_so() {
    let mut r = grace_rig();
    r.key(CoreCmd::BrowseActivate);
    r.now += Duration::from_millis(1600);
    let fx = r.reader.handle(ReaderMsg::Timer, r.now);
    assert!(!click_of(&fx));
    assert!(!spoken(&fx).is_empty(), "silence after Enter");
    assert!(
        r.reader
            .web
            .as_ref()
            .is_some_and(|b| b.deferred_enter.is_none())
    );
}

/// The hold of the browse grabs survives a timer that was armed for something else.
#[test]
fn an_early_wake_keeps_the_hold_deadline_armed_and_the_hold_ends_on_time() {
    let mut r = rig();
    r.focus(1006);
    r.focus(3053);
    assert!(matches!(r.mode(), WebMode::Loading { known: false, .. }));
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }), "held");
    let early = r.now + Duration::from_millis(100);
    let fx = r.reader.handle(ReaderMsg::Timer, early);
    assert!(!arms(&fx).is_empty(), "the hold deadline was dropped");
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }), "still held");
    let late = r.now + Duration::from_millis(450);
    r.reader.handle(ReaderMsg::Timer, late);
    assert_eq!(r.reader.mode(), Mode::Focus, "the hold ran out");
}

mod input_profile_tests;
mod m7_quicknav;
mod policy_tests;
mod vaction_tests;
mod web_gap_tests;

// ---- Enter on an operable node the engine lists no action for (pointer fallback) -------------

fn pointer_effects(fx: &ReaderEffects) -> Vec<crate::PointerAtReq> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::PointerAt(r) = e {
                Some(*r)
            } else {
                None
            }
        })
        .collect()
}

/// The source's "no usable action" answer for the click on source node `src`.
fn no_action_for(r: &mut Rig, src: u64) -> ReaderEffects {
    let node = r.tr.id_of(SrcNodeId(src)).unwrap();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::ActionNoAction {
            doc: DocId(1),
            node,
        }),
        r.now,
    )
}

#[test]
fn enter_on_a_link_with_no_action_clicks_it_with_the_pointer_and_says_why_when_it_cannot() {
    let mut r = rig();
    r.focus(1006);
    r.key(CoreCmd::BrowseActivate);
    // The pointer helper is not there: one short reason, not the generic "can't activate", and no
    // pointer request.
    let fx = no_action_for(&mut r, 6);
    let said = spoken(&fx);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_ne!(said[0], "can't activate that", "{said:?}");
    assert!(pointer_effects(&fx).is_empty());

    // The helper is ready: Enter, the source says "no action", the node is clicked with the
    // pointer: scrolled into view when out of view, never through an overlay.
    r.reader.handle(
        ReaderMsg::Control(crate::ControlMsg::Pointer(crate::PointerMsg::Avail(
            gorca_output_api::PointerAvail::Ready { version: 2 },
        ))),
        r.now,
    );
    r.key(CoreCmd::BrowseActivate);
    let fx = no_action_for(&mut r, 6);
    let reqs = pointer_effects(&fx);
    assert_eq!(reqs.len(), 1, "{:?}", spoken(&fx));
    assert_eq!(reqs[0].node, nk(1006));
    assert!(reqs[0].fallback);
    assert!(reqs[0].not_after.is_some());
    assert!(reqs[0].item.is_none());
    assert_eq!(reqs[0].if_covered, gorca_output_api::IfCovered::Refuse);
    assert!(matches!(
        reqs[0].act,
        crate::AtAct::Click(gorca_output_api::Button::Left)
    ));
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
}

#[test]
fn chromium_refuses_the_enter_pointer_fallback() {
    // FU-1: Chromium has no usable application hit test, so Enter on an operable node with no
    // action does not ask for a pointer click; it says why right away.
    let mut r = rig_with_engine(page(), WebEngine::Blink);
    probe_pointer_ready(&mut r);
    r.focus(1006);
    r.key(CoreCmd::BrowseActivate);
    let fx = no_action_for(&mut r, 6);
    assert!(
        pointer_effects(&fx).is_empty(),
        "no pointer request on Chromium"
    );
    assert_eq!(spoken(&fx), ["can't activate that"]);
}

#[test]
fn enter_on_text_that_is_not_operable_keeps_the_plain_refusal() {
    let mut r = rig();
    r.reader.handle(
        ReaderMsg::Control(crate::ControlMsg::Pointer(crate::PointerMsg::Avail(
            gorca_output_api::PointerAvail::Ready { version: 2 },
        ))),
        r.now,
    );
    // A heading is not operable: no pointer, the usual message.
    r.focus(1002);
    r.key(CoreCmd::BrowseActivate);
    let fx = no_action_for(&mut r, 2);
    assert!(pointer_effects(&fx).is_empty());
    assert_eq!(spoken(&fx), ["can't activate that"]);
}

// ---- review probes (enter-pointer-fallback): stale activation target, T3-tainted roles ------

fn probe_pointer_ready(r: &mut Rig) {
    r.reader.handle(
        ReaderMsg::Control(crate::ControlMsg::Pointer(crate::PointerMsg::Avail(
            gorca_output_api::PointerAvail::Ready { version: 2 },
        ))),
        r.now,
    );
}

/// EP-1: `ActionNoAction` carries only the document. A refusal that answers an EARLIER Enter
/// (a slow `Action.GetName` on a busy page) must not pointer-click the target of a LATER Enter,
/// which gets its own `DoAction` (double activation) or its own refusal (double click).
#[test]
fn review_probe_a_late_refusal_never_clicks_the_target_of_a_later_enter() {
    let mut r = rig();
    probe_pointer_ready(&mut r);
    // A button in the last-line paragraph: "Read the docs now." / "Details" / "Send".
    let mut button = src(15, Role::Button, Some(1015));
    button.states |= StateSet::FOCUSABLE;
    r.tr.apply(
        &mut r.writer,
        vec![
            DocDelta::Upsert(vec![button, run(16, "Send")]),
            kids(11, &[15]),
            kids(15, &[16]),
            DocDelta::Settled { batch: 2 },
        ],
    )
    .unwrap();
    r.writer.publish();
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::Changed {
            doc: DocId(1),
            rev: 2,
        }),
        r.now,
    );
    r.focus(1006);
    // Enter on the link: its source answer (no action) is still in flight.
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        click_of(&fx),
        "Enter clicks the link: {:?}",
        effects_web(&fx)
    );
    // The user moves to the button and presses Enter again.
    r.key(CoreCmd::BrowseCursorNextLine);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(
        spoken(&fx).join(" ").contains("Send"),
        "cursor on the button: {:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(
        click_of(&fx),
        "Enter clicks the button: {:?}",
        effects_web(&fx)
    );
    // Now the LINK's refusal arrives.
    let fx = no_action_for(&mut r, 6);
    let reqs = pointer_effects(&fx);
    assert!(
        reqs.iter().all(|q| q.node != nk(1015)),
        "the link's refusal pointer-clicked the button the user activated afterwards: {reqs:?}"
    );
}

fn probe_tainted_page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Chats"));
    let mut link = src(5, Role::Link, Some(3005));
    link.states |= StateSet::FOCUSABLE;
    link.name = Some(Arc::from("Ross"));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 3,
        },
        DocDelta::Upsert(vec![
            body,
            block(src(2, Role::Paragraph, None)),
            link,
            run(6, "Ross"),
            block(src(7, Role::Paragraph, Some(3007))),
            run(8, "Delete account"),
        ]),
        kids(1, &[2, 7]),
        kids(2, &[5]),
        kids(5, &[6]),
        kids(7, &[8]),
        DocDelta::Settled { batch: 3 },
    ]
}

fn probe_role_entry(tier: gorca_model::sem::TrustTier) -> Arc<gorca_model::sem::SemEntry> {
    use gorca_model::sem::{Group, ProvCode, SemEntry, SemRole, SlotBits2};
    let mut e = SemEntry::default();
    e.sem.role = SemRole::Link;
    e.known = e.known.with(Group::Role);
    e.prov.set(Group::Role, ProvCode::Patch);
    let mut taint = SlotBits2::default();
    taint.set(Group::Role, tier.code());
    e.taint = taint;
    Arc::new(e)
}

fn probe_enter_on_plugin_link(tier: gorca_model::sem::TrustTier) -> Vec<crate::PointerAtReq> {
    let mut r = rig();
    probe_pointer_ready(&mut r);
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(3005, Role::Link, "Ross", StateSet::FOCUSABLE)],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let facts = PluginFacts(std::cell::RefCell::new(std::collections::HashMap::new()));
    facts
        .0
        .borrow_mut()
        .insert(SrcNodeId(7), probe_role_entry(tier));
    install_chat_list(&mut r, &facts, &[SrcNodeId(7)], probe_tainted_page());
    r.focus(3005);
    let fx = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(
        spoken(&fx).join(" ").contains("Delete account"),
        "cursor on the plugin link: {:?}",
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::BrowseActivate);
    assert!(click_of(&fx), "Enter clicks it: {:?}", effects_web(&fx));
    pointer_effects(&no_action_for(&mut r, 7))
}

/// EP-2: a role only a third-party (T3) plugin asserts (tainted, ADR-0024 FS-12) turns a static
/// paragraph into a "link"; Enter must not turn that into a synthetic pointer click (ADR-0031
/// §2.5 / ADR-0028 VA-5: third parties never cause pointer clicks or Enter). A first-party
/// role (T0) may.
#[test]
fn review_probe_a_t3_tainted_role_never_earns_a_pointer_click() {
    use gorca_model::sem::TrustTier;
    let first_party = probe_enter_on_plugin_link(TrustTier::T0Core);
    assert_eq!(
        first_party.len(),
        1,
        "control: a first-party link is clicked"
    );
    let third_party = probe_enter_on_plugin_link(TrustTier::T3Untrusted);
    assert!(
        third_party.is_empty(),
        "a T3-tainted role earned a pointer click: {third_party:?}"
    );
}

#[test]
fn the_refusal_of_the_click_that_is_still_pending_clicks_once_and_a_repeat_is_dropped() {
    let mut r = rig();
    probe_pointer_ready(&mut r);
    r.focus(1006);
    r.key(CoreCmd::BrowseActivate);
    let fx = no_action_for(&mut r, 6);
    assert_eq!(pointer_effects(&fx).len(), 1);
    // A duplicate of the same answer: the pending click is spent.
    let fx = no_action_for(&mut r, 6);
    assert!(pointer_effects(&fx).is_empty(), "{:?}", spoken(&fx));
}

#[test]
fn an_old_refusal_is_dropped_whatever_node_it_names() {
    let mut r = rig();
    probe_pointer_ready(&mut r);
    r.focus(1006);
    r.key(CoreCmd::BrowseActivate);
    // The answer comes after the fallback window: the Enter that asked is long gone.
    r.now += Duration::from_millis(1500);
    let fx = no_action_for(&mut r, 6);
    assert!(pointer_effects(&fx).is_empty());
    assert!(spoken(&fx).is_empty(), "{:?}", spoken(&fx));
}

/// Telegram Web A's chat list, Tab by Tab (owner trace): each Tab lands on a row the mirror has not
/// seen, so the web layer goes `Browse -> Loading -> Browse` and the cursor is placed at the top
/// until the mirror catches up. That is not a mode change: "browse mode" was spoken in front of
/// every row, many times in a row.
#[test]
fn a_tab_onto_an_unmirrored_row_does_not_say_browse_mode_again() {
    let mut r = rig();
    let fx = r.focus(1006);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    assert!(
        spoken(&fx).iter().any(|s| s.contains("browse mode")),
        "entering the page says the mode once: {:?}",
        spoken(&fx)
    );
    for k in 0..4u64 {
        let key = 2100 + k;
        let mut said = spoken(&r.focus(key));
        assert!(matches!(r.mode(), WebMode::Loading { .. }));
        r.reader.handle(
            ReaderMsg::Doc(DocNotice::InDocument {
                focus: nk(key),
                doc: DocId(1),
            }),
            r.now,
        );
        r.mirror.apply(
            SnapshotBatch {
                nodes: vec![snap(key, Role::Link, "Chat", StateSet::FOCUSABLE)],
                ..Default::default()
            },
            ApplyOrigin::Push,
        );
        r.now += Duration::from_millis(1100);
        said.extend(spoken(&r.reader.handle(ReaderMsg::Timer, r.now)));
        assert!(
            matches!(r.mode(), WebMode::Browse { .. }),
            "round {k}: a focused link is browsed, got {:?}",
            r.mode()
        );
        assert!(
            !said.iter().any(|s| s.contains("browse mode")),
            "round {k}: the mode did not change, no word: {said:?}"
        );
        assert!(
            r.reader
                .web
                .as_ref()
                .is_some_and(|b| b.pending_word.is_none()),
            "round {k}: no word is queued for the next utterance"
        );
    }
}

/// Leaving the page for good and coming back is a mode change again.
#[test]
fn the_mode_word_is_said_again_after_the_page_was_left_for_a_while() {
    let mut r = rig();
    r.focus(1006);
    r.focus(2000);
    r.reader.handle(
        ReaderMsg::Doc(DocNotice::NoDocument { focus: nk(2000) }),
        r.now,
    );
    assert_eq!(r.mode(), WebMode::Inactive);
    r.now += Duration::from_secs(3);
    let fx = r.focus(1006);
    assert!(
        spoken(&fx).iter().any(|s| s.contains("browse mode")),
        "browse mode is announced when the user comes back: {:?}",
        spoken(&fx)
    );
}

// ---- find flow (M15 S-7, ADR-0034 §2.5) ---------------------------------------------------

#[test]
fn browse_find_prompt_finds_next_prev_and_wraps_once() {
    let mut r = rig_with(find_page());
    let _ = r.focus(1001);
    let fx = r.find_query("alpha");
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("First alpha line"), "{said}");
    assert!(said.contains("match 1 of 2"), "{said}");
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));

    let fx = r.key(CoreCmd::BrowseFindNext);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Second alpha line"), "{said}");
    assert!(said.contains("match 2 of 2"), "{said}");
    assert!(!said.contains("wrapped"), "{said}");

    let fx = r.key(CoreCmd::BrowseFindNext);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("wrapped"), "{said}");
    assert!(said.contains("First alpha line"), "{said}");
    assert!(said.contains("match 1 of 2"), "{said}");

    let fx = r.key(CoreCmd::BrowseFindPrev);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("wrapped"), "{said}");
    assert!(said.contains("Second alpha line"), "{said}");
    assert!(said.contains("match 2 of 2"), "{said}");
}

#[test]
fn browse_find_speech_follows_the_wrap_and_count_report_flags() {
    let mut r = rig_with(find_page());
    let _ = r.focus(1001);
    {
        let report = &mut Arc::make_mut(&mut r.reader.cmd.effective).report;
        report.find_wrap = false;
        report.find_count = false;
    }
    let fx = r.find_query("beta");
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Third beta line"), "{said}");
    assert!(!said.contains("match"), "{said}");
    // Forward from the last line wraps to the heading at the top: no word, no count.
    let fx = r.find_query("Top heading");
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Top heading"), "{said}");
    assert!(!said.contains("wrapped"), "{said}");
    assert!(!said.contains("match"), "{said}");
}

#[test]
fn browse_find_reports_zero_matches_and_missing_history_query() {
    let mut r = rig_with(find_page());
    let _ = r.focus(1001);
    let fx = r.key(CoreCmd::BrowseFindNext);
    assert_eq!(spoken(&fx), ["no previous search"]);
    let fx = r.find_query("not-there");
    assert_eq!(spoken(&fx), ["no matches"]);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
}

#[test]
fn a_find_result_moves_the_browse_cursor_for_quick_navigation() {
    let mut r = rig_with(find_page());
    let _ = r.focus(1001);
    let fx = r.find_query("beta");
    assert!(spoken(&fx).join(" ").contains("Third beta line"));
    let fx = r.key(CoreCmd::QuicknavNextHeading);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Final heading"), "{said}");
    assert!(!said.contains("Top heading"), "{said}");
}

#[test]
fn find_history_reruns_the_query_from_the_current_position() {
    let mut r = rig_with(find_page());
    let _ = r.focus(1001);
    let _ = r.find_query("alpha");
    let fx = r.key(CoreCmd::FindHistoryList);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("alpha"), "{said}");
    assert!(matches!(r.reader.mode(), Mode::Chooser { .. }));
    let fx = r.reserved(ReservedKey::Accept);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Second alpha line"), "{said}");
    assert!(said.contains("match 2 of 2"), "{said}");
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
}

#[test]
fn a_pending_find_is_cancelled_by_a_key_and_its_stale_result_is_dropped() {
    use std::sync::{Condvar, Mutex};
    let slot: Arc<(Mutex<Option<crate::find::FindDone>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let sink = Arc::clone(&slot);
    let listener = Arc::new(move |done: crate::find::FindDone| {
        let (m, c) = &*sink;
        *m.lock().unwrap() = Some(done);
        c.notify_one();
    });
    let mut r = rig_build(find_page(), WebEngine::None, Some(listener));
    let _ = r.focus(1001);
    let _ = r.key(CoreCmd::BrowseFind);
    for c in "alpha".chars() {
        let _ = r.entry(c);
    }
    let _ = r.reserved(ReservedKey::Accept);
    assert!(
        r.reader.find.pending.is_some(),
        "a cold find with a listener runs on the worker"
    );
    let done = {
        let (m, c) = &*slot;
        let guard = m.lock().unwrap();
        let (mut guard, _) = c
            .wait_timeout_while(guard, Duration::from_secs(3), |d| d.is_none())
            .unwrap();
        guard.take().expect("find worker did not finish")
    };
    let gen_before = r
        .reader
        .find
        .generation
        .load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(done.generation, gen_before);
    // A key press moves the cursor: the pending find is cancelled and the generation bumped.
    let _ = r.key(CoreCmd::BrowseCursorNextLine);
    assert!(r.reader.find.pending.is_none());
    assert_ne!(
        r.reader
            .find
            .generation
            .load(std::sync::atomic::Ordering::Relaxed),
        gen_before
    );
    let stale_before = r.reader.find.counters.stale_dropped;
    let fx = r.reader.handle(ReaderMsg::Find(done), r.now);
    assert!(spoken(&fx).is_empty(), "a stale result speaks nothing");
    assert_eq!(r.reader.find.counters.stale_dropped, stale_before + 1);
    assert!(r.reader.find.docs.is_empty(), "stale result is not cached");
    assert!(r.reader.find.counters.cancelled >= 1);
}

#[test]
fn a_document_revision_change_drops_the_cached_index_and_pending_find() {
    use std::sync::Mutex;
    let mut r = rig_with(find_page());
    let _ = r.focus(1001);
    let _ = r.find_query("alpha");
    assert_eq!(
        r.reader.find.docs.len(),
        1,
        "the cold search cached the doc index"
    );
    r.reader.find_invalidate_doc(DocId(1));
    assert!(r.reader.find.docs.is_empty());

    let results = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&results);
    let listener = Arc::new(move |done: crate::find::FindDone| {
        sink.lock().unwrap().push(done);
    });
    let mut r = rig_build(find_page(), WebEngine::None, Some(listener));
    let _ = r.focus(1001);
    let _ = r.key(CoreCmd::BrowseFind);
    for c in "alpha".chars() {
        let _ = r.entry(c);
    }
    let _ = r.reserved(ReservedKey::Accept);
    assert!(r.reader.find.pending.is_some());
    r.reader.find_invalidate_doc(DocId(1));
    assert!(r.reader.find.pending.is_none());
}

#[test]
fn f3_after_a_cancelled_find_starts_from_the_new_cursor_position() {
    use std::sync::{Condvar, Mutex};
    let slot: Arc<(Mutex<Option<crate::find::FindDone>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let sink = Arc::clone(&slot);
    let listener = Arc::new(move |done: crate::find::FindDone| {
        let (m, c) = &*sink;
        *m.lock().unwrap() = Some(done);
        c.notify_one();
    });
    let mut r = rig_build(find_page(), WebEngine::None, Some(listener));
    let _ = r.focus(1001);
    let _ = r.find_query("First alpha line");
    let old_gen = r
        .reader
        .find
        .pending
        .as_ref()
        .expect("cold find pending")
        .find
        .generation;
    // Move down three lines, to "Third beta line": the pending find is cancelled.
    for _ in 0..3 {
        let _ = r.key(CoreCmd::BrowseCursorNextLine);
    }
    assert!(r.reader.find.pending.is_none());
    let fx = r.key(CoreCmd::BrowseFindNext);
    let _ = fx;
    let want = r
        .reader
        .find
        .pending
        .as_ref()
        .expect("F3 starts a new find from the new position")
        .find
        .generation;
    assert_ne!(want, old_gen);
    let done = {
        let (m, c) = &*slot;
        let mut guard = m.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(d) = guard.take()
                && d.generation == want
            {
                break d;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "find worker did not answer");
            let (g, _) = c.wait_timeout(guard, left).unwrap();
            guard = g;
        }
    };
    let fx = r.reader.handle(ReaderMsg::Find(done), r.now);
    let said = spoken(&fx).join(" | ");
    // The match is above the new cursor position: forward wraps once to it.
    assert!(said.contains("wrapped"), "{said}");
    assert!(said.contains("First alpha line"), "{said}");
    assert!(said.contains("match 1 of 1"), "{said}");
}

#[test]
fn a_cold_document_find_survives_the_release_of_its_submitting_key() {
    use std::sync::{Condvar, Mutex};
    let slot: Arc<(Mutex<Option<crate::find::FindDone>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let sink = Arc::clone(&slot);
    let listener = Arc::new(move |done: crate::find::FindDone| {
        let (m, c) = &*sink;
        *m.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done);
        c.notify_one();
    });
    let mut r = rig_build(find_page(), WebEngine::None, Some(listener));
    let _ = r.focus(1001);
    let _ = r.key(CoreCmd::BrowseFind);
    for c in "alpha".chars() {
        let _ = r.entry(c);
    }
    let _ = r.reserved(ReservedKey::Accept);
    let generation = r
        .reader
        .find
        .pending
        .as_ref()
        .expect("cold document find pending")
        .find
        .generation;
    // The Enter release follows the press in production; it must not cancel the job.
    let _ = r.release_key();
    assert_eq!(
        r.reader.find.pending.as_ref().map(|p| p.find.generation),
        Some(generation),
        "a key release must not cancel the find it started"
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
            assert!(!left.is_zero(), "find worker did not answer");
            let (g, _) = c
                .wait_timeout(guard, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = g;
        }
    };
    let fx = r.reader.handle(ReaderMsg::Find(done), r.now);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("First alpha line"), "{said}");
    assert!(said.contains("match 1 of 2"), "{said}");
}

fn secret_page() -> Vec<DocDelta> {
    use gorca_model::sem::{Group, GroupMask, SemFlags, SemRole};
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Secret page"));
    let para = block(src(2, Role::Paragraph, Some(1002)));
    let mut before = run(4, "visible before");
    before.local = Some(LocalId(1004));
    let mut rec = gorca_model::sem::SrcRecord::default();
    rec.sem.role = SemRole::TextBox;
    rec.sem.flags |= SemFlags::SECRET | SemFlags::FOCUSABLE;
    rec.name = Some(Arc::from("Password"));
    rec.known = GroupMask::EMPTY.with(Group::Role).with(Group::Flags);
    let mut field = src(3, Role::TextEntry, Some(1003));
    field.rec = Some(Arc::new(rec));
    field.synth_role = SemRole::TextBox;
    field.name = Some(Arc::from("Password"));
    field.states |= StateSet::FOCUSABLE | StateSet::EDITABLE;
    let secret_child = run(6, "canary secret");
    let mut after = run(5, " visible after");
    after.local = Some(LocalId(1005));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![body, para, before, field, after, secret_child]),
        kids(1, &[2]),
        kids(2, &[4, 3, 5]),
        kids(3, &[6]),
        DocDelta::Settled { batch: 1 },
    ]
}

#[test]
fn find_on_a_document_never_matches_or_speaks_a_secret_field_canary() {
    let mut r = rig_with(secret_page());
    let _ = r.focus(1001);
    let _ = r.find_query("visible");
    // The document fusion marks the password field secret (even with the record's role only).
    let secret_nodes = r.docs.get(DocId(1)).expect("doc").read.with(|d| {
        let mut n = 0usize;
        for id in d.preorder() {
            if crate::speakable::secret(d, id) {
                n += 1;
            }
        }
        n
    });
    assert!(
        secret_nodes >= 1,
        "the password field must be secret in the doc"
    );
    let fx = r.find_query("canary");
    let said = spoken(&fx).join(" | ");
    assert_eq!(said, "no matches", "{said}");
    let fx = r.find_query("secret");
    let said = spoken(&fx).join(" | ");
    assert_eq!(said, "no matches", "{said}");
}

// ---- elements list (M15 S-8, ADR-0034 section 2.4) ------------------------------------------

/// body "Just text page"(1) -> p(2) "Just text"(3): no headings, links, landmarks, fields,
/// buttons or tables.
fn only_text_page() -> Vec<DocDelta> {
    let mut body = block(src(1, Role::DocumentWeb, Some(1001)));
    body.name = Some(Arc::from("Just text page"));
    let para = block(src(2, Role::Paragraph, Some(2001)));
    vec![
        DocDelta::Reset {
            root: SrcNodeId(1),
            nav_id: 1,
        },
        DocDelta::Upsert(vec![body, para, run(3, "Just text")]),
        kids(1, &[2]),
        kids(2, &[3]),
        DocDelta::Settled { batch: 1 },
    ]
}

#[test]
fn elements_list_opens_with_title_first_item_and_moves_the_cursor_on_accept() {
    let mut r = rig();
    let _ = r.focus(1006);
    assert!(matches!(r.mode(), WebMode::Browse { .. }));
    let fx = r.key(CoreCmd::BrowseElementsList);
    assert!(matches!(r.reader.mode(), Mode::Chooser { .. }));
    let said = spoken(&fx);
    assert_eq!(said.len(), 1, "{said:?}");
    let first = &said[0];
    assert!(first.contains("elements list"), "{first}");
    assert!(first.contains("Welcome"), "{first}");
    assert!(first.contains("level 1"), "{first}");
    assert!(first.contains("1 of 2"), "{first}");
    assert!(first.contains("headings, 2 items"), "{first}");

    let fx = r.reserved(ReservedKey::Accept);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Welcome"), "{said}");
    assert!(said.contains("heading level 1"), "{said}");
}

#[test]
fn elements_list_activate_secondary_on_a_link_clicks_the_doc_node() {
    let mut r = rig();
    let _ = r.focus(1006);
    let _ = r.key(CoreCmd::BrowseElementsList);
    let fx = r.key(CoreCmd::ChooserCategoryNext);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("the docs"), "{said}");
    assert!(said.contains("link"), "{said}");
    assert!(said.contains("1 of 1"), "{said}");

    let fx = r.reserved(ReservedKey::AcceptSecondary);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    let link = r.join.get(nk(1006)).expect("link joined").1;
    assert!(
        effects_web(&fx).iter().any(|e| matches!(
            e,
            WebEffect::Act { doc: DocId(1), node, act: DocAction::Activate(act) }
                if *node == link && act.intent == gorca_model::ActivateIntent::Primary
        )),
        "{:?}",
        effects_web(&fx)
    );
}

#[test]
fn elements_list_activate_secondary_on_a_field_focuses_it_in_focus_mode() {
    let mut r = rig();
    let _ = r.focus(1006);
    let _ = r.key(CoreCmd::BrowseElementsList);
    let _ = r.key(CoreCmd::ChooserCategoryNext);
    let fx = r.key(CoreCmd::ChooserCategoryNext);
    let said = spoken(&fx).join(" | ");
    assert!(said.contains("Name"), "{said}");
    assert!(said.contains("edit"), "{said}");
    assert!(said.contains("1 of 1"), "{said}");

    let fx = r.reserved(ReservedKey::AcceptSecondary);
    let edit = r.join.get(nk(1014)).expect("edit joined").1;
    let WebMode::Focus {
        doc: DocId(1),
        node,
        cause: FocusCause::Auto,
        ..
    } = r.mode()
    else {
        panic!("{:?}", r.mode());
    };
    assert_eq!(node, edit);
    assert!(
        effects_web(&fx).iter().any(|e| matches!(
            e,
            WebEffect::Act { doc: DocId(1), node, act: DocAction::Focus } if *node == edit
        )),
        "{:?}",
        effects_web(&fx)
    );
}

#[test]
fn elements_list_on_a_page_with_no_elements_says_no_elements_without_opening() {
    let mut r = rig_with(only_text_page());
    r.mirror.apply(
        SnapshotBatch {
            nodes: vec![snap(
                2001,
                Role::Paragraph,
                "Just text",
                StateSet::FOCUSABLE,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = r.focus(2001);
    assert!(
        matches!(r.mode(), WebMode::Browse { .. }),
        "{:?} {:?}",
        r.mode(),
        spoken(&fx)
    );
    let fx = r.key(CoreCmd::BrowseElementsList);
    assert_eq!(spoken(&fx), ["no elements"]);
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    assert!(effects_web(&fx).is_empty());
}

// ---- S-9a: virtual selection, Ctrl+C gate and clipboard copy --------------------------------

fn ctrl_c_chord() -> Chord {
    Chord {
        keysym: 0x63,
        modifiers: Modifiers::CONTROL,
    }
}

fn clipboard_sets(fx: &ReaderEffects) -> Vec<(u64, String)> {
    fx.iter()
        .filter_map(|e| {
            if let ReaderEffect::Clipboard(crate::ClipboardEffect::Set { req, text, .. }) = e {
                Some((*req, text.as_str().to_owned()))
            } else {
                None
            }
        })
        .collect()
}

fn clip_written(req: u64) -> ReaderMsg {
    ReaderMsg::Background(crate::BackgroundMsg::Clipboard(crate::ClipboardMsg::Done {
        req,
        result: Ok(crate::ClipboardOutcome::Written),
    }))
}

fn owner_changed() -> ReaderMsg {
    ReaderMsg::Background(crate::BackgroundMsg::Clipboard(
        crate::ClipboardMsg::OwnerChanged,
    ))
}

impl Rig {
    /// An unswallowed Ctrl+C reaching the page (pass-to-app key).
    fn ctrl_c(&mut self) -> ReaderEffects {
        self.pass_control(54, 0x63)
    }

    /// An unswallowed Ctrl+<key> reaching the page with an explicit keycode and keysym.
    fn pass_control(&mut self, keycode: u16, keysym: u32) -> ReaderEffects {
        self.now += Duration::from_millis(50);
        let ev = KeyEvent {
            keycode,
            keysym,
            unichar: 0,
            modifiers: Modifiers::CONTROL,
            pressed: true,
        };
        self.reader.handle(
            ReaderMsg::Key(KeyIntent {
                event: ev,
                class: KeyClass::PassToApp,
                kind: PressKind::Press,
                repeat: 1,
                chord: None,
                at: self.now,
                epoch: Epoch(self.epoch.current().0 + 1),
            }),
            self.now,
        )
    }
}

#[test]
fn the_selection_model_defaults_to_virtual_and_a_user_toggle_wins_over_settings() {
    let mut r = rig();
    let b = r.reader.web.as_ref().expect("browse state");
    assert_eq!(b.model, SelectionModel::Virtual);
    assert_eq!(b.settings.selection_model, SelectionModel::Virtual);
    r.focus(1006);
    Arc::make_mut(&mut r.reader.cmd.effective)
        .browse
        .selection_model = gorca_config::SelectionModel::Native;
    let mut fx = ReaderEffects::new();
    assert!(r.reader.sync_selection_model_from_settings(&mut fx));
    assert_eq!(
        r.reader.web.as_ref().expect("browse state").model,
        SelectionModel::Native
    );
    // The user toggles back: a later settings update no longer seeds the run (QS-1).
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    assert_eq!(spoken(&fx), ["virtual selection"]);
    assert_eq!(
        r.reader.web.as_ref().expect("browse state").model,
        SelectionModel::Virtual
    );
    let mut fx = ReaderEffects::new();
    assert!(!r.reader.sync_selection_model_from_settings(&mut fx));
    assert_eq!(
        r.reader.web.as_ref().expect("browse state").model,
        SelectionModel::Virtual
    );
}

#[test]
fn ctrl_c_is_grabbed_only_in_virtual_copy_and_native_owner_change_announces_copied() {
    let mut r = rig();
    r.reader.keys.gated = vec![gorca_core_gated()];
    let _ = r.focus(1006);
    assert!(r.reader.virtual_copy_gate_open());
    assert_ne!(
        r.reader.keys.open_gates & crate::RuntimeGate::VirtualCopy.bit(),
        0
    );
    let grabs = r.reader.current_grabs();
    assert!(
        grabs.contains(0x63, Modifiers::CONTROL),
        "Ctrl+C grabbed in virtual browse: {:?}",
        grabs.chords
    );
    // Switch to native: the probe succeeds and Ctrl+C leaves the grab set.
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    let req = last_select_req(&fx).expect("probe");
    let fx = r
        .reader
        .handle(selection_done(req, SelOutcome::Done), r.now);
    assert_eq!(spoken(&fx), ["native selection"]);
    assert!(!r.reader.virtual_copy_gate_open());
    assert_eq!(
        r.reader.keys.open_gates & crate::RuntimeGate::VirtualCopy.bit(),
        0
    );
    let grabs = last_grabs(&fx).expect("grab set after switching model");
    assert!(
        !grabs.contains(0x63, Modifiers::CONTROL),
        "Ctrl+C reaches the browser in native mode"
    );
    // An unswallowed Ctrl+C followed by an owner change within 500 ms says "copied".
    let fx = r.ctrl_c();
    assert!(spoken(&fx).is_empty());
    let fx = r.reader.handle(owner_changed(), r.now);
    assert_eq!(spoken(&fx), ["copied"]);
    // After the 500 ms window the owner change is not ours.
    let _ = r.ctrl_c();
    r.now += Duration::from_millis(501);
    let fx = r.reader.handle(owner_changed(), r.now);
    assert!(spoken(&fx).is_empty());
    // Back to virtual: gorca settles the clipboard from its queue, not the owner signal.
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    assert_eq!(spoken(&fx), ["virtual selection"]);
    let grabs = last_grabs(&fx).expect("grab set after switching model");
    assert!(grabs.contains(0x63, Modifiers::CONTROL));
    let _ = r.ctrl_c();
    let fx = r.reader.handle(owner_changed(), r.now);
    assert!(spoken(&fx).is_empty());
}

fn gorca_core_gated() -> crate::GatedGrabs {
    crate::GatedGrabs {
        gate: crate::RuntimeGate::VirtualCopy,
        chords: vec![ctrl_c_chord()],
        exact: Vec::new(),
    }
}

#[test]
fn native_copy_is_recognized_by_physical_key_and_layout_independent_keysym() {
    let mut r = rig();
    r.reader.keys.gated = vec![gorca_core_gated()];
    let _ = r.focus(1006);
    // Switch to native selection.
    let fx = r.key(CoreCmd::BrowseNativeSelectionToggle);
    let req = last_select_req(&fx).expect("probe");
    let _ = r
        .reader
        .handle(selection_done(req, SelOutcome::Done), r.now);
    // Greek layout: Ctrl produces χ (0x3c7) on the physical C key. The keycode still identifies
    // the copy shortcut, so the owner-change announcement works.
    let _ = r.pass_control(54, 0x3c7);
    let fx = r.reader.handle(owner_changed(), r.now);
    assert_eq!(spoken(&fx), ["copied"]);
    // A non-C physical key whose layout assigns another keysym is not a copy.
    let _ = r.pass_control(38, 0x3c7);
    let fx = r.reader.handle(owner_changed(), r.now);
    assert!(spoken(&fx).is_empty(), "only the copy chord is recognized");
    // The Latin keysym on a layout-reassigned keycode is still recognized.
    let _ = r.pass_control(38, 0x63);
    let fx = r.reader.handle(owner_changed(), r.now);
    assert_eq!(spoken(&fx), ["copied"]);
}

#[test]
fn browse_copy_projects_the_selection_and_native_mode_needs_copy_as_text() {
    let mut r = rig();
    let _ = r.focus(1006);
    let _ = r.key(CoreCmd::BrowseSelectAll);
    let fx = r.key(CoreCmd::BrowseCopy);
    let (req, text) = clipboard_sets(&fx)[0].clone();
    assert!(text.contains("Welcome"), "{text:?}");
    assert!(text.contains("Read the docs now."), "{text:?}");
    assert!(text.contains("Details"), "{text:?}");
    assert!(text.contains("Last line"), "{text:?}");
    assert!(!text.starts_with('\n'));
    let fx = r.reader.handle(clip_written(req), r.now);
    assert_eq!(spoken(&fx), ["copied"]);
    // An empty selection says so and calls no sink.
    let mut r2 = rig();
    let _ = r2.focus(1006);
    let fx = r2.key(CoreCmd::BrowseCopy);
    assert!(clipboard_sets(&fx).is_empty());
    assert_eq!(spoken(&fx), ["no selection"]);
    // In native mode `browse.copy` is silent (Ctrl+C belongs to the browser), while
    // `browse.copy_as_text` still copies the projection.
    let mut r3 = rig();
    let _ = r3.focus(1006);
    let fx = r3.key(CoreCmd::BrowseNativeSelectionToggle);
    let req = last_select_req(&fx).expect("probe");
    let _ = r3
        .reader
        .handle(selection_done(req, SelOutcome::Done), r3.now);
    let _ = r3.key(CoreCmd::BrowseSelectAll);
    assert_eq!(
        r3.reader.web.as_ref().expect("browse state").model,
        SelectionModel::Native
    );
    let fx = r3.key(CoreCmd::BrowseCopy);
    assert!(clipboard_sets(&fx).is_empty());
    assert!(
        spoken(&fx).is_empty(),
        "not even a refusal: the browser owns Ctrl+C"
    );
    let fx = r3.key(CoreCmd::BrowseCopyAsText);
    let (_, text) = clipboard_sets(&fx)[0].clone();
    assert!(text.contains("Welcome"), "{text:?}");
}

#[test]
fn private_window_notice_asks_the_owning_app_to_mark_the_window_subtree_secret() {
    let mut r = rig();
    let window = nk(9001);
    let fx = r.reader.handle(
        ReaderMsg::Doc(DocNotice::PrivateWindow {
            doc: DocId(1),
            window,
        }),
        r.now,
    );
    assert!(
        effects_web(&fx)
            .iter()
            .any(|w| matches!(w, WebEffect::SecretWindow { window: w } if *w == window)),
        "the notice must reach the owning app actor: {fx:?}"
    );
}

#[test]
fn braille_route_on_a_displayed_browse_line_switches_back_to_browse() {
    let (mut r, _record) = rig_with_braille();
    let _ = r.focus(1006);
    let fx = r.key(CoreCmd::BrowseCursorNextChar);
    let shows = braille_shows(&fx);
    let last = shows.last().cloned().expect("browse braille");
    assert_eq!(last.kind, gorca_output_api::PresentKind::Browse);
    let span = last.regions[0]
        .route
        .spans()
        .first()
        .cloned()
        .expect("browse route span");
    assert!(
        matches!(
            span.dest,
            gorca_braille::RouteDest::Browse { doc } if doc == DocId(1)
        ),
        "{:?}",
        span.dest
    );
    let scalar = span.src.end.saturating_sub(1);
    let hit = span.route_at(scalar);
    let old_off = cursor_off(&r);

    let fx = r.key(CoreCmd::BrowseToggle);
    assert!(
        matches!(r.mode(), WebMode::Focus { .. }),
        "{:?} {:?}",
        r.mode(),
        spoken(&fx)
    );
    assert_eq!(r.reader.mode(), Mode::Focus);

    let fx = braille_route(&mut r, last.id, hit);
    assert!(matches!(r.mode(), WebMode::Browse { .. }), "{:?}", r.mode());
    assert!(matches!(r.reader.mode(), Mode::Browse { .. }));
    let new_off = cursor_off(&r);
    assert_ne!(new_off, old_off, "the browse cursor moved to the hit");
    let shown = braille_shows(&fx);
    let fresh = shown.last().cloned().expect("re-brailled after route");
    assert_eq!(fresh.kind, gorca_output_api::PresentKind::Browse);
    assert_ne!(fresh.id, last.id);
    assert!(fresh.cursor.is_some());
    assert!(matches!(
        fresh.regions[0].route.spans()[0].dest,
        gorca_braille::RouteDest::Browse { doc: DocId(1) }
    ));
    assert!(
        !effects_web(&fx)
            .iter()
            .any(|w| matches!(w, WebEffect::Act { .. })),
        "routing never activates a link"
    );
    assert_eq!(r.reader.braille.route_denied, 0);
}
