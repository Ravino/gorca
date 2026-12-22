// SPDX-License-Identifier: GPL-3.0-or-later
//! Related index build, privacy canaries, caps, deadlines and cache tests (ADR-0036 §3.8).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::items_after_statements
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gorca_doc::web::{DocOp, DocRead, NodeData, NodeSpec, SubtreeSpec, WebDoc, channel_from};
use gorca_features::{
    DEFAULT_STORE_BUDGET, HASH_NGRAM_TEXT, HmacSha256, Modality, SessionKey, content_key,
    encode_hash_ngram,
};
use gorca_graph::{AppStableId, GraphKeys, GraphMeta, TOOLKIT_GECKO};
use gorca_model::sem::{SemEntry, SemFlags, SemRole, Semantics};
use gorca_model::{DocId, DocNodeId};
use gorca_represent::CoverageStatus;
use gorca_represent::units::Milli;

use super::related::build_related_index_with_budget;
use super::worker::run_worker_job_inner;
use super::*;
use crate::review::cursor::ReviewNode;

const SESSION: [u8; 32] = [0x5a; 32];

fn avail() -> Availability {
    [Milli::ONE, Milli::ZERO, Milli::ZERO]
}

fn sem(role: SemRole, flags: SemFlags) -> Arc<SemEntry> {
    Arc::new(SemEntry {
        sem: Semantics {
            role,
            flags,
            ..Default::default()
        },
        ..Default::default()
    })
}

fn leaf(text: &str) -> SubtreeSpec {
    SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text(text))
}

fn leaf_sem(text: &str, role: SemRole, flags: SemFlags) -> SubtreeSpec {
    let data = Arc::new(NodeData {
        sem: Some(sem(role, flags)),
        ..Default::default()
    });
    SubtreeSpec::leaf(NodeSpec::new(role).text(text).data(data))
}

fn para(children: Vec<SubtreeSpec>) -> SubtreeSpec {
    SubtreeSpec::with_children(NodeSpec::new(SemRole::Paragraph), children)
}

struct DocFixture {
    read: DocRead,
    writer: gorca_doc::web::DocWriter,
    texts: Vec<(DocNodeId, String)>,
}

fn doc_fixture(children: Vec<SubtreeSpec>) -> DocFixture {
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), children);
    let mut doc = WebDoc::new(7);
    doc.apply(&DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .expect("insert subtree");
    let mut texts = Vec::new();
    fn walk(d: &WebDoc, id: DocNodeId, out: &mut Vec<(DocNodeId, String)>) {
        if let Some(view) = d.node(id)
            && let Some(t) = view.text
        {
            out.push((id, t.to_owned()));
        }
        for c in d.children(id) {
            walk(d, c, out);
        }
    }
    if let Some(root) = doc.root() {
        walk(&doc, root, &mut texts);
    }
    let (writer, read) = channel_from(doc);
    DocFixture {
        read,
        writer,
        texts,
    }
}

impl DocFixture {
    fn id(&self, text: &str) -> DocNodeId {
        self.texts
            .iter()
            .find(|(_, t)| t == text)
            .map(|(id, _)| *id)
            .expect("text node")
    }

    fn ids(&self, text: &str) -> Vec<DocNodeId> {
        self.texts
            .iter()
            .filter(|(_, t)| t == text)
            .map(|(id, _)| *id)
            .collect()
    }
}

fn runtime() -> RepresentationRuntime {
    RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    )
    .0
}

fn field_key(rt: &RepresentationRuntime, doc: DocId, read: &DocRead) -> FieldKey {
    let rev = read.with(WebDoc::revision);
    FieldKey::new(
        GraphScope::Document(doc),
        rev,
        rt.epoch(),
        &avail(),
        &DEFAULT_CONTEXT,
        rt.params(),
    )
}

fn build(
    rt: &RepresentationRuntime,
    doc: DocId,
    fixture: &DocFixture,
    current: Option<DocNodeId>,
    budget: usize,
) -> Result<(RelatedIndex, Option<(u32, RelatedRanking)>), ReprError> {
    build_with_meta(rt, doc, fixture, current, budget, GraphMeta::default())
}

fn build_with_meta(
    rt: &RepresentationRuntime,
    doc: DocId,
    fixture: &DocFixture,
    current: Option<DocNodeId>,
    budget: usize,
    meta: GraphMeta,
) -> Result<(RelatedIndex, Option<(u32, RelatedRanking)>), ReprError> {
    let key = field_key(rt, doc, &fixture.read);
    let session = rt.session_key().expect("session");
    let cancel = AtomicBool::new(false);
    let current = current.map(|node| ReviewNode::Doc { doc, node });
    build_related_index_with_budget(
        &ScopeSource::Document(doc, fixture.read.clone(), meta),
        &key,
        rt.params(),
        rt.keys(),
        &session,
        &cancel,
        rt.counters(),
        current,
        budget,
    )
}

fn index_of(index: &RelatedIndex, doc: DocId, node: DocNodeId) -> Option<u32> {
    index.index_of(ReviewNode::Doc { doc, node })
}

#[test]
fn document_related_index_ranks_text_struct_and_proximity_and_excludes_duplicate_key() {
    let rt = runtime();
    let doc = DocId(21);
    let fixture = doc_fixture(vec![
        para(vec![leaf("Garden watering schedule for summer plants")]),
        para(vec![
            leaf("Garden watering schedule for summer plants"),
            leaf("Water garden plants early in the morning"),
            leaf("Garden watering guide and soil moisture tips"),
            leaf("Quantum mechanics lecture notes"),
            leaf("Printer paper jam and ink cartridge"),
        ]),
    ]);
    let query = fixture.id("Garden watering schedule for summer plants");
    let duplicate = fixture.ids("Garden watering schedule for summer plants")[1];
    let (index, precomputed) =
        build(&rt, doc, &fixture, Some(query), DEFAULT_STORE_BUDGET).expect("related build");
    let query_index = index_of(&index, doc, query).expect("query in index");
    let duplicate_index = index_of(&index, doc, duplicate).expect("duplicate in index");
    assert!(index.has_text(query_index));
    assert!(index.has_text(duplicate_index));
    assert_eq!(
        index.nodes[query_index as usize].text,
        index.nodes[duplicate_index as usize].text
    );

    let pre = precomputed.as_ref().expect("precomputed query");
    assert_eq!(pre.0, query_index);
    let ranking = &pre.1;
    assert!(!ranking.absent);
    assert!(!ranking.indices.contains(&query_index));
    assert!(
        !ranking.indices.contains(&duplicate_index),
        "nodes sharing the query ContentKey are excluded"
    );
    let top = index.target(query_index).expect("query target");
    assert_eq!(top.node, ReviewNode::Doc { doc, node: query });
    let first = index.target(ranking.indices[0]).expect("ranked target");
    let ReviewNode::Doc {
        node: first_node, ..
    } = first.node
    else {
        panic!("doc target");
    };
    let first_text = fixture
        .texts
        .iter()
        .find(|(id, _)| *id == first_node)
        .map_or("", |(_, t)| t.as_str());
    assert!(
        first_text.contains("Garden watering")
            || first_text.contains("garden plants")
            || first_text.contains("watering guide"),
        "top related block should share the garden topic, got {first_text:?}"
    );

    // Same key and session -> identical ranking and node slots (deterministic).
    let (index2, precomputed2) =
        build(&rt, doc, &fixture, Some(query), DEFAULT_STORE_BUDGET).expect("second build");
    assert_eq!(index.targets, index2.targets);
    assert_eq!(index.nodes, index2.nodes);
    assert_eq!(index.text_keys, index2.text_keys);
    assert_eq!(index.struct_keys, index2.struct_keys);
    assert_eq!(precomputed, precomputed2);
    assert_eq!(format!("{index:?}"), format!("{index2:?}"));
    let direct = index.rank(query_index);
    assert_eq!(ranking, &direct);
}

#[test]
fn privacy_canaries_get_no_vectors_and_stay_out_of_rankings_and_diagnostics() {
    let rt = runtime();
    let doc = DocId(22);
    let canaries = [
        "CANARY_SECRET_MARK",
        "CANARY_PASSWORD_CHILD",
        "CANARY_TERMINAL_TEXT",
        "CANARY_EDITABLE_TEXT",
        "Password:",
        "CANARY_X11_LINE",
    ];
    let password_child = leaf("CANARY_PASSWORD_CHILD");
    let password =
        SubtreeSpec::with_children(NodeSpec::new(SemRole::PasswordBox), vec![password_child]);
    let terminal_child = leaf("CANARY_TERMINAL_TEXT");
    let terminal =
        SubtreeSpec::with_children(NodeSpec::new(SemRole::Terminal), vec![terminal_child]);
    let editable_data = Arc::new(NodeData {
        sem: Some(sem(SemRole::Paragraph, SemFlags::EDITABLE)),
        ..Default::default()
    });
    let editable = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::Paragraph)
            .name("Editable field label")
            .data(editable_data),
        vec![leaf("CANARY_EDITABLE_TEXT")],
    );
    let fixture = doc_fixture(vec![
        para(vec![leaf("Public garden watering notes")]),
        para(vec![leaf_sem(
            "CANARY_SECRET_MARK",
            SemRole::StaticText,
            SemFlags::SECRET,
        )]),
        password,
        terminal,
        editable,
        para(vec![leaf("Password:"), leaf("CANARY_X11_LINE")]),
    ]);
    let query = fixture.id("Public garden watering notes");
    let (index, precomputed) =
        build(&rt, doc, &fixture, Some(query), DEFAULT_STORE_BUDGET).expect("related build");
    for canary in canaries {
        let Some(node) = fixture
            .texts
            .iter()
            .find(|(_, t)| t == canary)
            .map(|(id, _)| *id)
        else {
            continue;
        };
        let Some(idx) = index_of(&index, doc, node) else {
            continue;
        };
        assert!(
            !index.has_text(idx),
            "canary {canary:?} must have no text vector"
        );
    }
    let ranking = precomputed.expect("precomputed").1;
    for &idx in &ranking.indices {
        let target = index.target(idx).expect("target");
        let ReviewNode::Doc { node, .. } = target.node else {
            panic!("doc target");
        };
        if let Some((_, text)) = fixture.texts.iter().find(|(id, _)| *id == node) {
            assert!(!text.contains("CANARY"), "leaked canary in ranking: {text}");
            assert_ne!(text, "Password:");
        }
    }
    let debug = format!("{index:?}");
    let counters = rt.counters_extra();
    assert!(!debug.contains("CANARY"));
    assert!(!counters.contains("CANARY"));
    assert!(!counters.contains("Password"));
    let session = rt.session_key().expect("session");
    assert_eq!(format!("{session:?}"), "SessionKey(..)");
}

#[test]
fn related_store_cap_marks_index_partial_and_never_exceeds_budget() {
    let rt = runtime();
    let doc = DocId(23);
    let fixture = doc_fixture(vec![
        para(vec![leaf("Alpha alpha alpha garden watering")]),
        para(vec![leaf("Bravo bravo bravo garden watering")]),
        para(vec![leaf("Charlie charlie charlie garden watering")]),
    ]);
    let query = fixture.id("Alpha alpha alpha garden watering");
    let budget = 1800usize;
    let (index, precomputed) =
        build(&rt, doc, &fixture, Some(query), budget).expect("related build");
    assert!(index.is_partial(), "small cap marks the index partial");
    assert!(
        index.store_bytes() <= budget,
        "feature store stays under the budget"
    );
    assert!(index.bytes() >= index.store_bytes());
    let ranking = precomputed.expect("precomputed").1;
    assert!(ranking.partial);
    let query_index = index_of(&index, doc, query).expect("query index");
    assert!(
        index.has_text(query_index),
        "first eligible block got its vector"
    );
    assert_eq!(
        index.vector_entries(),
        2,
        "one text and one structure entry"
    );
    let vector_bytes = rt.counters().snapshot().vector_bytes;
    assert_eq!(vector_bytes as usize, index.store_bytes());
}

#[tokio::test]
async fn related_build_checks_cancel_revision_and_worker_deadlines() {
    let rt = runtime();
    let doc = DocId(24);
    let mut fixture = doc_fixture(vec![para(vec![leaf("Garden watering schedule")])]);
    let key = field_key(&rt, doc, &fixture.read);
    let session = rt.session_key().expect("session");

    // Cooperative cancellation before build.
    let cancel = AtomicBool::new(true);
    let err = build_related_index_with_budget(
        &ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
        &key,
        rt.params(),
        rt.keys(),
        &session,
        &cancel,
        rt.counters(),
        None,
        DEFAULT_STORE_BUDGET,
    )
    .expect_err("cancelled build");
    assert_eq!(err, ReprError::Canceled);

    // A newer document revision makes the build stale.
    fixture
        .writer
        .apply(DocOp::InsertSubtree {
            parent: fixture.read.with(WebDoc::root),
            before: None,
            subtree: Arc::new(leaf("New paragraph after key")),
        })
        .expect("mutate");
    fixture.writer.publish();
    let cancel = AtomicBool::new(false);
    let err = build_related_index_with_budget(
        &ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
        &key,
        rt.params(),
        rt.keys(),
        &session,
        &cancel,
        rt.counters(),
        None,
        DEFAULT_STORE_BUDGET,
    )
    .expect_err("stale revision");
    assert_eq!(err, ReprError::Stale);

    // Worker deadline on the related build and query kinds returns the typed failures.
    let (rt2, rx) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    let rev = fixture.read.with(WebDoc::revision);
    let fk = FieldKey::new(
        GraphScope::Document(doc),
        rev,
        rt2.epoch(),
        &avail(),
        &DEFAULT_CONTEXT,
        rt2.params(),
    );
    let job = rt2.shared.next_job.fetch_add(1, Ordering::Relaxed);
    let request = ReprRequest {
        job,
        key: fk,
        source: src.clone(),
        kind: ReprRequestKind::RelatedBuild { current: None },
        deadline: Instant::now(),
    };
    let reply = run_worker_job_inner(request, &rt2).await;
    assert!(matches!(
        reply,
        ReprReply::RelatedBuildFailed {
            err: ReprError::Timeout,
            ..
        }
    ));
    let _ = rx.try_recv();

    // A large scope makes the exact scan exceed a tight deadline deterministically.
    let heavy_children: Vec<SubtreeSpec> = (0..1_500)
        .map(|i| {
            para(vec![leaf(&format!(
                "Garden watering block number {i} with plants and soil"
            ))])
        })
        .collect();
    let heavy_doc = DocId(27);
    let heavy = doc_fixture(heavy_children);
    let hkey = field_key(&rt2, heavy_doc, &heavy.read);
    let (index, _) = build_related_index_with_budget(
        &ScopeSource::Document(heavy_doc, heavy.read.clone(), GraphMeta::default()),
        &hkey,
        rt2.params(),
        rt2.keys(),
        &rt2.session_key().expect("session"),
        &AtomicBool::new(false),
        rt2.counters(),
        None,
        DEFAULT_STORE_BUDGET,
    )
    .expect("index for query deadline");
    let current = index
        .nodes
        .iter()
        .position(|n| n.text.is_some())
        .expect("eligible block");
    let job2 = rt2.shared.next_job.fetch_add(1, Ordering::Relaxed);
    let query_req = ReprRequest {
        job: job2,
        key: hkey,
        source: ScopeSource::Document(heavy_doc, heavy.read.clone(), GraphMeta::default()),
        kind: ReprRequestKind::RelatedQuery {
            index: Arc::new(index),
            current: current as u32,
        },
        deadline: Instant::now() + Duration::from_micros(50),
    };
    let reply = run_worker_job_inner(query_req, &rt2).await;
    assert!(
        matches!(
            reply,
            ReprReply::RelatedQueryFailed {
                err: ReprError::Timeout,
                ..
            }
        ),
        "expected query timeout, got {reply:?}"
    );
}

#[test]
fn related_runtime_cache_cold_build_query_revocation_and_counters() {
    let (rt, rx) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let doc = DocId(25);
    let fixture = doc_fixture(vec![
        para(vec![leaf("Garden watering schedule for plants")]),
        para(vec![leaf("Garden watering guide for summer")]),
        para(vec![leaf("Weather forecast rain tonight")]),
    ]);
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    let query = fixture.id("Garden watering schedule for plants");
    let current_node = ReviewNode::Doc { doc, node: query };
    let current = Some(current_node);
    assert!(matches!(
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Missing
    ));
    let first =
        rt.related_lookup_or_request(src.clone(), rt.epoch(), &avail(), &DEFAULT_CONTEXT, current);
    assert!(matches!(first, RelatedLookup::Pending));
    let req = rx.try_recv().expect("related build request");
    assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    assert_eq!(rt.counters().snapshot().related_builds, 1);
    assert!(rt.counters().snapshot().vector_entries > 0);
    assert!(rt.counters().snapshot().vector_bytes > 0);

    let RelatedLookup::Ready(index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("related index ready");
    };
    let qi = index.index_of(current_node).expect("query index");
    let ranking = match rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, qi) {
        RelatedQueryLookup::Ready(r) => r,
        RelatedQueryLookup::Pending
        | RelatedQueryLookup::Failed(_)
        | RelatedQueryLookup::Missing
        | RelatedQueryLookup::Disabled => {
            panic!("precomputed ranking expected")
        }
    };
    assert!(!ranking.absent);
    assert!(!ranking.indices.contains(&qi));

    // A different current block needs one explicit query job.
    let other = fixture.id("Weather forecast rain tonight");
    let oi = index
        .index_of(ReviewNode::Doc { doc, node: other })
        .expect("other");
    assert!(matches!(
        rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, oi),
        RelatedQueryLookup::Missing
    ));
    assert!(matches!(
        rt.related_query_or_request(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, oi),
        RelatedQueryLookup::Pending
    ));
    let qreq = rx.try_recv().expect("related query request");
    assert!(matches!(qreq.kind, ReprRequestKind::RelatedQuery { .. }));
    let qreply = rt.run_job_now(qreq);
    assert!(matches!(qreply, ReprReply::RelatedQueried { .. }));
    assert!(rt.complete(&qreply));
    assert!(matches!(
        rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, oi),
        RelatedQueryLookup::Ready(_)
    ));
    assert_eq!(rt.counters().snapshot().related_queries, 1);

    // Revocation removes the related entry immediately and updates the gauges.
    rt.drop_scope(GraphScope::Document(doc));
    assert!(matches!(
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Missing
    ));
    let snap = rt.counters().snapshot();
    assert_eq!(snap.revocations, 1);
    assert_eq!(snap.vector_entries, 0);
    assert_eq!(snap.vector_bytes, 0);

    // Privacy epoch bump clears both caches and counts dropped related entries.
    let (rt2, _rx2) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let src2 = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    assert!(matches!(
        rt2.related_lookup_or_request(
            src2.clone(),
            rt2.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            current,
        ),
        RelatedLookup::Pending
    ));
    let req2 = rx.try_recv();
    assert!(req2.is_err(), "other runtime has its own queue");
    rt2.clear();
    assert!(matches!(
        rt2.related_lookup(&src2, rt2.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Missing
    ));
    assert_eq!(rt2.counters().snapshot().vector_entries, 0);
}

#[test]
fn related_source_can_validate_and_jump_and_skip_sec_retargets() {
    // Covered through the chooser source in commands tests; this checks index target shape.
    let rt = runtime();
    let doc = DocId(26);
    let fixture = doc_fixture(vec![para(vec![leaf("Garden watering schedule")])]);
    let (index, _) = build(&rt, doc, &fixture, None, DEFAULT_STORE_BUDGET).expect("build");
    let id = fixture.id("Garden watering schedule");
    let idx = index_of(&index, doc, id).expect("index");
    let target = index.target(idx).expect("target");
    assert_eq!(target.scope, GraphScope::Document(doc));
    assert_eq!(target.node, ReviewNode::Doc { doc, node: id });
}

#[test]
fn raw_fields_x11_and_structure_tokens_cover_core_adapter() {
    // Direct adapter checks stay in this module's scope: name/desc/text join and X-11 lines
    // are filtered before keys; structure tokens use only NodeFeatures.
    use super::vectors::{RawFields, candidate_view, x11_clean_field};
    let clean = x11_clean_field("Public line\napi_key: secret-token-123\n\n\n\nNext line")
        .expect("non-secret lines remain");
    assert_eq!(clean, "Public line\nNext line");
    assert!(
        x11_clean_field("Public line\napi_key: secret-token-123\nNext line")
            .is_some_and(|s| !s.contains("Next line")),
        "the prompt window drops the following lines (X-11 recall)"
    );
    assert!(x11_clean_field("Password:\nhunter2").is_none());
    let features = gorca_graph::NodeFeatures::default();
    let raw = RawFields {
        name: Some("Public name".to_owned()),
        desc: Some("Public description".to_owned()),
        text: Some("Public body".to_owned()),
        secret: false,
        password_role: false,
        inside_password: false,
        sensitive_app: false,
        system_prompt: false,
        terminal: false,
        editable: false,
    };
    let cand = candidate_view(&features, Some(&raw), false);
    assert_eq!(cand.name, Some("Public name"));
    assert_eq!(cand.desc, Some("Public description"));
    assert_eq!(cand.text, Some("Public body"));
    assert!(!cand.unknown);
    let none = candidate_view(&features, None, false);
    assert!(none.unknown);
    let session = SessionKey::from_bytes(SESSION);
    let key = content_key(&HmacSha256, &session, Modality::Text, "x");
    let _ = key;
    assert!(encode_hash_ngram(&HmacSha256, &session, HASH_NGRAM_TEXT, "public text").is_ok());
}

#[test]
fn document_x5_meta_redacts_unmarked_nodes_and_blocks_keys_vectors() {
    let rt = runtime();
    let doc = DocId(29);
    let fixture = doc_fixture(vec![
        para(vec![leaf("Vault X5 canary garden watering schedule")]),
        para(vec![leaf("Vault X5 canary soil moisture tips")]),
    ]);
    let canary = fixture.id("Vault X5 canary garden watering schedule");
    let meta = GraphMeta::new(
        AppStableId::from_name("org.example.Browser"),
        TOOLKIT_GECKO,
        true,
    );
    // Defense in depth: even an unmarked document node carries the real X-5 flag into the
    // privacy policy through the raw adapter.
    let raw = fixture
        .read
        .with(|d| super::vectors::raw_doc_node(d, canary, true, meta))
        .expect("raw fields");
    assert!(raw.sensitive_app, "real scope metadata reaches the policy");
    // The graph snapshot built with the real metadata redacts every node (no raw read).
    let key = field_key(&rt, doc, &fixture.read);
    let cancel = AtomicBool::new(false);
    let source = ScopeSource::Document(doc, fixture.read.clone(), meta);
    let field = super::worker::build_from_source(&source, &key, rt.params(), rt.keys(), &cancel)
        .expect("field build");
    assert!(
        field.snapshot.identities.iter().all(|id| id.redacted),
        "every node redacted under X-5 metadata"
    );
    assert_eq!(
        field.snapshot.summary.counts_by_status[CoverageStatus::Covered.code() as usize],
        0
    );
    assert_eq!(
        field.snapshot.summary.counts_by_status[CoverageStatus::Partial.code() as usize],
        0
    );
    assert_eq!(
        field.snapshot.summary.counts_by_status[CoverageStatus::Uncovered.code() as usize],
        0
    );
    // Related index built for the same sensitive Document scope stores no keys or vectors.
    let (index, query) =
        build_with_meta(&rt, doc, &fixture, Some(canary), DEFAULT_STORE_BUDGET, meta)
            .expect("related build");
    assert_eq!(index.vector_entries(), 0);
    assert!(index.text_keys.is_empty());
    assert!(index.struct_keys.is_empty());
    assert!(query.is_some_and(|(_, ranking)| ranking.absent));
    let debug = format!("{index:?}");
    assert!(!debug.contains("Vault"));
    let counters = rt.counters_extra();
    assert!(!counters.contains("Vault"));
    // The raw adapter also marks X-6 modal prompt subtrees fail-closed independently.
    let modal_nodes = doc_fixture(vec![leaf_sem(
        "prompt canary",
        SemRole::Dialog,
        SemFlags::MODAL | SemFlags::SECRET,
    )]);
    let modal_id = modal_nodes.id("prompt canary");
    let raw_modal = modal_nodes
        .read
        .with(|d| super::vectors::raw_doc_node(d, modal_id, true, GraphMeta::default()))
        .expect("modal raw");
    assert!(raw_modal.system_prompt, "modal prompt subtree is marked");
    assert!(raw_modal.secret);
}

#[test]
fn related_key_includes_availability_and_context() {
    let rt = runtime();
    let fixture = doc_fixture(vec![para(vec![leaf("Garden watering schedule")])]);
    let src = ScopeSource::Document(DocId(30), fixture.read.clone(), GraphMeta::default());
    let a = rt.related_key(&src, rt.epoch(), avail(), DEFAULT_CONTEXT);
    let b = rt.related_key(
        &src,
        rt.epoch(),
        [Milli::ONE, Milli::ONE, Milli::ZERO],
        DEFAULT_CONTEXT,
    );
    let c = rt.related_key(
        &src,
        rt.epoch(),
        avail(),
        [Milli::ONE, Milli::ZERO, Milli::ZERO],
    );
    assert_ne!(a, b, "availability change invalidates the related key");
    assert_ne!(a, c, "context change invalidates the related key");
    assert_eq!(
        a,
        RelatedKey::from_field(&FieldKey::new(
            src.scope(),
            src.revision(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            rt.params(),
        ))
    );
}
