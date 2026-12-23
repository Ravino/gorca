# ADR-0037: Block 0.7.0 — model-free content backend synthesis (frontend presentation field + backend content similarity)

- **Status:** **Accepted** (r2, 2026-12-23; as-built notes in §13). Block 0.7.0 design for
  release 0.7.0. Orchestrator scope decision (2026-12-23): **Option 1** — ship 0.7.0 as a
  model-free, deterministic, privacy-safe content-backend integration first; defer the
  learned/model sidecar conditionally to 0.8.0. Accepted by the orchestrator after the 0.7.0
  must-fix round; 0.7a–0.7c and 0.7e are implemented and released in 0.7.0, the reviewer
  re-check verified all seven must-fix findings fixed (no residual blocker), and CB-7 remains
  partial with the conditions recorded in §13. Open owner confirmations are in §11.
- **Date:** 2026-12-23
- **Deciders:** architect (design, crate boundaries, math adaptation); owner for the open questions
  in §11 (schema keys, budgets, semantic-alternative wording, 0.8 model gate); orchestrator for
  scope (Option 1 adopted).
- **Amends:** ADR-0002 (extends the 0.6.0 strict RAM-only subset with Layout/Code views and
  content similarity; still no sidecar, model, network or persistence in 0.7.0; 0.8.0 conditions
  in §10), ADR-0036 (consumes the presentation field, tables, `phi`/`psi` and goldens
  **unchanged**; upgrades `browse.related` behind a new flag, adds a separately scored semantic
  alternative for `Uncovered`, schema 11, folded 0.6.x fixes), ADR-0034 (existing
  chooser/paging/filter/`JumpTo`; no new mode), ADR-0035 (`GraphSnapshot` GV-1..GV-5 unchanged),
  ADR-0022 (existing PresIr/render pipeline; no new automatic announcement), ADR-0024 (backend
  outputs are derived rankings/overlays, not facts), ADR-0005 (no new command names or default
  bindings; `ctl commands bind` context validation fix), ADR-0014/ADR-0035 (schema 10→11
  migration), ADR-0016 (`[experimental]` Base/privacy/restart classification).
- **Related:** `docs/reports/2026-12-23-math-researcher-degtyar-070.md` (DEGTYAR-070; analysis,
  math mapping, proposed slices, Q-D1..Q-D14, computed checks); `docs/reports/2026-12-22-math-researcher-dissertation-060.md`
  (DISS-060); `docs/adr/0036-math-representation-preview.md` (ADR-0036, Accepted r1.2);
  `docs/user-guide/representation.md`; `docs/plan/checklists/representation.md`;
  `docs/reports/2026-12-22-perf-engineer-block060-gates.md`;
  `docs/reports/2026-12-22-test-engineer-block060-results/`; `docs/reports/2026-10-12-architect-prior-art.md`.
  Degtyar citations are PDF pages of the dissertation as indexed in DEGTYAR-070 §6; Nekrasov
  citations are PDF pages as indexed in DISS-060 §4.
- **Milestone:** Block 0.7.0 (schema 11). No WIT bump; no new extension interface; no new runtime
  dependency in 0.7a/0.7b; no model, network, sidecar or persistence.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-23 | Proposed. Block 0.7.0 design: pure deterministic content-backend math (`gorca-content`) layered over the unchanged 0.6.0 presentation field; view model Text/Struct/Layout/Code/Ocr(reserved); corrected masked block fusion; per-space calibrated content similarity graph; closed-form modality-separated 1-step enrichment; asymmetric degraded-query Related v2; separately scored semantic alternative for `Uncovered`; schema 11 `[experimental]` (`semantic_graph`, `semantic_alternative`); fixture-only `gorca debug content-export`; folded 0.6.x fixes; slices 0.7a–0.7d + 0.7e; conditional 0.8.0 roadmap. |
| r2 | 2026-12-23 | Ruling R-1 (0.7b blocker): fused-space threshold is mask-adjusted (`similarity.v2`); base `tau` values unchanged; no enrichment-only threshold; per-query `ViewSet` materialization banned (prebuild once); `repr_graph_edges=0` runtime confirmed by design; 0.7c `ContentSimilar` uses the same mask-adjusted fused threshold and direct scan, no content graph. See §3.4.1. |

## 1. Context

### 1.1 Product goal and adopted scope

gorca 0.6.0 shipped the **frontend presentation layer** from the Nekrasov dissertation: the exact
integer presentation field over the existing GV graph (`GraphSnapshot`), fixed-denominator
coverage `phi`, edge accessibility `psi`, statuses, the `req.v1`/`wt.v1` heuristic tables, the
`M*` diagnostic, `info.coverage`, the coverage chooser/alternative, and a RAM-only hashed-ngram
Related index (ADR-0036). That layer answers *what a scope contains and what the user's enabled
output channels can convey*. It deliberately has no semantic content model.

Degtyar's dissertation supplies the complementary **backend content layer**: multimodal views
with availability masks, masked fusion into a common space, a content similarity graph, one-step
modality-separated neighbour enrichment, an asymmetric full-index/degraded-query setting, and
retrieval/classification metrics (DEGTYAR-070 §0–§2). The two works use the same words for
different objects; gorca calls Nekrasov's object the **presentation field / UI graph** and
Degtyar's the **content backend / content similarity graph**. They must not be collapsed into one
scalar or one graph edge family.

The orchestrator adopted **Option 1**: 0.7.0 is the model-free deterministic backend integration
(no neural model, network, model download or persistence), and the learned/model sidecar is a
conditional 0.8.0 roadmap item (§10). Minimum shippable 0.7.0 is 0.7a + 0.7b (§8); 0.7c is a
separately gated stretch and 0.7d is docs/evidence.

### 1.2 What exists on `main` at 0.6.0 (verified)

| Area | State and evidence |
|---|---|
| Presentation field | `crates/gorca-represent`: `phi` fixed denominator, `psi`, statuses, `req.v1`/`wt.v1`/`field.v1`, A1/A2 `M*` diagnostic, alternative precompute, `D(A)`, deterministic `gorca.field.v1` export. Field overlay 10k/100k p99 0.656/6.057 ms; cold 10k/100k p95 1.952/19.940 ms; warm commands 0.127/0.037/0.081 ms p99; key→speech Δp99 +0.0257 ms (ADR-0036 §12; `docs/reports/2026-12-22-perf-engineer-block060-gates.md`). |
| Content vectors | `crates/gorca-vector` `ExactF32` (canonical fixed-order scalar `cosine`, `unit_arc`, `knn_cancelled`); `crates/gorca-features` keyed HMAC-SHA-256 session key (Q-3 fallback; `blake3` absent), `ContentKey` domain `gorca.ck.v1`, `Modality::{Text,Struct}`, `EncoderKind::HashNgram`, `HashNgramV1` text D=256/struct D=64, `DefaultPrivacyPolicy` X-1..X-11 subset, `FeatureStore` 96 MiB logical LRU with dedupe postings. |
| Related v1 | `crates/gorca-core/src/representation/`: single supervised worker, 250 ms field deadline, 800 ms related build deadline, 50 ms query deadline, absolute deadlines, cancellation, stale-drop; `RelatedIndex` text+structure ExactF32, RRF (text 1.0 / structure 0.5 / graph 0.25, K=60), `browse.related` chooser; measured scan 10k/100k 0.818/6.070 ms p99, warm query 0.432 ms p99, cold 2k p95 65.7 ms, encode p99 7.55 µs; store at logical cap 100,662,744 B, measured RSS/VmHWM ~124.3–124.5 MiB (+~28.5 MiB overhead/retention); 30k build 935–944 ms and 50k 1,556 ms with extended deadline, fail closed under 800 ms (ADR-0036 §12). |
| Quality corpus | `crates/gorca-testkit/fixtures/related_quality.json`, 60 ru+en queries; hashed MRR@10 0.9477, P@5 0.6267 vs lexical 0.8684/0.5533; en P@5 0.6800, ru P@5 0.5733 (accepted 0.55 floor, below 0.60 target). |
| Graph seams | `crates/gorca-graph`: `GraphSnapshot` CSR, `NodeFeatures` ≤64 B (role, flags, depth, child_count, name/desc/text lengths, bounds `Option<[i16;4]>`, redacted), `EdgeKind` eight variants, deterministic JSONL 2601 B; GV providers mirror/doc/desktop; `build_snapshot_with_ids`. |
| Choices/UI | `ChooserSource`/`ChooserEffect::JumpTo` + `TAG_REPRESENT`, `RuntimeGate::{Preview,Related,Summaries}`, no preview default bindings, commands `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative` (Partial-only, r1.1), `browse.related`, `browse.gist` planned; schema 10 `[experimental]` (`representation`, `related`, `summaries`, `map_surface`), safe-mode off, stamp-only 9→10; `gorca debug field-export` fixture-only. |
| Absent | Any backend content-math crate, Layout/Code views, threshold calibration for content graphs, enrichment, semantic alternative for `Uncovered`, live field/content export, sidecar, models, OCR/pixels, SOM/MapSurface, Louvain, HNSW. |

Two 0.6.x defects are small and foldable into 0.7.0: `docs/user-guide/representation.md:46`
shows `gorca ctl commands bind global "gorca+alt+c" info.coverage`, but preview commands are
allowed in Focus/Browse/Review, not Global; and `plan_keymap_bind`
(`crates/gorca-config/src/control.rs:1292`) validates only syntax/chord, so
`gorca ctl commands bind` silently accepts unknown commands or commands disallowed in the chosen
context (§4.5).

### 1.3 Degtyar backend: what transfers and what is demo-specific

**Reusable backend architecture (DEGTYAR-070 §1.4, §2).**
1. Multimodal node model: per-node availability mask `mu_v` and per-view vectors; common space
   with per-view projections (encoder identities replaceable).
2. Masked fusion over available views (convex combination; explicit missing-modality handling).
3. Availability-robust training objective (`L_mask` consistency; optional contrastive/class
   terms) and small trainable projections/enrichment parameters over frozen encoders.
4. Content similarity graph: cosine threshold, top-k degree cap, self-exclusion, inductive split,
   label-leak diagnostic, CSR edges.
5. Modality-separated one-step message passing with residual and modality weights; asymmetric
   full-index / degraded-query ranking.
6. Retrieval/navigation evaluation: 1-NN, mAP/MRR/nDCG/Recall@P@k, cross-modal F1, recovery
   cosine, diversity@K, label-leak protocol.
7. High-dimensional concentration and Markov-bound analytic guidance with caveats.
8. Hierarchical navigation concept (macro communities, fine map, local edge walk).

**Demo-specific / not transferable (DEGTYAR-070 §1.4, §1.3, thesis pp. 62–96).** arXiv-CS
corpus (2,864 usable PDFs), 10 CSO branches / 30 topics, 60/20/20 split seed 42, all reported
1-NN/IR numbers, exact training hyperparameters (200/150 epochs, AdamW, weights 1.0/0.5/0.3),
Qwen3-Embedding-0.6B / SigLIP 2 Large / Nomic CodeRankEmbed encoders (GB-scale, no model sizes,
licences, hardware, code URL or raw data reported [U]), 512-d learned checkpoints (not
distributed), `branch(i) != branch(j)` label-based edge exclusion, Louvain/SOM parameters
(unspecified), and the claim that full-index neighbours "recover" a modality that live nodes
never possessed (thesis p. 95 acknowledges text-drop neighbours are selected from the full
embedding). Reported results are arXiv-CS claims, **not gorca targets**: full-modality 1-NN
0.818 vs text-only 0.752; text-drop 0.560→0.790 with enrichment; IR improvements +34–90 %; β and
fusion weights near-uniform (~0.25, text ~0.284/0.271); `L_mask` ablation only −0.019; `L_cls`
and `L_con` mostly regularisers on this dataset (Table 4.12 p. 85).

### 1.4 Prior art and its failures

| System | Relevant failure / pattern (sources) | Consequence for 0.7.0 |
|---|---|---|
| **Orca 51.1** | Single GLib thread; `Atspi.event_main()` only loop (`refs/orca/src/orca/orca.py:267`); unbounded priority queue with O(n) dequeue scans (`refs/orca/src/orca/event_manager.py:102-106`, `:244-335`); synchronous D-Bus with 800 ms default and nested main loop (`refs/at-spi2-core/atspi/atspi-misc.c:191`, `refs/at-spi2-core/dbind/dbind.c:66-130`); global cache flushes and "tree should not be considered stable" (`refs/orca/src/orca/ax_cache_manager.py:797-800`); per-app/toolkit scripts spread into generic code; speech interrupt health probes (`refs/orca/src/orca/speech_manager.py:463`); structured navigation is per-app script logic, no derived coverage or content-similarity backend (summary: `docs/reports/2026-10-12-architect-prior-art.md` §1). | Never compute views, kNN, enrichment or graphs on the Reader/key path or via connector IPC; derive from existing snapshots in the supervised representation worker with deadlines and cancellation; keep app polish out of content math; no global cache flush or per-app branch. |
| **Odilia** | "Beta … absolutely not production ready" (`refs/odilia/README.md:11-14`); serial cache actor on a blocking thread, no timeouts; cache correctness bugs (bulk prefetch overwrites key, wrong removal target, offset mixing); no speech cancel; framework ahead of vertical slice (`docs/reports/2026-10-12-architect-prior-art.md` §2). | One bounded, supervised worker; pure math crate with exhaustive tests/goldens; no secondary index wired into event dispatch; cancellation and typed failures from day one. |
| **NVDA** | Speech validity at push (`refs/nvda/source/eventHandler.py:186-218`), priority queues, pending-event counters, watchdog (`refs/nvda/source/watchdog.py:47-56`), in-process Gecko virtual buffers (`refs/nvda/nvdaHelper/vbufBackends/gecko_ia2`); virtual buffers have no Linux AT-SPI equivalent; no embedding/content graph exposed over AT-SPI. | Borrow validity/latest-wins and watchdog discipline; build content views from gorca's own graph/feature layer rather than app-specific in-process buffers; keep inference strictly advisory. |
| **VoiceOver** | Rotor and Activities are explicit, user-defined, bounded navigation lists (`docs/adr/0016-profiles.md:42`, `docs/adr/0028-virtual-actions.md:75-76`); container interaction model instead of ancestry announcements (`docs/reports/aria-semantics-architecture.md:83`); refs absent, public documentation only. | New navigation is an explicit chooser list with normal JumpTo, no automatic announcements; inferred/related content is never presented as a typed relation or as a description; no hidden ranking in reading. |
| **AccessKit / Newton** | AccessKit is a tree-update protocol with node identity/state, no text-content/vector model; Newton prototype has no app identity, JSON payload "TODO", no sender checks/security, last activity 2024 (`docs/reports/2026-10-12-architect-prior-art.md` §3; ADR-0014). | Backend consumes connector-neutral `GraphSnapshot`/live adapters, never connector types; no vector payload in connectors/WIT; privacy is gorca's responsibility (fail closed, RAM only). |
| **AT-SPI2 internals** | Typed relations (`labelled-by`, `described-by`, `flows-to`) and roles are available; events are noisy; no similarity/metrics; calls can block or re-enter. GV-3/GV-5 already snapshot nodes/edges/redaction without raw text. | Use existing GV snapshot and eligibility adapters; add no relation kind to `gorca-graph`; content similarity is a separate overlay; no extra IPC on hot path. |

### 1.5 Existing constraints binding the design

- **R3 non-blocking:** no content work on key→speech; results are epoch/generation-tagged; stale
  replies dropped; Reader reads immutable `Arc` snapshots only.
- **Latency:** key→speech p99 <15 ms unchanged; background Δp99 ≤0.5 ms ceiling (target ≤0.2 ms);
  field latencies from ADR-0036 unchanged.
- **Truth vs view:** facts/registers/IVM are authoritative; presentation field is derived; the
  backend is a derived overlay for ranking/suggestions only.
- **PR-0..PR-5 (ADR-0002 §6):** output never filtered; eligibility before key; vectors carry
  input privacy class; local only; RAM only; no sidecar in 0.7; X-1..X-11 exclusions apply to
  anything embedded/keyed.
- **Owner rules:** no new automatic announcement without a `report.*` key (explicit command
  outputs are exempt); no artificial step/time caps (per-step deadlines + abort); preview off by
  default; no remote ML; deterministic; never auto-toggle speech/braille; docs English.
- **0.6 gates:** field R-1..R-11, GV G1–G4 (2601 B), `gorca.field.v1`, related quality floors,
  config/safe-mode/restart, no default bindings, xtask deps/strings/legacy.

### 1.6 Goals and non-goals of 0.7.0

**Goals.** (a) Land Degtyar's reusable backend mathematics as a pure, deterministic, model-free
crate with exact/documented numeric rules, Python reference and goldens. (b) Extend the existing
RAM-only feature layer with Layout and Code views from existing graph/text, keeping 0.6 text and
structure keys/goldens unchanged. (c) Upgrade `browse.related` to multi-view, asymmetric,
degraded-query ranking with closed-form neighbour enrichment and disclosure. (d) Give `Uncovered`
nodes a separately scored semantic alternative, explicitly distinct from the Partial `psi`
alternative. (e) Add schema 11 flags, fixture-only content export, diagnostics, docs/evidence and
small 0.6.x fixes. (f) Keep every 0.6 behaviour and golden byte-identical when the new flags are
off.

**Non-goals for 0.7.0.** Pretrained/neural encoders or model downloads; online/offline training in
the daemon; OCR/pixel capture or captioning; persistence/label memory; HNSW/ANN; MapSurface/SOM;
VR/spatial audio/haptics; RDF/OWL/SHACL; automatic channel switching; default-on; WIT/plugin
changes; changing `req.v1`/`wt.v1`/`phi`/`psi`/`M*`/`field.v1` or GV fixtures; live content
export; runtime Louvain; full runtime content graph.

## 2. Decision (summary)

1. **New pure crate `gorca-content`** (neutral, tokio-free; depends only on `gorca-vector` and
   `smallvec`): Degtyar backend math adapted to gorca — 5-view availability masks, explicit-mask
   block fusion, per-space calibrated content similarity graph, closed-form one-step enrichment,
   separate semantic-alternative helper, IR/loss evaluation helpers, deterministic
   `gorca.content.v1` export, `explain` diagnostics. It does **not** depend on `gorca-represent`,
   `gorca-graph`, connector crates or runtime crates. Name choice: `gorca-backend` is rejected
   because "backend" already names connectors, speech and braille backends in gorca; the layer is
   the content backend.
2. **Strict frontend/backend separation (Proposition A).** The 0.6 presentation field is frozen:
   `phi` keeps its fixed denominator over all channels, `psi`, statuses, `alt_target`,
   `FieldSnapshot` (16 B `NodeField`), `gorca.field.v1` and GV export are untouched. Backend
   fusion **renormalises over available views** (`sum w_m = 1`); that is never coverage, never an
   input to `req`, `phi`, `psi`, `status`, `M*`, user availability, speech, braille or facts.
   Enrichment and semantic alternatives are ranking hints with explicit provenance.
3. **Views and deterministic encoders.** `M = {Text, Struct, Layout, Code, Ocr}` (5-bit mask;
   Ocr reserved, no vector in 0.7). Text D=256 and Struct D=64 are the existing `HashNgramV1`
   encoders **unchanged**. New Layout D=64 (text-free, from `NodeFeatures` role/flags/depth/
   children/coarse shape+size bounds buckets) and Code D=64 (eligible Code/Math text,
   symbol-preserving tokenizer), both keyed with existing `gorca.ck.v1` domain tags
   `layout/v1` and `code/v1`; new `EncoderKind::{HashLayout,HashCode}` appended. Common content
   dimension D=512 (blocks 256+64+64+64+64 reserved Ocr); `fusion.v1` uses uniform per-mille
   priors, normalised exactly over present views, square-root block scaling (`||q||=1`,
   `cos(q_i,q_j)=sum_m sqrt(w_i,m w_j,m) cos_m`). Empty/null mask -> `None`; no finite-shift
   softmax; no uniform fallback.
4. **Content similarity graph and threshold policy.** `cos_q16` is canonical fixed-order cosine
   quantised to 0..65535; edges are self-excluded, directed top-k with `kmax` cap (provisional
   16, calibrated), tie `(cos_q16 desc, node_index asc)`, edge weight `round_half_up(cos_q16 *
   1000/65535)`, `views_mask = mask_i & mask_j`. `tau_q16` is a **per-space calibrated parameter**
   (per view encoder and per fusion space), never a global constant; `tau=0.6` is rejected for
   `HashNgramV1` text by measurement (1 edge / 58 isolated of 60 blocks; max 0.6086, p99 0.4453).
   For the **fusion space only**, the calibrated base `tau_q16` is compared against a
   mask-ceiling-scaled effective threshold (`similarity.v2`): two nodes with masks `A,B` can reach
   at most `mcap(A,B) = sum_{m in A cap B} p_m / sqrt(P_A P_B)` in fused cosine, so the edge/kNN
   test is `cos_q16 >= round_half_up(tau_base_q16 * mcap(A,B))`; this preserves the calibrated
   base value and makes cross-mask fused kNN/enrichment reachable (§3.4.1). Uncalibrated spaces
   fail closed for graph/enrichment. Calibration procedure, grid, metrics and freeze rules are in
   §3.4; no adaptive relative-margin rule in 0.7.
5. **One-step enrichment.** Closed-form special case of thesis Eqs. (3.2)–(3.3) with `W_m=I` and
   cosine attention: neighbours missing a view are excluded and attention renormalised (fixes
   D-3); self excluded (D-2); only **missing** target views are augmented (`beta_m` per-mille
   table, uniform 250 provisional), residual `q_aug = unit(q_v + sum beta_m h_hat_m)`;
   `inferred_mask` records which views were inferred. Identity when no neighbours or `beta=0`.
   Ranking-only; never persisted or fed to truth.
6. **Asymmetric degraded-query Related v2.** Same RAM-only per-view store and ExactF32 indices,
   no scope-wide fused index; fused cosine is the block formula on demand. Query may have any
   non-empty subset of views; optional enrichment supplies missing views. Ranking fuses lists by
   weighted RRF: fused multi-view, per-view lists for query-owned/inferred views, and 0.6 UI
   graph proximity (<=2 hops, `psi>0`); weights/K versioned in `related.v2` (proposed fused 1.0,
   text 0.5, struct 0.3, layout 0.3, code 0.3, graph 0.25, K=60). Query duplicates by Text (and
   Code for code nodes) excluded. Disclosure when `inferred_mask != 0`; no scores spoken; labels
   live; chooser JumpTo unchanged.
7. **Separately scored semantic alternative for `Uncovered` (0.7c).** For an `Uncovered` source
   only (Partial keeps the 0.6 `psi` alternative), find a `Covered`, non-redacted, eligible target
   in the same scope by (a) direct fused content similarity `>= tau_sem_alt_q16` (one content
   hop) or (b) UI topology proximity <=2 hops ignoring `psi` but respecting redaction/tier
   priority. Kinds `ContentSimilar` and `StructuralRelated`; content score Q16; structural
   ordering ordinal; never `psi`, never an edge, never a NodeField bit. It is gated by a separate
   key; off behavior is byte-identical 0.6 including "no covered alternative".
8. **Configuration schema 11.** One bump adds `experimental.semantic_graph` (bool false) and
   `experimental.semantic_alternative` (bool false, reserved in 0.7b, active in 0.7c). Both Base,
   non-vendor, privacy-classified, `Apply::Restart`, safe mode forces false. Effective rules:
   `semantic_graph_eff = representation && semantic_graph`;
   `related_v2_eff = related && semantic_graph_eff`;
   `semantic_alt_eff = representation && semantic_graph && semantic_alternative`. Migration
   10→11 is stamp-only and comment-preserving. No default bindings; no new commands or modes.
9. **User-visible outputs.** `browse.related` upgrades in place when v2 effective; `info.coverage`
   second press appends content-view counts only when a warm content index exists (no build
   triggered); `browse.coverage_alternative` gains the separately worded semantic alternative for
   `Uncovered` only when `semantic_alt_eff`; 0.7c groups Related by deterministic structural
   sections. All explicit command outputs through existing PresIr; no automatic speech/braille;
   en/ru catalog; no scores/cosines spoken.
10. **Privacy fail-closed.** Eligibility/X-1..X-11 before any key; Layout view contains no text,
    names, lengths or hashes; password/sensitive/private/terminal/secret/redacted/unknown nodes
    get no view at all; RAM only, session key only, no persistence/logging/export of text/keys/
    vectors; revocation/epoch drops all content entries and side caches immediately; mandatory
    canary gate; content export is fixture-only, mode 600, text/key/vector-free.
11. **Complexity and runtime placement.** Full all-pairs graph (`~25.6 GFLOP`, `~200 MB` pair
    scores at 10k/D=256; `~640 GFLOP`/`~5 GB` at 50k) is **not** a runtime path: fixture/offline/
    evaluation only under cancellation. Runtime uses per-view ExactF32 stores, lazy fused kNN
    O(U*D_active), O(k*D) one-step enrichment, and O(deg^2) UI BFS for the semantic alternative.
    No fused vectors stored scope-wide; auxiliary content overlay cap <=16 MiB; store cap stays
    96 MiB logical; field cache 32 MiB. Deadlines: field 250 ms unchanged, related build 800 ms
    unchanged, warm query 50 ms (target <=30 ms p99), semantic alternative 250 ms (target <=50 ms
    p99 warm), absolute deadlines, cooperative cancellation every 128–256 items, latest-wins per
    scope, stale-drop, supervised worker restart.
12. **Folded 0.6.x fixes (slice 0.7e, docs in 0.7d).** (a) `gorca ctl commands bind` validates
    the command name and its context against the core command table and installed extension
    commands; unknown or context-disallowed commands are refused with a localized diagnostic and
    no config mutation. (b) `docs/user-guide/representation.md` example fixed from `global` to
    `focus` for `info.coverage`, with the context requirement stated.
13. **No bake-off.** The math is settled by propositions and goldens; the remaining choices are
    owner confirmations, calibration measurements and measured gates. 0.8 model/licence choices
    are owner decisions, not a 0.7 bake-off.

## 3. Mathematical specification

### 3.1 Views vs channels and strict truth separation

**Two different sets.** Output/requirement channels are `C = {Speech, Braille, Layout}` in fixed
order `(speech, braille, layout)` (Nekrasov, ADR-0036 §3.1); `u_layout = 0` because gorca has no
visual/spatial output channel. Content views are `M = {Text, Struct, Layout, Code, Ocr}` in fixed
order with codes `0..=4`; they describe *which content representations exist for a node*, not
what the user can receive. `Channel::Layout` and `View::Layout` are different namespaces with
different types and crates; a Layout view never sets `u_layout`, never changes `r`, and never
makes a node Covered.

**Proposition A — renormalisation is not coverage [P].** Let `r_m >= 0`, `R = sum_{m in C} r_m >
0`, `u,k in [0,1]^3`, and `M_C subseteq C` a presented channel subset. Fixed-denominator coverage
is

```
phi(M_C) = (sum_{m in M_C} r_m u_m k_m) / (sum_{m in C} r_m) = 1 - (sum_{m notin M_C} r_m u_m k_m)/R
```

(up to the `u_m k_m` factors; with `u=k=1`, `phi(M_C) = sum_{m in M_C} r_m / R`). For any node with
available-view set `M_V = {m : mu_{v,m}=1} != empty` and positive priors `p_m`,

```
w_{v,m} = p_m / (sum_{j in M_V} p_j)   for m in M_V,   0 otherwise;   sum_{m in M_V} w_{v,m} = 1
```

The masked fusion weight mass is always 1 independent of which views are missing; `phi`
decreases as requirements become unavailable. Example: a speech-only requirement with speech
unavailable has `phi = 0`, while a backend fusion over available Layout/Struct views still has
weights summing to 1 and a unit vector. Treating `sum w` or fused cosine as coverage would report
full accessibility from an unavailable requirement, recreating the printed Eq. (4) defect fixed
in ADR-0036. **Consequence:** no backend output (view mask, weight, fused vector, similarity,
enrichment `inferred_mask`, semantic-alternative score) may feed `req.v1`, `phi`, `psi`,
`status`, `M*`, `alt_target`, `gorca.field.v1`, user availability, speech/braille or `SemEntry`/
facts. The content layer has no dependency on `gorca-represent` or `gorca-graph`; core adapters
map neutral inputs and keep the two stores separate.

**Proposition B — availability factorization [P/H].** For a node, user `p` and context `c`, define
content availability `a_{v,m}(p,c) = mu_{v,m} * u_in,m(p) * k_in,m(c)` where `mu` is the observed
view-presence mask and `u_in,k_in` are input-presence factors for future sensing. The Nekrasov
user/context vectors `u_out,c(p)`, `k_out,c(c)` act on **output** channels. A versioned diagnostic
crosswalk `T_{c,m}` (§3.8) documents which output channel usually carries which view, for
explanation only; it is not read by `phi` or `psi`. In 0.7 all input factors are 1 and `mu` is
derived from eligible node content; `req.v1` and `phi` stay unchanged. A future `req.v2` using
verified OCR/description facts is a separate calibrated version with golden regressions, not
0.7.

### 3.2 Views and deterministic encoders

**View set and dimensions.** `View = {Text=0, Struct=1, Layout=2, Code=3, Ocr=4}`; `ViewMask` is
a 5-bit mask (`u8`, high bits zero). Common dimension `D = 512` with fixed blocks:

| View | Bit | Block | Dim | Encoder (0.7) | Modality tag |
|---|---:|---|---:|---|---|
| Text | 0 | 0..256 | 256 | `HashNgramV1` text (existing, unchanged) | `text/v1` |
| Struct | 1 | 256..320 | 64 | `HashNgramV1` structure (existing, unchanged) | `struct/v1` |
| Layout | 2 | 320..384 | 64 | new `HashLayout` v1 from `NodeFeatures` only | `layout/v1` |
| Code | 3 | 384..448 | 64 | new `HashCode` v1 from eligible Code/Math text | `code/v1` |
| Ocr | 4 | 448..512 | 64 | reserved (no vector in 0.7) | `ocr/v1` |

`EncoderId` keeps `{kind, version, dim}`; `EncoderKind` appends `HashLayout`, `HashCode` (existing
`HashNgram` unchanged). Constants `HASH_LAYOUT` (v1, D=64), `HASH_CODE` (v1, D=64). `Modality`
appends `Layout`, `Code`, `Ocr` (Ocr reserved); `Modality::tag` adds the three tags; `VIEW_VERSION`
stays 1 and the key domain stays `gorca.ck.v1`. Existing text/struct content keys, vectors and
goldens are unchanged. Ocr bit set in a mask without a vector is invalid and fails closed.

**View eligibility and the multi-view pipeline.** The 0.6 `encode_candidate` keeps its exact
behavior (text required; existing goldens untouched). 0.7 adds a multi-view pipeline
`encode_views` that evaluates the privacy policy per view and omits an empty view **without
discarding the node**:

- Policy-level exclusions (`unknown`, `password_role`, `inside_password`, `sensitive_app`,
  `system_prompt`, `terminal`, `redacted`, `secret`) exclude the node from **all** views
  (fail-closed, PR-1 before any key/hash).
- Text: existing eligibility/normalisation (NFC, collapsed whitespace, 4096-scalar cap,
  X-11 lines already filtered, editable content excluded per X-3; name/description allowed per
  existing rules); empty text -> Text bit 0, node may still have Struct/Layout.
- Struct: existing deterministic token string over `NodeFeatures` (role, depth bucket, children
  bucket, selected flags, app_class); available for any policy-eligible node.
- **Layout** (new, text-free): tokens from `LayoutFeatures { role, flags, depth, children,
  bounds: Option<[i16;4]> }` only; **no names, descriptions, text lengths, hashes, app_class or
  raw coordinates**. Token string (exact, lowercase tokens, order fixed):

```
role:<u16> depth:<0|1|2|3|4+> children:<0|1|2-3|4-7|8+> flags:<selected bits 0..63>
bounds:<absent|degenerate|square|wide|tall> size:<0|1..=8|9..=32|33..=128|>128>
```

  `bounds` uses `NodeFeatures::bounds`: absent when `None`; degenerate when `w <= 0` or `h <= 0`;
  `square` when `0.75 <= w/h <= 1.33`, `wide` above, `tall` below (integer cross-multiplication
  `4*w >= 3*h` and `3*w <= 4*h`); `size` buckets `max(w,h)` in pixels. Position (`x,y`) is
  deliberately not encoded: no viewport size exists in `NodeFeatures`, and absolute coordinates
  add device fingerprinting without semantic value. This is a coarse structural/geometric
  profile, not a spatial map. Layout eligibility is the policy check above (no text needed);
  editable fields may get a Layout vector of role/geometry while their text stays excluded.
- **Code** (new): only for nodes whose role is `Code` (12) or `Math` (39); the core adapter marks
  `code: Some(eligible_code_text)` (same privacy/X-11/editable rules as Text, 4096-scalar cap)
  only for those roles. Symbol-preserving tokenizer: lowercase Unicode alphanumeric word runs
  (`u:<word>`) plus each maximal run of non-whitespace, non-alphanumeric symbols (`s:<run>`, capped
  at 8 scalars per run; longer runs split deterministically) with boundary markers not required.
  Empty code text -> no Code view. No raw text is stored beyond the encode call.
- **Ocr**: reserved; never synthesized in 0.7.

**Encoder algorithms.** Text/Struct use existing `HashNgramV1`; Layout encodes its token string
with the same bucket algorithm (sorted token counts, `1 + floor(log2(tf))`, keyed hash per token,
signed buckets, `f64` norm, `f32` unit vector) but `HASH_LAYOUT` D=64 and key tag `layout/v1`.
Code accumulates its token counts with the same bucket/sign/norm algorithm, `HASH_CODE` D=64 and
key tag `code/v1`. All three use the session-keyed `KeyedHash` (0.6 Q-3 HMAC-SHA-256 via existing
`sha2`; no new hash crate). Each stored vector is unit-normalised in `f64` fixed order and stored
`f32` (ADR-0002 VI-4); deterministic token order (`BTreeMap`) independent of threads. Encoding
complexity is O(chars+tokens) for Text/Code and O(1) for Layout; existing encode p99 7.55 µs is
the budget reference.

**View masks.** `ViewSet { mask: ViewMask, vectors: [Option<Arc<[f32]>>; 5] }`; mask bits must
match `Some` vectors exactly (`mask != 0`, each present vector finite and correct length for its
block; non-unit inputs are normalised in f64, zero/non-finite fails closed -> `None`). Empty mask
or any invalid vector yields no ViewSet/vector, never a zero-vector query.

### 3.3 Masked block fusion (corrected Eq. 2.2)

Degtyar Eq. (2.2), thesis pp. 38–40, uses learnable logits and `l'_m = l_m + (mu_m - 1)*10^9`,
then softmax. Defects (DEGTYAR-070 §2.3 D-1; thesis pp. 38–39): with an all-zero mask, the finite
shift in `f32` (ULP ~64 at 1e9) collapses all logits to the same value and softmax returns
uniform `0.25` for all four modalities, while `f64` preserves the original weights (e.g. logits
`(0.3,-0.2,0.7,0.1)` -> `[0.2553,0.1548,0.3809,0.2090]` in f64 vs `[0.25]*4` in f32
[DEGTYAR-070 §2.3]); the result is precision-dependent and not zero/undefined. Large logits can
also defeat a finite shift. Thm 1 (p. 44) properties hold only in the intended `-infinity` limit.

**Proposition C — explicit masked fusion [P].** With explicit mask and finite logits `l_m`:

```
if M_V empty: return None
w_m = exp(l_m) / sum_{j in M_V} exp(l_j)   for m in M_V, else 0
u_v = sum_{m in M_V} w_m h_m                 (in the learned 512-d projection model)
```

This has all of Thm 1's properties (non-negative, zero on absent modalities, sum 1 over
available, invariant to absent logits, lies in the convex hull of available projected vectors)
without numeric pathology. In 0.7 no logits are learned; `fusion.v1` supplies positive per-mille
priors `p = [Text, Struct, Layout, Code, Ocr]` (default uniform `[1000; 5]`; Ocr ignored while
reserved), and weights are computed exactly in `f64` from integer priors:
`w_{v,m} = p_m / sum_{j in M_V} p_j`. Empty mask returns `None`; a modal softmax over learned
logits is a 0.8 weight-pack path behind the same interface and must use an explicit mask.

**Fixed block projection and square-root scaling.** In 0.7 the per-view projection of Eq. (2.1)
(p. 37) is the fixed block embedding `P_m h_m` into block `m` of `D=512` (block-diagonal, no
cross-view contamination). Define the unit fused vector

```
q_v = unit_f32( [ sqrt(w_{v,m}) * h_{v,m} ]_m over present blocks, zero elsewhere )
```

Then `||q_v|| = 1` for unit view vectors and, for two nodes `i,j`,

```
cos(q_i, q_j) = sum_{m in M_i cap M_j} sqrt(w_{i,m} * w_{j,m}) * cos(h_{i,m}, h_{j,m})
```

a positive-semidefinite weighted product of per-view chordal similarities. Absent blocks are
zero; no cross-view term; invariant to absent-view priors; single view gives the (normalised)
view vector. This is the model-free special case of Eqs. (2.1)–(2.2); 0.8 learned `W_m`/`b_m`/
LayerNorm projections can replace `P_m` behind the same `ViewSet`/fusion interface.

**Arithmetic contract (integer vs float).**

- **Integer/exact:** view masks; prior weights; threshold `tau_q16` and `kmax`; cosine
  quantisation `cos_q16`; edge weights; top-k ordering/tie-break; neighbour selection and
  `inferred_mask`; semantic-alternative kind/hops/ordering; all evaluation goldens that are
  integer/Q16; every field-math value (untouched 0.6 integer math).
- **Float (documented):** vector storage and block scaling are `f32` with fixed-order `f64`
  accumulation for norms and block sums, matching ADR-0002 VI-4 and `gorca-vector::cosine`.
  Norms: f64 fixed index order -> `f32`; block scale `sqrt(w)` computed in `f64`; fused cosine
  accumulated in fixed view order (`Text, Struct, Layout, Code, Ocr`) in `f64` from canonical
  per-view f32 cosines, clamped to `[-1,1]` before quantisation. No unordered parallel reduction
  or FMA-dependent reassociation in the canonical contract; future SIMD kernels must be
  bit-equal to scalar under `GORCA_CPU_DISABLE`. Python reference matches exact integer/Q16
  goldens exactly and vector goldens within documented tolerance (`<= 1e-6` maximum component
  error; if a bit-exact golden is required it pins `f32` values and the same operation order).
  Cross-host last-bit equality is claimed only within this canonical scalar order, not across
  arbitrary SIMD/compiler builds.

**Weight normalisation edge cases.** Priors are per-mille integers `1..=1000`; zero prior for a
reserved/disabled view is allowed only if the view is never present. `sum p_j` is computed over
present views in fixed order. No per-mille rounding of `w` is needed because `w` is used in `f64`
directly; `q` values are cast to `f32` after scaling and full-vector normalisation. Tests freeze
the fused vectors for masks `{Text}`, `{Text,Struct}`, `{Struct,Layout}`, `{Layout,Code}`,
`{all four}` and `{}` -> `None`; the all-zero negative test reproduces the f32/f64 thesis defect
and must never be used as production behavior.

### 3.4 Content similarity graph: threshold policy and calibration

**Cosine quantisation and edges.** For vectors `a,b` (single view or fused block formula), let
`c = clamp(cosine_canonical(a,b), -1, 1)` (f32 canonical cosine or the f64 block sum cast/clamped
to `[-1,1]`). Define the non-negative Q16 similarity

```
cos_q16 = clamp(round_half_up(max(c, 0) * 65535), 0, 65535)   in 0..=65535
```

(negative cosines are treated as 0 for similarity; thresholds are positive, so they never form
edges). Reference values: `0.25 -> 16384`, `0.30 -> 19661`, `0.40 -> 26214`, `0.50 -> 32768`,
`0.60 -> 39321`. A content edge `e=(i,j)` exists iff:

1. `i != j` (self-loop explicitly excluded; fixes D-2); both nodes have non-empty masks; neither
   is redacted/ineligible;
2. `cos_q16(i,j) >= tau_q16` for the **space** being built; for `SpaceId::Fusion`, use the
   mask-adjusted effective threshold `effective_tau_q16(tau_base, mask_i, mask_j)` from §3.4.1
   (`similarity.v2`), never the raw base against cross-mask cosines;
3. `j` is among the top-`kmax` out-neighbours of `i` ordered `(cos_q16 desc, j asc)` (directed
   mode) or the chosen symmetric mode (`Union` / `MutualTopK`);
4. duplicate exclusion: if both nodes share a present Text ContentKey, or both share a present
   Code ContentKey, the pair is excluded (duplicates are not content neighbours; postings expand
   duplicates after ranking instead).

Edge fields: `ContentEdge { from, to, cos_q16, weight_milli, views_mask }` with
`weight_milli = clamp(round_half_up(cos_q16 * 1000 / 65535), 1, 1000)` and
`views_mask = mask_i & mask_j` (exactly the blocks contributing to fused cosine). Edges are
sorted deterministically `(from asc, to asc)` (or `(from, cos_q16 desc, to asc)`; the chosen order
is frozen in goldens). `ContentEdge` is a separate CSR overlay; `gorca-graph::EdgeKind` and
`GraphSnapshot` are unchanged. `directed` top-k is used for message passing/enrichment;
symmetric union is available for grouping/export/offline evaluation. No `psi` is defined on
content edges; UI graph proximity in Related v2 still uses 0.6 `psi>0` edges only.

**Threshold policy (explicit).**
- `tau_q16` belongs to a **similarity space**: a single-view encoder id (e.g. `HashNgramV1`
  text D=256) or a fusion space (view set + `fusion.v1` version). The fused space has its own
  calibrated threshold; it never inherits the text threshold.
- `kmax` is a versioned degree cap (provisional **16**; candidate set `{8,16,32,50}`, where 50 is
  the thesis value and is expensive). It bounds enrichment and graph degree; it is not a node cap.
- **Uncalibrated space = fail closed:** if `similarity.v2` has no calibrated `(tau_q16, kmax)`
  entry for a space, graph construction and enrichment return no edges/inferred views with a
  typed reason; related ranking by cosine still works without a threshold. No guessed default.
- **Never copy `tau=0.6`:** thesis `tau=0.6` (p. 49; grid Table 4.7 pp. 75–77) is encoder/data
  specific. On the 0.6 `HashNgramV1` 60-block corpus [C, DEGTYAR-070 §2.3/§3.2] pairwise cosine
  min/mean/max = `-0.1925 / 0.0749 / 0.6086`, std `0.1180`, p95 `0.3077`, p99 `0.4453`, p99.9
  `0.5440`, same-language mean `0.1496` vs cross-language `0.0026`; edges at
  `tau = 0.2/0.3/0.4/0.5/0.6` (k unlimited) = `235 / 96 / 32 / 7 / 1`; `tau=0.6` leaves **58 of 60
  nodes isolated**; mean top-1/5/10 cosine = `0.4288 / 0.3264 / 0.2638`. Isotropic `d=512`
  directions have std `1/sqrt(512) ≈ 0.0442`, so `0.6` is ~13.6 sigma; real/hash vectors are
  anisotropic and sparser, making dimensional inference of `tau` invalid (D-5, D-9).

**Calibration plan (0.7a/0.7b evidence; frozen before enabling).**
1. **Corpora:** existing 60-query ru+en corpus plus new labelled multimodal corpus
   (`related_quality_multiview.json`) covering text-only, structure-only, layout-only figures,
   code/math, tables, mixed masks, partial masks and duplicate keys; multi-size samples at 60,
   500 and 2000 blocks, plus synthetic 10k for density/degree scaling. Labels define relevant
   pairs/queries and degraded-query masks.
2. **Grid:** `tau_q16` over `{0.15,0.20,0.25,0.30,0.35,0.40,0.45,0.50,0.55,0.60}` and `kmax` over
   `{8,16,32,50}`, separately per space (text, struct, layout, code, fused).
3. **Measured per candidate:** edge precision/recall against labelled related pairs; density
   (`2|E|/(U(U-1))`), isolated fraction, degree median/p95/max, top-1% hub concentration;
   downstream Related v2 MRR@10/P@5 with and without enrichment on full and degraded queries;
   build/query time and memory. 60-block corpus counts are only a sanity check; final defaults
   must be calibrated on multi-size fixtures so large scopes do not saturate `kmax` into hubs or
   collapse to isolated nodes.
4. **Selection rule:** choose the `(tau_q16,kmax)` per space that maximises documented quality
   (MRR@10/P@5) subject to no regression versus the 0.6 baseline on text-rich queries, bounded
   degree (`<= kmax` by construction), and measured budget; record edge counts/density and
   isolated fractions. No space is enabled without a recorded calibration run; the chosen values
   are frozen in `similarity.v2` and golden edge counts.
5. **Bump rule:** any threshold/table/predicate/weight change bumps `similarity.v2` (or the
   relevant table version), adds a calibration report and updates goldens. Adaptive relative-margin/top-k rules
   are **not** in 0.7; if multi-size calibration shows absolute `tau` is insufficient, an
   adaptive rule is a separately specified 0.8/eval item with its own goldens.
6. **Provisional (before measurement):** `HashNgramV1` text starts its grid around 0.25–0.45
   (τ=0.6 rejected; τ=0.4 yields 32 edges on the 60-block corpus, τ=0.3 96); `kmax=16`. These are
   starting values for calibration, **not** shipped constants. The implemented 0.7a calibration
   extended the grid to `0.65..0.95` for short-token structural/layout/code views on the same
   fixture (frozen values: text `19661`, struct/layout/code/fusion `58982`, `kmax=16`).
7. **Mask-aware calibration (r2):** for `SpaceId::Fusion`, every grid row and selection rule
   uses the mask-adjusted effective threshold in §3.4.1, not the raw base. Recomputing the frozen
   multimodal calibration corpus under the scaled rule leaves `58982`/`0.90` selected for fusion
   (F1 845, edges 2250, isolated 0; `0.85` ties on F1/edges and loses only on the higher-`tau`
   tie-break). Single-view rows are unaffected.

### 3.4.1 Ruling R-1 (r2, 2026-12-23): mask-adjusted fused threshold (`similarity.v2`) and runtime materialization

**Blocker found in 0.7b.** `fusion.v1` renormalises view weights over present views, so the
maximum fused cosine between two nodes with masks `A,B` that agree on every shared view is
`mcap(A,B) = sum_{m in A cap B} sqrt(w_{i,m} w_{j,m})` (with uniform priors,
`|A cap B| / sqrt(|A||B|)`). For the four active views (`Text,Struct,Layout,Code`, OCR reserved),
`4`-view vs `3`-view nodes reach at most `sqrt(3/4) = 0.866025` (`cos_q16 = 56755`), `4` vs `2`
reach `0.707107` (`46340`), and `4` vs `1` reach `0.5` (`32768`). The frozen `similarity.v1`
fusion base `tau_q16 = 58982` (`0.900`) therefore makes fused kNN/enrichment unreachable for
**every cross-mask pair in the current runtime**, including the common `3`-view (no Code) vs
`4`-view (Code) pair; a raw absolute threshold above `0.5` cannot be reachable for all masks.
Lowering the calibrated value to `0.5` would break calibration integrity (the 0.7a fusion
calibration selected `0.90` on its corpus and an enrichment-only threshold would leave graph
kNN inconsistent). **Ruling: keep the calibrated base `tau_q16` semantics and compare the exact
fused cosine against a mask-ceiling-scaled effective threshold; version the table `similarity.v2`.**
No new calibration guess, no enrichment-only threshold, no change to `fusion.v1` vectors or the
raw `tau` values.

**Exact mask-ceiling rule (`similarity.v2`; frozen).** Let `A=mask_i`, `B=mask_j` be non-empty,
subsets of `ALL_VIEWS_MASK`; let `P_A = sum_{m in A} p_m`, `P_B = sum_{m in B} p_m` be the sums of
the per-mille fusion priors over present views (same validation as `fusion::weights`: every
present prior in `1..=1000`; absent priors ignored). In fixed view order `Text,Struct,Layout,
Code,Ocr` and `f64` arithmetic:

```
mcap(A,B) = sum_{m in A cap B} (p_m / sqrt(P_A * P_B))          // 0 <= mcap <= 1; None if A cap B empty or priors invalid
effective_tau_q16(tau_base, A, B) = round_half_up(tau_base * clamp(mcap(A,B), 0, 1))  // round_half_up(x) = floor(x + 0.5)
```

A fused edge or fused kNN neighbour is admitted iff `cos_q16(i,j) >= effective_tau_q16(tau_base,
mask_i, mask_j)`; if `mcap` is `None` (disjoint masks or invalid priors) no edge/candidate is
admitted. Full-mask pairs have `mcap=1` and keep the calibrated value unchanged (`58982`).
Reference values at base `58982`: `4 vs 3` -> `51080` (`raw max 56755`), `4 vs 2` -> `41707`
(`raw max 46340`), `4 vs 1` -> `29491` (`raw max 32768`), `3 vs 2` -> `48159`, `3 vs 1` ->
`34053`, `1 vs 1` -> `58982`. Single-view spaces (`SpaceId::View`) keep `cos_q16 >= tau_q16`
unchanged; null/invalid masks and non-finite/zero vectors still fail closed as in §3.3–3.4.
Uncalibrated spaces still return `ContentError::Uncalibrated` / no edges; the scaling never
supplies a missing table row or a default threshold.

**Versioning, goldens and Python reference.** This changes the graph/kNN predicate, so bump
`SIMILARITY_VERSION` and the table/constant to `similarity.v2` (`SIMILARITY_V2`; keep numeric
rows `text=19661`, `struct/layout/code/fusion=58982`, `kmax=16`, `directed`); update
`CONTENT_INDEX_VERSION` to `content.v1+fusion.v1+similarity.v2+related.v2+enrich.v1`, content
export/status strings, and tests. Update `tools/research/representation/backend_reference.py`
(version, `mask_ceiling`, `effective_tau_q16`, candidate/graph/calibration tests and
`rank_related_v2` neighbour test) and regenerate `content_vectors.json`: add explicit
`mask_ceiling_cases` and cross-mask graph cases; existing fusion calibration summary at `58982`
remains `{edges:2250, isolated:0, edge_precision_milli:1000, edge_recall_milli:731,
edge_f1_milli:845}`; the degraded-query `ranking_fixture` result may change where cross-mask
enrichment now becomes reachable, and that intended diff must be reviewed, not waived. Do not
silently keep old goldens for a changed predicate.

**Runtime materialization ruling (must fix in 0.7b).** `RelatedIndex::rank_content` currently
calls `content_node_views(i)` for every candidate on every query; that calls
`ExactF32::vector` (copy) and `ViewSet::new` (re-normalises and allocates every vector), so a
warm query copies/normalises `O(U*D)` payloads and allocates per node. This fails the 30 ms
target/50 ms deadline at 10k and violates the no-materialisation design. Exact rule: build
`node_views: Arc<[Option<ViewSet>]>` **once** during content-index construction from the
unit-normalised vectors (share `Arc<[f32]>` for duplicate ContentKeys; retain one copy of each
unique vector in the content store/output, no per-query `ViewSet::new`, `ExactF32::vector` copy,
or normalization). `rank_content` must borrow these views read-only, allocate only small
per-query result/proximity buffers (`O(U)` bytes, not vector payload), and compute fused
cosines via the block formula without allocating a fused candidate vector. In particular, when
enrichment supplies `q_aug`, `materialized_fused_cos_q16` must not call `fuse(candidate)` per
candidate (that allocates and normalises D=512 per candidate); use a fixed stack `[f32;
COMMON_DIM]`/in-place arithmetic that reproduces the existing `fuse` + canonical-cosine result
bit-for-bit, or an equivalent allocation-free formula validated against goldens. Charge the
node-view table and vector storage in `accounted_bytes` within the existing 96 MiB store / 16 MiB
content-overlay budget (e.g. ~10k full nodes = ~17.9 MiB vector payload plus ~0.8 MiB `ViewSet`
pointers; report RSS separately). Add a regression test that a content query does not rebuild
views (e.g. expose/observe view-build counters in tests), a cross-mask runtime enrichment test
(`inferred_mask != 0`, `repr_enrich_queries` increments), and the 10k warm-query p99 gate.

**`repr_graph_edges = 0` runtime (confirmed by design).** Runtime uses lazy per-query fused kNN
and never builds a scope-wide content graph (§3.4, §5.4, Q-D10). `repr_graph_edges` is a
fixture/offline graph-build counter only; it is **0 in the daemon runtime by design** and is not
a failure counter. Content export reports graph edges in its own `counts.edges` header, not via
worker counters. Implementer reports/docs must state "0 by design (lazy kNN; full graph fixture/
offline only)"; add a test asserting runtime `repr_graph_edges == 0` while
`repr_content_queries > 0`, and never increment it with per-query kNN candidates.

**0.7c dependency.** `ContentSimilar` for `Uncovered` uses a direct one-content-hop scan over the
same prebuilt `node_views` with the same `similarity.v2` mask-adjusted effective fused threshold
(calibrated in `semantic_alt.v1`; provisional equal to the fused base value and scaling rule).
It does **not** depend on a materialized content graph, a fused index, or the UI entry graph;
`StructuralRelated` uses only the UI topology (field graph forward/reverse CSR) and ignores
`psi`. An uncalibrated fused space disables `ContentSimilar` (fail closed) and leaves only
`StructuralRelated`; the 0.7c tests must include a cross-mask query to catch the same
reachability bug.

### 3.5 One-step modality-separated enrichment

Thesis Eqs. (3.2)–(3.3), pp. 50–56: per-modality attention matrices `W_m`, vectors `a_m`,
LeakyReLU softmax over neighbours, `u_v^aug = u_v + sum_m beta_m sum_{n in N(v)} alpha_{v,n,m}
(W_m e_{n,m})`, one step, residual, learnable modality weights `beta_m` (learned ~0.25, text
~0.271). Caveats: D-3 neighbour modality `m` may be missing (code coverage 65 %, p. 64);
D-7 `W_m` is applied to the full target `u_v` and the separability argument is not strict
(pp. 55–56); Thm 4's bound `g` is unspecified (pp. 56–58).

**Proposition E — closed-form cosine enrichment [P/H].** In 0.7 set `W_m = I`, replace learned
attention with cosine attention over neighbours, fix one hop, and augment **only missing target
views**:

```
N(v)    = top-k fused content neighbours of v, i != v,
          cos_q16 >= effective_tau_q16(tau_base, mask_v, mask_i) (§3.4.1; `similarity.v2`),
          ordered (cos_q16 desc, node_index asc), k <= kmax
N_m(v)  = { n in N(v) : mu_{n,m}=1 and n != v }                 (missing target view m)
a_n     = cos_q16(q_v, q_n) > 0
alpha_n = a_n / sum_{j in N_m(v)} a_j                            in f64; sum = 1
h_hat_m = sum_{n in N_m(v)} alpha_n * h_{n,m}                    f64 accumulation, fixed order
q_v^aug = unit_f32( q_v + sum_{m : mu_{v,m}=0, N_m(v) nonempty, beta_m>0}
                       (beta_m / 1000) * h_hat_m )
inferred_mask = bits m where mu_{v,m}=0, N_m(v) nonempty, beta_m>0
```

If `N(v)` is empty, `delta=0` or `inferred_mask=0`, `q_v^aug = q_v` exactly (`q_v^aug` is never
written back to the stored `q_v`). Self is excluded; neighbours lacking `m` are excluded and
`alpha` is renormalised (fixes D-3); no neighbour's own missing view is invented (only vectors
present in the store are used); norm before final unit scaling is bounded by `1 + sum beta_m`;
all sums are fixed-order and deterministic. `enrich.v1` parameters: `max_hops=1`, `beta_milli =
[250,250,250,250,0]` (Text/Struct/Layout/Code/Ocr; uniform 0.25 provisional, calibrated), and
`tau_base_q16`/`kmax` from the fused similarity space, with the mask-adjusted effective threshold
of §3.4.1. Enrichment is **ranking/alternative only**:
`inferred_mask` is provenance; inferred views are never stored as primary views, never become
facts, never alter the base `ViewSet`, `phi/psi/status`, or `browse`/reading output. The API also
accepts caller-supplied `W_m`/`a_m` only as a 0.8 weight-pack hook validated against the Python
reference; 0.7 runtime never trains or loads weights.

### 3.6 Asymmetric degraded-query ranking (Related v2)

**Asymmetric setup.** The index stores every eligible node's available views (full-index side);
the query node may have any non-empty subset of views (degraded-query side: e.g. an undescribed
figure has Layout/Struct but no Text; a structure-only block has Struct; a code block has Code).
Thesis's text-drop experiment selected neighbours from the full embedding including dropped text
(p. 95, DEGTYAR-070 §1.3); gorca does not treat that as recovery of truth. Related v2 ranks by
content similarity and neighbour inference with disclosure; it never changes a node's coverage
or facts.

**Index (runtime).** Reuses the RAM-only `FeatureStore` and per-view `ExactF32` indices (Text
D=256, Struct/Layout/Code D=64), `RelatedIndex` targets, per-view keys and masks. Text/Struct
encoding remains exactly 0.6 for eligible text nodes; Layout/Code are added; nodes with no text
but Layout/Struct (e.g. textless figure) are now indexed. **No scope-wide fused index is stored**:
fused cosine between a query and candidates is computed by the block formula (§3.3) over their
stored views, iterating candidates in deterministic node order (or unique view slots with
postings); only the query's fused vector (and inferred vectors) are materialized per query.
Memory estimate: four unique views ~2.1 KB/node (Text 1024+64, each 64-d view 256+64, postings
~8–16 B) -> ~21 MB/10k, ~105 MB/50k, so a live 50k scope may hit the 96 MiB logical store and
report `partial`; no hidden second store. No artificial node cap: snapshot limit 50,000 applies
as in 0.6, deadlines abort, `truncated`/`partial` are disclosed.

**Ranking algorithm (Related v2).**
1. Resolve query node `q`; build its observed `ViewSet` from stored views. Empty mask ->
   "no related content". If `semantic_graph_eff` false or `related` false -> exact 0.6 path,
   never this algorithm.
2. Candidate set `C`: all eligible nodes in the scope with a non-empty mask, excluding `q` and
   nodes sharing `q`'s present Text ContentKey (and Code ContentKey when both have Code); labels
   are resolved live at page time, never stored. Duplicate postings are expanded after unique-key
   ranking only for lists built from unique keys; fused/per-view lists operate on nodes.
3. Neighbours `N(q)`: lazy fused kNN over `C` above the calibrated fused-space base `tau_q16`
   scaled per candidate mask by `effective_tau_q16` (§3.4.1; `similarity.v2`), top `kmax`,
   ordered `(fused_cos_q16 desc, node_index asc)`, cancellation checked every block/128
   candidates. If `enrich.v1` is active and `N(q)` non-empty, compute `q_aug` and `inferred_mask`
   (§3.5); the effective query views are observed plus inferred views (inferred unit vector
   `unit(h_hat_m)`), with `inferred_mask` used only for disclosure/explain.
4. Build ranked lists over `C` (ties by node index ascending). If the fused space has no
   calibrated `(tau_q16,kmax)` entry, `N(q)` is empty, enrichment is disabled and only the fused
   and per-view cosine lists (and 0.6 graph proximity) rank candidates; no threshold is guessed:
   - **fused**: `fused_cos_q16(q_eff, c)` over all candidates with non-empty masks;
   - **per-view m** for each `m` with effective query view: canonical cosine `h_eff,m` vs
     `h_c,m` over candidates having `m`; m in `{Text, Struct, Layout, Code}`;
   - **graph proximity**: existing 0.6 UI overlay proximity <=2 hops over `psi > 0` edges,
     ordered `(hops asc, psi desc, node index asc)`; content similarity edges are not mixed into
     UI graph proximity.
5. Weighted reciprocal rank fusion in fixed order with f64 accumulation:
   `score(x) = sum_l w_l / (K + rank_l(x))`, `K=60`, weights versioned in `related.v2`
   (proposed per-mille: fused 1000, text 500, struct 300, layout 300, code 300, graph 250;
   calibrated on fixtures; absent lists contribute 0). Descending score, ties by node index.
   Output `RelatedRanking { indices, partial, inferred_mask, params_version }`; scores and
   cosines are never stored in the index, exported or spoken.
6. **Disclosure:** if `inferred_mask != 0`, the chooser presents a localized notice (e.g.
   "ranking inferred missing content views from related blocks" / ru) before/with the list; no
   modality names, text or scores. `explain` (tests/tooling) records masks, weights, top-k
   neighbours, inferred mask and list ranks. `partial` (truncated snapshot or store cap) keeps
   the 0.6 "related index partial" disclosure.
7. Cancellation/deadline: absolute 50 ms warm query deadline, target <=30 ms p99; stale
   revision/epoch replies dropped; worker panic/timeout -> "related unavailable".

**Incremental/pruned behaviour.** Fused kNN scans only query-effective view blocks (observed
plus inferred); candidates whose masks share no block with the query contribute zero; only the
query's fused/enriched vectors are materialised per query; no pair-score matrix, scope-wide
fused index or full graph is built. Fixture/offline graph construction checks cancellation every
128 pairs and may abort; runtime never triggers it.

Ablations required in evidence: 0.6 v1 RRF, v2 fused only, + per-view lists, + enrichment, +
graph proximity, on full-view and degraded-query subsets; fused/enriched must not regress
text-rich full-view queries and should improve degraded-query ranking (thresholds in §9).

### 3.7 Separately scored semantic alternative for `Uncovered` (0.7c)

**Why separate.** ADR-0036 r1.1 established `psi = W * min(c_i,c_j)` with `c(v)=phi(v)=0` for
`Uncovered`, so every UI edge incident to an `Uncovered` node has `psi=0` and the Partial-only
alternative returns "no covered alternative". Relaxing `psi` would break the thesis property
`psi=0` iff an endpoint has `phi=0` (p. 40) and monotonic edge ordering. Therefore the
`Uncovered` fallback is a **separate score and kind**, never `psi`, never stored in `NodeField`,
never altering `psi`/goldens. It is available only when `semantic_alt_eff` is true; off behavior
is byte-identical 0.6.

**Algorithm.** Source `u` must have status `Uncovered` under the current field (Partial keeps the
0.6 `psi` alternative; Covered/Redacted/Unknown/Structural answer "no covered alternative").
Targets must be `Covered`, policy-eligible, non-redacted, same scope, target != u; labels resolve
live at jump time. Two ordered candidate classes:

1. **`ContentSimilar` (direct content similarity, 1 content hop).** If `u` has a non-empty view
   mask, optionally enrich `q_u` (§3.5; `inferred_mask` recorded), scan all eligible candidates
   with non-empty masks, compute `fused_cos_q16(q_u_eff, c)`. Candidates with
   `cos_q16 >= effective_tau_sem_alt(q_u.mask, c.mask)` (calibrated in `semantic_alt.v1`;
   provisional base equal to fused `tau_q16` with the same `similarity.v2` mask-ceiling scaling)
   and status `Covered` are ordered
   `(cos_q16 desc, target_phi desc, target_index asc)`; result `kind=ContentSimilar, hops=1,
   score_q16=cos_q16, inferred_mask`. This is one budgeted scan O(U*D_active) restricted to
   query-effective blocks; no 2-hop content search in 0.7 (2-hop content would need a prebuilt
   graph or multiple scans; deferred to 0.8 with evaluation, where content graph/hierarchy
   exists). If `inferred_mask != 0`, the spoken phrase and explain include "inferred" (e.g.
   "similar covered content, inferred from related blocks") rather than presenting the result as
   observed content.
2. **`StructuralRelated` (<=2 UI hops, not `psi`).** If no `ContentSimilar` candidate exists,
   BFS up to 2 hops over the **undirected UI topology** (forward+reverse CSR from the field
   graph), ignoring `psi` (zero at `Uncovered`) but respecting redaction/policy exclusion:
   intermediates may be any non-redacted node including transparent structural containers;
   targets must be `Covered` and eligible. Candidate key:
   `(hops asc, tier asc, kind_priority asc, target_phi desc, target_index asc)` where tiers are
   the 0.6 weight-table tiers (`0` semantic relations, `1` containment, `2` sequence/geometry)
   and kind priority preserves `DescribedBy < LabelledBy < Controls < FlowsTo` (ADR-0036 §3.12);
   `score_q16=0` (ordinal ordering only, no invented numeric score), `hops in 1..=2`. This is
   O(deg^2), trivial. It finds e.g. a covered caption/sibling/described-by target even though
   `psi=0`; it does not claim the target describes/explains the source.

Result `SemanticAlt { target, kind, hops, score_q16, inferred_mask }`; content candidates always
win over structural candidates. It is computed lazily by an explicit worker job on
`browse.coverage_alternative` for `Uncovered` (or recomputed from a small side cache) with a
250 ms deadline (target <=50 ms p99 warm) and a <=16 MiB content-overlay cache entry; no
`FieldSnapshot`/`NodeField`/`gorca.field.v1` change, no build-time work. Cold behavior: if the
field is cold -> "coverage not ready yet" (warms field); if field is warm but the semantic-alt
job is pending -> "semantic alternative not ready yet" (warms alt, no late speech); next
invocation jumps. No candidate -> existing boundary "no covered alternative". On hit: `JumpTo`
target and speak destination through normal review presentation plus a distinct relation phrase:
`ContentSimilar` -> "similar covered content: <label, role>"; `StructuralRelated` -> "nearby
covered content: <label, role>" (ru equivalents). Never use typed relation words ("described by",
"labelled by") or claim a description; never show scores; fail closed if target disappeared or
became secret before activation.

### 3.8 Mapping views to output channels without violating `phi`

A versioned diagnostic table `channels.v1` (data in `gorca-content`; **not** read by
`gorca-represent`) documents the intended view→output relationship:

| Content view | Primary output channel | Secondary | Notes |
|---|---|---|---|
| Text | Speech | Braille | name/description/eligible leaf text |
| Code / Math | Braille | Speech | notation/operators favour braille; speech secondary |
| Layout (geometry) | Layout (unserved, `u_layout=0`) | — | residual visual/spatial requirement; no output capability; the view does not serve it |
| Ocr | Speech | Braille | only with future verified OCR facts (0.8) |
| Struct | navigation/orientation (no content channel) | Braille outline | role/depth/children/flags, not direct content |

Rules: (1) the table is explanatory metadata for `explain`/docs; it is never an input to `req.v1`,
`phi`, `psi`, `status`, `M*` or `alt_target`; (2) `Channel::Layout` availability remains 0 in
0.7; a Layout **view** exists for similarity even though the Layout **channel** is unserved;
(3) `info.coverage` view counts are labelled "content views" and are backend diagnostics, never
coverage status; (4) `req.v2` using verified views (not inferred) is deferred and must be a
separate calibrated table with golden regressions.

### 3.9 Evaluation metrics and Degtyar loss references (offline only)

`gorca-content::eval` and `tools/research/representation/backend_reference.py` implement the
reusable Degtyar evaluation suite; none of it is runtime ranking or user-facing. Given ranked
candidate lists (excluding the query), relevant label sets and masks:

- **IR:** `MRR@k`, `Precision@k` (P@k), `Recall@k`, `nDCG@k` (exponential or linear gain fixed in
  tests; `nDCG@10` uses `1/log2(rank+1)` standard), `mAP`; `1-NN` accuracy on labelled
  train/test splits; cross-modal retrieval F1 over a labelled candidate window; recovery cosine
  (cosine of reconstructed view vs held-out true view in offline fixtures); `diversity@k` over
  topic labels (thesis Tables 4.10–4.11 p. 84, Table 4.4 p. 69, pp. 79–81).
- **Loss references:** `L_mask = mean_v (1 - cos(q_v^full, q_v^mask))` (Eq. 2.3 p. 40), with
  empty/all-masked handling and a collapse guard; `L_cls` cross-entropy over fixture labels;
  `L_con` InfoNCE with an explicit caller-supplied temperature (thesis does not state one;
  reference API requires it rather than inventing a default); combined
  `L = 1.0*L_cls + 0.5*L_mask + 0.3*L_con` only as an offline reference function (Eq. 2.4 p. 41).
  Weights are thesis-empirical; no runtime training in 0.7.
- **Label-leak diagnostic (offline only):** reproduce Table 4.8 (p. 78) protocol on labelled
  fixtures: semantic-only edges vs +topic edges, inductive vs transductive, report deltas and
  flag any leakage. Production content graphs carry no labels/CSO and exclude no same-topic
  edges because no labels exist; the diagnostic is a research/eval tool and never touches user
  data.
- Metrics are computed in deterministic `f64` over integer/label inputs with fixed tie order;
  goldens freeze small hand-computed cases. Thesis reported values (1-NN 0.818 etc.) are
  reference context, not gorca targets or acceptance constants.

### 3.10 Degtyar defects, ambiguities and gorca rulings

Thesis pages are PDF pages from DEGTYAR-070 §6. D-numbers match DEGTYAR-070 §2.3.

| # | Issue (page) | Check / consequence | 0.7 ruling |
|---|---|---|---|
| D-1 | Masked softmax Eq. (2.2) pp. 38–40 finite `-1e9`, empty mask | All-zero mask: f32 uniform `0.25` each vs f64 original logits `[0.2553,0.1548,0.3809,0.2090]`; precision-dependent; large logits defeat finite shift | Explicit mask; empty -> `None`; no finite shift; negative test freezes the defect; §3.3 Prop C |
| D-2 | Eq. (3.1) self-loop not excluded | `cos(i,i)=1`; self-neighbour could copy own missing modality | Explicit `i != j`; tests |
| D-3 | Missing neighbour modality in Eq. (3.2)–(3.3) pp. 50–56, 65 % code p. 64 | `e_{n,m}` undefined; original sums all neighbours | Per-modality neighbour mask + alpha renormalisation; skip empty; tests |
| D-4 | Directed vs symmetric; top-k tie; edge weight | Eq. (3.1) directed `top-k(i)`; Louvain undirected; no tie/weight rule | Directed top-k for enrichment; symmetric union mode explicit; deterministic tie `(cos_q16 desc, index asc)`; quantized weight |
| D-5 | Fixed `tau=0.6` not transferable (p. 49, Table 4.7 pp. 75–77) | Isotropic d=512 std 0.0442; HashNgram corpus max 0.6086/p99 0.4453; tau 0.6 -> 1 edge/58 isolated | Per-space calibration (§3.4); no 0.6 default; fail closed uncalibrated |
| D-6 | Thm 2 p. 45 NN-flip conclusion | Markov bound valid for mean/tail; NN flip discontinuous at ties (candidates +0.20/−0.21 rad flip at query rotation −0.005 rad, cosine-distance change ~1.25e-5) | Do not claim runtime NN stability from `L_mask`; eval reference only |
| D-7 | Thm 3 pp. 54–56 not strict; Eq. (3.2) applies `W_m` to full target `u_v`; LayerNorm/GELU is nonlinear | Author admits pp. 55–56 | Closed-form `W_m=I` special case labelled; learned matrices only 0.8 weight packs on fixtures |
| D-8 | Thm 4 pp. 56–58 unspecified `g`, `g(0)=0` | Nearly vacuous numeric bound; conditional MI hard | Design principle only; measure ablations, no recovery promise |
| D-9 | Thm 5 p. 58 isotropic concentration | Correct for independent isotropic directions; real embeddings anisotropic/positive-biased | Calibrate tau; never infer from dimension |
| D-10 | Parameter counts vs architecture | Projection `512*(1024+1024+768+1024) + 4*512 + 4*(512*2)` = 1,972,224 (~1.97M; native dims summed 3840, not 4x1024), claimed ~2.1M; attention `4*(512^2+512) + 4*1024 + 4*beta` = 1,054,720 + 4*beta (~1.05M; DEGTYAR-070 prints 1,054,728), claimed ~1.3M | Record mismatch in ADR/tests; reproduce exact table before claiming model parity; 0.7 uses no learned counts |
| D-11 | `L_mask` edge cases | Empty/all-masked undefined; collapse to one direction gives 0; scales differ | Reference handles empty mask/collapse guard; no runtime loss |
| D-12 | Loss weights and weak components | 1.0/0.5/0.3 empirical; Table 4.12 p. 85 all variants within ±0.005; `L_mask` -0.019; beta near uniform | Keep in offline reference/calibration; no overclaim; versioned weights if ever trained |
| D-13 | Evaluation protocol gaps | Text-drop neighbours selected by full embedding incl. dropped modality (p. 95); same-branch exclusion/test graph unclear; CSO labels; no hardware/latency/code URL/model licences | Treat reported numbers as arXiv-CS claims, not gorca targets; own strict protocols/fixtures; no licence/size assumptions |
| D-14 | Baselines/generality | No SMIL/ShaSpec/M3Care/MMGCN/GPT-4o/Malitesta comparison (p. 95); one text-centric English dataset; 65 % code; no user study | Run gorca fixtures/ablations; model-free baseline; no effect-size transfer |
| D-15 | Hierarchy reproducibility | Louvain version/seed/order, SOM 5x5 input/init/epochs unspecified; profile vs content map conflated (DISS-060 §1.7 too) | Structural section grouping only in 0.7c; deterministic Louvain only 0.8e; SOM/MapSurface gated PM-11 |

Also flagged: semantic model encoders (Table 2.1 p. 33) are GB-scale with unverified licences and
no sizes/latency; 0.7 uses hashed deterministic encoders and 0.8 requires an explicit owner gate
(§10). The thesis's "accessibility graph" (Def. 1 p. 27) is called the content similarity graph
in gorca; Nekrasov's is the presentation field/UI graph; docs must not call both the same thing.

### 3.11 Complexity, memory and algorithmic bounds

| Operation | Cost | Placement / bound |
|---|---|---|
| View encode Text/Code | O(chars+tokens), 4096-scalar cap | worker; existing 7.55 µs p99 reference; new Layout O(1) |
| Masked fusion of one node | O(448 active dims) f64/f32 | on demand; materialize query only |
| Fused lazy kNN | O(U * D_active) per query; worst 10k x 512 = 5.1M MAC (~1–3 ms target; 100k ~10–15 ms estimate) | worker query, 50 ms deadline; existing text scan 0.818/6.070 ms p99 reference |
| Full all-pairs content graph | O(U^2 * D) time, O(U*U) pair scores: 10k/D=256 ≈ 25.6 GFLOP, ~200 MB f32; 50k ≈ 640 GFLOP, ~5 GB (DEGTYAR-070 §2.3) | fixture/offline/eval only, cancellation; never runtime related build |
| Enrichment | O(k * D) per query, k <= kmax | worker query; trivial; provenance |
| Semantic alternative | O(U * D) scan + O(deg^2) UI BFS | worker explicit job; 250 ms deadline, target <=50 ms warm |
| Content store memory | ~2.1 KB/node for 4 unique views: ~21 MB/10k, ~105 MB/50k | shares 96 MiB logical `FeatureStore`; partial disclosure at cap |
| Field overlay | unchanged O(n+e), 0.656/6.057 ms p99 10k/100k | untouched; 32 MiB field cache |
| Evaluation metrics/loss/label leak | offline fixtures | Python/Rust tests only; not runtime |

No scope-wide fused vector index (D=512 would be ~2112 B/key: 10k ~21 MB, 50k ~106 MB, on top of
view store) is created. Fused cosine uses the block formula from stored per-view vectors; a small
per-query cache and the semantic-alt side table live under a <=16 MiB content overlay cap
(measured against the 96 MiB store's logical accounting; physical RSS reported separately as in
0.6). If profiling later shows a stored fused index is needed for a measured budget, it requires
an ADR/budget revision, not a silent allocation.

### 3.12 Validation plan for the mathematics

- **Goldens:** Q16 thresholds `0.25/0.30/0.40/0.50/0.60 -> 16384/19661/26214/32768/39321`; block
  fusion weights/norms for exhaustive small masks; single-view identity; fused-cosine block
  formula vs materialized `cosine(q_i,q_j)` within f32 contract; empty mask `None`; all-zero
  negative f32/f64 softmax demonstration; enrichment identity when `beta=0`/no neighbours and
  provenance mask; graph self-exclusion/tie/threshold boundary (`cos_q16 == tau` included);
  semantic-alt ordering/kind/target-covered invariants; IR/loss hand-computed cases.
- **Properties (exhaustive small domains + deterministic generators):** all 32 masks; priors
  positive; `sum w=1` (f64 exact within tolerance); `cos(q_i,q_j) in [-1,1]`;
  `cos_q16` monotone in cosine; `psi`/`phi`/field goldens unchanged; enrichment bounds and
  determinism; cancellation at every check; graph edge count/degree invariants with `kmax`;
  duplicate key exclusion; no NaN/inf on hostile input; no `unwrap` in non-test code.
- **Negative/frozen tests:** Degtyar finite-shift all-zero behavior; printed Nekrasov Eq. (4)
  values (already frozen in ADR-0036); `tau=0.6` edge-count regression on 60-block corpus;
  uncalibrated space fail-closed; semantic-alt disabled returns exact 0.6; self-loop/missing
  modality/tie cases.
- **Reference:** `tools/research/representation/backend_reference.py` implements Eqs. (2.1)–(2.6),
  (3.1)–(3.3) with optional fixed matrices, explicit-mask fusion, threshold calibration, metrics,
  label-leak protocol and block-fusion goldens; emits `content_vectors.json` consumed by Rust
  tests. Existing `reference.py` for the presentation field stays unchanged.
- **Citations:** Eq. (2.1) p. 37; Eq. (2.2) pp. 38–40; Eq. (2.3) p. 40; Eq. (2.4) p. 41; Eq. (2.6)
  p. 46; Thm 1 p. 44; Thm 2 p. 45; Eq. (3.1) pp. 48–49; Eqs. (3.2)–(3.3) pp. 50–56; Thm 3
  pp. 54–56; Thm 4 pp. 56–58; Thm 5 p. 58; complexity pp. 59–60; hierarchy pp. 53–54, 60–62;
  dataset pp. 62–66; results/ablations pp. 69–86; limitations pp. 94–96; Nekrasov Eq. (4)-(5)
  pp. 38–39 (fixed by ADR-0036).

## 4. User-visible scope and configuration

### 4.1 Commands, choosers, wording and i18n

No new command names, no new modes, no new default bindings, no new `RuntimeGate`. Existing
commands keep their contexts `Focus | Browse | Review` and stable TOML names. Changes are gated
internally by effective flags; off behavior is byte-identical 0.6.

| Command | 0.7 behavior (flag on) | Off / boundary |
|---|---|---|
| `browse.related` | When `related && semantic_graph_eff`: opens chooser "Related here" (same title/category/filter/paging/JumpTo) using Related v2 (§3.6): multi-view fused/per-view/graph RRF, enrichment with `inferred_mask`, degraded-query support; disclosure notice when inferred views used; `partial` disclosure when truncated/store cap; labels live; Enter = `ChooserEffect::JumpTo`, destination spoken normally. No scores spoken. | Flag off or only `representation`/`related`: exact 0.6 v1 behavior. Empty query mask: "no related content". Cold builds use existing pending chooser/listener; failure "related unavailable". |
| `info.coverage` | First press unchanged. Second press unchanged plus, when `semantic_graph_eff`: if a warm content index exists, one localized line "content views: N text, N structure, N layout, N code" (counts of eligible nodes with each view; layout-only count if useful); if cold, requests the content build on the worker (800 ms deadline) and appends "content views not ready yet" (no late speech; next press shows counts). | Flag off: exact 0.6 output; failed content build appends "content views unavailable" (no silent counts); no automatic announcement. |
| `browse.coverage_alternative` | `Partial`: exact 0.6 `psi` alternative unchanged. `Uncovered` with `semantic_alt_eff`: lazy semantic alternative (§3.7); on hit `JumpTo` + distinct wording "similar covered content: ..." (`ContentSimilar`) or "nearby covered content: ..." (`StructuralRelated`) + destination's normal presentation; cold field "coverage not ready yet"; field warm/alt pending "semantic alternative not ready yet"; no candidate "no covered alternative". | Flag off or not `Uncovered`: exact 0.6 behavior including r1.1 Partial-only rule and "no covered alternative". |
| `browse.coverage_list` | Unchanged; coverage statuses remain frontend-only, no backend values alter categories. | unchanged |
| `browse.gist` | Still planned/reserved; `experimental.summaries` no effect in 0.7. | unchanged |

**0.7c grouped Related (optional within 0.7c).** When `related_v2_eff`, group chooser categories
by deterministic **structural section hierarchy** from the graph snapshot: nearest ancestor
heading/landmark/section (by `Child` edges and role) defines the section; categories in order
**Same section**, **Related sections**, **Other related**, empty categories omitted; if the scope
has no section-role structure, a single category "Related" is used. Labels resolve live; no
category stores content. No Louvain/SOM runtime in 0.7 (D-15; deferred to 0.8e after PM-11).
Category titles are catalog messages (en/ru); item details never include scores/ranks.

**i18n.** New catalog MsgIds (en/ru) for: inferred-view disclosure, content-view count line,
semantic alternative not-ready, "similar covered content", "nearby covered content", unknown
command/context bind diagnostics. No literal user-facing strings; `cargo xtask strings` clean.
No new `report.*` keys: all outputs are explicit command results (ADR-0035 §2.7), never ambient
announcements. The existing `Reason::Preview` / chooser presentation path is reused; no PresIr
version bump (if a new field kind is ever required it is append-only with a code/test; expected
none).

### 4.2 What is spoken and brailled; no automatic toggles

All new output is an explicit command result through the existing PresIr/render pipeline;
braille receives the same presentation when ready. Counts, status/role words, disclosure and
relation phrases only; **never** `phi`, `psi`, `M*`, weights, cosines, ranks, thresholds, vector
dimensions or model names. Inferred-content wording says "inferred"/"similar"/"nearby" and never
"described by"/"labelled by" or implies a description/fact. No ambient speech from late replies;
no speech/braille setting is enabled, disabled, muted, reformatted or reconfigured; alerts and
normal reading output are untouched.

### 4.3 Settings: schema 11 `[experimental]`

`SCHEMA = 11`; append two keys to `[experimental]`:

| Key | Type/default | Effective rule (0.7) | Classification / apply | Notes |
|---|---|---|---|---|
| `experimental.semantic_graph` | bool `false` | `representation && semantic_graph`; Related v2 also needs `related`; enables Layout/Code views, fusion, calibrated thresholds, lazy content index, enrichment, Related v2, grouped Related | Base, non-vendor, privacy=true, `Apply::Restart` | active 0.7b |
| `experimental.semantic_alternative` | bool `false` | `representation && semantic_graph && semantic_alternative`; enables separately scored `Uncovered` semantic alternative in `browse.coverage_alternative` | Base, non-vendor, privacy=true, `Apply::Restart` | reserved in 0.7b (accepted, no effect), active in 0.7c |

- **Safe mode:** all `[experimental]` effective values (existing four + new two) forced false;
  global file stays readable/editable; one info log line; no content worker/store/session key.
- **Migration 10→11:** stamp-only (`schema = 11`), comment-, unknown-key- and value-preserving
  (`migrate_10_to_11` appended to `MIGRATIONS`); add schema-10 fixture test; defaults false.
- **Config check:** existing warnings stay; add diagnostics (never startup failures) for
  `semantic_graph = true` without `representation`, and `semantic_alternative = true` without
  `semantic_graph` (or representation). `gorca config check` warns; startup succeeds.
- **Restart semantics:** all six `[experimental]` keys `Apply::Restart`; no live start/stop of
  workers or privacy epoch reset; `gorca ctl set` reports restart required.
- **No hidden env-only path**; owner preview uses the TOML keys. Docs: `docs/config-reference.md`
  schema 11 defaults/table, `docs/user-guide/representation.md` (new content-backend section),
  `docs/status.md`, `docs/plan/checklists/content-backend.md`, `CHANGELOG.md` in 0.7d.

### 4.4 Diagnostics and fixture content export

- **Counters** (existing `repr_*` counters style; counts/bytes/milliseconds only, no names, keys,
  vectors, text): extend with `repr_views_*` (text/struct/layout/code entry counts and bytes),
  `repr_content_builds/queries/failures`, `repr_enrich_queries`, `repr_enrich_inferred`,
  `repr_graph_edges` (fixture/offline graph-build counter; **0 in daemon runtime by design** —
  runtime is lazy kNN and never builds a scope-wide graph; export reports its own `counts.edges`),
  `repr_semantic_alt_queries/hits`,
  `repr_content_evictions`, `repr_content_safe_off`. `repr_keys_blocked` accounts for policy
  exclusions before key derivation for all views. No content in logs.
- **`gorca debug content-export`** (new fixture-only CLI; `gorca-daemon/src/content_export.rs`,
  parallel to `field_export.rs`):
  `gorca debug content-export --fixture PATH [--scope ...] [--format jsonl] [--out PATH]
  [--max-nodes N] [--state-dir DIR] [--include-eval]`. Reads the same fixture format as
  `graph-export`/`field-export`; builds the content views/graph in a short-lived process; writes
  deterministic byte-equal `gorca.content.v1` JSONL, no timestamps/text/names/keys/vectors:
  header `{kind:"content",schema:"gorca.content.v1",scope,revision,epoch,truncated,params:{views,
  encoders,fusion_version,fusion_prior_milli,similarity_version,tau_q16_per_space,kmax,directed,
  symmetric_mode,enrich_version,beta_milli,semantic_alt_version,content_dim},counts}`; nodes
  `{kind:"node",i,role,depth,redacted,view_mask,status,class,inferred_mask}`; edges
  `{kind:"edge",graph:"similarity",from,to,cos_q16,weight_milli,views_mask}` sorted
  `(from asc, to asc, views_mask asc)`; optional `--include-eval` adds a text-free metrics object
  on labelled fixtures only. `--out` file mode 600; without `--fixture` fails naming the flag;
  live-scope source remains an open item (same as field/graph export). Existing GV and
  `gorca.field.v1` exports untouched.
- **`explain`:** pure structured diagnostics in `gorca-content::explain` (view masks, normalized
  weights, top-k neighbours, threshold, enrichment `inferred_mask`, rank lists, calibrated
  params) for tests/tooling; no user-facing explain command in 0.7; never spoken.

### 4.5 Folded 0.6.x fixes

1. **`gorca ctl commands bind` context validation.** Today `plan_keymap_bind` in
   `crates/gorca-config/src/control.rs` checks only chord syntax/characters/conflict and
   `validate_bind` in `crates/gorca-daemon/src/control/wire.rs` calls it with an empty document;
   any syntactic command name is accepted, including unknown names and commands disallowed in
   the chosen context. Add a pure core validator
   `gorca_core::commands::validate_bind_target(cmd, ctx) -> Result<(), BindTargetError>`
   resolving core `CommandTable` plus `ExtCommands::installed()` and checking
   `spec.contexts.allows(ctx)`; errors `UnknownCommand`, `ContextNotAllowed`. Daemon `CommandsIface::bind` calls it before
   saving; refusal returns a localized diagnostic and leaves `gorca.toml` unchanged. Unknown
   commands are refused (typos fail fast); extension commands are checked if installed and
   resolved by the same table, otherwise fail closed as unknown (documented). Planned commands
   remain bindable as today (only unknown/context are new refusals). Add tests in core/daemon for
   `("global","gorca+alt+c","info.coverage")` -> context refusal, `("focus",... )` -> accepted,
   unknown command -> refusal, `browse.related` in `chooser` -> refusal, extension contexts.
2. **User-guide example.** In `docs/user-guide/representation.md:46`, replace
   `gorca ctl commands bind global "gorca+alt+c" info.coverage` with a valid context, e.g.
   `gorca ctl commands bind focus "gorca+alt+c" info.coverage`, and state that the chosen
   context must allow the command (preview commands are Focus/Browse/Review; `global` binding is
   rejected). Keep the surrounding note that non-gorca chords are grabbed only while the gate is
   open and gorca chords are swallowed while off.

## 5. Architecture

### 5.1 Crates, modules, dependencies and xtask rules

| Crate/module | Kind | Contents for 0.7 | Dependencies / rules |
|---|---|---|---|
| `crates/gorca-content` (new, 0.7a) | neutral, tokio-free, pure | `View`, `ViewMask`, `ViewSet`, block layout constants; `FuseParams` (`fusion.v1`), weight normalization, `fuse`, `fused_cos_q16`, `mask_ceiling`/`effective_tau_q16`; `cos_q16`; `SimilarityParams` (`similarity.v2`), `ContentGraph`/`ContentEdge` builder (self-exclusion, top-k, modes, cancellation, mask-adjusted fused threshold); `EnrichParams` (`enrich.v1`), `enrich`; `SemanticAltParams` (`semantic_alt.v1`), `semantic_alternative` helper; `channels.v1` crosswalk; `eval` (IR metrics, loss references, label-leak protocol); deterministic `gorca.content.v1` export; `explain` structs. No tokio/transport/connector/doc/graph/represent types, no I/O, no floats in integer/Q16 rules, no `unwrap`. | `gorca-vector`, `smallvec` only. Added to `NEUTRAL` (rule 1), `TOKIO_FREE` (rule 4); rule 15 allowlist entry `("gorca-content", &["gorca-vector","smallvec"])` (extend rule 15; no new rule number needed). No HTTP/TLS/ort/pixel deps (rules 10/11 unchanged). |
| `crates/gorca-vector` | neutral, tokio-free | Keep `ExactF32`, `cosine`, `unit_arc`, `knn_cancelled`; optionally add a small `cos_q16_from_f32` helper or leave Q16 in `gorca-content` (chosen: Q16 in `gorca-content` to keep vector crate unchanged except tests if needed). | unchanged |
| `crates/gorca-features` | neutral, tokio-free | Append `Modality::{Layout,Code,Ocr}` + tags; append `EncoderKind::{HashLayout,HashCode}` and `HASH_LAYOUT`/`HASH_CODE`; `LayoutFeatures`; `layout_tokens`, `code_tokens`, `encode_layout`, `encode_code`; extended `Candidate` with `bounds` and optional `code` text; new `encode_views` multi-view pipeline (policy-level exclusions exclude all views; empty Text does not drop Struct/Layout; Ocr reserved); existing text/struct encoders, keys, store and goldens unchanged; `EncoderId` support/modality mapping extended; canary tests. No new external dependency. | existing `gorca-model`, `gorca-vector`, `smallvec`, `sha2`, `unicode-normalization`, `thiserror`; rule 15 allowlist unchanged |
| `crates/gorca-core/src/representation/` | core module | Wire `gorca-content`/`gorca-features` new views; multi-view Related v2 index/build/query/rank; lazy fused kNN; enrichment; disclosure/explain/counters; semantic-alt side cache/job (0.7c); grouped sections (0.7c); adapters for `LayoutFeatures`/`code` text/eligibility; extend `RepresentationRuntime` effective flags; reuse worker/deadlines/cancellation/epoch/LRU; keep 0.6 field/related v1 paths intact when flags off. | core already depends on represent/vector/features/graph; add `gorca-content`; no connector types |
| `crates/gorca-core/src/chooser/sources/` | additive | `related.rs` v2 ranking/disclosure/categories; `coverage.rs` only for view counts/semantic-alt wording if needed; `ChooserEffect::JumpTo` unchanged; `TAG_REPRESENT` unchanged. | existing |
| `crates/gorca-core/src/commands/`, `gorca-config`, `gorca-daemon` | additive + schema 11 | Bind validation helper (0.7e); schema 11 keys/migration/safe-off/config-check; runtime flag wiring; counters; `content_export.rs` CLI; no new commands/gates/bindings; `commands_list` unchanged (optionally context info not required). | existing |
| `gorca-i18n` | additive | New en/ru strings for disclosure, view counts, semantic-alt wording/boundaries, bind refusals; no literal strings. | existing |
| `crates/gorca-testkit`, `tests/`, `gorca-bench`, `docs/` | gates/evidence | New fixtures (`content_backend/`, `related_quality_multiview.json`), extended canary corpus; Python `backend_reference.py`; private-session tests; benches; docs/checklist/evidence. | existing |

**No changes:** `gorca-represent` (field math, `NodeField` 16 B, `field.v1`, goldens), `gorca-fuse`,
`gorca-fact-api`, `gorca-graph` types/export/types/size, connectors, WIT/plugins, ADR-0002
sidecar (not created), `gorca-doc`/`gorca-mirror` APIs (surface data only through existing
`ScopeSource` and adapters; minimal read-only accessors may be added only where tests require
and with no type changes). `gorca-core` may depend on `gorca-content`; no connector namespace in
any content/feature crate.

### 5.2 Data structures and interface sketches

```rust
// gorca-content (pure, no runtime/connector types)
pub enum View { Text = 0, Struct = 1, Layout = 2, Code = 3, Ocr = 4 } // 5-bit ViewMask
pub const VIEW_COUNT: usize = 5;
pub const COMMON_DIM: usize = 512;
pub const BLOCK: [(usize, usize); 5] = [(0,256),(256,64),(320,64),(384,64),(448,64)];
pub struct ViewSet { pub mask: u8, pub v: [Option<Arc<[f32]>>; 5] } // unit vectors, dims match
pub struct FuseParams { pub version: &'static str /* "fusion.v1" */, pub prior_milli: [u16; 5] }
pub fn weights(v: &ViewSet, p: &FuseParams) -> Option<[f64; 5]>;
pub fn fuse(v: &ViewSet, p: &FuseParams) -> Option<Arc<[f32]>>; // D=512, unit, None if empty
pub fn cos_q16(a: &[f32], b: &[f32]) -> u16;
pub fn fused_cos_q16(a: &ViewSet, b: &ViewSet, p: &FuseParams) -> u16;
pub fn mask_ceiling(a: u8, b: u8, p: &FuseParams) -> Option<f64>; // §3.4.1
pub fn effective_tau_q16(tau_base: u16, a: u8, b: u8, p: &FuseParams) -> Option<u16>;
pub struct SimilarityParams { pub version: &'static str /* "similarity.v2" */,
    pub space: SpaceId, pub tau_q16: u16, pub kmax: u16,
    pub mode: SymMode /* Directed | SymUnion | MutualTopK */ }
pub struct ContentEdge { pub from: u32, pub to: u32, pub cos_q16: u16,
    pub weight_milli: u16, pub views_mask: u8 }
pub struct ContentGraph { pub edges: Arc<[ContentEdge]>, /* CSR or sorted list */ }
pub fn build_content_graph(views: &[Option<ViewSet>], p: &SimilarityParams,
    dup_keys: &dyn Fn(usize, usize) -> bool, cancel: &dyn Fn() -> bool) -> Option<ContentGraph>;
pub fn knn_fused(q: &ViewSet, candidates: &[Option<ViewSet>], k: usize,
    tau_base_q16: u16, p: &FuseParams, cancel: &dyn Fn() -> bool)
    -> Option<SmallVec<[(u32, u16); 16]>>; // threshold via effective_tau_q16 (§3.4.1)
pub struct EnrichParams { pub version: &'static str /* "enrich.v1" */,
    pub beta_milli: [u16; 5], pub max_hops: u8 /* 1 */ }
pub struct Enriched { pub vector: Arc<[f32]>, pub inferred_mask: u8 }
pub fn enrich(q: &ViewSet, neighbours: &[(u32, &ViewSet, u16)], p: &EnrichParams) -> Option<Enriched>;
pub struct SemanticAltParams { pub version: &'static str, pub max_content_hops: u8 /* 1 */,
    pub max_ui_hops: u8 /* 2 */, pub tau_q16: u16 }
pub enum SemanticAltKind { ContentSimilar, StructuralRelated }
pub struct SemanticAlt { pub target: u32, pub kind: SemanticAltKind, pub hops: u8,
    pub score_q16: u16, pub inferred_mask: u8 }
// eval: ir metrics, loss_mask/loss_con/loss_cls, label_leak; export: gorca.content.v1
```

`gorca-features` additions: `LayoutFeatures { role: u16, flags: u16, depth: u8, children: u16,
bounds: Option<[i16; 4]> }`; `Candidate` adds `bounds` and `code: Option<&'a str>`;
`encode_views(...) -> ViewsOutcome::{ Views { text/none, struct, layout, code masks }, Excluded(Exclusion), Failed(EncodeError) }`.
Core adapters fill `code` only for roles Code/Math with X-11/editable-cleaned text; Layout from
`NodeFeatures` only. `RelatedIndex` v2 adds per-node `ViewSlot { text, structure, layout, code:
Option<u32> }`, per-view key/slot tables, four `ExactF32` indices, and `ContentParamsVersion`;
existing v1 index/types stay for flag-off code (or v2 is a new type used only when active; v1
path must remain byte-identical).

### 5.3 Worker model, deadlines, backpressure, cancellation and failure modes

**Reuse the single supervised representation worker** (`crates/gorca-core/src/representation`),
same bounded queue (`REPR_REQUEST_QUEUE = 16`), latest-wins per scope for builds, job
generation, absolute deadline fixed at enqueue, cancellation checked every 128–256 nodes/items
and per view/block, epoch/revision/revocation stale-drop, `catch_unwind` boundary and outer
supervisor restart. Reader never builds views/indexes/graphs; it reads immutable `Arc` snapshots
and slices precomputed lists. New job kinds: `ContentBuild` (multi-view related index, optional
rank of current), `ContentQuery` (lazy fused kNN + enrichment + ranking on warm index),
`SemanticAlternative` (0.7c explicit job keyed by field/content params + node). Field job and
0.6 Related v1 job behavior unchanged when flags off/only representation.

**Deadlines (absolute):**

| Job | Deadline | Target / behavior |
|---|---|---|
| Field build | 250 ms (unchanged, ADR-0036) | unchanged numbers; no content work in it |
| Related v2 build (`ContentBuild`) | **800 ms** bulk (same as 0.6) | cold 2k target <=150 ms p95 (0.6 65.7 ms + Layout/Code); cold 10k target <=800 ms p95; larger scopes may fail closed "related unavailable" (as 0.6 30k–50k) and are documented; store cap -> partial disclosure, no silent truncation |
| Related/content query (`ContentQuery`) | 50 ms interactive | warm target <=30 ms p99; fused scan target 10k <=3 ms / 100k <=20 ms p99 quiet host (0.6 text scan 0.818/6.070 ms; record load) |
| Semantic alternative (`SemanticAlternative`) | 250 ms interactive | warm target <=50 ms p99; cold/pending answers "semantic alternative not ready yet" and warms; no late speech |
| Full content graph | not a runtime job | fixture/offline/eval only under cancellation; 10k/D=256 ~25.6 GFLOP/~200 MB pair scores; never in related build |
| Summary/gist | unchanged (planned) | not in 0.7 |

**Backpressure/cancellation:** queue full -> typed `Busy/Unavailable` failure (command boundary
"related unavailable"/"coverage unavailable"); newest request for a scope replaces pending
(latest-wins); duplicate queries coalesce by `(scope, revision, epoch, node, params_version)`
(one pending + one result); stale replies by job/epoch/revision dropped; revocation/privacy
epoch bump cancels pending and clears content store, per-view indices, semantic-alt side cache
and grouped data immediately; scope close/app gone/doc close drops entries; worker stall/panic
fails by deadline +5 ms grace (READER_DEADLINE_GRACE) and supervisor restarts worker; no core
stall, no missed focus/alerts; no automatic retry speech. Reader occupancy/hot path untouched.

**Failure modes.**

| Failure | Behavior |
|---|---|
| Flag off / safe mode | No content worker state, no store/view/index/key/session-key allocation, no cache; commands behave 0.6 (semantic flags off); `repr_content_safe_off` |
| `semantic_graph` off, representation on | Exact 0.6 field/coverage/related v1; no Layout/Code encoding; no content overlay |
| Uncalibrated similarity space | Graph/enrichment fail closed (no edges/inferred views, typed reason); related ranking still works by cosine; no guessed threshold |
| Query empty view mask / ineligible | "no related content"; no key/vector/enrich; no panic |
| No neighbours / beta=0 | Enrichment identity `q_v`; `inferred_mask=0`; no disclosure |
| No related candidates | Chooser does not open / "no related content"; boundary |
| Store cap/truncated snapshot | `partial=true`; "related index partial"; no entry exceeds 96 MiB logical cap |
| Worker slow/hung/killed | Fails at deadline +5 ms; typed failure; core unaffected; worker restart; next explicit command retries |
| Stale revision/epoch/revocation | Pending cancelled, reply dropped, content/semantic-alt entries cleared; no stale result |
| No semantic alternative / target disappeared/secret | "no covered alternative"/refusal at activation; no jump; no secret exposure |
| Config dependent key set alone | Warning diagnostic; effective off; startup succeeds |

**Invariants.** CB-I1 backend never alters `phi/psi/status/field.v1/facts` (truth separation);
CB-I2 explicit masks, renormalised fusion weights, empty -> `None`, no finite shift; CB-I3
deterministic integer/Q16 rules and fixed-order f32 contract, no time/random/thread-order
dependence; CB-I4 flags off/0.6-only => byte-identical 0.6 behavior/goldens; CB-I5 privacy
fail-closed before key, Layout text-free, RAM only, no logs/vectors/text in exports, immediate
revocation; CB-I6 off hot path with deadlines/cancellation/stale-drop and isolated failures;
CB-I7 no runtime full all-pairs graph, bounded store/overlay, no artificial node caps (deadlines,
abort, disclosure); CB-I8 inferred views are ranking/suggestion provenance only, never facts,
descriptions or status; CB-I9 field/GV fixtures and 2601 B untouched; schema 11 one bump; no new
default bindings; no automatic speech/braille.

### 5.4 Privacy fail-closed and data handling

- **Eligibility before key (PR-1):** existing `DefaultPrivacyPolicy`/X-1..X-11 exclusions run
  before any normalisation/hash/key for Text, Struct, Layout and Code. Password roles and
  descendants (including name), editable content (X-3; name/description only where allowed),
  sensitive apps, private/incognito windows, system secret prompts, terminal content (X-7 off),
  X-11 obvious-secret lines, and redacted/unknown nodes produce no key, no vector and no view.
  Policy-level exclusions exclude all views; an empty text field only drops the Text bit.
- **Layout view privacy:** text-free tokens (role, selected flags, depth/children buckets, coarse
  bounds shape/size) from `NodeFeatures`; no names, descriptions, text lengths, hashes,
  app_class, raw coordinates or pixels; no text canary can appear in a Layout vector. Tests
  prove Layout vectors are invariant under name/text changes and canaries never reach Layout.
- **Vectors = input privacy class (PR-2):** Layout/Code/Text/Struct vectors live only in RAM in
  the same `FeatureStore`; session key from `/dev/urandom` at process start, zeroised on drop
  (same 0.6 Q-3 HMAC-SHA-256; `blake3` not added); no persistence, files, sockets, models,
  network; no logs of text/keys/vectors; diagnostics counts/bytes/ms only; `Debug` prints counts.
- **Revocation/invalidations:** scope close, app Gone, doc close, private-window/sensitive change,
  masking/revocation epoch bump, safe mode/restart drop views, per-view indices, semantic-alt
  side cache and grouped lists immediately; canary tests assert zero residual; no stale inference.
- **Exports:** `gorca debug content-export` is fixture-only, text/key/vector-free, mode 600,
  explicit `--out`; existing field export remains fixture-only; no live export in 0.7.
- **Inferred content:** `inferred_mask`, `kind=ContentSimilar/StructuralRelated` and disclosure
  are the provenance; inferred vectors are ephemeral per query/result, never written to base
  store/`NodeFeatures`/`SemEntry`/facts, never persisted, never spoken as relation/description.
- **0.8 sidecar (not 0.7):** any model would remain a separate local sidecar per ADR-0002
  (privacy policy before call, stateless, no network, explicit user-invoked model fetch with
  sha256, deadlines/cancel, hash fallback); requires owner approval (§10).

### 5.5 Runtime/memory budgets and hot-path non-interference

| Budget | 0.6 current | 0.7 design |
|---|---|---|
| Field cache | 32 MiB LRU | unchanged |
| Feature store | 96 MiB logical (`DEFAULT_STORE_BUDGET`); measured RSS/VmHWM ~124.3–124.5 MiB at cap, glibc retention ~124.5 MiB | unchanged cap; 4-view unique nodes ~2.1 KB/node (~21 MB/10k, ~105 MB/50k); cap/partial disclosure; no second store |
| Content overlay | n/a | <=16 MiB for query/top-k/semantic-alt side caches; flag off 0; measured RSS/VmHWM reported separately, not conflated with logical bytes |
| Field snapshot | 0.6 bytes • 0.5 MB/10k, 4.8 MB/100k | unchanged |
| Key→speech | p99 <15 ms; Δp99 +0.0257 ms measured | unchanged; target Δp99 <=0.2 ms, ceiling <=0.5 ms; all content work on cpu/worker pool idle priority |
| Related scan | 10k/100k 0.818/6.070 ms p99; 100k 14.948 ms under load | v1 unchanged; v2 fused 10k/100k targets <=3/<=20 ms p99 quiet host; record loaded runs alongside |
| Related build | cold 2k p95 65.7 ms; 30k–50k fail 800 ms | v2 cold 2k <=150 ms p95, cold 10k <=800 ms p95 target; deadline unchanged 800 ms; oversized fail closed |
| Query | warm 0.432 ms p99 | warm <=30 ms p99; semantic alt warm <=50 ms p99 |
| Fault | 100% by deadline+5 ms (in-process); external process SIGSTOP not externally measured | same + explicit worker stall/panic/kill tests; 100% by deadline+5 ms |

No `unwrap()` in non-test code; no blocking IPC/files/sockets in content crate; no connector
types in core/neutral content path; no hidden allocation on flag-off.

## 6. Alternatives considered

| Alternative | Why rejected |
|---|---|
| Wait for learned encoders/model sidecar before any 0.7 backend work (Option 2/3) | Owner chose Option 1; models are GB-scale with unverified licences/sizes, no thesis weights/code/raw data; deterministic math/views/graph/enrichment/evaluation deliver real value now and de-risk 0.8. |
| Train or fine-tune Degtyar projections/attention in 0.7 / on user data | Violates privacy, no labelled gorca corpus, no runtime training, model assets unavailable; only offline reference/losses tests in 0.7. |
| Treat masked fusion weights or fused cosine as coverage; merge with `phi` | Recreates fixed-denominator Eq. (4) defect; weights sum to 1 regardless of missing views (Prop A); breaks `psi`/status; truth must stay separate. |
| One unified graph merging UI edges (`EdgeKind`, `psi`) and content similarity edges (`cos`) | Different semantics/owners/provenance; UI edges carry relation kinds/weights/`psi`; content edges are derived ranking evidence; merging would make `psi` depend on unverified vectors. |
| Copy thesis `tau=0.6`, `kmax=50` | Measured 1 edge/58 isolated on 0.6 HashNgram corpus; thresholds are space-specific; 50 neighbours expensive; calibrate per space and cap degree. |
| Scope-wide fused `ExactF32` index / store fused vectors | 512-d f32 ~2112 B/key (~21 MB/10k, ~106 MB/50k) on top of view store; exceeds budget with 96 MiB store; block formula computes fused cosine on demand with no extra storage. |
| Build all-pairs content graph in runtime | 25.6 GFLOP/200 MB at 10k/D=256, 640 GFLOP/5 GB at 50k; cannot meet 800 ms/250 ms deadlines; runtime uses lazy kNN/enrichment; graph only fixture/offline. |
| Adaptive relative-margin / top-k threshold in 0.7 | Harder to explain/deterministic across scope sizes; absolute per-space calibrated `tau` with golden density first; revisit with evidence in 0.8. |
| Separate per-view enable flags (`experimental.views.*`) | Combinatorial masks/thresholds/tests and calibration burden; one `semantic_graph` with a versioned view set; separate `semantic_alternative` only for the distinct Uncovered contract. |
| New commands `browse.related_v2` / `browse.semantic_alternative` or new mode | Discoverability/context/keymap churn; existing commands upgraded in place with gated behavior; no new mode/gate/default binding. |
| Change `gorca-represent` `NodeField`/field export for backend fields | Freezes 16 B layout/goldens/export; side cache in core/content keeps field crate untouched; semantic alt separate struct only. |
| Crate name `gorca-backend` | Conflicts with connector/speech/braille "backend" terminology in gorca; `gorca-content` names the content backend layer precisely. |
| Content semantic alternative with 2 content hops via runtime graph / multi-scans | Requires prebuilt graph or k extra scans and nondeterminism by scope; 0.7 content 1-hop + UI structural <=2 hops is bounded/deterministic; 2-hop content deferred to 0.8 with hierarchy/eval. |
| Louvain/SOM grouping in 0.7c | Algorithm parameters/seed/init unspecified in thesis (D-15); structural section hierarchy is deterministic/cheap; Louvain 0.8e, SOM/MapSurface gated PM-11. |
| Learned `W_m`/`a_m`/softmax logits in 0.7 | No weights/code available; explicit-mask weight-pack hook prepared for 0.8; closed-form `W_m=I` cosine enrichment validated now. |
| BLAKE3 hash crate addition | Q-3 resolution in 0.6 uses HMAC-SHA-256 via existing `sha2`; session-only keys make it contract-equivalent; no new supply-chain dependency. |
| Q8 vector quantisation / per-mille weight rounding | ADR-0002 VI-3/VI-4 f32 `ExactF32` contract and 0.6 goldens; integer rules stay on metadata/Q16, not vector payload; avoids recall loss and golden drift. |
| Reuse Text vector as Code view alias | Loses operator/symbol structure; dedicated symbol-preserving Code D=64 with same eligibility; text view stays untouched. |
| Bake-off | No contested architecture: truth separation and corrected fusion are proved; threshold/weights are calibration measurements; 0.8 models need owner licence/asset decisions, not a 0.7 bake-off. |

## 7. Consequences

**Positive.** 0.7 adds Degtyar's reusable backend math without touching the verified frontend
truth layer: deterministic full-mask views/fusion, calibrated content similarity, bounded
enrichment and asymmetric degraded-query ranking, a separate honest Uncovered suggestion, full
offline evaluation incl. label-leak and loss references, and a validated 0.8 weight-pack/sidecar
seam. Everything is local, model-free, RAM-only, off by default, restart-scoped, with an exact
0.6 fallback and fixture-only exports. Existing text/structure keys/goldens, `psi`/`phi`, GV
2601 B and `gorca.field.v1` remain byte-identical.

**Costs/risks.** New encoding/storage paths add ~2× view memory and build time; 50k 4-view scopes
can hit the 96 MiB cap and partial-disclose; cold 30k+ builds still fail the 800 ms deadline.
Thresholds and fusion/beta priors are calibrated heuristics and can misclassify/similarity-miss;
hash vectors remain lexical/cross-language weak (0.6 ru P@5 0.5733, cross-language mean 0.0026),
so fused/enriched gains may be modest; no semantic improvement is promised without model sidecar.
Layout buckets are coarse heuristics; Code view covers only Code/Math roles. Inferred views and
semantic alternatives carry a risk of user over-trust: mitigated by separate kind/disclosure/
wording, never as relation/description/fact, never altering status, and off by default. New
content overlay and RSS must be measured; canary/audit load is real. Schema 11/config/checkbox
surface grows; docs/tests must keep off behavior exact. Folded bind fix changes previously
silent acceptance of invalid bindings (intentional; may reject some previously saved configs at
ctl-bind time, not startup).

## 8. Slices for 0.7.0

### 8.1 Slice table

| Slice | Content | Crates/files (disjoint ownership) | Agents | Depends | Exit criteria |
|---|---|---|---|---|---|
| **0.7a** — Pure backend math, views, reference | New `gorca-content` (views/fusion/graph/enrich/semantic-alt helper/eval/export/explain); `gorca-features` Layout/Code/Ocr views/encoders/tags + multi-view pipeline (existing text/struct unchanged); workspace/Cargo.lock entry; xtask NEUTRAL/TOKIO_FREE/rule 15; Python `tools/research/representation/backend_reference.py` + content goldens; property/negative tests; fixed-threshold calibration harness | `crates/gorca-content/**`, `crates/gorca-features/src/**`, `tools/research/representation/backend_reference.py`, `tools/research/representation/content_vectors.json`, workspace `Cargo.toml`/`Cargo.lock`, `xtask/src/deps.rs`; test fixtures in `crates/gorca-testkit/fixtures/content_backend/` and `related_quality_multiview.json` (test-engineer after API freeze; disjoint) | rust-engineer (crates), python-engineer (reference, disjoint), test-engineer (fixtures after API freeze) | — | `cargo test -p gorca-content -p gorca-features`; all §3.12 goldens/negative tests; Python matches goldens within documented contract; empty-mask/self-loop/missing-neighbour/tie negatives; no `unwrap`; no runtime behavior change; `gorca.content.v1` library bytes deterministic; xtask deps clean; existing 0.6 feature/field goldens unchanged |
| **0.7b** — Live multi-view pipeline, Related v2, schema 11 | Core `representation` multi-view index/build/query, lazy fused kNN, enrichment, RRF v2, disclosure, counters; `browse.related` v2; `info.coverage` ×2 content-view counts (warm or request build); schema 11 `semantic_graph` + reserved `semantic_alternative` (Base/privacy/restart/safe-off/config check/migration 10→11); daemon wiring; fixture-only `gorca debug content-export`; i18n; private-session/chooser tests; canary extension; benches; quality/calibration measurements | `crates/gorca-core/src/representation/**`, `crates/gorca-core/src/chooser/sources/related.rs`, `crates/gorca-core/src/chooser/sources/coverage.rs` (counts only if needed), `crates/gorca-config/**`, `crates/gorca-daemon/src/{lib.rs,content_export.rs,control/mod.rs,…}`, `crates/gorca-i18n/**`, `crates/gorca-bench/**`, `tests/**`, `crates/gorca-testkit/**` | rust-engineer (core/config/daemon/i18n); test-engineer (fixtures/canary/private session); perf-engineer (benches/latency/RSS/quality) | 0.7a | Flags on in private session: Related v2 lists textless/partial/illustrated/code blocks via available views, enrichment discloses inferred views, warm query <=30 ms p99, cold 2k <=150 ms p95, build deadline 800 ms; calibration report freezes `similarity.v2` thresholds/kmax (mask-adjusted fused predicate) and `related.v2`/fusion/enrich params; flag off/representation-only transcripts and counters byte-identical 0.6; safe mode off; schema 10→11 preserves comments; canary zero; CB gates (§9) pass; user-visible minimum 0.7a+0.7b |
| **0.7c** — Semantic alternative for `Uncovered` + grouped Related (stretch) | Core semantic-alt job/side cache/command branch (ContentSimilar + StructuralRelated; wording; no `psi`/field change); grouped Related categories via structural section hierarchy; explain/diagnostics; tests/canaries/bench | `crates/gorca-core/src/representation/**` (semantic-alt/section modules), `crates/gorca-core/src/chooser/sources/{coverage,related}.rs`, `crates/gorca-i18n/**`, `tests/**`, `crates/gorca-bench/**`; no `gorca-represent` edits | rust-engineer (core/UI/i18n); test-engineer (private session/canary); perf-engineer (latency) | 0.7b | `semantic_alternative` activates; ψ/goldens/0.6 off behavior exact; flag-on Uncovered gets only Covered non-redacted targets, ContentSimilar 1-hop or StructuralRelated <=2 UI hops, distinct wording; no secret/removed target; grouped categories deterministic structural; warm semantic alt <=50 ms p99; CB-8/CB-9 pass |
| **0.7e** — Folded 0.6.x bind fix (can run before/parallel 0.7b) | Command/context bind validation in core (`validate_bind_target` using table + installed extension commands) and daemon control Bind; refusal diagnostics; unit/daemon tests; no config mutation on refusal; docs example fix deferred to 0.7d | `crates/gorca-core/src/commands/{spec.rs,mod.rs,tests.rs}`, `crates/gorca-daemon/src/control/wire.rs`, `crates/gorca-config/src/control.rs` (if refusal/diag mapping), tests; disjoint from 0.7b files | rust-engineer; test-engineer (tests) | — | `gorca ctl commands bind global ... info.coverage` refused with localized diag, file unchanged; `focus` accepted; unknown/chooser-incompatible/extension-context cases tested; existing bind tests updated; docs fix in 0.7d |
| **0.7d** — Docs, evidence, acceptance | Evidence reports (math goldens/Python agreement, calibration, private session, canary, perf/RAM, quality/ablations, bind fix), user guide representation update (incl. corrected example), config reference schema 11, status row, checklist content-backend, decisions/release notes; confirm preview off by default; ADR status update after review | `docs/**`, `CHANGELOG.md` | tech-writer + test/perf engineers (evidence) | 0.7b (+0.7c/0.7e if shipped) | All §9 gates green or explicitly recorded; docs reflect exact schema/flags/commands/limits; no default-on promises; no string/link errors; orchestrator/reviewer/owner acceptance |

**Sequencing/size.** 0.7a (3–4 agent-slices) -> 0.7b (3–4) -> 0.7c (2–3, stretch) -> 0.7d (1) =
9–12 slices; 0.7e is a small parallel slice (~1–2). Minimum shippable 0.7.0 = 0.7a + 0.7b (+0.7d
+0.7e docs); if capacity is tight, 0.7c and grouped Related move to 0.7.x without schema changes
(`semantic_alternative` stays reserved/false, `semantic_graph` stays useful for Related v2).
Parallelism: workspace `Cargo.toml`/`Cargo.lock` and `xtask/src/deps.rs` edited once in 0.7a;
0.7b and 0.7e disjoint except test files (coordinate); one cargo build per agent; `./env.sh`
first; `/gate` per implementer, `/live-test` private sessions only; never commit `.toolchain`.

### 8.2 Deferred from 0.7.0 (explicit)

Learned models/weights/sidecar and model fetch; real OCR/pixel/caption views; 2-hop content
semantic alternative; deterministic Louvain; SOM/MapSurface; HNSW/ANN; extractive gist (`browse.
gist` reserved); live content/field export; persistence/label memory; `req.v2`; default-on and
blind-user study; VR/spatial/haptics; RDF/OWL/SHACL; FLF/DLF output switching.

## 9. Metrics to validate, testing and gates

### 9.1 Gate table (Block 0.7.0)

Current numbers are from ADR-0036 §12 and evidence dated 2026-12-22; targets are realistic
0.7 targets, not thesis constants. Record host load, CPU governor, commit and repeat count; keep
failing/loaded runs alongside (never overwrite).

| Id | Gate | Current 0.6 evidence | 0.7 target / measurement |
|---|---|---|---|
| **CB-1** | Math/property/goldens | ADR-0036 R-1 pass | All §3.12 goldens/properties/negatives in Rust and Python pass; all-zero mask `None`; no finite shift; no `unwrap`; no floats in integer/Q16 rules |
| **CB-2** | Determinism/format | field export byte-equal; GV 2601 B; related encode/scoring deterministic | `gorca.content.v1` byte-equal for same fixture/params, ordering fixed, no timestamps/text/keys/vectors; Python/Rust agree (integer exact, f32 tolerance documented); `gorca.field.v1`, GV 2601 B and 0.6 feature goldens unchanged |
| **CB-3** | Privacy canary (mandatory) | R-3 pass for 0.6 vectors/field | Planted canaries in password/editable/sensitive/private-window/terminal/X-11 plus layout/code/fused/graph/enrich/semantic-alt/export paths: zero canary bytes in content export, field export, chooser, logs, diagnostics, counters, memory dumps; zero keys before eligibility; Layout text-free invariant; revocation/masking drops all content entries/side caches immediately; flag off/safe mode zero work; zero files/sockets from layer (except explicit export file mode 600) |
| **CB-4** | Threshold/calibration | τ=0.6: 1 edge/58 isolated on HashNgram 60 blocks; τ=0.3/0.4/0.5: 96/32/7; max 0.6086/p99 0.4453 | Calibration report archived for each space with chosen `(tau_q16,kmax)`, density/isolated/degree stats and multi-size fixtures; no uncalibrated graph/enrichment; no τ=0.6 default; goldens freeze edge counts; threshold changes bump version |
| **CB-5** | Related v2 quality/ablations | 60-query ru+en: hashed MRR@10 0.9477, P@5 0.6267 vs lexical 0.8684/0.5533; en P@5 0.6800, ru 0.5733; floors en 0.60 / ru 0.55 | Existing corpus: no regression vs v1 (pooled MRR@10 >=0.9477, P@5 >=0.6267 target, hard P@5 >=0.60 and per-language floors en 0.60 / ru 0.55; target no worse than 0.6). New multimodal corpus: ablation table text/struct/layout/code/fused and +/- enrichment; fused must not regress text-rich baseline and must show measurable gain on textless/mixed/degraded-query subsets (MRR@10 or P@5 strictly above base fused; report n and CI; no thesis numbers as targets). If quality gate fails, preview stays off and defaults/params are revisited—no silent lowering of floors |
| **CB-6** | Latency/hot path/fault | field 10k/100k p99 0.656/6.057 ms; warm cmds 0.127/0.037/0.081 ms; related scan 0.818/6.070 ms p99 (100k 14.948 loaded), warm query 0.432 ms, cold 2k p95 65.7 ms; key→speech Δp99 +0.0257 ms; R-7 100% by deadline+5 ms (in-process) | Field unchanged; v1 scan gates ≤1/≤10 ms p99 unchanged; v2 fused lazy scan 10k ≤3 ms / 100k ≤20 ms p99 quiet host (loaded runs recorded); warm content query ≤30 ms p99; cold 2k build ≤150 ms p95, cold 10k ≤800 ms p95; build deadline 800 ms; warm semantic alt ≤50 ms p99; key→speech p99 <15 ms, Δp99 ≤0.2 target / ≤0.5 ceiling; worker stop/slow/kill 100% resolve/fail by deadline+5 ms; Reader occupancy unchanged |
| **CB-7** | Memory/fault isolation | field cache 32 MiB; store logical cap 100,662,744 B ≤100,663,296; RSS/VmHWM ~124.3–124.5 MiB; 50k entries 54.8 MB store/64.8 MB accounted; LRU soak retained heap +5.84 MiB | Store ≤96 MiB logical (4-view cap/partial verified directly); content overlay ≤16 MiB; flag off zero allocations; RSS/VmHWM reported separately; no growth over soak; worker panic/timeout/restart isolates; no core stall/focus/alert loss |
| **CB-8** | Private session/UI en/ru | R-10 private session chooser/filter/paging/JumpTo/speech/braille pass | Related v2 chooser (multi-view, degraded query, inferred disclosure, partial), `info.coverage` ×2 view counts, grouped categories (if 0.7c), semantic-alt wording; no speech/braille setting changes; no default bindings; no mode changes; flag-off transcript byte-equal; schema 10→11 comments preserved; safe mode off; `xtask deps`/strings/legacy clean |
| **CB-9** | Semantic alternative (0.7c) | r1.1 Partial-only behavior golden | ψ and field goldens unchanged; off exact 0.6; flag-on only Covered non-redacted targets, ContentSimilar 1-hop or StructuralRelated ≤2 UI hops, separate kind/score; wording "similar/nearby covered content", never relation/description; no secret/removed target; cold/pending boundaries; ≤50 ms warm target |
| **CB-10** | Regression/folded fixes | 0.6 R-1..R-11, GV G1–G4, find/review/where-am-i M-15/M-16; bind bug open | All 0.6 gates/fixtures unchanged; existing quality corpus no regression; bind validation tests pass and docs example fixed; no new dependencies outside allowlist; no new default keys; no AI attribution in repo |

### 9.2 Test types and fixtures

- **Rust unit/property/exhaustive:** `gorca-content` masks/fusion/cosine/Q16/graph/enrich/
  semantic-alt/eval/export; `gorca-features` Layout/Code golden vectors, layout text-free
  invariance, code symbol tokenization, multi-view pipeline; `gorca-represent` existing goldens
  frozen; config schema 11 migration/rows/safe mode; command bind validation; chooser sources
  paging/filter/JumpTo without live session; worker state machine slow/fake source, latest-wins,
  cancellation, stale drop, panic restart.
- **Python reference:** `tools/research/representation/backend_reference.py` (Eqs. 2.1–2.6,
  3.1–3.3 with optional matrices, explicit-mask fusion, block fusion, threshold calibration,
  IR metrics, loss references, label-leak Table 4.8 protocol, semantic-alt ordering); emits
  `content_vectors.json` for Rust tests; project venv; no raw corpus text in repo.
- **Fixtures:** `crates/gorca-testkit/fixtures/content_backend/` synthetic snapshots: nested
  tree + UI relation kinds, duplicate ContentKeys, textless/layout-only figures (described/name-
  only/undescribed), tables, code/math, mixed/empty masks, redacted/unknown/secret nodes, known
  cosine edges and 2-hop paths, small clusters for section grouping; `related_quality_multiview.
  json` with modalities/masks/labels; existing `related_quality.json` kept; canary corpus extended
  for all views/fused/graph/enrich/semantic-alt/export.
- **Private sessions (`/live-test` rules only):** GTK3/GTK4 + web document fixtures; commands
  above; transcripts/speech/braille through existing pipeline; flag-off equality; no live-session
  writes/grabs/ownership changes; unique display/runtime/bus per run.
- **Benches (`gorca-bench`):** view encode throughput (text/struct/layout/code), fused lazy scan
  10k/100k, full graph fixture 2k/10k (memory/time), enrichment, semantic alt, memory/RSS,
  hot-path Δp99 A/B on labelled host/governor/load per PR-10; failing/loaded runs kept.
- **Evidence reports:** math/Python agreement, threshold calibration, private-session, canary,
  perf/RAM, quality/ablations, bind fix, all under `docs/reports/YYYY-MM-DD-<agent>-<slug>.md`
  with run directories.

### 9.3 Default-on gate (unchanged, deferred)

0.7 remains off by default (`semantic_graph=false`, `semantic_alternative=false`, existing
preview keys false). Default-on still requires a future blind-user study with pre-registered
protocol and blind/partially sighted participants, proper statistics (TOST where equivalence is
claimed), privacy/performance audits and an explicit ADR/owner decision; thesis effect sizes are
not targets (D-13/D-14, ADR-0036 §8.4).

## 10. Conditional 0.8.0 roadmap sketch (not 0.7 scope)

**Start gate (owner/architect decisions Q-D2/Q-D3):** explicit approval of which local model(s),
licence/redistribution, download mechanism (`gorca-models`, user-invoked, sha256-verified, ADR-0002)
and disk/RAM budgets; availability/licence of Degtyar's trained projection/attention/beta
weights, code and data (currently unavailable/unverified); sidecar security/privacy approval and
a new/amended ADR. Without approval, 0.8 can ship only model-free slices (0.8a/0.8e). **Model
licences and sizes are unverified; no model, weight or network code is added in 0.7.**

| Slice | Content | Depends | Exit sketch |
|---|---|---|---|
| **0.8a** Offline calibration/training + weight packs | Extend Python reference to Eq. (2.1)–(2.6), (3.2)–(3.3) with caller-supplied matrices; adapt on public/synthetic/fixture corpora only (no user data); export versioned `gorca.weights.v1` (per-view `W_m/b_m/LN`, fusion logits, attention `a_m/W_m`, beta; sha256/licence/provenance); threshold/weight calibration vs hash baseline; transfer report from arXiv-CS to gorca domains | 0.7 | Reproducible scripts/weight format/verifier; metrics vs hash baseline; no runtime change |
| **0.8b** Optional local encoder sidecar | ADR-0002 Phase 0–1 subset: `gorca-perceive-api`/protocol/client/sidecar with one small approved local embedding model (e.g. small e5/int8 or owner-selected), stateless/no-network/sandbox/lockdown/deadlines/cancel/credits/health, explicit user-invoked `gorca-models fetch` sha256; feature-store bindings/text view replacement behind `EncoderId`; privacy policy before sidecar call; hash fallback; model never in core | 0.8a, owner model/licence/budget approval | Private-session canaries/no-network/deadline/crash tests; quality vs hash baseline; CPU/RAM budgets; opt-in off by default |
| **0.8c** Learned projection/attention operators | Implement exact Eq. (2.1)–(2.3)/(3.2)–(3.3) in `gorca-content` with fixed weight packs (per-view projection to D=512, explicit masked softmax, attention `W_m/a_m/beta`), deterministic fixed-order f32; validate against Python/golden vectors; enabled only when weight pack present; closed-form enrichment remains fallback; no runtime training | 0.8a | Matrix goldens; masked-softmax edge cases; no change when weights absent; provenance; quality vs closed-form |
| **0.8d** OCR/visual/description views via facts | After ADR-0002 §10 pixel decision and M24: ingest locally produced OCR/description/visual metadata via `gorca-fact-api` as non-primary `SourceClass::Inferred`/`Annotation` with `StableIdentity`/`SourceGrant`, `ConfClass <= Probable/Possible`, explicit basis, anchors, TTL/revocation; add `ocr/v1` and image metadata views; S4 fill only `Unknown`/empty/default; never override observed/primary facts; no automatic speech; PR-0 stays | 0.8b, pixel decision, M24 | Zero-pixel/canary gates; confidence/provenance wording; fallback when sidecar/facts absent |
| **0.8e** Hierarchy, gist/outline, combined evaluation | Deterministic Louvain/community helper with frozen order/tie/passes as structural fallback; SOM/MapSurface only offline/gated by PM-11 blind-user study; `browse.gist` extractive MMR using fused vectors/salience with scope/length disclosure (reserved 0.6b command); combined offline harness (Degtyar IR/recovery + Nekrasov `D(A)`/task metrics + latency); pre-registered blind-user study protocol; 2-hop content semantic alt evaluation | 0.8a–c | Deterministic grouping/gist tests (no redacted content/expand); eval report; study protocol approved; default-on not claimed |
| **0.8f** Docs/evidence/acceptance | ADR updates (incl. ADR-0002 implementation notes if sidecar lands), user guide, config reference, checklists, evidence reports, release notes | 0.8b–e | All gates; off by default; model/licence/privacy audits documented |

0.8 sits on top of 0.7's interfaces: `ViewSet`/`FuseParams`/`EnrichParams` accept fixed learned
weights without changing callers; `SemanticAlt`/Related v2 can consume richer views; sidecar
follows ADR-0002 PM-7/M-8 budgets and stateless sandbox rules; privacy policy runs before every
sidecar call and vectors remain RAM-only unless a separate persistence ADR is accepted.

## 11. Open questions and concrete decisions (Q-D reduction)

| Q-D | Decision / proposed default | Status |
|---|---|---|
| **Q-D1** | Ship 0.7.0 model-free deterministic backend (0.7a+0.7b minimum, 0.7c stretch, 0.7d/0.7e), 0.8 conditional | **Decided** by orchestrator 2026-12-23 (Option 1) |
| **Q-D2** | No heavy models in 0.7; 0.8 model/licence/size/sidecar requires explicit owner approval, budget and ADR; no automatic download; unverified models not assumed | Open for 0.8 only; default defer |
| **Q-D3** | Treat Degtyar trained weights/code/data as unavailable; 0.8a uses our calibrated weight packs; owner to confirm availability/licence if desired | Open for 0.8; default unavailable |
| **Q-D4** | Explicit-mask fusion, `None` on empty, block-diagonal D=512 (4 active blocks 448), uniform `fusion.v1` priors, appended `Modality`/`EncoderKind`, tags `layout/v1`/`code/v1`/`ocr/v1`, existing keys/goldens unchanged | **Decided** in this ADR (§3.2–3.3); owner may confirm |
| **Q-D5** | `req.v1`, `phi`, `psi`, status, `M*`, field export untouched; backend ranking/suggestions only; `req.v2` deferred/separately calibrated | **Decided** (§3.1, §3.8) |
| **Q-D6** | Semantic alternative for Uncovered only: extend existing `browse.coverage_alternative` (no new command); Covered target only; ContentSimilar 1-hop + StructuralRelated ≤2 UI hops; separate kind/score; wording "similar/nearby covered content"; separate key `semantic_alternative` default false; off behavior exact 0.6; ψ/goldens unchanged | **Decided** (§3.7, §4.1); owner confirm wording/key |
| **Q-D7** | Directed top-k (`kmax` provisional 16) for enrichment; symmetric union explicit; `ContentEdge` separate from `EdgeKind`; self-excluded; tie `(cos_q16 desc,index asc)`; per-space calibrated `tau`, no 0.6 copy, uncalibrated fail closed | **Decided** (§3.4); calibrated values frozen in 0.7a evidence |
| **Q-D8** | Neighbour-derived views allowed for ranking/semantic-alt with provenance/disclosure only; never alter φ/ψ/status/facts; 0.8 inferred facts via `gorca-fact-api` only, never auto-spoken | **Decided** (§3.5–3.7, §5.4) |
| **Q-D9** | Schema 11 `semantic_graph` + reserved `semantic_alternative`, Base/privacy/restart/safe-off/default false/effective rules; no default bindings/new command names/gates; counters; fixture-only `gorca debug content-export`; preview off | **Decided** (§4.1–4.4); owner confirm schema keys/budgets |
| **Q-D10** | Field cache 32 MiB; store 96 MiB logical; content overlay ≤16 MiB; no scope-wide fused index; full graph fixture/offline only; lazy kNN runtime; no artificial node caps; deadlines+abort+disclosure; RSS reported separately | **Decided** (§5.5); owner may confirm budget |
| **Q-D11** | Layout uses listed text-free features/buckets only; Code uses eligible Code/Math text; policy-level exclusions exclude all views; canary corpus extended; RAM-only; no persistence/model; no live export | **Decided** (§3.2, §5.4); owner confirm |
| **Q-D12** | Structural section grouping in 0.7c only; deterministic Louvain 0.8e; SOM/MapSurface gated by PM-11; no runtime SOM | **Decided** (§4.1, §6) |
| **Q-D13** | Own blind-user study/protocol for default-on; Degtyar numbers are arXiv-CS claims not gorca targets; strict inductive protocol for reporting; TOST where equivalence claimed; no marketing claims from thesis | **Decided** (§9.3); owner supplies study cohort later |
| **Q-D14** | ADR-0037; terminology "presentation field/UI graph" vs "content similarity graph/content backend"; crate `gorca-content` (not `gorca-backend`); extend xtask rule 15; export `gorca.content.v1`; no "accessibility graph" for both | **Decided** (this ADR) |
| **Folded** | Include 0.6.x fixes: bind context validation in core/daemon (slice 0.7e) and guide example corrected (0.7d) | **Decided**; included in 0.7.0 |

No owner question blocks starting 0.7a; Q-D4..Q-D14 decisions are recorded here and open only
to owner confirmation; Q-D2/Q-D3 block 0.8b–d only. No bake-off is proposed.

## 12. Evidence index

- **Inputs read for this ADR:** `docs/reports/2026-12-23-math-researcher-degtyar-070.md` (full);
  `docs/reports/2026-12-22-math-researcher-dissertation-060.md` (full);
  `docs/adr/0036-math-representation-preview.md` (full); `docs/user-guide/representation.md`;
  `docs/plan/checklists/representation.md`; `docs/reports/2026-10-12-architect-prior-art.md`
  (Orca/Odilia/NVDA/AT-SPI2/Newton); `docs/reports/2026-12-22-perf-engineer-block060-gates.md`;
  `docs/config-reference.md`; `docs/status.md`; `docs/decisions.md`; `docs/adr/0016`, `0028`,
  `0034`, `0035` (VoiceOver/chooser/graph context).
- **Code verified on `main` 0.6.0:** `crates/gorca-represent/src/{lib,units,math,field,tables,
  config,alternative,eval,export}.rs`; `crates/gorca-vector/src/lib.rs`; `crates/gorca-features/
  src/{lib,encoder,hash,privacy,store}.rs`; `crates/gorca-core/src/representation/{mod,related,
  vectors,worker,commands}.rs`; `crates/gorca-core/src/chooser/sources/{coverage,related}.rs`;
  `crates/gorca-core/src/commands/{mod,spec,table,compile}.rs`; `crates/gorca-config/src/
  {settings,load,control,keymap}.rs`; `crates/gorca-daemon/src/{lib,ctl_cli,content,field_export}.rs`
  and `control/{mod,wire}.rs`; `crates/gorca-graph/src/types.rs`; `crates/gorca-i18n/src/catalog.rs`;
  `crates/gorca-testkit/{src/lib.rs,fixtures/related_quality.json}`; `crates/gorca-core/tests/
  related_quality.rs`; `xtask/src/deps.rs`; `Cargo.toml`; `tools/research/representation/reference.py`.
- **Measured/computed numbers cited (all from DEGTYAR-070 or 0.6 evidence, no new code executed
  in this architect pass):** HashNgramV1 60-block cosine stats/edge counts (DEGTYAR-070 §2.3,
  §3.2); asymptotic 10k/50k graph FLOPs/pair matrix (DEGTYAR-070 §2.3, §3.4); Q16 threshold
  values (computed from round-half-up); parameter counts 1,972,224 and 1,054,720 + 4*beta
  (DEGTYAR-070 D-10 prints 1,054,728 for attention);
  all-zero f32/f64 softmax values (DEGTYAR-070 D-1); 0.6 field/related/latency/RSS/quality
  numbers (ADR-0036 §12; perf/test reports 2026-12-22); 0.6 bind bug (code inspection
  `gorca-config/src/control.rs:1292`, `gorca-daemon/src/control/wire.rs:1700`, user guide line
  46). Thesis page citations follow DEGTYAR-070 §6 and DISS-060 §4; the PDFs were not re-read in
  this pass.
- **No code was implemented, no process was run against the live desktop, and nothing was
  committed in this architect pass.** `refs/` is offloaded/absent in this workspace; `refs/...`
  citations reproduce paths and facts recorded in `docs/reports/2026-10-12-architect-prior-art.md`
  and the ADRs cited above, not a fresh read of the checkouts.

## 13. As-built notes

**Status (2026-12-23):** Accepted (r2) by the orchestrator after the 0.7.0 must-fix round and
released in 0.7.0. The reviewer re-check (second pass, 2026-12-23) verified all seven must-fix
findings fixed with no residual blocker. Slices 0.7a–0.7c and 0.7e are implemented; 0.7d is the
docs/checklist/status update (`docs/config-reference.md`,
`docs/user-guide/{content-backend,representation}.md`,
`docs/plan/checklists/content-backend.md`, `docs/status.md`, `docs/plan/phase-3.md`).

**Implemented as-built.**
- **R-1 (`similarity.v2`) implemented:** fused-space predicate is mask-ceiling scaled
  (`effective_tau_q16 = round_half_up(tau_base * mcap(A,B))`), base rows frozen (text `19661`;
  struct/layout/code/fusion `58982`; `kmax = 16`; directed), uncalibrated spaces fail closed;
  `rank_content` borrows prebuilt `node_views` read-only with no per-query `ViewSet`/vector
  materialisation; `repr_graph_edges = 0` in runtime by design (lazy fused kNN; full graph is
  fixture/offline only).
- **Views and privacy:** Text/Struct encoders and keys unchanged; new `HashLayout` (text-free)
  and `HashCode` (D=64; **only non-empty, eligible, non-editable `Code`/`Math` code text** —
  names/descriptions never synthesize a Code view); Ocr reserved. Layout privacy invariant and
  policy-before-key exclusions tested.
- **Core runtime:** semantic-alt job is queued independently of Related readiness (cold/pending/
  failed/disabled Related still yields `StructuralRelated`; a warm content index yields
  `ContentSimilar`), worker supervisor abort and revocation set the shared cancellation flag,
  `SemanticAltCache` expires/evicts all states (Ready/Pending/Failed) within the 16 MiB overlay
  and exposes logical `semantic_alt_cache_bytes`/`semantic_alt_cache_entries` gauges, and
  pending related builds reserve only remaining scope headroom (two-scope accounting stays
  within the 96 MiB logical budget).
- **Evaluation, diagnostics and export:** `gorca-content::eval` provides IR metrics plus
  `L_mask`/`L_cls`/`L_con`/combined loss, label-leak diagnostic, cross-modal F1 and recovery
  cosine; `channels.v1` crosswalk and full `explain` (fusion weights, thresholds, kNN top-k,
  enrichment provenance, rank traces) are present; `gorca debug content-export --fixture` writes
  text-free metadata nodes/edges plus a real text-free `metrics` object with `--include-eval`,
  refuses symlink `--out` paths and enforces mode 0600 on existing files as well as new ones.
- **Dependencies and calibration:** `gorca-content` depends only on `gorca-vector` and `smallvec`
  (`thiserror` removed; dev-only `serde_json`); Rust/Python calibration tie-break matches
  (`edge_f1_milli`, `edge_precision_milli`, `tau_q16`, `edges`) with a Python golden.
- **Folded 0.6.x fixes:** `gorca ctl commands bind` validates command name and context
  (`validate_bind_target`); guide example uses `focus`.

**Gate evidence.** Latest recorded complete gate run:
`docs/reports/2026-12-23-test-engineer-block070-results/gates-20261223T100330Z-u3BRYc/`
(PARTIAL; release build, powersave, 16 CPUs, loadavg 2.407/2.862/3.188, head `e75a05dd`).
CB-1..CB-6 and CB-8..CB-10 PASS on the fixtures (CB-4 calibration values frozen above; CB-5
includes the Related-v2 60-query run and multimodal ablation rows; CB-6 fused scan 10k 1.886 ms
/ 100k 13.276 ms p99, semantic-alt 10k 1.290 ms p99, warm content query 10k 15.083 ms p99,
cold build p95 2k 86.4 ms / 10k 403.6 ms, v1 scan 0.570/6.227 ms; CB-2 deterministic export
2,565 B, `--include-eval` 3,394 B). Disclosed conditions: **CB-7 PARTIAL** — store cap/partial,
flag-off zero, runtime index bytes and direct semantic-alt overlay bytes pass (168 B / 1 entry
of the 16 MiB budget; `RSS/VmHWM 48,504 KiB` on the synthetic fixture), while an allocation
profiler for flag-off zero allocations and a snapshot-level soak over repeated content rebuilds
remain unmeasured (flag-off is verified behaviourally); CB-6 key→speech A/B is the 0.6 Reader
test with background Related v1 builds (baseline 0.202 ms / loaded 0.229 ms p99, Δp99 0.027 ms;
v2 content-worker key→speech load is not separately measured); CB-8 `full_private_gtk_daemon`
is partial (real Core + AccessKit connector over an in-process channel; GTK3/GTK4
daemon/key-injection transcript not part of the runner). Older failing/loaded runs (071814Z,
073248Z, 080505Z, 090325Z, 092359Z, 093708Z, 093817Z, 095122Z) are retained alongside. The
reviewer re-check verified all seven must-fix findings fixed with no residual blocker; checklist
`docs/plan/checklists/content-backend.md` records the gates and conditions. No calibration
report was archived under `docs/reports/` at acceptance time; calibration values are frozen in
code and `tools/research/representation/content_vectors.json`.

