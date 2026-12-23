#!/usr/bin/env python3
"""Reference implementation and golden generator for the gorca content backend (ADR-0037).

Implements the model-free deterministic 0.7a math in pure Python (no third-party imports):
explicit-mask block fusion (`fusion.v1`), canonical f32 cosine/Q16 quantisation, per-space
similarity calibration and content graph construction (`similarity.v2`), closed-form one-step
enrichment (`enrich.v1`), asymmetric degraded-query ranking (`related.v2`), IR metrics and the
encoder goldens for `gorca-features` Layout/Code views.

It writes `content_vectors.json`, which the Rust tests in `gorca-content` and `gorca-features`
read and compare byte-exactly against the Rust implementation.

Run: python3 tools/research/representation/backend_reference.py
"""

from __future__ import annotations

import hashlib
import hmac
import json
import math
import struct
import unicodedata
from collections import Counter
from pathlib import Path

# --------------------------------------------------------------------------- constants

VIEW_COUNT = 5
VIEW_TEXT, VIEW_STRUCT, VIEW_LAYOUT, VIEW_CODE, VIEW_OCR = 0, 1, 2, 3, 4
COMMON_DIM = 512
BLOCK = [(0, 256), (256, 64), (320, 64), (384, 64), (448, 64)]
BLOCK_DIMS = [dim for _, dim in BLOCK]
ALL_VIEWS = 0x1F
ACTIVE_VIEWS = 0x0F
FUSION_VERSION = "fusion.v1"
SIMILARITY_VERSION = "similarity.v2"
ENRICH_VERSION = "enrich.v1"
RELATED_VERSION = "related.v2"
SEMANTIC_ALT_VERSION = "semantic_alt.v1"
CHANNELS_VERSION = "channels.v1"
DEFAULT_PRIORS = [1000, 1000, 1000, 1000, 1000]
DEFAULT_BETA = [250, 250, 250, 250, 0]
KMAX_DEFAULT = 16
MAX_KMAX = 1024
RRF_K = 60
RELATED_WEIGHTS = [1000, 500, 300, 300, 300, 250]
CONTENT_KEY_DOMAIN = b"gorca.ck.v1"
NGRAM_DOMAIN = b"gorca.ngram.v1"
VIEW_VERSION = 1
TEXT_SCALAR_LIMIT = 4096
MODALITY_TAGS = {
    VIEW_TEXT: b"text/v1",
    VIEW_STRUCT: b"struct/v1",
    VIEW_LAYOUT: b"layout/v1",
    VIEW_CODE: b"code/v1",
    VIEW_OCR: b"ocr/v1",
}

CHANNELS_V1 = [
    {"view": "text", "primary": "speech", "primary_status": "served",
     "secondary": "braille", "secondary_status": "served",
     "note": "name/description/eligible leaf text"},
    {"view": "struct", "primary": "navigation", "primary_status": "served",
     "secondary": "braille", "secondary_status": "served",
     "note": "role/depth/children/flags, not direct content"},
    {"view": "layout", "primary": "layout", "primary_status": "unserved",
     "secondary": None, "secondary_status": None,
     "note": "residual visual/spatial requirement; layout channel unserved (u_layout=0)"},
    {"view": "code", "primary": "braille", "primary_status": "served",
     "secondary": "speech", "secondary_status": "served",
     "note": "code/math notation and operators favour braille; speech secondary"},
    {"view": "ocr", "primary": "speech", "primary_status": "future",
     "secondary": "braille", "secondary_status": "future",
     "note": "only with future verified OCR facts (0.8)"},
]

# Calibrated values (frozen in similarity.v2). Populated by `calibrate_all`; these defaults
# are overwritten with the measured table before emission.
CALIBRATED = {
    "text": (11111, 16),
    "struct": (11111, 16),
    "layout": (11111, 16),
    "code": (11111, 16),
    "fusion": (11111, 16),
}

# --------------------------------------------------------------------------- f32 helpers


def f32(x: float) -> float:
    """Round a Python float to IEEE-754 binary32 and return it as a Python float."""
    return struct.unpack("<f", struct.pack("<f", float(x)))[0]


def unit_f32(values) -> list[float]:
    """Canonical f64-norm unit normalisation of f32 values, stored as f32."""
    norm_sq = 0.0
    vals = [f32(x) for x in values]
    for x in vals:
        xf = float(x)
        norm_sq += xf * xf
    norm = math.sqrt(norm_sq)
    if norm == 0.0 or not math.isfinite(norm):
        return [0.0 for _ in vals]
    return [f32(float(x) / norm) for x in vals]


def canonical_cosine(a, b) -> float:
    an = unit_f32(a)
    bn = unit_f32(b)
    n = min(len(an), len(bn))
    total = f32(0.0)
    for i in range(n):
        total = f32(total + f32(an[i] * bn[i]))
    return total


def round_half_up_ratio(num: int, den: int) -> int:
    if den == 0:
        return 0
    return (2 * num + den) // (2 * den)


def q16_from_cos(c: float) -> int:
    c = max(-1.0, min(1.0, float(c)))
    x = max(c, 0.0) * 65535.0
    v = int(math.floor(x + 0.5))
    return max(0, min(65535, v))


def cos_q16(a, b) -> int:
    return q16_from_cos(canonical_cosine(a, b))


def edge_weight_milli(cos_q16_value: int) -> int:
    w = round_half_up_ratio(cos_q16_value * 1000, 65535)
    return max(1, min(1000, w))


def tau_q16_from_cos(c: float) -> int:
    return q16_from_cos(c)


# --------------------------------------------------------------------------- views / fusion


def normalized_viewset(mask: int, vectors: dict[int, list[float]]):
    """Validate + normalise a ViewSet; returns (mask, {view: unit f32 vector}) or None."""
    if mask == 0 or mask & ~ALL_VIEWS:
        return None
    out = {}
    for view in range(VIEW_COUNT):
        present = bool(mask & (1 << view))
        vec = vectors.get(view)
        if present != (vec is not None):
            return None
        if not present:
            continue
        if len(vec) != BLOCK_DIMS[view]:
            return None
        if not all(math.isfinite(x) for x in vec):
            return None
        norm_sq = 0.0
        for x in vec:
            xf = float(f32(x))
            norm_sq += xf * xf
        norm = math.sqrt(norm_sq)
        if norm == 0.0 or not math.isfinite(norm):
            return None
        out[view] = [f32(float(f32(x)) / norm) for x in vec]
    return (mask, out)


def view_weights(mask: int, priors) -> list[float] | None:
    if mask == 0 or mask & ~ALL_VIEWS:
        return None
    priors = list(priors)
    if len(priors) != VIEW_COUNT:
        return None
    total = 0
    for view in range(VIEW_COUNT):
        if mask & (1 << view):
            p = priors[view]
            if p < 1 or p > 1000:
                return None
            total += p
    if total <= 0:
        return None
    w = [0.0] * VIEW_COUNT
    for view in range(VIEW_COUNT):
        if mask & (1 << view):
            w[view] = float(priors[view]) / float(total)
    return w


def mask_ceiling(ma: int, mb: int, priors=DEFAULT_PRIORS) -> float | None:
    """ADR-0037 §3.4.1 maximum fused cosine between masks A,B (f64)."""
    if ma == 0 or ma & ~ALL_VIEWS or mb == 0 or mb & ~ALL_VIEWS:
        return None
    priors = list(priors)
    if len(priors) != VIEW_COUNT:
        return None
    pa = 0
    pb = 0
    for view in range(VIEW_COUNT):
        if ma & (1 << view):
            p = priors[view]
            if p < 1 or p > 1000:
                return None
            pa += p
        if mb & (1 << view):
            p = priors[view]
            if p < 1 or p > 1000:
                return None
            pb += p
    inter = ma & mb
    if inter == 0:
        return None
    denom = math.sqrt(float(pa) * float(pb))
    if denom == 0.0 or not math.isfinite(denom):
        return None
    total = 0.0
    for view in range(VIEW_COUNT):
        if inter & (1 << view):
            total += float(priors[view]) / denom
    return max(0.0, min(1.0, total))


def effective_tau_q16(tau_base: int, ma: int, mb: int, priors=DEFAULT_PRIORS) -> int | None:
    """ADR-0037 §3.4.1 mask-ceiling-scaled fused threshold (round half up)."""
    mcap = mask_ceiling(ma, mb, priors)
    if mcap is None:
        return None
    x = float(tau_base) * max(0.0, min(1.0, mcap))
    return max(0, min(65535, int(math.floor(x + 0.5))))


def fuse(viewset, priors=DEFAULT_PRIORS) -> list[float] | None:
    if viewset is None:
        return None
    mask, views = viewset
    w = view_weights(mask, priors)
    if w is None:
        return None
    temp = [0.0] * COMMON_DIM
    for view in range(VIEW_COUNT):
        if not (mask & (1 << view)):
            continue
        off, dim = BLOCK[view]
        scale = math.sqrt(w[view])
        v = views[view]
        for j in range(dim):
            temp[off + j] = scale * float(v[j])
    norm_sq = 0.0
    for x in temp:
        norm_sq += x * x
    norm = math.sqrt(norm_sq)
    if norm == 0.0 or not math.isfinite(norm):
        return None
    return [f32(x / norm) for x in temp]


def fused_cos_q16(a, b, priors=DEFAULT_PRIORS) -> int:
    if a is None or b is None:
        return 0
    ma, va = a
    mb, vb = b
    wa = view_weights(ma, priors)
    wb = view_weights(mb, priors)
    if wa is None or wb is None:
        return 0
    inter = ma & mb
    if inter == 0:
        return 0
    total = 0.0
    for view in range(VIEW_COUNT):
        if not (inter & (1 << view)):
            continue
        c_m = float(canonical_cosine(va[view], vb[view]))
        total += math.sqrt(wa[view] * wb[view]) * c_m
    return q16_from_cos(total)


# --------------------------------------------------------------------------- encoders


def lower_scalars(s: str) -> list[str]:
    s = unicodedata.normalize("NFC", s)
    out: list[str] = []
    for ch in s:
        for lc in ch.lower():
            out.append(lc)
    return out


def token_counts(input_str: str) -> Counter:
    counts: Counter = Counter()
    cur: list[str] = []
    def flush():
        if not cur:
            return
        word = "".join(cur)
        counts["u:" + word] += 1
        marked = "^" + word + "$"
        for i in range(len(marked) - 2):
            counts["g:" + marked[i:i + 3]] += 1
        cur.clear()
    for c in lower_scalars(input_str):
        if c.isalnum():
            cur.append(c)
        else:
            flush()
    flush()
    return counts


def code_tokens(input_str: str) -> list[str]:
    tokens: list[str] = []
    word: list[str] = []
    sym: list[str] = []

    def flush_word():
        if word:
            tokens.append("u:" + "".join(word))
            word.clear()

    def flush_sym():
        if sym:
            tokens.append("s:" + "".join(sym))
            sym.clear()

    for c in lower_scalars(input_str):
        if c.isalnum():
            flush_sym()
            word.append(c)
        elif c.isspace():
            flush_word()
            flush_sym()
        else:
            flush_word()
            sym.append(c)
            if len(sym) == 8:
                flush_sym()
    flush_word()
    flush_sym()
    return tokens


def code_token_counts(input_str: str) -> Counter:
    return Counter(code_tokens(input_str))


def layout_tokens(role: int, flags: int, depth: int, children: int, bounds) -> str:
    depth_bucket = {0: "0", 1: "1", 2: "2", 3: "3"}.get(depth, "4+")
    if children == 0:
        cb = "0"
    elif children == 1:
        cb = "1"
    elif children <= 3:
        cb = "2-3"
    elif children <= 7:
        cb = "4-7"
    else:
        cb = "8+"
    # Selected flag bits: 7,8,9,11,12,14 -> bits 0..5.
    selected = 0
    for dst, src in enumerate((7, 8, 9, 11, 12, 14)):
        if flags & (1 << src):
            selected |= 1 << dst
    if bounds is None:
        bclass = "absent"
        size_bucket = "0"
    else:
        _, _, w, h = bounds
        if w <= 0 or h <= 0:
            bclass = "degenerate"
        elif 4 * w >= 3 * h and 3 * w <= 4 * h:
            bclass = "square"
        elif 3 * w > 4 * h:
            bclass = "wide"
        else:
            bclass = "tall"
        m = max(w, h)
        if m <= 0:
            size_bucket = "0"
        elif m <= 8:
            size_bucket = "1..=8"
        elif m <= 32:
            size_bucket = "9..=32"
        elif m <= 128:
            size_bucket = "33..=128"
        else:
            size_bucket = ">128"
    return (
        f"role:{role} depth:{depth_bucket} children:{cb} flags:{selected} "
        f"bounds:{bclass} size:{size_bucket}"
    )


def keyed_hash(key: bytes, domain: bytes, parts: list[bytes]) -> bytes:
    return hmac.new(key, domain + b"".join(parts), hashlib.sha256).digest()


def encode_bucket_counts(key: bytes, counts: Counter, dim: int) -> list[float] | None:
    if not counts:
        return None
    buckets = [0] * dim
    for token, tf in sorted(counts.items()):
        digest = keyed_hash(key, NGRAM_DOMAIN, [token.encode("utf-8")])
        h = int.from_bytes(digest[:8], "little")
        bucket = h % dim
        weight = 1 + (tf.bit_length() - 1)
        if ((h >> 63) & 1) == 0:
            buckets[bucket] += weight
        else:
            buckets[bucket] -= weight
    sum_sq = 0.0
    for b in buckets:
        bf = float(b)
        sum_sq += bf * bf
    if sum_sq == 0.0:
        return None
    norm = math.sqrt(sum_sq)
    return [f32(float(b) / norm) for b in buckets]


def encode_text_struct(key: bytes, kind: str, input_str: str) -> list[float] | None:
    dim = 256 if kind == "text" else 64
    return encode_bucket_counts(key, token_counts(input_str), dim)


def encode_layout(key: bytes, features: dict) -> list[float] | None:
    tokens = layout_tokens(
        features["role"],
        features["flags"],
        features["depth"],
        features["children"],
        features.get("bounds"),
    )
    return encode_bucket_counts(key, token_counts(tokens), 64)


def encode_code(key: bytes, input_str: str) -> list[float] | None:
    return encode_bucket_counts(key, code_token_counts(input_str), 64)


def content_key(key: bytes, view: int, normalised: str) -> str:
    digest = keyed_hash(
        key,
        CONTENT_KEY_DOMAIN,
        [MODALITY_TAGS[view], bytes([VIEW_VERSION]), normalised.encode("utf-8")],
    )
    return digest[:16].hex()


# --------------------------------------------------------------------------- similarity / graph


def space_name(space: tuple) -> str:
    kind, value = space
    if kind == "view":
        return ["text", "struct", "layout", "code", "ocr"][value]
    return "fusion"


def space_cos_q16(space: tuple, a, b) -> tuple[int, int]:
    """Returns (cos_q16, views_mask)."""
    kind, value = space
    if a is None or b is None:
        return (0, 0)
    ma, va = a
    mb, vb = b
    if kind == "fusion":
        inter = ma & mb
        return (fused_cos_q16(a, b), inter)
    view = value
    if not (ma & (1 << view)) or not (mb & (1 << view)):
        return (0, 0)
    return (cos_q16(va[view], vb[view]), 1 << view)


def pair_scores_for_space(views, space):
    """All unordered pair similarities above zero: (i, j, cos_q16, views_mask, mask_i, mask_j)."""
    out = []
    n = len(views)
    for i in range(n):
        if views[i] is None:
            continue
        for j in range(i + 1, n):
            if views[j] is None:
                continue
            c, mask = space_cos_q16(space, views[i], views[j])
            if c > 0:
                out.append((i, j, c, mask, views[i][0], views[j][0]))
    return out


def build_graph_from_scores(n, scores, tau_q16: int, kmax: int, mode="directed",
                            dup_pairs=None, present=None, space=None,
                            priors=DEFAULT_PRIORS):
    if kmax < 1 or kmax > MAX_KMAX:
        return None
    dup_pairs = dup_pairs or set()
    if present is None:
        present = set(range(n))
    adj = {i: [] for i in present}
    for i, j, c, mask, ma, mb in scores:
        if space is not None and space[0] == "fusion":
            eff = effective_tau_q16(tau_q16, ma, mb, priors)
            if eff is None or c < eff:
                continue
        elif c < tau_q16:
            continue
        if (i, j) in dup_pairs or (j, i) in dup_pairs:
            continue
        if i in adj and j in adj:
            adj[i].append((c, j, mask))
            adj[j].append((c, i, mask))
    directed = {}
    for i in present:
        adj[i].sort(key=lambda t: (-t[0], t[1]))
        for c, j, mask in adj[i][:kmax]:
            directed[(i, j)] = (c, mask)
    if mode == "directed":
        selected = directed
    elif mode == "union":
        selected = {}
        for (i, j), payload in directed.items():
            selected[(i, j)] = payload
            selected[(j, i)] = payload
    elif mode == "mutual":
        selected = {}
        for (i, j), payload in directed.items():
            if (j, i) in directed:
                selected[(i, j)] = payload
    else:
        return None
    edges = []
    for (i, j), (c, mask) in selected.items():
        edges.append({
            "from": i,
            "to": j,
            "cos_q16": c,
            "weight_milli": edge_weight_milli(c),
            "views_mask": mask,
        })
    edges.sort(key=lambda e: (e["from"], e["to"], e["views_mask"]))
    return edges


def build_graph(views, space, tau_q16: int, kmax: int, mode="directed", dup_pairs=None):
    """Builds the content graph; `views` is a list of ViewSet or None."""
    scores = pair_scores_for_space(views, space)
    present = {i for i, v in enumerate(views) if v is not None}
    return build_graph_from_scores(
        len(views), scores, tau_q16, kmax, mode, dup_pairs, present, space
    )


def calibration_stats(views, space, scores, tau_q16: int, kmax: int, label_pairs):
    present = [i for i, v in enumerate(views) if v is not None]
    edges = build_graph_from_scores(
        len(views), scores, tau_q16, kmax, "directed", None, set(present), space
    ) or []
    n = len(present)
    out_deg = Counter()
    for e in edges:
        out_deg[e["from"]] += 1
    degrees = sorted(out_deg.get(i, 0) for i in present)
    isolated = sum(1 for d in degrees if d == 0)
    max_edges = n * (n - 1) if n > 1 else 0
    density_milli = round_half_up_ratio(len(edges) * 1000, max_edges) if max_edges else 0
    def pct(xs, p):
        if not xs:
            return 0
        idx = min(len(xs) - 1, int(math.ceil(p * len(xs))) - 1)
        return xs[max(0, idx)]
    labels = set(label_pairs)
    hit = sum(1 for e in edges if (e["from"], e["to"]) in labels or (e["to"], e["from"]) in labels)
    precision_milli = round_half_up_ratio(hit * 1000, len(edges)) if edges else 0
    covered = set((e["from"], e["to"]) for e in edges) | set((e["to"], e["from"]) for e in edges)
    recall_hits = sum(1 for (i, j) in labels if (i, j) in covered or (j, i) in covered)
    recall_milli = round_half_up_ratio(recall_hits * 1000, len(labels)) if labels else 0
    k_top = max(1, math.ceil(0.01 * max(1, n)))
    top_deg = sum(sorted(degrees, reverse=True)[:k_top])
    hub_milli = round_half_up_ratio(top_deg * 1000, len(edges)) if edges else 0
    f1_milli = (
        round_half_up_ratio(2 * precision_milli * recall_milli, precision_milli + recall_milli)
        if (precision_milli + recall_milli) > 0 else 0
    )
    return {
        "space": space_name(space),
        "tau_q16": tau_q16,
        "kmax": kmax,
        "edges": len(edges),
        "density_milli": density_milli,
        "isolated": isolated,
        "nodes": n,
        "degree_median": pct(degrees, 0.5),
        "degree_p95": pct(degrees, 0.95),
        "degree_max": max(degrees) if degrees else 0,
        "hub_concentration_milli": hub_milli,
        "edge_precision_milli": precision_milli,
        "edge_recall_milli": recall_milli,
        "edge_f1_milli": f1_milli,
    }


# Base ADR-0037 §3.4 grid plus an extended tail: the structural/layout/code views encode
# short token strings whose cross-cluster cosine baseline is ~0.6-0.9, so the base grid alone
# hits its upper boundary. The extended tail is measured on the same fixture and frozen.
TAU_GRID_COS = [
    0.15, 0.20, 0.25, 0.30, 0.35, 0.40, 0.45, 0.50, 0.55, 0.60,
    0.65, 0.70, 0.75, 0.80, 0.85, 0.90, 0.95,
]
KMAX_GRID = [8, 16, 32, 50]


def calibrate_space(views, space, label_pairs):
    scores = pair_scores_for_space(views, space)
    rows = []
    for c in TAU_GRID_COS:
        tau = tau_q16_from_cos(c)
        for kmax in KMAX_GRID:
            rows.append(calibration_stats(views, space, scores, tau, kmax, label_pairs))
    cands = [r for r in rows if r["kmax"] == KMAX_DEFAULT]
    best = max(cands, key=lambda r: (r["edge_f1_milli"], r["edge_precision_milli"], r["tau_q16"], r["edges"]))
    return best, rows


# --------------------------------------------------------------------------- semantic alternative


def semantic_content_similar(query_index, views, eligible, phi_q16, table,
                             priors=DEFAULT_PRIORS, beta_milli=DEFAULT_BETA, tau_base=None):
    """Direct one-content-hop ContentSimilar scan for an Uncovered source (ADR-0037 §3.7)."""
    if not (0 <= query_index < len(views)) or views[query_index] is None:
        return None
    calibrated = table.get("fusion")
    if calibrated is None:
        return None  # uncalibrated fused space: fail closed, no guessed threshold
    if tau_base is None:
        tau_base = calibrated[0]
    kmax = calibrated[1]
    query = views[query_index]
    qmask = query[0]
    admitted = []
    for i, v in enumerate(views):
        if i == query_index or v is None or not eligible(i):
            continue
        eff = effective_tau_q16(tau_base, qmask, v[0], priors)
        if eff is None:
            continue
        c = fused_cos_q16(query, v, priors)
        if c >= eff:
            admitted.append((i, c, phi_q16(i)))
    if not admitted:
        return None
    admitted.sort(key=lambda t: (-t[1], t[0]))
    inferred_mask = 0
    q_aug = None
    fused_q = fuse(query, priors)
    if fused_q is not None:
        refs = [(i, views[i], c) for i, c, _ in admitted[:kmax]]
        if refs:
            enriched = enrich(query_index, query, fused_q, refs, beta_milli, 1)
            if enriched is None:
                return None
            inferred_mask = enriched["inferred_mask"]
            if inferred_mask != 0:
                q_aug = enriched["vector"]

    def better(cand, cur):
        return (cand[1], cand[2], -cand[0]) > (cur[1], cur[2], -cur[0])

    if q_aug is not None:
        best = None
        for i, v in enumerate(views):
            if i == query_index or v is None or not eligible(i):
                continue
            eff = effective_tau_q16(tau_base, qmask, v[0], priors)
            if eff is None:
                continue
            cf = fuse(v, priors)
            if cf is None:
                continue
            c = cos_q16(q_aug, cf)
            if c < eff:
                continue
            cand = (i, c, phi_q16(i))
            if best is None or better(cand, best):
                best = cand
        if best is None:
            return None
    else:
        best = admitted[0]
        for cand in admitted[1:]:
            if better(cand, best):
                best = cand
    return {
        "target": best[0],
        "kind": "content_similar",
        "hops": 1,
        "score_q16": best[1],
        "inferred_mask": inferred_mask,
    }


# --------------------------------------------------------------------------- enrichment


def enrich(query_index: int, query, fused_q, neighbours, beta_milli, max_hops=1):
    """Closed-form one-step enrichment. `neighbours` items: (index, viewset, cos_q16)."""
    if max_hops != 1:
        return None
    mask, views = query
    if any(b > 1000 for b in beta_milli) or len(beta_milli) != VIEW_COUNT:
        return None
    inferred_mask = 0
    h_hats: dict[int, list[float]] = {}
    for view in range(VIEW_COUNT):
        if mask & (1 << view):
            continue
        beta = beta_milli[view]
        if beta <= 0:
            continue
        selected = []
        for idx, nviews, c in neighbours:
            if idx == query_index or nviews is None:
                continue
            nm, nv = nviews
            if not (nm & (1 << view)):
                continue
            if c <= 0:
                continue
            selected.append((idx, nv[view], c))
        if not selected:
            continue
        sum_a = 0.0
        for _, _, c in selected:
            sum_a += float(c)
        if sum_a <= 0.0:
            continue
        dim = BLOCK_DIMS[view]
        hhat = [0.0] * dim
        for _, vec, c in selected:
            alpha = float(c) / sum_a
            for j in range(dim):
                hhat[j] += alpha * float(vec[j])
        # A view is inferred only if the accumulated direction is non-zero/finite.
        norm_sq = 0.0
        for x in hhat:
            norm_sq += x * x
        if norm_sq <= 0.0 or not math.isfinite(norm_sq):
            continue
        inferred_mask |= 1 << view
        h_hats[view] = hhat
    if inferred_mask == 0:
        return {
            "inferred_mask": 0,
            "vector": [f32(x) for x in fused_q],
            "inferred_vectors": [None] * VIEW_COUNT,
        }
    res = [float(f32(x)) for x in fused_q]
    for view, hhat in h_hats.items():
        off, dim = BLOCK[view]
        coef = float(beta_milli[view]) / 1000.0
        for j in range(dim):
            res[off + j] += coef * hhat[j]
    norm_sq = 0.0
    for x in res:
        norm_sq += x * x
    norm = math.sqrt(norm_sq)
    if norm == 0.0 or not math.isfinite(norm):
        return None
    out = [f32(x / norm) for x in res]
    inferred_vectors = [None] * VIEW_COUNT
    for view, hhat in h_hats.items():
        inferred_vectors[view] = unit_f32([f32(x) for x in hhat])
    return {
        "inferred_mask": inferred_mask,
        "vector": out,
        "inferred_vectors": inferred_vectors,
    }


# --------------------------------------------------------------------------- degraded ranking


def rank_related_v2(
    query, query_index, candidates, excluded, graph_order, table, priors=DEFAULT_PRIORS,
    beta_milli=DEFAULT_BETA, rrf_k=RRF_K, weights_milli=RELATED_WEIGHTS, partial=False,
    return_trace=False,
):
    """Asymmetric degraded-query Related v2 ranking. Returns a dict or None on empty query."""
    if query is None:
        return None
    qmask, qviews = query
    if qmask == 0:
        return None
    n = len(candidates)
    allowed = [
        i for i in range(n)
        if i != query_index and candidates[i] is not None and i not in excluded
    ]
    allowed_set = set(allowed)
    calibrated = table.get("fusion")
    neighbours = []
    inferred_mask = 0
    inferred_vectors = [None] * VIEW_COUNT
    q_aug = None
    if calibrated is not None:
        tau, kmax = calibrated
        scored = []
        for i in allowed:
            eff = effective_tau_q16(tau, qmask, candidates[i][0], priors)
            if eff is None:
                continue
            c = fused_cos_q16(query, candidates[i], priors)
            if c >= eff:
                scored.append((c, i))
        scored.sort(key=lambda t: (-t[0], t[1]))
        scored = scored[:kmax]
        neighbours = [(i, candidates[i], c) for c, i in scored]
        fused_q = fuse(query, priors)
        if neighbours and fused_q is not None:
            enriched = enrich(query_index, query, fused_q, neighbours, beta_milli, 1)
            if enriched is None:
                return None
            inferred_mask = enriched["inferred_mask"]
            inferred_vectors = enriched["inferred_vectors"]
            if inferred_mask != 0:
                q_aug = enriched["vector"]
    # Lists: fused, text, struct, layout, code, graph.
    lists: list[list[int]] = []
    list_names: list[str] = []
    if q_aug is not None:
        scored = []
        for i in allowed:
            cf = fuse(candidates[i], priors)
            if cf is None:
                continue
            scored.append((cos_q16(q_aug, cf), i))
        scored.sort(key=lambda t: (-t[0], t[1]))
        lists.append([i for _, i in scored])
        list_names.append("fused")
    else:
        scored = []
        for i in allowed:
            scored.append((fused_cos_q16(query, candidates[i], priors), i))
        scored.sort(key=lambda t: (-t[0], t[1]))
        lists.append([i for _, i in scored])
        list_names.append("fused")
    for view in (VIEW_TEXT, VIEW_STRUCT, VIEW_LAYOUT, VIEW_CODE):
        qvec = qviews[view] if (qmask & (1 << view)) else inferred_vectors[view]
        if qvec is None:
            continue
        scored = []
        for i in allowed:
            c = candidates[i]
            if c is None or not (c[0] & (1 << view)):
                continue
            score = canonical_cosine(qvec, c[1][view])
            scored.append((score, i))
        scored.sort(key=lambda t: (-t[0], t[1]))
        lists.append([i for _, i in scored])
        list_names.append(["text", "struct", "layout", "code"][view])
    graph_list = []
    seen = set()
    for i in graph_order:
        if i in allowed_set and i not in seen:
            graph_list.append(i)
            seen.add(i)
    if graph_list:
        lists.append(graph_list)
        list_names.append("graph")
    # Weighted RRF, fixed list order.
    list_keys = ["fused", "text", "struct", "layout", "code", "graph"]
    # The list order above is fused, then present per-view lists in view order, then graph;
    # weights index accordingly.
    weights = []
    weights.append(weights_milli[0])
    for view in (VIEW_TEXT, VIEW_STRUCT, VIEW_LAYOUT, VIEW_CODE):
        qvec = qviews[view] if (qmask & (1 << view)) else inferred_vectors[view]
        if qvec is not None:
            weights.append(weights_milli[1 + view])
    if graph_list:
        weights.append(weights_milli[5])
    scores: dict[int, float] = {}
    for w, ranking in zip(weights, lists):
        for rank, idx in enumerate(ranking, start=1):
            scores[idx] = scores.get(idx, 0.0) + (float(w) / 1000.0) / float(rrf_k + rank)
    ordered = sorted(scores.items(), key=lambda kv: (-kv[1], kv[0]))
    result = {
        "indices": [i for i, _ in ordered],
        "inferred_mask": inferred_mask,
        "partial": partial,
        "params_version": RELATED_VERSION,
    }
    if return_trace:
        thresholds = [None] * 32
        if calibrated is not None:
            tau = calibrated[0]
            thresholds = [effective_tau_q16(tau, qmask, mask, priors) for mask in range(32)]
        result["trace"] = {
            "query_mask": qmask,
            "weights": view_weights(qmask, priors),
            "calibrated": calibrated,
            "thresholds": thresholds,
            "neighbours": [[i, c] for i, _, c in neighbours],
            "inferred_mask": inferred_mask,
            "lists": [
                {"name": name, "weight_milli": w, "indices": idxs}
                for name, w, idxs in zip(list_names, weights, lists)
            ],
        }
    return result


# --------------------------------------------------------------------------- IR metrics


def mrr_at_k(ranked, relevant, k):
    rel = set(relevant)
    for rank, idx in enumerate(ranked[:k], start=1):
        if idx in rel:
            return 1.0 / rank
    return 0.0


def precision_at_k(ranked, relevant, k):
    if k <= 0:
        return 0.0
    rel = set(relevant)
    hits = sum(1 for idx in ranked[:k] if idx in rel)
    return hits / k


def recall_at_k(ranked, relevant, k):
    rel = set(relevant)
    if not rel:
        return 0.0
    hits = sum(1 for idx in ranked[:k] if idx in rel)
    return hits / len(rel)


def ndcg_at_k(ranked, relevant, k):
    if k <= 0:
        return 0.0
    rel = set(relevant)
    dcg = 0.0
    for rank, idx in enumerate(ranked[:k], start=1):
        if idx in rel:
            dcg += 1.0 / math.log2(rank + 1)
    ideal = sum(1.0 / math.log2(r + 1) for r in range(1, min(k, len(rel)) + 1))
    return dcg / ideal if ideal > 0 else 0.0


def average_precision(ranked, relevant):
    rel = set(relevant)
    if not rel:
        return 0.0
    hits = 0
    total = 0.0
    for rank, idx in enumerate(ranked, start=1):
        if idx in rel:
            hits += 1
            total += hits / rank
    return total / len(rel)


def diversity_at_k(labels, k):
    if k <= 0:
        return 0.0
    return len(set(list(labels)[:k])) / float(k)


def one_nn_accuracy(predicted, truth):
    n = min(len(predicted), len(truth))
    if n == 0:
        return 0.0
    return sum(1 for a, b in zip(predicted[:n], truth[:n]) if a == b) / float(n)


def cross_modal_f1(ranked, relevant, k):
    p = precision_at_k(ranked, relevant, k)
    r = recall_at_k(ranked, relevant, k)
    if p + r == 0.0:
        return 0.0
    return 2.0 * p * r / (p + r)


def recovery_cosine(reconstructed, truth):
    if not reconstructed or len(reconstructed) != len(truth):
        return None
    return float(canonical_cosine(reconstructed, truth))


def loss_cls(logits, labels):
    if not logits or len(logits) != len(labels):
        return None
    total = 0.0
    for row, label in zip(logits, labels):
        if not row or label < 0 or label >= len(row):
            return None
        if not all(math.isfinite(x) for x in row):
            return None
        m = max(row)
        sum_exp = sum(math.exp(x - m) for x in row)
        if sum_exp <= 0.0 or not math.isfinite(sum_exp):
            return None
        total += m + math.log(sum_exp) - float(row[label])
    return total / float(len(logits))


def loss_con(query, positive, negatives, temperature):
    if not math.isfinite(temperature) or temperature <= 0.0:
        return None
    if not query or len(positive) != len(query) or any(len(n) != len(query) for n in negatives):
        return None
    pos = float(canonical_cosine(query, positive)) / temperature
    negs = [float(canonical_cosine(query, n)) / temperature for n in negatives]
    if math.isfinite(pos) and any(not math.isfinite(s) for s in negs):
        return None
    m = max([pos] + negs)
    total = math.exp(pos - m) + sum(math.exp(s - m) for s in negs)
    if total <= 0.0 or not math.isfinite(total):
        return None
    return m + math.log(total) - pos


def combined_loss(loss_cls_value, loss_mask_value, loss_con_value):
    if not (math.isfinite(loss_cls_value) and math.isfinite(loss_mask_value)
            and math.isfinite(loss_con_value)):
        return None
    return 1.0 * loss_cls_value + 0.5 * loss_mask_value + 0.3 * loss_con_value


def label_leak_diagnostic(views, labels, test_nodes, table, priors=DEFAULT_PRIORS):
    calibrated = table.get("fusion")
    if calibrated is None:
        return None
    tau, kmax = calibrated
    edges = build_graph(views, ("fusion", 0), tau, kmax, "directed") or []
    n = len(views)
    semantic = [set() for _ in range(n)]
    for e in edges:
        u, v = e["from"], e["to"]
        if u < n and v < n and u != v:
            semantic[u].add(v)
            semantic[v].add(u)
    semantic_neighbours = [sorted(s) for s in semantic]
    groups = {}
    all_labelled = []
    for i, label in enumerate(labels):
        if label is not None:
            groups.setdefault(label, []).append(i)
            all_labelled.append(i)
    topic_neighbours = [[] for _ in range(n)]
    for i, label in enumerate(labels):
        if label is not None:
            topic_neighbours[i] = [m for m in groups[label] if m != i]
    unique_tests = sorted({t for t in test_nodes if 0 <= t < n and labels[t] is not None})
    train = {n_ for n_ in all_labelled if n_ not in unique_tests}

    def label_vote(votes):
        counts = {}
        for label in votes:
            counts[label] = counts.get(label, 0) + 1
        best = None
        for label in sorted(counts):
            if best is None or counts[label] > best[1]:
                best = (label, counts[label])
        return None if best is None else best[0]

    def nearest_labelled(node, candidates):
        q = views[node]
        if q is None:
            return None
        best = None
        for cand in candidates:
            if cand == node or views[cand] is None or labels[cand] is None:
                continue
            score = fused_cos_q16(q, views[cand], priors)
            if best is None or score > best[0]:
                best = (score, cand)
        return None if best is None else labels[best[1]]

    def predict(node, use_semantic, use_topic, train_only):
        votes = []
        if use_semantic:
            for nb in semantic_neighbours[node]:
                if train_only and nb not in train:
                    continue
                if labels[nb] is not None:
                    votes.append(labels[nb])
        if use_topic and (not train_only or node in train):
            for nb in topic_neighbours[node]:
                if train_only and nb not in train:
                    continue
                if labels[nb] is not None:
                    votes.append(labels[nb])
        label = label_vote(votes)
        if label is not None:
            return label
        cands = [x for x in all_labelled if x in train] if train_only else all_labelled
        return nearest_labelled(node, cands)

    def arm(use_semantic, use_topic, train_only):
        correct = 0
        for node in unique_tests:
            if predict(node, use_semantic, use_topic, train_only) == labels[node]:
                correct += 1
        total = len(unique_tests)
        accuracy = 0.0 if total == 0 else correct / float(total)
        return {"accuracy": accuracy, "correct": correct, "total": total}

    sem_ind = arm(True, False, True)
    plus_ind = arm(True, True, True)
    sem_trans = arm(True, False, False)
    plus_trans = arm(True, True, False)
    topic_trans = arm(False, True, False)
    inductive_delta = plus_ind["accuracy"] - sem_ind["accuracy"]
    transductive_delta = plus_trans["accuracy"] - sem_ind["accuracy"]
    return {
        "semantic_only_inductive": sem_ind,
        "plus_topic_inductive": plus_ind,
        "semantic_only_transductive": sem_trans,
        "plus_topic_transductive": plus_trans,
        "topic_only_transductive": topic_trans,
        "inductive_delta": inductive_delta,
        "transductive_delta": transductive_delta,
        "leakage_flagged": (inductive_delta > 0.0 or transductive_delta > 0.0
                            or topic_trans["accuracy"] > sem_ind["accuracy"]),
    }


# --------------------------------------------------------------------------- fixed-matrix references


def eq2_1_fixed_projection(vector, matrix, bias=None):
    """Eq. (2.1) fixed projection `u = W e + b` (row-major fixed matrix, f64 accumulation)."""
    if not vector or not matrix:
        return None
    cols = len(vector)
    if any(len(row) != cols for row in matrix):
        return None
    if bias is not None and len(bias) != len(matrix):
        return None
    if not all(math.isfinite(float(x)) for x in vector):
        return None
    if any(not math.isfinite(float(x)) for row in matrix for x in row):
        return None
    if bias is not None and any(not math.isfinite(float(x)) for x in bias):
        return None
    out = []
    for i, row in enumerate(matrix):
        total = 0.0
        for j in range(cols):
            total += float(row[j]) * float(vector[j])
        if bias is not None:
            total += float(bias[i])
        out.append(f32(total))
    return out


def eq2_2_masked_softmax(logits, mask):
    """Eq. (2.2) explicit-mask softmax over present views (no finite shift; empty -> None)."""
    if mask == 0 or mask & ~ALL_VIEWS or len(logits) != VIEW_COUNT:
        return None
    present = [m for m in range(VIEW_COUNT) if mask & (1 << m)]
    vals = [float(logits[m]) for m in present]
    if any(not math.isfinite(v) for v in vals):
        return None
    hi = max(vals)
    exps = [math.exp(v - hi) for v in vals]
    den = sum(exps)
    if den <= 0.0 or not math.isfinite(den):
        return None
    weights = [0.0] * VIEW_COUNT
    for m, e in zip(present, exps):
        weights[m] = e / den
    return weights


def eq3_2_fixed_matrix_attention(vector, neighbours, weights, beta_milli,
                                 matrix=None, residual=True):
    """Eqs. (3.1)-(3.3) fixed-matrix one-step attention update.

    `neighbours` are vectors (fixed matrix `W_m`, identity when omitted), `weights` are
    explicit non-negative attention weights renormalised in fixed order; `beta_milli` is the
    modality weight. Residual augmentation is `unit_f32(q + (beta/1000) * W h_hat)`.
    """
    if not vector or len(neighbours) != len(weights) or beta_milli > 1000:
        return None
    if any(w < 0.0 or not math.isfinite(float(w)) for w in weights):
        return None
    total_w = sum(float(w) for w in weights)
    if total_w <= 0.0:
        return None
    dim = len(vector)
    projected = []
    for nb in neighbours:
        if len(nb) != dim:
            return None
        if matrix is None:
            projected.append([float(x) for x in nb])
        else:
            p = eq2_1_fixed_projection(nb, matrix)
            if p is None:
                return None
            projected.append([float(x) for x in p])
    hhat = [0.0] * dim
    for w, proj in zip(weights, projected):
        alpha = float(w) / total_w
        for j in range(dim):
            hhat[j] += alpha * proj[j]
    coef = float(beta_milli) / 1000.0
    if residual:
        vec = [float(f32(x)) + coef * hhat[j] for j, x in enumerate(vector)]
    else:
        vec = [coef * hhat[j] for j in range(dim)]
    norm_sq = 0.0
    for x in vec:
        norm_sq += x * x
    norm = math.sqrt(norm_sq)
    if norm == 0.0 or not math.isfinite(norm):
        return None
    return [f32(x / norm) for x in vec]


# --------------------------------------------------------------------------- calibration corpus


def load_text_corpus():
    path = Path(__file__).resolve().parents[3] / "crates/gorca-testkit/fixtures/related_quality.json"
    data = json.loads(path.read_text(encoding="utf-8"))
    return data


def synthetic_nodes():
    """Deterministic 168-node multimodal calibration corpus (12 clusters, sizes 3..32).

    Cluster sizes vary so the kmax=16 degree cap does not saturate uniformly; metadata is
    cluster-aligned with small within-cluster variation so every view has an interior optimum
    over the tau grid.
    """
    cluster_sizes = [3, 4, 5, 6, 8, 10, 12, 16, 20, 24, 28, 32]
    roles = [49, 23, 66, 28, 51, 81, 75, 17, 41, 12, 39, 9]
    topics = ["security", "printer", "weather", "backup", "garden", "train",
              "network", "calendar", "music", "files", "settings", "terminal"]
    shapes = [
        (120, 40),   # wide
        (120, 120),  # square
        (40, 120),   # tall
        (80, 60),    # square-ish
        (64, 64),    # square
    ]
    sizes = [6, 20, 60, 200]
    nodes = []
    for cluster, count in enumerate(cluster_sizes):
        role = roles[cluster]
        topic = topics[cluster]
        shape_w, shape_h = shapes[cluster % len(shapes)]
        max_dim = sizes[cluster % len(sizes)]
        if shape_w >= shape_h:
            w = max_dim
            h = max(1, int(round(max_dim * shape_h / shape_w)))
        else:
            h = max_dim
            w = max(1, int(round(max_dim * shape_w / shape_h)))
        depth_base = cluster % 3
        child_base = [0, 1, 2, 4, 8][cluster % 5]
        for k in range(count):
            flags = ((cluster + (k % 2)) % 4) << 7
            if role == 12:
                flags |= 1 << 12
            depth = depth_base
            if child_base == 0:
                children = 0
            elif child_base == 1:
                children = 1
            elif child_base == 2:
                children = 2 + (k % 2)
            elif child_base == 4:
                children = 4 + (k % 4)
            else:
                children = 8 + (k % 4)
            bounds = None
            if cluster % 6 != 5:
                jitter = k % 3
                bounds = [10 + cluster, 20 + k, max(1, w + jitter), max(1, h + jitter)]
            text = (
                f"{topic} section{cluster} note{k % 4} describes {topic} workflow "
                f"step {k % 5} for group{cluster % 7} with {'detailed' if k % 2 == 0 else 'brief'} guidance"
            )
            code = None
            if role == 12:
                code = (
                    f"fn {topic}_{cluster}_handler_{k % 4}(input: &str) -> Result<{k % 3}, Error> {{ "
                    f"let value = input.parse()?; if value <= {k % 5} {{ return Ok(value); }} "
                    f"Err(Error::new(\"bad_{topic}\")) }}"
                )
            elif role == 39:
                code = (
                    f"x_{cluster}^{k % 4 + 2} + y_{cluster}^{k % 4 + 2} = r_{cluster}^2; "
                    f"sum_{{i=1}}^{{{k % 3 + 1}}} i / {cluster + 1} = limit_{cluster}"
                )
            nodes.append({
                "cluster": cluster,
                "role": role,
                "flags": flags,
                "depth": depth,
                "children": children,
                "bounds": bounds,
                "app_class": cluster + 1,
                "text": text,
                "code": code,
            })
    return nodes


def cluster_label_pairs(indices, nodes):
    pairs = []
    idx = sorted(indices)
    for a in range(len(idx)):
        for b in range(a + 1, len(idx)):
            if nodes[idx[a]]["cluster"] == nodes[idx[b]]["cluster"]:
                pairs.append((idx[a], idx[b]))
    return pairs


# --------------------------------------------------------------------------- goldens


def build_viewset(mask, vecs_by_view):
    return normalized_viewset(mask, {int(k): v for k, v in vecs_by_view.items()})


def golden_views(mask, vecs_by_view):
    return {
        "mask": mask,
        "views": {str(k): list(v) for k, v in sorted(vecs_by_view.items())},
    }


def main():
    fixture = load_text_corpus()
    key = bytes.fromhex(fixture["session_key"])
    blocks = fixture["blocks"]
    assert len(blocks) == 60
    text_vectors = [encode_text_struct(key, "text", b["text"]) for b in blocks]
    text_viewsets = [(1 << VIEW_TEXT, {VIEW_TEXT: v}) for v in text_vectors]
    # Labels: same cluster prefix (en-security etc.) and same language.
    cluster_of = {i: blocks[i]["id"].rsplit("-", 1)[0] for i in range(60)}
    text_label_pairs = []
    for i in range(60):
        for j in range(i + 1, 60):
            if cluster_of[i] == cluster_of[j]:
                text_label_pairs.append((i, j))
    text_best, text_rows = calibrate_space(text_viewsets, ("view", VIEW_TEXT), text_label_pairs)

    # Multimodal synthetic corpus.
    nodes = synthetic_nodes()
    views_by_space = {
        "text": [],
        "struct": [],
        "layout": [],
        "code": [],
        "fusion": [],
        "fusion_views": [],
        "code_indices": [],
    }
    for i, n in enumerate(nodes):
        text_v = encode_text_struct(key, "text", n["text"])
        struct_tokens = (
            f"role:{n['role']} depth:{ {0:'0',1:'1',2:'2',3:'3'}.get(n['depth'],'4+') } "
            f"children:{ {0:'0',1:'1'}.get(n['children'], '2-3' if n['children']<=3 else '4-7' if n['children']<=7 else '8+') } "
            f"flags:{sum(1 << d for d, s in enumerate((7,8,9,11,12,14)) if n['flags'] & (1<<s))} "
            f"app_class:{n['app_class']}"
        )
        struct_v = encode_text_struct(key, "struct", struct_tokens)
        layout_v = encode_layout(key, n)
        code_v = encode_code(key, n["code"]) if n["code"] is not None else None
        # Text viewset.
        tv = (1 << VIEW_TEXT, {VIEW_TEXT: text_v})
        views_by_space["text"].append(tv)
        sv = (1 << VIEW_STRUCT, {VIEW_STRUCT: struct_v})
        views_by_space["struct"].append(sv)
        lv = (1 << VIEW_LAYOUT, {VIEW_LAYOUT: layout_v})
        views_by_space["layout"].append(lv)
        if code_v is not None:
            cv = (1 << VIEW_CODE, {VIEW_CODE: code_v})
            views_by_space["code"].append(cv)
            views_by_space["code_indices"].append(i)
        else:
            views_by_space["code"].append(None)
        vecs = {VIEW_TEXT: text_v, VIEW_STRUCT: struct_v, VIEW_LAYOUT: layout_v}
        mask = (1 << VIEW_TEXT) | (1 << VIEW_STRUCT) | (1 << VIEW_LAYOUT)
        if code_v is not None:
            vecs[VIEW_CODE] = code_v
            mask |= 1 << VIEW_CODE
        fv = (mask, vecs)
        views_by_space["fusion"].append(fv)
        views_by_space["fusion_views"].append({"mask": mask, "views": vecs})

    all_pairs = cluster_label_pairs(range(len(nodes)), nodes)
    struct_best, struct_rows = calibrate_space(views_by_space["struct"], ("view", VIEW_STRUCT), all_pairs)
    layout_best, layout_rows = calibrate_space(views_by_space["layout"], ("view", VIEW_LAYOUT), all_pairs)
    code_nodes = views_by_space["code_indices"]
    code_best, code_rows = calibrate_space(
        views_by_space["code"], ("view", VIEW_CODE), cluster_label_pairs(code_nodes, nodes)
    )
    # Fusion graph uses full multi-view masks; duplicate-free.
    fusion_best, fusion_rows = calibrate_space(views_by_space["fusion"], ("fusion", 0), all_pairs)

    calibrated = {
        "text": (text_best["tau_q16"], text_best["kmax"]),
        "struct": (struct_best["tau_q16"], struct_best["kmax"]),
        "layout": (layout_best["tau_q16"], layout_best["kmax"]),
        "code": (code_best["tau_q16"], code_best["kmax"]),
        "fusion": (fusion_best["tau_q16"], fusion_best["kmax"]),
    }

    # Reject tau=0.6 for HashNgram text: freeze edge/isolated counts.
    tau_06 = tau_q16_from_cos(0.60)
    text_rows_by_tau = {}
    for row in text_rows:
        if row["kmax"] == KMAX_DEFAULT:
            text_rows_by_tau[row["tau_q16"]] = row
    text_tau06 = text_rows_by_tau[tau_06]

    # Layout/code golden cases.
    layout_cases = []
    for n in [
        {"role": 49, "flags": 0, "depth": 1, "children": 0, "bounds": None},
        {"role": 23, "flags": 1 << 7, "depth": 2, "children": 3, "bounds": [10, 20, 120, 40]},
        {"role": 66, "flags": 0, "depth": 4, "children": 9, "bounds": [0, 0, 200, 100]},
        {"role": 12, "flags": (1 << 12) | (1 << 14), "depth": 0, "children": 5, "bounds": [3, 4, 50, 80]},
        {"role": 23, "flags": 0, "depth": 1, "children": 1, "bounds": [5, 5, 0, 10]},
    ]:
        tokens = layout_tokens(n["role"], n["flags"], n["depth"], n["children"], n["bounds"])
        vec = encode_layout(key, n)
        layout_cases.append({
            "features": n,
            "tokens": tokens,
            "key": content_key(key, VIEW_LAYOUT, tokens),
            "vector": vec,
        })

    code_cases = []
    for text in [
        "let x = a + b;",
        "fn f(a: &[u8]) -> i32 { 42 }",
        "a => b && c != d || e <= f;",
        "Привет, мир! x = 1",
        ">>>>>>>>>>>>>>>>>>>>>>",
    ]:
        toks = code_tokens(text)
        vec = encode_code(key, text)
        normalised = text  # ASCII / already normalised; Rust normalise_text would collapse spaces.
        code_cases.append({
            "input": text,
            "tokens": toks,
            "key": content_key(key, VIEW_CODE, normalised),
            "vector": vec,
        })

    # Fusion golden vectors from a deterministic base using layout/code vectors.
    base_text = text_vectors[0]
    base_struct = encode_text_struct(key, "struct", "role:49 depth:1 children:0 flags:0 app_class:7")
    base_layout = layout_cases[0]["vector"]
    base_code = code_cases[0]["vector"]
    base_views = {
        VIEW_TEXT: base_text,
        VIEW_STRUCT: base_struct,
        VIEW_LAYOUT: base_layout,
        VIEW_CODE: base_code,
    }
    fusion_cases = []
    for mask in [
        1 << VIEW_TEXT,
        (1 << VIEW_TEXT) | (1 << VIEW_STRUCT),
        (1 << VIEW_STRUCT) | (1 << VIEW_LAYOUT),
        (1 << VIEW_LAYOUT) | (1 << VIEW_CODE),
        ACTIVE_VIEWS,
        0,
    ]:
        if mask == 0:
            w = None
            fv = None
        else:
            vs = build_viewset(mask, {v: base_views[v] for v in range(5) if mask & (1 << v)})
            w = view_weights(mask, DEFAULT_PRIORS)
            fv = fuse(vs, DEFAULT_PRIORS)
        fusion_cases.append({"mask": mask, "weights": w, "vector": fv})

    # R-1 mask-ceiling reference cases at the frozen fused base 58982.
    ce_cases = []
    for ma, mb in [
        (0x0F, 0x07),
        (0x0F, 0x03),
        (0x0F, 0x01),
        (0x07, 0x03),
        (0x07, 0x01),
        (0x01, 0x01),
        (0x0F, 0x0F),
        (0x01, 0x02),
        (0x00, 0x01),
        (0x1F, 0x0F),
    ]:
        mcap = mask_ceiling(ma, mb)
        eff = effective_tau_q16(calibrated["fusion"][0], ma, mb)
        ce_cases.append({
            "a": ma,
            "b": mb,
            "mcap": mcap,
            "effective_tau_q16": eff,
        })

    # Cross-mask graph fixture: identical unit vectors on every shared view. With the frozen
    # fused base 58982, raw threshold 0.90 rejects every cross-mask pair while similarity.v2's
    # mask-scaled threshold admits them (and disjoint masks never connect).
    def unit_first(view):
        v = [0.0] * BLOCK_DIMS[view]
        v[0] = 1.0
        return normalized_viewset(1 << view, {view: v})

    def shared_mask_views(mask):
        vecs = {}
        for view in range(VIEW_COUNT):
            if mask & (1 << view):
                vecs[view] = [0.0] * BLOCK_DIMS[view]
                vecs[view][0] = 1.0
        return normalized_viewset(mask, vecs)

    cross_mask_views = [
        shared_mask_views(0x0F),
        shared_mask_views(0x07),
        shared_mask_views(0x03),
        shared_mask_views(0x01),
        shared_mask_views(0x02),
    ]
    cross_mask_graph = build_graph(
        cross_mask_views, ("fusion", 0), calibrated["fusion"][0], KMAX_DEFAULT, "directed"
    )
    # `build_graph` is mask-aware for fusion; verify raw 0.90 would reject all cross-mask edges.
    raw_reject = []
    for ma, mb in [(0x0F, 0x07), (0x0F, 0x03), (0x0F, 0x01), (0x07, 0x03), (0x07, 0x01)]:
        c = fused_cos_q16(shared_mask_views(ma), shared_mask_views(mb))
        raw_reject.append({"a": ma, "b": mb, "cos_q16": c,
                           "raw_rejected": c < calibrated["fusion"][0],
                           "scaled": effective_tau_q16(calibrated["fusion"][0], ma, mb)})

    # Graph fixture: 4 nodes, explicit masks/vectors, calibrated unique-space params.
    def mk_single(view, vec):
        dim = BLOCK_DIMS[view]
        assert len(vec) == dim
        return normalized_viewset(1 << view, {view: vec})

    def vec_from(seed, dim):
        return [math.cos(seed + j * 0.01) for j in range(dim)]

    fg_views = [
        mk_single(VIEW_TEXT, [1.0] + [0.0] * 255),
        mk_single(VIEW_TEXT, [0.9, 0.4358898943540673] + [0.0] * 254),
        mk_single(VIEW_TEXT, [0.5, 0.8660254037844386] + [0.0] * 254),
        mk_single(VIEW_TEXT, [0.0, 1.0] + [0.0] * 254),
    ]
    fg_graph = build_graph(fg_views, ("view", VIEW_TEXT), tau_q16_from_cos(0.5), 2, "directed")
    # Tie/duplicate fixture.
    dup_views = [
        mk_single(VIEW_STRUCT, [1.0] + [0.0] * 63),
        mk_single(VIEW_STRUCT, [1.0] + [0.0] * 63),
        mk_single(VIEW_STRUCT, [0.6, 0.8] + [0.0] * 62),
    ]
    dup_graph = build_graph(dup_views, ("view", VIEW_STRUCT), tau_q16_from_cos(0.5), 2, "directed", {(0, 1)})

    # Enrichment fixture: query Text only; neighbours have Text+Layout; infer Layout.
    q_vs = mk_single(VIEW_TEXT, [1.0] + [0.0] * 255)
    n1 = normalized_viewset(
        (1 << VIEW_TEXT) | (1 << VIEW_LAYOUT),
        {VIEW_TEXT: [0.8, 0.6] + [0.0] * 254, VIEW_LAYOUT: [1.0] + [0.0] * 63},
    )
    n2 = normalized_viewset(
        (1 << VIEW_TEXT) | (1 << VIEW_LAYOUT),
        {VIEW_TEXT: [0.6, 0.8] + [0.0] * 254, VIEW_LAYOUT: [0.6, 0.8] + [0.0] * 62},
    )
    n3 = normalized_viewset(
        (1 << VIEW_TEXT),
        {VIEW_TEXT: [0.9, 0.4358898943540673] + [0.0] * 254},
    )
    qf = fuse(q_vs)
    neighbours = [
        (1, n1, fused_cos_q16(q_vs, n1)),
        (2, n2, fused_cos_q16(q_vs, n2)),
        (3, n3, fused_cos_q16(q_vs, n3)),
        (0, q_vs, 65535),  # self must be ignored
    ]
    enriched = enrich(0, q_vs, qf, neighbours, DEFAULT_BETA, 1)
    enriched_zero = enrich(0, q_vs, qf, neighbours, [0, 0, 0, 0, 0], 1)

    # Ranking fixture: query has Text only (degraded), candidates have mixed masks.
    rank_query = mk_single(VIEW_TEXT, [1.0] + [0.0] * 255)
    rank_candidates = [
        rank_query,  # index 0: self (excluded)
        normalized_viewset((1 << VIEW_TEXT), {VIEW_TEXT: [0.9, 0.4358898943540673] + [0.0] * 254}),
        normalized_viewset((1 << VIEW_TEXT), {VIEW_TEXT: [0.5, 0.8660254037844386] + [0.0] * 254}),
        n1,
        n2,
        normalized_viewset((1 << VIEW_LAYOUT), {VIEW_LAYOUT: [1.0] + [0.0] * 63}),
        normalized_viewset((1 << VIEW_TEXT), {VIEW_TEXT: [0.0, 1.0] + [0.0] * 254}),
    ]
    rank_table = {
        "fusion": calibrated["fusion"],
        "text": calibrated["text"],
        "struct": calibrated["struct"],
        "layout": calibrated["layout"],
        "code": calibrated["code"],
    }
    rank_result = rank_related_v2(
        rank_query, 0, rank_candidates, {2}, [3, 4, 2], rank_table,
        partial=True, return_trace=True,
    )
    rank_trace = rank_result.pop("trace")

    # Cross-mask ranking fixture: query has Text+Struct (no Layout); a full-view candidate
    # (Text+Struct+Layout+Code) identifies the shared views, so similarity.v2's scaled
    # threshold admits it as a neighbour and enrichment infers the missing Layout view.
    cross_query = shared_mask_views(0x03)
    cross_candidates = [
        cross_query,  # index 0: self (excluded)
        shared_mask_views(0x0F),
        shared_mask_views(0x07),
    ]
    cross_rank_table = {
        "fusion": calibrated["fusion"],
        "text": calibrated["text"],
        "struct": calibrated["struct"],
        "layout": calibrated["layout"],
        "code": calibrated["code"],
    }
    cross_rank_result = rank_related_v2(
        cross_query, 0, cross_candidates, set(), [], cross_rank_table, return_trace=True,
    )
    cross_rank_trace = cross_rank_result.pop("trace")
    sem_query = shared_mask_views(0x03)
    sem_candidates = [
        sem_query,
        shared_mask_views(0x0F),
        shared_mask_views(0x07),
    ]
    sem_phi = {1: 100, 2: 200}
    sem_expected = semantic_content_similar(
        0,
        sem_candidates,
        lambda i: i != 0,
        lambda i: sem_phi.get(i, 0),
        cross_rank_table,
    )

    # IR metrics hand cases.
    eval_cases = []
    for ranked, relevant, k in [
        ([1, 2, 3, 4, 5], [2, 5], 3),
        ([3, 1, 2], [1, 2, 4], 5),
        ([], [1], 3),
        ([1, 2], [], 2),
    ]:
        eval_cases.append({
            "ranked": ranked,
            "relevant": relevant,
            "k": k,
            "mrr_at_k": mrr_at_k(ranked, relevant, k),
            "precision_at_k": precision_at_k(ranked, relevant, k),
            "recall_at_k": recall_at_k(ranked, relevant, k),
            "ndcg_at_k": ndcg_at_k(ranked, relevant, k),
            "average_precision": average_precision(ranked, relevant),
            "cross_modal_f1": cross_modal_f1(ranked, relevant, k),
        })

    diversity_cases = [
        {"labels": labels, "k": k, "expected": diversity_at_k(labels, k)}
        for labels, k in [([1, 1, 2, 3], 3), ([1, 2], 5), ([1], 0)]
    ]
    one_nn_cases = [
        {"predicted": predicted, "truth": truth,
         "expected": one_nn_accuracy(predicted, truth)}
        for predicted, truth in [([1, 2, 3], [1, 3, 3]), ([4], [4]), ([], [])]
    ]
    recovery_cases = [
        {"reconstructed": a, "truth": b, "expected": recovery_cosine(a, b)}
        for a, b in [
            ([1.0, 0.0], [1.0, 0.0]),
            ([1.0, 0.0], [0.0, 1.0]),
            ([2.0, 0.0, 1.0], [1.0, 0.0, 0.5]),
            ([1.0, 0.0], [1.0, 0.0, 0.0]),
            ([], []),
        ]
    ]
    cls_logits = [[2.0, 0.5, -1.0], [0.1, 0.2, 0.3]]
    cls_labels = [0, 2]
    con_query = [1.0, 0.0, 0.0]
    con_positive = [1.0, 0.0, 0.0]
    con_negatives = [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]]
    con_temperature = 0.5
    cls_value = loss_cls(cls_logits, cls_labels)
    con_value = loss_con(con_query, con_positive, con_negatives, con_temperature)
    loss_cases = {
        "cls": [{"logits": cls_logits, "labels": cls_labels, "expected": cls_value}],
        "con": [{
            "query": con_query,
            "positive": con_positive,
            "negatives": con_negatives,
            "temperature": con_temperature,
            "expected": con_value,
        }],
        "combined": [{
            "loss_cls": cls_value,
            "loss_mask": 0.25,
            "loss_con": con_value,
            "expected": combined_loss(cls_value, 0.25, con_value),
        }],
    }

    # Label-leak fixture: same-label pairs are semantically dissimilar (cos 0.6 < 0.9) while
    # each node has a semantic neighbour of the other label; topic edges expose the leak.
    ll_a = mk_single(VIEW_TEXT, [1.0] + [0.0] * 255)
    ll_b = mk_single(VIEW_TEXT, [0.6, 0.8] + [0.0] * 254)
    ll_views = [ll_a, ll_b, ll_b, ll_a]
    ll_labels = [0, 0, 1, 1]
    ll_tests = [1, 3]
    ll_report = label_leak_diagnostic(
        ll_views, ll_labels, ll_tests, {"fusion": calibrated["fusion"]}
    )

    # Calibration tie fixture: two same-view nodes at cos 0.6 with label pair (0,1); every
    # tau <= 0.6 gives F1=1000 and two directed edges, so the tie-break must pick the highest
    # tau (39321), not the first grid point.
    ct_a = mk_single(VIEW_TEXT, [1.0] + [0.0] * 255)
    ct_b = mk_single(VIEW_TEXT, [0.6, 0.8] + [0.0] * 254)
    ct_best, _ct_rows = calibrate_space([ct_a, ct_b], ("view", VIEW_TEXT), [(0, 1)])

    # Optional fixed-matrix reference equations (Eqs. 2.1/2.2/3.2-3.3).
    fm_projection = eq2_1_fixed_projection(
        [1.0, 2.0, 3.0], [[1.0, 0.0, 1.0], [0.0, 1.0, -1.0]], [0.5, -0.5]
    )
    fm_softmax = eq2_2_masked_softmax([2.0, 0.0, 1.0, -1.0, 0.0], 0x05)
    fm_attention = eq3_2_fixed_matrix_attention(
        [1.0, 0.0],
        [[1.0, 0.0], [0.0, 1.0]],
        [1.0, 3.0],
        250,
        matrix=[[1.0, 0.0], [0.0, 2.0]],
    )
    fixed_matrix_cases = {
        "projection": {
            "input": [1.0, 2.0, 3.0],
            "matrix": [[1.0, 0.0, 1.0], [0.0, 1.0, -1.0]],
            "bias": [0.5, -0.5],
            "expected": fm_projection,
        },
        "masked_softmax": {
            "logits": [2.0, 0.0, 1.0, -1.0, 0.0],
            "mask": 5,
            "expected": fm_softmax,
        },
        "attention": {
            "vector": [1.0, 0.0],
            "neighbours": [[1.0, 0.0], [0.0, 1.0]],
            "weights": [1.0, 3.0],
            "beta_milli": 250,
            "matrix": [[1.0, 0.0], [0.0, 2.0]],
            "expected": fm_attention,
        },
    }

    def view_json(vs):
        if vs is None:
            return None
        mask, views = vs
        return golden_views(mask, views)

    goldens = {
        "schema": "gorca.content.goldens.v1",
        "constants": {
            "common_dim": COMMON_DIM,
            "block_dims": BLOCK_DIMS,
            "all_views": ALL_VIEWS,
            "active_views": ACTIVE_VIEWS,
            "fusion_version": FUSION_VERSION,
            "similarity_version": SIMILARITY_VERSION,
            "enrich_version": ENRICH_VERSION,
            "related_version": RELATED_VERSION,
            "semantic_alt_version": SEMANTIC_ALT_VERSION,
            "channels_version": CHANNELS_VERSION,
            "priors_milli": DEFAULT_PRIORS,
            "beta_milli": DEFAULT_BETA,
            "kmax": KMAX_DEFAULT,
            "rrf_k": RRF_K,
            "related_weights_milli": RELATED_WEIGHTS,
            "q16_ref": [
                {"cos": c, "q16": tau_q16_from_cos(c)}
                for c in (0.25, 0.30, 0.40, 0.50, 0.60)
            ],
            "tau_grid_cos": TAU_GRID_COS,
        },
        "session_key": fixture["session_key"],
        "layout_cases": layout_cases,
        "code_cases": code_cases,
        "text_struct_cases": [
            {
                "kind": "text",
                "input": "Alpha beta",
                "key": content_key(key, VIEW_TEXT, "Alpha beta"),
                "vector": encode_text_struct(key, "text", "Alpha beta"),
            },
            {
                "kind": "struct",
                "input": "role:49 depth:1 children:0 flags:0 app_class:7",
                "key": content_key(
                    key, VIEW_STRUCT, "role:49 depth:1 children:0 flags:0 app_class:7"
                ),
                "vector": encode_text_struct(
                    key, "struct", "role:49 depth:1 children:0 flags:0 app_class:7"
                ),
            },
        ],
        "fusion_cases": fusion_cases,
        "fusion_cases_source": golden_views(
            ACTIVE_VIEWS, {VIEW_TEXT: base_text, VIEW_STRUCT: base_struct,
                           VIEW_LAYOUT: base_layout, VIEW_CODE: base_code}
        ),
        "similarity": {
            "calibrated": {
                name: {"tau_q16": tau, "kmax": kmax, "tau_cos": tau / 65535.0}
                for name, (tau, kmax) in calibrated.items()
            },
            "text_tau06": text_tau06,
            "text_grid": text_rows,
            "calibration_summary": {
                "text": text_best,
                "struct": struct_best,
                "layout": layout_best,
                "code": code_best,
                "fusion": fusion_best,
            },
            "graph_fixture_cos05_k2": fg_graph,
            "dup_fixture": dup_graph,
            "graph_fixture_views": [view_json(v) for v in fg_views],
            "dup_fixture_views": [view_json(v) for v in dup_views],
            "mask_ceiling_cases": ce_cases,
            "cross_mask_views": [view_json(v) for v in cross_mask_views],
            "cross_mask_graph": cross_mask_graph,
            "cross_mask_raw_check": raw_reject,
        },
        "text_corpus": {
            "ids": [b["id"] for b in blocks],
            "vectors": text_vectors,
        },
        "enrich_fixture": {
            "query": view_json(q_vs),
            "fused_query": qf,
            "query_index": 0,
            "neighbours": [
                {"index": idx, "views": view_json(vs), "cos_q16": c}
                for idx, vs, c in neighbours
            ],
            "beta_milli": DEFAULT_BETA,
            "expected": {
                "inferred_mask": enriched["inferred_mask"],
                "vector": enriched["vector"],
                "inferred_vectors": [None if v is None else list(v) for v in enriched["inferred_vectors"]],
            },
            "zero_beta_expected": {
                "inferred_mask": enriched_zero["inferred_mask"],
                "vector": enriched_zero["vector"],
            },
        },
        "ranking_fixture": {
            "query": view_json(rank_query),
            "query_index": 0,
            "candidates": [view_json(c) for c in rank_candidates],
            "excluded": [2],
            "graph_order": [3, 4, 2],
            "fusion_calibrated": calibrated["fusion"],
            "expected": {
                "indices": rank_result["indices"],
                "inferred_mask": rank_result["inferred_mask"],
                "partial": rank_result["partial"],
                "params_version": rank_result["params_version"],
            },
            "explain": rank_trace,
        },
        "eval_cases": eval_cases,
        "diversity_cases": diversity_cases,
        "one_nn_cases": one_nn_cases,
        "recovery_cases": recovery_cases,
        "loss_cases": loss_cases,
        "label_leak_fixture": {
            "views": [view_json(v) for v in ll_views],
            "labels": ll_labels,
            "test_nodes": ll_tests,
            "fusion_calibrated": calibrated["fusion"],
            "expected": ll_report,
        },
        "channels_v1": {
            "version": CHANNELS_VERSION,
            "rows": CHANNELS_V1,
        },
        "fixed_matrix_cases": fixed_matrix_cases,
        "calibration_tie_fixture": {
            "views": [view_json(ct_a), view_json(ct_b)],
            "label_pairs": [[0, 1]],
            "expected": ct_best,
        },
        "semantic_alt_fixture": {
            "query": view_json(sem_query),
            "query_index": 0,
            "candidates": [view_json(c) for c in sem_candidates],
            "phi_q16": sem_phi,
            "fusion_calibrated": calibrated["fusion"],
            "version": SEMANTIC_ALT_VERSION,
            "expected": sem_expected,
        },
        "cross_mask_ranking_fixture": {
            "query": view_json(cross_query),
            "query_index": 0,
            "candidates": [view_json(c) for c in cross_candidates],
            "fusion_calibrated": calibrated["fusion"],
            "expected": {
                "indices": cross_rank_result["indices"],
                "inferred_mask": cross_rank_result["inferred_mask"],
                "partial": cross_rank_result["partial"],
                "params_version": cross_rank_result["params_version"],
            },
            "explain": cross_rank_trace,
        },
    }

    out = Path(__file__).resolve().parent / "content_vectors.json"
    out.write_text(json.dumps(goldens, ensure_ascii=False) + "\n", encoding="utf-8")

    print("calibrated:", json.dumps({k: v for k, v in calibrated.items()}))
    print("summary:")
    for name, row in [
        ("text", text_best),
        ("struct", struct_best),
        ("layout", layout_best),
        ("code", code_best),
        ("fusion", fusion_best),
    ]:
        print(f"  {name}: {json.dumps(row)}")
    print("text tau0.6:", json.dumps(text_tau06))
    print("text grid kmax16:")
    for row in text_rows:
        if row["kmax"] == KMAX_DEFAULT:
            print(" ", json.dumps(row))
    print("wrote", out)


if __name__ == "__main__":
    main()
