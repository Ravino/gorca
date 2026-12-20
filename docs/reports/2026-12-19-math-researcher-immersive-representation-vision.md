# Immersive representation vision: math inventory, architecture, algorithms, roadmap

Date: 2026-12-19. Author role: math-researcher. Status: advisory research report for the owner,
read-only with respect to code and desktop state (`main` at `8259c9d4` plus the 2026-12-19
documentation). Deliverable for the owner's request to reconstruct the lost "not a flat screen
reader" vision from the repository and propose its development.

Tags used below: **[P]** proven (argument or reference given), **[M]** measured earlier and cited,
**[C]** computed in this pass (small numerical check, conditions stated), **[H]** heuristic or
proposal, **[U]** unverified assumption. `research/`, `bench/` and `refs/` were dropped from the
tree on 2026-12-19; reports under `docs/reports/` remain, and the surviving Python references are
under `tools/research/`.

---

## 0. Answer in one page

The repository already contains a strong, original mathematical engine, but only its **lower
half** is built:

- **Built and running:** state-as-facts with a join-semilattice fusion algebra (order-independent
  registers, strata, provenance, confidence, taint, TTL, explain), an exact order-statistics
  treap over the document tree (navigation, flat text, signed-weight list positions), a pure
  presentation pipeline with a frozen IR, and deterministic statistical resource control for
  plugins and streams (decayed histograms, quantiles, optimal stopping, token buckets, epochs).
- **Designed, not built:** the multimodal perception layer of ADR-0002 (feature store, exact
  vector index, SOM map, `gorca-perceive` sidecar, semantic find, label cascade), the source
  runtime M23-0, and the M21 graph seams GV-1..5. None of the perception crates exists in
  `crates/`; no embedding, ANN index, graph snapshot, salience model, summary, map surface,
  multi-speed output or personalization is in code today.

**Reconstructed vision.** gorca is a **deterministic semantic field engine**: every screen or
document becomes a *typed weighted graph* plus a *multi-scale vector/point cloud*, fed by raw
fact sources and on-device models, rankable by semantic, structural, geometric and personal
signals, and presented as an immersive, multi-speed narrative through speech, prosody/earcons and
braille. The hot path never waits for it; all heavy machinery is a background/on-demand
projection over immutable published state.

**Recommended order:** (1) keep 0.1 untouched; (2) land the cheap graph seams GV-1..5 in 0.3
(with `Mode::Chooser`/`Prompt` as the result UI); (3) in 0.5 land M23-0 with ADR-0002 phases 0–1
(feature store, exact vector index, text encoder, hybrid semantic find) behind flags; (4) in 0.6
(optional) add browser/OCR/icon facts, label memory, multi-scale block embeddings, extractive
summaries, and a map surface only after a blind-user study; (5) keep graph narrative,
personalization, HNSW at scale and abstractive models post-1.0. Five concrete math tasks with
acceptance metrics are in §4.3; six owner questions are in §5.

---

## 1. Current mathematical inventory (real, contract, seam, absent)

### 1.1 Identity, graph and order structures

| Object | Where | Status and properties |
|---|---|---|
| Stable identity `NodeKey = (AppId, LocalId)` with never-reuse invariant I-1, `Lookup::Gone` | `crates/gorca-model/src/ids.rs:1-56` | **Implemented.** Connector-neutral; no connector types in core. |
| Node snapshot with states bitset, interfaces, child list, value, bounds, attributes, typed relations (`LabelledBy`, `LabelFor`, `Controls`, `ControlledBy`, `FlowsTo`, `FlowsFrom`, `DescribedBy`, `MemberOf`) | `crates/gorca-model/src/node.rs:1-260, 225-236`; `crates/gorca-model/src/geometry.rs` | **Model implemented.** Relations are model-level; AT-SPI uses `LabelledBy`/text targets for names and the fusion engine tracks reverse relation dependencies (`crates/gorca-fuse/src/ivm.rs:1-18`), but there is no general graph snapshot, reverse index of all relation kinds, or geometry graph in the document mirror. |
| `WebDoc`: generational arena + intrusive tree + augmented implicit treap over preorder, parallel `TNode` array with size, category mask, per-category counts, scalar/newline offsets, signed set weights | `crates/gorca-doc/src/web/doc.rs:1-13, 50-80, 1098-1308`; `crates/gorca-doc/src/web/doc/setrank.rs:1-19` | **Implemented.** Subtree = contiguous preorder interval; split/merge moves are `O(log n)`; priorities are deterministic `splitmix64(seed, slot, gen)`. Measured Rust (earlier report): at 100k nodes next/prev p99 1.7 µs, k-th p99 1.5 µs, insert p99 22 µs, delete p99 2.7 µs; treap depth mean 20.5, max 38. |
| Signed-weight set rank (list position/size): `w=+1` item, `w=-c(L)` list, summary `(wsum, wmax)`; `count` O(1), `rank` O(log n + D), `kth` O(log n), ≤3 weight changes per op | `crates/gorca-doc/src/web/doc/setrank.rs:1-334`; tests `crates/gorca-doc/tests/list_rank.rs`; vectors `tools/research/list_position/vectors.json` | **Implemented (LP-a/LP-b).** Invariant W and corollaries R/K proven; 148-op vector suite and property oracle agree; validation in `validate_weights` (`setrank.rs:266-333`). Virtual-list rule RL and detector are a report/partial follow-up (`docs/reports/list-position-math.md`), not a complete learned model. |
| Flat-text space and line/word/char units over a resident document, long-line checkpoints (`LONG_LINE=64K`, `CHECKPOINT=4K`) | `crates/gorca-doc/src/web/space.rs:1-60`; `crates/gorca-doc/src/web/flat.rs`; `crates/gorca-text/src/lib.rs:1-16` | **Implemented.** One segmentation rule for native text, browse and review; offsets in scalar/UTF-8/UTF-16 units (`gorca-text/src/units.rs`). |
| Tree reconciliation: LIS-minimal keyed child moves, detach/re-attach identity by signature, deterministic replay to two publication copies (`ArcSwap`, wait budget 2 ms) | `crates/gorca-doc/src/web/ops.rs:1-120, 379-...`; `crates/gorca-doc/src/web/publish.rs:1-60` | **Implemented** for keyed diff and signature re-match. The full GumTree-style unkeyed matcher from `2026-10-12-math-web-graph-model.md` §3.2 is not visible as a separate implementation on main; cursor restoration there remains a design/benchmark result. |
| Deterministic label inference from neighbouring text/geometry (Orca rules) | `crates/gorca-doc/src/web/label.rs:1-45` | **Implemented** as heuristics, no ML. |
| Mirror store and fill policy (bounded cells, focus prefetch window, look-ahead, stale-run refetch) | `crates/gorca-mirror/src/store/mod.rs`; `crates/gorca-mirror/src/fill/prefetch.rs:1-35` | **Implemented** as deterministic rules/heuristics, no probabilistic model. |

**Omission:** there is no `GraphSnapshot`, no adjacency beyond the tree, no edge weights, no
node feature vector, no salience, no clustering beyond categories, and no cross-node relation
navigation. `RelationKind` exists in the model but the document mirror does not retain typed
relations.

### 1.2 Fusion and fact algebra (the strongest existing math)

`gorca-fuse` (9.6k source lines) and `gorca-fact-api` (2.1k lines) implement:

- **Registers as join-semilattices.** Each register is a `max` over a total order `(seq, tie)`;
  Lemma 1: state after any multiset of writes, in any order, is a function of the write set only.
  `register.rs:1-12`; formal proof and 720-trial differential check in
  `docs/reports/semantic-fusion-math.md` §1–§6 (a naive arrival-order LWW diverged 660/660;
  register design 0/720). **[P]**
- **Pure stratified fusion `FUSE`.** S-1 quirk → S0 observed → S1 patch → S2 user → S3 derived →
  S4 inferred → R repair, evaluated in dependency order with unique result (Lemma 2, Lemma 3
  repair idempotence), reading frozen `Slot` values and side-table candidates only.
  `strata.rs:1-25`; `repair.rs:1-8`; `value.rs:1-15`; `docs/reports/semantic-fusion-math.md`.
- **Uncertainty and trust algebra.** `Unknown` ≠ `Absent` (absent is a value and wins);
  confidence classes derived from `p_milli` (`High ≥ 970`, `Probable ≥ 900`), T3 cap before
  ranking, taint and hedge masks, `ProvTag`, deterministic S4 tie-break on `(class, kind order,
  source, direct-before-rule, value, anchor, seq)` — never raw `p_milli` across sources and never
  `SourceId` allocation order. `crates/gorca-model/src/sem/entry.rs:1-70`;
  `crates/gorca-model/src/sem/codes.rs:1-120`; `crates/gorca-fuse/src/taint.rs:1-20`;
  `crates/gorca-fuse/src/s4.rs:1-10`; `crates/gorca-fuse/src/side.rs:1-26`.
- **Evidence side table.** Anchors (`Content`, `Dom`, `Exact`, `Node`, `Region`, `Structural`),
  binding quality (`Unbound < Geometric < Heuristic < Unique < Exact`), binding generations,
  basis (`VisRev`, `DocRev`, `Capture`, `Snapshot`), TTL expiry index (`BTreeMap<u64, Vec<Key>>`),
  confidence floors, and an admission-time validity filter that cannot be bypassed by strata.
  `side.rs:1-26, 312-316, 526-548, 635-780`; rules in `docs/adr/0024-fact-sources-contract.md` §2.3–§2.5.
- **Source contract.** `SourceDescriptor`, `SourceGrant`, pure `admit()`, per-(source, scope)
  state machine `step()` with token buckets, strikes (3 in 60 s), source-wide quarantine (3
  scopes in 10 min), stable identity, masking/revocation epochs. `gorca-fact-api/src/{admit,grant,state,epoch}.rs`.
  **Contract types implemented; the runtime (`FactPort`, scope router, registry, TTL/flood
  benches, O(1) revocation) is M23-0 and not started** (ADR-0024 implementation note, 2026-12-19).
- **Incremental view maintenance.** Lazy-deletion dirty heap ordered by `(class, order, node)`,
  priority set (focus chain, visible window, feeding descendants, bounded `max_priority=1024`),
  early cutoff, relation reverse index (fan-out cap 64), binding cache, synchronous re-fuse of
  ≤200 nodes / ≤0.5 ms for masking/revocation, carry-over budget invariance (published entries
  equal full check after drain). `ivm.rs:1-18, 316-330, 404-416`; `sched.rs:1-14`.
- **Layout.** `SemEntry` is 128 B on 64-bit (test-enforced), 32 group slots: code has **24
  semantic groups** (18 core + 6 primary-only rare-text groups appended) and **7 evidence kinds**
  (bit 15), one slot spare (`codes.rs:28-75`; `entry.rs:1-120`). ADR-0024 text still says 18
  registered; code is authoritative.
- **Explain.** Re-runs `FUSE` with a tracer over retained registers; returns winner, shadowed,
  stale, low-confidence, weak-binding, masked statuses and rule ids (`explain.rs`).
  Real and testable; hot-path tracer is a no-op.

**Measured costs (earlier reports):** pure S0+fusion ~0.15–0.35 µs hot, 0.34–0.68 µs cold;
per-event IVM bookkeeping 1.4–3 µs; memory dominated by registers and node structs, projected
design D ≈ 0.5 KB/node (~50 MB/100k) plus 32 MB fixed; S0 can be reconstructed exactly as
`published entry ⊕ sparse delta`; S0 LRU is dominated. `docs/reports/fuse-memory-tradeoff.md`.
Some fix-branch numbers and R1–R8 are recommendations, not verified on main.

### 1.3 Statistical / probabilistic and stream-control machinery

| Machinery | Where | Status |
|---|---|---|
| Plugin scheduler SPS: integer Q16 decayed log-histograms (16 buckets, weight 16, halve every 64), EWMA activation/usefulness (shift 5), union-bound q99 start+exec deadline, grid optimal stopping `t*`, weighted SPT list scheduling, progressive fuel filling, offence counters, TinyLFU-style warm retention | `crates/gorca-plugin-sched/src/{lib,hist,log}.rs`; `docs/reports/plugin-statistical-scheduler.md` | **Implemented as pure deterministic state machine**; SPS is not the default scheduler (labels remains default per roadmap). Simulation: FFU 0.997–0.999, scheduling CPU 5.5–6.9% of a core at 5 keys/s, writer stall p50 86 µs / p99 243–273 µs, O(m log m + 32m), m≤16. |
| Token buckets, dedupe rings, rate limits, settle windows for live regions; document-level limits | `crates/gorca-core/src/doc_actor/live.rs:1-25`; `crates/gorca-core/src/browse/mod.rs` (`LIVE_RATE=5`, `LIVE_BURST=6`) | **Implemented** as policy constants; trigger rule and rate limits, not learned. |
| Epoch cancellation and speech survival (E-2: valid iff `epoch >= current || survives_focus_change`); priority queue; TTL for live news | `crates/gorca-speech/src/state.rs:1-45`; `gorca-speech/src/lane.rs` | **Implemented.** |
| Ingress coalescer: bounded lock-free MPSC ring + consumer-side coalescing table, deterministic in ring order, hard caps | `crates/gorca-ingress/src/lib.rs:1-25`; `coalesce.rs:1-30` | **Implemented.** No probabilistic dropper; coalescing is exact by key class. |
| Fixed TTL and lifecycle expiry in fusion side table | `gorca-fuse/src/side.rs:312-316, 526-548` | **Implemented**; TTL is a fixed per-fact value (default 5 min for inferred), no survival estimation or refresh-budget allocation. |
| Terminal flood policy (pull scheduler + token bucket + summaries), live-region summaries, virtual-list detection/identity, Chromium staleness/sweep/cursor math | `docs/reports/terminal-live-review-math.md`, `virtual-list-navigation-math.md`, `chromium-mirror-freshness-math.md`, `docs/reports/terminal-live-review.md` | **Domain math + partial implementation.** Terminal anchoring/flood review and live-region policy landed; virtual-list detector/prefetch, Chromium Merkle cursor matcher and sweep tuning are proposals/partial; offloaded prototypes absent. |
| Plugin warm/latency model; add-on hook algebra/budget pool/versioning | `docs/reports/plugin-warm-hook-model.md`, `addon-platform-math.md`, `plugin-fusion-math.md` | **Models + constraints** partly reflected in ADR-0026/0031/0032 and `gorca-fact-api`; warm-hook scheduler and persistent app scopes are open slices. |

### 1.4 Text, presentation and output math

- `gorca-text` (2.4k lines): grapheme/word/sentence/line segmentation over scalar slices,
  text-space trait, caret rules, edit coalescing, chunking for say-all, selection diffing.
  Pure, allocation-bounded, no panics (`gorca-text/src/lib.rs:1-17`).
- `gorca-present` (6.0k lines) + frozen `PresIr` v1: `SemEntry → compose → PresIr → hooks →
  dedupe → render`, rule rows for focus/web/browse/review/window/notice/change/where-am-I,
  append-only `Reason`, `FieldKind`, catalog `Content` and language tags, origin/span tracking,
  secret redaction. `gorca-present/src/lib.rs:1-45`; `gorca-present-ir/src/lib.rs:1-35`;
  `docs/adr/0022-semantic-model-and-presentation-pipeline.md` §2.5.
- Position resolver (`gorca-present/src/position.rs:1-45`): declared vs computed, honest extent
  `Complete|Declared|OpenEnded|Pending`, consistency rules, `SetIndex` abstraction.
- `gorca-cpu` (2.4k lines): runtime detection for x86-64 (`SSE3`..`AVX-512F/BW/DQ/VL/VBMI/VNNI/
  VPOPCNT/BF16`, AVX-10.1, FMA, F16C, AES, SHA, GFNI) and aarch64 (`NEON`, `DotProd`, `I8MM`,
  `BF16`, `FP16`, `SVE/SVE2`), dependency/disable list (`GORCA_CPU_DISABLE`), proof type
  `Cap<F>`, static `Kernels` function-pointer table with portable specification + `#[target_feature]`
  implementations and length thresholds. `crates/gorca-cpu/src/lib.rs:1-21`;
  `feature.rs:65-150`; `table.rs:1-60`; `text.rs:1-40`.
  **Only three kernels exist today** (`utf8_scalar_count`, `common_prefix_chars`,
  `utf8_extend_chars`), wired into daemon/core/text/connector; there are no vector, matrix,
  quantized-dot, top-k or graph kernels. ADR-0027 remains partial (CD-P, cache key CD-W, CD-B1
  open).

### 1.5 Seams and absent pieces (honest list)

- **ADR-0002** (multimodal perception) is Accepted with an open §10 pixel-capture decision and
  defines `gorca-features`, `gorca-vector`, `gorca-map`, `gorca-perceive-*`, content-keyed store,
  privacy X-1..X-11, sidecar protocol, budgets and phases 0–5. **None of these crates exists**
  in `crates/`; no `VectorIndex`, `MapSurface`, `Mode::Find`, `PerceiveClient` or model fetch
  tool is present.
- **GV-1..GV-5** (stable path, feature record, graph snapshot, jump target, privacy) are designed
  in `docs/plan/phase-3-features.md` §10 (`lines 683-706`) but **not implemented**; grep finds
  no `StablePath`, `NodeFeatures`, `GraphSnapshot`, `JumpTo`, `JumpReason` in `crates/`.
- **M23–M25** (source runtime, browser add-on bus, local inference facts, annotations) are
  planned in `docs/plan/phase-3.md` §M23–M25; M23-0 is not started. `gorca-fact-api` provides
  the pure contract only.
- **Surviving research code:** `tools/research/{list_position,plugin_sched,plugin_fusion,addon_math}`
  and standalone Python scripts (`semantic_fusion.py`, `selection_mapping.py`,
  `chromium_*`, `term_*`, `virtual_list_nav.py`, `aria_cover.py`). The multimodal and
  web-graph prototypes and model files lived under the offloaded `research/`; reports remain
  (`2026-10-12-multimodal-vectors-som.md`, `2026-10-12-math-web-graph-model.md`).
- **Braille** is a 36-line stub (`crates/gorca-braille-brlapi/src/lib.rs`); M10/ADR-0009 not
  started.
- **Output cues:** `SpeechCmd::Cue`/`CueSink` exist, wired to speech-dispatcher; voicego
  `SOUND_THEME` is deferred; no spatial pan/pitch or prosody spans implemented.

---

## 2. Vision reconstruction: a layered immersive representation stack

### 2.1 Design laws (reconstructed from the repo's own patterns)

The existing engine is disciplined in a way the lost notes almost certainly intended to extend:

- **L-A Truth is discrete; views are continuous.** Facts/registers are authoritative and
  order-independent. Graph weights, embeddings, salience, point clouds and ranks are *derived
  projections*; they never change factual truth or activation capability, and they are always
  replaceable or absent.
- **L-B Hot path reads published immutable state.** No ML, graph walk, ANN scan, summary or
  network/IPC on key → speech. Those run on cpu/workers/sidecar under deadlines, epochs and
  cancellation; the Reader reads `ArcSwap` snapshots and `O(log n)` / `O(1)` indexes.
- **L-C Deterministic and explainable.** Pure functions, integer/Q16 models where possible,
  fixed tie-breaks, no random walks/bandits/online RL. Every ranking or inferred value yields a
  path/feature explanation through `explain` and `PresIr` origins.
- **L-D Trust and privacy propagate.** ML/browser/plugin facts are non-primary (S4/Annotation),
  tainted/hedged, never instructions; embeddings have the privacy class of their input; output is
  never filtered (PR-0); persistence only for explicit, encrypted, minimal control-chrome state.
- **L-E Graceful degradation is mandatory.** No sidecar → lexical/structural retrieval works;
  no graph index → tree/order navigation works; no ML model → deterministic heuristics work;
  a hostile source degrades only its scope.
- **L-F Every dense kernel is dispatched at runtime** through `gorca-cpu` with a portable
  reference; the binary builds for the baseline ISA (x86-64-v1, aarch64 NEON); missing/disabled
  features are logged and fall back; tests run both paths.
- **L-G Budgeted background.** Core state is non-evictable K0; caches and vectors are K1;
  ML is a separate K2 process with its own memory cap and idle exit. Background work yields to
  the live desktop (nice/ionice, PSI/AIMD headroom policy from `fuse-memory-tradeoff.md`).

### 2.2 The mathematical object

For each scope (a document, a window, or the personal long-term memory), at a revision `rev`
and epoch, define the **semantic field**

```
F = (V, E, τ, w, {x_v}, {p_v}, {s_v}, S_person)
```

- `V`: nodes/subjects with stable identities (`NodeKey`, `DocNodeId`, anchors, synthetic nodes).
- `E`: typed edges with type `τ` (tree, flow/order, semantic relation, geometry, evidence,
  co-occurrence/interaction) and weight `w ∈ [0,1]` (provenance × freshness × binding × type).
- `x_v`: per-modality unit vectors (text, structure, visual, action, interaction), content-keyed
  and canonicalised; absent modalities are allowed.
- `p_v`: position in a 2-D space — geometric bounds for the *screen field*, or layout
  coordinates from a stable semantic map for the *topic field*.
- `s_v`: salience/attention weight, a bounded, explainable function of role/states, graph
  centrality/attention, change recency, novelty and personal state.
- `S_person`: local, opt-in session/personal state (focus history, transitions, interests).

`F` is a pure projection of the fused model (`SemEntry` + mirrors + relations + bounds), optional
non-primary facts, and local state. Retrieval, graph walks and narrative all read `F` snapshots;
none writes truth.

### 2.3 Layers

| Layer | What it contains | What it buys a blind user | Where it runs / budget | Failure / fallback |
|---|---|---|---|---|
| **L0 Facts & identity** (built) | Connectors/normalisers; fused `SemEntry` (128 B); typed relations; fact sources (AT-SPI, Newton, browser bus, plugins, ML); anchors/bindings; provenance/confidence/taint/TTL/epochs | Correct, order-independent speech in storms; same control sounds the same on every surface; stale/conflicting data hidden; "why did it say X"; untrusted facts never override platform truth | App/doc writers, pure fusion, background slices ≤50 µs with interactive check; core budget K0 | Source quarantine/revocation in same turn; primary only still works |
| **L1 Weighted graph & point cloud** (seam + proposal) | Typed multigraph projection (tree, order, relations, geometry, evidence, co-occurrence); node feature records; salience/attention field; geometric point cloud; stable-path identity | Orientation beyond linear reading: counts/landmarks/containers, collapse repeated structures, "next same role/similar", "nearby/where am I", path to a target, redundancy collapse; graph/geometric substrate for summaries and map | Background/incremental over mirror; snapshot build O(n+e), update O(1)/O(log n) per event; no hot-path scans; memory a few MB/100k | Compute from tree/order/categories only when geometry or relations absent; graph snapshot optional |
| **L2 Multi-scale vector space** (ADR-0002 + proposal) | Content-keyed node/block vectors (text e5-small int8 384-d; structure WL/hash 128-d; visual/OCR only on demand), section/document/app aggregates, action descriptors; early vs late modality fusion; f16 cold storage; exact scan then ANN at >1.5×10⁵ | Meaning-based matching cross-lingual ("settings about fonts"), "what is this page about", same-control/label memory across themes/apps, duplicate/re-render cache hits; low background cost because encoding follows unique content | Sidecar (no network, sandboxed) + cpu pool; encode 1.8 ms p50/3.4 p99 per short string; scope 2k nodes ≤400 ms p95; memory ≤96 MiB store + sidecar ≤400 MB | Sidecar absent → lexical/structural only; partial vectors tagged Absent; policy excluded inputs never keyed |
| **L3 Retrieval, ranking, small models** (ADR-0002 + proposal) | Hybrid lexical + dense retrieval (RRF, exact-name pin), graph walks (deterministic local PPR, k-hop, shortest path, cluster IDs), small integer probabilistic models (announcement-worthiness, survival/TTL, next-focus, calibration, interest), personal state | Fast "find X" even with synonyms/language change; "related to this", "next similar", "what matters here"; fewer interruptions with equal missed alerts; prefetch that hides latency; local personalization without cloud | Query on cpu pool; Enter→first speech ≤15 ms lexical, ≤30 ms semantic p99; graph walk ms-range on cpu pool; models O(1)/event; caches K1 | Lexical find always available; fixed thresholds if models unavailable; personal state optional/session-only; cache by graph revision |
| **L4 Immersive multi-speed output** (seam + proposal) | Existing focus/browse/review/quick-nav + `Mode::Chooser`/`Prompt` semantic find; "where am I" context stack; detail strata (gist → outline → full); extractive MMR summaries; continuous stream summaries with token buckets/epochs; graph-as-narrative traversal (chapters/sentences); prosody, earcons, braille, optional spatial audio | Absorption of huge streams without drowning: gist first, expand on demand, change speed/detail, resume where you were; coherent mental model of scope and position; one UI across apps; works with speech alone, richer with braille/audio cues | Reader only reads `PresIr`/snapshots; compose/render pure; summary/map builds background (≤100–200 ms p95 cached); step O(1)/O(log n) | Every cue falls back to catalog words; every summary can be expanded to full content; alerts always immediate; no summary replaces authoritative speech |

### 2.4 Unified stream path ("absorbing huge information streams")

```
connectors / plugins / browser / ML
   → coalesce (exact, bounded, deterministic)                 [exists: ingress, doc ops]
   → fuse (registers, strata, provenance, taint, TTL)         [exists: FUSE/IVM]
   → graph projection + feature/block cache                    [new: L1/L2]
   → stream summarizer (time windows, token buckets, dedupe)   [exists partially: live/terminal]
   → worthiness / attention ranking (small integer models)     [new: L3]
   → narrative scheduler (priority, epoch cancel, detail strata) [new: L4]
   → speech / prosody / earcons / braille                      [exists: speech, cue seam, braille stub]
```

Nothing in the path after fusion may block the Reader: each stage has a bounded queue, a
deadline, an epoch/drop rule, and a degraded mode. This is the direct generalisation of the
existing live-region policy (`live.rs`), terminal flood token bucket
(`terminal-live-review-math.md`) and plugin SPS (`plugin-statistical-scheduler.md`).

### 2.5 Latency, CPU and memory budget summary

| Resource | Target / ceiling | Source / status |
|---|---|---|
| Keypress → speech, gorca-side | p99 < 15 ms; current acceptance ~0.2–7.2 ms | CLAUDE.md, phase-2 acceptance; hard gate |
| Fusion per event | ≤2 µs/event p99; measured incremental ~0.15–0.68 µs/core op, 1.4–3 µs/event bookkeeping | `semantic-fusion-math.md`, `fuse-memory-tradeoff.md` |
| Position/list query | O(log n + D), measured p99 ≤112 treap/ancestor steps (~1 µs scale at 100k); k-th p99 ~171 steps | `list-position-math.md`, `setrank.rs` |
| Query encode (text) | 1.8 ms p50 / 3.4 ms p99 compute (4 threads); ≤5 ms end-to-end over sidecar | multimodal report, ADR-0002 PM-2 |
| Semantic find | Enter → first result written: ≤15 ms p99 lexical, ≤30 ms p99 semantic; cold 2k nodes ≤400 ms p95 | ADR-0002 PM-3 |
| Exact vector scan | 10k×384 ≤1 ms p99; 1.5×10⁵×384 ≤10 ms p99 on cpu pool; measured faiss 100k 8.3/11.2 ms, 1M 72.6/95.6 ms single thread | ADR-0002, multimodal report |
| ANN above 1.5×10⁵ | HNSW f16 or IVF-PQ96+rerank: 100k ~0.16–0.67 ms, recall 0.977–0.99; 1M HNSW recall ~0.85, PQ96+rerank 0.94 at 0.69/0.96 ms; **i8 banned** (recall 0.45–0.70) | multimodal report, ADR-0002 VI-3 |
| Map build/update | 2k items ≤100 ms p95 build, ≤10 ms p99 update, step ≤50 µs; measured SOM hysteresis moves 0.008%/step vs 1.2% without; empty cells 17–25% | ADR-0002 PM-10, SOM report |
| Local graph walk | synthetic 20k-node tree+relations graph: ε=1e-4 gave 1,354 pushes/166 touched, top-10 identical to exact; ε=1e-6 gave 29,302/1,993; see §3.3 [C] | computed this pass; Rust port target ≤5 ms p99 on cpu pool [H] |
| Block-vector memory (f16, D=384) | 2k blocks 1.5 MiB; 10k blocks 7.3 MiB; 16k blocks 11.7 MiB; whole 100k nodes 73.2 MiB f16 / 146.5 MiB f32 [C] | §3.2 and §3.3 |
| Core memory classes | K0 core ≈0.5 KB/node design D + 32 MB fixed; K1 caches adaptive; feature store ≤96 MiB; K2 ML ≤400 MB RSS (`MemoryMax=768M`), ML cap `min(4 GB, 10% RAM)` with ≥2 GB headroom | `fuse-memory-tradeoff.md` §3, ADR-0002 §11 |
| Background CPU | ≤1 core average idle-priority bulk encode, ≤2000 inputs/s; sidecar 0 CPU/wakeups idle, exits after 10 min; spinner budget 150 ms/s, max 200 ms bucket | ADR-0002 PM-1/PM-14, SPS, ADR-0026 |
| Failure isolation | Separate stateless no-network sidecar (seccomp/Landlock fail-closed), deadlines + epoch cancel + quarantine (3 crashes/60 s), source masking ≤200 nodes/≤0.5 ms; core never waits | ADR-0002 §4.5–4.6; ADR-0024 §2.6 |

---

## 3. Concrete algorithms and research proposals

Each proposal states formulation, algorithm, complexity, trade-offs, measurable experiment and
Python-before-Rust notes. None replaces an accepted ADR; they are the research agenda behind
ADR-0002, ADR-0024 and GV-1..5.

### 3.1 P1 — Typed weighted graph projection, feature records and stable path (GV-1..5 extension)

**Formulation.** For a scope, project a snapshot
`G = (V, E, τ, w, f)` where `f(v)` is a fixed-size feature record: role, state bitset, name/
description hashes and lengths, text length, depth, child count, sibling index, bounds (optional),
toolkit/app class, provenance/taint masks, `sem_rev`, and a stable-path hash. Edges:
`Parent/Child`, `FlowNext` (implicit order, not stored), `Relation(kind)`, `GeomBelow`,
`GeomRightOf`, `GeomOverlap`, `Evidence(anchor)`, and personal `CoVisit/Transition` (local only).
Edge weight is a content-addressed policy table, not learned:
`w(e) = α_type · g_prov(prov) · g_fresh(basis, age) · g_bind(quality)`, clamped to `[0,1]`, with
stale or revoked facts giving 0. Node salience is an ordered tuple or bounded sum of explainable
components (role/state prior, relation in/out degree, subtree role counts, recency, personal
frequency, novelty), so the hot path can compare lexicographically without arbitrary weights; a
scalar score is produced by a profile table with explained contributions.

**Algorithm.**
1. Stable path from GV-1 (`{app, surface, steps[(role, u16 same-role index, u32 name hash)]}`,
   capped depth 12) computed in O(depth) from the current tree; hash keyed per session for privacy.
2. Tree edges and order are read from `WebDoc` / mirror without storing duplicates; relation
   edges from a reverse index built during the same batch; geometric edges from an R-tree or
   sweep over the viewport only (bounds are expensive, lazy); `Child` and `FlowNext` remain
   implicit.
3. Snapshot export builds flat `Arc<[NodeFeatures]>` + CSR edge arrays on the cpu pool, bounded
   (50k nodes per snapshot), immutable and epoch-tagged; incremental updates dirty only the node
   and its 1-hop relation/geometry neighbors.
4. `GraphSnapshot` and `JumpTo { node, why }` follow GV-3/GV-4; `gorca debug graph-export`
   emits JSONL for Python research.

**Complexity.** Build O(n + e) time and O(n + e) memory; incremental O(1) for tree/sibling
changes, O(deg) for relation/geometry; query O(deg)/O(log n); R-tree build O(n log n) on the
viewport, query O(log n + k). Half-edge CSR on 100k nodes/300k edges ≈ several MB [C, estimate].

**Trade-offs.** Lazy relation/geometry vs full materialization; fixed feature records lose raw
text (good for privacy, insufficient for semantic search — L2 handles content keys separately);
salience weights can be gamed by noisy relations, so cap contribution and always expose the
components.

**Experiment.** Build pure Python extractor over exported JSONL (networkx) on Telegram/web
fixtures and synthetic 100k trees: measure snapshot build/update time (Rust prototype), stable
path recall across SPA reload/restart (target ≥95% on surviving logical nodes), centrality vs
hand-labelled "important control" ranking, memory, and zero canary text in records.

**Rust notes.** Prefer a pure module or crate (no tokio/transport), `u32` indices in CSR,
`SmallVec` for low-degree edges, deterministic ordering; implement feature extraction in the node
writer's batch (not per event in the drain); privacy filter before hashing.

### 3.2 P2 — Multi-scale block embeddings and modality mixing

**Formulation.** Define semantic blocks as canonicalised subtree intervals (heading, paragraph,
list item, table cell, control, image), with presentational wrappers contracted as in the earlier
report. Each block gets content keys per modality:
`ContentKey = keyed_BLAKE3(K_user, "gorca.ck.v1" ‖ modality ‖ view_version ‖ normalised_input)[0..16]`
(ADR-0002 §7.1; encoder id outside the key). Text view uses e5-small int8 384-d (multilingual;
MiniLM is English-only, 0.02 cross-lingual), structure uses WL/feature hashing to 128-d, visual
uses SigLIP/ink-mask only on allowed pixels.

**Multi-scale aggregation.** Let block `i` have vector `v_i` and salience `s_i`.
Section/doc vector:
`V(S) = normalize(Σ_{i∈S} α_i v_i)` with `α_i = s_i / Σ_{j∈S} s_j` (or `α_i = softmax(s_i/τ)` when
scores are comparable). For *retrieval*, use late fusion: separate per-modality indexes/rankers
combined by reciprocal rank fusion (RRF, `Σ_m w_m/(k + rank_m)`), not cross-modality raw score
sums. For *maps*, early fusion of unit blocks:
`v = [w_1 u_1, …, w_M u_M] / sqrt(Σ w_m²)` and
`||v−v'||² = Σ w_m²·2(1−cos_m)/Σ w_m²` — a weighted product of chordal metrics **[P]**; missing
modalities renormalise over present blocks (not a metric across presence patterns, acceptable
for kNN/SOM, not for HNSW guarantees). Measured fused-map lenses: text-heavy `(1,0.25,0.1)` vs
mixed `(1,0.5,0.25)`; expose 2–3 lens presets, not a slider.

**Storage / update algorithm.** Store only unique block vectors keyed by `(ContentKey, EncoderId)`
in a K1 LRU (f16 cold, f32 hot) with a posting list `key → nodes` (duplicates share one vector).
Do **not** store a vector per internal tree node: at 100k nodes f16 would cost 73 MiB and every
mutation would touch ancestors. Compute section/document aggregates on demand from block vectors
(cached by `(scope, revision, encoder)`); on mutation re-encode only dirty blocks and invalidate
cached aggregates. Exact dedupe before ANN is mandatory: earlier measurement collapsed 100k nodes
to ~1.7k unique skeleton groups (16.4k pool groups), without dedupe kNN F1 collapsed from 0.92 to
0.44 (hubness/duplicates), and HNSW recall fell to 0.84–0.94 on duplicate-heavy sets.

**Complexity.** Encoding: 1.8 ms/string p50 / 3.4 ms p99 (4 threads, e5-small int8); bulk ≤2000
inputs/s on ≤1 core. Query aggregation: `O(B·D)` per section/document query; B=2k blocks, D=384
→ 0.8M MAC (<0.1 ms on SIMD core target); B=10k → 3.8M MAC. Memory table [C]:

| Items/blocks (D=384) | f32 | f16 | PQ-96 |
|---|---|---|---|
| 2,000 | 2.9 MiB | 1.5 MiB | 0.18 MiB |
| 10,000 | 14.6 MiB | 7.3 MiB | 0.92 MiB |
| 100,000 | 146.5 MiB | 73.2 MiB | 9.16 MiB |
| 1,000,000 | 1,464.8 MiB | 732.4 MiB | 91.55 MiB |

**Trade-offs.** Early fusion is simple and gives one metric but couples encoder upgrades and
weights; late fusion upgrades encoders independently and handles missing modalities naturally but
needs per-modality calibration and several lookups. Salience-weighted pooling is deterministic
and cheap, but can let a noisy salience spike dominate; cap weights and keep the block list for
explain. Abstractive summaries are excluded here (P6/M25).

**Experiment.** Bilingual (ru/en) labelled query/statement corpus over GNOME help/settings and web
fixtures: top-1 exact-name, MRR@10 hybrid vs lexical vs BM25, cross-lingual top-5, section-level
retrieval, ablation text vs structure vs fused, dedupe effect, encoding/aggregation latency and
memory, cache hit rate on SPA re-render corpus (target ≥90%, PM-13). Python first with faiss +
e5 if models are fetched; Rust port behind `gorca-vector` trait with exact `ExactF32` SIMD.

### 3.3 P3 — Hybrid retrieval and deterministic graph walks

**Hybrid search.** Pipeline: normalise query (NFC, case-fold); lexical candidates at once from
the mirror (exact name, prefix, token, BM25/trigram); optional dense query vector on the
Interactive lane (50 ms deadline, `CancelBefore` on new query); fuse by RRF with an exact-name
pin (so "send" always finds the Send button); apply scope filter; optionally add a bounded graph
proximity boost from current focus/cursor. Results are *any-time*: lexical results speak at once;
if dense results change the top result within 150 ms and epoch is unchanged, speak one
`may_refine` amendment (ADR-0002 §9.1); otherwise never re-speak. Scores are not spoken; each
result carries reason/path for diagnostics.

**Deterministic local graph walk (personalized PageRank).** For "related to this", "what matters
in this neighborhood", and graph-aware ranking, use the push algorithm for PPR on the weighted
graph with restart/teleport at the focus seed set:

```
r = e_seed; p = 0
while ∃u: r[u] >= eps * deg(u):
    push u: p[u] += alpha * r[u]; r[u] = 0
            for v neighbor(u): r[v] += (1-alpha) * r[u] * w(u,v)/deg(u)
```

- `alpha = 0.15` (restart probability), `w` normalised per edge type; threshold `eps`.
- Deterministic order: fixed priority queue (e.g. smallest node index among eligible; freeze
  this in tests), fixed adjacency order, deterministic tie-break in ranking.
- Work is local, not O(n); standard push convergence bound uses `1/(alpha·eps)` pushes (loose),
  and our check shows the practical neighborhood effect below.
- Error control: residual mass is reported; for ranking, compare top-k set stability; for
  exactness-critical use deterministic power iteration `x_{t+1} = alpha e + (1-alpha) Pᵀ x_t` on
  the cpu pool with a residual stop (O(iters·|E|), ~80 iterations on 20k/43k edges in Python;
  Rust target few ms [estimate]).
- **Why not random walks / node2vec / GNNs:** transductive retrain, nondeterministic, no
  explainable path, and earlier report found no gain over WL features for structural roles.
  PPR push is deterministic, bounded, and local; every score can show the contributing path.

**Numerical checks [C] (computed this pass, scratch script):**
- **Tiny test vector** (for Rust port): undirected graph 0–1–2–3 plus edge 0–2 (degrees
  `[2,2,3,1]`), `alpha=0.15`, teleport at 0. Exact PPR:
  `p = [0.3435929331, 0.2383297753, 0.3257745129, 0.0923027787]` (sum 1). Push with
  deterministic smallest-index order and threshold `r[u] >= eps·deg(u)`:

  | eps | pushes | p (4 values) | L1 error vs exact |
  |---|---|---|---|
  | 1e-2 | 55 | `[0.33541159, 0.22818376, 0.31211822, 0.08695754]` | 0.037329 |
  | 1e-3 | 143 | `[0.34254119, 0.23748168, 0.32435883, 0.09190167]` | 0.003717 |
  | 1e-4 | 283 | `[0.34351030, 0.23822729, 0.32563657, 0.09224883]` | 0.000377 |

  A Rust implementation should assert these (or freeze the queue order first; LIFO gives
  different intermediate values at fixed eps).
- **Scale check:** synthetic ternary tree on 20,000 nodes + 8% random extra undirected edges
  (21,530 edges, mean degree 2.15), `alpha=0.15`, teleport node 12,345; exact power iteration 80
  iterations. Push results: `eps=1e-4` → 1,354 pushes, 166 touched (0.8% of nodes), L1 error
  0.0283, top-10 exact overlap **10/10**; `eps=1e-5` → 6,485 pushes, 621 touched, L1 8.8e-3,
  overlap 10/10; `eps=1e-6` → 29,302 pushes, 1,993 touched, L1 3.0e-3, overlap 10/10. This is a
  synthetic graph, not UI data; it supports local cost and top-k stability, not recall on real
  graphs.

**Complexity/trade-offs.** Local push O(|touched| + pushes) per query, cached by `(graph rev,
seed, alpha, eps, filter)`; full power iteration O(iters·|E|); exact graph shortest path with
non-negative weights O(E + V log V) if needed. PPR smooths salience; it can demote a unique
critical alert in a dense cluster, so alerts/focus changes always bypass it; graph boost is
bounded and explained. Privacy: personal edges never leave the local field.

**Experiment.** On exported real pages: compare PPR top-k vs exact power iteration (error/top-k),
latency at 20k/100k nodes, effect of graph proximity on "find related control" task MRR and
false positives vs pure lexical/RRF; stability under SPA churn.

### 3.4 P4 — Small deterministic probabilistic models

All models are integer/Q16, bounded state, trained periodically or updated with decayed counts;
no PRNG in decisions, no online bandits. They plug into existing `gorca-plugin-sched` histogram
code and ADR-0024 confidence classes.

**(a) Announcement-worthiness / interruption value.** For a non-focus update, compute features
`x` (event kind, in-focus-chain, distance from focus, role/state importance, recency/queue depth,
source trust/taint, user repeat/skip/dwell feedback). `p = σ(w·x)`; speak immediately iff
`p ≥ θ(t)` where `θ` comes from a token-bucket interruption budget, else fold into a later
summary (never dropping alerts or explicit user-caused changes). Update weights offline or via
small local gradient steps on explicit feedback; freeze during a session for determinism.
Complexity O(1) per event. Experiment: replay captured private-session event logs; compare fixed
policy vs logistic on precision/recall of "needed immediately", interruptions per minute at equal
missed explicit-event rate, calibration (ECE), no alert/focus regressions, explanation. Start
with a 6–10 feature logistic model; a tiny monotone score table is the fallback.

**(b) Fact survival / adaptive TTL.** For each `(group, source class, app class)` class, record
fact lifetimes from admission to retraction/replacement/invalidation, right-censored at
observation end. Fit a decayed survival histogram (reuse SPS 16-bucket hist; exponential or
Weibull hazard estimate) and set TTL to a high quantile (e.g. 90th percentile) clamped to
`[t_min, t_max]`; allocate refresh budget to classes by marginal stale-exposure reduction per
refresh (high-churn layout/OCR classes refresh more; primary facts never expire). Complexity
O(1) per fact, O(NB) per tick; integer. Experiment: simulation of exponential/Pareto churn and
replayed source traces; plot stale-fact exposure vs refresh cost; target ≥20% stale reduction at
equal refresh budget (or ≤25% of current refresh cost at equal stale fraction) — proposed gate,
measure first. Note the naive objective “refresh cost per unit time = c/t vs stale cost” has a
minimum at very small `t` and a local maximum at large `t`; state a refresh *budget*, not an
unconstrained linear cost, or the optimum degenerates.

**(c) Next-focus / transition prediction.** Decayed Markov counts over
`(app class, scope, role, direction, stack depth → next role/offset)` with a bounded hashed
context; predict top-k likely next focus targets. Use for prefetch windows, plugin pre-wake
(replacing hand-tuned `LOOK` constants where evidence supports it) and narrative "likely next".
Privacy: no names/text, aggregate roles/counts only, per-app local. Complexity O(deg) lookup,
O(1) update. Experiment: top-1/top-5 accuracy and prefetch hit rate on recorded navigation
traces vs current `FocusPrefetch`; latency/Δp99 non-regression; no wakeups while idle.

**(d) Confidence calibration.** For ML facts, map raw OCR confidence / SigLIP margin / embedding
similarity to calibrated probability per model+domain using Beta-Bernoulli or isotonic bins
(integer bins). The core derives `ConfClass` from calibrated `p_milli` (High ≥970, Probable ≥900,
Possible ≥ floor), hedges speech ("probably/maybe"), and abstains when the posterior upper bound
is below the floor. Target PM-12: precision ≥0.9 at reported coverage on labelled crops; measure
ECE and reliability diagram. ADR-0002 O-8 remains open for web icon calibration.

**(e) Interest / attention EWMA.** `u ← u + (x − u)/2^s` per (app/site/role) or over block
vectors; half-life configurable. Used only as a bounded bonus in salience/ranking; never stored
with raw text; optional persistence encrypted and forgettable.

**Trade-offs.** Simple interpretable models can be gamed by feedback loops or overfit tiny
samples; keep priors and floors, cap state, expose contributions, and keep a fixed policy
fallback. Learned ranking must never override exact-name results, alerts or user overrides.

### 3.5 P5 — Attention field, geometric point cloud and stable map surface

**Two distinct 2-D spaces.**

1. **Screen field (geometric point cloud):** points `p_v = (x,y)` from bounds, weight `s_v`
   (salience), optional modality vector. Field at scale `σ`:
   `ρ_σ(x) = Σ_i s_i K((x − x_i)/σ)` with Gaussian/Epanechnikov kernel on a coarse grid or
   R-tree. Multi-scale means: `σ` small = controls/words, medium = blocks/toolbar rows, large =
   sections/windows. Regions = local maxima/watershed on the grid, labelled by the highest-name
   nodes/TF-IDF terms in the region. Used for canvas/OCR/terminal with weak hierarchy and for
   "what is around here" row/column grouping.
2. **Topic map (semantic point cloud / SOM):** points are fused unit-block vectors (early fusion
   lens); batch SOM with PCA init, σ anneal, anchored incremental refit and hysteresis
   (`ε = 0.25·median QE²`). Measured on the GNOME help corpus: trust 0.956, continuity 0.952
   (vs t-SNE/UMAP 0.93, PCA 0.895; GTM half empty), build 0.26 s Python; anchored+hysteresis
   moves 0.008% of untouched items per update vs 1.2% without (bound proven: drift
   `||W'_j−W_j|| ≤ 2m/(N_j^h+λ)`, untouched item cannot move for ≥ `ε/(8δ_max)` updates);
   Hamerly exact certificates are useless here (54–74% need re-check). 17–25% cells empty, so
   navigation skips empty cells.

**Algorithm / complexity.** Build point cloud O(n) + grid O(cells); peaks O(cells + n); labels
O(m log m) on member TF-IDF; step tables precomputed per generation so Reader step is O(1)
≤50 µs p99. SOM BMU: `K·D` dot per item; 2k items × 64 cells × 384-d ≈49M MAC (~2 ms Rust target
[H]); 100k items × 64 cells ≈2.5G MAC was 0.51 s in numpy 1 thread [M] — background only.
Updates debounced; snapshot published atomically; hysteresis preserves user's map. Keep
opt-in and behind `experimental.map_surface` until PM-11 user study passes.

**Trade-offs.** Point clouds/attention are internal; output must be non-visual (speech structure,
earcons, optional spatial audio) and never require visual metaphor. Geometric fields depend on
extents (expensive IPC, often absent on GTK4/Qt); use tree order fallback. SOM maps are
nontrivial to learn for blind users and need an orientation mode; map usefulness remains a
hypothesis until tested. SOM dimensions must be f32/f16 with deterministic PCA sign convention
(largest-|loading| positive, lowest-index tie-break).

**Experiment.** On labelled page/help corpora: peak/region coverage of task targets, stability
under mutation storms (moved-item fraction), update latency; then a blind-user study protocol:
task time and success for "find X", "summarise this screen", "where is the next control" comparing
linear navigation vs summaries vs map/narrative; go/no-go for default-on. Map build test vector
`research/multimodal/testvec-som.json` from the report (not on disk after offload; regenerate).

### 3.6 P6 — Multi-speed reading, extractive summaries and graph-as-narrative

**Detail strata.** Same truth at three levels, all generated from `PresIr`/facts, no second
presentation path:

- **L0 gist:** scope title, top landmarks/chapters, counts of key roles, 1–3 salient facts.
- **L1 outline:** section/heading tree, list counts, controls summary, current position.
- **L2 full:** existing focus/browse/review/say-all content.

Switch by command/setting (e.g. detail cycle, rate cycle) and persist per profile (ADR-0016).
Report fields/`ReportFlags` gate visibility; new `Reason`/field codes are append-only and
forward-compatible (PresIr rule). State machine: `Detail { scope, stratum, cursor_anchor,
resume_mark }`, transitions O(1); changing stratum preserves anchor and position.

**Extractive summary (MMR).** Candidate blocks `C` (≤500) from the scope; relevance `r_i`
(salience/PPR/query similarity); similarity `sim(i,j)` (cosine of block vectors or token
Jaccard). Select `k` by maximal marginal relevance:
`argmax_{i∈C\S} [λ r_i − (1−λ) max_{j∈S} sim(i,j)]`, λ≈0.7; then present in document order.
Complexity O(k·|C|·(D or tokens)) per summary; k≤5, |C|≤500 → small; cache by
`(scope rev, encoder, budget, stratum)`. Always state scope/length and omit-on-purpose note
("3 of 12 sections shown; expand for all"); alerts are always surfaced immediately and never
replaced by a summary. Abstractive/VLM summaries are M25 **Annotations**: explicit command,
labelled content utterance, never fused, never instructions (TP-6), local model only.

**Stream summarizer.** Generalise existing live-region/terminal flood policy: per stream/region
token bucket, dedupe ring of recent texts, settle window (e.g. 50 ms after last / 200 ms after
first), summaries at multiple horizons (`instant`, `1 s`, `5 s`, `since last interaction`) with
counts ("12 updates in log"), epoch cancellation and priority: focus/alert/user-caused >
assertive live > polite summaries. Complexity O(1) per event, bounded ring; no queue growth.
This is the concrete "absorbing huge streams" mechanism.

**Graph-as-narrative.** A deterministic walk of the weighted graph:
- Chapters = landmarks/sections, then clusters/communities (from graph/components or map cells);
  sentences = blocks/list items/controls; transitions = ordered edges with a predicate
  (`document order`, `similar`, `related`, `next alert`, `next heading`).
- `NarrativeState { scope, path_stack, cursor, predicate, stratum, resume }`; commands map to
  `next/prev`, `skip chapter`, `dive/rise detail`, `jump related`, `where am I`. Words are
  catalog ids, origin links to node/group; speech + braille from the same `PresIr`; optional
  earcon per move/edge/chapter boundary via `CueSink`, with word fallback.
- "Where am I" is a deterministic template over: app/window, nearest landmark/section,
  position in list/tab, container stack, nearby counts, and salient changes; generated from the
  graph snapshot and `SemExpr` without model calls. This gives orientation and is measurable.

**Complexity/trade-offs.** Summaries are background O(k·|C|·D), cached; narrative steps are
O(1)/O(log n)/O(deg) on Reader; no new IPC. Extractive summaries are faithful and cheap but can
be dry or omit nuance; abstractive models introduce hallucination/latency/privacy and must stay
on-demand. Multi-speed control adds state and potential for surprise; every automatic stratum/
summary must be interruptible/expandable, and explicit user commands must never be throttled.

**Experiment.** On help/web corpora: summary redundancy (pairwise similarity), key-fact
coverage, length vs speech seconds, latency; then blind-user study: time-to-answer and accuracy
for gist vs outline vs full, narrative vs linear navigation, preference, interruption rate;
verify no regression on K2/K4/latency gates and no lost alerts.

### 3.7 P7 — Personal interaction memory (local, encrypted, opt-in)

Store only aggregates: decayed transition counts per (app identity, site hash, role class,
direction), per-app interest vector in the same block space (EWMA of visited block vectors with
half-life), and user-given labels (ADR-0002 label memory). No raw text, no key/name of sensitive
nodes, no typed content, no history search. Persist under `$XDG_STATE_HOME/gorca` with 0600,
XChaCha20-Poly1305 using Secret Service key (RAM-only when keyring unavailable; plaintext only
by explicit opt-in), TTL/compaction (e.g. 180 days), forget-per-app/all commands. Embeddings are
treated as plaintext-equivalent (ADR-0002 §1, Morris et al. citation to verify).

Uses: bounded rerank boost in find/graph proximity, next-focus prediction, salience component,
prefetch, adaptive verbosity; never overrides exact matches, alerts, user overrides, or security
states. Update O(1)/event; memory tiny (KB–MB per app class). Experiment: offline replay shows
hit@k/MRR lift vs cold; privacy canary tests (0 sensitive tokens/vectors/logs); memory growth and
forgetting test; user control study. History search remains a separate decision, off by default,
per-app opt-in with TTL (ADR-0002 §6.4).

### 3.8 P8 — Runtime-dispatched vector/graph kernels (`gorca-cpu`)

**Kernel set to admit (by profiling, not speculation):**
`f32_dot` / `f32_cosine` (AVX2+FMA, AVX-512F, NEON; portable reference), `f16_to_f32` +
`f16_dot` (F16C/AVX-512F/NEON Fp16; fallback convert+dot), `i8_dot` / `u8×i8` (AVX2, AVX-512
VNNI, NEON DotProd/I8MM; portable), `top_k`/`argmax` (scalar partial selection; SIMD compare
filter optional), `weighted_sum` / `softmax` (for pooling/attention, f32 accumulation),
`bmu_argmin` (for SOM), `popcount_hamming` (SimHash/fingerprints; POPCNT/NEON/AVX-512
VPOPCNTDQ). Each kernel: a portable function that is the specification, one or more
`#[target_feature]` implementations selected by the existing `Kernels` table, a `min_len`
threshold below which the portable path runs inline, equivalence tests with `GORCA_CPU_DISABLE`
forcing the fallback, and a bench group. All `unsafe` stays in `gorca-cpu/src/arch/` (ADR-0027
CD-9). Feature detection already covers AVX2/FMA/F16C/AVX-512{VNNI,BF16,F,VL,BW}/NEON/DotProd/
I8MM/BF16/FP16 (`feature.rs:65-150`); missing/disabled features are logged once at INFO.

**Determinism subtlety.** Floating-point SIMD changes accumulation order. Two acceptable
contracts: (a) canonical blocked reduction (e.g. 16-lane/4-block tree) that the portable spec
implements identically so results are bit-equal across ISA paths — preferred for ranking and
tests; or (b) define a tolerance and quantise scores before tie-breaks. Pick (a) for dot/cosine
to keep retrieval deterministic and reproducible across machines; document any exception.

**Complexity / expected gains (targets [H]):** 384-d dot ~384 FMA: AVX2 ~8–12× scalar, AVX-512
~16–24×, memory-bandwidth bound for large scans; top-k k=10 partial selection O(n) with small
constant instead of sort; batch tiling for cache. Benchmark: 100k×384 scan, 2k×64×384 BMU,
top-10 of 100k, f16 conversion; acceptance: bit-equal (contract a) on random corpora, speedup
≥2× AVX2 and ≥4× AVX-512 over portable on 384-d dot at 100k scale, no regression on K2/memory
overhead; fallback covers all tests.

**Python-before-Rust.** Prototype algorithms in `tools/research/representation/` (new, to be
created when tasks start) using numpy/faiss/usearch: block/aggregate experiments, local push
test vectors, PPR/summaries; only after metrics are agreed port kernels to Rust with test
vectors. Pure Python references already exist for `list_position`, `plugin_sched`,
`plugin_fusion`, `semantic_fusion`, `selection_mapping`, terminal/Chromium/virtual-list sims.

---

## 4. Roadmap integration

### 4.1 Mapping onto the accepted version ladder (`phase-3.md` §1.1; architect anamnesis §4)

The ladder (0.1 alpha, 0.2, 0.3, 0.4, 0.5, 0.6 optional, 0.9 RC, 1.0 GA) is the working plan.
The vision should not disturb 0.1; it enters as seams and experimental layers from 0.3/0.5.

| Version | Existing scope | Representation work (proposal) | Gate / flag |
|---|---|---|---|
| **0.1** Alpha 1 | Phase 2 close-out, M11 supervision, packaging slice | **None.** Only verify M11 diagnostics/safe mode never persist vectors or model output; document ADR-0002/M23-0 as unimplemented. | No new latency path; 8 h soak deferred per decision |
| **0.2** Alpha 2 | M12 rest, M13, M14a P7–P8, M14 | **Cheap output/contract seams:** finish `ReportFlags`/profile gating; preserve append-only `PresIr` codes; ensure `CueSink`/prosody paths can carry later salience/strata words (fallback to words); no learned features. | K2/D1/AC1 gates unchanged |
| **0.3** Beta 1 | M15a `Chooser`/`Prompt`, M15 find/copy, M21 review everywhere, M16, ADR-0028/29/32 IP-3/ADR-0030 LP-c | **GV-1..GV-5 seams in M21** (`StablePath`, `NodeFeatures`, `GraphSnapshot`/`EdgeKind`, `JumpTo`, privacy/hash rules) + `gorca debug graph-export` JSONL; lexical find in page (M15) is the retrieval baseline; `Mode::Chooser` is the result UI. **No semantic/vector feature yet.** Also a pure feature-record export (`NodeFeatures`) usable by Python research. | M21 R2–R4 parity; W5 find gate; snapshot bounded (50k) and off hot path; 0 sensitive text |
| **0.4** Beta 2 | M10 braille | **Braille/strata seam:** render `PresIr` fields to braille; keep detail/salience markers optional and off by default; no new model code. | B1/B2/B3 gates |
| **0.5** Beta 3 | M18 SDK preview, ADR-0031 12d–12h, ADR-0024 **M23-0** runtime | **MP phase 0 + 1 (experimental, flags):** ADR-0002 crates `gorca-perceive-api/proto/client`, sidecar skeleton with sandbox, `gorca-vector` `ExactF32`, `gorca-features` store/privacy, e5-small text encoder, hybrid semantic find behind flag with lexical fallback; wire `FactPort`/registry/TTL/flood to make non-primary sources real. Small models (calibration, adaptive TTL, next-focus, worthiness) may start as offline prototypes and internal integer counters. | PM-1..8, PM-13, PM-15; lexical-only fallback; privacy canary; K2 Δp99; memory store ≤96 MiB |
| **0.6** Beta 4 (optional, may slip to 1.x) | M19 Newton, M23 browser bus, optional M24/M25 | **MP phases 2–3 + first L1/L2/L4 features (experimental):** browser add-on facts (`hint.*`, `layout.*`, DomId binding), label memory (encrypted), OCR and icon cascade via sidecar, synthetic nodes (M24); multi-scale block embeddings + extractive summaries/strata; **MapSurface/SOM and geometric point-cloud behind `experimental.map_surface` only after PM-11 user study**; graph-walk/related and "where am I" enhancements; graph narrative prototype hidden/opt-in. | M24 precision/hedge gates; PM-4/5/6/12; M-18/19/20; user-study go/no-go for map; no K2 regression |
| **0.9** RC | M17 full, M20 RC, security/licence audit, 72 h soak | **No new model layer.** Graduate only features that passed studies and audits from flag to default; keep unproven map/narrative/personalization off; verify 72 h memory flatness and degraded modes (sidecar killed, source quarantined, no models). | RG-1..RG-6, H5 72 h; privacy/security audit |
| **1.0** GA | stable product; M18/M19 timing decided | Stable representation already tested; ABI/WIT frozen; default-on only proven features (likely semantic find, label memory/label cascade, summaries, maybe strata). | RG-5 truth from blind testers |
| **Post-1.0 (1.1+)** | — | Graph-as-narrative default, adaptive multi-speed/ambient controller, personalization persistence, HNSW/PQ for personal history >1.5×10⁵, abstractive/VLM annotations (M25), GPU execution provider, advanced point-cloud/map navigation, cross-session machine-learned rankers. | Separate ADR/decision per item; PM-11/study gates |

Mapping to **Phase 4 MP (ADR-0002 phases 0–5):** Phase 0 scaffolding + Phase 1 semantic find →
0.5; Phase 2 label memory → 0.5 tail/0.6; Phase 3 pixels/OCR/SigLIP → 0.6 (pending §10 pixel
decision and rus traineddata); Phase 4 MapSurface → 0.6 flag only after PM-11, else 1.1; Phase 5
(HNSW, history search, VLM captioning, GPU) → post-1.0 separate decisions. M24 local inference
facts → 0.6; M25 annotations → post-1.0 or late 0.6 prototype.

**Recommendation on sequencing:** do **not** pull representation features into 0.1/0.2; the
highest-leverage cheap step is 0.3 GV-1..5 plus M15 find baseline, because it gives a clean data
model/export and UI without new ML risk. Then 0.5 MP-0/1 behind flags gives the owner the first
taste of vector find; 0.6 is the first point where graph/point-cloud/multimodal facts can be
evaluated with a user study. All new layers remain protocol/API-neutral behind core traits.

### 4.2 Flags, gates and fallbacks

- Flags: `experimental.semantic_find`, `experimental.label_memory`, `experimental.map_surface`,
  `experimental.summaries`, `experimental.personalization`, `experimental.graph_walk` (names
  provisional; use existing settings/profile pattern). Defaults off until gates pass.
- Every new layer has a **delta gate** against K2/L1h/R1/latency; any Δp99 over 0.2–0.5 ms is a
  failure. Background jobs carry deadlines and epochs; no unbounded queues.
- Privacy gates: PM-4 (canary in password/editable/denylisted content), PM-15 (secret filter),
  no files written by sidecar, keyed hashes, and a new personalization canary test.
- Fault gates: PM-5 (deadlines with sidecar stopped/slowed/killed), PM-6 (crash quarantine),
  source revocation within one writer turn (≤200 nodes/0.5 ms), graph/index actor crash leaves
  last snapshot readable, lexical/structural fallback.

### 4.3 Five concrete next math tasks (with acceptance metrics)

1. **Graph feature record & GV-seam reference (`tools/research/representation/graph/` + Rust
   `NodeFeatures`/`GraphSnapshot` prototype).** Formalise `NodeFeatures` layout (target ≤64 B
   inline), stable-path hashing and edge extraction; build a deterministic Python reference over
   exported fixtures and a Rust prototype on `WebDoc`/mirror. **Acceptance:** snapshot build
   ≤5 ms for 10k nodes and ≤50 ms for 100k on cpu pool (background); incremental update ≤1 µs
   per event at 10k events/s synthetic; StablePath recall ≥95% on SPA reload/restart fixtures;
   canary test: 0 sensitive text in export; JSONL export deterministic (byte-equal for same
   input).
2. **Hybrid semantic-find evaluation and exact-scan contract.** Build bilingual ru/en labelled
   query corpus (GNOME help/settings + web fixtures), Python reference with lexical/BM25 + e5
   + RRF, then Rust `VectorIndex::ExactF32` SIMD + `gorca-cpu` dot/top-k kernels. **Acceptance:**
   exact-name queries top-1 ≥0.98; MRR@10 hybrid ≥ lexical-only +0.15; cross-lingual en→ru top-5
   ≥0.6; Enter→first result ≤15 ms p99 lexical / ≤30 ms p99 semantic; cold 2k nodes ≤400 ms p95;
   query encode p99 ≤5 ms over socket; memory ≤96 MiB; lexical fallback 100%; kernel equivalence
   bit-exact (canonical reduction).
3. **Deterministic local graph walk + salience/attention ranking.** Python prototype of push
   PPR, k-hop and salience on exported graphs; freeze tiny test vector from §3.3; evaluate
   "related/important" ranking on synthetic + real exported pages. **Acceptance:** tiny vector
   matches to 1e-6; on 20k-node graph, ε=1e-4 touches ≤5% nodes and matches exact top-10 (or
   report L1/residual bound); Rust local push p99 ≤5 ms on cpu pool; deterministic bit-equal
   output; explanation returns top contributing path/edges; no change to focus/alert priority.
4. **Small probabilistic models: calibration, TTL and update-worthiness.** Integer-model specs
   with test vectors and simulation harness in `tools/research/plugin_sched`-style; simulate
   churn/censored lifetimes and replay event traces. **Acceptance:** calibration ECE ≤0.05 on
   held-out labelled crops; precision ≥0.9 at ≥50% coverage for inferred names (or ADR-0002
   PM-12 target); TTL policy reduces stale exposure ≥20% at equal refresh budget (or refresh
   cost ≤25% at equal stale exposure) in simulation; update-worthiness improves interruption rate
   at equal missed explicit event rate on replay, with 0 missed alerts/focus; all O(1)/event,
   deterministic Q16, fixed-threshold fallback.
5. **Multi-scale block embedding + extractive summary/narrative prototype.** Implement block
   canonicalisation, content-key cache, salience-weighted aggregation, MMR summaries and a
   narrative state-machine simulator in Python; measure quality/latency/memory and produce a
   blind-user study protocol (tasks, questions, metrics). **Acceptance:** block/aggregate latency
   targets in §2.5/§3.2; summary key-fact coverage ≥ baseline TF-IDF top-k at equal token budget,
   pairwise redundancy ≤ baseline; deterministic byte-equal summary for same revision/encoder;
   mutation p99 ≤1 ms/batch; user-study protocol approved before any default-on map/narrative.

Dependencies: task 1 is independent and can start in 0.3; task 2 needs 0.5 sidecar/model-fetch
decision (model files not in repo); task 3 uses task 1 exports; task 4 can start with existing
session logs/simulation; task 5 depends on task 2 block vectors and user-study cohort. All can
start as Python/protocol work without blocking 0.1/0.2; only Rust landing into product crates is
gated by the version ladder.

---

## 5. Open questions for the owner

1. **First representation to prioritize.** Which one is the daily killer: semantic find
   ("find the settings about fonts"), multi-speed summaries/gist of a page/stream, graph
   narrative/related navigation, or the map/point-cloud overview? Recommendation: semantic find
   → summaries/strata → graph narrative → map, with GV seams first; do you agree?
2. **On-device ML envelope.** Which models may gorca ship/download for local use: e5-small
   (ru+en) for text, Tesseract eng+rus for OCR, SigLIP/MobileCLIP for icons, and later a small
   captioning VLM? What disk/RAM/CPU ceilings are acceptable, and is GPU support an optional
   target (the current dev host has an RTX 5060 mobile but no reachable driver nodes /
   onnxruntime-gpu; CPU-only must stay guaranteed)?
3. **Background inference appetite.** May gorca spend up to ~1 idle-priority core and a bounded
   memory cache on background encoding/summaries/map updates when the machine is idle, dropping
   to zero on battery/low-memory/AIMD, or must all ML be strictly on demand? Is continuous
   screen capture acceptable for OCR/map, or browser-only on demand with the GNOME indicator?
4. **Personalization and persistence privacy.** May gorca persist encrypted, local-only
   per-app aggregates (transition counts, interest vector, label memory) across sessions by
   default, only opt-in, or session-only? Is a 180-day TTL with per-app/all forget commands
   right? (History search/reading log stays separate, off by default.)
5. **Meaning of "immersive, multi-speed".** Does it mean (a) detail strata of the same content
   (gist → outline → full) with rate/detail control, (b) continuous ambient digest of streams
   with interruption budgets, (c) graph-guided narrative through sections/clusters, (d) non-speech
   channels (spatial audio, earcons, prosody, braille markers)? Which are must-haves, and how
   much earcon/spatial audio is acceptable versus pure speech?
6. **Validation and success criteria.** Can we recruit blind testers (how many, which languages)
   for map/narrative/summary studies, and what counts as success: task time, comprehension/key-
   fact recall, interruption rate, preference? Is it acceptable to ship experimental opt-in
   previews in 0.5–0.6 for the owner/cohort before 1.0, with map/narrative default-off until a
   study passes?

---

## 6. Risks, assumptions and unverified points

- **Synthetic-data caveat.** Most retrieval/graph/SOM numbers come from synthetic or limited
  corpora (Adwaita icons, GNOME help, well-labelled test pages); real div-soup pages, virtualised
  lists, Telegram/Electron markup and real screen crops may change thresholds. Re-run on real
  dumps before calibrating weights/τ.
- **Offload loss.** `research/`, `bench/`, `refs/` are gone; multimodal model files and testvecs
  must be refetched/regenerated. Reports remain, but claims in them are not re-executed here
  except the small checks marked [C].
- **UX hypotheses.** A semantic map, point-cloud attention and graph narrative are internal
  representations; whether they help blind users is unproven (PM-11/user study). Extractive
  summaries risk omitting nuance; abstractive models risk hallucination/latency/privacy.
- **Privacy/security.** Embeddings are plaintext-equivalent; persistence and personalization
  enlarge the attack surface. ML sidecar/seccomp and source quarantine rules must be implemented
  before any ML fact defaults on; model output must never become an instruction.
- **Performance/scope.** New layers can creep into the hot path or memory. Enforce the K0/K1/K2
  budget, delta gates (Δp99 ≤0.2–0.5 ms), background yield, and flags; keep 0.1/0.2 untouched.
- **Unverified citations/numbers.** Embedding-inversion citation (Morris et al. 2023), WebAIM
  prevalence, real screen-capture latency/indicator behaviour, GPU latency and Tesseract rus
  packaging remain unverified (ADR-0002 O-1..O-9).
- **Documentation drift.** ADR-0024 says 18 registered groups while code has 24 semantic + 7
  evidence; several reports describe prototypes that are no longer on disk. Treat code and
  `docs/decisions.md` as authoritative when reconciling.

---

## 7. Evidence index

- **Code (read this pass):** `crates/gorca-doc/src/web/{doc.rs,setrank.rs,ops.rs,publish.rs,space.rs,flat.rs,label.rs}`;
  `crates/gorca-fuse/src/{lib.rs,register.rs,strata.rs,side.rs,ivm.rs,sched.rs,taint.rs,s4.rs,repair.rs,epoch.rs}`;
  `crates/gorca-model/src/{node.rs,geometry.rs,ids.rs,fact.rs,sem/entry.rs,sem/codes.rs,sem/role.rs}`;
  `crates/gorca-fact-api/src/{lib.rs,admit.rs,grant.rs,state.rs,epoch.rs}`;
  `crates/gorca-plugin-sched/src/{lib.rs,hist.rs,log.rs}`;
  `crates/gorca-present/src/{lib.rs,compose.rs,position.rs,browse.rs,web.rs,diff.rs}`;
  `crates/gorca-present-ir/src/lib.rs`; `crates/gorca-text/src/lib.rs`;
  `crates/gorca-cpu/src/{lib.rs,feature.rs,table.rs,text.rs}`;
  `crates/gorca-core/src/doc_actor/live.rs`; `crates/gorca-doc/tests/list_rank.rs`;
  `crates/gorca-braille-brlapi/src/lib.rs`.
- **ADRs/plans:** `docs/adr/0002-multimodal-perception-layer.md`, `0022-semantic-model-and-presentation-pipeline.md`,
  `0024-fact-sources-contract.md`, `0026-wasm-plugin-model.md`, `0027-runtime-cpu-feature-dispatch.md`,
  `0030-list-and-set-positions.md`, `0033-audio-cues-through-the-speech-server.md`;
  `docs/plan/phase-3.md` §1.1, M22–M25, MP; `docs/plan/phase-3-features.md` §10 (GV-1..5);
  `docs/reports/2026-12-18-architect-anamnesis-roadmap.md` §4.
- **Math reports:** `docs/reports/2026-10-12-math-web-graph-model.md`,
  `2026-10-12-multimodal-vectors-som.md`, `semantic-fusion-math.md`,
  `plugin-statistical-scheduler.md`, `plugin-fusion-math.md`, `fuse-memory-tradeoff.md`,
  `list-position-math.md`, `terminal-live-review-math.md`,
  `chromium-mirror-freshness-math.md`, `virtual-list-navigation-math.md`,
  `selection-mapping-math.md`, `plugin-warm-hook-model.md`, `addon-platform-math.md`.
- **Surviving research code:** `tools/research/{list_position,plugin_sched,plugin_fusion,addon_math}/`,
  `tools/research/{semantic_fusion,selection_mapping,chromium_mirror_sim,chromium_cursor_identity,term_anchor_sim,term_flood_policy,virtual_list_nav,aria_cover}.py`.
- **Small numerical checks [C] in this pass:** vector memory arithmetic (D=384 / f32 / f16 /
  PQ-96); tiny 4-node PPR test vector and push errors; synthetic 20k-node tree+relations local push
  (`eps=1e-4..1e-6`, <2,000 nodes touched, top-10 overlap 10/10); formula sanity check for
  unconstrained TTL cost (showing why a refresh budget must be stated). Script was scratch under
  `/tmp/vision_check.py`; no repository code was modified.
