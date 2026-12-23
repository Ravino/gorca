// SPDX-License-Identifier: GPL-3.0-or-later
//! Block 0.6.0 representation-preview evidence gates (ADR-0036 section 9, R-4..R-10).
//!
//! The timed/memory tests are ignored under a plain `cargo test` (documented marker; the
//! public wrapper `tests/harness/representation/run_gates.sh` runs them with
//! `--include-ignored --nocapture --test-threads=1` and stores the JSON markers under
//! `docs/reports/`). Every test prints one `GATE_Rn {...}` JSON line; the Python runner checks
//! the thresholds and records host/load/governor with the measurements.
//!
//! These tests use only public crate APIs: synthetic `GraphSnapshot`/`WebDoc` fixtures, the
//! public worker entry points and the public feature/vector crates. Nothing here touches a
//! desktop, a bus or any live session.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::disallowed_methods,
    clippy::print_stdout
)]

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_core::representation::{
    DEFAULT_CONTEXT, FIELD_CACHE_BUDGET, RELATED_CACHE_BUDGET, REPR_REQUEST_QUEUE, RelatedLookup,
    ReprReply, RepresentationRuntime, ScopeNodeRef, ScopeSource, run_worker, run_worker_job,
};
use gorca_core::{BackgroundMsg, ReviewNode};
use gorca_doc::web::{DocOp, DocRead, DocWriter, NodeSpec, SubtreeSpec, WebDoc, channel_from};
use gorca_features::{
    Candidate, CandidateOutcome, DEFAULT_STORE_BUDGET, DefaultPrivacyPolicy, Eligibility,
    EncoderId, FeatureStore, HASH_NGRAM_TEXT, HmacSha256, Modality, PrivacyPolicy, SessionKey,
    encode_candidate, encode_hash_ngram,
};
use gorca_graph::{
    AppStableId, EdgeKind, GraphKeys, GraphLimits, GraphMeta, GraphScope, GraphSnapshot,
    NodeFeatures, NodeInfo, NodeProvider, Privacy, build_snapshot, pack_flags,
};
use gorca_model::sem::SemRole;
use gorca_model::{DocId, DocNodeId, Epoch};
use gorca_represent::field::{FieldSnapshot, NodeField, NodeIdentity, build_field};
use gorca_represent::tables::FieldParams;
use gorca_represent::units::{Availability, Milli};
use gorca_rt::CancellationToken;
use gorca_testkit::conformance::percentile;
use gorca_vector::{ExactF32, ItemId, VectorIndex};
use serde_json::json;

fn avail() -> Availability {
    [Milli::ONE, Milli::ZERO, Milli::ZERO]
}

fn keys() -> GraphKeys {
    GraphKeys::from_parts([1; 16], [2; 16])
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn p99_ms(samples: &mut [Duration]) -> f64 {
    ms(percentile(samples, 0.99))
}

fn p95_ms(samples: &mut [Duration]) -> f64 {
    ms(percentile(samples, 0.95))
}

fn session() -> SessionKey {
    SessionKey::from_bytes([0x5a; 32])
}

// --------------------------------------------------------------------------- synthetic tree

const BRANCH: usize = 8;

struct Tree {
    n: usize,
    names: Vec<String>,
    descs: Vec<String>,
    texts: Vec<String>,
    roles: Vec<u16>,
}

impl Tree {
    fn new(n: usize) -> Self {
        let mut names = Vec::with_capacity(n);
        let mut descs = Vec::with_capacity(n);
        let mut texts = Vec::with_capacity(n);
        let mut roles = Vec::with_capacity(n);
        for i in 0..n {
            names.push(format!("node-{i}-{}", i % 97));
            descs.push(if i % 5 == 0 {
                format!("description for node {i}")
            } else {
                String::new()
            });
            texts.push(format!("text body of node {i} with words"));
            roles.push(match i % 7 {
                0 => 4,
                1 => 8,
                2 => 28,
                3 => 31,
                4 => 49,
                5 => 70,
                _ => 1,
            });
        }
        Self {
            n,
            names,
            descs,
            texts,
            roles,
        }
    }
}

impl NodeProvider for Tree {
    type Id = usize;

    fn root(&self) -> Option<usize> {
        (self.n > 0).then_some(0)
    }

    fn children(&self, id: usize, f: &mut dyn FnMut(usize)) {
        let first = id.saturating_mul(BRANCH).saturating_add(1);
        let end = first.saturating_add(BRANCH).min(self.n);
        for c in first..end {
            f(c);
        }
    }

    fn child_count(&self, id: usize) -> u16 {
        let first = id.saturating_mul(BRANCH).saturating_add(1);
        let end = first.saturating_add(BRANCH).min(self.n);
        u16::try_from(end.saturating_sub(first)).unwrap_or(u16::MAX)
    }

    fn parent(&self, id: usize) -> Option<usize> {
        (id != 0).then(|| (id - 1) / BRANCH)
    }

    fn sibling_index(&self, id: usize) -> u16 {
        if id == 0 {
            return 0;
        }
        u16::try_from((id - 1) % BRANCH).unwrap_or(0)
    }

    fn with_info(&self, id: usize, f: &mut dyn FnMut(&NodeInfo<'_>)) -> bool {
        if id >= self.n {
            return false;
        }
        let desc = &self.descs[id];
        let info = NodeInfo {
            role: self.roles[id],
            sem_flags: 0b10101,
            struct_flags: 0b11,
            struct_known: true,
            name: Some(&self.names[id]),
            description: (!desc.is_empty()).then_some(desc.as_str()),
            text: Some(&self.texts[id]),
            bounds: None,
            sem_rev: u32::try_from(id % 1000).unwrap_or(0) + 1,
            secret: false,
        };
        f(&info);
        true
    }

    fn role(&self, id: usize) -> Option<u16> {
        self.roles.get(id).copied()
    }

    fn relations(&self, _id: usize, _f: &mut dyn FnMut(EdgeKind, usize)) {}

    fn app(&self) -> AppStableId {
        AppStableId::from_name("bench.app")
    }

    fn toolkit(&self) -> u8 {
        1
    }

    fn privacy(&self) -> Privacy {
        Privacy::default()
    }

    fn revision(&self) -> u64 {
        7
    }
}

fn build_graph(tree: &Tree, n: usize) -> GraphSnapshot {
    build_snapshot(
        tree,
        GraphScope::Document(DocId(7)),
        GraphLimits {
            max_nodes: n,
            include_geometry: false,
        },
        keys(),
        Epoch(1),
    )
}

fn params_for(n: usize) -> FieldParams {
    let mut p = FieldParams::v1();
    p.max_nodes = n;
    p
}

// R-4 measurement protocol (release): discard 5 warmup builds, then time 600 builds so the
// nearest-rank p99 is the 6th-highest sample rather than the second-highest. A single scheduler
// preemption on a 120-sample run could otherwise move p99 by ~2x while the median stayed flat.
// Cold builds discard 3 warmup iterations and time 60 (p95 is the 4th-highest sample).
// Debug runs use tiny counts only to exercise the schema and must not be used for gates.
fn overlay_samples(snap: &GraphSnapshot, n: usize) -> (Vec<Duration>, usize) {
    let params = params_for(n);
    let a = avail();
    let c = DEFAULT_CONTEXT;
    let warmup = if cfg!(debug_assertions) { 1 } else { 5 };
    for _ in 0..warmup {
        black_box(build_field(snap, a, c, &params));
    }
    let iters = if cfg!(debug_assertions) { 8 } else { 600 };
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let field = build_field(snap, a, c, &params);
        black_box(&field);
        times.push(t.elapsed());
    }
    (times, warmup)
}

fn cold_samples(tree: &Tree, n: usize) -> (Vec<Duration>, usize) {
    let params = params_for(n);
    let a = avail();
    let c = DEFAULT_CONTEXT;
    let warmup = if cfg!(debug_assertions) { 1 } else { 3 };
    for _ in 0..warmup {
        let snap = build_graph(tree, n);
        black_box(build_field(&snap, a, c, &params));
    }
    let iters = if cfg!(debug_assertions) { 5 } else { 60 };
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let snap = build_graph(tree, n);
        let field = build_field(&snap, a, c, &params);
        black_box(&field);
        times.push(t.elapsed());
    }
    (times, warmup)
}

fn field_heap_bytes(snapshot: &FieldSnapshot) -> usize {
    snapshot.nodes.len() * std::mem::size_of::<NodeField>()
        + snapshot.identities.len() * std::mem::size_of::<NodeIdentity>()
        + snapshot.edge_offsets.len() * std::mem::size_of::<u32>()
        + snapshot.edge_targets.len() * std::mem::size_of::<u32>()
        + snapshot.edge_kinds.len() * std::mem::size_of::<EdgeKind>()
        + snapshot.edge_weight.len() * std::mem::size_of::<u16>()
        + snapshot.edge_psi.len() * std::mem::size_of::<u16>()
        + snapshot.rev_offsets.len() * std::mem::size_of::<u32>()
        + snapshot.rev_sources.len() * std::mem::size_of::<u32>()
        + snapshot.rev_edge.len() * std::mem::size_of::<u32>()
}

fn refs_for(snapshot: &GraphSnapshot) -> Vec<ScopeNodeRef> {
    let scope = snapshot.scope;
    let doc = DocId(7);
    (0..snapshot.nodes.len())
        .map(|i| ScopeNodeRef {
            scope,
            node: ReviewNode::Doc {
                doc,
                node: DocNodeId::from_parts(u32::try_from(i).unwrap_or(u32::MAX), 0),
            },
        })
        .collect()
}

// --------------------------------------------------------------------------- R-4 / R-8 field

#[test]
#[ignore = "0.6 evidence measurement (R-4/R-8); run tests/harness/representation/run_gates.sh"]
fn r4_overlay_and_cold_field_build() {
    let mut out = serde_json::Map::new();
    out.insert(
        "profile".into(),
        json!(if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }),
    );
    for (label, n) in [("10k", 10_000usize), ("100k", 100_000usize)] {
        let tree = Tree::new(n);
        let snap = build_graph(&tree, n);
        let (mut overlay, overlay_warmup) = overlay_samples(&snap, n);
        let overlay_p99 = p99_ms(&mut overlay);
        let overlay_p95 = ms(percentile(&mut overlay, 0.95));
        let overlay_p50 = ms(percentile(&mut overlay, 0.50));
        let overlay_max = overlay.last().map_or(0.0, |d| ms(*d));
        let (mut cold, cold_warmup) = cold_samples(&tree, n);
        let cold_p95 = p95_ms(&mut cold);
        let cold_p99 = p99_ms(&mut cold);
        let cold_p50 = ms(percentile(&mut cold, 0.50));
        let cold_max = cold.last().map_or(0.0, |d| ms(*d));
        let params = params_for(n);
        let snapshot_field = build_field(&snap, avail(), DEFAULT_CONTEXT, &params);
        let nodes = snapshot_field.node_count();
        let edges = snapshot_field.edge_count();
        // ScopeField::estimated_bytes charges 44 B/node, 17 B/edge and 16 B per target.
        let estimated = nodes
            .saturating_mul(44)
            .saturating_add(edges.saturating_mul(17))
            .saturating_add(nodes.saturating_mul(16));
        let heap = field_heap_bytes(&snapshot_field);
        out.insert(
            format!("overlay_{label}_p99_ms"),
            json!((overlay_p99 * 1000.0).round() / 1000.0),
        );
        out.insert(
            format!("overlay_{label}_median_ms"),
            json!((overlay_p50 * 1000.0).round() / 1000.0),
        );
        out.insert(
            format!("overlay_{label}_p95_ms"),
            json!((overlay_p95 * 1000.0).round() / 1000.0),
        );
        out.insert(
            format!("overlay_{label}_max_ms"),
            json!((overlay_max * 1000.0).round() / 1000.0),
        );
        out.insert(format!("overlay_{label}_samples"), json!(overlay.len()));
        out.insert(format!("overlay_{label}_warmup"), json!(overlay_warmup));
        out.insert(
            format!("cold_{label}_p95_ms"),
            json!((cold_p95 * 1000.0).round() / 1000.0),
        );
        out.insert(
            format!("cold_{label}_p99_ms"),
            json!((cold_p99 * 1000.0).round() / 1000.0),
        );
        out.insert(
            format!("cold_{label}_median_ms"),
            json!((cold_p50 * 1000.0).round() / 1000.0),
        );
        out.insert(
            format!("cold_{label}_max_ms"),
            json!((cold_max * 1000.0).round() / 1000.0),
        );
        out.insert(format!("cold_{label}_samples"), json!(cold.len()));
        out.insert(format!("cold_{label}_warmup"), json!(cold_warmup));
        out.insert(format!("nodes_{label}"), json!(nodes));
        out.insert(format!("edges_{label}"), json!(edges));
        out.insert(format!("estimated_bytes_{label}"), json!(estimated));
        out.insert(format!("heap_array_bytes_{label}"), json!(heap));
        out.insert(
            format!("heap_bytes_per_node_{label}"),
            json!((heap as f64 / nodes.max(1) as f64 * 100.0).round() / 100.0),
        );
        out.insert(
            format!("heap_bytes_per_edge_{label}"),
            json!((heap as f64 / edges.max(1) as f64 * 100.0).round() / 100.0),
        );
        out.insert(
            format!("node_field_struct_bytes_{label}"),
            json!(std::mem::size_of::<NodeField>()),
        );
        out.insert(
            format!("node_identity_struct_bytes_{label}"),
            json!(std::mem::size_of::<NodeIdentity>()),
        );
    }
    out.insert("field_cache_budget_bytes".into(), json!(FIELD_CACHE_BUDGET));
    out.insert(
        "related_cache_budget_bytes".into(),
        json!(RELATED_CACHE_BUDGET),
    );
    println!("GATE_R4 {}", serde_json::Value::Object(out));
}

// --------------------------------------------------------------------------- R-8 store

#[test]
#[ignore = "0.6 evidence measurement (R-8); run tests/harness/representation/run_gates.sh"]
fn r8_feature_store_cap_and_accounting() {
    assert_eq!(DEFAULT_STORE_BUDGET, 96 * 1024 * 1024);
    assert_eq!(RELATED_CACHE_BUDGET, DEFAULT_STORE_BUDGET);
    // Small hard cap: vectors are 256 f32 = 1024 B + 64 B entry overhead; postings are 4 B each.
    let budget = 4096usize;
    let mut store = FeatureStore::new(budget);
    let enc = HASH_NGRAM_TEXT;
    let mut inserted = 0u32;
    let mut rejected = 0u32;
    for i in 0..16u32 {
        let key = gorca_model::fact::ContentKey(u128::from(i) + 1);
        let data: Arc<[f32]> = Arc::from(vec![0.25f32; usize::from(enc.dim)]);
        if store.insert(key, enc, data) {
            inserted += 1;
            assert!(store.add_posting(key, i));
            assert!(store.acquire(key, enc));
        } else {
            rejected += 1;
        }
        assert!(
            store.bytes() <= budget,
            "store bytes {} exceed budget {budget}",
            store.bytes()
        );
    }
    assert!(
        inserted >= 3,
        "expected at least 3 entries in 4 KiB, got {inserted}"
    );
    assert!(rejected > 0, "4 KiB cap must reject/partial some inserts");
    assert!(store.partial(), "cap pressure marks the store partial");
    let dbg = format!("{store:?}");
    assert!(
        !dbg.contains("garden-canary"),
        "Debug must not contain content"
    );
    // Revocation/masking drop_key releases both vector bytes and posting bytes.
    let first = gorca_model::fact::ContentKey(1);
    let before = store.bytes();
    store.drop_key(first);
    assert!(store.bytes() < before, "drop_key releases charged bytes");
    assert!(store.postings(first).is_empty());
    assert!(!store.contains(first, enc));
    // Clear resets every gauge.
    store.clear();
    assert_eq!(store.bytes(), 0);
    assert_eq!(store.len(), 0);
    assert!(!store.partial());
    // EncoderId dimension sanity for the 0.6c views.
    let text_dim = usize::from(enc.dim);
    assert_eq!(text_dim, 256);
    let debug_enc = format!("{enc:?}");
    assert!(debug_enc.contains("HashNgram"), "{debug_enc}");
    let _ = EncoderId {
        kind: enc.kind,
        version: enc.version,
        dim: enc.dim,
    };
    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "default_store_budget_bytes": DEFAULT_STORE_BUDGET,
        "small_budget_bytes": budget,
        "inserted_before_reject": inserted,
        "rejected_or_partial": rejected,
        "bytes_after_inserts": before,
        "partial": true,
        "debug_has_canary": false,
        "drop_key_releases_bytes": true,
        "clear_resets": true,
    });
    println!("GATE_R8_STORE {payload}");
}

// --------------------------------------------------------------------------- R-1/R-3 features

#[test]
fn feature_privacy_policy_excludes_before_keys_and_vectors_and_hides_text() {
    let session = session();
    let hasher = HmacSha256;
    let policy = DefaultPrivacyPolicy;
    let base = Candidate {
        role: SemRole::StaticText as u16,
        flags: 0,
        depth: 1,
        children: 0,
        app_class: 1,
        bounds: None,
        name: None,
        desc: None,
        text: Some(concat!(
            "garden-canary secret PEM -----BEGIN ",
            "PRIVATE KEY-----"
        )),
        code: None,
        secret: false,
        password_role: false,
        inside_password: false,
        sensitive_app: false,
        system_prompt: false,
        redacted: false,
        editable: false,
        editable_ancestor: false,
        terminal: false,
        unknown: false,
    };
    let excluded_cases: Vec<(&str, Candidate<'_>)> = vec![
        (
            "secret",
            Candidate {
                secret: true,
                ..base
            },
        ),
        (
            "password_role",
            Candidate {
                password_role: true,
                ..base
            },
        ),
        (
            "inside_password",
            Candidate {
                inside_password: true,
                ..base
            },
        ),
        (
            "sensitive_app",
            Candidate {
                sensitive_app: true,
                ..base
            },
        ),
        (
            "system_prompt",
            Candidate {
                system_prompt: true,
                ..base
            },
        ),
        (
            "redacted",
            Candidate {
                redacted: true,
                ..base
            },
        ),
        (
            "editable",
            Candidate {
                editable: true,
                ..base
            },
        ),
        (
            "editable_ancestor",
            Candidate {
                editable_ancestor: true,
                ..base
            },
        ),
        (
            "terminal",
            Candidate {
                terminal: true,
                ..base
            },
        ),
        (
            "unknown",
            Candidate {
                unknown: true,
                ..base
            },
        ),
    ];
    for (name, candidate) in excluded_cases {
        let outcome = encode_candidate(&hasher, &session, &policy, &candidate);
        assert!(
            matches!(outcome, CandidateOutcome::Excluded(_)),
            "{name} must be excluded before key/vector creation, got {outcome:?}"
        );
    }
    // The text modality alone rejects a terminal candidate; structure may remain useful.
    let term = Candidate {
        terminal: true,
        ..base
    };
    assert!(matches!(
        policy.eligibility(&term, Modality::Text),
        Eligibility::Excluded(_)
    ));
    // Allowed text still never leaks into Debug, keys or store diagnostics.
    let allowed = Candidate {
        text: Some("garden watering schedule for summer plants"),
        ..base
    };
    let encoded = encode_candidate(&hasher, &session, &policy, &allowed);
    let CandidateOutcome::Encoded(views) = encoded else {
        panic!("clean paragraph must encode");
    };
    let views_dbg = format!("{views:?}");
    assert!(!views_dbg.contains("garden watering"), "{views_dbg}");
    let mut store = FeatureStore::new(1 << 20);
    assert!(store.insert(
        views.text.key,
        views.text.encoder,
        Arc::clone(&views.text.vector)
    ));
    assert!(store.insert(
        views.structure.key,
        views.structure.encoder,
        Arc::clone(&views.structure.vector)
    ));
    let store_dbg = format!("{store:?}");
    assert!(!store_dbg.contains("garden watering"));
    assert!(!format!("{session:?}").contains("5a"));
    // Hashing is deterministic for the same session and differs across sessions.
    let a =
        encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, "garden watering").expect("encode");
    let b =
        encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, "garden watering").expect("encode");
    assert_eq!(a.as_ref(), b.as_ref());
    let other = SessionKey::from_bytes([0x11; 32]);
    let c = encode_hash_ngram(&hasher, &other, HASH_NGRAM_TEXT, "garden watering").expect("encode");
    assert_ne!(a.as_ref(), c.as_ref());
}

// --------------------------------------------------------------------------- R-9 related

struct DocFixture {
    _writer: DocWriter,
    read: DocRead,
    doc: DocId,
    meta: GraphMeta,
}

fn related_doc(n: usize) -> DocFixture {
    let mut leaves = Vec::with_capacity(n);
    for i in 0..n {
        let topic = match i % 6 {
            0 => "garden watering schedule for summer plants and soil moisture",
            1 => "garden watering guide for summer flowers and vegetables",
            2 => "watering plants early in the morning with a garden hose",
            3 => "quantum mechanics lecture notes and problem sets",
            4 => "printer paper jam ink cartridge replacement guide",
            _ => "weather forecast rain wind temperature next week",
        };
        let lang = if i % 3 == 0 {
            "сад полив растений"
        } else {
            "garden"
        };
        let text = format!("{topic} {lang} block number {i}");
        leaves.push(SubtreeSpec::leaf(
            NodeSpec::new(SemRole::StaticText).text(&text),
        ));
    }
    let root = SubtreeSpec::with_children(NodeSpec::new(SemRole::DocumentWeb), leaves);
    let mut doc = WebDoc::new(7);
    doc.apply(&DocOp::InsertSubtree {
        parent: None,
        before: None,
        subtree: Arc::new(root),
    })
    .expect("insert doc");
    let (writer, read) = channel_from(doc);
    DocFixture {
        _writer: writer,
        read,
        doc: DocId(42),
        meta: GraphMeta::new(AppStableId::from_name("bench.app"), 1, false),
    }
}

fn related_source(fx: &DocFixture) -> ScopeSource {
    ScopeSource::Document(fx.doc, fx.read.clone(), fx.meta)
}

async fn related_build_once(
    fx: &DocFixture,
) -> (Arc<gorca_core::representation::RelatedIndex>, f64) {
    let (rt, rx) = RepresentationRuntime::enabled_with_session(
        true,
        false,
        keys(),
        Duration::from_millis(800),
        session(),
    );
    let mut rx = rx.expect("worker queue");
    let source = related_source(fx);
    let start = Instant::now();
    let lookup = rt.related_lookup_or_request(source, rt.epoch(), &avail(), &DEFAULT_CONTEXT, None);
    assert!(matches!(lookup, RelatedLookup::Pending), "{lookup:?}");
    let req = rx.try_recv().expect("related build queued");
    let reply = tokio::time::timeout(Duration::from_millis(800), run_worker_job(req, &rt))
        .await
        .expect("related build must resolve by its deadline");
    let elapsed = ms(start.elapsed());
    match reply {
        ReprReply::RelatedBuilt { index, .. } => (index, elapsed),
        ReprReply::RelatedBuildFailed { err, .. } => panic!("related build failed: {err:?}"),
        other => panic!("unexpected reply {other:?}"),
    }
}

fn scan_p99_ms(n: usize, dim: u16, iters: usize) -> f64 {
    let mut idx = ExactF32::new(dim);
    let d = usize::from(dim);
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for i in 0..n {
        let mut v = Vec::with_capacity(d);
        let mut norm = 0.0f64;
        for _ in 0..d {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let x = ((state >> 40) as f32 / 16_777_216.0) - 0.5;
            v.push(x);
            norm += f64::from(x) * f64::from(x);
        }
        let inv = if norm > 0.0 {
            (1.0 / norm.sqrt()) as f32
        } else {
            0.0
        };
        for x in &mut v {
            *x *= inv;
        }
        idx.upsert_shared(ItemId(u32::try_from(i).unwrap_or(u32::MAX)), Arc::from(v));
    }
    let q: Vec<f32> = (0..d)
        .map(|j| f32::midpoint((j as f32 * 0.013).sin(), 1.0))
        .collect();
    let filter = |_id: ItemId| true;
    let _ = idx.knn(&q, 10, &filter);
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let hits = idx.knn(&q, 10, &filter);
        black_box(hits.len());
        times.push(t.elapsed());
    }
    p99_ms(&mut times)
}

fn encode_p99_us(iters: usize) -> f64 {
    let hasher = HmacSha256;
    let session = session();
    let text = "garden watering guide for summer plants";
    let _ = encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, text).expect("encode");
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let v = encode_hash_ngram(&hasher, &session, HASH_NGRAM_TEXT, text).expect("encode");
        black_box(&v);
        times.push(t.elapsed());
    }
    p99_ms(&mut times) * 1000.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "0.6 evidence measurement (R-9); run tests/harness/representation/run_gates.sh"]
async fn r9_related_scan_query_cold_and_encode() {
    let iters: usize = if cfg!(debug_assertions) { 3 } else { 12 };
    let fx = related_doc(2_000);
    let (idx1, cold1) = related_build_once(&fx).await;
    let (idx2, cold2) = related_build_once(&fx).await;
    assert!(!idx1.is_partial(), "2k fixture should fit");
    let deterministic = idx1.targets == idx2.targets
        && idx1.nodes == idx2.nodes
        && idx1.text_keys == idx2.text_keys
        && idx1.struct_keys == idx2.struct_keys;
    let current = (0..u32::try_from(idx1.nodes.len()).unwrap_or(0))
        .find(|&i| idx1.has_text(i))
        .expect("eligible block");
    let ranking1 = idx1.rank(current);
    let ranking2 = idx2.rank(current);
    assert_eq!(ranking1, ranking2, "ranking must be deterministic");
    assert!(!ranking1.absent);
    let mut cold_times = vec![
        Duration::from_secs_f64(cold1 / 1000.0),
        Duration::from_secs_f64(cold2 / 1000.0),
    ];
    let extra = iters.saturating_sub(2);
    for _ in 0..extra {
        let (_, cold) = related_build_once(&fx).await;
        cold_times.push(Duration::from_secs_f64(cold / 1000.0));
    }
    let mut warm_times = Vec::with_capacity(100);
    for _ in 0..100 {
        let t = Instant::now();
        let r = idx1.rank(current);
        black_box(r.indices.len());
        warm_times.push(t.elapsed());
    }
    let warm_p99 = p99_ms(&mut warm_times);
    let scan_iters = if cfg!(debug_assertions) { 2 } else { 10 };
    let scan_10k = scan_p99_ms(10_000, 256, scan_iters);
    let scan_100k = scan_p99_ms(100_000, 256, scan_iters);
    let encode = encode_p99_us(if cfg!(debug_assertions) { 100 } else { 2000 });
    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "cold_2k_p95_ms": (p95_ms(&mut cold_times) * 1000.0).round() / 1000.0,
        "cold_2k_runs": cold_times.len(),
        "warm_query_p99_ms": (warm_p99 * 1000.0).round() / 1000.0,
        "warm_query_runs": warm_times.len(),
        "scan_10k_p99_ms": (scan_10k * 1000.0).round() / 1000.0,
        "scan_100k_p99_ms": (scan_100k * 1000.0).round() / 1000.0,
        "scan_dim": 256,
        "encode_text_p99_us": (encode * 1000.0).round() / 1000.0,
        "related_index_entries": idx1.vector_entries(),
        "related_index_bytes": idx1.bytes(),
        "related_index_partial": idx1.is_partial(),
        "deterministic": deterministic,
        "ranking_indices": ranking1.indices.len(),
    });
    println!("GATE_R9 {payload}");
}

// --------------------------------------------------------------------------- R-7 deadline/queue

fn tiny_fixture(doc: u32, revision: u64) -> (ScopeSource, GraphSnapshot) {
    let nodes = vec![
        NodeFeatures {
            role: SemRole::Paragraph as u16,
            flags: pack_flags(0, true, 0),
            depth: 1,
            toolkit: 1,
            child_count: 0,
            name_len: 5,
            text_len: 20,
            ..NodeFeatures::default()
        },
        NodeFeatures {
            role: SemRole::Math as u16,
            flags: pack_flags(0, true, 0),
            depth: 1,
            toolkit: 1,
            child_count: 0,
            ..NodeFeatures::default()
        },
    ];
    let n = nodes.len();
    let mut offsets = vec![0u32; n + 1];
    let targets = vec![];
    offsets[n] = 0;
    let snap = GraphSnapshot {
        scope: GraphScope::Document(DocId(doc)),
        built_at: Instant::now(),
        epoch: Epoch(1),
        revision,
        nodes: nodes.into(),
        edge_offsets: offsets.into(),
        edge_targets: targets.into(),
        edge_kinds: vec![].into(),
        truncated: false,
    };
    let refs: Vec<ScopeNodeRef> = (0..n)
        .map(|i| ScopeNodeRef {
            scope: snap.scope,
            node: ReviewNode::Doc {
                doc: DocId(doc),
                node: DocNodeId::from_parts(u32::try_from(i).unwrap_or(0), 0),
            },
        })
        .collect();
    (ScopeSource::Fixture(snap.clone(), refs), snap)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "0.6 evidence measurement (R-7); run tests/harness/representation/run_gates.sh"]
async fn r7_absolute_deadline_expiry_retry_and_bounded_queue() {
    let deadline = Duration::from_millis(40);
    let (rt, rx) = RepresentationRuntime::enabled(false, false, keys(), deadline);
    let mut rx = rx.expect("queue");
    let (source, _) = tiny_fixture(1, 1);
    assert!(matches!(
        rt.lookup_or_request(source.clone(), rt.epoch(), &avail(), &DEFAULT_CONTEXT),
        gorca_core::representation::CacheLookup::Pending
    ));
    let req = rx.try_recv().expect("request queued");
    tokio::time::sleep(Duration::from_millis(90)).await;
    let start = Instant::now();
    let reply = tokio::time::timeout(Duration::from_millis(200), run_worker_job(req, &rt))
        .await
        .expect("expired request must resolve immediately");
    let elapsed_ms = ms(start.elapsed());
    let reply_kind = match reply {
        ReprReply::Failed { err, .. } => format!("{err:?}"),
        ReprReply::Built { .. } => "Built".to_owned(),
        other => format!("{other:?}"),
    };
    let lookup_after = rt.lookup(&source, rt.epoch(), &avail(), &DEFAULT_CONTEXT);
    let lookup_kind = match &lookup_after {
        gorca_core::representation::CacheLookup::Ready(_) => "Ready".to_owned(),
        gorca_core::representation::CacheLookup::Pending => "Pending".to_owned(),
        gorca_core::representation::CacheLookup::Failed(e) => format!("Failed({e:?})"),
        gorca_core::representation::CacheLookup::Missing => "Missing".to_owned(),
        gorca_core::representation::CacheLookup::Disabled => "Disabled".to_owned(),
    };
    // A later explicit command must be able to retry (never wedge in Building).
    let retry = rt.lookup_or_request(source.clone(), rt.epoch(), &avail(), &DEFAULT_CONTEXT);
    let retry_kind = match &retry {
        gorca_core::representation::CacheLookup::Pending => "Pending".to_owned(),
        gorca_core::representation::CacheLookup::Failed(e) => format!("Failed({e:?})"),
        gorca_core::representation::CacheLookup::Ready(_) => "Ready".to_owned(),
        other => format!("{other:?}"),
    };
    let retry_queued = rx.try_recv().is_ok();

    // Bounded channel under a storm: REPR_REQUEST_QUEUE accepted, the next is rejected
    // immediately with a typed failure (never blocks the Reader).
    let (rt2, rx2) = RepresentationRuntime::enabled(false, false, keys(), deadline);
    let mut rx2 = rx2.expect("queue");
    let mut accepted = 0usize;
    let mut failed = 0usize;
    let mut first_fail = None;
    for i in 0..(REPR_REQUEST_QUEUE + 4) {
        let (s, _) = tiny_fixture(100 + u32::try_from(i).unwrap_or(0), 1);
        let t = Instant::now();
        match rt2.lookup_or_request(s, rt2.epoch(), &avail(), &DEFAULT_CONTEXT) {
            gorca_core::representation::CacheLookup::Pending => accepted += 1,
            gorca_core::representation::CacheLookup::Failed(e) => {
                failed += 1;
                if first_fail.is_none() {
                    first_fail = Some(format!("{e:?}"));
                }
                assert!(
                    t.elapsed() < Duration::from_millis(50),
                    "queue rejection must not block"
                );
            }
            other => panic!("unexpected lookup under storm: {other:?}"),
        }
    }
    while rx2.try_recv().is_ok() {}

    // A worker that exited/dropped its receiver: the next request fails closed (Failed), and
    // the cache does not stay Pending forever.
    let (rt3, rx3) = RepresentationRuntime::enabled(false, false, keys(), deadline);
    let rx3 = rx3.expect("queue");
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::channel::<BackgroundMsg>(8);
    let token = CancellationToken::new();
    let worker_token = token.clone();
    let worker_rt = rt3.clone();
    let worker = tokio::spawn(async move {
        run_worker(rx3, reply_tx, worker_token, worker_rt).await;
    });
    tokio::task::yield_now().await;
    token.cancel();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker stops on cancel")
        .expect("worker task");
    let (s3, _) = tiny_fixture(500, 1);
    let dead = rt3.lookup_or_request(s3, rt3.epoch(), &avail(), &DEFAULT_CONTEXT);
    let dead_kind = match &dead {
        gorca_core::representation::CacheLookup::Failed(e) => format!("Failed({e:?})"),
        gorca_core::representation::CacheLookup::Pending => "Pending".to_owned(),
        other => format!("{other:?}"),
    };
    while reply_rx.try_recv().is_ok() {}

    // Deadline on a heavy build: zero/1 ms deadline returns Timeout within deadline + 5 ms.
    let heavy_deadline = Duration::from_millis(1);
    let (rth, rxh) = RepresentationRuntime::enabled(false, false, keys(), heavy_deadline);
    let mut rxh = rxh.expect("queue");
    let tree = Tree::new(100_000);
    let snap = build_graph(&tree, 100_000);
    let heavy = ScopeSource::Fixture(snap.clone(), refs_for(&snap));
    let start = Instant::now();
    assert!(matches!(
        rth.lookup_or_request(heavy, rth.epoch(), &avail(), &DEFAULT_CONTEXT),
        gorca_core::representation::CacheLookup::Pending
    ));
    let hreq = rxh.try_recv().expect("heavy request");
    let hreply = tokio::time::timeout(Duration::from_millis(250), run_worker_job(hreq, &rth))
        .await
        .expect("heavy build must return by its deadline");
    let heavy_elapsed_ms = ms(start.elapsed());
    let heavy_kind = match hreply {
        ReprReply::Failed { err, .. } => format!("{err:?}"),
        ReprReply::Built { .. } => "Built".to_owned(),
        other => format!("{other:?}"),
    };

    let payload = json!({
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "deadline_ms": 40,
        "expired_reply_elapsed_ms": elapsed_ms.round(),
        "expired_reply": reply_kind,
        "lookup_after_expiry": lookup_kind,
        "retry_after_expiry": retry_kind,
        "retry_queued": retry_queued,
        "queue_capacity": REPR_REQUEST_QUEUE,
        "queue_accepted": accepted,
        "queue_rejected": failed,
        "queue_first_failure": first_fail,
        "dead_worker_lookup": dead_kind,
        "heavy_deadline_ms": 1,
        "heavy_reply_elapsed_ms": heavy_elapsed_ms.round(),
        "heavy_reply": heavy_kind,
    });
    println!("GATE_R7 {payload}");
}
