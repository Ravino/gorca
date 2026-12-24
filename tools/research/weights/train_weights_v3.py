#!/usr/bin/env python3
"""Build and evaluate a `gorca.weights.v2` candidate on the real-app corpus (ADR-0039 §6, 0.9c).

This script does **not** overwrite the verified v1 candidate. It reads a verified
`gorca.weights.v1` pack and the local corpus, writes a deterministic v2 pack that keeps the
trained v1 projections/fusion/enrichment/RRF and adds the v2 attention tensors
(`attention.W.*` identity, `attention.a.*` zero -> uniform neighbour attention) plus
`similarity.v4` rows. It then evaluates the hash baseline (closed form), learned v1 and learned
v2 on held-out topics, with IR metrics (MRR@10, P@5, P@10, Recall@10, 1-NN), Degtyar recovery
cosine for inferred views, query latency, and the `D(A)` helper (human-study data is absent, so
`D(A)` is computed only when an explicit `--task-metrics` JSON is supplied; the self-check
reproduces the ADR-0036 boundary vectors).

Outputs a new pack and JSON report; no network, no user data, deterministic order.

Usage:
    python3 tools/research/weights/train_weights_v3.py \
        --corpus ~/.local/share/gorca-training/corpus-v1/corpus.json \
        --base-pack ~/.local/share/gorca-training/artifacts/gorca-weights-real-v1c.gwgt \
        --out-pack ~/.local/share/gorca-training/artifacts/gorca-weights-real-v2.gwgt \
        --out-report ~/.local/share/gorca-training/artifacts/eval-report-real-v2.json
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import sys
import time
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tools" / "research" / "weights"))
sys.path.insert(0, str(ROOT / "tools" / "research" / "representation"))

import train_weights_v2 as tw  # noqa: E402

SCRIPT_ID = "tools/research/weights/train_weights_v3.py"
WEIGHTS_VERSION_V2 = "gorca.weights.v2"
WEIGHTS_FORMAT_VERSION_V2 = 2
OPERATOR_VERSION_V2 = "learned.v2"
SIMILARITY_VERSION_V4 = "similarity.v4"
ALIGN = 64
DA_METRICS = ("ilt", "irs", "fasr", "sci", "mre")
DA_EXAMPLE_BOUNDARIES = {
    "ilt": {"best": 8.0, "boundary": 14.0},
    "irs": {"best": 2.0, "boundary": 4.0},
    "fasr": {"best": 0.84, "boundary": 0.62},
    "sci": {"best": 0.90, "boundary": 0.65},
    "mre": {"best": 0.80, "boundary": 0.55},
}


def f32(x: float) -> float:
    return float(np.float32(x))


def parse_pack(path: Path) -> tuple[dict, dict[str, np.ndarray]]:
    blob = path.read_bytes()
    if blob[:4] != b"GWGT":
        raise ValueError("not a GWGT pack")
    version = struct.unpack_from("<H", blob, 4)[0]
    if version not in (1, 2):
        raise ValueError(f"unsupported pack version {version}")
    header_len = struct.unpack_from("<I", blob, 8)[0]
    header = json.loads(blob[12 : 12 + header_len].decode("utf-8"))
    data_start = (12 + header_len + ALIGN - 1) // ALIGN * ALIGN
    tensors: dict[str, np.ndarray] = {}
    for spec in header["tensors"]:
        dims = [int(d) for d in spec["dims"]]
        n = 1
        for d in dims:
            n *= d
        off = data_start + int(spec["offset"])
        vals = np.frombuffer(blob, dtype="<f4", count=n, offset=off).astype(np.float64)
        tensors[spec["id"]] = vals.reshape(dims) if len(dims) > 1 else vals
    return header, tensors


def encode_pack_v2(header: dict, tensors: dict[str, np.ndarray]) -> bytes:
    sorted_ids = sorted(tensors)
    specs = []
    cursor = 0
    payload = bytearray()
    for tid in sorted_ids:
        arr = np.asarray(tensors[tid])
        dims = [int(d) for d in arr.shape] if arr.ndim > 1 else [
            int(arr.shape[0]) if arr.ndim else 1
        ]
        vals = arr.astype(np.float32).reshape(-1)
        if vals.size != int(np.prod(dims)):
            raise ValueError(f"tensor {tid} shape mismatch")
        if not np.isfinite(vals).all():
            raise ValueError(f"tensor {tid} non-finite")
        specs.append({"id": tid, "dims": dims, "offset": cursor})
        blob = vals.astype("<f4").tobytes()
        payload.extend(blob)
        payload.extend(b"\x00" * ((-len(blob)) % ALIGN))
        cursor = len(payload)
    full_header = dict(header)
    full_header["tensors"] = specs
    full_header["kind"] = "own"
    header_bytes = json.dumps(
        full_header, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    if len(header_bytes) > 256 * 1024:
        raise ValueError("header too large")
    data_start = (12 + len(header_bytes) + ALIGN - 1) // ALIGN * ALIGN
    out = bytearray()
    out.extend(b"GWGT")
    out.extend(struct.pack("<H", WEIGHTS_FORMAT_VERSION_V2))
    out.extend(bytes([0, 0]))
    out.extend(struct.pack("<I", len(header_bytes)))
    out.extend(header_bytes)
    out.extend(b"\x00" * (data_start - len(out)))
    out.extend(payload)
    out.extend(hashlib.sha256(out).digest())
    return bytes(out)


def make_v2_pack(base_header: dict, base_tensors: dict[str, np.ndarray], seed: int) -> tuple[dict, dict[str, np.ndarray]]:
    tensors = {k: v.copy() for k, v in base_tensors.items()}
    eye = np.eye(tw.COMMON_DIM, dtype=np.float64)
    zeros = np.zeros(tw.COMMON_DIM, dtype=np.float64)
    for name in tw.VIEW_NAMES:
        tensors[f"attention.W.{name}"] = eye.copy()
        tensors[f"attention.a.{name}"] = zeros.copy()
    similarity_v4 = [
        {
            "space": row["space"],
            "tau_q16": int(row["tau_q16"]),
            "kmax": int(row["kmax"]),
        }
        for row in base_header["similarity"]["entries"]
    ]
    header = dict(base_header)
    header["format"] = WEIGHTS_VERSION_V2
    header["kind"] = "own"
    header["operator_version"] = OPERATOR_VERSION_V2
    header["pack_id"] = "gorca-own-weights-real-v2"
    header["pack_version"] = "1.0.0"
    header["seed"] = int(seed)
    header["script"] = SCRIPT_ID
    header["provenance_note"] = (
        "own clean-room v2 pack derived offline from the verified real-app v1 candidate on the "
        "local synthetic multilingual corpus (private sessions); v1 projections/fusion/enrichment/"
        "RRF retained, v2 attention tensors identity/zero (uniform neighbour attention) and "
        "similarity.v4 calibrated rows; no user data, no external weights, no network"
    )
    contracts = dict(header.get("contracts", {}))
    contracts["similarity"] = SIMILARITY_VERSION_V4
    header["contracts"] = contracts
    header["similarity"] = {"version": SIMILARITY_VERSION_V4, "entries": similarity_v4}
    return header, tensors


def model_from_tensors(tensors: dict[str, np.ndarray], header: dict) -> "tw.Model":
    model = tw.Model(int(header.get("seed", tw.DEFAULT_SEED)))
    for view, name in enumerate(tw.VIEW_NAMES):
        model.W.append(tensors[f"projection.W.{name}"].astype(np.float64))
        model.b.append(tensors[f"projection.b.{name}"].astype(np.float64))
        model.gamma.append(tensors[f"layernorm.gamma.{name}"].astype(np.float64))
        model.beta.append(tensors[f"layernorm.beta.{name}"].astype(np.float64))
    model.W_init = [w.copy() for w in model.W]
    model.b_init = [x.copy() for x in model.b]
    model.gamma_init = [x.copy() for x in model.gamma]
    model.beta_init = [x.copy() for x in model.beta]
    model.logits = tensors["fusion.logits"].astype(np.float64)
    model.enrich_beta = tensors["enrich.beta_milli"].astype(np.float64)
    model.rrf_weights = tensors["rank.rrf_weights"].astype(np.float64)
    model.similarity = {
        row["space"]: (int(row["tau_q16"]), int(row["kmax"]))
        for row in header["similarity"]["entries"]
    }
    return model


class RankV2(tw.RankContext):
    """Python mirror of the Rust learned v1/v2 enrichment modes.

    `mode="cosine"` matches closed-form/v1 enrichment (`alpha = cos / sum cos`);
    `mode="uniform"` matches v2 uniform attention (`W = I`, `a = 0`).
    """

    def __init__(self, encoded, model, mode: str = "uniform"):
        super().__init__(encoded, model, use_learned=True)
        self.mode = mode

    def infer(self, query_idx: int, qmask: int, allowed: np.ndarray):
        """Return (qfused, inferred_mask, inferred_views, q_eff) for diagnostics."""
        model = self.model
        qfused = self.fuse_query(query_idx, qmask)
        if qfused is None:
            return None, 0, {}, None
        tau_base, kmax = model.similarity["fusion"]
        pos = self.allowed_pos_cache.get(query_idx)
        if pos is None:
            pos = np.searchsorted(self.base_allowed, allowed)
        sims = np.einsum("ij,j->i", self.Fb, qfused)[pos]
        score_q16 = self.q16(sims)
        eff_arr = self.eff_table(qmask)[self.masks[allowed]]
        keep = np.nonzero((eff_arr >= 0) & (score_q16 >= eff_arr))[0]
        if len(keep) == 0:
            return qfused, 0, {}, qfused
        k_scores = score_q16[keep]
        k_nodes = allowed[keep]
        order = np.lexsort((k_nodes, -k_scores))[:kmax]
        neigh_nodes = k_nodes[order]
        neigh_scores = k_scores[order].astype(np.float64)
        residual = qfused.copy()
        inferred_mask = 0
        inferred_views: dict[int, np.ndarray] = {}
        for view in range(4):
            if qmask & (1 << view):
                continue
            beta = float(model.enrich_beta[view])
            if beta <= 0:
                continue
            sel = (neigh_scores > 0) & self.valid[view][neigh_nodes]
            if not sel.any():
                continue
            nidx = neigh_nodes[sel]
            ns = neigh_scores[sel]
            if self.mode == "uniform":
                alpha = np.ones(len(nidx), dtype=np.float64) / len(nidx)
            else:
                total = ns.sum()
                if total <= 0:
                    continue
                alpha = ns / total
            hhat = alpha @ self.V[view][nidx]
            residual += (beta / 1000.0) * hhat
            norm = float(np.sqrt((hhat ** 2).sum()))
            if norm <= 0:
                continue
            inferred_mask |= 1 << view
            inferred_views[view] = hhat / norm
        if inferred_mask == 0:
            return qfused, 0, {}, qfused
        rn = float(np.sqrt((residual ** 2).sum()))
        q_eff = residual / rn if rn > 0 else qfused
        return qfused, inferred_mask, inferred_views, q_eff

    def rank(self, query_idx: int, qmask: int, allowed: np.ndarray | None = None):
        if allowed is None:
            allowed = self.allowed_for(query_idx)
        if len(allowed) == 0:
            return [], 0
        model = self.model
        qfused, inferred_mask, inferred_views, q_eff = self.infer(query_idx, qmask, allowed)
        if qfused is None:
            return [], 0
        pos = self.allowed_pos_cache.get(query_idx)
        if pos is None:
            pos = np.searchsorted(self.base_allowed, allowed)
        sims = np.einsum("ij,j->i", self.Fb, qfused)[pos]
        weights = model.rrf_weights
        acc = np.zeros(self.n, dtype=np.float64)
        if inferred_mask:
            fsims = np.einsum("ij,j->i", self.Fb, q_eff)[pos]
        else:
            fsims = sims
        fscore = self.q16(fsims)
        order = np.lexsort((allowed, -fscore))
        if weights[0] > 0:
            acc[allowed[order]] += (weights[0] / 1000.0) / (
                tw.RRF_K + np.arange(1, len(order) + 1)
            )
        for view in range(4):
            qvec = self.V[view][query_idx] if (qmask & (1 << view)) else inferred_views.get(view)
            if qvec is None:
                continue
            wv = float(weights[1 + view])
            if wv <= 0:
                continue
            vvalid = self.valid[view][allowed]
            if not vvalid.any():
                continue
            vsel = allowed[vvalid]
            dot = np.einsum("ij,j->i", self.Vb[view], qvec)[pos[vvalid]]
            vorder = np.lexsort((vsel, -dot))
            acc[vsel[vorder]] += (wv / 1000.0) / (
                tw.RRF_K + np.arange(1, len(vorder) + 1)
            )
        present = acc[allowed] > 0
        if not present.any():
            return [], inferred_mask
        p_nodes = allowed[present]
        p_scores = acc[p_nodes]
        porder = np.lexsort((p_nodes, -p_scores))
        return [int(x) for x in p_nodes[porder]], inferred_mask


def evaluate_subset(ctx, encoded, split_names, subset: str, languages=("en", "ru", "de", "zh", "ar")):
    out = {}
    all_qs = tw.select_queries(encoded, split_names, subset)
    if subset == "degraded":
        all_qs = tw.cap_by_group(encoded, all_qs, 2, only_kinds={"text_rich"})
    for lang in (None,) + tuple(languages):
        qs = all_qs if lang is None else tw.select_queries(encoded, split_names, subset, lang)
        if subset == "degraded":
            qs = tw.cap_by_group(encoded, qs, 2, only_kinds={"text_rich"})
        if not qs:
            continue
        metrics = tw.evaluate_queries(ctx, qs, encoded, subset)
        key = "all_languages" if lang is None else lang
        out[key] = {
            k: metrics[k]
            for k in ("n", "mrr10", "p5", "p10", "recall10", "inferred_queries")
        }
    return out


def recovery(ctx: RankV2, encoded, split_names) -> dict:
    """Mean cosine between reconstructed and true held-out views on degraded queries."""
    by_view: dict[str, list[float]] = {name: [] for name in tw.VIEW_NAMES}
    for query_idx, qmask in tw.select_queries(encoded, split_names, "degraded"):
        allowed = ctx.allowed_for(query_idx)
        _, mask, inferred, _ = ctx.infer(query_idx, qmask, allowed)
        if mask == 0:
            continue
        for view in range(4):
            if not (mask & (1 << view)):
                continue
            if not ctx.valid[view][query_idx]:
                continue
            truth = ctx.V[view][query_idx]
            if float(np.sqrt((truth ** 2).sum())) <= 0:
                continue
            recon = inferred[view]
            by_view[tw.VIEW_NAMES[view]].append(float(np.dot(recon, truth)))
    report = {}
    total = []
    for name, values in by_view.items():
        if values:
            report[name] = {
                "n": len(values),
                "mean_cosine": float(np.mean(values)),
                "min_cosine": float(np.min(values)),
                "max_cosine": float(np.max(values)),
            }
            total.extend(values)
    report["all"] = {
        "n": len(total),
        "mean_cosine": float(np.mean(total)) if total else None,
    }
    return report


def latency_ms(ctx: RankV2, encoded, split_names, queries: int | None = None) -> dict:
    qs = tw.select_queries(encoded, split_names, "all")
    if queries is not None:
        qs = tw.stride_cap(qs, queries)
    samples = []
    for query_idx, qmask in qs:
        t0 = time.perf_counter()
        ctx.rank(query_idx, qmask)
        samples.append((time.perf_counter() - t0) * 1000.0)
    if not samples:
        return {"n": 0}
    samples.sort()
    def pct(p):
        k = min(len(samples) - 1, int(round(p * (len(samples) - 1))))
        return samples[k]
    return {
        "n": len(samples),
        "mean_ms": float(np.mean(samples)),
        "p50_ms": pct(0.50),
        "p95_ms": pct(0.95),
        "max_ms": max(samples),
        "note": "Python reference ranking wall time on held-out queries; runtime uses Rust.",
    }


def evaluate_da(task: dict, boundaries: dict, weights: dict | None = None) -> dict:
    if weights is None:
        weights = {m: 0.2 for m in DA_METRICS}
    terms = {}
    sum_sq = 0.0
    out_of_range = False
    for metric in DA_METRICS:
        value = float(task[metric])
        b = boundaries[metric]
        best = float(b["best"])
        boundary = float(b["boundary"])
        if not (math.isfinite(value) and math.isfinite(best) and math.isfinite(boundary)):
            raise ValueError("non-finite D(A) input")
        if abs(best - boundary) <= 1e-12:
            raise ValueError("degenerate D(A) boundary")
        w = float(weights[metric])
        if not math.isfinite(w) or w < 0:
            raise ValueError("invalid D(A) weight")
        dev = (value - best) / (boundary - best)
        oor = dev < 0.0 or dev > 1.0
        out_of_range |= oor
        sum_sq += w * dev * dev
        terms[metric] = {
            "value": value,
            "deviation": dev,
            "weight": w,
            "out_of_range": oor,
        }
    if abs(sum(float(weights[m]) for m in DA_METRICS) - 1.0) > 1e-9:
        raise ValueError("D(A) weights must sum to 1")
    return {
        "d": math.sqrt(sum_sq),
        "out_of_range": out_of_range,
        "terms": terms,
    }


def da_report(task_metrics_path: Path | None) -> dict:
    best_task = {m: DA_EXAMPLE_BOUNDARIES[m]["best"] for m in DA_METRICS}
    boundary_task = {m: DA_EXAMPLE_BOUNDARIES[m]["boundary"] for m in DA_METRICS}
    self_check = {
        "best_d": evaluate_da(best_task, DA_EXAMPLE_BOUNDARIES)["d"],
        "boundary_d": evaluate_da(boundary_task, DA_EXAMPLE_BOUNDARIES)["d"],
        "out_of_range_worse": evaluate_da(
            {m: DA_EXAMPLE_BOUNDARIES[m]["boundary"] + (DA_EXAMPLE_BOUNDARIES[m]["boundary"] - DA_EXAMPLE_BOUNDARIES[m]["best"]) for m in DA_METRICS},
            DA_EXAMPLE_BOUNDARIES,
        ),
    }
    out = {
        "formula": "delta_i=(a_i-best_i)/(boundary_i-best_i); D(A)=sqrt(sum_i w_i delta_i^2); w_i=0.2",
        "boundaries_schema": "explicit per-metric best/boundary; NASA-TLX (0-100, lower better) reported separately, never inside D(A)",
        "self_check": self_check,
        "study_data": "not_available",
        "task_result": None,
    }
    if task_metrics_path is not None:
        data = json.loads(task_metrics_path.read_text())
        out["study_data"] = "explicit_file"
        out["task_result"] = evaluate_da(
            data["metrics"], data["boundaries"], data.get("weights")
        )
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--corpus", required=True)
    ap.add_argument("--base-pack", required=True)
    ap.add_argument("--out-pack", required=True)
    ap.add_argument("--out-report", required=True)
    ap.add_argument("--seed", type=int, default=tw.DEFAULT_SEED)
    ap.add_argument("--task-metrics", default="")
    args = ap.parse_args()

    corpus_path = Path(args.corpus).expanduser()
    corpus_bytes = corpus_path.read_bytes()
    corpus = json.loads(corpus_bytes)
    encoded = tw.encode_nodes(corpus)
    base_header, base_tensors = parse_pack(Path(args.base_pack).expanduser())

    header_v2, tensors_v2 = make_v2_pack(base_header, base_tensors, args.seed)
    pack_bytes = encode_pack_v2(header_v2, tensors_v2)
    pack_path = Path(args.out_pack).expanduser()
    pack_path.parent.mkdir(parents=True, exist_ok=True)
    pack_path.write_bytes(pack_bytes)
    pack_sha = hashlib.sha256(pack_bytes).hexdigest()
    # Deterministic re-encode check.
    header2, tensors2 = make_v2_pack(base_header, base_tensors, args.seed)
    repro_equal = encode_pack_v2(header2, tensors2) == pack_bytes

    model_v1 = model_from_tensors(base_tensors, base_header)
    model_v2 = model_from_tensors(tensors_v2, header_v2)
    hash_ctx = tw.RankContext(encoded, model_v1, use_learned=False)
    v1_ctx = RankV2(encoded, model_v1, mode="cosine")
    v2_ctx = RankV2(encoded, model_v2, mode="uniform")

    subsets = ("all", "text_rich", "textless", "mixed", "degraded")
    heldout = {
        "hash_closed_form": {s: evaluate_subset(hash_ctx, encoded, {"heldout"}, s) for s in subsets},
        "learned_v1": {s: evaluate_subset(v1_ctx, encoded, {"heldout"}, s) for s in subsets},
        "learned_v2": {s: evaluate_subset(v2_ctx, encoded, {"heldout"}, s) for s in subsets},
    }
    # Paired bootstrap CIs vs hash and v1 vs v2.
    deltas = {}
    for name, ctx in (("v1_vs_hash", v1_ctx), ("v2_vs_hash", v2_ctx)):
        qs = tw.select_queries(encoded, {"heldout"}, "all")
        ml = tw.evaluate_queries(ctx, qs, encoded, "all")
        mb = tw.evaluate_queries(hash_ctx, qs, encoded, "all")
        deltas[name] = tw.paired_delta(ml, mb, args.seed + 11)
    qs_all = tw.select_queries(encoded, {"heldout"}, "all")
    m1 = tw.evaluate_queries(v1_ctx, qs_all, encoded, "all")
    m2 = tw.evaluate_queries(v2_ctx, qs_all, encoded, "all")
    deltas["v2_vs_v1"] = tw.paired_delta(m2, m1, args.seed + 17)

    report = {
        "schema": "gorca.weights.eval.v3",
        "corpus_id": corpus.get("corpus_id"),
        "corpus_sha256": hashlib.sha256(corpus_bytes).hexdigest(),
        "corpus_nodes": len(encoded),
        "base_pack": str(Path(args.base_pack).expanduser()),
        "base_pack_sha256": hashlib.sha256(Path(args.base_pack).expanduser().read_bytes()).hexdigest(),
        "pack_file": str(pack_path),
        "pack_sha256": pack_sha,
        "pack_bytes": len(pack_bytes),
        "format": WEIGHTS_VERSION_V2,
        "operator_version": OPERATOR_VERSION_V2,
        "similarity_version": SIMILARITY_VERSION_V4,
        "similarity_v4": header_v2["similarity"]["entries"],
        "attention": "attention.W identity 512x512, attention.a zero (uniform neighbour attention)",
        "training": {
            "note": "v1 projections/fusion/enrichment/RRF retained from the verified v1 candidate; v2 attention tensors identity/zero; similarity.v4 rows copied from the v1 fit+val calibration (same vector space)",
        },
        "split": {
            "fit": corpus["topics"]["fit"],
            "val": corpus["topics"]["val"],
            "heldout": corpus["topics"]["heldout"],
        },
        "metrics": {"heldout": heldout, "deltas": deltas},
        "recovery": {
            "learned_v1": recovery(v1_ctx, encoded, {"heldout"}),
            "learned_v2": recovery(v2_ctx, encoded, {"heldout"}),
            "note": "held-out degraded queries; cosine of reconstructed inferred view against the true view vector available on the full index side",
        },
        "latency": {
            "learned_v1": latency_ms(v1_ctx, encoded, {"heldout"}),
            "learned_v2": latency_ms(v2_ctx, encoded, {"heldout"}),
            "hash_closed_form": latency_ms(hash_ctx, encoded, {"heldout"}),
        },
        "da": da_report(Path(args.task_metrics).expanduser() if args.task_metrics else None),
        "reproducibility": {"deterministic_reencode_equal": repro_equal},
        "privacy": {
            "text_free": True,
            "note": "corpus and report contain aggregate metrics only; pack contains tensors and metadata only",
        },
        "limits": (
            "v2 attention tensors are identity/zero (no attention training was run in 0.9c); "
            "the v2 operator/enrichment/fallback path is implemented and tested. similarity.v4 "
            "rows equal the v1 fit+val calibration because the fused vector space is unchanged. "
            "D(A) requires human-study data and is reported only from an explicit --task-metrics file."
        ),
    }
    report_path = Path(args.out_report).expanduser()
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    summary = {
        "pack": str(pack_path),
        "pack_sha256": pack_sha,
        "pack_bytes": len(pack_bytes),
        "heldout_hash_all": heldout["hash_closed_form"]["all"]["all_languages"],
        "heldout_v1_all": heldout["learned_v1"]["all"]["all_languages"],
        "heldout_v2_all": heldout["learned_v2"]["all"]["all_languages"],
        "heldout_v1_degraded": heldout["learned_v1"]["degraded"]["all_languages"],
        "heldout_v2_degraded": heldout["learned_v2"]["degraded"]["all_languages"],
        "recovery_v1": report["recovery"]["learned_v1"]["all"],
        "recovery_v2": report["recovery"]["learned_v2"]["all"],
        "da_self_check": report["da"]["self_check"],
        "reproducible": repro_equal,
    }
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
