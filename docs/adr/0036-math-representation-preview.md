# ADR-0036: Block 0.6.0 — Math and immersive representation research preview

- **Status:** Accepted (r1.2, 2026-12-22; r1.3 as-built note 2026-12-25: stale-while-rebuild
  field refresh and schema 13 default-on flags, see §5.3 and `docs/decisions.md`). Block 5 design
  for release 0.6.0, accepted by the
  orchestrator on 2026-12-22 with the as-built notes and accepted conditions in §12. r1.1
  ruling (review blocker R2): nearest covered alternative is defined for `Partial` nodes only;
  `ψ` is unchanged and remains `0` for any edge incident to an `Uncovered` (`φ = 0`) node, so
  `Uncovered` answers "no covered alternative" in 0.6.0 and Uncovered alternatives are deferred
  to 0.6.x as a separate, explicitly scored structural fallback (see §3.6).
- **Date:** 2026-12-22
- **Deciders:** architect; owner for the scope question Q-1, the hash primitive Q-3 and the
  `[experimental]` schema/flags Q-4 (section 10).
- **Amends:** ADR-0002 (implements a strict subset of §3, §5.2/§5.3, §6, §7: content-keyed mini
  store, `ExactF32`, `HashNgramV1`, session key only, no sidecar; clarifies §7.1 hash primitive for
  0.6.0), ADR-0022 (outputs use the existing PresIr/render pipeline; one append-only reason code),
  ADR-0024 (representation is a derived projection, not a fact source; no writes to `SemEntry`,
  `FUSE` or the fact runtime), ADR-0034 (adds one additive `ChooserEffect::JumpTo` variant and the
  coverage/related chooser sources; no new mode), ADR-0035 (consumes GV-1..GV-5; adds an id-parallel
  snapshot builder function without changing `GraphSnapshot`, `NodeFeatures`, `EdgeKind` or the GV
  JSONL export), ADR-0005 (new commands, `RuntimeGate`, schema 10), ADR-0014/ADR-0035 (schema 9 →
  10 migration), ADR-0016 (`[experimental]` key classification).
- **Related:** `docs/reports/2026-12-22-math-researcher-dissertation-060.md` (DISS),
  `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md` (VIS),
  `docs/status.md:265` (0.6 roadmap row), `docs/plan/phase-3-features.md` §10,
  Nekrasov E. A., "Method of constructing an adaptive immersive multimodal interface based on the
  user's sensory profile", ITMO 2026 (thesis; page citations are PDF pages), ADR-0002 bibliography
  (Morris et al. 2023).
- **Milestone:** Block 5 / 0.6.0. No WIT bump; no new extension interface; no new runtime
  dependency in 0.6a/0.6b.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-22 | Proposed. Block 0.6.0 design: corrected fixed-denominator presentation field, requirement/weight tables, exact small-set channel diagnostic, D(A) eval helper, R1/R2 coverage-orientation chooser and nearest covered alternative, optional R3/R4a content-keyed mini vectors and Related chooser, R4b gist/outline stretch, schema 10 `[experimental]`, slices 0.6a–0.6d. |
| r1.1 | 2026-12-22 | Review blocker R2 ruling: §3.6 nearest covered alternative is **Partial-only**; `ψ` unchanged (`ψ = 0` for any edge incident to an `Uncovered` node with `φ = 0`), so `Uncovered` has no alternative in 0.6.0 (`alt_target = u32::MAX`, boundary "no covered alternative"); `info.coverage` ×2 and tests updated; Uncovered structural fallback deferred to 0.6.x. |
| r1.2 | 2026-12-22 | Accepted for release 0.6.0 after review re-check (no code must-fix blockers) with as-built notes and accepted conditions in §12: R-8 logical cap vs measured RSS, related scope/deadline, R-9 load sensitivity, ru P@5 floor 0.55, Q-3 HMAC-SHA-256 fallback, evidence scope. |
| r1.3 | 2026-12-25 | As-built post-0.6/0.9 changes recorded (not a design change): §5.3 cache serves a compatible Ready field across a revision-only live mirror bump while one coalesced background rebuild runs (stale-while-rebuild); epoch/revocation/X-5/X-6/X-10 secret marks and config reloads still drop entries immediately. Schema 13 defaults the preview/plugin/vactions flags on (ADR-0039 r2); see `docs/decisions.md` 2026-12-25. |

## 1. Context

**Why.** The roadmap row 0.6 (`docs/status.md:265`) promises a research preview of richer reading
representations based on the deferred vision study and the owner's dissertation. The dissertation
contributes a **typed weighted-graph accessibility model** (vertex requirement vector, user/context
availability, coverage `φ`, edge accessibility `ψ`, presentable/relevant layer, exact small-set
output-channel optimisation, edge-ordered navigation, evaluation metrics `D(A)` / ILT / IRS / FASR /
SCI / MRE); it does **not** contribute embeddings, vector search or a point-cloud model (DISS §0,
§1.4 p. 61). The vision report reconstructed a longer stack (feature store, vector index, map
surface, sidecar). This ADR takes the smallest coherent, fully local, deterministic, off-by-default
preview: a derived **presentation field** over the already-shipped graph seams, a coverage/orientation
chooser and nearest covered alternative, and — conditionally — a content-keyed mini vector index with
a deterministic hashed n-gram encoder for a Related chooser. Nothing here is on the key → speech hot
path; normal speech, braille, focus, browse and review output is unchanged (ADR-0002 PR-0).

**What exists on `main` (verified 2026-12-22).**

| Area | State and evidence |
|---|---|
| Graph seams GV-1..GV-5 | **Implemented** in `crates/gorca-graph`: `NodeFeatures` ≤ 64 B with role/flags/lengths/hashes/bounds and `redacted` (`types.rs:135`), `EdgeKind` = Child, FlowNext, LabelledBy, DescribedBy, Controls, FlowsTo, GeomBelow, GeomRightOf (`types.rs:191`), CSR `GraphSnapshot` (`types.rs:257`), deterministic JSONL export (`export.rs`), X-5/X-7/X-11 redaction (`privacy.rs`). Providers: mirror (`crates/gorca-mirror/src/graph.rs`), web doc (`crates/gorca-doc/src/web/graph.rs`), Reader (`crates/gorca-core/src/review/graph.rs:129`). CLI `gorca debug graph-export` (`crates/gorca-daemon/src/graph_export.rs`). G1 10k median 2.404 / p99 3.115 ms and 100k median 22.465 / p99 23.511 ms; G3 byte-equal 2601 B; G2 recall 96.7 % (`docs/reports/2026-12-21-test-engineer-m21-s17-final.md`). No weights, requirements, coverage or vectors exist. |
| Jump / review / browse | `ReviewMsg::JumpTo { target, why }` (`review/mod.rs:85`, validation/placement `review/jump.rs:33-180`); `JumpTarget { scope: GraphScope, node: ReviewNode, offset: Option<u32> }`; `ReviewNode` = Node / Doc / Desktop; JumpTo is silent (the caller owns result speech). `browse.elements_list` + `elements_move`/`elements_activate` (`browse/elements.rs:54,96`) are the existing chooser-to-cursor flow. |
| Chooser | `ChooserSource` trait (`chooser/source.rs:18`), categories/paging/async `PageResult::Pending` + listener, `ChooserItem`, `ItemKey::{Node, Doc, Opaque}`, `ChooserAction::{Move, Activate, CopyText, RunCommand, …}`, `ChooserEffect::{MoveTo, CopyText, Speak}` (`chooser/types.rs:194`); effect dispatch `chooser/reader.rs:461`. No redo/UI code is needed for new preview lists. |
| Find / privacy | `gorca-core/src/find/` has the X-11 `SecretLines` filter, secret marks and fail-closed snapshot building; elements list resolves labels through the live mirror/`DocRead` without storing text (`chooser/sources/elements.rs`). |
| Config | schema 9 (`crates/gorca-config/src/settings.rs:10`), migrations 1→9 (`load.rs:75-86`), `classify` default-deny `(Base, false, true)` (`settings.rs:1999`), safe mode disables `[sources]`/plugins and keeps the global file editable (`gorca-daemon/src/lib.rs:905-950`), `row_restart` helper, unknown sections/keys diagnosed. No `[experimental]` section. |
| Commands / input | `CoreCmd` closed enum + `SPECS` (`commands/table.rs`), `Availability`, `RuntimeGate::{Pointer, VirtualCopy}` and `gated_chord_grabs` (`commands/spec.rs:50`, `commands/compile.rs:491`), contexts Global/Focus/Browse/Review/Chooser/Prompt, no default binding of a new command unless added to presets. |
| CPU / deps | `xtask/src/deps.rs` `NEUTRAL`, `TOKIO_FREE`, `MODEL_ONLY` (gorca-graph model-only), rules 1–14; no `gorca-vector`, `gorca-features` or `gorca-represent`; no `blake3` in `Cargo.lock` (`sha2` is in the lock via `gorca-plugin-host`). `gorca_model::fact::ContentKey(u128)` already exists (`fact.rs:55`). |
| Absent / deferred | ADR-0002 perception crates (`gorca-features`, `gorca-vector`, `gorca-map`, `gorca-perceive-*`, `gorca-models`), any vector index/embedding/ANN, SOM/MapSurface, extractive summaries, salience, personalization, sidecar, models. |

**Dissertation findings that bind the design** (DISS §1.7, §2, §3.2; thesis pages cited there).

1. **Mathematical defect in printed Eq. (4) (p. 38).** It normalises `φ` over the *selected* set `M`;
   the prose (p. 39) and the worked example (pp. 41–43) require the denominator over **all** channels
   with requirements. On the thesis worked example (`r = (1.0, 0.3, 0.7)`, `u = (0, 1, 1)`, `k = 1`,
   `M = {auditory}`) printed Eq. (4) gives `φ = 1.0` while the correct share is `0.15`; with
   `M = {auditory, tactile}` it gives `1.0` vs `0.5`; it is not monotone in `M` (`r = (1,1,0)`,
   `u = 1`, `k = (1,0,1)`: printed `φ({visual}) = 1.0 > φ({visual, auditory}) = 0.5`). **gorca ports
   the fixed-denominator form and keeps a negative test for the printed form.**
2. **Eq. (7) raw penalty `λ|M|` is not scale-invariant in `|V_s|`** (200-trial simulation, DISS §1.7:
   raw vs mean-normalised `M*` differs in 39–68 % of scopes; mean channel count 2.5–2.6 vs
   1.7–2.1). gorca uses the **mean-normalised objective** `(1/|V_pres|) Σ φ − λ|M|`.
3. **Eq. (6) (`∃M,p,c`) makes the relevant layer vacuous.** gorca replaces it with a **presentable
   layer** under the fixed current enabled-channel policy and threshold, and never calls it user
   relevance. The thesis's `perception speed` property (Table 3 p. 36, Appendix B p. 95) is unused by
   `φ`/`ψ` and is not used here.
4. **Values verified:** all `M = all` worked values (p. 41–42: `1.0`, `0.75`, `0.5`), formula vertex
   `8/17 ≈ 0.470588` and `ψ = 0.9 · 8/17 = 36/85 ≈ 0.423529` (DISS §1.7). **Unverified:** Table 4
   effect sizes (5 of 6 not reproducible from means/SDs; raw data absent); the `λ ∈ [0.1, 0.3]`
   range and requirement/weight tables are heuristic; the 8×8 SOM is not reproducible (15-d feature
   list, init, data missing; profile vs content map conflated) and is out of scope.
5. **Thesis is model-free:** no embeddings, no neural encoder; "group point representations" are
   only cited co-authored work used for cosine similarity of associative transitions (DISS §0,
   §1.4 p. 61).

**Existing constraints that bind the design.** R3 non-blocking: no field/vector work on key →
speech; results are epoch/generation-tagged messages, stale results dropped. Key → speech p99
< 15 ms unchanged; background Δp99 ≤ 0.5 ms (target ≤ 0.2 ms). PR-0 output never filtered; PR-1
policy evaluated before any key; PR-2 vectors carry input privacy class; PR-3 local only, logs at
most counts or a 4-byte key prefix; PR-4 RAM only; PR-5 stateless sidecar (not created). X-1..X-11
exclusions apply to anything hashed/vectorised. Owner rules: no new automatic announcement without a
per-field `report.*` key (explicit command outputs are exempt, as `review.where`/`info.where_am_i`);
no artificial step/time caps (per-step deadlines + abort); preview optional and off by default; no
remote ML; deterministic; never auto-toggle user speech/braille settings.

**Goals of 0.6.0.** Ship a truthful, inspectable, deterministic preview that (a) tells blind/partially
sighted users what a scope contains and what their currently enabled output channels can and cannot
convey, with an honest count of uncovered/partial/unknown elements; (b) offers an edge-ordered way to
reach a covered alternative through existing review/chooser/JumpTo; (c) if capacity allows, adds a
RAM-only, content-keyed, deterministic n-gram vector index and a Related chooser; (d) keeps speech,
braille, focus and normal reading byte-for-byte unchanged when the flags are off and behaviourally
unchanged when on except for explicit commands.

**Non-goals for 0.6.0.** ONNX/`gorca-perceive` sidecar and e5 semantic find; OCR/SigLIP/pixels;
label memory/persistence; MapSurface/content SOM; HNSW/ANN; VR/OpenXR/3-D/spatial audio/haptics;
RDF/OWL/SHACL reasoner; FLF/DLF output switching; profile SOM; automatic enabling/disabling of
speech or braille; abstractive summaries; personalization; graph narrative default-on; user study.
See §8.4 for the deferral list.

## 2. Decision (summary)

1. **New pure crates.** `gorca-represent` (neutral, tokio-free, depends only on `gorca-model` and
   `gorca-graph`): exact fixed-point presentation-field math, requirement/weight tables, field
   overlay, exact channel diagnostic, nearest covered alternative, deterministic JSONL export,
   `D(A)` evaluation helper. For 0.6c only: `gorca-vector` (`VectorIndex`, `ExactF32`) and
   `gorca-features` (ADR-0002 subset: `ContentKey`, `PrivacyPolicy`, RAM-only `FeatureStore`,
   `EncoderId`, `HashNgramV1`). The core imports no connector types; the daemon wires the worker.
2. **Corrected mathematics.** Channel order `C = [Speech, Braille, Layout]` (thesis auditory,
   tactile, visual). Inputs are per-mille `u16` (0..=1000); outputs `Frac16` `u16` with denominator
   65535 (0 and 1 exact), round half up, exact integer arithmetic, **no floating point in the field
   math**. `φ(v,M) = Σ_{m∈M} r_m u_m k_m / Σ_{m∈C} r_m` with the denominator over all channels
   (fixed Eq. (4)). `ψ(e) = W(e) · min(c_i, c_j)` with `c(v) = φ(v)` for scored content,
   `1.0` for excluded structural containers (transparent), `0` for redacted/unknown. Presentable
   layer `V_pres = {v | R(v)>0 ∧ status=Covered}` under `M_cur = {m | u_m>0}`, `θ = 0.5`.
   Configuration objective `F(M) = (1/|V_pres|) Σ_{v∈V_pres} φ(v,M) − λ|M|`, `λ = 0.15`, maximised
   over non-empty `M ⊆ M_cur`; **diagnostic only**, never applied to channel settings.
3. **Exact small-set optimiser.** With `|C| = 3`, enumerate the at most 7 non-empty subsets of
   `M_cur` and compare an exact integer score (O(2^|C| · n · |C|) ≤ 21n; exact global optimum by
   exhaustion). Because the fixed denominator makes `φ` linear in the channel indicator, the
   rational objective separates: `F(M) = Σ_{m∈M}(A_m − λ)`, `A_m = (1/n) Σ_v r_m u_m k_m / R(v)`;
   exact selection is `{m | A_m > λ}` in O(n·|C|), with deterministic tie-break, zero approximation
   gap (proof sketch §3.5).
4. **Tables are versioned data, not code branches.** `RequirementTable req.v1` maps role+features to
   per-mille requirement vectors and status classes; `WeightTable wt.v1` maps `EdgeKind` to weight
   priors and alternative-path tiers; `FieldParams field.v1` fixes θ, λ, hop limit 2 and ordering.
   All are heuristic priors `[H]`, serialised in snapshot metadata, calibrated on fixtures before
   the preview leaves research status. Formulas (`φ`, `ψ`, rounding, scores, status thresholds,
   alternative ordering) are exact and not tunable.
5. **User-visible 0.6.0 preview (R1+R2).** New commands `info.coverage` (spoken orientation
   summary), `browse.coverage_list` (Chooser "Scope coverage" grouped by status), and
   `browse.coverage_alternative` (JumpTo the precomputed nearest covered alternative, ≤ 2 hops,
   **Partial-only**: `Uncovered` has `φ = 0`, hence `ψ = 0` on all incident edges and answers "no
   covered alternative"; §3.6).
   All are explicit outputs composed through the existing presentation pipeline (speech and braille
   unchanged; no new `report.*` key, no automatic announcement). **No default key bindings**; the
   commands are listed in the command list and learn mode. A new `RuntimeGate::{Preview, Related,
   Summaries}` grabs user-bound non-gorca chords only while the corresponding flag is open. All
   preview code is behind `[experimental] representation = true` (default false, Base, restart,
   safe mode off); when off no worker, channel, cache or keypress path exists.
6. **Conditional 0.6c (R3+R4a).** Only if capacity and the quality gate pass: `gorca-vector` +
   `gorca-features` minimal ADR-0002 subset; deterministic `HashNgramV1` text view D=256 and
   structure view D=64, f32 L2-normalised; RAM-only store keyed by `ContentKey` with dedupe
   postings, ≤ 96 MiB LRU, process-random session key; on-demand scope encoding on the cpu worker
   (no app/doc actor push in 0.6.0; a documented lazy subset of ADR-0002 K-I3); Related chooser
   `browse.related` ranked by RRF over text cosine, structure cosine and ≤ 2-hop graph proximity;
   eligibility/X-11 enforced before any key; canary gate mandatory. `HashNgramV1` adds no model,
   network or sidecar. If deferred, schema 10 keys and interfaces stay reserved, so 0.6.1 needs no
   redesign.
7. **R4b gist/outline is stretch, 0.6.x.** Designed here (extractive MMR, k default 3, disclosure
   and expand), key `browse.gist` reserved as `Planned`, `experimental.summaries` reserved in
   schema 10. Not in the 0.6.0 exit gate.
8. **Schema 10 `[experimental]`.** One bump in 0.6b adds `representation`, `related`, `summaries`,
   `map_surface` (the last reserved per ADR-0002 §8; no effect in 0.6.0), all `Base`, non-vendor,
   privacy-classified, `Apply::Restart`, safe mode forced false; migration 9→10 is stamp-only and
   comment-preserving. `docs/config-reference.md`, `docs/user-guide/preview.md`, `docs/status.md`
   updated in 0.6d (config reference in 0.6b with the schema).
9. **Evaluation, not runtime: `D(A)` and task metrics** live in a pure eval helper + Python
   reference; boundaries and weights are explicit evaluation config, never baked thesis numbers;
   thesis Table 4 effect sizes are not used as targets. Default-on requires a future blind-user study
   (deferred; §9.4).
10. **No bake-off proposed.** The mathematics is settled by the correction proof and golden/negative
    tests; the remaining choices are an owner scope decision (Q-1), measured quality/latency gates
    and a small dependency question (BLAKE3 vs HMAC, Q-3), not competing architectures.

## 3. Mathematical specification

All definitions follow DISS §1.7 and §3.2; deviations from the dissertation and from the research
report are marked **[correction]** and justified.

### 3.1 Channels, units, exact arithmetic

- **Channels (fixed order, codes append-only):** `C = [Speech = 0, Braille = 1, Layout = 2]`.
  `Layout` is a requirement dimension with **no gorca output capability** in 0.6.0 (`u_layout = 0`)
  representing visual/spatial content not yet converted to text. It is kept so an undescribed figure
  receives honest low coverage instead of disappearing. Future channels (haptics, description
  service) add an enum variant and a row in the tables, not a formula change.
- **Thesis mapping** for the worked examples: thesis `(visual, auditory, tactile)` maps to gorca
  `(Layout, Speech, Braille)`, i.e. gorca vector order is `(r_speech, r_braille, r_layout)`.
- **Units.** Inputs `r` (requirement), `u` (availability), `k` (context) and `w` (edge weight) are
  per-mille integers in `0..=1000` (`MILLI = 1000`; `w ∈ 1..=1000`, 0 reserved for excluded edges).
  Outputs `φ` and `ψ` are `Frac16` `u16` with `ONE16 = 65535`; `q` encodes `q/65535` so 0 and 1 are
  exact. Round half up: `floor((2N + D)/(2D))` for non-negative integers `N`, `D`.
  **[correction to DISS §3.2 proposal]** The research report proposed `u8/255` requirement and
  availability storage. A 1/255 grid cannot represent `0.3` or `0.7` exactly and shifts the verified
  worked example (`0.75 → 49151` becomes `49240` with `r=(255,77,179)/255`, `u_speech=128`).
  Per-mille holds every thesis table value (all multiples of 0.05) and every verified golden
  exactly; the cost is 3×u16 = 6 B per node. No `f32`/`f64` is used in the field math; all sums,
  products and comparisons are integer (use `u64`, widen to `u128` where a product can exceed
  `u64::MAX`), so results are bit-equal on every host and in the Python reference.
- **Zero-requirement nodes** (`R(v) = Σ_{m∈C} r_m(v) = 0`) have no `φ`; they are
  `ExcludedStructural` (or `Redacted`/`Unknown`, §3.4) and never divide by zero.

### 3.2 Vertex coverage φ — corrected Eq. (4)

For a channel subset `M ⊆ C` and node `v` with `R(v) = Σ_{m∈C} r_m(v) > 0`:

```
N(v,M) = Σ_{m∈M} r_m(v) · u_m · k_m                 (per-mille products, integer)
φ(v,M) = round_half_up( N(v,M) · 65535 / (1000² · R(v)) )   ∈ 0..=65535
```

The denominator is over **all** channels `C`, not over `M` (fixing printed Eq. (4) p. 38, which
contradicts the prose p. 39). `k = (1000,1000,1000)` in 0.6.0 (gorca does not sense context; the
vector is in the schema for a future explicit profile/context). `u` is derived from live output
state without IPC or probing:

| Channel | `u` in 0.6.0 | Source |
|---|---|---|
| Speech | 1000 iff the speech output lane is operational and speech is not off/muted; else 0 | live output/speech state already in the daemon/Reader; never a D-Bus probe |
| Braille | 1000 iff `braille.enabled` and the braille output is Ready; else 0 | live `gorca-braille`/output state |
| Layout | 0 | no gorca output channel |

`M_cur = { m ∈ C | u_m > 0 }` (active enabled channels). Settings always take precedence: the
preview never turns a channel on or off. Partial `u` values are legal in the type for the future;
0.6.0 sets 0 or 1000.

**Properties (to be property-tested).**
- **P1 [P]** `0 ≤ φ ≤ 65535`; monotone non-decreasing in each `u_m`, `k_m` and in the set `M`
  (adding a channel adds a non-negative term with a fixed denominator); `φ = ONE16` iff every
  `m` with `r_m > 0` is in `M` and has `u_m = k_m = 1000`; `φ = 0` iff every `m ∈ M` with `r_m > 0`
  has `u_m = 0` or `k_m = 0`.
- **P2 [P]** Printed Eq. (4) is rejected: for the worked example it yields `1.0` for
  `M = {Speech}`, `M = {Braille}` and `M = {Speech,Braille}`, and `0.5` for `M = all`; it is
  non-monotone in `M`. A test-only `printed_eq4` reference function freezes these counterexample
  values; the production `phi` must match the fixed values and never the printed ones.
- **P3 [P]** Mean-normalised objective invariance: replicating a scope with identical nodes leaves
  `M*` unchanged; the raw thesis objective changes `M*`.
- **P4 [P]** Rounding is round-half-up on exact integers; no overflow for any legal input
  (`N ≤ 3·1000³`, `N·65535 < 2×10¹⁴`, denominator ≤ 3×10⁹; verified by exhaustive boundary tests).

**Verified golden vectors** (gorca channel order; thesis values in parentheses):

| Case | `r` | `u` | `k` | `M` | exact `φ` | `φ` Frac16 |
|---|---|---|---|---|---|---|
| Worked fragment control (thesis `r=(1.0,0.3,0.7)`, `u=(1,1,1)`, `M=all`) | (300,700,1000) | (1000,1000,1000) | 1000 | all | 1 | 65535 |
| Partial vision (`u=(0.5,1,1)` thesis) | (300,700,1000) | (1000,1000,500) | 1000 | all | 0.75 | 49151 |
| Blind (`u=(0,1,1)` thesis) | (300,700,1000) | (1000,1000,0) | 1000 | all | 0.5 | 32768 |
| Fixed denominator `M={speech}` | (300,700,1000) | (1000,1000,0) | 1000 | {Speech} | 0.15 | 9830 |
| Fixed denominator `M={braille}` | (300,700,1000) | (1000,1000,0) | 1000 | {Braille} | 0.35 | 22937 |
| Fixed denominator `M={speech,braille}` | (300,700,1000) | (1000,1000,0) | 1000 | {Speech,Braille} | 0.5 | 32768 |
| Formula vertex (`r=(0.9,0.5,0.3)` thesis) | (500,300,900) | (1000,1000,0) | 1000 | all | 8/17 | 30840 |
| Formula edge `W=0.9` | min φ = 30840 | — | — | — | 36/85 | `ψ = 27756` |
| Constant table | 0.5 / 0.75 / 0.9 | — | — | — | — | 32768 / 49151 / 58982 |

Printed-Eq. (4) negative values on the same example: `M={Speech} → 65535` (`1.0`),
`M={Speech,Braille} → 65535`, `M={Braille} → 65535`, `M=all → 32768`. Non-monotonicity negative
case (thesis `r=(1,1,0)`, `k=(1,0,1)`, `u=1`): gorca `r=(1000,0,1000)`, `k=(0,1000,1000)`;
printed `φ({Layout})=65535 > φ({Layout,Speech})=32768`; fixed `φ` is `32768` for both.

### 3.3 Edge weight W(e) and edge accessibility ψ

`W(e)` is per-mille `1..=1000` from `WeightTable wt.v1`:

```
c_struct = 1000 if both endpoints are struct_known and not redacted, else 750
w(e) = clamp(round_half_up(α_kind · c_struct / 1000), 1, 1000)
```

with kind priors `α` (heuristic `[H]`, calibrated later): `Child 900, FlowNext 800,
LabelledBy 950, DescribedBy 900, Controls 850, FlowsTo 800, GeomBelow 500, GeomRightOf 500`.
A provenance/confidence factor `c_prov ∈ [0.7, 1]` from the fuse side table is a later slice; it
does not change the formula. Edges incident to a `Redacted` node carry `w = 0` and `ψ = 0`.
**[correction/adaptation]** The research report proposed a `u8` Q8 weight; per-mille `u16` preserves
the verified `W = 0.9` golden (`900/1000` exact; `ψ = 30840·900/1000 = 27756` exactly).

Edge accessibility uses endpoint coverage `c(v)` (thesis Eq. (5) p. 39 adapted for excluded
structural containers):

```
c(v) = φ(v, M_cur)        if status ∈ {Covered, Partial, Uncovered}
     = ONE16              if status = ExcludedStructural   (transparent container)
     = 0                  if status ∈ {Redacted, Unknown}
ψ(e) = round_half_up( min(c(i), c(j)) · w(e) / 1000 )      ∈ 0..=65535
```

Structural containers have `R = 0` and no coverage requirement; treating them as transparent lets a
two-hop path through a parent (`figure ← Child ← group → Child → paragraph`) have non-zero edge
accessibility without ever recommending the container as a target (targets must be `Covered`).
Redacted/unknown endpoints still zero the edge; unknown coverage is not guessed. Properties: `ψ ≤ W`
(in the 0..=1 sense), `ψ ≤ min(c)`, `ψ = 0` iff `w = 0` or either `c = 0`; monotone in `c` and `w`;
ordering edges by descending `ψ` with tie-break `(kind.ordinal(), target index)` never prefers a
path through a zero-coverage or hidden endpoint. `ψ` is what edge-ordered navigation uses; the
overlay stores `(target, kind, weight, ψ)` per forward edge and a reverse CSR for alternatives.

### 3.4 Presentable layer, statuses and Unknown ≠ Absent

`θ = 0.5` → `θ_q16 = 32768` (round half up of 32767.5). Evaluation order for each snapshot node:

| Precedence | Condition | Status | req/φ | In `V_pres`? | In summary/chooser? |
|---|---|---|---|---|---|
| 1 | `redacted` (X-5/X-6/X-7/X-10/X-11 already applied by GV builder) | `Redacted` | req 0, φ 0 | no | no (role/structure may exist in export; never listed/spoken as a gap) |
| 2 | `struct_known == false` (flags bit 7 clear: states never fetched) | `Unknown` | req 0, φ 0 | no | counted separately as Unknown; not called uncovered |
| 3 | `require_table` returns Excluded (`R = 0`: structural/container/no-content) | `ExcludedStructural` | req 0, φ 0 | no | not listed; used transparently in paths |
| 4 | `R > 0`, `φ(M_cur) ≥ 32768` | `Covered` | req, φ | **yes** | yes, category Covered |
| 5 | `R > 0`, `0 < φ(M_cur) < 32768` | `Partial` | req, φ | no | yes, category Partial |
| 6 | `R > 0`, `φ(M_cur) = 0` | `Uncovered` | req, φ | no | yes, category Uncovered |

`V_pres = { v | status = Covered }`. **Unknown ≠ Absent**: a node whose states were never fetched
is Unknown, not proof of missing description; a fetched node with `desc_len = 0` has an Absent
description and is scored (an unlabeled image becomes `Uncovered`). Redacted nodes are excluded from
coverage lists and counts; they remain fully readable/navigable (PR-0). When `M_cur = ∅`, all scored
nodes have `φ = 0` (`Uncovered`) and the summary says "no output channel active" rather than
presenting that as content failure.

### 3.5 Configuration objective and exact small-set optimisation (diagnostic)

Thesis Eq. (7) p. 45 optimises `Σ_{v∈V_s} φ − λ|M|`. Two corrections:

1. **Mean normalisation.** Use `F(M) = (1/|V_pres|) · Σ_{v∈V_pres} φ(v, M) − λ · |M|` with
   `λ = 0.15` (`λ_milli = 150`, from the thesis working interval [0.1, 0.3] reinterpreted as mean
   coverage units per channel; heuristic). `V_pres` is computed **once** from the current policy
   `M_cur` and held fixed for every candidate `M ⊆ M_cur` (recomputing `V_pres` per `M` would make
   the denominator depend on `M` and break both comparability and separability). If `V_pres` is
   empty the diagnostic returns `NoPresentable`; if `M_cur` is empty, `NoChannels`.
2. **Exact small-set solver (A1, used in 0.6.0).** `|C| = 3`, so enumerate every non-empty subset
   `M ⊆ M_cur` (at most 7; `M ≠ ∅` is required by Eq. (7)). For each `M` recompute `φ(v,M)` with the
   same `phi()` function and compare the exact integer score

   ```
   Score(M) = 1000 · Σ_{v∈V_pres} φ_q16(v,M) − λ_milli · |M| · |V_pres| · 65535
   ```

   (maximising `Score` is exactly maximising `F`, scaled by the positive constant
   `|V_pres|·65535·1000`). Tie-break: smaller `|M|` first, then smaller subset bitmask in channel
   order. Complexity `O((2^{|C|}−1) · |V_pres| · |C|)` = `O(n)` for fixed `C` (≤ 21n operations);
   memory `O(1)` beyond the snapshot. **Proof of exactness:** the feasible set is finite and every
   non-empty subset is enumerated; `Score` is an exact integer representation of `F`; the
   deterministic total order on `(Score, −|M|, −mask)` has a unique maximum, so A1 returns the
   global optimum of the defined quantised objective; no approximation.

   **Separability proposition (A2, oracle/future large C).** For the unrounded rational coverage
   `φ̃(v,M) = Σ_{m∈M} r_m u_m k_m / (10⁶ · R(v))` (per-mille inputs),

   ```
   F̃(M) = Σ_{m∈M} ( A_m − λ ),   A_m = (1/|V_pres|) · Σ_{v∈V_pres} r_m u_m k_m / (10⁶ · R(v)).
   ```

   *Proof sketch:* substitute `φ̃`, exchange the finite sums over `v` and `m`, and group by `m`;
   the fixed denominator `R(v)` does not depend on `M`. Consequently the exact rational optimum is
   `M* = { m ∈ M_cur | A_m > λ }`; ties exclude `m` (prefer fewer channels); if that set is empty
   choose `argmax_m A_m` with smallest channel index so `M* ≠ ∅`. Complexity `O(n·|C|)`, exact
   (approximation gap 0). A1 and A2 agree on all exactly representable inputs; for arbitrary
   quantised data `|F_quant(M) − F̃(M)| ≤ 2⁻¹⁵` per node, and a property test asserts the A1 argmax
   equals the A2 threshold rule whenever every `A_m` is outside `λ ± 2⁻¹⁵`.

**Diagnostic example.** Scope `V_pres = {paragraph with r=(1000,100,0)}`, `u=(1000,1000,0)` →
`M_cur={Speech,Braille}`. Mean coverage: `{Speech}=1.0`, `{Braille}=0.1`, `{Speech,Braille}=1.0`.
`F = 0.85 / −0.05 / 0.70`; `M* = {Speech}`. Braille adds 0.0 mean coverage (0.1 on the paragraph is
below the `0.15` penalty), so the diagnostic reports that; **braille stays enabled**, and the
preview never writes channel settings. `M*` and per-channel `A_m` appear only in the field export
and diagnostics, never as spoken scores.

### 3.6 Edge-ordered navigation and nearest covered alternative

- **Edge order.** For a node, outgoing edges to targets with `ψ > 0` (and incoming where the caller
  asks for "leading to") are ordered by descending `ψ`, then `(kind.ordinal(), target index)`.
  This is a pure function over the overlay; no hidden ranker. In 0.6.0 it is exposed inside the
  alternative search and the export; no automatic change to browse/review edge traversal (normal
  navigation is unchanged).
- **Nearest covered alternative (R2, r1.1: Partial-only).** Only a node `u` with status
  `Partial` (R > 0 and `0 < φ(u) < 32768`) gets an alternative. The field build precomputes a best
  path of **≤ 2 hops** to a `Covered` target along the undirected overlay (forward + reverse CSR;
  edges with `ψ > 0` only; intermediates may be any node on a `ψ > 0` edge, i.e. Covered, Partial
  or transparent structural containers; targets must be `Covered`). `Partial` nodes are not
  covered, so target ≠ source. Two deterministic relaxation passes over the edge list compute it
  in `O(n+e)`:

  ```
  candidate(u, path via v + edge e):
     tier = max(tier(e), tier_of_best(v))          tiers: 0 semantic {DescribedBy,LabelledBy,Controls,FlowsTo}
                                                          1 containment {Child}
                                                          2 sequence/geometry {FlowNext,GeomBelow,GeomRightOf}
     min_phi  = min(phi(u), min_phi(v))       (c(u) for structural transparent nodes)
     min_psi  = min(psi(e), min_psi(v))
     hops     = hops(v) + 1
     key      = (tier asc, min_phi desc, min_psi desc, hops asc, target_index asc, kind_ordinal_sequence asc)
  ```

  Pass 0: each Covered node is a candidate for itself with `(tier 0, φ, 65535, hops 0)`. Pass 1:
  relax every undirected edge from a hop-0/covered neighbour. Pass 2: relax from each node's best
  hop-1 candidate. Keep each node's best key (single best per layer). This matches DISS §3.2
  ("priority DescribedBy, LabelledBy, caption/table relations, structural containment; minimum
  endpoint φ first, then ψ, then hop count, then deterministic index"). The result is stored per
  node as `alt_target: u32` (`u32::MAX` = none), `alt_hops: u8`, `alt_kind_first: u8` (first edge
  kind on the path, for the spoken relation word), so `browse.coverage_alternative` is an O(1)
  lookup on the Reader, and `info.coverage` ×2 never computes graph search on the Reader.

  **Exact semantics (r1.1).** `alt_target` is computed and stored only for nodes whose status is
  `Partial`; for `Covered`, `Uncovered`, `Redacted`, `Unknown` and `ExcludedStructural` it is
  `u32::MAX`. In particular an `Uncovered` node (`φ = 0`) has **no alternative** and
  `browse.coverage_alternative` / `info.coverage` ×2 answer the boundary sentence "no covered
  alternative" without jumping. This follows directly from the unchanged `ψ` definition (§3.3):
  `c(v) = φ(v) = 0` for an Uncovered node, so every edge incident to it has
  `ψ = W · min(c_i, c_j) = 0`, and §3.6 only traverses `ψ > 0` edges; the empty set of such paths
  is the correct result. **Ruling (review blocker R2):** option (a) — giving an Uncovered node a
  non-zero endpoint coverage to make edges usable — is rejected because it would break the thesis's
  verified `ψ` property (`ψ = 0` iff an endpoint has `φ = 0`, p. 40) and the monotonicity/ordering
  guarantee (uncovered content could outrank partially covered content), even though the numeric
  goldens (`8/17 → 30840`, `ψ = 36/85 → 27756`) would stay unchanged because they use covered
  endpoints. A structural fallback for Uncovered nodes would need its own defined score unrelated to
  `ψ`; that is deferred to 0.6.x (a separate decision) and must not be simulated by relaxing `ψ`.
  `Redacted` nodes never participate (edges to them have `ψ = 0`; hidden status is never revealed);
  tests must assert `Uncovered` → `alt_target = u32::MAX` and the boundary sentence, even when an
  adjacent `Covered` node exists.
- **Alternative speech.** The target is jumped via `ReviewMsg::JumpTo` (GV-4) and the destination is
  spoken through the existing review presentation; the alternative line before/with it names only
  the target's normal accessible name/role and the relation kind (no numeric score). If the target
  has no name, the existing role/“unnamed” wording is used.

### 3.7 Requirement and weight tables (heuristic, versioned data)

**`RequirementTable req.v1`** (per-mille `[r_speech, r_braille, r_layout]`; evaluate in order).
Roles are `SemRole` codes (`crates/gorca-model/src/sem/role.rs`). All values are heuristic initial
priors `[H]`, versioned; a table change bumps the version string and regenerates golden tests.

| Order | Rule (on `NodeFeatures` after `redacted`/`struct_known` checks) | Class | r (speech, braille, layout) |
|---|---|---|---|
| 1 | `redacted` | `Redacted` | — |
| 2 | `!struct_known` | `Unknown` | — |
| 3 | role `Figure` (23) or `Img` (29), `desc_len > 0` | `FigureDescribed` | (800, 200, 0) |
| 4 | `Figure`/`Img`, `desc_len = 0`, `name_len > 0` | `FigureNameOnly` | (800, 200, 200) |
| 5 | `Figure`/`Img`, `desc_len = 0`, `name_len = 0` | `FigureUndescribed` | (0, 0, 1000) |
| 6 | role `Math` (39) | `Math` | (500, 800, 200) |
| 7 | table family: `Table` 66, `Grid` 25, `TreeGrid` 76, `Row` 54, `RowGroup` 55, `Cell` 10, `GridCell` 26, `ColumnHeader` 13, `RowHeader` 56 | `TableStructure` | (700, 600, 200) |
| 8 | role `Code` (12); requires `name_len+desc_len+text_len > 0` else exclude | `Code` | (1000, 300, 0) |
| 9 | text family: `StaticText` 81, `Paragraph` 49, `Heading` 28, `ListItem` 34, `Link` 31, `Button` 8, `Checkbox` 11, `Radio` 51, `Switch` 64, `Tab` 65, `TextBox` 70, `SearchBox` 59, `ComboBox` 14, `SpinButton` 62, `Slider` 61, `MenuItem` 42, `MenuItemCheckbox` 43, `MenuItemRadio` 44, `Option` 48, `TreeItem` 77, `Term` 69, `Definition` 17, `Blockquote` 7, `Caption` 9, `Time` 87, `Note` 47, `Details` 84, `Summary` 85, `Comment` 82, `Suggestion` 83, `Deletion` 18, `Insertion` 30, `Emphasis` 89, `Strong` 90, `Mark` 37, `Subscript` 91, `Superscript` 92, `Meter` 45, `ProgressBar` 50, `Status` 63, `Alert` 2, `Log` 35, `Tooltip` 74; requires any of name/desc/text length > 0 else exclude | `TextContent` | (1000, 100, 0) |
| 10 | structural/container roles: `Unknown` 0 (no content only), `Generic` 1, `Application` 4, `Document` 20, `DocumentWeb` 21, `Window` 79, `Dialog` 19, `AlertDialog` 3, `Group` 27, `List` 32, `Menu` 40, `Menubar` 41, `Toolbar` 73, `TabList` 67, `TabPanel` 68, `Tree` 75, `Form` 24, `Region` 53, `Main` 36, `Navigation` 46, `Banner` 6, `ContentInfo` 16, `Complementary` 15, `Search` 58, `Feed` 22, `Article` 5, `ListBox` 33, `RadioGroup` 52, `Presentation` 93, `Separator` 60, `Scrollbar` 57, `Iframe` 88, `Marquee` 38, `Timer` 72 | `Structural` | excluded (R = 0) |
| 11 | any other role (fallback): if any length > 0 → `FallbackText` (1000, 100, 0); else excluded structural | `FallbackText` / `Structural` | as stated |

Rationale follows DISS §3.2 and the report table: speech conveys text; braille carries exact
spelling/code/math/table structure; layout names visual/spatial content that no text alternative
covers. Data-driven parts: the role sets, conditions, per-mille values, class names and version id
are table rows (const data + Python mirror); code only evaluates conditions. Heuristic parts: every
value above; `Unknown ≠ Absent` handling is contract. Calibration: label a fixture corpus (GTK3/4,
web fixtures, tables, formulas, images with/without descriptions, unknown/redacted) and review
misclassifications before default-on; a table change is a versioned diff, never an ad-hoc core
branch.

**`WeightTable wt.v1`** (per-mille): `Child 900, FlowNext 800, LabelledBy 950, DescribedBy 900,
Controls 850, FlowsTo 800, GeomBelow 500, GeomRightOf 500`; `c_struct = 1000/750` as §3.3; tiers
`0 = {DescribedBy, LabelledBy, Controls, FlowsTo}`, `1 = {Child}`, `2 = {FlowNext, GeomBelow,
GeomRightOf}`; within-tier kind priority `DescribedBy < LabelledBy < Controls < FlowsTo` (lower
ordinal preferred). Heuristic `[H]`; provenance-aware weights are a later slice.

**`FieldParams field.v1`**: channel order `[Speech, Braille, Layout]`, `θ_q16 = 32768` (0.5),
`λ_milli = 150` (0.15), `max_hops = 2`, `GraphLimits` default (`max_nodes = 50_000`,
`include_geometry = true`), `EncodingParams { max_scalars = 4096 }` for R3, `RRF_K = 60`, RRF
weights `(text 1.0, structure 0.5, graph 0.25)`, `D(A)` boundaries/weights supplied only by eval
config. Parameters are not user settings in 0.6.0; they are stamped into snapshot metadata and the
export. Any change bumps `field.v1` (or the relevant table version).

**Mapping thesis constructs to gorca (concept-by-concept).**

| Thesis construct | gorca representation | Note |
|---|---|---|
| `G = ⟨V,E,W,S⟩` (Eq. 1 p. 31) | `GraphSnapshot` nodes/edges + `PresentationSnapshot` overlay (req/φ/status; `w`/ψ per edge) | `gorca-graph` types unchanged |
| Ontology classes/relations `O` (pp. 32–37, Appendix B) | `SemRole` code + `RequirementTable` role rows; `EdgeKind` + `WeightTable`; no RDF/OWL/SHACL runtime | concepts as versioned Rust data |
| Requirement `r(v)` (Eq. 3 p. 38) | `req: [u16;3]` per-mille from `NodeFeatures` only (no raw text) | heuristic table |
| Profile `u(p)`, context `k(c)` | live output availability `[Speech, Braille, Layout=0]`; `k = 1` | no environmental sensing |
| `φ` (Eq. 4 p. 38) | fixed-denominator `phi` in `gorca-represent`, Frac16 | defect corrected |
| `ψ` (Eq. 5 p. 39) | `psi` with transparent structural endpoint coverage, per-mille `w` | adaptation documented |
| Relevant layer `V_s` (Eq. 6 p. 40) | `V_pres` under fixed `M_cur`, `θ`; statuses Covered/Partial/Uncovered/Unknown | ∃ quantifier removed |
| `M*` (Eq. 7 p. 45) | diagnostic only, mean-normalised, A1 exact enumeration + A2 proof | never auto-applies |
| FLF/DLF switching (p. 47) | not implemented (output channels are not redundant sensors; thresholds absent in thesis) | input fusion unchanged |
| SOM 8×8 (pp. 47–49, 60–62) | out of scope; profile vs content map conflated, features/init missing | MapSurface/Phase 4 later |
| `D(A)` (Eq. 8 pp. 49–50) | eval helper + eval config, equal weights default, out-of-range flag | not runtime |
| OWL relation `associated with` / cosine (p. 61) | R4a derived ranking only; no graph edge kind added | overlay-only if ever materialised |

### 3.8 Content vectors and Related ranking (0.6c only)

This is the minimal ADR-0002-compatible subset (§3, §5.3, §6, §7); no sidecar, no model, no
persistence.

- **Session key.** `K_session` is 32 random bytes from the OS RNG at daemon start, RAM only,
  zeroised on drop, never logged/persisted. No keyring/label-memory key in 0.6.0.
- **ContentKey.** `gorca_model::fact::ContentKey(u128)` (existing type, `fact.rs:55`) =
  `keyed_hash(K_session, "gorca.ck.v1" ‖ modality_tag ‖ view_version ‖ normalised_input)[0..16]`.
  `modality_tag` = `text/v1` or `struct/v1`; `view_version` = `1`. **Hash primitive question Q-3:**
  ADR-0002 §7.1 names keyed BLAKE3; `blake3` is not in the current lock/cache. 0.6c uses a
  `KeyedHash` trait with the exact domain string and 128-bit truncation; recommended implementation
  is keyed BLAKE3 (pure Rust crate, add to the workspace, no network at runtime) if the dependency
  addition is approved; if not approved, keyed HMAC-SHA-256 (`sha2` is already in the lock via
  `gorca-plugin-host`) is the fallback. Keys are RAM-only, so no persistence compatibility is
  affected; the domain string and truncated output are identical. Eligibility is checked before any
  key is computed (PR-1).
- **Normalised input.** For eligible nodes: text view = NFC, whitespace collapsed and trimmed,
  case preserved, `name ⏎ description` plus non-editable leaf text (editable content excluded per
  X-3; its name/description may be used only if allowed), truncated at the encoder limit
  (4096 scalars) *before* hashing; empty result → no key/no vector. Structure view = deterministic
  token string over `NodeFeatures` only: `role:<code>`, `depth:<bucket 0/1/2/3/4+>`,
  `children:<bucket 0/1/2-3/4-7/8+>`, `flags:<selected bits>`, `app_class`. No child-role histogram
  is available in GV-2 and none is invented.
- **Encoder `HashNgramV1`** (`EncoderId { kind: HashNgram, version: 1, dim: 256 (text) / 64
  (structure) }`): case-folded (Unicode lowercase) alphanumeric word unigrams and 3-grams over each
  word with boundary markers; each token → keyed hash → bucket `h % D` and sign bit; raw term
  frequency per token; sublinear weight `1 + floor(log2(tf))`; accumulate signed integer bucket
  counts in lexicographically sorted token order (order independent of hash-map iteration); compute
  the L2 norm in `f64` and store **f32** unit-normalised vectors (deterministic fixed accumulation
  order). No stopword removal, no language model, no network. **[correction to DISS §3.2 proposal]
  Q8 quantisation is not used:** ADR-0002 §5.3 VI-3 bans i8 quantisation for embedding recall and
  VI-4 defines cosines on L2-normalised f32 vectors; f32 D=256/64 is consistent with `ExactF32`,
  and duplicate content keys keep unique vector counts far below node counts (10k nodes ≈ 10 MiB,
  under the 96 MiB cap; the LRU bounds the worst case; f16 storage is a later option if PM-3 shows
  no ranking loss). Deterministic scalar implementation in 0.6c; SIMD kernels in `gorca-cpu` only
  after profiling and with bit-equal canonical reduction tests.
- **Store.** `gorca-features::FeatureStore`: `(ContentKey, EncoderId) → VectorEntry { data:
  Arc<[f32]>, refcount }`; posting list `ContentKey → SmallVec<NodeIndex>`; hard cap 96 MiB
  (ADR-0002 RT-2/PM-7); LRU evicts unreferenced entries; if the cap prevents encoding the rest of
  the active scope, the index is marked partial (disclosure "related index partial") and no entry
  exceeds the cap; no persistence, no files, no logs of vectors or full keys (PR-3; diagnostics
  counts only). Scope close/app Gone/revocation/masking drops entries immediately (RT-4).
- **Eligibility.** Reuses X-1..X-11: password roles and descendants excluded; editable text
  content excluded (X-3; accessible name/label allowed only as above); sensitive apps, private
  windows and secret-marked subtrees excluded (X-5/X-6/X-10); terminal content excluded in 0.6.0
  (X-7 default off; no `perception.terminal_content` key in schema 10); X-11 line filter reused
  from core find over name/description/text lines, dropping whole secret lines before hashing;
  redacted nodes excluded. Eligibility and key creation are instrumented for the canary gate (zero
  keys for any canary input). Unknown/unfetched nodes get no vector.
- **`ExactF32` index (`gorca-vector`).** `VectorIndex` trait exactly as ADR-0002 §5.2: `dim`,
  `len`, `upsert(ItemId, &[f32])`, `remove(ItemId)`, `knn(q, k, filter)` with filter applied before
  ranking, ties by `ItemId` ascending, fixed scalar dot-product order; returns up to `k` summed
  cosine scores. No `HnswF16`/`ann` feature in 0.6.0.
- **Related ranking (R4a).** Query = current node's text view vector (if the node is ineligible or
  has no vector → boundary "no related content"). Candidates = eligible content nodes in the
  same scope with text vectors, excluding nodes sharing the query's `ContentKey`; duplicate
  posting lists are expanded after ranking unique keys. Three rank lists: (1) text cosine desc;
  (2) structure cosine desc; (3) graph proximity ≤ 2 hops (undirected overlay, `ψ > 0`), ordered
  by (hops asc, ψ desc, node index asc). Late fusion by weighted reciprocal rank:
  `score(x) = Σ_v w_v / (RRF_K + rank_v(x))` with weights `(1.0, 0.5, 0.25)`, `RRF_K = 60`, fixed
  sum order in `f64`, descending, ties by node index; absent lists contribute 0. Items are the
  candidate blocks; labels resolved at page time from the live model (never stored in the field or
  store). No scores or cosines are spoken. Section-level grouping is deferred.
- **ContentKey-only graph edges** (optional later): if a cosine-derived `associated` edge is ever
  materialised, it lives in the presentation overlay with its own kind/weight; `gorca-graph::EdgeKind`
  is not changed.

### 3.9 Extractive gist/outline (R4b, stretch/0.6.x)

Not in the 0.6.0 exit gate; designed so the key and command can be reserved now. Candidates are
eligible, covered content blocks in the scope (headings, paragraphs, list items, captions, named
controls); **no hard candidate cap** (owner rule: no artificial caps); the worker aborts by deadline
and cancellation. Relevance `r_i` = bounded deterministic salience (role prior heading/landmark,
depth bucket, subtree landmark count from the snapshot, coverage status; non-personal in 0.6.x);
similarity `sim(i,j)` = cosine of block vectors (or token Jaccard fallback if vectors are absent).
Select `k = 3` (presentation length; expansion reveals more) by maximal marginal relevance:
`argmax_{i∉S} [λ_mmr r_i − (1−λ_mmr) max_{j∈S} sim(i,j)]`, `λ_mmr = 0.7`, deterministic
tie-break by node index; present in document order. Output is an explicit command utterance through
the existing presentation pipeline with a mandatory scope/length disclosure ("summary of the
scope, first 3 of N blocks; repeat to expand"), never replacing focus/alerts, never including
redacted/excluded nodes, cached by `(scope, revision, encoder, params, k)`. `browse.gist` and
`experimental.summaries` are reserved.

### 3.10 `D(A)` and task metrics (evaluation only)

Thesis Eq. (8) (pp. 49–50), Appendix A p. 89:

```
δ_i = (a_i − ã_{i,max}) / (ã_{i,max} − ã_{i,min})
D(A) = sqrt( Σ_i w_i δ_i² ),   Σ w_i = 1,  A = (ILT, IRS, FASR, SCI, MRE)
```

with per-metric `ã_max` (best) and `ã_min` (acceptability boundary) supplied explicitly in an
evaluation config; equal weights `w_i = 0.2` by default; `D = 0` at best; `D = 1` at boundary;
a value worse than the boundary yields `D > 1` and is flagged `out_of_range` (no silent clipping);
NASA-TLX (0–100, lower better) is reported separately, not inside `D(A)`. Task metrics: ILT
(interface learning time, min, lower better), IRS (item retrieval speed, s, lower better), FASR
(fragment access success rate, ratio, higher better), SCI (structural comprehension index, ratio,
higher better), MRE (7-day retention estimate, ratio, higher better), NASA-TLX (workload). `D(A)`
is a reporting metric, never runtime, never used to rank nodes or configure the field; helper lives
in `gorca-represent::eval` and the Python reference. **Thesis Table 4 effect sizes are not
reproducible for 5/6 metrics and raw data are absent (DISS §1.7); they are not targets or
boundaries.**

### 3.11 Validation plan for the mathematics

- **Golden vectors:** all rows in §3.2 and the `W=0.9 → ψ=27756` row, exact integer comparators;
  `D(A)` boundary values (`D=0` at best, `D=1` at boundary, `D>1` flagged).
- **Negative tests (frozen):** printed Eq. (4) counterexample values and non-monotonicity; raw
  objective vs mean-normalised (identical-node replication changes raw `M*`, leaves mean `M*`);
  thesis `∃M,p,c` layer vacuity noted as a doc test not a runtime API.
- **Property tests** (exhaustive small domains + seeded deterministic generation/proptest dev-dep):
  P1 monotonicity/range; P4 no overflow; ψ bounds and tie-break; status precedence; alternative
  path score ordering and ≤ 2 hops; A1 = brute force; A1 = A2 on exact inputs and within 2⁻¹⁵ bound;
  table snapshots over representative `NodeFeatures` (text, heading, code, table, math, figure
  with desc / name-only / none, canvas-like fallback, structural, redacted, unknown); `phi` fixed
  vs printed oracle.
- **Reference implementation:** Python script under `tools/research/representation/` reproduces
  every golden vector, table evaluation, M*/A1/A2 and D(A), and emits `vectors.json` consumed by
  Rust tests (disjoint from the Rust crate).
- **Dissertation citations:** Eq. (3)–(6) and properties pp. 38–40; worked fragment pp. 41–43;
  Eq. (7), complexity and λ p. 45–47; SOM pp. 47–49 (out of scope); Eq. (8) pp. 49–50; Table 4
  pp. 67–68 (caveat); Appendix B pp. 90–99 (ontology counts; no runtime).

## 4. User-visible preview scope

### 4.1 Commands, keymap and gates

All preview commands are explicit command outputs (like `review.where` / `info.where_am_i`), not
automatic announcements; therefore no new `report.*` key is added and no verbosity field changes.
`CONTEXTS = Focus | Browse | Review` (`0b00_1110`), not Chooser/Prompt.

| Command (stable TOML name) | Behaviour | Multi-press | Runtime gate | Availability |
|---|---|---|---|---|
| `info.coverage` | Speak orientation summary of the current scope: scope kind, counted content nodes, Covered/Partial/Uncovered/Unknown counts, truncation notice, "no active output channel" when `M_cur = ∅`. ×2 adds role-class counts and, if the current node is `Partial`, its nearest covered alternative (target name/role + relation); for `Uncovered` (φ = 0) and all other statuses it says "no covered alternative". Boundary on cold cache: "coverage not ready yet" (request warms the cache). | Repeat{max:2} | `Preview` | `Implemented` (0.6b) |
| `browse.coverage_list` | Open Chooser "Scope coverage" over the current scope; categories in order **Uncovered, Partial, Unknown, Covered** (empty omitted; Redacted/Structural never listed). Items show the node's normal label/role and status word (no numeric score); Enter = `Move` → `JumpTo` destination and normal review presentation; filter uses the chooser fold filter; paging via precomputed status lists. Pending cold build uses `PageResult::Pending` + listener; on deadline/error shows "coverage unavailable". | Single | `Preview` | `Implemented` (0.6b) |
| `browse.coverage_alternative` | For current focus/browse-cursor/review node, if `Partial` then `JumpTo` its precomputed nearest covered alternative and speak the destination through normal review presentation; `Uncovered` (ψ = 0 on all incident edges) and all other statuses answer "no covered alternative"; cold cache "coverage not ready yet" (warms only). | Single | `Preview` | `Implemented` (0.6b) |
| `browse.related` | Open Chooser "Related here" for the current node/block: ranked related blocks (text + structure cosine + ≤2-hop proximity, RRF); Enter = `JumpTo`; boundary "no related content" / "related index partial" disclosure; off/cold pending handling as above. | Single | `Related` | `Planned(Later)` in 0.6b; `Implemented` in 0.6c |
| `browse.gist` | Speak extractive gist/outline with scope/length notice; ×2 expands more blocks; boundary "gist unavailable". | Repeat{max:2} | `Summaries` | `Planned(Later)` (stretch/0.6.x) |

- **Keymap:** **no default bindings** in the four presets (`presets/*.toml` unchanged) so a user
  who never enables preview sees no new grabbed keys and no swallowed gorca chords. Commands are
  discoverable in `input.command_list` and learn mode; help text names the required setting.
  `RuntimeGate` gains `Preview`, `Related`, `Summaries` (append-only bits `0b100`, `0b1000`,
  `0b10000`; `ALL` grows). A user-bound **non-gorca** chord is compiled into the gate's grab set
  (`gated_chord_grabs`) and is grabbed only while the gate is open (`Preview = effective
  representation`; `Related = representation && related`; `Summaries = representation && related &&
  summaries`); while closed the keys pass to the application. A user-bound gorca chord is swallowed
  by Mutter while off; its handler answers the boundary sentence "preview disabled" and does no
  work. Learn mode when a closed-gate command is invoked says the help plus "preview disabled"
  (or "not available yet" for `Planned`).
- **No new mode.** Coverage/Related are `Mode::Chooser` sources (ADR-0034); selection closes the
  chooser and emits `ChooserEffect::JumpTo`. `ChooserEffect` gains one additive variant
  `JumpTo { target: JumpTarget }`; the Reader's `apply_chooser_effects` calls
  `review_jump_to(target, JumpReason::Graph, fx)` and then speaks the destination through the
  existing review/browse presentation (same wording as moving the review cursor; no ad-hoc text).
  `ItemKey::Opaque` gets a new tag `TAG_REPRESENT = 4` (existing tags 0..3 unchanged) encoding the
  node index within the immutable scope field; `validate` checks the live scope revision/node
  attachment; `review_jump_to` revalidates the target.
- **Scope selection.** Browse over a doc → `GraphScope::Document(doc)`; Review on a Doc node or
  Document position → that document; Review on a native node → its surface root
  `GraphScope::Surface(surface)`; Review on `Desktop` → `GraphScope::Desktop`; Focus → focused
  window surface root (no focused surface → Desktop; no scope → boundary "no coverage available").
  A target scope that disappeared → boundary sentence, no mode change.

### 4.2 What is spoken and brailled

- `info.coverage` summary is an explicit compact utterance composed from catalog messages with
  numeric arguments (counts/status words only; no `φ`/`ψ`/`M*` numbers, no hidden rank). It enters
  the existing presentation pipeline (ADR-0022) and is rendered to speech and to braille by the
  existing braille renderer only if braille is active; the preview **never** enables, disables or
  reformats speech or braille. A new append-only `Reason::Preview` code (12) is added to
  `gorca-present-ir` and an existing content/field kind carries the catalog message; if the
  pipeline requires a new field kind, it is appended with a code and tests (no `PRES_IR_VERSION`
  bump; append-only rule ADR-0022 §2.5). Alternative/related destinations are spoken by the
  existing `Reason::Review`/`BrowseLine` composition, not new wording.
- Chooser titles/categories/item statuses are catalog messages (en/ru) through the existing
  `ChooserTitle`/`ChooserItem` presentation; item labels/details come from the existing live label
  path (`element_label`/`element_detail_with_label`) at page time; redacted nodes never enter a
  page; nothing is stored in the field.
- Boundary/failure sentences ("coverage unavailable", "coverage not ready yet", "no covered
  alternative", "preview disabled") are primary outcomes of an explicit command (exempt from
  `report.*` per ADR-0035 §2.7). There are no ambient/automatic preview announcements.
- **No config/settings side effects:** the preview reads `M_cur` but never changes
  `braille.enabled`, `speech.mode_cycle`, punctuation, verbosity or keymaps.

### 4.3 Settings: schema 10 `[experimental]`

One schema bump in 0.6b (`SCHEMA = 10`, serialised per CF-8) adds the `[experimental]` section:

| Key | Type / default | Effective rule | Since | Notes |
|---|---|---|---|---|
| `experimental.representation` | bool `false` | master switch for R1/R2 field, coverage, alternative; false ⇒ no worker, no cache, no commands work | 10 | 0.6b |
| `experimental.related` | bool `false` | effective iff `representation && related`; enables R3/R4a vectors + `browse.related` | 10 | reserved/no-op in 0.6b; active in 0.6c |
| `experimental.summaries` | bool `false` | effective iff `representation && related && summaries`; enables R4b gist | 10 | reserved; stretch/0.6.x |
| `experimental.map_surface` | bool `false` | reserved per ADR-0002 §8/§13 Phase 4; accepted, no effect in 0.6.0 | 10 | map is later after PM-11 |

- **Classification:** `classify("experimental", _) → (KeyScope::Base, false, true)` (default-deny
  privacy class, consistent with `[sources]`/`[security]`): process-wide, never inside a profile or
  vendor row, user base file only, L5 always wins. `row_restart(..., 10)` for all four keys.
- **Safe mode:** all four effective values are forced false at startup (the global file stays
  readable/editable in safe mode; no worker starts; one info log line). `gorca config check`
  accepts the section; it emits diagnostics (not errors) when `related = true` without
  `representation`, or `summaries = true` without `related`; startup never fails on settings.
- **Hot reload vs restart:** all four are `Apply::Restart`; `gorca ctl set experimental.*` saves to
  L5 and reports restart required. Changing them live would start/stop workers and reset privacy
  state in a running process; restart is the simple safe boundary (same as `[sources]`).
- **Migration 9→10:** stamp-only, comment- and unknown-key-preserving (`load.rs` `MIGRATIONS`
  appends `migrate_9_to_10`); fixture `crates/gorca-config/tests/fixtures/schema9.toml` migrates
  cleanly. Docs: `docs/config-reference.md` default block `schema = 10` with `[experimental]`;
  `docs/user-guide/preview.md` (new, 0.6d); `docs/status.md` row 0.6; `docs/design/modes.md`
  command table note; `docs/decisions.md` entries.

### 4.4 Diagnostics and debug export

- **Counters** (existing `gorca ctl status` / `counters.toml` `[extra]` style; counts/bytes only,
  never node keys, names, text, keys or vectors): `repr_field_builds`, `repr_field_hits`,
  `repr_field_misses`, `repr_field_failures`, `repr_field_nodes`, `repr_field_edges`,
  `repr_field_bytes`, `repr_field_ms_p99` (or histogram buckets); for 0.6c `repr_related_builds`,
  `repr_related_queries`, `repr_related_failures`, `repr_vector_entries`, `repr_vector_bytes`,
  `repr_encode_failures`, `repr_keys_blocked` (eligibility), `repr_revocations`, `repr_safe_off`.
  Diagnostics expose no content, no vector values, no 16-byte keys (at most a 4-byte prefix if a
  future log needs it; 0.6.0 logs none).
- **`gorca debug field-export [--scope ...] [--format jsonl] [--out PATH] [--fixture PATH]
  [--max-nodes N] [--state-dir PATH]`** (new `gorca-daemon/src/field_export.rs`, parallel to
  `graph_export.rs`; separate from GV G3): read-only, short-lived process, offline fixture mode
  implemented in 0.6b (the live-scope request seam keeps the same known open item as
  `graph-export`; if live scope is not wired it reports that instead of guessing). Schema
  `gorca.field.v1`, deterministic byte-equal JSONL, no timestamps, no raw text/keys, redacted nodes
  keep role/structure with zero req/φ and `status:"redacted"`: header `{"kind":"field","schema":
  "gorca.field.v1","scope":...,"revision":...,"epoch":...,"truncated":...,"params":{...},
  "channels":"speech+braille","availability":[...],"context":[...]}`; node
  `{"kind":"node","i":0,"role":...,"depth":...,"redacted":...,"req":[..],"phi":..,"status":"…",
  "class":"…","alt":null|{...}}`; edge `{"kind":"edge","from":..,"to":..,"edge":"child",
  "weight":..,"psi":..}`. Existing GV JSONL fixture (2601 B) is untouched.

## 5. Architecture

### 5.1 Crates, modules and dependency rules

| Crate / module | Kind | Contents | Dependencies |
|---|---|---|---|
| `crates/gorca-represent` (new, 0.6a) | neutral, tokio-free, pure | `Channel`, `Milli`, `Frac16`, `ReqVec`, `Availability`, `Context`; `phi`, `psi`, `CoverageStatus`, `classify`; `RequirementTable` (`req.v1`), `WeightTable` (`wt.v1`), `FieldParams` (`field.v1`); `FieldSnapshot` + `build_field(&GraphSnapshot, …)`; `FieldSummary`; `select_configuration` (A1 enumeration + A2 oracle); `alternative` precompute; `D(A)` eval; deterministic `to_jsonl`; `ChannelBenefit` diagnostic. No tokio, no transport, no connector/doc types, no `unwrap`, no floats in field math. | `gorca-model`, `gorca-graph` only |
| `crates/gorca-vector` (new, 0.6c) | neutral, tokio-free | `VectorIndex` trait, `ItemId`, `ExactF32` (scalar first; canonical reduction), f32 cosine helpers | `smallvec` (existing); no tokio |
| `crates/gorca-features` (new, 0.6c) | neutral, tokio-free | `KeyedHash` + `ContentKey` derivation (uses `gorca_model::fact::ContentKey`), `Eligibility`/`Exclusion`/`PrivacyPolicy` types, `EncoderId`, `HashNgramV1` text/struct views, `FeatureStore` (RAM LRU, postings, cap 96 MiB), no persistence | `gorca-model`, `gorca-vector`, `smallvec`; `blake3` or `sha2` (Q-3) |
| `crates/gorca-core/src/representation/` (new, 0.6b/0.6c) | core module | worker/service (`ScopeSource`, request/reply, generation/epoch, deadlines, cache state machine), `ScopeField` + `Vec<ScopeNodeRef/JumpTarget>` side table, coverage chooser source `chooser/sources/coverage.rs`, related source `chooser/sources/related.rs` (0.6c), command handlers, eligibility adapter for vectors, diagnostics counters | core only; imports `gorca-represent` (and `gorca-features`/`gorca-vector` in 0.6c); no connector types |
| `crates/gorca-graph` (additive, 0.6b) | neutral pure | add `build_snapshot_with_ids` (same deterministic pre-order traversal, returns parallel `Arc<[P::Id]>`); `GraphSnapshot`/`NodeFeatures`/`EdgeKind`/export untouched; GV G3 fixture unchanged | unchanged (`gorca-model`) |
| `crates/gorca-core/src/chooser/` | additive | `ChooserEffect::JumpTo { target: JumpTarget }`; `TAG_REPRESENT = 4`; effect dispatch speaks destination via existing path; `ChooserSource` unchanged | existing |
| `crates/gorca-core/src/commands/`, `gorca-i18n` | additive | `CoreCmd` variants appended, `SPECS` rows, `RuntimeGate::{Preview, Related, Summaries}`, context mask Focus|Browse|Review, catalog en/ru help/strings, no preset bindings | existing |
| `crates/gorca-config` | schema 10 | `SCHEMA = 10`, `ExperimentalSettings` struct/apply/defaults/patch, `SETTINGS` rows `since 10`, `classify` branch, `migrate_9_to_10`, tests/fixtures, config-reference update | existing |
| `crates/gorca-present-ir` | additive | append-only `Reason::Preview` code; if needed an appended field kind; version stays 1 | existing |
| `crates/gorca-daemon` | wiring | startup read of `[experimental]`, safe-mode forcing, spawn representation worker only when effective representation on, counters, `debug field-export` CLI (new file), no model/network/DBus in worker | core, represent, features/vector (0.6c) |
| `crates/gorca-bench`, `gorca-testkit`, `tests/` | gates | field/related benches, fixture corpora, canary harness, private-session chooser tests | existing |

**xtask deps rules (additive, 0.6a/0.6b/0.6c):** add `gorca-represent`, `gorca-vector`,
`gorca-features` to `NEUTRAL` (rule 1) and `TOKIO_FREE` (rule 4); add a new rule 15 (pure
representation layer): `gorca-represent` may depend only on `gorca-model` and `gorca-graph`;
`gorca-vector` on no workspace crate except `gorca-model`/`smallvec`; `gorca-features` on
`gorca-model`, `gorca-vector`, `smallvec` and its hash primitive. No HTTP/TLS/ort/pixel crate
(rules 10/11 unchanged; `gorca-models` and `gorca-perceive` are not created). `gorca-core` may
depend on the neutral crates; no connector namespace (`gorca-connector-*`, `atspi`, `accesskit`,
`zbus`) in `gorca-represent`/`gorca-vector`/`gorca-features`. `xtask deps`/strings/legacy gates
must pass.

### 5.2 Data structures and interface sketches

```rust
// gorca-represent (pure, fixed point)
pub enum Channel { Speech = 0, Braille = 1, Layout = 2 }
pub const MILLI: u16 = 1000;
pub const ONE16: u16 = 65535;
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)] pub struct Milli(pub u16); // 0..=1000
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)] pub struct Frac16(pub u16);  // 0..=65535
pub struct Req { pub r: [Milli; 3] }       // speech, braille, layout
pub enum CoverageStatus { Covered, Partial, Uncovered, ExcludedStructural, Redacted, Unknown }
pub enum ReqClass { TextContent, Code, TableStructure, Math, FigureDescribed, FigureNameOnly,
                    FigureUndescribed, FallbackText, None }
pub struct FieldParams { pub theta: Frac16, pub lambda: Milli, pub max_hops: u8, /* versions */ }
pub fn phi(r: &[Milli; 3], u: &[Milli; 3], k: &[Milli; 3], m: ChannelMask) -> Frac16; // R==0 -> caller excludes
pub fn psi(ci: Frac16, cj: Frac16, weight: Milli) -> Frac16;

#[repr(C)]
pub struct NodeField {            // 16 B
    pub req: [u16; 3],           // per-mille
    pub phi: u16,                // Frac16 under M_cur
    pub alt_target: u32,         // u32::MAX = none
    pub status: u8,              // CoverageStatus code
    pub class: u8,               // ReqClass code
    pub alt_hops: u8,
    pub alt_kind: u8,
}
pub struct FieldMeta { pub schema: &'static str /* "gorca.field.v1" */, pub scope: GraphScope,
    pub revision: u64, pub epoch: Epoch, pub truncated: bool, pub params: FieldParamsMeta,
    pub channels_mask: u8, pub availability: [u16; 3], pub context: [u16; 3] }
pub struct FieldSnapshot {        // immutable Arc, CSR forward + reverse
    pub meta: FieldMeta,
    pub nodes: Arc<[NodeField]>,
    pub edge_offsets: Arc<[u32]>, pub edge_targets: Arc<[u32]>, pub edge_kinds: Arc<[EdgeKind]>,
    pub edge_weight: Arc<[u16]>, pub edge_psi: Arc<[u16]>, // sorted (from,to,kind); deterministic
    pub rev_offsets: Arc<[u32]>, pub rev_sources: Arc<[u32]>, pub rev_edge: Arc<[u32]>,
    pub summary: FieldSummary,    // counts by status/class + per-status node-index lists
}
pub enum ConfigDiag { Computed { best: ChannelMask, subsets: SmallVec<[SubsetScore; 7]>,
                                 margins: [Option<Milli>; 3] }, NoPresentable, NoChannels }
pub fn build_field(g: &GraphSnapshot, avail: [Milli; 3], ctx: [Milli; 3], p: &FieldParams) -> FieldSnapshot;
pub fn select_configuration(f: &FieldSnapshot, p: &FieldParams) -> ConfigDiag; // diagnostic only
```

`FieldSummary` stores `counts_by_status: [u32; 6]`, `counts_by_class: [u8; 9]` and four index
lists (`uncovered`, `partial`, `unknown`, `covered`, each `Arc<[u32]>` in node order) so a chooser
page is a slice copy of at most `PAGE_ITEMS` indices and never scans the snapshot. Per-node
`alt_*` fields make `browse.coverage_alternative` O(1). The core side table
`ScopeField { snapshot: Arc<FieldSnapshot>, targets: Arc<[ScopeNodeRef]>, rev, epoch }` maps index
→ `(GraphScope, ReviewNode)` for `JumpTo` and label lookup; it is live-only and never exported.

**Core worker protocol (0.6b):**

```rust
struct FieldKey { scope: GraphScope, revision: u64, epoch: Epoch, avail_mask: u8,
                  params: FieldParamsVersion }
enum ScopeSource { Document(DocId, DocRead), Surface(NodeKey, MirrorHandle),
                   Desktop(Vec<(NodeKey, MirrorHandle)>), Fixture(GraphSnapshot, Vec<ScopeNodeRef>) }
enum ReprRequest { Build { job: u64, key: FieldKey, source: ScopeSource } }
enum ReprReply  { Built { job: u64, key: FieldKey, field: Arc<ScopeField> },
                  Failed { job: u64, key: FieldKey, err: ReprError } }
enum ReprError  { Timeout, Canceled, Stale, Unavailable, Internal }
enum FieldState { Off, Empty, Building { job: u64, started: Instant },
                  Ready { key: FieldKey, field: Arc<ScopeField> },
                  Failed { key: FieldKey, err: ReprError } } // retried by next explicit request
```

The Reader hands `ScopeSource` clones (cheap `DocRead`/`MirrorHandle` clones; no graph build, no
`Arc<WebDoc>` held across commands) to a single worker task (spawned only when
`effective_representation`; on the multi-threaded runtime / `cpu` pool, single writer for the
cache and later the feature store). The worker builds the GV snapshot via the existing
mirror/doc/desktop builders (using the additive id-parallel builder for the core target table),
then `gorca-represent::build_field`; it checks generation/epoch between phases and inside the
build every 256 nodes; a newer request for the same scope replaces the pending one (latest-wins)
and stale replies are dropped by job/epoch. The Reader reads `Arc<ScopeField>` synchronously from
the cache for warm commands; cold chooser sources return `PageResult::Pending` and answer through
`ChooserOut`; cold `info.coverage`/alternative speak "coverage not ready yet" and warm the cache
(no late automatic speech). The worker never runs for a non-chooser/command reason; no
subscriptions or background warming.

**0.6c additions:** `ScopeSource`-driven `related` worker path builds eligible blocks, computes
`ContentKey` + `HashNgramV1` vectors, fills `FeatureStore` and `ExactF32`, returns ranked indices;
`RelatedState { Status: Off | Absent | Building { job } | Ready { rev, index, partial } | Failed }`;
store keys are `(ContentKey, EncoderId)`; postings hold node indices; no app/doc writer changes
(eligibility evaluated inside the worker on the live snapshot before key creation — the documented
lazy subset of ADR-0002 K-I3; live push bindings are a later slice). `gorca-features` exposes a
neutral `Candidate { role, flags, name: Option<&str>, desc: Option<&str>, text: Option<&str>,
secret, editable, terminal, lines: ... }` view supplied by the core adapter with existing
secret/X-11 marks; `PrivacyPolicy::eligibility` is pure and runs before `ContentKey`.

### 5.3 Runtime properties: caching, bounds, deadlines, cancellation

- **Cache:** at most one `Ready` field per scope key (revision/epoch/availability/params); a small
  LRU cache of scope fields capped at **32 MiB** (budget, not a navigation cap; eviction only
  loses a cache and the next command rebuilds). Entries are dropped immediately on scope close,
  app Gone, document close, secret/revocation/masking epoch bump, or config restart. `FieldKey`
  includes the availability mask so toggling braille invalidates. **r1.3 as-built
  (2026-12-25):** a compatible Ready field is served across a revision-only live mirror bump
  while one coalesced background rebuild is queued (stale-while-rebuild, `FieldKey::compatible`
  excludes revision); any key incompatibility, privacy/masking epoch bump, X-5/X-6/X-10 secret
  mark or config load drops entries immediately, and the chooser issues at most one bounded
  refresh per open, so no incompatible or pre-secret field is served.
- **RAM bounds:** field snapshot ≈ 16 B/node (`NodeField`) + 8 B/node CSR offsets (forward+reverse)
  + ~4 B/content node status lists + 17 B/edge (4+1+2+2 forward + 4+4 reverse) ≈ **~28 B/node +
  17 B/edge** (≈ 0.48 MB for a 10k balanced tree, ≈ 4.8 MB for 100k); core `ScopeNodeRef` side
  table adds ~16 B/node live only. Feature store hard cap **96 MiB** (0.6c; LRU; partial index
  disclosure if full). Preview off: zero allocations, zero worker, zero cache.
- **Deadlines and classes:** `Field` Interactive **250 ms** (target build ≤ 1 ms/10k, ≤ 10 ms/100k
  overlay on top of G1; cold 10k ≤ 50 ms / 100k ≤ 200 ms p95); `RelatedQuery` Interactive 50 ms
  warm (target ≤ 30 ms p99); `RelatedBuild` Bulk **800 ms** per scope (cold 2k ≤ 400 ms p95);
  `Summary` Interactive **200 ms** (stretch). Every request has an absolute deadline and a job
  generation; the worker cooperatively checks cancel/deadline between slices (every 256 nodes /
  per block batch); results after deadline are dropped; on timeout the caller gets a boundary
  sentence/`PageError`, never a partial snapshot. No worker panic escapes (`catch_unwind` at the
  task boundary → `Failed`, worker restarted; no `unwrap` in non-test code). No step or time cap
  on user navigation; only per-step deadlines, abort keys, epoch cancellation and the GV
  call-size limit (`max_nodes 50_000` with `truncated` disclosed).
- **Non-interference:** no field/vector work on the Reader thread's focus/speech path; Reader reads
  only immutable `Arc<ScopeField>` (warm) and slices precomputed lists; `JumpTo` is the existing
  validated path; summaries are O(1) reads. Background builds yield to the live desktop
  (existing cpu pool/idle-priority convention); M-1 Δp99 ≤ 0.5 ms (target ≤ 0.2 ms) and absolute
  p99 < 15 ms unchanged.

### 5.4 Privacy fail-closed

- **R2** consumes only `NodeFeatures`/`GraphSnapshot` built by existing GV code, where X-5/X-6/X-7/
  X-10/X-11 redaction already ran; no raw text, no new keys, no persistence. Redacted nodes are
  `Redacted`, excluded from coverage lists/counts/speech, and never described as uncovered; their
  edges carry `ψ = 0`. Field snapshots/export carry no text, no lengths, no stable hashes (only
  role/depth/status/class/req/φ/ψ as specified); diagnostics carry counts only.
- **R3** evaluates eligibility **before** normalisation/hash/key (`PR-1`): password roles and
  subtrees excluded (X-1/X-2 including the name); editable content excluded (X-3; only the
  accessible name/description where allowed); sensitive apps/private windows/system prompts
  excluded via existing secret marks (X-5/X-6/X-10); terminal content excluded in 0.6.0 (X-7 off);
  X-11 line filter applied to all text/name/description lines before hashing; redacted nodes
  excluded. Session key random per process (RAM, zeroised); vectors are RAM-only, never persisted,
  never logged/exported; feature store dropped on scope close/revocation/masking epoch; no sidecar,
  no sockets, no model files, no network (xtask rules 10/11 unchanged). Canary suite is a mandatory
  release gate (§9).
- **PR-0:** coverage/related never filter, alter, delay or suppress normal speech/braille/focus/
  review output; alerts unaffected. Only excluded nodes are omitted from preview-specific
  diagnostics, never from reading.

### 5.5 Failure modes, safe mode and invariants

| Failure | Behaviour | Recovery / counter |
|---|---|---|
| Flag off / safe mode | No worker, no cache, no allocations; commands answer "preview disabled" and do nothing; no new key grabs | `repr_safe_off`; restart with flag on |
| Worker slow/hung/killed | Request fails at deadline +5 ms; `Failed` boundary sentence; core/Reader unaffected; worker task restarted | `repr_field_failures`; next explicit command retries |
| Stale revision/epoch/revocation | r1.3: a revision-only live bump keeps serving the last compatible Ready field while one coalesced background rebuild runs; an epoch/revocation/X-5/X-6/X-10 secret mark cancels pending work and drops entries immediately; replies outside the current key/job are dropped | `repr_stale_drops`; no incompatible or pre-secret field served |
| Scope closed/app Gone/doc closed | Cached entry dropped; commands boundary "coverage unavailable"/scope gone | cache eviction; no leaked handles |
| Snapshot truncated at `max_nodes` | `truncated = true`; summary says partial scope; export discloses; counts are of the built prefix | deterministic pre-order cut |
| All nodes redacted/structural/unknown | Summary says counts (e.g. `0 covered, 0 …`); chooser empty → "no coverage items" (no mode) | no error |
| No active output channel (`M_cur = ∅`) | Summary says "no output channel active"; statuses Uncovered; no division by zero | — |
| Empty scope | Boundary "no coverage available"; no mode | — |
| Vector store cap reached (0.6c) | Partial index disclosure; no cap violation; no crash | LRU evict unreferenced; diagnostics bytes |
| Hash/key error / eligibility unknown | Fail closed: no key, no vector; boundary "related unavailable" | counted `repr_keys_blocked` |
| Config `related` without `representation` | Effective off; config check diagnostic; command "preview disabled" | validation never fails startup |

**Invariants.**
- **REP-1** Preview off ⇒ behaviour byte-equal to pre-0.6 gorca: no worker, channel, cache, key
  grab, code path on focus/speech, no persistence.
- **REP-2** Corrected `φ` fixed denominator and mean-normalised objective; printed Eq. (4) is
  rejected by a frozen negative test; no `φ`/`ψ` floating point in field math.
- **REP-3** `M*` is diagnostic only; channel settings, speech/braille enablement and normal output
  are never modified by the preview.
- **REP-4** Field snapshots are derived, immutable, deterministic, bounded, text-free, and tagged
  with scope/revision/epoch/params; Reader never builds one.
- **REP-5** All preview work is off the key→speech path, has a deadline and a cancellable job;
  stale results are dropped; faults degrade only the requesting preview command.
- **REP-6** Privacy is fail-closed: eligibility before key; no raw text/keys/vectors in logs,
  diagnostics, exports or disk; redacted/private/sensitive/secret content excluded; revocation
  drops entries.
- **REP-7** No automatic preview announcement; explicit outputs use the existing PresIr/render
  pipeline; no `report.*` key is added because no automatic field is added.

## 6. Alternatives considered

| Alternative | Why rejected |
|---|---|
| Port printed Eq. (4) literally | Mathematically defective (contradicts thesis prose p. 39 and worked example pp. 41–43): reports full accessibility from one channel, non-monotone in `M`, breaks the optimisation's monotonicity rationale. Fixed denominator is the only coherent port; frozen negative test prevents drift. |
| Raw Eq. (7) objective `Σφ − λ|M|` | Not scale-invariant in scope size; 39–68 % different `M*` in the verified simulation; mean normalisation is required for λ to mean "mean coverage per channel". |
| Auto-apply `M*` to speech/braille settings | Violates user control and PR-0; preview is advisory only. `M*` stays in export/diagnostics. |
| Recompute `V_pres` per candidate `M` | Breaks comparability and the separability that yields an exact O(n|C|) optimiser; fix the presentable set once from current policy. |
| Greedy/branch-and-bound approximate optimiser | Unnecessary for `|C|=3`; exact enumeration over 7 subsets is `O(n)` and exact; the rational separability proposition gives exact O(n|C|) for larger `C`. |
| Floating-point field math (f32/f64) | Cross-host last-bit differences, rounding ambiguity at θ/λ boundaries, irreproducible goldens; exact integer permille/Frac16 is cheap and deterministic. |
| `u8/255` requirement storage (research report proposal) | Cannot represent 0.3/0.7/0.75/0.9 exactly; shifts verified worked-example goldens. Per-mille preserves every thesis table value and all verified goldens. |
| `u8` Q8 edge weights (research report proposal) | Loses exact 0.9 golden for `ψ`; `u16` per-mille is 1 extra byte/edge. |
| Structural containers with `φ = 0` and opaque edges | Blocks sibling 1–2 hop alternatives through a parent and penalises structural paths; transparent `c = 1` for excluded structural nodes keeps ψ meaningful while still never recommending them as targets. |
| Q8 i8 vector quantisation (research report proposal) | ADR-0002 §5.3 VI-3 bans i8 for embedding recall; f32 `ExactF32` is the accepted ADR-0002 contract, and dedupe postings keep memory within the 96 MiB cap. |
| New `Mode::Map` or `Mode::Coverage` UI | ADR-0034 Chooser/Prompt and GV-4 JumpTo are the designed result UI; no new mode keeps the mode machine and grab sets small. |
| Store node labels/text in the field snapshot | Violates GV-5/no-text and PR rules; labels are resolved lazily from the live model at chooser page time exactly like the elements list. |
| Persist feature store / label memory / history in 0.6 | PR-4 RAM by default; persistence requires keys, encryption and ADR-0002 Phase 2; not preview scope. |
| ONNX/sidecar/e5 semantic find in 0.6 | Large C++ dependency, models, sandbox/units and user funding; 0.6 preview is model-free; remains ADR-0002 Phase 1 later. |
| Profile SOM / content SOM / MapSurface | Thesis SOM is not reproducible (missing 15-d list/init/data; profile vs content map conflated) and ADR-0002 gates maps on PM-11 blind-user study; out of scope. |
| RDF/OWL/SHACL runtime/reasoner | Concepts map to versioned Rust tables; a reasoner adds a dependency and non-deterministic/opaque semantics with no consumer in gorca. |
| FLF/DLF output switching, auto channel toggles | No thresholds or formal rule in the thesis; output channels are not redundant sensors; user settings govern channels. |
| BLAKE3 crate unconditionally vs HMAC-SHA-256 | Q-3 owner/orchestrator dependency question: BLAKE3 matches ADR-0002 §7.1 but is not in the lock/cache; HMAC-SHA-256 (`sha2` already in lock) is the fallback; keys are session-only so either is contract-equivalent at the domain string/128-bit output level. |
| Bake-off | No contested architecture: the math correction is proved, and remaining choices are measured gates and owner scope; no bake-off is proposed. |

## 7. Consequences

**Positive.** The preview is truthful about what current output channels cannot convey (e.g.
undescribed figures show as uncovered instead of disappearing); uses existing graph/review/chooser/
JumpTo/PresIr seams with no new mode and no connector changes; field math is deterministic,
reproducible and cheap (integer O(n+e)); privacy exposure in R1/R2 is nil beyond existing GV
redaction; R3 is a strictly RAM-only, model-free, fail-closed subset of ADR-0002 whose interfaces
survive if the sidecar arrives later; everything is off by default and restart-scoped.

**Costs / risks.** Requirement/weight tables are heuristic and can misclassify (name-only figures,
virtualised lists, JSON/ARIA roles, unknown states); coverage wording must stay explainable and
never speak hidden scores. Coverage relies on GV redaction being complete (existing X-11 cross-node
stream confirmation in ADR-0035 §6 remains open; any gap propagates as redacted/unknown). R3
introduces the first content-keyed store and session key; canary/audit load is real, and hashed
n-grams are lexical (may underperform for synonyms/cross-language). 0.6c is conditional; if
deferred, `related`/`summaries` keys stay inert and 0.6.1 needs no redesign. New commands are
implemented but unbindable by default: discoverability depends on the command list and preview
guide. Adding `Reason::Preview` (append-only) touches the frozen IR shape test and ADR-0022
documentation. Adding `blake3` (if chosen) is a new workspace dependency requiring supply-chain
review. Preview memory adds up to 32 MiB cache (field) + up to 96 MiB (0.6c store) when on; zero
when off.

## 8. Slices for 0.6.0

### 8.1 Slice table

| Slice | Content | Crates/files (disjoint ownership) | Agents | Depends on | Exit criteria |
|---|---|---|---|---|---|
| **0.6a** — Pure presentation-field math | `gorca-represent`: units, fixed `φ`, `ψ`, statuses, `req.v1`/`wt.v1`/`field.v1`, A1/A2 diagnostics, alternative precompute, summary, `D(A)` eval, deterministic JSONL; property/golden/negative tests; Python reference + vectors | `crates/gorca-represent/**`, `tools/research/representation/**`, workspace `Cargo.toml`/`Cargo.lock` entry for the crate, `xtask/src/deps.rs` lists/rule 15 | rust-engineer (crate); python-engineer (reference, disjoint) | — | All §3.11 goldens/properties/negative tests pass; Python reference matches Rust goldens; `cargo test -p gorca-represent`; `xtask deps` clean; no floats in field math; no `unwrap`; JSONL byte-equal golden; doc comments with citations |
| **0.6b** — Field worker, R1/R2 coverage/orientation, schema 10 | `build_snapshot_with_ids`; core `representation` module + worker + cache + `ScopeSource`; coverage chooser source; `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative`; `ChooserEffect::JumpTo` + `TAG_REPRESENT`; `RuntimeGate::{Preview,Related,Summaries}`; presets untouched; schema 10 `[experimental]` (all 4 keys, safe mode/restart/migration), config-reference; `gorca debug field-export` fixture CLI; diagnostics counters; i18n; `Reason::Preview` append-only | `crates/gorca-core/src/representation/**`, `crates/gorca-core/src/chooser/sources/coverage.rs`, `crates/gorca-core/src/chooser/{types.rs,reader.rs}`, `crates/gorca-core/src/commands/**`, `crates/gorca-core/src/review/graph.rs` (ids), `crates/gorca-graph/src/build.rs` (+tests), `crates/gorca-config/**`, `crates/gorca-present-ir/src/**` (+shape test), `crates/gorca-i18n/**`, `crates/gorca-daemon/src/{lib.rs,field_export.rs,...}`, `xtask/src/deps.rs` | rust-engineer (core+graph+config+daemon); test-engineer (private-session/chooser/canary tests in `tests/**`, `crates/gorca-testkit/**` after implementation); perf-engineer (benches + hot-path measurement) | 0.6a | Field/coverage/alternative work in private headless session; chooser JumpTo lands and speaks destination; summary spoken/brailled through existing pipeline; flag off zero work, safe mode off; schema 10 migration/config reference pass; canary suite zero leaks; GV G1–G4 and 2601 B fixture unchanged; latency/RAM gates R-4..R-8 pass; no speech/braille toggles |
| **0.6c** — Optional R3/R4a: mini vectors + Related | `gorca-vector` (`VectorIndex`, `ExactF32`); `gorca-features` (keyed hash Q-3, `ContentKey`, eligibility subset, `HashNgramV1` text/struct, RAM `FeatureStore` ≤96 MiB, postings); core related worker/source/ranking (RRF), `browse.related` activation, eligibility adapter, vector diagnostics, canary/golden/bench/quality corpus; `related` key becomes effective | `crates/gorca-vector/**`, `crates/gorca-features/**`, `crates/gorca-core/src/representation/{vectors.rs,related.rs}`, `crates/gorca-core/src/chooser/sources/related.rs`, `crates/gorca-bench/**` (vector benches), `crates/gorca-testkit/**` fixtures; workspace/Cargo.lock (hash primitive per Q-3 + crates), `xtask/src/deps.rs` | rust-engineer (crates+worker); python-engineer (fixture/quality corpus + eval script); test-engineer (canary/determinism/private-session); perf-engineer (latency/memory/quality numbers) | 0.6a, 0.6b | Privacy canary zero keys-before-eligibility/zero canary bytes; determinism goldens ru/en; exact scan budgets; store ≤96 MiB; warm query ≤30 ms p99; cold 2k ≤400 ms p95; related chooser JumpTo works; **quality gate**: MRR@10 on the labelled ru+en fixture corpus ≥ lexical baseline with top-5 precision@5 ≥ 0.60 (recorded in evidence; if not met, `browse.related` stays `Planned` and 0.6c defers to 0.6.1 without design change) |
| **0.6d** — Docs, evidence, acceptance | Evidence reports (perf/canary/private-session/quality), `docs/user-guide/preview.md`, `docs/config-reference.md` final, `docs/status.md` 0.6 row, `docs/design/modes.md` command note, `docs/decisions.md` lines, CHANGELOG/release notes, ADR-0002/0035 implementation notes; confirm ADR stays Proposed until acceptance | `docs/**`, `CHANGELOG.md` (release docs) | tech-writer + test-engineer/perf-engineer (evidence) | 0.6b (and 0.6c if shipped) | Docs reflect schema 10 and exact commands/limitations; evidence report carries all gate numbers with host/load/governor; no default-on promises; all gates green; orchestrator/reviewer acceptance |

**Parallelism rules:** 0.6a and 0.6b files are disjoint except workspace `Cargo.toml`/`Cargo.lock`
and `xtask/src/deps.rs` (edited once in 0.6a; 0.6b only touches `build.rs`/core). 0.6c adds its
two crates and one core submodule; it does not edit 0.6b's coverage source. Test-engineer/perf files
are in `tests/**`, `crates/gorca-testkit/**`, `crates/gorca-bench/**` and bench modules; never edit
the same `Cargo.toml` concurrently. One cargo build per agent; `./env.sh` first; gates per
implementing agent (`/gate`), live tests with `/live-test` on private sessions only.

### 8.2 Recommended 0.6.0 scope

**Minimum for 0.6.0 release: 0.6a + 0.6b (+0.6d).** This is the coherent preview: corrected
presentation field math, coverage/orientation chooser, nearest covered alternative, schema 10, off
by default, no new text surface. **0.6c is the target if capacity remains** after 0.6b gates; it is
a real new subsystem (keys, eligibility adapter, store, exact index, canaries) and must not delay
the R1/R2 preview. If 0.6c ships, `related` activates; if not, the keys stay reserved and 0.6.1
adds it without schema changes. **R4b gist** is stretch/0.6.x; command and key reserved now.

### 8.3 Deferred (not in 0.6.0)

ONNX/`gorca-perceive` sidecar, e5-small/int8 semantic find and model fetch (`gorca-models`);
OCR/SigLIP/pixel capture (blocked on ADR-0002 §10); label memory/persistence/Secret Service key;
MapSurface/SOM/content map (ADR-0002 Phase 4, gated by PM-11 blind-user study); HNSW/ANN
(>1.5×10⁵); multi-scale block embeddings beyond hashed n-grams; bounded PPR/salience; provenance-
aware edge weights from IVM confidence/binding; hybrid find rerank; extractive gist (R4b, unless
capacity); abstractive summaries/VLM (M25); personalization; spatial audio/haptics/VR/OpenXR; RDF/
OWL/SHACL runtime; FLF/DLF switching; profile SOM; automatic channel toggling; live push bindings
from app/doc actors.

### 8.4 Blind-user study and default-on gate (deferred)

Preview stays opt-in (`representation = false` default). Default-on is **not** in 0.6.0 and
requires a separate user study with blind and partially sighted participants on real apps/tasks:
linear/navigation baseline vs preview commands; metrics mapped from the thesis (ILT, IRS, FASR,
SCI, MRE, NASA-TLX) with pre-registered protocol, proper statistics (equivalence/TOST where
claimed), and `D(A)` with explicit boundaries; thesis Table 4 effect sizes are not targets; privacy
and performance audits; then an ADR/decision for default-on. No 0.6.0 slice depends on the study.

## 9. Testing, gates and evidence

### 9.1 Gate table (0.6.0)

| Id | Gate | Target / evidence |
|---|---|---|
| **R-1** | Math goldens, properties, negative tests (§3.11) | all pass in `cargo test -p gorca-represent`; Python reference reproduces; frozen printed-Eq. (4) counterexample; A1=A2 bound; D(A) bounds |
| **R-2** | Determinism / format | field JSONL byte-equal for same input/params; node/edge ordering; GV G3 2601 B fixture unchanged; Python/Rust goldens equal; no timestamps/text/keys |
| **R-3** | Privacy canary (mandatory) | planted canaries in password field, editable content, sensitive app, private window, terminal (X-7 off), X-11 prompts/PEM/JWT/tokens: 0 canary bytes in field export, logs, diagnostics, chooser output, store dumps; R2 redacted nodes absent from lists/summary; 0 files written; 0 sockets in preview; revocation/mask drops entries immediately; safe mode/flag off zero work; 0.6c: 0 keys created before eligibility |
| **R-4** | Field overlay build | ≤ 1 ms p99 10k and ≤ 10 ms p99 100k overlay on cpu pool; G1 baseline unchanged (2.404/3.115 ms 10k, 22.465/23.511 ms 100k); cold 10k ≤ 50 ms / 100k ≤ 200 ms p95 |
| **R-5** | Chooser/command latency | warm `browse.coverage_list` open→first page ≤ 15 ms p99; warm `info.coverage` / `browse.coverage_alternative` ≤ 5 ms p99; cold chooser page resolved/failed by 250 ms deadline +5 ms |
| **R-6** | Hot-path non-interference | M-1 key→speech p99 < 15 ms unchanged; Δp99 ≤ 0.5 ms (target ≤ 0.2 ms) with builds/vectors running on cpu pool; Reader occupancy unchanged; alerts/stop unaffected |
| **R-7** | Fault/deadline | 100 % preview requests resolve/fail by deadline +5 ms with worker SIGSTOPped/10× slowed/killed; no core stall; no missed focus/alerts; worker restart |
| **R-8** | Memory | field snapshot ~28 B/node + 17 B/edge (≈0.5 MB/10k, ≈4.8 MB/100k); cache ≤ 32 MiB; 0.6c store ≤ 96 MiB; no growth over soak; flag off 0 |
| **R-9** | 0.6c related | exact scan 10k/100k ≤ 1/10 ms p99; warm query ≤ 30 ms p99; cold 2k ≤ 400 ms p95; encode ≤ 50 µs per short block target; determinism/goldens; quality gate §8.1 |
| **R-10** | Chooser/private-session behaviour | private-session fixture: categories, filter, paging, Enter JumpTo + spoken destination; no mode/speech/braille setting changes; braille receives summary via existing PresIr; flag off transcript equality; `xtask deps`/strings/legacy gates |
| **R-11** | Regression | GV G1–G4, find, review, where-am-i, M-15/M-16, config migrations, keymap conflict checks; existing numbers/fixtures unchanged; no new default bindings |

### 9.2 Test types

- **Unit/property:** `gorca-represent` golden/negative/property/exhaustive tests; table snapshots;
  A1/A2; alternative precompute — **explicit r1.1 assertions:** `Partial` nodes get `alt_target`
  through `ψ > 0` edges to `Covered` (including a 2-hop path via structural containers);
  `Uncovered` nodes (`φ = 0`) store `alt_target = u32::MAX` and yield the "no covered alternative"
  boundary even with an adjacent `Covered` node, because every incident edge has `ψ = 0`; `Covered`,
  `Redacted`, `Unknown`, `ExcludedStructural` also store `u32::MAX`; summary lists; JSONL; config
  rows/migration; command specs/gates; chooser source paging/filter/JumpTo (without live session);
  worker state machine with slow/fake sources; cache eviction/invalidation; 0.6c encoder goldens
  (ru/en, NFC/whitespace invariance, key dependence, cosine sanity), posting dedupe, exact scan vs
  naive oracle, top-k tie-break.
- **Private-session integration (`/live-test` rules):** headless private session with GTK3/GTK4
  fixture + web document fixture + planted canaries; run `info.coverage`, `browse.coverage_list`
  (page/filter/Enter JumpTo), `browse.coverage_alternative`; check transcript/speech and braille
  output only via existing pipeline; verify no grabs/ownership changes on the live session; flag
  off run compares transcripts/counters to pre-0.6 behaviour. 0.6c related chooser on the same
  fixture corpus, quality corpus MRR/top-5 measurement.
- **Performance/RAM:** benches for overlay build, alt precompute, encoder throughput, exact scan,
  field/related memory; interleaved A/B hot-path delta on labelled host/load/governor
  (`bench/b1/quiet-host.sh` procedure); keep all results (never overwrite failing runs).
- **Privacy audit:** canary corpus + instrumented key counter; file/socket syscall audit
  (fanotify/strace on private run) for zero writes/connections; log/diagnostic/export grep for
  canary bytes and keys; memory dump scan of store for canaries (no plaintext retained after build).
- **Blind-user study:** deferred; protocol/participants in §8.4, not part of 0.6.0 CI.

## 10. Owner and orchestrator questions and status

| ID | Owner | Question / proposed default | Status |
|---|---|---|---|
| Q-1 | owner | **Scope of 0.6.0:** minimum R1+R2 (0.6a+0.6b) vs target including R3/R4a (0.6c)? Proposed: ship R1+R2, include 0.6c only if gates + capacity; R4b stretch. | open; ADR defaults to minimum+conditional 0.6c |
| Q-2 | owner | **Formula correction sign-off:** fixed-denominator `φ`, mean-normalised objective, fixed presentable layer, transparent structural endpoints, per-mille/Frac16 integers (not `u8/255`/Q8), `M*` diagnostic only. Required by the thesis's own prose/examples; recorded in this ADR. | confirm |
| Q-3 | orchestrator/owner | **0.6c hash primitive:** add pure-Rust `blake3` crate per ADR-0002 §7.1 (not in current lock/cache), or approve HMAC-SHA-256 via existing `sha2` for session-only keys? Proposed: `blake3` if dependency addition is acceptable, else HMAC-SHA-256. | open; blocks only 0.6c |
| Q-4 | owner | **Schema 10 `[experimental]`:** section name, four keys (including reserved `map_surface`/`summaries`), Base/privacy classification, `Apply::Restart`, safe-mode forced off, no default bindings, new commands `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative` (+`browse.related`/`browse.gist` reserved). | confirm |
| Q-5 | owner | **Memory/no-persistence:** field cache cap 32 MiB, feature store cap 96 MiB (ADR-0002 PM-7), RAM only, process-random session key, no files; confirm. | proposed default |
| Q-6 | owner | **R4b gist timing:** 0.6.x stretch (proposed) vs attempt in 0.6.0 after 0.6c. | proposed 0.6.x |
| Q-7 | owner | **Blind-user study cohort** for later default-on gate (0.6/0.9): availability and protocol; not blocking 0.6.0. | open, later |
| Q-8 | architect/orchestrator | **Open pre-existing item carried:** GV `StablePath` persistent-vs-per-run key split and X-11 cross-node stream confirmation (ADR-0035 §6) affect redaction guarantees the field consumes; this ADR assumes the implemented fail-closed stream; no change requested here. | note |

**No bake-off** is proposed (section 2 item 10). If the owner prefers to treat the 0.6c encoder
choice (hashed n-grams vs a future e5 sidecar) as contested, that is a 0.9/ADR-0002 Phase 1
decision, not a 0.6.0 bake-off; the 0.6c quality gate is the measurable criterion for keeping or
deferring hashed related.

## 11. Evidence index

- Inputs read for this ADR: `docs/reports/2026-12-22-math-researcher-dissertation-060.md`
  (full), `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md`,
  `docs/status.md:265`, `docs/adr/0002-multimodal-perception-layer.md` (§3, §5.2/§5.3, §6, §7, §11,
  §13, §16), `docs/adr/0022-semantic-model-and-presentation-pipeline.md` (§2.1, §2.5, §2.9),
  `docs/adr/0024-fact-sources-contract.md` (§2.1–2.7, §2.11–2.12), `docs/adr/0034-…` (§2.3),
  `docs/adr/0035-review-everywhere-and-graph-seams.md` (full), `docs/adr/0005-…` (§3, §7),
  `docs/adr/0014-…` (§10).
- Code verified: `crates/gorca-graph/src/{types.rs,build.rs,privacy.rs,hash.rs}`,
  `crates/gorca-mirror/src/{store/mod.rs,graph.rs}`, `crates/gorca-doc/src/web/graph.rs`,
  `crates/gorca-core/src/{review/graph.rs,review/jump.rs,review/mod.rs,chooser/types.rs,
  chooser/source.rs,chooser/reader.rs,browse/elements.rs,find/*,commands/{table.rs,spec.rs,
  compile.rs,mode.rs},fact_runtime.rs}`, `crates/gorca-config/src/{settings.rs,load.rs}`,
  `crates/gorca-daemon/src/{graph_export.rs,lib.rs}`, `crates/gorca-present-ir/src/lib.rs`,
  `crates/gorca-model/src/{fact.rs,node.rs,sem/role.rs,sem/states.rs}`, `xtask/src/deps.rs`,
  `Cargo.toml`/`Cargo.lock`, `docs/decisions.md`, `docs/config-reference.md`.
- Computed in this pass: fixed-point golden values verified with exact rational arithmetic
  (`φ = 65535/49151/32768`, fixed `0.15/0.35/0.5`, formula `8/17 = 30840`, `ψ = 36/85 = 27756`,
  printed-Eq. (4) negative values `65535/65535/65535/32768`, non-monotone printed values
  `65535 > 32768`); memory estimate from struct layout (§5.3). The thesis PDF itself was not
  re-read in this pass; page/section citations follow DISS.

## 12. As-built notes and accepted conditions (r1.2, 2026-12-22)

ADR-0036 is **Accepted** for release 0.6.0 (research preview, off by default). The orchestrator
accepted it after the reviewer re-check (`docs/reports/2026-12-22-reviewer-block060.md`: MF-1,
MF-2 and MF-3 fixed; MF-4 evidence present) and the gates/evidence below, with these as-built
notes and explicitly accepted conditions:

- **Implemented slices:** 0.6a (pure `gorca-represent` field math, tables, A1/A2 diagnostics,
  alternative precompute, `D(A)`, deterministic `gorca.field.v1` JSONL, Python reference and
  goldens), 0.6b (core representation worker/cache with absolute deadlines and supervised
  restart, `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative`,
  `ChooserEffect::JumpTo`, `TAG_REPRESENT`, schema 10 `[experimental]` off by default/restart/
  safe-mode off/stamp-only 9→10 migration, no default bindings, fixture-only
  `gorca debug field-export`) and 0.6c (`gorca-vector`, `gorca-features`, RAM-only 96 MiB
  logical store, keyed HMAC-SHA-256 via `sha2` as the Q-3 fallback since `blake3` is not in the
  lock/cache, `HashNgramV1` text D=256/structure D=64, `browse.related`). 0.6d docs and evidence
  are in this release. `browse.gist`, `experimental.summaries` and `experimental.map_surface`
  remain reserved/deferred.
- **r1.1 R2 ruling:** nearest covered alternative is `Partial`-only; `Uncovered` nodes answer
  "no covered alternative"; a scored structural fallback for `Uncovered` is deferred to 0.6.x.
- **Evidence and gates (2026-12-22):** gate runner result is PARTIAL: R-1..R-5, R-7, R-9, R-10
  and config/xtask rules PASS, R-6 hot-path non-interference PASS, R-8 PARTIAL. Numbers: field
  overlay 10k/100k p99 0.656/6.057 ms, cold 10k/100k p95 1.952/19.940 ms; warm `info.coverage`
  0.127 ms, `browse.coverage_alternative` 0.037 ms, `browse.coverage_list` 0.081 ms p99; cold
  chooser page 0.496 ms; related scan 10k/100k 0.818/6.070 ms p99, warm query 0.432 ms p99,
  cold 2k p95 65.7 ms, encode p99 7.55 µs; key→speech Δp99 +0.0257 ms (target <= 0.2 ms,
  ceiling <= 0.5 ms); R-10 N2 private-session chooser/filter/paging/JumpTo/speech/braille PASS.
  Evidence: `docs/reports/2026-12-22-test-engineer-block060-results/`,
  `docs/reports/2026-12-22-perf-engineer-block060-gates.md` and its run directory.
- **R-8 accepted condition (logical cap, not RSS):** the 96 MiB cap is logical `FeatureStore`
  accounting (enforced at 100,662,744 B <= 100,663,296 B deterministically, bounded LRU soak and
  flag-off zero PASS). Measured physical RSS/VmHWM at the logical cap is ~124.3–124.5 MiB
  (+~28.5 MiB allocator/`Arc`/posting-map overhead) with glibc retaining ~124.5 MiB after drop
  (LRU soak end ~130.7 MiB, no growth). Production `DEFAULT_MAX_NODES = 50,000` caps a live
  graph snapshot, so a live related index cannot reach the full 96 MiB store (50,000 entries:
  54,799,224 B store / 64,802,008 B accounted); full-cap behaviour is verified directly on
  `FeatureStore`. The cap is documented as store accounting, not a process RSS ceiling.
- **Related build deadline and scope accepted condition:** production `RELATED_BUILD_DEADLINE`
  is 800 ms; cold 2k builds meet the target (65.7 ms p95), while 30k builds measure 934.9–944.2
  ms and 50k measures 1,556.1 ms with the deadline extended to 120 s. Under the production
  deadline oversized scopes fail closed and answer "related unavailable"; practical related
  scopes are well below 30,000 blocks in 0.6.0, and the limit is documented in the user guide.
- **R-9 load sensitivity accepted condition:** scan 100k measured 6.070 ms p99 under shared-host
  loadavg ~1.4–2.8 (PASS <= 10 ms) after an earlier loaded gates run measured 14.948 ms p99
  (FAIL); both runs are kept and the sensitivity is recorded in the status/user guide.
- **Quality gate and Russian floor:** on the 60-query ru+en corpus hashed MRR@10 0.9477 / P@5
  0.6267 vs lexical 0.8684 / 0.5533 (PASS); per-language P@5 is English 0.6800 and Russian
  0.5733. Per-language regression floors in `related_quality.rs` are en 0.60 and ru 0.55; the
  ru 0.55 floor is accepted and recorded in the checklist, while ru P@5 stays below the 0.60
  target and is an accepted known risk for the preview. `blake3` was not added; Q-3 uses
  keyed HMAC-SHA-256 over existing `sha2`, and `gorca-features` also depends on
  `unicode-normalization` and `thiserror` (rule 15 in `xtask/src/deps.rs`). The alternative
  ordering uses the §3.7 weight priority `DescribedBy < LabelledBy < Controls < FlowsTo` (not
  the literal `EdgeKind` ordinal sequence named in §3.6); goldens freeze that priority.
- **Evidence-scope limitations accepted:** R-7 exercises in-process deadlines, stuck
  `Building` expiry, dropped replies, supervised panic/stall restart and outer supervisor
  restart; process-level SIGSTOP/10×-slow/kill and missed-focus/alert measurement are recorded
  `not_externally_measured`. R-10 N2 is a private headless session with the real Core and an
  in-process AccessKit fixture; a real GTK3/GTK4 daemon + key-injection transcript remains a
  manual check (`see_gate`). Non-blocking hardening residuals recorded by the reviewer
  (session-key `/dev/urandom` fallback, `try_send` privacy revocation delivery, exact-limit
  truncation wording) remain follow-ups, not 0.6.0 blockers.
- **No default-on:** the preview remains opt-in, restart-scoped and forced off in safe mode; the
  blind-user study and default-on gate (§8.4) are deferred.
