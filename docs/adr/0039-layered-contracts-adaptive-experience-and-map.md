# ADR-0039: Layered channel contracts, adaptive experience and map layers (0.8.0–1.0)

- **Status:** Accepted (r1, 2026-12-23; r2 default-on as-built note 2026-12-25, see §2/§7 and
  `docs/decisions.md`; as-built notes in §15). Block 0.8.0 slices 0.8a–0.8f are
  implemented and released in 0.8.0; the must-fix round is done; final gate evidence is
  recorded (`gates-20261223T184002Z-TAZPkX`, overall PARTIAL: LC-G1/G2/G3/G10 pass, LC-G4..G9
  partial, and LC-G7's held-out quality gate fails — the bundled weights pack is
  non-qualified and must not ship/enable in production; the final weights gate test passes and
  emits `GATE_W1_PACK_NOT_QUALIFIED`); reviewer re-check is complete (M1/M3/M4/M5/M6 fixed,
  M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed) and the block was released on
  2026-12-23; 0.8.1/0.9/1.0 blocks are planned and not implemented. Design and release
  blocks after 0.7.0.
- **Date:** 2026-12-23
- **Deciders:** architect (layers, contracts, privacy, determinism, release blocks); owner for the
  open questions in §13; orchestrator for scope and slice sequencing; reviewer for the
  privacy/truth-separation audit.
- **Amends:** ADR-0024 (adds navigation-augmentation fact groups and the layer/envelope taxonomy;
  the fact contract, admission, FUSE and invariants FS-1..FS-12 are unchanged), ADR-0028/0029/0031/
  0032 (plugins/extensions contribute through facts, virtual actions, synthetic nodes and input
  policy; no core special cases; no WIT bump in 0.8), ADR-0036 (activates the reserved
  `experimental.map_surface` key; `phi`/`psi`/`req.v1`/`wt.v1`/`gorca.field.v1` unchanged),
  ADR-0037 (`similarity.v2`, `fusion.v1`, `enrich.v1`, `related.v2` unchanged; weight packs bump
  versions; no truth fed from backend/map/experience), ADR-0034 (chooser becomes the first surface
  for suggestions/map; adds `ChooserEffect::RunCommand`), ADR-0002 §8 (MapSurface/SOM design is
  implemented here behind flags and the blind-user study gate), ADR-0013 (supervision/diagnostics
  counters; optional layers degrade), ADR-0016 (`[experimental]` classification), ADR-0038
  (numeric kernels used by content/map/exp), ADR-0005/appendix (schema 12 keys, new explicit
  commands, no default bindings in preview; superseded by schema 13 r2 default-on flags and
  preset quick-access chords).
- **Related:** `docs/reports/2026-12-23-architect-block080-plan.md` (slice plan, quick wins);
  `docs/reports/2026-12-23-math-researcher-degtyar-070.md`; `docs/reports/2026-12-22-math-researcher-dissertation-060.md`;
  `docs/reports/2026-10-12-multimodal-vectors-som.md`; `docs/reports/2026-10-12-architect-prior-art.md`;
  `docs/adr/0002-multimodal-perception-layer.md` §8–§9; `docs/adr/0024-fact-sources-contract.md`;
  `docs/adr/0027-runtime-cpu-feature-dispatch.md`; `docs/adr/0037-content-backend-070.md`;
  `docs/status.md`; `docs/plan/phase-3.md`; `docs/decisions.md`.
- **Milestone:** blocks 0.8.0 (slices 0.8a–0.8g), 0.8.x follow-ups, 0.9.0 (0.9a–0.9e), 1.0.0
  (1.0a–1.0d).

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-23 | Proposed. Post-0.7.0 architecture: stable layered contracts and envelopes for all channels; optional experience (heuristics → GRU → checkpoints) and SOM/map layers; own weight packs and offline training gates; privacy/determinism/isolation rules; schema 12; block breakdown 0.8.0/0.9.0/1.0.0. |
| r2 | 2026-12-25 | As-built amendment (not a design change): schema 13 defaults the preview/experience/plugin/vaction flags on (kill switches retained, safe mode still forces experimental off; `learned_weights` stays false, scheduler stays `labels`); presets bind quick-access chords; stale-while-rebuild representation cache per ADR-0036 r1.3. See §7 r2 note and `docs/decisions.md`. |

## 1. Context

### 1.1 Owner directive (2026-12-23)

The owner's new vision is a layered, contract-driven screen reader:

1. Data arrives from many **sources and channels** — AT-SPI, AccessKit, browser add-ons, plugins,
   speech/braille/pointer/keyboard and any future channel — and is merged into one common
   pipeline that other layers and actions consume.
2. The **presentation layer** remains the owner's frontend (Nekrasov model: `phi`/`psi`, coverage,
   chooser); the **content backend** remains Degtyar's (views, masks, fusion, similarity,
   enrichment).
3. Everything is **composable**: layers can be added, removed or replaced while contracts stay
   the same.
4. Build **own weights** where possible (Degtyar weights may be used, licences are not a blocker,
   but computing our own is more interesting).
5. Add **Kohonen SOM / map surface**, heuristics, and models that can be **recurrent**, able to
   train on user experience/actions (navigation habits differ: headings, lists, checkboxes,
   images, arrow-key taps, etc.), save **checkpoints locally** so each user's experience is unique
   and the system self-improves; strictly layered, each piece enabled/disabled/replaced
   independently.
6. **Plugins/extensions are augmentation data** for navigation/control through the same pipeline,
   not core special cases.
7. Finish/extend the **CPU layer** (ADR-0038): detect the CPU, use available instructions for
   vector/matrix math, portable/emulation fallback.
8. Roadmap 0.8 → 0.9 → 1.0 follows these principles and best practices for channels, contracts,
   separation and maintenance.

### 1.2 What exists on `main` at 0.7.0 (verified)

| Area | State | Constraint for this ADR |
|---|---|---|
| Source/fact pipeline | `gorca-fact-api` (SourceDescriptor/Grant/admit/FactPort/source state machine/EpochBook/TTL), `gorca-fuse` (pure FUSE, S0–S4 strata, taint), core `fact_runtime.rs` wired into app/doc writers; AT-SPI + AccessKit-file connectors; browser bus not live; ADR-0024 invariants FS-1..FS-12 | Everything that contributes node data must pass this contract; no new side pipeline and no core special case |
| Plugins/extensions | WIT `gorca:ext@0.11` + plugin WIT 0.11; facts import (`assert`/`retract`, five fact-target variants, snapshot-token basis), patches S1, virtual actions (ADR-0028), synthetic nodes (ADR-0029), input policy (ADR-0032), trust tiers/grants/strikes | Augmentation enters as facts/actions/synthetic nodes; no vector or checkpoint access |
| Snapshot | `gorca-graph` GV-1..GV-5: `GraphSnapshot` CSR, `NodeFeatures` ≤ 64 B, 8 `EdgeKind`s, deterministic 2601 B export | Snapshot schema stays; content/map/experience outputs are separate overlays |
| Content backend | `gorca-content` (5 views/masks, `fusion.v1` D=512, `similarity.v2`, `enrich.v1`, `related.v2`, `semantic_alt.v1`, eval/explain/export), `gorca-features` (privacy eligibility, keyed encoders, 96 MiB store), `gorca-vector` (scalar exact), core representation worker | Off by default in r1, default-on with kill switch in schema 13 r2 (see §7 r2 note); lazy kNN; RAM-only; no persistence/model in 0.7; truth-separation Proposition A |
| Presentation field | `gorca-represent` exact integer `phi`/`psi`/statuses/`req.v1`/`wt.v1`/`field.v1`, `M*`, `D(A)`; 0.6 goldens | Frozen; backend/map/experience never write it |
| Presentation/UI | Chooser (`ChooserSource`, `ChooserEffect::{MoveTo,CopyText,Speak,JumpTo}`), commands/keymap/profiles, PresIr, speech/braille/cues, pointer; `report.*` fields are per-announcement | No auto announcements; new explicit commands; `RunCommand` effect is missing |
| Experience/adaptation | Does not exist | New layer |
| Map/SOM | ADR-0002 §8 design only; `experimental.map_surface` reserved; 2026-10-12 SOM report + testvec recipe; no crate | New pure crate + worker + mode |
| CPU compute | `gorca-cpu` 3 text kernels, AVX2 only; ADR-0038 completes f32/matrix kernels | New layers use `gorca-cpu` safe wrappers only |
| Config | Schema 11 `[experimental]` (representation, related, summaries, map_surface, semantic_graph, semantic_alternative), Base/privacy/restart/safe-off, stamp-only migrations | Schema 12 extends |
| Gates | 0.7 final gate PARTIAL: CB-7 residuals (allocation profiler, rebuild soak), CB-8 full GTK daemon partial; 0.6→0.7 field/content goldens; key→speech Δp99 0.027 ms | New layers add gates; flag-off byte equality |

### 1.3 Prior art and failures that shape the design

- **Orca** (`refs/orca/src/orca/orca.py:267`, `event_manager.py:102-106,244-335`,
  `ax_cache_manager.py:797-800`, `speech_manager.py:463`; summarized in
  `docs/reports/2026-10-12-architect-prior-art.md` §1): single GLib thread, O(n) priority queue
  scans, synchronous D-Bus with nested main loop, global cache flushes, per-app script logic.
  → Optional layers never run on the Reader/key path; one supervised worker per layer; deadline +
  cancellation on every call; no global flush on learning events.
- **Odilia** (`refs/odilia/README.md:11-14`): serial cache actor with no timeouts, cache
  correctness bugs, no speech cancel. → Bounded worker messages; pure math crates with goldens;
  revocation/epoch drops and cancels; no secondary index in event dispatch.
- **NVDA** (`refs/nvda/source/eventHandler.py:186-218`, `watchdog.py:47-56`): validity at push,
  pending counters, watchdog; in-process virtual buffers have no Linux AT-SPI equivalent.
  → Latest-wins/stale-drop and watchdog discipline; suggestions computed only on explicit command,
  never in reading.
- **VoiceOver** (public docs): Rotor/Activities are explicit user-invoked, bounded lists.
  → Adaptive orderings and maps are explicit chooser/mode surfaces; never hidden ranking in
  reading; never auto speech.
- **AccessKit/Newton**: tree updates, no content/vector model; prototype has no security.
  → Connector-neutral snapshot inputs; no vectors in connectors/WIT; privacy is gorca's.
- **AT-SPI2**: noisy events, typed relations, blocking calls; no similarity/model.
  → Existing ingress/connector structure; no extra IPC on hot path.
- **Map prior art** (`docs/reports/2026-10-12-multimodal-vectors-som.md` §6): SOM had the best
  trustworthiness (0.956 at 8×8 on 1,864 items), anchored incremental + hysteresis gave 0.008 %
  moved untouched items/step and 8.5 ms p50 updates, while t-SNE/UMAP retrain destroyed the mental
  map and GTM left 48 % cells empty; Hamerly bounds were a useless certificate under distance
  concentration — stability is a policy. → SOM batch build + anchored/hysteresis updates.
- **Degtyar** (`docs/reports/2026-12-23-math-researcher-degtyar-070.md`): four frozen encoders
  (GB-scale, licences/hardware unreported [U]), learned projections, masked fusion, similarity
  graph, modality-separated one-step enrichment, Louvain → 5×5 SOM → edge walk; defects D-1..D-15
  (finite-shift masked softmax, self-loops, unmasked missing neighbour modality, `tau=0.6` not
  portable, label-leak protocol, unspecified SOM/Louvain parameters, full-index neighbours not
  recovering truth). Own weights trained on our own corpora are preferable; Degtyar weights are
  an optional external adapter only.

### 1.4 Binding constraints

- **R3 / never block:** optional layers never run on the key→speech path; every cross-layer call
  has an absolute deadline; Reader reads immutable snapshots and cache lookups only.
- **Truth separation:** `phi`/`psi`/status/`req.v1`/`wt.v1`/`M*`/`gorca.field.v1`, GV export,
  `SemEntry`/FUSE and facts are untouched by backend, map, experience and weights. Proposition A
  of ADR-0037 extends to every new output.
- **Privacy:** PR-1..PR-5 (ADR-0002), X-1..X-11, TP-1..TP-6 (ADR-0024), PR-8 (nothing leaves the
  machine), PR-9 (versioned migratable formats), PR-12 (recovery/reset).
- **No new automatic speech/braille/pointer changes:** every new behavior is an explicit command,
  chooser or flag; any new announcement has a per-field `report.*` key with quick toggle
  (owner rule); output is never filtered (PR-0).
- **Preview discipline:** off by default in r1; safe mode forces experimental off, restart-scoped
  in 0.8; no default key bindings before the blind-user study (1.0). **r2 as-built (2026-12-25):**
  schema 13 flips the preview/experience/plugin/vaction flags on by default with explicit kill
  switches (safe mode still forces them off; `learned_weights` remains false), and the presets add
  quick-access chords while keeping the 1.0 default-on study gate for learned weights.

## 2. Decision (summary)

1. **Seven contracts, one pipeline, typed envelopes.** Every contributor is a source or channel
   that emits exactly one envelope family: **Fact** (ADR-0024, unchanged), **Intent**
   (keyboard/braille/pointer/plugin/command/action), **Feedback signal** (derived, text-free,
   consumed only by the experience layer), or **Output intent** (`PresIr` / speech / braille /
   cues / pointer). Layers have a one-way dependency DAG; a channel may not write an envelope it
   was not granted. Sources and channels are removable without touching the core.
2. **A small `gorca-layer` contract crate** defines `LayerKind`, `LayerId`, `LayerDescriptor`,
   `LayerState`, `DegradeCode`, `ContractId`/`CONTRACT_VERSION`, capabilities and budgets. Every
   optional layer has an explicit state machine and is independently enabled, disabled or swapped
   behind the same contract. Diagnostic/explain surfaces list active layers, versions and chosen
   implementations.
3. **Contracts are versioned, never silently changed.** Table/format version ids are frozen
   (`fusion.v1`, `similarity.v2`, `enrich.v1`, `related.v2`, `gorca.field.v1`, `gorca.content.v1`,
   `gorca.gv.v1`, `gorca.fact.v1`); new ones are added (`gorca.layer.v1`, `gorca.map.v1`,
   `gorca.exp.v1`/`gorca.exp.v2`, `gorca.weights.v1`, `gorca.pres.v1`, `gorca.output.v1`). Any
   mathematical change bumps the version with a calibration/golden report; config uses schema 12+
   with pure migrations; checkpoints carry magic+version+checksum.
4. **Failure isolation, backpressure, cancellation.** Each optional layer is a supervised worker
   (or the existing plugin host/sidecar process) with bounded queues, coalescing latest-wins,
   epoch/revision tagging, cooperative cancellation and typed degradation. A failure falls back
   to the previous ready generation, the deterministic heuristic, the baseline ordering or
   "unavailable"; it never blocks the reader, never panics across a boundary and never loses the
   user's ability to read.
5. **Adaptation/experience layer, strict stages:** (a) **heuristics** — deterministic fixed-point
   counts/recency/transition/outcome weights, persisted as aggregates; (b) **online recurrent
   model** — GRU (h=32 default), truncated BPTT over a RAM-only bounded replay buffer, Adam with
   fixed order, validation guard and rollback, checkpoint weights only; (c) **experience map** —
   a SOM over context features with per-cell command statistics; (d) **content map** — SOM over
   content fused vectors. Each stage has its own flag; removing a stage falls back down the chain
   to exact baseline order. All outputs are **advisory** and appear only in explicit chooser
   surfaces (`info.suggestions`, `browse.map`, `browse.experience_map`) and, in 0.9, `Mode::Map`.
6. **No content and no raw text in experience data.** Events carry integer codes only: command
   id, mode, role/flags/depth class, previous command, outcome, coarse dwell bucket, chooser rank
   bucket, channel code, day bucket, keyed-hash scope key. Excluded: text/names/URLs/titles,
   keystroke characters, speech content or durations, clipboard, raw timestamps. Secret/redacted/
   private/terminal/password/sensitive-app nodes produce no events. Opt-in, per-user, local
   only, 0600, never shared, resettable, safe-mode off; checkpoints hold weights and aggregates
   only (RAM replay is never persisted).
7. **SOM / map surface.** A new pure `gorca-map` crate: deterministic batch SOM (rectangular grid,
   PCA initialisation with fixed sign, Gaussian neighbourhood σ from side/2 to 0.5 over 30
   iterations, deterministic BMU tie-break), anchored incremental refit with sufficient statistics
   and hysteresis (ε = 0.25 × median QE²) for updates, structural/flat fallback for small scopes.
   It implements ADR-0002 §8 state machines (`MapState`, `MapNav`), is RAM-only for content maps,
   uses eligible fused vectors only, and never writes `phi`/`psi`/status/facts.
8. **Own weights first, Degtyar adapter optional.** Offline training pipeline (Python, pinned
   seeds, corpora from fixtures and consented sanitized local graph snapshots, no user text) for
   projection/fusion/enrichment weight packs in a versioned binary format `gorca.weights.v1` with
   embedded provenance/licence manifest and sha256. Runtime uses a pack only when verified and
   flagged; absent → closed-form 0.7 path; a pack changes the similarity table version (v3/v4)
   and is gated on held-out MRR@P@k deltas vs the hash baseline. Degtyar weights can be loaded as
   an external pack kind only if the owner supplies them; nothing is downloaded at runtime.
9. **Plugins/extensions augment through the same pipeline.** New navigation-augmentation fact
   groups (append-only `GroupCode`s, existing `PropValue`, class `Inferred`/`Annotation`, taint,
   TTL, anchors, revocation) let a plugin contribute quick-nav hints and description annotations
   to explicit chooser/elements surfaces, hedged and never substituting observed roles/names. No
   vector, embedding or experience access; no WIT world change in 0.8. Existing virtual actions,
   synthetic nodes, patches and input policy are unchanged.
10. **Configuration schema 12 and explicit commands, all off by default:**
    `[experimental]` adds `experience`, `experience_heuristics`, `experience_model`,
    `experience_map`, `learned_weights`; `map_surface` (reserved since schema 10) becomes active
    for the content map. Effective rules, safe-mode-off, restart, stamp-only 11→12 migration, no
    default bindings. New commands: `info.suggestions`, `browse.map`, `browse.experience_map`,
    `experience.reset`; 0.9 adds `Mode::Map` commands from ADR-0002 (§8.2) behind its flag.
    **r2 as-built (2026-12-25):** schema 13 supersedes "off by default": the preview, experience,
    plugin and vaction flags default on (learned weights stays off, safe mode forces experimental
    off, kill switches and effective dependency rules unchanged); the presets bind the quick-access
    chords. See §7 r2 note and `docs/decisions.md`.
11. **Compute layer:** ADR-0038. No numeric kernel lives outside `gorca-cpu`; exact-preserving
    screening keeps content outputs bit-identical; bounded kernels serve advisory layers only.
12. **Release blocks:** 0.7.1 quick-win patch; 0.8.0 = contracts + compute + heuristics + content
    map preview + weight pipeline/codec; 0.8.x = runtime weights, plugin hints runtime, grouped
    Related; 0.9.0 = recurrent model, experience map + full `Mode::Map`, learned enrichment/
    hierarchy/gist, plus release-candidate product work (Debian/apt, takeover, tutorial, soak,
    audit); 1.0.0 = blind-user study, per-layer default-on decisions, contract freeze, GA
    validation. Detailed slices are in §8 and the plan report.

## 3. Layer architecture and contracts

### 3.1 Layers, crates and the dependency DAG

| Layer | Owner term | Crates / runtime | Contract (normative types) | Consumes | Produces |
|---|---|---|---|---|---|
| **L0 Sources & channels** | any channel | connectors (AT-SPI, AccessKit), doc sources, browser bus, WASM plugin host, input (`gorca-input-*`), output backends, sidecar (future) | `gorca.fact.v1` (`SourceDescriptor`, `SourceGrant`, `Fact`), `gorca.intent.v1` (`KeyEvent`, pointer, braille key, `VirtualAction`, `Command`), `gorca.output.v1` capability events | transports, user, plugins, models | Facts, Intents, capability events |
| **L1 Ingestion & normalisation** | common pipeline entry | `gorca-ingress`, `gorca-fuse`, `gorca-fact-api` runtime, core app/doc writers, input router/input policy | pure `FUSE`, `admit`, `SourceState::step`, `EpochBook`, TTL, redaction | Facts, Intents | Fused semantic model (`SemEntry`), validated Intents/commands, redaction marks |
| **L2 Model & snapshot** | — | `gorca-model`, `gorca-graph` | `gorca.gv.v1`: `GraphSnapshot`, `NodeFeatures`, `EdgeKind` (GV-1..GV-5) | fused model, doc sources | immutable scope snapshots + revision/epoch |
| **L3 Content backend** | Degtyar backend | `gorca-features`, `gorca-vector`, `gorca-content`, `gorca-map`, `gorca-cpu` | `gorca.content.v1`: `ViewSet`, fusion/similarity/enrich/rank; `gorca.map.v1`; `gorca.weights.v1` | snapshot, eligible text/candidates (privacy-filtered), vector store | view masks/vectors, rankings, content graph (fixture/offline), semantic alt, map cells, learned scores — advisory |
| **L4 Presentation field** | owner frontend (truth) | `gorca-represent` | `gorca.field.v1`: exact integer `FieldSnapshot`, `phi`, `psi`, statuses, `req.v1`/`wt.v1`, `M*`, `D(A)` | `GraphSnapshot` only | exact field, coverage status, nearest alternative, diagnostic `M*` |
| **L5 Adaptation / experience** | self-improvement | `gorca-exp`, core experience worker | `gorca.exp.v1` (events + heuristics), `gorca.exp.v2` (model checkpoint) | L2 context features, L6 command outcomes (as Feedback signals), prior checkpoint | ordered candidate commands, reasons, cell counts — advisory |
| **L5b Map surface** | Kohonen map | `gorca-map`, core map worker | `gorca.map.v1`: `MapLayout`, `MapSurface`, `MapState`, `MapSnapshot` | L3 content vectors (content map) or L5 context features (experience map) | grid cells, labels, members, navigation steps — advisory |
| **L6 Presentation / chooser** | owner frontend UI | `gorca-present`, `gorca-present-ir`, core commands/chooser/review | `gorca.pres.v1`: `PresIr`, `ChooserSource`, `ChooserEffect`, `Command` | L4, L3, L5, L5b, L2 (explicit commands only) | explicit utterances/lists, `JumpTo`/`RunCommand`, feedback signal output |
| **L7 Outputs** | outputs | `gorca-output-api`, `gorca-speech`, `gorca-braille`, cues, pointer/helper | `gorca.output.v1`: `SpeechCmd`, `BrailleOut`, cue, pointer intent; capability descriptors | L6/L4 presentation | speech, braille, cues, pointer; status/capabilities |

**Invariants (normative):**

- **LC-1 (direction).** Dependencies go downward only: no L3/L4/L5/L5b crate depends on
  `gorca-core`, `gorca-represent`, `gorca-graph` (except `gorca-represent` on `gorca-graph`),
  connectors or runtime crates. L5/L5b never depend on `gorca-represent`. Enforced by an xtask
  dependency rule; conformance tests in each contract crate.
- **LC-2 (truth separation).** No output of L3, L5, L5b or a weight pack may be written into
  `SemEntry`/FUSE/facts, `NodeField`/`FieldSnapshot`, `phi`, `psi`, status, `alt_target`, `M*`,
  `gorca.field.v1`, GV snapshots, or any automatic output. `check_proposition_a` (ADR-0037
  `gorca-content::separation`) is extended to `MapOutput`, `ExperienceOutput` and weight-pack
  outputs. Field and GV goldens must be byte-identical with every new layer on.
- **LC-3 (off means zero).** A disabled optional layer starts no worker, allocates no cache/store,
  derives no key, creates no file or socket, and leaves transcripts/counters byte-identical.
  Safe mode forces every `[experimental]` key false.
- **LC-4 (no hot-path calls).** No optional layer call runs on the key→speech path. Every
  cross-layer call has an absolute deadline; results are epoch/revision-tagged and stale replies
  are dropped (R3). Suggestions/maps are read only when the user invokes an explicit command.
- **LC-5 (privacy fail-closed).** Eligibility runs before any key, hash, encoding, event or
  checkpoint write. Redacted/secret/unknown/private/sensitive/terminal-password data never enters
  any optional layer. Revocation/epoch bump cancels in-flight work and purges caches immediately.
- **LC-6 (explainable and resettable).** Every adaptive or map output carries an explain record
  (layer/impl/params/table versions, rule or feature contributions, no raw content, no scores
  spoken) and a reset path; no user state is a black box.
- **LC-7 (output neutrality).** New layers have no handle to L7. Only L6 builds `PresIr` from
  explicit commands. No automatic announcement; every new notice has a per-field `report.*` key,
  a quick toggle and keeps the underlying behaviour.
- **LC-8 (persisted formats).** Config schema 12+, checkpoint magic/version, weight pack
  magic/version, export schema; pure migration functions + previous-version fixtures; loading
  never fails startup; unknown newer files fail closed to the fallback and are kept untouched;
  checkpoints/writes are atomic (temp + rename, 0600) with integrity checks and rollback.
- **LC-9 (versioned contracts).** A contract change bumps its version and adds a compatibility/
  golden fixture; swapping an implementation behind a contract changes no caller.
- **LC-10 (CPU containment).** All SIMD `unsafe` stays in `gorca-cpu/src/arch/`; consumers call
  safe slice APIs; exact/bounded classes per ADR-0038.

### 3.2 Typed envelopes (how "any channel" merges without corruption)

The pipeline accepts four envelope families. Each layer declares the families it consumes and
produces; the core checks the grant.

1. **Fact** (state about nodes/regions; ADR-0024): `SourceClass::{Primary, Secondary, Inferred,
   Annotation}` + Patch/User layers, `TrustTier`, `ConfClass`, `Basis`/`SnapshotToken`, anchors,
   TTL, `seq`, admission, FUSE. Node existence belongs to Primary sources only (FS-3).
2. **Intent** (something asked to happen): normalised keyboard/braille/pointer events, commands,
   virtual actions (ADR-0028), synthetic-node interactions (ADR-0029), plugin requests. Carries
   channel origin (`Key`, `BrailleKey`, `Pointer`, `Extension`, `Command`, `Map`), deadline and
   cancellation. Intents never enter FUSE; they are validated by input policy/command tables.
   `ChooserEffect::RunCommand { command }` is added to L6 so explicit suggestion chooser items can
   execute a validated command through the normal path (unknown or context-disallowed commands
   are refused, like `validate_bind_target`).
3. **Feedback signal** (`ExpEvent`, §4): derived by the core after an Intent completes on an
   eligible node, containing integer codes only. It is **never** a Fact, never fused, never
   carried by a plugin/source transport. Only the user's own core process produces it.
4. **Output intent**: `PresIr` and output commands for speech/braille/cues/pointer. Output
   backends return capability/status events (e.g., display size, speech server state) to L0/L6;
   these are service status, never node facts, and are not collected for learning.

Speech, braille, pointer and keyboard therefore participate in the same pipeline as channels on
Intent/Output-intent and as capability events, while only granted sources produce Facts. A plugin
cannot smuggle a Fact through an Intent or a vector through a Fact (types + admission).

### 3.3 Layer contract registry, versioning, enable/disable/swap

New neutral, tokio-free crate `gorca-layer` (no dependencies on runtime crates):

```rust
pub enum LayerKind { Source, Ingestion, Snapshot, Content, Field, Experience, Map, Presentation, Output }
pub struct LayerId(pub &'static str);            // "content.views.hash", "experience.heuristics", ...
pub enum ContractId { Fact, Intent, Graph, Content, Field, Exp, Map, Weights, Pres, Output, Layer }
pub struct ContractVersion { pub id: ContractId, pub version: &'static str } // table in crate + docs
pub struct LayerDescriptor {
    pub id: LayerId, pub kind: LayerKind, pub impl_version: (u16, u16),
    pub contracts: &'static [ContractVersion], pub capabilities: u32,
    pub privacy: Option<PrivacyClass>, pub replaceable: bool, pub budgets: LayerBudgets,
}
pub enum DegradeCode {
    Disabled, DisabledBySafeMode, Unavailable, Timeout, RevisionStale, ScopeGone, Revoked,
    Quota, UnverifiedPack, CheckpointCorrupt, CheckpointVersion, ModelDiverged, Unsupported,
    CpuPortableFallback,
}
pub enum LayerState { Disabled, Starting, Ready { gen: u64 }, Degraded { reason: DegradeCode, serving: Option<u64> },
                      Failed { reason: DegradeCode }, Stopped }
```

**State transitions (same shape for every optional layer):**

| From | Event | To | Notes |
|---|---|---|---|
| `Disabled` | config effective on, process start | `Starting` | off → no task/alloc/file |
| `Starting` | first ready snapshot/checkpoint | `Ready { gen }` | deadline enforced by supervisor |
| `Starting` | init error/timeout/corrupt checkpoint | `Degraded { reason, serving: None }` | baseline/heuristic fallback; no crash |
| `Ready` | refresh/build/update done | `Ready { gen+1 }` | old generation kept until swap |
| `Ready` | deadline/panic/revocation/error | `Degraded { reason, serving: Some(old) }` | keep last ready generation; revoke purges first |
| `Degraded` | recovery/retry (bounded backoff) | `Ready { gen+1 }` | or user reset |
| any | scope/app gone | `Stopped` → `Disabled` | purge, cancel |
| any | safe mode / config off (restart) | `Disabled` | experimental keys are restart-scoped |

**Enable/disable/swap matrix:**

| Capability | Swap points behind one contract | Flags (all default false) |
|---|---|---|
| Content encoders / views | `HashNgramV1` ↔ learned weight pack ↔ future sidecar encoder (`EncoderId`) | `semantic_graph`, `learned_weights` |
| Content fusion/enrichment/ranking | closed-form 0.7 ↔ learned operators behind pack | `learned_weights` |
| Map layout | SOM ↔ structural section grouping/flat list fallback | `map_surface` (content), `experience_map` |
| Experience policy chain | baseline static order → heuristics → recurrent model | `experience`, `experience_heuristics`, `experience_model`, `experience_map` |
| Presentation field | off ↔ on (unchanged) | `representation` |
| Fact sources/plugins | add/remove/revoke independently through grants; hints disappear on revoke | per-source/per-plugin |
| Outputs | speech/braille/cues/pointer independent (unchanged) | existing |

Unknown implementation ids or newer schema files fail closed to the fallback layer and are
reported in diagnostics, never to the Reader.

### 3.4 Failure isolation, deadlines, backpressure, cancellation

- **Workers.** Experience: one supervised worker (collector is lock-free enqueue; aggregation,
  training and checkpoint I/O run on the worker/blocking thread, never on Reader). Map: one
  supervised worker per active scope map (or shared worker with jobs) with generation snapshots
  published via `ArcSwap`; Reader does O(1) cell lookups. Content: existing single supervised
  worker. Plugins: existing WASM host with fuel/epoch/deadline; sidecar (future) per ADR-0002.
  All supervised per ADR-0013 (panic caught → typed failure → restart with backoff).
- **Deadlines (proposed, measured in 0.8/0.9 gates):** suggestion query 50 ms deadline (target
  ≤ 10 ms p99 warm); model predict ≤ 100 µs p99; training slice ≤ 5 ms per chunk, yields between
  chunks, preempted by reader activity; map build 2 s, update 200 ms, debounce 500 ms, cell
  navigation O(1); checkpoint save background, no Reader stall; content budgets unchanged (field
  250 ms, related build 800 ms, query 50 ms, semantic alt 250 ms). No artificial step/time caps:
  resource budgets are bytes/deadlines with explicit disclosure (`truncated`/`partial`), not
  correctness limits.
- **Backpressure and coalescing.** Suggestion requests: queue 1 latest-wins per (scope, rev).
  Map updates: coalesce debounced deltas; one build in flight; latest scope revision wins; stale
  replies dropped by `(scope, revision, epoch, gen)`. Experience events: bounded byte ring
  (default 4 MiB; drop-oldest folded into an `aggregated_dropped` counter, never blocking);
  training queue depth 1 (coalesce); checkpoint writes serialized with generation rotation.
  Content: existing queue (16) and cache budgets.
- **Cancellation.** Jobs carry a shared cancellation token checked every ~64–256 items and
  between training chunks; epoch bump, scope close, app gone, privacy revocation, reset or
  supervisor shutdown cancel in-flight work; partial temp files are removed, never renamed.
- **Failure-mode table:**

| Fault | Behaviour | User-visible |
|---|---|---|
| Experience worker panic/timeout/SIGSTOP/kill | Supervisor restarts; suggestions fall back to last ready policy or baseline order; in-flight dropped; Reader untouched | Existing explicit command still returns list (baseline order) or "suggestions unavailable"; counters |
| Corrupt/truncated/unknown-version checkpoint | Fail closed to heuristics/baseline; file kept untouched (not deleted); log counter/one info | No notice during reading; reset available |
| Training NaN/divergence/validation worse than heuristic | Roll back to last good checkpoint; disable model for session; counter | None automatic; explain shows heuristic fallback |
| Disk full/permission error on save | Keep previous checkpoint; temp cleaned; counter | None automatic; diagnostics shows last successful save |
| Map build deadline/panic/scope gone | `Failed`/`Stopped`; previous ready gen served if allowed; else structural/flat fallback or exit mode | "map unavailable" / fallback disclosed with report key where relevant |
| Plugin revocation/fault | Existing fact state machine masks/retracts facts; hints vanish; epoch invalidates caches | Existing revocation semantics; no auto speech |
| Content worker failure | Existing 0.7 behaviour (unavailable/partial) | Existing wording |
| Missing CPU feature | Portable path selected at init; no fault (ADR-0027/0038) | One INFO log line; `gorca doctor` |
| Reset / safe mode | Cancel, purge, delete checkpoints on reset; safe mode loads nothing | Explicit confirmation/report key; no reading change |

### 3.5 Privacy and secret fail-closed rules across layers

| Rule | L0–L2 | L3 content | L4 field | L5 experience | L5b map | L6/L7 | Weights/checkpoints |
|---|---|---|---|---|---|---|---|
| Eligibility before key/hash/event (PR-1) | Source-level filtering (browser bus, extensions) + core re-check at admission | `DefaultPrivacyPolicy` before any content key/view/encode; layout is text-free | redacted nodes have zero req/phi and no alt | Event emission gate checks privacy epoch/redaction/password/editable/terminal/private/sensitive **before** constructing an event | Member list excludes ineligible nodes; content labels resolved from eligible data only | Explicit outputs through normal PresIr | Training corpora contain no user content; pack files contain tensors only |
| X-1..X-11 | Secret marks propagate to fused model and snapshot | No vector/rank/explain for excluded nodes; disclosure never names them | Unchanged | No event for secret or sensitive context; typing content never recorded | No cell members/labels for excluded nodes | Unchanged | Canary tests plant secrets in every input path; zero bytes in checkpoints/exports/logs/diagnostics |
| Revocation/epoch | Existing purge and re-fuse | Existing cancellation + store purge | Existing | Pending events cancelled and purged; checkpoint retains only older aggregates? **No**: revocation of a scope deletes its hashed-scope checkpoint on request; privacy pause stops collection | Map snapshot dropped for scope | Unchanged | No revocation dependency (weights have no user content) |
| Persistence | — | RAM only (views, store, content map) | RAM only | Aggregates + model weights only; no text/names/URLs/timestamps; keyed-hash scope keys; 0600; never shared | Content map RAM-only; experience map codebook+counts (no user text) | — | Pack provenance/licence manifest; sha256; no network; explicit local install |
| Export/logs | Existing 4-byte prefix max | `gorca.content.v1` fixture-only, text/key/vector-free | `field.v1` unchanged | `gorca diag`/counters contain counts/bytes/versions only; no checkpoint content; explain reason contains codes/localized role-command names only | Map export (if any) cell counts/masks only; no text | No new logs | `gorca weights verify` prints metadata only |

**Scope keys.** Experience state is keyed by an HMAC (per-install key in the state dir) of the
profile/site scope id, so a checkpoint file name/content does not enumerate visited sites or
apps. Per-scope checkpoints plus a per-user global prior (same user's events only); no
cross-user or cross-device sharing; no network path exists.

**Checkpoint encryption.** 0.8/0.9 default: 0600 file, no text, no raw interaction trace; the
threat model is local file disclosure by another process/user, mitigated by permissions. An
optional encrypted envelope (key from the OS Secret Service) is designed but deferred until key
management and fail-closed behaviour (no plaintext fallback when encryption is requested) are
specified; open question OQ-2.

### 3.6 Determinism vs learning separation, explainability

| Category | What | Contract |
|---|---|---|
| **Deterministic / exact** | Facts/FUSE/admission/redaction; graph snapshot; `phi`/`psi`/status/`M*`/tables; content fusion/similarity/enrichment/ranking under frozen versions; canonical scalar arithmetic; heuristic event ordering given state and injected day bucket; batch SOM given fixed algorithm/params; baseline command/chooser order; output transcripts when flags off | Golden/fixture tests; byte-equal exports; `gorca.field.v1`/GV unchanged; host-independent |
| **Deterministic within a declared arithmetic profile (advisory)** | Fast SIMD kernels (bounded error, screening exact-preserving); runtime SOM assignment/update; model inference; training with fixed seeds and canonical profile produces reproducible checkpoint bytes; runtime inference profile recorded | ADR-0038 classes; fixture tests canonical; ULP/abs bounds; deterministic tie-breaks (command/cell id ascending) |
| **Learned / per-user (never truth)** | Heuristic weights from user counts; GRU weights; experience SOM cell stats; shipped learned projection/enrichment packs | Advisory-only; versioned/explainable; resettable; off → baseline; cannot change reading, facts, field, speech/braille defaults, or announce automatically |
| **Stochastic (off by default)** | Any exploration (e.g., occasionally ranking a non-top suggestion) | Not in 0.8/0.9; if ever added: seeded, per-experiment flag, logged, explicit chooser only; never in reading or defaults |

**Explainability contract.** Every suggestion/map/semantic-alt result can be explained via the
existing `explain`/diagnostics surfaces and chooser item detail: implementation id + version,
table/weight pack version, scope/revision/epoch, deterministic rule contributions (counts/recency
bucket/transition/prior) or model feature attribution (top input feature codes and linear readout
weights for the GRU head), SOM cell prototype id/nearest distance bucket and member count. No raw
text, no numeric scores spoken. The message "why" is localized (en/ru); reason vocabulary is
closed and append-only.

### 3.7 Plugin/extension/fact-source flow (what is new vs ADR-0024/0031)

Existing contracts already cover: subjects/anchors, classes/tiers, grants, rate/caps, TTL,
revocation/quarantine, S3/S4 fill-only rules, taint, `explain` provenance, WIT facts `assert`/
`retract` with snapshot-token basis, virtual actions, synthetic nodes, input policy, patches.
**New in this ADR:**

1. **Append-only navigation augmentation groups** in `gorca-model` (codes copied to
   `gorca-ext-api` with equality test; `PropValue` and `Fact`/`admission` unchanged; no WIT world
   change in 0.8):
   - evidence groups (bit 15 set): `nav.quicknav_hint` = `(class_code, priority_milli,
     confidence_milli)` for explicit chooser ordering/elements surfacing only; `nav.landmark_hint`;
   - annotation group: `content.description_annotation` / `content.image_alt_annotation`
     (`Annotation` class; text value; spoken only by explicit command/chooser item with source
     attribution and hedging; never fused into a name/description; not used for the Text view in
     0.8).
   A plugin cannot assert observed roles/names/flags through these groups; S3/S4 rules apply;
   T3 inference is capped at `Probable`; revocation retracts; caches invalidate by epoch.
2. **Facts from browser add-ons / plugins / models remain the only way content enters**, with
   source-side filtering + core re-check. Plugins never see or supply vectors, embeddings,
   session keys, content checkpoints or experience data.
3. **`ChooserEffect::RunCommand`** (L6) and **`gorca-layer` descriptors** (diagnostics) are the
   only new core interfaces needed for augmentation to reach navigation/control; `info.coverage`/
   `browse.related`/suggestion/elements choosers consume hints with provenance and never change
   automatic behavior.
4. **WIT:** unchanged at 0.11 in 0.8 (group codes are data; SDK regenerates code list/schema).
   Any future world change follows ADR-0026 semver/additive rules.

## 4. Adaptation / experience layer

New pure crate `gorca-exp` (neutral, tokio-free; depends on `gorca-cpu`, `gorca-vector`,
`smallvec`) plus a core worker. Two policies sit behind one contract; both produce only an
ordering/filtering of a caller-supplied candidate command list.

```rust
pub trait ExperiencePolicy {
    fn id(&self) -> PolicyId;                       // "baseline", "heur.v1", "gru.v1"
    fn version(&self) -> PolicyVersion;
    fn rank(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> Option<Prediction>;
    fn explain(&self, ctx: &ContextFeatures, candidates: &[CmdCode]) -> ExplainRecord;
}
pub struct Prediction { pub order: SmallVec<[CmdCode; 16]>, pub scores_milli: SmallVec<[i32; 16]>, pub reason_codes: u8 }
```

The chain is `[model?] → [heuristics?] → baseline order` with fixed fallback; if no stage is
enabled, `rank` returns `None` and L6 uses the static command order. Blending uses Bayesian
shrinkage `w = n / (n + k)` with a calibrated integer `k` (not a hard cap): with little data the
prior/heuristic dominates; with more data the user's own distribution dominates.

### 4.1 Feedback signals (collected locally, opt-in)

```rust
pub const EXP_EVENT_SCHEMA: u16 = 1;
pub struct ExpEvent {
    pub seq: u64, pub day: u32,                 // coarse day bucket, not a timestamp
    pub scope: u64,                             // per-install HMAC of profile/site scope
    pub mode: u8,                               // Focus/Browse/Review/Chooser/Map/Prompt...
    pub channel: u8,                            // Key/BrailleKey/Pointer/Chooser/Command/Map
    pub command: u16, pub prev_command: Option<u16>,
    pub node: NodeClass { role: u16, parent_role: u16, depth: u8, flags: u16, children: u8,
                          has_text: bool, view_mask: u8, status: u8, landmark: u8 },
    pub outcome: u8,                            // Advanced/Repeated/Skipped/Activated/Back/Stayed/Cancelled
    pub dwell: u8,                              // bucket 0..3 (<250 ms, <1 s, <3 s, >=3 s)
    pub chooser_rank: Option<u8>,               // 0..7 or 8+; not item identity
    pub item_class: u8,                         // coarse class of chosen/encountered item
}
```

**Included:** navigation command id, mode, channel, previous command, coarse node class
(role/flags/depth/children/landmark/status/view mask), outcome (repeat/skip/activate/back/cancel),
coarse dwell bucket, chooser rank bucket, item class. **Excluded (normative):** any text, name,
description, label, URL, title, typed character, keystroke sequence, clipboard content, speech
content or speech duration/reading speed, raw timestamps, raw node identity, password/editable
typing, secret/private/sensitive-app contexts. Dwell is only collected for explicit navigation
outcomes on eligible non-editable nodes. Events are POD, fixed-size, no `Debug` raw dumps.

### 4.2 Deterministic heuristic policy (first)

- **Statistics per scope (and a per-user global fallback):** bounded context table (default 4096
  entries; overflow folds to a coarse key then to `(mode)`), per-context-per-command saturating
  counts, `last_day` per (ctx, cmd), command transition counts, outcome counts (repeat/skip/
  activate), total; all integers.
- **Context key:** deterministic hash of `(mode, role_bucket, depth_bucket, prev_command,
  status, landmark)`; fixed hasher, no user-controlled strings.
- **Score (integer milli, versioned `exp.heur.v1`):**
  `score(ctx,c) = prior(ctx,c) + a·freq_norm + b·recency_norm + c·trans_norm + d·outcome_norm`,
  where `freq_norm = 1000·freq/(total+k_s)`, `recency_norm = 1000·decay(day-last_day)/
  (day-last_day buckets)` with an integer half-life table (default 14 days, bucket 0..60),
  `trans_norm` from `prev_command→c` counts, `outcome_norm` weights activate/advance over
  repeat/skip using the *user's own* outcome distribution (never content), and `prior` is the
  static context map from role/mode to navigation commands in command-table order. Weights are
  small fixed integers in `exp.heur.v1`; determinism: given state and injected day bucket the
  order is fixed; ties resolve by command id ascending.
- **Cold start:** no data → score equals `prior` → baseline order (identical to flag off except
  the chooser source exists). Non-negative weights, capped table, no model.
- **Persistence:** aggregates only (counts/last_day/transitions + metadata) in the checkpoint
  `gorca.exp.v1`; estimated size < 256 KiB per scope; no event trace.
- **Explain:** returns `(prior, freq_bucket, recency_bucket, transition_count, outcome_split)`
  contributions; localized wording like "chosen often after headings in this app".

### 4.3 Online recurrent model (0.9a)

- **Architecture (proposed; owner may choose via OQ-6):** GRU with hidden size `h = 32`
  (configurable 32/64 in the model config recorded in the checkpoint), input `x_t` = learned
  embeddings of `(command/history, role class, mode, prev_command, outcome, status)` projected
  to `F = 48`; gates `z, r, ñ` with `W_*`, `U_*`, biases; candidate scoring `s_c = h'·e_c + b_c`
  over the caller-provided candidate commands (masked softmax / stable max-subtract); candidate
  set is the context-appropriate commands (≤ 16), never all 143. Parameter budget ≈ 10–12 k
  f32 (≈ 40–50 KB); Adam moments ≈ 3×; total checkpoint budget ≤ 4 MiB with aggregates.
  `σ`/`tanh`/`exp` use the deterministic elementary functions of ADR-0038.
- **Training:** RAM-only replay ring of recent transitions `(x, target command, outcome weight,
  valid mask)` bounded by bytes (default 4 MiB; **never persisted**); temporal validation split
  (last ~10 %) in RAM; every 256 events or 5 s idle, batch `B = 16`, truncated BPTT `T = 16`,
  Adam (β1 0.9, β2 0.999, ε 1e-8) fixed-order f32, gradient clip 1.0, canonical arithmetic
  profile, seeded; work is chunked in ≤ 5 ms slices and preempted by reader activity; no
  training on the Reader lane. Validation guard: if held-out cross-entropy is worse than the
  heuristic's for `G` consecutive checks (versioned constant), roll back to the last good
  checkpoint and disable the model for the session (heuristics remain). No training on content.
- **Inference:** one forward pass of ≈ 8–10 k MACs per candidate set → target p99 ≤ 100 µs; runs
  in the worker on explicit command, never on key→speech. Runtime profile (dispatched kernels)
  recorded; prediction ties resolved by command id ascending.
- **Explain:** top contributing input feature codes and output-head weights for the chosen
  command; no gradients or content.
- **Alternatives considered:** linear/diagonal recurrent model (cheaper, online RTRL; weaker on
  interaction history; keep as fallback if GRU budget misses); tiny transformer (2 layers d=64;
  more parameters/attention bookkeeping for little expected benefit at this data scale); count
  model only (heuristics already cover). A small offline/online bake-off between linear
  recurrent and GRU is optional only if a reviewer finds the linear model competitive on replay
  data; criteria in §11 (top-1/MRR, checkpoint bytes, p99).

### 4.4 Checkpoints, scoping, migration, rollback, reset

- **Format `gorca.exp.v1` (heuristics) / `gorca.exp.v2` (model):** magic `GEXP`, format version,
  header (endianness LE, feature schema, model config/hyperparameters, table versions, scope
  HMAC, aggregate counts, day bucket, created/updated day buckets, trainer id, flags), aligned
  sections (heuristic tables; model weights + Adam moments; optional experience-map codebook and
  per-cell counts), trailing sha256. No text, no event trace, no node ids, no URLs; file mode
  0600 in `$XDG_STATE_HOME/gorca/experience/<scope-hmac>.exp` (directory 0700). Hard cap 4 MiB
  per file, total budget 16 MiB with LRU scope eviction (evicting a scope's file is a normal
  reset of that scope; counters).
- **Writes:** single writer (experience worker); temp file 0600 + fsync + atomic rename; keep
  previous generation `<name>.exp.1` for rollback; do not rename on cancelled/errored write;
  save at most every 5 minutes of activity or on idle, never during navigation bursts.
- **Load/migration/rollback:** verify magic/checksum/dims/finiteness; unknown newer version or
  corrupt file → fail closed to heuristics/baseline, keep file untouched, log counter; pure
  migration v1→v2 preserves heuristic aggregates; v2→v1 downgrade tolerance: older binary
  ignores the model section or falls back to heuristic; rollback to last good generation on
  validation failure; `experience.reset` (explicit command) cancels work, deletes checkpoints
  for the current scope or all scopes (prompt/chooser confirmation), resets caches; safe mode
  loads nothing; uninstall removes the state dir.
- **Scoping:** per-profile/site scope checkpoints + a per-user global prior (the same user's
  events; explain indicates scope vs global); no cross-user, cross-device or network sharing.
  `experience.reset` can reset one scope or all; `gorca diag` reports counts/bytes/versions only.

### 4.5 Experience map (0.9b)

Same SOM engine as §5, over context feature vectors (e.g., mode/role class/prev command/
status/outcome distribution, normalized to 16–32 dims) with a per-cell histogram of commands
chosen. It answers "what kinds of situations do I navigate in, and what do I usually do here?",
shown only in explicit `browse.experience_map` / `Mode::Map` (experience source); cell labels are
localized command/mode names from the catalog (no user text); codebook + counts persist in the
v2 checkpoint (small). It never predicts/speaks automatically.

## 5. Kohonen SOM / map surface

### 5.1 Algorithm and determinism

New pure crate `gorca-map` (neutral, tokio-free; depends on `gorca-vector`, `gorca-cpu`,
`smallvec`). Implements ADR-0002 §8 `MapLayout`/`MapSurface` contracts with the SOM recipe of
`docs/reports/2026-10-12-multimodal-vectors-som.md` §6.

- **Items:** content map = eligible scope blocks with unit fused vectors `q_v` (D=512, active
  448) from L3 `node_views`; experience map = normalized context vectors (§4.5).
- **Grid/topology:** rectangular `rows × cols`; default 8×8 for large scopes; deterministic
  sizing rule `side = clamp(round(sqrt(N / 24)), 4, 8)` (versioned in `map.v1`), not an item cap;
  Gaussian neighbourhood on grid Euclidean distance in cell units; empty cells allowed and
  skipped when moving. Zoom sub-map inside a cell when members exceed a presentation threshold
  (ADR-0002: 30) or on demand.
- **Initialisation:** project data on the top two principal axes by power iteration (fixed
  order, deterministic sign: largest-|loading| component positive, tie lowest index), scale grid
  coordinates to the PCA range; if the data is degenerate (zero variance) fall back to
  structural/flat listing. No RNG in build.
- **Batch SOM:** fixed point `W_j = Σ_i h_σ(j, b(i)) x_i / Σ_i h_σ(j, b(i))`, `b(i) = argmin_j
  ||x_i − W_j||²` with tie by cell index ascending; 30 iterations; σ annealed geometrically
  from `side/2` to `0.5`; prototypes stay means (not re-normalised); BMU via ADR-0038
  `f32-matvec`/`f32-dot-fast` cost vector `||x||² − 2 x·w + ||w||²` (or canonical profile for
  goldens); fixed-order accumulation. Batch SOM converges to a local fixed point; topology
  preservation is empirical and gated (§11).
- **Anchored incremental update + hysteresis** (replaces full retrain on mutations): keep
  sufficient statistics `S_j = Σ_{b(i)=j} x_i`, `n_j` in f64; anchored prototype
  `W'_j = (Σ h_σ x + λ W_j)/(Σ h_σ + λ)` with `λ ≈ 0.1·N/K`; item keeps its cell unless
  `d²(x,W_c) > d²(x,W_best) + ε`, `ε = 0.25·median(QE²)`. Proposition 1/2 bounds from the
  report apply; update cost `O(m·K·D + K²·D)`; debounce 500 ms, latest-wins, deadline 200 ms,
  serving previous generation while updating.
- **Fallback / cold start:** no items or degenerate vectors → flat/structural fallback; fewer
  than 2 filled cells → list; uncalibrated/absent content vectors → sections; never an error
  message without an alternative. Small scope with N below the map minimum shows "map not useful
  for this scope, showing sections" (report key) rather than a mostly empty grid.
- **Determinism:** same items/params → same cells/prototypes (fixture goldens, canonical
  profile exact within `1e-6`; runtime profile assignment deterministic by tie rules; persisted
  experience-map codebook is per user so cross-host bytes need not match, but fixture goldens
  run canonical). No random seeds in SOM; no timestamps in `map.v1` data.

### 5.2 Explanation, budgets and kernels

- **Cells/labels:** content map labels = dominant role + member count + top 2–4 eligible terms
  (resolved live from the snapshot, RAM-only, never written to logs/exports/checkpoints; redacted
  nodes excluded); experience map labels = localized mode/role/command names + count. `where am
  I` reports grid row/column, zoom path, label, count (ADR-0002 §8.2). Spoken scores are never
  shown; QE/TE/trust/empty-cell/load metrics are diagnostics/tests only.
- **Memory:** one active content map per scope: codebook K×D f32 (64×512×4 = 128 KiB), norms,
  sufficient stats f64 (256 KiB), assignments N bytes, cell member lists; ≤ 2 MiB accounted per
  map; RAM-only, dropped on scope/epoch/privacy revocation. Experience map: codebook + counts
  inside the scope checkpoint (< 64 KiB). No content map persistence; rebuilding is background
  and deadline-bounded.
- **CPU:** BMU uses ADR-0038 `f32-matvec`/`f32-dot-fast`; updates use `f32-axpy`; PCA power
  iteration uses `f32-dot-fast`; canonical goldens use portable; targets: 2k items build ≤ 100 ms
  p95 (deadline 2 s), 10k ≤ 500 ms, update ≤ 200 ms; measured before admission.

### 5.3 Integration with the graph/chooser and with `phi`/`psi`

- **0.8.0:** content map built in a worker from the already-built content `node_views` when
  `representation && semantic_graph && map_surface`; surfaced through `browse.map` as an
  explicit chooser of non-empty cells (label, count) in row-major order; `JumpTo` the first
  member through the existing review target validation; chooser next/previous and type-to-filter
  work unchanged; no new mode or default binding. Grouped Related (0.9c) may use structural
  sections first; SOM groups are a chooser/map view, not a replacement for Related's flat list
  unless evaluated.
- **0.9.0:** full ADR-0002 §8 `Mode::Map` state machine (`Overview`/`Members`, arrows skip empty
  cells, Enter zoom/members, Escape zoom-out/exit, where-am-I, lens topic/kind/mixed, optional
  earcons through ADR-0033 cues with speech fallback; keys remain provisional/no defaults),
  for the content map and the experience map source.
- **φ/ψ separation:** the content map reads L3 vectors and may read L4 coverage status as a
  *label/feature input*; the experience map may include `status` as a feature bucket. Neither
  writes `NodeField`, `FieldSnapshot`, `phi`, `psi`, `status`, `alt_target`, `M*`, facts or
  exports. `gorca.field.v1`, `gorca.content.v1` and GV goldens are unchanged; Proposition A
  extended to map/experience outputs; separate `gorca.map.v1` export (fixture-only, counts/
  masks/Q16 distances, no text/keys/vectors) if needed for evidence.

## 6. Own weights and model packs

### 6.1 Baseline vs learned

The 0.7 baseline is deterministic hashed features (`HashNgramV1` text/struct, `HashLayout`,
`HashCode`) with closed-form block fusion/enrichment and no models. Learned weights are optional
data on top of the same interfaces:

- **Own trained packs (preferred):** per-view linear projections `W_m, b_m` (existing feature
  dims → common D=512), LayerNorm affine, fusion logits (learned masked softmax with explicit
  mask per ADR-0037 Proposition C), enrichment `β_m` and optional attention `W_m, a_m`
  (Eqs. 3.2–3.3) — the operators already sketched in ADR-0037 §3.3/§3.5 as the 0.8 hook.
  A pack that changes the vector space ships with its own calibrated similarity table
  (`similarity.v3`, mask-ceiling rule unchanged) and golden vectors/edges; never reuses v2
  thresholds.
- **Degtyar adapter (optional external):** a pack kind that maps his tensor names/dims into the
  same loader; loaded only if the owner places a file in the user weights directory and enables
  the flag; provenance/licence must be in the manifest; not redistributed in the repo; mismatch
  or missing file falls back to closed-form. Licence is not a blocker for the owner's own use;
  the repo remains clean-room (ours).
- **Small encoders (0.9+, conditional):** any attempt to train our own tiny text encoder or use
  a permissively licensed local encoder runs in the ADR-0002 sidecar, never in core, and must
  beat the hash baseline on our held-out corpus before a pack ships. Not part of 0.8.

### 6.2 Training pipeline, corpora, reproducibility, gates

- **Where:** `tools/research/weights/` (project venv), deterministic scripts; Rust mirrors for
  feature extraction and operator reference in `gorca-content`; goldens shared as JSON/fixtures.
  No network at runtime; training runs offline on the developer machine.
- **Corpora:** existing fixture corpora (`related_quality.json`, `related_quality_multiview.json`,
  content_backend fixtures, synthetic graph snapshots) plus sanitized local graph snapshots
  exported by the existing debug exporters with explicit owner consent and text-free/masked as
  policy requires; no user content in shipped corpora, no secrets (canary scan), no external
  scraping without recorded licence. Splits by scope, not random blocks, to avoid leak; labels
  are relevant query/block pairs and structure-derived classes (not an external taxonomy).
- **Objectives:** contrastive InfoNCE over labelled pairs, mask-consistency `L_mask` (random
  view masks), optional role/landmark classification intrinsic to the fixture; AdamW/Adam with
  fixed seeds; hyperparameters and seeds recorded in the manifest; deterministic operation order
  so a rerun on the same corpus/seed produces byte-identical pack files (hash compared).
- **Evaluation and gates (0.8f / 0.9c):** held-out per-language (ru/en) MRR@10, P@5, Recall@10,
  1-NN accuracy, and degraded-mask subsets; require no regression vs the hash baseline on
  text-rich queries (existing floors: pooled P@5, en ≥ 0.60, ru ≥ 0.55 floor/0.60 target) and a
  positive gain with 95 % bootstrap CI excluding zero on at least the degraded/multimodal subset;
  label-leak diagnostics; calibration report for the new similarity version; latency/memory
  within budget. A pack that cannot clear the gate is not shipped/enabled; the pipeline still
  lands with the report. **Learning from user data is confined to the local experience layer
  (§4); shipped weights never train on user content.**
- **Weight pack format `gorca.weights.v1`:** single binary file: magic `GWGT`, format version,
  kind (own projection/fusion/enrichment or Degtyar-adapter), header JSON (UTF-8, deterministic
  sorted keys, no wall-clock: pack id/version, operator version, feature/encoder schema ids,
  required contract/table versions, tensor list with ids/dims/offsets, corpus id + sha256, seed,
  script/git id, licence, provenance note; no user data), aligned f32 little-endian tensors
  (64-byte aligned on load via `AlignedF32`), trailing sha256. Loader verifies magic/version/
  dims/finiteness/checksum/contract compatibility; failure → fallback closed-form; hard cap
  64 MiB (own packs targeted ≤ 16 MiB); no code, pickle, ONNX or executable content; files are
  package data (shipped) or user-installed into `$XDG_DATA_HOME/gorca/weights/` with `gorca
  weights verify` (metadata only); no runtime fetch.

## 7. Configuration, commands, schema 12+

All new keys are in `[experimental]` (Base scope, privacy-classified, `Apply::Restart`, safe
mode forces false, default false), matching the 0.6/0.7 pattern; promotion out of `[experimental]`
requires the 1.0 study/default-on decision.

| Key | Default | Effective rule (computed centrally) |
|---|---|---|
| `experimental.experience` | false | master; off ⇒ no collector/worker/files/allocation |
| `experimental.experience_heuristics` | false | `experience && experience_heuristics` |
| `experimental.experience_model` | false | `experience && experience_model` (uses static prior when heuristics off) |
| `experimental.experience_map` | false | `experience && experience_map` |
| `experimental.map_surface` | false | existing reserved key; now effective iff `representation && semantic_graph && map_surface` (content map); experience map uses `experience_map` |
| `experimental.learned_weights` | false | `semantic_graph && learned_weights && verified pack loaded` |
| existing keys | unchanged | `representation`, `related`, `summaries`, `semantic_graph`, `semantic_alternative` effective rules unchanged |

**r2 as-built note (2026-12-25, schema 13):** the default column above is the r1 design; as-built
schema 13 defaults `representation`, `related`, `summaries`, `map_surface`, `semantic_graph`,
`semantic_alternative`, `experience`, `experience_heuristics`, `experience_model`,
`experience_map`, `plugins.enabled`, `plugins.synthetic`, `vactions.enabled` and
`report.synthetic_structure` to true. `learned_weights` stays false (no qualified pack bundled),
`plugins.scheduler` stays `labels`, placement auto; every flag keeps its kill switch and the
effective dependency rules, and safe mode (`safe_off()`) still forces all experimental flags
false. The four presets additionally bind quick-access chords (including `browse.map` in
browse/review and `map.exit` in map) and resolve the nvda-laptop conflict. Schema 12→13 is a
stamp-only migration preserving explicit values, comments and unknown keys.

- **Migration:** stamp-only 11→12 with comment/unknown preservation and a schema-11 fixture;
  `gorca config check` warns on child-without-parent and on `learned_weights` without a verified
  pack; startup never fails.
- **Commands (explicit; no default bindings in 0.8/0.9):**

| Command | Context | Effect |
|---|---|---|
| `info.suggestions` | Focus/Browse/Review | Chooser of context-appropriate navigation commands ordered by the enabled experience policy (baseline when off); Enter runs the command through `ChooserEffect::RunCommand` after command-table/context validation; reason available per item (explain) |
| `browse.map` | Browse/Review | Chooser of non-empty content-map cells (label, count), row-major, filter/paging, Enter `JumpTo` first member; fallback to sections when map unavailable |
| `browse.experience_map` | Browse/Review/Focus | Same chooser over experience-map cells (0.9) |
| `experience.reset` | any (explicit) | Confirm scope/all; cancels work, deletes checkpoints, resets caches; spoken confirmation |
| `map.*` (Mode::Map, 0.9) | Mode::Map | ADR-0002 §8.2 moves/zoom/members/where/lens/exit; keys provisional, no defaults in preview |

- **Announcements/report keys (new; each quick-toggleable, behaviour kept):**
  `report.suggestions_adaptive` (suggestions ordered by experience), `report.map_fallback`
  (map fell back to sections/list), `report.map_partial` (deadline/scope partial),
  `report.experience_reset`, `report.experience_unavailable`, `report.map_cell` (cell member
  summary if any extra notice). Explicit command outputs (the chooser list itself) follow
  existing rules; no automatic announcements.
- **Diagnostics/counters:** `exp_events`, `exp_events_dropped`, `exp_heuristic_updates`,
  `exp_model_steps`, `exp_model_rollbacks`, `exp_checkpoint_saves/loads/failures/bytes`,
  `exp_predict_queries`, `map_builds/updates/failures/bytes`, `weights_loaded/id/version`,
  layer states (`LayerDescriptor`), plus existing `repr_*`. Counts/bytes/versions only; no
  content/text/checkpoint bodies. `gorca doctor`/`active()`/`explain` show layer and CPU tables.

## 8. Block breakdown (summary; detailed slices in the plan report)

### 8.0 0.7.1 quick-win patch (before 0.8.0)

CHANGELOG typo; CB-7 residual measurements (flag-off allocation profiler, repeated-rebuild soak,
key→speech under v2 content worker, full GTK3/GTK4 private-session transcript, archived
calibration report, CB-5 code ablation fixture); real-display braille checklist (M20) run/record;
DOM-click capability for href-less anchors/@mentions; ADR-0027 §15 refresh + CD-W audit; docs
sync. Details in `docs/reports/2026-12-23-architect-block080-plan.md` §4.

### 8.0 0.8.0 — "Layered contracts, compute completion, experience heuristics, content map, weight pipeline"

| Slice | Content | Agents | Depends | User-visible |
|---|---|---|---|---|
| 0.8a | `gorca-layer` contract crate; contract versions; navigation fact groups; `ChooserEffect::RunCommand`; xtask layer/unsafe rules; `docs/design/layers.md` | architect, rust-engineer, wasm-engineer, test-engineer | — | none (foundation) |
| 0.8b1–b3 | ADR-0038 compute layer: f32 kernels, classes, screening, CI matrix/SDE/QEMU, CD-P/CD-B1, hints | asm-simd-engineer, perf-engineer, test-engineer, rust-engineer | 0.8a | faster content/map; `gorca doctor` CPU table |
| 0.8c | `gorca-map` pure SOM + anchored update/hysteresis + goldens/metrics/fallback | math-researcher, rust-engineer, asm-simd-engineer, perf-engineer | 0.8b1, 0.8a | none yet |
| 0.8d | `gorca-exp` pure heuristics + `gorca.exp.v1` codec + explain/replay goldens | rust-engineer, math-researcher, test-engineer | 0.8a | none yet |
| 0.8e | Core experience collector/worker + map worker; `info.suggestions`, `browse.map`; schema 12; i18n/`report.*`; diagnostics; flag-off zero; private-session tests | rust-engineer, test-engineer, tech-writer | 0.8c, 0.8d | Explicit suggestions chooser and map cell chooser behind off-by-default flags; heuristics learn local navigation habits; reset command |
| 0.8f | Own weights pipeline v1 + `gorca.weights.v1` codec/operators + `similarity.v3` calibration + Degtyar adapter kind + evaluation gates (runtime flag `learned_weights`, pack shipped only if gate passes) | math-researcher, python-engineer, rust-engineer, perf-engineer, reviewer | 0.8a, 0.8b | Optional learned weights pack (off by default) |
| 0.8g | Gates, evidence, docs, release notes, acceptance | test-engineer, perf-engineer, reviewer, tech-writer | 0.8e, 0.8f | Release 0.8.0 preview |

Minimum useful first slice: **0.8a + 0.8d + 0.8e (heuristics)**; map (0.8c) and weights (0.8f)
are the next priorities and may slip to 0.8.1 without schema change (keys are reserved in
schema 12).

### 8.0 0.8.x follow-ups

0.8.1: runtime learned weights activation/pack if gated; plugin navigation-hint consumption in
elements/suggestions with provenance; grouped Related (structural sections). 0.8.2: 2-hop content
semantic alt evaluation; experience collector refinements from feedback. No new schema keys
required.

### 8.0 0.9.0 — "Adaptive model, experience map, full map surface, release candidate"

| Slice | Content | Agents | Depends |
|---|---|---|---|
| 0.9a | GRU experience model (`gorca.exp.v2`), training worker/replay/validation guard/rollback/explain, offline replay evaluation; flag `experience_model` | math-researcher, rust-engineer, asm-simd-engineer, perf-engineer, test-engineer | 0.8e |
| 0.9b | Experience map + full ADR-0002 §8 `Mode::Map` navigation over content and experience maps (arrows/zoom/members/where/lens/earcons), `map.*` commands, `browse.experience_map`, `experience_map` flag | math-researcher, rust-engineer, test-engineer, perf-engineer, tech-writer | 0.8c, 0.9a |
| 0.9c | Learned enrichment weights (v2 pack), similarity.v4 calibration, deterministic Louvain/structural hierarchy + grouped Related, `browse.gist` extractive MMR, plugin hints runtime, 2-hop content alternative; evaluation report | math-researcher, rust-engineer, wasm-engineer, web-a11y-engineer, test-engineer, perf-engineer | 0.8f, 0.8.x |
| 0.9d | Release-candidate product work: Debian packages/apt repo, reproducible/signed builds, GNOME switch takeover + reversible Orca handover, Orca settings import, first-run tutorial, command reference/user guide, 72 h soak, security and licence audit, blind-user study protocol/cohort prep (ADR-0012/0020 to be written before start) | linux-platform-engineer, release engineer, rust-engineer, tech-writer, test-engineer, perf-engineer, architect | — (parallel) |
| 0.9e | RC evidence/acceptance: all gates, study protocol approved, upgrade/uninstall, docs, ADR updates | test-engineer, perf-engineer, reviewer, tech-writer | 0.9a–d |

**0.9.0 as-built note (2026-12-24):** slices 0.9a–0.9c (GRU model, experience map/full
`Mode::Map`, learned v2/hierarchy/gist/plugin hints), 0.8.x follow-ups, and the 0.9d product
slices 0.9d0 (quick fixes), 0.9d1 (Debian packages/apt staging), 0.9d2 (takeover/Orca import),
0.9d3 (onboarding runtime, CLI, docs), 0.9d5 (study protocol) are in the
0.9.0 RC worktree; RC evidence gates are pending. ADR-0012 and ADR-0020 are Accepted r2. By the
owner decision of 2026-12-24, **0.9d4 (72 h soak + security/licence audit incl. legal
`LICENSE-EXCEPTION` review) is moved to the backlog and excluded from 0.9e acceptance**; no
soak/audit result is claimed for the 0.9.0 RC. Acceptance and backlog are tracked in
`docs/plan/checklists/0.9.0.md`; the study protocol is `docs/plan/study-protocol.md`.

### 8.0 1.0.0 — General availability

| Slice | Content | Agents |
|---|---|---|
| 1.0a | Blind-user study execution and analysis: pre-registered protocol (linear/navigation baseline vs preview; `D(A)` + ILT/IRS/FASR/SCI/MRE/NASA-TLX; content/experience/map tasks; privacy/trust; TOST where equivalence claimed; en/ru) | test-engineer, architect, owner cohort |
| 1.0b | Per-layer default-on decisions (each independent): representation, content Related, semantic alt, content map, experience heuristics, experience model, experience map, learned weights. Default-on only with study + latency/privacy/gates; inconclusive stays opt-in; kill switches and explain retained | owner, architect, orchestrator |
| 1.0c | Contract freeze 1.0: layer contracts/versions, WIT/extension freeze and deprecation policy, config/checkpoint/weight/export migration matrix, conformance suite, docs | architect, tech-writer, test-engineer |
| 1.0d | GA validation: 72 h soak, upgrade/downgrade/uninstall, apt GA/signing, licence/security/privacy audit, no open crash/silence/security bug, all gates on the quiet-host procedure, docs en/ru | test-engineer, perf-engineer, reviewer, tech-writer |

## 9. Alternatives considered

| Alternative | Why not |
|---|---|
| One monolithic "AI layer" combining content, field, experience and maps | Breaks truth separation, makes disable/swap impossible, contaminates `phi`/`psi` and outputs; owner requires strict layers |
| Model-first experience (no deterministic heuristic stage) | Unexplainable, cold-start poor, harder privacy/rollback; heuristics give a baseline and fallback, model improves on it |
| Tiny transformer instead of GRU | More parameters/attention bookkeeping for little expected benefit at 10^2–10^4 events; GRU fits checkpoint/latency budget; revisit with evidence |
| Learn from user text/content | Violates "no raw text stored" and PR-8; text-free action features suffice for navigation suggestions |
| Persist a raw event log for replay | Leaks behavioural trace; aggregates + weights are sufficient; RAM-only replay for the model |
| Experience as facts in the FUSE pipeline | Would fuse habits into semantics/names, break FS invariants and privacy; separate Feedback envelope and `gorca-exp` |
| Let adaptive ordering change reading order/quick-nav automatically | Owner rule: no automatic changes, no surprise; explicit chooser only; default order unchanged when off |
| t-SNE/UMAP/GTM/Growing Grid instead of SOM | 2026-10-12 report: unstable on retrain (t-SNE/UMAP), sparse (GTM 48 % empty), unpredictable shape (Growing Grid); SOM has best trust and stable anchored updates |
| Hamerly bounds for exact SOM reassignment | Report negative result: distance concentration makes the certificate re-check 54–74 % of items; hysteresis is the policy |
| Cross-user/cloud learning or telemetry | PR-8 nothing leaves the machine; per-user checkpoints local only |
| Default checkpoint encryption via Secret Service now | Key-management/fail-closed design and availability (headless) are not ready; 0600 + no text first, optional v2 |
| Load Degtyar weights as the default | Unavailable/unverified licence, dims, encoders; own pipeline preferred; adapter optional external |
| AVX-512 by default for geometric kernels | ADR-0027 §2.6 down-clocking risk and no local hardware; conditional evidence rule |
| Store content map on disk | Derived, RAM-only, privacy class of content; rebuild is cheap and avoids a new persisted content surface |
| One giant `[experience]` config section now | `[experimental]` Base/privacy/restart/safe-off is the established preview gate; promote after the 1.0 study |

## 10. Consequences

- Three new pure crates (`gorca-layer`, `gorca-map`, `gorca-exp`), extensions to `gorca-cpu`,
  `gorca-vector`, `gorca-content`, `gorca-model`/`gorca-ext-api` group codes, core
  experience/map workers, chooser effect `RunCommand`, schema 12, new commands and `report.*`
  keys, new docs (`docs/design/layers.md`, `docs/design/cpu-kernels.md`, user guides for
  suggestions/map/experience), state-directory files for experience.
- Content output stays bit-identical; new user-visible surfaces appear only behind explicit
  commands/flags, off by default, safe-mode off, no default bindings.
- Plugins gain a narrow, auditable augmentation channel (hint/annotation fact groups) that
  cannot override observed data or access vectors/checkpoints; no WIT bump in 0.8.
- Maintenance: every contract has a version constant, fixture and conformance test; xtask rules
  enforce direction and unsafe containment; CI grows CPU matrix and layer/privacy gates.
- 0.9/1.0 scope grows with product work and a user study; if capacity is tight, 0.8.x ships the
  gated pieces and 0.9 RC items keep their own critical path (packaging ADRs missing).

## 11. Metrics to validate

| Id | Metric | Gate |
|---|---|---|
| LC-G1 | Layer contract/DAG conformance; swap/disable tests | xtask rules pass; every contract version in registry; disabling/swapping changes no caller |
| LC-G2 | Truth separation | `gorca.field.v1`, GV 2601 B, `gorca.content.v1`, 0.6/0.7 goldens byte-identical with all layers on; extended Proposition A; field/psi/status unchanged |
| LC-G3 | Privacy canaries | Zero canary bytes in experience/map/weights/logs/diag/exports; secret/redacted/private/terminal/password contexts produce zero events/members; flag off zero allocations/workers/files; safe mode off; reset purges |
| LC-G4 | Latency/budgets | key→speech p99 < 15 ms unchanged, Δp99 ≤ 0.2 target/≤ 0.5 ceiling; suggestion query ≤ 10 ms p99 warm (50 ms deadline); model predict ≤ 100 µs p99; SOM build 2k ≤ 100 ms p95 (2 s deadline), update ≤ 200 ms; checkpoint save no reader stall; content deadlines unchanged |
| LC-G5 | Experience quality | Offline replay held-out sessions: top-1/top-3 next-command accuracy and MRR vs static baseline (heuristic) and vs heuristic (model), 95 % bootstrap CI excluding zero; cold-start fallback; rollback guard never worsens validation; no regression when off |
| LC-G6 | Map quality | SOM goldens (canonical exact within 1e-6; runtime assignment deterministic); trust@10 / QE / TE / empty fraction / load vs 2026-10-12 baseline on fixtures; anchored update drift + hysteresis stability; fallback small/degenerate scopes; no redacted members; O(1) cell nav |
| LC-G7 | Weights quality | Held-out MRR@10/P@5 ru/en, Recall@10, 1-NN, degraded masks; no regression vs hash baseline; gain CI excludes zero; reproducible seed produces identical pack hash; tamper/dim/version fails closed; provenance/licence manifest; no network |
| LC-G8 | Failure/backpressure/cancellation | Fault injection (worker panic/deadline/SIGSTOP/kill, corrupt/truncated/future checkpoint, disk full, NaN training, map abort, plugin revoke) → fallback within deadline, no reader stall/crash, counters, one notice only on explicit request |
| LC-G9 | Explainability | Every suggestion/map/semantic-alt has explain record (impl/version/params/features/codes, no raw content); `explain` tests; no scores spoken |
| LC-G10 | Output neutrality | Flag-off speech/braille transcripts byte-identical; flags-on focus/browse/review reading identical unless explicit command; new notices have `report.*` keys + quick toggle; no default bindings; en/ru parity |

## 12. Risks and deferred items

**Risks.** (1) Behavioural metadata is sensitive even without text — mitigated by opt-in,
per-user 0600 hashed-scope files, aggregates/weights only, no network, reset, canary, open
question on encryption. (2) Sparse data/feedback loops in adaptive ordering — shrinkage,
validation rollback, explicit-only suggestions, exploration off, baseline fallback. (3) SOM
instability on mutations — anchored update + hysteresis, last-ready generation, debounce,
structural fallback. (4) Scope/time: 0.8/0.9 add model/map/weights on top of RC product work —
smallest slices first; map/weights can slip to 0.8.x; packaging ADRs (0012/0020) must be written
for 0.9. (5) Numeric divergence — ADR-0038 classes/canonical profile; canonical goldens. (6)
Plugin hints could mislead — taint/hedging/provenance, never override observed, revocation,
explicit surfaces only. (7) Blind-user study dependency for default-on — 1.0 defaults only on
evidence; otherwise layers stay opt-in.

**Deferred (not in 0.8/0.9 unless separately decided).** Secret Service encryption of
checkpoints; cross-device sync (not allowed); federated/cloud learning (rejected); abstractive
summaries/VLM; pixel capture/OCR (ADR-0002 §10/M24); small trained encoders (research after
0.9); HNSW/ANN (> 1.5×10⁵); AVX-512/AVX10.1 kernels without evidence; f16/int8 kernels; VR/
spatial audio/haptics beyond map cues; changing default reading order; default-on before 1.0.

## 13. Open questions for owner

| Id | Question | Proposed default |
|---|---|---|
| OQ-1 | Confirm schema 12 key names (`experience`, `experience_heuristics`, `experience_model`, `experience_map`, `learned_weights`, active `map_surface`) and commands (`info.suggestions`, `browse.map`, `browse.experience_map`, `experience.reset`), all off by default, no default bindings | Accept as proposed |
| OQ-2 | Experience retention/privacy: aggregates + model weights only (no event trace persisted), bounded RAM replay (≤ 4 MiB), 4 MiB/scope file, 16 MiB total, 0600, hashed scope keys; is optional Secret-Service encryption required in 0.9 or deferred? | As proposed; encryption deferred with explicit note |
| OQ-3 | Adaptive surfaces: only the explicit suggestions chooser (plus explicit map/elements provenance) in 0.8/0.9; no adaptive reordering of reading, quick-nav defaults, elements list or Related without evidence | Yes |
| OQ-4 | Map timing: content map chooser in 0.8.0, full `Mode::Map` + experience map in 0.9.0, default-on only after the 1.0 study (PM-11) | Yes |
| OQ-5 | Own weights: corpus = fixtures + synthetic + consented sanitized local graph snapshots; weight licence GPL-3.0-or-later with embedded provenance; Degtyar adapter external only, never redistributed; pack shipped only if gate passes | Yes |
| OQ-6 | Model architecture: GRU h=32 default (64 configurable) vs a linear-recurrent alternative; optional bake-off only if competitive on replay criteria (top-1/MRR, checkpoint size, p99) | GRU h=32; no bake-off unless reviewer contests |
| OQ-7 | 0.8.0 minimum scope if capacity is tight: 0.8a + 0.8d + 0.8e (heuristics) with map/weights to 0.8.1 | Yes |
| OQ-8 | 0.9 RC packaging/takeover/onboarding depends on ADR-0012/0020 (not yet written); confirm architect writes them before 0.9 start | Yes |

## 14. Evidence index

- **Read for this ADR:** `CLAUDE.md`; `docs/status.md`; `docs/plan/phase-3.md` §1.1; `docs/decisions.md`
  tail; `docs/adr/0002` §8–§9; `0024` §2.1–§2.11; `0027`; `0028`; `0029`; `0031`; `0032`; `0034`
  §types/chooser (code `crates/gorca-core/src/chooser/types.rs:196-209`); `0036` §3.9/§4.3/§8;
  `0037` §1–§13; `docs/config-reference.md`; `CHANGELOG.md` 0.7.0; review
  `docs/reports/2026-12-23-reviewer-block070.md`; `docs/reports/2026-12-23-math-researcher-degtyar-070.md`;
  `docs/reports/2026-12-22-math-researcher-dissertation-060.md`;
  `docs/reports/2026-10-12-multimodal-vectors-som.md` §6; `docs/reports/2026-10-12-architect-prior-art.md`;
  `docs/plan/checklists/content-backend.md`.
- **Code verified on `main`:** `crates/gorca-cpu/src/{lib,feature,table,registry}.rs` and
  `hints.toml`; `crates/gorca-vector/src/lib.rs`; `crates/gorca-content/src/*`; `crates/gorca-features/src/*`;
  `crates/gorca-fact-api/src/*`; `crates/gorca-core/src/fact_runtime.rs`; `crates/gorca-core/src/representation/*`;
  `crates/gorca-core/src/chooser/types.rs`; `crates/gorca-graph/src/types.rs`; `crates/gorca-model/src/{node,sem/*,fact}`;
  `crates/gorca-fuse/src/s4.rs`; `crates/gorca-config/src/settings.rs` `[experimental]` rows;
  `crates/gorca-plugin-host/src/cache.rs`; `xtask/src/deps.rs`; `.github/workflows/ci.yml`.
- **Measured/computed inputs cited:** 0.7 gate run `gates-20261223T100330Z-u3BRYc` (CB-1..CB-6,
  CB-8..CB-10 pass; CB-7 partial); 0.7 latency numbers (CHANGELOG); SOM report numbers (§6.2–§6.4);
  Degtyar parameter/complexity checks (DEGTYAR-070 §2.3); 0.6/0.7 goldens and exports (ADR-0036
  §12, ADR-0037 §13). No code was implemented and no process was run against the live session in
  this architect pass.

## 15. As-built notes (Block 0.8.0, accepted 2026-12-23)

Accepted by the orchestrator with these as-built notes. All new flags are off by default,
restart-scoped, forced off in safe mode; the block was released in 0.8.0 on 2026-12-23 (final
evidence recorded, reviewer re-check completed: M1/M3/M4/M5/M6 fixed, M2/M7 resolved in
release staging, R2-1 fixed, R2-2 disclosed). Details and user behaviour are in
[`docs/user-guide/adaptive-layers.md`](../user-guide/adaptive-layers.md),
[`docs/config-reference.md`](../config-reference.md) and
[`docs/plan/checklists/adaptive-layers.md`](../plan/checklists/adaptive-layers.md).

- **0.8a — layers and contracts:** new pure crate `crates/gorca-layer` (neutral, tokio-free)
  with the four typed envelopes (`Fact`, `Intent`, `Feedback`, `Output`), L0–L7 DAG validation,
  layer descriptors/states/degrade codes, capability and budget bounds, append-only augmentation
  groups (`nav.quicknav_hint`, `nav.landmark_hint`, `content.description_annotation`,
  `content.image_alt_annotation`), text-free `ExpEvent`/checkpoint metadata types, truth
  separation helpers, schema-12 flag types and the frozen contract/table version registry
  (`gorca.fact.v1`, `gorca.intent.v1`, `gorca.gv.v1`, `gorca.content.v1`, `gorca.field.v1`,
  `gorca.exp.v1`/`v2`, `gorca.map.v1`, `gorca.weights.v1`, `gorca.pres.v1`, `gorca.output.v1`,
  `gorca.layer.v1`); `ChooserEffect::RunCommand` and validated command execution in the chooser.
  `docs/design/layers.md` (planned in 0.8a) is **not written yet**; the user guide and this ADR
  hold the architecture text.
- **0.8b1–b2 — compute:** see [ADR-0038 §7](0038-compute-layer-completion.md) for kernels,
  classes, screening, CI matrix and measured numbers. Content goldens and outputs stay
  bit-identical; the 0.8b3 profile (CD-P), full CD-B1, hints refresh and final CPU evidence are
  pending.
- **0.8c — `gorca-map`:** deterministic batch SOM (`map.v1`: side formula clamped 4..8, PCA
  fixed-sign init, 30 iterations, sigma side/2→0.5, BMU tie by cell index ascending), anchored
  incremental update with sufficient statistics and hysteresis (`λ = 0.1·N/K`, `ε = 0.25·median
  QE²`), fallback reasons (`empty`, `small-data`, `degenerate`, `few-cells`), QE/TE/empty/load
  metrics and `trust@10`, bounded snapshots (≤ 2 MiB accounted, ≤ 65,536 items, D ≤ 512).
  Core content-map runtime/worker is wired (`browse.map` triggers a bounded build from content
  `node_views` and caches immutable generations, 8 MiB / 4 scopes, 2 s build and 200 ms update
  deadlines, 500 ms debounce, revocation/scope-close purge). Final D=512 fixture measurements
  (`gates-20261223T184002Z-TAZPkX`): build 2k p95 58.75 ms (≤100 ms), 10k p95 363.13 ms
  (≤500 ms); update 2k p95 8.20 ms, 10k p95 43.64 ms (≤200 ms); 2k 64 cells, 23 filled, empty
  fraction 0.6406, `trust@10` 0.9700, TE 0.0; max map 2 MiB cap; canary 0. LC-G6 remains partial:
  no comparison against the 2026-10-12 QE/TE/trust baseline fixture or public Python SOM
  reference file.
- **0.8d — `gorca-exp`:** deterministic integer `exp.heur.v1` (prior/freq/recency/transition/
  outcome, weights 4/2/3/2, shrinkage 8/4/4, 14-day half-life capped at 60 days, 4096 contexts,
  16 commands/context, 4096 transitions, 256 KiB aggregate bound), cold-start baseline order,
  explain contributions, `gorca.exp.v1` codec (`GEXP`, 56-byte header + tables + SHA-256,
  fail-closed decode, 4 MiB cap), atomic `0600` writer with `0600` directory and `.exp.1` rollback
  generation, HMAC-SHA-256 scope tag from a `0600` per-install key. Recorded final evidence:
  predict p99 0.109 µs (target ≤100 µs), checkpoint 168 bytes with `0600` file / `0700`
  directory, canary 0, reset removes caches/checkpoints while `install.key` stays. LC-G5 remains
  partial: offline held-out replay top-1/top-3/MRR vs static baseline is not present in 0.8.0.
- **0.8e — core runtime, schema 12, commands:** experience collector (privacy gate before any
  key/event; only explicit navigation commands; excluded private/secret/sensitive/editable/
  terminal/password contexts; integer-only events; 256-slot drop-oldest ring; 16-entry worker
  queue; save every 300 s while dirty; 750 ms checkpoint I/O deadline; corrupt/newer/scope-mismatch
  checkpoint fails closed untouched; `experience.reset` scope/all confirmation deletes
  checkpoints including `.exp.1`), supervised experience and map workers with restart, map
  chooser with live labels and `JumpTo`, suggestions chooser with `RunCommand`, schema 12
  (`experience`, `experience_heuristics`, `experience_model`, `experience_map`, `learned_weights`,
  active `map_surface`; stamp-only 11→12 migration with fixture; config-check warnings; safe mode
  off), commands `info.suggestions`, `browse.map`, `browse.experience_map`, `experience.reset`
  and the six `report.*` toggles, en/ru strings, `exp_*`/`map_*`/`exp_layer_*` counters. As-built
  differences from the ADR: **only the single global scope** is implemented (per-site scope
  checkpoints and the separate per-user prior are deferred); `report.map_partial` and
  `report.map_cell` exist as live keys/toggles but have no emitting path yet;
  `experience_model`/`experience_map` layers register as `Degraded { reason: Unsupported }`;
  the full layer health table is a Rust API and only the two layer state names appear in
  counters (no `gorca doctor` command). Final evidence (`gates-20261223T184002Z-TAZPkX`, partial):
  private-session N2, X5-X6-X10, SCHEMA-12 and COUNTERS-HEALTH pass, canaries 0; portable CB-6
  fused scan 100k missed its 20 ms limit at 21.062 ms (host 10.353 ms pass; isolated rerun
  13.49 ms pass), disclosed under CD-B1/bench; LC-G4 partial
  because key→speech Δp99 0.014 ms is measured in the 0.6 v1-background test while full
  suggestion-query and checkpoint reader-stall timings are unmeasured; LC-G8 partial (SIGSTOP/
  SIGKILL subprocess and disk-full writes not injected); LC-G9 partial (no single per-result
  explain record for learned-weights semantic-alt).
- **0.8f — own weights:** deterministic Python pipeline `tools/research/weights/train_weights.py`
  and `eval_report.json`; fixture pack `crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt`
  (944,864 bytes, SHA-256 `d3ef28f4…af64a`, own kind, GPL-3.0-or-later, 19 tensors, `learned.v1`);
  `gorca.weights.v1` codec/verifier (`GWGT`, deterministic sorted-header JSON, 64-byte aligned f32
  tensors, trailing SHA-256, hard 64 MiB / own 16 MiB caps, fail-closed validation, license check);
  learned projection/fusion/enrichment/ranking operators; frozen `similarity.v3` (text 42598,
  struct/layout 58982, code 62258, fusion 45875, kmax 16); runtime activation wired in the daemon
  (pack path `--weights-pack`/`GORCA_WEIGHTS_PACK`/`$XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt`,
  loaded only when `representation && semantic_graph && learned_weights`; failures fall back to
  closed-form); `gorca weights verify --weights-pack=PATH [--json]` (positional `PATH` also
  accepted) prints metadata only; `degtyar_adapter`
  kind accepted by the codec but no adapter mapping/validation path and no shipped pack. The
  pipeline uses only the synthetic multiview fixture. **LC-G7 held-out quality gate is NOT met**
  (`in_sample_met = true`, `held_out_structural_met = true`, `held_out_met = false`,
  `no_enrich_gate_met = false`, `pack_gate_qualified = false`; held-out degraded MRR@10 delta vs
  no-enrichment mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12). The bundled pack is a
  fixture/provenance example only and must not be shipped or enabled as a production pack;
  production use requires an own corpus and held-out validation with the included pipeline.
  Training repro is byte-identical (944,864 bytes, SHA-256 `d3ef28f4…af64a`).
- **0.8g — evidence/docs:** docs (config reference schema 12, adaptive-layers guide, acceptance
  checklist, status/phase-3/decisions, ADR statuses) synced after the must-fix round and final
  gate run `gates-20261223T184002Z-TAZPkX` (release, `powersave`, load ~4.8–6.1, 0 failed steps):
  PASS LC-G1/G2/G3/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH; PARTIAL LC-G4,
  LC-G5, LC-G6, LC-G7, LC-G8, LC-G9, CD-B1/bench, nested CB-7; CD-P open; LC-G7 quality gate
  failed as above. Reviewer re-check completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release
  staging; R2-1 fixed, R2-2 disclosed) and the block was released in 0.8.0 on 2026-12-23.
  Remaining limitations: nested CB-7 residuals (allocation profiler and repeated-rebuild soak unmeasured),
  LC-G4 v2-worker load/reader stall unmeasured, CB-8 full GTK daemon partial, and no blind-user
  study/default-on.
- **Deferred by design in 0.8.0:** `experience_model` GRU and `gorca.exp.v2`, experience map and
  full ADR-0002 §8 `Mode::Map`, plugin navigation-hint runtime (0.8.1), grouped Related (0.8.1),
  2-hop content alternative evaluation (0.8.2), learned enrichment/hierarchy/gist (0.9),
  checkpoint encryption and Secret-Service key management, cross-device/cloud learning, adaptive
  reading order. `unverified` items above are marked pending rather than claimed.
