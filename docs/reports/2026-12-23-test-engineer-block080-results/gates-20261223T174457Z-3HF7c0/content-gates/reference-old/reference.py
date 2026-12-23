#!/usr/bin/env python3
"""Exact-arithmetic reference for the gorca presentation field (ADR-0036, Block 0.6.0).

Mirrors the pure math, requirement/weight tables, A1/A2 diagnostics, the mean vs raw
objective check and D(A) evaluation, verifies every golden vector of ADR-0036 section 3.2/3.3/
3.5/3.10 with `fractions.Fraction`, and writes `vectors.json` consumed by the Rust tests in
`crates/gorca-represent`.

Run: python3 tools/research/representation/reference.py
"""

from __future__ import annotations

import json
import math
from fractions import Fraction
from pathlib import Path

MILLI = 1000
ONE16 = 65535
CHANNELS = 3


def clamp_milli(v: int) -> int:
    return MILLI if v > MILLI else v


def round_half_up(num: int, den: int) -> int:
    if den == 0:
        return 0
    return (2 * num + den) // (2 * den)


def phi(r, u, k, mask: int) -> int:
    """Corrected fixed-denominator Eq. (4): denominator over all channels with requirements."""
    r = [clamp_milli(v) for v in r]
    u = [clamp_milli(v) for v in u]
    k = [clamp_milli(v) for v in k]
    total = sum(r)
    if total == 0:
        return 0
    numer = 0
    for m in range(CHANNELS):
        if mask & (1 << m):
            numer += r[m] * u[m] * k[m]
    den = MILLI * MILLI * total
    return min(ONE16, round_half_up(numer * ONE16, den))


def printed_eq4(r, u, k, mask: int) -> int:
    """Printed Eq. (4) p. 38 (defective): denominator over the selected set M only."""
    r = [clamp_milli(v) for v in r]
    u = [clamp_milli(v) for v in u]
    k = [clamp_milli(v) for v in k]
    numer = 0
    denom = 0
    for m in range(CHANNELS):
        if mask & (1 << m):
            denom += r[m]
            numer += r[m] * u[m] * k[m]
    if denom == 0:
        return 0
    return min(ONE16, round_half_up(numer * ONE16, denom * MILLI * MILLI))


def psi(ci: int, cj: int, weight: int) -> int:
    return min(ONE16, round_half_up(min(ci, cj) * clamp_milli(weight), MILLI))


def frac_milli(x: Fraction) -> int:
    """Round half up x (non-negative) to per-mille or another scaled integer via value*scale."""
    num = x.numerator * 1000
    den = x.denominator
    return min(1000, round_half_up(num, den))


def frac_q32(x: Fraction) -> int:
    num = x.numerator * (1 << 32)
    den = x.denominator
    return min(1 << 32, round_half_up(num, den))


# --------------------------------------------------------------------------- tables (mirrors tables.rs)

FIGURE_ROLES = {23, 29}  # Figure, Img
MATH_ROLES = {39}
TABLE_ROLES = {66, 25, 76, 54, 55, 10, 26, 13, 56}
CODE_ROLES = {12}
TEXT_ROLES = {
    81, 49, 28, 34, 31, 8, 11, 51, 64, 65, 70, 59, 14, 62, 61, 42, 43, 44,
    48, 77, 69, 17, 7, 9, 87, 47, 84, 85, 82, 83, 18, 30, 89, 90, 37, 91,
    92, 45, 50, 63, 2, 35, 74,
}
UNKNOWN_ROLE = {0}
STRUCTURAL_ROLES = {
    1, 4, 20, 21, 79, 19, 3, 27, 32, 40, 41, 73, 67, 68, 75, 24, 53, 36,
    46, 6, 16, 15, 58, 22, 5, 33, 52, 93, 60, 57, 88, 38, 72,
}

WEIGHT_ROWS = {
    # kind ordinal: (name, prior, tier, priority)
    3: ("described_by", 900, 0, 0),
    2: ("labelled_by", 950, 0, 1),
    4: ("controls", 850, 0, 2),
    5: ("flows_to", 800, 0, 3),
    0: ("child", 900, 1, 4),
    1: ("flow_next", 800, 2, 5),
    6: ("geom_below", 500, 2, 6),
    7: ("geom_right_of", 500, 2, 7),
}


def has_content(name_len, desc_len, text_len):
    return name_len > 0 or desc_len > 0 or text_len > 0


def evaluate_table(role, redacted, struct_known, name_len, desc_len, text_len):
    """Returns (decision, class_name, req). Matches RequirementTable::evaluate row order."""
    if redacted:
        return ("redacted", None, [0, 0, 0])
    if not struct_known:
        return ("unknown", None, [0, 0, 0])
    rows = [
        ("scored", "figure_described", [800, 200, 0], FIGURE_ROLES, "has_desc", None),
        ("scored", "figure_name_only", [800, 200, 200], FIGURE_ROLES, "no_desc_has_name", None),
        ("scored", "figure_undescribed", [0, 0, 1000], FIGURE_ROLES, "no_desc_no_name", None),
        ("scored", "math", [500, 800, 200], MATH_ROLES, "any", None),
        ("scored", "table_structure", [700, 600, 200], TABLE_ROLES, "any", None),
        ("scored", "code", [1000, 300, 0], CODE_ROLES, "has_content", None),
        ("scored", "text_content", [1000, 100, 0], TEXT_ROLES, "has_content", None),
        ("excluded", None, [0, 0, 0], UNKNOWN_ROLE, "no_content", None),
        ("excluded", None, [0, 0, 0], STRUCTURAL_ROLES, "any", None),
    ]
    for decision, cls, req, roles, cond, _ in rows:
        if role not in roles:
            continue
        ok = {
            "any": True,
            "has_desc": desc_len > 0,
            "no_desc_has_name": desc_len == 0 and name_len > 0,
            "no_desc_no_name": desc_len == 0 and name_len == 0,
            "has_content": has_content(name_len, desc_len, text_len),
            "no_content": not has_content(name_len, desc_len, text_len),
        }[cond]
        if ok:
            return (decision, cls, req)
    if has_content(name_len, desc_len, text_len):
        return ("scored", "fallback_text", [1000, 100, 0])
    return ("excluded", None, [0, 0, 0])


def config_case(name, reqs, availability, context, theta, lambda_milli):
    reqs = [[clamp_milli(v) for v in r] for r in reqs]
    avail = [clamp_milli(v) for v in availability]
    ctx = [clamp_milli(v) for v in context]
    m_cur = sum(1 << m for m in range(CHANNELS) if avail[m] > 0)
    presentable = [
        i for i, r in enumerate(reqs)
        if sum(r) > 0 and phi(r, avail, ctx, m_cur) >= theta
    ]
    if m_cur == 0:
        return {"name": name, "availability": avail, "context": ctx, "theta": theta,
                "lambda_milli": lambda_milli, "reqs": reqs, "diag": "no_channels"}
    if not presentable:
        return {"name": name, "availability": avail, "context": ctx, "theta": theta,
                "lambda_milli": lambda_milli, "reqs": reqs, "diag": "no_presentable"}
    subsets = []
    for mask in range(1, 8):
        if mask & m_cur != mask:
            continue
        channels = bin(mask).count("1")
        sum_phi = sum(phi(reqs[i], avail, ctx, mask) for i in presentable)
        n = len(presentable)
        mean_phi = round_half_up(sum_phi, n)
        score = 1000 * sum_phi - lambda_milli * channels * n * ONE16
        raw_score = 1000 * sum_phi - lambda_milli * channels * ONE16
        subsets.append({
            "mask": mask,
            "channels": channels,
            "sum_phi_q16": sum_phi,
            "mean_phi": mean_phi,
            "score": score,
            "raw_score": raw_score,
        })
    # A1: max by (score, -channels, -mask) -> smaller channels, then smaller mask.
    best = max(subsets, key=lambda s: (s["score"], -s["channels"], -s["mask"]))
    raw_best = max(subsets, key=lambda s: (s["raw_score"], -s["channels"], -s["mask"]))
    # A2 exact rational per-channel means.
    n = len(presentable)
    benefits = []
    exact_a = {}
    for m in range(CHANNELS):
        active = bool(m_cur & (1 << m))
        if not active:
            benefits.append({"channel": m, "active": False, "a_milli": None, "a_q32": None,
                             "margin_milli": None, "exceeds_lambda": None})
            continue
        total = Fraction(0)
        for i in presentable:
            r = reqs[i]
            r_sum = sum(r)
            total += Fraction(r[m] * avail[m] * ctx[m], MILLI * MILLI * r_sum)
        a = total / n
        exact_a[m] = a
        a_milli = frac_milli(a)
        a_q32 = frac_q32(a)
        exceeds = a > Fraction(lambda_milli, MILLI)
        benefits.append({
            "channel": m,
            "active": True,
            "a_milli": a_milli,
            "a_q32": a_q32,
            "margin_milli": a_milli - lambda_milli,
            "exceeds_lambda": exceeds,
        })
    threshold = [m for m in range(CHANNELS) if m in exact_a and exact_a[m] > Fraction(lambda_milli, MILLI)]
    if threshold:
        a2_best = sum(1 << m for m in threshold)
    else:
        best_m = max(
            (m for m in range(CHANNELS) if m in exact_a),
            key=lambda m: (exact_a[m], -m),
        )
        a2_best = 1 << best_m
    return {
        "name": name,
        "availability": avail,
        "context": ctx,
        "theta": theta,
        "lambda_milli": lambda_milli,
        "reqs": reqs,
        "diag": "computed",
        "presentable": presentable,
        "subsets": subsets,
        "best": best["mask"],
        "raw_best": raw_best["mask"],
        "a2_best": a2_best,
        "benefits": benefits,
    }


def build_vectors():
    phi_cases = [
        ("worked_control_all", [300, 700, 1000], [1000, 1000, 1000], [1000, 1000, 1000], 7, 65535, "1"),
        ("worked_partial_vision_all", [300, 700, 1000], [1000, 1000, 500], [1000, 1000, 1000], 7, 49151, "3/4"),
        ("worked_blind_all", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 7, 32768, "1/2"),
        ("fixed_speech", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 1, 9830, "3/20"),
        ("fixed_braille", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 2, 22937, "7/20"),
        ("fixed_speech_braille", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 3, 32768, "1/2"),
        ("formula_vertex", [500, 300, 900], [1000, 1000, 0], [1000, 1000, 1000], 7, 30840, "8/17"),
        ("constant_0_5", [1, 1, 0], [1000, 1000, 1000], [1000, 1000, 1000], 1, 32768, None),
        ("constant_0_75", [3, 1, 0], [1000, 1000, 1000], [1000, 1000, 1000], 1, 49151, None),
        ("constant_0_9", [9, 1, 0], [1000, 1000, 1000], [1000, 1000, 1000], 1, 58982, None),
        ("fixed_nonmonotone_layout", [1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 4, 32768, "1/2"),
        ("fixed_nonmonotone_layout_speech", [1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 5, 32768, "1/2"),
    ]
    phi_list = []
    for name, r, u, k, mask, expected, exact in phi_cases:
        got = phi(r, u, k, mask)
        assert got == expected, (name, got, expected)
        if exact is not None:
            fr = Fraction(exact)
            assert round_half_up(fr.numerator * ONE16, fr.denominator) == expected, name
        phi_list.append({"name": name, "r": r, "u": u, "k": k, "mask": mask,
                         "q16": expected, "exact": exact})

    # Printed Eq. (4) counterexample values (negative tests, frozen).
    printed_cases = [
        ("printed_blind_speech", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 1, 65535),
        ("printed_blind_braille", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 2, 65535),
        ("printed_blind_speech_braille", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 3, 65535),
        ("printed_blind_all", [300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 7, 32768),
        ("printed_nonmonotone_layout", [1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 4, 65535),
        ("printed_nonmonotone_layout_speech", [1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 5, 32768),
    ]
    printed_list = []
    for name, r, u, k, mask, expected in printed_cases:
        got = printed_eq4(r, u, k, mask)
        assert got == expected, (name, got, expected)
        printed_list.append({"name": name, "r": r, "u": u, "k": k, "mask": mask, "q16": expected})
    # Frozen counterexample assertions from ADR-0036 P2.
    assert printed_eq4([300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 1) == 65535
    assert phi([300, 700, 1000], [1000, 1000, 0], [1000, 1000, 1000], 1) == 9830
    assert printed_eq4([1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 4) > \
        printed_eq4([1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 5)
    assert phi([1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 4) == \
        phi([1000, 0, 1000], [1000, 1000, 1000], [0, 1000, 1000], 5)

    psi_cases = [
        ("formula_edge_w09", 30840, 32768, 900, 27756),
        ("formula_edge_w09_min_same", 30840, 30840, 900, 27756),
        ("zero_weight", 65535, 65535, 0, 0),
        ("zero_endpoint", 0, 65535, 900, 0),
        ("full", 65535, 65535, 1000, 65535),
        ("child_w075_fraction", 65535, 65535, 675, round_half_up(65535 * 675, 1000)),
    ]
    psi_list = []
    for name, ci, cj, w, expected in psi_cases:
        got = psi(ci, cj, w)
        assert got == expected, (name, got, expected)
        psi_list.append({"name": name, "ci": ci, "cj": cj, "weight": w, "q16": expected})

    weight_rows = []
    for kind in sorted(WEIGHT_ROWS):
        name, prior, tier, priority = WEIGHT_ROWS[kind]
        for c_struct, expected in ((1000, prior), (750, max(1, min(1000, round_half_up(prior * 750, 1000))))):
            weight_rows.append({
                "kind": kind, "name": name, "prior": prior, "tier": tier, "priority": priority,
                "c_struct": c_struct, "weight": expected,
            })
    # W = 0.9 exact golden for DescribedBy prior 900 with c_struct 1000.
    assert round_half_up(900 * 1000, 1000) == 900

    table_cases = [
        ("paragraph", 49, False, True, 5, 0, 0),
        ("heading", 28, False, True, 0, 0, 10),
        ("statictext", 81, False, True, 3, 0, 0),
        ("paragraph_empty", 49, False, True, 0, 0, 0),
        ("code", 12, False, True, 3, 0, 0),
        ("code_empty", 12, False, True, 0, 0, 0),
        ("table", 66, False, True, 1, 0, 0),
        ("gridcell", 26, False, True, 0, 0, 2),
        ("math", 39, False, True, 0, 0, 4),
        ("figure_desc", 23, False, True, 0, 10, 0),
        ("figure_name_only", 29, False, True, 5, 0, 0),
        ("figure_none", 23, False, True, 0, 0, 0),
        ("fallback_content", 200, False, True, 1, 0, 0),
        ("fallback_empty", 200, False, True, 0, 0, 0),
        ("unknown_role_empty", 0, False, True, 0, 0, 0),
        ("unknown_role_content", 0, False, True, 1, 0, 0),
        ("structural_generic", 1, False, True, 3, 2, 1),
        ("unknown_states", 49, False, False, 5, 0, 0),
        ("redacted_figure", 23, True, True, 0, 10, 0),
        ("redacted_unknown_states", 23, True, False, 0, 10, 0),
    ]
    table_list = []
    for name, role, redacted, known, nlen, dlen, tlen in table_cases:
        decision, cls, req = evaluate_table(role, redacted, known, nlen, dlen, tlen)
        table_list.append({
            "name": name, "role": role, "redacted": redacted, "struct_known": known,
            "name_len": nlen, "desc_len": dlen, "text_len": tlen,
            "decision": decision, "class": cls, "req": req,
        })

    # M* diagnostics (ADR-0036 section 3.5 and P3). Requirement vectors are supplied directly.
    configs = [
        config_case("diagnostic_example", [[1000, 100, 0]], [1000, 1000, 0], [1000, 1000, 1000], 32768, 150),
        config_case("replicated_once", [[1000, 100, 0]], [1000, 1000, 0], [1000, 1000, 1000], 32768, 150),
        config_case("replicated_four", [[1000, 100, 0]] * 4, [1000, 1000, 0], [1000, 1000, 1000], 32768, 150),
        config_case("exact_one_third_two_thirds", [[85, 170, 0]], [1000, 1000, 0], [1000, 1000, 1000], 32768, 500),
        config_case("tie_equal_singletons", [[500, 500, 0]], [1000, 1000, 1000], [1000, 1000, 1000], 32768, 1000),
        config_case("tie_zero_penalty", [[1000, 0, 0]], [1000, 1000, 1000], [1000, 1000, 1000], 32768, 0),
        config_case("no_channels", [[1000, 100, 0]], [0, 0, 0], [1000, 1000, 1000], 32768, 150),
        config_case("no_presentable", [[0, 0, 1000]], [1000, 0, 0], [1000, 1000, 1000], 32768, 150),
    ]
    by_name = {c["name"]: c for c in configs}
    # Frozen diagnostic example: M* = {Speech}; braille does not clear the lambda penalty.
    diag = by_name["diagnostic_example"]
    assert diag["best"] == 1 and diag["a2_best"] == 1
    assert diag["benefits"][1]["exceeds_lambda"] is False
    # P3: mean-normalised M* is invariant under replication; raw Eq. (7) changes.
    assert by_name["replicated_once"]["best"] == 1
    assert by_name["replicated_four"]["best"] == 1
    assert by_name["replicated_once"]["raw_best"] == 1
    assert by_name["replicated_four"]["raw_best"] == 3
    assert by_name["exact_one_third_two_thirds"]["best"] == 2
    assert by_name["exact_one_third_two_thirds"]["best"] == by_name["exact_one_third_two_thirds"]["a2_best"]
    assert by_name["tie_equal_singletons"]["best"] == 1
    assert by_name["tie_zero_penalty"]["best"] == 1
    assert diag["subsets"][0]["score"] == 49746750

    # D(A) vectors (thesis Eq. 8; explicit boundaries, equal weights).
    boundaries = [
        (0, 8.4, 14.2),   # ILT lower better
        (1, 12.1, 23.7),  # IRS lower better
        (2, 0.84, 0.62),  # FASR higher better
        (3, 0.79, 0.58),  # SCI higher better
        (4, 0.71, 0.53),  # MRE higher better
    ]
    weights = [0.2, 0.2, 0.2, 0.2, 0.2]

    def da(metrics):
        terms = []
        total = 0.0
        out = False
        for idx, (m, best, boundary) in enumerate(boundaries):
            value = metrics[m]
            dev = (value - best) / (boundary - best)
            oor = dev < 0.0 or dev > 1.0
            out = out or oor
            total += weights[idx] * dev * dev
            terms.append({"metric": m, "value": value, "deviation": dev,
                          "weight": weights[idx], "out_of_range": oor})
        return math.sqrt(total), out, terms

    eval_cases = []
    for name, metrics in [
        ("all_best", [8.4, 12.1, 0.84, 0.79, 0.71]),
        ("all_boundary", [14.2, 23.7, 0.62, 0.58, 0.53]),
        ("one_boundary", [14.2, 12.1, 0.84, 0.79, 0.71]),
        ("worse_than_boundary", [30.0, 12.1, 0.84, 0.79, 0.71]),
        ("better_than_best", [5.0, 12.1, 0.84, 0.79, 0.71]),
    ]:
        d, out, terms = da(metrics)
        eval_cases.append({
            "name": name, "boundaries": boundaries, "weights": weights,
            "metrics": metrics, "d": d, "out_of_range": out, "terms": terms,
        })
    assert eval_cases[0]["d"] == 0.0 and not eval_cases[0]["out_of_range"]
    assert abs(eval_cases[1]["d"] - 1.0) < 1e-12 and not eval_cases[1]["out_of_range"]
    assert abs(eval_cases[2]["d"] - math.sqrt(0.2)) < 1e-12
    assert eval_cases[3]["d"] > 1.0 and eval_cases[3]["out_of_range"]
    assert eval_cases[4]["out_of_range"]

    return {
        "schema": "gorca.represent.vectors.v1",
        "constants": {"milli": MILLI, "one16": ONE16},
        "phi": phi_list,
        "printed_eq4": printed_list,
        "psi": psi_list,
        "weights": weight_rows,
        "tables": table_list,
        "configs": configs,
        "eval": eval_cases,
    }


def main():
    vectors = build_vectors()
    out = Path(__file__).with_name("vectors.json")
    out.write_text(json.dumps(vectors, indent=2, sort_keys=True) + "\n")
    print(
        f"reference: ok; wrote {out.name}: {len(vectors['phi'])} phi, "
        f"{len(vectors['printed_eq4'])} printed-eq4, {len(vectors['psi'])} psi, "
        f"{len(vectors['tables'])} table, {len(vectors['configs'])} config, "
        f"{len(vectors['eval'])} eval vectors"
    )


if __name__ == "__main__":
    main()
