#!/usr/bin/env python3
"""Reference math for the gorca 0.9a online GRU experience model (ADR-0039 §4.3, 4.4).

This file is the canonical specification companion for the Rust implementation in
`crates/gorca-exp` / `crates/gorca-core/src/experience`.  It implements, in exact canonical
f32 arithmetic (the ADR-0038 portable profile: fixed left-to-right dot products, deterministic
`exp`/`tanh`/`sigmoid`/`ln`, masked softmax):

  * text-free feature extraction from `ExpEvent` / `NodeClass` and command candidates;
  * the closed 48-slot navigation command vocabulary (numeric CoreCmd codes only);
  * GRU (h=32 default, 32/64 configurable), F=48 fused embedding projection, masked candidate
    head over the closed vocabulary, deterministic seeded initialisation;
  * truncated BPTT (T=16, B=16) backward pass, gradient clipping 1.0, Adam
    (beta1=0.9, beta2=0.999, eps=1e-8), canonical order;
  * validation guard / rollback rule (G=3 consecutive checks worse than heuristics);
  * cold-start shrinkage w = n / (n + k);
  * explain attribution (leave-one-feature-out forward sensitivity + output-head weights);
  * `gorca.exp.v2` canonical checkpoint encoder/decoder and SHA-256;
  * deterministic synthetic replay corpus (navigation-habit personas, numeric command ids);
  * reference `exp.heur.v1` heuristic policy (for baseline, validation guard and LC-G5) and
    offline replay metrics (top-1/top-3/MRR, splitmix bootstrap 95% CI);
  * golden `test_vectors.json` generation for Rust tests.

Commands (run with the project venv, `. ./env.sh && python tools/research/experience/model_reference.py`):

  selftest   canonical primitives + gradient check + guard/cold-start unit checks
  vectors    regenerate tools/research/experience/test_vectors.json
  corpus     regenerate tools/research/experience/replay_corpus.json
  eval       training/learnability/rollback/cold-start reference evaluation -> reference_eval.json
  all        selftest + vectors + corpus + eval

No text, node id, URL or timestamp enters the model, the replay records or the checkpoint.  The
replay buffer is RAM-only and never serialised.  See `SPEC.md` in this directory for the full
porting specification and notes.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import random
import struct
import sys
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any, Iterable, Sequence

import numpy as np

F32 = np.float32
U32 = np.uint32
I32 = np.int32

HERE = Path(__file__).resolve().parent
VECTORS_PATH = HERE / "test_vectors.json"
CORPUS_PATH = HERE / "replay_corpus.json"
EVAL_PATH = HERE / "reference_eval.json"

# ---------------------------------------------------------------------------------------------
# 0. Versioned constants
# ---------------------------------------------------------------------------------------------

FEATURE_SCHEMA = 1
MODEL_TABLE_VERSION = "exp.gru.v1"
MODEL_POLICY_ID = "gru.v1"
MODEL_SCHEMA = 1

INPUT_DIM = 48
DEFAULT_HIDDEN = 32
ALLOWED_HIDDEN = (32, 64)
VOCAB_SIZE = 48                     # slot 0 = UNKNOWN, slots 1..=47 = closed nav vocabulary
MAX_CANDIDATES = 16                 # caller-supplied candidate set bound
MAX_T = 16                          # truncated BPTT horizon
DEFAULT_B = 16                      # batch size
MAX_REPLAY_BYTES = 4 * 1024 * 1024  # RAM-only replay ring byte cap
REPLAY_RECORD_BYTES = 32            # padded record size (see SPEC.md)
REPLAY_CAPACITY = MAX_REPLAY_BYTES // REPLAY_RECORD_BYTES  # 131072 records

# Initialisation / training constants (frozen in exp.gru.v1; goldens depend on them).
INIT_SEED = 0x676F7263612D6578      # "gorca-ex"
INIT_BOUND = F32(0.1)               # uniform [-0.1, +0.1] for every random section
TRAIN_SEED = 0x676F7263612D7472     # "gorca-tr"
LEARNING_RATE = F32(0.01)           # calibrated on the reference corpus; see SPEC.md
BETA1 = F32(0.9)
BETA2 = F32(0.999)
ONE_MINUS_BETA1 = F32(F32(1.0) - BETA1)
ONE_MINUS_BETA2 = F32(F32(1.0) - BETA2)
EPS = F32(1e-8)
CLIP_NORM = F32(1.0)

# Training schedule / validation guard / cold start constants.
TRAIN_TRIGGER_EVENTS = 256
STEPS_PER_TRIGGER = 16              # reference training budget per trigger (SPEC.md)
VALIDATION_FRACTION = 0.10          # temporal held-out tail of replay (last ~10 %)
GUARD_CHECKS = 3                    # G consecutive worse-than-heuristic checks
MODEL_MIN_EVENTS = 256              # model not ready before this many transitions
SHRINK_K = 256                      # cold-start shrinkage k in w = n / (n + k)

# Outcome sample weights of the GRU loss (current event outcome; never content).
OUTCOME_WEIGHTS = {
    0: F32(1.0),    # Advanced
    1: F32(0.5),    # Repeated
    2: F32(0.25),   # Skipped
    3: F32(1.0),    # Activated
    4: F32(0.5),    # Back
    5: F32(0.25),   # Stayed
    6: F32(0.25),   # Cancelled
}
DEFAULT_OUTCOME_WEIGHT = F32(0.25)

# Heuristic exp.heur.v1 constants (must match crates/gorca-exp/src/heuristics.rs).
PRIOR_MILLI = 10_000
PRIOR_STEP_MILLI = 500
WEIGHT_FREQ = 4
WEIGHT_RECENCY = 2
WEIGHT_TRANSITION = 3
WEIGHT_OUTCOME = 2
SHRINK_K_S = 8
SHRINK_K_T = 4
OUTCOME_K = 4
RECENCY_HALF_LIFE_DAYS = 14
RECENCY_MAX_AGE_DAYS = 60
MAX_HEURISTIC_CONTEXTS = 4096
MAX_COMMANDS_PER_CONTEXT = 16
MAX_TRANSITIONS = 4096
MAX_HEURISTIC_BYTES = 256 * 1024

# Checkpoint constants.
CHECKPOINT_MAGIC = b"GEXP"
EXP_FORMAT_V2 = 2
EXP_FLAG_HEURISTICS = 1 << 0
EXP_FLAG_MODEL = 1 << 1
EXP_FLAGS_V2 = EXP_FLAG_HEURISTICS | EXP_FLAG_MODEL
TRAINER_GRU_V1 = 1
TRAINER_HEURISTICS_V1 = 0
CHECKPOINT_V2_HEADER_BYTES = 56 + 24   # v1 header + fixed 24-byte model meta block
MAX_CHECKPOINT_BYTES = 4 * 1024 * 1024

# Modes / channels / outcomes / dwell (gorca-layer codes).
MODE_FOCUS, MODE_BROWSE, MODE_REVIEW, MODE_CHOOSER, MODE_MAP, MODE_PROMPT = 0, 1, 2, 3, 4, 5
CHANNEL_KEY, CHANNEL_BRAILLE_KEY, CHANNEL_POINTER, CHANNEL_CHOOSER, CHANNEL_COMMAND, CHANNEL_MAP = range(6)
OUTCOME_ADVANCED, OUTCOME_REPEATED, OUTCOME_SKIPPED, OUTCOME_ACTIVATED, OUTCOME_BACK, OUTCOME_STAYED, OUTCOME_CANCELLED = range(7)

# SemRole codes used by the corpus / tests (gorca-model/src/sem/role.rs).
ROLE_UNKNOWN = 0
ROLE_GENERIC = 1
ROLE_ARTICLE = 5
ROLE_BLOCKQUOTE = 7
ROLE_BUTTON = 8
ROLE_CHECKBOX = 11
ROLE_CODE = 12
ROLE_COMBOBOX = 14
ROLE_FORM = 24
ROLE_GROUP = 27
ROLE_HEADING = 28
ROLE_IMG = 29
ROLE_LINK = 31
ROLE_LIST = 32
ROLE_LISTITEM = 34
ROLE_MAIN = 36
ROLE_NAVIGATION = 46
ROLE_PARAGRAPH = 49
ROLE_RADIO = 51
ROLE_STATIC_TEXT = 81
ROLE_FIGURE = 23

# ---------------------------------------------------------------------------------------------
# 1. Exact canonical f32 arithmetic (ADR-0038 portable profile)
# ---------------------------------------------------------------------------------------------

np.seterr(over="ignore", under="ignore", invalid="ignore", divide="ignore")


def f32(x: Any) -> np.float32:
    """Round to IEEE-754 binary32 (scalar or array)."""
    if isinstance(x, np.ndarray):
        return x.astype(np.float32, copy=False)
    return np.float32(x)


def f32_bits(x: Any) -> int:
    return int(np.float32(x).view(np.uint32))


def f32_from_bits(b: int) -> np.float32:
    return np.uint32(b & 0xFFFFFFFF).view(np.float32)


def _fadd(a: Any, b: Any) -> Any:
    return np.add(f32(a), f32(b), dtype=np.float32)


def _fsub(a: Any, b: Any) -> Any:
    return np.subtract(f32(a), f32(b), dtype=np.float32)


def _fmul(a: Any, b: Any) -> Any:
    return np.multiply(f32(a), f32(b), dtype=np.float32)


def _fdiv(a: Any, b: Any) -> Any:
    return np.divide(f32(a), f32(b), dtype=np.float32)


def _sqrt(a: Any) -> Any:
    # IEEE-754 square root is correctly rounded; f32::sqrt and np.sqrt agree bit-for-bit.
    return np.sqrt(f32(a), dtype=np.float32)


def _prepend_zero_sum(arr: np.ndarray, axis: int) -> np.ndarray:
    """Fixed left-to-right f32 sum along `axis`, matching `sum = 0.0; sum += x_i`.

    The leading +0.0 makes the first `+ 0.0` explicit (and fixes the sign of zero), matching
    the portable Rust loops exactly.
    """
    arr = f32(arr)
    shape = list(arr.shape)
    shape[axis] = 1
    zeros = np.zeros(shape, dtype=np.float32)
    cat = np.concatenate([zeros, arr], axis=axis)
    acc = np.add.accumulate(cat, axis=axis, dtype=np.float32)
    idx = [slice(None)] * arr.ndim
    idx[axis] = -1
    return acc[tuple(idx)]


def dot_fixed(a: np.ndarray, b: np.ndarray, axis: int = -1) -> np.ndarray:
    """Canonical left-to-right f32 dot product over `axis` (all other dims broadcast)."""
    a = f32(a)
    b = f32(b)
    prod = np.multiply(a, b, dtype=np.float32)
    return _prepend_zero_sum(prod, axis=axis)


def matvec_fixed(W: np.ndarray, X: np.ndarray) -> np.ndarray:
    """Row-major `W (m,n)` times a batch `X (B,n)` -> `(B,m)`; each row fixed left-to-right."""
    W = f32(W)
    X = f32(X)
    if X.ndim == 1:
        X = X[None, :]
        single = True
    else:
        single = False
    m, n = W.shape
    # prod[b,i,j] = W[i,j] * X[b,j]; accumulate along j.
    prod = np.multiply(W[None, :, :], X[:, None, :], dtype=np.float32)
    out = _prepend_zero_sum(prod, axis=2)
    return out[0] if single else out


def matvec_t_fixed(W: np.ndarray, Y: np.ndarray) -> np.ndarray:
    """Transposed canonical matvec: `x[j] = sum_i W[i,j] * Y[b,i]` fixed i ascending."""
    W = f32(W)
    Y = f32(Y)
    if Y.ndim == 1:
        Y = Y[None, :]
        single = True
    else:
        single = False
    m, n = W.shape
    prod = np.multiply(W[None, :, :], Y[:, :, None], dtype=np.float32)
    out = _prepend_zero_sum(prod, axis=1)
    return out[0] if single else out


# --- deterministic elementary functions (ADR-0038 NC-4; mirror gorca-cpu defs/f32_elem.rs) ---
LN2_HI = F32(0.69314575)
LN2_LO = F32(1.4286068e-6)
LOG2E = F32(np.float32(math.log2(math.e)))
_E0 = F32(1.0)
_E1 = F32(1.0)
_E2 = F32(0.5)
_E3 = F32(F32(1.0) / F32(6.0))
_E4 = F32(F32(1.0) / F32(24.0))
_E5 = F32(F32(1.0) / F32(120.0))
_E6 = F32(F32(1.0) / F32(720.0))
_T3 = F32(-F32(1.0) / F32(3.0))
_T5 = F32(F32(2.0) / F32(15.0))
_T7 = F32(-F32(17.0) / F32(315.0))
_T9 = F32(F32(62.0) / F32(2835.0))
_T11 = F32(-F32(1382.0) / F32(155925.0))
_T13 = F32(F32(21844.0) / F32(6081075.0))
EXP_FAST_MIN = F32(-87.0)
EXP_FAST_MAX = F32(88.0)
EXP_OVERFLOW = F32(88.72284)
EXP_UNDERFLOW = F32(-103.97208)

# Deterministic ln constants (reference/validation only; no checkpoint bytes depend on libm).
LN2_F32 = F32(0.6931471805599453)
_LN_C3 = F32(F32(1.0) / F32(3.0))
_LN_C5 = F32(F32(1.0) / F32(5.0))
_LN_C7 = F32(F32(1.0) / F32(7.0))
_LN_C9 = F32(F32(1.0) / F32(9.0))
_LN_C11 = F32(F32(1.0) / F32(11.0))
_LN_C13 = F32(F32(1.0) / F32(13.0))
_LN_C15 = F32(F32(1.0) / F32(15.0))


def _pow2_normal(k_i: int) -> np.float32:
    return f32_from_bits(((int(k_i) + 127) & 0xFF) << 23)


def _exp_poly_scalar(x: np.float32) -> np.float32:
    x = F32(x)
    t = _fmul(x, LOG2E)
    half = f32_from_bits((f32_bits(t) & 0x80000000) | f32_bits(F32(0.5)))
    k_i = int(np.trunc(_fadd(t, half)))
    k = F32(k_i)
    r = _fsub(_fsub(x, _fmul(k, LN2_HI)), _fmul(k, LN2_LO))
    p = _E6
    for c in (_E5, _E4, _E3, _E2, _E1, _E0):
        p = _fadd(_fmul(p, r), c)
    return _fmul(p, _pow2_normal(k_i))


def exp_portable(x: Any) -> np.ndarray:
    """Vectorised canonical exp bit-identical to gorca-cpu `exp_portable`."""
    arr = np.asarray(x, dtype=np.float32)
    scalar = arr.ndim == 0
    if scalar:
        return _exp_portable_scalar(arr)
    out = np.empty_like(arr)
    flat_in = arr.reshape(-1)
    flat_out = out.reshape(-1)
    fast = np.isfinite(flat_in) & (flat_in >= EXP_FAST_MIN) & (flat_in <= EXP_FAST_MAX)
    if np.any(fast):
        v = flat_in[fast]
        t = np.multiply(v, LOG2E, dtype=np.float32)
        hb = (t.view(np.uint32) & np.uint32(0x80000000)) | np.uint32(0x3F000000)
        half = hb.view(np.float32)
        k_i = np.trunc(np.add(t, half, dtype=np.float32)).astype(np.int32)
        k = k_i.astype(np.float32)
        r = np.subtract(
            np.subtract(v, np.multiply(k, LN2_HI, dtype=np.float32), dtype=np.float32),
            np.multiply(k, LN2_LO, dtype=np.float32),
            dtype=np.float32,
        )
        p = np.full_like(r, _E6)
        for c in (_E5, _E4, _E3, _E2, _E1, _E0):
            p = np.add(np.multiply(p, r, dtype=np.float32), c, dtype=np.float32)
        scale = ((k_i + np.int32(127)).astype(np.uint32) << np.uint32(23)).view(np.float32)
        flat_out[fast] = np.multiply(p, scale, dtype=np.float32)
    if not np.all(fast):
        rest = np.where(~fast)[0]
        for i in rest:
            flat_out[i] = _exp_portable_scalar(flat_in[i])
    return out


def _exp_portable_scalar(x: Any) -> np.float32:
    x = F32(x)
    if np.isnan(x):
        return x
    if x > EXP_OVERFLOW:
        return F32(np.inf)
    if x < EXP_UNDERFLOW:
        return F32(0.0)
    if EXP_FAST_MIN <= x <= EXP_FAST_MAX:
        return _exp_poly_scalar(x)
    t = _fmul(x, LOG2E)
    half = f32_from_bits((f32_bits(t) & 0x80000000) | f32_bits(F32(0.5)))
    k_i = int(np.trunc(_fadd(t, half)))
    k = F32(k_i)
    r = _fsub(_fsub(x, _fmul(k, LN2_HI)), _fmul(k, LN2_LO))
    p = _E6
    for c in (_E5, _E4, _E3, _E2, _E1, _E0):
        p = _fadd(_fmul(p, r), c)
    k1 = int(k_i / 2)  # truncation toward zero as in Rust i32 division
    k2 = k_i - k1
    return _fmul(_fmul(p, _pow2_normal(k1)), _pow2_normal(k2))


def _tanh_fast_scalar(x: np.float32) -> np.float32:
    x = F32(x)
    ax = F32(abs(x))
    x2 = _fmul(x, x)
    p = _T13
    for c in (_T11, _T9, _T7, _T5, _T3):
        p = _fadd(c, _fmul(x2, p))
    poly = _fmul(x, _fadd(F32(1.0), _fmul(x2, p)))
    e = _exp_poly_scalar(_fmul(F32(2.0), ax))
    mag = _fsub(F32(1.0), _fdiv(F32(2.0), _fadd(e, F32(1.0))))
    exp_signed = F32(-mag) if x < 0.0 else mag
    return poly if ax < F32(0.5) else exp_signed


def _tanh_portable_scalar(x: Any) -> np.float32:
    x = F32(x)
    if np.isnan(x):
        return x
    if x == F32(np.inf):
        return F32(1.0)
    if x == F32(-np.inf):
        return F32(-1.0)
    if abs(x) > F32(9.0):
        return F32(-1.0) if x < 0.0 else F32(1.0)
    return _tanh_fast_scalar(x)


def tanh_portable(x: Any) -> np.ndarray:
    arr = np.asarray(x, dtype=np.float32)
    if arr.ndim == 0:
        return _tanh_portable_scalar(arr)
    out = np.empty_like(arr)
    flat_in = arr.reshape(-1)
    flat_out = out.reshape(-1)
    in_range = np.isfinite(flat_in) & (np.abs(flat_in) <= F32(9.0))
    if np.any(in_range):
        v = flat_in[in_range]
        ax = np.abs(v).astype(np.float32)
        x2 = np.multiply(v, v, dtype=np.float32)
        p = np.full_like(x2, _T13)
        for c in (_T11, _T9, _T7, _T5, _T3):
            p = np.add(c, np.multiply(x2, p, dtype=np.float32), dtype=np.float32)
        poly = np.multiply(v, np.add(F32(1.0), np.multiply(x2, p, dtype=np.float32), dtype=np.float32), dtype=np.float32)
        e = _exp_poly_array(np.multiply(F32(2.0), ax, dtype=np.float32))
        mag = np.subtract(F32(1.0), np.divide(F32(2.0), np.add(e, F32(1.0), dtype=np.float32), dtype=np.float32), dtype=np.float32)
        exp_signed = np.where(v < 0.0, np.negative(mag).astype(np.float32), mag)
        flat_out[in_range] = np.where(ax < F32(0.5), poly, exp_signed)
    rest = np.where(~in_range)[0]
    for i in rest:
        flat_out[i] = _tanh_portable_scalar(flat_in[i])
    return out


def _exp_poly_array(v: np.ndarray) -> np.ndarray:
    """Fast-path exp_poly vectorised (inputs already finite and within [-87, 88])."""
    v = f32(v)
    t = np.multiply(v, LOG2E, dtype=np.float32)
    hb = (t.view(np.uint32) & np.uint32(0x80000000)) | np.uint32(0x3F000000)
    half = hb.view(np.float32)
    k_i = np.trunc(np.add(t, half, dtype=np.float32)).astype(np.int32)
    k = k_i.astype(np.float32)
    r = np.subtract(
        np.subtract(v, np.multiply(k, LN2_HI, dtype=np.float32), dtype=np.float32),
        np.multiply(k, LN2_LO, dtype=np.float32),
        dtype=np.float32,
    )
    p = np.full_like(r, _E6)
    for c in (_E5, _E4, _E3, _E2, _E1, _E0):
        p = np.add(np.multiply(p, r, dtype=np.float32), c, dtype=np.float32)
    scale = ((k_i + np.int32(127)).astype(np.uint32) << np.uint32(23)).view(np.float32)
    return np.multiply(p, scale, dtype=np.float32)


def _sigmoid_fast_scalar(x: np.float32) -> np.float32:
    x = F32(x)
    e = _exp_poly_scalar(F32(-abs(x)))
    denom = _fadd(F32(1.0), e)
    return _fdiv(F32(1.0), denom) if x >= 0.0 else _fdiv(e, denom)


def _sigmoid_portable_scalar(x: Any) -> np.float32:
    x = F32(x)
    if np.isnan(x):
        return x
    ax = F32(abs(x))
    if ax <= F32(87.0):
        return _sigmoid_fast_scalar(x)
    e = _exp_portable_scalar(F32(-ax))
    denom = _fadd(F32(1.0), e)
    return _fdiv(F32(1.0), denom) if x >= 0.0 else _fdiv(e, denom)


def sigmoid_portable(x: Any) -> np.ndarray:
    arr = np.asarray(x, dtype=np.float32)
    if arr.ndim == 0:
        return _sigmoid_portable_scalar(arr)
    out = np.empty_like(arr)
    flat_in = arr.reshape(-1)
    flat_out = out.reshape(-1)
    in_range = np.isfinite(flat_in) & (np.abs(flat_in) <= F32(87.0))
    if np.any(in_range):
        v = flat_in[in_range]
        e = _exp_poly_array(np.negative(np.abs(v)).astype(np.float32))
        denom = np.add(F32(1.0), e, dtype=np.float32)
        pos = np.divide(F32(1.0), denom, dtype=np.float32)
        neg = np.divide(e, denom, dtype=np.float32)
        flat_out[in_range] = np.where(v >= 0.0, pos, neg)
    rest = np.where(~in_range)[0]
    for i in rest:
        flat_out[i] = _sigmoid_portable_scalar(flat_in[i])
    return out


def _ln_portable_scalar(x: Any) -> np.float32:
    """Deterministic ln for x > 0 (range-reduced atanh series; validation/guard only)."""
    x = F32(x)
    if np.isnan(x):
        return x
    if x == F32(0.0):
        return F32(-np.inf)
    if x < F32(0.0):
        return F32(np.nan)
    if x == F32(np.inf):
        return x
    b = f32_bits(x)
    exp = (b >> 23) & 0xFF
    k = 0
    if exp == 0:
        x = _fmul(x, F32(16777216.0))
        b = f32_bits(x)
        exp = (b >> 23) & 0xFF
        k = -24
    k += exp - 127
    m = f32_from_bits((b & 0x007FFFFF) | (127 << 23))
    z = _fdiv(_fsub(m, F32(1.0)), _fadd(m, F32(1.0)))
    z2 = _fmul(z, z)
    p = _LN_C15
    for c in (_LN_C13, _LN_C11, _LN_C9, _LN_C7, _LN_C5, _LN_C3):
        p = _fadd(c, _fmul(z2, p))
    series = _fmul(_fmul(F32(2.0), z), _fadd(F32(1.0), _fmul(z2, p)))
    return _fadd(_fmul(F32(k), LN2_F32), series)


def ln_portable(x: Any) -> np.ndarray:
    arr = np.asarray(x, dtype=np.float32)
    if arr.ndim == 0:
        return _ln_portable_scalar(arr)
    out = np.empty_like(arr)
    flat_in = arr.reshape(-1)
    flat_out = out.reshape(-1)
    for i in range(flat_in.size):
        flat_out[i] = _ln_portable_scalar(flat_in[i])
    return out


def softmax_masked_portable(scores: np.ndarray, mask: np.ndarray) -> np.ndarray:
    """Vectorised stable masked softmax; bit-identical to gorca-cpu `softmax_masked_portable`.

    `scores`/`mask` may be 1-D (V) or have leading batch dims (..., V).  Unmasked outputs are 0.
    """
    s = np.asarray(scores, dtype=np.float32)
    m = np.asarray(mask, dtype=bool)
    if m.shape[-1] < s.shape[-1]:
        return s.copy()
    single = s.ndim == 1
    if single:
        s2 = s[None, :]
        m2 = m[None, :]
    else:
        s2 = s
        m2 = m
    lead = s2.shape[:-1]
    n = s2.shape[-1]
    out = np.zeros_like(s2)
    flat_s = s2.reshape(-1, n)
    flat_m = m2.reshape(-1, n)
    flat_o = out.reshape(-1, n)
    for r in range(flat_s.shape[0]):
        sr = flat_s[r]
        mr = flat_m[r]
        if not np.any(mr):
            continue
        kept = sr[mr]
        if np.isnan(kept).any():
            o = np.zeros(n, dtype=np.float32)
            o[mr] = np.float32(np.nan)
            flat_o[r] = o
            continue
        mx = kept.max()
        if not np.isfinite(mx):
            # Follow the portable implementation (NaN/inf propagation is host-independent).
            if np.isposinf(kept).any():
                # inf - inf -> NaN in exp; portable max=inf then exp(s-inf) NaN for inf entries.
                e = exp_portable(np.subtract(sr, mx, dtype=np.float32))
                e = np.where(mr, e, F32(0.0))
                summ = F32(0.0)
                for i in range(n):
                    if mr[i]:
                        summ = _fadd(summ, e[i])
                for i in range(n):
                    if mr[i]:
                        e[i] = _fdiv(e[i], summ)
                flat_o[r] = e
                continue
        e = np.zeros(n, dtype=np.float32)
        # Compute exp over kept entries in index order.
        for i in range(n):
            if mr[i]:
                e[i] = _exp_portable_scalar(_fsub(sr[i], mx))
        summ = F32(0.0)
        for i in range(n):
            if mr[i]:
                summ = _fadd(summ, e[i])
        for i in range(n):
            if mr[i]:
                e[i] = _fdiv(e[i], summ)
        flat_o[r] = e
    return out[0] if single else out


def softmax_masked_fast(scores: np.ndarray, mask: np.ndarray) -> np.ndarray:
    """Vectorised masked softmax for finite scores; verified bit-identical to portable."""
    s = np.asarray(scores, dtype=np.float32)
    m = np.asarray(mask, dtype=bool)
    if m.shape[-1] < s.shape[-1]:
        return s.copy()
    single = s.ndim == 1
    if single:
        s2 = s[None, :]
        m2 = m[None, :]
    else:
        s2 = s
        m2 = m
    n = s2.shape[-1]
    neg_inf = F32(-np.inf)
    masked_scores = np.where(m2, s2, neg_inf)
    has_nan = np.isnan(s2) & m2
    mx = np.max(masked_scores, axis=-1, keepdims=True)  # (...,1)
    any_m = np.any(m2, axis=-1, keepdims=True)          # (...,1)
    diff = np.subtract(s2, mx, dtype=np.float32)
    e = np.where(m2, exp_portable(np.where(m2, diff, F32(0.0))), F32(0.0))
    # Sum in ascending index order; prepend zero.
    summ = _prepend_zero_sum(e, axis=-1)                # (...)
    any_m_flat = any_m[..., 0]                          # (...)
    safe = np.where(any_m_flat, summ, F32(1.0))
    out = np.where(m2, np.divide(e, safe[..., None], dtype=np.float32), F32(0.0))
    # Special-case rows with NaN or non-finite max via portable fallback (rare).
    bad_rows = np.any(has_nan, axis=-1)
    finite_max = np.isfinite(mx[..., 0])
    need_fallback = bad_rows | (~finite_max & any_m_flat)
    if np.any(need_fallback):
        flat_out = out.reshape(-1, n)
        flat_s = s2.reshape(-1, n)
        flat_m = m2.reshape(-1, n)
        flat_bad = need_fallback.reshape(-1)
        for i in np.where(flat_bad)[0]:
            if not np.any(flat_m[i]):
                flat_out[i] = 0.0
            else:
                flat_out[i] = softmax_masked_portable(flat_s[i], flat_m[i])
    return out[0] if single else out


# ---------------------------------------------------------------------------------------------
# 2. Command vocabulary and candidate sets (numeric CoreCmd codes, language-independent)
# ---------------------------------------------------------------------------------------------

# Names follow crates/gorca-core/src/commands/table.rs (CoreCmd enum).  Numeric ids are the
# enum discriminants (`CoreCmd::X as u16`) at 0.8.1; Rust must build the same mapping from the
# enum variants (names are frozen in SPEC.md/test_vectors.json).
CMD_VOCAB_NAMES: list[str] = [
    "UNKNOWN",
    # 1..=16: GENERAL_CANDIDATES (baseline order)
    "ObjectNext", "ObjectPrev", "ObjectParent", "ObjectFirstChild",
    "ObjectNextInFlow", "ObjectPrevInFlow",
    "ReviewNextLine", "ReviewPrevLine", "ReviewNextWord", "ReviewPrevWord",
    "ReviewNextChar", "ReviewPrevChar", "ReviewTop", "ReviewBottom",
    "ReviewNextPage", "ReviewPrevPage",
    # 17..=32: BROWSE_CANDIDATES (baseline order)
    "BrowseCursorNextLine", "BrowseCursorPrevLine",
    "BrowseCursorNextWord", "BrowseCursorPrevWord",
    "BrowseCursorPageDown", "BrowseCursorPageUp",
    "QuicknavNextHeading", "QuicknavPrevHeading",
    "QuicknavNextLink", "QuicknavPrevLink",
    "QuicknavNextLandmark", "QuicknavPrevLandmark",
    "BrowseContainerStart", "BrowseContainerEnd",
    "BrowseActivate", "BrowseFind",
    # 33..=47: extended navigation-habit commands (0.9a candidate pool)
    "QuicknavNextList", "QuicknavPrevList",
    "QuicknavNextListItem", "QuicknavPrevListItem",
    "QuicknavNextCheckbox", "QuicknavPrevCheckbox",
    "QuicknavNextGraphic", "QuicknavPrevGraphic",
    "QuicknavNextButton", "QuicknavPrevButton",
    "QuicknavNextFormField", "QuicknavPrevFormField",
    "QuicknavNextEdit", "QuicknavPrevEdit",
    "QuicknavNextRadio",
]
CMD_VOCAB_IDS: list[int] = [
    0,  # UNKNOWN placeholder (not a real command)
    89, 90, 87, 88, 91, 92,
    57, 55, 60, 58, 63, 61, 64, 65, 69, 68,
    105, 106, 109, 110, 116, 115,
    117, 118, 137, 138, 169, 170,
    102, 103, 101, 96,
    145, 146, 147, 148, 161, 162,
    163, 164, 149, 150, 143, 144,
    151, 152, 157,
]
assert len(CMD_VOCAB_NAMES) == VOCAB_SIZE == len(CMD_VOCAB_IDS) == 48

CMD_NAME_TO_SLOT = {name: i for i, name in enumerate(CMD_VOCAB_NAMES)}
CMD_ID_TO_SLOT = {cid: i for i, cid in enumerate(CMD_VOCAB_IDS) if i > 0}
CMD_SLOT_TO_ID = {i: cid for i, cid in enumerate(CMD_VOCAB_IDS) if i > 0}


def slot_of_command(cmd_id: int) -> int:
    """Map a CoreCmd numeric id to its closed vocabulary slot (0 = UNKNOWN)."""
    return CMD_ID_TO_SLOT.get(int(cmd_id), 0)


def command_of_slot(slot: int) -> int:
    return CMD_VOCAB_IDS[int(slot) & 0x3F]


# Baseline candidate orders used by the caller (existing Gorca candidate lists).
GENERAL_CANDIDATES_IDS = [
    89, 90, 87, 88, 91, 92, 57, 55, 60, 58, 63, 61, 64, 65, 69, 68,
]
BROWSE_CANDIDATES_IDS = [
    105, 106, 109, 110, 116, 115, 117, 118, 137, 138, 169, 170, 102, 103, 101, 96,
]
# Reference 0.9a Browse candidate set for habit coverage (all in the closed vocab, <= 16).
BROWSE_HABIT_CANDIDATES_IDS = [
    105, 106, 117, 118, 145, 146, 147, 148,
    161, 162, 163, 164, 137, 143, 149, 101,
]
assert len(GENERAL_CANDIDATES_IDS) == 16
assert len(BROWSE_CANDIDATES_IDS) == 16
assert len(BROWSE_HABIT_CANDIDATES_IDS) == 16
for _c in GENERAL_CANDIDATES_IDS + BROWSE_CANDIDATES_IDS + BROWSE_HABIT_CANDIDATES_IDS:
    assert _c in CMD_ID_TO_SLOT, _c


def candidate_mask(command_ids: Sequence[int]) -> int:
    """Build the 48-bit candidate mask; validates caller bounds (<= 16 unique commands)."""
    if len(command_ids) > MAX_CANDIDATES:
        raise ValueError(f"candidate set exceeds {MAX_CANDIDATES}: {len(command_ids)}")
    mask = 0
    seen = set()
    for cid in command_ids:
        slot = slot_of_command(cid)
        if slot not in seen:
            seen.add(slot)
            mask |= 1 << slot
    if sum(1 for s in seen if s != 0) > MAX_CANDIDATES:
        raise ValueError("unique candidate count exceeds 16")
    return mask


def mask_slots(mask: int) -> list[int]:
    return [i for i in range(VOCAB_SIZE) if (mask >> i) & 1]


def mask_to_bool_array(mask: int) -> np.ndarray:
    return np.array([(mask >> i) & 1 != 0 for i in range(VOCAB_SIZE)], dtype=bool)


# ---------------------------------------------------------------------------------------------
# 3. Feature extraction (text-free integer codes only)
# ---------------------------------------------------------------------------------------------

# Feature field order is frozen; offsets in the 48-dim input vector.
FIELD_ORDER = (
    "mode", "role", "depth", "prev_cmd", "prev_outcome",
    "status", "landmark", "channel", "dwell", "item_class",
)
FIELD_ROWS = {
    "mode": 7,         # 0..5 modes, 6 unknown
    "role": 96,        # SemRole codes 0..93; 94 reserved; 95 overflow
    "depth": 8,        # depth_bucket 0..7
    "prev_cmd": 48,    # vocab slot (0 = none/unknown)
    "prev_outcome": 8, # 0..6, 7 = none
    "status": 64,      # status bits 0..63
    "landmark": 16,    # landmark codes 0..8, clamped to 15
    "channel": 7,      # 0..5, 6 unknown
    "dwell": 5,        # 0..3, 4 none/unknown
    "item_class": 16,  # 0..15
}
FIELD_DIMS = {
    "mode": 4,
    "role": 8,
    "depth": 4,
    "prev_cmd": 8,
    "prev_outcome": 4,
    "status": 4,
    "landmark": 4,
    "channel": 4,
    "dwell": 4,
    "item_class": 4,
}
FIELD_OFFSETS: dict[str, int] = {}
_off = 0
for _name in FIELD_ORDER:
    FIELD_OFFSETS[_name] = _off
    _off += FIELD_DIMS[_name]
assert _off == INPUT_DIM == 48
for _name in FIELD_ORDER:
    assert FIELD_DIMS[_name] == FIELD_DIMS[_name]

EMBED_SECTIONS: list[tuple[str, int, int]] = [
    (name, FIELD_ROWS[name], FIELD_DIMS[name]) for name in FIELD_ORDER
]
EMBED_PARAM_COUNT = sum(rows * dim for _, rows, dim in EMBED_SECTIONS)


def feature_indices(
    *,
    mode: int,
    role: int,
    depth: int,
    prev_command: int | None,
    prev_outcome: int | None,
    status: int,
    landmark: int,
    channel: int,
    dwell: int,
    item_class: int,
) -> tuple[int, ...]:
    """Map raw integer event fields to the 10 frozen feature row indices."""
    mode_i = mode if 0 <= mode < 6 else 6
    role_i = role if 0 <= role <= 93 else 95
    depth_i = ((depth if depth <= 31 else 31) >> 2) & 0x7
    prev_cmd_i = slot_of_command(prev_command) if prev_command is not None else 0
    prev_out_i = prev_outcome if (prev_outcome is not None and 0 <= prev_outcome < 7) else 7
    status_i = status if 0 <= status < 64 else 63
    landmark_i = landmark if 0 <= landmark < 16 else 15
    channel_i = channel if 0 <= channel < 6 else 6
    dwell_i = dwell if 0 <= dwell < 4 else 4
    item_i = item_class if 0 <= item_class < 16 else 15
    return (mode_i, role_i, depth_i, prev_cmd_i, prev_out_i, status_i,
            landmark_i, channel_i, dwell_i, item_i)


def event_feature_indices(event: dict[str, Any] | Any, prev_outcome: int | None = None) -> tuple[int, ...]:
    """Extract feature row indices from an `ExpEvent`-shaped mapping or object.

    `prev_outcome` is the outcome code of the immediately preceding event in the same segment
    (`None` at a segment start).  Only integer fields are read; no text/name exists on the
    event by construction.
    """
    if isinstance(event, dict):
        node = event["node"]
        return feature_indices(
            mode=int(event["mode"]),
            role=int(node["role"]),
            depth=int(node["depth"]),
            prev_command=event.get("prev_command"),
            prev_outcome=prev_outcome,
            status=int(node["status"]),
            landmark=int(node["landmark"]),
            channel=int(event["channel"]),
            dwell=int(event["dwell"]),
            item_class=int(event["item_class"]),
        )
    node = event.node
    return feature_indices(
        mode=int(event.mode),
        role=int(node.role),
        depth=int(node.depth),
        prev_command=event.prev_command,
        prev_outcome=prev_outcome,
        status=int(node.status),
        landmark=int(node.landmark),
        channel=int(event.channel),
        dwell=int(event.dwell),
        item_class=int(event.item_class),
    )


def context_feature_indices(
    *,
    mode: int,
    role_bucket: int,
    depth_bucket: int,
    prev_command: int | None,
    status: int,
    landmark: int,
    prev_outcome: int | None = None,
    channel: int = CHANNEL_KEY,
    dwell: int = 0,
    item_class: int = 0,
) -> tuple[int, ...]:
    """Feature rows when only coarse context features are available (heuristic seam).

    The coarse role/depth buckets are expanded back to representative role/depth codes:
    role = role_bucket * 16, depth = depth_bucket * 4.  Live runtime should pass the full
    Event/NodeClass features; this helper exists for context-only callers.
    """
    return feature_indices(
        mode=mode,
        role=min(int(role_bucket), 15) * 16,
        depth=min(int(depth_bucket), 7) * 4,
        prev_command=prev_command,
        prev_outcome=prev_outcome,
        status=status,
        landmark=landmark,
        channel=channel,
        dwell=dwell,
        item_class=item_class,
    )


def feature_one_hot_value(field_idx: int, row: int) -> int:
    """Raw integer code reported in explain records for a feature row."""
    return int(row)


# ---------------------------------------------------------------------------------------------
# 4. Parameter layout, deterministic initialisation, model state
# ---------------------------------------------------------------------------------------------

@dataclass(frozen=True)
class Section:
    name: str
    rows: int
    cols: int

    @property
    def size(self) -> int:
        return self.rows * self.cols


def param_sections(hidden: int) -> list[Section]:
    if hidden not in ALLOWED_HIDDEN:
        raise ValueError(f"hidden size must be in {ALLOWED_HIDDEN}")
    secs: list[Section] = []
    for name, rows, dim in EMBED_SECTIONS:
        secs.append(Section(f"E_{name}", rows, dim))
    for g in ("z", "r", "n"):
        secs.append(Section(f"W_{g}", hidden, INPUT_DIM))
    for g in ("z", "r", "n"):
        secs.append(Section(f"U_{g}", hidden, hidden))
    for g in ("z", "r", "n"):
        secs.append(Section(f"b_{g}", hidden, 1))
    secs.append(Section("C_emb", VOCAB_SIZE, hidden))
    secs.append(Section("C_bias", VOCAB_SIZE, 1))
    return secs


def param_layout(hidden: int) -> tuple[list[Section], dict[str, int]]:
    secs = param_sections(hidden)
    offsets: dict[str, int] = {}
    off = 0
    for s in secs:
        offsets[s.name] = off
        off += s.size
    return secs, offsets


def param_count(hidden: int) -> int:
    return sum(s.size for s in param_sections(hidden))


# Sections that receive random uniform initialisation, in flat parameter order.
RANDOM_SECTIONS = [
    *(f"E_{name}" for name in FIELD_ORDER),
    "W_z", "W_r", "W_n", "U_z", "U_r", "U_n", "C_emb",
]
ZERO_SECTIONS = ["b_z", "b_r", "b_n", "C_bias"]


def splitmix64_next(state: int) -> tuple[int, int]:
    """SplitMix64: returns (next_state, u64 output).  Wrapping 64-bit arithmetic."""
    state = (state + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
    z = state
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
    return state, (z ^ (z >> 31)) & 0xFFFFFFFFFFFFFFFF


def splitmix64_uniform_signed(
    state: int, bound: np.float32 = INIT_BOUND
) -> tuple[int, np.float32]:
    """One deterministic uniform draw in [-bound, +bound) as f32 (exact operation order)."""
    state, z = splitmix64_next(state)
    u24 = (z >> 40) & 0xFFFFFF
    # u24 * 2^-23 - 1 is exact in f32 for all 24-bit u24 (values are multiples of 2^-23).
    unit = _fsub(_fmul(F32(u24), F32(1.0 / 8388608.0)), F32(1.0))
    return state, _fmul(unit, bound)


def init_params(hidden: int = DEFAULT_HIDDEN, seed: int = INIT_SEED) -> np.ndarray:
    """Deterministic initial parameter vector (flat canonical layout)."""
    secs, offsets = param_layout(hidden)
    theta = np.zeros(param_count(hidden), dtype=np.float32)
    state = seed
    for name in RANDOM_SECTIONS:
        sec = next(s for s in secs if s.name == name)
        start = offsets[name]
        for i in range(sec.size):
            state, v = splitmix64_uniform_signed(state, INIT_BOUND)
            theta[start + i] = v
    return theta


class Model:
    """Parameter views + Adam state + frozen configuration."""

    def __init__(self, hidden: int = DEFAULT_HIDDEN, theta: np.ndarray | None = None,
                 adam_m: np.ndarray | None = None, adam_v: np.ndarray | None = None,
                 adam_step: int = 0, b1_pow: np.float32 | None = None,
                 b2_pow: np.float32 | None = None):
        if hidden not in ALLOWED_HIDDEN:
            raise ValueError(f"hidden size must be in {ALLOWED_HIDDEN}")
        self.hidden = hidden
        self.sections, self.offsets = param_layout(hidden)
        self.count = param_count(hidden)
        self.theta = init_params(hidden) if theta is None else np.array(theta, dtype=np.float32).copy()
        if self.theta.shape != (self.count,):
            raise ValueError(f"theta shape {self.theta.shape} != ({self.count},)")
        self.m = np.zeros(self.count, dtype=np.float32) if adam_m is None else np.array(adam_m, dtype=np.float32).copy()
        self.v = np.zeros(self.count, dtype=np.float32) if adam_v is None else np.array(adam_v, dtype=np.float32).copy()
        self.adam_step = int(adam_step)
        self.b1_pow = F32(1.0) if b1_pow is None else F32(b1_pow)
        self.b2_pow = F32(1.0) if b2_pow is None else F32(b2_pow)
        self.enabled = True
        # Views refreshed after any theta replacement.
        self._bind_views()

    def _bind_views(self) -> None:
        self.view: dict[str, np.ndarray] = {}
        for s in self.sections:
            off = self.offsets[s.name]
            arr = self.theta[off:off + s.size]
            self.view[s.name] = arr.reshape(s.rows, s.cols) if s.cols > 1 else arr

    def copy(self) -> "Model":
        m = Model(self.hidden, self.theta, self.m, self.v, self.adam_step, self.b1_pow, self.b2_pow)
        m.enabled = self.enabled
        return m

    def snapshot(self) -> tuple[np.ndarray, np.ndarray, np.ndarray, int, np.float32, np.float32]:
        return (self.theta.copy(), self.m.copy(), self.v.copy(), self.adam_step, F32(self.b1_pow), F32(self.b2_pow))

    def restore(self, snap: tuple[np.ndarray, np.ndarray, np.ndarray, int, np.float32, np.float32]) -> None:
        self.theta = np.array(snap[0], dtype=np.float32).copy()
        self.m = np.array(snap[1], dtype=np.float32).copy()
        self.v = np.array(snap[2], dtype=np.float32).copy()
        self.adam_step = int(snap[3])
        self.b1_pow = F32(snap[4])
        self.b2_pow = F32(snap[5])
        self._bind_views()

    def set_theta(self, theta: np.ndarray) -> None:
        self.theta = np.asarray(theta, dtype=np.float32).copy()
        self._bind_views()

    # ---- embedding lookup ----
    def embed(self, feats: np.ndarray) -> np.ndarray:
        """`feats (..., 10) int` -> `x (..., 48) f32` by concatenating field table rows."""
        feats = np.asarray(feats, dtype=np.int32)
        lead = feats.shape[:-1]
        x = np.empty(lead + (INPUT_DIM,), dtype=np.float32)
        for fi, (name, _rows, dim) in enumerate(EMBED_SECTIONS):
            table = self.view[f"E_{name}"]
            rows = feats[..., fi]
            x[..., FIELD_OFFSETS[name]:FIELD_OFFSETS[name] + dim] = table[rows]
        return x

    # ---- GRU cell forward (one timestep, batched) ----
    def gru_step(self, x: np.ndarray, h_prev: np.ndarray) -> tuple[np.ndarray, dict[str, np.ndarray]]:
        """One GRU step for batch `x (B,48)`, `h_prev (B,h)`.

        Returns `(h_new, cache)` with intermediate tensors for BPTT.
        """
        x = f32(x)
        h_prev = f32(h_prev)
        Wz, Wr, Wn = self.view["W_z"], self.view["W_r"], self.view["W_n"]
        Uz, Ur, Un = self.view["U_z"], self.view["U_r"], self.view["U_n"]
        bz, br, bn = self.view["b_z"], self.view["b_r"], self.view["b_n"]
        Wz_x = matvec_fixed(Wz, x)
        Wr_x = matvec_fixed(Wr, x)
        Wn_x = matvec_fixed(Wn, x)
        Uz_h = matvec_fixed(Uz, h_prev)
        Ur_h = matvec_fixed(Ur, h_prev)
        z_pre = _fadd(_fadd(Wz_x, Uz_h), bz)
        r_pre = _fadd(_fadd(Wr_x, Ur_h), br)
        z = sigmoid_portable(z_pre)
        r = sigmoid_portable(r_pre)
        rh = _fmul(r, h_prev)
        Un_rh = matvec_fixed(Un, rh)
        n_pre = _fadd(_fadd(Wn_x, Un_rh), bn)
        n = tanh_portable(n_pre)
        one_minus_z = _fsub(F32(1.0), z)
        term1 = _fmul(one_minus_z, h_prev)
        term2 = _fmul(z, n)
        h_new = _fadd(term1, term2)
        return h_new, {
            "x": x, "h_prev": h_prev, "z": z, "r": r, "n": n, "rh": rh,
            "z_pre": z_pre, "r_pre": r_pre, "n_pre": n_pre, "h": h_new,
        }

    # ---- candidate head: scores for all 48 vocab slots ----
    def head_scores(self, h: np.ndarray) -> np.ndarray:
        """`h (..., h)` -> `scores (..., V)` = fixed-order dot with C_emb rows + C_bias."""
        h = f32(h)
        lead = h.shape[:-1]
        flat = h.reshape(-1, self.hidden)
        C_emb = self.view["C_emb"]  # (V, h)
        # Row-major dot per vocab slot in fixed order.
        prod = np.multiply(C_emb[None, :, :], flat[:, None, :], dtype=np.float32)
        dots = _prepend_zero_sum(prod, axis=2)  # (B,V)
        scores = _fadd(dots, self.view["C_bias"][None, :])
        return scores.reshape(lead + (VOCAB_SIZE,))

    # ---- single-step inference with history ----
    def forward_step(self, h_prev: np.ndarray, feats: Sequence[int]) -> tuple[np.ndarray, np.ndarray]:
        """One event context: returns `(h_new, scores[48])`."""
        f = np.asarray(feats, dtype=np.int32).reshape(1, -1)
        x = self.embed(f)
        h_prev = f32(h_prev).reshape(1, self.hidden)
        h_new, _ = self.gru_step(x, h_prev)
        scores = self.head_scores(h_new)
        return h_new[0], scores[0]

    # ---- explain attribution for a chosen command ----
    def explain_chosen(self, h_prev: np.ndarray, feats: Sequence[int], chosen_slot: int,
                       top_fields: int = 2, top_hidden: int = 4) -> dict[str, Any]:
        """Leave-one-feature-out forward attribution + output-head weights (no gradients)."""
        feats = tuple(int(v) for v in feats)
        h_prev = f32(h_prev).reshape(1, self.hidden)
        f = np.asarray(feats, dtype=np.int32).reshape(1, -1)
        x = self.embed(f)
        h_new, _ = self.gru_step(x, h_prev)
        scores = self.head_scores(h_new)
        chosen_vocab_bits = chosen_slot
        score_c = F32(scores[0, chosen_slot])
        f32_score = float(score_c)
        field_deltas: list[tuple[int, int, np.float32]] = []
        for fi, name in enumerate(FIELD_ORDER):
            x_mod = x.copy()
            off = FIELD_OFFSETS[name]
            dim = FIELD_DIMS[name]
            x_mod[0, off:off + dim] = F32(0.0)
            h_mod, _ = self.gru_step(x_mod, h_prev)
            s_mod = F32(self.head_scores(h_mod)[0, chosen_slot])
            delta = _fsub(score_c, s_mod)
            field_deltas.append((fi, feats[fi], delta))
        # Rank by |delta| descending, tie by field id ascending.
        ranked_fields = sorted(
            field_deltas,
            key=lambda t: (-abs(float(t[2])), t[0]),
        )[:top_fields]
        h = h_new[0]
        e_c = self.view["C_emb"][chosen_slot]
        contribs = _fmul(h, e_c)
        # Rank hidden dims by |h[k]*e_c[k]| descending, tie k ascending.
        ranked_hidden = sorted(
            range(self.hidden),
            key=lambda k: (-abs(float(contribs[k])), k),
        )[:top_hidden]
        return {
            "policy": MODEL_POLICY_ID,
            "table_version": MODEL_TABLE_VERSION,
            "schema": MODEL_SCHEMA,
            "chosen_slot": int(chosen_slot),
            "chosen_command": int(command_of_slot(chosen_slot)),
            "score": f32_score,
            "bias": float(F32(self.view["C_bias"][chosen_slot])),
            "top_fields": [
                {
                    "field_id": int(fi),
                    "field": FIELD_ORDER[fi],
                    "feature_code": int(code),
                    "score_delta": float(F32(delta)),
                }
                for fi, code, delta in ranked_fields
            ],
            "top_hidden": [
                {
                    "dim": int(k),
                    "h": float(F32(h[k])),
                    "head_weight": float(F32(e_c[k])),
                    "contribution": float(F32(contribs[k])),
                }
                for k in ranked_hidden
            ],
        }

    # ---- inference with cold-start shrinkage against heuristic scores ----
    def rank_with_shrinkage(
        self, scores: np.ndarray, candidate_ids: Sequence[int],
        heuristic_scores_milli: Sequence[int], n_events: int,
        model_ready: bool = True,
    ) -> tuple[list[int], list[float], np.float32]:
        """Blend model logits with heuristic scores via w = n/(n+k), tie by command id asc.

        Returns `(ordered_command_ids, combined_scores, w)`.
        """
        w = blend_weight(n_events) if (model_ready and self.enabled) else F32(0.0)
        one_minus_w = _fsub(F32(1.0), w)
        combined: list[tuple[int, np.float32, int]] = []
        for cid, hs in zip(candidate_ids, heuristic_scores_milli):
            slot = slot_of_command(cid)
            m = F32(scores[slot])
            h = _fdiv(F32(F32(hs)), F32(1000.0))
            s = _fadd(_fmul(one_minus_w, h), _fmul(w, m))
            combined.append((int(cid), F32(s), slot))
        combined.sort(key=lambda t: (-float(t[1]), t[0]))
        return [t[0] for t in combined], [float(t[1]) for t in combined], w

    # ---- single-sequence forward with hidden reset (validation/eval) ----
    def eval_sequence(
        self, feats: np.ndarray, masks: np.ndarray, targets: np.ndarray,
        weights: np.ndarray, valid: np.ndarray,
    ) -> tuple[float, np.ndarray, np.ndarray]:
        """Forward on one padded sequence `(T,10)`, `(T,V)`, `(T,)`, `(T,)`, `(T,)`.

        Returns `(mean_ce_unweighted, probabilities (T,V), scores (T,V))`.
        """
        feats = np.asarray(feats, dtype=np.int32)
        masks = np.asarray(masks, dtype=bool)
        targets = np.asarray(targets, dtype=np.int32)
        valid = np.asarray(valid, dtype=bool)
        T = feats.shape[0]
        h = np.zeros(self.hidden, dtype=np.float32)
        probs_out = np.zeros((T, VOCAB_SIZE), dtype=np.float32)
        scores_out = np.zeros((T, VOCAB_SIZE), dtype=np.float32)
        ce_sum = F32(0.0)
        n = 0
        for t in range(T):
            x = self.embed(feats[t][None, :])
            h, _ = self.gru_step(x, h[None, :])
            h = h[0]
            scores = self.head_scores(h)
            m = masks[t]
            probs = softmax_masked_fast(scores, m)
            scores_out[t] = scores
            probs_out[t] = probs
            if valid[t]:
                mx = np.max(np.where(m, scores, F32(-np.inf)))
                ssum = F32(0.0)
                for v in range(VOCAB_SIZE):
                    if m[v]:
                        ssum = _fadd(ssum, _exp_portable_scalar(_fsub(scores[v], F32(mx))))
                lnsum = _ln_portable_scalar(ssum)
                ce = _fsub(lnsum, _fsub(F32(scores[int(targets[t])]), F32(mx)))
                ce_sum = _fadd(ce_sum, ce)
                n += 1
        return float(_fdiv(ce_sum, F32(max(n, 1)))), probs_out, scores_out

    # ---- full training batch: forward + backward + Adam ----
    def train_step(
        self, feats: np.ndarray, masks: np.ndarray, targets: np.ndarray,
        weights: np.ndarray, valid: np.ndarray,
        alpha: np.float32 = LEARNING_RATE,
        do_update: bool = True,
        clip: bool = True,
    ) -> dict[str, Any]:
        """One truncated-BPTT batch step (B=len(feats), T=feats.shape[1]) and Adam update.

        `feats (B,T,10) int`, `masks (B,T,48) bool`, `targets (B,T) int` vocab slot,
        `weights (B,T) f32`, `valid (B,T) bool`.
        Returns diagnostics; on non-finite gradients/parameters nothing is committed and
        `non_finite=True` is returned (caller rolls back/disables per the guard rule).
        """
        feats = np.asarray(feats, dtype=np.int32)
        masks = np.asarray(masks, dtype=bool)
        targets = np.asarray(targets, dtype=np.int32)
        weights = f32(weights)
        valid = np.asarray(valid, dtype=bool)
        B, T, _ = feats.shape
        h_dim = self.hidden
        x = self.embed(feats)  # (B,T,48)
        # ---- forward ----
        h = np.zeros((B, h_dim), dtype=np.float32)
        x_hist: list[np.ndarray] = []
        h_prev_hist: list[np.ndarray] = []
        z_hist: list[np.ndarray] = []
        r_hist: list[np.ndarray] = []
        n_hist: list[np.ndarray] = []
        rh_hist: list[np.ndarray] = []
        h_hist: list[np.ndarray] = []
        probs_hist: list[np.ndarray] = []
        ce = np.zeros((B, T), dtype=np.float32)
        N_valid = int(np.count_nonzero(valid))
        for t in range(T):
            h_new, cache = self.gru_step(x[:, t, :], h)
            scores = self.head_scores(h_new)
            m = masks[:, t, :]
            probs = softmax_masked_fast(scores, m)
            masked_scores = np.where(m, scores, F32(-np.inf))
            mx = np.max(masked_scores, axis=1)
            any_m = np.any(m, axis=1)
            lnsum = np.zeros(B, dtype=np.float32)
            for b in range(B):
                if not any_m[b]:
                    lnsum[b] = F32(0.0)
                    mx[b] = F32(0.0)
                    continue
                mx_b = F32(mx[b])
                ssum = F32(0.0)
                for v in range(VOCAB_SIZE):
                    if m[b, v]:
                        ssum = _fadd(ssum, _exp_portable_scalar(_fsub(scores[b, v], mx_b)))
                lnsum[b] = _ln_portable_scalar(ssum)
            for b in range(B):
                if valid[b, t]:
                    s_t = F32(scores[b, int(targets[b, t])])
                    ce[b, t] = _fsub(lnsum[b], _fsub(s_t, F32(mx[b])))
            x_hist.append(x[:, t, :])
            h_prev_hist.append(h.copy())
            z_hist.append(cache["z"])
            r_hist.append(cache["r"])
            n_hist.append(cache["n"])
            rh_hist.append(cache["rh"])
            h_hist.append(h_new)
            probs_hist.append(probs)
            h = h_new
        weighted_loss_sum = F32(0.0)
        for t in range(T):
            for b in range(B):
                if valid[b, t]:
                    weighted_loss_sum = _fadd(weighted_loss_sum, _fmul(weights[b, t], ce[b, t]))
        loss_mean = _fdiv(weighted_loss_sum, F32(max(N_valid, 1)))
        if N_valid == 0:
            return {"loss": float(loss_mean), "n_valid": 0, "updated": False,
                    "non_finite": False, "grad_norm": 0.0, "ce": ce, "grad": None}

        # ---- backward ----
        grads = {s.name: np.zeros(s.rows * s.cols, dtype=np.float32) for s in self.sections}
        gviews = {s.name: grads[s.name].reshape(s.rows, s.cols) if s.cols > 1 else grads[s.name]
                  for s in self.sections}
        dh_next = np.zeros((B, h_dim), dtype=np.float32)
        Wz, Wr, Wn = self.view["W_z"], self.view["W_r"], self.view["W_n"]
        Uz, Ur, Un = self.view["U_z"], self.view["U_r"], self.view["U_n"]
        C_emb = self.view["C_emb"]

        def bsum(arr: np.ndarray) -> np.ndarray:
            return _prepend_zero_sum(arr, axis=0)

        for t in range(T - 1, -1, -1):
            probs = probs_hist[t]
            m = masks[:, t, :]
            dlogits = np.zeros((B, VOCAB_SIZE), dtype=np.float32)
            for b in range(B):
                if not valid[b, t]:
                    continue
                w = weights[b, t]
                tgt = int(targets[b, t])
                onehot = np.zeros(VOCAB_SIZE, dtype=np.float32)
                onehot[tgt] = F32(1.0)
                diff = _fsub(probs[b], onehot)
                dl = _fmul(w, diff)
                dl = np.where(m[b], dl, F32(0.0)).astype(np.float32, copy=False)
                dlogits[b] = dl
            dlogits_sum = bsum(dlogits)
            gviews["C_bias"][:] = _fadd(gviews["C_bias"], dlogits_sum)
            h_t = h_hist[t]
            head_terms = np.multiply(dlogits[:, :, None], h_t[:, None, :], dtype=np.float32)
            gviews["C_emb"][:] = _fadd(gviews["C_emb"], bsum(head_terms))
            dh_head_terms = np.multiply(dlogits[:, :, None], C_emb[None, :, :], dtype=np.float32)
            dh_head = _prepend_zero_sum(dh_head_terms, axis=1)
            dh = _fadd(dh_head, dh_next)

            z = z_hist[t]
            r = r_hist[t]
            n = n_hist[t]
            rh = rh_hist[t]
            h_prev = h_prev_hist[t]
            x_t = x_hist[t]
            one_minus_z = _fsub(F32(1.0), z)
            dn = _fmul(dh, z)
            dz = _fmul(dh, _fsub(n, h_prev))
            sig_deriv_n = _fsub(F32(1.0), _fmul(n, n))
            dn_pre = _fmul(dn, sig_deriv_n)
            sig_deriv_z = _fmul(z, _fsub(F32(1.0), z))
            dz_pre = _fmul(dz, sig_deriv_z)
            drh = matvec_t_fixed(Un, dn_pre)
            dr = _fmul(drh, h_prev)
            sig_deriv_r = _fmul(r, _fsub(F32(1.0), r))
            dr_pre = _fmul(dr, sig_deriv_r)
            dh_prev = _fmul(dh, one_minus_z)
            dh_prev = _fadd(dh_prev, matvec_t_fixed(Uz, dz_pre))
            dh_prev = _fadd(dh_prev, matvec_t_fixed(Ur, dr_pre))
            dh_prev = _fadd(dh_prev, _fmul(drh, r))
            dx = _fadd(matvec_t_fixed(Wz, dz_pre), matvec_t_fixed(Wr, dr_pre))
            dx = _fadd(dx, matvec_t_fixed(Wn, dn_pre))
            gviews["W_z"][:] = _fadd(gviews["W_z"], bsum(np.multiply(dz_pre[:, :, None], x_t[:, None, :], dtype=np.float32)))
            gviews["W_r"][:] = _fadd(gviews["W_r"], bsum(np.multiply(dr_pre[:, :, None], x_t[:, None, :], dtype=np.float32)))
            gviews["W_n"][:] = _fadd(gviews["W_n"], bsum(np.multiply(dn_pre[:, :, None], x_t[:, None, :], dtype=np.float32)))
            gviews["U_z"][:] = _fadd(gviews["U_z"], bsum(np.multiply(dz_pre[:, :, None], h_prev[:, None, :], dtype=np.float32)))
            gviews["U_r"][:] = _fadd(gviews["U_r"], bsum(np.multiply(dr_pre[:, :, None], h_prev[:, None, :], dtype=np.float32)))
            gviews["U_n"][:] = _fadd(gviews["U_n"], bsum(np.multiply(dn_pre[:, :, None], rh[:, None, :], dtype=np.float32)))
            gviews["b_z"][:] = _fadd(gviews["b_z"], bsum(dz_pre))
            gviews["b_r"][:] = _fadd(gviews["b_r"], bsum(dr_pre))
            gviews["b_n"][:] = _fadd(gviews["b_n"], bsum(dn_pre))
            # embedding gradients: t descending, field order, b ascending, j ascending
            for fi, name in enumerate(FIELD_ORDER):
                off = FIELD_OFFSETS[name]
                dim = FIELD_DIMS[name]
                table_grad = gviews[f"E_{name}"]
                for b in range(B):
                    row = int(feats[b, t, fi])
                    table_grad[row, :] = _fadd(table_grad[row, :], dx[b, off:off + dim])
            dh_next = dh_prev

        # Assemble flat gradient in canonical section order.
        grad = np.empty(self.count, dtype=np.float32)
        for s in self.sections:
            off = self.offsets[s.name]
            grad[off:off + s.size] = grads[s.name].reshape(-1)
        # Average over valid transitions (f32 division).
        grad = np.divide(grad, F32(N_valid), dtype=np.float32)
        # Gradient clipping: global L2 norm (canonical fixed-order dot).
        norm_sq = F32(dot_fixed(grad, grad))
        norm = _sqrt(norm_sq)
        if clip and float(norm_sq) > float(CLIP_NORM):
            scale = _fdiv(F32(1.0), norm)
            grad = _fmul(grad, scale)
        if not np.all(np.isfinite(grad)) or not np.isfinite(norm):
            return {"loss": float(loss_mean), "n_valid": N_valid, "updated": False,
                    "non_finite": True, "grad_norm": float(norm), "ce": ce, "grad": grad}
        if not do_update:
            return {"loss": float(loss_mean), "n_valid": N_valid, "updated": False,
                    "non_finite": False, "grad_norm": float(norm), "ce": ce, "grad": grad}
        # ---- Adam (explicit bias-corrected form) ----
        new_b1_pow = _fmul(self.b1_pow, BETA1)
        new_b2_pow = _fmul(self.b2_pow, BETA2)
        bc1 = _fsub(F32(1.0), new_b1_pow)
        bc2 = _fsub(F32(1.0), new_b2_pow)
        m_new = _fadd(_fmul(BETA1, self.m), _fmul(ONE_MINUS_BETA1, grad))
        v_new = _fadd(_fmul(BETA2, self.v), _fmul(ONE_MINUS_BETA2, _fmul(grad, grad)))
        m_hat = np.divide(m_new, bc1, dtype=np.float32)
        v_hat = np.divide(v_new, bc2, dtype=np.float32)
        denom = _fadd(_sqrt(v_hat), EPS)
        step = np.divide(m_hat, denom, dtype=np.float32)
        theta_new = _fsub(self.theta, _fmul(alpha, step))
        if not np.all(np.isfinite(theta_new)) or not np.all(np.isfinite(m_new)) or not np.all(np.isfinite(v_new)):
            return {"loss": float(loss_mean), "n_valid": N_valid, "updated": False,
                    "non_finite": True, "grad_norm": float(norm), "ce": ce, "grad": grad}
        self.theta = theta_new
        self.m = m_new.astype(np.float32, copy=True)
        self.v = v_new.astype(np.float32, copy=True)
        self.adam_step += 1
        self.b1_pow = new_b1_pow
        self.b2_pow = new_b2_pow
        self._bind_views()
        return {"loss": float(loss_mean), "n_valid": N_valid, "updated": True,
                "non_finite": False, "grad_norm": float(norm), "ce": ce, "grad": grad}


def blend_weight(n_events: int) -> np.float32:
    n = max(int(n_events), 0)
    return _fdiv(F32(n), _fadd(F32(n), F32(SHRINK_K)))


def outcome_weight(outcome_code: int) -> np.float32:
    return OUTCOME_WEIGHTS.get(int(outcome_code), DEFAULT_OUTCOME_WEIGHT)


# ---------------------------------------------------------------------------------------------
# 5. Deterministic heuristic policy exp.heur.v1 (baseline / validation guard / LC-G5)
# ---------------------------------------------------------------------------------------------

FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x00000100000001B3
DOMAIN_FULL = 0x6578702E63747831    # "exp.ctx1"
DOMAIN_COARSE = 0x6578702E636F6172  # "exp.coar"
DOMAIN_MODE = 0x6578702E6D6F6465    # "exp.mode"


class _Fnv:
    def __init__(self, domain: int):
        self.h = (FNV_OFFSET ^ domain) & 0xFFFFFFFFFFFFFFFF

    def write_u64(self, value: int) -> None:
        for b in int(value & 0xFFFFFFFFFFFFFFFF).to_bytes(8, "little"):
            self.h ^= b
            self.h = (self.h * FNV_PRIME) & 0xFFFFFFFFFFFFFFFF

    def finish(self) -> int:
        return self.h


def heuristic_role_bucket(role: int) -> int:
    return (role if role < 255 else 255) >> 4


def heuristic_depth_bucket(depth: int) -> int:
    return ((depth if depth <= 31 else 31) >> 2)


def heuristic_context_keys(event: dict[str, Any]) -> tuple[int, int, int]:
    node = event["node"]
    mode = int(event["mode"])
    rb = heuristic_role_bucket(int(node["role"]))
    db = heuristic_depth_bucket(int(node["depth"]))
    prev = event.get("prev_command")
    prev_code = 0xFFFF if prev is None else int(prev)
    status = int(node["status"])
    landmark = int(node["landmark"])
    hf = _Fnv(DOMAIN_FULL)
    for v in (mode, rb, db, prev_code, status, landmark):
        hf.write_u64(v)
    hc = _Fnv(DOMAIN_COARSE)
    for v in (mode, rb, db):
        hc.write_u64(v)
    hm = _Fnv(DOMAIN_MODE)
    hm.write_u64(mode)
    return hf.finish(), hc.finish(), hm.finish()


def decay_milli(age_days: int) -> int:
    halvings = age_days // RECENCY_HALF_LIFE_DAYS
    if halvings >= 10:
        return 0
    rem = age_days % RECENCY_HALF_LIFE_DAYS
    a = 1000 >> halvings
    b = 1000 >> (halvings + 1)
    return (a * (RECENCY_HALF_LIFE_DAYS - rem) + b * rem) // RECENCY_HALF_LIFE_DAYS


@dataclass
class HeuristicStore:
    scope: int
    created_day: int = 0
    updated_day: int = 0
    total_events: int = 0
    dropped_events: int = 0
    contexts: dict[int, dict[str, Any]] = field(default_factory=dict)
    transitions: dict[tuple[int, int], int] = field(default_factory=dict)
    trans_totals: dict[int, int] = field(default_factory=dict)

    def copy(self) -> "HeuristicStore":
        return HeuristicStore(
            scope=self.scope,
            created_day=self.created_day,
            updated_day=self.updated_day,
            total_events=self.total_events,
            dropped_events=self.dropped_events,
            contexts={
                k: {
                    "last_day": v["last_day"],
                    "total": v["total"],
                    "commands": {c: dict(st) for c, st in v["commands"].items()},
                }
                for k, v in self.contexts.items()
            },
            transitions=dict(self.transitions),
            trans_totals=dict(self.trans_totals),
        )

    def apply_event(self, event: dict[str, Any]) -> None:
        full, coarse, mode = heuristic_context_keys(event)
        day = int(event["day"])
        cmd = int(event["command"])
        if self.total_events == 0:
            self.created_day = day
            self.updated_day = day
        else:
            self.updated_day = max(self.updated_day, day)
        self.total_events += 1
        if full in self.contexts:
            key = full
        elif len(self.contexts) < MAX_HEURISTIC_CONTEXTS:
            key = full
        elif coarse in self.contexts:
            key = coarse
        elif mode in self.contexts:
            key = mode
        else:
            key = mode
        entry = self.contexts.get(key)
        if entry is None:
            entry = {"last_day": day, "total": 0, "commands": {}}
            self.contexts[key] = entry
        entry["last_day"] = max(entry["last_day"], day)
        entry["total"] += 1
        if cmd in entry["commands"]:
            stats = entry["commands"][cmd]
        elif len(entry["commands"]) < MAX_COMMANDS_PER_CONTEXT:
            stats = {"count": 0, "last_day": None, "positive": 0, "negative": 0}
            entry["commands"][cmd] = stats
        else:
            stats = None
        if stats is not None:
            stats["count"] += 1
            stats["last_day"] = day if stats["last_day"] is None else max(stats["last_day"], day)
            oc = int(event["outcome"])
            if oc in (OUTCOME_ACTIVATED, OUTCOME_ADVANCED):
                stats["positive"] += 1
            elif oc in (OUTCOME_REPEATED, OUTCOME_SKIPPED):
                stats["negative"] += 1
        prev = event.get("prev_command")
        if prev is not None:
            self._update_transition(int(prev), cmd)

    def _update_transition(self, prev: int, cmd: int) -> None:
        key = (prev, cmd)
        if key in self.transitions:
            self.transitions[key] += 1
        elif len(self.transitions) < MAX_TRANSITIONS:
            self.transitions[key] = 1
        else:
            return
        self.trans_totals[prev] = self.trans_totals.get(prev, 0) + 1

    def lookup_context(self, event: dict[str, Any]) -> dict[str, Any] | None:
        full, coarse, mode = heuristic_context_keys(event)
        return self.contexts.get(full) or self.contexts.get(coarse) or self.contexts.get(mode)

    def score_candidates(self, event: dict[str, Any], candidate_ids: Sequence[int]) -> list[dict[str, Any]]:
        """Return one contribution record per candidate in caller (baseline) order."""
        stats = self.lookup_context(event)
        node = event["node"]
        prev = event.get("prev_command")
        day = int(event["day"])
        trans_total = self.trans_totals.get(int(prev), 0) if prev is not None else 0
        out: list[dict[str, Any]] = []
        for index, cid in enumerate(candidate_ids[:MAX_CANDIDATES]):
            prior = max(PRIOR_MILLI - PRIOR_STEP_MILLI * index, 0)
            cmd_stats = stats["commands"].get(int(cid)) if stats else None
            total = stats["total"] if stats else 0
            count = cmd_stats["count"] if cmd_stats else 0
            freq_norm = min(1000, count * 1000 // (total + SHRINK_K_S)) if total > 0 else 0
            recency_norm = 0
            recency_bucket = None
            if cmd_stats and cmd_stats["last_day"] is not None:
                last = cmd_stats["last_day"]
                if day >= last:
                    age = day - last
                    if age <= RECENCY_MAX_AGE_DAYS:
                        recency_bucket = age
                        recency_norm = decay_milli(age)
                    else:
                        recency_bucket = RECENCY_MAX_AGE_DAYS
                        recency_norm = 0
            trans_count = self.transitions.get((int(prev), int(cid)), 0) if prev is not None else 0
            trans_norm = min(1000, trans_count * 1000 // (trans_total + SHRINK_K_T)) if trans_total > 0 else 0
            positive = cmd_stats["positive"] if cmd_stats else 0
            negative = cmd_stats["negative"] if cmd_stats else 0
            outcome_norm = (
                min(1000, positive * 1000 // (positive + negative + OUTCOME_K))
                if positive + negative > 0 else 0
            )
            score = (prior + WEIGHT_FREQ * freq_norm + WEIGHT_RECENCY * recency_norm
                     + WEIGHT_TRANSITION * trans_norm + WEIGHT_OUTCOME * outcome_norm)
            out.append({
                "command": int(cid),
                "prior": prior,
                "freq_norm": freq_norm,
                "recency_norm": recency_norm,
                "recency_bucket": recency_bucket,
                "trans_norm": trans_norm,
                "transition_count": trans_count,
                "outcome_norm": outcome_norm,
                "score_milli": score,
            })
        return out

    def rank(self, event: dict[str, Any], candidate_ids: Sequence[int]) -> list[int]:
        items = self.score_candidates(event, candidate_ids)
        items.sort(key=lambda it: (-it["score_milli"], it["command"]))
        return [it["command"] for it in items]

    def scores_milli_aligned(self, event: dict[str, Any], candidate_ids: Sequence[int]) -> list[int]:
        return [it["score_milli"] for it in self.score_candidates(event, candidate_ids)]


def heuristic_ce_for_events(
    heuristic: HeuristicStore,
    records: Sequence[dict[str, Any]],
) -> tuple[float, list[dict[str, Any]]]:
    """Mean unweighted heuristic cross-entropy over records (masked softmax of score/1000)."""
    total = F32(0.0)
    n = 0
    rows: list[dict[str, Any]] = []
    for rec in records:
        event = rec["event"]
        cands = rec["candidates"]
        target = int(event["command"])
        items = heuristic.score_candidates(event, cands)
        mask_bits = candidate_mask(cands)
        m = mask_to_bool_array(mask_bits)
        scores = np.zeros(VOCAB_SIZE, dtype=np.float32)
        for it in items:
            slot = slot_of_command(it["command"])
            scores[slot] = _fdiv(F32(it["score_milli"]), F32(1000.0))
        # Masked softmax over the vocab-slot array (ascending slot order).
        mx = F32(np.max(np.where(m, scores, F32(-np.inf))))
        ssum = F32(0.0)
        for v in range(VOCAB_SIZE):
            if m[v]:
                ssum = _fadd(ssum, _exp_portable_scalar(_fsub(scores[v], mx)))
        lnsum = _ln_portable_scalar(ssum)
        tslot = slot_of_command(target)
        ce = _fsub(lnsum, _fsub(F32(scores[tslot]), mx))
        total = _fadd(total, ce)
        n += 1
        rows.append({"ce": float(ce), "slot": tslot, "scores": scores})
    return float(_fdiv(total, F32(max(n, 1)))), rows


# ---------------------------------------------------------------------------------------------
# 6. gorca.exp.v2 checkpoint: canonical serialization, hash, decode/verify
# ---------------------------------------------------------------------------------------------

def _u16(v: int) -> bytes:
    return struct.pack("<H", int(v) & 0xFFFF)


def _u32(v: int) -> bytes:
    return struct.pack("<I", int(v) & 0xFFFFFFFF)


def _u64(v: int) -> bytes:
    return struct.pack("<Q", int(v) & 0xFFFFFFFFFFFFFFFF)


def _f32_bytes(arr: np.ndarray) -> bytes:
    return np.asarray(arr, dtype="<f4").tobytes(order="C")


def encode_exp_v2(
    model: Model,
    store: HeuristicStore,
    *,
    created_day: int | None = None,
    updated_day: int | None = None,
    validation_guard_checks: int = GUARD_CHECKS,
    replay_bytes: int = MAX_REPLAY_BYTES,
) -> bytes:
    """Encode the canonical `gorca.exp.v2` checkpoint (weights + moments + aggregates)."""
    if model.hidden not in ALLOWED_HIDDEN:
        raise ValueError("hidden size")
    if not np.all(np.isfinite(model.theta)) or not np.all(np.isfinite(model.m)) or not np.all(np.isfinite(model.v)):
        raise ValueError("refusing to encode non-finite model state")
    pcount = param_count(model.hidden)
    if pcount > 1_000_000:
        raise ValueError("param budget")
    created = store.created_day if created_day is None else int(created_day)
    updated = store.updated_day if updated_day is None else int(updated_day)
    if created > updated:
        raise ValueError("created_day after updated_day")
    if validation_guard_checks <= 0 or validation_guard_checks > 255:
        raise ValueError("validation_guard_checks out of range")
    if replay_bytes < 0 or replay_bytes > MAX_REPLAY_BYTES:
        raise ValueError("replay_bytes out of range")
    # Sort contexts and commands canonically.
    ctx_keys = sorted(store.contexts.keys())
    if len(ctx_keys) > MAX_HEURISTIC_CONTEXTS:
        raise ValueError("too many contexts")
    trans_keys = sorted(store.transitions.keys())
    if len(trans_keys) > MAX_TRANSITIONS:
        raise ValueError("too many transitions")
    body = bytearray()
    for key in ctx_keys:
        entry = store.contexts[key]
        cmds = sorted(entry["commands"].keys())
        if len(cmds) > MAX_COMMANDS_PER_CONTEXT:
            raise ValueError("too many commands per context")
        body += _u64(key)
        body += _u32(entry["total"])
        body += _u32(entry["last_day"])
        body += _u16(len(cmds))
        for cmd in cmds:
            st = entry["commands"][cmd]
            last = 0xFFFFFFFF if st["last_day"] is None else int(st["last_day"])
            body += _u16(cmd)
            body += _u32(st["count"])
            body += _u32(last)
            body += _u32(st["positive"])
            body += _u32(st["negative"])
    for (prev, cmd) in trans_keys:
        body += _u16(prev)
        body += _u16(cmd)
        body += _u32(store.transitions[(prev, cmd)])
    header = bytearray()
    header += CHECKPOINT_MAGIC
    header += _u16(EXP_FORMAT_V2)
    header += _u16(FEATURE_SCHEMA)
    header += _u32(EXP_FLAGS_V2)
    header += _u32(created)
    header += _u32(updated)
    header += _u64(store.scope)
    header += _u64(store.total_events)
    header += _u64(store.dropped_events)
    header += _u32(store.updated_day)
    header += _u32(len(ctx_keys))
    header += _u32(len(trans_keys))
    # model meta block (24 bytes)
    header += _u16(model.hidden)
    header += _u16(INPUT_DIM)
    header += _u16(VOCAB_SIZE)
    header += bytes([TRAINER_GRU_V1, int(validation_guard_checks) & 0xFF])
    header += _u32(pcount)
    header += _u32(2 * pcount)
    header += _u32(model.adam_step)
    header += _u32(replay_bytes)
    assert len(header) == CHECKPOINT_V2_HEADER_BYTES, len(header)
    out = bytearray(header)
    out += body
    out += _f32_bytes(model.theta)
    out += _f32_bytes(model.m)
    out += _f32_bytes(model.v)
    if len(out) + 32 > MAX_CHECKPOINT_BYTES:
        raise ValueError("checkpoint exceeds 4 MiB")
    digest = hashlib.sha256(bytes(out)).digest()
    out += digest
    return bytes(out)


def checkpoint_sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def decode_exp_v2(data: bytes) -> dict[str, Any]:
    """Decode and verify a `gorca.exp.v2` checkpoint fail-closed."""
    if len(data) < CHECKPOINT_V2_HEADER_BYTES + 32:
        raise ValueError("truncated")
    if len(data) > MAX_CHECKPOINT_BYTES:
        raise ValueError("too large")
    content, trailer = data[:-32], data[-32:]
    if hashlib.sha256(content).digest() != trailer:
        raise ValueError("checksum mismatch")
    off = 0
    magic = content[off:off + 4]; off += 4
    if magic != CHECKPOINT_MAGIC:
        raise ValueError("bad magic")
    fmt = struct.unpack_from("<H", content, off)[0]; off += 2
    schema = struct.unpack_from("<H", content, off)[0]; off += 2
    flags = struct.unpack_from("<I", content, off)[0]; off += 4
    if fmt != EXP_FORMAT_V2 or schema != FEATURE_SCHEMA:
        raise ValueError("unsupported version")
    if flags != EXP_FLAGS_V2:
        raise ValueError("unexpected flags")
    created, updated = struct.unpack_from("<II", content, off); off += 8
    if created > updated:
        raise ValueError("created > updated")
    scope = struct.unpack_from("<Q", content, off)[0]; off += 8
    total_events, dropped_events = struct.unpack_from("<QQ", content, off); off += 16
    last_day = struct.unpack_from("<I", content, off)[0]; off += 4
    n_ctx, n_trans = struct.unpack_from("<II", content, off); off += 8
    hidden, input_dim, vocab_size = struct.unpack_from("<HHH", content, off); off += 6
    trainer = content[off]; off += 1
    guard_checks = content[off]; off += 1
    pcount, mom_count, adam_step, replay_bytes = struct.unpack_from("<IIII", content, off); off += 16
    if off != CHECKPOINT_V2_HEADER_BYTES:
        raise ValueError("header size")
    if hidden not in ALLOWED_HIDDEN or input_dim != INPUT_DIM or vocab_size != VOCAB_SIZE:
        raise ValueError("model dims")
    if trainer != TRAINER_GRU_V1 or guard_checks == 0:
        raise ValueError("trainer/guard")
    if pcount != param_count(hidden) or mom_count != 2 * pcount:
        raise ValueError("param counts")
    if replay_bytes > MAX_REPLAY_BYTES:
        raise ValueError("replay bytes")
    if n_ctx > MAX_HEURISTIC_CONTEXTS or n_trans > MAX_TRANSITIONS:
        raise ValueError("section counts")
    store = HeuristicStore(scope=scope, created_day=created, updated_day=updated,
                           total_events=total_events, dropped_events=dropped_events,
                           contexts={}, transitions={}, trans_totals={})
    prev_ckey = None
    for _ in range(n_ctx):
        if off + 18 > len(content):
            raise ValueError("truncated contexts")
        key = struct.unpack_from("<Q", content, off)[0]; off += 8
        if prev_ckey is not None and key <= prev_ckey:
            raise ValueError("context keys not sorted")
        prev_ckey = key
        ctotal, clast, cmd_len = struct.unpack_from("<IIH", content, off); off += 10
        if cmd_len > MAX_COMMANDS_PER_CONTEXT:
            raise ValueError("cmd len")
        # contexts in header are stored with total/last_day; note write order: key,total,last_day,u16
        cmds = {}
        prev_cmd = None
        for _ in range(cmd_len):
            cmd, count, last, positive, negative = struct.unpack_from("<HIIII", content, off); off += 18
            if prev_cmd is not None and cmd <= prev_cmd:
                raise ValueError("commands not sorted")
            prev_cmd = cmd
            cmds[cmd] = {
                "count": count,
                "last_day": None if last == 0xFFFFFFFF else last,
                "positive": positive,
                "negative": negative,
            }
        store.contexts[key] = {"last_day": clast, "total": ctotal, "commands": cmds}
    prev_pair = None
    for _ in range(n_trans):
        if off + 8 > len(content):
            raise ValueError("truncated transitions")
        prev, cmd, count = struct.unpack_from("<HHI", content, off); off += 8
        if prev_pair is not None and (prev, cmd) <= prev_pair:
            raise ValueError("transitions not sorted")
        prev_pair = (prev, cmd)
        store.transitions[(prev, cmd)] = count
        store.trans_totals[prev] = store.trans_totals.get(prev, 0) + count
    need = pcount * 4 * 3
    if len(content) - off != need:
        raise ValueError("model section length")
    theta = np.frombuffer(content, dtype="<f4", count=pcount, offset=off).astype(np.float32)
    off += pcount * 4
    m = np.frombuffer(content, dtype="<f4", count=pcount, offset=off).astype(np.float32)
    off += pcount * 4
    v = np.frombuffer(content, dtype="<f4", count=pcount, offset=off).astype(np.float32)
    off += pcount * 4
    # Adam step is encoded in the header; powers are recomputed from step deterministically.
    b1_pow = np.float32(1.0)
    for _ in range(adam_step):
        b1_pow = F32(b1_pow * BETA1)
    b2_pow = np.float32(1.0)
    for _ in range(adam_step):
        b2_pow = F32(b2_pow * BETA2)
    if not (np.all(np.isfinite(theta)) and np.all(np.isfinite(m)) and np.all(np.isfinite(v))):
        raise ValueError("non-finite checkpoint")
    model = Model(hidden, theta=theta, adam_m=m, adam_v=v, adam_step=adam_step,
                  b1_pow=b1_pow, b2_pow=b2_pow)
    return {
        "format": 2,
        "feature_schema": schema,
        "flags": flags,
        "created_day": created,
        "updated_day": updated,
        "scope": scope,
        "total_bytes": len(data),
        "contexts": len(store.contexts),
        "transitions": len(store.transitions),
        "hidden": hidden,
        "param_count": pcount,
        "adam_moment_count": mom_count,
        "adam_step": adam_step,
        "replay_bytes": replay_bytes,
        "validation_guard_checks": guard_checks,
        "trainer": trainer,
        "store": store,
        "model": model,
        "sha256": hashlib.sha256(data).hexdigest(),
        "weights_sha256": hashlib.sha256(_f32_bytes(theta)).hexdigest(),
        "moments_sha256": hashlib.sha256(_f32_bytes(m) + _f32_bytes(v)).hexdigest(),
    }


# ---------------------------------------------------------------------------------------------
# 7. Deterministic synthetic replay corpus (text-free navigation habits, numeric command ids)
# ---------------------------------------------------------------------------------------------

CORPUS_VERSION = 1
CORPUS_SEED = 0x0C0A05A1
CORPUS_SCOPE = 0x1122334455667788

# Role -> landmark code used by the corpus (shared within heuristic role buckets).
_ROLE_LANDMARK = {
    ROLE_HEADING: 3, ROLE_IMG: 3, ROLE_LINK: 3, ROLE_STATIC_TEXT: 3,
    ROLE_LIST: 3, ROLE_LISTITEM: 3, ROLE_PARAGRAPH: 3, ROLE_GENERIC: 3,
    ROLE_FIGURE: 3, ROLE_ARTICLE: 3,
    ROLE_CHECKBOX: 7, ROLE_RADIO: 7, ROLE_BUTTON: 7, ROLE_FORM: 7,
}
_ROLE_PARENT = {
    ROLE_HEADING: ROLE_ARTICLE, ROLE_IMG: ROLE_ARTICLE, ROLE_LINK: ROLE_PARAGRAPH,
    ROLE_STATIC_TEXT: ROLE_PARAGRAPH, ROLE_LIST: ROLE_MAIN, ROLE_LISTITEM: ROLE_LIST,
    ROLE_PARAGRAPH: ROLE_ARTICLE, ROLE_GENERIC: ROLE_MAIN, ROLE_FIGURE: ROLE_ARTICLE,
    ROLE_CHECKBOX: ROLE_FORM, ROLE_RADIO: ROLE_FORM, ROLE_BUTTON: ROLE_FORM,
    ROLE_FORM: ROLE_MAIN,
}

# Persona default role distribution and per-role command distribution by mode.
# Command weights are integer weights (normalised by the sampler); commands are numeric ids
# from the closed vocabulary.  All weights are synthetic and language-independent.
PERSONAS: list[dict[str, Any]] = [
    {
        "name": "heading_scanner",
        "modes": {MODE_BROWSE: 1.0},
        "roles": [(ROLE_HEADING, 0.55), (ROLE_LINK, 0.25), (ROLE_STATIC_TEXT, 0.20)],
        "cmds": {
            MODE_BROWSE: {
                ROLE_HEADING: {117: 70, 118: 8, 137: 8, 101: 14},
                ROLE_LINK: {137: 50, 101: 25, 117: 20, 118: 5},
                ROLE_STATIC_TEXT: {117: 40, 137: 30, 101: 30},
            }
        },
        "dwell": [1, 1, 0, 2],
    },
    {
        "name": "list_scanner",
        "modes": {MODE_BROWSE: 1.0},
        "roles": [(ROLE_LIST, 0.35), (ROLE_LISTITEM, 0.55), (ROLE_STATIC_TEXT, 0.10)],
        "cmds": {
            MODE_BROWSE: {
                ROLE_LIST: {145: 48, 147: 21, 146: 6, 148: 8, 117: 8, 101: 9},
                ROLE_LISTITEM: {147: 53, 145: 16, 148: 11, 146: 5, 101: 10, 117: 5},
                ROLE_STATIC_TEXT: {145: 22, 147: 33, 117: 16, 101: 29},
            }
        },
        "dwell": [1, 2, 1, 2],
    },
    {
        "name": "form_checker",
        "modes": {MODE_BROWSE: 1.0},
        "roles": [(ROLE_CHECKBOX, 0.45), (ROLE_RADIO, 0.20), (ROLE_BUTTON, 0.20), (ROLE_FORM, 0.15)],
        "cmds": {
            MODE_BROWSE: {
                ROLE_CHECKBOX: {161: 60, 162: 13, 149: 10, 143: 11, 101: 6},
                ROLE_RADIO: {161: 43, 162: 11, 149: 22, 143: 12, 101: 12},
                ROLE_BUTTON: {149: 60, 161: 11, 143: 11, 101: 16, 162: 2},
                ROLE_FORM: {143: 44, 161: 22, 149: 16, 101: 18},
            }
        },
        "dwell": [2, 2, 1, 3],
    },
    {
        "name": "image_explorer",
        "modes": {MODE_BROWSE: 1.0},
        "roles": [(ROLE_IMG, 0.50), (ROLE_FIGURE, 0.20), (ROLE_LINK, 0.30)],
        "cmds": {
            MODE_BROWSE: {
                ROLE_IMG: {163: 62, 164: 11, 137: 11, 101: 16},
                ROLE_FIGURE: {163: 48, 164: 9, 137: 16, 101: 15, 117: 12},
                ROLE_LINK: {137: 46, 101: 20, 163: 20, 117: 14},
            }
        },
        "dwell": [0, 1, 0, 2],
    },
    {
        "name": "linear_reader",
        "modes": {MODE_FOCUS: 0.75, MODE_BROWSE: 0.25},
        "roles": [(ROLE_STATIC_TEXT, 0.50), (ROLE_PARAGRAPH, 0.30), (ROLE_GENERIC, 0.20)],
        "cmds": {
            MODE_FOCUS: {
                ROLE_STATIC_TEXT: {89: 50, 90: 12, 57: 16, 55: 6, 60: 8, 63: 8},
                ROLE_PARAGRAPH: {89: 45, 57: 20, 90: 10, 55: 8, 60: 10, 63: 7},
                ROLE_GENERIC: {89: 50, 90: 10, 57: 15, 60: 10, 63: 10, 69: 5},
            },
            MODE_BROWSE: {
                ROLE_STATIC_TEXT: {105: 55, 106: 16, 101: 13, 117: 9, 137: 7},
                ROLE_PARAGRAPH: {105: 50, 106: 16, 101: 13, 117: 12, 137: 9},
                ROLE_GENERIC: {105: 55, 106: 16, 101: 11, 117: 11, 137: 7},
            },
        },
        "dwell": [1, 2, 1, 3],
    },
]

# Candidate set by mode (reference 0.9a caller lists; both <= 16).
def candidates_for_mode(mode: int) -> list[int]:
    if mode == MODE_BROWSE:
        return list(BROWSE_HABIT_CANDIDATES_IDS)
    return list(GENERAL_CANDIDATES_IDS)


def _weighted_choice(rng: random.Random, table: dict[int, int]) -> int:
    items = sorted(table.items())
    total = sum(w for _, w in items)
    r = rng.random() * total
    acc = 0
    for k, w in items:
        acc += w
        if r < acc:
            return k
    return items[-1][0]


def _weighted_role(rng: random.Random, roles: list[tuple[int, float]]) -> int:
    total = sum(w for _, w in roles)
    r = rng.random() * total
    acc = 0.0
    for role, w in roles:
        acc += w
        if r < acc:
            return role
    return roles[-1][0]


def generate_corpus(seed: int = CORPUS_SEED) -> dict[str, Any]:
    """Generate the deterministic text-free replay corpus.

    Sessions are chronological: `train` sessions, then `guard_val` (temporal validation tail,
    ~10 %), then `test` (held-out, never trained on).  Every event uses numeric command ids and
    integer node features only; persona labels are synthetic analysis metadata.
    """
    rng = random.Random(seed)
    split_plan = [("train", 36), ("guard_val", 4), ("test", 6)]
    sessions: list[dict[str, Any]] = []
    seq_global = 1
    day = 19000
    session_id = 1
    # Assign personas in a deterministic shuffled order with a mix in every split.
    persona_order: list[int] = []
    for _split, count in split_plan:
        chunk = [i % len(PERSONAS) for i in range(count)]
        rng.shuffle(chunk)
        persona_order.extend(chunk)
    pi = 0
    for split, count in split_plan:
        for k in range(count):
            persona = PERSONAS[persona_order[pi]]
            pi += 1
            # Mode sampled from persona mode weights.
            mode_items = sorted(persona["modes"].items())
            r = rng.random() * sum(w for _, w in mode_items)
            acc = 0.0
            mode = mode_items[-1][0]
            for m, w in mode_items:
                acc += w
                if r < acc:
                    mode = m
                    break
            length = rng.randint(60, 90)
            events: list[dict[str, Any]] = []
            prev_command: int | None = None
            prev_outcome: int | None = None
            for step in range(length):
                role = _weighted_role(rng, persona["roles"])
                depth = rng.choice([8, 9, 10, 11, 12, 13, 14])
                parent_role = _ROLE_PARENT.get(role, ROLE_MAIN)
                landmark = _ROLE_LANDMARK.get(role, 3)
                channel = CHANNEL_BRAILLE_KEY if rng.random() < 0.05 else CHANNEL_KEY
                dwell = rng.choice(persona["dwell"])
                cmd_table = persona["cmds"][mode][role]
                command = _weighted_choice(rng, cmd_table)
                assert command in candidates_for_mode(mode), (persona["name"], mode, command)
                # Outcome model (post-command; used as sample weight and as next prev_outcome).
                if command == 101:  # BrowseActivate
                    outcome = OUTCOME_ACTIVATED
                elif command in (118, 146, 148, 162, 164, 90, 55, 106):
                    outcome = OUTCOME_BACK
                elif prev_command is not None and command == prev_command and rng.random() < 0.6:
                    outcome = OUTCOME_REPEATED
                else:
                    roll = rng.random()
                    if roll < 0.03:
                        outcome = OUTCOME_SKIPPED
                    elif roll < 0.05:
                        outcome = OUTCOME_STAYED
                    else:
                        outcome = OUTCOME_ADVANCED
                status = 0
                if role == ROLE_LINK and rng.random() < 0.15:
                    status |= 1 << 4  # visited flag
                node = {
                    "role": role,
                    "parent_role": parent_role,
                    "depth": depth,
                    "flags": 0,
                    "children": rng.randint(0, 5),
                    "has_text": True,
                    "view_mask": 0b00011,
                    "status": status,
                    "landmark": landmark,
                }
                event = {
                    "seq": seq_global,
                    "day": day,
                    "scope": CORPUS_SCOPE,
                    "mode": mode,
                    "channel": channel,
                    "command": command,
                    "prev_command": prev_command,
                    "node": node,
                    "outcome": outcome,
                    "dwell": dwell,
                    "chooser_rank": None,
                    "item_class": 0,
                }
                seq_global += 1
                events.append({
                    "event": event,
                    "candidates": candidates_for_mode(mode),
                    "prev_outcome": prev_outcome,
                })
                prev_command = command
                prev_outcome = outcome
            sessions.append({
                "id": session_id,
                "split": split,
                "persona": persona["name"],
                "mode": mode,
                "day": day,
                "events": events,
            })
            session_id += 1
            if session_id % 3 == 0:
                day += 1
    return {
        "version": CORPUS_VERSION,
        "seed": seed,
        "scope": CORPUS_SCOPE,
        "candidate_sets": {
            "general": GENERAL_CANDIDATES_IDS,
            "browse": BROWSE_HABIT_CANDIDATES_IDS,
        },
        "command_vocab": [
            {"slot": i, "name": CMD_VOCAB_NAMES[i], "command_id": CMD_VOCAB_IDS[i]}
            for i in range(VOCAB_SIZE)
        ],
        "sessions": sessions,
    }


def corpus_summary(corpus: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {"sessions": {}, "events": {}, "personas": {}}
    for s in corpus["sessions"]:
        split = s["split"]
        out["sessions"][split] = out["sessions"].get(split, 0) + 1
        out["events"][split] = out["events"].get(split, 0) + len(s["events"])
        out["personas"][s["persona"]] = out["personas"].get(s["persona"], 0) + 1
    out["total_events"] = sum(out["events"].values())
    out["estimated_json_bytes"] = len(json.dumps(corpus, separators=(",", ":")))
    return out


@dataclass
class Transition:
    feats: tuple[int, ...]
    target: int
    weight: np.float32
    mask: int
    segment: int
    step: int


def transition_from_record(session_id: int, step: int, rec: dict[str, Any]) -> Transition:
    event = rec["event"]
    cands = rec["candidates"]
    feats = event_feature_indices(event, rec.get("prev_outcome"))
    target = slot_of_command(event["command"])
    mask = candidate_mask(cands)
    if target == 0 or not ((mask >> target) & 1):
        raise ValueError("corpus event target is not a valid candidate")
    return Transition(
        feats=tuple(feats),
        target=target,
        weight=outcome_weight(event["outcome"]),
        mask=mask,
        segment=session_id,
        step=step,
    )


def corpus_transitions(sessions: Sequence[dict[str, Any]]) -> list[Transition]:
    out: list[Transition] = []
    for s in sessions:
        for step, rec in enumerate(s["events"]):
            out.append(transition_from_record(int(s["id"]), step, rec))
    return out


def build_train_batch(
    transitions: Sequence[Transition],
    n_records: int,
    rng_state: int,
    batch_size: int = DEFAULT_B,
    horizon: int = MAX_T,
) -> tuple[dict[str, np.ndarray], int]:
    """Deterministic uniform-start replay sampling; sequences stay within one segment."""
    feats = np.zeros((batch_size, horizon, len(FIELD_ORDER)), dtype=np.int32)
    masks = np.zeros((batch_size, horizon, VOCAB_SIZE), dtype=bool)
    targets = np.zeros((batch_size, horizon), dtype=np.int32)
    weights = np.zeros((batch_size, horizon), dtype=np.float32)
    valid = np.zeros((batch_size, horizon), dtype=bool)
    if n_records > 0:
        for b in range(batch_size):
            rng_state, r = splitmix64_next(rng_state)
            start = int(r % n_records)
            seg = transitions[start].segment
            i = start
            t = 0
            while i < n_records and t < horizon and transitions[i].segment == seg:
                tr = transitions[i]
                feats[b, t] = tr.feats
                masks[b, t] = mask_to_bool_array(tr.mask)
                targets[b, t] = tr.target
                weights[b, t] = tr.weight
                valid[b, t] = bool((tr.mask >> tr.target) & 1)
                i += 1
                t += 1
    return {
        "feats": feats, "masks": masks, "targets": targets,
        "weights": weights, "valid": valid,
    }, rng_state


def chunks_from_records(
    records: Sequence[dict[str, Any]],
    horizon: int = MAX_T,
) -> list[dict[str, np.ndarray]]:
    """Group chronological records into contiguous <=T chunks within each session (model
    validation/eval with hidden reset at chunk start)."""
    chunks: list[dict[str, np.ndarray]] = []
    cur: list[Transition] = []
    cur_seg: int | None = None
    for rec in records:
        tr = rec["transition"]
        if cur and (tr.segment != cur_seg or len(cur) == horizon):
            chunks.append(_pad_chunk(cur, horizon))
            cur = []
        cur.append(tr)
        cur_seg = tr.segment
    if cur:
        chunks.append(_pad_chunk(cur, horizon))
    return chunks


def _pad_chunk(trs: list[Transition], horizon: int) -> dict[str, np.ndarray]:
    L = len(trs)
    feats = np.zeros((horizon, len(FIELD_ORDER)), dtype=np.int32)
    masks = np.zeros((horizon, VOCAB_SIZE), dtype=bool)
    targets = np.zeros((horizon,), dtype=np.int32)
    weights = np.zeros((horizon,), dtype=np.float32)
    valid = np.zeros((horizon,), dtype=bool)
    for t, tr in enumerate(trs):
        feats[t] = tr.feats
        masks[t] = mask_to_bool_array(tr.mask)
        targets[t] = tr.target
        weights[t] = tr.weight
        valid[t] = bool((tr.mask >> tr.target) & 1)
    return {"feats": feats, "masks": masks, "targets": targets, "weights": weights, "valid": valid}


def model_ce_on_chunks(model: Model, chunks: Sequence[dict[str, np.ndarray]]) -> tuple[float, int]:
    total = F32(0.0)
    n_total = 0
    for ch in chunks:
        n = int(np.count_nonzero(ch["valid"]))
        if n == 0:
            continue
        mean_ce, _, _ = model.eval_sequence(ch["feats"], ch["masks"], ch["targets"], ch["weights"], ch["valid"])
        total = _fadd(total, _fmul(F32(mean_ce), F32(n)))
        n_total += n
    return float(_fdiv(total, F32(max(n_total, 1)))), n_total


# ---------------------------------------------------------------------------------------------
# 8. Forward details, validation guard, bootstrap CI, reference evaluation
# ---------------------------------------------------------------------------------------------

class ValidationGuard:
    """Validation guard / rollback rule (ADR-0039 §4.3).

    Checks are supplied as `(model_ce, heuristic_ce)`.  A check is good iff `model_ce <=
    heuristic_ce` (finite).  On a good check the bad counter resets and the current model
    state becomes `last_good`.  On `G` consecutive bad checks the model restores `last_good`
    and is disabled for the session; heuristics remain.  A non-finite training step is a
    separate fault: immediate restore of `last_good` and session disable.
    """

    def __init__(self, model: Model, checks: int = GUARD_CHECKS):
        self.model = model
        self.checks = int(checks)
        self.bad = 0
        self.last_good = model.snapshot()
        self.rolled_back = False
        self.disabled = not model.enabled

    def check(self, model_ce: float, heuristic_ce: float) -> dict[str, Any]:
        if not self.model.enabled:
            return {
                "good": False, "bad": self.bad, "action": "disabled",
                "enabled": False, "rolled_back": self.rolled_back,
            }
        good = (math.isfinite(model_ce) and model_ce <= heuristic_ce)
        action = "good"
        if good:
            self.bad = 0
            self.last_good = self.model.snapshot()
        else:
            self.bad += 1
            action = "bad"
            if self.bad >= self.checks:
                self.rollback()
                action = "rollback_disable"
        return {
            "good": bool(good),
            "bad": self.bad,
            "action": action,
            "enabled": bool(self.model.enabled),
            "rolled_back": bool(self.rolled_back),
        }

    def fault_non_finite(self) -> dict[str, Any]:
        self.rollback()
        return {
            "action": "fault_rollback_disable",
            "bad": self.bad,
            "enabled": bool(self.model.enabled),
            "rolled_back": bool(self.rolled_back),
        }

    def rollback(self) -> None:
        self.model.restore(self.last_good)
        self.model.enabled = False
        self.disabled = True
        self.rolled_back = True


def forward_batch_details(
    model: Model,
    feats: np.ndarray,
    masks: np.ndarray,
    targets: np.ndarray,
    weights: np.ndarray,
    valid: np.ndarray,
) -> dict[str, Any]:
    """Forward-only details for golden vectors (`h`, `scores`, `probs`, `ce`, `loss`)."""
    feats = np.asarray(feats, dtype=np.int32)
    masks = np.asarray(masks, dtype=bool)
    targets = np.asarray(targets, dtype=np.int32)
    weights = f32(weights)
    valid = np.asarray(valid, dtype=bool)
    B, T, _ = feats.shape
    x = model.embed(feats)
    h = np.zeros((B, model.hidden), dtype=np.float32)
    h_all = np.zeros((T, B, model.hidden), dtype=np.float32)
    scores_all = np.zeros((T, B, VOCAB_SIZE), dtype=np.float32)
    probs_all = np.zeros((T, B, VOCAB_SIZE), dtype=np.float32)
    ce = np.zeros((B, T), dtype=np.float32)
    for t in range(T):
        h_new, _ = model.gru_step(x[:, t, :], h)
        scores = model.head_scores(h_new)
        probs = softmax_masked_fast(scores, masks[:, t, :])
        h_all[t] = h_new
        scores_all[t] = scores
        probs_all[t] = probs
        for b in range(B):
            m = masks[b, t, :]
            if valid[b, t]:
                mx = F32(np.max(np.where(m, scores[b], F32(-np.inf))))
                ssum = F32(0.0)
                for v in range(VOCAB_SIZE):
                    if m[v]:
                        ssum = _fadd(ssum, _exp_portable_scalar(_fsub(scores[b, v], mx)))
                lnsum = _ln_portable_scalar(ssum)
                ce[b, t] = _fsub(lnsum, _fsub(F32(scores[b, int(targets[b, t])]), mx))
        h = h_new
    n_valid = int(np.count_nonzero(valid))
    wsum = F32(0.0)
    for t in range(T):
        for b in range(B):
            if valid[b, t]:
                wsum = _fadd(wsum, _fmul(weights[b, t], ce[b, t]))
    loss = _fdiv(wsum, F32(max(n_valid, 1)))
    return {
        "h": h_all, "scores": scores_all, "probs": probs_all,
        "ce": ce, "loss": loss, "n_valid": n_valid,
    }


def _splitmix_uint64_array(seed: int, count: int) -> np.ndarray:
    """Vectorised SplitMix64 stream (for deterministic bootstrap resampling)."""
    state = (int(seed) + np.arange(count, dtype=np.uint64) * np.uint64(0x9E3779B97F4A7C15)) & np.uint64(0xFFFFFFFFFFFFFFFF)
    z = state.copy()
    z = ((z ^ (z >> np.uint64(30))) * np.uint64(0xBF58476D1CE4E5B9)) & np.uint64(0xFFFFFFFFFFFFFFFF)
    z = ((z ^ (z >> np.uint64(27))) * np.uint64(0x94D049BB133111EB)) & np.uint64(0xFFFFFFFFFFFFFFFF)
    z = (z ^ (z >> np.uint64(31))) & np.uint64(0xFFFFFFFFFFFFFFFF)
    return z


def bootstrap_diff_ci(
    model_values: Sequence[float],
    base_values: Sequence[float],
    *,
    seed: int = 0x0B00757A2E,
    n_boot: int = 2000,
) -> dict[str, Any]:
    """Paired splitmix bootstrap 95 % percentile CI of mean(model - base)."""
    n = len(model_values)
    assert n == len(base_values) and n > 0
    m = np.asarray(model_values, dtype=np.float64)
    b = np.asarray(base_values, dtype=np.float64)
    diff = m - b
    point = float(diff.mean())
    rng_vals = _splitmix_uint64_array(seed, n_boot * n)
    idx = (rng_vals % np.uint64(n)).astype(np.int64).reshape(n_boot, n)
    means = diff[idx].mean(axis=1)
    means.sort()
    lo = float(means[int(0.025 * (n_boot - 1))])
    hi = float(means[int(0.975 * (n_boot - 1))])
    return {
        "delta": point,
        "ci95": [lo, hi],
        "excludes_zero": bool(lo > 0.0 or hi < 0.0),
        "improved": bool(lo > 0.0),
        "n": n,
        "n_boot": n_boot,
        "seed": seed,
    }


def rank_candidates_model(scores: np.ndarray, candidate_ids: Sequence[int]) -> list[int]:
    return sorted(candidate_ids, key=lambda cid: (-float(scores[slot_of_command(cid)]), int(cid)))


def evaluate_test_sessions(
    model: Model,
    heuristic: HeuristicStore,
    test_sessions: Sequence[dict[str, Any]],
    n_events: int,
    *,
    model_ready: bool | None = None,
    collect_per_event: bool = False,
) -> dict[str, Any]:
    """LC-G5 offline replay metrics on held-out sessions (model hidden carried per session)."""
    if model_ready is None:
        model_ready = bool(model.enabled and n_events >= MODEL_MIN_EVENTS and model.adam_step > 0)
    totals = {k: {"top1": 0.0, "top3": 0.0, "mrr": 0.0} for k in ("static", "heur", "model", "blend")}
    per_event: dict[str, list[float]] = {k: [] for k in totals} if collect_per_event else {}
    n = 0
    for s in test_sessions:
        h = np.zeros(model.hidden, dtype=np.float32)
        for rec in s["events"]:
            ev = rec["event"]
            cands = rec["candidates"]
            target = int(ev["command"])
            n += 1
            orders = {}
            orders["static"] = list(cands)
            orders["heur"] = heuristic.rank(ev, cands)
            feats = event_feature_indices(ev, rec.get("prev_outcome"))
            h, scores = model.forward_step(h, feats)
            orders["model"] = rank_candidates_model(scores, cands)
            hs = heuristic.scores_milli_aligned(ev, cands)
            blended, _, _ = model.rank_with_shrinkage(scores, cands, hs, n_events, model_ready)
            orders["blend"] = blended
            for key, order in orders.items():
                try:
                    rank = order.index(target) + 1
                except ValueError:
                    rank = len(cands) + 1
                totals[key]["top1"] += 1.0 if rank == 1 else 0.0
                totals[key]["top3"] += 1.0 if rank <= 3 else 0.0
                totals[key]["mrr"] += 1.0 / rank
                if collect_per_event:
                    per_event[key].append((1.0 if rank == 1 else 0.0, 1.0 if rank <= 3 else 0.0, 1.0 / rank))
    out: dict[str, Any] = {"n": n, "model_ready": bool(model_ready),
                           "shrink_w": float(blend_weight(n_events)) if model_ready else 0.0}
    for key in totals:
        out[key] = {metric: totals[key][metric] / max(n, 1) for metric in totals[key]}
    if collect_per_event:
        out["per_event"] = per_event
    return out


def run_reference_evaluation(verbose: bool = True) -> dict[str, Any]:
    """Full reference run: incremental training + guard + learnability + cold start + rollback."""
    corpus = generate_corpus(CORPUS_SEED)
    train_sessions = [s for s in corpus["sessions"] if s["split"] == "train"]
    guard_sessions = [s for s in corpus["sessions"] if s["split"] == "guard_val"]
    test_sessions = [s for s in corpus["sessions"] if s["split"] == "test"]

    train_stream: list[dict[str, Any]] = []
    for s in train_sessions:
        for step, rec in enumerate(s["events"]):
            tr = transition_from_record(int(s["id"]), step, rec)
            train_stream.append({
                "event": rec["event"], "candidates": rec["candidates"],
                "transition": tr, "persona": s["persona"], "prev_outcome": rec.get("prev_outcome"),
            })
    guard_records: list[dict[str, Any]] = []
    for s in guard_sessions:
        for step, rec in enumerate(s["events"]):
            tr = transition_from_record(int(s["id"]), step, rec)
            guard_records.append({
                "event": rec["event"], "candidates": rec["candidates"], "transition": tr,
            })
    guard_chunks = chunks_from_records(guard_records)

    model = Model(DEFAULT_HIDDEN)
    heuristic = HeuristicStore(scope=corpus["scope"])
    guard = ValidationGuard(model, GUARD_CHECKS)
    replay: list[Transition] = []
    sampler_state = TRAIN_SEED
    processed = 0
    total_steps = 0
    last_loss = float("nan")
    curve: list[dict[str, Any]] = []
    guard_trace: list[dict[str, Any]] = []
    # Cold start at N=0: heuristic has no data, model not ready -> baseline order.
    res0 = evaluate_test_sessions(model, heuristic, test_sessions, 0, model_ready=False)
    curve.append({"N": 0, "steps": 0, **res0})

    for item in train_stream:
        heuristic.apply_event(item["event"])
        replay.append(item["transition"])
        processed += 1
        if processed % TRAIN_TRIGGER_EVENTS == 0:
            losses = []
            for _ in range(STEPS_PER_TRIGGER):
                batch, sampler_state = build_train_batch(replay, len(replay), sampler_state)
                o = model.train_step(batch["feats"], batch["masks"], batch["targets"],
                                     batch["weights"], batch["valid"])
                total_steps += 1
                last_loss = o["loss"]
                losses.append(last_loss)
                if o["non_finite"]:
                    fault = guard.fault_non_finite()
                    guard_trace.append({"N": processed, "steps": total_steps,
                                        "event": "non_finite_step", **fault})
                    break
            model_ce, n_val = model_ce_on_chunks(model, guard_chunks)
            heur_ce, _ = heuristic_ce_for_events(heuristic, guard_records)
            chk = guard.check(model_ce, heur_ce)
            guard_trace.append({
                "N": processed, "steps": total_steps,
                "model_ce": model_ce, "heuristic_ce": heur_ce, "n_val": n_val,
                "loss_last": losses[-1] if losses else None,
                **chk,
            })
            res = evaluate_test_sessions(model, heuristic, test_sessions, processed)
            curve.append({"N": processed, "steps": total_steps,
                          "model_ce": model_ce, "heuristic_ce": heur_ce, **res})
            if verbose:
                print(f"N={processed:4d} steps={total_steps:3d} loss={last_loss:.3f} "
                      f"mce={model_ce:.3f} hce={heur_ce:.3f} bad={guard.bad} en={model.enabled} | "
                      f"heur {res['heur']['top1']:.3f}/{res['heur']['mrr']:.3f} "
                      f"model {res['model']['top1']:.3f}/{res['model']['mrr']:.3f} "
                      f"blend {res['blend']['top1']:.3f}/{res['blend']['mrr']:.3f}")

    final_n = len(train_stream)
    final_metrics = evaluate_test_sessions(
        model, heuristic, test_sessions, final_n, model_ready=model.enabled, collect_per_event=True,
    )
    pe = final_metrics.pop("per_event")
    ci = {}
    for key, base in (("model", "heur"), ("blend", "heur"), ("model", "static"), ("blend", "static")):
        ci[f"{key}_vs_{base}"] = {
            "top1": bootstrap_diff_ci([e[0] for e in pe[key]], [e[0] for e in pe[base]]),
            "top3": bootstrap_diff_ci([e[1] for e in pe[key]], [e[1] for e in pe[base]]),
            "mrr": bootstrap_diff_ci([e[2] for e in pe[key]], [e[2] for e in pe[base]]),
        }
    # Cold-start shrinkage sweep with the final model on the held-out test set.
    cold_start = []
    for n in [0, 64, 128, 256, 512, 1024, 2048, 4096, final_n]:
        r = evaluate_test_sessions(model, heuristic, test_sessions, n,
                                   model_ready=model.enabled and n >= MODEL_MIN_EVENTS)
        w = blend_weight(n)
        ready = bool(model.enabled and n >= MODEL_MIN_EVENTS)
        cold_start.append({
            "n": n, "w_bits": f32_bits(w), "w": float(w),
            "effective_w": float(w) if ready else 0.0,
            "ready": ready,
            "model": r["model"], "blend": r["blend"], "heur": r["heur"],
        })
    # Rollback / guard rule tests on a copy of the trained model.
    guard_tests = run_guard_rule_tests(model.copy(), heuristic, test_sessions)
    # Privacy/canary and determinism section.
    ck_store = HeuristicStore(scope=corpus["scope"])
    for item in train_stream[:8]:
        ck_store.apply_event(item["event"])
    ck_bytes = encode_exp_v2(model, ck_store)
    privacy = {
        "checkpoint_bytes": len(ck_bytes),
        "checkpoint_sha256": checkpoint_sha256(ck_bytes),
        "canary_hits": count_canary_hits(ck_bytes),
        "replay_persisted": False,
        "replay_record_bytes": REPLAY_RECORD_BYTES,
        "replay_capacity_records": REPLAY_CAPACITY,
        "replay_max_bytes": MAX_REPLAY_BYTES,
        "file_mode_expected": "0600 (dir 0700)",
        "scope": "u64 HMAC tag only; no raw scope string",
    }
    budgets = {
        "hidden32_params": param_count(32),
        "hidden32_weight_bytes": param_count(32) * 4,
        "hidden32_moments_bytes": 2 * param_count(32) * 4,
        "hidden64_params": param_count(64),
        "hidden64_weight_bytes": param_count(64) * 4,
        "hidden64_moments_bytes": 2 * param_count(64) * 4,
        "typical_checkpoint_bytes_h32": len(ck_bytes),
        "checkpoint_cap_bytes": MAX_CHECKPOINT_BYTES,
        "predict_macs_h32": 3 * 32 * 48 + 3 * 32 * 32 + VOCAB_SIZE * 32,
        "predict_macs_h64": 3 * 64 * 48 + 3 * 64 * 64 + VOCAB_SIZE * 64,
        "predict_target_p99_us": 100,
        "replay_cap_bytes": MAX_REPLAY_BYTES,
    }
    # Learnability summary: first N (after the first training trigger) where model/blend beats
    # the heuristic on held-out sessions.  N=0 is excluded because the untrained network's
    # random output is not a usable predictor.
    def _first_beat(key: str, metric: str) -> int | None:
        for c in curve:
            if c.get("steps", 0) > 0 and c["N"] >= MODEL_MIN_EVENTS and "heur" in c and c[key][metric] > c["heur"][metric]:
                return c["N"]
        return None
    learnability_summary = {
        "first_N_model_top1_beats_heur": _first_beat("model", "top1"),
        "first_N_model_mrr_beats_heur": _first_beat("model", "mrr"),
        "first_N_blend_top1_beats_heur": _first_beat("blend", "top1"),
        "first_N_blend_mrr_beats_heur": _first_beat("blend", "mrr"),
        "final_N": final_n,
    }
    guard_counts = {
        "total_checks": len(guard_trace),
        "good_checks": sum(1 for g in guard_trace if g.get("good")),
        "bad_checks": sum(1 for g in guard_trace if g.get("good") is False),
        "rollbacks": sum(1 for g in guard_trace if g.get("action") == "rollback_disable"),
    }
    out = {
        "version": 1,
        "corpus": {"summary": corpus_summary(corpus), "seed": CORPUS_SEED,
                   "sha256": None},
        "config": {
            "hidden": DEFAULT_HIDDEN, "input_dim": INPUT_DIM, "vocab_size": VOCAB_SIZE,
            "init_seed": INIT_SEED, "train_seed": TRAIN_SEED, "learning_rate": float(LEARNING_RATE),
            "steps_per_trigger": STEPS_PER_TRIGGER, "trigger_events": TRAIN_TRIGGER_EVENTS,
            "batch": DEFAULT_B, "horizon": MAX_T, "guard_checks": GUARD_CHECKS,
            "shrink_k": SHRINK_K, "model_min_events": MODEL_MIN_EVENTS,
        },
        "learnability_curve": curve,
        "learnability_summary": learnability_summary,
        "final_metrics": final_metrics,
        "bootstrap_ci": ci,
        "cold_start": cold_start,
        "guard_trace": guard_trace,
        "guard_counts": guard_counts,
        "guard_rule_tests": guard_tests,
        "privacy": privacy,
        "budgets": budgets,
        "final_checkpoint": {
            "bytes": len(ck_bytes), "sha256": checkpoint_sha256(ck_bytes),
            "hidden": model.hidden, "adam_step": model.adam_step,
        },
    }
    return out


def count_canary_hits(data: bytes, markers: Sequence[bytes] = (b"CANARY", b"canary", b"http://", b"https://")) -> int:
    return sum(data.count(m) for m in markers)


def run_guard_rule_tests(model: Model, heuristic: HeuristicStore, test_sessions: Sequence[dict[str, Any]]) -> dict[str, Any]:
    """Deterministic checks of the guard/rollback rule and non-finite fault path."""
    results: dict[str, Any] = {}
    # 1. Three consecutive bad checks roll back to last good and disable.
    m1 = model.copy()
    h0 = m1.theta.copy()
    g = ValidationGuard(m1, GUARD_CHECKS)
    seq = []
    for mce, hce in [(1.0, 2.0), (3.0, 2.0), (2.5, 2.0), (2.1, 2.0), (2.2, 2.0)]:
        # Corrupt parameters so rollback is observable against last_good after good checks.
        if mce > hce:
            m1.theta = (m1.theta + F32(0.5)).astype(np.float32)
            m1._bind_views()
        seq.append({"model_ce": mce, "heur_ce": hce, **g.check(mce, hce)})
    results["consecutive_bad"] = {
        "trace": seq,
        "bad_count": g.bad,
        "rolled_back": g.rolled_back,
        "enabled": m1.enabled,
    }
    # 2. Good check resets the bad counter and updates last_good.
    m2 = model.copy(); g2 = ValidationGuard(m2, GUARD_CHECKS); trace2 = []
    for mce, hce in [(1.0, 2.0), (3.0, 2.0), (3.0, 2.0), (1.0, 2.0), (3.0, 2.0), (3.0, 2.0)]:
        trace2.append(g2.check(mce, hce))
    results["reset_on_good"] = {"trace": trace2, "bad_count": g2.bad,
                                "rolled_back": g2.rolled_back, "enabled": m2.enabled}
    # 3. Rollback restores exact parameter bits and disables model; blended prediction = heuristic.
    m3 = model.copy(); g3 = ValidationGuard(m3, GUARD_CHECKS)
    g3.check(1.0, 2.0)
    good_bytes = m3.theta.copy()
    m3.theta = np.zeros_like(m3.theta); m3._bind_views()
    for _ in range(GUARD_CHECKS):
        g3.check(9.0, 2.0)
    results["rollback_exact"] = {
        "theta_bits_equal": bool(np.array_equal(m3.theta.view(np.uint32), good_bytes.view(np.uint32))),
        "enabled": m3.enabled,
        "rolled_back": g3.rolled_back,
    }
    # 4. Non-finite gradient step does not commit and faults to rollback/disable.
    m4 = model.copy(); before = m4.theta.copy(); g4 = ValidationGuard(m4, GUARD_CHECKS)
    g4.check(1.0, 2.0)
    snap_before = m4.snapshot()
    # Corrupt one parameter first so rollback is observable; then force a non-finite step.
    m4.theta = (m4.theta + F32(0.25)).astype(np.float32); m4._bind_views()
    rec = test_sessions[0]["events"][0]
    tr = transition_from_record(int(test_sessions[0]["id"]), 0, rec)
    feats = np.array(tr.feats, dtype=np.int32).reshape(1, 1, -1)
    masks = np.array(tr.mask)
    masks_b = np.zeros((1, 1, VOCAB_SIZE), dtype=bool)
    for v in mask_slots(tr.mask):
        masks_b[0, 0, v] = True
    targets = np.array([[tr.target]], dtype=np.int32)
    weights = np.array([[np.float32(np.inf)]], dtype=np.float32)
    valid = np.array([[True]], dtype=bool)
    corrupted = m4.theta.copy()
    o = m4.train_step(feats, masks_b, targets, weights, valid)
    unchanged_on_nonfinite = bool(np.array_equal(m4.theta.view(np.uint32), corrupted.view(np.uint32)))
    fault = g4.fault_non_finite()
    results["non_finite_fault"] = {
        "non_finite": bool(o["non_finite"]),
        "updated": bool(o["updated"]),
        "theta_unchanged_by_failed_step": unchanged_on_nonfinite,
        "theta_restored_to_snapshot": bool(np.array_equal(m4.theta.view(np.uint32), snap_before[0].view(np.uint32))),
        **fault,
    }
    # 5. Cold start: with w=0 the blended order equals heuristic order (exact).
    ev = test_sessions[0]["events"][0]["event"]
    cands = test_sessions[0]["events"][0]["candidates"]
    hs = heuristic.scores_milli_aligned(ev, cands)
    dummy_scores = np.zeros(VOCAB_SIZE, dtype=np.float32)
    order0, comb0, w0 = m3.rank_with_shrinkage(dummy_scores, cands, hs, 0, model_ready=False)
    results["cold_start_order_equals_heuristic"] = {
        "equal": bool(order0 == heuristic.rank(ev, cands)),
        "w_bits": f32_bits(w0),
        "w": float(w0),
    }
    return results


# ---------------------------------------------------------------------------------------------
# 9. Golden vector generation for Rust tests (test_vectors.json)
# ---------------------------------------------------------------------------------------------

def _scalar_bits(x: Any) -> int:
    return f32_bits(F32(x))


def _bits_nested(arr: np.ndarray) -> Any:
    a = np.asarray(arr, dtype=np.float32)
    if a.ndim == 0:
        return f32_bits(a)
    return [_bits_nested(x) for x in a]


def _raw_f32_bytes(arr: np.ndarray) -> bytes:
    return np.asarray(arr, dtype="<f4").tobytes(order="C")


def hash_f32(arr: np.ndarray) -> str:
    return hashlib.sha256(_raw_f32_bytes(arr)).hexdigest()


def selected_bits(arr: np.ndarray, indices: Sequence[int]) -> list[int]:
    flat = np.asarray(arr, dtype=np.float32).reshape(-1)
    return [f32_bits(flat[i]) for i in indices]


def make_checkpoint_fixture_store(scope: int = 0x1122334455667788) -> HeuristicStore:
    store = HeuristicStore(scope=scope)
    events = [
        _fixture_event(1, 19000, MODE_BROWSE, ROLE_HEADING, 28, 117, None, OUTCOME_ADVANCED, 1),
        _fixture_event(2, 19000, MODE_BROWSE, ROLE_IMG, 29, 163, 117, OUTCOME_ADVANCED, 0),
        _fixture_event(3, 19001, MODE_FOCUS, ROLE_STATIC_TEXT, 81, 89, None, OUTCOME_ADVANCED, 1),
    ]
    for ev in events:
        store.apply_event(ev)
    return store


def _fixture_event(seq: int, day: int, mode: int, role: int, depth: int, command: int,
                   prev: int | None, outcome: int, dwell: int) -> dict[str, Any]:
    return {
        "seq": seq, "day": day, "scope": 0x1122334455667788, "mode": mode, "channel": 0,
        "command": command, "prev_command": prev,
        "node": {
            "role": role, "parent_role": ROLE_MAIN, "depth": depth, "flags": 0,
            "children": 2, "has_text": True, "view_mask": 3, "status": 0, "landmark": 3,
        },
        "outcome": outcome, "dwell": dwell, "chooser_rank": None, "item_class": 0,
    }


def _fixture_batches() -> tuple[dict[str, Any], dict[str, Any]]:
    s117 = slot_of_command(117)
    s163 = slot_of_command(163)
    s147 = slot_of_command(147)
    s89 = slot_of_command(89)
    s57 = slot_of_command(57)
    s90 = slot_of_command(90)
    # forward fixture B=1,T=3
    f_feats = np.array([[
        [MODE_BROWSE, ROLE_HEADING, 2, 0, 7, 0, 3, 0, 1, 0],
        [MODE_BROWSE, ROLE_IMG, 2, s117, OUTCOME_ADVANCED, 0, 3, 0, 0, 0],
        [MODE_BROWSE, ROLE_LISTITEM, 2, s163, OUTCOME_ACTIVATED, 16, 3, 1, 2, 0],
    ]], dtype=np.int32)
    browse_mask_bits = candidate_mask(BROWSE_HABIT_CANDIDATES_IDS)
    general_mask_bits = candidate_mask(GENERAL_CANDIDATES_IDS)
    f_masks = np.broadcast_to(mask_to_bool_array(browse_mask_bits), (1, 3, VOCAB_SIZE)).copy()
    f_targets = np.array([[s117, s163, s147]], dtype=np.int32)
    f_weights = np.array([[1.0, 0.5, 1.0]], dtype=np.float32)
    f_valid = np.ones((1, 3), dtype=bool)
    forward = {
        "features": f_feats.tolist(), "mask_bits": browse_mask_bits,
        "masks": f_masks.astype(int).tolist(), "targets": f_targets.tolist(),
        "weights": _bits_nested(f_weights), "valid": f_valid.astype(int).tolist(),
    }
    # backward/adam fixture B=2,T=3
    b_feats = np.array([
        [
            [MODE_BROWSE, ROLE_HEADING, 2, 0, 7, 0, 3, 0, 1, 0],
            [MODE_BROWSE, ROLE_IMG, 2, s117, OUTCOME_ADVANCED, 0, 3, 0, 0, 0],
            [MODE_BROWSE, ROLE_LISTITEM, 2, s163, OUTCOME_ACTIVATED, 16, 3, 1, 2, 0],
        ],
        [
            [MODE_FOCUS, ROLE_STATIC_TEXT, 2, 0, 7, 0, 3, 0, 1, 0],
            [MODE_FOCUS, ROLE_PARAGRAPH, 2, s89, OUTCOME_ADVANCED, 0, 3, 0, 2, 0],
            [MODE_FOCUS, ROLE_GENERIC, 2, s57, OUTCOME_ADVANCED, 0, 3, 0, 1, 0],
        ],
    ], dtype=np.int32)
    b_masks = np.zeros((2, 3, VOCAB_SIZE), dtype=bool)
    b_masks[0, :, :] = mask_to_bool_array(browse_mask_bits)
    b_masks[1, :, :] = mask_to_bool_array(general_mask_bits)
    b_targets = np.array([[s117, s163, s147], [s89, s57, s90]], dtype=np.int32)
    # Fixture weights are chosen to exercise global gradient clipping (> 1.0 norm).
    b_weights = np.array([[8.0, 4.0, 2.0], [4.0, 2.0, 1.0]], dtype=np.float32)
    b_valid = np.ones((2, 3), dtype=bool)
    backward = {
        "features": b_feats.tolist(),
        "mask_bits": [browse_mask_bits, general_mask_bits],
        "masks": b_masks.astype(int).tolist(),
        "targets": b_targets.tolist(),
        "weights": _bits_nested(b_weights),
        "valid": b_valid.astype(int).tolist(),
    }
    return forward, backward


def generate_test_vectors() -> dict[str, Any]:
    """Build the golden vectors consumed by Rust tests."""
    forward_in, backward_in = _fixture_batches()
    # --- primitives ---
    elem_inputs = [0.0, 1.0, -1.0, 0.5, -0.5, 0.1, -0.1, 5.0, -5.0, 12.34, -7.5, 87.5, -88.5, 1.0/3.0, 9.0, -9.0]
    exp_bits = [_scalar_bits(exp_portable(F32(x))) for x in elem_inputs]
    tanh_bits = [_scalar_bits(tanh_portable(F32(x))) for x in elem_inputs]
    sig_bits = [_scalar_bits(sigmoid_portable(F32(x))) for x in elem_inputs]
    ln_inputs = [1.0, 2.0, 3.0, 10.0, 15.999, 16.0, 0.5, 0.25, 1e-6, 1000.0]
    ln_bits = [_scalar_bits(ln_portable(F32(x))) for x in ln_inputs]
    sqrt_inputs = [0.0, 0.25, 1.0, 2.0, 3.14159, 1e-8, 1e8, 12345.678, 1e-20, 1e20]
    sqrt_bits = [_scalar_bits(_sqrt(F32(x))) for x in sqrt_inputs]
    rng = np.random.default_rng(0xC0FFEE)
    W = rng.uniform(-1.0, 1.0, (3, 4)).astype(np.float32)
    X = rng.uniform(-1.0, 1.0, (2, 4)).astype(np.float32)
    Y = rng.uniform(-1.0, 1.0, (2, 3)).astype(np.float32)
    mv = matvec_fixed(W, X)
    mvt = matvec_t_fixed(W, Y)
    a_dot = rng.uniform(-1.0, 1.0, 7).astype(np.float32)
    b_dot = rng.uniform(-1.0, 1.0, 7).astype(np.float32)
    dot_out = dot_fixed(a_dot, b_dot)
    sm_scores = np.array([1.0, 2.0, 2.0, -1.0, 0.5, -3.0, 0.25, 4.0], dtype=np.float32)
    sm_mask = [True, False, True, True, False, True, True, False]
    sm_out = softmax_masked_portable(sm_scores, np.array(sm_mask))
    primitives = {
        "elementary": {
            "inputs": _bits_nested(np.array(elem_inputs, dtype=np.float32)),
            "exp": exp_bits, "tanh": tanh_bits, "sigmoid": sig_bits,
            "ln_inputs": _bits_nested(np.array(ln_inputs, dtype=np.float32)),
            "ln": ln_bits,
            "sqrt_inputs": _bits_nested(np.array(sqrt_inputs, dtype=np.float32)),
            "sqrt": sqrt_bits,
        },
        "dot": {
            "a": _bits_nested(a_dot), "b": _bits_nested(b_dot),
            "out": _scalar_bits(dot_out),
        },
        "matvec": {
            "W": _bits_nested(W), "X": _bits_nested(X), "out": _bits_nested(mv),
        },
        "matvec_t": {
            "W": _bits_nested(W), "Y": _bits_nested(Y), "out": _bits_nested(mvt),
        },
        "softmax_masked": {
            "scores": _bits_nested(sm_scores), "mask": sm_mask,
            "out": _bits_nested(sm_out),
        },
    }
    # --- feature extraction vectors ---
    f_events = [
        {"event": _fixture_event(1, 19000, MODE_BROWSE, ROLE_HEADING, 9, 117, None, OUTCOME_ADVANCED, 1),
         "prev_outcome": None},
        {"event": _fixture_event(2, 19001, MODE_FOCUS, ROLE_PARAGRAPH, 13, 89, 117, OUTCOME_BACK, 2),
         "prev_outcome": OUTCOME_ACTIVATED},
        {"event": _fixture_event(3, 19001, MODE_CHOOSER, ROLE_CHECKBOX, 31, 161, 163, OUTCOME_REPEATED, 0),
         "prev_outcome": OUTCOME_SKIPPED},
    ]
    feature_extraction = []
    for item in f_events:
        ev = item["event"]
        feature_extraction.append({
            "event": ev,
            "prev_outcome": item["prev_outcome"],
            "feature_indices": list(event_feature_indices(ev, item["prev_outcome"])),
        })
    # --- forward vector ---
    model_init = Model(DEFAULT_HIDDEN)
    f_feats = np.array(forward_in["features"], dtype=np.int64)
    f_feats_bits = forward_in["features"]
    # reconstruct arrays from canonical fixture values
    f_masks = np.array(forward_in["masks"], dtype=bool)
    f_targets = np.array(forward_in["targets"], dtype=np.int32)
    f_weights = np.array([[1.0, 0.5, 1.0]], dtype=np.float32)
    f_valid = np.array(forward_in["valid"], dtype=bool)
    fwd = forward_batch_details(model_init, f_feats, f_masks, f_targets, f_weights, f_valid)
    forward_out = {
        "model_state": "initial_h32",
        "h": _bits_nested(fwd["h"]),
        "scores": _bits_nested(fwd["scores"]),
        "probs": _bits_nested(fwd["probs"]),
        "ce": _bits_nested(fwd["ce"]),
        "loss": _scalar_bits(fwd["loss"]),
        "n_valid": int(fwd["n_valid"]),
    }
    # --- backward + Adam vector ---
    b_feats = np.array(backward_in["features"], dtype=np.int64)
    b_masks = np.array(backward_in["masks"], dtype=bool)
    b_targets = np.array(backward_in["targets"], dtype=np.int32)
    b_weights = np.array([[8.0, 4.0, 2.0], [4.0, 2.0, 1.0]], dtype=np.float32)
    b_valid = np.array(backward_in["valid"], dtype=bool)
    # raw averaged gradient (no clip, no update)
    grad_raw_out = model_init.train_step(b_feats, b_masks, b_targets, b_weights, b_valid,
                                         do_update=False, clip=False)
    grad_raw = grad_raw_out["grad"]
    norm_sq_raw = F32(dot_fixed(grad_raw, grad_raw))
    # clipped + Adam step on a fresh copy
    m_step = Model(DEFAULT_HIDDEN)
    step_out = m_step.train_step(b_feats, b_masks, b_targets, b_weights, b_valid,
                                 alpha=LEARNING_RATE, do_update=True, clip=True)
    clip_triggered = float(norm_sq_raw) > 1.0
    grad_clipped = step_out["grad"]
    sel = [0, 27, 28, 795, 796, 1675, 1676, 3211, 6283, 6284, 7307, 7819, 7820, 8331, 8843, 8844, 8955, 9355, 9451, 9452, 10219, 10987, 10988, 11012, 11035]
    backward_out = {
        "model_state": "initial_h32",
        "loss": _scalar_bits(step_out["loss"]),
        "ce": _bits_nested(step_out["ce"]),
        "n_valid": int(step_out["n_valid"]),
        "grad_raw_sha256": hash_f32(grad_raw),
        "grad_raw_norm_sq_bits": _scalar_bits(norm_sq_raw),
        "clip_triggered": bool(clip_triggered),
        "grad_clipped_sha256": hash_f32(grad_clipped),
        "grad_norm_bits": _scalar_bits(F32(step_out["grad_norm"])),
        "grad_selected_indices": sel,
        "grad_clipped_selected": selected_bits(grad_clipped, sel),
        "adam_step": int(m_step.adam_step),
        "b1_pow_bits": _scalar_bits(m_step.b1_pow),
        "b2_pow_bits": _scalar_bits(m_step.b2_pow),
        "theta_sha256": hash_f32(m_step.theta),
        "m_sha256": hash_f32(m_step.m),
        "v_sha256": hash_f32(m_step.v),
        "theta_selected": selected_bits(m_step.theta, sel),
        "m_selected": selected_bits(m_step.m, sel),
        "v_selected": selected_bits(m_step.v, sel),
    }
    # --- explain vector ---
    h_prev_zero = np.zeros(32, dtype=np.float32)
    a = Model(DEFAULT_HIDDEN)
    explain_feats = tuple(f_feats[0, 0].tolist())
    chosen_slot = int(f_targets[0, 0])
    explain = a.explain_chosen(h_prev_zero, explain_feats, chosen_slot)
    explain_out = {
        "h_prev": _bits_nested(h_prev_zero),
        "features": list(explain_feats),
        "chosen_slot": chosen_slot,
        "chosen_command": explain["chosen_command"],
        "score_bits": _scalar_bits(F32(explain["score"])),
        "bias_bits": _scalar_bits(F32(explain["bias"])),
        "top_fields": [
            {"field_id": f["field_id"], "field": f["field"], "feature_code": f["feature_code"],
             "score_delta_bits": _scalar_bits(F32(f["score_delta"]))}
            for f in explain["top_fields"]
        ],
        "top_hidden": [
            {"dim": h["dim"], "h_bits": _scalar_bits(F32(h["h"])),
             "head_weight_bits": _scalar_bits(F32(h["head_weight"])),
             "contribution_bits": _scalar_bits(F32(h["contribution"]))}
            for h in explain["top_hidden"]
        ],
    }
    # --- shrinkage vector ---
    shrink_ns = [0, 1, 64, 128, 256, 512, 1024, 2048, 4096, 2687]
    shrink_w = [{"n": n, "w_bits": _scalar_bits(blend_weight(n))} for n in shrink_ns]
    cands = list(BROWSE_HABIT_CANDIDATES_IDS)
    model_scores = np.zeros(VOCAB_SIZE, dtype=np.float32)
    for v in range(VOCAB_SIZE):
        model_scores[v] = F32(((v * 7) % 11) * 0.25 - 1.0)
    heur_milli = [10000 - 500 * i for i in range(len(cands))]
    shrink_examples = []
    for n, ready in [(0, True), (0, False), (256, True), (1024, True)]:
        order, combined, w = a.rank_with_shrinkage(model_scores, cands, heur_milli, n, ready)
        shrink_examples.append({
            "n": n, "model_ready": ready, "w_bits": _scalar_bits(w),
            "order": order, "combined_bits": [_scalar_bits(F32(x)) for x in combined],
        })
    # heuristic order for the same candidate list with an empty store (all prior).
    heur_empty = HeuristicStore(scope=CORPUS_SCOPE)
    ev_for_shrink = _fixture_event(1, 19000, MODE_BROWSE, ROLE_HEADING, 9, 117, None,
                                   OUTCOME_ADVANCED, 1)
    heur_order = heur_empty.rank(ev_for_shrink, cands)
    shrinkage = {
        "weights": shrink_w,
        "candidate_ids": cands,
        "model_scores": _bits_nested(model_scores),
        "heuristic_milli": heur_milli,
        "examples": shrink_examples,
        "cold_start_equals_heuristic": bool(shrink_examples[0]["order"] == heur_order),
        "heuristic_order": heur_order,
    }
    # --- guard rule vector ---
    gm = Model(DEFAULT_HIDDEN)
    g = ValidationGuard(gm, GUARD_CHECKS)
    guard_seq = []
    for mce, hce in [(1.0, 2.0), (3.0, 2.0), (2.5, 2.0), (2.1, 2.0), (2.2, 2.0)]:
        if mce > hce:
            gm.theta = (gm.theta + F32(0.5)).astype(np.float32)
            gm._bind_views()
        guard_seq.append({"model_ce": mce, "heur_ce": hce, **g.check(mce, hce)})
    gm2 = Model(DEFAULT_HIDDEN)
    g2 = ValidationGuard(gm2, GUARD_CHECKS)
    guard_reset = [g2.check(mce, hce) for mce, hce in
                   [(1.0, 2.0), (3.0, 2.0), (3.0, 2.0), (1.0, 2.0), (3.0, 2.0), (3.0, 2.0)]]
    guard = {"checks": GUARD_CHECKS, "rollback_sequence": guard_seq, "reset_sequence": guard_reset}
    # --- checkpoint vectors ---
    ck_store = make_checkpoint_fixture_store()
    ck_bytes = encode_exp_v2(m_step, ck_store)
    ck_dec = decode_exp_v2(ck_bytes)
    ck_h64_model = Model(64)
    ck_h64_store = HeuristicStore(scope=0x0102030405060708)
    ck_h64_bytes = encode_exp_v2(ck_h64_model, ck_h64_store, created_day=0, updated_day=0)
    store_fixture = {
        "scope": ck_store.scope,
        "created_day": ck_store.created_day,
        "updated_day": ck_store.updated_day,
        "total_events": ck_store.total_events,
        "dropped_events": ck_store.dropped_events,
        "contexts": [
            {
                "key": key,
                "total": ck_store.contexts[key]["total"],
                "last_day": ck_store.contexts[key]["last_day"],
                "commands": [
                    {
                        "cmd": cmd,
                        "count": st["count"],
                        "last_day": st["last_day"],
                        "positive": st["positive"],
                        "negative": st["negative"],
                    }
                    for cmd, st in sorted(ck_store.contexts[key]["commands"].items())
                ],
            }
            for key in sorted(ck_store.contexts.keys())
        ],
        "transitions": [
            {"prev": p_, "cmd": c_, "count": ck_store.transitions[(p_, c_)]}
            for (p_, c_) in sorted(ck_store.transitions.keys())
        ],
    }
    checkpoint = {
        "model_source": "initial_h32 after backward_adam (one Adam step, clipped)",
        "h32_after_adam": {
            "scope": ck_store.scope,
            "created_day": ck_store.created_day,
            "updated_day": ck_store.updated_day,
            "validation_guard_checks": GUARD_CHECKS,
            "replay_bytes": MAX_REPLAY_BYTES,
            "format": EXP_FORMAT_V2,
            "flags": EXP_FLAGS_V2,
            "trainer": TRAINER_GRU_V1,
            "adam_step": 1,
            "total_bytes": len(ck_bytes),
            "sha256": checkpoint_sha256(ck_bytes),
            "header_bytes_hex": ck_bytes[:CHECKPOINT_V2_HEADER_BYTES].hex(),
            "weights_sha256": ck_dec["weights_sha256"],
            "moments_sha256": ck_dec["moments_sha256"],
            "contexts": ck_dec["contexts"],
            "transitions": ck_dec["transitions"],
            "store_fixture": store_fixture,
        },
        "h64_init_empty": {
            "scope": 0x0102030405060708,
            "created_day": 0,
            "updated_day": 0,
            "total_events": 0,
            "dropped_events": 0,
            "hidden": 64,
            "param_count": param_count(64),
            "total_bytes": len(ck_h64_bytes),
            "sha256": checkpoint_sha256(ck_h64_bytes),
            "header_bytes_hex": ck_h64_bytes[:CHECKPOINT_V2_HEADER_BYTES].hex(),
            "weights_sha256": hashlib.sha256(_raw_f32_bytes(ck_h64_model.theta)).hexdigest(),
        },
    }
    # --- init / layout metadata ---
    secs32, offs32 = param_layout(32)
    _, offs64 = param_layout(64)
    init32 = Model(32).theta
    init64 = Model(64).theta
    meta = {
        "feature_schema": FEATURE_SCHEMA,
        "model_table_version": MODEL_TABLE_VERSION,
        "policy_id": MODEL_POLICY_ID,
        "model_schema": MODEL_SCHEMA,
        "input_dim": INPUT_DIM,
        "vocab_size": VOCAB_SIZE,
        "default_hidden": DEFAULT_HIDDEN,
        "allowed_hidden": list(ALLOWED_HIDDEN),
        "max_candidates": MAX_CANDIDATES,
        "horizon_T": MAX_T,
        "batch_B": DEFAULT_B,
        "init_seed": INIT_SEED,
        "init_bound_bits": _scalar_bits(INIT_BOUND),
        "train_seed": TRAIN_SEED,
        "learning_rate_bits": _scalar_bits(LEARNING_RATE),
        "beta1_bits": _scalar_bits(BETA1),
        "beta2_bits": _scalar_bits(BETA2),
        "one_minus_beta1_bits": _scalar_bits(ONE_MINUS_BETA1),
        "one_minus_beta2_bits": _scalar_bits(ONE_MINUS_BETA2),
        "eps_bits": _scalar_bits(EPS),
        "clip_norm_bits": _scalar_bits(CLIP_NORM),
        "guard_checks": GUARD_CHECKS,
        "shrink_k": SHRINK_K,
        "model_min_events": MODEL_MIN_EVENTS,
        "field_order": list(FIELD_ORDER),
        "field_rows": FIELD_ROWS,
        "field_dims": FIELD_DIMS,
        "field_offsets": FIELD_OFFSETS,
        "sections_h32": [{"name": s.name, "rows": s.rows, "cols": s.cols,
                          "size": s.size, "offset": offs32[s.name]} for s in secs32],
        "sections_h64": [{"name": s.name, "rows": s.rows, "cols": s.cols,
                          "size": s.size, "offset": offs64[s.name]}
                         for s in param_sections(64)],
        "param_count_h32": param_count(32),
        "param_count_h64": param_count(64),
        "init_h32_sha256": hash_f32(init32),
        "init_h64_sha256": hash_f32(init64),
        "init_h32_first8_bits": selected_bits(init32, list(range(8))),
        "init_h32_sample_indices": [0, 27, 28, 795, 796, 1675, 1676, 6283, 6284, 7307, 7819,
                                    7820, 8331, 8843, 8844, 8955, 9355, 9451, 9452, 10219,
                                    10987, 10988, 11035],
        "init_h32_sample_bits": selected_bits(init32, [0, 27, 28, 795, 796, 1675, 1676, 6283,
                                                      6284, 7307, 7819, 7820, 8331, 8843, 8844,
                                                      8955, 9355, 9451, 9452, 10219, 10987, 10988,
                                                      11035]),
        "vocab": [
            {"slot": i, "name": CMD_VOCAB_NAMES[i], "command_id": CMD_VOCAB_IDS[i]}
            for i in range(VOCAB_SIZE)
        ],
        "general_candidates": GENERAL_CANDIDATES_IDS,
        "browse_candidates": BROWSE_CANDIDATES_IDS,
        "browse_habit_candidates": BROWSE_HABIT_CANDIDATES_IDS,
        "general_mask_bits": candidate_mask(GENERAL_CANDIDATES_IDS),
        "browse_habit_mask_bits": candidate_mask(BROWSE_HABIT_CANDIDATES_IDS),
        "outcome_weights_bits": {str(k): _scalar_bits(v) for k, v in sorted(OUTCOME_WEIGHTS.items())},
        "replay_record_bytes": REPLAY_RECORD_BYTES,
        "replay_capacity_records": REPLAY_CAPACITY,
        "max_replay_bytes": MAX_REPLAY_BYTES,
    }
    return {
        "vector_version": 1,
        "description": "gorca 0.9a exp.gru.v1 golden vectors (ADR-0039 4.3/4.4); see SPEC.md",
        "float_encoding": "uint32 IEEE-754 binary32 bit patterns (bits/*_bits); ints plain",
        "meta": meta,
        "primitives": primitives,
        "feature_extraction": feature_extraction,
        "forward": {"input": forward_in, "expected": forward_out},
        "backward_adam": {"input": backward_in, "expected": backward_out},
        "explain": explain_out,
        "shrinkage": shrinkage,
        "guard": guard,
        "checkpoint": checkpoint,
    }


# ---------------------------------------------------------------------------------------------
# 10. CLI and self-tests
# ---------------------------------------------------------------------------------------------

def selftest() -> None:
    # 1. Canonical elementary golden bits (from crates/gorca-cpu/src/defs/f32_elem.rs tests).
    assert f32_bits(exp_portable(F32(0.0))) == 0x3F800000
    assert f32_bits(exp_portable(F32(1.0))) == 0x402DF854
    assert f32_bits(exp_portable(F32(-1.0))) == 0x3EBC5AB2
    assert f32_bits(tanh_portable(F32(1.0))) == 0x3F42F7D6
    assert f32_bits(sigmoid_portable(F32(0.0))) == 0x3F000000
    assert f32_bits(sigmoid_portable(F32(1.0))) == 0x3F3B26A8
    assert f32_bits(sigmoid_portable(F32(-1.0))) == 0x3E89B2B1
    # 2. Vectorised elementary equals scalar.
    rng = np.random.default_rng(42)
    xs = rng.uniform(-20.0, 20.0, 500).astype(np.float32)
    for fn_vec, fn_scalar in ((exp_portable, _exp_portable_scalar),
                              (tanh_portable, _tanh_portable_scalar),
                              (sigmoid_portable, _sigmoid_portable_scalar)):
        vec = fn_vec(xs).view(np.uint32)
        sca = np.array([f32_bits(fn_scalar(x)) for x in xs], dtype=np.uint32)
        assert np.array_equal(vec, sca)
    # 3. Softmax vectorised equals portable.
    for _ in range(100):
        s = rng.uniform(-6.0, 6.0, VOCAB_SIZE).astype(np.float32)
        m = rng.random(VOCAB_SIZE) < 0.25
        if not m.any():
            m[0] = True
        a = softmax_masked_fast(s, m).view(np.uint32)
        b = softmax_masked_portable(s, m).view(np.uint32)
        assert np.array_equal(a, b)
    # 4. Fixed-order matvec equals explicit scalar loops.
    W = rng.uniform(-1.0, 1.0, (4, 5)).astype(np.float32)
    X = rng.uniform(-1.0, 1.0, (3, 5)).astype(np.float32)
    mv = matvec_fixed(W, X)
    for b in range(3):
        for i in range(4):
            acc = F32(0.0)
            for j in range(5):
                acc = _fadd(acc, _fmul(W[i, j], X[b, j]))
            assert f32_bits(acc) == f32_bits(mv[b, i])
    Y = rng.uniform(-1.0, 1.0, (3, 4)).astype(np.float32)
    mvt = matvec_t_fixed(W, Y)
    for b in range(3):
        for j in range(5):
            acc = F32(0.0)
            for i in range(4):
                acc = _fadd(acc, _fmul(W[i, j], Y[b, i]))
            assert f32_bits(acc) == f32_bits(mvt[b, j])
    # 5. Parameter counts and deterministic initialisation.
    assert param_count(32) == 11036
    assert param_count(64) == 26492
    assert np.array_equal(init_params(32).view(np.uint32), init_params(32).view(np.uint32))
    assert f32_bits(ln_portable(F32(1.0))) == 0
    # 6. Feature extraction + replay record bounds.
    ev = _fixture_event(1, 19000, MODE_FOCUS, ROLE_PARAGRAPH, 9, 89, 117, OUTCOME_ADVANCED, 2)
    idx = event_feature_indices(ev, OUTCOME_ACTIVATED)
    assert idx == (MODE_FOCUS, ROLE_PARAGRAPH, 2, slot_of_command(117), OUTCOME_ACTIVATED, 0, 3, 0, 2, 0)
    assert REPLAY_CAPACITY * REPLAY_RECORD_BYTES == MAX_REPLAY_BYTES
    # 7. Forward / backward / Adam shape + finite + single-step parameter change.
    forward_in, backward_in = _fixture_batches()
    f_feats = np.array(forward_in["features"], dtype=np.int64)
    f_masks = np.array(forward_in["masks"], dtype=bool)
    f_targets = np.array(forward_in["targets"], dtype=np.int32)
    f_weights = np.array([[1.0, 0.5, 1.0]], dtype=np.float32)
    valid = np.array(forward_in["valid"], dtype=bool)
    m = Model(32)
    fwd = forward_batch_details(m, f_feats, f_masks, f_targets, f_weights, valid)
    assert np.all(np.isfinite(fwd["h"])) and math.isfinite(float(fwd["loss"])) and float(fwd["loss"]) > 1.0
    b_feats = np.array(backward_in["features"], dtype=np.int64)
    b_masks = np.array(backward_in["masks"], dtype=bool)
    b_targets = np.array(backward_in["targets"], dtype=np.int32)
    b_weights = np.array([[8.0, 4.0, 2.0], [4.0, 2.0, 1.0]], dtype=np.float32)
    b_valid = np.array(backward_in["valid"], dtype=bool)
    m2 = Model(32)
    before = m2.theta.copy()
    o = m2.train_step(b_feats, b_masks, b_targets, b_weights, b_valid)
    assert o["updated"] and not o["non_finite"]
    assert not np.array_equal(before.view(np.uint32), m2.theta.view(np.uint32))
    # 8. Checkpoint roundtrip, determinism, canary-free.
    store = make_checkpoint_fixture_store()
    ck = encode_exp_v2(m2, store)
    dec = decode_exp_v2(ck)
    assert np.array_equal(dec["model"].theta.view(np.uint32), m2.theta.view(np.uint32))
    assert np.array_equal(dec["model"].m.view(np.uint32), m2.m.view(np.uint32))
    assert np.array_equal(dec["model"].v.view(np.uint32), m2.v.view(np.uint32))
    assert encode_exp_v2(m2, store) == ck
    assert count_canary_hits(ck) == 0
    # Corrupt/truncated/NaN checkpoint paths fail closed.
    for bad in (ck[:-1], ck[:10], bytes([ck[0] ^ 1]) + ck[1:], ck[:-1] + bytes([ck[-1] ^ 1])):
        try:
            decode_exp_v2(bad)
        except ValueError:
            pass
        else:
            raise AssertionError("corrupt checkpoint decoded")
    bad_model = m2.copy()
    bad_model.theta[0] = np.float32(np.nan)
    try:
        encode_exp_v2(bad_model, store)
    except ValueError:
        pass
    else:
        raise AssertionError("non-finite checkpoint encoded")
    # 9. Guard rule.
    gm = Model(32); g = ValidationGuard(gm, GUARD_CHECKS)
    assert g.check(1.0, 2.0)["action"] == "good"
    assert g.check(3.0, 2.0)["bad"] == 1
    assert g.check(3.0, 2.0)["bad"] == 2
    assert g.check(1.0, 2.0)["bad"] == 0
    assert g.check(3.0, 2.0)["bad"] == 1
    assert g.check(3.0, 2.0)["bad"] == 2
    assert g.check(3.0, 2.0)["action"] == "rollback_disable"
    assert not gm.enabled
    assert g.check(1.0, 2.0)["action"] == "disabled"
    # 10. Cold start shrinkage w=0 preserves heuristic order.
    cands = list(BROWSE_HABIT_CANDIDATES_IDS)
    heur = HeuristicStore(scope=CORPUS_SCOPE)
    ev = _fixture_event(1, 19000, MODE_BROWSE, ROLE_HEADING, 9, 117, None, OUTCOME_ADVANCED, 1)
    hs = heur.scores_milli_aligned(ev, cands)
    order, _, w = m2.rank_with_shrinkage(np.zeros(VOCAB_SIZE, dtype=np.float32), cands, hs, 0, model_ready=True)
    assert order == heur.rank(ev, cands) and f32_bits(w) == 0
    # 11. Corpus determinism + text-free check.
    c1 = generate_corpus(CORPUS_SEED)
    c2 = generate_corpus(CORPUS_SEED)
    assert c1 == c2
    for s in c1["sessions"]:
        for rec in s["events"]:
            evd = rec["event"]
            assert set(evd.keys()) == {"seq", "day", "scope", "mode", "channel", "command",
                                       "prev_command", "node", "outcome", "dwell",
                                       "chooser_rank", "item_class"}
            assert all(isinstance(v, (int, bool, type(None))) or isinstance(v, dict)
                       for v in evd.values())
    print("selftest: OK")


def write_vectors() -> None:
    vectors = generate_test_vectors()
    VECTORS_PATH.write_text(json.dumps(vectors, separators=(",", ":")) + "\n", encoding="utf-8")
    print(f"wrote {VECTORS_PATH} ({VECTORS_PATH.stat().st_size} bytes)")


def write_corpus() -> None:
    corpus = generate_corpus(CORPUS_SEED)
    CORPUS_PATH.write_text(json.dumps(corpus, separators=(",", ":")) + "\n", encoding="utf-8")
    digest = hashlib.sha256(CORPUS_PATH.read_bytes()).hexdigest()
    print(f"wrote {CORPUS_PATH} ({CORPUS_PATH.stat().st_size} bytes) sha256={digest}")
    print("summary:", json.dumps(corpus_summary(corpus)))


def write_eval() -> None:
    ev = run_reference_evaluation(verbose=True)
    # Attach the corpus file hash when the saved corpus exists.
    if CORPUS_PATH.exists():
        ev["corpus"]["sha256"] = hashlib.sha256(CORPUS_PATH.read_bytes()).hexdigest()
    EVAL_PATH.write_text(json.dumps(ev, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {EVAL_PATH} ({EVAL_PATH.stat().st_size} bytes)")
    print("final:", json.dumps(ev["final_metrics"]))
    print("learnability summary:", json.dumps(ev["learnability_summary"]))
    print("bootstrap model vs heur:",
          json.dumps({"top1": ev["bootstrap_ci"]["model_vs_heur"]["top1"],
                      "mrr": ev["bootstrap_ci"]["model_vs_heur"]["mrr"]}))


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="gorca 0.9a GRU experience model reference")
    parser.add_argument("cmd", nargs="?", default="selftest",
                        choices=["selftest", "vectors", "corpus", "eval", "all"])
    args = parser.parse_args(argv)
    if args.cmd == "selftest":
        selftest()
    elif args.cmd == "vectors":
        write_vectors()
    elif args.cmd == "corpus":
        write_corpus()
    elif args.cmd == "eval":
        write_eval()
    else:
        selftest()
        write_vectors()
        write_corpus()
        write_eval()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
