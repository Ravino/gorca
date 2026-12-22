# Block 0.6.0 architect design report: math and immersive representation research preview

Date: 2026-12-22. Author role: architect. Status: design report supporting
`docs/adr/0036-math-representation-preview.md` (r1, Proposed). No code was implemented or changed;
no tests were run against a live session.

## 1. Inputs and verified facts

Read in full: `docs/reports/2026-12-22-math-researcher-dissertation-060.md` (DISS). Read targeted:
`docs/status.md:265` (roadmap 0.6), ADR-0002 (§3, §5.2/§5.3, §6, §7, §11, §13, §16), ADR-0022
(§2.1, §2.5, §2.9), ADR-0024 (§2.1–2.7, §2.11–2.12), ADR-0034 (§2.3), ADR-0035 (full), ADR-0005
(§3, §7), ADR-0014 (§10), `docs/adr/0005..0035` section headers, `docs/decisions.md` tail,
`docs/status.md` release blocks, `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md`
(headings and inventory).

Code verified on `main` (2026-12-22):

- `crates/gorca-graph` (GV-1..GV-5): `NodeFeatures` (`types.rs:135`, fields role, flags with
  `struct_known` bit 7, depth, toolkit, redacted, sibling/child counts, name/desc/text lengths,
  app_class, sem_rev, bounds, hashes); `EdgeKind` (`types.rs:191`: Child, FlowNext, LabelledBy,
  DescribedBy, Controls, FlowsTo, GeomBelow, GeomRightOf); CSR `GraphSnapshot` (`types.rs:257`);
  `build_snapshot` (`build.rs:89`) takes `NodeProvider::Id` but does not return the ids;
  `privacy.rs` redaction; `export.rs` JSONL; `graph_snapshot` on `Reader` (`review/graph.rs:129`),
  `MirrorRead::graph_snapshot` (`gorca-mirror/src/store/mod.rs:58,639`), `WebDoc::graph_snapshot`
  (`gorca-doc/src/web/graph.rs:115`); CLI `gorca debug graph-export` (`gorca-daemon/src/graph_export.rs`).
  G1–G4 numbers from `docs/reports/2026-12-21-test-engineer-m21-s17-final.md`.
- `gorca-core`: `ReviewMsg::JumpTo` (`review/mod.rs:85`), `JumpTarget`/`JumpReason`
  (`review/jump.rs:20-37`), `review_jump_to` (silent; validates scope/node/offset; enters Review or
  moves cursor; sets browse cursor for Document); `ChooserSource` trait (`chooser/source.rs:18`);
  `ChooserEffect::{MoveTo, CopyText, Speak}` (`chooser/types.rs:194`); effect dispatch
  (`chooser/reader.rs:461`); `elements_move`/`elements_activate` (`browse/elements.rs:54,96`);
  `ChooserSource` built-ins and `input.command_list`; `RuntimeGate::{Pointer, VirtualCopy}` +
  `gated_chord_grabs` (`commands/spec.rs:50`, `commands/compile.rs:491`); `Mode` enum
  (`mode.rs:69`); find X-11 `SecretLines` filter (`find/mod.rs`, `find/doc.rs`).
- `gorca-config`: `SCHEMA = 9` (`settings.rs:10`), `MIGRATIONS` 1→9 (`load.rs:75-86`),
  `SettingDef` + `classify` default-deny `(Base,false,true)` (`settings.rs:1947,1999`),
  `row_restart`, `sections()`, `defaults_toml`; safe-mode handling (`gorca-daemon/src/lib.rs:905-950`).
- `gorca-present-ir`: `Reason` codes 0..=11 with `Unknown(u16)`; append-only rule (ADR-0022 §2.5).
- `gorca-model`: `SemRole` codes (0..93; `Math=39`, `Figure=23`, `Img=29`, `Table=66` etc.),
  `StructFlags`/`SemFlags`, `gorca_model::fact::ContentKey(u128)` (`fact.rs:55`).
- `xtask/src/deps.rs`: `NEUTRAL`, `TOKIO_FREE`, `MODEL_ONLY` (gorca-graph model-only), rules 1–14.
- `Cargo.toml`/`Cargo.lock`: no `gorca-represent`/`gorca-vector`/`gorca-features`; no `blake3`
  anywhere in lock/cache; `sha2 0.10.9` in the lock (used by `gorca-plugin-host`), `smallvec`,
  `proptest` present in lock.

No 0036 ADR existed (`docs/adr/` ended at 0035).

## 2. Key design findings and decisions

### 2.1 Corrected mathematics (DISS §1.7, thesis pp. 38–43, 45–47)

- **Printed Eq. (4) is defective.** Normalising `φ` over selected channels `M` makes excluded
  requirements vanish. The ADR ports the fixed-denominator form `Σ_{m∈M} r_m u_m k_m / Σ_{m∈C} r_m`
  and freezes the printed counterexample as a negative test (blind profile: printed 1.0 vs fixed
  0.15 for `M={speech}`, 1.0 vs 0.5 for `M={speech,braille}`; non-monotone printed
  `φ({visual})=1.0 > φ({visual,auditory})=0.5`).
- **Mean-normalised objective.** `F(M) = (1/|V_pres|) Σ_{v∈V_pres} φ(v,M) − λ|M|`. `V_pres` is
  computed once under current policy `M_cur` and held fixed across candidate `M` (otherwise the
  denominator changes with `M` and separability fails). Raw Eq. (7) differs in 39–68 % of scopes in
  the verified simulation.
- **Exact small-set solver.** `|C|=3`: enumerate ≤ 7 non-empty subsets of `M_cur` with an exact
  integer score (tie-break smaller `|M|`, smaller bitmask) — O(21n), exact. Because the fixed
  denominator makes `φ` linear in the channel indicator, the rational objective separates into
  `Σ_{m∈M}(A_m − λ)`; exact optimum is `{m | A_m > λ}` in O(n|C|) with zero approximation gap
  (proved in ADR §3.5; A1 enumeration matches stored quantised values, A2 is oracle/future).
- **`M*` is diagnostic only.** Never toggles speech/braille; not spoken as scores; appears in the
  deterministic field export and diagnostic test. `λ = 0.15` from thesis working range [0.1, 0.3],
  heuristic and versioned.

### 2.2 Representation correction: per-mille inputs, Frac16 outputs (not u8/255, Q8)

DISS §3.2 proposed `u8/255` requirement/availability and Q8 weight storage while listing Q16
goldens computed from exact rational inputs. A 1/255 grid cannot represent 0.3 or 0.7 exactly:
with `r=(255,77,179)/255`, `u_speech=128` the worked `u=(0.5,1,1)` case yields φ = 49240 instead
of the verified 49151; the blind case yields 32832 instead of 32768. The ADR therefore uses
**per-mille `u16` inputs (0..=1000)** and **Frac16 `u16` outputs with denominator 65535** (0 and 1
exact), exact integer arithmetic, round half up, no floats in field math. All thesis table values
are multiples of 0.05, so every verified golden is exact:

| Check | Exact value | Frac16 |
|---|---|---|
| Worked example, `M=all`, `u=(1,1,1)` | 1 | 65535 |
| `u=(0.5,1,1)` thesis (`u=(1000,1000,500)` gorca order) | 0.75 | 49151 |
| `u=(0,1,1)` thesis (`u=(1000,1000,0)`) | 0.5 | 32768 |
| Fixed `M={speech}` blind | 0.15 | 9830 |
| Fixed `M={braille}` blind | 0.35 | 22937 |
| Formula vertex `r=(0.9,0.5,0.3)` thesis, `u=(0,1,1)` | 8/17 | 30840 |
| `ψ` with `W=0.9` | 36/85 | 27756 |
| Constants | 0.5 / 0.75 / 0.9 | 32768 / 49151 / 58982 |

Verified with exact rational arithmetic in Python (`/tmp` heredoc, no repo files). The same
correction applies to edge weights (`u16` per-mille instead of `u8` Q8) to preserve the `ψ` golden.
`ExactF32` for 0.6c stays f32 per ADR-0002 §5.3 VI-3/VI-4; Q8 vectors were rejected because
ADR-0002 bans i8 quantisation for embedding recall and f32 D=256/64 fits the 96 MiB cap with
dedupe postings.

### 2.3 Edge accessibility and structural containers

Thesis Eq. (5) `ψ = W·min(φ_i,φ_j)` gives ψ=0 around excluded structural containers (`R=0`),
blocking 2-hop sibling alternatives through a parent. The ADR defines endpoint coverage `c(v)`:
`φ` for scored content, `1.0` for `ExcludedStructural` (transparent), `0` for `Redacted`/`Unknown`;
`ψ = W·min(c_i,c_j)`. Targets of alternatives must be `Covered`; structural nodes are never
targets; redacted edges have weight/ψ 0. Two deterministic relaxation passes over the undirected
overlay compute the nearest covered alternative (≤2 hops, tier order semantic > containment >
sequence/geometry, score `(tier, min_phi, min_psi, hops, target index, kind sequence)`) for every
node at build time in O(n+e), stored as `(alt_target u32, alt_hops u8, alt_kind u8)` — O(1) lookup
on the Reader.

### 2.4 Tables and statuses

`RequirementTable req.v1` (role sets + conditions, per-mille): text (1000,100,0), code
(1000,300,0), table family (700,600,200), math (500,800,200), figure described (800,200,0),
figure name-only (800,200,200), undescribed figure (0,0,1000), structural roles excluded, fallback
with content → text, no content → excluded; `Redacted`/`!struct_known` precede all. `WeightTable
wt.v1`: Child 900, FlowNext 800, LabelledBy 950, DescribedBy 900, Controls 850, FlowsTo 800,
GeomBelow/GeomRightOf 500; `c_struct` 1000/750. Status precedence: Redacted > Unknown >
ExcludedStructural > Covered (φ≥32768) / Partial (0<φ<32768) / Uncovered (φ=0). Unknown ≠ Absent.
Redacted nodes excluded from lists/counts/speech. `M_cur = {}` reported as "no output channel
active". All table values heuristic `[H]` and versioned; formulas exact and fixed.

### 2.5 User-visible preview and schema 10

- Commands: `info.coverage` (Repeat max 2), `browse.coverage_list` (chooser "Scope coverage":
  Uncovered, Partial, Unknown, Covered; JumpTo on Enter), `browse.coverage_alternative`; reserved
  `browse.related` (0.6c) and `browse.gist` (stretch). Contexts Focus|Browse|Review. **No default
  bindings**; new `RuntimeGate::{Preview,Related,Summaries}` gates non-gorca chord grabs; commands
  discoverable via `input.command_list`; explicit outputs exempt from `report.*`; no automatic
  announcements; outputs via existing PresIr + renderer (append-only `Reason::Preview`); no mode
  added; `ChooserEffect::JumpTo` additive variant + `TAG_REPRESENT = 4`; `build_snapshot_with_ids`
  additive in `gorca-graph` (types/export unchanged, 2601 B fixture untouched).
- Schema 10 `[experimental]`: `representation`, `related`, `summaries`, `map_surface` (reserved,
  ADR-0002 §8/§13); all bool false, `(Base,false,true)`, `Apply::Restart`, safe mode forces false,
  migration 9→10 stamp-only; `related`/`summaries` reserved in 0.6b, effective only when parents
  are on; config check diagnostics for inconsistent combos, never startup failure.
- Scope selection: Browse doc → Document; Review doc/doc-position → Document; Review native node →
  its surface; Review Desktop → Desktop; Focus → focused surface (else Desktop; else boundary).
- Diagnostics: counts/bytes only in existing status/counters; `gorca debug field-export` (fixture
  mode now; separate schema `gorca.field.v1`, deterministic, no text/timestamps); live-scope seam
  keeps the same open item as `gorca graph-export`.

### 2.6 Architecture and privacy

- New pure crates: `gorca-represent` (depends only on `gorca-model` + `gorca-graph`), optional
  `gorca-vector` (`ExactF32`), `gorca-features` (ADR-0002 subset). Add to `NEUTRAL`/`TOKIO_FREE`,
  new xtask rule 15. No HTTP/TLS/ort, no connector types, no model, no sidecar.
- Core `representation/` worker (spawned only when effective representation on; on cpu pool):
  receives cheap `DocRead`/`MirrorHandle` clones, builds GV snapshot (with ids) then field, latest-wins
  per scope, generation/epoch, cooperative cancel every 256 nodes, catches panics, no unwrap.
  Reader only reads immutable `Arc<ScopeField>` cache (32 MiB LRU) and precomputed lists; cold
  chooser pending via existing listener; cold `info.coverage` says not ready and warms; no late
  automatic speech.
- R2 privacy: only GV `NodeFeatures`; existing redaction X-5/X-6/X-7/X-10/X-11; no text; redacted
  excluded. R3 privacy: eligibility before key (X-1..X-3, X-5/X-6/X-10, X-7 terminal excluded,
  X-11 line filter), session-random 32-byte RAM key zeroised, RAM-only store ≤96 MiB LRU, posting
  dedupe, no files/logs/vectors; on-demand lazy scope encoding (documented subset of K-I3, no
  app/doc actor changes). `HashNgramV1`: text D=256 + structure D=64 (role/depth/child-bucket/
  flags/app_class), word unigrams + char 3-grams with boundary markers, signed keyed buckets,
  `1+floor(log2 tf)`, sorted-token accumulation, f64 norm → f32 unit vectors; related = weighted RRF
  (text 1.0, structure 0.5, graph proximity 0.25; k=60), deterministic ties, labels resolved at
  page time.
- Hash primitive Q-3: ADR-0002 names keyed BLAKE3; `blake3` is absent from lock/cache. ADR uses a
  `KeyedHash` trait with the exact domain string and 128-bit truncation; recommends adding pure-Rust
  `blake3` if approved, fallback HMAC-SHA-256 via already-present `sha2`. Only blocks 0.6c.
- R4b gist (stretch): extractive MMR (`λ_mmr=0.7`, k=3 default, no hard candidate cap, deadline),
  mandatory scope/length disclosure, expand, domain-order presentation; keys/commands reserved.

### 2.7 Gates, slices, deferrals

Gates R-1..R-11 in ADR §9: goldens/properties/negative tests; determinism; canaries; overlay
≤1 ms/10k, ≤10 ms/100k (G1 baseline 2.404/3.115 ms, 22.465/23.511 ms); warm chooser ≤15 ms p99,
warm summary/alternative ≤5 ms p99; M-1 Δp99 ≤0.5 ms (target ≤0.2), p99<15 ms; deadline conformance
under SIGSTOP/slow/kill; memory ~28 B/node + 17 B/edge (~0.5/4.8 MB), cache 32 MiB, store 96 MiB;
0.6c exact scan 1/10 ms, warm ≤30 ms p99, cold 2k ≤400 ms p95, quality MRR@10 ≥ lexical baseline
with top-5 precision@5 ≥0.60; private-session chooser/JumpTo; no regressions.

Slices: **0.6a** `gorca-represent` + Python reference + vectors (rust-engineer + python-engineer,
disjoint); **0.6b** core worker/R1-R2 coverage chooser/alternative/`ChooserEffect::JumpTo`/commands/
gates/schema 10/`field-export`/diagnostics + id-parallel builder + private-session/canary/perf
(rust-engineer, test-engineer, perf-engineer); **0.6c** optional `gorca-vector`/`gorca-features`/
related (rust-engineer, python-engineer, test-engineer, perf-engineer) gated on capacity + quality;
**0.6d** docs/evidence/acceptance (tech-writer + test/perf evidence). Recommended 0.6.0 release
minimum is 0.6a+0.6b+0.6d; 0.6c conditional; R4b 0.6.x. Deferred: ONNX/e5 sidecar semantic find,
OCR/SigLIP/pixels, label memory/persistence, MapSurface/SOM/PPR/salience, HNSW, provenance weights,
hybrid find, abstractive summaries, VR/haptics, RDF/OWL, FLF/DLF, auto channel toggles, live push
bindings, blind-user study/default-on.

## 3. Open questions for orchestrator/owner

1. **Q-1 scope:** 0.6.0 minimum R1+R2 vs target including 0.6c? ADR default: minimum ships,
   0.6c conditional.
2. **Q-2 math sign-off:** fixed denominator, mean-normalised objective, fixed `V_pres`, transparent
   structural endpoints, per-mille/Frac16 integers, `M*` diagnostic only.
3. **Q-3 hash dependency:** add `blake3` (preferred per ADR-0002) vs HMAC-SHA-256 via existing
   `sha2`; blocks only 0.6c.
4. **Q-4 schema 10/commands:** `[experimental]` naming, four keys incl. reserved `map_surface`/
   `summaries`, Base/privacy/restart/safe-mode-off, no default bindings, command names
   `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative`, reserved `browse.related`,
   `browse.gist`.
5. **Q-5 memory/no-persistence:** 32 MiB field cache, 96 MiB store, RAM-only session key, no files.
6. **Q-6 R4b timing:** 0.6.x stretch (proposed) vs 0.6.0 after 0.6c.
7. **Q-7 blind-user study cohort** for later default-on gate (0.6/0.9); not blocking 0.6.0.

Carried note (not a new question): ADR-0035 §6 persistent-vs-per-run `StablePath` key split and
X-11 cross-node stream confirmation remain open; the field relies on the implemented fail-closed
GV redaction and does not change it.

## 4. Evidence and commands

- Design artifact: `docs/adr/0036-math-representation-preview.md`; decision line appended to
  `docs/decisions.md`.
- Numeric verification (scratch Python, `/tmp`, exact `Fraction`/integer arithmetic): all §3.2 and
  §3.3 goldens, printed-Eq. (4) negative values, non-monotonicity example, rounding constants;
  no repo code changed beyond this report, the ADR and the decisions entry.
- No tests were run (no implementation); no live session was touched.

## 5. Risks and unverified points

- Requirement/weight tables are heuristic priors; misclassification risk on virtual lists,
  name-only figures, CSS backgrounds, JSON ARIA roles; calibration fixtures and user review needed
  before default-on.
- Coverage depends on GV redaction and `struct_known` completeness; existing ADR-0035 §6 open
  items (X-11 stream confirmation, key split) remain; unfetched nodes appear `Unknown` and are not
  scored.
- R3 hashed n-grams are lexical/morphological (not semantic/cross-lingual); quality gate must be
  measured on a labelled ru+en corpus before enabling; if it fails, 0.6c defers with reserved keys.
- Hash dependency choice Q-3 affects only 0.6c; if `blake3` cannot be added, HMAC-SHA-256 preserves
  the ADR-0002 domain/128-bit contract for session-only keys.
- Latency/RAM targets are proposed until perf-engineer measures on the loaded host; G1 baseline
  numbers are from the synthetic snapshot bench, not a live app.
- Thesis Table 4 effect sizes are unverified; no default-on claim is made; blind-user study is
  deferred and required before changing defaults.
