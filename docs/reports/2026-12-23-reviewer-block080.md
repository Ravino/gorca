# Reviewer report — Block 0.8.0 working tree (ADR-0038, ADR-0039)

Date: 2026-12-23
Reviewer: reviewer (adversarial pass, r1)
Tree: uncommitted working tree on `main` at `8d27efc2` (0.7.0), target version 0.8.0
Verdict: **MUST-FIX (BLOCK)** — 7 blocking findings, 14 should-fix, several low/notes.
Scope reviewed: `gorca-layer`, `gorca-exp`, `gorca-map`, `gorca-cpu` and caller screening,
`gorca-content` weights/learned/similarity.v3, `gorca-core` experience/map/representation/
chooser/commands, `gorca-config` schema 12/migration/warnings, `gorca-daemon` weights/startup,
`gorca-i18n`, `gorca-testkit` gates/fixtures, `tests/harness/{layers,content}`, xtask rules,
`tools/research/weights` working tree, ADR-0038/0039, user guide, checklist, gate evidence.
No code was modified; no commit was made. No live session was touched.

## Evidence basis

- Gate run `docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T153004Z-xgHGNc/gates-result.json`:
  overall `status = PARTIAL`; LC-G1/G2/G3/G7/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10,
  COUNTERS-HEALTH `pass`; LC-G4/G5/G6/G8/G9 and CD-B1/bench `partial`; manual checks
  `cd_p = open`, `cd_b1 = partial`, `checkpoint_reader_stall = unmeasured`,
  `suggestion_query_p99 = unmeasured`, `full_private_gtk_daemon = partial`.
- `target/release/xtask deps` / `strings` / `legacy` run by reviewer: all exit 0
  (59 crates, 341 packages, 1316 literals/285 allowed; arch/hostfeature/secret/entry rules ok).
- Standalone SOM probe compiled against `target/release/deps/libgorca_map-*.rlib` with the
  crate's own fixture generator (`cluster_vectors` geometry) and `ArithmeticProfile::Runtime`:
  - `N=2000, D=8`: build p95 (5 runs) **14.26 ms**, update 1.07 ms (reproduces gate's 14.015 ms);
  - `N=2000, D=512`: build p95 (5 runs) **182.62 ms** (runs 182.62/165.50/166.11/165.89/167.81),
    update **58.19 ms**;
  - `N=10000, D=512`: build **889.88 ms**, update **284.61 ms** (single run each).
  - Conditions: x86_64, 16 CPUs, no cargo build running, available RAM 17 GB; governor
    `powersave` per gate conditions.
- Pack gap probe: copied the fixture to `/var/tmp/gorca_pack_gap_nonzero.gwgt`, set the
  inter-tensor pad byte after `enrich.beta_milli` (offset 20 inside the data region) to 1,
  re-signed the trailing SHA-256, ran `gorca weights verify`: exit 0, `weights_verified = 1`.
- CLI probe: `gorca weights verify --weights-pack=<fixture>` fails with
  `gorca: unknown argument '--weights-pack=...'`; positional `gorca weights verify <PATH>` and
  `--json` succeed and print metadata only (no tensor values).
- Git tree probe: `git ls-files tools/research/weights/` is empty;
  `git check-ignore -v tools/research/weights/train_weights.py` reports
  `.gitignore:10:research/`; `<offline>/dissertation/` is untracked and not ignored.

## Ranked findings — MUST-FIX

### M1 [HIGH / blocking] Checkpoint rotation can lose the last good generation; reset failures are silently reported as success

Files/lines:
- `crates/gorca-exp/src/codec.rs:443-462` (`write_checkpoint_file`): renames existing `.exp` to
  `.exp.1` at line 458 and *ignores the rename result* (`let _ = ...`), *before*
  `write_private_atomic` writes and renames the new file (lines 460, 489-499).
- `crates/gorca-core/src/experience/worker.rs:306-340` (`load_checkpoint`): reads only `.exp`,
  never `.exp.1`; `worker.rs:112-118` treats `Missing` as clean `InitReady { generation: 1 }`.
- `crates/gorca-core/src/experience/worker.rs:436-488` (`do_reset`): on deletion failure
  (`deleted == false`) it only increments `checkpoint_failures` and still transitions
  `Reset -> Enable -> InitReady`, leaves `persist_ok` unchanged/false as-is, and reports success.
- `crates/gorca-core/src/experience/commands.rs:608-638` (`apply_experience_reset`): user hears
  "experience data reset" synchronously after `runtime.reset` sends the request
  (`experience/runtime.rs:625-660`), without waiting for deletion or checking `.exp.1`.
- `crates/gorca-exp/src/codec.rs:544-589` (`remove_checkpoint_file` / `remove_all_checkpoints`):
  stop at first error; partial deletion can leave `.exp.1` or remaining `.exp` files.

Concrete failure scenarios:
1. Disk full, EIO or permission error on the new temp write, or a crash between rename
   (line 458) and rename(temp, path) (line 494): `.exp` is absent and the last good generation
   sits in `.exp.1`. Next start loads `Missing`, silently resets to an empty heuristic store,
   never degrades, and the next save overwrites `.exp.1` (or leaves it orphaned). LC-8
   explicitly requires a disk-full fault injection and previous checkpoint kept; the gate
   discloses disk-full was not injected. This is a real data-loss path, not only untested.
2. Deletion on reset fails (I/O error/read-only mount): the worker still enters Ready, the
   user hears "reset done", but the old `.exp` survives and is restored on the next start.
   If `remove_checkpoint_file` removes `.exp` then fails on `.exp.1`, a later save can still
   rotate/overwrite; if it fails on `.exp` first, old aggregates remain for restart.
   ADR LC-G3/reset purge and checklist 3.10 fail on this path.

Suggested fix:
- Make rotation crash-safe: write and fsync the new temp file first; rotate old `.exp` to
  `.exp.1` only immediately before the final rename; if the final rename fails, restore
  `.exp` from `.exp.1`; additionally have the loader fall back to `.exp.1` when `.exp` is
  missing (decode/verify it, then continue), so a crash window cannot turn into a clean reset.
  Never ignore the rotation rename result; clean up/retry on failure.
- Make reset acknowledgement-based: return an outcome from the worker (deleted/partial/failed),
  fail/retry deletion, set `persist_ok=false` and degrade on failure, and only speak
  `ExperienceResetDone`/`DoneAll` after confirmed deletion; otherwise speak an unavailable/
  failure notice under `report.experience_reset`. For all-scopes reset, continue past per-file
  errors and report the set of failures; never transition to InitReady on a failed purge.
- Add fault-injection tests for disk-full save (e.g. injectable writer/temp failure after
  rotation), read-only/deletion failure, and restart after each.

### M2 [HIGH / blocking] Training pipeline and evaluation report are gitignored and will be missing from the release tree

Files/lines:
- `.gitignore:10` (`research/`; comment lines 8-9 say bench/refs/research are offloaded); `.gitignore:18` also ignores `research/**/out/*.npy`.
- `tools/research/weights/train_weights.py` (34,032 bytes) and
  `tools/research/weights/eval_report.json` (35,002 bytes) exist only in the working tree;
  `git ls-files tools/research/weights/` is empty and `git check-ignore -v` confirms both match
  `.gitignore:10`.
- Cited as shipped/reproducible in `docs/adr/0039-layered-contracts-adaptive-experience-and-map.md:675-694`
  (pipeline where: `tools/research/weights/`, deterministic scripts, reproducible seed),
  ADR §15 lines 964-976, `docs/user-guide/adaptive-layers.md:307-327`,
  `docs/plan/checklists/adaptive-layers.md:130-137`, and the pack header itself
  (`script = tools/research/weights/train_weights.py`, `git_id = 12eabee0`).

Concrete failure scenario: A normal `git add -A` / release commit excludes the pipeline and
report; a clean clone cannot reproduce the fixture pack SHA
`d3ef28f4…af64a`, inspect the synthetic corpus/eval report, or run the gate's reproducibility
leg (`gate_runner.py` checks `repro_ok` by running this script). The pack provenance points at
a script not in the repository.

Suggested fix: Move the training script and `eval_report.json` to a tracked location (for
example `tools/weights/` or a tracked `tools/research/weights/` exception such as
`!tools/research/weights/` plus explicit ignore for other research data), update all citations
and pack header metadata if rebuilt, and verify `git ls-files` includes them. If the project
intends research artifacts to remain off-repo, explicitly state in ADR §15/user guide/checklist
that reproduction requires the off-repo snapshot and do not make in-repo reproducibility a gate
claim. Either way, stage deliberately before release.

### M3 [HIGH / blocking] LC-G7 weights quality gate passes on in-sample data while the held-out report fails the gate criterion; docs/status are stale or contradictory

Files/lines:
- `crates/gorca-testkit/tests/weights_gates.rs:389-547`
  (`weights_v1_learned_quality_and_determinism_gate`): evaluates all 50 fixture nodes via
  `eval_v2` / `eval_learned` (lines 216-340); `subset_queries` filters by view richness only
  (`weights_gates.rs:150-189`), never by held-out cluster; no `TRAIN_CLUSTERS`/`HELDOUT_CLUSTERS`
  filtering. It asserts degraded/mixed 95% CI low > 0 (lines 535-546) and emits `GATE_W1`.
- `tools/research/weights/train_weights.py:9,72-73,810-873`: trains on clusters `{0,2,4,6}`,
  reports held-out clusters `{1,3,5,7}`; `tools/research/weights/eval_report.json` has
  `heldout_degraded_mrr10_delta_vs_no_enrich = {mean: -0.011111…, ci95_low: -0.031961…,
  ci95_high: +0.009739…, n: 12}` (CI spans zero).
- `tests/harness/layers/gate_runner.py:836-897`: `lc7_ok` is true when the Rust test exits 0
  with `GATE_W1`, the checks pass, and repro matches; it does not evaluate held-out clusters.
  `gates-result.json` therefore records `LC-G7 = pass` (overall `PARTIAL`).
- ADR-0039 §6.2 lines 688-694 and LC-G7 line 846 require held-out MRR@10/P@5/Recall@10/1-NN/
  degraded masks with gain CI excluding zero and state: "A pack that cannot clear the gate is
  not shipped/enabled; the pipeline still lands with the report." ADR §15 lines 972-976 admits
  the Python held-out CI spans zero and says the Rust gate test/evidence are pending;
  `docs/user-guide/adaptive-layers.md:327,450-455` says the same; checklist 6.6 calls the
  recorded run pending; `docs/status.md:224-411` says evidence pending; yet the gate result
  marks LC-G7 pass and `weights_gates.log` exists.

Concrete failure scenario: The release claims LC-G7 pass and ships/enables a learned pack
whose only held-out evaluation has a negative mean degraded MRR delta and a CI spanning zero;
the Rust gate that "passes" evaluates training-set queries and cannot detect the failure. This
is an evidence-honesty defect in the gate itself, not only missing evidence.

Suggested fix: Evaluate held-out clusters (`HELDOUT_CLUSTERS`) in the Rust gate exactly as the
Python report does and require the held-out CI excludes zero; if it fails, do not ship/enable
the pack as gate-qualified (keep it as a fixture/reference pack behind the flag with a clear
"not gate-qualified" status, per ADR "pipeline still lands with the report"). Mark LC-G7
`partial`/`fail` in the gate result until then; update ADR §15, user guide, status, checklist
6.6 and evidence notes to the actual final state after the fix. Do not call in-sample metrics
"held-out".

### M4 [HIGH / blocking] SOM budgets are tested at dimension 8, not the content dimension 512; measured D=512 build misses the ADR target by ~1.8x

Files/lines:
- `crates/gorca-testkit/tests/layer_gates.rs:77-165`: `cluster_vectors(2000, 8)` at line 78;
  anchored update uses `Vectors::from_rows(8, ...)` at line 113; JSON marker lines 143-161
  emits `items`, `build_2k_p95_ms`, etc. but no `dim`; asserts `build_ok` ≤100 ms (line 164)
  and update ≤200 ms (line 165). Gate log records `build_2k_p95_ms = 14.015`,
  `update_p95_ms = 1.106`, `cells = 64` with no dimension.
- `tests/harness/layers/gate_runner.py:741,793-825,946-980`: LC-G4/LC-G6 treat
  `build_ok`/`update_ok` from that marker as SOM budget evidence.
- `docs/adr/0039-layered-contracts-adaptive-experience-and-map.md:613-627`: targets are for
  content maps at D=512: 2k build ≤100 ms p95 (2 s deadline), 10k ≤500 ms, update ≤200 ms;
  BMU uses `f32-matvec`/`f32-dot-fast`, updates `f32-axpy`, PCA `f32-dot-fast`.
- Implementation: `crates/gorca-map/src/som.rs:84-151` batch update accumulates everything
  in scalar f64 loops over `cells × dim`, even for `ArithmeticProfile::Runtime`;
  `som.rs:389-560` (`mean_and_variance`, `cov_mul`, `projections_2d`, `principal_axes`) is
  scalar f64 and has cancel checks only at `principal_axes` boundaries, not inside `cov_mul`;
  `som.rs:781-810` `build_from_assignments` ignores `_profile`; `som.rs:657-710` `bmu_all`
  checks cancel only every 64 items; `mean_and_variance`, `cov_mul`, `projections_2d`,
  `build_from_assignments`, `metrics_for` lack cancel checks.
- Reviewer measurement at D=512 (see Evidence basis): build 2000 p95 **182.62 ms** (>100 ms
  target), 10000 **889.88 ms** (>500 ms target), update 2000 58.19 ms (ok), 10000 284.61 ms
  (>200 ms target). D=8 reproduces the gate's 14.26 ms, confirming the gate's dimension is
  the reason it passes.

Concrete failure scenario: On a real content scope (fused views are always D=512), a 2k-item
map build exceeds the ADR budget before admission; the gate reports LC-G4/G6 budget pass and
users pay ~1.8x the target at 2k and ~890 ms at 10k while the worker deadline is 2 s; a
timed-out build has only coarse cancel points, so the blocking job continues burning CPU and
memory after timeout (worker timeout only stores cancel flag and awaits timeout of the join;
the spawned blocking job keeps running until its next check).

Suggested fix: Change the gate fixture to D=512 (and add 10k), record `dim` in `GATE_LAYER_MAP`,
and gate on those values. Optimize the batch update/PCA/assignment to use the documented
profile-aware `f32` kernels or blocked/streaming accumulation (at least for Runtime) until 2k
p95 ≤100 ms and 10k ≤500 ms, or lower the claim/ADR target with measured evidence and owner
decision. Add cancellation checks inside `mean_and_variance`, `cov_mul` per iteration/row,
`projections_2d`, batch update loops and assignment building, and a deadline-cancellation test
at D=512 showing bounded overrun.

### M5 [HIGH / blocking] Map runtime never implements anchored updates or the 500 ms debounce; every mutation performs a full rebuild with a 200 ms deadline

Files/lines:
- `crates/gorca-core/src/map/worker.rs:145-188` (`build_from_index`): parameter `_kind:
  MapRequestKind` is ignored; it always calls `SomMap::build(&vectors, &MapParams::v1(),
  ArithmeticProfile::Runtime, Some(cancel))` (lines 181-186). `anchored_update` is never
  referenced from core (only `gorca-map` tests/crate).
- `crates/gorca-core/src/map/runtime.rs:26`: `MAP_DEBOUNCE = 500 ms` is defined and never used.
- `crates/gorca-core/src/map/runtime.rs:429-438`: any key revision change or retry after
  failure with a serving snapshot sets `MapRequestKind::Update` and clamps the deadline to
  `Instant::now() + MAP_UPDATE_DEADLINE` (200 ms, line 24), while the worker still performs a
  full build (which at D=512 measured 182.6 ms p95 for 2k and 890 ms for 10k, likely exceeding
  200 ms with any load, and has no anchored/hysteresis behaviour).
- `crates/gorca-core/src/map/tests.rs:160-168`: the only "update" assertion is that
  `snapshot2.generation >= snapshot.generation` and `map_updates >= 1`; it does not check
  anchored stats, hysteresis, debounce or serving semantics at D=512.
- Claims contradicted: ADR-0039 §15 lines 934-938 ("anchored incremental update ... 500 ms
  debounce"), `docs/user-guide/adaptive-layers.md:264-269` ("runtime coalesces 500 ms debounce
  + anchored updates"), pure crate `gorca-map` docs.

Concrete failure scenario: A content scope with a map mutation triggers an update job with a
200 ms deadline; the worker runs a full D=512 SOM batch build, misses the update deadline
under realistic size/load, the layer goes `Degraded`/failed and keeps serving the old snapshot
or falls back, and the user never gets the documented anchored/hysteresis stability. Two rapid
mutations spawn full rebuilds instead of coalescing after 500 ms (bounded queue drops/over
writes may mark failures).

Suggested fix: In `build_from_index`/worker, branch on `MapRequestKind::Update`: reconstruct
previous vectors/assignments/correspondence, call `gorca_map::anchored_update` with hysteresis
and update deadline, keeping last-ready serving semantics; implement the 500 ms latest-wins
coalescing debounce before dispatching Update (or clamp/queue latest scope revision and drop
superseded jobs). Add tests that assert anchored `moved/kept/inserted/removed`, debounce
coalescing, deadline fallback at D=512, and unchanged serving snapshot during update. If the
runtime will not implement this in 0.8.0, correct ADR §15 and the user guide to say so and set
update deadlines/behaviour honestly; do not claim anchored/debounce.

### M6 [HIGH / blocking] Learned-weights runtime path blows the content build/cache budgets and lacks determinism/performance evidence

Files/lines:
- `crates/gorca-core/src/representation/related.rs:1083-1096`: during content index build, for
  every node with views, calls `op.project_viewset(views)` eagerly; cancellation checked only
  every 256 nodes (line 1086); projection math is fixed scalar f64 (see `learned.rs:397-431`,
  dimensions `projection.W.text [512,256]`, others `[512,64]`, total 512*(256+64+64+64) =
  229,376 f64 MACs/node; each `ProjectedViewSet` holds up to 4×512 f32 + fused 512 f32 =
  10 KiB/node at 4 views).
- `related.rs:1097-1135`: `accounted_bytes` adds the projected vectors, but build reservation
  (`mod.rs:2491-2527`) only reserves the feature-store budget; two concurrent learned builds
  can each allocate projections beyond the 96 MiB `RELATED_CACHE_BUDGET` before the ready-time
  eviction (mod.rs:2525 / related cache budget line 76); an index with ~8k–10k 4-view nodes
  exceeds 96 MiB from projections alone (10k × 10 KiB = 102.4 MB plus store/metadata) and gets
  evicted immediately or prevents fitting; `RELATED_BUILD_DEADLINE` is 800 ms
  (`related.rs:40`), so projection overrun fails the build with cancellation only every 256
  nodes (overshoot).
- Query path: `crates/gorca-vector/src/lib.rs:120-148` (`unit_arc`/`cosine`) allocates two
  `Arc<[f32]>` normalized copies per cosine call; `learned.rs:656-658` `cosine_q16` calls it
  for every candidate in the neighbour pass, `learned.rs:922-936` for every per-view RRF list
  (up to 4 lists). `learned.rs:441-479` `masked_softmax` calls `f64::exp()` (line 465) and
  `learned.rs:724` `learned_enrich` calls `.exp()` per neighbour; `learned_effective_tau_q16`
  invokes `masked_softmax` twice per allowed candidate. `f64::exp` is the platform libm, not
  the deterministic in-crate `gorca-cpu::elem` implementation, so learned results are not
  guaranteed bit-identical across hosts/libm versions (Q16 threshold ties can flip) and
  contradict the module's "exact deterministic fixed-order" claim and ADR-0038 NC-4 spirit.
- Gate coverage: LC-G4/`bench_content_*` measure only closed-form 0.7 paths; `weights_gates`
  uses 50 nodes; no learned build/query latency or memory measurement at realistic node counts;
  checklist 6.4/6.6 latency/memory "within budget" is not evidenced. LC-G9 discloses no
  per-result explain record for learned semantic-alt.

Concrete failure scenario: Enabling `experimental.learned_weights` with a verified pack on a
real 2k–10k-node scope makes Related build slow/fail the 800 ms deadline, peaks memory above
the 96 MiB budget (two builds can roughly double), then drops the index; every related query
does O(candidates × lists) allocating normalizations and libm exp calls, risking the 50 ms
query deadline and host-dependent Q16 ranking. The flag is off by default, but the feature is
a 0.8.0 deliverable with claimed fallback/latency budgets.

Suggested fix: Account projections in the build reservation and byte budget before projecting
(or project lazily with a bounded cache and evictable storage); add per-row cancellation and
deadline-aware fallback so a learned build timeout returns to closed-form cleanly; replace
libm exp with deterministic shared/golden math; avoid per-pair allocations (pre-normalize
projected vectors once, use slice cosines); measure learned build and query p99/memory at
realistic node counts and record in LC-G4/LC-G7 evidence, or keep the pack fixture-only and
state the limitations in ADR §15/user guide until measured.

### M7 [HIGH / blocking] Untracked thesis PDF at repo root is not ignored and is a release/clean-room hazard

Files/lines:
- `<offline>/dissertation/Диссертация Дегтярь изм. 11.pdf` (2,887,597 bytes), untracked
  (`git status --short <offline>/dissertation` = `?? <offline>/dissertation/`), not ignored
  (`git check-ignore` says not ignored; `.git/info/exclude` has no rule).
- ADR-0039 lines 664-668: Degtyar adapter is external only, "not redistributed in the repo;
  ... the repo remains clean-room (ours)"; repo convention: all repo content in English.
- `docs/adr/0039-layered-contracts-adaptive-experience-and-map.md:879` (OQ-5) repeats
  "Degtyar adapter external only, never redistributed".

Concrete failure scenario: A broad `git add -A` during release staging commits a 2.9 MB Russian
thesis PDF into the repository, violating the clean-room/redistribution claim and repo-language
rule; even if not committed, release tooling that archives the tree or scans for files may
pick it up, and it is not excluded for other developers.

Suggested fix: Move the PDF out of the repository tree (or add an explicit local exclude /
`.gitignore` entry for `<offline>/dissertation/` if it must stay on disk), re-run `git status`
before staging, and add an automated clean-tree check for the release process. Do not commit it.

## Ranked findings — SHOULD-FIX

### S1 [MEDIUM] Install key file loader claims 0600 but does not verify mode/owner; accepts all-zero keys

Files/lines: `crates/gorca-exp/src/codec.rs:93-135` (`load_or_create` doc says mode 0600/
regular; `read_key_bytes` checks only regular/length, opens path after `symlink_metadata`
with a check/open race, does not check `permissions().mode() & 0o077 == 0` or ownership, and
accepts an all-zero 32-byte key).
Scenario: A pre-existing `install.key` with 0644 permissions (or a zero-filled file) is
accepted silently; the HMAC scope key is predictable or readable by other users, weakening
scope hashing/privacy naming guarantees. Directory is created 0700, but a file replaced/chmodded
before startup is trusted.
Fix: Reject mode with any group/other bits and wrong owner (use `MetadataExt::uid`), reject
all-zero keys, and open with `O_NOFOLLOW` (`OpenOptionsExt::custom_flags`) or open then fstat the
same handle; update the doc if only best-effort.

### S2 [MEDIUM] `map_surface_only` derives a random install key with experience disabled

Files/lines: `crates/gorca-core/src/experience/runtime.rs:385-409`, line 395
(`InstallKey::generate().scope_tag(b"global")`).
Scenario: With `experience = false` and `map_surface = true` (representation + semantic graph),
startup reads `/dev/urandom` and constructs an install key although user guide line 122 says
"Off means no collector, worker, channel, ring, cache, key or checkpoint file" and checklist
3.2 checks zero scope derivation. No file is written, so privacy impact is low, but it breaks
the off-state contract and adds blocking RNG I/O at startup.
Fix: Use a fixed dummy `HashedScopeKey` (or `Option<HashedScopeKey>` not derived) when the
experience collector is disabled; only derive the scope tag in `enabled_inner`.

### S3 [MEDIUM] Checkpoint decode/event validation does not bound command codes or cross-check scope/fields

Files/lines: `crates/gorca-exp/src/codec.rs:344-414` (per-context `cmd_len` capped, but command
`u16` values and `prev`/`cmd` transition codes are unbounded; header counts and `_last_day`
line 309 ignored; aggregate reconstructed), `crates/gorca-exp/src/heuristics.rs:231-260`
(`apply_event` accepts any `event.command`/`prev_command` and does not compare `event.scope`
with `store.scope`), `crates/gorca-layer/src/experience.rs:353-384` (`ExpEvent::validate`
checks mode/channel/outcome/dwell/rank/item_class/node but not command/prev/seq/day),
`crates/gorca-core/src/experience/worker.rs:367-410` (`drain_events` applies events without
checking `event.scope == shared.scope`).
Scenario: A corrupted/malicious checkpoint with a valid checksum can contain command code
65535 or transitions with arbitrary codes; `aggregate.commands` counts are capped via
`min(MAX_EXP_COMMANDS)` so validation passes; an internal bug/different-scope event would be
applied to the current scope's aggregate.
Fix: Bound command/prev codes to the known command registry/`MAX_EXP_COMMANDS` (or reject
unknown codes in decode and `ExpEvent::validate`), cross-check header table counts/last_day
where meaningful, and fail closed if `event.scope != store.scope` in `apply_event`/worker.

### S4 [MEDIUM] Weights pack validation accepts non-zero inter-tensor padding and over-broad licence strings

Files/lines: `crates/gorca-content/src/weights.rs:458-464` checks only `data[max_end..]` (tail
padding); gaps between tensor ranges are never checked for zero. `weights_tests.rs:234-244`
only sets the tail pad byte (`pad_at = data_start + 64 + 12 + 4`), so the test name does not
cover gaps. `weights.rs:744-750` licence check is `licence.to_ascii_lowercase().contains("gpl-3.0")`.
Unknown header/tensor object keys are ignored by `validate_header`/`parse_tensors`.
`AlignedF32` (`weights.rs:269-325`) is a regular `Vec<f32>`; only the file offset is checked—it
is not 64-byte aligned in memory as ADR §6.2 wording suggests (the doc comment concedes this).
Scenario (measured): A modified fixture with byte 1 in the gap after `enrich.beta_milli`
(data offset 20; first tensor len 20, next tensor offset 64) and a recomputed trailer is
accepted (`gorca weights verify` exit 0, `weights_verified = 1`), contradicting user guide
lines 339-340 "verifier rejects ... non-zero padding". A pack declaring `AGPL-3.0-or-later` or
`not GPL-3.0-or-later` passes the licence check; a claim of "rejects unknown header fields" is
not implemented.
Fix: After sorting ranges, check every gap `data[prev_end..next_start]` is zero (and the tail),
extend the test to an inter-tensor gap, restrict licence to an explicit allowlist of accepted
SPDX ids (`GPL-3.0-or-later`, optionally `GPL-3.0-only`), decide and document unknown-field
policy (fail closed or whitelist), and either use `gorca_cpu::AlignedF32` for actual alignment
or correct the ADR/user guide wording.

### S5 [MEDIUM] Contract/table registry and augmentation group registration drift from ADR/plan

Files/lines:
- `crates/gorca-layer/src/version.rs:198-214,280-283`: `CONTRACT_TABLE` has `gorca.content.v1`
  only; `FROZEN_TABLE_VERSIONS` still exactly `["fusion.v1","similarity.v2","enrich.v1",
  "related.v2"]` (test asserts this). `similarity.v3` and `learned.v1` are implemented in
  `gorca-content/src/similarity.rs:27,167-204` and `learned.rs`, but not registered; LC-G1
  says "every contract version in registry".
- `crates/gorca-layer/src/augmentation.rs:8-10` claims "Registration into gorca-model/
  gorca-ext-api mirrors these values (the append-only invariant is tested against the model
  baseline)", but `crates/gorca-model/src/sem/codes.rs` has no new groups (tests lines 421-424
  assert `0x8007`/`24` are `Unregistered`), `crates/gorca-ext-api/src/codes.rs` and
  `codes.snapshot` have no `nav.quicknav_hint`/`nav.landmark_hint`/
  `content.description_annotation`/`content.image_alt_annotation` entries. The gate test
  `augmentation.rs:500-538` explicitly asserts `GroupClass::Unregistered`, contradicting the
  module and plan 0.8a (`docs/reports/2026-12-23-architect-block080-plan.md:129`).
Scenario: A consumer looking up `similarity.v3`/`learned.v1` in the layer registry fails
closed; plugin SDK/admission has no named codes for the new groups (plugin hint runtime is
deferred to 0.8.1, so no runtime exploit today, but the contract registry is incomplete and
documentation misstates it).
Fix: Register `similarity.v3` and `learned.v1` rows (and decide whether they belong to
`FROZEN_TABLE_VERSIONS`/CheckpointTable) and add tests; either register the four augmentation
groups in `gorca-model`/`gorca-ext-api` + snapshot (append-only) or correct the augmentation
module comment, ADR as-built and plan; do not assert `Unregistered` while claiming mirror
registration.

### S6 [MEDIUM] `MapSource::new` performs O(all map members) live label resolution on the Reader thread

Files/lines: `crates/gorca-core/src/chooser/sources/map.rs:75-140` iterates every non-empty
cell and every member (`cell_members`), resolves each via `live_member` (lines 185-240:
doc `read.with` + `element_label`, directory `dir.view` + equality/role), clones every label
into `labels.push(member.label.clone())` (line 94), and builds all chooser entries before
opening; no member/label cap, no cancellation or deadline.
Scenario: On a large scope (content map targets can be thousands to tens of thousands, bounded
by map snapshot ≤2 MiB and index targets) `browse.map` synchronously scans and allocates labels
on the Reader lane, stalling key handling/speech (the very path that must stay <15 ms p99);
a doc label may also scan subtree text (`element_label` up to QUICK_NAV_CAP) per member.
Fix: Bound work per chooser open (e.g. cap members per cell/terms and lazily resolve labels
for visible chooser pages), or build the source off the Reader lane with a deadline/fallback
like other map work; add a latency test with a thousands-node snapshot.

### S7 [MEDIUM] Config effective rules and warnings for `learned_weights` disagree with runtime and docs

Files/lines:
- `crates/gorca-config/src/settings.rs:1600-1604`: `learned_weights_effective(verified_pack)`
  returns `semantic_graph && learned_weights && verified_pack` and omits `representation`,
  while runtime `learned_requested` requires `shared.enabled && semantic_graph &&
  learned_weights` and daemon only loads when representation is active
  (`gorca-core/src/representation/mod.rs:1698-1716`, `gorca-daemon/src/lib.rs:979-1028`).
- `crates/gorca-config/src/load.rs:194-208`: whenever `exp.learned_weights` is true it always
  pushes `ExperimentalNoVerifiedPack`, with stale comment "No verified weight pack loader
  exists before 0.8f"; it does not warn when `learned_weights` is on without `representation`
  (only checks `semantic_graph`).
Scenario: A config with `learned_weights=true, semantic_graph=true, representation=false`
passes dependency warning for representation (semantic_graph alone warns), and if a verified
pack is configured via env/path, `gorca config check` still reports "no effect without a
verified weight pack" even though the daemon would load it once representation is enabled;
effective helper can report true while runtime cannot activate.
Fix: Include `representation` in the effective rule and warning chain; make the "verified
pack" warning honest (either resolve pack path in config check or say "no pack can be verified
by config check; runtime warns if absent"); update the stale comment and tests/checklist.

### S8 [MEDIUM] User guide wrong about `gorca weights verify --weights-pack=PATH`

Files/lines: `docs/user-guide/adaptive-layers.md:343-346` says path resolution uses
`--weights-pack=PATH`, then env, then XDG/HOME. `crates/gorca-daemon/src/cli.rs:1302-1322`
(`parse_weights`) accepts only `[PATH] [--json]`; `--weights-pack` is a daemon option
(`cli.rs:76-79,1443`). Measured: `gorca weights verify --weights-pack=...` prints
`gorca: unknown argument '--weights-pack=...'` (verified text rejected); positional verify
works. Checklist 6.3 repeats the wrong precedence.
Scenario: User follows the guide and gets a CLI error; `cfg(test)` for weights verify does not
cover the documented flag.
Fix: Either accept `--weights-pack` in `parse_weights` as an alias or correct the guide,
checklist and CLI help to `gorca weights verify [PATH]` where PATH defaults to
`GORCA_WEIGHTS_PACK`/XDG/HOME resolution (and note daemon `--weights-pack` is separate).

### S9 [MEDIUM] Map layer health/counters misreport fallback and idle worker aborts

Files/lines: `crates/gorca-core/src/map/runtime.rs:553-587`: `complete_fallback` calls
`map_layer_ready(generation)` (line 586), marking `map.content` Ready even though no map
snapshot exists and `lookup` returns `Fallback`; `map::tests.rs:243` asserts `"ready"`.
`runtime.rs:600-629`: `abort_inflight` calls `map_layer_failed(reason)` (line 628) even when
there are zero in-flight `Building` entries (e.g. worker panic while idle) and no per-scope
failure happened; `fail_building` lines 493-520 marks layer failed on queue-full/unavailable,
and `request_at` ignores `tx.try_send` error details.
Scenario: Diagnostics/health report content-map Ready while every `browse.map` call falls
back to the elements list; a worker restart with no active build degrades the layer and fires
a failure notice/counter without a failed user request.
Fix: Decide explicit `Fallback`/`Degraded` health semantics (e.g. `Degraded { reason:
Unavailable, serving: None }` or a dedicated fallback state) and update tests/docs; in
`abort_inflight`, only transition/fail when at least one building entry was failed (or record
per-scope failures), and avoid an extra layer failure when idle.

### S10 [MEDIUM] `ExperienceRuntime::flush` deadline does not bound channel send

Files/lines: `crates/gorca-core/src/experience/runtime.rs:681-698`: `tx.send(Barrier).await`
(line 695) occurs before `tokio::time::timeout(deadline, rx).await`; channel capacity is 16
(`EXPERIENCE_QUEUE`), and a stalled worker (e.g. blocked in checkpoint save spawn_blocking
with timeout) can leave it full, so `flush(deadline)` can block indefinitely despite its
contract "Wait until ... (bounded). Tests and shutdown paths only".
Scenario: A shutdown/test flush hangs if 16 requests are queued while the worker is stuck; the
caller's deadline is bypassed.
Fix: Wrap send + receive in one `timeout(deadline, async { tx.send(...).await?; rx.await })`
or use `try_send` plus recv timeout; return false on deadline; add a test with a full queue.

### S11 [MEDIUM] Docs/evidence state is stale or contradicts the actual gate run

Files/lines:
- `docs/adr/0039-layered-contracts-adaptive-experience-and-map.md:4-5,972-976` says
  gate/reviewer/evidence pending; `docs/status.md:224-411` says recorded gate evidence pending;
  checklist 4.5/3.13/6.6 and most Result cells are blank/pending; while
  `docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T153004Z-xgHGNc/`
  exists (PARTIAL) and `weights_gates.log` exists; LC-G7 is recorded as pass in that result.
- Checklist 7.9 says "proptest regressions file committed" but
  `crates/gorca-cpu/proptest-regressions/defs/f32_matvec.txt` is untracked (not ignored;
  must be staged). `crates/gorca-config/tests/fixtures/schema11.toml` is untracked (fixture
  must be staged).
- `docs/design/layers.md` is absent (disclosed in ADR §15); ADR-0027 §15 references not
  refreshed for the new block (as noted by prior memory).
- `report.map_partial` and `report.map_cell` keys/toggles are live but have no emitting path
  (disclosed in ADR §15); user guide line 427 mentions only missing design doc.
Scenario: Release notes/acceptance readers see "pending" where evidence exists, or "pass"
where the gate only ran in-sample (M3), and a release commit can omit the untracked fixture or
include ignored/unwanted artifacts; dead report toggles mislead users.
Fix: After fixing M2-M4, update ADR §15, status, checklist Result rows, user guide and gate
result to the exact final evidence (with PARTIAL gaps and tested dimensions); stage the
fixture/regression file; either wire `map_partial`/`map_cell` or mark them reserved-no-op in
docs/config help; write or explicitly defer `docs/design/layers.md`.

### S12 [MEDIUM] Archrule/strings lint hardening gaps; duplicate rule 18 numbering

Files/lines:
- `xtask/src/archrule.rs:2,51-77`: line-based scan breaks at the first line starting
  `#[cfg(test)]` (line 58), skips lines starting `//` (line 56), strips after `//` (line 63),
  matches only exact tokens `std::arch`, `core::arch`, `#[target_feature`, detection macros
  (lines 26-34). It misses spaced forms, `#[cfg_attr(..., target_feature(...))]`, macro
  re-exports, and any production code after an early `#[cfg(test)]` item; build-file scan
  (lines 80,126-140) checks only `.cargo/config.toml`, `Cargo.toml`, `.github/workflows`,
  `tools/release` exact names, misses other Cargo config/env forms or `RUSTFLAGS` in other
  scripts; allowed `crates/gorca-input-xkb/src/` is a whole-tree exemption. It is also called
  "Rule 18" (`archrule.rs:2`) while `xtask/src/deps.rs:33` defines dependency rule 18 for
  `gorca-map`, so diagnostics "rule 18" are ambiguous.
- `xtask/strings.allow:353`: `crates/gorca-daemon/src/weights.rs | *` allows the whole
  production CLI file; any future non-localized user-facing string in it would be hidden from
  the strings gate. Prefer explicit literal entries as for other files.
Scenario: A future kernel/unsafe helper or target_feature attribute could be hidden from the
containment lint by formatting/macros or placement before a test module; strings regression in
weights CLI output would pass lint.
Fix: Make archrule token scanning robust (check all lines with a proper cfg(test) module
region or file-position rule for test sections, allow whitespace in attribute/use forms,
include `cfg_attr`), extend build-file discovery (`root Cargo.toml`, `.cargo/config*`,
workflows, release/debian scripts, env assignment patterns), rename rules distinctly in
diagnostics/docs, and replace the wildcard allow with explicit literals.

### S13 [LOW-MEDIUM] Weights pack provenance/licence manifest softness and `AlignedF32` wording

Files/lines: `crates/gorca-content/src/weights.rs:744-750` licence `contains` check; unknown
header fields ignored; `AlignedF32` (lines 269-325) not actually 64-byte aligned in memory
(only file offset validated); ADR §6.2 says "aligned f32 ... via AlignedF32" and user guide
line 339 says non-zero padding rejected (see S4). `DegtyarAdapter` kind accepted by
`LearnedOperators::from_pack` (`learned.rs:163`) with no adapter-specific mapping; a pack
using own tensor names under that kind would run as learned operators, while docs say no
validation path (disclosed as-built; make the rejection explicit until adapter lands).
Scenario: Weak licence/alignment guarantees and metadata-only provenance claims are relied on
by release/audit. Fix: tighten as in S4, reject or clearly isolate DegtyarAdapter in
`from_pack` until mapping exists, and make as-built wording match actual memory alignment.

### S14 [LOW-MEDIUM] Learned explainability and per-result provenance incomplete

Files/lines: `crates/gorca-content/src/learned.rs` learned ranking/semantic-alt returns
`RelatedRanking`/`SemanticAlt` without per-result explain record (only `params_version =
related.v2+learned.v1` and counters `repr_weights_*`); checklist/gate LC-G9 discloses "no
single per-result explain record for learned weights semantic-alt is verified". Also map
cells have no per-cell spoken explanation of scores (metrics diagnostics only, by design).
Scenario: Users cannot get the promised explain record for learned suggestions/results; LC-G9
remains partial though gate only marks partial with this note. Fix: Either add a compact
code-only explain record (pack id/version, similarity table version, mask/contributions,
no content/score wording) or keep the pack fixture-only and mark LC-G9 partial consistently
in status/checklist/user guide (release notes already disclose limitations).

## Low / notes / disclosed gaps

- L1 `docs/design/layers.md` planned in 0.8a is absent (disclosed); ADR/user guide hold the
  text. Write or defer explicitly.
- L2 Reported gate gaps are mostly honestly disclosed in the gate result: LC-G4 missing
  suggestion-query p99 and checkpoint reader-stall; LC-G5 no offline held-out replay/MRR/CI;
  LC-G6 no comparison to 2026-10-12 QE/TE/trust baseline; LC-G8 no SIGSTOP/SIGKILL/disk-full
  injection; LC-G9 no learned per-result explain; manual `cd_p` open, `cd_b1` partial,
  `full_private_gtk_daemon` partial; CD-B1/bench partial. These are acceptable only as
  explicit limitations; M3/M4 are not acceptable because the gate marks pass on invalid
  evidence.
- L3 `docs/config-reference.md` and `settings.msg` are localized and key/placeholder parity
  checked for new keys (en/ru counts equal 345/445/353; no missing keys; new map-cell plural
  placeholders use locale plural syntax; `cargo xtask strings` passes). Existing placeholder
  differences in pre-existing plural/format keys are not regression here.
- L4 `xtask/strings.allow` adds Russian stop words in `chooser/sources/map.rs` as literals;
  genuinely non-user-facing, fine; the wildcard is S12.
- L5 `proptest-regressions/defs/f32_matvec.txt` and `schema11.toml` are untracked but not
  ignored; ensure staged in the release commit (S11).
- L6 `docs/reports/2026-12-23-test-engineer-block080-results/` nested `reference-content/tools`
  paths are ignored by `research/`; if gate reproducibility archives are expected to include
  them, stage intentionally or document; current gate result does not depend on them.
- L7 `CHANGELOG.md` still has `## [Unreleased]` and `Cargo.toml` version 0.7.0; release
  versioning/changelog is pending (expected release-engineer step, no finding raised against
  code review).
- L8 `experience.flush` is only called in tests; no Reader path; still boundedness issue S10.
- L9 `cmd_browse_map` missing-map path requests related/map and immediately falls back to
  elements list; intentional explicit design, no issue. `MapSnapshot::bytes` includes targets
  and map; fallback tests pass.
- L10 Worker startup `prepare_state_dir` and learned pack file read happen synchronously at
  daemon startup before the reader lane starts; bounded 64 MiB read and local file; acceptable
  for now, but note startup latency not measured.

## Verified positive findings (no defect found)

- Truth separation: `gorca-layer` truth helpers (`truth.rs`) mark Content/Experience/Map/
  Presentation/Output non-truth, allow advisory origins only for Content/Map/Experience, and
  reject advisory truth claims; truth surface helper exhaustive; gate LC-G2 goldens pass
  (0.6/0.7 field, GV, content outputs unchanged with layers on/off).
- Layering/unsafe confinement: `gorca-layer`/`gorca-exp` forbid unsafe; unsafe/f32 arch only
  in `gorca-cpu/src/arch/` + registry trampoline; `xtask deps`/archrule pass; no production
  `unwrap/expect/panic` in new crates/core paths searched (tests only); `unsafe` blocks
  bounds/tails checked in x86 kernels and NEON dot truncation is correct (prior suspicion
  retracted; code does `let n = a.len().min(b.len()); let (a,b) = (&a[..n], &b[..n]);` before
  chunks); no AVX-512 implementations; detection/disable/env override logic validated.
- Screening exactness: `gorca-vector` `knn_screen_exact`/`ExactF32::screen_scan` and
  `gorca-content` fusion/semantic/similarity screens preserve canonical rescore margin
  proofs; selected sets preserve canonical outputs including threshold pruning/enrichment;
  gate CPU proptests/seeds pass (except untracked regression seed to stage).
- Privacy: experience events are integer codes/buckets only; scope key HMAC-SHA256 domain
  separated, Debug redacted/zeroize; eligibility gate excludes private window, sensitive app,
  terminal, secret/sensitive snapshot, editable fields, password/text/search/spin/combobox
  roles; checkpoint encode/decode deterministic, bounded (4 MiB, 4096 contexts, 16 cmds/ctx,
  4096 transitions, 256 KiB aggregate), SHA-256, 0600/0700 on successful writes, corrupt/
  truncated/newer/scope-mismatch fails closed untouched; strings scan clean and canary tests
  pass; weights CLI prints metadata only, no tensor values; map snapshots text-free labels
  live-only; privacy revocation clears representation cache, map cache/chooser, pending
  experience ring, closes map chooser.
- Experience heuristics: deterministic integer math, bounded eviction, tie-break command id
  ascending, cold-start baseline order, flag-off suggestion/title/transcript equality; chooser
  `RunCommand` validates implemented + context against resume base and refuses otherwise;
  no default bindings (compile test by-design list); en/ru parity.
- Schema 12/migration/safe mode: defaults off, `map_surface` active rule, effective helpers
  (except S7), safe_off forces all experimental off, stamp-only 11→12 migration with fixture
  (stage fixture), config check warns dependencies; daemon safe mode skips pack load and
  experience state; flag-off content goldens pass.
- Pack codec basic security: magic/version/kind/flags/header length/checksum/whole-file digest,
  hard 64 MiB/own 16 MiB caps, tensor count/dims/offset alignment/overlap/finiteness/expected
  total, sorted unique similarity rows, no code/JIT/network; invalid/missing pack falls back
  closed-form with counters and warn logs; Python repro produces matching SHA
  (subject to M2 gitignore).
- Map pure math/invariants: grid side formula, fixed-sign PCA, 30 iterations, sigma schedule,
  BMU lowest-index tie, fallback reasons, 2 MiB/65,536 items/D≤512 caps, hysteresis anchored
  update tests, metrics/trust tests, secret exclusion in chooser targets/labels and JumpTo
  revalidation all pass unit tests.

## Risks / open questions / blockers

- M1-M7 are release blockers; M2 requires a packaging decision (tracked path vs explicit
  off-repo documentation), M3 requires owner/architect decision whether to gate the pack on
  held-out results or ship it as non-gate-qualified fixture, and M4 may require optimizing the
  SOM or revising the ADR latency target.
- D=512 measurements were taken on the reviewer host with the release rlibs and a synthetic
  vector geometry (same shape as `cluster_vectors`); a quiet-host gate rerun after fixing M4
  must record governor/load/dim. The 10k numbers were single-run; 2k numbers are 5-run p95.
- M5 runtime anchored/debounce claims are currently documentation-only; wiring them plus M4
  performance work should be sequenced before LC-G4/LC-G6 can pass at D=512.
- M6 learned latency/memory and libm determinism are unmeasured at realistic node counts;
  whether the pack should remain fixture-only for 0.8.0 is an owner/release decision.
- Untracked/ignored tree content (M2, M7, S11 staging, L5, L6) must be resolved before
  `git add`/release; reviewer made no changes.
- Live-session safety observed throughout; reviewer ran only pure CPU/CLI/file probes and
  xtask checks; no D-Bus/AT-SPI/live desktop interaction.

## Re-check r2 — targeted re-check of M1–M7

Date: 2026-12-23 (after coordinator fix rounds). Static reads of the working tree plus the
final gate evidence `docs/reports/2026-12-23-test-engineer-block080-results/gates-20261223T180924Z-AnIgKs/`.
Reviewer made no code changes and no commit; no live session touched; no full build/test run.
Recorded gate status is **PARTIAL** (`gates-result.json:4709`), with steps `content_runner`
exit 2 and `weights_gates` exit 101, all other listed steps 0. Loadavg 5.96/5.30/5.61,
governor powersave.

### Per-finding verdicts

| MF | Verdict | Evidence |
|---|---|---|
| M1 checkpoint rotation/fallback/reset outcome | **FIXED** | `crates/gorca-exp/src/codec.rs:470-533` stages+fsyncs temp, rotates only after temp ready, restores on failure, fsyncs dir, never ignores rotation error; key loader `codec.rs:109-163` enforces `O_NOFOLLOW`, owner, `0600`/no group-world bits, all-zero reject; purge continues past errors `codec.rs:624-761`. Loader falls back to `.exp.1` on missing or corrupt primary `crates/gorca-core/src/experience/worker.rs:348-423`; reset drives `ResetOutcome` and only enters `InitReady` when deleted `worker.rs:514-600`; commands announce failure only after worker outcome `crates/gorca-core/src/experience/commands.rs:621-681`. `exp_tests.log` 21 passed incl. fallback/corrupt/partial-reset/reset-announce tests. |
| M2 weights/training/eval tracked | **NOT FIXED IN TREE (release staging pending)** | `git check-ignore -v tools/research/weights/eval_report.json` -> `.gitignore:10:research/`; `git ls-files tools/research/weights` is empty. Coordinator states release commit will force-add; until then CI checkout lacks `eval_report.json`, and `weights_gates.rs:633` reads it at a compile-time absolute path. |
| M3 held-out honesty | **FIXED (honest), with residual R2-1** | Split constants/filter `crates/gorca-testkit/tests/weights_gates.rs:37-38,147-150`; separate in-sample/held-out eval and `pack_gate_qualified` at `weights_gates.rs:570-694`; gate runner reads honest fields and marks LC-G7 partial at `tests/harness/layers/gate_runner.py:881-1015`; `eval_report.json` records `qualifies_pack=false`, held-out degraded MRR delta mean -0.01111 CI [-0.03196, +0.00974] n=12. Final `LC-G7` partial records `in_sample_met=true`, `held_out_structural_checks_met=true`, `held_out_met=false`, `pack_gate_qualified=false`. |
| M4 SOM D=512 gate | **FIXED** | `crates/gorca-testkit/tests/layer_gates.rs:157-250` runs dim=512, 2k/10k build and update. `layer_gates.log:8` / `gates-result.json:2198+`: build 2k p95 89.04 ms (<100), 10k 403.11 ms (<500); update 2k 9.53 ms, 10k 44.72 ms (<200); trust@10 0.9700; kept 2000/10000. LC-G6 remains partial only for missing 2026-10-12 baseline/Python reference, disclosed. |
| M5 map anchored/debounce | **FIXED, old S9 residual** | Debounce/latest-wins pending queue `crates/gorca-core/src/map/worker.rs:68-149`; update reads previous serving snapshot `worker.rs:151-228`; anchored update with target identity + hysteresis/stats/cancel `worker.rs:233-327`, `crates/gorca-map/src/update.rs:122-346`; 500 ms debounce + 200 ms compute deadline in `crates/gorca-core/src/map/runtime.rs:442-449`; tests `map/tests.rs:253-408` pass in `core_map.log` (8 passed). Old S9 remains: `complete_fallback` still calls `map_layer_ready` at `runtime.rs:565-598`; `abort_inflight` still calls `map_layer_failed` when idle at `runtime.rs:612-640`. |
| M6 learned budget/fallback/determinism | **FIXED** | 500M MAC cap + 50 ms margin `crates/gorca-core/src/representation/related.rs:49-54`; feasibility, reserved projection budget, deadline check, post-check and closed-form fallback retaining learned operators/key `related.rs:1200-1240`; deterministic range-reduced degree-12 exp (no libm) `crates/gorca-content/src/learned.rs:62-95`; allocation-free fixed-order dot via `gorca_vector::dot` and stack `[Option<u16>; 32]` tau cache `learned.rs:708-767, 976, 1039-1044`; tests 10k budget fallback and deadline fallback `related_tests.rs:1607-1700` both pass in `content-gates/core_representation.log`. |
| M7 thesis/PDF hygiene | **NOT FIXED IN TREE (release staging pending)** | `<offline>/dissertation/` is still untracked in `git status --short`; coordinator states local exclude lands with release commit. |

Spot-checks of claimed SF fixes: stricter pack padding/licence validation tests exist
(`crates/gorca-content/src/weights_tests.rs:234-392`); `MapSource` caps 256 cells x 128 members
(`crates/gorca-core/src/chooser/sources/map.rs:33-34`); registry has `similarity.v3` and
`learned.v1` (`crates/gorca-layer/src/version.rs:179-224`); config warnings for
`learned_weights` without semantic graph/representation and unverified pack exist
(`crates/gorca-config/src/load.rs:189-216`).

### Residual findings (r2)

#### R2-1 [HIGH / blocking before merge] Intentional failing weights test makes `cargo test --workspace` (CI) red

- `crates/gorca-testkit/tests/weights_gates.rs:689-694` deliberately `assert!(held_out_met, ...)`
  and therefore panics while the held-out CI spans zero. Final gate log
  `weights_gates.log` shows `test result: FAILED. 0 passed; 1 failed`, exit 101; the release
  runner accepts that as LC-G7 partial (`gate_runner.py:949-1008`).
- CI runs `cargo test --workspace --locked` on every push/PR
  (`.github/workflows/ci.yml:170,180`), and this test is not `#[ignore]`d or excluded.
  After force-adding `eval_report.json` (M2), CI will still fail at line 691; before that it
  fails at line 636 (`eval_report.json readable`).
- Concrete failure: any merge of this tree turns CI red and blocks the mandatory workspace-test
  gate, despite the gate report saying "0 FAIL" (gate-classified partial, not test pass).
- Suggested fix: keep the honest held-out evidence as a gate-only ignored test (run by
  `gate_runner.py` with `--ignored`), or make the test assert and report the partial status
  without panicking and enforce the qualification check only in the release gate. Do not leave
  an intentionally failing non-ignored test in the workspace suite.

#### R2-2 [MEDIUM] Portable CB-6 fused scan misses its 10k budget and is not called out

`gates-result.json:396-408` records `cb6_portable.fused_lazy_scan.10k`: p99 **3.277847 ms**
vs **3.0 ms** limit, `pass: false`, while host passed (1.0566 ms, `content-gates/cb6_fused_scan_and_semantic_alt.log:8`).
The earlier five 0.8.0 gate runs measured 1.77–2.64 ms portable; this run was under loadavg
5.96. The nested `CD-B1/bench` partial reason (`gates-result.json:636`) only says portable A/B
recorded; it does not disclose the failed portable budget. Re-run on a quiet host and either
disclose or tune; do not present CB-6 as wholly pass without the portable result.

#### R2-3 [LOW] Residual old S9 health semantics

`complete_fallback` marks the map layer ready even when the fallback produced zero bytes
(`crates/gorca-core/src/map/runtime.rs:565-598`), and `abort_inflight` calls `map_layer_failed`
even when no build is in flight (`runtime.rs:612-640`), so panic-on-idle can degrade a healthy
layer. Not a regression from r1 and not in the M1–M7 set; track separately.

### Re-check brief

M1 FIXED (`codec.rs:470-533`, `worker.rs:348-423,514-600`, `commands.rs:621-681`).
M3 FIXED honest (`weights_gates.rs:570-694`, `gate_runner.py:881-1015`), but R2-1 is a
residual blocker: line 691 intentionally panics, so `cargo test --workspace`
(`ci.yml:170,180`) is red while the gate runner accepts exit 101 as LC-G7 partial.
M4 FIXED (`layer_gates.rs:157-250`, D=512 89.04/403.11 ms build, 9.53/44.72 ms update).
M5 FIXED (`map/worker.rs:68-327`, `map/runtime.rs:442-449`, `update.rs:122-346`); old S9
remains low. M6 FIXED (`related.rs:1200-1240`, `learned.rs:62-95,708-767`; 10k/deadline
tests pass). M2/M7 are still absent from the index/ignore in the working tree: release commit
must force-add `tools/research/weights` and exclude `<offline>/dissertation/`. Also
`gates-result.json:396-408` portable CB-6 10k p99 3.28 ms > 3 ms `pass:false`, undisclosed
in CD-B1 partial reason.
