// SPDX-License-Identifier: GPL-3.0-or-later
//! Experimental representation preview integration (ADR-0036 §4.1–4.2): gates, summary,
//! alternative jump, coverage chooser, cold worker completion and privacy canaries.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::wildcard_enum_match_arm,
    clippy::match_wildcard_for_single_variants,
    clippy::items_after_statements,
    clippy::manual_assert_eq
)]

use std::sync::Arc;
use std::time::Instant;

use gorca_graph::types::EdgeKind;
use gorca_graph::{GraphKeys, GraphScope, GraphSnapshot, NodeFeatures, TOOLKIT_GTK, pack_flags};
use gorca_mirror::{ApplyOrigin, MirrorRead};
use gorca_model::sem::{SemEntry, SemFlags, SemRole, Semantics};
use gorca_model::{ChildList, DocId, NodeSem, NodeSnapshot, PropMask, SnapshotBatch};
use gorca_represent::units::{Availability, Milli};

use super::chooser_prompt::type_text;
use super::*;
use crate::browse::{Scope, WebMode};
use crate::chooser::{ChooserPhase, TAG_REPRESENT, key_tag};
use crate::focus::FocusState;
use crate::mode::{ModeMsg, WebCursor};
use crate::reader::BackgroundMsg;
use crate::representation::{
    DEFAULT_CONTEXT, FieldKey, ReprError, ReprReply, ReprRequest, ReprRequestKind,
    RepresentationRuntime, ScopeField, ScopeNodeRef, fixture_key,
};
use crate::review::cursor::ReviewNode;
use crate::review::{ReviewCursor, ReviewFrom, ReviewKind, ReviewOrigin};

const CANARY: &str = "hunter2-canary";
const REDACTED_CANARY: &str = "redacted-canary";

fn sem_snap(
    n: u64,
    role: SemRole,
    name: &str,
    parent: Option<u64>,
    kids: &[u64],
    secret: bool,
) -> Arc<NodeSnapshot> {
    let entry = Arc::new(SemEntry {
        sem: Semantics {
            role,
            flags: if secret {
                SemFlags::SECRET
            } else {
                SemFlags::empty()
            },
            ..Default::default()
        },
        name: (!name.is_empty()).then(|| Arc::from(name)),
        ..Default::default()
    });
    Arc::new(
        NodeSnapshot::new(key(n), Freshness::Fresh { at: Instant::now() })
            .with_name((!name.is_empty()).then(|| Arc::from(name)))
            .with_parent(parent.map(key))
            .with_children(ChildList::Known(kids.iter().map(|k| key(*k)).collect()))
            .with_have(PropMask::PRESENT | PropMask::CHILDREN | PropMask::PARENT)
            .with_sem(NodeSem {
                rec: None,
                entry: Some(entry),
            }),
    )
}

/// Focus fixture with an application root, one window (2) and five children:
/// 4 Alpha (text), 5 Formula (math, focused), 6 Diagram (figure), 7 secret canary,
/// 8 redacted canary.
fn preview_setup(rt: RepresentationRuntime) -> Fx {
    let mut f = fixture_with_representation(rt);
    f.reader.dir.set_root(app(), Some(key(1)));
    f.writer.set_graph_meta(gorca_graph::GraphMeta::new(
        gorca_graph::AppStableId::from_name("org.example.Preview"),
        TOOLKIT_GTK,
        false,
    ));
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                sem_snap(1, SemRole::Application, "Preview", None, &[2], false),
                sem_snap(
                    2,
                    SemRole::Window,
                    "Preview window",
                    Some(1),
                    &[4, 5, 6, 7, 8],
                    false,
                ),
                sem_snap(4, SemRole::StaticText, "Alpha", Some(2), &[], false),
                sem_snap(5, SemRole::Math, "Formula", Some(2), &[], false),
                sem_snap(6, SemRole::Img, "Diagram", Some(2), &[], false),
                sem_snap(7, SemRole::Paragraph, CANARY, Some(2), &[], true),
                sem_snap(8, SemRole::Paragraph, REDACTED_CANARY, Some(2), &[], false),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(5) }),
        f.now,
    );
    drop(fx);
    f
}

fn avail_warm() -> Availability {
    [Milli::ONE, Milli::ZERO, Milli::ZERO]
}

fn preview_node(role: SemRole, name_len: u16, text_len: u32, redacted: bool) -> NodeFeatures {
    NodeFeatures {
        role: role as u16,
        flags: pack_flags(0, true, 0),
        redacted,
        name_len,
        text_len,
        ..NodeFeatures::default()
    }
}

/// Build and insert a warm ready field for the focused surface (window key 2), aligned with
/// the live mirror targets. `secret_alt` points the partial node's alternative at the secret
/// target instead of Alpha.
fn insert_field(f: &mut Fx, rt: &RepresentationRuntime, secret_alt: bool) -> FieldKey {
    let surface = key(2);
    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let revision = MirrorRead::revision(&handle);
    let scope = GraphScope::Surface(surface);
    let nodes = vec![
        preview_node(SemRole::Paragraph, 5, 10, false),
        preview_node(SemRole::Math, 7, 0, false),
        preview_node(SemRole::Img, 0, 0, false),
        preview_node(SemRole::Paragraph, CANARY.len() as u16, 10, false),
        preview_node(SemRole::Paragraph, 0, 0, true),
        preview_node(SemRole::Window, 14, 0, false),
    ];
    let graph = GraphSnapshot {
        scope,
        built_at: Instant::now(),
        epoch: rt.epoch(),
        revision,
        nodes: nodes.into(),
        // Node 1 (Partial Math) has Child to Covered 0; node 2 (Uncovered Img) has
        // DescribedBy to the same Covered node (psi=0, and Uncovered never stores an alt).
        edge_offsets: vec![0, 0, 1, 2, 2, 2, 2].into(),
        edge_targets: vec![0, 0].into(),
        edge_kinds: vec![EdgeKind::Child, EdgeKind::DescribedBy].into(),
        truncated: false,
    };
    let availability = avail_warm();
    let context = DEFAULT_CONTEXT;
    let snapshot = Arc::new(gorca_represent::build_field(
        &graph,
        availability,
        context,
        rt.params(),
    ));
    assert!(
        snapshot.node(1).unwrap().alternative().is_some(),
        "partial node has an alternative"
    );
    let field_key = FieldKey::new(
        scope,
        revision,
        rt.epoch(),
        &availability,
        &context,
        rt.params(),
    );
    let targets: Vec<ScopeNodeRef> = [4u64, 5, 6, 7, 8, 2]
        .into_iter()
        .map(|n| ScopeNodeRef {
            scope,
            node: ReviewNode::Node(key(n)),
        })
        .collect();
    let snapshot = if secret_alt {
        // Point the alternative at the secret target index 3 instead of Alpha (index 0).
        let mut nodes2 = (*snapshot).clone();
        let node_fields = Arc::make_mut(&mut nodes2.nodes);
        node_fields[1].alt_target = 3;
        Arc::new(nodes2)
    } else {
        snapshot
    };
    let field = Arc::new(ScopeField {
        key: field_key,
        snapshot,
        targets: targets.into(),
        rev: revision,
        epoch: rt.epoch(),
    });
    assert_eq!(rt.insert_ready(field), 0);
    field_key
}

fn spoken_text(fx: &ReaderEffects) -> String {
    spoken(fx).join(" ")
}

fn braille_effects(fx: &ReaderEffects) -> usize {
    fx.iter()
        .filter(|e| matches!(e, ReaderEffect::Braille(_)))
        .count()
}

fn browse_doc_fixture(rt: RepresentationRuntime) -> Fx {
    use gorca_doc::web::{NodeData, NodeSpec, SubtreeSpec};
    let mut entry = SemEntry::default();
    entry.sem.role = SemRole::Paragraph;
    entry.sem.flags |= SemFlags::SECRET;
    let secret_data = Arc::new(NodeData {
        sem: Some(Arc::new(entry)),
        ..NodeData::default()
    });
    browse_doc_fixture_with(
        rt,
        vec![
            SubtreeSpec::leaf(
                NodeSpec::new(SemRole::Heading)
                    .level(1)
                    .name("Garden notes"),
            ),
            SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText).text(
                    "Tomatoes grow in warm soil. Water the garden every morning.                      Apples ripen in the autumn sun. Herbs need little care.                      Beans climb the wooden fence. Lettuce prefers cool shade.",
                ),
            ),
            SubtreeSpec::leaf(
                NodeSpec::new(SemRole::Paragraph)
                    .text(CANARY)
                    .data(secret_data),
            ),
        ],
    )
}

fn browse_doc_fixture_with(
    rt: RepresentationRuntime,
    children: Vec<gorca_doc::web::SubtreeSpec>,
) -> Fx {
    use gorca_doc::web::{DocOp, NodeSpec, SubtreeSpec, WebDoc, channel_from};
    let mut f = fixture_with_representation(rt);
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), children);
    let mut doc = WebDoc::new(11);
    doc.apply(&DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .expect("doc insert");
    let (_writer, read) = channel_from(doc);
    let docs = Arc::new(crate::DocDirectory::new());
    let (ctl, _ctl_rx) = gorca_rt::mpsc::channel(1);
    let (events, _events_rx) = gorca_rt::mpsc::channel(1);
    docs.insert(crate::doc_actor::DocHandle {
        doc: DocId(1),
        app: app(),
        root: key(1),
        engine: gorca_model::WebEngine::None,
        read,
        ctl,
        events,
        orphans: Arc::default(),
        repair_flag: Arc::default(),
        timeline: Arc::default(),
    });
    f.reader = f
        .reader
        .with_web(Arc::clone(&docs), Arc::new(crate::WebJoin::new()));
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterBrowse { doc: DocId(1) }),
        f.now,
    );
    f.reader.web.as_mut().expect("web state").mode = WebMode::Browse {
        doc: DocId(1),
        cur: WebCursor {
            node: gorca_model::DocNodeId::from_parts(0, 0),
            local: 0,
        },
        scope: Scope::Document,
        sticky: false,
    };
    f
}

#[test]
fn gist_command_discloses_scope_and_length_expands_and_never_speaks_secret_content() {
    let rt = RepresentationRuntime::cache_only(true, true);
    let mut f = browse_doc_fixture(rt);
    assert!(f.reader.representation.summaries_enabled());
    let fx = f.run(CoreCmd::BrowseGist, 1);
    let said = spoken_text(&fx);
    assert!(
        said.contains("summary of the document, 3 of 7 sentences"),
        "{said:?}"
    );
    assert!(said.contains("repeat to expand"), "{said:?}");
    assert!(said.contains("secret block omitted"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    let expanded = spoken_text(&f.run(CoreCmd::BrowseGist, 2));
    assert!(
        expanded.contains("expanded summary of the document"),
        "{expanded:?}"
    );
    assert!(!expanded.contains("repeat to expand"), "{expanded:?}");
    assert!(!expanded.contains(CANARY), "{expanded:?}");
    assert!(expanded.len() > said.len());
    // Deterministic: repeating the command yields the same utterance.
    let again = spoken_text(&f.run(CoreCmd::BrowseGist, 2));
    assert_eq!(expanded, again);
}

#[test]
fn gist_command_fails_closed_off_scope_and_without_content() {
    let mut f = fixture();
    assert_eq!(
        spoken_text(&f.run(CoreCmd::BrowseGist, 1)),
        "preview disabled"
    );
    let rt = RepresentationRuntime::cache_only(true, true);
    let mut f = fixture_with_representation(rt);
    assert_eq!(
        spoken_text(&f.run(CoreCmd::BrowseGist, 1)),
        "gist unavailable"
    );
}

#[test]
fn gist_command_reports_the_candidate_limit_instead_of_no_content() {
    let rt = RepresentationRuntime::cache_only(true, true);
    let children: Vec<gorca_doc::web::SubtreeSpec> = (0..513)
        .map(|i| {
            let text = format!("Paragraph number {i} with enough words for a sentence.");
            gorca_doc::web::SubtreeSpec::leaf(
                gorca_doc::web::NodeSpec::new(SemRole::Paragraph).text(&text),
            )
        })
        .collect();
    let mut f = browse_doc_fixture_with(rt, children);
    let said = spoken_text(&f.run(CoreCmd::BrowseGist, 1));
    assert!(said.contains("gist too large"), "{said:?}");
    assert!(said.contains("512"), "{said:?}");
    assert!(!said.contains("no content to summarize"), "{said:?}");
}

#[test]
fn preview_commands_are_gated_off_by_default() {
    let mut f = fixture();
    for cmd in [
        CoreCmd::InfoCoverage,
        CoreCmd::BrowseCoverageList,
        CoreCmd::BrowseCoverageAlternative,
    ] {
        let fx = f.run(cmd, 1);
        assert_eq!(spoken_text(&fx), "preview disabled", "{}", cmd.name());
    }
    // Planned 0.6c/stretch commands are gated by their flags too and never crash.
    for cmd in [CoreCmd::BrowseRelated, CoreCmd::BrowseGist] {
        let fx = f.run(cmd, 1);
        assert!(!fx.is_empty(), "{} has a note", cmd.name());
    }
    f.reader.refresh_open_gates();
    assert_eq!(
        f.reader.keys.open_gates & crate::commands::RuntimeGate::Preview.bit(),
        0
    );

    let rt = RepresentationRuntime::cache_only(true, true);
    let mut f = fixture_with_representation(rt);
    f.reader.refresh_open_gates();
    let gates = f.reader.keys.open_gates;
    assert_ne!(gates & crate::commands::RuntimeGate::Preview.bit(), 0);
    assert_ne!(gates & crate::commands::RuntimeGate::Related.bit(), 0);
    assert_ne!(gates & crate::commands::RuntimeGate::Summaries.bit(), 0);
}

#[test]
fn warm_coverage_summary_reports_counts_classes_and_alternative() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    let _key = insert_field(&mut f, &rt, false);

    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("window:"), "{said:?}");
    assert!(said.contains("2 covered"), "{said:?}");
    assert!(said.contains("1 partial"), "{said:?}");
    assert!(said.contains("1 uncovered"), "{said:?}");
    assert!(said.contains("0 unknown"), "{said:?}");
    assert!(
        said.contains("4 nodes"),
        "redacted and structural nodes are excluded from the counted total: {said:?}"
    );
    assert!(
        !said.contains("text content"),
        "single press is the compact summary"
    );
    assert!(!said.contains(CANARY));

    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("text content"), "{said:?}");
    assert!(said.contains("math"), "{said:?}");
    assert!(said.contains("nearest child alternative"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(
        !said.contains(CANARY),
        "secret label must never be spoken: {said:?}"
    );
    // Braille is not active in this fixture: preview speech never emits a braille show.
    assert_eq!(braille_effects(&fx), 0);
    // The preview uses the explicit Preview reason in its IR and records it for explain.
    assert!(matches!(f.reader.mode(), Mode::Focus));
    let last = f.reader.last_ir.lock().unwrap();
    let (_, ir) = last.as_ref().expect("preview IR recorded");
    assert_eq!(ir.ir().reason, gorca_present::Reason::Preview);
    assert!(!format!("{:?}", ir.ir()).contains(CANARY));
    drop(last);
    let fx = f.run(CoreCmd::DebugExplainLast, 1);
    assert!(!spoken_text(&fx).contains(CANARY));
}

#[test]
fn coverage_content_views_are_cold_then_warm_without_late_speech() {
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        false,
        false,
        true,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x44; 32]),
    );
    let mut rx = rx.expect("enabled runtime has a queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("content views not ready yet"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    let req = rx
        .try_recv()
        .expect("the cold second press queues a content build");
    assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    assert!(
        spoken(&fx).is_empty(),
        "a content build reply is silent without a waiting chooser"
    );
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("content views:"), "{said:?}");
    assert!(said.contains("text") && said.contains("layout"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    assert!(
        rx.try_recv().is_err(),
        "the warm content view counts need no rebuild"
    );
}

#[test]
fn coverage_alternative_jumps_and_speaks_destination() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("nearest child alternative"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(
        matches!(f.reader.mode(), Mode::Review { .. }),
        "jump enters review"
    );
    let node = match f.reader.mode() {
        Mode::Review { cursor, .. } => cursor.nav,
        _ => panic!("review mode expected"),
    };
    assert_eq!(node, ReviewNode::Node(key(4)));
}

#[test]
fn coverage_alternative_never_leaks_a_secret_target() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, true);
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "no covered alternative");
    assert!(matches!(f.reader.mode(), Mode::Focus));
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("no covered alternative"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
}

#[test]
fn coverage_chooser_lists_categories_filters_and_jumps_to_covered_node() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);

    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let said = spoken_text(&fx);
    assert!(said.contains("scope coverage"), "{said:?}");
    assert!(said.contains("Uncovered"), "{said:?}");
    assert!(said.contains("Diagram"), "{said:?}");
    assert!(!said.contains(CANARY));
    assert!(!said.contains(REDACTED_CANARY));

    // Categories are ordered Uncovered, Partial, Covered (Unknown omitted when empty).
    let fx = f.run(CoreCmd::ChooserCategoryNext, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("Partial"), "{said:?}");
    assert!(said.contains("Formula"), "{said:?}");
    let fx = f.run(CoreCmd::ChooserCategoryNext, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("Covered"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains(CANARY), "secret item skipped: {said:?}");
    assert!(!said.contains(REDACTED_CANARY));

    // Filtering by the secret canary yields no matches (coverage closes) and never shows it.
    let fxs = type_text(&mut f, "hunter2");
    for out in &fxs {
        assert!(!spoken_text(out).contains(CANARY));
    }
    assert!(
        fxs.iter()
            .any(|out| spoken_text(out).contains("no coverage items")),
        "the secret canary matches no visible item: {:?}",
        fxs.iter().map(spoken_text).collect::<Vec<_>>()
    );
    assert!(
        f.reader.chooser.is_none(),
        "no matches closes the coverage chooser"
    );
    // Reopen, return to Covered and activate (Move -> JumpTo Alpha).
    let _ = f.run(CoreCmd::BrowseCoverageList, 1);
    let _ = f.run(CoreCmd::ChooserCategoryNext, 1);
    let _ = f.run(CoreCmd::ChooserCategoryNext, 1);
    let fx = f.run(CoreCmd::ChooserActivate, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains(CANARY));
    assert!(f.reader.chooser.is_none(), "chooser closed on activation");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    match f.reader.mode() {
        Mode::Review { cursor, .. } => assert_eq!(cursor.nav, ReviewNode::Node(key(4))),
        _ => panic!("review mode expected"),
    }
}

#[test]
fn coverage_chooser_items_use_represent_tags_and_move_effect() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let source = {
        let ctx = f
            .reader
            .coverage_context()
            .expect("focus has a coverage scope");
        crate::chooser::sources::coverage::CoverageSource::new(
            rt.clone(),
            ctx.source.clone(),
            rt.epoch(),
            avail_warm(),
            DEFAULT_CONTEXT,
            Arc::clone(&f.reader.dir),
            ctx.doc.clone(),
            ctx.current,
        )
    };
    use crate::chooser::ChooserSource;
    let cats = source.categories();
    assert_eq!(cats.len(), 3);
    assert_eq!(
        cats[0].title,
        crate::chooser::ChooserTitle::Catalog(gorca_i18n::MsgId::CoverageCategoryUncovered)
    );
    let mut source = source;
    let mut fx = ReaderEffects::new();
    // Use a direct page call through the chooser out without a listener.
    let out = crate::chooser::ChooserOut::new(crate::mode::ChooserId(0), 0, None);
    let page = match source.page(0, 0..64, crate::chooser::FoldedFilter::default(), 1, &out) {
        crate::chooser::PageResult::Ready(page) => page,
        other => panic!("warm page must be ready: {other:?}"),
    };
    assert_eq!(page.total, Some(1));
    assert_eq!(page.items.len(), 1);
    let item = &page.items[0];
    let Some((tag, raw)) = key_tag(item.key) else {
        panic!("represent tag expected");
    };
    assert_eq!(tag, TAG_REPRESENT);
    assert_eq!(raw, 2);
    assert_eq!(source.actions(item).iter().collect::<Vec<_>>().len(), 1);
    assert!(source.validate(item));
    let effects = source.act(item, crate::chooser::ChooserAction::Move, false);
    assert!(
        matches!(effects.as_slice(), [crate::chooser::ChooserEffect::JumpTo { target }] if target.node == ReviewNode::Node(key(6)))
    );
    drop(fx);
    fx = ReaderEffects::new();
    drop(fx);
}

#[test]
fn cold_coverage_warms_worker_and_reply_never_speaks_automatically() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("enabled runtime has a queue");
    let mut f = preview_setup(rt.clone());
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert_eq!(spoken_text(&fx), "coverage not ready yet");
    let req = rx.try_recv().expect("cold info.coverage queues a build");
    assert_eq!(req.key.scope, GraphScope::Surface(key(2)));
    let reply = rt.run_job_now(req);
    assert!(matches!(
        reply,
        crate::representation::ReprReply::Built { .. }
    ));
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    assert!(
        fx.is_empty(),
        "a field reply is silent without a waiting chooser"
    );
    assert_eq!(rt.cached_entries(), 1);
    // The next explicit command reads the warm field.
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("window:"), "{said:?}");
    assert!(said.contains("covered"), "{said:?}");
}

#[test]
fn cold_coverage_chooser_retries_pending_page_on_worker_reply() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("enabled runtime has a queue");
    let mut f = preview_setup(rt.clone());
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(matches!(
        f.reader
            .chooser
            .as_ref()
            .map(crate::chooser::Chooser::phase),
        Some(ChooserPhase::Opening | ChooserPhase::Loading)
    ));
    assert!(spoken(&fx).is_empty(), "pending cold page has no items yet");
    let req = rx.try_recv().expect("cold chooser page queues a build");
    let reply = rt.run_job_now(req);
    assert!(matches!(
        reply,
        crate::representation::ReprReply::Built { .. }
    ));
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let said = spoken_text(&fx);
    assert!(said.contains("scope coverage"), "{said:?}");
    assert!(!said.contains(CANARY));
    // The chooser stays open and now serves ready pages.
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
}

#[test]
fn live_mirror_revision_bumps_keep_coverage_ready_and_accept_newer_snapshots() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert_eq!(spoken_text(&fx), "coverage not ready yet");
    let req = rx.try_recv().expect("cold coverage request");
    assert_eq!(req.key.scope, GraphScope::Surface(key(2)));
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::Built { .. }));
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert!(spoken_text(&fx).contains("window:"), "{}", spoken_text(&fx));

    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let rev0 = MirrorRead::revision(&handle);
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![sem_snap(
                5,
                SemRole::Math,
                "Formula revised",
                Some(2),
                &[],
                false,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let rev1 = MirrorRead::revision(&handle);
    assert!(rev1 > rev0, "a mirror apply bumps the revision");

    // A fast revision bump serves the last Ready field and queues one coalesced refresh.
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert!(
        said.contains("window:"),
        "stale Ready stays usable: {said:?}"
    );
    assert!(!said.contains("not ready"), "{said:?}");
    let refresh = rx.try_recv().expect("stale Ready queues a refresh");
    assert_eq!(refresh.key.revision, rev1);
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert!(spoken_text(&fx).contains("window:"));
    assert!(rx.try_recv().is_err(), "one refresh is already in flight");

    // Another mirror write arrives before the worker starts: the worker snapshot captures the
    // newer revision and its key is accepted instead of being stale-dropped.
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![sem_snap(
                6,
                SemRole::Img,
                "Diagram revised",
                Some(2),
                &[],
                false,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let rev2 = MirrorRead::revision(&handle);
    assert!(rev2 > rev1);
    let reply2 = rt.run_job_now(refresh);
    let ReprReply::Built { field, .. } = &reply2 else {
        panic!("newer live snapshot must be accepted, got {reply2:?}");
    };
    assert_eq!(field.key.revision, rev2);
    assert!(rt.complete(&reply2));
    assert_eq!(rt.counters().snapshot().field_stale_drops, 0);
    let source = crate::representation::ScopeSource::Surface(key(2), handle);
    let field = match rt.lookup(&source, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT) {
        crate::representation::CacheLookup::Ready(field) => field,
        other => panic!("expected ready field after refresh, got {other:?}"),
    };
    assert_eq!(field.key.revision, rev2);
    assert!(
        rx.try_recv().is_err(),
        "fresh revision needs no further build"
    );
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("window:"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
}

#[test]
fn coverage_chooser_and_alternative_respond_on_stale_ready_after_mirror_bump() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    let _ = f.run(CoreCmd::InfoCoverage, 1);
    let req = rx.try_recv().expect("cold request");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::Built { .. }));
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![sem_snap(
                5,
                SemRole::Math,
                "Formula revised",
                Some(2),
                &[],
                false,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let said = spoken_text(&fx);
    assert!(said.contains("scope coverage"), "{said:?}");
    assert!(!said.contains("not ready"), "{said:?}");
    assert!(matches!(
        rx.try_recv(),
        Ok(req) if matches!(req.kind, ReprRequestKind::Field)
    ));
    let mut close = ReaderEffects::new();
    f.reader.chooser_cancel(&mut close);
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(
        !said.contains("not Ready") && !said.contains("not ready"),
        "{said:?}"
    );
    assert!(!said.contains("unavailable"), "{said:?}");
}

/// M6: a stale Ready field in an open coverage chooser queues exactly one bounded refresh;
/// when that pending refresh expires (worker stalled or never replied) the chooser keeps the
/// Ready field, issues no second request and arms no further timer (no 255 ms retry loop).
#[test]
fn stale_ready_coverage_chooser_refreshes_once_and_stops_after_deadline() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    // A live mirror write moves the revision: the Ready field is now stale.
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![sem_snap(
                4,
                SemRole::StaticText,
                "Alpha revised",
                Some(2),
                &[],
                false,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(spoken_text(&fx).contains("scope coverage"));
    let req = rx
        .try_recv()
        .expect("stale Ready chooser queues one refresh");
    assert!(matches!(req.kind, ReprRequestKind::Field));
    assert!(rx.try_recv().is_err(), "one refresh in flight at most");
    assert!(
        fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
        "the pending refresh arms its deadline"
    );
    rt.force_deadlines_past();
    let fx = f
        .reader
        .handle(ReaderMsg::Timer, f.now + std::time::Duration::from_secs(1));
    assert!(
        rx.try_recv().is_err(),
        "expiry of the pending refresh must not queue another one"
    );
    assert!(
        !fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
        "expiry of the pending refresh must not re-arm the chooser timer: {fx:?}"
    );
    assert!(
        matches!(f.reader.mode(), Mode::Chooser { .. }),
        "the stale Ready field still serves the open chooser"
    );
    // A later timer tick is silent and queues nothing either.
    let fx = f
        .reader
        .handle(ReaderMsg::Timer, f.now + std::time::Duration::from_secs(2));
    assert!(rx.try_recv().is_err());
    assert!(!fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))));
    let mut close = ReaderEffects::new();
    f.reader.chooser_cancel(&mut close);
}

#[test]
fn semantic_alternative_responds_after_live_mirror_revision_bump() {
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let rev0 = MirrorRead::revision(&handle);
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![sem_snap(
                4,
                SemRole::StaticText,
                "Alpha revised",
                Some(2),
                &[],
                false,
            )],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    assert!(MirrorRead::revision(&handle) > rev0);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "semantic alternative not ready yet");
    let mut semantic = None;
    while let Ok(req) = rx.try_recv() {
        if matches!(req.kind, ReprRequestKind::SemanticAlternative { .. }) {
            semantic = Some(req);
            break;
        }
    }
    let req = semantic.expect("semantic alternative request queued");
    let reply = rt.run_job_now(req);
    assert!(matches!(
        reply,
        ReprReply::SemanticAltDone { alt: Some(_), .. }
    ));
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("nearby covered content:"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
}

#[test]
fn coverage_scope_selection_matches_focus_and_review_desktop_surface() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt);
    let focus = f.reader.coverage_context().expect("focus scope");
    assert_eq!(focus.source.scope(), GraphScope::Surface(key(2)));
    assert_eq!(focus.current, Some(ReviewNode::Node(key(5))));

    let origin = ReviewOrigin {
        node: ReviewNode::Desktop,
        from: ReviewFrom::Focus,
    };
    let cursor = ReviewCursor::at(ReviewNode::Desktop, ReviewKind::Object);
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterReview { origin, cursor }),
        f.now,
    );
    let desktop = f.reader.coverage_context().expect("review desktop scope");
    assert_eq!(desktop.source.scope(), GraphScope::Desktop);
    assert_eq!(desktop.current, Some(ReviewNode::Desktop));

    let cursor = ReviewCursor::at(ReviewNode::Node(key(5)), ReviewKind::Object);
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterReview { origin, cursor }),
        f.now,
    );
    let node = f.reader.coverage_context().expect("review node scope");
    assert_eq!(node.source.scope(), GraphScope::Surface(key(2)));
    assert_eq!(node.current, Some(ReviewNode::Node(key(5))));
}

#[test]
fn review_node_without_a_surface_falls_back_to_the_desktop_scope() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt);
    let node = ReviewNode::Node(key(30));
    let origin = ReviewOrigin {
        node,
        from: ReviewFrom::Focus,
    };
    let cursor = ReviewCursor::at(node, ReviewKind::Object);
    let _ = f.reader.handle(
        ReaderMsg::Mode(ModeMsg::EnterReview { origin, cursor }),
        f.now,
    );
    let ctx = f.reader.coverage_context().expect("desktop fallback");
    assert_eq!(ctx.source.scope(), GraphScope::Desktop);
    assert_eq!(ctx.current, Some(node));
}

#[test]
fn desktop_scope_cold_builds_and_warms_coverage_and_chooser() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    f.reader.focus = FocusState::NoFocus;
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert_eq!(spoken_text(&fx), "coverage not ready yet");
    let req = rx.try_recv().expect("desktop request");
    assert_eq!(req.key.scope, GraphScope::Desktop);
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::Built { .. }));
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("desktop:"), "{said:?}");
    assert!(said.contains("covered"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let said = spoken_text(&fx);
    assert!(said.contains("scope coverage"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
}

#[test]
fn terminal_surface_scope_builds_redacted_structure_for_coverage() {
    const TERMINAL_CANARY: &str = "terminal-canary-text";
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                sem_snap(
                    2,
                    SemRole::Window,
                    "Preview window",
                    Some(1),
                    &[4, 5, 6, 7, 8, 20],
                    false,
                ),
                sem_snap(
                    20,
                    SemRole::Terminal,
                    "Terminal window",
                    Some(2),
                    &[21],
                    false,
                ),
                sem_snap(
                    21,
                    SemRole::StaticText,
                    TERMINAL_CANARY,
                    Some(20),
                    &[],
                    false,
                ),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(21) }),
        f.now,
    );
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert_eq!(spoken_text(&fx), "coverage not ready yet");
    let req = rx.try_recv().expect("terminal surface request");
    assert_eq!(req.key.scope, GraphScope::Surface(key(2)));
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::Built { .. }));
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let source = crate::representation::ScopeSource::Surface(key(2), handle);
    let field = match rt.lookup(&source, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT) {
        crate::representation::CacheLookup::Ready(field) => field,
        other => panic!("terminal field should be ready, got {other:?}"),
    };
    assert!(
        field
            .snapshot
            .identities
            .iter()
            .any(|id| id.role == SemRole::Terminal as u16 && id.redacted),
        "terminal role remains as redacted structure"
    );
    assert!(!format!("{field:?}").contains(TERMINAL_CANARY));
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("window:"), "{said:?}");
    assert!(!said.contains("not ready"), "{said:?}");
    assert!(!said.contains(TERMINAL_CANARY), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(!spoken_text(&fx).contains(TERMINAL_CANARY));
}

/// Terminal-only surface fixture: Window -> Terminal -> StaticText child, focused on the child.
/// The terminal subtree is redacted by X-7 (default off) with no non-terminal content nodes.
fn terminal_only_setup(rt: RepresentationRuntime) -> Fx {
    const TERMINAL_CANARY: &str = "terminal-only-canary";
    let mut f = fixture_with_representation(rt);
    f.reader.dir.set_root(app(), Some(key(1)));
    f.writer.set_graph_meta(gorca_graph::GraphMeta::new(
        gorca_graph::AppStableId::from_name("org.gnome.Terminal"),
        TOOLKIT_GTK,
        false,
    ));
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                sem_snap(1, SemRole::Application, "Terminal", None, &[2], false),
                // A real VTE window keeps an empty page tab beside the terminal; it is counted
                // as uncovered, yet must not hide the terminal privacy boundary.
                sem_snap(
                    2,
                    SemRole::Window,
                    "Terminal window",
                    Some(1),
                    &[20, 22],
                    false,
                ),
                sem_snap(20, SemRole::Terminal, "Terminal", Some(2), &[21], false),
                sem_snap(
                    21,
                    SemRole::StaticText,
                    TERMINAL_CANARY,
                    Some(20),
                    &[],
                    false,
                ),
                sem_snap(22, SemRole::Tab, "", Some(2), &[], false),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(21) }),
        f.now,
    );
    drop(fx);
    f
}

#[test]
fn terminal_only_coverage_reports_privacy_boundary_instead_of_zero_counts() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = terminal_only_setup(rt.clone());
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert_eq!(spoken_text(&fx), "coverage not ready yet");
    let req = rx.try_recv().expect("terminal surface request");
    assert_eq!(req.key.scope, GraphScope::Surface(key(2)));
    let reply = rt.run_job_now(req);
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    let said = spoken_text(&fx);
    assert_eq!(
        said,
        "terminal content is excluded from coverage for privacy"
    );
    assert!(!said.contains("0 nodes"), "{said:?}");
    assert!(!said.contains("terminal-only-canary"), "{said:?}");

    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert_eq!(
        spoken_text(&fx),
        "terminal content is excluded from coverage for privacy"
    );
    assert!(matches!(f.reader.mode(), Mode::Focus));

    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(
        spoken_text(&fx),
        "terminal content is excluded from coverage for privacy"
    );
    assert!(matches!(f.reader.mode(), Mode::Focus));
}

#[test]
fn terminal_related_reports_privacy_boundary_without_building_an_index() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = terminal_only_setup(rt);
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    let said = spoken_text(&fx);
    assert_eq!(
        said,
        "terminal content is excluded from related content for privacy"
    );
    assert!(!said.contains("no related content"), "{said:?}");
    assert!(!said.contains("terminal-only-canary"), "{said:?}");
    assert!(
        rx.try_recv().is_err(),
        "terminal-only scope must not queue an empty related build"
    );
    assert!(matches!(f.reader.mode(), Mode::Focus));
}

#[test]
fn terminal_map_reports_privacy_boundary_without_opening_or_queueing() {
    let cfg = gorca_config::ExperimentalSettings {
        representation: true,
        related: true,
        semantic_graph: true,
        map_surface: true,
        ..gorca_config::ExperimentalSettings::default()
    };
    let (rt, mut repr_rx) =
        RepresentationRuntime::from_experimental(&cfg, GraphKeys::process_keys());
    let (experience, _) = crate::experience::ExperienceRuntime::from_experimental(&cfg, None);
    let (map, mut map_rx) = crate::map::MapRuntime::from_experimental(&cfg, experience.clone());
    let mut f = terminal_only_setup(rt);
    f.reader.map = map;
    f.reader.experience = experience;
    let fx = f.run(CoreCmd::BrowseMap, 1);
    let said = spoken_text(&fx);
    assert_eq!(
        said,
        "terminal content is excluded from the content map for privacy"
    );
    assert!(!said.contains("terminal-only-canary"), "{said:?}");
    assert!(f.reader.chooser.is_none());
    assert!(matches!(f.reader.mode(), Mode::Focus));
    assert!(repr_rx.as_mut().is_some_and(|rx| rx.try_recv().is_err()));
    assert!(map_rx.as_mut().is_some_and(|rx| rx.try_recv().is_err()));
}

#[test]
fn preview_commands_handle_no_scope_and_no_items() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    // Remove the focus so there is no scope in Focus mode.
    f.reader.focus = FocusState::NoFocus;
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert!(!spoken_text(&fx).is_empty());

    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    // Empty field -> no coverage scope / no items.
    let surface = key(2);
    let revision = MirrorRead::revision(&f.reader.dir.handle(app()).unwrap());
    let scope = GraphScope::Surface(surface);
    let graph = GraphSnapshot {
        scope,
        built_at: Instant::now(),
        epoch: rt.epoch(),
        revision,
        nodes: Vec::new().into(),
        edge_offsets: vec![0].into(),
        edge_targets: Vec::new().into(),
        edge_kinds: Vec::new().into(),
        truncated: false,
    };
    let key = fixture_key(&graph, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT);
    let field = Arc::new(ScopeField {
        key,
        snapshot: Arc::new(gorca_represent::build_field(
            &graph,
            avail_warm(),
            DEFAULT_CONTEXT,
            rt.params(),
        )),
        targets: Vec::new().into(),
        rev: revision,
        epoch: rt.epoch(),
    });
    rt.insert_ready(field);
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert_eq!(spoken_text(&fx), "no coverage items");
    let fx = f.run(CoreCmd::InfoCoverage, 1);
    assert_eq!(spoken_text(&fx), "no coverage available");
}

#[test]
fn learn_mode_shows_preview_disabled_note_and_planned_commands_are_not_available() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::BrowseCoverageList, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("preview disabled"), "{said:?}");
    let _ = fx;
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    let said = spoken_text(&fx);
    assert_eq!(said, "preview disabled");
    let fx = f.run(CoreCmd::BrowseGist, 1);
    let said = spoken_text(&fx);
    assert_eq!(said, "preview disabled");
}

#[test]
fn config_load_clears_cache_and_restart_only_preview_flags_keep_runtime() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    assert_eq!(rt.cached_entries(), 1);
    let fx = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[experimental]\nrepresentation = false\nrelated = false\nsummaries = false\nmap_surface = false\n",
        LoadCause::FileChanged,
    ))));
    drop(fx);
    assert_eq!(
        rt.cached_entries(),
        0,
        "config load drops fields and bumps the epoch"
    );
    // Experimental keys are Apply::Restart: the running runtime keeps its startup values.
    assert!(
        rt.is_enabled(),
        "hot reload cannot toggle the preview runtime"
    );
    f.reader.refresh_open_gates();
    assert_ne!(
        f.reader.keys.open_gates & crate::commands::RuntimeGate::Preview.bit(),
        0
    );
    let _ = f.control(ControlMsg::Settings(SettingsMsg::Loaded(loaded(
        "[experimental]\nrepresentation = true\nrelated = true\nsummaries = true\n",
        LoadCause::FileChanged,
    ))));
    assert!(!rt.related_enabled());
    assert!(!rt.summaries_enabled());
    assert_eq!(
        f.reader.keys.open_gates & crate::commands::RuntimeGate::Related.bit(),
        0
    );
}

#[test]
fn app_gone_drops_that_apps_cached_fields() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    assert_eq!(rt.cached_entries(), 1);
    let fx = f
        .reader
        .handle(ReaderMsg::Focus(crate::FocusLaneMsg::AppGone(app())), f.now);
    drop(fx);
    assert_eq!(rt.cached_entries(), 0);
}

#[test]
fn private_window_drops_all_cached_fields() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    assert_eq!(rt.cached_entries(), 1);
    let fx = f.reader.handle(
        ReaderMsg::Doc(crate::doc_actor::DocNotice::PrivateWindow {
            doc: DocId(1),
            window: key(2),
        }),
        f.now,
    );
    drop(fx);
    assert_eq!(rt.cached_entries(), 0);
}

/// S1/X-6: a secret mark in the document bumps the privacy epoch, drops cached fields and
/// closes an open preview chooser, so a pre-secret Ready field is never served again.
#[test]
fn secret_marked_bumps_the_epoch_and_closes_the_coverage_chooser() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let epoch = rt.epoch();
    let _ = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    let fx = f.reader.handle(
        ReaderMsg::Doc(crate::doc_actor::DocNotice::SecretMarked { doc: DocId(1) }),
        f.now,
    );
    drop(fx);
    assert_eq!(rt.epoch().0, epoch.0 + 1, "privacy epoch bumped");
    assert_eq!(rt.cached_entries(), 0, "pre-secret fields dropped");
    assert!(f.reader.chooser.is_none(), "preview chooser closed");
    assert!(!matches!(f.reader.mode(), Mode::Chooser { .. }));
}

fn snap_named(
    n: u64,
    role: SemRole,
    name: &str,
    parent: Option<u64>,
    kids: &[u64],
) -> Arc<NodeSnapshot> {
    sem_snap(n, role, name, parent, kids, false)
}

/// Focus fixture for the related chooser: app root and window with five blocks, one secret.
/// The focused block (5) shares garden/watering terms with blocks 4 and 6; blocks 7 and 8 are
/// unrelated; block 9 is secret and must never enter the index or the list.
fn related_setup(rt: RepresentationRuntime) -> Fx {
    related_setup_with(rt, false)
}

fn related_setup_with(rt: RepresentationRuntime, sensitive_app: bool) -> Fx {
    let mut f = fixture_with_representation(rt);
    f.reader.dir.set_root(app(), Some(key(1)));
    f.writer.set_graph_meta(gorca_graph::GraphMeta::new(
        gorca_graph::AppStableId::from_name("org.example.Related"),
        TOOLKIT_GTK,
        sensitive_app,
    ));
    f.writer.apply(
        SnapshotBatch {
            nodes: vec![
                snap_named(1, SemRole::Application, "", None, &[2]),
                snap_named(2, SemRole::Window, "", Some(1), &[4, 5, 6, 7, 8, 9]),
                snap_named(
                    4,
                    SemRole::StaticText,
                    "Garden watering schedule for plants",
                    Some(2),
                    &[],
                ),
                snap_named(
                    5,
                    SemRole::StaticText,
                    "Garden watering guide for summer plants",
                    Some(2),
                    &[],
                ),
                snap_named(
                    6,
                    SemRole::StaticText,
                    "Garden watering tips for soil moisture",
                    Some(2),
                    &[],
                ),
                snap_named(
                    7,
                    SemRole::StaticText,
                    "Weather forecast with rain and wind",
                    Some(2),
                    &[],
                ),
                snap_named(
                    8,
                    SemRole::StaticText,
                    "Printer paper jam and ink cartridge",
                    Some(2),
                    &[],
                ),
                sem_snap(9, SemRole::StaticText, CANARY, Some(2), &[], true),
            ],
            ..Default::default()
        },
        ApplyOrigin::Push,
    );
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(5) }),
        f.now,
    );
    drop(fx);
    f
}

#[test]
fn related_command_is_gated_and_offers_boundaries_without_scope_or_when_related_off() {
    let mut f = fixture();
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    assert_eq!(spoken_text(&fx), "preview disabled");

    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt);
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    assert_eq!(spoken_text(&fx), "preview disabled");

    let rt = RepresentationRuntime::cache_only(true, false);
    let mut f = related_setup(rt);
    f.reader.focus = FocusState::NoFocus;
    // Focus mode falls back to the desktop scope, whose current node is absent: no block.
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    assert_eq!(spoken_text(&fx), "no related content");
}

#[test]
fn cold_related_chooser_retries_build_ranks_and_jumps_to_first_related_block() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = related_setup(rt.clone());
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(spoken(&fx).is_empty(), "pending cold page has no items yet");
    let req = rx.try_recv().expect("cold related chooser queues a build");
    assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    let reply = rt.run_job_now(req);
    let expected = match &reply {
        ReprReply::RelatedBuilt { index, query, .. } => {
            assert!(!index.is_partial());
            let (_, ranking) = query.as_ref().expect("precomputed ranking");
            assert!(!ranking.absent);
            let first = ranking.indices[0];
            index.target(first).expect("ranked target").node
        }
        other => panic!("expected related index, got {other:?}"),
    };
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let said = spoken_text(&fx);
    assert!(said.contains("related here"), "{said:?}");
    assert!(
        said.contains("Garden watering schedule for plants"),
        "{said:?}"
    );
    assert!(
        !said.contains(CANARY),
        "secret must not enter the list: {said:?}"
    );
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));

    // Filtering inside the related chooser narrows to the matching weather block.
    let fxs = type_text(&mut f, "weather");
    assert!(
        fxs.iter()
            .any(|out| spoken_text(out).contains("Weather forecast")),
        "filtered related item expected: {:?}",
        fxs.iter().map(spoken_text).collect::<Vec<_>>()
    );
    for out in &fxs {
        assert!(!spoken_text(out).contains(CANARY));
    }
    let _ = f.run(CoreCmd::ChooserClearFilter, 1);
    let _ = f.run(CoreCmd::ChooserFirst, 1);

    let fx = f.run(CoreCmd::ChooserActivate, 1);
    let said = spoken_text(&fx);
    assert!(matches!(f.reader.mode(), Mode::Review { .. }), "{said:?}");
    let navigated = match f.reader.mode() {
        Mode::Review { cursor, .. } => cursor.nav,
        _ => panic!("review expected"),
    };
    assert_eq!(navigated, expected);
    assert!(said.contains("Garden watering"));
    assert!(!said.contains(CANARY));
    assert!(f.reader.chooser.is_none());
}

#[test]
fn related_chooser_discloses_partial_index_on_cold_and_warm_use() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    rt.set_related_store_budget(2_600);
    let mut f = related_setup(rt.clone());
    // Focus node 4: first eligible block in graph order; node 5 is the only other block with text
    // before the small budget fills, so the partial ranking still contains one related item.
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(4) }),
        f.now,
    );
    drop(fx);
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    let req = rx.try_recv().expect("build request");
    let reply = rt.run_job_now(req);
    assert!(matches!(
        &reply,
        ReprReply::RelatedBuilt { index, .. } if index.is_partial()
    ));
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let said = spoken_text(&fx);
    assert!(said.contains("related index partial"), "{said:?}");
    assert!(!said.contains(CANARY));
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));

    // A second explicit command uses the warm partial index: it discloses partial again and
    // opens the chooser without queueing another build.
    let mut close = ReaderEffects::new();
    f.reader.chooser_cancel(&mut close);
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("related index partial"), "{said:?}");
    assert!(rx.try_recv().is_err(), "the warm index needs no rebuild");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
}

#[test]
fn related_chooser_uses_the_content_index_and_discloses_partial_v2() {
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x45; 32]),
    );
    let mut rx = rx.expect("queue");
    rt.set_related_store_budget(6_000);
    let mut f = related_setup(rt.clone());
    let fx = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(4) }),
        f.now,
    );
    drop(fx);
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    let req = rx.try_recv().expect("content related build request");
    let reply = rt.run_job_now(req);
    match &reply {
        ReprReply::RelatedBuilt { index, query, .. } => {
            assert!(index.is_content(), "Related v2 uses the content index");
            assert!(index.is_partial(), "the tiny store cap truncates the index");
            if let Some((_, ranking)) = query {
                assert_eq!(ranking.params_version, gorca_content::RELATED_V2_VERSION);
            }
        }
        other => panic!("expected RelatedBuilt, got {other:?}"),
    }
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let said = spoken_text(&fx);
    assert!(said.contains("related index partial"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
}

#[test]
fn warm_related_index_says_no_related_content_for_a_secret_or_unindexed_current_block() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = related_setup(rt.clone());
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    let req = rx.try_recv().expect("build request");
    let reply = rt.run_job_now(req);
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    drop(fx);
    let mut close = ReaderEffects::new();
    f.reader.chooser_cancel(&mut close);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(9) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseRelated, 1);
    assert_eq!(spoken_text(&fx), "no related content");
    assert!(
        rx.try_recv().is_err(),
        "a warm index with an ineligible current block must not rebuild"
    );
    assert!(matches!(f.reader.mode(), Mode::Focus));
}

#[test]
fn related_build_failure_reports_unavailable_and_closes_chooser() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = related_setup(rt.clone());
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    let req = rx.try_recv().expect("build request");
    let failed = ReprReply::RelatedBuildFailed {
        job: req.job,
        key: req.key,
        err: ReprError::Timeout,
    };
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(failed))),
        f.now,
    );
    assert_eq!(spoken_text(&fx), "related unavailable");
    assert!(f.reader.chooser.is_none());
    assert!(matches!(f.reader.mode(), Mode::Focus));
    assert_eq!(rt.counters().snapshot().related_failures, 1);
}

#[test]
fn sensitive_app_produces_an_empty_related_index_and_no_content() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = related_setup_with(rt.clone(), true);
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    let req = rx.try_recv().expect("build request");
    let reply = rt.run_job_now(req);
    match &reply {
        ReprReply::RelatedBuilt { index, query, .. } => {
            assert_eq!(index.vector_entries(), 0, "X-5 redacts every node");
            assert!(index.text_keys.is_empty());
            assert!(query.as_ref().is_some_and(|(_, r)| r.absent));
        }
        other => panic!("expected built empty index, got {other:?}"),
    }
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    assert_eq!(spoken_text(&fx), "no related content");
    assert!(!spoken_text(&fx).contains(CANARY));
    assert!(f.reader.chooser.is_none());
}

#[test]
fn private_window_drops_the_related_index_and_updates_gauges() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = related_setup(rt.clone());
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    let req = rx.try_recv().expect("build request");
    let reply = rt.run_job_now(req);
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    drop(fx);
    assert!(rt.counters().snapshot().vector_entries > 0);
    let _ = f.reader.handle(
        ReaderMsg::Doc(crate::doc_actor::DocNotice::PrivateWindow {
            doc: DocId(1),
            window: key(2),
        }),
        f.now,
    );
    let snap = rt.counters().snapshot();
    assert_eq!(snap.vector_entries, 0);
    assert_eq!(snap.vector_bytes, 0);
    assert!(snap.revocations > 0);
}

#[test]
fn uncovered_node_beside_covered_has_no_alternative_boundary() {
    let rt = RepresentationRuntime::cache_only(false, false);
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    // Focus the Uncovered Diagram (key 6); its field node has a DescribedBy edge to the
    // Covered Alpha (key 4), but ADR-0036 r1.1 keeps psi=0 and only Partial alternates.
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "no covered alternative");
    assert!(matches!(f.reader.mode(), Mode::Focus));
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("no covered alternative"), "{said:?}");
    assert!(!said.contains("nearest"), "{said:?}");
}

#[test]
fn preview_chooser_timer_turns_stuck_building_into_boundary_and_closes() {
    let (rt, rx) = RepresentationRuntime::enabled(
        false,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    let fx = f.run(CoreCmd::BrowseCoverageList, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(
        fx.iter().any(|e| matches!(e, ReaderEffect::ArmTimer(_))),
        "pending chooser arms its deadline timer"
    );
    assert!(rx.try_recv().is_ok(), "coverage build queued");
    rt.force_deadlines_past();
    let fx = f
        .reader
        .handle(ReaderMsg::Timer, f.now + std::time::Duration::from_secs(1));
    assert_eq!(spoken_text(&fx), "coverage unavailable");
    assert!(f.reader.chooser.is_none());
    assert!(matches!(f.reader.mode(), Mode::Focus));
}

#[test]
fn related_chooser_timer_turns_stuck_building_into_boundary_and_closes() {
    let (rt, rx) = RepresentationRuntime::enabled(
        true,
        false,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
    );
    let mut rx = rx.expect("queue");
    let mut f = related_setup(rt.clone());
    let _ = f.run(CoreCmd::BrowseRelated, 1);
    assert!(matches!(f.reader.mode(), Mode::Chooser { .. }));
    assert!(rx.try_recv().is_ok(), "related build queued");
    rt.force_deadlines_past();
    let fx = f
        .reader
        .handle(ReaderMsg::Timer, f.now + std::time::Duration::from_secs(1));
    assert_eq!(spoken_text(&fx), "related unavailable");
    assert!(f.reader.chooser.is_none());
    assert!(matches!(f.reader.mode(), Mode::Focus));
}

fn semantic_alt_runtime(
    semantic_graph: bool,
    semantic_alternative: bool,
) -> (
    RepresentationRuntime,
    Option<gorca_rt::mpsc::Receiver<ReprRequest>>,
) {
    RepresentationRuntime::enabled_semantic_with_session(
        false,
        false,
        semantic_graph,
        semantic_alternative,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x45; 32]),
    )
}

fn unit_viewset(mask: u8) -> gorca_content::ViewSet {
    let mut vectors: [Option<Arc<[f32]>>; gorca_content::VIEW_COUNT] = Default::default();
    for view in gorca_content::View::ALL {
        if mask & view.bit() != 0 {
            let mut v = vec![0.0f32; view.dim()];
            v[0] = 1.0;
            vectors[view.index()] = Some(v.into());
        }
    }
    gorca_content::ViewSet::new(mask, vectors).expect("unit viewset")
}

fn install_preview_content_index(
    rt: &RepresentationRuntime,
    f: &Fx,
    views: Vec<Option<gorca_content::ViewSet>>,
) {
    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let source = crate::representation::ScopeSource::Surface(key(2), handle);
    let field = match rt.lookup(&source, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT) {
        crate::representation::CacheLookup::Ready(field) => field,
        other => panic!("field must be warm: {other:?}"),
    };
    let mut index = crate::representation::test_synthetic_content_index(views);
    index.targets = field.targets.clone();
    rt.test_install_related(
        &source,
        rt.epoch(),
        &avail_warm(),
        &DEFAULT_CONTEXT,
        Arc::new(index),
    );
}

#[test]
fn uncovered_semantic_alternative_structural_is_lazy_then_jumps_with_distinct_wording() {
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    install_preview_content_index(&rt, &f, vec![None; 6]);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    // First Uncovered invocation queues the semantic-alt job and reports not-ready.
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "semantic alternative not ready yet");
    assert!(matches!(f.reader.mode(), Mode::Focus));
    let req = rx.try_recv().expect("semantic alt request queued");
    assert!(matches!(
        req.kind,
        ReprRequestKind::SemanticAlternative { .. }
    ));
    let remaining = req.deadline.saturating_duration_since(Instant::now());
    assert!(
        remaining <= std::time::Duration::from_millis(250),
        "semantic alternative job uses the 250 ms deadline"
    );
    let reply = rt.run_job_now(req);
    let ReprReply::SemanticAltDone { alt: Some(alt), .. } = &reply else {
        panic!("expected semantic alt hit, got {reply:?}");
    };
    assert_eq!(
        alt.kind,
        crate::representation::SemanticAltKind::StructuralRelated
    );
    assert_eq!(alt.hops, 1);
    assert_eq!(alt.score_q16, 0);
    let fx = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    assert!(spoken(&fx).is_empty(), "pending reply never speaks late");
    let snap = rt.counters().snapshot();
    assert_eq!(snap.semantic_alt_queries, 1);
    assert_eq!(snap.semantic_alt_hits, 1);
    // Next invocation jumps and speaks the distinct nearby wording.
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("nearby covered content:"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains("described by"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    let node = match f.reader.mode() {
        Mode::Review { cursor, .. } => cursor.nav,
        _ => panic!("review mode expected"),
    };
    assert_eq!(node, ReviewNode::Node(key(4)));
    assert!(rx.try_recv().is_err(), "warm semantic alt needs no new job");
}

fn assert_cold_semantic_alt_warms_then_jumps(
    rt: &RepresentationRuntime,
    mut rx: gorca_rt::mpsc::Receiver<ReprRequest>,
    prepare: impl FnOnce(&RepresentationRuntime, &mut Fx, &mut gorca_rt::mpsc::Receiver<ReprRequest>),
) {
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, rt, false);
    prepare(rt, &mut f, &mut rx);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "semantic alternative not ready yet");
    let req = rx.try_recv().expect("semantic alt request queued");
    assert!(
        matches!(req.kind, ReprRequestKind::SemanticAlternative { .. }),
        "first press must queue the semantic-alt job directly, got {:?}",
        req.kind
    );
    assert!(
        rx.try_recv().is_err(),
        "first press must not queue a Related build"
    );
    let reply = rt.run_job_now(req);
    let ReprReply::SemanticAltDone { alt: Some(alt), .. } = &reply else {
        panic!("expected structural semantic alt, got {reply:?}");
    };
    assert_eq!(
        alt.kind,
        crate::representation::SemanticAltKind::StructuralRelated
    );
    assert_eq!(alt.hops, 1);
    assert_eq!(alt.score_q16, 0);
    let _ = f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("nearby covered content:"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    assert_eq!(
        match f.reader.mode() {
            Mode::Review { cursor, .. } => cursor.nav,
            _ => panic!("review mode expected"),
        },
        ReviewNode::Node(key(4))
    );
    assert!(rx.try_recv().is_err(), "warm semantic alt needs no new job");
}

fn related_pending_request(
    rt: &RepresentationRuntime,
    f: &Fx,
    rx: &mut gorca_rt::mpsc::Receiver<ReprRequest>,
) -> ReprRequest {
    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let source = crate::representation::ScopeSource::Surface(key(2), handle);
    assert!(matches!(
        rt.related_lookup_or_request(
            source,
            rt.epoch(),
            &avail_warm(),
            &DEFAULT_CONTEXT,
            Some(ReviewNode::Desktop),
        ),
        crate::representation::RelatedLookup::Pending
    ));
    rx.try_recv().expect("related build request")
}

#[test]
fn uncovered_semantic_alternative_cold_related_missing_warms_and_jumps() {
    // related=true, semantic_graph=true: completely cold Related cache (Missing) must not gate
    // the semantic-alt job; the structural fallback still runs from the field snapshot.
    let (rt, rx) = RepresentationRuntime::enabled_semantic_with_session(
        true,
        false,
        true,
        true,
        GraphKeys::process_keys(),
        crate::representation::FIELD_DEADLINE,
        gorca_features::SessionKey::from_bytes([0x46; 32]),
    );
    let rx = rx.expect("queue");
    assert_cold_semantic_alt_warms_then_jumps(&rt, rx, |_rt, _f, rx| {
        assert!(rx.try_recv().is_err(), "no Related build queued yet");
    });
}

#[test]
fn uncovered_semantic_alternative_cold_related_pending_warms_and_jumps() {
    let (rt, rx) = semantic_alt_runtime(true, true);
    let rx = rx.expect("queue");
    assert_cold_semantic_alt_warms_then_jumps(&rt, rx, |rt, f, rx| {
        let _req = related_pending_request(rt, f, rx);
        // The Related build is still Pending in the related cache.
        let handle = f.reader.dir.handle(app()).expect("mirror handle");
        let source = crate::representation::ScopeSource::Surface(key(2), handle);
        assert!(matches!(
            rt.related_lookup(&source, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT),
            crate::representation::RelatedLookup::Pending
        ));
    });
}

#[test]
fn uncovered_semantic_alternative_cold_related_failed_warms_and_jumps() {
    let (rt, rx) = semantic_alt_runtime(true, true);
    let rx = rx.expect("queue");
    assert_cold_semantic_alt_warms_then_jumps(&rt, rx, |rt, f, rx| {
        let req = related_pending_request(rt, f, rx);
        let failed = ReprReply::RelatedBuildFailed {
            job: req.job,
            key: req.key,
            err: crate::representation::ReprError::Internal,
        };
        assert!(rt.complete(&failed));
        let handle = f.reader.dir.handle(app()).expect("mirror handle");
        let source = crate::representation::ScopeSource::Surface(key(2), handle);
        assert!(matches!(
            rt.related_lookup(&source, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT),
            crate::representation::RelatedLookup::Failed(
                crate::representation::ReprError::Internal
            )
        ));
    });
}

#[test]
fn uncovered_semantic_alternative_cold_related_disabled_warms_and_jumps() {
    // Related feature flag off (semantic graph on): still no Related index/build gate.
    let (rt, rx) = semantic_alt_runtime(true, true);
    let rx = rx.expect("queue");
    assert!(!rt.related_enabled());
    assert_cold_semantic_alt_warms_then_jumps(&rt, rx, |rt, f, rx| {
        let handle = f.reader.dir.handle(app()).expect("mirror handle");
        let source = crate::representation::ScopeSource::Surface(key(2), handle);
        assert!(matches!(
            rt.related_lookup(&source, rt.epoch(), &avail_warm(), &DEFAULT_CONTEXT),
            crate::representation::RelatedLookup::Missing
        ));
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn uncovered_semantic_alternative_content_similar_discloses_inferred_views() {
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    // Field index 2 (Uncovered Diagram) has Layout only; index 0 (Covered Alpha) is full view.
    install_preview_content_index(
        &rt,
        &f,
        vec![
            Some(unit_viewset(0x0f)),
            None,
            Some(unit_viewset(0x04)),
            None,
            None,
            None,
        ],
    );
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "semantic alternative not ready yet");
    let req = rx.try_recv().expect("semantic alt request queued");
    let reply = rt.run_job_now(req);
    let ReprReply::SemanticAltDone { alt: Some(alt), .. } = &reply else {
        panic!("expected content-similar hit, got {reply:?}");
    };
    assert_eq!(
        alt.kind,
        crate::representation::SemanticAltKind::ContentSimilar
    );
    assert_eq!(alt.hops, 1);
    assert_ne!(alt.inferred_mask, 0);
    drop(f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    ));
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(
        said.contains("similar covered content, inferred from related blocks:"),
        "{said:?}"
    );
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains("nearby covered content"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));
    assert_eq!(
        match f.reader.mode() {
            Mode::Review { cursor, .. } => cursor.nav,
            _ => panic!("review mode expected"),
        },
        ReviewNode::Node(key(4))
    );
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_semantic_alt_queries = 1"));
    assert!(extra.contains("repr_semantic_alt_hits = 1"));
    // Privacy epoch bump drops the semantic-alt side cache immediately.
    let handle = f.reader.dir.handle(app()).expect("mirror handle");
    let source = crate::representation::ScopeSource::Surface(key(2), handle);
    let old_epoch = rt.epoch();
    let _ = rt.bump_epoch();
    assert_eq!(
        rt.semantic_alt_lookup(&source, old_epoch, &avail_warm(), &DEFAULT_CONTEXT, 2),
        crate::representation::SemanticAltLookup::Missing
    );
}

#[test]
fn semantic_alternative_disabled_or_partial_keeps_exact_0_6_behavior() {
    // semantic_graph on but semantic_alternative off: Uncovered keeps 0.6 boundary and no job.
    let (rt, rx) = semantic_alt_runtime(true, false);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "no covered alternative");
    assert!(rx.try_recv().is_err());
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("no covered alternative"), "{said:?}");
    // Only the content-view build request may be queued by info.coverage, never semantic alt.
    while let Ok(req) = rx.try_recv() {
        assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    }

    // Partial with semantic_alternative active keeps the exact 0.6 psi alternative.
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert!(said.contains("nearest child alternative:"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(!said.contains("semantic"), "{said:?}");
    assert!(!said.contains("nearby covered content"), "{said:?}");
    assert!(rx.try_recv().is_err());
    assert!(matches!(f.reader.mode(), Mode::Review { .. }));

    // Uncovered info.coverage second press keeps 0.6 wording (semantic alt only via browse).
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("no covered alternative"), "{said:?}");
    assert!(!said.contains("semantic"), "{said:?}");
    while let Ok(req) = rx.try_recv() {
        assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    }
}

#[test]
fn semantic_alternative_fails_closed_when_target_becomes_secret_before_activation() {
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    // Field index 2 is the Uncovered Diagram; index 3 points at the live secret canary node.
    install_preview_content_index(
        &rt,
        &f,
        vec![
            None,
            None,
            Some(unit_viewset(0x04)),
            Some(unit_viewset(0x0f)),
            None,
            None,
        ],
    );
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    assert_eq!(spoken_text(&fx), "semantic alternative not ready yet");
    let req = rx.try_recv().expect("semantic alt request queued");
    let reply = rt.run_job_now(req);
    let ReprReply::SemanticAltDone { alt: Some(alt), .. } = &reply else {
        panic!("expected content hit at secret target, got {reply:?}");
    };
    assert_eq!(alt.target, 3);
    drop(f.reader.handle(
        ReaderMsg::Background(BackgroundMsg::Representation(Box::new(reply))),
        f.now,
    ));
    let fx = f.run(CoreCmd::BrowseCoverageAlternative, 1);
    let said = spoken_text(&fx);
    assert_eq!(said, "no covered alternative");
    assert!(!said.contains(CANARY));
    assert!(matches!(f.reader.mode(), Mode::Focus));
}

#[test]
fn info_coverage_second_press_keeps_partial_and_uncovered_0_6_wording_with_semantic_flags() {
    // Partial current node: exact 0.6 psi alternative line, plus the 0.7b content-view line;
    // no semantic-alternative wording or semantic job is produced.
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("nearest child alternative:"), "{said:?}");
    assert!(said.contains("Alpha"), "{said:?}");
    assert!(said.contains("content views not ready yet"), "{said:?}");
    assert!(!said.contains("semantic alternative"), "{said:?}");
    assert!(!said.contains("nearby covered content"), "{said:?}");
    assert!(!said.contains("similar covered content"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    while let Ok(req) = rx.try_recv() {
        assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    }

    // Uncovered current node: info.coverage second press stays 0.6 ("no covered alternative")
    // even with semantic alternative active; the semantic path is only browse.coverage_alternative.
    let (rt, rx) = semantic_alt_runtime(true, true);
    let mut rx = rx.expect("queue");
    let mut f = preview_setup(rt.clone());
    insert_field(&mut f, &rt, false);
    let _ = f.reader.handle(
        ReaderMsg::Focus(crate::FocusLaneMsg::FocusChanged { node: key(6) }),
        f.now,
    );
    let fx = f.run(CoreCmd::InfoCoverage, 2);
    let said = spoken_text(&fx);
    assert!(said.contains("no covered alternative"), "{said:?}");
    assert!(!said.contains("semantic alternative"), "{said:?}");
    assert!(!said.contains("nearby covered content"), "{said:?}");
    assert!(!said.contains("similar covered content"), "{said:?}");
    assert!(!said.contains(CANARY), "{said:?}");
    while let Ok(req) = rx.try_recv() {
        assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    }
}
