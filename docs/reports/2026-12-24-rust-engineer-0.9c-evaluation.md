# 0.9c learned v2 / hierarchy / gist / hints evaluation

Date: 2026-12-24. Author role: rust-engineer. Slice 0.9c (ADR-0039 §4.6/§8, block 080 plan
§5.3). No ADR was edited and no old report or artifact was overwritten.

## 1. Implemented surfaces

- **Learned v2 pack**: `gorca.weights.v2` binary format 2, `learned.v2`, `similarity.v4`,
  attention `W`/`a` tensors, strict version/attention validation, deterministic
  `encode_pack_v2`; `learned.v1` and `similarity.v3` remain accepted unchanged. A missing,
  malformed or mismatched v2 pack falls back fail-closed to the closed-form hashed path; runtime
  cache keys distinguish `related.v2+learned.v1` and `related.v2+learned.v2`.
- **Deterministic hierarchy**: `gorca-content/src/hierarchy.rs` (`hierarchy.v1`) bounded
  deterministic Louvain (exact integer gain, frozen ties, renumbering) and structural
  section/fallback grouping.
- **Grouped Related**: `RelatedSource` exposes document structural sections when the warm index
  has >=2 non-empty groups and at least one view; otherwise deterministic Louvain communities,
  else the historical flat category. Categories partition ranked items; cold indexes stay flat.
- **`browse.gist`**: implemented (`Repeat{max:2}`, gate `Summaries`), deterministic extractive
  MMR (`gist.v1`) with mandatory scope/length disclosure, expand on repeat, secret/redacted
  candidates dropped fail-closed and counted, source-order sentences, en/ru catalog.
- **Plugin hints runtime**: advisory `PluginHints` store keyed by `SrcNodeId`, typed hint groups,
  provenance tier/confidence/hedging, retraction on token drop and clear on mask/scope close; the
  elements chooser appends attributed annotation/nav hints to detail without changing observed
  labels or order; `info.suggestions` annotates existing browse candidates with hint provenance
  and never adds or auto-enables behavior.
- **2-hop content alternative**: offline evaluation helper
  `semantic_alternative_two_hop_offline`; the runtime path still rejects `max_content_hops > 1`.

## 2. Offline evaluation harness

Script: `tools/research/weights/train_weights_v3.py` (reads the local corpus and verified v1
pack; writes a new v2 pack and report; never overwrites the v1 candidate). The real-app corpus
is local-only at `~/.local/share/gorca-training/corpus-v1/corpus.json` (928 held-out queries;
splits by topics t13–t16, fit t01–t08, val t09–t12). New local artifacts:

- v2 candidate: `~/.local/share/gorca-training/artifacts/gorca-weights-real-v2.gwgt`
  (5,148,448 bytes, SHA-256 `a5e972456911c4ec26549465fc3e08c0091059e050593c9cc4fe6c7eafa305c6`,
  27 tensors; deterministic re-encode equal).
- Report: `~/.local/share/gorca-training/artifacts/eval-report-real-v2.json`.
- v2 attention tensors are identity `W` and zero `a` (uniform neighbour attention), retaining
  the trained v1 projections/fusion/enrichment/RRF; `similarity.v4` rows equal the v1 fit+val
  calibration because the fused vector space is unchanged. Attention training was not run in
  0.9c; the v2 operator path, fallback and equivalence are tested in Rust.

### Held-out IR metrics (real-app corpus, n=928)

| Method | MRR@10 | P@5 | P@10 | Recall@10 | degraded MRR@10 / P@5 | mixed MRR@10 / P@5 |
|---|---:|---:|---:|---:|---|---|
| hash closed-form | 0.2275 | 0.1769 | 0.1586 | 0.0306 | 0.1900 / 0.0796 | 0.6133 / 0.1417 |
| learned v1 (`similarity.v3`) | 0.8503 | 0.7638 | 0.7080 | 0.1527 | 0.6797 / 0.5286 | 0.8959 / 0.2861 |
| learned v2 (`similarity.v4`) | 0.8503 | 0.7638 | 0.7080 | 0.1527 | 0.6797 / 0.5286 | 0.8959 / 0.2861 |

- v1 vs hash all-query MRR@10 delta **+0.6228**, bootstrap 95% CI [0.5947, 0.6489] (2,000
  samples); P@5 delta +0.5869, CI [0.5593, 0.6140]. v2 vs v1 MRR@10/P@5 delta 0.0000
  (identical ranking on held-out observed views).
- Per-language v2 MRR@10 / P@5: ar 0.8055/0.7214, de 0.8316/0.7048, en 0.8605/0.7937,
  ru 0.8531/0.7740, zh 0.8716/0.7833. Floors en P@5 >= 0.60, ru >= 0.55 are met.
- Textless (un-described image) queries score 0 for all methods (expected corpus limit:
  synthetic textless images share geometry classes).

### Degtyar recovery cosine (held-out degraded queries, true view vs inferred view)

| Method | n | mean cosine | struct mean | layout mean |
|---|---:|---:|---:|---:|
| learned v1 | 1,562 | 0.99896 | 0.998995 | 0.998915 |
| learned v2 (uniform attention) | 1,562 | 0.99896 | 0.999000 | 0.998916 |

### Latency (Python reference ranking wall time, 928 held-out queries)

hash closed-form mean 2.25 ms / p95 2.38 ms; learned v1 mean 3.06 ms / p95 3.72 ms; learned v2
mean 3.00 ms / p95 3.60 ms. These are offline Python reference numbers; Rust runtime/enrich
goldens and 10k latency gates live in `gorca-testkit` and `gorca-bench`.

### `D(A)` and task metrics

`train_weights_v3.py` implements the ADR-0036 §3.10 `D(A)` formula
(`delta_i=(a_i-best)/(boundary-best)`, equal weights, explicit boundaries, no clipping) and
reproduces the boundary self-check: best D = 0.0, boundary D = 1.0, worse-than-boundary D = 2.0
with `out_of_range=true`. Human-study task metrics (ILT, IRS, FASR, SCI, MRE; NASA-TLX separate)
are not available in 0.9c; `D(A)` is computed only from an explicit `--task-metrics` file and
the report records `study_data: not_available`. No thesis Table 4 numbers were used as targets.
Study protocol: `docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`.

## 3. Tests and gates

- `crates/gorca-content/src/v2_tests.rs`: v2 codec/version/attention/fallback/equivalence,
  Degtyar adapter validation, similarity.v4 fail-closed, offline two-hop.
- `crates/gorca-content/src/hierarchy_tests.rs`: determinism, tie-break, bounds, structural
  grouping.
- `crates/gorca-content/src/gist_tests.rs`: determinism, disclosure, secret/redacted filtering,
  MMR diversity, bounds.
- `crates/gorca-core`: grouped Related test, `browse.gist` disclosure/expand/secret test, plugin
  hint admission/hedging/retraction/mask tests, elements chooser provenance test, learned v2
  runtime activation/equivalence/fallback test.
- `crates/gorca-core/src/commands/tests/preview.rs`: gist gate/scope boundaries.

Final gate results (2026-12-24):

- `cargo test -p gorca-content --lib`: 71 passed, 0 failed, 1 ignored.
- `cargo test -p gorca-core --lib`: 1925 passed, 0 failed, 11 ignored.
- `cargo test -p gorca-i18n --lib`: 30 passed.
- `cargo test -p gorca-testkit --test weights_gates`: 1 passed; `content_gates`: 3 passed;
  `layer_gates`: 1 passed, 1 ignored; `representation_gates`: 1 passed, 4 ignored.
- `cargo test -p gorca-core --test related_quality`: 1 passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo run -q -p xtask -- deps`: ok (59 crates, 341 packages); `strings`: ok (1316 literals,
  285 allowed); `legacy`: ok; `build-ext`: debug and release wasm built.
- Real v2 pack: `~/.local/share/gorca-training/artifacts/gorca-weights-real-v2.gwgt`
  (5,148,448 bytes, SHA-256 `a5e972456911c4ec26549465fc3e08c0091059e050593c9cc4fe6c7eafa305c6`,
  27 tensors, deterministic re-encode true). `gorca weights verify` exits 0 but prints stale
  `"format":"gorca.weights.v1"` (daemon hardcodes `WEIGHTS_VERSION` at
  `crates/gorca-daemon/src/weights.rs:142`, outside 0.9c paths).
- `tools/research/weights/train_weights_v3.py` is ignored by `.gitignore:10 research/`; it must
  be force-added by the orchestrator like prior training scripts. Old v1 reports/artifacts were
  not modified.
