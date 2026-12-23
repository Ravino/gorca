// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca debug content-export` (ADR-0037 §4.4): fixture-only, deterministic, text-free
//! `gorca.content.v1` JSONL export. Reads the same fixture format as `graph-export`/
//! `field-export`, builds the multi-view vectors and calibrated similarity graph in a
//! short-lived process, and writes no text, names, keys or vectors.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use gorca_content::{
    CONTENT_SCHEMA, ContentEdge, ContentExportHeader, ContentExportNode, ContentExportParams,
    DEFAULT_BETA_MILLI, DEFAULT_PRIORS_MILLI, ENRICH_VERSION, FUSION_VERSION, FuseParams,
    SIMILARITY_V2, SimilarityTable, ViewSet, average_precision, build_calibrated_graph,
    cross_modal_f1, diversity_at_k, fused_cos_q16, label_leak_diagnostic, mrr_at_k, ndcg_at_k,
    one_nn_accuracy, precision_at_k, recall_at_k, to_jsonl,
};
use gorca_features::{
    Candidate, DefaultPrivacyPolicy, HmacSha256, SessionKey, ViewsOutcome, encode_views,
};
use gorca_graph::{GraphKeys, GraphScope};
use gorca_represent::tables::FieldParams;
use gorca_represent::units::{Availability, Context as ReprContext, Milli};

/// Fixture-only export session key: deterministic across runs, never persisted or exported.
const EXPORT_SESSION_KEY: [u8; 32] = [0x37; 32];

/// The parsed `gorca debug content-export` command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentExportCmd {
    /// `surface:<connector>:<serial>:<local>` | `doc:<id>` | `desktop` (must match the fixture).
    pub scope: Option<String>,
    /// Only `jsonl` is defined.
    pub format: String,
    /// Output file; `None` = stdout.
    pub out: Option<PathBuf>,
    /// Read-only fixture tree for offline export.
    pub fixture: Option<PathBuf>,
    /// Caller node bound (default 50 000).
    pub max_nodes: usize,
    /// Accepted for CLI parity with `graph-export`; the content export stores no hashes.
    pub state_dir: Option<PathBuf>,
    /// Add the text-free metrics object for labelled fixtures.
    pub include_eval: bool,
}

impl Default for ContentExportCmd {
    fn default() -> Self {
        Self {
            scope: None,
            format: "jsonl".to_owned(),
            out: None,
            fixture: None,
            max_nodes: gorca_represent::DEFAULT_MAX_NODES,
            state_dir: None,
            include_eval: false,
        }
    }
}

/// Parse the arguments after `debug content-export`.
pub fn parse_debug_args<I: IntoIterator<Item = String>>(
    args: I,
) -> std::result::Result<ContentExportCmd, crate::cli::CliError> {
    use crate::cli::CliError;
    let mut cmd = ContentExportCmd::default();
    let mut it = args.into_iter().peekable();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &'static str| -> std::result::Result<String, CliError> {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or(CliError::MissingValue(name))
        };
        match flag.as_str() {
            "--scope" => cmd.scope = Some(value("--scope")?),
            "--format" => cmd.format = value("--format")?,
            "--out" => cmd.out = Some(PathBuf::from(value("--out")?)),
            "--fixture" => cmd.fixture = Some(PathBuf::from(value("--fixture")?)),
            "--max-nodes" => {
                let v = value("--max-nodes")?;
                cmd.max_nodes = v.parse().map_err(|_| CliError::BadValue {
                    flag: "--max-nodes",
                    value: v,
                    expected: "a non-negative integer",
                })?;
            }
            "--state-dir" => cmd.state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--include-eval" => cmd.include_eval = true,
            other => return Err(CliError::Unknown(format!("debug content-export {other}"))),
        }
    }
    Ok(cmd)
}

fn export_vectors(max_nodes: usize) -> (Availability, ReprContext, FieldParams) {
    let availability = [Milli::ONE, Milli::ONE, Milli::ZERO];
    let context = [Milli::ONE, Milli::ONE, Milli::ONE];
    let mut params = FieldParams::v1();
    params.max_nodes = max_nodes;
    (availability, context, params.sanitized())
}

fn scope_json(scope: GraphScope) -> String {
    match scope {
        GraphScope::Surface(key) => format!(
            "{{\"kind\":\"surface\",\"connector\":{},\"serial\":{},\"local\":{}}}",
            key.app.connector.0, key.app.serial, key.local.0
        ),
        GraphScope::Document(id) => {
            format!("{{\"kind\":\"document\",\"id\":{}}}", id.0)
        }
        GraphScope::Desktop => "{\"kind\":\"desktop\"}".to_owned(),
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct NodeKeys {
    text: Option<gorca_model::fact::ContentKey>,
    code: Option<gorca_model::fact::ContentKey>,
}

/// Pre-order fixture node ids matching `build_snapshot_with_ids` traversal order.
fn fixture_preorder_ids(fixture_json: &serde_json::Value) -> Vec<u64> {
    let Some(nodes) = fixture_json
        .get("nodes")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut ids = Vec::with_capacity(nodes.len());
    let mut parents: Vec<Option<u64>> = Vec::with_capacity(nodes.len());
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut root = None;
    let mut index_by_id: std::collections::HashMap<u64, usize> =
        std::collections::HashMap::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let id = node
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::try_from(i).unwrap_or(0));
        index_by_id.insert(id, i);
        ids.push(id);
    }
    for (i, node) in nodes.iter().enumerate() {
        let parent = node.get("parent").and_then(serde_json::Value::as_u64);
        parents.push(parent);
        if let Some(p) = parent {
            if let Some(&pi) = index_by_id.get(&p) {
                children[pi].push(i);
            }
        } else if root.is_none() {
            root = Some(i);
        }
    }
    // FixtureProvider children preserve the fixture array order while the snapshot builder
    // iterates them in pre-order (children pushed in order, popped from a LIFO stack).
    let mut out = Vec::with_capacity(nodes.len());
    let Some(r) = root else {
        return out;
    };
    let mut stack = vec![r];
    while let Some(i) = stack.pop() {
        out.push(ids[i]);
        for &c in children[i].iter().rev() {
            stack.push(c);
        }
    }
    out
}

fn parse_fixture_labels(
    fixture_json: &serde_json::Value,
    order: &[u64],
    n: usize,
) -> Vec<Option<u32>> {
    let mut labels = vec![None; n];
    let Some(entries) = fixture_json
        .get("labels")
        .and_then(serde_json::Value::as_array)
    else {
        return labels;
    };
    let mut index_by_id: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    for (i, &id) in order.iter().enumerate().take(n) {
        index_by_id.insert(id, i);
    }
    for entry in entries {
        let parsed = if let Some(obj) = entry.as_object() {
            let id = obj
                .get("id")
                .or_else(|| obj.get("node"))
                .and_then(serde_json::Value::as_u64);
            let cluster = obj
                .get("cluster")
                .or_else(|| obj.get("label"))
                .and_then(serde_json::Value::as_u64);
            id.zip(cluster)
        } else if let Some(pair) = entry.as_array() {
            if pair.len() == 2 {
                pair[0].as_u64().zip(pair[1].as_u64())
            } else {
                None
            }
        } else {
            None
        };
        if let Some((id, cluster)) = parsed
            && let Some(&idx) = index_by_id.get(&id)
            && let Ok(cluster) = u32::try_from(cluster)
        {
            labels[idx] = Some(cluster);
        }
    }
    labels
}

fn round_ratio_milli(num: u64, den: u64) -> u32 {
    if den == 0 {
        return 0;
    }
    u32::try_from((2 * num + den) / (2 * den)).unwrap_or(u32::MAX)
}

fn label_leak_case_json(case: gorca_content::LabelLeakCase) -> serde_json::Value {
    serde_json::json!({
        "accuracy": case.accuracy,
        "correct": case.correct,
        "total": case.total,
    })
}

#[allow(clippy::cast_precision_loss)]
fn fixture_eval_metrics(
    views: &[Option<ViewSet>],
    labels: &[Option<u32>],
    edges: &[ContentEdge],
    table: &SimilarityTable,
    fuse: &FuseParams,
) -> Option<serde_json::Value> {
    let labelled: Vec<u32> = labels
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.and_then(|_| u32::try_from(i).ok()))
        .collect();
    if labelled.is_empty() {
        return None;
    }
    let mut queries = 0usize;
    let mut sum_mrr = 0.0f64;
    let mut sum_p5 = 0.0f64;
    let mut sum_r10 = 0.0f64;
    let mut sum_ndcg10 = 0.0f64;
    let mut sum_map = 0.0f64;
    let mut sum_cross_f1 = 0.0f64;
    let mut sum_diversity = 0.0f64;
    let mut predicted: Vec<u32> = Vec::new();
    let mut truth: Vec<u32> = Vec::new();
    for &qidx in &labelled {
        let Some(qv) = views.get(qidx as usize).and_then(Option::as_ref) else {
            continue;
        };
        let Some(qlabel) = labels.get(qidx as usize).copied().flatten() else {
            continue;
        };
        let mut cand: Vec<(u16, u32, u32)> = Vec::new();
        for &cidx in &labelled {
            if cidx == qidx {
                continue;
            }
            let Some(cv) = views.get(cidx as usize).and_then(Option::as_ref) else {
                continue;
            };
            let Some(clabel) = labels.get(cidx as usize).copied().flatten() else {
                continue;
            };
            cand.push((fused_cos_q16(qv, cv, fuse), cidx, clabel));
        }
        cand.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let ranked: Vec<u32> = cand.iter().map(|c| c.1).collect();
        let relevant: Vec<u32> = cand.iter().filter(|c| c.2 == qlabel).map(|c| c.1).collect();
        let top_labels: Vec<u32> = cand.iter().take(10).map(|c| c.2).collect();
        queries += 1;
        sum_mrr += mrr_at_k(&ranked, &relevant, 10);
        sum_p5 += precision_at_k(&ranked, &relevant, 5);
        sum_r10 += recall_at_k(&ranked, &relevant, 10);
        sum_ndcg10 += ndcg_at_k(&ranked, &relevant, 10);
        sum_map += average_precision(&ranked, &relevant);
        sum_cross_f1 += cross_modal_f1(&ranked, &relevant, 10);
        sum_diversity += diversity_at_k(&top_labels, 10);
        if let Some(top) = cand.first() {
            predicted.push(top.2);
            truth.push(qlabel);
        }
    }
    let mean = |sum: f64| {
        if queries == 0 {
            0.0
        } else {
            sum / queries as f64
        }
    };
    // Edge quality against labels (directed graph edges with both endpoints labelled).
    let mut edge_total = 0u64;
    let mut edge_hits = 0u64;
    let mut covered: std::collections::BTreeSet<(u32, u32)> = std::collections::BTreeSet::new();
    for edge in edges {
        let Some(a) = labels.get(edge.from as usize).copied().flatten() else {
            continue;
        };
        let Some(b) = labels.get(edge.to as usize).copied().flatten() else {
            continue;
        };
        edge_total += 1;
        if a == b {
            edge_hits += 1;
        }
        covered.insert((edge.from.min(edge.to), edge.from.max(edge.to)));
    }
    let mut pair_total = 0u64;
    let mut pair_hits = 0u64;
    for (i, &a) in labelled.iter().enumerate() {
        for &b in labelled.iter().skip(i + 1) {
            if labels[a as usize] == labels[b as usize] {
                pair_total += 1;
                if covered.contains(&(a.min(b), a.max(b))) {
                    pair_hits += 1;
                }
            }
        }
    }
    let precision_milli = round_ratio_milli(edge_hits * 1000, edge_total);
    let recall_milli = round_ratio_milli(pair_hits * 1000, pair_total);
    let f1_milli = if precision_milli + recall_milli > 0 {
        round_ratio_milli(
            2 * u64::from(precision_milli) * u64::from(recall_milli),
            u64::from(precision_milli) + u64::from(recall_milli),
        )
    } else {
        0
    };
    // Deterministic split: odd labelled positions are test nodes, the rest train; a single
    // labelled node tests itself with no train node (no leakage possible).
    let test_nodes: Vec<u32> = if labelled.len() >= 2 {
        labelled
            .iter()
            .enumerate()
            .filter(|(pos, _)| pos % 2 == 1)
            .map(|(_, &idx)| idx)
            .collect()
    } else {
        labelled.clone()
    };
    let leak = label_leak_diagnostic(views, labels, &test_nodes, table, fuse).ok()?;
    Some(serde_json::json!({
        "labelled_nodes": labelled.len(),
        "queries": queries,
        "retrieval": {
            "mrr_at_10": mean(sum_mrr),
            "precision_at_5": mean(sum_p5),
            "recall_at_10": mean(sum_r10),
            "ndcg_at_10": mean(sum_ndcg10),
            "map": mean(sum_map),
            "cross_modal_f1_at_10": mean(sum_cross_f1),
            "diversity_at_10": mean(sum_diversity),
            "one_nn_accuracy": one_nn_accuracy(&predicted, &truth),
        },
        "edges": {
            "edges": edge_total,
            "label_pairs": pair_total,
            "precision_milli": precision_milli,
            "recall_milli": recall_milli,
            "f1_milli": f1_milli,
        },
        "label_leak": {
            "semantic_only_inductive": label_leak_case_json(leak.semantic_only_inductive),
            "plus_topic_inductive": label_leak_case_json(leak.plus_topic_inductive),
            "semantic_only_transductive": label_leak_case_json(leak.semantic_only_transductive),
            "plus_topic_transductive": label_leak_case_json(leak.plus_topic_transductive),
            "topic_only_transductive": label_leak_case_json(leak.topic_only_transductive),
            "inductive_delta": leak.inductive_delta,
            "transductive_delta": leak.transductive_delta,
            "leakage_flagged": leak.leakage_flagged,
        },
    }))
}

/// Build the content export from a fixture and write deterministic JSONL to `out`.
pub fn run_content_export<W: Write>(
    cmd: &ContentExportCmd,
    _fallback_state_dir: Option<&Path>,
    out: &mut W,
) -> Result<()> {
    if cmd.format != "jsonl" {
        bail!("unsupported export format `{}` (only jsonl)", cmd.format);
    }
    let Some(fixture) = &cmd.fixture else {
        bail!(
            "no live content source is attached to the short-lived CLI; pass --fixture PATH (a snapshot fixture)"
        );
    };
    let fixture_text = std::fs::read_to_string(fixture)
        .with_context(|| format!("reading fixture {}", fixture.display()))?;
    let fixture_json: serde_json::Value =
        serde_json::from_str(&fixture_text).context("parsing fixture JSON")?;
    let (snap, raw, meta) = crate::graph_export::load_fixture_with_raw(
        fixture,
        cmd.scope.as_deref(),
        cmd.max_nodes,
        GraphKeys::process_keys(),
    )?;
    let (availability, context, params) = export_vectors(cmd.max_nodes);
    let field = gorca_represent::build_field(&snap, availability, context, &params);

    let n = snap.nodes.len();
    let mut parents: Vec<Option<u32>> = vec![None; n];
    for i in 0..n {
        if let Ok(idx) = u32::try_from(i) {
            for (to, kind) in snap.edges_of(idx) {
                if kind == gorca_graph::EdgeKind::Child
                    && let Ok(t) = usize::try_from(to)
                    && t < n
                {
                    parents[t] = Some(idx);
                }
            }
        }
    }
    let editable: Vec<bool> = snap
        .nodes
        .iter()
        .map(|nf| nf.flags & (1 << 12) != 0)
        .collect();
    let mut editable_ancestor = vec![false; n];
    let mut inside_password = vec![false; n];
    for i in 0..n {
        let mut p = parents[i];
        let mut steps = 0usize;
        while let Some(parent) = p {
            let pi = parent as usize;
            if pi >= n || steps > 4096 {
                break;
            }
            if editable[pi] || editable_ancestor[pi] {
                editable_ancestor[i] = true;
            }
            if inside_password[pi] || snap.nodes[pi].role == 71 {
                inside_password[i] = true;
            }
            p = parents[pi];
            steps += 1;
        }
    }
    let session = SessionKey::from_bytes(EXPORT_SESSION_KEY);
    let hasher = HmacSha256;
    let policy = DefaultPrivacyPolicy;
    let mut views: Vec<Option<ViewSet>> = Vec::with_capacity(n);
    let mut keys: Vec<NodeKeys> = Vec::with_capacity(n);
    for i in 0..n {
        let nf = &snap.nodes[i];
        let Some(fr) = raw.get(i) else {
            views.push(None);
            keys.push(NodeKeys::default());
            continue;
        };
        if nf.redacted || fr.secret || meta.app_sensitive {
            views.push(None);
            keys.push(NodeKeys::default());
            continue;
        }
        let role = nf.role;
        let code = if role == 12 || role == 39 {
            fr.text.clone()
        } else {
            None
        };
        let password_role = role == 71;
        let candidate = Candidate {
            role,
            flags: nf.flags,
            depth: nf.depth,
            children: nf.child_count,
            app_class: nf.app_class,
            bounds: nf.bounds,
            name: fr.name.as_deref(),
            desc: fr.description.as_deref(),
            text: fr.text.as_deref(),
            code: code.as_deref(),
            secret: fr.secret || nf.redacted,
            password_role,
            inside_password: inside_password[i],
            sensitive_app: meta.app_sensitive,
            system_prompt: false,
            redacted: nf.redacted,
            editable: editable[i],
            editable_ancestor: editable_ancestor[i],
            terminal: role == 78,
            unknown: false,
        };
        match encode_views(&hasher, &session, &policy, &candidate) {
            ViewsOutcome::Views(mv) => {
                let mask = mv.mask();
                if mask == 0 {
                    views.push(None);
                    keys.push(NodeKeys::default());
                    continue;
                }
                let mut vectors: [Option<std::sync::Arc<[f32]>>; gorca_content::VIEW_COUNT] =
                    Default::default();
                if let Some(v) = &mv.text {
                    vectors[gorca_content::View::Text.index()] =
                        Some(std::sync::Arc::clone(&v.vector));
                }
                if let Some(v) = &mv.structure {
                    vectors[gorca_content::View::Struct.index()] =
                        Some(std::sync::Arc::clone(&v.vector));
                }
                if let Some(v) = &mv.layout {
                    vectors[gorca_content::View::Layout.index()] =
                        Some(std::sync::Arc::clone(&v.vector));
                }
                if let Some(v) = &mv.code {
                    vectors[gorca_content::View::Code.index()] =
                        Some(std::sync::Arc::clone(&v.vector));
                }
                let viewset = ViewSet::new(mask, vectors).ok();
                views.push(viewset);
                keys.push(NodeKeys {
                    text: mv.text.as_ref().map(|v| v.key),
                    code: mv.code.as_ref().map(|v| v.key),
                });
            }
            ViewsOutcome::Excluded(_) | ViewsOutcome::Failed(_) => {
                views.push(None);
                keys.push(NodeKeys::default());
            }
        }
    }

    let dup_keys = |a: usize, b: usize| -> bool {
        let (Some(ka), Some(kb)) = (keys.get(a), keys.get(b)) else {
            return false;
        };
        (ka.text.is_some() && ka.text == kb.text) || (ka.code.is_some() && ka.code == kb.code)
    };
    let cancel = || false;
    let graph = match gorca_content::SIMILARITY_V2.params(gorca_content::SpaceId::Fusion) {
        Some(_) => build_calibrated_graph(
            &views,
            &gorca_content::SIMILARITY_V2,
            gorca_content::SpaceId::Fusion,
            &FuseParams::v1(),
            &dup_keys,
            &cancel,
        )?,
        None => bail!("content similarity table is missing the fused space"),
    };
    let edges: Vec<ContentEdge> = graph.edges().to_vec();

    let mut nodes: Vec<ContentExportNode<'_>> = Vec::with_capacity(n);
    let status_names = [
        "covered",
        "partial",
        "uncovered",
        "structural",
        "redacted",
        "unknown",
    ];
    let class_names = [
        "text",
        "code",
        "table",
        "math",
        "figure_described",
        "figure_name_only",
        "figure_undescribed",
        "fallback",
        "none",
    ];
    for i in 0..n {
        let identity = field.identities.get(i).copied().unwrap_or_default();
        let (status_code, class_code) = field
            .nodes
            .get(i)
            .map_or((5u8, 8u8), |nf| (nf.status, nf.class));
        let status = status_names
            .get(usize::from(status_code))
            .copied()
            .unwrap_or("unknown");
        let class = class_names
            .get(usize::from(class_code))
            .copied()
            .unwrap_or("none");
        let view_mask = views
            .get(i)
            .and_then(Option::as_ref)
            .map_or(0, ViewSet::mask);
        nodes.push(ContentExportNode {
            i: u32::try_from(i).unwrap_or(u32::MAX),
            role: identity.role,
            depth: identity.depth,
            redacted: identity.redacted || snap.nodes[i].redacted,
            view_mask,
            status,
            class,
            inferred_mask: 0,
        });
    }

    let spaces: [(&'static str, gorca_content::SpaceId); 5] = [
        (
            "text",
            gorca_content::SpaceId::View(gorca_content::View::Text),
        ),
        (
            "struct",
            gorca_content::SpaceId::View(gorca_content::View::Struct),
        ),
        (
            "layout",
            gorca_content::SpaceId::View(gorca_content::View::Layout),
        ),
        (
            "code",
            gorca_content::SpaceId::View(gorca_content::View::Code),
        ),
        ("fusion", gorca_content::SpaceId::Fusion),
    ];
    let mut tau: Vec<(&'static str, u16, u16)> = Vec::new();
    for (name, space) in spaces {
        if let Some(p) = gorca_content::SIMILARITY_V2.params(space) {
            tau.push((name, p.tau_q16, p.kmax));
        }
    }
    let scope = scope_json(snap.scope);
    let header = ContentExportHeader {
        scope_json: &scope,
        revision: snap.revision,
        epoch: snap.epoch.0,
        truncated: snap.truncated,
        params: ContentExportParams {
            views: "text,struct,layout,code,ocr",
            encoders: "hash-ngram.v1:256,hash-ngram.v1:64,hash-layout.v1:64,hash-code.v1:64,ocr:none",
            fusion_version: FUSION_VERSION,
            fusion_prior_milli: DEFAULT_PRIORS_MILLI,
            similarity_version: gorca_content::SIMILARITY_VERSION,
            tau_q16_per_space: &tau,
            directed: true,
            symmetric_mode: "directed",
            enrich_version: ENRICH_VERSION,
            beta_milli: DEFAULT_BETA_MILLI,
            semantic_alt_version: "semantic_alt.v1",
            content_dim: gorca_content::COMMON_DIM,
        },
    };
    let jsonl = to_jsonl(&header, &nodes, &edges).map_err(|e| anyhow::anyhow!("{e}"))?;
    out.write_all(jsonl.as_bytes())
        .context("writing content JSONL")?;
    if cmd.include_eval && fixture_json.get("labels").is_some() {
        let order = fixture_preorder_ids(&fixture_json);
        let labels = parse_fixture_labels(&fixture_json, &order, n);
        let labelled = labels.iter().filter(|l| l.is_some()).count();
        if labelled > 0 {
            let fuse = FuseParams::v1();
            if let Some(metrics) =
                fixture_eval_metrics(&views, &labels, &edges, &SIMILARITY_V2, &fuse)
            {
                let line = serde_json::json!({
                    "kind": "eval",
                    "schema": CONTENT_SCHEMA,
                    "truncated": snap.truncated,
                    "nodes": nodes.len(),
                    "edges": edges.len(),
                    "metrics": metrics,
                });
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&line).context("serialising eval JSONL")?
                )
                .context("writing eval JSONL")?;
            }
        }
    }
    Ok(())
}

/// Execute the command against stdout or `--out` (created mode 600).
pub fn execute(cmd: &ContentExportCmd, fallback_state_dir: Option<&Path>) -> Result<()> {
    if let Some(path) = &cmd.out {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            bail!(
                "refusing to write content export through symlink {}",
                path.display()
            );
        }
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        // `mode` applies only on creation; enforce 0600 on an existing path via the handle too.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting mode 0600 on {}", path.display()))?;
        let mut w = BufWriter::new(f);
        run_content_export(cmd, fallback_state_dir, &mut w)?;
        w.flush().context("flushing export")?;
    } else {
        let stdout = std::io::stdout();
        let mut w = BufWriter::new(stdout.lock());
        run_content_export(cmd, fallback_state_dir, &mut w)?;
        w.flush().context("flushing export")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmpdir(tag: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let d = std::env::temp_dir().join(format!(
            "gorca-content-test-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).expect("tmpdir");
        d
    }

    fn fixture_with_canaries(dir: &Path) -> PathBuf {
        let p = dir.join("fixture.json");
        let j = r#"{
          "scope": "doc:7", "revision": 4, "epoch": 2,
          "meta": {"app": "firefox.desktop", "toolkit": "gecko", "app_sensitive": false},
          "nodes": [
            {"id": 1, "parent": null, "role": 21, "name": "Page"},
            {"id": 2, "parent": 1, "role": 49, "name": "Hello", "text": "garden watering canary"},
            {"id": 3, "parent": 1, "role": 49, "name": "Other", "text": "garden watering schedule"},
            {"id": 4, "parent": 1, "role": 23, "name": "textless-figure-canary", "bounds": [1,2,40,60]},
            {"id": 5, "parent": 1, "role": 12, "name": "code", "text": "fn main() { let x = 1; }"},
            {"id": 6, "parent": 1, "role": 70, "name": "password-canary", "text": "hunter2-canary", "secret": true}
          ],
          "relations": []
        }"#;
        std::fs::write(&p, j).expect("fixture");
        p
    }

    #[test]
    fn content_export_is_deterministic_text_free_and_marks_views() {
        let dir = tmpdir("det");
        let fixture = fixture_with_canaries(&dir);
        let cmd = ContentExportCmd {
            fixture: Some(fixture),
            ..ContentExportCmd::default()
        };
        let mut a = Vec::new();
        let mut b = Vec::new();
        run_content_export(&cmd, None, &mut a).expect("a");
        run_content_export(&cmd, None, &mut b).expect("b");
        assert_eq!(a, b);
        let text = String::from_utf8(a).expect("utf8");
        assert!(
            text.lines()
                .next()
                .expect("header")
                .starts_with("{\"kind\":\"content\"")
        );
        assert!(text.contains("\"schema\":\"gorca.content.v1\""));
        assert!(text.contains("\"view_mask\":"));
        for canary in [
            "garden",
            "watering",
            "hunter2-canary",
            "password-canary",
            "textless-figure-canary",
            "fn main",
        ] {
            assert!(!text.contains(canary), "leaked {canary}");
        }
        // The textless figure gets a non-empty Struct/Layout mask.
        let figure_line = text
            .lines()
            .find(|l| l.contains("\"role\":23"))
            .expect("figure node");
        assert!(!figure_line.contains("\"view_mask\":0"), "{figure_line}");
        // The secret node is redacted with a zero mask.
        let secret_line = text
            .lines()
            .find(|l| l.contains("\"role\":70"))
            .expect("secret node");
        assert!(secret_line.contains("\"redacted\":true"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn content_export_include_eval_is_optional_text_free_and_deterministic() {
        let dir = tmpdir("eval");
        let fixture = fixture_with_canaries(&dir);
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fixture).expect("read fixture"))
                .expect("fixture json");
        value["labels"] = serde_json::json!([
            {"id": 2, "cluster": 0, "label": "LABEL_CANARY"},
            {"id": 3, "cluster": 0},
            {"id": 4, "cluster": 1}
        ]);
        let labeled = dir.join("labeled.json");
        std::fs::write(
            &labeled,
            serde_json::to_string(&value).expect("labels json"),
        )
        .expect("write labeled fixture");

        let plain = ContentExportCmd {
            fixture: Some(labeled.clone()),
            ..ContentExportCmd::default()
        };
        let mut plain_out = Vec::new();
        run_content_export(&plain, None, &mut plain_out).expect("plain export");
        let plain_text = String::from_utf8(plain_out).expect("utf8");
        assert!(!plain_text.contains("\"kind\":\"eval\""));
        assert!(!plain_text.contains("LABEL_CANARY"));

        let cmd = ContentExportCmd {
            fixture: Some(labeled),
            include_eval: true,
            ..ContentExportCmd::default()
        };
        let mut a = Vec::new();
        let mut b = Vec::new();
        run_content_export(&cmd, None, &mut a).expect("eval a");
        run_content_export(&cmd, None, &mut b).expect("eval b");
        assert_eq!(a, b);
        let text = String::from_utf8(a).expect("utf8");
        let last = text.lines().last().expect("eval line");
        let parsed: serde_json::Value = serde_json::from_str(last).expect("eval json");
        assert_eq!(parsed["kind"], "eval");
        assert_eq!(parsed["metrics"]["labelled_nodes"], 3);
        assert!(parsed["metrics"]["queries"].as_u64().is_some());
        assert!(parsed["metrics"]["retrieval"]["mrr_at_10"].is_number());
        assert!(parsed["metrics"]["retrieval"]["map"].is_number());
        assert!(parsed["metrics"]["edges"]["precision_milli"].is_number());
        assert!(parsed["metrics"]["label_leak"]["leakage_flagged"].is_boolean());
        assert!(!text.contains("LABEL_CANARY"), "label leaked");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn content_export_out_is_mode_600_and_errors_are_explicit() {
        let dir = tmpdir("out");
        let fixture = fixture_with_canaries(&dir);
        let out = dir.join("content.jsonl");
        let cmd = ContentExportCmd {
            fixture: Some(fixture),
            out: Some(out.clone()),
            ..ContentExportCmd::default()
        };
        execute(&cmd, None).expect("execute");
        let mode = std::fs::metadata(&out).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Pre-existing world-readable path is tightened to 0600 on overwrite.
        let existing = dir.join("existing.jsonl");
        std::fs::write(&existing, "old").expect("write existing");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644))
            .expect("chmod 644");
        let mut overwrite = cmd.clone();
        overwrite.out = Some(existing.clone());
        execute(&overwrite, None).expect("execute existing");
        let mode = std::fs::metadata(&existing)
            .expect("meta existing")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        // Symlink targets are refused without altering the link target.
        let link = dir.join("link.jsonl");
        let target = dir.join("target.jsonl");
        std::fs::write(&target, "target").expect("target");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let mut linked = cmd.clone();
        linked.out = Some(link);
        assert!(execute(&linked, None).is_err());
        let mut live = cmd.clone();
        live.fixture = None;
        let err = run_content_export(&live, None, &mut Vec::new()).expect_err("no fixture");
        assert!(err.to_string().contains("--fixture"), "{err}");
        let mut bad = cmd.clone();
        bad.format = "csv".to_owned();
        assert!(run_content_export(&bad, None, &mut Vec::new()).is_err());
        let mut scope = cmd.clone();
        scope.scope = Some("doc:99".to_owned());
        assert!(run_content_export(&scope, None, &mut Vec::new()).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn content_export_args_parse() {
        let c = parse_debug_args([
            "--scope=doc:7".to_owned(),
            "--format".to_owned(),
            "jsonl".to_owned(),
            "--out=/tmp/c.jsonl".to_owned(),
            "--fixture".to_owned(),
            "/tmp/f.json".to_owned(),
            "--max-nodes=9".to_owned(),
            "--include-eval".to_owned(),
        ])
        .expect("parse");
        assert_eq!(c.scope.as_deref(), Some("doc:7"));
        assert_eq!(c.max_nodes, 9);
        assert!(c.include_eval);
        assert!(parse_debug_args(["--unknown".to_owned()]).is_err());
    }
}
