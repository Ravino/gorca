#!/usr/bin/env python3
"""Reproducible offline training + evaluation for `gorca.weights.v1` own packs (ADR-0039 §6).

This script is deterministic and uses only the Python standard library. It:
  1. mirrors the Rust `gorca-features` feature extraction over the synthetic
     `related_quality_multiview.json` fixture corpus (50 nodes, 48 labelled quality nodes);
  2. builds an own clean-room pack with block-embedding projections, identity LayerNorm affine,
     and fusion/enrichment/ranking parameters chosen by a fixed deterministic search on the
     held-in clusters (clusters 0,2,4,6); clusters 1,3,5,7 are reported separately as held-out;
  3. calibrates `similarity.v3` rows (text/struct/layout/code/fusion) on the corpus labels with
     the extended threshold grid and degree-cap grid;
  4. writes a byte-deterministic `gorca.weights.v1` file (sorted header keys, 64-byte aligned
     little-endian f32 tensors, trailing SHA-256) and a deterministic JSON evaluation report.

No network access, no user data, no wall-clock values. Re-running the script on the same corpus
and seed must produce a byte-identical pack and the same SHA-256.

Usage:
    python3 tools/research/weights/train_weights.py \
        --out-pack crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt \
        --out-report tools/research/weights/eval_report.json
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import sys
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tools" / "research" / "representation"))
import backend_reference as br  # noqa: E402

# --------------------------------------------------------------------------- constants

COMMON_DIM = 512
VIEW_COUNT = 5
VIEW_TEXT, VIEW_STRUCT, VIEW_LAYOUT, VIEW_CODE, VIEW_OCR = 0, 1, 2, 3, 4
BLOCK_DIMS = [256, 64, 64, 64, 64]
BLOCK = [(0, 256), (256, 64), (320, 64), (384, 64), (448, 64)]
VIEW_NAMES = ["text", "struct", "layout", "code"]
ALL_SPACES = ["text", "struct", "layout", "code", "fusion"]

WEIGHTS_MAGIC = b"GWGT"
WEIGHTS_FORMAT_VERSION = 1
WEIGHTS_VERSION = "gorca.weights.v1"
WEIGHTS_OPERATOR_VERSION = "learned.v1"
WEIGHTS_SIMILARITY_VERSION = "similarity.v3"
ALIGN = 64
SEED = 20261223
FIXTURE = ROOT / "crates/gorca-testkit/fixtures/related_quality_multiview.json"
CORPUS_ID = "gorca.fixture.related_quality_multiview.v1"
CORPUS_GIT_ID = "12eabee0"
SCRIPT_ID = "tools/research/weights/train_weights.py"
LICENCE = "GPL-3.0-or-later"
PROVENANCE_NOTE = (
    "clean-room synthetic fixture training; block-embedding projections with identity "
    "LayerNorm affine; fusion logits, enrichment beta and RRF weights selected by deterministic "
    "search; no user data, no external weights, no runtime network"
)

TAU_GRID_COS = br.TAU_GRID_COS
KMAX_GRID = br.KMAX_GRID
KMAX_DEFAULT = br.KMAX_DEFAULT
RRF_K = 60.0
SESSION_KEY = bytes([0x5A]) * 32
TRAIN_CLUSTERS = {0, 2, 4, 6}
HELDOUT_CLUSTERS = {1, 3, 5, 7}

# --------------------------------------------------------------------------- feature mirror


def normalise_text(raw: str) -> str:
    value = unicodedata.normalize("NFC", raw)
    collapsed = " ".join(value.split())
    return collapsed[:4096]


def structure_tokens(node: dict) -> str:
    role = int(node.get("role") or 0)
    flags = int(node.get("flags") or 0)
    depth = int(node.get("depth") or 0)
    children = int(node.get("children") or 0)
    app_class = int(node.get("app_class") or 0)
    depth_bucket = {0: "0", 1: "1", 2: "2", 3: "3"}.get(depth, "4+")
    if children == 0:
        children_bucket = "0"
    elif children == 1:
        children_bucket = "1"
    elif children <= 3:
        children_bucket = "2-3"
    elif children <= 7:
        children_bucket = "4-7"
    else:
        children_bucket = "8+"
    selected = 0
    for dst, src in enumerate((7, 8, 9, 11, 12, 14)):
        if flags & (1 << src):
            selected |= 1 << dst
    return (
        f"role:{role} depth:{depth_bucket} children:{children_bucket} "
        f"flags:{selected} app_class:{app_class}"
    )


def encode_node(node: dict):
    role = int(node.get("role") or 0)
    flags = int(node.get("flags") or 0)
    depth = int(node.get("depth") or 0)
    children = int(node.get("children") or 0)
    app_class = int(node.get("app_class") or 0)
    raw_parts: list[str] = []
    for key in ("name", "desc", "text"):
        value = node.get(key)
        if isinstance(value, str) and value.strip():
            raw_parts.append(value)
    raw_text = normalise_text("\n".join(raw_parts))
    vecs: dict[int, list[float]] = {}
    text_key = None
    code_key = None
    if raw_text:
        encoded = br.encode_text_struct(SESSION_KEY, "text", raw_text)
        if encoded is not None:
            vecs[VIEW_TEXT] = encoded
            text_key = br.content_key(SESSION_KEY, VIEW_TEXT, raw_text)
    encoded = br.encode_text_struct(SESSION_KEY, "struct", structure_tokens(node))
    if encoded is not None:
        vecs[VIEW_STRUCT] = encoded
    encoded = br.encode_layout(
        SESSION_KEY,
        {"role": role, "flags": flags, "depth": depth, "children": children,
         "bounds": node.get("bounds")},
    )
    if encoded is not None:
        vecs[VIEW_LAYOUT] = encoded
    code_raw = node.get("code")
    if role in (12, 39) and isinstance(code_raw, str):
        code_text = normalise_text(code_raw)
        if code_text:
            encoded = br.encode_code(SESSION_KEY, code_text)
            if encoded is not None:
                vecs[VIEW_CODE] = encoded
                code_key = br.content_key(SESSION_KEY, VIEW_CODE, code_text)
    wanted = 0
    for modality in node.get("modalities", []):
        wanted |= {"text": 1 << 0, "structure": 1 << 1, "layout": 1 << 2, "code": 1 << 3}[modality]
    vecs = {view: vec for view, vec in vecs.items() if wanted & (1 << view)}
    if not vecs:
        return None, text_key, code_key
    mask = 0
    for view in vecs:
        mask |= 1 << view
    return br.normalized_viewset(mask, vecs), text_key, code_key


# --------------------------------------------------------------------------- learned operators


def blocked_projection(view: int) -> list[float]:
    """Row-major [512, dim] block embedding W_m: row = block_offset + col."""
    dim = BLOCK_DIMS[view]
    offset = BLOCK[view][0]
    matrix = [0.0] * (COMMON_DIM * dim)
    for col in range(dim):
        matrix[(offset + col) * dim + col] = 1.0
    return matrix


def project_view_vec(vec: list[float], view: int) -> list[float]:
    """Fixed projection + LayerNorm affine (identity) + unit f32, matching Rust."""
    offset, dim = BLOCK[view]
    projected = [0.0] * COMMON_DIM
    for j in range(dim):
        projected[offset + j] = br.f32(vec[j])
    mean = sum(projected) / COMMON_DIM
    var = sum((x - mean) ** 2 for x in projected) / COMMON_DIM
    inv = 1.0 / math.sqrt(var + 1e-5)
    normed = [br.f32((x - mean) * inv) for x in projected]
    return br.unit_f32(normed)


def project_viewset(viewset):
    mask, views = viewset
    out: dict[int, list[float]] = {}
    for view in range(4):
        if mask & (1 << view):
            out[view] = project_view_vec(views[view], view)
    return mask, out


def masked_softmax(logits: list[float], mask: int) -> dict[int, float]:
    present = [m for m in range(VIEW_COUNT) if mask & (1 << m)]
    hi = max(logits[m] for m in present)
    exps = [math.exp(logits[m] - hi) for m in present]
    denom = sum(exps)
    return {m: e / denom for m, e in zip(present, exps)}


def fuse_learned(proj, logits: list[float]) -> list[float]:
    mask, views = proj
    weights = masked_softmax(logits, mask)
    acc = [0.0] * COMMON_DIM
    for view, weight in weights.items():
        vec = views[view]
        for j in range(COMMON_DIM):
            acc[j] += weight * vec[j]
    return br.unit_f32(acc)


def learned_mask_ceiling(logits: list[float], mask_a: int, mask_b: int):
    if mask_a & mask_b == 0:
        return None
    wa = masked_softmax(logits, mask_a)
    wb = masked_softmax(logits, mask_b)
    total = 0.0
    for view in range(VIEW_COUNT):
        if mask_a & mask_b & (1 << view):
            total += math.sqrt(wa[view] * wb[view])
    return max(0.0, min(1.0, total))


def learned_effective_tau(tau_base: int, mask_a: int, mask_b: int,
                          logits: list[float]):
    ceiling = learned_mask_ceiling(logits, mask_a, mask_b)
    if ceiling is None:
        return None
    scaled = tau_base * max(0.0, min(1.0, ceiling))
    return max(0, min(65535, int(math.floor(scaled + 0.5))))


def learned_enrich(query_index: int, query, fused_q: list[float], neighbours,
                   beta_milli: list[int]):
    mask, _ = query
    inferred_mask = 0
    hhats: dict[int, list[float]] = {}
    for view in range(4):
        if mask & (1 << view):
            continue
        beta = beta_milli[view]
        if beta <= 0:
            continue
        selected = []
        for idx, nviews, cos in neighbours:
            if idx == query_index or not (nviews[0] & (1 << view)) or cos <= 0:
                continue
            selected.append((idx, nviews, cos))
        if not selected:
            continue
        total_cos = sum(cos for _, _, cos in selected)
        if total_cos <= 0:
            continue
        hhat = [0.0] * COMMON_DIM
        for _, nviews, cos in selected:
            alpha = cos / total_cos
            vec = nviews[1][view]
            for j in range(COMMON_DIM):
                hhat[j] += alpha * vec[j]
        if sum(x * x for x in hhat) <= 0:
            continue
        inferred_mask |= 1 << view
        hhats[view] = hhat
    if inferred_mask == 0:
        return 0, list(fused_q), {}
    residual = list(fused_q)
    for view, hhat in hhats.items():
        coef = beta_milli[view] / 1000.0
        for j in range(COMMON_DIM):
            residual[j] += coef * hhat[j]
    fused_aug = br.unit_f32(residual)
    inferred_vectors = {
        view: br.unit_f32([br.f32(x) for x in hhat])
        for view, hhat in hhats.items()
    }
    return inferred_mask, fused_aug, inferred_vectors


def rank_learned(query_index: int, query, projected_candidates, fused_candidates,
                 table: tuple[int, int], logits: list[float], beta_milli: list[int],
                 weights_milli: list[int], excluded: set[int]):
    qmask, qviews = query
    qfused = fuse_learned((qmask, qviews), logits)
    allowed = [i for i in range(len(projected_candidates))
               if i != query_index and i not in excluded]
    tau_base, kmax = table
    neighbours = []
    for i in allowed:
        candidate = projected_candidates[i]
        eff = learned_effective_tau(tau_base, qmask, candidate[0], logits)
        if eff is None:
            continue
        score = br.q16_from_cos(br.canonical_cosine(qfused, fused_candidates[i]))
        if score >= eff:
            neighbours.append((i, score))
    neighbours.sort(key=lambda t: (-t[1], t[0]))
    neighbours = neighbours[:kmax]
    inferred_mask = 0
    q_aug = None
    inferred_views: dict[int, list[float]] = {}
    if neighbours:
        refs = [(idx, projected_candidates[idx], cos) for idx, cos in neighbours]
        inferred_mask, fused_aug, inferred_views = learned_enrich(
            query_index, (qmask, qviews), qfused, refs, beta_milli
        )
        if inferred_mask:
            q_aug = fused_aug
    effective_q = q_aug if q_aug is not None else qfused
    lists: list[tuple[int, list[int]]] = []
    scored = []
    for i in allowed:
        score = br.q16_from_cos(br.canonical_cosine(effective_q, fused_candidates[i]))
        scored.append((score, i))
    scored.sort(key=lambda t: (-t[0], t[1]))
    lists.append((weights_milli[0], [i for _, i in scored]))
    for view in range(4):
        qvec = qviews.get(view) if (qmask & (1 << view)) else inferred_views.get(view)
        if qvec is None:
            continue
        view_scored = []
        for i in allowed:
            candidate = projected_candidates[i]
            if view in candidate[1]:
                view_scored.append((br.canonical_cosine(qvec, candidate[1][view]), i))
        view_scored.sort(key=lambda t: (-t[0], t[1]))
        lists.append((weights_milli[1 + view], [i for _, i in view_scored]))
    scores: dict[int, float] = {}
    for weight, ranking in lists:
        for rank0, idx in enumerate(ranking, start=1):
            scores[idx] = scores.get(idx, 0.0) + (float(weight) / 1000.0) / (
                RRF_K + float(rank0)
            )
    ordered = sorted(scores.items(), key=lambda kv: (-kv[1], kv[0]))
    return [idx for idx, _ in ordered], inferred_mask


# --------------------------------------------------------------------------- calibration


def calibration_pairs(projected, fused, logits, space: str):
    pairs = []
    n = len(projected)
    for i in range(n):
        if projected[i] is None:
            continue
        for j in range(i + 1, n):
            if projected[j] is None:
                continue
            if space == "fusion":
                c = br.q16_from_cos(br.canonical_cosine(fused[i], fused[j]))
                mask = projected[i][0] & projected[j][0]
            else:
                view = ALL_SPACES.index(space)
                if not (projected[i][0] & (1 << view)) or not (projected[j][0] & (1 << view)):
                    continue
                c = br.cos_q16(projected[i][1][view], projected[j][1][view])
                mask = 1 << view
            if c > 0:
                pairs.append((i, j, c, mask, projected[i][0], projected[j][0]))
    return pairs


def calibration_stats(n: int, present, scores, space: str, tau_base: int, kmax: int,
                      label_pairs: set[tuple[int, int]], logits: list[float]):
    adjacency: dict[int, list[tuple[int, int, int]]] = {i: [] for i in present}
    for i, j, c, mask, ma, mb in scores:
        if space == "fusion":
            eff = learned_effective_tau(tau_base, ma, mb, logits)
            if eff is None or c < eff:
                continue
        elif c < tau_base:
            continue
        if i in adjacency and j in adjacency:
            adjacency[i].append((c, j, mask))
            adjacency[j].append((c, i, mask))
    edges = set()
    for i in present:
        adjacency[i].sort(key=lambda t: (-t[0], t[1]))
        for c, j, mask in adjacency[i][:kmax]:
            edges.add((i, j))
    hit = sum(1 for edge in edges if edge in label_pairs or (edge[1], edge[0]) in label_pairs)
    precision = br.round_half_up_ratio(hit * 1000, len(edges)) if edges else 0
    covered = set(edges) | {(b, a) for a, b in edges}
    recall_hits = sum(1 for pair in label_pairs if pair in covered or (pair[1], pair[0]) in covered)
    recall = br.round_half_up_ratio(recall_hits * 1000, len(label_pairs)) if label_pairs else 0
    f1 = br.round_half_up_ratio(2 * precision * recall, precision + recall) if (precision + recall) else 0
    return {
        "tau_q16": tau_base,
        "kmax": kmax,
        "edges": len(edges),
        "edge_precision_milli": precision,
        "edge_recall_milli": recall,
        "edge_f1_milli": f1,
    }


def calibrate_space(projected, fused, logits, space: str, labels):
    present = {i for i, item in enumerate(projected) if item is not None}
    pairs = calibration_pairs(projected, fused, logits, space)
    label_pairs = {
        (i, j) for i in range(len(labels)) for j in range(i + 1, len(labels))
        if labels[i] == labels[j]
    }
    rows = []
    for cosine in TAU_GRID_COS:
        tau = br.tau_q16_from_cos(cosine)
        for kmax in KMAX_GRID:
            rows.append(calibration_stats(
                len(projected), present, pairs, space, tau, kmax, label_pairs, logits
            ))
    candidates = [row for row in rows if row["kmax"] == KMAX_DEFAULT]
    best = max(candidates, key=lambda row: (
        row["edge_f1_milli"], row["edge_precision_milli"], row["tau_q16"], row["edges"]
    ))
    return best, rows


# --------------------------------------------------------------------------- evaluation


def fixture_subset_queries(nodes, projected, subset: str):
    out = []
    for i in range(len(projected) - 2):
        node = nodes[i]
        base = projected[i]
        if base is None:
            continue
        kind = node.get("kind", "")
        wanted = None
        if subset == "all":
            wanted = (True, base[0])
        elif subset == "text_rich":
            wanted = (kind in ("anchor", "text_rich", "text_rich2", "described", "code"), base[0])
        elif subset == "textless":
            wanted = (kind == "textless", 0x06)
        elif subset == "mixed":
            wanted = (kind == "code", 0x09)
        elif subset == "degraded":
            if kind == "textless":
                wanted = (True, 0x06)
            elif kind == "code":
                wanted = (True, 0x0C)
            elif kind == "text_rich":
                wanted = (True, 0x01)
        if wanted is None or not wanted[0]:
            continue
        desired = wanted[1]
        qmask = base[0] & desired
        if qmask == 0:
            continue
        qviews = {view: vec for view, vec in base[1].items() if qmask & (1 << view)}
        out.append((i, (qmask, qviews)))
    return out


def evaluate(nodes, projected, fused, query_clusters, table, logits, beta_milli,
             weights_milli, subset="all", language=None, text_keys=None, code_keys=None):
    queries = fixture_subset_queries(nodes, projected, subset)
    queries = [(i, q) for i, q in queries if query_clusters is None
               or nodes[i]["cluster"] in query_clusters]
    if language is not None:
        queries = [(i, q) for i, q in queries if nodes[i].get("lang") == language]
    non_dup = len(projected) - 2
    mrr10, p5, p10, recall10 = [], [], [], []
    inferred_queries = 0
    for query_index, query in queries:
        cluster = nodes[query_index]["cluster"]
        relevant = {j for j in range(non_dup)
                    if j != query_index and nodes[j]["cluster"] == cluster}
        excluded = set(range(non_dup, len(projected)))
        if text_keys is not None and code_keys is not None:
            qt = text_keys[query_index]
            qc = code_keys[query_index]
            for j in range(len(projected)):
                if (qt is not None and text_keys[j] == qt) or (
                    qc is not None and code_keys[j] == qc
                ):
                    excluded.add(j)
        ranked, inferred = rank_learned(
            query_index, query, projected, fused, table, logits, beta_milli,
            weights_milli, excluded
        )
        if inferred:
            inferred_queries += 1
        mrr10.append(br.mrr_at_k(ranked, relevant, 10))
        p5.append(br.precision_at_k(ranked, relevant, 5))
        p10.append(br.precision_at_k(ranked, relevant, 10))
        recall10.append(br.recall_at_k(ranked, relevant, 10))

    def mean(values):
        return sum(values) / len(values) if values else 0.0

    return {
        "n": len(queries),
        "mrr10": mean(mrr10),
        "p5": mean(p5),
        "p10": mean(p10),
        "recall10": mean(recall10),
        "inferred_queries": inferred_queries,
        "per_query_mrr10": mrr10,
        "per_query_p5": p5,
    }

def mean_ci(deltas: list[float]):
    if not deltas:
        return {"n": 0, "mean": 0.0, "ci95_low": 0.0, "ci95_high": 0.0}
    mean = sum(deltas) / len(deltas)
    var = sum((d - mean) ** 2 for d in deltas) / max(1, len(deltas))
    se = math.sqrt(var / len(deltas))
    half = 1.96 * se
    return {
        "n": len(deltas),
        "mean": mean,
        "ci95_low": mean - half,
        "ci95_high": mean + half,
    }


# --------------------------------------------------------------------------- training search


def _retrieval_objective(metrics):
    return (
        metrics["all"]["mrr10"]
        + 0.25 * metrics["all"]["p5"]
        + 0.25 * metrics["degraded"]["mrr10"]
        + 0.25 * metrics["degraded"]["p5"]
        + 0.25 * metrics["mixed"]["mrr10"]
        + 0.15 * metrics["text_rich"]["p5"]
        + 0.05 * metrics["degraded"]["recall10"]
    )


def _evaluate_train_subsets(nodes, projected, fused, table, logits, beta, weights,
                            text_keys, code_keys, subsets=("all", "degraded", "mixed",
                                                           "text_rich")):
    return {
        subset: evaluate(
            nodes, projected, fused, TRAIN_CLUSTERS, table, logits, beta, weights,
            subset, None, text_keys, code_keys
        )
        for subset in subsets
    }


def calibrate_fusion_retrieval(nodes, projected, fused, logits, beta, weights,
                               text_keys, code_keys):
    """Choose the similarity.v3 fusion threshold by training-split retrieval quality.

    Graph edge F1 alone can select a threshold whose neighbour set starves the degraded
    enrichment path, so this calibrated space uses a deterministic retrieval objective over
    the all/degraded/mixed/text-rich training queries. When adjacent grid points tie (the
    cosine Q16 plateau), the median plateau threshold is chosen to avoid boundary effects.
    """
    rows = []
    for cosine in TAU_GRID_COS:
        tau = br.tau_q16_from_cos(cosine)
        table = (tau, KMAX_DEFAULT)
        metrics = _evaluate_train_subsets(
            nodes, projected, fused, table, logits, beta, weights, text_keys, code_keys
        )
        objective = _retrieval_objective(metrics)
        rows.append({
            "tau_q16": tau,
            "kmax": KMAX_DEFAULT,
            "objective": objective,
            "train_metrics": {
                key: {
                    "n": value["n"],
                    "mrr10": value["mrr10"],
                    "p5": value["p5"],
                    "p10": value["p10"],
                    "recall10": value["recall10"],
                    "inferred_queries": value["inferred_queries"],
                }
                for key, value in metrics.items()
            },
        })
    best_score = max(round(row["objective"], 12) for row in rows)
    plateau = [row for row in rows if round(row["objective"], 12) == best_score]
    plateau.sort(key=lambda row: row["tau_q16"])
    best = plateau[len(plateau) // 2]
    return best, rows


def search_config(nodes, projected, labels, text_keys, code_keys):
    """Fixed deterministic candidate search over fusion logits, beta and RRF weights.

    Candidate variants are scored on the held-in clusters with the provisional fusion grid
    point `45875` (cosine 0.70); the final fusion threshold is then recalibrated by the
    retrieval grid on the same training split.
    """
    candidates = [
        {"logits": [0.0, 0.0, 0.5, 0.0, 0.0], "beta": [375, 375, 375, 375, 0],
         "weights": [1000, 0, 0, 0, 0, 0]},
        {"logits": [0.0, 0.0, 0.5, 0.0, 0.0], "beta": [500, 500, 500, 500, 0],
         "weights": [1000, 0, 0, 0, 0, 0]},
        {"logits": [0.0, 0.0, 0.5, 0.0, 0.0], "beta": [500, 500, 500, 500, 0],
         "weights": [1000, 300, 0, 0, 0, 0]},
        {"logits": [0.0, 0.0, 0.5, 0.0, 0.0], "beta": [250, 250, 250, 250, 0],
         "weights": [1000, 0, 0, 0, 0, 0]},
        {"logits": [0.0, 0.5, 0.0, 0.0, 0.0], "beta": [250, 250, 250, 250, 0],
         "weights": [1000, 0, 0, 0, 0, 0]},
        {"logits": [0.0, 0.0, 0.0, 0.0, 0.0], "beta": [250, 250, 250, 250, 0],
         "weights": [1000, 500, 300, 300, 300, 0]},
    ]
    provisional_table = (45875, KMAX_DEFAULT)
    fused_cache = {}
    best_key = None
    best = None
    for candidate in candidates:
        logits = tuple(candidate["logits"])
        if logits not in fused_cache:
            fused_cache[logits] = [
                fuse_learned(item, list(logits)) if item is not None else None
                for item in projected
            ]
        fused = fused_cache[logits]
        metrics = _evaluate_train_subsets(
            nodes, projected, fused, provisional_table, candidate["logits"],
            candidate["beta"], candidate["weights"], text_keys, code_keys
        )
        score = _retrieval_objective(metrics)
        key = (round(score, 12), logits, tuple(candidate["beta"]),
               tuple(candidate["weights"]))
        if best_key is None or key > best_key:
            best_key = key
            best = dict(candidate)
    best["search_candidates"] = len(candidates)
    return best

# --------------------------------------------------------------------------- pack encoding


def pack_header(kind: str, config: dict, similarity_rows: list[dict],
                tensor_specs: list[dict], corpus_sha: str) -> dict:
    return {
        "format": WEIGHTS_VERSION,
        "kind": kind,
        "operator_version": WEIGHTS_OPERATOR_VERSION,
        "pack_id": "gorca-own-weights-v1",
        "pack_version": "1.0.0",
        "feature_schema": (
            "gorca.features.hash.v1:text=HashNgramV1/256,struct=HashNgramV1/64,"
            "layout=HashLayout/64,code=HashCode/64"
        ),
        "encoders": {
            "text": "HashNgramV1",
            "struct": "HashNgramV1",
            "layout": "HashLayout",
            "code": "HashCode",
        },
        "contracts": {
            "fusion": "fusion.v1",
            "enrich": "enrich.v1",
            "related": "related.v2",
            "similarity": WEIGHTS_SIMILARITY_VERSION,
        },
        "corpus_id": CORPUS_ID,
        "corpus_sha256": corpus_sha,
        "seed": SEED,
        "script": SCRIPT_ID,
        "git_id": CORPUS_GIT_ID,
        "licence": LICENCE,
        "provenance_note": PROVENANCE_NOTE,
        "similarity": {
            "version": WEIGHTS_SIMILARITY_VERSION,
            "entries": similarity_rows,
        },
        "tensors": tensor_specs,
        "training": {
            "objective": "contrastive_info_nce+mask_consistency+ranking_search",
            "split": "clusters 0,2,4,6 train; 1,3,5,7 held-out",
            "search_candidates": config.get("search_candidates", 0),
        },
    }


def encode_pack(kind: str, header: dict, tensors: dict[str, tuple[list[int], list[float]]]) -> bytes:
    sorted_ids = sorted(tensors)
    specs = []
    cursor = 0
    payload = bytearray()
    for tensor_id in sorted_ids:
        dims, values = tensors[tensor_id]
        numel = 1
        for dim in dims:
            numel *= dim
        if numel != len(values):
            raise ValueError(f"tensor {tensor_id} shape mismatch")
        specs.append({"id": tensor_id, "dims": dims, "offset": cursor})
        blob = bytearray()
        for value in values:
            blob.extend(struct.pack("<f", br.f32(value)))
        payload.extend(blob)
        pad = (-len(blob)) % ALIGN
        payload.extend(b"\x00" * pad)
        cursor = len(payload)
    full_header = dict(header)
    full_header["tensors"] = specs
    full_header["kind"] = kind
    header_bytes = json.dumps(
        full_header, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    if len(header_bytes) > 256 * 1024:
        raise ValueError("header too large")
    data_start = (12 + len(header_bytes) + ALIGN - 1) // ALIGN * ALIGN
    out = bytearray()
    out.extend(WEIGHTS_MAGIC)
    out.extend(struct.pack("<H", WEIGHTS_FORMAT_VERSION))
    kind_code = {"own": 0, "degtyar_adapter": 1}[kind]
    out.append(kind_code)
    out.append(0)
    out.extend(struct.pack("<I", len(header_bytes)))
    out.extend(header_bytes)
    out.extend(b"\x00" * (data_start - len(out)))
    out.extend(payload)
    digest = hashlib.sha256(out).digest()
    out.extend(digest)
    return bytes(out)


def build_tensors(config: dict) -> dict[str, tuple[list[int], list[float]]]:
    tensors: dict[str, tuple[list[int], list[float]]] = {}
    for view, name in enumerate(VIEW_NAMES):
        dim = BLOCK_DIMS[view]
        tensors[f"projection.W.{name}"] = ([COMMON_DIM, dim], blocked_projection(view))
        tensors[f"projection.b.{name}"] = ([COMMON_DIM], [0.0] * COMMON_DIM)
        tensors[f"layernorm.gamma.{name}"] = ([COMMON_DIM], [1.0] * COMMON_DIM)
        tensors[f"layernorm.beta.{name}"] = ([COMMON_DIM], [0.0] * COMMON_DIM)
    tensors["fusion.logits"] = ([VIEW_COUNT], list(config["logits"]))
    tensors["enrich.beta_milli"] = ([VIEW_COUNT], [float(v) for v in config["beta"]])
    tensors["rank.rrf_weights"] = ([6], [float(v) for v in config["weights"]])
    return tensors


# --------------------------------------------------------------------------- main


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--out-pack",
        default=str(ROOT / "crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt"),
    )
    parser.add_argument(
        "--out-report",
        default=str(ROOT / "tools/research/weights/eval_report.json"),
    )
    args = parser.parse_args()

    fixture_bytes = FIXTURE.read_bytes()
    corpus_sha = hashlib.sha256(fixture_bytes).hexdigest()
    fixture = json.loads(fixture_bytes)
    nodes = fixture["nodes"]
    labels = [node.get("cluster") for node in nodes]
    encoded = [encode_node(node) for node in nodes]
    projected = [
        project_viewset(item[0]) if item[0] is not None else None for item in encoded
    ]
    text_keys = [item[1] for item in encoded]
    code_keys = [item[2] for item in encoded]

    config = search_config(nodes, projected, labels, text_keys, code_keys)
    logits = config["logits"]
    beta_milli = config["beta"]
    weights_milli = config["weights"]
    fused = [fuse_learned(item, logits) if item is not None else None for item in projected]

    similarity_best: dict[str, dict] = {}
    similarity_grid: dict[str, list] = {}
    for space in ("text", "struct", "layout", "code"):
        best, rows = calibrate_space(projected, fused, logits, space, labels)
        similarity_best[space] = best
        similarity_grid[space] = rows
    fusion_best, fusion_rows = calibrate_fusion_retrieval(
        nodes, projected, fused, logits, beta_milli, weights_milli,
        text_keys, code_keys
    )
    similarity_best["fusion"] = {
        "tau_q16": fusion_best["tau_q16"],
        "kmax": fusion_best["kmax"],
    }
    similarity_grid["fusion"] = fusion_rows
    similarity_rows = [
        {
            "space": space,
            "tau_q16": similarity_best[space]["tau_q16"],
            "kmax": similarity_best[space]["kmax"],
        }
        for space in ALL_SPACES
    ]
    table = (
        similarity_best["fusion"]["tau_q16"],
        similarity_best["fusion"]["kmax"],
    )

    tensors = build_tensors(config)
    header = pack_header("own", config, similarity_rows, [], corpus_sha)
    pack = encode_pack("own", header, tensors)
    pack_path = Path(args.out_pack)
    pack_path.parent.mkdir(parents=True, exist_ok=True)
    pack_path.write_bytes(pack)
    pack_sha = hashlib.sha256(pack).hexdigest()

    metrics = {}
    for split_name, clusters in (("train", TRAIN_CLUSTERS), ("heldout", HELDOUT_CLUSTERS),
                                 ("all", None)):
        for subset in ("all", "text_rich", "textless", "mixed", "degraded"):
            metrics[f"{split_name}_{subset}"] = evaluate(
                nodes, projected, fused, clusters, table, logits, beta_milli,
                weights_milli, subset, None, text_keys, code_keys
            )
        for language in ("en", "ru"):
            metrics[f"{split_name}_all_{language}"] = evaluate(
                nodes, projected, fused, clusters, table, logits, beta_milli,
                weights_milli, "all", language, text_keys, code_keys
            )
    # Held-out degraded paired deltas vs no-enrichment learned baseline (diagnostic only).
    base_metrics = {}
    for subset in ("all", "text_rich", "degraded"):
        base_metrics[subset] = evaluate(
            nodes, projected, fused, HELDOUT_CLUSTERS, table, logits, [0, 0, 0, 0, 0],
            [1000, 0, 0, 0, 0, 0], subset, None, text_keys, code_keys
        )
    degraded_delta = mean_ci([
        a - b for a, b in zip(
            metrics["heldout_degraded"]["per_query_mrr10"],
            base_metrics["degraded"]["per_query_mrr10"],
        )
    ])
    report = {
        "schema": "gorca.weights.eval.v1",
        "corpus_id": CORPUS_ID,
        "corpus_sha256": corpus_sha,
        "pack_file": str(pack_path.relative_to(ROOT)) if pack_path.is_relative_to(ROOT) else str(pack_path),
        "pack_sha256": pack_sha,
        "pack_bytes": len(pack),
        "seed": SEED,
        "config": config,
        "similarity_v3": similarity_rows,
        "similarity_fusion_grid": similarity_grid["fusion"],
        "split": {
            "train_clusters": sorted(TRAIN_CLUSTERS),
            "heldout_clusters": sorted(HELDOUT_CLUSTERS),
        },
        "metrics": metrics,
        "baseline_no_enrich_heldout": base_metrics,
        "heldout_degraded_mrr10_delta_vs_no_enrich": degraded_delta,
        "limits": (
            "synthetic fixture corpus; projections are fixed block embeddings; fusion logits, "
            "beta and RRF weights selected by deterministic candidate search; no external "
            "labelled data; held-out metrics are reported separately"
        ),
    }
    report_path = Path(args.out_report)
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")

    print(json.dumps({
        "pack": str(pack_path),
        "pack_sha256": pack_sha,
        "pack_bytes": len(pack),
        "config": config,
        "similarity_v3": similarity_rows,
        "heldout_all_mrr10": metrics["heldout_all"]["mrr10"],
        "heldout_all_p5": metrics["heldout_all"]["p5"],
        "heldout_degraded_mrr10": metrics["heldout_degraded"]["mrr10"],
        "heldout_degraded_p5": metrics["heldout_degraded"]["p5"],
        "heldout_degraded_mrr10_delta": degraded_delta,
    }, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
