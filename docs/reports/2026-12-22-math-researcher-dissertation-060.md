# Block 0.6.0 "Math and immersive representation (research preview)": dissertation study, mapping to gorca, and preview proposal

Date: 2026-12-22. Author role: math-researcher. Status: advisory research report for the orchestrator
and owner; no repository code was changed and nothing was committed. The dissertation text was
extracted to `/tmp/diss` for reading only; no extracted text is kept in the repository.

Sources read for this report:

- `/www/gorca/Диссертация Некрасов изм. 18.docx.pdf` (99 PDF pages; Russian). Page citations below
  are PDF page numbers; the printed page number equals the PDF page number from p. 2 onward.
- `docs/status.md` (roadmap row 0.6), `docs/plan/phase-3.md`, `docs/plan/phase-3-features.md`
  §10, `docs/adr/0002-multimodal-perception-layer.md`, `0022`, `0024`, `0035`.
- `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md` (the reconstructed
  representation vision; this report builds on it and updates its sequencing).
- Code on `main`: `crates/gorca-graph`, `gorca-model`, `gorca-fuse`, `gorca-fact-api`,
  `gorca-core` (`find`, `review/graph.rs`, `chooser`, `fact_runtime.rs`, `mode.rs`),
  `gorca-mirror`, `gorca-doc`, `gorca-config`, `gorca-cpu`, `gorca-daemon/src/graph_export.rs`.

Tags: **[P]** proven (argument/reference), **[M]** measured earlier and cited, **[C]** computed in
this pass, **[H]** heuristic/proposal, **[U]** unverified.

---

## 0. Answer in one page

- **What the dissertation is.** A formal *ontology-graph model with an accessibility layer* for
  adaptive multimodal educational interfaces, an exact small-set output-channel optimizer, an 8×8
  kolmogorov Self-Organizing Map (SOM) used for profile/context reduction, a normalized interface
  quality metric, a Python/OpenXR prototype, and a 62-participant experiment showing a graph-based
  interface outperforming linear presentation. It is **not** an embeddings/vector-search/point-cloud
  thesis: "group point representations" and semantic fields appear only as cited co-authored work
  [5, 6] used for cosine similarity of associative transitions and as an RDF edge annotation
  (§4.5 p. 61; §2.1 pp. 35–36; Appendix B p. 90).
- **Strongest parts for gorca.** The typed weighted semantic graph, per-element channel-requirement
  vs channel-availability model (φ, ψ), thresholded presentable layer, exact small-set channel
  configuration optimization with a redundancy penalty, edge-ordered navigation (ψ), and the
  evaluation metrics D(A) / ILT / IRS / FASR / SCI / MRE. These fit gorca's existing
  `gorca-graph` seams, `SemEntry`/fusion model, review/chooser and lexical find without changing any
  existing contract.
- **Decisive mathematical defect found [C].** Eq. (4) (p. 38) normalizes φ over the *selected*
  channel set M; the prose (p. 39) says φ is the share of the vertex's requirements covered when
  required channels are absent from M or unavailable. These disagree. On the thesis's own worked
  example (p. 41–42, r = (1.0, 0.3, 0.7), u = (0, 1, 1), k = (1, 1, 1)), printed Eq. (4) gives
  φ = **1.0** for M = {auditory} and M = {auditory, tactile}, and 0.5 for M = all three; Eq. (7)
  can therefore select one available channel and report full accessibility because requirements on
  excluded channels vanish from both numerator and denominator. Fixing the denominator to all
  requirement channels, φ̂ = Σ_{m∈M} r_m u_m k_m / Σ_{m∈C} r_m, gives φ̂({auditory}) = 0.15,
  φ̂({auditory, tactile}) = 0.5, preserves every M = all worked value, and restores the stated
  properties (monotonicity in u, k and in M). **Any gorca port must use the fixed-denominator form
  and document the correction.**
- **Other findings.** The raw Eq. (7) penalty λ|M| is not scale-invariant in |V_s|; the mean
  objective (1/|V_s|) Σ φ − λ|M| is required (200-trial simulation [C]: raw vs normalized M* differs
  in 39–68% of scopes). Eq. (6)'s ∃p,c quantifier makes the relevant layer vacuous over all
  profiles/contexts. The SOM trained on 15-d *user/context* vectors (§3.3 p. 47) is later described
  as clustering *material sections* (§4.5 p. 61), conflating a profile map with a content map. The
  15-d feature list and SOM initialization are not specified. Table 4 reported Cohen d values for
  5 of 6 metrics are not reproducible from the reported means/SDs under pooled SD (≈2× larger;
  MRE matches); no raw data are given. The ontology's "perception speed" property (Table 3 p. 36;
  Appendix B p. 95) is not used by φ or ψ.
- **0.6.0 proposal.** A research preview of a **deterministic, on-device, model-free presentation
  field** over the already-implemented GV-1..GV-5 graph seams, plus an optional ADR-0002-compatible
  RAM-only content-keyed mini vector index (deterministic hashed n-gram encoder). User-visible
  slice: (1) scope coverage/orientation ("what is here; what my active speech/braille channels can
  and cannot convey; what is related/nearest accessible alternative"); (2) related navigation via
  the existing Chooser and JumpTo; (3) stretch: extractive gist/outline. Everything is derived,
  ephemeral, local, off by default behind `[experimental]` flags (schema 10), never touches the
  hot path, and never changes what speech/braille output says about app content (PR-0). No ML
  sidecar, no network, no persistence, no VR/3-D map in 0.6.0.
- **Realistic split.** 0.6.0 minimum: R1 math crate + R2 presentation field/coverage/orientation.
  With normal capacity add R3 minimal `gorca-vector`/`gorca-features` + hashed text/structure
  vectors + R4a related chooser; R4b gist/outline is a stretch or 0.6.x. ONNX/e5 sidecar,
  OCR/SigLIP, MapSurface/SOM, personalization persistence, HNSW/ANN and abstractive summaries are
  later (0.9/1.x), each with its own decision/study.

---

## 1. Structured summary of the dissertation

### 1.1 Bibliographic facts and structure

- Title: "Method of constructing an adaptive immersive multimodal interface based on the user's
  sensory profile" (Russian). Candidate: Nekrasov E. A.; supervisor: Muromtsev D. I.; ITMO
  University, St Petersburg, 2026; specialty 2.3.5. 91 numbered pages (99 PDF pages), 5 chapters,
  conclusion, 69 references, 2 appendices, 8 figures, 4 tables (title page p. 1; TOC pp. 2–3;
  structure p. 15–16).
- Goal (pp. 8–9): dynamically adapt the configuration of output modalities to a user's sensory
  profile and environmental context, in a single formal model that is invariant between stationary
  and immersive (VR) presentation forms. Tasks: domain analysis; ontology-graph model with
  computable accessibility functions; modality-configuration method with fusion-strategy switching;
  SOM parameter-space reduction; normalized quality metric; Python + VR prototype; experimental
  validation with statistical analysis; implementation recommendations.

### 1.2 Chapter 1 — domain analysis and formal problem statement (pp. 17–30)

- Normative requirements (WCAG 2.2 / ISO/IEC 40500:2025, GOST R 52872-2019) are declarative
  principles, not an executable adaptation procedure (pp. 17–18).
- Assistive technologies typically implement a fixed input–output channel pair and do not adapt the
  modality set to the user's sensory profile or changing context (pp. 18–19).
- Multimodal fusion is split into feature-level fusion (FLF) and decision-level fusion (DLF);
  FLF exploits cross-channel dependencies in good conditions, DLF is more robust to degradation of
  one channel (pp. 19–20). Dual-coding theory and multiple-resources model motivate multimodal
  presentation only when the channel set matches the user (p. 21).
- Immersive environments (VR/AR, spatial audio, vibrotactile feedback, sensory substitution) motivate
  form-factor invariance of the model (pp. 21–23).
- Ontologies/knowledge graphs, SOM vs PCA/t-SNE/UMAP, adaptive user interfaces and user modelling
  (pp. 23–26). Comparative Table 1 (p. 27) scores approaches on sensory-profile awareness, channel
  adaptation, semantic structure and form-factor invariance; only the proposed method is marked "+"
  on all four. Gaps are stated on pp. 27–28.
- Formal problem statement (pp. 28–29): construct a mapping from (ontology-graph model, sensory
  profile, context) to an output-channel configuration M* ⊆ M and fusion strategy that maximizes
  relevant accessibility minus channel redundancy, with interpretability, computational feasibility
  and form-factor invariance; evaluate with a normalized metric aggregating productivity,
  comprehension and retention measures; validate statistically on users of different sensory
  profiles.

### 1.3 Chapter 2 — ontology-graph model with accessibility layer (pp. 31–44)

**Graph and layer (Eq. 1–2, p. 31).** Information space is a directed weighted graph
`G = ⟨V, E, W, S⟩`, where V are semantic elements, E directed semantic relations,
`W: E → (0, 1]` edge strength, and `S = ⟨M, P, C, φ⟩` the accessibility layer with modality set
M = {visual, auditory, tactile}, user profiles P, contexts C and vertex accessibility φ.

**Ontology (pp. 32–37).** The layer relies on ontology `O = ⟨C, ≤, R, A, W⟩`: classes with is-a
hierarchy, binary semantic relations, an annotation function A assigning a modality-requirement
vector r(v), and a weight function W. Graph vertices are instances (ABox), edges relation instances;
the ontology classes/properties are the TBox. Two orthogonal, non-disjoint axes: modality facets
(textual, visual, formal) and type/role (Definition, Textual explanation, Formula, Source code,
Function graph, Diagram, Geometric figure, Illustration, Table = visual + textual, Worked example,
Exercise). Service classes: Sensory channel (visual/auditory/tactile individuals), Requirement
(n-ary per channel), Sensory profile, Channel capability. Totals (p. 37): 19 classes (1 root + 3
facets + 11 type/role + 4 service); 9 semantic object properties with inverses (17 total) plus 3
structural object properties and 3 data properties; edge weight and cosine similarity are
`owl:Axiom` annotations. Table 2 (p. 35) lists the 9 relations: accompanies, refines, illustrates,
contains (transitive), is applied in, refers to, precedes (transitive), generalizes (transitive),
associated with (symmetric). Table 3 (p. 36) gives data properties: requirement `value ∈ [0,1]`
(degree of reliance), `perception speed ∈ [0,1]`, channel `level ∈ [0,1]`, edge weight (0,1],
cosine similarity [−1,1]. Axioms (pp. 36–37) include non-disjoint facets/roles, disjoint service
classes, functional per-channel characteristics, range restrictions; OWL 2 DL is used for
consistency/inference and SHACL for checks inexpressible in OWL (domain/range of relations,
cardinality, acyclicity of the three transitive relations). Competence questions (pp. 37–38):
which elements are inaccessible (φ < θ), along which relations a target is reachable while
preserving accessibility, which elements demand high visual load, presentation order respecting
`precedes`, and semantically nearest elements by `associated with`. Appendix B (pp. 90–99) gives the
full Turtle OWL 2 DL specification (prefix `https://w3id.org/aimi#`, version 1.1.0, CC BY 4.0) and
SHACL shapes including SPARQL acyclicity and uniqueness checks.

**Vector descriptions and accessibility functions (pp. 38–40).**

- `r(v) = (r_vis, r_aud, r_tact)` — reliance of element v on each channel (Eq. 3, p. 38).
- `u(p) ∈ [0,1]^3` — user's channel preservation (0 unavailable, 1 fully preserved).
- `k(c) ∈ [0,1]^3` — channel applicability in environmental context.
- Vertex accessibility (Eq. 4, p. 38):

  `φ(v, M, p, c) = [Σ_{m∈M} r_m(v) u_m(p) k_m(c)] / [Σ_{m∈M} r_m(v)]`

- Edge accessibility (Eq. 5, p. 39): `ψ(e, M, p, c) = W(e) · min{φ(v_i), φ(v_j)}` for
  `e = (v_i, v_j)`.
- Stated properties (pp. 39–40): φ ∈ [0,1]; monotone non-decreasing in each u_m and k_m; φ = 1 when
  all required channels are in M and fully available; φ = 0 when all required channels are
  unavailable; ψ ≤ min{φ(v_i), φ(v_j)}; ψ = 0 if either endpoint is 0; monotone in endpoint
  accessibility; subgraph consistency.
- Relevant layer (Eq. 6, p. 40): `V_s = { v ∈ V | ∃ M, p, c : φ(v, M, p, c) > θ_v }`, with
  `θ_v ∈ (0, 1]` a tunable threshold.

**Worked fragment (pp. 41–43).** For "Function graph" with `r = (1.0, 0.3, 0.7)` presented with all
three channels and neutral `k = (1, 1, 1)`: control `u = (1, 1, 1)` gives φ = 1.00; partial vision
`u = (0.5, 1, 1)` gives 0.75; unavailable vision `u = (0, 1, 1)` gives 0.50. At θ = 0.6 the last
profile excludes the element and calls for reconfiguration (transfer to tactile-spatial or
structural substitution). For "Formula → Function graph" with W = 0.9, formula vector
`r = (0.9, 0.5, 0.3)` gives φ = 0.47 and ψ = 0.9 · min{0.47, 0.50} = 0.42, motivating reordered
navigation along the more accessible audio/tactile path.

**Mathematical verification of Chapter 2 [C] (see §1.7 for details).** Eq. (4) as printed
normalizes over M only; this contradicts the prose on p. 39 and the optimization over M in Eq. (7).
The fixed-denominator version is the coherent port target. Also `∃p,c` in Eq. (6) makes the relevant
layer quantify over hypothetical users/contexts rather than the current one.

### 1.4 Chapter 3 — method (pp. 45–54)

- **Channel configuration (Eq. 7, p. 45):**

  `M*(p, c) = argmax_{M ⊆ {vis, aud, tact}, M ≠ ∅} [ Σ_{v∈V_s} φ(v, M, p, c) − λ |M| ]`

  `λ` penalizes channel redundancy in accessibility units per channel. Since |M| = 3, there are 7
  non-empty subsets; brute force finds the exact global optimum. Complexity (p. 46):
  `O(2^{|M|} · |V_s| · |M|)`, linear in |V_s| for fixed 3 channels. λ working range [0.1, 0.3]
  claimed from sensitivity analysis (no data shown); beyond it channels are over- or
  under-connected. The text notes that for larger |M| a greedy or branch-and-bound procedure could
  use "monotonicity of accessibility in channel composition" (p. 47) — true only for the
  fixed-denominator formula, false for printed Eq. (4). The objective is a configuration-quality
  criterion, not a reinforcement-learning reward; weights are not updated.
- **Fusion strategy switching (p. 47).** FLF is preferred when channels are preserved/applicable;
  when channel metrics drop below unspecified thresholds, switch to DLF whose independent channel
  processing limits error propagation. The switching rule is qualitative; thresholds, hysteresis and
  a formal decision rule are not given.
- **SOM parameter reduction (pp. 47–49).** A 15-dimensional parameter vector combines sensory
  profile components, context characteristics and derived features (the 9 derived features are not
  enumerated). An 8×8 SOM maps it to a 2-D grid; weights update by
  `w_i ← w_i + α(t) h_{ci}(t) (x − w_i)` with Gaussian neighbourhood and decaying α(t), σ(t) (p. 48).
  Quality: quantization error (mean distance to BMU) and topographic error (fraction of inputs
  whose first/second BMUs are not grid-neighbours) (p. 49). The U-matrix exposes clusters.
  Dual use: visual analysis of profile space and reduction to a winning node. The thesis states
  the SOM is not claimed as independent novelty; the novelty is its inclusion in the method for
  stable reduction and profile interpretation (p. 48).
- **Normalized quality metric (Eq. 8, pp. 49–50):**
  `D(A) = sqrt( Σ_i w_i ( (a_i − ã_{i,max}) / (ã_{i,max} − ã_{i,min}) )² )`,
  `A = (ILT, IRS, FASR, SCI, MRE)`, `Σ w_i = 1`, equal weights by default. D = 0 at the best values,
  D = 1 at the acceptability boundary, provided measured values lie within the normalized interval.
  It is explicitly a methodological reporting metric; conclusions are drawn from the private
  metrics (p. 50).
- **Generalized scheme and argument (pp. 50–53).** The components form one chain: graph
  representation → quantitative accessibility → relevant layer → exact channel choice →
  fusion-strategy adaptation → SOM profile reduction → quality feedback; invariant to
  presentation form factor. This is an argumentative narrative rather than additional theorems.

### 1.5 Chapter 4 — software prototype (pp. 55–63)

- Functional and non-functional requirements (pp. 55–56): load/store ontology graph; sensory profile
  and context; compute vertex/edge accessibility and relevant layer; choose M* and fusion strategy;
  present in stationary and VR forms; reduce parameter space; log telemetry for metrics.
  Non-functional: reproducibility for identical inputs, extensibility without core changes,
  modularity through explicit interfaces, portability across forms.
- Three-level architecture (pp. 56–57): (1) data/models: G, u(p), k(c); (2) processing/integration:
  φ, ψ, SOM reduction, M*, D(A); (3) presentation/interaction: graph renderer, VR renderer, speech
  output, tactile feedback. The same M* and relevant layer feed both renderers; a feedback loop
  recomputes M* on context change.
- Implementation (pp. 58–59): Python 3.11, NetworkX for the graph, RDF/OWL tooling for the ontology
  layer, NumPy/SciPy for the SOM, Web Speech API for audio, Gamepad API and VR devices for tactile
  feedback, OpenXR for the 3-D scene; RDF loaded into an in-memory typed graph at start-up;
  direct brute force over the 7 subsets; structured telemetry log.
- Stationary/immersive presentation (pp. 59–60): both use the same M* and relevant layer, differing
  only in physical output; navigation lists outgoing edges into the relevant layer sorted by
  descending ψ; keyboard/AI-assist in stationary form, gaze/controller selection in VR; selected
  channels determine how current element and transitions are presented.
- SOM for navigation (pp. 60–62): at session start the user/context vector is projected onto the
  8×8 map; the winning node/cluster sets default channel configuration, ordering/highlighting and
  starting region. A winner move within a cluster is a smooth adjustment; crossing a high ridge of
  the U-matrix is a qualitative strategy change. Macro-navigation presents map clusters said to
  correspond to major material sections; micro-navigation walks graph edges ordered by
  accessibility plus associative transitions ranked by cosine similarity of "group point
  representations" [5, 6] (p. 61). The UML-lecture example lists clusters "Basics / Relations / OOP
  / Example" and says the path "Aggregation → Composition" takes 2 actions instead of 15 linear
  steps (pp. 61–62).
- Complexity/reproducibility (pp. 62–63): configuration selection costs negligible time for tens to
  hundreds of elements; deterministic selection for fixed inputs; SOM training fixed initial state;
  telemetry allows metric recomputation.

### 1.6 Chapter 5 — experimental study (pp. 64–77)

- Hypotheses (pp. 64–65): H1 graph interface significantly outperforms linear on productivity,
  comprehension, retention; H2 the advantage persists in all three sensory-profile groups; H3
  immersive-form metrics are statistically equivalent to stationary (form-factor invariance).
  Mixed design: sensory profile between-subjects, interface type within-subjects, order
  counterbalanced.
- Sample (p. 65): 62 participants — A blind (unavailable visual channel, n = 21); B partial vision
  (visual preservation 0.3–0.7, n = 20); C control with all channels preserved (n = 21).
- Conditions (p. 66): linear (screen-reader sequential), combined (linear + tactile), proposed graph
  (semantic graph with automatic channel configuration); identical content in all conditions.
- Metrics (pp. 66, 89): ILT interface learning time (min, lower better); IRS mean item retrieval
  speed (s, lower better); FASR fragment access success rate (ratio, higher better); SCI structural
  comprehension index (ratio, higher better); MRE material retention estimate via 7-day retest
  (ratio, higher better); NASA-TLX subjective workload (0–100, lower better).
- Statistics (p. 67): two-factor ANOVA (profile × interface), Tukey post hoc, Holm–Bonferroni
  correction, Cohen d effect sizes; Shapiro–Wilk, Levene, Mauchly sphericity with
  Greenhouse–Geisser correction; significance p < 0.05 (p < 0.01 flagged).
- Results (Table 4, pp. 67–68): graph vs linear (mean ± SD): ILT 8.4 ± 2.3 vs 14.2 ± 3.1 (reported
  d = 0.89); IRS 12.1 ± 3.8 vs 23.7 ± 6.4 (d = 1.14); FASR 0.84 ± 0.09 vs 0.62 ± 0.14 (d = 0.92);
  SCI 0.79 ± 0.08 vs 0.58 ± 0.13 (d = 1.03); MRE 0.71 ± 0.08 vs 0.53 ± 0.11 (d = 1.87); NASA-TLX
  42.1 ± 9.5 vs 68.3 ± 12.1 (d = 1.21). Combined condition lies between. Text claims >40% improvement
  in ILT/IRS and large effects; H1/H2 stated confirmed (p. 77).
- SOM analysis (pp. 70–72): 8×8 SOM on the 15-d space preliminarily separates three clusters whose
  relative placement matches the profile groups; cluster stability needs separate checking
  (acknowledged p. 70, 76).
- VR test (p. 72): same 62 participants; no statistically significant differences between
  stationary and immersive forms (p > 0.15 on all metrics); the text correctly notes that a
  Two One-Sided Tests (TOST) equivalence test is required to claim equivalence, and that
  non-significance does not prove invariance or isolate the channel-matching effect.
- Discussion/limitations (pp. 72–74): one subject domain (structured educational material),
  sample size limits interaction analysis, within-subject design with the same material confounds
  interface and learning/retest effects, several factors vary together, not all statistics
  (F, df, p, confidence intervals) are reported, TOST missing. Methodical recommendations (pp.
  75–76): build ontology-graph model with expert requirements calibrated empirically; set profiles
  and thresholds (use SOM cluster prototypes for defaults; λ from [0.1, 0.3] tuned with D(A));
  integrate stationary form first then immersive; recalibrate periodically.

### 1.7 Mathematical verification and internal-consistency checks [C]

Scripts were run in scratch (`/tmp`, not committed) with the project venv. Results:

| Check | Computed result | Implication |
|---|---|---|
| Eq. (4) on worked example (M = all three), r = (1.0, 0.3, 0.7), k = 1 | u = (1,1,1) → 1.0; (0.5,1,1) → 0.75; (0,1,1) → 0.5 | Reproduces p. 41–42 exactly |
| Formula vertex r = (0.9, 0.5, 0.3), u = (0,1,1), M = all | φ = 8/17 ≈ 0.470588; ψ = 0.9 · min(0.470588, 0.5) = 36/85 ≈ 0.423529 | Reproduces p. 42 rounding 0.47 / 0.42 |
| Printed Eq. (4) vs fixed denominator on the worked example, blind profile u = (0,1,1) | printed: M = {tact} = 1.0, {aud} = 1.0, {aud,tact} = 1.0, {all} = 0.5; fixed: {tact} = 0.35, {aud} = 0.15, {aud,tact} = 0.5, {all} = 0.5 | Printed denominator removes excluded requirements; prose "share of covered requirements" (p. 39) holds only with fixed denominator. Printed M* can report full accessibility from one channel |
| Non-monotonicity in M of printed formula | r = (1,1,0), u = (1,1,1), k = (1,0,1): φ({vis}) = 1.0, φ({vis,aud}) = 0.5 | Adding a channel can reduce printed φ; fixed denominator is monotone in M (each added term non-negative) |
| Eq. (6) with ∃p,c | Choosing u = k = 1 makes φ = 1 for every vertex with Σ r > 0 | Relevant layer must fix current p,c (and a policy for M); otherwise threshold is vacuous |
| Raw Eq. (7) vs mean-normalized objective, random scopes, λ = 0.2, 200 trials per n (fixed-denominator φ) | M* differs in 136/200 (68%) scopes at n = 6, 78/200 (39%) at n = 50, 85/200 (42%) at n = 500, 78/200 (39%) at n = 5000; mean channel count raw ≈ 2.5–2.6 vs normalized ≈ 1.7–2.1 | Raw Σφ penalty λ|M| is not scale-invariant in |V_s|; use mean objective for portability across scope sizes |
| Q16 test values with storage denominator 65535 (matching 0..=1.0) | 0.5 → 32768; 0.75 → 49151; 1.0 → 65535; 8/17 → 30840 (exact); 36/85 → 27756 (exact); 0.9 → 58982 | Good exact test vectors for the Rust/Python reference (runtime Q16 convention `Q = 1<<16` as in `gorca-plugin-sched`) |
| Table 4 Cohen d vs pooled-SD recomputation | ILT: pooled d ≈ 2.125 vs reported 0.89; IRS 2.204 vs 1.14; FASR 1.869 vs 0.92; SCI 1.946 vs 1.03; MRE 1.872 vs 1.87 (matches); NASA-TLX 2.409 vs 1.21 | Reported d values are not reproducible from reported means/SDs for 5 of 6 metrics under the standard pooled definition (ratio ≈ 0.42–0.53; MRE ≈ 1.0). Could be a different definition/paired SD or a table error; raw data absent. Treat thesis effect sizes as reported claims, not verified constants |
| Ontology counts (p. 37 vs Appendix B) | 19 classes; 9 semantic object properties + 8 inverses = 17; 3 structural; 3 data; weight/cosine annotations; SHACL shapes present | Counts match the appendix text |
| Perception speed usage | Exists in ontology Table 3 / Appendix B as requirement property; appears in neither Eq. (4), Eq. (5), Eq. (7) nor ψ | Unused in the model; future extensions must not claim otherwise |
| SOM input vs navigation narrative | §3.3 (p. 47) and §4.5 (p. 60) train SOM on 15-d user/context vector; §4.5 (p. 61) presents map clusters as major material sections ("Basics", "Relations", "OOP", "Example") | A profile SOM and a content SOM are two different maps; the prototype description conflates them; 9 derived features unspecified; SOM initialization not given |
| FLF/DLF switch | §3.2 p. 47 gives no numeric thresholds or rule beyond "below a threshold" | Not implementable as written; qualitative only |
| λ sensitivity [0.1, 0.3] | No data table in the thesis; only statement | Heuristic; recalibrate per gorca scope normalization |
| D(A) bounds | D = 0 iff all metrics at best; D = 1 at boundary if each normalized deviation in [0,1]; if a metric is worse than ã_min, D > 1 unless clipped | Reporting metric only; not runtime; NASA-TLX is separate |

Nothing in the dissertation was found to require hidden learning or remote inference; its "ML"
elements are the SOM (profile reduction) and statistical analysis (ANOVA etc.), not neural encoders
or vector search.

---

## 2. Mapping to gorca's existing architecture

### 2.1 What exists on `main` (verified this pass)

| Area | State and evidence |
|---|---|
| Semantic model and fusion | `crates/gorca-model` (`SemEntry`, `SemRole`, `RelationKind` 8 variants at `node.rs:230`), `gorca-fuse` (registers, stratified S0–S4 fusion, evidence side table, confidence classes, taint, TTL, `explain`, IVM). `RelationKind` is limited to AT-SPI-style relations (`LabelledBy`, `LabelFor`, `Controls`, `ControlledBy`, `FlowsTo`, `FlowsFrom`, `DescribedBy`, `MemberOf`); no weighted graph or channel requirements. |
| Fact runtime (ADR-0024) | `gorca-fact-api` contract + `gorca-core/src/fact_runtime.rs` (M23-0) landed and wired for app/doc writers and plugin S4 facts; per-writer `FactPort`, coalescing/token buckets, scope router, TTL wheel, grant/quarantine, fail-closed lookup. Measured in `docs/reports/2026-12-21-wasm-engineer-m23-0-core-wiring.md`: offer p99 0.327–0.423 µs; slice wall p99 6.09 µs; combined M-14 admission 3.224 µs p99 (fails 1 µs loaded-host budget); M-11a pre-existing loaded-host failure. Useful later for non-primary ML facts; not needed for a derived 0.6.0 projection. |
| Graph seams GV-1..GV-5 (ADR-0035 §2.10) | **Implemented** in `crates/gorca-graph` (3.4k lines): `StablePath` (`types.rs:118`), `NodeFeatures` ≤ 64 B (`types.rs:135`), CSR `GraphSnapshot` (`types.rs:257`, `build.rs:90`), `EdgeKind` = Child, FlowNext, LabelledBy, DescribedBy, Controls, FlowsTo, GeomBelow, GeomRightOf (`types.rs:191`), deterministic JSONL export (`export.rs:12`), privacy redaction X-5/X-7/X-11 (`privacy.rs`). Providers: mirror (`gorca-mirror/src/graph.rs:18,42`), web document (`gorca-doc/src/web/graph.rs:115,126`), Reader desktop/document/surface (`gorca-core/src/review/graph.rs:129,134`); `ReviewMsg::JumpTo` (`gorca-core/src/review/mod.rs:85`); CLI `gorca debug graph-export` (`gorca-daemon/src/graph_export.rs`). Acceptance `docs/reports/2026-12-21-test-engineer-m21-s17-final.md`: G1 snapshot build 10k median 2.404 / p99 3.115 ms, 100k median 22.465 / p99 23.511 ms (synthetic balanced tree); G2 stable-path recall 96.7%; G3 two exports byte-equal 2601 B; G4 where/caret p99 0.0007/0.0033 ms; R1 p99 2.143 µs; R2 document p99 199.725 µs / text 373 ns. **No weights, requirements, coverage, or vectors are present.** |
| Review / browse / navigation | `gorca-core/src/review/` one cursor over Object/Document/Screen, `ReviewLines`, `JumpTo`; `WebDoc` arena + treap order; browse virtual cursor; `Mode` enum (`mode.rs:69`) with Focus, Browse, Review, Chooser, Prompt, PassThrough, InputHelp. |
| Chooser UI | `ChooserSource` trait (`chooser/source.rs:18`), registry, categories, paging, async `PageRequest`/listener, `Mode::Chooser`. This is the natural result UI for preview lists; no new mode needed. |
| Lexical find | `gorca-core/src/find/` folded substring search over document/review surfaces, lazy per-revision index, secrets replaced by NUL sentinels, inline/text window limit 16k scalars, max 8M scalars, worker job cancellation. No semantic/dense search. |
| Configuration | `gorca-config` schema 9 (`settings.rs:10`), typed rows/defaults/classification (Base vs profile/vendor, privacy flags), safe-mode support. Plugins `enabled = false` and vactions off by default; no `[experimental]`/preview section yet. Owner preview flags via config/service env are an operational convention, not a schema section. |
| CPU dispatch | `gorca-cpu` runtime feature detection + kernel table; only three UTF-8 kernels implemented; no dot/cosine/top-k/BMM kernels. ADR-0027 partial. |
| Absent / not started | All ADR-0002 perception crates (`gorca-features`, `gorca-vector`, `gorca-map`, `gorca-perceive-*`, `gorca-models`), any vector index/embedding/ANN, SOM/MapSurface, point cloud, extractive summaries/strata, graph walk/PPR/salience, personalization, statistical TTL/worthiness models. M23 browser bus, M24 local inference facts, M25 annotations are milestones only. `docs/plan/phase-3.md` §10 places the math vision as deferred; code is authoritative. |

### 2.2 Concept-by-concept mapping (thesis → gorca)

| Thesis construct (pages) | gorca today | Gap / status | 0.6.0 treatment |
|---|---|---|---|
| `G = ⟨V,E,W,S⟩` (Eq. 1 p. 31) | `GraphSnapshot` V/E/EdgeKind CSR; `SemEntry` state; no W/S | V,E present; weights/layer missing | Keep `gorca-graph` unchanged; add derived `PresentationSnapshot` overlay in new neutral crate |
| Ontology `O = ⟨C,≤,R,A,W⟩`, TBox/ABox, OWL 2 DL + SHACL (pp. 32–37, 90–99) | `SemRole` (78+ roles), 8 `RelationKind`, web roles, doc tree; no RDF/OWL/SHACL | No RDF stack; generic relation vocabulary partial | Use concepts only: versioned role/requirement and edge-kind/weight tables in Rust; no OWL reasoner/SHACL runtime; optional deterministic graph checks (acyclicity/cardinality) if needed |
| Requirement vector `r(v)` (Eq. 3 p. 38; Table 3 p. 36) | `NodeFeatures` has role, flags, lengths, hashes, child count, bounds; no requirement vector | Missing; raw text deliberately absent from feature record | Deterministic `RequirementTable` v1 over `NodeFeatures` (role, flags, name/desc/text lengths) → quantized `[speech, braille, layout]`; no raw text needed |
| Profile `u(p)` / context `k(c)` (p. 38) | User settings (speech, `braille.enabled`, `sounds.enabled`, profiles/ADR-0016), service availability | No sensory/context sensor vector | `u` = live channel availability (speech; braille if enabled and ready; layout capability = 0); `k = 1` (no environment sensing); never override user channel choices |
| `φ` (Eq. 4) / properties (pp. 38–40) | — | Implement with **fixed denominator** correction; Q16; redacted/zero-requirement rules | Core of `gorca-represent`; test vector from thesis examples and counterexample |
| `ψ(e) = W(e)·min(φ_i,φ_j)` (Eq. 5 p. 39) | Unweighted `EdgeKind`; relation reverse index in fuse | Missing | Deterministic weight table W(e) from edge kind/structural evidence (+ provenance later); ψ Q16; ordering and "nearest accessible alternative" |
| Relevant layer `V_s` (Eq. 6 p. 40) | — | Quantifier ambiguity | Replace by *presentable layer* under fixed current policy/profile and θ; do not call it user relevance; keep salience separate |
| `M*` optimization (Eq. 7 p. 45) | Channel settings chosen by user; no optimizer | Missing; literal port harmful/scale-dependent | Implement exact diagnostic/validation in `gorca-represent`; mean-normalized objective λ; advisory only — never auto-disable braille/speech; later per-element strategy if justified |
| FLF/DLF switch (p. 47) | Input-side fusion is `gorca-fuse` strata + confidence/binding; output channels are not redundant sensors | Not applicable as stated; thresholds absent | Do not implement; keep input fusion as is; early/late modality fusion for embeddings only if/when ML vectors exist |
| SOM 8×8 on 15-d (pp. 47–49, 60–62) | No map; ADR-0002 MapSurface/SOM spec; vision report content SOM proposal | Missing; profile feature list unspecified; profile vs content map conflated | Not in 0.6.0; content map only after PM-11 blind-user study (ADR-0002 Phase 4); reject profile SOM for lack of data/reproducibility |
| `D(A)` metric (Eq. 8 p. 49; Appendix A p. 89) | Existing latency/quality gates and benchmarks; no unified D(A) | Missing as a metric | Use in research harness for preview/user-study evaluation only; not runtime; note d discrepancy |
| Prototype 3-layer architecture (pp. 55–63) | Model/facts → core actors/IVM → PresIr/output; chooser/review/graph seams | Seams exist; no representation layer | New core module + neutral crates; use Chooser + JumpTo + PresIr append-only Reason; no RDF/OpenXR |
| Experiment (pp. 64–77) | No representation user study yet; 0.9/1.0 gates require blind testers | Missing | Preview metrics + later blind-user study; do not import thesis effect sizes as proven |

### 2.3 What is applicable, what is theoretical/out of scope for a usable preview

**Applicable now (with correction):** typed weighted graph layer, per-element requirement/coverage
vectors, φ/ψ, presentable layer, exact small-set configuration as a diagnostic, edge-ordered and
gap-aware navigation, evaluation metrics. The existing GV-1..GV-5 snapshot already supplies role,
flags, lengths, geometry and typed edges *without raw text*, so a coverage/orientation preview can
run purely on `NodeFeatures` with zero new text exposure.

**Applicable with adaptation:** "channel availability" becomes gorca's enabled output channels
(speech, braille) plus a non-served `layout/visual` requirement dimension (u = 0) that names
information not yet converted to text/description; "relevant layer" becomes a presentability
threshold, not user-task relevance; `M*` becomes a diagnostic, not automatic channel switching.

**Theoretical / out of scope for 0.6.0:** VR/OpenXR/3-D scenes, Gamepad/vibration haptics, Web
Speech API, RDF/OWL/SHACL runtime and reasoner, 15-d profile SOM (features unspecified, no data),
FLF/DLF switching thresholds, automatic channel disabling against user settings, thesis's
uncorrected Eq. (4)/(7).

**Later, contract-compatible:** ONNX/`gorca-perceive` sidecar with e5-small (ADR-0002 Phase 1),
label memory (Phase 2), OCR/SigLIP pixels (Phase 3, blocked on §10), MapSurface/content SOM
(Phase 4, gated by PM-11), HNSW above 1.5×10⁵ (Phase 5), personalization persistence, M25
abstractive annotations.

### 2.4 Existing constraints that bind the design

- **R3 non-blocking:** no graph projection, vectorization, similarity scan or summary on the
  key→speech path; all heavy work on `cpu`/workers with deadlines and epoch cancellation; Reader
  reads immutable published snapshots.
- **Truth vs view:** facts/registers/IVM are authoritative; the presentation field, vectors and
  scores are derived projections that never write truth or change activation.
- **PR-0…PR-5 (ADR-0002 §6):** output never filtered; eligibility policy runs before any content key
  is computed; vectors have the privacy class of their input; local only; RAM by default;
  stateless sidecar (not in 0.6.0). X-1..X-11 exclusions apply to anything embedded/keyed.
- **No remote ML / no leaks:** no network client in production graph; no telemetry carrying content,
  vectors or full keys; logs at most key prefix; no persistent files for preview.
- **Existing gates:** key→speech p99 < 15 ms; delta gate Δp99 ≤ 0.2–0.5 ms under background work;
  safe mode and config layers; GV G1–G4 number/byte fixtures must not regress; no connector types
  in core; neutral crates tokio-free; `xtask deps` rules.

---

## 3. Proposal for a 0.6.0 research preview

### 3.1 Product statement and non-goals

**Preview statement (user-visible):** with `[experimental] representation = true`, gorca computes a
local, deterministic *presentation field* for the current scope (focused window, web document,
review scope or desktop) and lets the user inspect it through the existing Chooser/review flow:

1. **Coverage/orientation** — what the scope contains (landmarks/headings, counts, structures) and
   how much of each element's content is conveyable by the user's currently enabled output channels
   (speech, braille); which elements are only partially covered or uncovered (e.g. figures without
   descriptions), and which semantic neighbours/edges lead to a covered alternative (nearest
   accessible alternative via LabelledBy/DescribedBy/structure).
2. **Related** (if R3/R4a land) — a chooser of semantically related blocks/sections ranked from a
   local RAM-only content-vector point cloud (deterministic hashed n-gram vectors, no ML model),
   optionally combined with bounded graph proximity; selecting an item jumps via `JumpTo`.
3. **Gist/outline** (stretch) — extractive MMR summary of the scope (title/landmarks, counts,
   1–3 salient blocks) with mandatory scope/length notice and expand command.

All preview output is ephemeral derived state; normal screen-reader output is unchanged (PR-0).

**Non-goals for 0.6.0:** VR/OpenXR/3-D audio/haptics; visual or spatial map (`MapSurface`),
OCR/pixels, image captioning, ONNX/perceive sidecar, e5/SigLIP models, label memory/persistence,
personalization, HNSW/ANN, OWL/RDF runtime, automatic enabling/disabling of user channels, FLF/DLF
switching, profile SOM, graph narrative default-on. These stay later slices.

### 3.2 Formal model: the presentation field

Let a scope `S` have an existing `GraphSnapshot` `G = (V, E, τ)` with CSR adjacency (indices
0..n−1), node feature records `NodeFeatures`, and edge kinds τ. Define the derived field

`F = (G, C, r, u, k, W, φ, ψ, θ, s)`.

**Channels.** `C = {speech, braille, layout}` ordered deterministically. `speech` and `braille` are
output channels; `layout` is a *requirement dimension with no gorca output capability* (u_layout =
0) representing visual/spatial information that is not yet converted to text/description. It is
kept so uncovered elements receive an honest low coverage instead of being ignored. Future
extensions (spatial audio, haptic display, OCR-derived description service) add channels or change
requirements, not the formula.

**Availability and context.** `u ∈ [0,1]^3` is derived from live state and settings:
`u_speech = 1` when a speech backend is available; `u_braille = 1` iff braille is enabled and the
helper/service is Ready, else 0; `u_layout = 0`. `k = (1, 1, 1)` in 0.6.0: gorca does not sense
noise/lighting and must not invent context; the vector is part of the schema for future explicit
user/profile context. User settings always take precedence: availability reflects what the user
enabled; the preview never turns channels off or on.

**Requirement vector.** `r(v) = (r_speech, r_braille, r_layout) ∈ [0,1]^3` is computed from a
versioned deterministic table over `NodeFeatures` (role, semantic flags, `name_len`, `desc_len`,
`text_len`, `child_count`, depth buckets), never from raw text in R2. Rules are heuristics [H],
illustrative initial values (calibrate on fixtures before ship):

| Role class (SemRole / semantic class) | r_speech | r_braille | r_layout | Rationale |
|---|---|---|---|---|
| Text-like: paragraph, heading, static text, list item, link, button/control label, entry (text) | 1.0 | 0.0–0.3 | 0 | Speech conveys text fully; small braille requirement only where exact spelling/formatting matters |
| Table/grid/row/cell with structure | 0.7 | 0.6 | 0.1–0.3 | Speech gives cell content with row/col navigation; braille gives 2-D structure |
| Math/formula | 0.5 | 0.8 | 0.2 | Plain speech ambiguous; math braille important; layout residual |
| Image/figure/diagram with non-empty description/name | 0.8 | 0.2 | 0.0–0.2 | Description is text; partial residual if only a short name |
| Image/figure/diagram with no description/name | 0.0 | 0.0 | 1.0 | Visual/spatial content has no text alternative → coverage 0 |
| Canvas/custom graphic/media without transcript | 0.0 | 0.0 | 1.0 | Requires description/OCR service later |
| Structural/container/unknown/no-content nodes | excluded (`Σr = 0`) | | | Not scored; navigable structure; redacted nodes are excluded from diagnostics, never reported as uncovered |

Rules use `Unknown ≠ Absent` (fuse principle): a missing length because the node was not fetched is
`Unknown`, not proof of missing description; coverage diagnostics distinguish `Unknown` from
`Absent`. Redacted nodes (`NodeFeatures.redacted`, X-5/X-7/X-11) carry zero requirements and are
excluded from coverage lists; they remain fully navigable and speakable per PR-0.

**Accessibility / coverage (corrected Eq. 4).** For a nonempty presented channel set `M ⊆ C` and
`R(v) = Σ_{m∈C} r_m(v) > 0`:

`φ(v, M, p, c) = [ Σ_{m∈M} r_m(v) u_m(p) k_m(c) ] / R(v)`.

Use Q16 fixed point internally (`Q = 1<<16`, matching `gorca-plugin-sched`), serialized as u8/u16
with explicit denominators (requirement u8 /255; coverage u16 /65535; round half up). The
denominator is over **all** channels C, fixing the defect of printed Eq. (4) (§1.7). Properties:

- **P1 [P]:** For r ≥ 0, R > 0 and u, k ∈ [0,1], φ ∈ [0,1]; monotone non-decreasing in each u_m,
  k_m and in M (adding a channel adds a non-negative term with fixed denominator); φ = 1 iff all
  required channels are included and fully available; φ = 0 iff no required channel contributes.
- **P2 [P]:** Printed Eq. (4) disagrees with the prose and with the worked example under
  optimization; counterexample values are in §1.7. All M = all-three worked values are preserved
  by φ. Any implementation copying Eq. (4) literally is rejected by a unit test.

**Edge weights.** `W(e) ∈ (0,1]` in Q8 (1..255) from a versioned deterministic table:

`W(e) = clamp(α_τ · c_struct · f_redact, 1/255, 1)` (with a provenance/confidence factor
`c_prov ∈ [0.7,1]` added in a later slice when core supplies binding quality from the fuse side
table). Initial kind priors `α`: Child 0.9, FlowNext 0.8, LabelledBy 0.95, DescribedBy 0.9,
Controls 0.85, FlowsTo 0.8, GeomBelow/GeomRightOf 0.5; `c_struct` penalises unknown/weakly
structured nodes; redacted nodes excluded. These priors are [H]; calibrate on fixtures. Derived
semantic edges (e.g. `associatedWith` from content vectors) use their own weights (for cosine
`0.5 + 0.5·cos`); they live in the presentation overlay, not in `gorca-graph`'s `EdgeKind`.

**Edge accessibility.** `ψ(e) = W(e) · min{φ(v_i), φ(v_j)}` (Q16). **P3 [P]:** `ψ ≤ W` and
`ψ ≤ min φ`; ψ = 0 iff at least one endpoint has φ = 0; monotone in endpoint coverage and W;
therefore ordering edges by descending ψ (tie-break by edge kind ordinal, then target index) never
prefers a path through an uncovered endpoint over a covered one. Subgraph accessibility is bounded
by endpoints and edges, matching the thesis's consistency intent.

**Presentable layer.** `V_pres = { v | R(v) > 0 ∧ φ(v, M_cur) ≥ θ }`, where `M_cur = {m | u_m > 0}`
(active enabled channels; speech, optionally braille) and θ default 0.5 (Q16 32768, configurable in
the versioned params, calibrated later; role-specific thresholds possible). This replaces Eq. (6)'s
ambiguous `∃M,p,c`: profile/context are fixed to the current state and the threshold applies to the
current policy, not an idealized configuration. Uncovered (`φ < θ`) and excluded/redacted/structural
nodes are reported separately.

**Configuration objective (diagnostic, not automatic).** For validation and explainability:

`F(M) = (1/|V_pres|) Σ_{v∈V_pres} φ(v, M, p, c) − λ |M|`, `M*(p,c) = argmax_{∅≠M⊆M_cur} F(M)`.

Normalize by `|V_pres|` (fixing the raw Eq. (7) scale dependence; simulation §1.7). With active
channels ≤ 2, at most 3 subsets are evaluated exactly; complexity `O((2^{|C|}-1)·|V_pres|·|C|)`,
trivial. Default λ = 0.15 (from the thesis's working interval [0.1,0.3] reinterpreted as "mean
coverage per added channel"). In the UI this is used only to explain potential channel benefit
("braille adds X coverage on Y elements") or evaluate strategy variants; it never toggles
speech/braille.

**Navigation and alternatives.** For the current node, outgoing/incoming edges whose target is in
V_pres are ordered by descending ψ. For an uncovered or partially covered node, the preview searches
up to 2 hops along semantic relations (priority: DescribedBy, LabelledBy, caption/table relations,
structural containment) for covered nodes and presents the best path by a lexicographic score
(minimum endpoint φ first, then ψ, then hop count, then deterministic index); this is a concrete
use of the thesis's edge-accessibility idea without inventing relations that do not exist.

**Salience (optional, later/stretch).** Ordered tuple or bounded scalar of explainable components
(role prior for headings/landmarks, subtree landmark count, depth, coverage gap for gap lists,
document-order novelty), deterministic and non-personal in 0.6.0. Used for gist selection ordering;
not a hidden ranker.

**Content vectors (R3/R4a, ADR-0002-compatible subset).** For eligible normalised text
(ADR-0002 §7.1: name ⏎ description + non-editable leaf text, NFC, collapsed whitespace, truncated
before hashing), compute a content key
`ContentKey = BLAKE3_keyed(K_session, "gorca.ck.v1" ‖ modality_tag ‖ view_version ‖ normalised_input)[0..16]`
with a process-random 32-byte `K_session` (RAM only; persistent key/keyring is ADR-0002 Phase 2
label memory, deferred). `EncoderId::HashNgramV1` (dimension D = 256, Q8) hashes word unigrams and
character 3-grams (word-boundary marked, folded case) with signed buckets via the keyed hash, with
sublinear term weighting (e.g. `1 + floor(log2(tf))`), L2-normalised; a second structure view
(D = 64) hashes role, depth bucket, child-role histogram and flags. Similarity is cosine
(dot/(‖a‖‖b‖)); for related retrieval use late fusion (weighted score or RRF) rather than raw sums
across views; duplicates share one vector via posting lists (ADR-0002 VI-2). No model download, no
network, no sidecar; the encoder is deterministic and replaceable by e5-small in the sidecar later
without changing store/index interfaces. Quality is heuristic [H] (lexical/morphological, not
cross-lingual/synonymic); benchmark against lexical baseline before enabling.

**Extractive gist (R4b stretch).** Candidate blocks (headings, paragraphs, list items, captions,
named controls; ≤ 500, covered and eligible only). Relevance `r_i` from salience and optional query
similarity; similarity `sim(i,j)` = cosine of block vectors (or token Jaccard fallback). Select
`k ≤ 3` by maximal marginal relevance:
`argmax_{i∉S} [ λ_mmr r_i − (1 − λ_mmr) max_{j∈S} sim(i,j) ]`, λ_mmr ≈ 0.7, then present in
document order with scope/length disclosure; cache by `(scope, revision, encoder, params, k)`;
never replaces focus/alerts; expansion available.

**Complexity summary [H].** Field overlay: O(n + e) time/memory; node record ~16 B, edges +3 B
(weight u8, ψ u16). Hash vectorization: O(features per block) ≈ O(chars + tokens), no model; exact
scan O(U·D) over U unique content keys; MMR O(k·|Candidates|·(D or tokens)). All on the cpu pool
with deadlines/epochs; Reader step is O(1)/O(deg) over a published immutable snapshot.

### 3.3 Slices

| Slice | Content | User-visible | Crates/modules | Ship |
|---|---|---|---|---|
| **R1** Field math | Q16 math; corrected φ/ψ; requirement and weight tables; exact M* diagnostic; D(A) for evaluation; frozen test vectors; property tests; Python reference under `tools/research/representation/` | None (foundation) | `gorca-represent` (new), `tools/research/representation/` | 0.6.0 |
| **R2** Presentation field & coverage/orientation | Build `PresentationSnapshot` over existing mirror/doc/desktop snapshots on cpu pool, cached by scope/rev/epoch; chooser source for coverage/gaps/presentable elements; enhanced orientation command reporting counts/gaps/nearest covered alternative; JumpTo via existing review | Chooser list "Scope coverage" grouped by role/status; spoken orientation summary; select to jump/return; all behind `[experimental] representation = true` | `gorca-core/src/representation/`, `gorca-represent`, `gorca-config`, `gorca-daemon` wiring | 0.6.0 |
| **R3** Content-keyed mini vectors | `gorca-vector` `Exact` index (canonical reduction), `gorca-features` minimal RAM store/privacy policy/ContentKey/bindings/posting dedupe; deterministic `HashNgramV1` text + structure views; push from app/doc writers on eligibility (single writer), lazy scope encode on demand | Enables related list; not directly visible | `gorca-vector`, `gorca-features`, `gorca-represent`, `gorca-core` | 0.6.0 target (0.6.1 fallback) |
| **R4a** Related navigation | Chooser "Related here" / "Similar sections" from vector cosine + bounded graph proximity; deterministic tie-break; related items show normal accessible names via existing presentation; selection JumpTo/focus | New chooser command; `[experimental] related = true` | `gorca-core/src/representation/`, chooser source, i18n/catalog | 0.6.0 target |
| **R4b** Gist/outline | Extractive MMR gist/outline over blocks using vectors+salience; append-only PresIr reason; scope/length disclosure; expand command; cache | Command `browse.gist` / detail; `[experimental] summaries = true` | `gorca-core`, `gorca-present-ir` (append-only code), i18n | Stretch 0.6.0 or 0.6.x |
| **R5** Research harness & gates | Python reference for φ/ψ/M*/D(A)/PPR/MMR/hash vectors; frozen test vectors; `gorca-bench` benches; privacy canary suite; deterministic JSONL field export; docs/preview guide; no default-on | Documentation + `gorca debug field-export` (separate from GV G3) | `tools/research/representation/`, `gorca-bench`, `gorca-testkit`, `docs/` | 0.6.0 |
| **R6** Later | Bounded local-push PPR/salience; provenance-aware weights from IVM (binding/confidence/TTL); top-k association edges; find integration; content map/SOM after PM-11; ML sidecar | Later commands/map | later | 0.6.x–1.x |

**What is realistically shippable in 0.6.0.** The minimum coherent preview is **R1 + R2**: it uses
only existing `GraphSnapshot`/`NodeFeatures` (no raw text, no model, no new feature store), lands
pure math and one chooser/orientation flow, and is low-risk for privacy and latency. Adding **R3 +
R4a** is feasible but is a real new subsystem (keys, policy, store, exact index, writer bindings,
canaries) and must be sliced carefully; if the 0.6.0 window is tight, R2 is the fallback and
R3/R4a plus R4b move to 0.6.1 without redesign because the interfaces are already ADR-0002-shaped.
**R4b** is a stretch. ONNX sidecar/e5, OCR/SigLIP, map/SOM, persistence and VR are not realistic
for 0.6.0 and should not be promised.

### 3.4 Crate and module boundaries

- **`gorca-represent`** (new, neutral, tokio-free, no transport, no connector/doc types): fixed-point
  math; `Channel`/`Requirement`/`Availability`; `phi`, `psi`, `presentable`, `select_configuration`;
  `RequirementTable`/`WeightTable` versioned data; `PresentationSnapshot` and CSR overlay builder
  from a neutral input provider or from `gorca-graph` types (prefer a small neutral input trait so
  the crate stays independent); deterministic vector math (`dot`, `cosine`, `top_k`, signed hashing
  feature accumulation, MMR), optional local PPR (later); `D(A)` evaluation helper. Add to
  `NEUTRAL` and `TOKIO_FREE` in `xtask/src/deps.rs`; model-only dependency graph like
  `gorca-graph` is possible if it only touches `gorca-model` + its own types.
- **`gorca-vector`** (new, neutral, tokio-free; exactly ADR-0002 §3.1): `VectorIndex` trait,
  `ExactF32`/quantized exact scan with canonical deterministic reduction; `ann` feature (HnswF16)
  deferred. If R3 is deferred to 0.6.1, create only when R3 starts.
- **`gorca-features`** (new, neutral; ADR-0002 subset): `ContentKey` derivation, `PrivacyPolicy`
  and default exclusions, RAM-only feature store (`(ContentKey, EncoderId)` entries, refcounts,
  posting lists, LRU cap), `NodeBindings` keyed by node identity; persistence/label memory later.
- **`gorca-core` new module `representation/`**: single-writer bindings updates from app/doc
  actors; eligibility evaluated before any key; builds snapshots/vectors on `cpu`/workers with
  deadlines/epochs; invalidates on revision/revocation; publishes immutable snapshots; registers
  `ChooserSource`s and preview commands; applies `RuntimeGate`; no blocking calls.
- **`gorca-cpu`**: add runtime-dispatched kernels only after profiling: `f32_dot`/`cosine`,
  `i8/u8 dot` or `f16 dot` if used, `top_k`/`argmax`, `weighted_sum`, `bmu_argmin` (for later SOM),
  with a portable specification and canonical reduction so SIMD and fallback are bit-equal;
  `GORCA_CPU_DISABLE` tests. For R3 Q8 D=256, a portable scalar implementation may suffice initially
  at 2k–10k scope; measure before adding kernels.
- **`gorca-config`**: schema 10 adds `[experimental]` (see §3.6); typed rows, defaults, validation,
  classification `(KeyScope::Base, false, false)`, safe-mode forced off, config reference update.
- **`gorca-daemon`**: command/flag gating wiring, diagnostics counters (counts/latency only, no
  content/keys), separate `gorca debug field-export` CLI; existing `graph-export` stays byte-equal.
- **`gorca-testkit` / tests**: canary fixtures and fake/slow worker for deadline/epoch tests.
- **No changes** to `gorca-graph` GV types/sizes/export fixture, `gorca-fuse` truth, connectors,
  WIT/plugins, or ADR-0002 wire protocol in 0.6.0. If R3 lands, it returns ADR-0002-neutral types
  in core so a later `gorca-perceive` sidecar can be added without changing callers.

Dependency rules: `xtask deps` rules 1–13 remain; add new crates to `NEUTRAL`/`TOKIO_FREE`; no new
HTTP/TLS/ort dependencies (rules 10–11 already ban them outside `gorca-models`/`gorca-perceive`,
which are not created); no sidecar; `gorca-core` may depend on neutral crates; no connector types
in core; no unwrap in non-test code.

### 3.5 Data model formats

**ContentKey and EncoderId (R3/R4a).**

```
ContentKey = BLAKE3_keyed(K_session, "gorca.ck.v1" ‖ modality_tag ‖ view_version ‖ normalised_input)[0..16]
EncoderId  = { kind: "hash-ngram", version: 1, dim: 256, dtype: Q8 }   // later e5-small v1 D=384
```

Keyed hash; key is not in the key; normalised input snapshot truncated to the encoder limit before
hashing (ADR-0002 §7.1); collisions ignored at 128 bits. `modality_tag` = `text/v1` or `struct/v1`.

**Vector entry / store (RAM only):**

```
VectorEntry { key: [u8;16], encoder: EncoderId, norm_q16: u16, data: [i8; dim], refcount: u32 }
FeatureStore: map (ContentKey, EncoderId) -> VectorEntry; posting ContentKey -> SmallVec<NodeRef>;
              LRU with hard memory cap (<= 96 MiB, ADR-0002 PM-7); dropped on scope close/revocation.
```

Q8 signed vector with Q16 norm, or f16/f32 if profiling favours it; cosine computed deterministically
(dot order fixed); duplicate nodes share one entry (ADR-0002 VI-2).

**PresentationSnapshot v1 (in-memory + deterministic JSONL export):**

```
meta: {
  schema: "gorca.field.v1", scope: Desktop | Surface(hash) | Document(hash),
  revision: u64, epoch: u64, truncated: bool,
  params: { field_version, requirement_table, weight_table, lambda_q16, theta_q16,
            channels_mask: u8, availability_q8: [u8;3], encoder: Option<EncoderId> }
}
nodes[] (index-aligned with source GraphSnapshot nodes):
  req_q8: [u8;3]        // speech, braille, layout; /255
  phi_q16: u16          // coverage under current policy; /65535
  status: enum { Covered, Partial, Uncovered, ExcludedStructural, Redacted, Unknown }
  salience_q16: u16     // optional, 0 until R4b
  vector_ref: Option<u32> // index into feature store, never raw text
edges CSR:
  offsets[], targets[], edge_kinds[] (reuse GV kinds for base edges; overlay-only kinds for later
  semantic/associated edges), weight_q8: u8, psi_q16: u16
```

All quantized integer; deterministic edge sorting by (from, target, kind ordinal); no timestamps in
the deterministic export; no raw text, hashes of text only where already present in `NodeFeatures`;
redacted nodes keep role/structure and zero requirements. The existing GV JSONL fixture (2601 B) is
untouched; field export is a separate command/schema. A future tool may render a Python-friendly
JSONL; no binary persistence.

**Bench/evaluation record (R5, not runtime):** JSON with encoder/model/config ids, task metrics
(ILT, IRS, FASR, SCI, MRE, NASA-TLX), D(A) with explicit weights and boundaries, latency
distribution, memory, scope sizes, host load/governor; never content or vectors.

### 3.6 Flags, settings and preview mechanics

Schema 10 adds a Base-scope `[experimental]` section (aligned with ADR-0002's proposed runtime
setting `experimental.map_surface`):

| Key | Type | Default | Effect |
|---|---|---|---|
| `experimental.representation` | bool | `false` | Master switch for R2 field/coverage; when false, no snapshot, no commands, no background work, zero extra memory |
| `experimental.related` | bool | `false` | Enables R3/R4a content-keyed mini vectors and related chooser; implies/requires representation |
| `experimental.summaries` | bool | `false` | Enables R4b gist/outline (requires vectors) |
| `experimental.map_surface` | bool | `false` | Reserved per ADR-0002; no effect in 0.6.0 (map is later after PM-11) |

- Classification: `(KeyScope::Base, false, false)` like `plugins`/`extensions`: process-wide,
  restart-required, never allowed inside profiles or vendor rows; safe mode forces all false;
  unknown keys rejected as today. Defaults all false; migration 9→10 is additive.
- Commands: new commands added to `CoreCmd`/`table.rs` with stable TOML names (provisional:
  `info.representation`, `browse.related`, `browse.gist`) and `Availability::Planned` until their
  slice lands; add `RuntimeGate::Preview` (non-gorca chords grabbed only while flag on); learn mode
  says preview disabled/planned; no default bindings that surprise the user; all behaviour also
  reachable through Chooser lists.
- When off: no allocations, no workers, no new code paths on keypress; missing key or false value
  behaves as pre-0.6.0 gorca. Diagnostics expose counters only (counts, latencies, cache size), no
  content or vectors.
- Owner preview: enable the TOML keys in the user config (the owner's local preview tooling may
  map them from its own drop-in); document in `docs/user-guide/preview.md` and
  `docs/config-reference.md`. No hidden env-only feature path in the core.

### 3.7 Safety, privacy and non-blocking guarantees

| Requirement | How the preview meets it |
|---|---|
| No remote ML / no network | No new HTTP/TLS/ort dependencies; `xtask deps` rules 10–11 enforce the ban outside `gorca-models`/`gorca-perceive`, which 0.6.0 does not create; no sockets/D-Bus from representation module; no model downloads; deterministic local arithmetic only |
| No leaking app text | R2 uses only `NodeFeatures` (role, flags, lengths, keyed hashes, bounds); no raw text. R3/R4a evaluate `PrivacyPolicy` in core before `ContentKey`; excluded inputs get no key and are never encoded/cached/logged (PR-1); vectors are RAM-only, never persisted, never logged/exported; only 4-byte key prefixes at most in diagnostics; no content in `gorca debug field-export` |
| PR-0 output unfiltered | Coverage diagnostics never suppress or alter normal speech/braille/focus/review output; secret/redacted nodes are excluded from diagnostics, not hidden from reading; alerts still bypass everything |
| X-1..X-11 exclusions | Password/editable/sensitive-app/private-window/terminal-off-by-default/X-11 obvious-secret rules reused; redacted nodes get no vector and are excluded from coverage; `Unknown ≠ Absent` for unfetched content; revocation/masking epoch drops vectors and entries immediately |
| No persistence | RAM only; process-random `K_session`; feature store LRU capped ≤96 MiB; scope close/app Gone/revocation clears; no files written; crash dump/log audit |
| R3 non-blocking | No preview work in key→speech; snapshot/vector builds on cpu/worker with deadline/epoch cancellation; Reader reads immutable published snapshot or async chooser page; no blocking IPC; fallback is "preview unavailable" while normal reading continues |
| p99 budget | Key→speech p99 < 15 ms unchanged; Δp99 ≤ 0.5 ms (target ≤ 0.2 ms) when preview active; overlay build targets ≤ 1 ms /10k and ≤ 10 ms /100k on cpu pool on top of measured G1 baselines (2.404/3.115 ms 10k, 22.465/23.511 ms 100k p99); related query after warm index ≤ 30 ms p99 proposed (measure); cold 2k-node scope ≤ 400 ms p95 aligned with ADR-0002 PM-3 but hash encoder should be much faster; step/jump O(1)/O(deg) |
| Fault isolation | Worker panic/deadline/timeout yields "preview unavailable" notice, no core crash; no unwrap in non-test code; kill/slow tests; no effect on focus/alerts |
| Safe mode / flags | All preview keys default false, Base scope, safe mode forces false; no plugin/WIT change; no commands grabbed when off |

### 3.8 Tests, benchmarks and acceptance gates

**Math and property tests (R1):**

- Thesis worked-example golden vectors: r=(1.0,0.3,0.7), u=(1,1,1)/(0.5,1,1)/(0,1,1), k=1,
  M=all → φ Q16 65535 / 49151 / 32768 (rounding documented); formula r=(0.9,0.5,0.3), u=(0,1,1) →
  φ 30840, W=0.9 Q16 58982 → ψ 27756.
- Fixed-denominator regression: blind profile, M={aud} → 0.15 not 1.0; M={aud,tact} → 0.5;
  monotonicity in M; property tests φ∈[0,1], monotone in u,k,M; ψ≤W, ψ=0 iff endpoint 0, path
  consistency; Q16 saturation/rounding; tie-break order; exact enumeration ≤ 2^|C|−1.
- Printed-Eq. (4) counterexample test kept as a documented negative test; non-monotonicity of the
  uncorrected form frozen so no future port reverts.
- Objective normalization test: mean objective invariant to replicating scope with identical nodes
  (raw objective changes M*); λ sensitivity report; D(A) bounds/monotonicity with fixed boundaries.
- Requirement/weight table golden snapshots over representative `NodeFeatures` (text, heading,
  table, math, figure with/without desc, canvas, redacted, unknown).

**Vector/similarity tests (R3/R4a):**

- `HashNgramV1` golden vectors for ru/en strings, NFC/whitespace invariance, determinism across
  runs/threads, key dependence (different key → different hashes/vectors), cosine sanity
  (same text 1, unrelated low), duplicate dedupe posting lists, exact scan vs naive oracle, top-k
  tie-break, Q8/f16 equivalence rules, `GORCA_CPU_DISABLE` bit-equality for any SIMD kernel.
- MMR determinism and summary constraints (k, document order, never includes excluded/redacted
  nodes, expansion available).

**Privacy/canary tests (mandatory gate):**

- Canary corpus with planted strings in password fields, editable content, `security.sensitive_apps`,
  private windows, terminal (with `terminal_content` off), X-11 secret shapes, PEM/JWT/tokens:
  zero keys created before eligibility, zero vectors, zero canary strings in exports, logs,
  diagnostics, chooser output and memory dumps; redacted nodes excluded from coverage; zero files
  written; no socket syscalls in preview; revoke/quarantine epoch removes entries within the
  existing ≤200 nodes/0.5 ms masking path; safe mode off; flag off produces zero work.

**Determinism / format tests:**

- Field JSONL byte-equal for same scope/rev/keys/params; node/edge ordering; schema version;
  existing GV export fixture unchanged (2601 B); Python reference reproduces Rust golden vectors;
  `xtask deps`/strings/legacy gates.

**Performance/benchmark gates:**

| Bench | Measurement | Target/status |
|---|---|---|
| Field overlay build | synthetic 10k/100k tree+relations and real fixtures | ≤1 ms 10k, ≤10 ms 100k on cpu pool [H]; must not regress G1 baseline (2.404/3.115 ms, 22.465/23.511 ms [M]) |
| Chooser/related query | warm scope 2k/10k nodes, exact scan | ≤30 ms p99 proposed [H]; cold 2k scope ≤400 ms p95 upper bound [M/ADR-0002 PM-3]; measure on real fixtures |
| Vector encode | hashed n-gram per short node, bulk throughput | ≤50 µs per short string/core target [H], bulk ≤1 core idle-priority; memory ≤96 MiB store [M/ADR-0002 PM-7] |
| Hot-path delta | M-1 key→speech p99 with preview active/build in background; Reader occupancy | Δp99 ≤0.5 ms (target ≤0.2), p99 <15 ms absolute; K2/alerts unchanged; M-1 measured 2.143 µs R1 path [M] |
| Exact scan/kernels | D=256 Q8: 10k/100k; bit-equal fallback | ≤1 ms / ≤10 ms p99 on cpu pool [H, ADR-0002 PM-8 style]; equivalence across ISA |
| Memory | field 10k/100k; vectors 10k/100k unique | field ~160 KB/1.6 MB [C]; Q8 D=256 vectors 2.56 MiB/25.6 MiB [C]; f16 D=384 7.3/73.2 MiB [M prior report]; store cap 96 MiB |
| Fault/deadline | worker stopped/slow/killed during focus storm | 100% preview requests resolve/fail by deadline+5 ms; no core stall; no missed focus/alerts |
| Regression | GV G1–G4, find, review, where-am-i, M-15/M-16, xtask | no regressions; existing numbers/fixtures unchanged |

**User-study / default-on gates (later):** blind participants on real apps with tasks (find,
orient, related/gist, linear navigation baseline); metrics mapped from thesis: ILT learning time,
IRS time-to-reach target, FASR success rate, SCI comprehension (short structured questions), MRE
delayed retention (optional 7-day retest), NASA-TLX workload; plus interruption rate, preference,
latency; equivalence/equivalence-style tests for any presentation variants and explicit TOST where
claimed. Default-on only after study and privacy/performance audits; preview stays opt-in before.

### 3.9 What ships in 0.6.0 vs later

| Timeframe | Content |
|---|---|
| **0.6.0 minimum** | R1 `gorca-represent` math/tables/tests + R2 `PresentationSnapshot`, coverage/orientation chooser + orientation summary, `[experimental] representation`, tests/canaries/benches/docs, `gorca debug field-export` |
| **0.6.0 target (if capacity)** | + R3 `gorca-vector`/`gorca-features` minimal RAM-only + `HashNgramV1` + R4a related chooser (`[experimental] related`); + R4b gist/outline as stretch (`summaries`) |
| **0.6.x patches** | R4b if not in 0.6.0; provenance-aware weights (binding confidence/quality), bounded local-push PPR/salience ("important nearby"), find hybrid rerank, richer requirement table calibration on real fixtures, optional `report.coverage` speech key |
| **0.9 / 1.0** | e5-small ONNX sidecar + ADR-0002 Phase 1 semantic find if owner funds/models-licences (model fetch via `gorca-models`, stateless sandbox sidecar), label memory Phase 2 (encrypted now prompted), user study results; graduate only proven preview features to default-on; map only if PM-11 passes |
| **Post-1.0 / separate ADR** | MapSurface/content SOM (ADR-0002 Phase 4), OCR/SigLIP naming cascade (Phase 3, after §10 pixel decision), spatial audio/tactile channels, personalization persistence, HNSW/ANN >1.5×10⁵, abstractive M25/VLM, GPU, cross-session learned rankers |
| **Never / not planned** | RDF/OWL/SHACL runtime or reasoner; VR/OpenXR/3-D renderer; automatic disabling of user-enabled output channels; FLF/DLF output-channel switching; thesis profile SOM as a feature (no data/definition) |

### 3.10 Risks and open questions

1. **Scope decision for 0.6.0.** Minimum R1+R2 vs target +R3/R4a (+R4b stretch). R2 alone is a
   truthful, fully local thesis-grounded preview; R3/R4a add the vector/point-cloud flavour the
   owner asked for but introduce the first content-key/store subsystem (key management, canaries).
2. **Formula correction sign-off.** Adopt fixed denominator φ̂, mean-normalized objective and fixed
   policy for the presentable layer; document in an ADR/decision before implementation, otherwise
   a literal Eq. (4)/(7) port recreates the defect. No radical redesign: this is a mathematical
   correction required by the thesis's own prose and examples.
3. **Requirement table calibration.** Role/length heuristics can misclassify (CSS background
   images, name-only figures, formulas, virtual lists, JSON ARIA roles); needs fixture labelling
   and user review. `Unknown ≠ Absent` must be respected; coverage statements must be explained
   (no hidden score spoken).
4. **Hash-vector quality.** Hashed n-grams are deterministic and private-ish but lexical/
   morphological; they may underperform for synonyms and cross-language queries. Evaluate against
   existing lexical find and structural heuristics; keep related fallback and never speak a score.
5. **Privacy boundary of vectors.** Even keyed hashed n-gram vectors are text-equivalent (PR-2);
   RAM-only, no persistence, no logs, clear on revoke, process-random key; canary tests and audit
   are mandatory; sidecar later needs ADR-0002 §4.6 sandbox and separately approved model files.
6. **Latency/memory budget creep.** Background encode must yield to the live desktop; enforce
   Δp99 gates, memory cap, LRU, scope-size caps, cancellation; avoid new work on keypress when flag
   off or on; profile on the loaded host.
7. **Command/UI surface and localization.** New command names, RuntimeGate, chooser categories,
   speech strings and catalog entries; decide whether preview appears in settings UI; avoid
   surprising default bindings. Coordinate with ADR-0035 S-18 and the fixture/debug graph-export
   seam (daemon control request vs fixture).
8. **Thesis evidence caveat.** Effect sizes in Table 4 have an internal inconsistency (§1.7) and
   raw data/TOST are absent; do not use them as proven targets. gorca must run its own study for
   default-on, with a proper protocol and blind participants.
9. **SOM/profile map.** Not reproducible (missing 15-d feature list, initialization, data) and
   conflates profile vs content clusters; content map stays an ADR-0002 Phase 4 item gated by a
   blind-user study, not part of 0.6.0.
10. **Open owner decisions:** confirm minimum vs target slice; confirm `[experimental]` section
    naming/schema 10; confirm whether any ML sidecar/model work is scoped to 0.9 vs 1.x; confirm
    whether `browse.find` should later incorporate related results or stay a separate chooser;
    confirm memory cap (≤96 MiB) and no-persistence stance; and whether a blind-user study cohort is
    available for 0.6/0.9 gates.

---

## 4. Evidence index

**Dissertation (read in full; extracted text only in `/tmp/diss`, not in repo):**
`/www/gorca/Диссертация Некрасов изм. 18.docx.pdf` — Chapter 1 pp. 17–30 (formal statement pp. 28–29,
Table 1 p. 27); Chapter 2 pp. 31–44 (Eqs. 1–6, Tables 2–3 pp. 35–36, counts p. 37, problem example
pp. 41–43, chapter conclusions p. 44); Chapter 3 pp. 45–54 (Eq. 7 p. 45, complexity p. 46, FLF/DLF
p. 47, SOM pp. 47–49, Eq. 8 p. 49, scheme pp. 50–53); Chapter 4 pp. 55–63 (requirements pp. 55–56,
architecture pp. 56–57, stack pp. 58–59, forms/navigation pp. 59–62, complexity p. 62); Chapter 5
pp. 64–77 (hypotheses pp. 64–65, sample/design pp. 65–66, statistics p. 67, Table 4 pp. 67–68,
SOM pp. 70–72, VR p. 72, limitations pp. 72–74, recommendations pp. 75–76); conclusion pp. 78–80;
Appendix A p. 89; Appendix B pp. 90–99.

**Repository files read:** `docs/status.md:265` (0.6 row); `docs/plan/phase-3.md` (0.6/Block 5
references, M15, M18, M19, M23–M25, app plan); `docs/plan/phase-3-features.md` §10 GV-1..GV-5;
`docs/adr/0002-multimodal-perception-layer.md` (status, §2, §3, §5.3, §6–§13);
`docs/adr/0022`, `0024`, `0035`; `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md`;
`docs/reports/2026-12-21-test-engineer-m21-s17-final.md` (G1–G4, R1/R2 numbers);
`docs/reports/2026-12-21-wasm-engineer-m23-0-core-wiring.md` (fact runtime numbers);
`crates/gorca-graph/src/{lib,types,build,privacy,export,keys,stable,hash}.rs`;
`crates/gorca-model/src/{node.rs,sem/role.rs}`; `crates/gorca-fuse/src/ivm.rs` (relations/IVM);
`crates/gorca-fact-api/src/*`; `crates/gorca-core/src/{fact_runtime.rs,mode.rs,find/mod.rs,chooser/*,review/graph.rs,review/jump.rs,commands/{table.rs,spec.rs}}`;
`crates/gorca-mirror/src/{store/mod.rs,graph.rs}`; `crates/gorca-doc/src/web/graph.rs`;
`crates/gorca-config/src/{settings.rs,load.rs}`; `crates/gorca-cpu/src/*`; `crates/gorca-daemon/src/graph_export.rs`;
`crates/gorca-present-ir/src/lib.rs`; `crates/gorca-plugin-sched/src/{lib.rs,hist.rs}`; `xtask/src/deps.rs`.

**Commands run (scratch checks only; no repository code changed):**
- `pdftotext -layout` extraction to `/tmp/diss/diss.txt`; page-map script (form-feed split; 99 pages).
- Venv Python numeric checks (`/tmp` heredoc):
  - Eq. (4)/(5) worked-example values, fixed-denominator comparison for all 7 subsets;
  - non-monotonicity counterexample; Eq. (6) ∃M collapse;
  - 200-trial raw vs mean-normalized objective M* comparisons (n = 6, 50, 500, 5000; λ = 0.2);
  - Q16 test values; Table 4 Cohen d pooled-SD recomputation.
- Reads via `grep`/`sed` over the repository files above; `git status`/`log` only as context.

No implementation code was written, no files outside this report were created or modified in the
repository, and nothing was committed.
