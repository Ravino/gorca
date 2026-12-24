#!/usr/bin/env python3
"""Train and evaluate an own `gorca.weights.v1` pack on the local real-app corpus (ADR-0039 §6).

Reads the corpus written by collect_corpus.py (synthetic multilingual scenario documents from
Chromium, Firefox ESR, GTK4, GTK3, AccessKit dual_app and fakeapp), encodes the four active
views with the exact `gorca-features` hash encoders (Python mirror), trains per-view linear
projections + LayerNorm affine + fusion logits + enrichment beta + RRF weights on the fit
topics, selects hyperparameters on the validation topics, and reports held-out metrics with
per-language, per-view/degraded and per-source breakdowns plus paired CIs against the
closed-form `similarity.v2` hashed baseline. Held-out topics are touched only for the final
report.

Outputs a byte-deterministic `gorca.weights.v1` pack (validated with `gorca weights verify`
separately) and a JSON evaluation report. No network, no user content.

Usage:
    python3 tools/research/weights/train_weights_v2.py \
        --corpus ~/.local/share/gorca-training/corpus-v1/corpus.json \
        --out-pack ~/.local/share/gorca-training/artifacts/gorca-weights-v1-real.gwgt \
        --out-report ~/.local/share/gorca-training/artifacts/eval_report_real_v1.json
"""
from __future__ import annotations

import argparse
import copy
import hashlib
import json
import math
import os
import struct
import subprocess
import sys
import unicodedata
from collections import defaultdict
from pathlib import Path

import numpy as np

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
ALL_VIEWS = 0x1F
ACTIVE_MASK = 0x0F

WEIGHTS_MAGIC = b"GWGT"
WEIGHTS_FORMAT_VERSION = 1
WEIGHTS_VERSION = "gorca.weights.v1"
WEIGHTS_OPERATOR_VERSION = "learned.v1"
WEIGHTS_SIMILARITY_VERSION = "similarity.v3"
ALIGN = 64
DEFAULT_SEED = 20261224
SCRIPT_ID = "tools/research/weights/train_weights_v2.py"
LICENCE = "GPL-3.0-or-later"
PROVENANCE_NOTE = (
    "own clean-room pack trained offline on the local synthetic multilingual real-app corpus "
    "(Chromium, Firefox ESR, GTK4, GTK3, AccessKit dual_app, fakeapp in private sessions); "
    "per-view linear projections + LayerNorm affine + fusion/enrichment/RRF parameters; "
    "no user data, no external weights, no network"
)
SESSION_KEY = bytes([0x5A]) * 32  # matches crates/gorca-testkit/tests/weights_gates.rs

# closed-form hashed baseline (similarity.v2 + related.v2 defaults)
V2_FUSION = (58_982, 16)
V2_BETA = [250, 250, 250, 250, 0]
V2_WEIGHTS = [1000, 500, 300, 300, 300, 250]
V2_PRIORS = [1000, 1000, 1000, 1000, 1000]
RRF_K = 60.0
LN_EPS = 1e-5
TAU_GRID_COS = br.TAU_GRID_COS
KMAX_DEFAULT = br.KMAX_DEFAULT

# --------------------------------------------------------------------------- small helpers


def f32(x: float) -> float:
    return br.f32(x)


def unit_f32(values) -> list[float]:
    return br.unit_f32(values)


def q16_from_cos(c: float) -> int:
    return br.q16_from_cos(c)


def normalise_text(raw: str) -> str:
    value = unicodedata.normalize("NFC", raw)
    collapsed = " ".join(value.split())
    return collapsed[:4096]


def structure_tokens(role: int, flags: int, depth: int, children: int, app_class: int) -> str:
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
    selected = 0
    for dst, src in enumerate((7, 8, 9, 11, 12, 14)):
        if flags & (1 << src):
            selected |= 1 << dst
    return (
        f"role:{role} depth:{depth_bucket} children:{cb} "
        f"flags:{selected} app_class:{app_class}"
    )


def candidate_mask(c: dict) -> int:
    """Mirror crates/gorca-features DefaultPrivacyPolicy + encode_views mask."""
    if c.get("unknown") or c.get("password_role") or c.get("inside_password"):
        return 0
    if c.get("sensitive_app") or c.get("system_prompt") or c.get("terminal") or c.get("redacted"):
        return 0
    if c.get("secret"):
        return 0
    mask = 0
    editable = bool(c.get("editable"))
    editable_anc = bool(c.get("editable_ancestor"))
    if not editable_anc:
        parts = []
        for key in ("name", "desc"):
            v = c.get(key)
            if isinstance(v, str) and v.strip():
                parts.append(v)
        if not editable:
            v = c.get("text")
            if isinstance(v, str) and v.strip():
                parts.append(v)
        if parts:
            text = normalise_text("\n".join(parts))
            if text and br.encode_text_struct(SESSION_KEY, "text", text) is not None:
                mask |= 1 << VIEW_TEXT
    mask |= 1 << VIEW_STRUCT
    mask |= 1 << VIEW_LAYOUT
    if c.get("role") in (12, 39) and not editable_anc and not editable:
        code = c.get("code")
        if isinstance(code, str):
            ct = normalise_text(code)
            if ct and br.encode_code(SESSION_KEY, ct) is not None:
                mask |= 1 << VIEW_CODE
    return mask


class TrainingCorpus:
    """Tiny helper kept for collect_corpus.py imports (mask validation)."""

    @staticmethod
    def mask(cand: dict) -> int:
        return candidate_mask(cand)


# --------------------------------------------------------------------------- encoding


class EncodedNode:
    __slots__ = ("index", "node", "mask", "views", "text_key", "code_key", "cluster")
    def __init__(self, index, node, mask, views, text_key, code_key):
        self.index = index
        self.node = node
        self.mask = mask
        self.views = views  # dict view -> list[f32] (raw unit)
        self.text_key = text_key
        self.code_key = code_key
        self.cluster = node["cluster"]


def encode_nodes(corpus: dict) -> list[EncodedNode]:
    out = []
    for i, node in enumerate(corpus["nodes"]):
        role = int(node.get("role") or 0)
        flags = int(node.get("flags") or 0)
        depth = int(node.get("depth") or 0)
        children = int(node.get("children") or 0)
        app_class = int(node.get("app_class") or 0)
        bounds = node.get("bounds")
        editable = bool(flags & (1 << 12))
        cand = {
            "role": role, "flags": flags, "depth": depth, "children": children,
            "app_class": app_class, "bounds": bounds,
            "name": node.get("name"), "desc": node.get("desc"), "text": node.get("text"),
            "code": node.get("code"),
            "editable": editable,
            "editable_ancestor": bool(node.get("editable_ancestor", False)),
            "inside_password": bool(node.get("inside_password", False)),
            "secret": bool(node.get("secret", False)),
            "terminal": role == 78,
        }
        mask = candidate_mask(cand)
        if "mask_py" in node and node["mask_py"] is not None:
            # Corpus builder already cross-checked against Rust; prefer the Rust mask on mismatch.
            rust_mask = int(node.get("mask_rust", mask))
            if rust_mask != mask:
                print(f"warning: node {node.get('id')} py mask {mask:#x} != rust {rust_mask:#x}",
                      file=sys.stderr)
            mask = rust_mask if rust_mask != mask else mask
        views = {}
        text_key = None
        code_key = None
        if mask & (1 << VIEW_TEXT):
            parts = []
            for key in ("name", "desc"):
                v = node.get(key)
                if isinstance(v, str) and v.strip():
                    parts.append(v)
            if not editable:
                v = node.get("text")
                if isinstance(v, str) and v.strip():
                    parts.append(v)
            raw_text = normalise_text("\n".join(parts))
            if raw_text:
                vec = br.encode_text_struct(SESSION_KEY, "text", raw_text)
                if vec is not None:
                    views[VIEW_TEXT] = vec
                    text_key = br.content_key(SESSION_KEY, VIEW_TEXT, raw_text)
                else:
                    mask &= ~(1 << VIEW_TEXT)
        if mask & (1 << VIEW_STRUCT):
            tokens = structure_tokens(role, flags, depth, children, app_class)
            vec = br.encode_text_struct(SESSION_KEY, "struct", tokens)
            if vec is not None:
                views[VIEW_STRUCT] = vec
            else:
                mask &= ~(1 << VIEW_STRUCT)
        if mask & (1 << VIEW_LAYOUT):
            vec = br.encode_layout(SESSION_KEY, {
                "role": role, "flags": flags, "depth": depth, "children": children,
                "bounds": bounds})
            if vec is not None:
                views[VIEW_LAYOUT] = vec
            else:
                mask &= ~(1 << VIEW_LAYOUT)
        if mask & (1 << VIEW_CODE):
            code = node.get("code")
            if isinstance(code, str):
                ct = normalise_text(code)
                if ct:
                    vec = br.encode_code(SESSION_KEY, ct)
                    if vec is not None:
                        views[VIEW_CODE] = vec
                        code_key = br.content_key(SESSION_KEY, VIEW_CODE, ct)
                    else:
                        mask &= ~(1 << VIEW_CODE)
                else:
                    mask &= ~(1 << VIEW_CODE)
        out.append(EncodedNode(i, node, mask, views, text_key, code_key))
    return out


# --------------------------------------------------------------------------- projection model


class Model:
    def __init__(self, seed: int):
        self.seed = seed
        self.W = []
        self.b = []
        self.gamma = []
        self.beta = []
        self.W_init = []
        self.b_init = []
        self.gamma_init = []
        self.beta_init = []
        self.logits = np.zeros(VIEW_COUNT, dtype=np.float64)
        self.enrich_beta = np.array([250.0, 250.0, 250.0, 250.0, 0.0])
        self.rrf_weights = np.array([1000.0, 0.0, 0.0, 0.0, 0.0, 0.0])
        self.similarity = {s: (11111, KMAX_DEFAULT) for s in ALL_SPACES}

    def init_blocked(self):
        for view in range(4):
            dim = BLOCK_DIMS[view]
            offset = BLOCK[view][0]
            W = np.zeros((COMMON_DIM, dim), dtype=np.float64)
            for col in range(dim):
                W[offset + col, col] = 1.0
            self.W.append(W)
            self.b.append(np.zeros(COMMON_DIM))
            self.gamma.append(np.ones(COMMON_DIM))
            self.beta.append(np.zeros(COMMON_DIM))
        self._snapshot_init()

    def init_aligned(self):
        """Hash-bucket aligned init: text block; code shares text unigram buckets; struct and
        layout share one 64-wide block so their common tokens overlap."""
        for view in range(4):
            dim = BLOCK_DIMS[view]
            W = np.zeros((COMMON_DIM, dim), dtype=np.float64)
            if view == VIEW_TEXT:
                for col in range(dim):
                    W[col, col] = 1.0
            elif view == VIEW_CODE:
                # code bucket c = token_hash % 64 = (token_hash % 256) % 64
                for col in range(dim):
                    for k in range(4):
                        W[col + 64 * k, col] = 0.5
            else:  # struct and layout share rows 256..319
                for col in range(dim):
                    W[256 + col, col] = 1.0
            self.W.append(W)
            self.b.append(np.zeros(COMMON_DIM))
            self.gamma.append(np.ones(COMMON_DIM))
            self.beta.append(np.zeros(COMMON_DIM))
        self._snapshot_init()


    def init_dense_aligned(self, seed: int):
        """Deterministic dense hash-bucket alignment.

        Text bucket b (0..255) maps to a dense 512-d vector v_b. Code bucket c = h % 64 maps to
        the average of v_c, v_{c+64}, v_{c+128}, v_{c+192}, so tokens shared with the Text view
        align across views even when a token was never seen in training (text bucket mod 64 is
        exactly the code bucket). Struct and Layout share dense vectors u_c for their common
        token buckets. Dense projections avoid the LayerNorm dilution of sparse block embeddings.
        """
        rng = np.random.default_rng(seed)
        v_text = rng.standard_normal((256, COMMON_DIM))
        v_text /= np.sqrt((v_text ** 2).sum(axis=1, keepdims=True))
        v_sl = rng.standard_normal((64, COMMON_DIM))
        v_sl /= np.sqrt((v_sl ** 2).sum(axis=1, keepdims=True))
        for view in range(4):
            dim = BLOCK_DIMS[view]
            if view == VIEW_TEXT:
                W = v_text.T.copy()  # (512, 256)
            elif view == VIEW_CODE:
                W = np.zeros((COMMON_DIM, dim))
                for c in range(dim):
                    W[:, c] = 0.25 * (v_text[c] + v_text[c + 64] + v_text[c + 128] + v_text[c + 192])
            else:
                W = v_sl.T.copy()  # (512, 64)
            self.W.append(W)
            self.b.append(np.zeros(COMMON_DIM))
            self.gamma.append(np.ones(COMMON_DIM))
            self.beta.append(np.zeros(COMMON_DIM))
        self._snapshot_init()

    def _snapshot_init(self):
        self.W_init = [w.copy() for w in self.W]
        self.b_init = [x.copy() for x in self.b]
        self.gamma_init = [x.copy() for x in self.gamma]
        self.beta_init = [x.copy() for x in self.beta]

    def project_matrices(self, X: list[np.ndarray | None]) -> tuple[list[np.ndarray | None], list[np.ndarray | None], list[np.ndarray | None]]:
        """Return (V projected unit f32 arrays per view (N,512) or row-zeros; Z, Y raw)."""
        V, Zs, Ys = [], [], []
        for view in range(4):
            Xm = X[view]
            if Xm is None:
                V.append(np.zeros((0, COMMON_DIM), dtype=np.float64))
                Zs.append(None)
                Ys.append(None)
                continue
            W = self.W[view].astype(np.float64)
            b = self.b[view]
            gamma = self.gamma[view]
            beta = self.beta[view]
            Z = Xm.astype(np.float64) @ W.T + b[None, :]
            mu = Z.mean(axis=1, keepdims=True)
            var = ((Z - mu) ** 2).mean(axis=1, keepdims=True)
            inv = 1.0 / np.sqrt(var + LN_EPS)
            xhat = (Z - mu) * inv
            Y = xhat * gamma[None, :] + beta[None, :]
            norm = np.sqrt((Y ** 2).sum(axis=1, keepdims=True))
            Vv = Y / np.maximum(norm, 1e-12)
            V.append(Vv.astype(np.float32).astype(np.float64))
            Zs.append(Z)
            Ys.append(Y)
        return V, Zs, Ys


def softmax_weights(logits: np.ndarray, masks: np.ndarray) -> np.ndarray:
    """Explicit-mask softmax; masks shape (N,), returns (N,5) f64 with absent = 0."""
    N = masks.shape[0]
    out = np.zeros((N, VIEW_COUNT), dtype=np.float64)
    present = np.zeros((N, VIEW_COUNT), dtype=bool)
    for m in range(VIEW_COUNT):
        present[:, m] = ((masks >> m) & 1).astype(bool)
    hi = np.where(present, logits[None, :], -np.inf).max(axis=1, keepdims=True)
    exp = np.where(present, np.exp(logits[None, :] - hi), 0.0)
    denom = exp.sum(axis=1, keepdims=True)
    denom = np.where(denom > 0, denom, 1.0)
    out = exp / denom
    return out


def fuse_vectors(V, weights):
    raw = np.zeros((weights.shape[0], COMMON_DIM), dtype=np.float64)
    for m in range(VIEW_COUNT):
        w = weights[:, m]
        if w.max() == 0:
            continue
        raw += w[:, None] * V[m]
    norm = np.sqrt((raw ** 2).sum(axis=1, keepdims=True))
    return raw / np.maximum(norm, 1e-12), norm


# --------------------------------------------------------------------------- ranking


def mask_ceiling(ma: int, mb: int, priors) -> float | None:
    return br.mask_ceiling(ma, mb, priors)


def learned_eff_tau(tau_q16: int, ma: int, mb: int, logits) -> int | None:
    wa = br_build_softmax(logits, ma)
    wb = br_build_softmax(logits, mb)
    if wa is None or wb is None:
        return None
    inter = ma & mb
    if inter == 0:
        return None
    total = 0.0
    for view in range(VIEW_COUNT):
        if inter & (1 << view):
            total += math.sqrt(wa[view] * wb[view])
    total = max(0.0, min(1.0, total))
    return max(0, min(65535, int(math.floor(tau_q16 * total + 0.5))))


def br_build_softmax(logits, mask):
    present = [m for m in range(VIEW_COUNT) if mask & (1 << m)]
    if not present or mask & ~ALL_VIEWS:
        return None
    hi = max(float(logits[m]) for m in present)
    exps = [math.exp(float(logits[m]) - hi) for m in present]
    s = sum(exps)
    if s <= 0:
        return None
    w = [0.0] * VIEW_COUNT
    for m, e in zip(present, exps):
        w[m] = e / s
    return w


class RankContext:
    """Precomputed arrays for fast vectorized ranking/evaluation."""

    def __init__(self, encoded: list[EncodedNode], model: Model, use_learned: bool):
        self.encoded = encoded
        self.n = len(encoded)
        self.model = model
        self.use_learned = use_learned
        self.masks = np.array([e.mask for e in encoded], dtype=np.int64)
        self.cluster = [e.cluster for e in encoded]
        self.X = []
        for view in range(4):
            dim = BLOCK_DIMS[view]
            arr = np.zeros((self.n, dim), dtype=np.float64)
            for i, e in enumerate(encoded):
                if view in e.views:
                    arr[i, :] = np.asarray(e.views[view], dtype=np.float64)
            self.X.append(arr)
        self.valid = []
        for view in range(4):
            self.valid.append(np.array([(e.mask & (1 << view)) != 0 for e in encoded],
                                       dtype=bool))
        if use_learned:
            V, _, _ = model.project_matrices([x.astype(np.float32) if len(x) else x
                                              for x in self.X])
            self.V = [np.where(self.valid[v][:, None], V[v], 0.0) for v in range(4)]
            w = softmax_weights(model.logits, self.masks)
            self.F, _ = fuse_vectors(self.V, w)
        else:
            self.V = [np.where(self.valid[v][:, None], self.X[v], 0.0) for v in range(4)]
            weights = np.zeros((self.n, VIEW_COUNT), dtype=np.float64)
            counts = np.zeros(self.n, dtype=np.float64)
            for v in range(4):
                counts += self.valid[v].astype(np.float64)
            counts = np.maximum(counts, 1.0)
            for v in range(4):
                weights[:, v] = np.where(self.valid[v], 1.0 / counts, 0.0)
            self.F, _ = self._block_fuse(self.V, weights)
            self.F = self.F.astype(np.float32).astype(np.float64)
        # Candidate pools and cluster lookup (precomputed once).
        self.base_allowed = np.array([
            e.index for e in encoded
            if e.node.get("split") != "aux" and e.node.get("kind") != "duplicate"
            and e.mask != 0], dtype=np.int64)
        self.Fb = self.F[self.base_allowed]
        self.Vb = [self.V[v][self.base_allowed] for v in range(4)]
        self.allowed_cache: dict[int, np.ndarray] = {}
        self.allowed_bool_cache: dict[int, np.ndarray] = {}
        self.allowed_pos_cache: dict[int, np.ndarray] = {}
        self.cluster_indices: dict[tuple[str, str], np.ndarray] = {}
        for e in encoded:
            if e.node.get("split") == "aux" or e.node.get("kind") == "duplicate" or e.mask == 0:
                continue
            key = (e.cluster, e.node.get("split", ""))
            self.cluster_indices.setdefault(key, []).append(e.index)
        self.cluster_indices = {k: np.asarray(v, dtype=np.int64)
                                for k, v in self.cluster_indices.items()}
        self.key_indices: dict[str, list[int]] = defaultdict(list)
        for e in encoded:
            if e.text_key is not None:
                self.key_indices["t:" + e.text_key].append(e.index)
            if e.code_key is not None:
                self.key_indices["c:" + e.code_key].append(e.index)
        self._eff_cache: dict[tuple[bool, int], np.ndarray] = {}

    def refresh_logits(self):
        """Recompute fused vectors after fusion logits change."""
        w = softmax_weights(self.model.logits, self.masks)
        self.F, _ = fuse_vectors(self.V, w)
        self.Fb = self.F[self.base_allowed]
        self._eff_cache.clear()

    def _block_fuse(self, V, weights):
        temp = np.zeros((weights.shape[0], COMMON_DIM), dtype=np.float64)
        for m in range(4):
            off, dim = BLOCK[m]
            w = np.sqrt(weights[:, m])[:, None]
            temp[:, off:off + dim] = w * V[m]
        norm = np.sqrt((temp ** 2).sum(axis=1, keepdims=True))
        return temp / np.maximum(norm, 1e-12), norm

    def allowed_for(self, query_idx: int) -> np.ndarray:
        if query_idx in self.allowed_cache:
            return self.allowed_cache[query_idx]
        e = self.encoded[query_idx]
        excl = {query_idx}
        if e.text_key is not None:
            excl.update(self.key_indices.get("t:" + e.text_key, []))
        if e.code_key is not None:
            excl.update(self.key_indices.get("c:" + e.code_key, []))
        if excl:
            arr = self.base_allowed[~np.isin(self.base_allowed, np.fromiter(excl, dtype=np.int64))]
        else:
            arr = self.base_allowed
        self.allowed_cache[query_idx] = arr
        b = np.zeros(self.n, dtype=bool)
        b[arr] = True
        self.allowed_bool_cache[query_idx] = b
        self.allowed_pos_cache[query_idx] = np.searchsorted(self.base_allowed, arr)
        return arr

    def relevant_for(self, query_idx: int, allowed: np.ndarray):
        e = self.encoded[query_idx]
        b = self.allowed_bool_cache.get(query_idx)
        if b is None:
            b = np.zeros(self.n, dtype=bool)
            b[allowed] = True
        keys = [(e.cluster, e.node.get("split", "")), (e.cluster, "")]
        rel = set()
        for key in keys:
            arr = self.cluster_indices.get(key)
            if arr is None:
                continue
            keep = arr[b[arr]]
            rel.update(int(x) for x in keep if int(x) != query_idx)
        return rel

    def fuse_query(self, node_idx: int, qmask: int):
        if self.use_learned:
            weights = br_build_softmax(self.model.logits, qmask)
            raw = np.zeros(COMMON_DIM, dtype=np.float64)
            for m in range(4):
                if weights[m] != 0:
                    raw += weights[m] * self.V[m][node_idx]
        else:
            present = [m for m in range(4) if qmask & (1 << m)]
            if not present:
                return None
            raw = np.zeros(COMMON_DIM, dtype=np.float64)
            for m in present:
                off, dim = BLOCK[m]
                raw[off:off + dim] = (1.0 / math.sqrt(len(present))) * self.V[m][node_idx]
        norm = float(np.sqrt((raw ** 2).sum()))
        if norm <= 0:
            return None
        return raw / norm

    def eff_table(self, qmask: int) -> np.ndarray:
        key = (self.use_learned, qmask)
        if key in self._eff_cache:
            return self._eff_cache[key]
        table = np.full(32, -1, dtype=np.int64)
        for m in range(1, 16):
            if qmask & m == 0:
                continue
            if self.use_learned:
                eff = learned_eff_tau(self.model.similarity["fusion"][0], qmask, m,
                                      self.model.logits)
            else:
                eff = br.effective_tau_q16(V2_FUSION[0], qmask, m, V2_PRIORS)
            if eff is not None:
                table[m] = eff
        self._eff_cache[key] = table
        return table

    @staticmethod
    def q16(scores: np.ndarray) -> np.ndarray:
        x = np.clip(scores, 0.0, 1.0) * 65535.0
        return np.clip(np.floor(x + 0.5), 0, 65535).astype(np.int64)

    def rank(self, query_idx: int, qmask: int, allowed: np.ndarray | None = None):
        """Vectorized ranking; returns (ranked node indices, inferred_mask)."""
        if allowed is None:
            allowed = self.allowed_for(query_idx)
        if len(allowed) == 0:
            return [], 0
        model = self.model
        qfused = self.fuse_query(query_idx, qmask)
        if qfused is None:
            return [], 0
        tau_base, kmax = self.model.similarity["fusion"] if self.use_learned else V2_FUSION
        pos = self.allowed_pos_cache.get(query_idx)
        if pos is None:
            pos = np.searchsorted(self.base_allowed, allowed)
        sims = np.einsum("ij,j->i", self.Fb, qfused)[pos]
        score_q16 = self.q16(sims)
        eff_arr = self.eff_table(qmask)[self.masks[allowed]]
        keep_idx = np.nonzero((eff_arr >= 0) & (score_q16 >= eff_arr))[0]
        if len(keep_idx) > 0:
            k_scores = score_q16[keep_idx]
            k_nodes = allowed[keep_idx]
            order = np.lexsort((k_nodes, -k_scores))[:kmax]
            neigh_nodes = k_nodes[order]
            neigh_scores = k_scores[order]
        else:
            neigh_nodes = np.array([], dtype=np.int64)
            neigh_scores = np.array([], dtype=np.int64)
        inferred_mask = 0
        inferred_views: dict[int, np.ndarray] = {}
        q_eff = qfused
        if len(neigh_nodes) > 0:
            residual = qfused.copy()
            beta_arr = model.enrich_beta if self.use_learned else np.asarray(V2_BETA, dtype=float)
            for view in range(4):
                if qmask & (1 << view):
                    continue
                beta = float(beta_arr[view])
                if beta <= 0:
                    continue
                sel = (neigh_scores > 0) & self.valid[view][neigh_nodes]
                if not sel.any():
                    continue
                nidx = neigh_nodes[sel]
                ns = neigh_scores[sel].astype(np.float64)
                total = ns.sum()
                if total <= 0:
                    continue
                alpha = ns / total
                if self.use_learned:
                    hhat = alpha @ self.V[view][nidx]
                    residual += (beta / 1000.0) * hhat
                    norm = float(np.sqrt((hhat ** 2).sum()))
                    if norm <= 0:
                        continue
                    inferred_mask |= 1 << view
                    inferred_views[view] = hhat / norm
                else:
                    off, dim = BLOCK[view]
                    hhat = alpha @ self.V[view][nidx, :dim]
                    residual[off:off + dim] += (beta / 1000.0) * hhat
                    norm = float(np.sqrt((hhat ** 2).sum()))
                    if norm <= 0:
                        continue
                    inferred_mask |= 1 << view
                    inferred_views[view] = hhat / norm
            if inferred_mask:
                rn = float(np.sqrt((residual ** 2).sum()))
                if rn > 0:
                    q_eff = residual / rn
        weights = model.rrf_weights if self.use_learned else np.asarray(V2_WEIGHTS, dtype=float)
        acc = np.zeros(self.n, dtype=np.float64)
        # fused list
        if inferred_mask:
            fsims = np.einsum("ij,j->i", self.Fb, q_eff)[pos]
        else:
            fsims = sims
        fscore = self.q16(fsims)
        order = np.lexsort((allowed, -fscore))
        if weights[0] > 0:
            acc[allowed[order]] += (weights[0] / 1000.0) / (RRF_K + np.arange(1, len(order) + 1))
        for view in range(4):
            qvec = None
            if qmask & (1 << view):
                qvec = self.V[view][query_idx]
            elif view in inferred_views:
                qvec = inferred_views[view]
            if qvec is None:
                continue
            wv = float(weights[1 + view])
            if wv <= 0:
                continue
            vvalid = self.valid[view][allowed]
            if not vvalid.any():
                continue
            vsel = allowed[vvalid]
            if self.use_learned:
                dot = np.einsum("ij,j->i", self.Vb[view], qvec)[pos[vvalid]]
            else:
                off, dim = BLOCK[view]
                dot = np.einsum("ij,j->i", self.Vb[view], qvec)[pos[vvalid]]
            vorder = np.lexsort((vsel, -dot))
            acc[vsel[vorder]] += (wv / 1000.0) / (RRF_K + np.arange(1, len(vorder) + 1))
        present = acc[allowed] > 0
        if not present.any():
            return [], inferred_mask
        p_nodes = allowed[present]
        p_scores = acc[p_nodes]
        porder = np.lexsort((p_nodes, -p_scores))
        return [int(x) for x in p_nodes[porder]], inferred_mask


# --------------------------------------------------------------------------- evaluation


def subsets_for(encoded: list[EncodedNode]):
    """Desired query masks per subset (mirrors weights_gates.rs + view ablations)."""
    return {
        "all": lambda e: e.mask,
        "text_rich": lambda e: e.mask if e.node.get("kind") in ("text_rich", "described", "code", "anchor") else None,
        "textless": lambda e: 0x06 if e.node.get("kind") == "textless" else None,
        "mixed": lambda e: 0x09 if e.node.get("kind") == "code" else None,
        "degraded": lambda e: (
            0x06 if e.node.get("kind") == "textless"
            else 0x0C if e.node.get("kind") == "code"
            else 0x01 if e.node.get("kind") == "text_rich" else None
        ),
        "mask_text": lambda e: 0x01,
        "mask_struct": lambda e: 0x02,
        "mask_layout": lambda e: 0x04,
        "mask_code": lambda e: 0x08,
        "mask_text_struct": lambda e: 0x03,
        "mask_struct_layout": lambda e: 0x06,
        "mask_layout_code": lambda e: 0x0C,
        "mask_text_code": lambda e: 0x09,
    }


def select_queries(encoded, split_names, subset, lang=None, kinds_exclude_aux=True):
    fn = subsets_for(encoded)[subset]
    out = []
    for e in encoded:
        n = e.node
        if n.get("split") not in split_names:
            continue
        if kinds_exclude_aux and n.get("split") == "aux" and "aux" not in split_names:
            continue
        if lang is not None and n.get("lang") != lang:
            continue
        if n.get("kind") == "duplicate":
            continue
        desired = fn(e)
        if desired is None:
            continue
        qmask = e.mask & desired
        if qmask == 0:
            continue
        out.append((e.index, qmask))
    return out


def candidate_set(encoded, query: EncodedNode, allowed_aux=False):
    allowed = []
    for e in encoded:
        if e.index == query.index:
            continue
        if e.node.get("kind") == "duplicate":
            continue
        if not allowed_aux and e.node.get("split") == "aux":
            continue
        if e.mask == 0:
            continue
        if query.text_key is not None and e.text_key == query.text_key:
            continue
        if query.code_key is not None and e.code_key == query.code_key:
            continue
        allowed.append(e.index)
    return np.asarray(allowed, dtype=np.int64)


def relevant_set(encoded, query: EncodedNode, allowed):
    b = np.zeros(len(encoded), dtype=bool)
    b[allowed] = True
    rel = set()
    for e in encoded:
        if e.cluster == query.cluster and b[e.index] and e.index != query.index:
            rel.add(e.index)
    return rel


def evaluate_queries(ctx: RankContext, queries, encoded, subset, cache: dict | None = None):
    mrr10, p5, p10, r10 = [], [], [], []
    inferred = 0
    for qi, qmask in queries:
        q = encoded[qi]
        allowed = ctx.allowed_for(qi)
        if len(allowed) == 0:
            continue
        key = (qi, qmask)
        if cache is not None and key in cache:
            ranked, inf = cache[key]
        else:
            ranked, inf = ctx.rank(qi, qmask, allowed)
            if cache is not None:
                cache[key] = (ranked, inf)
        rel = ctx.relevant_for(qi, allowed)
        if not rel:
            continue
        mrr10.append(br.mrr_at_k(ranked, rel, 10))
        p5.append(br.precision_at_k(ranked, rel, 5))
        p10.append(br.precision_at_k(ranked, rel, 10))
        r10.append(br.recall_at_k(ranked, rel, 10))
        if inf:
            inferred += 1
    mean = lambda xs: sum(xs) / len(xs) if xs else 0.0
    return {
        "n": len(mrr10),
        "mrr10": mean(mrr10),
        "p5": mean(p5),
        "p10": mean(p10),
        "recall10": mean(r10),
        "inferred_queries": inferred,
        "per_query_mrr10": mrr10,
        "per_query_p5": p5,
    }


def mean_ci(deltas):
    n = len(deltas)
    if n == 0:
        return {"n": 0, "mean": 0.0, "ci95_low": 0.0, "ci95_high": 0.0}
    m = sum(deltas) / n
    var = sum((d - m) ** 2 for d in deltas) / max(1, n)
    se = math.sqrt(var / n)
    return {"n": n, "mean": m, "ci95_low": m - 1.96 * se, "ci95_high": m + 1.96 * se}


def bootstrap_ci(deltas, seed: int, samples: int = 2000):
    n = len(deltas)
    if n == 0:
        return {"n": 0, "mean": 0.0, "ci95_low": 0.0, "ci95_high": 0.0,
                "low_gt_zero": False}
    arr = np.asarray(deltas, dtype=np.float64)
    rng = np.random.default_rng(seed)
    idx = rng.integers(0, n, size=(samples, n))
    means = arr[idx].mean(axis=1)
    low, high = np.percentile(means, [2.5, 97.5])
    mean = float(arr.mean())
    return {"n": n, "mean": mean, "ci95_low": float(low), "ci95_high": float(high),
            "low_gt_zero": bool(low > 0.0), "bootstrap_samples": samples, "seed": seed}


def paired_delta(a, b, seed):
    pa, pb = a["per_query_mrr10"], b["per_query_mrr10"]
    mrr_d = [x - y for x, y in zip(pa, pb)]
    p5_d = [x - y for x, y in zip(a["per_query_p5"], b["per_query_p5"])]
    return {
        "mrr10_normal": mean_ci(mrr_d),
        "mrr10_bootstrap": bootstrap_ci(mrr_d, seed),
        "p5_normal": mean_ci(p5_d),
        "p5_bootstrap": bootstrap_ci(p5_d, seed),
    }


def one_nn(ctx: RankContext, encoded, split_names, max_nn_pairs=None):
    hits = total = 0
    for e in encoded:
        if e.node.get("split") not in split_names or e.node.get("split") == "aux":
            continue
        if e.node.get("kind") == "duplicate" or e.mask == 0:
            continue
        sims = np.einsum("ij,j->i", ctx.F, ctx.F[e.index])
        sims[e.index] = -1e9
        best = int(np.argmax(sims))
        total += 1
        if encoded[best].cluster == e.cluster:
            hits += 1
    return {"n": total, "accuracy": (hits / total) if total else 0.0}


# --------------------------------------------------------------------------- projection training


def training_query_masks(e: EncodedNode) -> list[int]:
    base = e.mask
    if base == 0:
        return []
    out = [base]
    kind = e.node.get("kind")
    preferred = 0x0C if kind == "code" else 0x01 if kind in ("text_rich", "described") else 0x06
    qm = base & preferred
    if qm and qm not in out:
        out.append(qm)
    if kind == "code":
        qm2 = base & 0x09
        if qm2 and qm2 not in out and len(out) < 3:
            out.append(qm2)
    return out


def build_train_arrays(encoded, split_names):
    idxs = [e.index for e in encoded if e.node.get("split") in split_names]
    N = len(idxs)
    X = []
    present = []
    for view in range(4):
        dim = BLOCK_DIMS[view]
        arr = np.zeros((N, dim), dtype=np.float64)
        pres = np.zeros(N, dtype=bool)
        for row, idx in enumerate(idxs):
            e = encoded[idx]
            if view in e.views:
                arr[row, :] = np.asarray(e.views[view], dtype=np.float64)
                pres[row] = True
        X.append(arr)
        present.append(pres)
    masks = np.array([encoded[i].mask for i in idxs], dtype=np.int64)
    clusters = [encoded[i].cluster for i in idxs]
    queries = []
    for row, idx in enumerate(idxs):
        for qm in training_query_masks(encoded[idx]):
            queries.append((row, qm))
    q_rows = np.array([q[0] for q in queries], dtype=np.int64)
    q_masks = np.array([q[1] for q in queries], dtype=np.int64)
    cluster_arr = np.array(clusters, dtype=object)
    pos = (cluster_arr[:, None] == cluster_arr[None, :])
    # positives exclude self row
    np.fill_diagonal(pos, False)
    q_pos = pos[q_rows]
    return {
        "idxs": idxs, "N": N, "X": X, "present": present, "masks": masks,
        "clusters": clusters, "q_rows": q_rows, "q_masks": q_masks,
        "q_pos": q_pos,
    }


def forward_backward(model: Model, data: dict, temp: float, reg: float, losses=True):
    N = data["N"]
    X, masks = data["X"], data["masks"]
    V, Zs, Ys = model.project_matrices(X)
    for m in range(4):
        V[m] = V[m] * data["present"][m][:, None]
    w_full = softmax_weights(model.logits, masks)
    F_raw = np.zeros((N, COMMON_DIM), dtype=np.float64)
    for m in range(4):
        F_raw += w_full[:, m][:, None] * V[m]
    F_norm = np.sqrt((F_raw ** 2).sum(axis=1, keepdims=True))
    F = F_raw / np.maximum(F_norm, 1e-12)
    # query fusions
    q_rows = data["q_rows"]
    q_masks = data["q_masks"]
    wq = softmax_weights(model.logits, q_masks)  # (Q,5)
    Q_raw = np.zeros((len(q_rows), COMMON_DIM), dtype=np.float64)
    for m in range(4):
        wm = wq[:, m]
        if wm.max() == 0:
            continue
        Q_raw += wm[:, None] * V[m][q_rows]
    Q_norm = np.sqrt((Q_raw ** 2).sum(axis=1, keepdims=True))
    Q = Q_raw / np.maximum(Q_norm, 1e-12)
    S = (Q @ F.T) / temp
    # exclude self
    S[np.arange(len(q_rows)), q_rows] = -1e18
    pos = data["q_pos"]
    row_has_pos = pos.any(axis=1)
    valid = np.where(row_has_pos)[0]
    if len(valid) == 0:
        return None, 0.0, V, Zs, Ys, F, Q, w_full, wq
    S_v = S[valid]
    pos_v = pos[valid]
    exp_s = np.exp(S_v - S_v.max(axis=1, keepdims=True))
    p_all = exp_s / exp_s.sum(axis=1, keepdims=True)
    pos_exp = np.where(pos_v, exp_s, 0.0)
    sum_pos = pos_exp.sum(axis=1, keepdims=True)
    p_pos = pos_exp / np.maximum(sum_pos, 1e-300)
    loss = -np.log(np.maximum(sum_pos[:, 0] / exp_s.sum(axis=1), 1e-300)).mean()
    dS_v = (p_all - pos_v * p_pos) / len(valid)
    dS = np.zeros_like(S)
    dS[valid] = dS_v
    dQ = (dS @ F) / temp
    dF = (dS.T @ Q) / temp
    # backprop through query fusion
    dV = [np.zeros_like(V[m]) for m in range(4)]
    Qdot = (Q * dQ).sum(axis=1, keepdims=True)
    dQraw = (dQ - Q * Qdot) / np.maximum(Q_norm, 1e-12)
    for m in range(4):
        wm = wq[:, m]
        if wm.max() == 0:
            continue
        contrib = wm[:, None] * dQraw
        np.add.at(dV[m], q_rows, contrib)
    # backprop through full fused
    Fdot = (F * dF).sum(axis=1, keepdims=True)
    dFraw = (dF - F * Fdot) / np.maximum(F_norm, 1e-12)
    for m in range(4):
        dV[m] += w_full[:, m][:, None] * dFraw
    # per-view projection/LN backward
    dW = [None] * 4
    db = [None] * 4
    dgamma = [None] * 4
    dbeta = [None] * 4
    for m in range(4):
        pres = data["present"][m]
        dVp = dV[m][pres]
        Y = Ys[m]
        if Y is None or len(Y) == 0 or not pres.any():
            dW[m] = np.zeros_like(model.W[m])
            db[m] = np.zeros(COMMON_DIM)
            dgamma[m] = np.zeros(COMMON_DIM)
            dbeta[m] = np.zeros(COMMON_DIM)
            continue
        Vp = V[m][pres]
        normY = np.sqrt((Y[pres] ** 2).sum(axis=1, keepdims=True))
        Yp = Y[pres]
        Vdot = (Vp * dVp).sum(axis=1, keepdims=True)
        dY = (dVp - Vp * Vdot) / np.maximum(normY, 1e-12)
        Zp = Zs[m][pres]
        mu = Zp.mean(axis=1, keepdims=True)
        var = ((Zp - mu) ** 2).mean(axis=1, keepdims=True)
        inv = 1.0 / np.sqrt(var + LN_EPS)
        xhat = (Zp - mu) * inv
        gamma = model.gamma[m]
        dgamma[m] = (dY * xhat).sum(axis=0)
        dbeta[m] = dY.sum(axis=0)
        dxhat = dY * gamma[None, :]
        mean_dx = dxhat.mean(axis=1, keepdims=True)
        mean_dxh = (dxhat * xhat).mean(axis=1, keepdims=True)
        dZ = inv * (dxhat - mean_dx - xhat * mean_dxh)
        Xm = X[m][pres]
        dW[m] = dZ.T @ Xm
        db[m] = dZ.sum(axis=0)
        # regularization
        if reg > 0:
            dW[m] += 2.0 * reg * (model.W[m] - model.W_init[m])
            dgamma[m] += 2.0 * reg * (model.gamma[m] - model.gamma_init[m])
            dbeta[m] += 2.0 * reg * (model.beta[m] - model.beta_init[m])
            db[m] += 2.0 * reg * (model.b[m] - model.b_init[m])
    reg_loss = 0.0
    if reg > 0:
        for m in range(4):
            reg_loss += reg * float(((model.W[m] - model.W_init[m]) ** 2).sum())
            reg_loss += reg * float(((model.gamma[m] - model.gamma_init[m]) ** 2).sum())
            reg_loss += reg * float(((model.beta[m] - model.beta_init[m]) ** 2).sum())
            reg_loss += reg * float(((model.b[m] - model.b_init[m]) ** 2).sum())
    return (dW, db, dgamma, dbeta), float(loss) + reg_loss, (V, Zs, Ys, F, Q, w_full, wq)


def train_projections(model: Model, train_data: dict, val_data: dict, args) -> dict:
    params = []
    for m in range(4):
        params.append(("W", m, model.W[m]))
    for m in range(4):
        params.append(("b", m, model.b[m]))
    for m in range(4):
        params.append(("g", m, model.gamma[m]))
    for m in range(4):
        params.append(("be", m, model.beta[m]))
    state = {(key, m): (np.zeros_like(p), np.zeros_like(p)) for key, m, p in params}
    best = None
    history = []
    for epoch in range(1, args.epochs + 1):
        grads, loss, _ = forward_backward(model, train_data, args.temp, args.reg)
        if grads is None:
            break
        dW, db, dgamma, dbeta = grads
        lr = args.lr * (0.5 * (1 + math.cos(math.pi * epoch / args.epochs)))
        step = 0
        for kind, m, p in params:
            if kind == "W":
                g = dW[m]
            elif kind == "b":
                g = db[m]
            elif kind == "g":
                g = dgamma[m]
            else:
                g = dbeta[m]
            if g is None:
                g = np.zeros_like(p)
            # gradient clipping per tensor
            gn = float(np.sqrt((g ** 2).sum()))
            if gn > 5.0:
                g = g * (5.0 / gn)
            m1, m2 = state[(kind, m)]
            b1, b2, eps = 0.9, 0.999, 1e-8
            m1 *= b1
            m1 += (1 - b1) * g
            m2 *= b2
            m2 += (1 - b2) * (g * g)
            mhat = m1 / (1 - b1 ** epoch)
            vhat = m2 / (1 - b2 ** epoch)
            p -= lr * mhat / (np.sqrt(vhat) + eps)
        if epoch % args.eval_every == 0 or epoch == args.epochs:
            vgrads, vloss, _ = forward_backward(model, val_data, args.temp, args.reg)
            history.append({"epoch": epoch, "train_loss": float(loss), "val_loss": float(vloss)})
            print(f"epoch {epoch}: train {loss:.4f} val {vloss:.4f}", file=sys.stderr)
            if best is None or vloss < best[0]:
                best = (float(vloss), epoch, {"W": [w.copy() for w in model.W],
                                              "b": [x.copy() for x in model.b],
                                              "gamma": [x.copy() for x in model.gamma],
                                              "beta": [x.copy() for x in model.beta]})
    if best is not None and args.restore_best:
        _, epoch, snap = best
        model.W = [w.copy() for w in snap["W"]]
        model.b = [x.copy() for x in snap["b"]]
        model.gamma = [x.copy() for x in snap["gamma"]]
        model.beta = [x.copy() for x in snap["beta"]]
        print(f"restored best epoch {epoch}", file=sys.stderr)
    return {"history": history, "best_epoch": best[1] if best else None}


# --------------------------------------------------------------------------- training aux


def gradient_check(model: Model, data: dict, eps: float = 1e-6) -> float:
    """Finite-difference check of a few entries of W_text/gamma/beta (debug)."""
    grads, loss0, _ = forward_backward(model, data, 0.1, 0.0)
    dW, db, dgamma, dbeta = grads
    worst = 0.0
    for view in range(4):
        W = model.W[view]
        for (r, c) in [(0, 0), (10 % W.shape[0], 3 % W.shape[1]), (200 % W.shape[0], 5 % W.shape[1])]:
            old = W[r, c]
            W[r, c] = old + eps
            _, lp, _ = forward_backward(model, data, 0.1, 0.0)
            W[r, c] = old - eps
            _, lm, _ = forward_backward(model, data, 0.1, 0.0)
            W[r, c] = old
            num = (lp - lm) / (2 * eps)
            ana = float(dW[view][r, c])
            worst = max(worst, abs(num - ana) / max(1e-8, abs(num) + abs(ana)))
    return worst


# --------------------------------------------------------------------------- ranking objective


def objective_from_metrics(metrics: dict):
    """Multi-subset validation objective used for hyperparameter search."""
    def m(sub, key):
        return metrics.get(sub, {}).get(key, 0.0)
    return (
        0.20 * m("all", "mrr10") + 0.10 * m("all", "p5")
        + 0.25 * m("degraded", "mrr10") + 0.25 * m("degraded", "p5")
        + 0.20 * m("mixed", "mrr10") + 0.10 * m("mixed", "p5")
        + 0.15 * m("text_rich", "p5") + 0.10 * m("text_rich", "mrr10")
    )


def eval_config(encoded, model: Model, split_names: list[str], lang=None,
                subsets=("all", "text_rich", "textless", "mixed", "degraded"),
                cache_base: dict | None = None, per_query: bool = False):
    ctx = RankContext(encoded, model, use_learned=True)
    out = {}
    for sub in subsets:
        qs = select_queries(encoded, split_names, sub, lang)
        out[sub] = evaluate_queries(ctx, qs, encoded, sub, cache=None)
    return out, ctx


def search_hyperparams(encoded, model: Model, split_names, args):
    """Coordinate search on val: enrichment beta, fusion logits, RRF and tau.

    The degraded validation sample is balanced by kind (at most two text_rich queries per
    cluster/source root) so selection reflects the hard degraded subsets rather than the easy
    text-rich majority. Selection maximizes the base multi-subset objective plus an explicit
    non-negative degraded enrichment-gain bonus against the same model with beta=0 (the gate's
    no-enrichment ablation). Enrichment beta is searched first and last so logits/RRF/tau are
    chosen jointly with the inferred-view path rather than after it.
    """
    val_subsets = ("all", "text_rich", "mixed", "degraded")
    ctx = RankContext(encoded, model, use_learned=True)
    queries = {}
    for sub in val_subsets:
        qs = select_queries(encoded, split_names, sub)
        if sub == "degraded":
            qs = cap_by_group(encoded, qs, 2, only_kinds={"text_rich"})
        if args.quick:
            qs = qs[:90]
        elif len(qs) > 180:
            stride = max(1, len(qs) // 180)
            qs = qs[::stride][:180]
        queries[sub] = qs
    log_rows = []
    ne_cache: dict[tuple, dict] = {}

    def compute():
        metrics = {}
        cache = {}
        for sub in val_subsets:
            metrics[sub] = evaluate_queries(ctx, queries[sub], encoded, sub, cache=cache)
        base_obj = objective_from_metrics(metrics)
        gain_mrr = 0.0
        gain_p5 = 0.0
        if any(b > 0 for b in model.enrich_beta):
            state_key = (tuple(round(float(x), 9) for x in model.logits),
                         tuple(round(float(x), 9) for x in model.rrf_weights),
                         tuple(model.similarity["fusion"]))
            ne = ne_cache.get(state_key)
            if ne is None:
                nem = copy.copy(model)
                nem.enrich_beta = np.zeros(VIEW_COUNT, dtype=np.float64)
                ctx_ne = copy.copy(ctx)
                ctx_ne.model = nem
                ne_cache.clear()
                ne = evaluate_queries(ctx_ne, queries["degraded"], encoded, "degraded",
                                      cache={})
                ne_cache[state_key] = ne
            gain_mrr = metrics["degraded"]["mrr10"] - ne["mrr10"]
            gain_p5 = metrics["degraded"]["p5"] - ne["p5"]
        search_obj = (base_obj + 2.0 * max(0.0, gain_mrr)
                      + 1.0 * max(0.0, gain_p5))
        return search_obj, base_obj, gain_mrr, gain_p5

    def score():
        search_obj, base_obj, gain_mrr, gain_p5 = compute()
        log_rows.append({
            "objective": search_obj,
            "base_objective": base_obj,
            "enrichment_gain_degraded_mrr10": gain_mrr,
            "enrichment_gain_degraded_p5": gain_p5,
            "logits": [float(x) for x in model.logits],
            "beta": [float(x) for x in model.enrich_beta],
            "weights": [float(x) for x in model.rrf_weights],
            "tau_q16": model.similarity["fusion"][0],
        })
        return search_obj

    def beta_pass(best: float) -> float:
        for view in range(4):
            cur = float(model.enrich_beta[view])
            for cand in (0.0, 125.0, 250.0, 375.0, 500.0, 750.0):
                if cand == cur:
                    continue
                model.enrich_beta[view] = cand
                s = score()
                if s > best + 1e-9:
                    best = s
                    cur = cand
                else:
                    model.enrich_beta[view] = cur
        return best

    model.enrich_beta = np.zeros(VIEW_COUNT, dtype=np.float64)
    best = score()
    # 1. enrichment beta first (at neutral logits/fused-only RRF)
    best = beta_pass(best)
    # 2. fusion logits: coarse coordinate ascent with the selected enrichment active
    for _pass in range(2):
        for view in range(4):
            cur = float(model.logits[view])
            for delta in (-1.0, -0.5, 0.5, 1.0):
                cand = cur + delta
                if cand < -2.0 or cand > 3.0:
                    continue
                model.logits[view] = cand
                ctx.refresh_logits()
                s = score()
                if s > best + 1e-9:
                    best = s
                    cur = cand
                else:
                    model.logits[view] = cur
                    ctx.refresh_logits()
    # 3. refine enrichment beta after logits
    best = beta_pass(best)
    # 4. RRF weights (fused weight fixed at 1000; search per-view weights)
    model.rrf_weights[0] = 1000.0
    for view_idx in range(1, 5):
        cur = float(model.rrf_weights[view_idx])
        for cand in (0.0, 150.0, 300.0, 500.0, 750.0, 1000.0):
            if cand == cur:
                continue
            model.rrf_weights[view_idx] = cand
            s = score()
            if s > best + 1e-9:
                best = s
                cur = cand
            else:
                model.rrf_weights[view_idx] = cur
    # 5. fusion threshold tau on the validation split
    tau_cur = model.similarity["fusion"][0]
    for cosine in TAU_GRID_COS:
        tau = br.tau_q16_from_cos(cosine)
        model.similarity["fusion"] = (tau, KMAX_DEFAULT)
        ctx._eff_cache.clear()
        s = score()
        if s > best + 1e-9:
            best = s
            tau_cur = tau
        else:
            model.similarity["fusion"] = (tau_cur, KMAX_DEFAULT)
            ctx._eff_cache.clear()
    model.similarity["fusion"] = (tau_cur, KMAX_DEFAULT)
    # 6. final enrichment beta refinement after tau/RRF
    best = beta_pass(best)
    return best, log_rows


def calibrate_view_thresholds(encoded, split_names, max_nodes: int = 480):
    """Per-view similarity.v3 thresholds via edge F1 on a deterministic training-pool sample."""
    present = [e.index for e in encoded
               if e.node.get("split") in split_names and e.mask != 0]
    if len(present) > max_nodes:
        step = len(present) / max_nodes
        present = [present[min(len(present) - 1, int(round(k * step)))]
                   for k in range(max_nodes)]
    idx_list = sorted(set(present))
    n = len(idx_list)
    cluster = np.array([encoded[i].cluster for i in idx_list], dtype=object)
    eq = (cluster[:, None] == cluster[None, :])
    np.fill_diagonal(eq, False)
    label_pairs = int(eq.sum() // 2)
    out = {}
    for view, name in enumerate(VIEW_NAMES):
        rows = [k for k, i in enumerate(idx_list) if encoded[i].mask & (1 << view)]
        if not rows:
            out[name] = {"tau_q16": 11111, "kmax": KMAX_DEFAULT, "edge_f1_milli": 0, "edges": 0}
            continue
        M = np.asarray([encoded[idx_list[k]].views[view] for k in rows], dtype=np.float64)
        cos = M @ M.T
        C = np.clip(np.floor(np.clip(cos, 0.0, 1.0) * 65535.0 + 0.5), 0, 65535).astype(np.int64)
        np.fill_diagonal(C, -1)
        sub_eq = eq[np.ix_(rows, rows)]
        sub_pairs = int(sub_eq.sum() // 2)
        order = np.argsort(-C, axis=1, kind="stable")
        best_row = None
        for cosine in TAU_GRID_COS:
            tau = br.tau_q16_from_cos(cosine)
            adj = C >= tau
            E = np.zeros_like(adj, dtype=bool)
            for r in range(len(rows)):
                cand = order[r]
                cand = cand[adj[r, cand]][:KMAX_DEFAULT]
                E[r, cand] = True
            edges = int(E.sum())
            hits = int((E & sub_eq).sum())
            prec = round(1000 * hits / edges) if edges else 0
            covered = E | E.T
            rh = int((covered & sub_eq).sum() // 2)
            rec = round(1000 * rh / sub_pairs) if sub_pairs else 0
            f1 = round(2 * prec * rec / (prec + rec)) if (prec + rec) else 0
            row = (f1, prec, tau, edges)
            if best_row is None or row > best_row:
                best_row = row
        out[name] = {"tau_q16": best_row[2], "kmax": KMAX_DEFAULT,
                     "edge_f1_milli": best_row[0], "edges": best_row[3]}
    return out


# --------------------------------------------------------------------------- pack encoding


def pack_header(kind: str, config: dict, similarity_rows: list[dict],
                tensor_specs: list[dict], corpus_sha: str, corpus_id: str,
                seed: int, git_id: str, training: dict) -> dict:
    return {
        "format": WEIGHTS_VERSION,
        "kind": kind,
        "operator_version": WEIGHTS_OPERATOR_VERSION,
        "pack_id": "gorca-own-weights-real-v1",
        "pack_version": "1.0.0",
        "feature_schema": (
            "gorca.features.hash.v1:text=HashNgramV1/256,struct=HashNgramV1/64,"
            "layout=HashLayout/64,code=HashCode/64"
        ),
        "encoders": {"text": "HashNgramV1", "struct": "HashNgramV1",
                     "layout": "HashLayout", "code": "HashCode"},
        "contracts": {"fusion": "fusion.v1", "enrich": "enrich.v1",
                      "related": "related.v2", "similarity": WEIGHTS_SIMILARITY_VERSION},
        "corpus_id": corpus_id,
        "corpus_sha256": corpus_sha,
        "seed": seed,
        "script": SCRIPT_ID,
        "git_id": git_id,
        "licence": LICENCE,
        "provenance_note": PROVENANCE_NOTE,
        "similarity": {"version": WEIGHTS_SIMILARITY_VERSION, "entries": similarity_rows},
        "tensors": tensor_specs,
        "training": training,
    }


def encode_pack(kind: str, header: dict, tensors: dict[str, tuple[list[int], list[float]]]) -> bytes:
    sorted_ids = sorted(tensors)
    specs = []
    cursor = 0
    payload = bytearray()
    for tid in sorted_ids:
        dims, values = tensors[tid]
        numel = 1
        for d in dims:
            numel *= d
        if numel != len(values):
            raise ValueError(f"tensor {tid} shape mismatch")
        if any(not math.isfinite(float(v)) for v in values):
            raise ValueError(f"tensor {tid} non-finite")
        specs.append({"id": tid, "dims": dims, "offset": cursor})
        blob = bytearray()
        for v in values:
            blob.extend(struct.pack("<f", f32(float(v))))
        payload.extend(blob)
        pad = (-len(blob)) % ALIGN
        payload.extend(b"\x00" * pad)
        cursor = len(payload)
    full_header = dict(header)
    full_header["tensors"] = specs
    full_header["kind"] = kind
    header_bytes = json.dumps(full_header, sort_keys=True, separators=(",", ":"),
                              ensure_ascii=False).encode("utf-8")
    if len(header_bytes) > 256 * 1024:
        raise ValueError("header too large")
    data_start = (12 + len(header_bytes) + ALIGN - 1) // ALIGN * ALIGN
    out = bytearray()
    out.extend(WEIGHTS_MAGIC)
    out.extend(struct.pack("<H", WEIGHTS_FORMAT_VERSION))
    out.extend(bytes([{"own": 0, "degtyar_adapter": 1}[kind], 0]))
    out.extend(struct.pack("<I", len(header_bytes)))
    out.extend(header_bytes)
    out.extend(b"\x00" * (data_start - len(out)))
    out.extend(payload)
    out.extend(hashlib.sha256(out).digest())
    return bytes(out)


def build_tensors(model: Model) -> dict[str, tuple[list[int], list[float]]]:
    tensors = {}
    for view, name in enumerate(VIEW_NAMES):
        dim = BLOCK_DIMS[view]
        W = np.asarray(model.W[view], dtype=np.float32).reshape(-1)
        tensors[f"projection.W.{name}"] = ([COMMON_DIM, dim], W.tolist())
        # Rust fixed_projection computes f64 accumulation over f32 matrix/vector and casts f32.
        tensors[f"projection.b.{name}"] = ([COMMON_DIM],
                                           np.asarray(model.b[view], dtype=np.float32).tolist())
        tensors[f"layernorm.gamma.{name}"] = ([COMMON_DIM],
                                              np.asarray(model.gamma[view], dtype=np.float32).tolist())
        tensors[f"layernorm.beta.{name}"] = ([COMMON_DIM],
                                             np.asarray(model.beta[view], dtype=np.float32).tolist())
    tensors["fusion.logits"] = ([VIEW_COUNT], [float(f32(x)) for x in model.logits])
    tensors["enrich.beta_milli"] = ([VIEW_COUNT],
                                    [float(f32(max(0.0, min(1000.0, x)))) for x in model.enrich_beta])
    tensors["rank.rrf_weights"] = ([6],
                                   [float(f32(max(0.0, min(1000.0, x)))) for x in model.rrf_weights])
    return tensors


# --------------------------------------------------------------------------- report helpers


def cap_by_group(encoded, queries, cap, only_kinds=None):
    counts = defaultdict(int)
    out = []
    for qi, qm in queries:
        e = encoded[qi]
        if only_kinds is not None and e.node.get("kind") not in only_kinds:
            out.append((qi, qm))
            continue
        key = (e.cluster, e.node.get("source", "").split("-")[0])
        if counts[key] < cap:
            counts[key] += 1
            out.append((qi, qm))
    return out


def stride_cap(queries, cap):
    if cap is None or len(queries) <= cap:
        return queries
    step = len(queries) / cap
    idx = [min(len(queries) - 1, int(round(k * step))) for k in range(cap)]
    seen = set()
    out = []
    for i in idx:
        if i not in seen:
            seen.add(i)
            out.append(queries[i])
    return out


def make_contexts(encoded, model: Model):
    learned_ctx = RankContext(encoded, model, use_learned=True)
    base_ctx = RankContext(encoded, model, use_learned=False)
    no_enrich = Model(model.seed)
    no_enrich.W = [w.copy() for w in model.W]
    no_enrich.b = [x.copy() for x in model.b]
    no_enrich.gamma = [x.copy() for x in model.gamma]
    no_enrich.beta = [x.copy() for x in model.beta]
    no_enrich.logits = model.logits.copy()
    no_enrich.enrich_beta = np.zeros(VIEW_COUNT)
    no_enrich.rrf_weights = model.rrf_weights.copy()
    no_enrich.similarity = dict(model.similarity)
    no_enrich_ctx = RankContext(encoded, no_enrich, use_learned=True)
    return {"learned": learned_ctx, "base": base_ctx, "no_enrich": no_enrich_ctx}


def report_split(encoded, model: Model, split_names, languages, contexts, caches,
                 full_detail=False, query_cap=None):
    learned_ctx = contexts["learned"]
    base_ctx = contexts["base"]
    no_enrich_ctx = contexts["no_enrich"]
    cache_l = caches["learned"]
    cache_b = caches["base"]
    cache_ne = caches["no_enrich"]

    subsets = ("all", "text_rich", "textless", "mixed", "degraded")
    metrics_l, metrics_b, metrics_ne, deltas = {}, {}, {}, {}
    for sub in subsets:
        qs = select_queries(encoded, split_names, sub)
        if sub == "degraded":
            qs = cap_by_group(encoded, qs, 2, only_kinds={"text_rich"})
        if query_cap is not None:
            qs = stride_cap(qs, query_cap)
        metrics_l[sub] = evaluate_queries(learned_ctx, qs, encoded, sub, cache=cache_l)
        metrics_b[sub] = evaluate_queries(base_ctx, qs, encoded, sub, cache=cache_b)
        metrics_ne[sub] = evaluate_queries(no_enrich_ctx, qs, encoded, sub, cache=cache_ne)
        deltas[sub] = paired_delta(metrics_l[sub], metrics_b[sub], DEFAULT_SEED + 11)
        deltas[sub]["vs_no_enrich"] = paired_delta(metrics_l[sub], metrics_ne[sub],
                                                    DEFAULT_SEED + 23)
    langs = {}
    for lang in languages:
        qs = select_queries(encoded, split_names, "all", lang)
        if query_cap is not None:
            qs = stride_cap(qs, query_cap)
        if not qs:
            continue
        ml = evaluate_queries(learned_ctx, qs, encoded, "all", cache=cache_l)
        mb = evaluate_queries(base_ctx, qs, encoded, "all", cache=cache_b)
        mne = evaluate_queries(no_enrich_ctx, qs, encoded, "all", cache=cache_ne)
        langs[lang] = {
            "learned": {k: ml[k] for k in ("n", "mrr10", "p5", "p10", "recall10", "inferred_queries")},
            "v2_baseline": {k: mb[k] for k in ("n", "mrr10", "p5", "p10", "recall10", "inferred_queries")},
            "no_enrich": {k: mne[k] for k in ("n", "mrr10", "p5", "p10", "recall10", "inferred_queries")},
            "delta_vs_v2": paired_delta(ml, mb, DEFAULT_SEED + 31),
        }
    src_out = {}
    ablations = {}
    if full_detail:
        sources = sorted({e.node.get("source", "").split("-")[0] for e in encoded
                          if e.node.get("split") in split_names})
        for src in sources:
            if not src:
                continue
            qs = [(i, qm) for i, qm in select_queries(encoded, split_names, "all")
                  if encoded[i].node.get("source", "").split("-")[0] == src]
            if not qs:
                continue
            ml = evaluate_queries(learned_ctx, qs, encoded, "all", cache=cache_l)
            mb = evaluate_queries(base_ctx, qs, encoded, "all", cache=cache_b)
            src_out[src] = {
                "n": ml["n"],
                "learned_mrr10": ml["mrr10"], "learned_p5": ml["p5"],
                "v2_mrr10": mb["mrr10"], "v2_p5": mb["p5"],
                "delta": paired_delta(ml, mb, DEFAULT_SEED + 41),
            }
        for sub in ("mask_text", "mask_struct", "mask_layout", "mask_code",
                    "mask_text_struct", "mask_struct_layout", "mask_layout_code",
                    "mask_text_code"):
            qs = select_queries(encoded, split_names, sub)
            qs = cap_by_group(encoded, qs, 2)
            if not qs:
                continue
            ml = evaluate_queries(learned_ctx, qs, encoded, sub, cache=cache_l)
            mb = evaluate_queries(base_ctx, qs, encoded, sub, cache=cache_b)
            mne = evaluate_queries(no_enrich_ctx, qs, encoded, sub, cache=cache_ne)
            ablations[sub] = {
                "n": ml["n"],
                "learned": {k: ml[k] for k in ("mrr10", "p5", "p10", "recall10", "inferred_queries")},
                "v2_baseline": {k: mb[k] for k in ("mrr10", "p5", "p10", "recall10", "inferred_queries")},
                "no_enrich": {k: mne[k] for k in ("mrr10", "p5", "p10", "recall10")},
                "delta_vs_v2": paired_delta(ml, mb, DEFAULT_SEED + 53),
            }

    def strip(m):
        return {k: v for k, v in m.items() if not k.startswith("per_query_")}
    return {
        "learned": {k: strip(v) for k, v in metrics_l.items()},
        "v2_baseline": {k: strip(v) for k, v in metrics_b.items()},
        "no_enrich": {k: strip(v) for k, v in metrics_ne.items()},
        "delta_vs_v2": deltas,
        "languages": langs,
        "sources": src_out,
        "view_ablations": ablations,
        "delta_degraded_vs_no_enrich": deltas["degraded"].get("vs_no_enrich"),
        "one_nn": {"learned": one_nn(learned_ctx, encoded, split_names),
                   "v2_baseline": one_nn(base_ctx, encoded, split_names)},
    }


def gate_checks(rep: dict) -> dict:
    """Held-out gate mirroring weights_gates.rs + ADR-0039 §6.2 (bootstrap CI)."""
    l = rep["learned"]
    b = rep["v2_baseline"]
    d = rep["delta_vs_v2"]
    langs = rep["languages"]
    checks = {}
    checks["text_rich_p5_floor_0_60"] = l["text_rich"]["p5"] >= 0.60
    checks["text_rich_p5_no_regression"] = l["text_rich"]["p5"] >= b["text_rich"]["p5"]
    checks["text_rich_mrr10_no_regression"] = l["text_rich"]["mrr10"] >= b["text_rich"]["mrr10"]
    for lang, floor in (("en", 0.60), ("ru", 0.55)):
        if lang in langs:
            lv = langs[lang]["learned"]
            bv = langs[lang]["v2_baseline"]
            checks[f"{lang}_p5_floor_{floor}"] = lv["p5"] >= floor
            checks[f"{lang}_mrr10_no_regression"] = lv["mrr10"] >= bv["mrr10"]
            checks[f"{lang}_p5_no_regression"] = lv["p5"] >= bv["p5"]
    degraded_n = l["degraded"]["n"]
    checks["degraded_n_at_least_10"] = degraded_n >= 10
    checks["degraded_gain_bootstrap_ci_excludes_zero"] = bool(
        d["degraded"]["mrr10_bootstrap"]["low_gt_zero"]
        or d["degraded"]["p5_bootstrap"]["low_gt_zero"])
    checks["mixed_mrr10_gain_bootstrap_ci_excludes_zero"] = bool(
        d["mixed"]["mrr10_bootstrap"]["low_gt_zero"])
    ne = rep.get("delta_degraded_vs_no_enrich") or {}
    ne_boot = (ne.get("mrr10_bootstrap") or {})
    ne_norm = (ne.get("mrr10_normal") or {})
    checks["degraded_mrr10_vs_no_enrich_bootstrap_ci_low_gt_zero"] = bool(
        ne_boot.get("low_gt_zero", False))
    checks["degraded_mrr10_vs_no_enrich_normal_ci_low_gt_zero"] = bool(
        ne_norm.get("ci95_low", -1.0) > 0.0)
    met = all(bool(v) for v in checks.values())
    return {"checks": checks, "met": met}


# --------------------------------------------------------------------------- main


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--corpus", required=True)
    ap.add_argument("--out-pack", required=True)
    ap.add_argument("--out-report", required=True)
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--init", choices=["blocked", "aligned", "dense_aligned"], default="dense_aligned")
    ap.add_argument("--epochs", type=int, default=60)
    ap.add_argument("--lr", type=float, default=0.01)
    ap.add_argument("--reg", type=float, default=5e-4)
    ap.add_argument("--temp", type=float, default=0.10)
    ap.add_argument("--eval-every", type=int, default=10)
    ap.add_argument("--no-train", action="store_true")
    ap.add_argument("--restore-best", action="store_true", default=True)
    ap.add_argument("--no-restore-best", dest="restore_best", action="store_false")
    ap.add_argument("--search-hyperparams", action="store_true", default=True)
    ap.add_argument("--no-search-hyperparams", dest="search_hyperparams", action="store_false")
    ap.add_argument("--gradient-check", action="store_true")
    ap.add_argument("--quick", action="store_true", help="smaller epochs/search for smoke tests")
    args = ap.parse_args()
    if args.quick:
        args.epochs = min(args.epochs, 8)
        args.eval_every = min(args.eval_every, 4)

    import time as _time
    t0 = _time.monotonic()
    def tick(msg):
        print(f"[{_time.monotonic()-t0:6.1f}s] {msg}", file=sys.stderr, flush=True)
    corpus_path = Path(args.corpus)
    corpus_bytes = corpus_path.read_bytes()
    corpus = json.loads(corpus_bytes)
    encoded = encode_nodes(corpus)
    print(f"encoded {len(encoded)} nodes, {sum(1 for e in encoded if e.mask)} with views",
          file=sys.stderr)
    tick("encoded")
    print("split counts: " + ", ".join(
        f"{s}={sum(1 for e in encoded if e.node.get('split') == s)}"
        for s in ("fit", "val", "heldout", "aux")), file=sys.stderr)

    model = Model(args.seed)
    np.random.seed(args.seed)
    if args.init == "blocked":
        model.init_blocked()
    elif args.init == "aligned":
        model.init_aligned()
    else:
        model.init_dense_aligned(args.seed)

    if args.gradient_check:
        data = build_train_arrays(encoded, {"fit"})
        worst = gradient_check(model, data)
        print(f"gradient check worst rel error: {worst:.3e}", file=sys.stderr)

    train_data = build_train_arrays(encoded, {"fit"})
    val_data = build_train_arrays(encoded, {"val"})
    train_meta = {"epochs": 0}
    if not args.no_train and len(train_data["idxs"]) > 0 and len(val_data["idxs"]) > 0:
        tick(f"training projections on {len(train_data['idxs'])} nodes")
        train_meta = train_projections(model, train_data, val_data, args)
        tick("projection training done")
        train_meta["init"] = args.init
        train_meta["lr"] = args.lr
        train_meta["reg"] = args.reg
        train_meta["temp"] = args.temp
    else:
        train_meta["init"] = args.init
        train_meta["note"] = "projection training skipped"

    search_log = []
    if args.search_hyperparams:
        print("searching fusion/enrichment/RRF/tau hyperparameters on val topics...",
              file=sys.stderr)
        tick("search start")
        best_obj, search_log = search_hyperparams(encoded, model, {"val"}, args)
        tick("search done")
        print(f"search best val objective {best_obj:.5f}; logits={model.logits.tolist()} "
              f"beta={model.enrich_beta.tolist()} weights={model.rrf_weights.tolist()} "
              f"tau={model.similarity['fusion']}", file=sys.stderr)
    # per-view thresholds calibrated on the fit+val training pool (never held-out)
    view_cal = calibrate_view_thresholds(encoded, {"fit", "val"})
    for name in VIEW_NAMES:
        model.similarity[name] = (view_cal[name]["tau_q16"], view_cal[name]["kmax"])
    similarity_rows = [
        {"space": space, "tau_q16": int(model.similarity[space][0]),
         "kmax": int(model.similarity[space][1])}
        for space in ALL_SPACES
    ]

    # Reports: final held-out untouched during all selection above.
    languages = corpus.get("languages") or ["en", "ru", "de", "zh", "ar"]
    tick("building contexts")
    contexts = make_contexts(encoded, model)
    tick("contexts built")
    caches = {"learned": {}, "base": {}, "no_enrich": {}}
    tick("evaluating held-out")
    heldout = report_split(encoded, model, {"heldout"}, languages, contexts, caches,
                           full_detail=True, query_cap=None)
    tick("held-out done")
    print("evaluating fit/val (sampled reports)...", file=sys.stderr)
    fit = report_split(encoded, model, {"fit"}, languages, contexts, caches,
                       full_detail=False, query_cap=100)
    val = report_split(encoded, model, {"val"}, languages, contexts, caches,
                       full_detail=False, query_cap=100)
    tick("fit/val done")
    gate = gate_checks(heldout)

    # Pack
    tensors = build_tensors(model)
    git_id = "unknown"
    try:
        git_id = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "--short=8", "HEAD"],
                                capture_output=True, text=True, timeout=10).stdout.strip() or "unknown"
    except Exception:
        pass
    corpus_id = corpus.get("corpus_id", "gorca.local.corpus")
    corpus_sha = hashlib.sha256(corpus_bytes).hexdigest()
    config = {
        "init": args.init,
        "epochs": args.epochs if not args.no_train else 0,
        "lr": args.lr,
        "reg": args.reg,
        "temp": args.temp,
        "seed": args.seed,
        "best_epoch": train_meta.get("best_epoch"),
        "fusion_logits": [float(f32(x)) for x in model.logits],
        "enrich_beta_milli": [float(f32(x)) for x in model.enrich_beta],
        "rrf_weights_milli": [float(f32(x)) for x in model.rrf_weights],
    }
    training = {
        "objective": "masked_fused_info_nce+LN_projections+coordinate_search",
        "split": "fit topics t01-t08 (projection training), val t09-t12 (selection), heldout t13-t16",
        "search_candidates": len(search_log),
        "best_epoch": train_meta.get("best_epoch"),
        "train_loss_history": train_meta.get("history", [])[-10:],
    }
    header = pack_header("own", config, similarity_rows, [], corpus_sha, corpus_id,
                         args.seed, git_id, training)
    pack = encode_pack("own", header, tensors)
    pack_path = Path(args.out_pack).expanduser()
    pack_path.parent.mkdir(parents=True, exist_ok=True)
    pack_path.write_bytes(pack)
    pack_sha = hashlib.sha256(pack).hexdigest()
    # Reproducibility: re-encode the same tensors and compare byte-for-byte.
    pack2 = encode_pack("own", header, build_tensors(model))
    repro_equal = hashlib.sha256(pack2).hexdigest() == pack_sha

    report = {
        "schema": "gorca.weights.eval.v2",
        "corpus_id": corpus_id,
        "corpus_sha256": corpus_sha,
        "corpus_path": str(corpus_path),
        "corpus_nodes": len(encoded),
        "pack_file": str(pack_path),
        "pack_sha256": pack_sha,
        "pack_bytes": len(pack),
        "seed": args.seed,
        "config": config,
        "similarity_v3": similarity_rows,
        "view_calibration_train": view_cal,
        "split": {"fit_topics": corpus["topics"]["fit"], "val_topics": corpus["topics"]["val"],
                  "heldout_topics": corpus["topics"]["heldout"]},
        "metrics": {"fit": fit, "val": val, "heldout": heldout},
        "gate": gate,
        "pack_gate_qualified": gate["met"],
        "reproducibility": {"deterministic_reencode_equal": repro_equal},
        "search_log": search_log[-120:],
        "heldout_degraded_mrr10_delta_vs_no_enrich": (
            heldout["delta_vs_v2"]["degraded"]["vs_no_enrich"]["mrr10_bootstrap"]),
        "heldout_degraded_mrr10_delta_vs_no_enrich_normal": (
            heldout["delta_vs_v2"]["degraded"]["vs_no_enrich"]["mrr10_normal"]),
        "gate_status": {
            "adr_criterion": (
                "ADR-0039 §6.2: held-out no regression vs hash baseline on text-rich/en/ru "
                "and positive gain with 95% bootstrap CI excluding zero on degraded/multimodal; "
                "plus strict no-enrichment ablation CI > 0 (weight/gates parity)"),
            "met": gate["met"],
            "failed_checks": sorted(k for k, v in gate["checks"].items() if not v),
            "checks": gate["checks"],
        },
        "limits": (
            "Local synthetic scenario corpus rendered through real local apps in private "
            "sessions; projection training uses fit topics only, selection uses val topics, "
            "held-out topics are reported once. Python mirrors Rust f64/f32; authoritative "
            "runtime metric check is run by the Rust candidate test."
        ),
    }
    report_path = Path(args.out_report).expanduser()
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")

    summary = {
        "pack": str(pack_path),
        "pack_sha256": pack_sha,
        "pack_bytes": len(pack),
        "gate_met": gate["met"],
        "checks": gate["checks"],
        "heldout_all": heldout["learned"]["all"],
        "heldout_v2_all": heldout["v2_baseline"]["all"],
        "heldout_degraded": heldout["learned"]["degraded"],
        "heldout_v2_degraded": heldout["v2_baseline"]["degraded"],
        "heldout_mixed": heldout["learned"]["mixed"],
        "heldout_v2_mixed": heldout["v2_baseline"]["mixed"],
        "heldout_degraded_delta_vs_v2": heldout["delta_vs_v2"]["degraded"]["mrr10_bootstrap"],
        "heldout_mixed_delta_vs_v2": heldout["delta_vs_v2"]["mixed"]["mrr10_bootstrap"],
        "heldout_degraded_delta_vs_no_enrich": heldout["delta_degraded_vs_no_enrich"],
        "heldout_languages": {k: {kk: v["learned"][kk] for kk in ("n", "mrr10", "p5")}
                              for k, v in heldout["languages"].items()},
        "config": config,
    }
    tick("report written")
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
