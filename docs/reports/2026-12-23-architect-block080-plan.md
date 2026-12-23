# Post-0.7.0 architecture and release plan: layered contracts, compute, experience and maps (0.8.0 → 1.0)

Date: 2026-12-23. Author role: architect. Status: design + plan for orchestrator/owner; no code
implemented, nothing committed, no live-session action taken. Companion ADRs:
[ADR-0038](../adr/0038-compute-layer-completion.md) (compute layer completion, extends ADR-0027)
and [ADR-0039](../adr/0039-layered-contracts-adaptive-experience-and-map.md) (layers, adaptive
experience, SOM/map, own weights, blocks). This report holds the audit, quick wins, detailed slice
tables, sequencing, benchmarks/gates, risks and the decision list.

## 1. Answer in one page

- **What we build.** A strictly layered, contract-driven reader: every source/channel emits one
  of four typed envelopes (**Fact** per ADR-0024, **Intent**, **Feedback signal**, **Output
  intent**); layers (L0 sources → L1 ingestion/fuse → L2 snapshot → L3 content backend → L4
  exact presentation field → L5 experience / L5b SOM map → L6 chooser/PresIr → L7 outputs) have
  a one-way DAG, frozen versioned contracts and an explicit `LayerState`/`DegradeCode` registry
  (`gorca-layer`). Optional layers are off by default, supervised workers, bounded queues,
  deadline+cancel, typed fallback, never on the key→speech path (ADR-0039 §3).
- **Adaptation.** `gorca-exp` implements deterministic fixed-point heuristics first (counts,
  recency, transitions, outcomes; aggregates only) and then an optional online GRU (h=32,
  truncated BPTT on a RAM-only ≤ 4 MiB replay buffer, Adam canonical profile, validation guard
  and rollback, weights-only checkpoints). Events carry integer codes only — no text, names,
  URLs, titles, keystrokes, speech content, raw timestamps; no events for secret/private/
  password/terminal contexts; opt-in, local, 0600, hashed scope keys, reset, safe-mode off.
  Outputs are advisory orderings in explicit chooser surfaces only (`info.suggestions`), never
  reading order, never auto speech/braille.
- **Maps.** `gorca-map` implements deterministic batch SOM (8×8 default, PCA fixed-sign init,
  σ side/2→0.5 over 30 iterations), anchored incremental + hysteresis updates (`λ≈0.1N/K`,
  `ε=0.25·median QE²`; 2026-10-12 report: 0.008 % moved/step, 8.5 ms p50). 0.8.0: content map
  chooser (`browse.map`); 0.9.0: experience map + full ADR-0002 §8 `Mode::Map`. RAM-only for
  content; φ/ψ/status/`field.v1` untouched; Proposition A extended.
- **Own weights.** Offline Python pipeline on fixtures + consented sanitized local graph
  snapshots (no user content, reproducible seeds, byte-identical packs), format
  `gorca.weights.v1` (embedded provenance/licence manifest + sha256, f32 tensors, no code/ONNX),
  operators for learned projection/fusion/enrichment behind the existing 0.7 hooks; new
  calibrated `similarity.v3`; gaps vs hash baseline gated on held-out MRR/P@k; Degtyar packs are
  an optional external adapter kind, never redistributed.
- **Compute.** ADR-0038 completes `gorca-cpu`: f32 dot/axpy/matvec/small GEMM/exp/tanh/sigmoid/
  softmax/top-k, two numeric classes (exact/exact-order vs bounded), exact-preserving screening
  in `gorca-vector`/`gorca-content` (bit-identical outputs), deterministic elementary functions,
  x86 SSE4.1/AVX/AVX2+FMA tiers (AVX-512 conditional on p99 evidence), NEON baseline aarch64,
  CI portable/intermediate/SDE/qemu jobs, lint, safe crate boundary (`unsafe` only in
  `gorca-cpu/src/arch/`).
- **Blocks.** 0.7.1 quick wins → 0.8.0 (0.8a–0.8g: contracts, compute, map, heuristics, runtime,
  weight pipeline) → 0.8.x (runtime weights, plugin hints, grouped Related) → 0.9.0 (0.9a–0.9e:
  recurrent model, experience map + Mode::Map, learned enrichment/hierarchy/gist, RC packaging/
  takeover/onboarding/soak/audit) → 1.0.0 (1.0a–1.0d: blind-user study, per-layer default-on
  decisions, contract freeze, GA validation).
- **No bake-off required now.** A kernel-level bake-off only if tier 2 misses by ≥ 1.5×
  (ADR-0027 §5.3); an experience-model bake-off (linear recurrent vs GRU) only if a reviewer
  finds the linear model competitive on replay metrics (top-1/MRR, checkpoint bytes, p99).

## 2. Audit of the starting point (verified in code)

- **0.7.0 released** (`docs/status.md:3-10`, `CHANGELOG.md` 0.7.0); latest gate
  `gates-20261223T100330Z-u3BRYc` PARTIAL (CB-1..CB-6/CB-8..CB-10 pass; CB-7 partial; reviewer
  re-check cleared all seven must-fix findings).
- **Contracts present:** `gorca-fact-api` + `gorca-model` (SourceDescriptor/Grant/admit/FactPort/
  state machine/EpochBook/TTL; SourceClass Primary/Secondary/Inferred/Annotation; FS-1..FS-12),
  `gorca-fuse` (pure FUSE, strata S-1..S4, taint), `gorca-graph` (GV-1..GV-5), `gorca-represent`
  (exact field `gorca.field.v1`), `gorca-vector`/`gorca-features`/`gorca-content`
  (`fusion.v1`, `similarity.v2`, `enrich.v1`, `related.v2`, `semantic_alt.v1`,
  `gorca.content.v1`), `gorca-core/representation` worker (deadlines 250 ms field/800 ms build/
  50 ms query/250 ms semantic alt; 32 MiB field cache; 96 MiB logical store + 16 MiB content
  overlay), chooser (`ChooserEffect::{MoveTo,CopyText,Speak,JumpTo}` at
  `crates/gorca-core/src/chooser/types.rs:196-209` — **no `RunCommand`**), schema 11
  `[experimental]` (`representation`, `related`, `summaries`, `map_surface`,
  `semantic_graph`, `semantic_alternative`).
- **CPU audit (ADR-0027 status vs code):** CD-0 done (`crates/gorca-cpu/src/*`, 2^k resolver and
  disable tests); CD-1 partial (bench `crates/gorca-cpu/benches/kernels.rs`, `hints.toml` with 3
  entries; CI one job `.github/workflows/ci.yml:65-165`, no disable/SDE/qemu jobs; unsafe lint
  not added); CD-2 three text kernels only (`table.rs:47-55`), AVX2 x86; aarch64 detect-only
  (`arch/aarch64.rs`, 26 lines). **CD-W1/W2 are landed in code**
  (`crates/gorca-plugin-host/src/cache.rs:1-14,183` keys on `precompile_compatibility_hash` and
  treats failed deserialize as a miss) although ADR-0027 §15 says open; CD-W5 unverified. **CD-P
  and CD-B1 remain open.** `gorca-vector` depends only on `smallvec`; `gorca-content` allowed
  only `gorca-vector`+`smallvec` (`xtask/src/deps.rs:119`); neither uses `gorca-cpu` today.
- **Missing for the new vision:** layer registry/descriptors/states; experience and map crates/
  workers; checkpoint formats and reset; navigation augmentation fact groups; `ChooserEffect::
  RunCommand`; weight pack format/training/eval; f32/matrix kernels and CI matrix; schema 12.
- **Prior art facts used:** Orca single GLib thread/O(n) queue/sync D-Bus; Odilia serial cache
  no timeouts; NVDA validity/watchdog; VoiceOver Rotor explicit lists; AccessKit no content model;
  SOM report stability numbers (trust 0.956, 0.008 % moved, 8.5 ms update, GTM 48 % empty,
  t-SNE/UMAP retrain 58–87 % moved); Degtyar defects D-1..D-15 and GB-scale encoders.

## 3. Owner directive → design mapping

| Owner asks | Where implemented/decided |
|---|---|
| Many sources/channels merged into one pipeline | ADR-0039 §3.1–3.2: typed envelopes Fact / Intent / Feedback / Output; L0–L7 DAG; only granted sources write Facts; speech/braille/pointer/keyboard are Intent/Output channels + capability events |
| Presentation owner frontend + Degtyar backend | L4 `gorca-represent` frozen; L3 `gorca-content`; Proposition A extended to map/experience/weights |
| Composable add/remove/swap layers, same contracts | `gorca-layer` registry/descriptors/states; contract versions; swap matrix §3.3; xtask DAG rules |
| Own weights where possible, Degtyar optional | §6: own training pipeline/gates/pack `gorca.weights.v1`; Degtyar adapter external optional; no runtime network |
| SOM/map surface | `gorca-map` + §5; content map 0.8 (`browse.map`), experience map + Mode::Map 0.9 |
| Heuristics → recurrent models trained on user experience, local checkpoints, self-improve | `gorca-exp` §4: heuristics 0.8, GRU 0.9a, checkpoint v1/v2, rollback/reset/privacy |
| Strictly layered independent enable/disable/replace | Flags schema 12, policy chain fallback, independent map/weights/experience keys, off-zero invariant |
| Plugins/extensions augmentation via same pipeline | §3.7: facts groups `nav.*`/`content.*_annotation`, existing vactions/synthetic/patches; no vectors/checkpoints; no WIT bump in 0.8 |
| CPU layer detect/use/fallback, extensible | ADR-0038: kernels, classes, dispatch tiers, CI matrix, boundary; quick wins close CD-1/CD-5 gaps |
| Roadmap 0.8 → 0.9 → 1.0 | §5–§6 below; ADR-0039 §8 |

## 4. Quick wins for 0.7.1 (and first 0.8.0 patch)

Ordered by risk; each is small and disjoint from the 0.8 architecture work.

| Id | Item | Crates/files | Agents | Gate/evidence |
|---|---|---|---|---|
| Q-1 | CHANGELOG typo fix (owner-reported) + release notes sanity | `CHANGELOG.md` | tech-writer | diff review |
| Q-2 | CB-7 residuals: allocation profiler for flag-off zero; snapshot-level repeated-rebuild soak; key→speech under v2 content-worker load; CB-8 full GTK3/GTK4 private-session transcript (or record accepted condition); archive calibration report; fix CB-5 code ablation fixture (duplicate keys per cluster) | `tests/harness/content/**`, `crates/gorca-bench/**`, `docs/reports/**`, `docs/plan/checklists/content-backend.md` | test-engineer, perf-engineer, reviewer | CB-7/CB-8/CB-5 evidence; checklist updated honestly |
| Q-3 | Real-display braille M20 checklist run/record (if hardware available); else keep explicitly unverified | `docs/plan/checklists/braille.md` (+ results) | test-engineer / linux-platform-engineer | signed-off rows or explicit gap |
| Q-4 | DOM-click capability for href-less anchors/@mentions (Telegram): browser doc-source/connector action capability, fail-closed, scope-pinned, no DOM/HTML leakage into facts beyond click target | `crates/gorca-doc-source-atspi/**`, `crates/gorca-model`/`gorca-ext-api` if a new action variant is needed, telegram-web plugin manifest | web-a11y-engineer, linux-platform-engineer, wasm-engineer | private-session test; canary; guide update |
| Q-5 | ADR-0027 §15/§12 status refresh: CD-W1/W2 closed (code `cache.rs`), CD-P/CD-B1 moved to ADR-0038, CD-1 CI matrix tracked in 0.8b1; check whether `xtask hostfeature` covers `target-cpu=native` and close CD-1 lint | `docs/adr/0027-*.md`, `xtask/src/` | architect, tech-writer, test-engineer | docs diff; lint test |
| Q-6 | 0.6/0.7 doc stale-number sync flagged by reviewer S-6 (config-reference/status/guide/ADR as-built) | docs | tech-writer | docs diff |
| Q-7 | Small config/UI fix: `gorca ctl`/config check consistency for new parent warnings if needed before schema 12 | `crates/gorca-config/**` | rust-engineer | config tests |

If capacity allows, Q-2 and Q-4 can ship in 0.8.0 instead; they are listed for 0.7.1 because they
reduce known disclosure debt before new preview flags arrive. Braille/Telegram hardware/runtime
checks depend on owner hardware/session and may remain recorded as open.

## 5. Block breakdown

### 5.1 0.8.0 — "Layered contracts, compute completion, experience heuristics, content map, weight pipeline"

Scope: ADR-0038 (compute) + ADR-0039 (layers, heuristic experience, content SOM, weight pipeline
v1, schema 12). All off by default; safe mode off; restart; no default bindings; no auto
speech/braille.

| Slice | Content | Disjoint crates/files | Agents | Depends | User-visible increment | Tests / goldens / evidence |
|---|---|---|---|---|---|---|
| **0.8a** Layer contracts & registry | New `gorca-layer` crate (LayerKind/Id/Descriptor/State/DegradeCode/ContractId/CONTRACT versions/budgets); version constants in fact/graph/content/field/pres/output crates; `ChooserEffect::RunCommand`; navigation fact groups `nav.quicknav_hint`, `nav.landmark_hint`, `content.description_annotation`, `content.image_alt_annotation` in `gorca-model` codes + `gorca-ext-api` generated copy + equality; xtask layer DAG + std::arch/target_feature lint + `gorca-cpu` in NEUTRAL/TOKIO_FREE/allowlists; `docs/design/layers.md`; contract conformance tests | `crates/gorca-layer/**` (new), `crates/gorca-model/src/sem/codes.rs`, `crates/gorca-ext-api/**`, `crates/gorca-core/src/chooser/types.rs` (effect only), `xtask/src/deps.rs` (+ rules), `docs/design/layers.md` | architect (spec), rust-engineer, wasm-engineer (ext-api codes/SDK), test-engineer | — | None yet (foundation) | deps rules pass; conformance tests; generated code equality; no behavior change; flag-off transcripts unchanged |
| **0.8b1** CPU kernel foundation | ADR-0038 f32 modules (`vector`, `matrix`, `elem`, `topk`, `AlignedF32`), `KernelClass`, deterministic elementary functions, microbenches, `hints.toml`, CI matrix (portable/intermediate/SDE/qemu), lint verification, `docs/design/cpu-kernels.md`, ADR-0027 §15 refresh | `crates/gorca-cpu/**` (src/arch/**, defs/**, benches/**, hints.toml, tests/**), `.github/workflows/ci.yml`, `xtask/src/deps.rs` (lint only) | asm-simd-engineer, test-engineer, reviewer | 0.8a | `gorca doctor` CPU kernel/class table; no content change | CD-B0/B2/5/6/7/T1/T5/T9; 0 SIGILL under SDE `-nhm`; portable job; fuzz `cpu_f32_equiv` |
| **0.8b2** Exact-preserving fast scans | `knn_screen_exact` in `gorca-vector`; fused/view screening in `gorca-content`; exact rescore; bit-identical goldens under all disable profiles; perf A/B | `crates/gorca-vector/**`, `crates/gorca-content/src/{similarity,rank,fusion,views}.rs` (numeric calls only), `crates/gorca-bench/**` | rust-engineer, perf-engineer, reviewer | 0.8b1 | Faster Related/content on AVX2 hosts, identical results | CD-T8 fuzz ≥10^5 near-ties; 0.7 goldens byte-equal; fused scan 10k/100k p99 report |
| **0.8b3** Profiles & CPU evidence | CD-P profile (PX-7 storm/typing echo/browse + content scan/SOM/GRU), CD-B1 v3-vs-default, hints refresh, final ADR-0038 report | `docs/reports/**`, `crates/gorca-cpu/hints.toml`, benches | perf-engineer, asm-simd-engineer, test-engineer, tech-writer | 0.8b1–b2 | — | CD-P report; CD-B1 report; hints freshness; end-to-end deltas |
| **0.8c** `gorca-map` pure SOM | New neutral crate: `MapConfig` (grid rule, topology, PCA fixed-sign init, batch schedule 30 iters σ side/2→0.5), anchored incremental + hysteresis, `MapLayout`/`MapSurface`, BMU via `gorca-cpu`, fallback rules, QE/TE/trust/empty/load metrics, deterministic goldens + Python reference + testvec, property tests, benches | `crates/gorca-map/**` (new), `tools/research/representation/som_reference.py`, `crates/gorca-testkit/fixtures/map/**`, `crates/gorca-bench/**` (map benches) | math-researcher (reference/metrics), rust-engineer, asm-simd-engineer (kernel use), perf-engineer | 0.8b1, 0.8a | None yet (pure math) | SOM testvec 1e-6/exact assignments; anchored/hysteresis props; trust@10/QE/TE gates on fixtures; 2k build/update targets |
| **0.8d** `gorca-exp` heuristics + codec | New neutral crate: `ExpEvent` schema/features (text-free, fixed-size), context key/table bounds, `exp.heur.v1` scoring (prior/freq/recency/transition/outcome, integer), shrinkage blend, `gorca.exp.v1` codec (magic/version/sha256, 0600 writer helpers), migration/rollback/reset semantics, `ExplainRecord`, Python reference/goldens, replay evaluation helper | `crates/gorca-exp/**` (new), `tools/research/experience/reference.py`, fixtures, `crates/gorca-bench/**` (micro) | rust-engineer, math-researcher (heuristic/cold-start math), test-engineer | 0.8a | None yet (pure math) | Goldens; determinism given state+day; cold-start = baseline order; checkpoint codec malware/fuzz/corrupt tests; no text fields in schema |
| **0.8e** Core runtime + schema 12 | Experience collector/worker (ring buffer bounded bytes, heuristic store, checkpoint I/O on blocking thread, cancellation, counters), content map worker (builds from `node_views`), chooser sources `info.suggestions` + `browse.map`, `RunCommand` validation, `experience.reset` with confirm, schema 12 keys + effective rules + safe mode + stamp-only 11→12 migration + fixture + config check warnings, i18n en/ru + `report.*` keys, diagnostics/explain, `RuntimeGate`/layer states, no default bindings, flag-off zero | `crates/gorca-core/src/experience/**` (new), `crates/gorca-core/src/map/**` (new), `crates/gorca-core/src/chooser/sources/{suggestions,map}.rs`, `crates/gorca-core/src/commands/**`, `crates/gorca-config/**`, `crates/gorca-daemon/**`, `crates/gorca-i18n/**`, `tests/**` | rust-engineer, test-engineer, tech-writer | 0.8c, 0.8d | Behind flags: `info.suggestions` lists context commands ordered by habits; `browse.map` lists SOM cells; `experience.reset`; explicit only | Private-session en/ru; flag-off byte equality; canary: zero events for secret/private/password/terminal; zero checkpoint canary; corruption/rollback tests; latency (suggest ≤10 ms p99, map build targets); report.* quick toggles |
| **0.8f** Own weights pipeline v1 + pack codec | Python training/eval (`tools/research/weights/`): deterministic feature extraction mirror, corpora from fixtures + consented sanitized snapshots, seed/reproducibility, contrastive + L_mask + intrinsic role objective, held-out per-language MRR/P@k/1-NN/degraded gates; `gorca.weights.v1` codec/verifier in `gorca-content` (magic, JSON header, aligned f32 tensors, sha256, manifest, Degtyar adapter kind); learned projection/fusion/enrichment operators (explicit mask, deterministic); `similarity.v3` calibration; fallback closed-form when pack absent; explain records pack id/version; `learned_weights` flag wiring (runtime activation may ship 0.8.1) | `tools/research/weights/**`, `crates/gorca-content/src/{weights,learned,similarity}*.rs`, `crates/gorca-content/src/lib.rs`, fixtures/goldens, `docs/**` | math-researcher, python-engineer, rust-engineer, perf-engineer, reviewer | 0.8a, 0.8b | Optional learned-weight pack (off by default), only if gate passes; otherwise pipeline + report only | Pack hash reproducible; tamper/dim/version fail closed; operator golden vectors vs Python; similarity.v3 calibration report; MRR/P@k CI excluding zero; no network test; licence/provenance manifest audit |
| **0.8g** Evidence, docs, acceptance | Gates for 0.8 (LC-G1..G10 subset, ADR-0038 CD gates), private sessions, canaries, memory/checkpoint budgets (≤4 MiB/scope, ≤16 MiB total), docs: user guides (suggestions/map/experience/weights), config-reference schema 12, status/phase-3/decisions, release notes, checklist | `docs/**`, `tests/harness/**`, `crates/gorca-bench/**`, evidence dirs | test-engineer, perf-engineer, reviewer, tech-writer | 0.8e, 0.8f | Release 0.8.0 preview | Gate run kept (incl. failed/loaded runs per PR-10); reviewer audit |

**Sequencing and smallest useful first slice.** 0.8a → 0.8b1 → 0.8b2 (parallel 0.8d, 0.8c after
b1) → 0.8e (after c+d) → 0.8f (after a+b; can run parallel to 0.8c/d/e) → 0.8g. Minimum useful
0.8.0 = **0.8a + 0.8d + 0.8e (heuristics)**; content map (0.8c) and weights (0.8f) are next and
may slip to 0.8.1 without schema change (their keys are reserved in schema 12). Recommended
0.8.0 release = a, b1–b3, c, d, e, g; f ships as pipeline + gated optional pack.

### 5.2 0.8.x follow-ups (no new schema keys unless noted)

| Slice | Content | Crates/files | Agents | Depends | Exit |
|---|---|---|---|---|---|
| 0.8.1a | Runtime activation of learned weights if 0.8f gate passed (`learned_weights` effective + pack install/verify CLI `gorca weights`); filtered fallback | `crates/gorca-core/src/representation/**`, `crates/gorca-daemon/**`, `crates/gorca-content/**`, docs | rust-engineer, test-engineer, perf-engineer | 0.8f | Flag-off identical; pack load/verify tests; latency/memory gates |
| 0.8.1b | Plugin navigation hints runtime: elements list/suggestions consult `nav.quicknav_hint` with provenance/hedging; annotation description explicit command; no auto speech; revocation invalidates | `crates/gorca-core/src/chooser/**`, `commands/**`, `gorca-plugin-host`/SDK generated codes, `wasm-engineer` | web-a11y-engineer/wasm-engineer, rust-engineer, test-engineer | 0.8a, 0.8e | Fixture plugin hints; taint/hedging; never overrides observed; canary |
| 0.8.1c | Grouped Related by structural sections (deterministic; sections first, no SOM required) | `crates/gorca-core/src/chooser/sources/related.rs`, i18n, tests | rust-engineer, test-engineer | 0.7 | Golden categories; no score spoken |
| 0.8.2 | 2-hop content semantic alternative evaluation (offline first; only active if gate) + experience feedback refinements | `gorca-content/src/semantic.rs` (eval), core flags if promoted | math-researcher, rust-engineer, test-engineer | 0.8.1 | Eval report; no flag change without ADR amendment |

### 5.3 0.9.0 — "Recurrent experience model, experience map + full map surface, learned enrichment, release candidate"

| Slice | Content | Disjoint crates/files | Agents | Depends | User-visible increment | Gates |
|---|---|---|---|---|---|---|
| **0.9a** GRU experience model | `gorca-exp` model: features/embeddings, GRU h=32 (config 32/64), masked candidate head, RAM replay (≤4 MiB, never persisted), truncated BPTT T=16/B=16 Adam canonical, chunked/preemptible training worker, validation guard/rollback (disable model on divergence), `gorca.exp.v2` checkpoint (weights+moments+aggregates, atomic/rotation/load-verify), explain attribution, cold-start shrinkage, offline replay eval harness, `experience_model` flag | `crates/gorca-exp/src/{model,train,features,checkpoint}.rs` (new), `crates/gorca-core/src/experience/**` (training worker), `crates/gorca-bench/**`, fixtures/replay corpora, `tools/research/experience/model_reference.py` | math-researcher, rust-engineer, asm-simd-engineer (matvec kernels), perf-engineer, test-engineer | 0.8e | Behind flags: suggestions ordered by learned habits after enough local data; heuristics fallback; rollback on bad training; reset | LC-G5 replay top-1/MRR CI; predict ≤100 µs p99; checkpoint bytes/hash canonical; corrupt/NaN/disk-full tests; canary (no text/trace in file); flag-off identical |
| **0.9b** Experience map + Mode::Map | Context SOM (reuse `gorca-map`) with per-cell command counts persisted in `gorca.exp.v2`; full ADR-0002 §8 `Mode::Map` state machine for content and experience maps (Overview/Members, arrows skip empty, zoom sub-map, where-am-I, lens, optional cues with speech fallback); `map.*` commands provisional/no default bindings; `browse.experience_map`; `experience_map` flag; map cell labels privacy-resolved live; anchored update/hysteresis; deadlines/cancel; last-ready generation | `crates/gorca-map/**` (extensions if needed), `crates/gorca-exp/**` (context SOM), `crates/gorca-core/src/map/**` (Mode::Map), `chooser/**`, `commands/**`, `i18n`, tests | math-researcher, rust-engineer, test-engineer, perf-engineer, tech-writer | 0.8c, 0.9a | Full map navigation over content and habit maps behind flags; explicit commands only | LC-G6 map metrics; Mode::Map state-table tests; navigation O(1); empty-cell skipping; scope-gone exit; canary members/labels; en/ru |
| **0.9c** Learned enrichment, hierarchy/gist, plugin hints, 2-hop alt | Learned attention/enrichment operators (v2 pack), `similarity.v4` calibration, Degtyar adapter validation path, deterministic Louvain/structural community helper + grouped Related, `browse.gist` extractive MMR (reserved command; scope/length disclosure; no redacted content), plugin hints runtime if not 0.8.1, 2-hop content alternative evaluation, combined offline evaluation harness (Degtyar IR/recovery + `D(A)` + latency) and study protocol | `crates/gorca-content/src/{learned,enrich,rank,hierarchy,gist,eval}.rs`, `tools/research/**`, `crates/gorca-core/src/chooser/sources/**`, `commands/**`, `i18n`, docs | math-researcher, rust-engineer, wasm-engineer/web-a11y-engineer (plugin hints), test-engineer, perf-engineer | 0.8f, 0.8.x | Optional learned enrichment pack if gated; grouped Related; explicit gist; plugin hints with provenance | MRR/P@k gains vs hash; hierarchy determinism; gist determinism/no secret/expand; protocol approved; all goldens |
| **0.9d** Release candidate product work | Debian packages + apt repo (source/binary packages, reproducible/signed builds), GNOME screen-reader switch takeover with reversible Orca handover, Orca settings import, first-run tutorial (chooser-based), command reference/user guide, 72 h soak, security and licence audit, blind-user study protocol/cohort preparation. **Prerequisite:** ADR-0012 (distribution) and ADR-0020 (packaging/signing/store) are not yet written; architect writes them before slice start | `debian/**`, `tools/release/**`, units, `crates/gorca-daemon/**` (first-run/import), `crates/gorca-settings/**` or doc app, `docs/user-guide/**`, `tests/harness/soak/**`, `docs/adr/0012,0020` | linux-platform-engineer, release engineer, rust-engineer, tech-writer, test-engineer, perf-engineer, architect | — (parallel; uses 0.8/0.9 runtime as-is) | Installable RC: apt package, switch takeover, tutorial, guide, soak evidence, audit | Install→speech ≤10 s fresh VM; switch 20× no fight; uninstall restores Orca; tutorial en/ru; piuparts/lintian; H5 72 h soak; audit report |
| **0.9e** RC evidence & acceptance | Combined RC gate run, checklists, docs, ADR implementation notes, release notes, study protocol sign-off | `docs/**`, `tests/harness/**`, evidence dirs | test-engineer, perf-engineer, reviewer, tech-writer | 0.9a–d | 0.9.0 RC | RC checklist; no open security/crash; gates on quiet host (PR-10) |

### 5.4 1.0.0 — General availability

| Slice | Content | Agents | Depends | Gate |
|---|---|---|---|---|
| **1.0a** Blind-user study | Pre-registered study on real apps/tasks (en/ru): linear/navigation baseline vs preview surfaces; `D(A)` and ILT/IRS/FASR/SCI/MRE/NASA-TLX mapped with explicit boundaries; content/related, semantic alt, experience suggestions, content/experience maps, learned weights; privacy/trust; TOST/equivalence where claimed; thesis/Degtyar numbers not targets | test-engineer, architect, owner cohort | 0.9e | Protocol approved; analysis report; no overclaiming |
| **1.0b** Per-layer default-on decisions | Independent owner decisions per layer (representation, related, semantic_alternative, content map, experience heuristics, experience model, experience map, learned weights, plugin hints): default-on only with study + latency/privacy/gate evidence; inconclusive stays opt-in; kill switches, reset, explain retained; config promotion out of `[experimental]` with migration | owner, architect, orchestrator | 1.0a | Decision log rows; config migration; default transcripts/goldens updated only where decided |
| **1.0c** Contract freeze 1.0 | Layer contracts/versions 1.0; WIT/extension interface freeze + deprecation policy; config/checkpoint/pack/export migration matrix; conformance suite; docs; remove/retire superseded preview exceptions only with migration | architect, tech-writer, test-engineer | 1.0b | Conformance suite; migration fixtures; docs complete en/ru |
| **1.0d** GA validation | 72 h soak, upgrade/downgrade/uninstall, apt GA/signed repo, licence/security/privacy audits, no open crash/silence/security bug, all gates on quiet-host procedure, command reference/guide, release notes | test-engineer, perf-engineer, reviewer, tech-writer | 1.0c | GA checklist; all gates green; audit sign-off |

### 5.5 Suggested parallel lanes (max 3 workers in flight)

- **Lane A (compute):** 0.8b1 → 0.8b2 → 0.8b3 (asm-simd/perf/test) — independent of runtime UI.
- **Lane B (map/exp pure):** 0.8c (map) and 0.8d (exp heuristics) in parallel after 0.8a/0.8b1;
  then 0.8e runtime; 0.9a model; 0.9b map mode.
- **Lane C (weights):** 0.8f pipeline/codec/operators after 0.8a/0.8b1; can run alongside B.
- **Lane D (RC product):** 0.9d packaging/takeover/tutorial/soak starts once 0.8.0 ships (or
  earlier for ADR-0012/0020 drafting); independent files from A–C.
- 0.7.1 quick wins (Q-1..Q-7) run before or alongside 0.8a in disjoint docs/tests files; Q-4
  (DOM click) touches web/doc-source files and should not overlap 0.8a's `gorca-model`/`ext-api`
  edits without coordination.

## 6. Benchmarks, quality metrics and gates summary

| Area | Metrics | Gates / evidence |
|---|---|---|
| Content/output invariance | Field/VV/content goldens, export bytes, transcripts | Byte-identical with all new layers on; flag-off identical (LC-G2/G10) |
| Latency | key→speech p99 (<15 ms); Δp99 ≤0.2 target/≤0.5 ceiling; suggestion ≤10 ms p99 warm/50 ms deadline; predict ≤100 µs p99; SOM build 2k ≤100 ms p95 (2 s deadline), 10k ≤500 ms, update ≤200 ms; checkpoint no reader stall; content deadlines unchanged | Quiet-host procedure with load/governor recorded; failing/loaded runs kept |
| Content fast kernels | CD-B0 ≤3 ns; CD-B2 ≥2× median; CD-5 ≤+5 % short input; CD-T8 exact-preserving screening bit-identical | ADR-0038 §2.8; baseline 0.7 fused 1.886/13.276 ms, content query 15.083 ms |
| Memory/disk | Field cache 32 MiB; content store 96 MiB logical + 16 MiB overlay; content map ≤2 MiB RAM; experience checkpoint ≤4 MiB/scope, ≤16 MiB total, RAM replay ≤4 MiB; weight pack ≤16 MiB target (hard cap 64 MiB); RSS/VmHWM reported separately | Budgets in slices; flag-off zero allocation profiler (CB-7 residual) |
| Experience quality | Held-out replay: next-command top-1/top-3, MRR, log-loss vs static baseline/heuristic; 95 % bootstrap CI; cold-start fallback; validation rollback | LC-G5; study at 1.0 |
| Map quality | SOM goldens (1e-6 canonical, exact assignments), QE/TE/trust@10/empty/load vs 2026-10-12; anchored drift/hysteresis; fallback small scopes | LC-G6; ADR-0002 §8 state tables |
| Weights | Held-out ru/en MRR@10/P@5/Recall@10/1-NN/degraded masks; no regression vs hash; gain CI excludes 0; reproducible pack hash; tamper/version fail closed | LC-G7; 0.8f gates; similarity.v3 calibration report |
| Privacy | Canary bytes zero in checkpoints/maps/exports/logs/diag; zero events for excluded contexts; flag-off zero; safe mode off; reset purge | LC-G3; CB-style canary runner extended |
| Failure/cancel | Fault injection worker panic/timeout/SIGSTOP/kill, corrupt/future/truncated checkpoint, disk full, NaN/divergence, map abort, plugin revoke; stale-drop | LC-G8; no reader stall/crash; counters; explicit notice only |
| Explainability | Every suggestion/map/alt has explain record; no scores spoken; en/ru | LC-G9 |
| Output neutrality | No new default bindings; no auto speech/braille; new notices have `report.*` keys + quick toggle | LC-G7/G10; owner rule |

## 7. Risks, deferred items and mitigations

1. **Privacy of behavioural metadata.** Even integer-coded events reveal habits. Mitigation:
   default off; per-user opt-in; hashed scope keys; aggregates/weights only; RAM-only replay; 0600
   dir/file; no network/export; reset; canary; encryption open question.
2. **Learning harms instead of helps** (sparse data, feedback loops). Mitigation: heuristic
   stage, shrinkage blend, validation guard/rollback, explicit chooser only, exploration off,
   reset; study at 1.0; default-on independent per layer.
3. **SOM instability/noise.** Anchored update + hysteresis, last-ready generation, debounce,
   structural fallback for small scopes; measured metrics; no default bindings.
4. **Scope/time growth** (0.8/0.9 features plus RC product work). Smallest slices first; map/
   weights can slip to 0.8.x; packaging ADRs 0012/0020 needed for 0.9; study may keep layers opt-in.
5. **Numeric divergence / kernel bugs.** ADR-0038 classes, exact-preserving screening, canonical
   training/goldens, SDE/qemu CI, fuzz; no AVX-512 default.
6. **Plugin hints misleading.** Taint/hedging/provenance; never override observed; revocation;
   explicit surfaces; no vector/checkpoint access; no WIT bump without semver policy.
7. **Checkpoint corruption/migration.** Atomic write, checksum, generation rotation, pure
   migration, fail-closed fallback, keep untouched files, reset.
8. **CI resource constraints** (SDE download, aarch64 cross-build). Jobs designed; if unavailable,
   document manual procedure and do not claim coverage.

**Deferred:** checkpoint encryption (Secret Service key management); small trained encoders;
OCR/pixels (ADR-0002 §10/M24); abstractive summaries/VLM; HNSW/ANN; AVX-512/AVX10.1 kernels
without p99 evidence; f16/int8 kernels; cross-device/cloud/federated learning (rejected); any
adaptive default reading order; default-on before 1.0.

## 8. Decisions requested (owner; full tables in ADR-0039 §13 and ADR-0038 §6)

1. **Schema 12 keys and command names** (`info.suggestions`, `browse.map`,
   `browse.experience_map`, `experience.reset`), all off by default, no default bindings.
2. **Experience retention/encryption:** aggregates + weights only, RAM replay ≤4 MiB, 4 MiB/scope,
   16 MiB total, 0600, hashed scope keys; is Secret-Service encryption required in 0.9 or deferred?
3. **Adaptive surfaces scope:** explicit suggestions chooser + map/elements provenance only; no
   adaptive reading/elements/Related reordering without evidence.
4. **Map timing:** content map chooser 0.8.0; full Mode::Map + experience map 0.9.0; default-on
   only after 1.0 study.
5. **Own weights:** corpus policy/licence (GPL-3.0-or-later pack with provenance, fixtures +
   synthetic + consented sanitized local snapshots), Degtyar adapter external optional, pack
   only if gate passes.
6. **Model architecture:** GRU h=32 default (64 configurable) vs linear recurrent; optional
   bake-off only if competitive on replay criteria.
7. **0.8.0 minimum scope** if capacity tight: 0.8a + 0.8d + 0.8e; map/weights to 0.8.1.
8. **0.9 RC prerequisites:** architect writes ADR-0012/0020 before 0.9d.
9. **CPU (ADR-0038 §6):** AVX-512/AVX10.1 stay conditional; gemm-small deferred unless profile
   shows need; SDE/qemu CI fallback if runner cannot run them.

## 9. Evidence index

- **Primary inputs read:** `<repo>/CLAUDE.md`; `docs/status.md`; `docs/plan/phase-3.md` §1.1;
  `docs/adr/0002-multimodal-perception-layer.md` §8–§9; `0024-fact-sources-contract.md`;
  `0027-runtime-cpu-feature-dispatch.md`; `0028`, `0029`, `0031`, `0032`, `0034`, `0036`,
  `0037` (key sections); `docs/reports/2026-12-23-math-researcher-degtyar-070.md`;
  `docs/reports/2026-12-22-math-researcher-dissertation-060.md` (via memory + cited sections);
  `docs/reports/2026-10-12-multimodal-vectors-som.md` §6/§10;
  `docs/reports/2026-12-23-reviewer-block070.md`; `CHANGELOG.md` 0.7.0;
  `docs/plan/checklists/content-backend.md`; `docs/config-reference.md`; `.claude/agent-memory/architect/`.
- **Code verified on `main`:** `crates/gorca-cpu/src/{lib,feature,table,registry,arch/*}.rs`,
  `hints.toml`, `tests/audit_review.rs`; `crates/gorca-vector/src/lib.rs` + `Cargo.toml`;
  `crates/gorca-content/src/{lib,views,similarity,enrich,rank,semantic,export}.rs`;
  `crates/gorca-features/src/{privacy,hash,encoder,views,store}.rs`;
  `crates/gorca-fact-api/src/*`; `crates/gorca-core/src/{fact_runtime.rs,representation/*,chooser/types.rs}`;
  `crates/gorca-plugin-host/src/cache.rs`; `crates/gorca-config/src/settings.rs` `[experimental]`;
  `xtask/src/deps.rs`; `.github/workflows/ci.yml`.
- **Measured/computed numbers cited (not re-measured in this pass):** 0.7 gate
  `gates-20261223T100330Z-u3BRYc`; 0.7 latency (CHANGELOG); 0.6/0.7 quality and memory; SOM
  report §6.2–§6.4; Degtyar parameter/complexity checks (DEGTYAR-070 §2.3).
- **No implementation code written, no commands run against the live session, nothing committed.**
