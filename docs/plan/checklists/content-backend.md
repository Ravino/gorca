# Content backend acceptance checklist (Block 0.7.0)

Acceptance checklist for the Block 0.7.0 model-free content backend (ADR-0037 §8–§9, gates
CB-1..CB-10; slices 0.7a–0.7e). The user guide is
[`docs/user-guide/content-backend.md`](../../user-guide/content-backend.md), the presentation
field guide is [`docs/user-guide/representation.md`](../../user-guide/representation.md), and
the settings reference is
[`docs/config-reference.md`](../../config-reference.md#experimental-representation-preview).
The backend is off by default (`semantic_graph = false`, `semantic_alternative = false`) and this
checklist records that it stays off, opt-in and safe in every candidate before any default-on
discussion.

Status: slices 0.7a (pure `gorca-content` crate, Layout/Code/Ocr views and encoders, Python
reference and `content_vectors.json` goldens), 0.7b (content worker/index, Related v2, schema 11
keys and 10→11 migration, content-view counts, fixture-only `gorca debug content-export`,
counters, canary wiring), 0.7c (`Uncovered` semantic alternative with `ContentSimilar` and
`StructuralRelated`), and 0.7e (`gorca ctl commands bind` command/context validation; guide
example fixed to `focus`) are implemented and released in 0.7.0; 0.7d is this documentation
slice. The 0.7.0 must-fix round landed (evaluation losses/label-leak/cross-modal/recovery,
`channels.v1`, full `explain`; semantic-alt cold path independent of Related readiness; worker
supervisor cancellation and `SemanticAltCache` all-state eviction/expiry plus public
`semantic_alt_cache_bytes`/`semantic_alt_cache_entries` gauges; Code view only non-empty
eligible non-editable `Code`/`Math` code text; `thiserror` removed; Rust/Python calibration
tie-break matched; export symlink refusal and 0600 on existing files; two-scope build
reservation). The reviewer re-check (second pass, 2026-12-23) verified all seven must-fix
findings fixed with no residual blocker; Block 0.7.0 is released in 0.7.0. ADR-0037 is
Accepted (r2, 2026-12-23) with as-built notes in its §13. Calibration values are frozen in
code (`similarity.v2`: text `19661`; struct/layout/code/fusion `58982`; `kmax = 16`; `directed`)
with reference goldens in `tools/research/representation/content_vectors.json`; tick a row only
with a recorded result in a report under `docs/reports/`. Never overwrite a failing result.

Latest recorded complete gate run: `docs/reports/2026-12-23-test-engineer-block070-results/`
`gates-20261223T100330Z-u3BRYc/` — overall PARTIAL (release build, powersave, 16 CPUs, loadavg
2.407/2.862/3.188, head `e75a05dd`). CB-1..CB-6 and CB-8..CB-10 PASS on the fixtures (CB-4
calibration values frozen; CB-5 includes the Related-v2 60-query run and multimodal ablations;
CB-6 fused scan 10k 1.886 ms / 100k 13.276 ms p99, semantic-alt 10k 1.290 ms p99, warm content
query 10k 15.083 ms p99, cold build p95 2k 86.4 ms / 10k 403.6 ms, v1 scan 0.570/6.227 ms,
key→speech Δp99 0.027 ms). Disclosed conditions: **CB-7 PARTIAL** — store cap/partial, flag-off
zero, runtime index bytes and direct semantic-alt overlay bytes pass (168 B / 1 entry of the
16 MiB budget; synthetic-fixture RSS/VmHWM 48,504 KiB), while an allocation profiler for
flag-off zero allocations and a snapshot-level soak over repeated content rebuilds remain
unmeasured (flag-off is verified behaviourally: no worker channel/cache, zero counters);
CB-6 key→speech A/B is the 0.6 Reader test with background Related v1 builds (baseline
0.202 ms / loaded 0.229 ms p99, Δp99 0.027 ms; v2 content-worker load not separately
exercised); CB-8 `full_private_gtk_daemon` is partial (real Core + AccessKit connector over an
in-process channel, not GTK3/GTK4 daemon + key injection). Older failing/loaded runs
(071814Z, 073248Z, 080505Z, 090325Z, 092359Z, 093708Z, 093817Z, 095122Z) are retained
alongside. No archived calibration report exists under `docs/reports/` (values are in code and
`content_vectors.json`).

## Safety, privacy and test rules

- Run live checks only in a private session (`/live-test` rules: unique Wayland display, runtime
  dir and D-Bus addresses per run; no grabs, no `org.gnome.Orca.KeyboardMonitor` ownership, no
  live-session writes, never kill by name or pattern). Record PIDs you start yourself.
- Never touch the live desktop, a11y bus, Orca, gnome-shell, mutter or the session buses.
- Keep the preview flags off in any shared environment except the private test configuration.
- Plant canary strings in every excluded input class and search all outputs (chooser text, logs,
  diagnostics, counters, field and content exports, memory dumps of the RAM store); zero hits are
  required.
- Record host load, CPU governor, repeat count and commit for every timed or memory number.
  Keep failing or loaded runs labelled; rerun alongside them, never delete them.

## Setup record

Fill in before testing:

| Field | Value |
|---|---|
| Date, tester | |
| gorca version / commit | |
| Host, kernel, CPU governor, load (1 m / 5 m / 15 m) | |
| Config schema (expected 11), `experimental.{representation,related,semantic_graph,semantic_alternative}` | |
| UI language (`en` or `ru`), speech backend, channels active (speech on/off, braille ready/not) | |
| Private-session harness path and fixture corpus (`content_backend/`, `related_quality_multiview.json`, `related_quality.json`) | |
| Calibration/quality evidence report path | |
| Result report path | |

## 1. Configuration, off-by-default, safe mode and migration (CB-10)

| # | Step | Expected | Result |
|---|---|---|---|
| 1.1 | Load a schema 10 `gorca.toml` with comments, unknown keys and values | Migrates to schema 11 stamp-only (`schema = 11`); comments, unknown keys and values preserved; `semantic_graph = false`, `semantic_alternative = false` defaults | |
| 1.2 | Run with default settings (`schema = 11`, no `[experimental]`) | No preview/content worker, cache, session key, key grab or channel; commands answer "preview disabled"; `repr_*` counters stay zero; transcripts match 0.6.0 | |
| 1.3 | Set `representation = true` and `related = true` only | Exact 0.6.0 field/Related v1 behavior; no Layout/Code encoding, no content overlay or content counters; `info.coverage` ×2 has no content-view line | |
| 1.4 | Set `semantic_graph = true` without `representation` | `gorca config check` warns "experimental.semantic_graph has no effect without experimental.representation"; startup succeeds; effective off; no content worker | |
| 1.5 | Set `semantic_alternative = true` without `semantic_graph` (and with `semantic_graph` without `representation`) | Warning diagnostic names the missing parent key(s); startup succeeds; effective off; `Uncovered` keeps "no covered alternative" | |
| 1.6 | Set `semantic_graph = true` with `representation = true`, `related = false` | Content backend effective (Layout/Code views, `info.coverage` content-view counts); `browse.related` still answers "preview disabled" (Related v2 needs `related`) | |
| 1.7 | Set `semantic_alternative = true` with `representation` and `semantic_graph` | Effective; `browse.coverage_alternative` uses the separate semantic wording for `Uncovered` only; `Partial` unchanged | |
| 1.8 | Try to change any `[experimental]` key live (`gorca ctl set` / reload) without restart | Effective runtime unchanged until restart; control response says restart required; file remains editable | |
| 1.9 | Start in safe mode with all six `[experimental]` keys true | All effective values forced off; one info log line; no worker/cache/session key; `repr_content_safe_off`; config file unchanged | |
| 1.10 | Check default keymaps and `gorca ctl commands list` | No new commands, modes, gates or default bindings; all preview commands discoverable with required settings in help; `cargo xtask strings` clean in en/ru | |
| 1.11 | `gorca ctl commands bind global "gorca+alt+c" info.coverage`; then `focus`; unknown command; context-disallowed command | `global` refused with localized wrong-context diagnostic and file unchanged; `focus` accepted; unknown command refused; no config mutation on refusal | |

## 2. Math, encoders, goldens and determinism (CB-1, CB-2)

| # | Step | Expected | Result |
|---|---|---|---|
| 2.1 | `cargo test -p gorca-content -p gorca-features` and Python `backend_reference.py` | All goldens/properties/negatives pass: Q16 boundaries (`0.25/0.30/0.40/0.50/0.60 -> 16384/19661/26214/32768/39321`), exhaustive masks, weights sum to 1, empty mask `None`, all-zero f32/f64 finite-shift negative frozen, self-loop/tie/missing-neighbour negatives, no `unwrap` in non-test code, no floats in integer/Q16 rules; Rust/Python agree (integer exact, f32 tolerance documented) | |
| 2.2 | Existing text/struct encoders, keys, field math and goldens | Byte-identical to 0.6.0; `gorca.field.v1` and GV 2601 B export unchanged; `gorca-represent` untouched | |
| 2.3 | Layout text-free invariant and Code tokenizer | Layout vectors invariant under name/text changes; canaries never reach Layout (role/flags/depth/children/bounds buckets only); Code only for `Code`/`Math` roles with symbol-preserving tokens; Ocr never synthesized | |
| 2.4 | `gorca debug content-export --fixture FIXTURE` twice, compare bytes | Byte-equal deterministic `gorca.content.v1` JSONL; fixed ordering; no timestamps/text/names/keys/vectors; header carries params and calibrated `tau_q16_per_space`; without `--fixture` fails closed naming the flag; `--out` mode 600; `--include-eval` optional and text-free | |
| 2.5 | Mask-adjusted threshold (`similarity.v2`, R-1) | Fused edge/kNN predicate is `cos_q16 >= round_half_up(tau_base * mcap(A,B))`; full-mask pairs keep 58982; cross-mask pairs reachable (4 vs 3, 3 vs 1, etc.); disjoint masks admit nothing; single-view spaces unchanged; uncalibrated space fails closed with typed reason | |

## 3. Threshold calibration and quality ablations (CB-4, CB-5)

| # | Step | Expected | Result |
|---|---|---|---|
| 3.1 | Calibration report for each space (text, struct, layout, code, fusion) | Archived report with grid, chosen `(tau_q16, kmax)`, edge precision/recall/F1, density, isolated fraction, degree stats, multi-size fixtures; no uncalibrated graph/enrichment; no `tau = 0.6` default; goldens freeze edge counts; threshold change bumps table version | |
| 3.2 | 60-query ru+en corpus (`related_quality.json`) | Existing corpus does not regress vs Related v1: pooled MRR@10 >= 0.9477, P@5 >= 0.6267 target (hard floor P@5 >= 0.60; per-language floors en 0.60 / ru 0.55); record exact numbers | |
| 3.3 | New multimodal corpus (`related_quality_multiview.json`) | Ablation table text/struct/layout/code/fused and ± enrichment; fused does not regress text-rich baseline and improves textless/mixed/degraded-query subsets (report n, CI, exact numbers); no thesis numbers as targets | |
| 3.4 | Related v2 RRF weights and enrichment (`related.v2`, `enrich.v1`) | Frozen weights fused 1.0 / text 0.5 / struct 0.3 / layout 0.3 / code 0.3 / graph 0.25, K = 60; `beta_milli = [250,250,250,250,0]`; ablation records v1 RRF, fused only, + per-view, + enrichment, + graph proximity | |
| 3.5 | If CB-5 fails | Preview stays off and params are revisited; floors are never silently lowered | |

## 4. Privacy canary (CB-3, mandatory)

| # | Step | Expected | Result |
|---|---|---|---|
| 4.1 | Plant canaries in password fields, editable content, sensitive apps, private/incognito windows, terminal content and X-11 patterns | Zero canary bytes in field export, content export, chooser text, logs, diagnostics/counters, `counters.toml` and memory dumps of the RAM store, across Text/Struct/Layout/Code/fused/graph/enrichment/semantic-alternative paths | |
| 4.2 | Count keys derived for canary inputs | Zero keys before eligibility; policy-level exclusion drops all views; `repr_keys_blocked` accounts for blocked candidates; no vector entry for canary content | |
| 4.3 | Layout privacy invariant | No name, description, text length, hash, app class, raw coordinate or pixel can enter a Layout vector | |
| 4.4 | Monitor files and sockets during a content run | Zero files written by content/backend (except explicit `--out` export, mode 600), zero sockets, no network or model files; session key RAM-only and not logged | |
| 4.5 | Trigger scope close, app gone, doc close, private-window/sensitive change, revocation/masking epoch bump while entries are cached | Content store, per-view indices, semantic-alt side cache and grouped data dropped immediately; next query contains no stale entry or inference | |
| 4.6 | Flag off / safe mode | Zero content allocations, keys, store or cache; commands behave as 0.6.0 | |

## 5. Related v2 and coverage counts UI (CB-8)

| # | Step | Expected | Result |
|---|---|---|---|
| 5.1 | `browse.related` with `semantic_graph` + `related` on a document fixture | Chooser "Related here" with one ranked list; title, filter, paging and JumpTo unchanged; no scores/cosines/ranks spoken; labels resolve live | |
| 5.2 | Textless figure / layout-only / structure-only / code block query | Query ranked by its available views; textless block reachable; duplicate Text/Code query keys excluded; empty view mask answers "no related content" | |
| 5.3 | Degraded-query fixture that admits fused neighbours | Enrichment supplies a missing query view; disclosure "ranking inferred missing content views from related blocks" appears before the list; inferred views never stored or spoken as content; no disclosure when `inferred_mask == 0` | |
| 5.4 | Partial index (store cap/truncated scope) and worker failure | "related index partial" before the list; "related unavailable" on failure/timeout; other commands and normal reading unaffected | |
| 5.5 | `info.coverage` twice with warm, cold and failed content index | Warm appends "content views: N text, N structure, N layout, N code"; cold requests build and says "content views not ready yet" (no late speech); failure says "content views unavailable"; counts are diagnostic, never coverage status | |
| 5.6 | Flag-off transcript comparison | Exact 0.6.0 outputs and counters; no content-view line, no inferred disclosure, Related v1 ranking unchanged | |

## 6. Semantic alternative for `Uncovered` (CB-9)

| # | Step | Expected | Result |
|---|---|---|---|
| 6.1 | `semantic_alternative = false`, `Uncovered` node | Exact 0.6.0 behavior: "no covered alternative"; `Partial` alternative and `psi`/field goldens unchanged | |
| 6.2 | `semantic_alternative = true`, `Uncovered` node with a covered similar target | Jumps to a `Covered`, non-redacted target and speaks "similar covered content: \<label\>, \<role\>"; distinct relation phrase; never a typed relation or description; no score spoken | |
| 6.3 | Content candidate with inferred views | Wording includes "inferred from related blocks"; no inferred view treated as observed content | |
| 6.4 | No content candidate; ≤2-hop covered structural/described-by/caption target | `StructuralRelated` via undirected UI BFS ignoring `psi`; speaks "nearby covered content: \<label\>, \<role\>"; ordinal ordering (hops, tier, kind priority, `phi`, index) | |
| 6.5 | Redacted/secret/unknown/structural intermediates and targets; target disappears or becomes secret before Enter | Never chosen as target; activation refused and no jump; no secret exposure | |
| 6.6 | Cold field, pending semantic-alt job, no candidate | "coverage not ready yet" / "semantic alternative not ready yet" (warms, no late speech) / "no covered alternative" | |
| 6.7 | `Partial`, `Covered`, `Redacted`, `Structural` sources with flag on | `Partial` keeps the 0.6 `psi` alternative; others answer "no covered alternative"; `psi`, `NodeField` and `gorca.field.v1` untouched | |

## 7. Latency, memory, hot path and fault isolation (CB-6, CB-7)

Measure on a labelled host with the PR-10 procedure; record report paths, load and governor.
Keep loaded/failing runs alongside.

| Id | Gate | Target / ceiling | Recorded value | Result |
|---|---|---|---|---|
| CB-6a | Field overlay and v1 related scan | Unchanged: field p99 0.656/6.057 ms at 10k/100k; v1 scan ≤1/≤10 ms p99; key→speech p99 < 15 ms, Δp99 ≤0.2 ms target / ≤0.5 ms ceiling | | |
| CB-6b | Related v2 fused lazy scan | 10k ≤3 ms and 100k ≤20 ms p99 quiet host; loaded run recorded alongside | | |
| CB-6c | Content query / semantic alternative | Warm content query ≤30 ms p99 (50 ms deadline); warm semantic alt ≤50 ms p99 (250 ms deadline) | | |
| CB-6d | Cold builds | Cold 2k ≤150 ms p95; cold 10k ≤800 ms p95; build deadline 800 ms; oversized scopes fail closed ("related unavailable") | | |
| CB-6e | Fault/deadline | Worker slow/SIGSTOP/killed: 100 % requests resolve or fail by deadline +5 ms; worker restarts; no core stall, missed focus or alert; Reader occupancy unchanged | | |
| CB-7a | Store and overlay memory | Feature store ≤96 MiB logical (4-view nodes ~2.1 KB/node; cap/partial verified directly); content overlay ≤16 MiB; flag off zero allocations | | |
| CB-7b | RSS/VmHWM and soak | RSS/VmHWM reported separately from logical bytes; no growth over soak; 0.6.0 baseline (~124.3–124.5 MiB at logical cap, glibc retention) documented alongside | | |
| CB-7c | Runtime graph invariant | `repr_graph_edges == 0` while `repr_content_queries > 0`; no scope-wide fused index; content export reports its own `edges` count | | |
| CB-7d | No per-query materialization | Content query borrows prebuilt `node_views` read-only; no per-query `ViewSet::new`/vector copy; regression test observes view-build counters | | |

## 8. Private-session integration and localisation (CB-8)

| # | Step | Expected | Result |
|---|---|---|---|
| 8.1 | Private headless session with GTK3/GTK4 and web/Python fixtures; flags on | `browse.related` (Related v2), `info.coverage` ×2 content-view counts, `browse.coverage_alternative` semantic wording exercise cleanly; transcripts and braille through existing pipeline; no live-session grab/ownership changes | |
| 8.2 | English and Russian UI | All new strings localised (inferred disclosure, content-view counts/not-ready/unavailable, semantic not-ready/similar/inferred/nearby, bind diagnostics); no literal user-facing strings; no missing catalogue entries | |
| 8.3 | Speech/braille settings and normal reading | No speech/braille setting or mode changed; no new `report.*` key; no automatic announcement; alerts and normal output unchanged with builds running | |
| 8.4 | Workspace gates | `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test`, `cargo run -p xtask -- deps`, `strings`, `legacy` all pass; `gorca-content` is `NEUTRAL`/`TOKIO_FREE` with rule 15 allowlist `gorca-vector` and `smallvec` only (`thiserror` removed; dev-only `serde_json` exempt); no HTTP/TLS/model/pixel dependency | |
| 8.5 | 0.6 gate regression | R-1..R-11 evidence, GV G1–G4 (2601 B), find/review/where-am-i unchanged; no new default bindings or commands; schema 9→10→11 chain migrates cleanly | |

## 9. Invariants (ADR-0037 §5.3)

| Id | Invariant | Check | Result |
|---|---|---|---|
| CB-I1 | Backend never alters `phi`/`psi`/status/`field.v1`/facts | Truth-separation tests and `gorca-represent` goldens unchanged | |
| CB-I2 | Explicit masks, renormalised fusion weights, empty -> `None`, no finite shift | Mask/property/negative tests | |
| CB-I3 | Deterministic integer/Q16 rules and fixed-order f32; no time/random/thread-order dependence | Repeat runs byte-equal; parallel vs scalar tests | |
| CB-I4 | Flags off/0.6-only => byte-identical 0.6 behavior and goldens | Transcript/counter/export comparison | |
| CB-I5 | Privacy fail-closed before key; Layout text-free; RAM only; no logs/vectors/text in exports; immediate revocation | Canary and revocation tests | |
| CB-I6 | Off hot path; deadlines/cancellation/stale-drop; isolated failures | Fault/latency gates | |
| CB-I7 | No runtime full all-pairs graph; bounded store/overlay; no artificial node caps (deadlines, abort, disclosure) | `repr_graph_edges == 0` runtime; memory gates | |
| CB-I8 | Inferred views are ranking/suggestion provenance only, never facts/descriptions/status | Enrichment and semantic-alt tests | |
| CB-I9 | Field/GV fixtures and 2601 B untouched; schema 11 one bump; no new default bindings; no automatic speech/braille | Regression gates | |

## 10. Deferred (not part of the 0.7.0 exit gate)

- **Grouped Related categories** ("Same section", "Related sections", "Other related"): optional
  0.7c item, not implemented in 0.7.0; Related stays one flat list.
- **0.8.0 conditional roadmap** (ADR-0037 §10, owner model/licence/budget gate): offline
  calibration/training and weight packs, optional local encoder sidecar with explicit
  `gorca-models fetch`, learned projections/attention, OCR/visual/description views via facts,
  deterministic Louvain/hierarchy, extractive gist, combined evaluation, 2-hop content semantic
  alternative.
- **Deferred stack:** live-scope content/field export, HNSW/ANN, persistence/label memory,
  RDF/OWL/SHACL, SOM/MapSurface, VR/spatial/haptics, blind-user study and default-on.

## Sign-off

| Role | Name / date | Verdict / notes |
|---|---|---|
| Implementer (rust/python) | implementers / 2026-12-23 | 0.7a–0.7c and 0.7e implemented; must-fix round landed |
| Test engineer | test-engineer / 2026-12-23 | final gate run `gates-20261223T100330Z-u3BRYc`: CB-1..CB-6, CB-8..CB-10 PASS; CB-7 PARTIAL with conditions disclosed |
| Perf engineer | — (measurements in test-engineer gate run) | CB-6 targets met; CB-7 memory/soak conditions disclosed |
| Reviewer | reviewer / 2026-12-23 | all seven must-fix findings fixed on re-check; no residual blocker |
| Orchestrator / owner | orchestrator / 2026-12-23 | ADR-0037 Accepted r2; Block 0.7.0 released in 0.7.0 |

Acceptance requires: all CB-1..CB-10 rows pass or have an explicit recorded deferral with owner
agreement; preview remains off by default; ADR-0037 is Accepted (r2, 2026-12-23) with as-built
notes in §13. Final acceptance records the reviewer re-check (all seven must-fix findings fixed,
no residual blocker), the post-must-fix gate run `gates-20261223T100330Z-u3BRYc` and the
remaining CB-7 (allocation profiler/repeated-rebuild soak unmeasured), CB-6 key→speech (v1
Related background load) and CB-8 full GTK daemon partial conditions.
