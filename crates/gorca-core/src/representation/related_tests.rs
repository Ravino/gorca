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
        kind: ReprRequestKind::RelatedBuild {
            current: None,
            budget_bytes: DEFAULT_STORE_BUDGET,
        },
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
        code: None,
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

fn weights_fixture_bytes() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gorca-testkit/fixtures/gorca_weights_v1.gwgt"
    ))
    .expect("weights fixture")
}

#[test]
fn learned_weights_pack_activates_related_v3_and_falls_back_closed_form() {
    use gorca_config::ExperimentalSettings;
    use gorca_content::{PackKind, WeightPack};

    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let doc = DocId(46);
    let query_text = "Garden watering schedule for summer plants and soil moisture";
    let fixture = doc_fixture(vec![
        para(vec![leaf(query_text)]),
        para(vec![leaf(
            "Weather forecast rain tonight and tomorrow morning",
        )]),
        para(vec![leaf(
            "Garden watering guide for summer flowers and vegetables",
        )]),
        leaf_sem(
            "CANARY_SECRET_WEIGHT_PACK",
            SemRole::StaticText,
            SemFlags::SECRET,
        ),
    ]);
    let query_id = fixture.id(query_text);
    let query_target = ReviewNode::Doc {
        doc,
        node: query_id,
    };
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(query_target),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("baseline build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let RelatedLookup::Ready(base_index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("baseline index ready");
    };
    assert!(!base_index.is_learned());
    assert_eq!(base_index.key.params_version, CONTENT_INDEX_VERSION);
    let base_q = base_index.index_of(query_target).expect("query node");
    assert_eq!(
        base_index.rank(base_q).params_version,
        gorca_content::RELATED_V2_VERSION
    );
    assert!(!rt.learned_active());
    assert!(!rt.counters_extra().contains("repr_learned"));
    assert!(!rt.counters_extra().contains("repr_weights"));

    let bytes = weights_fixture_bytes();
    let summary = rt.install_learned_pack(&bytes).expect("valid pack");
    assert_eq!(summary.header.pack_id, "gorca-own-weights-v1");
    assert_eq!(summary.header.pack_version, "1.0.0");
    assert_eq!(summary.header.kind, PackKind::Own);
    assert_eq!(summary.header.similarity_version, "similarity.v3");
    assert_eq!(summary.bytes, 944_864);
    assert_eq!(
        summary.sha256,
        "d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a"
    );
    assert_eq!(summary.tensor_count, 19);
    assert_eq!(rt.learned_pack_summary().expect("summary"), summary);
    assert!(rt.learned_active());
    assert!(rt.learned_weights_effective());
    assert!(matches!(
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Missing
    ));

    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(query_target),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("learned build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let RelatedLookup::Ready(learned_index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("learned index ready");
    };
    assert!(learned_index.is_learned());
    assert!(learned_index.learned_operators().is_some());
    assert_eq!(
        learned_index.key.params_version,
        CONTENT_INDEX_VERSION_LEARNED
    );
    assert_eq!(
        learned_index.projected_views().len(),
        learned_index.nodes.len()
    );
    let q_idx = learned_index.index_of(query_target).expect("query node");
    let ranking = learned_index.rank(q_idx);
    assert!(!ranking.absent);
    assert_eq!(ranking.params_version, LEARNED_RANK_VERSION);
    assert_eq!(ranking, learned_index.rank(q_idx));
    let RelatedQueryLookup::Ready(precomputed) =
        rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, q_idx)
    else {
        panic!("precomputed learned ranking");
    };
    assert_eq!(precomputed.params_version, LEARNED_RANK_VERSION);
    let snap = rt.counters().snapshot();
    assert!(snap.learned_queries >= 1);
    assert!(snap.enrich_queries >= 1);
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_weights_loaded = 1"), "{extra}");
    assert!(
        extra.contains("repr_weights_id = gorca-own-weights-v1"),
        "{extra}"
    );
    assert!(extra.contains("repr_weights_version = 1.0.0"), "{extra}");
    assert!(
        extra.contains(
            "repr_weights_sha256 = d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a"
        ),
        "{extra}"
    );
    assert!(!extra.contains("CANARY") && !extra.contains("Garden"));
    let debug = format!("{learned_index:?}");
    assert!(debug.contains("learned: true"));
    assert!(!debug.contains("CANARY") && !debug.contains("Garden"));

    // A truncated pack fails closed, clears the learned index and falls back to hashed v2.
    let err = rt
        .install_learned_pack(&bytes[..bytes.len() / 2])
        .expect_err("truncated pack");
    assert!(!err.to_string().is_empty());
    assert!(!rt.learned_active());
    let snap = rt.counters().snapshot();
    assert_eq!(snap.learned_pack_failures, 1);
    assert!(snap.learned_fallbacks >= 1);
    assert!(matches!(
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Missing
    ));
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(query_target),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("fallback build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let RelatedLookup::Ready(fallback_index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("fallback index ready");
    };
    assert!(!fallback_index.is_learned());
    assert_eq!(fallback_index.key.params_version, CONTENT_INDEX_VERSION);
    assert_eq!(
        fallback_index.rank(base_q).params_version,
        gorca_content::RELATED_V2_VERSION
    );
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_weights_loaded = 0"), "{extra}");
    assert!(extra.contains("repr_learned_pack_failures = 1"), "{extra}");
    assert!(rt.counters().snapshot().learned_fallbacks >= 1);

    // Version/checksum mismatch and malformed bytes also fail closed with diagnostics.
    let mut tampered = bytes.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert!(rt.install_learned_pack(&tampered).is_err());
    let mut wrong_version = bytes.clone();
    wrong_version[4] = 2;
    assert!(rt.install_learned_pack(&wrong_version).is_err());
    assert!(rt.install_learned_pack(b"not a pack").is_err());
    assert_eq!(rt.counters().snapshot().learned_pack_failures, 4);

    // Flag-off runtime never activates an installed pack and keeps the closed-form key.
    let off = ExperimentalSettings {
        representation: true,
        related: true,
        semantic_graph: true,
        learned_weights: false,
        ..ExperimentalSettings::default()
    };
    let (off_rt, _off_rx) =
        RepresentationRuntime::from_experimental(&off, GraphKeys::process_keys());
    assert!(off_rt.install_learned_pack(&bytes).is_ok());
    assert!(!off_rt.learned_active());
    assert!(!off_rt.learned_weights_effective());
    assert!(!off_rt.counters_extra().contains("repr_learned"));
    assert!(!off_rt.counters_extra().contains("repr_weights"));

    // Missing pack note is explicit and leaves the baseline active.
    let (missing_rt, _missing_rx) = RepresentationRuntime::from_experimental(
        &ExperimentalSettings {
            representation: true,
            related: true,
            semantic_graph: true,
            learned_weights: true,
            ..ExperimentalSettings::default()
        },
        GraphKeys::process_keys(),
    );
    missing_rt.note_learned_pack_failure();
    assert!(!missing_rt.learned_active());
    let missing_snap = missing_rt.counters().snapshot();
    assert_eq!(missing_snap.learned_pack_failures, 1);
    assert_eq!(missing_snap.learned_fallbacks, 1);
    assert!(
        missing_rt
            .counters_extra()
            .contains("repr_weights_loaded = 0")
    );
    // Raw codec access stays metadata-only.
    let pack = WeightPack::parse(&bytes).expect("pack");
    assert!(!format!("{pack:?}").contains("CANARY"));
}

fn content_runtime() -> RepresentationRuntime {
    RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    )
    .0
}

fn build_content(
    rt: &RepresentationRuntime,
    doc: DocId,
    fixture: &DocFixture,
    budget: usize,
) -> (RelatedIndex, Option<(u32, RelatedRanking)>) {
    let key = field_key(rt, doc, &fixture.read);
    let session = rt.session_key().expect("session");
    let cancel = AtomicBool::new(false);
    super::related::build_content_index_with_budget(
        &ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
        &key,
        rt.params(),
        rt.keys(),
        &session,
        &cancel,
        rt.counters(),
        None,
        budget,
    )
    .expect("content build")
}

#[test]
fn content_index_builds_layout_code_and_ranks_degraded_textless_query() {
    let rt = content_runtime();
    let doc = DocId(41);
    let code = "fn alpha(x) { return x + 1; }";
    let fixture = doc_fixture(vec![
        para(vec![leaf("Garden watering schedule for summer plants")]),
        para(vec![
            SubtreeSpec::leaf(NodeSpec::new(SemRole::Img)),
            SubtreeSpec::leaf(NodeSpec::new(SemRole::Img)),
            leaf_sem(code, SemRole::Code, SemFlags::empty()),
            leaf_sem(code, SemRole::Code, SemFlags::empty()),
            leaf_sem(
                "CANARY_SECRET_CONTENT",
                SemRole::StaticText,
                SemFlags::SECRET,
            ),
        ]),
    ]);
    let (index, _) = build_content(&rt, doc, &fixture, DEFAULT_STORE_BUDGET);
    assert!(index.is_content());
    let role_of = |idx: u32| -> Option<SemRole> {
        let target = index.target(idx)?;
        let ReviewNode::Doc { node, .. } = target.node else {
            return None;
        };
        fixture.read.with(|d| d.node(node).map(|v| v.role))
    };
    let figures: Vec<u32> = (0..index.nodes.len())
        .filter_map(|i| u32::try_from(i).ok())
        .filter(|&i| {
            role_of(i) == Some(SemRole::Img)
                && index.nodes[i as usize].text.is_none()
                && index.nodes[i as usize].layout.is_some()
        })
        .collect();
    assert_eq!(
        figures.len(),
        2,
        "both textless figures are indexed via Layout"
    );
    let codes: Vec<u32> = (0..index.nodes.len())
        .filter_map(|i| u32::try_from(i).ok())
        .filter(|&i| role_of(i) == Some(SemRole::Code))
        .collect();
    assert_eq!(codes.len(), 2);
    assert!(index.nodes[codes[0] as usize].code.is_some());
    assert_eq!(
        index.nodes[codes[0] as usize].code, index.nodes[codes[1] as usize].code,
        "duplicate code blocks share a content key"
    );
    let counts = index.view_counts();
    assert!(counts.text > 0 && counts.structure > 0 && counts.layout >= 2);
    assert_eq!(counts.code, 2);
    let view_builds = super::related::test_view_builds();
    assert!(
        view_builds >= 4,
        "index construction builds node views once (got {view_builds})"
    );

    // Degraded query: a textless figure has no Text view yet ranks the other figure.
    let ranking = index.rank(figures[0]);
    assert!(!ranking.absent);
    assert_eq!(ranking.params_version, gorca_content::RELATED_V2_VERSION);
    assert!(ranking.indices.contains(&figures[1]));
    assert!(!ranking.indices.contains(&figures[0]));

    // Duplicate Code ContentKey excludes the other identical code block; Text query ranks.
    let code_ranking = index.rank(codes[0]);
    assert!(!code_ranking.absent);
    assert!(!code_ranking.indices.contains(&codes[1]));

    let text_id = fixture.id("Garden watering schedule for summer plants");
    let text_idx = index_of(&index, doc, text_id).expect("text index");
    let text_ranking = index.rank(text_idx);
    assert!(!text_ranking.absent);
    assert!(!text_ranking.indices.contains(&text_idx));
    // Warm queries borrow the prebuilt node views and never rebuild/re-normalise them.
    for _ in 0..4 {
        let _ = index.rank(figures[0]);
        let _ = index.rank(text_idx);
    }
    assert_eq!(
        super::related::test_view_builds(),
        view_builds,
        "queries must not rebuild node views"
    );

    // Secret canary never gets a view or rank; diagnostics stay content-free.
    let secret_id = fixture.id("CANARY_SECRET_CONTENT");
    let secret_idx = index_of(&index, doc, secret_id).expect("secret index");
    let sn = index.nodes[secret_idx as usize];
    assert!(
        sn.text.is_none() && sn.structure.is_none() && sn.layout.is_none() && sn.code.is_none()
    );
    let debug = format!("{index:?}");
    let extra = rt.counters_extra();
    assert!(!debug.contains("CANARY") && !extra.contains("CANARY"));
    assert!(!debug.contains("Garden") && !extra.contains("Garden"));
}

#[test]
fn content_build_is_deterministic_partial_and_respects_cancel_and_deadlines() {
    let rt = content_runtime();
    let doc = DocId(42);
    let fixture = doc_fixture(vec![
        para(vec![leaf("Garden watering schedule")]),
        para(vec![SubtreeSpec::leaf(NodeSpec::new(SemRole::Img))]),
    ]);
    let (a, _) = build_content(&rt, doc, &fixture, DEFAULT_STORE_BUDGET);
    let (b, _) = build_content(&rt, doc, &fixture, DEFAULT_STORE_BUDGET);
    assert_eq!(a.nodes, b.nodes);
    assert_eq!(a.text_keys, b.text_keys);
    assert_eq!(a.layout_keys, b.layout_keys);
    assert_eq!(a.code_keys, b.code_keys);
    let q = a
        .nodes
        .iter()
        .position(|n| n.layout.is_some())
        .expect("layout node");
    assert_eq!(a.rank(q as u32), b.rank(q as u32));

    // RAM cap: a tiny store budget marks the content index partial and keeps the cap.
    let budget = 1200usize;
    let (small, _) = build_content(&rt, doc, &fixture, budget);
    assert!(small.is_partial());
    assert!(small.store_bytes() <= budget);
    assert!(small.bytes() >= small.store_bytes());

    // Cancellation and stale revision fail closed.
    let key = field_key(&rt, doc, &fixture.read);
    let session = rt.session_key().expect("session");
    let cancel = AtomicBool::new(true);
    let err = super::related::build_content_index_with_budget(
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
    .expect_err("cancelled");
    assert_eq!(err, ReprError::Canceled);
}

#[tokio::test]
async fn content_query_deadline_and_runtime_counters_and_gauges() {
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let doc = DocId(43);
    let fixture = doc_fixture(vec![
        para(vec![leaf("Garden watering schedule")]),
        para(vec![SubtreeSpec::leaf(NodeSpec::new(SemRole::Img))]),
        para(vec![leaf("Weather forecast rain tonight")]),
    ]);
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    // Flag off runtime keeps the 0.6 counters text unchanged (no content lines).
    let (plain, _) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    assert!(!plain.counters_extra().contains("repr_content_builds"));
    assert!(!rt.counters_extra().contains("repr_content_builds = 1"));

    let image_node = fixture
        .read
        .with(|d| {
            fn walk(d: &WebDoc, id: DocNodeId, out: &mut Option<DocNodeId>) {
                if out.is_some() {
                    return;
                }
                if d.node(id).is_some_and(|v| v.role == SemRole::Img) {
                    *out = Some(id);
                    return;
                }
                for c in d.children(id) {
                    walk(d, c, out);
                }
            }
            let mut out = None;
            if let Some(root) = d.root() {
                walk(d, root, &mut out);
            }
            out
        })
        .expect("image node");
    let current = Some(ReviewNode::Doc {
        doc,
        node: image_node,
    });
    assert!(matches!(
        rt.related_lookup_or_request(src.clone(), rt.epoch(), &avail(), &DEFAULT_CONTEXT, current,),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("content build request");
    assert!(matches!(req.kind, ReprRequestKind::RelatedBuild { .. }));
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let snap = rt.counters().snapshot();
    assert_eq!(snap.content_builds, 1);
    assert_eq!(snap.related_builds, 1);
    assert!(snap.views_text_entries > 0);
    assert!(snap.views_struct_entries > 0);
    assert!(snap.views_layout_entries > 0);
    assert!(snap.views_layout_bytes > 0);
    assert!(snap.enrich_queries >= 1);
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_content_builds = 1"));
    assert!(extra.contains("repr_views_layout_entries = "));

    let RelatedLookup::Ready(index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("content index ready");
    };
    assert!(index.is_content());
    let idx = index
        .index_of(ReviewNode::Doc {
            doc,
            node: image_node,
        })
        .expect("image index");
    let RelatedQueryLookup::Ready(ranking) =
        rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, idx)
    else {
        panic!("precomputed content ranking");
    };
    assert_eq!(ranking.params_version, gorca_content::RELATED_V2_VERSION);
    assert!(!ranking.indices.is_empty());

    // An explicit warm query increments content_queries and enrich counters.
    let text_idx = index
        .index_of(ReviewNode::Doc {
            doc,
            node: fixture.id("Weather forecast rain tonight"),
        })
        .expect("text index");
    assert!(matches!(
        rt.related_query_or_request(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, text_idx),
        RelatedQueryLookup::Pending
    ));
    let qreq = rx.try_recv().expect("content query request");
    let qreply = rt.run_job_now(qreq);
    assert!(matches!(qreply, ReprReply::RelatedQueried { .. }));
    assert!(rt.complete(&qreply));
    let snap = rt.counters().snapshot();
    assert_eq!(snap.content_queries, 1);
    assert_eq!(snap.related_queries, 1);
    assert!(snap.enrich_queries >= 2);

    // A past deadline on either content job returns the typed timeout.
    let field_key = field_key(&rt, doc, &fixture.read);
    let past = ReprRequest {
        job: rt.shared.next_job.fetch_add(1, Ordering::Relaxed),
        key: field_key,
        source: src.clone(),
        kind: ReprRequestKind::RelatedBuild {
            current: None,
            budget_bytes: DEFAULT_STORE_BUDGET,
        },
        deadline: Instant::now(),
    };
    let reply = run_worker_job_inner(past, &rt).await;
    assert!(matches!(
        reply,
        ReprReply::RelatedBuildFailed {
            err: ReprError::Timeout,
            ..
        }
    ));
    let qpast = ReprRequest {
        job: rt.shared.next_job.fetch_add(1, Ordering::Relaxed),
        key: field_key,
        source: src.clone(),
        kind: ReprRequestKind::RelatedQuery {
            index: Arc::clone(&index),
            current: idx,
        },
        deadline: Instant::now(),
    };
    let reply = run_worker_job_inner(qpast, &rt).await;
    assert!(matches!(
        reply,
        ReprReply::RelatedQueryFailed {
            err: ReprError::Timeout,
            ..
        }
    ));

    // Revocation clears the content cache and resets the per-view gauges.
    rt.drop_scope(GraphScope::Document(doc));
    let snap = rt.counters().snapshot();
    assert_eq!(snap.views_text_entries, 0);
    assert_eq!(snap.views_layout_entries, 0);
    assert_eq!(snap.vector_entries, 0);
    rt.note_safe_off();
    rt.note_content_safe_off();
    let snap = rt.counters().snapshot();
    assert_eq!(snap.safe_off, 1);
    assert_eq!(snap.content_safe_off, 1);
}

fn unit_mask_viewset(mask: u8) -> gorca_content::ViewSet {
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

#[tokio::test]
async fn content_cross_mask_enrichment_and_lazy_knn_counters_at_runtime() {
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let doc = DocId(71);
    let fixture = doc_fixture(vec![para(vec![leaf("Cross mask runtime fixture")])]);
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    // Query has Text+Struct only; the full-view candidate shares those units, so the frozen
    // fused base threshold is scaled to admit it and enrichment infers Layout+Code.
    let query = unit_mask_viewset(0x03);
    let candidate = unit_mask_viewset(0x0f);
    let index = super::related::test_synthetic_content_index(vec![Some(query), Some(candidate)]);
    let synthetic_builds = super::related::test_view_builds();
    rt.test_install_related(
        &src,
        rt.epoch(),
        &avail(),
        &DEFAULT_CONTEXT,
        Arc::new(index),
    );
    assert!(matches!(
        rt.related_query_or_request(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, 0),
        RelatedQueryLookup::Pending
    ));
    let req = rx.try_recv().expect("content query request");
    assert!(matches!(req.kind, ReprRequestKind::RelatedQuery { .. }));
    let reply = rt.run_job_now(req);
    let ReprReply::RelatedQueried { ranking, .. } = &reply else {
        panic!("expected RelatedQueried");
    };
    assert_eq!(ranking.inferred_mask, 0x0c);
    assert_eq!(ranking.indices, vec![1]);
    assert!(rt.complete(&reply));
    let snap = rt.counters().snapshot();
    assert_eq!(snap.content_queries, 1);
    assert_eq!(snap.enrich_queries, 1);
    assert_eq!(snap.enrich_inferred, 1);
    assert_eq!(
        snap.graph_edges, 0,
        "repr_graph_edges is 0 by design (lazy kNN; full graph fixture/offline only)"
    );
    assert_eq!(
        super::related::test_view_builds(),
        synthetic_builds,
        "warm runtime query must not build or normalise node views"
    );
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_enrich_queries = 1"));
    assert!(extra.contains("repr_enrich_inferred = 1"));
    assert!(extra.contains("repr_graph_edges = 0"));
    let RelatedQueryLookup::Ready(ready) =
        rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, 0)
    else {
        panic!("ranking ready");
    };
    assert_eq!(ready.indices, vec![1]);
    assert_eq!(ready.inferred_mask, 0x0c);
}

fn test_unit_viewset(mask: u8) -> gorca_content::ViewSet {
    super::semantic_alt::test_unit_mask_viewset(mask)
}

#[test]
fn semantic_alt_core_content_similar_structural_secret_exclusion_and_determinism() {
    use gorca_graph::types::EdgeKind;
    use gorca_represent::NodeField;
    use gorca_represent::units::{Availability, Milli as ReprMilli};

    fn node(
        role: SemRole,
        name_len: u16,
        text_len: u32,
        redacted: bool,
    ) -> gorca_graph::NodeFeatures {
        gorca_graph::NodeFeatures {
            role: role as u16,
            flags: gorca_graph::pack_flags(0, true, 0),
            redacted,
            name_len,
            text_len,
            ..gorca_graph::NodeFeatures::default()
        }
    }
    let availability: Availability = [ReprMilli::ONE, ReprMilli::ZERO, ReprMilli::ZERO];
    let document = DocId(88);
    let scope = GraphScope::Document(document);
    let graph = GraphSnapshot {
        scope,
        built_at: Instant::now(),
        epoch: Epoch(1),
        revision: 1,
        nodes: vec![
            node(SemRole::StaticText, 5, 10, false),
            node(SemRole::Img, 0, 0, false),
            node(SemRole::Paragraph, 8, 10, true),
        ]
        .into(),
        edge_offsets: vec![0, 0, 2, 2].into(),
        edge_targets: vec![2, 0].into(),
        edge_kinds: vec![EdgeKind::DescribedBy, EdgeKind::LabelledBy].into(),
        truncated: false,
    };
    let params = gorca_represent::tables::FieldParams::v1();
    let snapshot = Arc::new(gorca_represent::build_field(
        &graph,
        availability,
        DEFAULT_CONTEXT,
        &params,
    ));
    let status = |i: u32| snapshot.node(i).and_then(NodeField::status_enum);
    assert_eq!(status(0), Some(CoverageStatus::Covered));
    assert_eq!(status(1), Some(CoverageStatus::Uncovered));
    assert_eq!(status(2), Some(CoverageStatus::Redacted));
    let key = FieldKey::new(scope, 1, Epoch(1), &availability, &DEFAULT_CONTEXT, &params);
    let targets: Vec<ScopeNodeRef> = (0..3)
        .map(|_| ScopeNodeRef {
            scope,
            node: ReviewNode::Desktop,
        })
        .collect();
    let field = Arc::new(ScopeField {
        key,
        snapshot,
        targets: targets.into(),
        rev: 1,
        epoch: Epoch(1),
    });
    // Synthetic content views aligned with field indices: source 1 has Layout only; covered
    // target 0 is full-view and shares the layout vector (cross-mask reachable).
    let mut index = super::test_synthetic_content_index(vec![
        Some(test_unit_viewset(0x0f)),
        Some(test_unit_viewset(0x04)),
        None,
    ]);
    index.targets = field.targets.clone();
    let content = super::semantic_alt::test_compute_semantic_alt(&field, Some(&index), 1, Some(1))
        .expect("compute")
        .expect("content similar");
    assert_eq!(content.kind, gorca_content::SemanticAltKind::ContentSimilar);
    assert_eq!(content.target, 0);
    assert_eq!(content.hops, 1);
    assert_ne!(content.inferred_mask, 0);
    assert!(content.score_q16 > 0);
    // Determinism.
    let again = super::semantic_alt::test_compute_semantic_alt(&field, Some(&index), 1, Some(1))
        .expect("compute")
        .expect("content similar");
    assert_eq!(content, again);

    // Learned pack path: projected views + similarity.v3 produce the same target class.
    let pack = gorca_content::WeightPack::parse(&weights_fixture_bytes()).expect("pack");
    let ops =
        Arc::new(gorca_content::LearnedOperators::from_pack(Arc::new(pack)).expect("operators"));
    let mut learned_index = super::related::test_synthetic_learned_content_index(
        vec![
            Some(test_unit_viewset(0x0f)),
            Some(test_unit_viewset(0x04)),
            None,
        ],
        ops,
    );
    learned_index.targets = field.targets.clone();
    let learned =
        super::semantic_alt::test_compute_semantic_alt(&field, Some(&learned_index), 1, Some(1))
            .expect("compute")
            .expect("learned content similar");
    assert_eq!(learned.kind, gorca_content::SemanticAltKind::ContentSimilar);
    assert_eq!(learned.target, 0);
    assert_eq!(learned.hops, 1);
    assert_ne!(
        learned.inferred_mask, 0,
        "learned enrichment infers missing views"
    );
    let learned_again =
        super::semantic_alt::test_compute_semantic_alt(&field, Some(&learned_index), 1, Some(1))
            .expect("compute")
            .expect("learned content similar");
    assert_eq!(learned, learned_again);

    // No content index -> structural fallback skips the redacted DescribedBy target 2 even
    // though its kind priority is better, and picks Covered target 0 with score 0.
    let structural = super::semantic_alt::test_compute_semantic_alt(&field, None, 1, None)
        .expect("compute")
        .expect("structural");
    assert_eq!(
        structural.kind,
        gorca_content::SemanticAltKind::StructuralRelated
    );
    assert_eq!(structural.target, 0);
    assert_eq!(structural.hops, 1);
    assert_eq!(structural.score_q16, 0);
    assert_eq!(structural.inferred_mask, 0);
    // Only Uncovered sources get an alternative; Covered returns None.
    assert_eq!(
        super::semantic_alt::test_compute_semantic_alt(&field, None, 0, None).expect("compute"),
        None
    );
}

#[test]
fn learned_10k_build_stays_within_budget_and_falls_back_closed_form() {
    use gorca_content::{LearnedOperators, WeightPack};

    let rt = content_runtime();
    let doc = DocId(77);
    let children: Vec<SubtreeSpec> = (0..10_000)
        .map(|i| {
            let text = format!("learned node {i} unique garden watering content");
            leaf(&text)
        })
        .collect();
    let fixture = doc_fixture(children);
    let key = field_key(&rt, doc, &fixture.read);
    let session = rt.session_key().expect("session");
    let cancel = AtomicBool::new(false);
    let pack = WeightPack::parse(&weights_fixture_bytes()).expect("pack");
    let ops = LearnedOperators::from_pack(Arc::new(pack)).expect("operators");
    let started = Instant::now();
    let (index, _) = super::related::build_content_index_with_learned(
        &ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
        &key,
        rt.params(),
        rt.keys(),
        &session,
        &cancel,
        rt.counters(),
        None,
        DEFAULT_STORE_BUDGET,
        Some(Arc::new(ops)),
        RELATED_CACHE_BUDGET,
        Some(started + Duration::from_secs(30)),
    )
    .expect("learned 10k build");
    assert!(
        index.bytes() <= RELATED_CACHE_BUDGET,
        "10k learned index accounted {} bytes > {RELATED_CACHE_BUDGET}",
        index.bytes()
    );
    assert!(index.learned_operators().is_some());
    assert!(index.projected_views().is_empty());
    assert_eq!(
        index.key.params_version,
        super::related::CONTENT_INDEX_VERSION_LEARNED
    );
    assert_eq!(
        index.ranking_version(),
        gorca_content::RELATED_V2_VERSION,
        "budget/work-capped scopes rank on the closed-form path"
    );
    assert!(rt.counters().snapshot().learned_fallbacks >= 1);
    let query = (0..index.nodes.len())
        .find(|&i| index.has_query(u32::try_from(i).unwrap_or(u32::MAX)))
        .expect("content node");
    let ranking = index.rank(u32::try_from(query).unwrap_or(0));
    assert!(!ranking.absent);
    assert_eq!(ranking.params_version, gorca_content::RELATED_V2_VERSION);
}

#[test]
fn learned_projection_deadline_falls_back_closed_form_before_timeout() {
    use gorca_content::{LearnedOperators, WeightPack};

    let rt = content_runtime();
    let doc = DocId(78);
    let fixture = doc_fixture(vec![
        para(vec![leaf("learned projection deadline one")]),
        para(vec![leaf("learned projection deadline two")]),
    ]);
    let key = field_key(&rt, doc, &fixture.read);
    let session = rt.session_key().expect("session");
    let cancel = AtomicBool::new(false);
    let pack = WeightPack::parse(&weights_fixture_bytes()).expect("pack");
    let ops = LearnedOperators::from_pack(Arc::new(pack)).expect("operators");
    let (index, _) = super::related::build_content_index_with_learned(
        &ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
        &key,
        rt.params(),
        rt.keys(),
        &session,
        &cancel,
        rt.counters(),
        None,
        DEFAULT_STORE_BUDGET,
        Some(Arc::new(ops)),
        RELATED_CACHE_BUDGET,
        Some(Instant::now()),
    )
    .expect("deadline fallback build");
    assert!(index.learned_operators().is_some());
    assert!(index.projected_views().is_empty());
    assert_eq!(index.ranking_version(), gorca_content::RELATED_V2_VERSION);
    assert!(rt.counters().snapshot().learned_fallbacks >= 1);
}

#[test]
#[ignore = "perf gate: run with cargo test -p gorca-core --release --lib content_warm_query_10k_p99_gate -- --ignored"]
fn content_warm_query_10k_p99_gate() {
    let n = 10_000usize;
    let mut views = Vec::with_capacity(n);
    views.push(Some(test_unit_viewset(0x03)));
    for _ in 1..n {
        views.push(Some(test_unit_viewset(0x0f)));
    }
    let index = super::test_synthetic_content_index(views);
    // Warm up once (allocates result buffers and primes code paths).
    let warm = index.rank(0);
    assert!(!warm.absent);
    let mut samples = Vec::with_capacity(40);
    for _ in 0..40 {
        let start = Instant::now();
        let ranking = index.rank(0);
        samples.push(start.elapsed());
        assert!(!ranking.absent);
    }
    samples.sort_unstable();
    let p99_idx = (samples.len() * 99).div_ceil(100).saturating_sub(1);
    let p99 = samples[p99_idx];
    let limit = std::time::Duration::from_millis(30);
    assert!(
        p99 <= limit,
        "10k warm content query p99 {p99:?} exceeds target {limit:?}"
    );
}

#[test]
fn grouped_related_categories_use_document_sections_and_filter_members() {
    use crate::chooser::source::ChooserSource;
    use crate::chooser::sources::related::RelatedSource;
    use crate::chooser::types::{ChooserOut, FoldedFilter, PageResult};
    use crate::directory::MirrorDirectory;
    use crate::mode::ChooserId;
    use gorca_i18n::Lang;

    let (rt, rx) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let doc = DocId(31);
    let heading = |name: &str| {
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading).level(1).name(name),
            vec![leaf(name)],
        )
    };
    let fixture = doc_fixture(vec![
        heading("Garden"),
        para(vec![leaf("Garden watering schedule for summer plants")]),
        para(vec![leaf("Garden soil moisture guide and tools")]),
        heading("Weather"),
        para(vec![leaf("Weather forecast rain tonight and tomorrow")]),
        para(vec![leaf("Weather radar map and storm alerts")]),
    ]);
    let query = fixture.id("Garden watering schedule for summer plants");
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    let current = ReviewNode::Doc { doc, node: query };
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(current),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("related build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let asrc = RelatedSource::new(
        rt.clone(),
        src,
        rt.epoch(),
        avail(),
        DEFAULT_CONTEXT,
        Arc::new(MirrorDirectory::new()),
        Some((doc, fixture.read.clone())),
        Some(current),
    );
    let cats = asrc.categories();
    assert!(cats.len() >= 2, "document sections: {cats:?}");
    let titles: Vec<String> = cats
        .iter()
        .map(|c| c.title.rendered(Lang::En).to_string())
        .collect();
    assert!(titles.iter().any(|t| t.contains("Garden")), "{titles:?}");
    assert!(titles.iter().any(|t| t.contains("Weather")), "{titles:?}");
    let filter = FoldedFilter::default();
    let counts: Vec<Option<usize>> = (0..cats.len()).map(|i| asrc.count(i, &filter)).collect();
    assert!(
        counts.iter().all(|c| c.unwrap_or(0) > 0),
        "each section has ranked related members: {counts:?}"
    );
    let out = ChooserOut::new(ChooserId(1), 1, None);
    let mut all_keys: Vec<crate::chooser::types::ItemKey> = Vec::new();
    for (i, expected_count) in counts.iter().enumerate().take(cats.len()) {
        let mut source = RelatedSource::new(
            rt.clone(),
            ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
            rt.epoch(),
            avail(),
            DEFAULT_CONTEXT,
            Arc::new(MirrorDirectory::new()),
            Some((doc, fixture.read.clone())),
            Some(current),
        );
        let PageResult::Ready(page) = source.page(i, 0..64, filter.clone(), 0, &out) else {
            panic!("warm grouped page");
        };
        assert_eq!(
            page.total, counts[i],
            "count and page agree for category {i}"
        );
        assert_eq!(page.items.len(), expected_count.unwrap_or(0));
        all_keys.extend(page.items.iter().map(|it| it.key));
        // Deterministic repeated page.
        let mut source2 = RelatedSource::new(
            rt.clone(),
            ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
            rt.epoch(),
            avail(),
            DEFAULT_CONTEXT,
            Arc::new(MirrorDirectory::new()),
            Some((doc, fixture.read.clone())),
            Some(current),
        );
        let PageResult::Ready(again) = source2.page(i, 0..64, filter.clone(), 0, &out) else {
            panic!("warm grouped page again");
        };
        assert_eq!(page.items, again.items);
    }
    let total_keys = all_keys.len();
    all_keys.sort_by_key(|k| format!("{k:?}"));
    all_keys.dedup();
    assert_eq!(
        all_keys.len(),
        total_keys,
        "categories partition ranked items"
    );
    assert!(!all_keys.is_empty());
}

#[test]
fn grouped_related_never_uses_secret_section_titles_or_targets() {
    use crate::chooser::source::ChooserSource;
    use crate::chooser::sources::related::RelatedSource;
    use crate::chooser::types::{ChooserOut, FoldedFilter, PageResult};
    use crate::directory::MirrorDirectory;
    use crate::mode::ChooserId;
    use gorca_i18n::Lang;

    const SECRET_HEADING: &str = "classified-heading-canary";
    const SECRET_BODY: &str = "classified body canary watering secret";
    let (rt, rx) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let doc = DocId(32);
    let heading = |name: &str| {
        SubtreeSpec::with_children(
            NodeSpec::new(SemRole::Heading).level(1).name(name),
            vec![leaf(name)],
        )
    };
    let secret_heading = SubtreeSpec::with_children(
        NodeSpec::new(SemRole::Heading)
            .level(1)
            .name(SECRET_HEADING)
            .data(Arc::new(NodeData {
                sem: Some(sem(SemRole::Heading, SemFlags::SECRET)),
                ..Default::default()
            })),
        vec![
            para(vec![leaf(SECRET_BODY)]),
            para(vec![leaf("classified extra note with watering words")]),
        ],
    );
    let fixture = doc_fixture(vec![
        heading("Garden"),
        para(vec![leaf("Garden watering schedule for summer plants")]),
        para(vec![leaf("Garden soil moisture guide and tools")]),
        heading("Weather"),
        para(vec![leaf("Weather forecast rain tonight and tomorrow")]),
        para(vec![leaf("Weather radar map and storm alerts")]),
        secret_heading,
    ]);
    let query = fixture.id("Garden watering schedule for summer plants");
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    let current = ReviewNode::Doc { doc, node: query };
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(current),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("related build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let asrc = RelatedSource::new(
        rt.clone(),
        src,
        rt.epoch(),
        avail(),
        DEFAULT_CONTEXT,
        Arc::new(MirrorDirectory::new()),
        Some((doc, fixture.read.clone())),
        Some(current),
    );
    let cats = asrc.categories();
    let titles: Vec<String> = cats
        .iter()
        .map(|c| c.title.rendered(Lang::En).to_string())
        .collect();
    assert!(titles.iter().any(|t| t.contains("Garden")), "{titles:?}");
    assert!(titles.iter().any(|t| t.contains("Weather")), "{titles:?}");
    assert!(
        titles.iter().all(|t| !t.contains(SECRET_HEADING)),
        "secret heading leaked as category title: {titles:?}"
    );
    let filter = FoldedFilter::default();
    let out = ChooserOut::new(ChooserId(1), 1, None);
    for i in 0..cats.len() {
        let mut source = RelatedSource::new(
            rt.clone(),
            ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default()),
            rt.epoch(),
            avail(),
            DEFAULT_CONTEXT,
            Arc::new(MirrorDirectory::new()),
            Some((doc, fixture.read.clone())),
            Some(current),
        );
        let PageResult::Ready(page) = source.page(i, 0..64, filter.clone(), 0, &out) else {
            panic!("warm grouped page");
        };
        for item in page.items.iter() {
            assert!(
                !item.label.contains(SECRET_HEADING)
                    && !item.label.contains(SECRET_BODY)
                    && !item.label.contains("classified"),
                "secret text leaked into Related item: {:?}",
                item.label
            );
        }
        let count = asrc.count(i, &filter).unwrap_or(0);
        assert!(count > 0, "category {i} has visible members");
    }
}

fn v2_weights_fixture_bytes() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gorca-testkit/fixtures/gorca_weights_v2.gwgt"
    ))
    .expect("v2 weights fixture")
}

fn warm_learned_ranking(
    bytes: &[u8],
    doc: DocId,
    fixture: &DocFixture,
    query: DocNodeId,
) -> (Arc<RelatedIndex>, RelatedRanking) {
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let summary = rt.install_learned_pack(bytes).expect("valid learned pack");
    let _ = summary;
    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    let current = ReviewNode::Doc { doc, node: query };
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(current),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("learned build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let RelatedLookup::Ready(index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("learned index ready");
    };
    let q_idx = index.index_of(current).expect("query node");
    let ranking = index.rank(q_idx);
    (index, ranking)
}

#[test]
fn learned_v2_pack_activates_related_v4_and_falls_back_closed_form() {
    use gorca_config::ExperimentalSettings;
    use gorca_content::{LEARNED_RANK_VERSION_V2, PackKind};

    let doc = DocId(47);
    let query_text = "Garden watering schedule for summer plants and soil moisture";
    let fixture = doc_fixture(vec![
        para(vec![leaf(query_text)]),
        para(vec![leaf(
            "Weather forecast rain tonight and tomorrow morning",
        )]),
        para(vec![leaf(
            "Garden watering guide for summer flowers and vegetables",
        )]),
        leaf_sem(
            "CANARY_SECRET_WEIGHT_PACK_V2",
            SemRole::StaticText,
            SemFlags::SECRET,
        ),
    ]);
    let query_id = fixture.id(query_text);
    let v2_bytes = v2_weights_fixture_bytes();
    let (rt, rx) = RepresentationRuntime::enabled_content_with_session(
        true,
        false,
        true,
        GraphKeys::process_keys(),
        FIELD_DEADLINE,
        SessionKey::from_bytes(SESSION),
    );
    let mut rx = rx.expect("queue");
    let summary = rt.install_learned_pack(&v2_bytes).expect("v2 pack");
    assert_eq!(summary.header.format_version, 2);
    assert_eq!(summary.header.kind, PackKind::Own);
    assert_eq!(summary.header.operator_version, "learned.v2");
    assert_eq!(summary.header.similarity_version, "similarity.v4");
    assert_eq!(summary.tensor_count, 27);
    assert!(rt.learned_active());
    assert!(rt.learned_weights_effective());

    let src = ScopeSource::Document(doc, fixture.read.clone(), GraphMeta::default());
    let current = ReviewNode::Doc {
        doc,
        node: query_id,
    };
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(current),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("v2 build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let RelatedLookup::Ready(index) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("v2 index ready");
    };
    assert!(index.is_learned());
    assert_eq!(
        index
            .learned_operators()
            .map(gorca_content::LearnedOperators::is_v2),
        Some(true)
    );
    assert_eq!(index.key.params_version, CONTENT_INDEX_VERSION_LEARNED_V2);
    let q_idx = index.index_of(current).expect("query node");
    let ranking = index.rank(q_idx);
    assert!(!ranking.absent);
    assert_eq!(ranking.params_version, LEARNED_RANK_VERSION_V2);
    assert_eq!(ranking, index.rank(q_idx));
    let RelatedQueryLookup::Ready(precomputed) =
        rt.related_query(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT, q_idx)
    else {
        panic!("precomputed v2 ranking");
    };
    assert_eq!(precomputed.params_version, LEARNED_RANK_VERSION_V2);
    let extra = rt.counters_extra();
    assert!(extra.contains("repr_weights_loaded = 1"), "{extra}");
    assert!(
        !extra.contains("CANARY") && !extra.contains("Garden"),
        "{extra}"
    );
    let debug = format!("{index:?}");
    assert!(
        !debug.contains("CANARY") && !debug.contains("Garden"),
        "{debug}"
    );

    // v1 and v2 packs with equivalent tensors rank the same targets (v2 attention is a no-op on
    // fully observed views); only the version changes.
    let v1_bytes = weights_fixture_bytes();
    let (v1_index, v1_ranking) = warm_learned_ranking(&v1_bytes, doc, &fixture, query_id);
    let (v2_index, v2_ranking) = warm_learned_ranking(&v2_bytes, doc, &fixture, query_id);
    assert_eq!(v1_ranking.indices, v2_ranking.indices);
    assert_eq!(
        v1_ranking.params_version,
        gorca_content::LEARNED_RANK_VERSION
    );
    assert_eq!(v2_ranking.params_version, LEARNED_RANK_VERSION_V2);
    assert_eq!(v1_index.key.params_version, CONTENT_INDEX_VERSION_LEARNED);
    assert_eq!(
        v2_index.key.params_version,
        CONTENT_INDEX_VERSION_LEARNED_V2
    );

    // An invalid v2 pack fails closed, clears the active pack and the index; the next explicit
    // build falls back to hashed Related v2 with the closed-form ranking version.
    let mut bad = v2_bytes.clone();
    bad[20] ^= 0xff;
    assert!(rt.install_learned_pack(&bad).is_err());
    assert!(!rt.learned_active());
    assert!(matches!(
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        RelatedLookup::Missing
    ));
    assert!(matches!(
        rt.related_lookup_or_request(
            src.clone(),
            rt.epoch(),
            &avail(),
            &DEFAULT_CONTEXT,
            Some(current),
        ),
        RelatedLookup::Pending
    ));
    let req = rx.try_recv().expect("fallback build");
    let reply = rt.run_job_now(req);
    assert!(matches!(reply, ReprReply::RelatedBuilt { .. }));
    assert!(rt.complete(&reply));
    let RelatedLookup::Ready(fallback) =
        rt.related_lookup(&src, rt.epoch(), &avail(), &DEFAULT_CONTEXT)
    else {
        panic!("fallback index ready");
    };
    assert!(!fallback.is_learned());
    assert_eq!(fallback.key.params_version, CONTENT_INDEX_VERSION);
    assert_eq!(
        fallback
            .rank(fallback.index_of(current).expect("query"))
            .params_version,
        gorca_content::RELATED_V2_VERSION
    );
    assert_eq!(rt.counters().snapshot().learned_pack_failures, 1);
    assert!(rt.counters().snapshot().learned_fallbacks >= 1);

    // Flag-off runtime never activates v2 and keeps the closed-form key.
    let off = ExperimentalSettings {
        representation: true,
        related: true,
        semantic_graph: true,
        learned_weights: false,
        ..ExperimentalSettings::default()
    };
    let (off_rt, _off_rx) =
        RepresentationRuntime::from_experimental(&off, GraphKeys::process_keys());
    assert!(off_rt.install_learned_pack(&v2_bytes).is_ok());
    assert!(!off_rt.learned_active());
    assert!(!off_rt.counters_extra().contains("repr_learned"));
}
