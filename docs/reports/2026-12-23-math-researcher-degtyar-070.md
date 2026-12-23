# Degtyar backend dissertation: analysis, synthesis with the Nekrasov presentation model, and gorca 0.7/0.8 integration plan

Date: 2026-12-23. Author role: math-researcher. Status: advisory research report for the orchestrator
and owner; no repository code was changed and nothing was committed.

Sources:

- A. V. Degtyar, "Method of forming a multimodal vector space of an accessibility graph to support
  non-visual perception of information" (Russian), ITMO University, St Petersburg, 2026, supervisor
  D. I. Muromtsev, specialty 2.3.5. File
  `<offline>/dissertation/Диссертация Дегтярь изм. 11.pdf`, 107 PDF pages, 4 chapters, 20
  figures, 17 tables. Extracted to `/tmp/degtyar/diss.txt` for reading only; no raw text is kept in
  the repository. Page citations below are **PDF page numbers** (the title is PDF p. 1; printed
  numbering differs by one or two pages).
- Owner's model and its analysis: `docs/reports/2026-12-22-math-researcher-dissertation-060.md`
  (DISS-060), `docs/adr/0036-math-representation-preview.md` (ADR-0036, Accepted r1.2),
  `docs/user-guide/representation.md`, `docs/plan/checklists/representation.md`.
- Existing code verified on `main` at 0.6.0: `crates/gorca-represent`,
  `gorca-vector`, `gorca-features`, `gorca-graph`, `gorca-fuse`, `gorca-model`,
  `gorca-fact-api` / `crates/gorca-core/src/fact_runtime.rs`,
  `crates/gorca-core/src/representation/` and `crates/gorca-core/src/chooser/sources/`,
  `docs/status.md`, `docs/adr/0002-multimodal-perception-layer.md`, `docs/adr/0022-*`,
  `docs/adr/0024-*`, `docs/adr/0034-*`, `docs/adr/0035-*`, `docs/plan/phase-3.md`,
  `xtask/src/deps.rs`.

Tags: **[P]** proven (argument/reference); **[M]** measured earlier and cited; **[C]** computed in
this pass; **[H]** heuristic/proposal; **[U]** unverified.

---

## 0. Answer in one page

- **What Degtyar's work is.** A **backend representation method** for a collection of multimodal
  documents: four modality-specific frozen encoders (text, image, code/formula, OCR), learned
  projections into a common 512-d space, **masked fusion** of the available modalities, a
  **cosine-similarity graph** over document embeddings, and a **modality-separated graph-attention
  enrichment** step that estimates a missing modality from neighbours; plus an asymmetric
  full-index / degraded-target setting, a hierarchical navigation scheme (Louvain → 5×5 SOM →
  local edge walk), an information-theoretic interpretation, and retrieval/classification
  experiments on 2,864 arXiv-CS papers (PDF pp. 26–27, 31–47, 48–61, 62–91). It is a genuine
  **representation/index/query backend**: knowledge representation of heterogeneous objects,
  embedding space, modality-missing fusion, similarity graph construction, neighbour-based
  retrieval/classification, and ranking/navigation metrics. It contains **no** interface-level
  requirement/coverage model, no output-channel selection, no speech/braille presentation model.
- **Fit with the owner's model.** The two dissertations are almost exactly complementary:
  Nekrasov = **frontend truth/presentation layer** (typed weighted UI/ontology graph `G=<V,E,W,S>`,
  per-element requirement `r(v)`, user/context availability `u(p),k(c)`, coverage `φ`, edge
  accessibility `ψ`, presentable layer, exact small-set channel optimisation, task metric `D(A)`);
  Degtyar = **backend content layer** (multimodal views, availability mask `μ_v`, common vector
  space, masked fusion, similarity graph, neighbour modality compensation, hierarchy and IR
  metrics). Shared substrate: a typed weighted graph whose nodes carry a channel/modality vector
  and whose edges carry weights; both use cosine/threshold/thresholded accessibility. They are
  **not** the same object level and must not be collapsed into one scalar.
- **Decisive mathematical distinction [P].** Degtyar's masked softmax **renormalises over the
  available modalities** (weights sum to 1 always); the owner's corrected `φ` **normalises over all
  required channels** (fixed denominator, missing requirements reduce `φ`). Treating a renormalised
  fusion weight or fused cosine as coverage would recreate the exact Eq. (4) defect corrected in
  ADR-0036. Keep `φ`/`ψ` exact and untouched; use Degtyar fusion only to build a usable content
  embedding and similarity/ranking.
- **Other verified defects/edge cases [C].** (1) The masked softmax with `(μ-1)·10^9` on an
  all-zero mask returns **uniform weights over all modalities in f32** (`0.25` each) and the
  original softmax weights in f64 — the result is precision-dependent, not zero/undefined; explicit
  masking is required (p. 38–39). (2) Eq. (3.1) does not state `i≠j`, nor how a neighbour lacking
  modality `m` enters the per-modality attention (code coverage is only 65 %, p. 64), and leaves
  top-k directedness/symmetrisation unspecified (pp. 48–51). (3) The self-similarity graph could
  otherwise select a node itself (cos 1) and, under the asymmetric setup, copy its own stored
  missing modality. (4) The threshold `τ=0.6` is encoder/data-specific: on the gorca 0.6
  `HashNgramV1` 60-block corpus [C] pairwise cosine max is 0.6086, p99 0.4453, mean 0.0749, and
  `τ=0.6` yields **1 edge and 58 isolated nodes** (τ=0.5: 7 edges; τ=0.4: 32; τ=0.3: 96). It must
  be calibrated per encoder/view, never copied. (5) The Markov bound (Thm 2) is valid for
  `1-cos`, but the nearest-neighbour-flip conclusion needs a margin: two candidates at +0.20 and
  −0.21 rad from the query switch at a query rotation of −0.005 rad (cosine-distance change
  ≈1.25e-5) [C]. (6) Parameter counts implied by the stated architecture are ≈1.97M projection +
  ≈1.05M attention, not the ≈2.1M/≈1.3M in Table 4.9 [C]; hardware, code URL, raw data and model
  licences are not given [U]. (7) The text-drop evaluation uses neighbours selected from the
  **full** embedding including the dropped modality (the thesis acknowledges this on p. 95); it
  validates an asymmetric full-index/degraded-query scenario, not live nodes that never possessed
  the modality. For gorca live accessibility gaps this cannot be treated as recovery of truth.
- **Smallest shippable first slice (proposal).** **0.7a + 0.7b** of release **0.7.0 "Backend model
  unification + modality-aware Related"**: pure `gorca-backend` math + deterministic `Layout`/`Code`
  views + masked block-fusion + content similarity graph + 1-step neighbour enrichment + Degtyar
  metrics/label-leak reference (Python + Rust goldens), then the same behind schema 11
  `[experimental] semantic_graph = false` in the existing representation worker, upgrading
  `browse.related` and adding content-view counts to `info.coverage` ×2; no new ML model, no
  network, no persistence, no default bindings, off by default; normal reading/speech/braille is
  byte-identical when off. 0.7c adds the separately scored semantic alternative for `Uncovered`
  nodes (the item deferred by ADR-0036 r1.1) and grouped Related; 0.7d docs/evidence. Estimate
  ≈9–12 agent-slices; minimum 0.7a+0.7b ≈6–8. **0.8.0 "Vector/semantic backend (model-ready)"**
  is conditional on owner approval of model weights/licences/RAM/disk and ADR-0002 sidecar:
  offline calibration/training reference, optional local encoder sidecar, fixed learned
  projection/modality-separated attention weight packs, OCR/image/description views via facts, and
  hierarchy/gist/evaluation. All Degtyar math — including loss terms, label-leak diagnostics and
  Theorem checks — is implemented as deterministic reference/eval/tests; only the model-free,
  deterministic, privacy-safe subset runs in the daemon by default.

---

## 1. Structured summary of Degtyar's dissertation

### 1.1 Bibliographic facts and relation to the owner's work

- Title and venue: see header; supervisor D. I. Muromtsev; 4 chapters, conclusion, 73 references,
  two appendices (title p. 1; TOC pp. 2–4; structure pp. 15–16; Appendix B pp. 106–107).
- Co-authored works with the owner appear in the reference list and Appendix B: [64] Nekrasov,
  Degtyar, Markina, Gosudarev, Zhukov (2026); [65] Russian review of multimodal interfaces/UX for
  blind users (2026); [66] Degtyar's conference paper; [67] Vasiliev, Degtyar, Markina, Nekrasov
  (2026); Appendix B lists 9 works including joint papers on Kohonen SOM multimodal presentation
  (2025), semantic-field transformation (2025), homogeneous computing environments (2026), neural
  interpolation (2026), group point representations (2025), and an assistive computer-vision
  prototype (2026) (pp. 102, 106–107). The owner's "group point representations" [63] are cited at
  p. 20–21 and **explicitly not used** ("in the work it is not applied", p. 21). There is therefore
  a shared conceptual lineage but **no dependency of Degtyar's method on the Nekrasov
  accessibility-graph formulas**.
- Terminology collision to resolve in gorca: both dissertations call their object
  "accessibility graph" (`граф доступности`). For Nekrasov it is a typed semantic graph of
  interface/ontology elements with an accessibility layer `S=<M,P,C,φ>`; for Degtyar it is a
  collection graph `G=(V,E,M,U)` of documents with availability masks `μ_v` and embeddings `U`
  (p. 27). In this report they are called **presentation/UI graph** and **content similarity
  graph** respectively.

### 1.2 Problem statement and formal model (pp. 26–28, 31–43)

**Problem.** Given a collection of multimodal documents, each with a subset of modalities from
`M = {text, image, code/formula, OCR}`, map them to one vector space so that semantic proximity
and retrieval still work when one or more modalities are missing **at the target/query object**
(asymmetric scenario: index built once with full modalities, query/object degraded). Accessibility
motivation: for blind users the visual modalities are unavailable; for dyslexia with TTS, the text
modality is unavailable; without a formula renderer, code disappears; a screen-reader program has
text only (p. 7, p. 25–28, Fig. 1.2 p. 28). The thesis formally equates **user perceptual
limitation with modality dropout** (pp. 25–26) and models five availability profiles (Table 4.3
p. 68: full; blind = text+code; dyslexia = image+code+OCR; no formulas = text+image+OCR; screen
reader = text only).

**Definition 1 (accessibility graph, p. 27).** `G = (V, E, M, U)` where `V` are document nodes,
`M` the four modalities, `U = {u_v ∈ R^512}` node embeddings, `E` edges. Each node has an
availability mask `μ_v ∈ {0,1}^4`. Edges are formed by cosine threshold `τ` on embeddings with a
`k_max` nearest-neighbour cap; during training edges between nodes of the same topic/branch group
are excluded to prevent label leakage. The main metric is **1-NN accuracy** on test nodes over the
training set, plus IR metrics (mAP, MRR, nDCG@K, Recall@K, Precision@K).

**Per-modality encoding and projection (pp. 32–37).** A document has up to four modalities, each
encoded by a frozen pretrained encoder (Table 2.1 p. 33):

| Channel | Final encoder | Native dim | Output dim |
|---|---|---:|---:|
| text | Qwen3-Embedding-0.6B (+ Matryoshka truncation) | 1024 | 512 |
| image | SigLIP 2 Large vision | 1024 | 512 |
| code / formulas | Nomic CodeRankEmbed (LaTeX formulas treated as code) | 768 | 512 |
| OCR | SigLIP 2 Large text | 1024 | 512 |

Each modality vector `x_m` is projected into `R^512` by its own trainable block
(Eq. 2.1, p. 37):

```
h_m = LayerNorm(GELU(W_m x_m + b_m)),   h_m ∈ R^512,   m ∈ M.
```

Encoder weights are frozen; blocks/projections and graph-attention layers are trained. Early
prototype encoder choices (SBERT, CLIP ViT-B/32, CodeBERT) and their reasons for replacement are
documented in Table 2.2 pp. 34–36.

**Masked fusion (Eq. 2.2, pp. 38–40).** With learnable modality logits `l ∈ R^4` and node mask
`μ_v ∈ {0,1}^4`:

```
l'_m = l_m + (μ_m - 1) · 10^9,
w = softmax(l'),
u_v = Σ_m w_m h_m.
```

In the intended limit, absent modalities get weight 0 and remaining weights renormalise to 1;
`u_v` is a convex combination of the available modal vectors, invariant to absent-modality logits
(Thm 1, p. 44). Figure 2.3 p. 40 illustrates reweighting.

**Masked consistency loss (Eq. 2.3, p. 40).** For each node, compute the full representation
`u_v^full` (all available modalities) and a random-mask representation `u_v^mask`:

```
L_mask = E_v[ 1 - cos(u_v^full, u_v^mask) ].
```

**Joint loss and training protocol (Eq. 2.4, p. 41–42).**

```
L = 1.0 · L_cls + 0.5 · L_mask + 0.3 · L_con,
```

where `L_cls` is 10-class cross-entropy over CSO taxonomy branches, `L_mask` is Eq. 2.3, and
`L_con` is InfoNCE with same-CSO-topic pairs as positives. AdamW, lr `1e-3`, weight decay `1e-4`,
cosine schedule, batch 64; two stages: 200 epochs base projection/fusion, then 150 epochs graph
enrichment with projections frozen; 5 random seeds, seed 42; 60/20/20 inductive split
(1718/573/573) (pp. 42, 66). Weights `(1.0, 0.5, 0.3)` were selected empirically; Table 4.12
(p. 85) shows all loss variants within ±0.005 on the full dataset, so the components act mostly as
regularisers/universality safeguards on this text-centric dataset.

**Content similarity graph (Eq. 3.1, pp. 48–49).**

```
E = { (i, j) : cos(u_i, u_j) ≥ τ,  j ∈ top-k_max(i),  branch(i) ≠ branch(j) }
```

Final values `τ = 0.6`, `k_max = 50`; branch condition only during training/evaluation of the
supervised taxonomy; the final graph uses only semantic-similarity edges, no CSO edges. `τ` chosen
because of high-dimensional concentration of cosine (Thm 5, p. 58) and grid search (Table 4.7
pp. 75–77: τ 0.50→0.781, 0.55→0.788, 0.60→0.793, 0.65→0.785, 0.70→0.772; k 25→0.787, 50→0.793,
100→0.792 at text-drop).

**Modality-separated graph attention (Eqs. 3.2–3.3, pp. 50–56).** For target `v` and neighbour
`n`, with a separate attention matrix `W_m`, vector `a_m` and LeakyReLU:

```
α_{v,n,m} = softmax_n( LeakyReLU( a_m^T [ W_m u_v || W_m e_{n,m} ] ) )      (3.2)
u_v^aug  = u_v + Σ_m β_m Σ_{n∈N(v)} α_{v,n,m} (W_m e_{n,m})                (3.3)
```

`e_{n,m}` is the neighbour's modality-`m` representation; `β_m` are learnable modality importance
coefficients (learned ≈0.271 text, others near 0.25; fusion weights ≈0.284 text, pp. 81–82). One
message-passing step only, residual connection; contrast with GAT (single head) and R-GCN/HGT
(matrices split by edge/node type, not by modality) (pp. 50–53). The author explicitly notes
(p. 55–56) that `W_m` is currently applied to the full target representation `u_v`, while
separation comes from the neighbour modality components; this is an architectural limitation, not
fully per-modality target processing. The geometry argument (Thm 3) assumes approximate
separability of modality image manifolds and is stated as an analysis, not a strict theorem
(p. 55).

**Theory (pp. 43–46, 54–58).**

- **Thm 1 (p. 44):** masked softmax weights are non-negative, zero on absent modalities, sum to 1
  over available modalities; `u_v` lies in their convex hull and is independent of absent logits.
  This is a direct softmax property.
- **Thm 2 (p. 45):** if `L_mask = E[1−cos(u_full,u_mask)] = ε`, then mean cosine distance is `ε`
  and by Markov's inequality `P(1−cos > δ) ≤ ε/δ` for any `δ∈(0,1]`. The further claim that this
  bounds the fraction of nodes whose nearest neighbour changes is heuristic, not a theorem (no
  margin assumption; see §2.3).
- **Thm 3 (pp. 54–56):** geometric argument that modality-specific matrices can selectively add
  the missing modality's component from neighbours; explicitly a non-strict analysis under
  approximate separability, with the implementation caveat above.
- **Thm 4 (pp. 56–58):** compensation gain without neighbours is bounded by a monotone nondecreasing
  `g(I(X_D; Y | X_S))` with `g(0)=0`; `g` is unspecified, so this is an interpretative
  information-theoretic bound, not a quantitative formula; graph neighbours may exceed it because
  they carry information beyond the target's available modalities (acknowledged p. 57).
- **Thm 5 (p. 58):** independent random directions in `R^d` have cosine mean 0, variance `O(1/d)`,
  sub-Gaussian tails; justifies existence of a similarity threshold. Verified numerically for
  isotropic `d=512`: std 0.04417 vs `1/√512=0.04419` [C]; real embeddings are anisotropic, so
  `τ=0.6` is dataset-specific.
- **Capacity bound (Eq. 2.6, p. 46):** `R(f) − R̂(f) = O(√(C(F)/n))` standard statistical-learning
  intuition with frozen encoders lowering capacity; `C(F)` unspecified.

**Hierarchical navigation (pp. 53–54, 60–62).** Macro: Louvain community detection on the graph
(communities said to approximate upper taxonomy branches); micro: 5×5 SOM inside a community for
fine thematic structure; local: walk edges by descending cosine similarity and relation priority.
No algorithm parameters, seeds, SOM input/initialisation or validation of cluster-to-taxonomy
correspondence are reported.

**Computational complexity (pp. 59–60, Table 4.9 pp. 82–83).** Encoding one-time and cached (≈40 MB
for the dataset); projection/fusion epoch `O(N·M·d²)`; naive graph construction `O(N²·d)` (seconds
for `N≈2.9k`; ANN `O(N log N·d)` suggested for larger collections); graph-attention epoch
`O(|E|·M·d) = O(N·k·M·d)` with edge projections/precomputation; memory `O(N·M·d)` node
representations plus `O(M·d²)` attention matrices; trainable parameters ≈2.1M (projection/fusion)
and ≈1.3M (attention). Hardware, wall-clock per component, inference latency and model memory are
not reported [U].

### 1.3 Experiments and results (pp. 62–91)

**Dataset (pp. 62–66).** arXiv-CS: 2,902 metadata records collected, 2,864 usable PDFs (98.7 %),
10 CSO top branches, 3 topics each (30 topics); split 60/20/20 (1718/573/573), seed 42. Coverage:
text, image, OCR 100 %; code/formulas 65 % (Table 4.3, Fig. 4.3 pp. 64–66). Encoders frozen;
cached representations ≈40 MB.

**Main results (Table 4.4 p. 69; profiles pp. 70–73).** 1-NN accuracy (5 seeds, mean ± SD):

| Method | Full modalities | Text dropped (dyslexia) |
|---|---:|---:|
| Text-only basis (Qwen3) | 0.752 | inoperable |
| Naive concatenation | 0.642 ± 0.020 | ≈0.10 (collapse) |
| Mean modalities + GAT | 0.825 ± 0.009 | 0.498 ± 0.024 |
| Proposed, base (no graph) | 0.814 ± 0.008 | 0.560 ± 0.026 |
| Proposed, with enrichment | 0.818 ± 0.011 | 0.790 ± 0.014 |

Full mode: proposed vs mean+GAT `p=0.72` (statistically indistinguishable); vs text-only +0.066
(`p=0.001`). Text dropped: +0.230 over base, +0.292 over mean+GAT (95 % bootstrap CI excludes 0,
combined `p<0.0001`). Profiles blind (text+code) and screen-reader (text) are high (0.808–0.843)
with small enrichment gains (+0.016 `p=0.023`; +0.014 `p=0.037`); no-formula profile mild; the text
drop is the dominant effect. Structural graph-only embeddings (Table 4.5 p. 72): TransE 0.512,
DistMult 0.489, ComplEx 0.534, node2vec 0.618 vs proposed 0.818. Branch-wise text-drop gains
(Fig. 4.6 p. 73): Internet +0.320, Robotics +0.282, Computer Networks +0.272, Hardware +0.271,
Computer Vision +0.140, Software Engineering +0.113.

**Ablations (Table 4.6 p. 74–75, text dropped).** Full 0.790 ± 0.014; fix β_m=0.25 0.789
(−0.001 ns); remove `L_con` 0.788 (−0.002 ns); remove `L_mask` 0.771 (−0.019); remove graph 0.560
(−0.230); single-head attention (mean+GAT) 0.498 (−0.292, worse than no graph). Configuration
sensitivity (Table 4.12 p. 85, 3 seeds): baseline 0.817 full / 0.795 text-drop; `L_cls` only
0.825/0.797; `L_cls+L_mask` 0.825/0.793; `L_cls+L_con` 0.822/0.800; β fixed 0.821/0.798. Conclusion:
modality separation is decisive; loss components/β are robustness/universality elements, not
independent novelty on this dataset.

**Label-leak diagnostics (Table 4.8 p. 77–78, smaller text-only prototype + standard GAT).**
Semantic edges, no topic edges, inductive: 0.892 ± 0.011; add topic edges, inductive: 0.899 ±
0.014; add topic edges, transductive: 0.935 ± 0.011; only topic edges, transductive: 1.000 ±
0.000. Topic edges + transductive inflate 4–11 pp; topic edges alone inductive +0.7 pp;
transductive +3.6–4.3 pp. Final graph therefore excludes taxonomy edges; CSO remains only in the
weak contrastive loss and evaluation labels.

**Additional experiments (pp. 78–86).**

- Cross-modal retrieval F1 (10-candidate window): 0.38 → 0.49 (p. 79).
- Stress test with Gaussian noise `σ_text` from 0 to 2.0 in the blind profile: enrichment gain grows
  monotonically +0.016 → +0.199 (pp. 79–80).
- Recovery of dropped text (branch accuracy 0.504→0.758, +50.4 %; topic 0.303→0.534, +76.2 %;
  cosine to true text representation 0.384→0.447, +16.3 %, measured Qwen3-based without CSO, p. 80;
  Appendix A pp. 104–105 gives illustrative nodes with cos 0.88–0.94, explicitly not an average).
- Thematic coherence: diversity@10 in blind profile 2.45→2.06 (p. 81).
- Learned β_m/fusion weights near uniform 0.25, text slightly larger (pp. 81–82).
- IR metrics text dropped (Tables 4.10–4.11 p. 84): branch level mAP 0.377→0.590 (+56.6 %), MRR
  0.600→0.805 (+34.2 %), nDCG@10 0.484→0.744 (+53.7 %), nDCG@20 0.475→0.737 (+55.3 %), Recall@20
  0.041→0.064 (+57.1 %), P@10 0.479→0.740 (+54.6 %); topic level mAP 0.239→0.446 (+86.9 %), MRR
  0.411→0.624 (+52.1 %), nDCG@10 0.280→0.515 (+84.2 %), nDCG@20 0.269→0.501 (+86.3 %), Recall@20
  0.067→0.128 (+90.0 %), P@10 0.274→0.510 (+86.2 %).
- Implementation recommendations (pp. 86–88): asymmetric index-full/query-degraded is the main
  production mode; keep encoders frozen and cache embeddings; graph parameters τ=0.6, k_max=50;
  exclude same-category edges; use induced split; graph construction linear in N for enrichment;
  ANN for large collections; for assistive use pass recovered representation to search/navigation
  and navigate hierarchically. Limitations (pp. 94–96): one text-centric dataset; 65 % code
  coverage; no end-to-end fine-tuning comparison; no user study; CSO labels used in training;
  English-only; no direct comparison with SMIL/ShaSpec/M3Care/MMGCN/GTP-4o/Malitesta; asymmetric
  scenario not separately ablated; **neighbours selected by full representation including dropped
  modality**, so rebuilding graph from degraded representation needs a separate protocol.

### 1.4 What is genuinely backend vs demo-specific

**Genuinely backend / reusable architecture:**
1. Multimodal node model with per-node **availability mask `μ_v`** and per-view embedding vectors;
   common space + per-view projection blocks (concept; encoder identities are replaceable).
2. **Masked fusion** over available views (convex combination; explicit missing-modality handling).
3. **Availability-robust training objective** (`L_mask` consistency; optional contrastive/class
   terms) and trainable small projection/enrichment parameters over frozen encoders.
4. **Content similarity graph** built on embeddings with cosine threshold, top-k degree cap,
   inductive split and label-leak diagnostic; edge embeddings stored as CSR.
5. **Modality-separated message passing** (one-step residual; modality-specific matrices) and the
   asymmetric full-index/degraded-query formulation.
6. **Retrieval/navigation evaluation suite**: 1-NN, mAP/MRR/nDCG/Recall/Precision, cross-modal
   retrieval, recovery cosine, diversity@K; plus label-leak protocol.
7. **Information-theoretic and high-dimensional analytic tools** (conditional MI interpretation,
   cosine concentration, Markov bound) as guidance, with caveats.
8. **Hierarchical navigation concept** (community macro-level → fine map → local edge walk).

**Demo-specific / non-transferable as-is:**
- arXiv-CS corpus, CSO taxonomy branches/topics, 10-class/30-topic labels, English text,
  60/20/20 split and seed; all reported 1-NN/IR numbers; exact hyperparameters (200/150 epochs,
  AdamW, weights 1.0/0.5/0.3, 5 seeds); branch names and gains.
- Specific encoders Qwen3-Embedding-0.6B, SigLIP 2 Large, Nomic CodeRankEmbed (huge, not
  distributed with gorca, no licences/model sizes/latency reported), 512-d dimension and 40 MB
  cache; PyTorch/Python research stack.
- Scientific-document modality set and pixel/OCR extraction pipeline; arXiv PDF parsing, TeX
  regex, EasyOCR; image rendering of first pages.
- Learned logits/β/W/a checkpoints (not provided; trained on CSO labels); `branch(i)≠branch(j)`
  edge exclusion (requires labels); 5×5 SOM/Louvain parameters (unspecified); textual
  figures/tables; no user study.
- The specific claim of "recovering the missing channel" via full-index neighbours under the
  asymmetric protocol; it is not evidence of reconstructing truly absent live content.

---

## 2. Comparison and mathematical synthesis with the Nekrasov model

### 2.1 Concept-by-concept mapping

| Concept | Nekrasov (frontend) | Degtyar (backend) | Relationship / gorca unification |
|---|---|---|---|
| Graph | UI/ontology graph `G=<V,E,W,S>`, ontology TBox/ABox, 8+ typed relations, weights `W∈(0,1]` | Collection graph `G=(V,E,M,U)`, documents nodes, single semantic similarity edge family | Unified **layered graph**: UI graph `E_ui` (GV-3; unchanged) + content similarity graph `E_sim` (new overlay); shared node index/identity; edges never merged without provenance |
| Node attributes | requirement `r(v)∈[0,1]^3` (visual/auditory/tactile), role/class, thresholds | modality vectors `h_{v,m}∈R^{D_m}`, availability mask `μ_v∈{0,1}^4`, fused `u_v∈R^512` | Both attach a per-channel vector to a node; `r` = output/requirement law, `μ`/`h` = content/representation law; keep both, connect through a versioned table `T: modalities→output channels` |
| User/context | `u(p)∈[0,1]^3` channel preservation, `k(c)∈[0,1]^3` context | binary `μ_v` per node; user limitation modelled as dropout at target; full index | Factorized availability `a_{v,m}=μ_{v,m}·u_in,m(p)·k_in,m(c)` (content × user × context); owner's output `u_out,k_out` separate; do not identify masks |
| Coverage/accessibility | exact fixed-denominator `φ(v)=Σ r_m u_m k_m / Σ r_m`, `ψ=W·min(φ_i,φ_j)`, presentable layer, exact small-set `M*` | masked fusion renormalises weights over available views; neighbour enrichment provides usable surrogate vector; no truth coverage scalar | **Dual but distinct**: frontend penalises missing requirements (denominator all channels), backend keeps representation usable (denominator available views). Never substitute fused/softmax weights for `φ`; never use inferred view to change `φ` |
| Edge accessibility | `ψ` with kind prior `W` and transparent structural endpoints; alternative path ≤2 hops to Covered target | cosine similarity `cos(u_i,u_j)≥τ`, top-k degree; similarity is both edge criterion and weight | Two edge families: `E_ui` keeps exact `W,ψ`; `E_sim` has `cos_q16`, graph weight, view mask; optional separately scored semantic alternative (new score, not `ψ`) |
| Retrieval/ranking | `browse.related` current RRF over text/structure cosine + ≤2-hop graph proximity; coverage lists | cosine kNN / graph enrichment / 1-NN / IR metrics; hierarchical navigation | Backend supplies content embeddings, fused similarity, neighbour views and hierarchy; frontend chooser/JumpTo/PresIr unchanged; scores discrete/graded, never spoken |
| Optimization/objective | exact `M*` subset diagnostic, mean-normalised `F(M)=mean φ−λ|M|`, A1/A2 exact | training loss `L=1.0L_cls+0.5L_mask+0.3L_con`; graph threshold/k_max; attention/β | Separate layers: frontend diagnostic exact and advisory only; backend loss/weights trained offline (if ever) and shipped as versioned data; evaluation combined `D(A)` + IR/recovery metrics |
| Hierarchy | ontology `is-a`, transitive relations (`contains`, `precedes`), 8×8 SOM on user/context (not reproducible) | Louvain communities → 5×5 SOM → local cosine/priority edge walk | Use UI/document structural hierarchy first (headings/sections/landmarks); deterministic community grouping only as fallback/eval; SOM/MapSurface gated by PM-11 |
| Empirical metrics | ILT/IRS/FASR/SCI/MRE/NASA-TLX, `D(A)` user study | 1-NN accuracy, mAP/MRR/nDCG/Recall/P@K, cross-modal F1, recovery cosine, diversity@K | Combine in offline evaluation harness; no direct target transfer; user study needed for default-on |
| Privacy/determinism | exact integer field math; redaction X-1..X-11; no raw text in field; session keys | pretrained encoders on PDFs; cached embeddings; large model; no privacy model in thesis | gorca keeps eligibility-before-key, RAM-only, local-only, deterministic fallback; Degtyar encoders only optional local sidecar later; no raw text/persistence |

### 2.2 Shared formal core and what can be unified

**A unified layered schema (proposal [H]).** Keep the existing ADR-0036 `GraphSnapshot` and
`FieldSnapshot` bit-for-bit for UI graph and coverage. Add a derived **content backend overlay**
for the same node indices:

```
Content modality set   M = {Text, Structure, Layout, Code, Ocr}   (append-only)
Output channel set     C = {Speech, Braille, Layout}               (thesis mapping: auditory, tactile, visual)
Node v:
  UI record            NodeFeatures (GV-2), role/flags/depth/bounds, redacted/unknown
  availability mask    μ_v ∈ {0,1}^M
  per-view vectors     h_{v,m} ∈ R^{D_m}, unit norm, when μ_{v,m}=1
  fused vector         q_v = ⊕_{m: μ=1} (√w_{v,m} · h_{v,m}),  Σ_{m:μ=1} w_{v,m}=1
  requirement vector   r(v) ∈ [0,1]^C  (req.v1 unchanged in 0.7)
Edges:
  UI edges             (from,to,kind∈EdgeKind,W_milli,ψ_q16)  — ADR-0036 unchanged
  similarity edges     (from,to,cos_q16,weight_milli,view_mask) where i≠j, cos≥τ, j∈top-k(i)
Overlay-only:
  semantic alternative separately scored candidate for Uncovered/Partial (not ψ)
  enrichment provenance  per-node flag "neighbour view used for ranking only".
```

**Why block-fusion is a faithful model-free special case of Eq. (2.1).** In Degtyar, each view is
projected to `R^512` by a learned `W_m`. In 0.7, without a trained model, choose a fixed
**block-diagonal projection** `P_m`: map each view into its own block of a common dimension
`D = Σ D_m` (existing text 256 + structure 64 + layout 64 + code 64 = 448 ≤ 512, optional padding),
with weights `w_{v,m}` per-mille from a versioned table (or uniform over available views). With
unit view vectors and `q_v = [√w_{v,m} h_{v,m}]_m`, we have `||q_v||=1` and

```
cos(q_i, q_j) = Σ_m √(w_{i,m} w_{j,m}) · cos(h_{i,m}, h_{j,m}),
```

which is a positive-semidefinite weighted product of per-view chordal similarities (the same
early-fusion geometry noted in the earlier vision report P2). It is a convex/masked combination
conceptually matching Eq. (2.2), has no cross-view contamination, and requires no learned weights.
When a view is absent its weight is 0 and its block is zero; an all-zero mask yields `None`, never
a uniform average. In 0.8, learned `W_m` (Eq. 2.1) can replace `P_m` behind the same interface.

**Proposition A — renormalisation is not coverage [P].** Let `r_m≥0`, `R_C=Σ_{m∈C} r_m`,
`u=k=1`, and let `M` be the available channels (`μ_m=1`). The corrected Nekrasov coverage is

```
φ(M) = Σ_{m∈M} r_m / R_C = 1 − Σ_{m∉M} r_m / R_C,
```

whereas any non-empty masked softmax fusion satisfies `Σ_{m∈M} w_m = 1` regardless of missing
modalities. Thus `1−φ` is the missing requirement mass; fusion weights carry no such penalty. If
`φ` were computed with a sum over `M` in the denominator (printed Eq. (4)), it would equal 1 for
every nonempty `M`, recreating the ADR-0036 defect. **Consequence:** backend fusion/enrichment
never feeds `req/φ/ψ/status`; only a verified change in present content (e.g. an eligible OCR or
description fact) may later update a versioned requirement table, with calibration and tests.

**Proposition B — availability factorization [P/H].** Define effective content availability at a
node/user/context as `a_{v,m}(p,c) = μ_{v,m} · u_in,m(p) · k_in,m(c)`. The owner's `u_out,c(p)` and
`k_out,c(c)` act on output channels, with a versioned crosswalk table `T_{c,m}` (heuristic):

| Content view m | Primary output channel | Secondary | Note |
|---|---|---|---|
| Text | Speech | Braille | name/description/eligible leaf text |
| Code / Math | Braille | Speech | exact operators/notation strongly favours braille |
| Layout (visual/geometry) | Layout (unserved) | — | residual visual/spatial requirement; no output capability in 0.6/0.7 |
| OCR | Speech | Braille | only when verified OCR text facts exist (future) |
| Structure | navigation/orientation | Braille outline | role/depth/children/flags, not direct content |

In 0.7 this table is **diagnostic/backend only**; `req.v1` and `φ` stay unchanged. `req.v2` may
later refine requirement priors using verified views (not inferred views), as a separately
calibrated version with golden regressions.

**Proposition C — corrected masked fusion [P/H].** Replace the thesis's finite `-1e9` shift with an
explicit mask:

```
if μ=0: return None
w_m = exp(l_m) / Σ_{j:μ_j=1} exp(l_j)   for μ_m=1, else 0
u_v = Σ_m w_m h_m
```

This preserves Thm 1's convex-hull/non-negativity/sum-1/invariance properties without numeric
pathologies. In 0.7 the logits are a versioned per-mille prior table (or uniform over available
views), so fusion is deterministic and exact in integer weights with f32 accumulation in fixed
view order. Empty mask, missing view vector, non-finite or mismatched dimensions fail closed.

**Content similarity graph and weights.** For unit fused vectors, compute cosine in the canonical
`gorca-vector` fixed scalar order, quantize to `Q16` (`cos_q16 = round_half_up(cos·65535)`) for
threshold/tie/ordering determinism. The graph condition should explicitly exclude `i=j`, define
top-k tie-breaking `(cos_q16 desc, node_index asc)`, and choose a symmetrisation rule. The thesis
writes directed `j ∈ top-k(i)`; for message passing use directed out-neighbours (bounded out-degree
≤ k), while for community grouping use symmetric union (or mutual top-k) and document the
asymmetry. Edge weight from similarity can be `w_sim_milli = clamp(round_half_up(max(cos,0)·1000),
1,1000)`; if an edge is exposed in a navigation overlay it has its own kind/score, never `ψ`.

**Proposition D — threshold calibration [C/P].** For isotropic unit vectors in `R^d`, random-pair
cosine has mean 0 and std `≈1/√d` (d=512: 0.04417 [C]); `τ=0.6` is ≈13.6σ and would produce almost
no random edges, yet real embeddings/encoders have anisotropy/topical bias. On the actual 0.6
`HashNgramV1` corpus (60 blocks, D=256, same HMAC session key, exact Python replica [C]):

| statistic | value |
|---|---:|
| min / mean / max pairwise cosine | −0.1925 / 0.0749 / 0.6086 |
| std; p95 / p99 / p99.9 | 0.1180; 0.3077 / 0.4453 / 0.5440 |
| same-language vs cross-language mean | 0.1496 vs 0.0026 |
| edges at τ=0.2 / 0.3 / 0.4 / 0.5 / 0.6 (k unlimited, 60 blocks) | 235 / 96 / 32 / 7 / **1** |
| isolated nodes at τ=0.6 | 58 of 60 |
| mean top-1 / top-5 / top-10 cosine | 0.4288 / 0.3264 / 0.2638 |

Therefore `similarity.v1` must make `τ` a **per-encoder/per-view calibrated parameter** (default
chosen from a labelled fixture; or adaptive top-k / relative-margin rule with deterministic
tie-break), and expose it in the versioned `ContentGraphParams`; copying `τ=0.6` would produce an
almost empty graph for 0.6 hashed vectors. Conversely, dense edge sets at low τ create hubs; keep
`k_max` and calibrate density/degrees in evaluation.

**Proposition E — deterministic neighbour enrichment [H/P].** Implement the thesis operator as:

```
N_m(v) = { n ∈ N(v) : n ≠ v, μ_{n,m}=1, w_{nm} > 0 }
α_{v,n,m} = normalize_over_n( cos_q16(q_v, q_n) )        (or uniform; sum over N_m(v)=1)
h_hat_{v,m} = Σ_{n∈N_m(v)} α_{v,n,m} h_{n,m}
q_v^aug = unit( q_v + Σ_m β_m h_hat_{v,m} )              (β_m per-mille table; residual)
```

This is the closed-form special case of Eqs. (3.2)–(3.3) with `W_m=I`, cosine attention instead of
learned `a_m`, and optional `β_m`; if `N_m(v)=∅` or `β_m=0`, term is 0. It preserves residual/soft
degradation: when `β=0` or no neighbours, `q_v^aug=q_v`; norm is bounded by `1+Σβ_m` before final
unit normalisation. It is **ranking/retrieval-only**; provenance marks any candidate score that
used neighbour views. With caller-supplied small matrices `W_m,a_m`, the exact Eq. (3.2)+(3.3)
operator can be implemented in the same crate for 0.8 weight packs and validated against the
Python reference, but no runtime training is performed.

**Objective/evaluation unification.** Both models impose availability robustness through two
different regularisers: owner `F(M)=mean φ−λ|M|` (exact subset diagnostic; penalty per output
channel) and Degtyar `L_mask=E[1−cos(q_full,q_mask)]` (offline representation stability;
Markov tail bound). They are complementary evaluations of the same idea under different
normalisations (required vs available). Define a combined offline evaluation record with:
(1) frontend coverage counts/`φ` under availability profiles; (2) backend `L_mask`, 1-NN/mAP/MRR/
nDCG/Recall/P@K, cross-modal F1, recovery cosine, diversity@K; (3) user-study `D(A)` metrics and
NASA-TLX; (4) label-leak diagnostics and determinism/privacy gates. None are used to rank runtime
nodes or configure channels.

**What can be unified:** shared node/edge schema and aligned indices; ContentKey/store/ExactF32
substrate; per-node channel/modality vectors; availability tensor (content × user × context);
versioned tables (`req`, `wt`, `modality`, `fusion`, `similarity`, `enrich`); deterministic
versioning/provenance; offline evaluation harness; navigation chooser/JumpTo UI.
**What must stay separate:** (a) frontend `φ/ψ/status/M*` truth math vs backend embeddings/similarity;
(b) output channels vs content modalities; (c) UI typed relation edges vs similarity edges and
weights; (d) exact fixed-point field math vs f32 vector geometry/quantisation; (e) offline
training/loss/metrics vs runtime deterministic operators; (f) inferred neighbour-derived
evidence vs observed/primary facts; (g) heavy encoders/models/sidecar vs core process.

### 2.3 Mathematical verification, defects and edge cases in Degtyar's work [C]

| # | Issue | Check / consequence | Impact for gorca |
|---|---|---|---|
| D-1 | Masked softmax Eq. (2.2) finite `−10^9` and empty mask | All logits shifted equally; in f32 `l=(-)` becomes uniform `0.25` for all four modalities; in f64 (ULP ~1e-7 at 1e9) original logits survive: for `l=(0.3,-0.2,0.7,0.1)` weights `[0.2553,0.1548,0.3809,0.2090]` vs f32 `[0.25,0.25,0.25,0.25]` [C]. Pathological large logits can also defeat masking | Use explicit mask and `None` on empty; never rely on finite shift; test both precision modes |
| D-2 | Eq. (3.1) self-loop not explicitly excluded (`i≠j`) | `cos(i,i)=1`, top-1 self; under full-index/asymmetric setup, self-neighbour could copy own stored missing modality | Explicit self-exclusion; tests; never copy target's own hidden view |
| D-3 | Missing neighbour modality in attention Eq. (3.2)–(3.3) | Dataset code coverage 65 % (p. 64); `e_{n,m}` undefined for neighbours lacking `m`; formula sums all `n` | Mask neighbours per modality and renormalise `α`; skip term if empty; test |
| D-4 | Directed vs symmetric graph; top-k tie-break; edge weight | Eq. (3.1) `j∈top-k(i)` is directed; Louvain typically undirected; no tie rule; no similarity weight defined | Define directed out-neighbours for message pass, symmetric union/mutual for clustering; deterministic tie; quantized `cos_q16`/weight |
| D-5 | Fixed `τ=0.6` not transferable | Isotropic d=512 std 0.0442; gorca HashNgram corpus max 0.6086, p99 0.4453; τ=0.6 gives 1 edge/58 isolated [C] | Per-encoder calibration/adaptive rule; report density; test vectors |
| D-6 | Thm 2 NN-flip conclusion unsupported by Markov bound | Markov bound is valid (`P(Z>δ)≤ε/δ`), but NN flip is discontinuous at ties: candidates at +0.20/−0.21 rad, query rotation −0.005 rad flips NN with cosine-distance change ≈1.25e-5 [C] | Treat only the mean/tail bound as proven; no runtime guarantee from `L_mask` |
| D-7 | Thm 3 is not strict; Eq. (3.2) applies `W_m` to full target `u_v`; image subspaces assumed separable | Author admits pp. 55–56; projection `LayerNorm(GELU)` is a nonlinear manifold, not a linear subspace | Implement closed-form special case clearly labelled; optional learned matrices only tested on fixtures |
| D-8 | Thm 4 bound unspecified `g`, monotone with `g(0)=0` | Nearly vacuous as a numeric bound; conditional MI hard to estimate; graph neighbours can exceed | Use only as design principle: compensation limited by conditional informativeness; measure ablations, don't promise recovery |
| D-9 | Thm 5 isotropic concentration | Correct for uniform independent directions; real embeddings anisotropic/positive bias; τ empirical | Use threshold calibration; don't infer τ from dimension alone |
| D-10 | Parameter counts vs architecture | Projection blocks: `4×512×d`+bias = 1,968,128 plus LN affine 4,096 → 1,972,224 (≈1.97M), vs claimed ≈2.1M; attention `4×(512²+512)+4×1024+4β` = 1,054,728 (≈1.05M), vs ≈1.3M [C]; likely undocumented extras/biases | Reproduce exact parameter table before claiming model parity; requires code/weights |
| D-11 | `L_mask` edge cases | Empty/all-masked node undefined; if all projections collapse to one direction `L_mask=0` (needs `L_cls/L_con` to prevent collapse); different component scales (CE vs cosine vs InfoNCE) summed with fixed weights | Reference tests include empty mask and collapse guard; loss weights all tested/tuned offline; Table 4.12 shows insensitivity on full data |
| D-12 | Loss weights and weak components | 1.0/0.5/0.3 empirical; Table 4.12 all variants within ±0.005; β near uniform 0.25; `L_mask` only −0.019 in ablations | Do not overclaim each component; keep loss in offline reference/calibration; runtime uses versioned weights |
| D-13 | Evaluation protocol gaps | Text-drop graph uses neighbours selected by full embedding incl. dropped modality (p. 95); same-branch edge exclusion/test-time graph unclear; test nodes absent from training subgraph not fully specified; CSO labels used in `L_cls`/`L_con` and metrics; no hardware, inference latency, raw data, code URL/licence, model sizes/licences | Treat 0.790 etc. as reported arXiv-CS claims, not gorca targets; reproduce strict inductive protocol and compare strong baselines before using |
| D-14 | Baselines and generality | No comparison with SMIL/ShaSpec/M3Care/MMGCN/GTP-4o/Malitesta (acknowledged p. 95); one text-centric English dataset; 65 % code; no user study; 1-NN coarse (573 test nodes) | Run gorca's own fixture/user study; keep model-free baseline and ablation; do not transfer effect sizes |
| D-15 | Hierarchy reproducibility | Louvain version/seed/order, SOM 5×5 input, initialisation, epochs not specified; SOM profile-vs-content conflation in Appendix B publications is from prior work | Use structural hierarchy first; deterministic Louvain with frozen order if implemented; SOM/MapSurface only offline/eval until PM-11 |

Numerical checks performed in scratch with the project venv: parameter counts, masked-softmax
precision/all-zero mask, cosine distribution on the 0.6 quality corpus replica, concentration
std, exact graph FLOPs/memory at N=2k/10k/50k, NN-flip counterexample, and reported delta/relative
IR arithmetic (all internally consistent: 0.790−0.560=0.230; 0.790−0.498=0.292; etc.). At N=10k,
D=256 naive all-pairs graph is ≈25.6 GFLOP and a full pair-score matrix is ≈200 MB f32; at N=50k
≈640 GFLOP/5 GB [C], so full graph construction cannot run inline in a screen-reader worker
within the 800 ms related build deadline; lazy kNN per query is O(U·D) (10k×256 ≈2.56M MAC, in the
same range as the measured 0.818 ms/6.070 ms exact scan at 10k/100k [M]).

---

## 3. Concrete integration architecture for gorca

### 3.1 Invariants and design principles

1. **No change to ADR-0036 frontend truth.** `phi`, `psi`, statuses, `M*` diagnostic, `D(A)`,
   `req.v1`/`wt.v1`/`field.v1`, GV `GraphSnapshot`/`NodeFeatures`/`EdgeKind` and the 2601 B GV
   export fixture remain unchanged. Backend outputs are derived, ephemeral, opt-in overlays.
2. **Model-free, deterministic 0.7.** No neural model, no network, no persistence, no runtime
   training; existing `HashNgramV1` text/structure plus deterministic `Layout`/`Code` views;
   exact integer tables for weights/thresholds; f32 vectors with fixed scalar order as ADR-0002
   VI-4; quantized graph comparisons; structured/changed math justified by propositions A–E.
3. **Truth separation.** Backend similarity/enrichment may rank/find suggestions, never change
   `φ/ψ/status`, user channels, speech/braille output, or primary facts. Neighbour-derived views
   are labelled `inferred_neighbour_view` in provenance and wording.
4. **Off the hot path.** Same single representation worker, absolute deadlines, cancellation,
   epoch/revocation invalidation, immutable `Arc` snapshots, Reader only reads warm caches /
   O(1) side tables; flag off means zero worker/cache/allocation/key grabs; safe mode off.
5. **Privacy fail-closed.** Eligibility before any key/hash/vector; no raw text, names, labels or
   keys in graphs/exports/logs/diagnostics; redacted/unknown/secret nodes excluded; RAM only;
   vectors have the privacy class of their input; canary gate mandatory.
6. **Small credible first slice.** Landing 0.7a+0.7b behind off-by-default flags disturbs nothing;
   model-dependent/learned components are 0.8 and conditional on owner decisions.

### 3.2 Crate and module boundaries

| Crate/module | Role | Changes for 0.7 | Dependencies/rules |
|---|---|---|---|
| `crates/gorca-backend` (new, neutral, tokio-free) | Pure Degtyar backend math | `views`/mask/fusion (block-fusion), `similarity` params + graph builder/query, `enrich` (1-step residual), `hierarchy` (deterministic community helper for eval/runtime fallback), `eval` (1-NN, mAP, MRR, nDCG, Recall, P@K, cross-modal F1, recovery cosine, diversity@K, `L_mask`/`L_con`/`L_cls` reference functions), deterministic `gorca.content.v1` export; optional `AttentionWeights` (fixed matrices) behind same API for 0.8 | `gorca-model`, `gorca-vector` only; add `NEUTRAL`/`TOKIO_FREE`; extend xtask rule 15 or add rule 16; no HTTP/TLS/ort/connector deps |
| `crates/gorca-features` | Keys, privacy, encoders, store | Add `Modality::{Layout, Code, Ocr}` (Ocr reserved), new `EncoderKind::{Layout, Code}` deterministic encoders (D=64 each); `layout` view from NodeFeatures only (role/flags/depth/children/bounds buckets; no raw text); `code` view reuses eligible text of code/math nodes with symbol-preserving tokeniser or text view; content-key tags `layout/v1`, `code/v1`, `ocr/v1`; keep existing `text/v1`, `struct/v1`, `HashNgramV1` goldens unchanged; optional fused-view helper in backend | existing `gorca-model`, `gorca-vector`, `smallvec`, hash, unicode-normalization; extend tests/canaries |
| `crates/gorca-vector` | Exact index/cosine | Reuse `ExactF32`, `cosine`, fixed order; add `cos_q16`/quantisation helper and deterministic top-k tie helper; no ANN | unchanged deps |
| `crates/gorca-represent` | Frontend field math | Keep unchanged for 0.7a/b; in 0.7c add optional **side arrays** (not `NodeField` size change) for `semantic_alt_target/hops/score/kind` and overlay edge encoder; keep `gorca.field.v1` byte-equal; if export changes use `gorca.field.v2`/separate content export | unchanged deps; tests/goldens freeze old output |
| `crates/gorca-core/src/representation/` | Worker, cache, scope model | New job kinds: `Views`/`ContentQuery`/`SemanticAlternative`; worker builds per-node view masks/fused vectors on demand from existing snapshot/store; lazy exact kNN; optional full content graph for fixture/small scope under deadline; cache key adds `encoder/fusion/similarity` versions and `semantic_graph` flag; reuse deadlines/cancellation/LRU | existing core; imports `gorca-backend`, `gorca-features`, `gorca-vector`; no connector types |
| `crates/gorca-core/src/chooser/sources/`, `commands/`, `crates/gorca-i18n` | Related/coverage UI | `browse.related` v2 behind `semantic_graph` (multi-view ranking; optional inferred-view disclosure); `info.coverage` ×2 adds compact content-view counts; optional grouped categories; `browse.coverage_alternative` for Uncovered via separate semantic score only when flag on; no new mode, no default bindings; en/ru strings | existing |
| `crates/gorca-config` | Settings | Schema 11 stamp-only 10→11: `experimental.semantic_graph` (bool false, Base privacy, restart, safe mode forced off; effective only with `representation`, and `related` for chooser ranking); config reference + fixture | existing |
| `crates/gorca-daemon` | Wiring/diagnostics/debug | Spawn worker only when effective; counters `repr_views_*`, `repr_fusion_*`, `repr_graph_*`, `repr_enrich_*`, `repr_semantic_alt_*` (counts/bytes only); `gorca debug content-export --fixture ...` deterministic `gorca.content.v1` JSONL (text-free, key-free) | existing |
| `crates/gorca-bench`, `gorca-testkit`, `tests/`, `tools/research/representation/` | Gates/fixtures/reference | Python `backend_reference.py` (Eqs. 2.1–2.6, 3.1–3.3 with matrices, metrics, label-leak protocol, threshold calibration); goldens; multimodal fixture corpus; canary corpus; private-session tests; benches | existing |

**No changes:** `gorca-graph` types/export, `gorca-fuse` truth/registers, `gorca-model`
`SemEntry`/`RelationKind`, connector crates, WIT/plugins, ADR-0002 sidecar (not created in 0.7).
If 0.8 needs fact writes, it uses `gorca-fact-api` as an `Inferred`/`Annotation` source (see §3.7).

### 3.3 Data structures and formats

```rust
// gorca-features additions (append-only; existing Modality/EncoderId preserved)
pub enum Modality { Text, Struct, Layout, Code, Ocr } // Ocr reserved in 0.7
pub enum EncoderKind { HashNgram, HashLayout, HashCode, /* later model encoders */ }
pub struct EncoderId { kind, version, dim }            // existing type
pub const HASH_LAYOUT: EncoderId;  // dim 64
pub const HASH_CODE:   EncoderId;  // dim 64

// gorca-backend (pure)
pub struct ViewSet { pub mask: u8, pub text: Option<Arc<[f32]>>, pub structure: Option<Arc<[f32]>>,
                     pub layout: Option<Arc<[f32]>>, pub code: Option<Arc<[f32]>> }
pub struct FuseParams { pub version: &'static str, pub weights_milli: [[u16;5]; ...] }
pub fn fuse(v: &ViewSet, p: &FuseParams) -> Option<Arc<[f32]>>; // block-fused, unit; None if mask=0
pub fn cosine_q16(a: &[f32], b: &[f32]) -> u16;                // canonical fixed order -> Q16
pub struct SimilarityParams { pub version: &'static str, pub tau_q16: u16, pub kmax: u16,
                              pub directed: bool, pub symmetric_mode: SymMode }
pub struct SimilarityEdge { pub from: u32, pub to: u32, pub cos_q16: u16,
                            pub weight_milli: u16, pub views_mask: u8 }
pub fn build_content_graph(vectors: &[Option<Arc<[f32]>>], p: &SimilarityParams, cancel: &dyn Fn()->bool)
    -> Option<ContentGraph>; // fixture/offline/background; O(U^2 D), deterministic sorted edges
pub fn knn_content(q: &[f32], vectors: &[Option<Arc<[f32]>>], k: usize, p: &SimilarityParams,
                   cancel: &dyn Fn()->bool) -> ContentHits; // O(U D), runtime lazy path
pub struct EnrichParams { pub version: &'static str, pub beta_milli: [u16;5], pub max_hops: u8 }
pub fn enrich_one(v_q: &[f32], neighbours: &[(u32, &[f32], u16)],
                  params: &EnrichParams) -> Option<EnrichedVec>; // residual, provenance
pub struct SemanticAltParams { pub version: &'static str, pub max_hops: u8, pub cos_min_q16: u16 }
// Evaluation only
pub fn loss_mask(full: &[f32], masked: &[f32]) -> f64;
pub fn metric_mrr(...); metric_ndcg(...); metric_map(...); metric_recall_at_k(...);
pub fn label_leak_diagnostic(fixture, config) -> Report;
```

**Exports.** Keep `gorca.field.v1` untouched. New fixture-only `gorca debug content-export`
schema `gorca.content.v1`: header `{schema, scope, revision, epoch, truncated, params:{view_versions,
fusion_version, similarity_version, enrich_version, tau_q16, kmax, weights}, counts}`; node lines
`{kind:"node", i, role, depth, redacted, view_mask, status, class, inferred_flags}`; edge lines
`{kind:"edge", from, to, cos_q16, weight_milli, views_mask, graph:"similarity"}`; optional
`metrics` object only with `--include-eval`; **no raw text, names, keys, vectors**. Deterministic
byte-equal for same fixture/params; ordering `(from,to,views_mask)`.

**Flags (schema 11).** `experimental.semantic_graph = false` appended; Base/privacy, default deny
like other experimental keys, restart, safe mode forced off; effective only when
`representation` is true (and `related` for Related ranking); config check warning otherwise;
stamp-only migration 10→11; no hidden env path. Commands use existing `RuntimeGate::{Preview,
Related}` or new `Semantic` bit if needed; **no default bindings**; existing commands when flag off
answer as 0.6; normal output unchanged.

### 3.4 Algorithms, complexity and exactness

**View encoding.**
- Text: existing `HashNgramV1` D=256, eligibility/X-11 first, unchanged.
- Structure: existing D=64, unchanged.
- Layout (new, text-free): deterministic token hash over `NodeFeatures` only (role, depth bucket,
  child count bucket, selected flags, bounds quantized to viewport buckets when present; no names,
  descriptions, text lengths or hashes); keyed `ContentKey` with `layout/v1`; D=64; eligibility not
  needed for text (no text) but redacted/unknown excluded; redaction semantics same.
- Code (new): for role `Code`/`Math` with eligible text/name/description, a symbol-preserving
  n-gram encoding (or existing text vector as code-view alias) with key tag `code/v1`, D=64;
  same text eligibility and X-11 filtering as text; no separate raw text storage.
- OCR: reserved; only from future verified local facts (`ocr/v1`), never synthesized in 0.7.
- All encoders deterministic in token order, `f64` norm and f32 cast; vector D_total=448 if fused
  block-concatenated. Complexity O(chars+tokens) or O(1) for layout.

**Masked fusion.** `fuse`: take views with non-empty mask; compute per-mille weights (uniform over
available in v1 or versioned prior table); emit block vector `√w_m h_m` in fixed view order; if
empty return `None`; if a view vector is non-unit, normalise first (fail closed if zero/non-finite).
Unit norm guaranteed by `Σ w=1`; quantize weights as integers, accumulate f64/f32 fixed order.
Properties/tests: convex weights, sum 1, block orthogonality, cosine formula
`Σ√(w_i w_j)cos_m`, empty-mask `None`, single-view == unit view, no cross-view leak, determinism.

**Content similarity query and graph.**
- Runtime path (0.7b): for current node `v`, compute fused `q_v`; scan unique content keys in
  `FeatureStore`/`ExactF32` or view store to get top-k by cosine (fixed order, tie by key/node
  index), O(U·D_total) or O(U·D_text) plus view terms; cache result by `(scope,rev,epoch,node,
  versions)`; k default display-limited (chooser pages; no silent correctness cap—if more, next
  page/edge lookup works). `k_max` from params controls neighbour list for enrichment (calibrated;
  Degtyar 50, gorca default perhaps 8–16 measured; configurable/versioned).
- Full graph path (fixture, offline, or scope under deadline): all-pairs O(U²·D) with cancel check
  every 128 keys; sorted edges `(from,to,cos_q16 desc? / target asc)`; deterministic top-k with
  self excluded; symmetrisation rule explicit (`directed` for message passing; `union` or `mutual`
  for grouping/community); edge weight from quantized cosine. Because O(U² D) is ~25.6 GFLOP at
  10k/D=256 and ~640 GFLOP at 50k [C], full graph runtime is allowed only where deadline/scope
  evidence permits; otherwise fail closed/partial disclosure and use lazy kNN + structural edges.
  Offline research may build full graphs for fixtures and evaluate.
- Threshold calibration: params per encoder/view; initial default derived from labelled fixture
  (not 0.6 blindly); tests freeze edge counts/cosines; report density and isolated-node counts.

**Neighbour enrichment (ranking only).** For a queried node (and optionally its top candidates),
take top-k content neighbours `N(v)` (from lazy kNN or structural UI neighbours restricted to
same scope); for each modality `m` present in target mask/desired view, restrict to neighbours
with `μ_{n,m}=1` and view vector; compute cosine weights `α` normalized over that set (fixed order,
tie by node index); `h_hat` weighted sum; `q_aug = unit(q_v + Σ_m β_m h_hat_m)`; if no neighbours
or β=0 return `q_v`; mark `inferred_mask` bits used. Complexity O(k·D) per query. Tests: residual
identity when β=0/no neighbours; convex/self-exclusion/missing-neighbour modality; norm finite;
determinism; no change to base `q_v` stored. Never writes to `NodeFeatures`/`FieldSnapshot`/facts.

**Semantic alternative for `Uncovered` (0.7c).** Define a **separate score** for a candidate target
`t` from source `u`:
- `t` must be `Covered` (or `Partial`? choose `Covered` only first; clarify in ADR), not redacted/
  unknown; path length 1 (or ≤2 via structural transparent/covered intermediates) along content
  similarity + optional UI relations; candidate ordering:
  `(hops asc, cos_q16 semantic_edge desc, min_phi desc, target_index asc)` (or documented tuple).
- This is **not** `ψ` and does not mutate edges; store in optional side arrays in `ScopeField`
  (`semantic_alt_target`, `semantic_alt_hops`, `semantic_alt_score_q16`, `semantic_alt_kind`),
  never in `NodeField` 16 B layout / `gorca.field.v1` unless a v2 export is explicitly added.
- `browse.coverage_alternative` behavior: flag off → exact 0.6 behavior (Uncovered says "no
  covered alternative"); flag on and source is Uncovered/Partial → if semantic alternative exists,
  jump and notify relation as "related"/"similar content" (not a typed structural relation); if
  none, existing boundary sentence. Tests freeze old behavior off, new behavior on, no `ψ` change,
  no redacted targets, no false claim of description.
- Grouped Related (optional 0.7c): group candidates by existing section/heading ancestry (preferred,
  deterministic and cheap) or deterministic Louvain community on content graph (fixed node order,
  modularity gain tie-break, max passes; fallback structural if not built); chooser categories
  "Same section"/"Related sections"/"Other related"; no numeric scores; labels live at page time.

**Hierarchical/SOM math.** Implement deterministic community detection and SOM update in Python
reference/eval first; runtime hierarchy uses structural hierarchy in 0.7c; 5×5/8×8 SOM runtime
stays out (ADR-0002 Phase 4/PM-11; ADR-0036 deferred). If deterministic Louvain is added for
fallback, specify order/tie/passes and test reproducibility/over-smoothing on fixtures; no hidden
randomness. Local walk order uses cosine_q16 then kind priority (owner `wt.v1` tiers when UI edges
are involved).

**Complexity summary [C/H].**

| Operation | Cost | Bounds / runtime placement |
|---|---|---|
| View encode (hash text/code/layout) | O(chars+tokens), layout O(1) | worker, per eligible block; existing ~7.55 µs p99 encode [M] |
| Masked fusion | O(D_total=448) per node | cheap; on-demand |
| Lazy kNN content query | O(U·D_total) | 10k×448≈4.5M MAC ≈1–2 ms scalar target; ≤30 ms p99 warm (existing 10k scan 0.818 ms [M]) |
| Full content graph | O(U²·D_total) time, O(U·k) edges | fixture/offline/background only; ~1.8 GFLOP at 2k, ~25.6 GFLOP at 10k (D=256) [C] |
| 1-step enrichment | O(k·D) per query | k≤k_max; trivial; provenance |
| Community/Louvain | O(|E|·passes) | offline/eval/structural fallback; deterministic tests |
| Metrics / loss reference | evaluation only | Python/Rust tests; not runtime |
| Field overlay | unchanged O(n+e), 0.656/6.057 ms p99 10k/100k [M] | untouched |

**Integer vs float.** Frontend `φ/ψ/M*/status/alt` remains exact integer (per-mille/Frac16).
Backend: view weights, β, τ (`Q16`), cos thresholds/tie-breaks, edge weights, provenance flags are
integers; vector arithmetic uses f32 fixed-order accumulation and f64 norms (ADR-0002 VI-4), with
scalar canonical order first; any later SIMD kernel must be bit-equal under `GORCA_CPU_DISABLE`
tests. No `f64`/float in field math; no exact-equality claims across hosts for vector cosine
beyond the fixed-order canonical contract. Python reference must reproduce every golden and
metric; tolerance stated (exact for integer tests, bit-equal/f32 for vectors where feasible).

### 3.5 Runtime, worker, cache and budgets

- **Worker:** reuse `crates/gorca-core/src/representation` single supervised worker. New
  `ReprRequestKind::{ContentBuild, ContentQuery, SemanticAlternative}` (or extend `RelatedBuild`);
  absolute deadline at enqueue; cancellation check every 128–256 entries; latest-wins per scope;
  stale epoch/revision replies dropped; panic caught → typed failure, worker restarted; Reader
  never builds graph or scans vectors.
- **Deadlines (proposed):** ContentQuery warm 50 ms (target ≤30 ms p99); ContentBuild/LazyIndex
  800 ms bulk for 2k (cold target ≤400 ms p95); full graph build only fixture/offline or 250 ms
  interactive / 800 ms bulk with deadline abort and disclosure; `info.coverage` warm O(1), cold
  warms cache and says "not ready yet" (same pattern as 0.6). No artificial node caps: deadlines,
  epoch cancellation, abort, `truncated` disclosure; oversized scopes fail closed/fall back, never
  partial silent results.
- **Cache/memory:** existing field cache 32 MiB, related store 96 MiB logical. In 0.7 default
  **no extra stored vectors**: layout/code views computed on demand, fused vector per queried
  node cached small; similarity scan over existing per-view store; if fused `ExactF32` index is
  needed for speed, estimate 1,088 B/key (10k≈10.9 MB, 50k≈54.4 MB) and decide against the 96 MiB
  budget with measurement; content-graph full adjacency (50k×50×~12 B ≈30 MB) does NOT go into
  the cache — keep lazy kNN/edge lists only. New cache cap (e.g. 16 MiB content overlay) and total
  RSS (existing measured ~124.5 MiB at logical cap; new feature may add several tens MB) must be
  documented and accepted by owner/architect; flag off zero. 0.8 model sidecar follows ADR-0002
  PM-7 (store ≤96 MiB, sidecar ≤400 MB, M-8 600 MB guard).
- **Hot-path non-interference:** key→speech p99 <15 ms unchanged; Δp99 ≤0.2 ms target/≤0.5 ms
  ceiling; all work on cpu/workers idle priority; Reader reads immutable snapshots/side arrays.
- **Failure modes:** flag off → no worker/cache/key grab; no scope → "no coverage/related";
  cold/expired → boundary sentences; empty mask → no backend vector, no panic; store cap partial
  → explicit "related index partial"; worker fault/deadline → "coverage/related unavailable";
  private/revocation epoch drops entries immediately.

### 3.6 Privacy and security mapping

| Rule | 0.7 design |
|---|---|
| No remote ML/network | Pure local deterministic math; no model/HTTP/TLS/ort deps; xtask deps rules 10/11/15/16; no sockets/files from backend |
| Eligibility before key (PR-1) | Existing `DefaultPrivacyPolicy` runs before any new view key; layout view uses only text-free `NodeFeatures` (no names/descriptions/lengths/hashes); code view uses same eligibility/X-11 text rules as text; redacted/unknown excluded; no key on excluded |
| Vectors = text (PR-2) | Text/code vectors same class; RAM-only `FeatureStore`/backend; no export of vectors/keys; no persistence; no logs of content/keys/vectors; diagnostics counts/bytes; at most key prefix if ever needed (0.7 logs none) |
| X-1..X-11 exclusions | Reuse existing secret marks, password/editable/sensitive-app/private-window/terminal/X-11 decisions; backend candidates filtered before key/encoding/enrichment; redacted nodes have zero edges/never target |
| Inferred content | Neighbour-derived view/enrichment is a ranking hint with provenance; never persisted, never re-encodes raw text, never alters `φ/ψ/status` or facts; live labels resolved at chooser page time; wording distinguishes "related/similar content" from relation/description |
| Revocation | Scope close/app gone/doc close/privacy epoch bump drops caches, store entries, graph/index; canary tests verify zero residual |
| Model sidecar (0.8 only) | ADR-0002 rules: separate process, stateless, local AF_UNIX, sandbox/no-network self-test, credit/deadline/cancel; models user-invoked via `gorca-models` sha256, no automatic fetch; fallback hash views; privacy policy before sidecar call |
| Export | `gorca debug content-export --fixture` only (live source stays open item); deterministic JSONL with role/depth/mask/quantized edges, no text/keys/vectors; mode 600; field export still fixture-only in 0.7 |

### 3.7 Fact and plugin seams (later, 0.8)

- 0.7 backend produces **derived rankings/overlays only**, not `Fact`s; no WIT change, no plugin
  sees vectors, no writes to `SemEntry`/`FUSE`/fact runtime (ADR-0036/ADR-0024).
- If 0.8 derives a **description/OCR/visual annotation**, it enters via `gorca-fact-api` as a
  non-primary `SourceClass::Inferred` (or `Annotation` for non-fused utterances) with
  `StableIdentity`/`SourceGrant`, `ConfClass` ≤ `Probable`/`Possible`, `p_milli`, explicit `Basis`
  (`Capture`/`DocRev`/`VisRev`), anchor (`Content`/`Exact`/`Structural`/`Region`), TTL and
  revocation. S4 fill rule only fills `Unknown`/empty/default (ADR-0022 §2.2/`fuse/src/s4.rs`);
  never overrides observed/primary facts; `explain` shows source/inference; no automatic speech
  unless a command requests it; PR-0 stays. This matches `ConfClass`/`SourceClass` already present
  in `gorca-model/src/sem/codes.rs` and `gorca-fact-api/src/grant.rs`.
- Plugins: no vector access; if later a plugin requests related content, it goes through core
  chooser/command policy and privacy, not raw store; no WIT bump in 0.7.

---

## 4. Release plan

### 4.1 Release 0.7.0 — "Backend model unification + modality-aware Related"

**Goal.** Land the Degtyar backend mathematics as a deterministic, local, model-free layer over
the existing 0.6 presentation preview: multi-view node model, masked block-fusion, content
similarity graph, 1-step neighbour enrichment (ranking hints with provenance), separately scored
semantic alternative for Uncovered nodes, grouped related navigation, and the full evaluation/
diagnostic suite. Off by default, schema 11, no normal reading/speech/braille change.

**Non-goals for 0.7.0:** pretrained/neural encoders or model downloads, online/offline training in
daemon, OCR/pixel capture, image captioning, persistence/label memory, HNSW/ANN, MapSurface/SOM
runtime, VR/spatial audio/haptics, RDF/OWL/SHACL, automatic channel switching, default-on, WIT
changes, or changing `φ/ψ/M*`/GV fixtures.

#### Slices

| Slice | Content | Files/crates (disjoint ownership) | Agent-slices | Depends | Exit / user-visible |
|---|---|---|---|---:|---|
| **0.7a** — Pure backend math + deterministic views | `gorca-backend`: block masked fusion (`fuse.v1`), `cos_q16`, similarity params/graph builder/knn query (`similarity.v1`), 1-step enrichment (`enrich.v1`), semantic-alt score helper (`sem_alt.v1`), hierarchy helper, `eval` (1-NN, IR, `L_mask`, label-leak), deterministic `gorca.content.v1` JSONL; `gorca-features` Layout/Code modalities/encoders (existing text/struct goldens unchanged); Python `tools/research/representation/backend_reference.py` with Degtyar formulas/matrices/metrics/label-leak; goldens/property/negative tests; xtask rule + workspace crate | `crates/gorca-backend/**`, `crates/gorca-features/src/{encoder,privacy,lib,...}`, `tools/research/representation/**`, workspace `Cargo.toml`/lock, `xtask/src/deps.rs` | 3–4 | — | `cargo test -p gorca-backend -p gorca-features`; Python matches every golden; exact integer/float split verified; no `unwrap`; empty-mask/missing-neighbour/self-loop negative tests; `gorca debug content-export --fixture` byte-equal `gorca.content.v1`; flag-off runtime unaffected; no runtime behavior change yet (testable foundation) |
| **0.7b** — Live multi-view pipeline, Related v2, schema 11 | Core representation worker jobs for views/fused query/lazy kNN and optional bounded content graph; `browse.related` v2 uses fused multi-view similarity + optional 1-step enrichment for ranking only (inferred-view disclosure); `info.coverage` ×2 adds content-view counts (text/structure/layout/code; layout-only/uncovered); optional `browse.related` grouped/section sorting if ready; schema 11 `experimental.semantic_graph` (Base/restart/safe off/default false, effective with `representation` + `related`); diagnostics counters; i18n en/ru; no default bindings; fixture export unchanged; private-session/chooser/JumpTo tests; canary suite extended; benches | `crates/gorca-core/src/representation/**`, `chooser/sources/related.rs`, `coverage.rs` (counts), `commands/**`, `gorca-config/**`, `gorca-daemon/**` (counters/wiring), `gorca-i18n/**`, `crates/gorca-bench/**`, `gorca-testkit/**`, `tests/**` | 3–4 | 0.7a | Flags on in private session: `browse.related` lists related blocks for textless/partial nodes via structure/layout, respects deadlines, JumpTo normal; `info.coverage` ×2 view counts; flag off transcript/counters byte-identical to 0.6, safe mode off; schema 10→11 stamp-only; canary zero leaks; determinism/goldens; latency/memory/quality gates below; **user-visible shippable preview (minimum 0.7a+0.7b)** |
| **0.7c** — Semantic alternative for `Uncovered` + grouped Related | Side-table semantic alternative for Uncovered/Partial: nearest Covered target via fused kNN/≤2-hop content graph with separate score (never `ψ`); `browse.coverage_alternative` flag-on semantics ("nearest related covered content", JumpTo, normal destination speech); grouped chooser categories via structural section hierarchy (deterministic Louvain optional fallback); `explain`/debug diagnostics; property/negative tests; private-session tests; canaries; latency | `crates/gorca-represent` (side arrays only; field v1 goldens unchanged), `gorca-core/src/representation/**`, `chooser/sources/coverage.rs`/`related.rs`, `commands/**`, `i18n`, tests/bench | 2–3 | 0.7b | Property: `ψ` unchanged, Uncovered off-behavior unchanged, flag-on semantic alternative only to Covered non-redacted target, ≤2 hops, no wrong relation claim; private session JumpTo/speech/braille; 0.6 goldens/2601 B unchanged; latency O(1) warm; docs later |
| **0.7d** — Evidence, docs, acceptance | Evidence reports (math goldens, private session, canary, perf/RAM, quality/threshold calibration), new ADR (proposed ADR-0037 or architect number), `docs/user-guide/representation.md` / config reference / status / checklist / decisions, release notes; confirm preview off by default | `docs/**`, `CHANGELOG.md` (release docs), evidence dirs | 1 | 0.7b (+0.7c if shipped) | All gates green; no default-on promises; flags/migration/limitations documented; owner/reviewer acceptance |

**Sequencing and size.** 0.7a (3–4) → 0.7b (3–4) → 0.7c (2–3) → 0.7d (1) = **9–12 agent-slices**.
**Smallest shippable first slice: 0.7a + 0.7b = 6–8 agent-slices** (if capacity is tight, 0.7b's
scope can be limited to fused multi-view `browse.related` + view counts; grouped Related moves to
0.7.x; 0.7a remains the zero-risk prerequisite). 0.7a and the Python reference can partly run in
parallel; 0.7c is stretch/0.7.x if 0.7.0 window closes. No slice changes normal reading when flags
are off; every new path sits in the existing representation worker/chooser/PresIr.

#### 0.7 quality, performance, privacy and regression gates

| Gate | Target / measurement |
|---|---|
| **B-1 Math/property** | All goldens (fusion masks including empty/all-zero, block cosine formula, similarity threshold/top-k/self-exclusion/tie, seed determinism, enrichment residual/missing neighbour modality, semantic-alt ordering, `L_mask`/metrics, label-leak fixture) pass in Rust and Python; no float in field math; no `unwrap` |
| **B-2 Determinism/format** | `gorca.content.v1` byte-equal for same fixture/params, no timestamps/text/keys/vectors; `gorca.field.v1`/GV 2601 B unchanged; ordering node/edge deterministic; Python/Rust vector/metrics agree within documented f32 contract |
| **B-3 Privacy canary (mandatory)** | Planted canaries in password/editable/sensitive-app/private-window/terminal/X-11 inputs: zero canary bytes in content export, field export, chooser, logs, diagnostics, counters, memory dumps; zero keys/vectors before eligibility for code view; layout view text-free; revocation/masking drops index/graph immediately; flag off/safe mode zero work; zero files/sockets in 0.7 |
| **B-4 Content quality** | On the 60-query ru+en corpus no regression vs 0.6 (`MRR@10 ≥0.9477`, pooled P@5 ≥0.60, en ≥0.60, ru ≥0.55 floors); new multimodal corpus (text-only, structure-only, layout-only/figure, code/math, mixed, tables, partial masks) measured for MRR@10/P@5/1-NN and ablations (text/struct/layout/fused); fused must not regress text baseline and shows measurable gain on textless/mixed blocks; threshold calibration report freezes `similarity.v1` defaults |
| **B-5 Latency/hot path** | Field R-1..R-5 regressions none; warm Related/query ≤30 ms p99, exact scan 10k/100k ≤1/10 ms p99 (or measured baseline + documented); cold 2k ≤400 ms p95; content build/query deadline+5 ms 100 %; key→speech p99 <15 ms unchanged, Δp99 ≤0.2 ms target/≤0.5 ms ceiling; Reader occupancy unchanged; flag off zero |
| **B-6 Memory/fault** | Existing field cache ≤32 MiB/store ≤96 MiB logical; new view/overlay memory measured and capped (proposed ≤16 MiB content overlay; fused-index option only if budget agreed); RSS/VmHWM reported (not conflated with logical cap); worker SIGSTOP/slow/kill tests resolve/fail by deadline+5 ms, no core stall/focus/alert loss |
| **B-7 Private session/UI (en/ru)** | Coverage and Related choosers categories/filter/paging/JumpTo/speech/braille on GTK/web fixtures; no mode/speech/braille setting changes; no default bindings; `xtask deps`/strings/legacy clean; R-10 regression |
| **B-8 Semantic alternative (0.7c)** | `ψ`/goldens unchanged; Uncovered semantic alt only to Covered target with separate score; off behavior exact; flag-on speech says related/similar (not description); no secret/removed target; latency O(1) warm |

### 4.2 Release 0.8.0 — "Vector/semantic backend (model-ready)" (conditional)

**Gate to start 0.8 model work (owner/architect decision):** which local model(s) may be used,
licence/redistribution, download mechanism (ADR-0002 `gorca-models`, user-invoked), disk/RAM
budget, model sidecar approval, and whether Degtyar's trained projection/attention weights and
code/data are available under acceptable licence. If not approved, 0.8 ships the model-free
sub-slices (0.8a/0.8e) and defers 0.8b/0.8c/0.8d.

| Slice | Content | Agent-slices | Depends | Exit / user-visible |
|---|---|---:|---|---|
| **0.8a** — Offline calibration/training & reference | Extend Python/research: supervised/unsupervised adaptation of Degtyar Eqs. (2.1)–(2.6), (3.1)–(3.3) on public/synthetic/fixture corpora only; export versioned tiny weight pack (`gorca.weights.v1`: W_m/b_m/LN affine/fusion logits/attention a_m/W_m/β) with sha256/licence/provenance; calibration of fusion/β/threshold models on gorca fixtures; transfer report from arXiv-CS to gorca domains; no user data | 2–3 | 0.7 | Reproducible scripts, weight format/verifier, metrics vs hash baseline, licence/privacy note; no runtime change |
| **0.8b** — Optional local encoder sidecar | ADR-0002 Phase 0–1 subset: `gorca-perceive-api`/proto/client/sidecar with one small local embedding model (e.g. e5-small/int8 or approved alternative), stateless/no-network/sandbox/lockdown, deadlines/cancel/credits/health, explicit `gorca-models fetch` with sha256; feature-store bindings and text-view replacement behind encoder id; lexical/hash fallback | 4–5 | 0.8a, owner approval | Private-session canaries/no-network/deadline/crash tests; quality vs hash baseline (semantic find/related); CPU/RAM budgets; model never in core; opt-in, off by default |
| **0.8c** — Learned projection/modality-separated attention operators | Implement exact Eq. (2.1)–(2.3)/(3.2)–(3.3) with caller-supplied fixed weight packs in `gorca-backend`: per-view projection into D=512, explicit masked softmax, optional attention matrices/W_m/a_m/β, deterministic fixed-order f32; validate against Python reference/tests; enable only when weight pack present; otherwise closed-form cosine enrichment; no runtime training | 2–3 | 0.8a | Golden vectors with matrices; masked softmax edge cases; proven no change when weights absent; provenance; quality gate vs closed-form special case |
| **0.8d** — OCR/visual/description views via facts | After ADR-0002 §10 pixel decision and M24: ingest locally produced OCR/description/visual metadata through `gorca-fact-api` (`Inferred`/`Annotation`, anchors, confidence/TTL/revocation); add `ocr/v1` view and image metadata view; eligibility/taint; no raw text/persistence beyond approved fact policy; cross-modal retrieval tests/canaries | 2–3 (conditional) | 0.8b, pixel decision, M24 | Zero-pixel/canary gates; description suggestions clearly marked confidence/provenance; never override observations; fallback when sidecar/facts absent |
| **0.8e** — Hierarchy, gist/outline, evaluation & user-study prep | Deterministic community/section grouping runtime (structural first; Louvain fixed-order fallback; SOM only offline/MapSurface after PM-11); `browse.gist` extractive MMR using fused vectors/salience + scope/length disclosure (reserved 0.6b command); combined offline evaluation harness (Degtyar IR/recovery + owner `D(A)`/task metrics + latency/interruption); pre-registered blind-user study protocol; MapSurface remains deferred | 3 | 0.8a–c | Gist determinism/no redacted content/expand; eval report; study protocol approved; default-on still not claimed |
| **0.8f** — Docs/evidence/acceptance | ADR/decision updates (ADR-0002 implementation notes if sidecar lands), user guide, config reference, checklists, evidence reports, release notes | 1 | 0.8b–e | All gates; off by default; model/licence/privacy audits documented |

**0.8 size:** 14–18 agent-slices, heavily conditional; do not start 0.8b/0.8c/0.8d without owner
model/licence/budget approvals and 0.7 evidence. 0.9/1.0 remain RC/GA; MapSurface/SOM, ANN above
1.5×10⁵, persistence, VR/haptics and abstractive summaries remain later/separate decisions.

### 4.3 Test fixtures, benchmarks and evaluation

- **Rust tests:** `gorca-backend` unit/property/exhaustive small-domain tests (masked fusion,
  block cosine, self-loop exclusion, missing-neighbour modality, top-k ties, deterministic graph
  ordering, enrichment residual/soft degradation, semantic-alt ordering, metrics/loss reference,
  label-leak fixture); `gorca-represent` existing R-1..R-11 and new side-table tests (ψ unchanged);
  `gorca-features` existing encoder/privacy/store goldens plus layout/code view goldens; config
  migration 10→11; command/spec/gate tests.
- **Python reference:** `tools/research/representation/backend_reference.py` implements:
  modality masks, Eq. (2.1)–(2.3) projection/masked fusion/`L_mask`, Eq. (2.4) loss components,
  Eq. (3.1)–(3.3) graph/attention with optional matrices, deterministic closed-form cosine
  enrichment, 1-NN/mAP/MRR/nDCG/Recall/P@K/cross-modal F1/recovery cosine/diversity@K, label-leak
  diagnostic Table 4.8 style, threshold calibration on corpus, block-fusion goldens and metrics.
  Runs in the project venv, no repo bulk text; emits `vectors.json` consumed by Rust tests.
- **Fixtures (`crates/gorca-testkit/fixtures/`):** new `content_backend/` synthetic snapshots:
  nested tree + UI relation kinds, duplicate ContentKeys, textless/layout-only figures
  (described/name-only/undescribed), tables, code/math, mixed view masks, empty mask, redacted/
  unknown/secret nodes, known cosine edges (2-hop paths), small clusters for hierarchy; existing
  `related_quality.json` kept; new `related_quality_multiview.json` with modality-masked blocks
  and labels; canary corpus extended for layout/code/fused/graph/export.
- **Benches (`gorca-bench`):** view encode throughput, fused scan 10k/100k (text/struct/layout/
  code), lazy kNN, full graph fixture sizes 2k/10k, enrichment, memory/RSS, hot-path Δp99 A/B on
  labelled host/governor/load per PR-10; keep failing/loaded runs alongside (never overwrite).
- **Quality metrics:** existing 60-query corpus gate no regression; multi-view corpus ablation
  table (text only / structure / layout / code / fused; with/without enrichment); MRR@10 ≥
  baseline, P@5 targets; graph density/isolated-node stats; threshold calibration frozen; label-
  leak experiment only in offline reference/tests, never runtime training.
- **Private sessions:** `/live-test` rules; GTK3/GTK4 + web document fixtures; `info.coverage`
  (counts and ×2), `browse.coverage_list`, `browse.coverage_alternative`, `browse.related`,
  grouped lists, filter/paging/Enter JumpTo/speech/braille; flag off transcript equality;
  canary/revocation; config migration; no live-session writes.

### 4.4 Risks and deferred items

**Risks and mitigations.**
1. *Threshold/weight transfer:* `τ=0.6` failed on hash corpus; calibrate per encoder/view, freeze
   via versioned params, gate on fixtures, fall back to structural/lexical if graph too sparse.
2. *Hash vector semantics:* lexical/cross-language weakness (0.6 ru P@5 0.5733, cross-language
   mean 0.0026 [C]); fused views may not improve semantics; measure ablations, don't oversell;
   semantic quality waits for optional local model (0.8) or owner decision.
3. *Graph noise/hubs/self-loops:* explicit self-exclusion, degree cap, threshold, deterministic
   tie, redacted exclusion, duplicate ContentKey postings; label-leak protocol only offline;
   avoid using neighbour inference as truth.
4. *Complexity/memory:* full O(U²D) graph cannot run inline; lazy kNN + structural hierarchy in
   runtime; full graph fixture/offline; measure RSS vs logical caps; owner accepts budget.
5. *Privacy/inference:* layout view from NodeFeatures/bounds; code view eligibility; inferred
   neighbour views and semantic alternatives clearly worded/provenanced; never persist raw text;
   canary suite mandatory; no user-content training.
6. *Scope creep/complexity:* keep backend pure crate, no new mode, no WIT, no default bindings,
   flags off by default, all runtime paths off hot path; 0.8 conditional and gated.
7. *Model/licence/size:* 0.8 only after explicit owner decisions; Qwen3/SigLIP/Nomic sizes
   GB-scale and licences unknown [U]; use smaller approved local model and keep hash fallback.
8. *Thesis evidence caveats:* 0.790, IR gains etc are arXiv/CSO-specific with protocol gaps;
   never use as gorca targets; reproduce strict inductive protocol and run own user study.

**Deferred:** heavy encoders/Qwen3/SigLIP/Nomic; training on user data; pixel capture/OCR
(ADR-0002 §10/M24); persistence/label memory/encrypted collection indexes; HNSW/ANN (>1.5×10⁵);
MapSurface/SOM runtime (after PM-11); VR/OpenXR/spatial audio/haptics; RDF/OWL/SHACL; FLF/DLF
output switching; profile SOM; abstractive summaries/VLM; automatic channel changes; default-on
and user-study gates.

### 4.5 Component-to-slice map (all Degtyar math covered)

| Degtyar component | Where implemented | Runtime? |
|---|---|---|
| Four-view model / availability masks / encoders | 0.7a deterministic Layout/Code + existing Text/Struct; 0.8b optional model encoder; 0.8d OCR via facts | 0.7 deterministic only; models 0.8 conditional |
| Projection Eq. (2.1) | 0.7a block-diagonal fixed projection; 0.8c learned `W_m` weight pack | fixed 0.7; learned optional 0.8 |
| Masked fusion Eq. (2.2) | 0.7a `fuse` corrected explicit mask; 0.7b runtime `browse.related` | yes (off by default) |
| `L_mask`, `L_cls`, `L_con` Eq. (2.3)–(2.4) | 0.7a pure eval/reference + Python; 0.8a training/calibration | offline only, no runtime training |
| Similarity graph Eq. (3.1), `τ,kmax`, label-leak diagnostic | 0.7a builder/params/tests + Python; 0.7b lazy runtime; offline full graph/eval | lazy runtime; full graph eval/fixture |
| Modality-separated enrichment Eqs. (3.2)–(3.3) | 0.7a closed-form cosine special case + optional generic matrices/tests; 0.7b ranking-only runtime with provenance; 0.8c learned weight pack | closed-form yes, learned optional 0.8 |
| Theory Thms 1–5 / capacity bound | `gorca-backend` tests + Python reference checks + report §2.3 | offline/verification only |
| Asymmetric full-index/degraded-query & profiles | 0.7b view masks/ranking; 0.7c Uncovered semantic alternative; 0.8b/e evaluation | yes as ranking/alternative, never truth coverage |
| Hierarchical navigation (Louvain/SOM/local walk) | 0.7a helper/reference; 0.7c structural/section grouping; 0.8e deterministic community/gist; SOM/MapSurface post-0.8/PM-11 | structural grouping 0.7; community 0.8; SOM later |
| Metrics 1-NN/IR/F1/recovery/diversity + `D(A)` | 0.7a eval + Python; 0.7b quality gate; 0.8e combined evaluation/user study prep | evaluation only |

---

## 5. Open questions and decisions for owner/architect

| ID | Owner | Question / proposed default | Blocks |
|---|---|---|---|
| **Q-D1** | owner | Confirm scope: 0.7.0 model-free deterministic backend (0.7a+0.7b minimum, 0.7c stretch) vs waiting for model sidecar? Proposed: ship 0.7 model-free, 0.8 conditional. | 0.7 start |
| **Q-D2** | owner/architect | Approve/explicitly reject 0.8 heavy models: Qwen3-Embedding-0.6B, SigLIP 2 Large, Nomic CodeRankEmbed are GB-scale, licences/sizes unverified [U]; which smaller local model, who supplies files, RAM/disk budget, ADR-0002 sidecar? | 0.8b/0.8d |
| **Q-D3** | owner/architect | Are Degtyar's trained projection/attention/β checkpoints and software/data available, under what licence/URL? Needed to reproduce exact 512-d method; otherwise 0.8c uses only our calibrated fixed weights/closed-form cosine enrichment. | 0.8a/0.8c |
| **Q-D4** | architect | Confirm corrected masked fusion semantics (explicit mask, `None` on empty, no finite `-1e9`) and block-diagonal projection/weights in 0.7; confirm `Modality::{Layout,Code,Ocr}` / `EncoderKind` additive design and ContentKey tags keep 0.6 keys/goldens valid. | 0.7a |
| **Q-D5** | owner/architect | Requirement/coverage boundary: keep `req.v1` and `φ/ψ` untouched in 0.7 and use backend only for fusion/ranking/suggestions; defer any `req.v2` using verified OCR/description views to a calibrated version. Confirm. | 0.7a–c |
| **Q-D6** | owner/architect | Confirm **separate semantic score** for `Uncovered` structural fallback (ADR-0036 r1.1 deferred item): exact ordering tuple, target must be `Covered`, wording "related/similar content", new command vs extending `browse.coverage_alternative`; confirm `ψ` and 0.6 goldens unchanged. | 0.7c |
| **Q-D7** | architect | Confirm graph semantics: directed top-k for message passing vs symmetric union/mutual for grouping; edge kind/overlay-only, no `gorca-graph::EdgeKind` change; deterministic tie-break; `similarity.v1` threshold per encoder calibrated on fixtures (not `τ=0.6` by default). | 0.7a/b |
| **Q-D8** | owner/architect | Confirm whether neighbour-derived views may influence ranking and be shown with provenance/disclosure; that they never alter `φ/ψ/status` or become primary facts; whether any 0.8 inferred description is allowed as S4 `Inferred`/`Annotation` fact with `ConfClass`/TTL/anchors and no automatic speech. | 0.7b/0.8d |
| **Q-D9** | owner/architect | Confirm schema 11 `[experimental] semantic_graph` (Base/privacy, restart, safe mode off, default false, effective with `representation` + `related`), new counters/`gorca debug content-export`, no default key bindings, and preview stays off by default. | 0.7b |
| **Q-D10** | owner/architect | Memory/latency budget: existing preview ~124.5 MiB RSS at 96 MiB logical store; accept new content overlay cap (proposed ≤16 MiB) and/or logical budget change? Confirm full graph is fixture/offline only, lazy kNN runtime, no artificial node cap but deadline/abort + disclosure. | 0.7b |
| **Q-D11** | owner/architect | Privacy of new views: layout view from `NodeFeatures`/bounds (no names/lengths? confirm feature list), code view on eligible text, content export field set; can canary corpus include layout/code/fused/graph? Confirm no persistence/model in 0.7. | 0.7a/b |
| **Q-D12** | owner/architect | Hierarchy/SOM: structural sections first in 0.7c; deterministic Louvain only as fallback/0.8; SOM/MapSurface stays gated by PM-11 blind-user study; confirm no runtime SOM in 0.7/0.8 before study. | 0.7c/0.8e |
| **Q-D13** | owner/architect | Evaluation: own blind-user study cohort/protocol for `D(A)` + Degtyar IR/recovery metrics; confirm reported Degtyar numbers are not gorca targets, strict inductive full-index/degraded-query protocol to be reproduced before any marketing claim; TOST/equivalence where claimed. | 0.8e/default-on |
| **Q-D14** | architect | ADR/wording: new ADR number and terminology ("presentation field" vs "content similarity graph"/backend overlay), crate name `gorca-backend`, xtask rule, placement of content-export schema; ensure visible docs avoid calling both graphs "accessibility graph". | 0.7a/b/0.7d |

---

## 6. Evidence index

**Degtyar dissertation (PDF pages, extracted to `/tmp/degtyar/diss.txt` only):**
title p. 1; TOC pp. 2–4; intro/problem/motivation pp. 6–15; related work pp. 16–30; accessibility
graph Def. 1 p. 27; profiles Fig. 1.2 p. 28; encoders Table 2.1 p. 33 and Table 2.2 p. 35; Eq. 2.1
p. 37; masked fusion Eq. 2.2 pp. 38–40; `L_mask` Eq. 2.3 p. 40; loss Eq. 2.4 p. 41; Thm 1 p. 44;
Thm 2 p. 45; capacity Eq. 2.6 p. 46; graph Eq. 3.1 pp. 48–49; attention Eqs. 3.2–3.3 pp. 50–51;
limitation p. 55–56; Thm 3 pp. 54–56; Thm 4 pp. 56–58; Thm 5 p. 58; complexity pp. 59–60;
hierarchical navigation pp. 53–54; dataset pp. 62–66; results Table 4.4 p. 69, profiles p. 70–73,
Table 4.5 p. 72; ablations Table 4.6 p. 74, grid Table 4.7 p. 76, label leak Table 4.8 p. 78;
extra experiments pp. 78–82; Table 4.9 pp. 82–83; IR Tables 4.10–4.11 p. 84; sensitivity Table 4.12
p. 85; summary Table 4.13 p. 86; recommendations pp. 86–88; defense pp. 88–90; conclusions/further
work pp. 92–96; refs [63–67] pp. 102; Appendix A pp. 104–105; Appendix B pp. 106–107.

**Repository files read/verified:** `docs/reports/2026-12-22-math-researcher-dissertation-060.md`;
`docs/adr/0036-math-representation-preview.md`; `docs/user-guide/representation.md`;
`docs/plan/checklists/representation.md`; `docs/status.md:280–314`; ADR-0002 §3, §5–§13;
ADR-0022; ADR-0024; `crates/gorca-represent/src/{lib,math,units,tables,config,field,alternative,eval,export}.rs`;
`crates/gorca-vector/src/lib.rs`; `crates/gorca-features/src/{lib,encoder,hash,privacy,store}.rs`;
`crates/gorca-graph/src/types.rs`; `crates/gorca-model/src/{node.rs,sem/entry.rs,sem/codes.rs,fact.rs}`;
`crates/gorca-fuse/src/s4.rs`; `crates/gorca-fact-api/src/{lib,source,descriptor,grant,router}.rs`;
`crates/gorca-core/src/representation/{mod,worker,related,vectors,commands}.rs`;
`crates/gorca-core/src/chooser/sources/{coverage,related}.rs`;
`crates/gorca-core/src/commands/{table,spec}.rs`; `crates/gorca-config/src/settings.rs:1490`;
`crates/gorca-daemon` wiring/debug exports; `xtask/src/deps.rs`; `tools/research/representation/reference.py`;
`crates/gorca-testkit/fixtures/related_quality.json`; `crates/gorca-core/tests/related_quality.rs`.

**Commands/checks run in scratch (project venv; repository code unchanged):**
masked-softmax precision/all-zero-mask check; parameter-count arithmetic; cosine concentration
`d=512`; NN-flip counterexample; exact graph FLOPs/memory at N=2k/10k/50k; Python replica of
`HashNgramV1` (NFC/whitespace, HMAC-SHA-256, D=256, corpus session key) over
`related_quality.json` for pairwise cosine distribution, threshold edge counts, same/cross-language
means and top-k statistics; reported table/delta arithmetic consistency. No extracted raw text
was saved to the repository; no code was changed and nothing was committed.
