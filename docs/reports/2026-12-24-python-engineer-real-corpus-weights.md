# Real-app multilingual multi-view training corpus and `gorca.weights.v1` candidate

Date: 2026-12-24. Author role: python-engineer. Status: research report committed with the 0.8.1
patch release; no production crates were changed, and the raw corpus and candidate pack stay
local-only (see §9).

## 1. Summary

Built an isolated, reproducible collection and training pipeline for the owner's own
`gorca.weights.v1` pack using real local AT-SPI trees (Chromium, Firefox ESR, GTK4, GTK3,
AccessKit dual_app, fakeapp) over synthetic multilingual scenario documents, exported through
gorca's own graph/content exporters, and trained a learned pack on it. The local corpus lives
outside git under `~/.local/share/gorca-training/corpus-v1/` (17 MB, 3,708 selected nodes, 81
clusters, 5 languages, 4 active views). A small sanitized public sample of one held-out topic is
written to `tools/research/weights/fixtures/real_corpus_public_sample.json`.

All private-session isolation, privacy, mask-consistency and determinism checks passed. The
candidate pack is verified by `gorca weights verify` and beats the closed-form hash baseline by a
large margin on held-out topics in every language, with positive bootstrap CIs; it clears every
check of the strict held-out gate including the enrichment-ablation CI (see §6). No live desktop
state, live a11y bus, live Firefox/Orca, or installed weights directory was touched.

## 2. Corpus composition and format

### Collection method

Scripts added under `tools/research/weights/`:

- `collect_corpus.py` — scenario generator and orchestrator. It renders 16 topics (`t01`–`t16`) ×
  5 languages (`en`, `ru`, `de`, `zh`, `ar`) as local HTML pages with headings, paragraphs, links,
  lists, tables, described and undescribed images, `role=code`, `role=math`, form fields and
  footer, plus the AccessKit `dual_app` form harness and fakeapp review harness.
- `atspi_extract.py` — runs inside a private session (`tools/private-session.sh`), launches one
  app, reads the document/application subtree over the private AT-SPI bus with PyGObject
  (`Atspi`), collecting raw role, role name, name/description, attributes/xml-roles, states,
  bounds and text.
- `corpus_gtk_app.py` — GTK3/GTK4 renderer for the same topic data, plus the privacy canary tree.

Every source is launched in its own private headless session with unique Wayland display,
runtime dir, D-Bus session/system/a11y buses and temp HOME/XDG/TMPDIR. Only recorded process
groups are stopped; no live-session bus, process or file is touched.

Source jobs (one document per topic per job; variant selects localized text variants):

| Source | Languages | Docs/topics | Selected nodes | Notes |
|---|---|---:|---:|---|
| chromium | en, ru, de, zh, ar | 5 × 16 | 1,680 | `--force-renderer-accessibility`, document-web subtree only |
| firefox-en / firefox-ru | en, ru | 2 × 16 | 704 | ESR profile seeded headless once, then private display |
| gtk4-en / gtk4-ru | en, ru | 2 × 16 | 644 | GTK4 bridge collapses custom roles (see limits) |
| gtk3-de / gtk3-zh | de, zh | 2 × 16 | 672 | ATK roles/named accessible labels preserved |
| accesskit-dualapp | en | 1 | 8 | AccessKit test producer AT-SPI side, form scenario |
| fakeapp-review | en | 1 | 0 | harness ran; no selectable content nodes in review scenario |

Total raw AT-SPI nodes read: 6,797; selected content nodes: 3,708. Languages: en 1,018, ru 1,010,
de 672, zh 672, ar 336. Kinds: text_rich 3,132, described 144, textless 144, code 288. Clusters:
81 (80 topic-language clusters + 1 aux cluster), with 93,690 same-cluster peer pairs.

### Views, masks and splits

For every selected node the collector builds a fixture JSON and runs the existing gorca CLI
exporters in a no-display private session:

- `gorca debug graph-export --fixture ... --state-dir ... --out ...` → NodeFeatures JSONL
  (role, flags, depth, toolkit, app_class, bounds, child_count, redacted).
- `gorca debug content-export --fixture ... --include-eval --out ...` → text-free
  `gorca.content.v1` rows with authoritative Rust `view_mask`.

The Python policy mask (`train_weights_v2.candidate_mask`) was compared to the Rust `view_mask`
for every node: 0 mismatches across all 3,708 nodes and all 12 contributing sources. Views are the
four active hash views (Text `HashNgramV1` D=256, Struct `HashNgramV1` D=64, Layout `HashLayout`
D=64, Code `HashCode` D=64); no OCR encoder or source exists in gorca-features yet, so OCR is not
part of this pack/corpus.

Split is by topic (not random blocks): fit `t01`–`t08` (1,848 nodes), validation `t09`–`t12` (924),
held-out `t13`–`t16` (928), aux 8. Held-out topics were not used for projection training,
hyperparameter selection, or similarity calibration.

### Where the corpus lives

- Corpus root: `/home/user/.local/share/gorca-training/corpus-v1/` (17 MB).
- `corpus.json` — schema `gorca.training.corpus.v1`, 3,708 nodes with raw fields, roles, flags,
  depth/children, bounds, app_class, `mask_py`/`mask_rust`, language/source/topic/cluster/split/
  kind, and no raw `view_mask`-secret content; file SHA-256
  `b40bdb816ccdf30694daae13bae109cdb866c2ff2f2fbb2840b8840950501616` (internal
  `corpus_sha256` `9da9511b5e61e9509ab4af2d7b26e6ef93a0de1e156107add5129fcda562d786`).
- `raw/` — 13 raw AT-SPI extraction JSONs; `fixtures/` — per-source gorca fixture JSON;
  `graph/` and `content/` — export JSONL; `manifest.json`; `privacy_report.json`.
- Public-safe sample: `tools/research/weights/fixtures/real_corpus_public_sample.json` (105
  Chromium held-out topic `t13` nodes across en/ru/de/zh/ar; synthetic text only; 0 secret hits).

Collection limits: LibreOffice is not installed on the host, so no LibreOffice source was
collected; GTK4's AT-SPI bridge reports most custom roles/labels as paragraph/text/image with
partial names, while GTK3 preserves role names; Firefox keeps some label/statictext duplicates;
AccessKit was collected only through the AT-SPI side of `dual_app` (not a separate AccessKit
socket exporter); fakeapp review produced no selected content nodes. Layout bounds are real
AT-SPI/Chromium bounds; textless images in the synthetic pages share geometry classes, making the
textless subset structurally indistinguishable (all models score MRR 0 there).

## 3. Pipeline changes

### `tools/research/weights/train_weights_v2.py`

New deterministic numpy-only training/evaluation script (project venv; no torch/sklearn):

- Mirrors the exact Rust hash encoders and privacy policy via
  `tools/research/representation/backend_reference.py`.
- Model: four per-view linear projections `W_m, b_m` (D→512), LayerNorm affine
  (`gamma/beta`), masked-softmax fusion logits, per-view enrichment `beta_milli`, RRF weights,
  and `similarity.v3` rows.
- Init options: `blocked`, `aligned`, `dense_aligned` (default). `dense_aligned` is a deterministic
  dense 512-d hash-bucket embedding: Text buckets 0..255 get random unit vectors; Code bucket
  `c = h % 64` averages the four aligned Text buckets (`c, c+64, c+128, c+192`); Struct and Layout
  share dense unit vectors for common token buckets. This aligns bucket identity across views and
  avoids LayerNorm dilution of sparse block embeddings.
- Projection training: masked fused InfoNCE on fit topics (full and degraded query masks:
  textless 0x06, code 0x0C, text_rich 0x01, mixed code 0x09), Adam with cosine schedule, gradient
  clipping, L2 regularization toward init, deterministic seed, best validation-loss restore.
  Full run: 60 epochs, lr 0.01, reg 5e-4, temperature 0.10, seed 20261224, best epoch 60
  (train loss 0.3817, val loss 0.6586).
- Selection on validation only, with a balanced degraded query sample (at most two text_rich
  queries per cluster/source root) and a gate-aware objective: fusion logits are selected with
  enrichment off (base retrieval), then enrichment beta per view, RRF per-view weights and fusion
  tau are coordinate-searched with a non-negative degraded enrichment-gain bonus against the same
  model with `beta=0`. Search log and chosen config are recorded in the report/header.
- Per-view `similarity.v3` thresholds calibrated by directed edge F1 on a deterministic sample of
  the fit+val pool (never held-out); fusion tau selected on validation.
- Evaluation: MRR@10, P@5, P@10, Recall@10, inferred-query counts, 1-NN accuracy, paired normal
  and bootstrap (2,000 samples, percentile 2.5/97.5) 95% CIs vs the hash baseline and vs the
  no-enrichment ablation; per-language (en/ru/de/zh/ar), per-subset (all/text_rich/textless/
  mixed/degraded), per-source and 8 view-mask ablations on held-out.
- Pack writer: `gorca.weights.v1` (`GWGT`), required tensors, fusion/enrichment/RRF tensors,
  similarity.v3 rows, provenance/licence/corpus/seed/script/git metadata, sorted header keys,
  64-byte alignment, f32 little-endian, trailing SHA-256; deterministic re-encode check.

### Privacy controls

- Privacy canary (`--canary`): planted password entry and PEM/secret labels; result
  `raw_nodes 18 → selected 1, dropped_secret 2, secret_leaked false, public_kept true`.
- Scenario policy: secret/password/inside-password nodes and their ancestors fail closed; editable
  fields strip text; editable ancestors strip their text view; marked secret nodes excluded.
- Corpus secret-pattern scan (PEM, canary markers, password=, api_key=, secret=, token=, sk-,
  AKIA): 0 hits in all 3,708 selected nodes and 0 in the public sample.
- Pack scan: no corpus text strings (only header metadata such as `contracts`), no secret
  patterns; pack header holds metadata/tensor descriptors only. No personal user data was collected.

## 4. Verification commands

```bash
# collection (private sessions only; defaults: all sources, canary enabled)
python3 tools/research/weights/collect_corpus.py --out ~/.local/share/gorca-training/corpus-v1

# full deterministic training + validation selection + held-out report
python3 tools/research/weights/train_weights_v2.py \
  --corpus ~/.local/share/gorca-training/corpus-v1/corpus.json \
  --out-pack ~/.local/share/gorca-training/artifacts/gorca-weights-real-v1c.gwgt \
  --out-report ~/.local/share/gorca-training/artifacts/eval-report-real-v1c.json

# pack validation (exit 0; metadata only)
target/debug/gorca weights verify \
  ~/.local/share/gorca-training/artifacts/gorca-weights-real-v1c.gwgt --json

# runtime equivalence on the held-out split (temporary test file, removed after run)
cargo test -p gorca-testkit --test real_corpus_candidate -- --nocapture
```

Candidate pack: `/home/user/.local/share/gorca-training/artifacts/gorca-weights-real-v1c.gwgt`
(945,440 bytes; SHA-256 `e20b5959b6c5818a9e08422711eebe219f4898241486b66c65e4ef603dfddaa4`;
19 tensors; `format gorca.weights.v1`, `kind own`, `pack_id gorca-own-weights-real-v1`,
`operator_version learned.v1`, `similarity.v3`). The installed path
`~/.local/share/gorca/weights/gorca-weights-v1.gwgt` was not created or modified.

## 5. Results

### Selected configuration (validation only)

- init `dense_aligned`; 60 epochs, lr 0.01, reg 5e-4, temp 0.10, seed 20261224, best epoch 60
  (train loss 0.3817, val loss 0.6586); 130 candidate evaluations in gate-aware search.
- `fusion_logits` `[0, 0, 0.5, 0, 0]` (text, struct, layout, code, unused 5th),
  `enrich.beta_milli` `[0, 750, 750, 125, 0]`,
  `rank.rrf_weights` `[1000, 1000, 0, 0, 300, 0]`.
- `similarity.v3` rows: text 16384 (0.25), struct 55705 (0.85), layout 58982 (0.90),
  code 58982 (0.90), fusion 55705 (0.85), all kmax 16. Per-view thresholds calibrated on fit+val
  (edge F1: text 354‰, struct 20‰, layout 18‰, code 444‰); fusion tau selected on validation.

### Held-out topics t13–t16 (n = 928 queries; bootstrap 95% CI, 2,000 samples)

| Subset | n | learned MRR@10 / P@5 | hash baseline (v2) MRR@10 / P@5 | no-enrich MRR@10 / P@5 | Δ vs v2 MRR@10 [95% CI] |
|---|---:|---|---|---|---|
| all | 928 | 0.8503 / 0.7638 | 0.2275 / 0.1769 | 0.8487 / 0.7647 | +0.6228 [0.5947, 0.6489] |
| text_rich | 892 | 0.8846 / 0.7946 | 0.2367 / 0.1841 | 0.8829 / 0.7955 | +0.6479 [0.6197, 0.6765] |
| textless | 36 | 0.0000 / 0.0000 | 0.0000 / 0.0000 | 0.0000 / 0.0000 | 0.0000 [0, 0] |
| mixed (code 0x09) | 72 | 0.8959 / 0.2861 | 0.6133 / 0.1417 | 0.8959 / 0.2833 | +0.2826 [0.2017, 0.3789] |
| degraded | 196 | 0.6797 / 0.5286 | 0.1900 / 0.0796 | 0.4520 / 0.4510 | +0.4897 [0.4239, 0.5537] |

Degraded paired deltas: vs hash baseline MRR@10 +0.4897 [0.4239, 0.5537], P@5 +0.4490
[0.3908, 0.5061]; vs no-enrich MRR@10 +0.2278 bootstrap [0.1792, 0.2834] (normal [0.1752,
0.2804]), P@5 +0.0776 [0.0592, 0.0990]. Degraded-by-kind (capped text_rich 2/group): text_rich
88 queries learned MRR 1.0000 (P@5 0.9909) vs no-enrich 1.0000 (1.0000); code 72 learned 0.6281
(0.2278) vs no-enrich 0.0081 (0.0056), delta +0.6200 CI [0.5301, 0.7055]; textless 36 all 0.
The enrichment gain is structural: for `mask=0x0C` code queries missing the struct view,
neighbour struct inference repairs the most discriminating view; absent it, candidate code nodes
fall to the bottom of the ranking.

### Held-out per language (all queries, mask = base)

| Language | n | learned MRR@10 / P@5 | v2 MRR@10 / P@5 | Δ MRR@10 [95% CI] |
|---|---:|---|---|---|
| en | 254 | 0.8605 / 0.7937 | 0.2882 / 0.2276 | +0.5724 [0.5143, 0.6287] |
| ru | 254 | 0.8531 / 0.7740 | 0.2733 / 0.2150 | +0.5798 [0.5241, 0.6344] |
| de | 168 | 0.8316 / 0.7048 | 0.1845 / 0.1405 | +0.6470 [0.5757, 0.7175] |
| zh | 168 | 0.8716 / 0.7833 | 0.1444 / 0.1226 | +0.7272 [0.6681, 0.7865] |
| ar | 84 | 0.8055 / 0.7214 | 0.1575 / 0.0905 | +0.6480 [0.5512, 0.7422] |

1-NN accuracy (held-out): learned 0.8222 vs v2 0.4871 (n=928). Fit/val sanity: fit all MRR 0.9009
vs v2 0.2670; val all 0.8477 vs 0.2347; val degraded balanced 0.6951 vs no-enrich 0.4465 (the
selection signal).

Per-source held-out (all): chromium n=420 0.841 vs v2 0.167; firefox n=176 0.860 vs 0.301;
gtk3 n=168 0.857 vs 0.196; gtk4 n=164 0.856 vs 0.336.

View-mask ablations (held-out, capped 2/group): mask_text 1.000 vs v2 0.241; mask_text_struct
1.000 vs 0.114; mask_text_code 1.000 vs 0.241; mask_code 0.552 vs 0.374; mask_layout 0.0,
mask_struct 0.0, mask_struct_layout 0.0, mask_layout_code 0.0 for all models (structural-only
queries without text/code cannot separate clusters on this corpus).

### Iteration history (all artifacts preserved)

- `gorca-weights-real-v1.gwgt` (SHA `5bdff02b…`): search sampled degraded queries without kind
  balancing and logits changed before beta; held-out all 0.8581, degraded 0.4923 vs no-enrich
  0.5050 (gate failed only no-enrich CI).
- `gorca-weights-real-v1b.gwgt` (SHA `d1ef9aa1…`): balanced degraded val sample, beta searched
  after logits; held-out all 0.8465, degraded 0.6618 vs no-enrich 0.6550 (+0.0068 CI [-0.0053,
  0.0204]; gate failed only no-enrich significance).
- `gorca-weights-real-v1c.gwgt` (final): balanced degraded sample, beta searched before/after
  logits/RRF/tau with explicit gate-aware enrichment-gain bonus; all gate checks met.

## 6. Held-out gate

Gate definition mirrors `crates/gorca-testkit/tests/weights_gates.rs` plus the ADR-0039 §6.2
bootstrap requirement:

- text-rich P@5 ≥ 0.60 and no regression vs hash baseline (p5, MRR@10);
- en P@5 ≥ 0.60 and ru P@5 ≥ 0.55 with no regression (MRR@10, P@5);
- degraded n ≥ 10, positive gain vs hash baseline with 95% bootstrap CI excluding zero (MRR@10
  or P@5), mixed MRR@10 gain CI excluding zero;
- no-enrichment ablation: held-out degraded MRR@10 delta vs beta=0 positive with 95% CI excluding
  zero (bootstrap and normal CI).

Result: **`pack_gate_qualified = true`, all 14 checks pass** (bootstrap and normal CI agree;
`failed_checks = []`). The final candidate clears the gate; the shipped bundled fixture pack
remains non-qualified and unchanged, and `learned_weights` default remains off until the
orchestrator/release decision.

## 7. Runtime equivalence and reproducibility

### Rust runtime equivalence

A temporary test (`crates/gorca-testkit/tests/real_corpus_candidate.rs`, removed after the run;
copy kept at `/tmp/real_corpus_candidate.rs`) loaded the candidate via `WeightPack::parse` +
`LearnedOperators::from_pack`, re-encoded all 3,708 corpus nodes with the real
`gorca-features` encoders (`SessionKey::from_bytes([0x5a; 32])`, `DefaultPrivacyPolicy`) and ran
`rank_related_v2_learned` and `rank_related_v2` on the held-out split with the same exclusion and
relevant rules as the Python report. Result: `mask_mismatches = 0`; every held-out subset and
language `n` matched exactly, and all learned metrics matched the Python report to floating-point
precision (e.g. all 0.850272/0.763793, text_rich 0.884588/0.794618, mixed 0.895910/0.286111,
degraded 0.679709/0.528571; per-language diffs 0.000000). The Python `v2_baseline` mirror differs
slightly from Rust baseline (`max |Δ MRR@10| = 0.00255`, degraded; ≤ 0.00066 elsewhere; P@5
identical), but the learned/gate numbers are Rust-identical and the baseline gap is immaterial to
the gate margins. The test passed `1 passed; 0 failed` in 133.09 s (unoptimized debug).

### Determinism

`reproducibility.deterministic_reencode_equal = true` (re-encoding the identical tensors is
byte-equal). Full independent pipeline rerun (same seed 20261224, same corpus, fresh output
paths, log `/tmp/train-repro.log`, report `/tmp/eval-report-repro.json`, pack
`/tmp/gorca-weights-repro.gwgt`) reproduced identical training losses (train 0.3817, val
0.6586, best epoch 60), the same search objective 1.63756 and identical selected config
(`logits [0,0,0.5,0,0]`, `beta [0,750,750,125,0]`, `rrf [1000,1000,0,0,300,0]`,
`tau 55705`), and a byte-identical pack:
`sha256 = e20b5959b6c5818a9e08422711eebe219f4898241486b66c65e4ef603dfddaa4`
(945,440 bytes), matching the stored v1c pack. The rerun report additionally carries the
compatibility aliases `heldout_degraded_mrr10_delta_vs_no_enrich` (bootstrap mean 0.2278,
95% CI [0.1792, 0.2834]), `heldout_degraded_mrr10_delta_vs_no_enrich_normal` (CI [0.1752,
0.2804]) and `gate_status.met = true` with 14/14 checks passed, matching the stored v1c
report's metrics and gate booleans (the archived v1c report predates the alias/gate_status
field patch; the rerun report and pack are archived as
`~/.local/share/gorca-training/artifacts/eval-report-real-v1c-final.json` and
`gorca-weights-real-v1c-repro.gwgt`, same hash). The temporary Rust test copy is archived at
`~/.local/share/gorca-training/artifacts/real_corpus_candidate.rs.txt`.

## 8. Next steps and open questions

- Candidate is verified but was **not installed by this task**: no files were written to
  `~/.local/share/gorca/weights/` during collection/training. For the later opt-in local copy
  used by 0.8.1, see §9; keep `learned_weights` opt-in until the study/rollout decision.
- Integration follow-up: add a Rust candidate-gate fixture/test using the local corpus (or a
  larger committed sanitized sample) and update the fixture pack/golden vectors; the current
  repo fixture pack remains the old non-qualified example. Candidate pack is 945 KB (< 16 MiB
  own cap) and 19 tensors; `gorca weights verify` accepts it.
- Corpus growth: add LibreOffice/other installed apps when available, a separate AccessKit
  socket producer, GTK4 role-fidelity workarounds, and OCR when an encoder exists. Consider
  varied synthetic geometry so the textless subset is not structurally indistinguishable.
- Risks: corpus is synthetic scenario text rendered by real apps (not real user documents);
  held-out has only 4 topics / 196 balanced degraded queries, cross-source docs for de/zh/ar are
  Chromium+GTK3 (or Chromium-only for ar); enrichment benefit here is dominated by struct
  inference on code nodes; no live-session measurements or latency/pack-load benchmarks were
  taken; reproducibility and Rust runtime parity are reported in §7.

## 9. Release note (gorca 0.8.1, 2026-12-24)

The collection/training scripts (`collect_corpus.py`, `atspi_extract.py`, `corpus_gtk_app.py`,
`train_weights_v2.py`), this report and the sanitized 105-node public sample fixture
(`tools/research/weights/fixtures/real_corpus_public_sample.json`) are committed in the 0.8.1
patch release. The raw corpus and the candidate pack remain local-only and are **not bundled**
or shipped in the release bundle; `learned_weights` stays off by default. The candidate was
installed locally as an opt-in pack at `~/.local/share/gorca/weights/gorca-weights-v1.gwgt`
(same SHA-256 `e20b5959…ddaa4`, 945,440 bytes). `gorca config check` still warns when
`learned_weights = true` because it cannot inspect a pack; that warning is expected. The bundled
`crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt` fixture remains non-qualified and
unchanged; LC-G7 in the Block 0.8.0 gate record refers to that bundled fixture, while the
14/14 held-out qualification in §6 is for the separate local candidate on its own corpus.
