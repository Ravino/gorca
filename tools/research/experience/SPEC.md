# 0.9a GRU experience model — reference specification (`exp.gru.v1`)

Companion to `model_reference.py` (exact reference math + golden vector generator) for
ADR-0039 §4.3/§4.4 and the 0.9a slice of the block-0.9.0 plan.  It defines the byte-exact
model, training, checkpoint, explain, shrinkage and replay-evaluation math that the Rust
implementation in `crates/gorca-exp` / `crates/gorca-core/src/experience` must match.
Nothing here persists text, node identity, URLs, timestamps or event traces.

## Files

| Path | Purpose |
|---|---|
| `tools/research/experience/model_reference.py` | Reference implementation, corpus generator, evaluation harness, test-vector generator. Requires the project venv (numpy). Commands: `selftest`, `vectors`, `corpus`, `eval`, `all`. |
| `tools/research/experience/test_vectors.json` | Golden vectors for Rust tests (~24 KB; all floats are IEEE-754 binary32 bit patterns, uint32). |
| `tools/research/experience/replay_corpus.json` | Deterministic synthetic text-free corpus (1.34 MB, sha256 `193ce410…c643`): 36 train / 4 guard-val / 6 held-out sessions, 3 419 events. |
| `tools/research/experience/reference_eval.json` | Reference evaluation: learnability curve, LC-G5 metrics + bootstrap CI, cold-start sweep, guard trace, guard-rule tests, privacy/budget numbers. |

`python tools/research/experience/model_reference.py all` regenerates all artifacts in ~23 s.
An independent standalone Rust implementation of this spec was cross-checked against every
section of `test_vectors.json` (init h32/h64, forward, backward+clip+Adam, explain, shrinkage,
checkpoint pre-checksum bytes and full SHA-256): **all values bit-identical**.

## 1. Versioned constants

```
feature schema       1
policy id            "gru.v1"        table version "exp.gru.v1"        schema 1
input dim F          48               hidden h ∈ {32, 64} (default 32)
closed command vocab 48 slots (0 = UNKNOWN; 1..=47 nav commands)
caller candidate cap 16               B = 16   T = 16
replay               RAM-only ring, 32-byte records, 131072 records = 4 MiB exactly; never saved
init seed            0x676F7263612D6578 ("gorca-ex"), uniform [-0.1, +0.1] via SplitMix64
train sampler seed   0x676F7263612D7472 ("gorca-tr")
Adam                 alpha 0.01 (f32 0x3C23D70A), beta1 0.9, beta2 0.999, eps 1e-8
                     gradient global-L2 clip 1.0 (f32 sqrt, IEEE correctly rounded)
trigger              every 256 events (or 5 s idle); reference harness: 16 optimizer steps/trigger
validation guard     G = 3 consecutive checks worse than exp.heur.v1
cold start           w = n / (n + 256), ready iff n ≥ 256, adam_step > 0 and enabled
outcome weights      Advanced/Activated 1.0; Repeated/Back 0.5; Skipped/Stayed/Cancelled 0.25
```

All arithmetic is canonical f32 (ADR-0038 portable profile): fixed left-to-right dot products,
no libm (`exp`/`tanh`/`sigmoid` mirror `gorca-cpu/src/defs/f32_elem.rs`; deterministic `ln`
uses range reduction + atanh series, coefficients below; `sqrt` is IEEE f32 sqrt).  Test
vectors pin every primitive.

Deterministic `ln` (validation/CE only, no checkpoint bytes): factor `x = m·2^k`, `m∈[1,2)`;
`z=(m-1)/(m+1)`; `ln = k·LN2_F32 + 2z·(1 + z²/3 + z⁴/5 + … + z¹⁴/15)` in Horner f32 order;
`LN2_F32 = 0x3F317218`.  Max error vs f64 over [1,16] is 2.4e-7; validation loss uses the
logit form `ln(sum_exp) - (s_target - max)` so no subnormal `ln(p)` is needed.

## 2. Features (text-free, causal)

Ten integer fields embed to `F = 48` dimensions by concatenating table rows:

| order | field | rows | dims | offset | row index rule |
|---|---|---|---|---|---|
| 0 | mode | 7 | 4 | 0 | `event.mode` 0..5, else 6 |
| 1 | role | 96 | 8 | 4 | `event.node.role` 0..93, else 95 (94 reserved) |
| 2 | depth | 8 | 4 | 12 | `min(depth, 31) >> 2` |
| 3 | prev_cmd | 48 | 8 | 16 | closed vocab slot of `prev_command`; 0 if none/unknown |
| 4 | prev_outcome | 8 | 4 | 24 | previous event's outcome 0..6; 7 at segment start |
| 5 | status | 64 | 4 | 28 | `clamp(node.status, 0, 63)` |
| 6 | landmark | 16 | 4 | 32 | `clamp(node.landmark, 0, 15)` |
| 7 | channel | 7 | 4 | 36 | `event.channel` 0..5, else 6 |
| 8 | dwell | 5 | 4 | 40 | `event.dwell` 0..3, else 4 |
| 9 | item_class | 16 | 4 | 44 | `clamp(event.item_class, 0, 15)` |

`prev_outcome` is the outcome of the immediately preceding eligible event in the same segment
(causal; unknown at segment start).  `dwell` is the current event's coarse dwell bucket (time
since the previous event; known before acting).  Note: the existing `ContextFeatures` struct
loses exact role, channel, dwell, prev_outcome and item_class; the Rust model context must be
built from `ExpEvent`/`NodeClass` (or `ContextFeatures` extended), not from the coarse
heuristic key.  A context-only helper maps coarse role/depth buckets to representative codes
(`role_bucket*16`, `depth_bucket*4`) for callers that only have the heuristic seam.

Closed vocabulary (slot: `CoreCmd::X as u16` at 0.8.1; Rust must build the mapping from the
enum variants in this order and assert ids in tests):

```
slot 1..16  ObjectNext(89) ObjectPrev(90) ObjectParent(87) ObjectFirstChild(88)
            ObjectNextInFlow(91) ObjectPrevInFlow(92) ReviewNextLine(57) ReviewPrevLine(55)
            ReviewNextWord(60) ReviewPrevWord(58) ReviewNextChar(63) ReviewPrevChar(61)
            ReviewTop(64) ReviewBottom(65) ReviewNextPage(69) ReviewPrevPage(68)
slot 17..32 BrowseCursorNextLine(105) BrowseCursorPrevLine(106)
            BrowseCursorNextWord(109) BrowseCursorPrevWord(110)
            BrowseCursorPageDown(116) BrowseCursorPageUp(115)
            QuicknavNextHeading(117) QuicknavPrevHeading(118)
            QuicknavNextLink(137) QuicknavPrevLink(138)
            QuicknavNextLandmark(169) QuicknavPrevLandmark(170)
            BrowseContainerStart(102) BrowseContainerEnd(103)
            BrowseActivate(101) BrowseFind(96)
slot 33..47 QuicknavNextList(145) QuicknavPrevList(146)
            QuicknavNextListItem(147) QuicknavPrevListItem(148)
            QuicknavNextCheckbox(161) QuicknavPrevCheckbox(162)
            QuicknavNextGraphic(163) QuicknavPrevGraphic(164)
            QuicknavNextButton(149) QuicknavPrevButton(150)
            QuicknavNextFormField(143) QuicknavPrevFormField(144)
            QuicknavNextEdit(151) QuicknavPrevEdit(152)
            QuicknavNextRadio(157)
```

Candidates: caller supplies ≤16 commands in baseline order.  A 48-bit mask is built from
their slots (duplicates collapse; unknown commands map to slot 0).  Forward computes head
scores for all 48 slots (internal fixed vocabulary, not "all 143 commands"); only masked
slots participate in softmax/ranking.  Reference Browse-habit list (16 ids, used by the
corpus): `[105,106,117,118,145,146,147,148,161,162,163,164,137,143,149,101]`; Focus/Review
uses the existing 16 general ids.

## 3. Parameters and initialisation

Flat canonical order (section `rows × cols`, row-major): `E_mode 7×4`, `E_role 96×8`,
`E_depth 8×4`, `E_prev_cmd 48×8`, `E_prev_outcome 8×4`, `E_status 64×4`, `E_landmark 16×4`,
`E_channel 7×4`, `E_dwell 5×4`, `E_item_class 16×4`, `W_z W_r W_n h×48`, `U_z U_r U_n h×h`,
`b_z b_r b_n h`, `C_emb 48×h`, `C_bias 48`.

`P(h) = 1676 + 3·h·48 + 3·h² + 3·h + 48·h + 48`: **11 036** (h=32, 44 144 B weights),
**26 492** (h=64, 105 968 B).  Checkpoint theta + m + v = 3·P·4 B (h32 132 432 B, h64
317 904 B); m+v alone = 2·P·4 B (88 288 / 211 936 B).  Add the 80-byte header, tables and
32-byte checksum: h64 empty checkpoint vector = 318 016 B, well under 4 MiB.  Adam stores m
and v; a third weight copy in RAM is the last-good snapshot for rollback (~3× total).

Initialisation: SplitMix64 with seed `0x676F7263612D6578`; for each element in flat order of
the random sections (`E_*` in field order, then `W_z,W_r,W_n,U_z,U_r,U_n,C_emb`):
`u24 = (z >> 40) & 0xFFFFFF`; `unit = f32(f32(u24)*2^-23 - 1.0)`; `value = f32(unit * 0.1)`.
`b_*` and `C_bias` are zero.  Init SHA-256 (LE f32 bytes): h32 `a894b18b…7540`, h64
`8cdd4c36…b246` (in `test_vectors.json`).

## 4. Forward math

```
z_pre = (W_z x + U_z h_prev) + b_z        r_pre = (W_r x + U_r h_prev) + b_r
z = sigmoid(z_pre)                        r = sigmoid(r_pre)
rh = r ⊙ h_prev
n_pre = (W_n x + U_n rh) + b_n            n = tanh(n_pre)
h' = ((1 - z) ⊙ h_prev) + (z ⊙ n)
s_v = dot_fixed(C_emb[v], h') + C_bias[v],  v = 0..47
probs = softmax_masked(scores, mask)     # masked slots ascending; stable max-subtract
```

`dot_fixed` is `sum = 0.0; sum += a[i]*b[i]` left-to-right f32.  Masked softmax follows
`gorca-cpu/src/defs/f32_softmax.rs` (kept max, `exp_portable(s-max)` summed in index order,
unmasked outputs 0, all-masked 0, NaN propagation).  Ranking over caller candidates: combined
score descending, tie numeric command id ascending.  h=32 forward ≈ 9 216 MACs (GRU 7 680 +
head 1 536); h=64 ≈ 24 576 MACs.  Target p99 ≤100 µs (perf-owned; reference Python does not
measure Rust latency).

CE for a valid transition: `max = max masked score`, `sum_exp = Σ_{v masked asc}
exp(s_v - max)` (start +0.0), `ce = ln(sum_exp) - (s_target - max)`.
Batch loss = `(Σ_{t asc, b asc valid} weight[b,t]·ce[b,t]) / N_valid` in f32.

## 5. Backward (truncated BPTT) and Adam

Chunks: `B=16`, `T=16`; each sequence starts with `h = 0`; padding has `valid=false`, mask 0.
Gradients are assembled in flat parameter order, **all f32**:

* Outer loop `t = T-1 … 0`; within a timestep, batch contributions are summed in sequence
  order `b = 0 … B-1` (start +0.0), then added to the accumulated gradient.
* `dlogits[b,v] = weight·(probs[b,v] - 1[v==target])` on masked valid entries, else 0.
* `dC_bias[v] += Σ_b dlogits[b,v]`; `dC_emb[v,k] += Σ_b dlogits[b,v]·h_t[b,k]`.
* `dh_head[b,k] = Σ_{v=0..47} dlogits[b,v]·C_emb[v,k]`; `dh = dh_head + dh_next`
  (`dh_next` is zero at `t=T-1`).
* `dn = dh⊙z`; `dz = dh⊙(n - h_prev)`; `dn_pre = dn⊙(1 - n⊙n)`;
  `dz_pre = dz⊙(z⊙(1-z))`; `drh = U_nᵀ dn_pre`; `dr = drh⊙h_prev`;
  `dr_pre = dr⊙(r⊙(1-r))`.
* `dh_prev = (((dh⊙(1-z) + U_zᵀ dz_pre) + U_rᵀ dr_pre) + drh⊙r)` (that exact add order).
* `dx = ((W_zᵀ dz_pre + W_rᵀ dr_pre) + W_nᵀ dn_pre)`.
* Matrix gradients: `dW_g += bsum(dg_pre ⊗ x)`, `dU_g += bsum(dg_pre ⊗ h_prev|rh)`
  (`bsum` = fixed batch-order sum); biases `db_g += bsum(dg_pre)`.
* Embedding gradients: `t` descending, fields in table order, `b` ascending:
  `grad_E[row, j] += dx[field_offset+j]`.
* After the loop: divide every gradient by `N_valid` (f32 division); `norm_sq =
  dot_fixed(grad, grad)` (flat order); if `norm_sq > 1.0`, multiply every gradient by
  `f32(1.0 / sqrt(norm_sq))`.  Any non-finite gradient/parameter aborts the step without
  committing and triggers the fault path (rollback + session disable).
* Adam (step incremented by 1; `b1_pow *= beta1`, `b2_pow *= beta2` from 1.0):
  `m' = beta1·m + (1-beta1)·g`; `v' = beta2·v + (1-beta2)·(g·g)`;
  `bc1 = 1 - b1_pow`, `bc2 = 1 - b2_pow`; `mhat = m'/bc1`, `vhat = v'/bc2`;
  `theta' = theta - alpha·(mhat / (sqrt(vhat) + eps))`.
  `(1-beta1)` and `(1-beta2)` are computed in f32 from `beta1=0x3F666666` and
  `beta2=0x3F7FBE77` (`0x3DCCCCD0`, `0x3A831200`; bits pinned in vectors).  Parameters updated in ascending flat index order (elementwise independent).

Training trigger schedule (reference harness): every 256 events, record transitions into the
RAM replay (training subset excludes the temporal validation tail), then run 16 optimizer
steps sampling 16 sequences of ≤16 contiguous transitions per step from a SplitMix64 stream
seeded `0x676F7263612D7472`: for each sequence, draw `r = next_u64()`, `start = r % N`,
extend forward while same `segment` id and `< T`.  Guard check follows the steps.  The Rust
worker chunks this work into ≤5 ms slices, preemptible by reader activity, and never trains
on the Reader lane (ADR-0039 §4.3); the reference harness is a deterministic simulation of
the same schedule.

## 6. Replay record (RAM-only, never persisted)

32 bytes; 131 072 records = 4 MiB exactly (`MAX_REPLAY_BYTES`), FIFO ring:

```
0..10   feat[10] u8   mode, role, depth, prev_cmd, prev_outcome, status, landmark, channel, dwell, item
10      target u8     vocab slot 1..47
11      reserved u8   0
12..16  weight f32 LE outcome weight
16..24  mask u64 LE   48-bit candidate mask (bit v); bit 0 only for mapped UNKNOWN candidates
24..28  segment u32   contiguous-sequence id (session; reset on segment/scope change)
28..32  step u32      step index inside segment
```

The replay is never written to disk, logs, diagnostics or exports; dropping/evicting is a
normal reset of replay only.

## 7. Validation guard / rollback and cold start

* **Validation split:** last ~10 % temporal slice of the scope's replay in RAM (reference:
  the 4 `guard_val` sessions, 300 of 3 419 events = 10 % of sessions; not used for training).
  Model CE is mean unweighted CE over chunks of ≤16 contiguous transitions with hidden reset
  per chunk; heuristic CE is mean unweighted CE of `exp.heur.v1` on the same events, where
  heuristic logits are `f32(score_milli)/1000.0` passed through the same masked softmax and
  logit CE (candidate slots ascending).
* **Rule:** after each training trigger compute `(model_ce, heuristic_ce)`.  Good iff
  `model_ce` is finite and `model_ce <= heuristic_ce`; reset `bad = 0` and update the
  last-good snapshot (theta, m, v, adam_step, b1_pow, b2_pow).  Otherwise `bad += 1`; on
  `bad == G = 3` restore the last-good snapshot and disable the model for the session
  (`model.enabled = false`; later checks are no-ops; heuristics remain).  A non-finite
  training step is a separate fault: do not commit, restore last-good, disable for session.
* **Cold-start shrinkage:** `n` = valid training transitions ingested in the scope (monotonic
  saturating counter; reference uses replay training count).  `model_ready = enabled and
  adam_step > 0 and n >= 256`; if not ready, `w = 0`; else `w = f32(n) / f32(n + 256)`.
  Combined candidate score: `s = (1 - w)·(f32(score_milli)/1000) + w·f32(model_score)`
  (f32, exact add order); order by `s` desc then command id asc.  If heuristics are disabled,
  the baseline prior scores `[10000, 9500, …]` play the heuristic role.  For the existing
  `Prediction.scores_milli` seam, diagnostics may convert `s·1000` to `i32` by round
  half-away-from-zero and clamp; ranking itself uses f32 `s` (never spoken).

Reference guard evidence: 10/10 checks good on the corpus (model CE 3.875 → 1.336 vs heuristic
CE 4.671 → 3.336), 0 rollbacks.  Unit checks: 3 consecutive bad checks roll back and disable;
a good check resets the bad counter; rollback restores theta bit-exactly; non-finite step does
not mutate state and faults to rollback+disable; at `w=0` blended order equals heuristic
order exactly.

## 8. Explain attribution (no gradients, no content)

For the chosen command slot `c` with one-step context `h_prev` and features `f`:

1. Run the normal GRU step + head; `score_c = s_c`.
2. For each of the 10 fields `fi` in table order, zero that field's 4–8 embedding slice in
   `x`, rerun the same GRU step from the same `h_prev`, compute `s_c^(fi)`, and
   `delta_fi = f32(score_c - s_c^(fi))`.  Rank fields by `|delta|` descending, tie field id
   ascending; report top 2 `(field_id, field name, raw feature code, delta)`.
3. Output-head weights: `contrib[k] = f32(h[k]·C_emb[c,k])`; rank hidden dims by `|contrib|`
   descending, tie `k` ascending; report top 4 `(k, h[k], C_emb[c,k], contrib)` plus bias.
   Record policy id `gru.v1`, table version `exp.gru.v1`, schema 1, chosen command id.
   No scores are spoken.  Cost is 11 forward passes (~100 k MACs h32), explicit command only.

## 9. `gorca.exp.v2` canonical checkpoint

Little-endian, deterministic sections, trailing SHA-256 over all preceding bytes.  Header is
80 bytes; implementation must fail closed on bad magic/version/schema/flags/checksum/dims/
ordering/counts/non-finite values/trailing bytes/over-4 MiB.

```
0   4  magic "GEXP"
4   2  format_version u16 = 2
6   2  feature_schema u16 = 1
8   4  flags u32 = 0x3 (EXP_FLAG_HEURISTICS | EXP_FLAG_MODEL)
12  4  created_day u32      16  4  updated_day u32      (created <= updated)
20  8  scope u64 (HMAC scope tag, never raw scope text)
28  8  total_events u64     36  8  dropped_events u64
44  4  last_day u32 (= store.updated_day)
48  4  contexts_len u32     52  4  transitions_len u32
56  2  hidden_size u16 (32|64)    58 2 input_dim u16 (=48)   60 2 vocab_size u16 (=48)
62  1  trainer u8 (=1 GruV1)      63 1 validation_guard_checks u8 (1..255; 3)
64  4  param_count u32 (= P(h))   68 4 adam_moment_count u32 (= 2·P)
72  4  adam_step u32              76 4 replay_bytes u32 (configured budget, <= 4 MiB)
80  .. contexts: sorted key asc: key u64, total u32, last_day u32, cmd_len u16;
              commands asc: cmd u16, count u32, last_day u32 (0xFFFFFFFF = None), positive u32, negative u32
    .. transitions: sorted (prev,cmd) asc: prev u16, cmd u16, count u32
    .. theta   P × f32 LE in canonical flat section order
    .. m       P × f32 LE (Adam first moment)
    .. v       P × f32 LE (Adam second moment)
    .. SHA-256 32 bytes over everything before it
```

`gorca.exp.v2` keeps the `gorca.exp.v1` heuristic-table encoding identical (only the header is
extended and the model sections follow the tables).  `adam_step` is stored; on load recompute
`b1_pow/b2_pow` by repeated f32 multiply from 1.0 (same sequence as training).  File I/O
reuses the v1 private writer: directory 0700, temp file 0600 + fsync + atomic rename, keep
`.exp.1` previous generation + rollback to last-good generation, save ≤ every 5 min or idle,
never during navigation bursts.  Rotation/purge/reset/safe-mode rules follow ADR-0039 §4.4.
No text, event trace, node id, URL, raw timestamp or raw scope string exists in the file.

Canonical vector checkpoints (full-file SHA-256): h32 after one Adam step + 3-event fixture
store = 132 660 B, `ec733afd…8cbbc`; h64 initial + empty store = 318 016 B,
`f72f3993…b549e`.  Reference final eval checkpoint (h32 after 160 steps + 8 events) =
132 852 B, `ff40c4b5…395fc`.

## 10. Reference evaluation (`reference_eval.json`)

Corpus: synthetic text-free habits — heading / list / checkbox-button-form / image / linear
arrow-tap personas; numeric command ids only; temporal split train 36 sessions (2 687 events),
guard_val 4 (300), held-out test 6 (432).  Heuristic `exp.heur.v1` is trained online on the
same training stream; model trains from the RAM replay; test hidden state is carried across
each held-out session; static baseline is caller baseline order.

Final LC-G5 (432 held-out events):

| policy | top-1 | top-3 | MRR |
|---|---|---|---|
| static baseline | 0.0880 | 0.3287 | 0.2379 |
| heuristic `exp.heur.v1` | 0.4167 | 0.5532 | 0.5364 |
| GRU model only | 0.5394 | 0.8542 | 0.7068 |
| GRU + shrinkage blend | 0.5394 | 0.8542 | 0.7077 |

Paired splitmix bootstrap (2 000 resamples, seed `0x0B00757A2E`): model − heuristic top-1
+0.1227 (95 % CI 0.0741..0.1736), top-3 +0.3009 (0.2454..0.3565), MRR +0.1704
(0.1334..0.2084); blend − heuristic top-1 +0.1227 (0.0810..0.1667), MRR +0.1713
(0.1405..0.2045).  All CIs exclude zero and improve.

Learnability (held-out top-1 / MRR): blend beats heuristic from the first trigger N=256
(0.208/0.371 vs 0.167/0.330); model-only MRR beats from N=768, top-1 from N=1024 (0.470/0.662
vs 0.375/0.497); at final N=2 687 both are 0.539/0.707 vs 0.417/0.536.  Cold-start sweep:
effective w is 0 for n<256 (blend = heuristic exactly), then 0.5 at 256, 0.667 at 512, 0.8 at
1024, 0.889 at 2048, 0.913 at 2687; blend top-1 rises 0.417 → 0.456 → 0.488 → 0.509 → 0.537
→ 0.539.

Budgets: h32 weights 44 144 B, m+v 88 288 B, full checkpoint 132 852 B (cap 4 MiB, total
16 MiB with LRU), replay 32 B × 131 072 = 4 MiB RAM-only, predict 9 216 MACs (h64: weights
105 968 B, m+v 211 936 B, 24 576 MACs).  Canary scan of encoded checkpoint: 0 hits.  The
predict ≤100 µs p99 target is to be measured by perf-engineer in Rust; Python cannot measure
it.

## 11. Golden vectors (`test_vectors.json`)

Floats are uint32 IEEE bit patterns (`bits`/`*_bits`); feature indices/targets/orders/ids are
plain JSON ints; masks are 0/1 arrays or u64 bitmasks.  Sections:

* `meta` — constants, field layout, section tables/offsets for h32/h64, init hashes/samples,
  vocab, candidate lists/masks, outcome-weight bits.
* `primitives` — `exp/tanh/sigmoid/ln/sqrt` input→bits, fixed-order `dot`, `matvec`,
  `matvec_t`, 8-entry `softmax_masked`.
* `feature_extraction` — 3 `ExpEvent` dicts + `prev_outcome` → 10 feature indices.
* `forward` — initial h32, B=1/T=3 features/mask/targets/weights/valid → per-step `h`,
  all-48 `scores`, `probs`, `ce`, `loss` bits.
* `backward_adam` — initial h32, B=2/T=3 (weights chosen so clipping triggers) → loss, ce,
  raw averaged gradient SHA-256, clipped gradient SHA-256/norm, selected bits, Adam step 1,
  `b1_pow/b2_pow`, theta/m/v SHA-256 + selected bits.
* `explain` — h_prev zeros + features + chosen slot → score/bias/top-2 field deltas/top-4
  hidden head contributions (bits).
* `shrinkage` — `w` for n list; candidate list, 48 model scores, 16 heuristic milli values;
  4 examples `(n, ready)` → w, order, combined score bits; cold-start equality flag.
* `guard` — `G=3`; check sequences `(model_ce, heur_ce)` → action/bad/enabled/rolled_back;
  reset sequence.
* `checkpoint` — exact v2 checkpoint for h32 after the vector Adam step with the embedded
  3-event store fixture (header hex, length, full sha256, weights/moments sha256) and h64
  init/empty-store checkpoint (header hex, length, sha256).

Rust tests should compare raw f32 bits, not decimal JSON; the header/model section ordering,
batch-sum order and Adam formulas are part of the golden contract.

## 12. Privacy, determinism and budgets

* **No text/trace:** `ExpEvent` fields are integer codes only; feature tables, replay records,
  checkpoints and explain records contain integer features/weights/moments/hashes only.  No
  raw node id, URL, title, label, typed key, speech, timestamp or raw scope string enters the
  model.  Persona names exist only in the synthetic corpus/test metadata, never in events.
* **Scope:** checkpoint header stores the u64 HMAC scope tag (file name `<scope-hmac>.exp`);
  no cross-user/device/network sharing.  Files 0600 in 0700 directory; canary scan 0; reset
  deletes the scope/all checkpoint files; safe mode loads nothing.
* **Replay** is RAM-only, never serialised or logged; bounded 4 MiB exactly.
* **Determinism:** canonical f32 profile, seeded SplitMix64 init/sampler, fixed batch/time
  orders, canonical sorted checkpoint tables, fixed logs/hashes.  Training and goldens use
  canonical scalar functions; inference may use dispatched kernels under ADR-0038 rules, with
  the runtime profile recorded in explain/diagnostics (do **not** put host-dependent runtime
  profile bytes into the canonical checkpoint or cross-host hash breaks).
* **Predict budget:** 9 216 MACs (h32) / 24 576 (h64), one GRU step + 48 head dots; runs in
  the worker on explicit command, never on key→speech; tie-break command id ascending.  The
  Rust worker must meet ≤100 µs p99 (perf gate); explain does 11 forward passes and is
  explicit-only.

## 13. Porting notes / decisions and open questions

Decisions taken in this reference (frozen in `exp.gru.v1`; owner/architect may override):

1. **Feature schema:** exact SemRole table (96 rows), causal `prev_outcome`, channel/dwell/
   item_class; embedding concat = 48 dims (no separate 48×E projection matrix; equivalent to
   block-diagonal projection).  Requires model context built from `ExpEvent`/`NodeClass`;
   existing `ContextFeatures` is too coarse (role bucket only).
2. **Closed 48-slot command vocabulary** with many-to-one fallback to slot 0; head computes
   all 48 dot products internally (9 216 MACs total, within ADR's 8–10 k budget), masked to
   the caller's ≤16 candidates.  Unknown candidates collide on slot 0; candidates should be
   from the vocab.  Command ids are frozen from `CoreCmd` discriminants; Rust should derive
   them from enum variants, not hard-code numbers.
3. **GRU variant:** reset gate applied before `U_n` (`n = tanh(W_n x + U_n(r⊙h) + b)`),
   3 biases; explicit operation order in §4/§5 (pinned by vectors).
4. **Training:** Alpha 0.01, 16 steps per 256-event trigger, outcome-weight table above,
   `T=16/B=16`, hidden reset at chunk start, uniform-start chunk sampler from SplitMix64
   train seed, batch-sum gradient order, explicit Adam bias correction, global L2 clip.
5. **Guard:** G=3; compare unweighted CE on temporal validation tail against `exp.heur.v1`
   logits `score_milli/1000`; last-good snapshot includes m/v/step/powers; disable on
   rollback; non-finite step -> fault rollback+disable.
6. **Cold start:** `w = n/(n+256)`, ready at n≥256 + one trained step; baseline prior acts
   as heuristic if heuristics flag is off; ranking f32, diagnostics i32 round half-away.
7. **Explain:** leave-one-feature-out forward deltas (top 2) + output-head hidden
   contributions (top 4); no gradients/content; 11 forward passes; explicit-only cost.
8. **Checkpoint v2 layout** above (80-byte header + v1 tables + theta/m/v + SHA-256);
   `adam_step` in header, powers recomputed on load; runtime profile kept out of canonical
   bytes; file writer/permissions/rotation reuse v1 helpers.

Open questions / risks for orchestrator and rust-engineer (no crates were edited):

* **Rust seam mismatch:** `gorca_layer::ExpModelMeta` currently has no `adam_step` or
  `vocab_size`, and `CheckpointTable` has no `exp.gru.v1`.  The binary header carries them;
  `ExpCheckpointMeta` JSON/meta must be extended or derive them (recommend adding optional
  fields/table variant or documenting derived metadata) before the Rust v2 codec lands.
* **0.9b experience map section:** this 0.9a v2 layout ends after moments + checksum.
  0.9b adds an optional experience-map codebook/counts; recommend either appending a
  length-prefixed section (and updating v2 decoder) before 0.9b ships, or bumping the
  format version.  Flag `EXP_FLAG_EXPERIENCE_MAP` is reserved in the layer type.
* **Candidate lists in live `info.suggestions`:** existing live browse candidates contain
  heading/link/landmark/cursor/activate/find but not list/checkbox/graphic/button/formfield.
  The model can score whatever caller list is passed; the reference corpus uses the extended
  16-command browse list to exercise the requested habits.  Decide whether 0.9a widens live
  candidates or keeps the corpus/eval reference set separate.
* **Validation guard heuristic state:** the reference freezes the heuristic on the training
  stream and compares on held-out guard sessions; live heuristic aggregates update online.
  The Rust worker should evaluate both on the same held-out slice (or freeze a snapshot) so
  the guard is fair; confirm the exact split (last 10 % of replay ring) with the worker design.
* **Latency:** Python cannot measure the ≤100 µs p99; h64 is ~2.7× the h32 MACs.  Perf-engineer
  must measure predict p99 with dispatched kernels and confirm h64 stays within budget (or
  restrict default to h32).  Explain is 11 forwards; consider a cheaper attribution if explain
  p99 matters.
* **Signal/synthetic data:** learnability is shown on a synthetic persona corpus with role
  collisions in the heuristic's coarse role bucket; real user habit strength is unknown and
  the k=256 / lr / step-budget calibration is reference-only (LC-G5 replay CI will need real
  consented/sanitized replay data or study evidence).
* **Numerics:** all golden bits were double-checked with an independent Rust canonical
  implementation; if Rust uses FMA or reorders batch sums, checkpoint hashes will diverge.
  Keep training on the canonical scalar profile (ADR-0038 NC-5) and add the vector tests as
  golden gates.
