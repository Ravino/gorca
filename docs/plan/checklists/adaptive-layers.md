# Adaptive layers acceptance checklist (Block 0.8.0)

Acceptance checklist for Block 0.8.0: layered contracts, compute-layer completion, target
experience heuristics, content map, own weights pack and schema 12 (ADR-0038 §2.8 and §7;
ADR-0039 §11 LC-G1..LC-G10 and §15). The user guide is
[`docs/user-guide/adaptive-layers.md`](../../user-guide/adaptive-layers.md), the compute design
is [`docs/design/cpu-kernels.md`](../../design/cpu-kernels.md), and the settings reference is
[`docs/config-reference.md`](../../config-reference.md#layer-experience-and-map-preview).
Every flag is off by default (`experience`, `experience_heuristics`, `experience_model`,
`experience_map`, `learned_weights`, active `map_surface`) and this checklist records that the
preview stays off, opt-in, local and safe in every candidate before any default-on discussion.

Status: slices 0.8a (contracts/`gorca-layer`), 0.8b1–b2 (compute kernels and exact-preserving
screening), 0.8c (`gorca-map` + core content-map runtime), 0.8d (`gorca-exp` heuristics +
codec), 0.8e (core experience worker, commands, schema 12, i18n, counters), 0.8f (weights
pipeline, `gorca.weights.v1` codec/operators, `similarity.v3`, runtime activation, `gorca weights
verify`) and 0.8g docs are landed; the must-fix round is done.
ADR-0038 and ADR-0039 are Accepted (r1, 2026-12-23) by the orchestrator with as-built notes in
their §7 / §15. Block 0.8.0 is implemented and released in 0.8.0 (2026-12-23); reviewer re-check
completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed).
Final evidence run
`docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T184002Z-TAZPkX/` is
recorded (release, `powersave`, load ~4.8–6.1, 0 failed steps) and is **PARTIAL**: LC-G1/G2/G3/
G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10 and COUNTERS-HEALTH pass; LC-G4 (key→speech Δp99
0.014 ms; full suggestion-query and checkpoint reader-stall timings unmeasured), LC-G5, LC-G6,
LC-G7, LC-G8, LC-G9, CD-B1/bench and nested CB-7 are partial; CD-P remains open. **LC-G7 fails
its held-out quality gate**: the bundled pack is non-qualified (`pack_gate_qualified = false`,
`held_out_met = false`, `no_enrich_gate_met = false`) and must not be shipped or enabled as a
production pack. Released in 0.8.0 (2026-12-23). Unrun rows stay unticked; never claim a pending check as passed.

## Safety, privacy and test rules

- Run live checks only in a private session (`/live-test` rules: unique Wayland display, runtime
  dir and D-Bus addresses per run; no grabs, no `org.gnome.Orca.KeyboardMonitor` ownership, no
  live-session writes, never kill by name or pattern). Record PIDs you start yourself.
- Never touch the live desktop, a11y bus, Orca, gnome-shell, mutter or the session buses.
- Keep the preview flags off in any shared environment except the private test configuration.
- Plant canary strings in every excluded input class (text, names, URLs, titles, keystrokes,
  clipboard, speech, secret/private/terminal/password contexts) and search every output (chooser
  text, logs, diagnostics, counters, checkpoints, map snapshots, pack/export files); zero hits
  are required.
- Record host load, CPU governor, repeat count and commit for every timed or memory number.
  Keep failing or loaded runs labelled; rerun alongside them, never delete them.

## Setup record

Fill in before testing:

| Field | Value |
|---|---|
| Date, tester | |
| gorca version / commit | |
| Host, kernel, CPU governor, load (1 m / 5 m / 15 m) | |
| Config schema (expected 12), all `experimental.*` values | |
| UI language (`en` or `ru`), speech backend, channels active (speech on/off, braille ready/not) | |
| Private-session harness path, fixture corpus (`related_quality_multiview.json`, SOM fixture) | |
| Weights pack path and SHA-256 | |
| Result report path | |

## 1. Configuration, off-by-default, safe mode and migration (LC-G3, LC-G10)

| # | Step | Expected | Result |
|---|---|---|---|
| 1.1 | Load a schema 11 `gorca.toml` with comments, unknown keys and `semantic_graph = true` | Migrates to schema 12 stamp-only (`schema = 12`); comments/unknown keys/values preserved; all five new keys default `false`; `map_surface` keeps its value (`crates/gorca-config/tests/fixtures/schema11.toml`) | |
| 1.2 | Run with default settings (`schema = 12`, no `[experimental]`) | No experience collector/worker/ring/cache/key/checkpoint, no map worker/cache, no learned pack load; `exp_*`, `map_*`, `repr_weights_*` counters stay zero; `transcripts` match pre-0.8 | |
| 1.3 | Set `experience = true` only (no child), then `experience_heuristics = true` | With master only: no experience worker, ring, key or file. With heuristics: worker starts, layer `experience.heuristics` reaches ready, nothing changes in normal reading | |
| 1.4 | Set `experience_heuristics = true` without `experience`; `experience_model`/`experience_map` without `experience`; `map_surface` without `representation` or `semantic_graph`; `learned_weights` without `semantic_graph` | `gorca config check` warns each dependency (exits non-zero); startup succeeds; each ineffective feature stays off | |
| 1.5 | Set `learned_weights = true` with `representation` and `semantic_graph` but no verified pack | `gorca config check` warns "has no effect without a verified weight pack"; startup logs a missing/failed pack notice; closed-form 0.7 path remains; `repr_learned_pack_failures`/`repr_learned_fallbacks` increment | |
| 1.6 | Try to change any `experimental.*` key live (`gorca ctl`/settings app) | Runtime unchanged until restart; response says restart required; file remains editable in safe mode | |
| 1.7 | Start in safe mode with all eleven `[experimental]` keys `true` | All effective values forced off; one info line for representation and one for experience; no preview/experience/map worker, cache, key or file; commands answer disabled/unavailable; config file unchanged | |
| 1.8 | Check default keymaps and `gorca ctl commands list` | No default bindings for `info.suggestions`, `browse.map`, `browse.experience_map`, `experience.reset` or the six `report.*_toggle` commands; all discoverable with contexts and help | |
| 1.9 | Bind each new command in its allowed context and try a disallowed context | Allowed binding works; disallowed binding is refused with a localized diagnostic and no config mutation | |
| 1.10 | Run `gorca config print-default` and compare with `docs/config-reference.md` | Schema 12 defaults block is byte-identical (including the five new `experimental.*` keys, active `map_surface` text and six `report.*` keys) | |
| 1.11 | English and Russian UI | New commands, chooser titles/categories, cell labels, reasons, reset choices and report toggle confirmations are localized; `cargo xtask strings` clean | |

## 2. Layer contracts, truth separation and output neutrality (LC-G1, LC-G2, LC-G9, LC-G10)

| # | Step | Expected | Result |
|---|---|---|---|
| 2.1 | `cargo xtask deps`, `strings`, `legacy`; crate conformance tests | Layer DAG/direction rules pass; no forbidden dependency (`gorca-layer` neutral/tokio-free); contract/table version registry validates every row; unknown contract/version fails closed | |
| 2.2 | Disable/swap an optional layer behind its contract | No caller changes; disabled layer starts no worker/alloc/file; state machine reports Disabled/Degraded/Failed with the declared degrade code; stale/timed-out work is dropped | |
| 2.3 | Run 0.6/0.7 field, GV (2601 B), content-export and quality goldens with all schema-12 layers on and with every flag off | Byte-identical outputs; `phi`, `psi`, status, `alt_target`, `M*`, facts, `SemEntry`/FUSE and GV snapshots unchanged; Proposition A and `gorca-layer::truth` checks pass for map/experience/weights outputs | |
| 2.4 | Trigger `ChooserEffect::RunCommand` from `info.suggestions` | Command runs only after command-table/context validation; unknown or context-disallowed command is refused as unavailable; Shift+Enter speaks help only | |
| 2.5 | Inspect new announcements and normal reading in focus/browse/review | No automatic speech/braille/pointer change; new notices have a `report.*` key and live toggle while behaviour is kept; no score is ever spoken; flag-off transcripts byte-identical | |

## 3. Experience heuristics, privacy, checkpoints and reset (LC-G3, LC-G4, LC-G5, LC-G8, LC-G9)

| # | Step | Expected | Result |
|---|---|---|---|
| 3.1 | Collect navigation events with `experience = true, experience_heuristics = true` on eligible nodes | Events are created only for explicit navigation commands in focus/browse/review; event fields are integer codes only (no text/name/URL/title/keystroke/speech/clipboard/raw timestamp/node id); `exp_events` and `exp_heuristic_updates` increment; bounded ring drops oldest and counts `exp_events_dropped` | |
| 3.2 | Navigate in password/editable/secret/terminal/private-window/sensitive-app contexts (and apps with a terminal node) | Zero events, zero scope derivation for those contexts; canary strings absent from memory, logs, counters, diagnostics and checkpoint bytes | |
| 3.3 | First run with no history, then `info.suggestions` with flags off and on | Baseline order identical to flag-off; chooser opens with plain title; no adaptive reason; no announcement | |
| 3.4 | After enough local history, `info.suggestions` in the same context | List reorders deterministically (`exp.heur.v1`); localized reason on items with non-zero contributions; title "suggestions, ordered by experience" under `report.suggestions_adaptive`; turning the report key off keeps order and drops title suffix; `exp_predict_queries` increments | |
| 3.5 | Repeat from a saved state and injected day bucket; same events/state/day | Same ordering and reason codes; ties resolve by command id ascending; cold start equals baseline; no model, exploration or content involved | |
| 3.6 | Inspect checkpoint file and state directory | Directory mode `0700`; `install.key` and `<16-hex>.exp` mode `0600`; file name is not a profile/app/site name; file starts `GEXP`, format v1, contract `gorca.exp.v1`, bounded context/transition tables, trailing SHA-256; `exp_checkpoint_bytes` matches; `.exp.1` holds the previous generation after a second save; no raw scope string, text, event trace or timestamp in the bytes | |
| 3.7 | Scope key check | Same install key + same scope gives the same 16-hex tag; different key or scope gives a different tag; reset does not delete `install.key` | |
| 3.8 | Corrupt, truncated, bad-checksum, oversized (>4 MiB), newer-format, unknown-contract and scope-mismatched checkpoints | Startup succeeds; file left untouched; layer degrades with the right code (`CheckpointCorrupt`/`CheckpointVersion`/`Quota`); heuristics/baseline order used; `exp_checkpoint_failures` increments; reset available | |
| 3.9 | Disk full/permission error on save, and worker panic/timeout/kill/SIGSTOP fault injection | Previous checkpoint kept; temp cleaned or bounded; supervisor restarts with backoff; reader never stalls or crashes; counters and one explicit-request notice only; last ready policy or baseline served | |
| 3.10 | `experience.reset` scope and all choices (when enabled and when off) | Confirmation chooser with "this scope"/"all"; applying cancels work, clears aggregates, deletes `.exp` and `.exp.1` for the choice, speaks confirmation under `report.experience_reset`; when off says "experience data is not enabled" under `report.experience_unavailable` | |
| 3.11 | Privacy revocation/epoch bump during pending learning | Pending events are cancelled/cleared, caches purged, no checkpoint contains revoked scope data; revocation of scope checkpoint on request | |
| 3.12 | Latency: suggestion query warm and cold; key-to-speech with the experience worker active | Suggestion query ≤ 10 ms p99 warm, 50 ms deadline; key→speech p99 < 15 ms with Δp99 ≤ 0.2 ms target / ≤ 0.5 ms ceiling; no checkpoint I/O or training/aggregation on the reader path | **Partial (LC-G4):** key→speech baseline 0.135 ms / loaded 0.121 ms p99, Δp99 0.014 ms pass (0.6 v1-background test); full chooser suggestion-query path and checkpoint reader-stall timing unmeasured; predict p99 0.109 µs pass | |
| 3.13 | Offline replay held-out sessions (next-command top-1/top-3/MRR vs static baseline; cold start; rollback guard) | Results and 95% bootstrap CI recorded in a report; no regression when off; verification independent of live session. | **Partial (LC-G5):** offline held-out replay top-1/top-3/MRR vs baseline is not present in 0.8.0; model-vs-heuristic comparison deferred with 0.9a | |
| 3.14 | Explainability | Every suggestion with adaptive ordering has a localized reason from the closed vocabulary (prior/frequent/recent/transition/outcome wording) with no raw content and no score spoken; tests for `explain` record | |

## 4. Content map (`gorca-map` and `browse.map`) (LC-G3, LC-G4, LC-G6, LC-G8, LC-G10)

| # | Step | Expected | Result |
|---|---|---|---|
| 4.1 | `cargo test -p gorca-map` and Python SOM reference/goldens | Canonical profile reproduces fixture goldens within `1e-6` with exact assignments; BMU tie by cell index ascending; grid side `clamp(round(sqrt(N/24)),4,8)`; 30 iterations; sigma side/2→0.5; PCA fixed sign; no RNG; runtime assignment deterministic | |
| 4.2 | Anchored update/hysteresis property tests | `λ = 0.1·N/K`, `ε = 0.25·median(QE²)`; untouched items do not move without exceeding hysteresis; sufficient statistics/update counts (`moved`, `inserted`, `removed`, `kept`) match; degenerate/insufficient cells fail closed | |
| 4.3 | Fallback cases: no items, <12 items, zero variance/rank<2, <2 filled cells | Explicit fallback reason (`empty`, `small-data`, `degenerate`, `few-cells`); `browse.map` says "map not useful for this scope, showing the elements list" under `report.map_fallback`; no empty grid or error without an alternative | |
| 4.4 | Map quality on fixtures: QE, TE, trust@10, empty fraction, load | Recorded metrics vs the 2026-10-12 SOM report baseline; metrics diagnostics-only, never spoken; `CellExplanation` contains no raw content and distance bucket label only | **Partial (LC-G6):** measured (D=512, 2k: 64 cells, 23 filled, empty 0.6406, `trust@10` 0.9700, TE 0.0); no comparison with the 2026-10-12 baseline fixture or public Python SOM reference file | |
| 4.5 | Build/update latency and memory: 2k and 10k fixtures, repeated mutations | Build 2k ≤ 100 ms p95 (2 s deadline), 10k ≤ 500 ms; anchored update ≤ 200 ms; debounce 500 ms, latest scope revision wins, previous ready generation served; accounted map ≤ 2 MiB, cache ≤ 8 MiB / 4 scopes; readings recorded with load/governor. | **Pass (measured):** build 2k p95 58.75 ms, 10k p95 363.13 ms; update 2k p95 8.20 ms, 10k p95 43.64 ms; run `gates-20261223T184002Z-TAZPkX` (release, `powersave`, load ~4.8–6.1); max map 2 MiB cap; canary 0 | |
| 4.6 | `browse.map` with `representation`, `semantic_graph`, `map_surface` effective | Opens chooser "content map" / category "map cells"; non-empty cells row-major; labels resolved live (≤4 eligible terms, count, dominant role); secret/redacted/non-speakable/vanished nodes excluded and cells with no valid member omitted; filter/paging work; Enter jumps to first live member via `JumpTo` and speaks it normally; no scores | |
| 4.7 | First press on a cold/missing map; pending/failed/fallback map; `map_surface` ineffective | Missing queues a bounded build (and content index if needed) and opens elements list; pending/failed/fallback opens elements list with report-gated notice; ineffective flag says "content map is not enabled"; no default binding | |
| 4.8 | Privacy revocation/scope close while map open or cached; canary sweep | Map cache for the scope dropped, chooser closed, in-flight build cancelled; canary strings never in map snapshot, labels, logs, counters or diagnostics; no map persistence | |
| 4.9 | Map worker panic/timeout/SIGSTOP/kill fault injection | Supervisor restarts with backoff; failed/timeout layer degrades, serving generation retained where allowed; reader never stalls; `map_failures` increments; no crash/silence | |
| 4.10 | Map output separation | Map build/query never writes `SemEntry`/FUSE/facts/`NodeField`/`FieldSnapshot`/`phi`/`psi`/status/`M*`/`gorca.field.v1`/GV or automatic output; field/GV goldens unchanged with map on | |

## 5. Commands, `report.*`, diagnostics and layer states (LC-G9, LC-G10)

| # | Step | Expected | Result |
|---|---|---|---|
| 5.1 | `info.suggestions` in focus/browse/review, with flags off and on, Enter and Shift+Enter | Works in all three contexts; explicit chooser only; Enter runs validated command through `RunCommand`; Shift+Enter speaks help; no automatic output | |
| 5.2 | `browse.map` context and `browse.experience_map` | `browse.map` allowed only in browse/review; `browse.experience_map` in focus/browse/review but answers "experience map is not available yet" under `report.experience_unavailable`; no experience map built | |
| 5.3 | `experience.reset` in any context | Confirmation chooser; explicit only; no automatic reset; correct localized confirmation/unavailable wording per report keys | |
| 5.4 | Six `report.*` keys and `*_toggle` commands | All default true and apply live; `suggestions_adaptive`, `map_fallback`, `experience_reset`, `experience_unavailable` affect their notices while behaviour is kept (order/fallback/reset still happen); `map_partial` and `map_cell` exist but have no emitting path in 0.8.0 | |
| 5.5 | `gorca ctl status` and `counters.toml [extra]` | Show `exp_events`, `exp_events_dropped`, `exp_heuristic_updates`, `exp_model_steps`, `exp_model_rollbacks`, `exp_checkpoint_saves/loads/failures/bytes`, `exp_predict_queries`, `map_builds/updates/failures/bytes`, `exp_layer_experience_heuristics`, `exp_layer_content_map`, and with content backend `repr_learned_pack_failures`, `repr_learned_queries`, `repr_learned_fallbacks`, `repr_weights_loaded/bytes/id/version/sha256`; counts/bytes/versions/opaque ids only, never content, keys, tensor values or checkpoint bodies | |
| 5.6 | Layer state/degrade visibility | Heuristic layer reaches ready/degraded/restarted states; `experience.model`/`map.experience` report `degraded` (`Unsupported`) when their flags are on and `disabled` otherwise; content map `map.content` reports starting/ready/degraded; full layer registry accessible via API; no `gorca doctor` assumed | |
| 5.7 | Off/on reading transcripts, en/ru | Flag-off speech/braille transcripts byte-identical; flags-on focus/browse/review reading identical unless explicit command; en/ru parity for all new strings and explain reasons | |

## 6. Own weights pack (`gorca.weights.v1`, `similarity.v3`) (LC-G7)

| # | Step | Expected | Result |
|---|---|---|---|
| 6.1 | Re-run `python3 tools/research/weights/train_weights.py --out-pack ... --out-report ...` twice | Same corpus/seed produces byte-identical pack and report, same SHA-256; no wall-clock, network or user data; reported pack is 944,864 bytes, SHA-256 `d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a`, 19 tensors, licence GPL-3.0-or-later | |
| 6.2 | `cargo test -p gorca-content` codec/bounds/tamper tests | Deterministic layout (sorted header keys, 64-byte aligned f32 tensors, zero padding, trailing SHA-256); rejects wrong magic/version/kind/flags/header, truncation at every prefix, extra trailing bytes, tampered tensor/checksum, non-finite values, non-zero padding, misaligned/overlapping/out-of-range tensors, oversize (hard 64 MiB, own 16 MiB), missing tensors, bad dims, non-GPL-3.0 licence, unsupported operator, missing/invalid `similarity.v3` | |
| 6.3 | `gorca weights verify --weights-pack=PATH [--json]` on the fixture and on corrupt/oversized files | Prints metadata only (`weights_verified = 1`, pack id/version/kind/operator/feature schema/encoders/contracts/corpus/seed/script/git/licence/provenance/bytes/sha256/tensors/similarity rows/offsets); never prints or logs tensor values; exits non-zero with a typed error on failure; path resolution is positional PATH, `--weights-pack=PATH`/`--weights-pack PATH`, `GORCA_WEIGHTS_PACK`, `$XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt`, `$HOME/.local/share/...`; `--json` prints the same metadata as JSON | **Pass:** fixture metadata verified (944,864 B, SHA-256 `d3ef28f4…af64a`, 19 tensors); missing/invalid/tampered/missing-path fail closed; JSON and default path metadata-only; daemon tests pass | |
| 6.4 | Runtime load with `representation = true, semantic_graph = true, learned_weights = true` and a valid pack; then with missing/corrupt/incompatible/oversize pack | Valid pack loads, logs metadata only once, sets `repr_weights_loaded = 1` with id/version/sha256 token; learned operators drive Related ranking with `learned.v1` and pack `similarity.v3` rows; invalid/absent pack falls back to closed-form 0.7, increments failure/fallback counters, never crashes or leaks tensor values; no pack load when flags are off or safe mode | |
| 6.5 | Operator golden vectors vs Python reference; `similarity.v3` calibration | Projection/fusion/mask/enrichment/ranking match Python deterministic reference; frozen table: text 42598, struct 58982, layout 58982, code 62258, fusion 45875, kmax 16, directed; mask-ceiling fused predicate unchanged; `similarity.v2` untouched for closed-form; a mathematical change bumps the version with a calibration report | |
| 6.6 | Held-out per-language metrics and degraded subsets vs hash baseline | MRR@10, P@5, Recall@10, 1-NN and degraded masks recorded; no regression on text-rich; positive degraded/multimodal gain with 95% CI excluding zero; label-leak diagnostics; latency/memory within budget; synthetic-only corpus stated explicitly. | **FAILED — not qualified (LC-G7 partial):** `in_sample_met = true`, `held_out_structural_met = true`, `held_out_met = false`, `no_enrich_gate_met = false`, `pack_gate_qualified = false`; held-out degraded MRR@10 delta vs no-enrichment mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12. Bundled pack is a fixture/provenance example only and must not ship/enable in production; own corpus/validation required. Python held-out all MRR@10 1.0 / P@5 0.9167, degraded 0.7556 / 0.6667; v2→v3 synthetic gains must not be cited as held-out wins | |
| 6.7 | Provenance/licence and no-network checks | Header has corpus id/SHA-256, seed, script, git id, licence, provenance note; pack is data only (no pickle/ONNX/code); no network calls in codec/loader/operators/runtime; `degtyar_adapter` kind accepted by codec but no adapter pack or validation path is claimed; nothing downloaded or redistributed | |
| 6.8 | Flag-off and pack-absent golden behaviour | With `learned_weights = false` (or no pack) related/content outputs are the 0.7 closed-form results byte-for-byte; `repr_learned_queries` stays 0 when not active | |

## 7. Compute layer (ADR-0038 CD gates)

| # | Step | Expected | Result |
|---|---|---|---|
| 7.1 | CD-T1 kernel differential/proptest suites and CD-T9 elementary functions | Portable function is the specification; every implementation tested over lengths 0..=130, alignments 0..=64, tails, NaN/inf/zero/denormal and realistic sizes; `Exact`/`ExactOrder` bit-equal, `Bounded` within declared bound against f64 oracle; golden bit checks `exp(1)=0x402df854`, `exp(-1)=0x3ebc5ab2`, `tanh(1)=0x3f42f7d6`, `sigmoid(1)=0x3f3b26a8`, `sigmoid(-1)=0x3e89b2b1`; canonical byte-stream digest `0xe92414c117630dfb` independent of disable list | |
| 7.2 | CD-T5 resolver over all 2^k feature masks per kernel; CD-T2 `GORCA_CPU_DISABLE=all` workspace | `requires ⊆ enabled`; portable when no tier fits; 0 SIGILL; every kernel chooses portable under `all`; workspace tests pass; intermediate profiles `avx2`, `avx2,fma`, `avx2,fma,sse4.1` pass | |
| 7.3 | CD-T6 ordering/disable and emulation | `--cpu-disable=LIST` and `GORCA_CPU_DISABLE=LIST` equivalent; `--cpu-disable` wins; one INFO line per missing/disabled feature, unknown names once; manual SDE `-nhm`/`-hsw`/`-skx`/`-icx` and `qemu-aarch64` jobs documented and run (or explicitly marked not run; emulated runs never benchmark). Currently manual/unverified | |
| 7.4 | CD-T8 exact-preserving screening | `knn_screen_exact`, `ExactF32` blocked-SoA screen, `knn_fused` and semantic-alt screening outputs bit-identical to canonical scan on goldens and ≥10^5 fuzz cases including near-ties, duplicates, zero-clamp, masks and filters; float fast scores within declared margins; fast path only when kernel non-portable; `rank_related_v2` full list stays canonical | |
| 7.5 | CD-T3/T4 logging and hints | Log-line snapshots; `hints.toml` measured factors updated from latest reference bench (within 30% drift). `matvec-t` `n == 8` and 0.8b3 hints refresh pending | |
| 7.6 | CD-B0/B2 dispatch and kernel speed | Dispatch overhead ≤ 3 ns p99 (measured ≤ 2.28 ns through table on 8 floats vs 1.64 ns inline); each admitted kernel ≥ 2× median over portable at realistic size with CD-5 ≤ +5% p99 on shortest input. Disclosed: dot 14.9×, matvec ~7.5×, softmax ~5.8×, topk ~5.5×@10k, tanh ~4.0×, sigmoid ~2.1×, exp ~1.9×@1024; `axpy` 1.0–1.15× and `matvec-t` below 2× at some sizes (memory-bound) do not meet the gate everywhere; `f32-gemm-small` implemented but deferred by Q-C5; no AVX-512/AVX10.1 impls | |
| 7.7 | CD-B3 end-to-end scenarios | Fused lazy scan 10k p99 0.954 vs 1.628 ms portable (0.7 ref 1.886), 100k 10.037 vs 13.538 ms (ref 13.276); semantic alt 10k 0.562 vs 1.812 ms; warm content query 10k 11.106 vs 16.653 ms (ref 15.083); v1 scan 10k ~12% better, 100k memory-bound neutral; SOM/model scenarios recorded on the reference host. | **Partial (CD-B1/bench):** final run host vs `GORCA_CPU_DISABLE=all`: fused 10k 0.670 vs 1.261 ms (earlier 0.640/1.226 and 0.913 vs 1.769 ms; 0.8b2 0.954/1.628), 100k 9.375 vs 12.762 ms, semantic alt 10k 0.700 vs 1.269 ms, warm Related rank 4.709 vs 5.053 ms; direct CB-6 host fused 10k 1.078 ms / 100k 10.353 ms pass, portable 10k 2.484 ms pass, portable 100k 21.062 ms > 20 ms limit fail (disclosed; mean 14.656, p50 12.725 ms; isolated rerun 13.49 ms pass); SOM D=512 build 2k 58.75 / 10k 363.13 ms p95, update 8.20/43.64 ms; 0.8b2 numbers remain earlier reference | |
| 7.8 | CD-P profile-first and CD-B1 full v3 measurement | Profile of PX-7 storm, typing echo, browse build and content/SOM/GRU workloads recorded; `x86-64-v3` vs default reported on those scenarios; v3 variant ticket only at ≥5% p99 or ≥10% throughput. | **Open/Partial:** CD-P open (no full PX-7 storm/typing-echo/browse profile in final run); CD-B1/bench partial (caller bench portable-vs-host A/B recorded; full PX-7 storm/key→speech v3 build open); 0.8b2 caller-bench comparison mixed/noise only | |
| 7.9 | CD-1/CD-W/architecture rule and report | `xtask deps` rule 18 fails on `std::arch`/`core::arch`/`#[target_feature]`/detection macros outside `gorca-cpu/src/arch/` and `gorca-input-xkb` and on `target-cpu=native`/`target-feature=+avx`; CI has `cpu-matrix`, workspace disable-all and manual SDE/qemu jobs; CD-W1/W2 inspected in `gorca-plugin-host/src/cache.rs`, CD-W5 unverified; `gorca --version --verbose` lists machine/feature/table/kernel class (`gorca doctor` does not exist); dedicated `cpu_f32_equiv` target absent; proptest regressions file committed | |
| 7.10 | NEON/aarch64 | Code compiles under the cross toolchain and equivalence tests pass under qemu; not claimed until run. Currently not compiled locally (x86_64 toolchain only) and manual job not run | |

## 8. Carried 0.7 residuals, evidence and release readiness

| # | Step | Expected | Result |
|---|---|---|---|
| 8.1 | CB-7 residual closure | Allocation profiler for flag-off zero allocations and snapshot-level repeated-rebuild soak recorded (or remain explicitly unmeasured in the 0.8.0 report) | **Partial:** nested CB-7 partial; flag-off zero verified behaviourally, allocation profiler and repeated-rebuild soak still unmeasured | |
| 8.2 | CB-6 / CB-8 carry-over | Independent key→speech A/B under v2 content-worker load recorded; full GTK3/GTK4 private-session transcript recorded (or remain disclosed partial) | **Partial:** key→speech is 0.6 v1-background test (Δp99 0.014 ms); full GTK3/GTK4 daemon partial (private session uses `tools/private-session.sh` with real Core + AccessKit in-process channel) | |
| 8.3 | 0.8.0 test-engineer gate run | Complete run directory under `docs/reports/` with private sessions, canaries, latency/memory, config/migration, commands, map, experience and weights checks; overall status and each unticked row recorded honestly with conditions (load/governor/commit) | **Recorded:** `docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T184002Z-TAZPkX/` (release, `powersave`, load `[4.798, 5.489, 6.095]`, 0 FAIL steps, overall PARTIAL); LC-G4..G9 partial as above; canaries 0; checkpoint 168 B `0600`/`0700` | |
| 8.4 | Perf-engineer CD-P/CD-B1 report and hints refresh | Report under `docs/reports/` with host/load/governor, PX-7 profile, v3 comparison, kernel/SOM/GRU targets; failing/loaded runs kept | **Open/Partial:** CD-P open; CD-B1/bench partial; 0.8b2 report exists, final hints refresh/0.8b3 profile not recorded | |
| 8.5 | Reviewer pass and as-built updates | Reviewer finds no must-fix blocker or findings are fixed and re-checked; ADR-0038 §7 / ADR-0039 §15 and docs updated with as-built differences; `docs/design/layers.md` written or its absence explicitly accepted | **Done:** reviewer round 1 found must-fix items which rust-engineer/test-engineer fixed; reviewer re-check completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed); ADR §7/§15 and docs synced with final evidence; `docs/design/layers.md` still not written | |
| 8.6 | Release notes and release | `CHANGELOG.md` 0.8.0 section, version bump, release bundle/notes; block remains off by default and no blind-user study/default-on claim | **Done:** released in 0.8.0 (2026-12-23); all flags off by default; bundled weights pack is not quality-qualified and must not be shipped/enabled in production | |
| 8.7 | Blind-user study / default-on | Not part of 0.8.0; every layer remains opt-in until the 1.0 study and independent owner decisions | |
