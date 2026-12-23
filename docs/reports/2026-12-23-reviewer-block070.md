# Block 0.7.0 content-backend review (ADR-0037)

- Date: 2026-12-23
- Reviewer: reviewer (adversarial review, no code changes, no commit)
- Tree: working tree on `main` at `e75a05dd` (189 dirty paths in the evidence run)
- Scope: ADR-0037 / R-1 `similarity.v2` / 0.7e bind validation; `gorca-content`, `gorca-features` views/encoders/privacy, `gorca-core` representation runtime, `gorca-daemon` content export/control, `gorca-config` schema 11, `gorca-i18n`, xtask, harness and docs.
- Verdict: **MUST-FIX — not acceptable as-is.** Seven must-fix findings below; the math core and most privacy/runtime wiring are sound, but required 0.7 deliverables are missing, two runtime paths violate the design, and the latest evidence run is `PARTIAL` with mandatory privacy/quality evidence holes.
- Re-check (second pass, 2026-12-23): **all seven must-fix findings FIXED; no residual blocker** — see the re-check section at the end, which inspects the final evidence run `gates-20261223T100330Z-u3BRYc`.

## Evidence inspected

- Latest gate run: `<repo>/docs/reports/2026-12-23-test-engineer-block070-results/gates-20261223T080505Z-d5RYYx/gates-result.json`
  - status `PARTIAL`; conditions: release build, governor `powersave`, loadavg `3.061 / 2.627 / 2.274`, 16 CPUs, `mem_available_kb 21067332`, head `e75a05dde3cc1311d842a22d7a7b75775d7aa769`, generated `2026-12-23T08:17:12Z`.
  - `CB-1..CB-5`, `CB-8..CB-10` = pass; `CB-6` = partial (key->speech A/B not measured); `CB-7` = partial (overlay gauge/RSS/soak disclosures in `measurements.unmeasured`); `manual_checks.key_to_speech_AB` = `not_measured`, `semantic_alt_overlay_direct_bytes` = `not_measured`, `full_private_gtk_daemon` = `partial`.
- Older runs kept (not overwritten): `gates-20261223T071814Z-quAQ90` FAIL (CB-2/3/6/10), `gates-20261223T073248Z-cfQDb5` FAIL (CB-6; 10k 10.61 ms / 100k 64.26 ms, warm 30.96 ms).
- No perf-engineer report or archived calibration report exists under `<repo>/docs/reports/` for 2026-12-23 (only the math-researcher report and the test-engineer results directory). `docs/plan/checklists/content-backend.md` has no result cells filled in.
- Reviewer commands run: `cargo test -p gorca-content -p gorca-features --quiet` after `. ./env.sh` -> `gorca-content` 23 passed, `gorca-features` 20 passed, 0 failed. No code changes were made. The full workspace gate was not rerun by the reviewer; the gate log claims clean `xtask deps/strings/legacy` and build, and the runner's latest logs were inspected.

## Ranked findings

### M-1 (MUST-FIX) Required evaluation surface, channel metadata and explain diagnostics are missing

**Files/lines:** `crates/gorca-content/src/eval.rs:1-156`, `crates/gorca-content/src/lib.rs:1-77`, `crates/gorca-content/src/explain.rs:1-32`, `tools/research/representation/backend_reference.py:881-931,1359-1385`, `crates/gorca-daemon/src/content_export.rs:398-406`, `tests/harness/content/gate_runner.py:439-460`.

**Concrete failure:** ADR-0037 §3.9/§3.12/§4.4/§5.1 and checklist 2.1/2.4 require `eval` to provide `L_mask`, `L_cls`, `L_con`, combined `L = 1.0*L_cls + 0.5*L_mask + 0.3*L_con`, the Table 4.8 label-leak protocol, cross-modal retrieval F1, recovery cosine, and the optional fixed-matrix reference equations; `gorca-content` ships only `mrr_at_k`, `precision_at_k`, `recall_at_k`, `ndcg_at_k`, `average_precision`, `diversity_at_k`, `one_nn_accuracy`, and `loss_mask`. `gorca-content` has no `channels.v1` table anywhere (`grep -rn channels.v1 crates tools tests` finds only ADR text). `explain.rs` exposes only `FusionExplain { mask, weights }` and `explain_space`; it has no top-k neighbours, thresholds, enrichment `inferred_mask`, rank lists or calibrated-params structs required by ADR §4.4. `backend_reference.py` emits only `eval_cases` for MRR/P/R/NDCG/AP. `content_export --include-eval` on a labelled fixture writes only `{"kind":"eval","schema":"gorca.content.v1","truncated":...,"nodes":...,"edges":...}` after the header, not a metrics object; none of its fields are metrics, and `gate_runner` only asserts `eval_lines == 1` and absence of canary text. `CB-1` and `CB-2` therefore pass without checking any missing requirement. Docs (`docs/status.md:197`, `docs/decisions.md:545`, `docs/user-guide/content-backend.md:252-260`) state that IR/loss/label-leak eval, a metrics line and `explain` top-k/ranks exist.

**Suggested fix:** Either implement the §3.9/§3.12 surface (including a fixed table for `channels.v1`, and a real text-free metrics object for `--include-eval`) with Rust/Python goldens and negative tests, or formally defer specific items in an ADR amendment, update the checklist/docs and make CB-1/CB-2 fail or explicitly record the deferral. Do not claim metrics from a counts-only line.

### M-2 (MUST-FIX) `browse.coverage_alternative` for `Uncovered` stalls on the Related index instead of starting the semantic-alt job

**Files/lines:** `crates/gorca-core/src/representation/commands.rs:639-678`, `crates/gorca-core/src/representation/semantic_alt.rs:181-260`, `crates/gorca-core/src/representation/mod.rs:2049-2089`.

**Concrete failure:** The command first calls `related_lookup` and returns early on every non-Ready state:
- `Pending` returns "semantic alternative not ready yet" without queueing any semantic-alt job;
- `Missing` queues only `RelatedBuild` and returns not-ready;
- `Failed` queues `RelatedBuild` again and returns "coverage unavailable";
- only after the Related index is `Ready` does it call `semantic_alt_lookup`/`semantic_alt_or_request`.

On a warm field with a cold Related index, one press starts an 800 ms related build and does not start the 250 ms semantic-alt job; after the build the user must press again to start the semantic-alt job and once more to jump. If the Related build fails, `StructuralRelated` is never offered even though the structural BFS only needs the field snapshot and `compute_semantic_alt(field, None, ...)` already supports `index: None`. This contradicts ADR §3.7 ("Cold behavior: if field is warm but the semantic-alt job is pending -> 'semantic alternative not ready yet' (warms alt, no late speech); next invocation jumps") and means the Uncovered fallback is dead until Related is warm/healthy.

**Suggested fix:** Queue `semantic_alt_or_request(..., index: ready_index, ...)` directly when the field is warm and the Related index is Missing/Pending/Failed/Disabled, passing `index: None` for the structural path (or a policy that immediately yields StructuralRelated and later upgrades to ContentSimilar when the index is ready); do not gate on `related_lookup` Ready. Add cold Missing, Pending, Failed-Related and related-disabled tests asserting one press warms alt and the next jumps.

### M-3 (MUST-FIX) Worker abort/revocation does not signal the detached blocking job's cancellation token

**Files/lines:** `crates/gorca-core/src/representation/worker.rs:266-300,315-367,377-389,428-449,763-794`, `crates/gorca-core/src/representation/mod.rs:1450-1500,2909-2967`.

**Concrete failure:** Each request branch creates a local `Arc<AtomicBool>` and passes a clone into `spawn_blocking`, but the supervisor's `Running` struct holds only the async `JoinHandle`. At `abort_at <= now` (line 788) or on a runtime token cancel (line 763) the supervisor calls `handle.abort()` and awaits/drops the future; it never sets the flag. The timeout branch in `run_worker_job_inner` sets `cancel.store(true)` only if that future was polled to the `tokio::time::timeout` error arm. If the executor is stalled or the task is aborted before polling that arm, the detached blocking closure keeps building with `cancel == false` (and may hold raw fields/source and CPU/memory) after the deadline or after `bump_epoch`/`drop_scope`/`drop_app` cleared caches. Revocation (`bump_epoch`, document/app/private-window drop) has no cancellation signal to the worker at all. This violates R3 deadline/fault behavior and "revocation cancels pending" (§5.3 / checklist 4.5), and the existing tests only cover the timer arm and direct `cancel` flags, not supervisor abort/revocation.

**Suggested fix:** Put the `Arc<AtomicBool>` in `Running`/the request handle, set it in both the `abort_at` and token-cancel paths, and cancel in-flight/pending work for the affected scope on revocation (or pass a generation/cancel token keyed by scope/epoch). Add a stalled-executor/revocation regression test that observes the blocking closure stopping.

### M-4 (MUST-FIX) `SemanticAltCache` never evicts Failed/Pending entries and can exceed the 16 MiB overlay budget

**Files/lines:** `crates/gorca-core/src/representation/mod.rs:1123-1139,1141-1160,2377-2442,2470-2522`.

**Concrete failure:** `evict_to_budget` considers only `SemanticAltState::Ready` victims and breaks when none exists. `expire_due`/`lookup` convert expired Pending entries to `Failed`, and Failed entries are never expired or removed (only `clear()`/`remove_scope()` removes them). Because keys include the full field key (revision/epoch/availability/context), node and content version, repeated distinct Uncovered queries or failed/timeout jobs accumulate entries in a long-lived scope. Once the cache is over `CONTENT_OVERLAY_BUDGET` (16 MiB) and all Ready entries are evicted, `bytes` remains over budget; the enforcement claim for the semantic-alt/query side cache is false, and the only reported status is "no public cache gauge" (CB-7 unmeasured). There is also a duplicate `if matches!(found, Ready)` block in `lookup` (around lines 1091-1100) that masks the tick logic, though not the main leak.

**Suggested fix:** Evict/expire Failed entries and stale Pending entries before Ready entries, enforce the budget over all states (e.g. reject or replace entries when full, or use a separate bounded cache with LRU/retention for failures), and expose a test-only/public logical-bytes gauge so CB-7 can measure it directly. Add a test inserting many failed/distinct semantic-alt entries under a tiny budget.

### M-5 (MUST-FIX) CB-3 privacy canary fixture does not exercise Code, Editable or Terminal exclusion; the gate passes on an ineffective canary

**Files/lines:** `crates/gorca-testkit/fixtures/content_backend/canary_fixture.json:37-42,59-65,74-79`, `tests/harness/content/gate_runner.py:463-482`, `crates/gorca-testkit/fixtures/content_backend/canary_fixture.json:1-81`, `crates/gorca-graph/src/privacy.rs:124-155,328-336`, `crates/gorca-graph/src/types.rs:164-183`, `crates/gorca-model/src/sem/states.rs:137-175`.

**Concrete failure:**
1. Node 4 (role 12 Code) has text `"CODE-CANARY-TEXT-6 fn main() { let secret = 1; }"`. The X-11 assignment rule matches `secret = ...` (`line_has_assignment`), so the graph snapshot marks the node redacted before the Code view policy runs. The observed `exports/canary.jsonl` (`gates-.../exports/canary.jsonl`) confirms index 3 is `redacted: true, view_mask: 0`; the Code-role exclusion is not tested by this fixture.
2. Node 7 (Editable) uses `"sem_flags": 4096`. `SemFlags::EDITABLE` is `1 << 8 = 256`; `4096` is `ATOMIC_PRESENTATION` and is not packed into `NodeFeatures::flags` bit 12 by `pack_flags`. Observed index 6 therefore has `redacted: false, view_mask: 7`, i.e. its text is encoded as if it were not editable.
3. Node 9 (Terminal) uses role `49` (StaticText), not role `78` (`SemRole::Terminal`). Observed index 8 has `view_mask: 7`; the terminal exclusion (`node_explicit_redacted` / candidate `terminal`) is not exercised.
4. The canary check only scans raw output text for canary tokens and checks file mode/no created files/sockets; it does not assert that the editable/terminal/secret/password nodes have zero view masks or that no key/vector entry exists (`repr_keys_blocked`).

The features unit test `policy_exclusions_run_before_any_key_or_hash_for_all_views` covers the policy function directly, but the mandatory CB-3 integration evidence (export/worker path, fixture, gate) is not testing those classes, and the latest evidence therefore cannot be cited as proof for them.

**Suggested fix:** Correct the fixture (change the Code canary text to avoid X-11 trigger words while retaining symbols, set `"sem_flags": 256` for EDITABLE, set role `78` for Terminal) and add explicit per-node assertions in `gate_runner.py` (expected redacted/zero-mask nodes, absent vector entries/counters). Re-run CB-3 and preserve the old evidence.

### M-6 (MUST-FIX) CB-5/CB-6 evidence overstates what was measured and the runner accepts missing old measurements

**Files/lines:** `crates/gorca-core/tests/related_quality.rs:112-137`, `tests/harness/content/gate_runner.py:776-790,1137-1160,1195-1245,1247-1260`, `crates/gorca-testkit/tests/content_gates.rs:491,580-618`, `docs/config-reference.md:592-593`.

**Concrete failure:**
- CB-5 "existing corpus no regression vs v1" runs `cargo test -p gorca-core --test related_quality`, whose `hashed_text_encoder_passes_the_related_quality_gate` compares the old 0.6 HashedText encoder to lexical vectors; it never runs Related v2 (`rank_related_v2` / content index) on the 60-query corpus. The measured 0.9477/0.6267 are the old encoder's numbers, not a Related-v2 validation.
- The multimodal fixture records direct view cosines and fused/related_v2 +/- enrichment, but does not record the checklist 3.4 required ablations (v1 RRF, fused only, + per-view, + graph proximity). Its `strict_gain` is `sum(delta_mrr) > 0 || sum(delta_p5) > 0`, not a mean/CI check; the text-rich assertion checks only fused+enrichment P5 against direct text P5 (`content_gates.rs:576-580`), not MRR or the base fused model.
- CB-6 sets `old_scan_ok = None` when the old R6 perf log is absent and accepts `old_scan_ok in (True, None)` even in non-quick mode (lines 1204-1230); `old_reader_occupancy` is recorded but never asserted. The runner itself reports key->speech A/B as unmeasured and no perf-engineer report exists in `docs/reports/2026-12-23-*` to supply the required p99/delta gate (CB-6 target: key->speech p99 <15 ms, Delta p99 <=0.2 target / <=0.5 ceiling). CB-7's direct overlay measurement and CB-8's full GTK daemon/byte-equal off transcript are also missing/disclosed partial; the off transcript has only `["image","review on","preview disabled"]`.
- `docs/config-reference.md:592-593` says CB-5/CB-4 are "recorded in the content-backend checklist", but all checklist result cells are blank and no calibration report is archived.

**Suggested fix:** Add a Related-v2 existing-corpus test and the required ablation rows (with paired-delta mean/CI and text-rich base fused checks); require the old R6 scan/occupancy markers in non-quick runs and assert occupancy; obtain and archive a labelled-host key->speech A/B/perf report (or formally record an accepted deferral in the checklist/ADR); fill in checklist results and archive the calibration report before claiming CB-5/CB-4. Keep CB-6/CB-7 `PARTIAL` in release notes until closed.

### M-7 (MUST-FIX) Code view is built from name/description even when code text is empty or editable

**Files/lines:** `crates/gorca-features/src/privacy.rs:274-308`, `crates/gorca-features/src/views_tests.rs:524-581`, ADR-0037 §3.2 (`docs/adr/0037-content-backend-070.md:350-355`), `docs/config-reference.md:584-586`.

**Concrete failure:** `code_view` requires role 12/39 and non-editable ancestor, then pushes `c.name` and `c.desc` unconditionally and pushes `c.code` only when `!c.editable`; any non-empty name/description yields a Code view even when `code` is `None`/empty. The test `editable_and_empty_text_keep_layout_but_drop_text_canary` asserts a Code key equal to `"Field label"` for an editable role-12 candidate with code `"hunter2-code-canary"`, and the same for an empty-code label case. ADR §3.2 says the Code view is only from eligible Code/Math text and explicitly "Empty code text -> no Code view"; docs say Code vectors cover only eligible Code/Math text. A Math node (`role 39`) with only an accessible label, or an editable Code/Math field, gets a Code vector that affects masks, fusion, calibrated thresholds and Related v2 ranking; this is not what CB-1/CB-5 goldens describe.

**Suggested fix:** Build the Code view only from non-empty `code` after policy/X-11/editable exclusion (name/description should not create a Code view), update `views_tests.rs` and any affected goldens/calibration; if label-derived Code vectors are intentionally desired, amend ADR §3.2, docs and CB goldens explicitly first.

## Should-fix findings (not blocking the numerical core, but fix before 0.7.0 sign-off)

### S-1 (SHOULD-FIX) `thiserror` is outside the documented rule-15 allowlist

**Files/lines:** `xtask/src/deps.rs:116-131` (`("gorca-content", &["gorca-vector", "smallvec", "thiserror"])`), `crates/gorca-content/Cargo.toml:10-13`, `docs/adr/0037-content-backend-070.md:1025`, `docs/plan/checklists/content-backend.md:147`.

ADR §5.1/checklist 8.4 say `gorca-content` may depend only on `gorca-vector` and `smallvec`; `thiserror` and dev-dependency `serde_json` are present. `xtask deps` passes only because the allowlist was widened in code without updating the spec/checklist. Decide: amend ADR/checklist to allow `thiserror` (and note dev-only `serde_json` is exempt) or remove `thiserror`/dev dependency; keep the rule and docs consistent.

### S-2 (SHOULD-FIX) Calibration tie-break differs between Rust and Python reference

**Files/lines:** `crates/gorca-content/src/similarity.rs:721-728` (max key includes `edge_precision_milli` before `tau_q16`/`edges`), `tools/research/representation/backend_reference.py:601-609` (key omits precision).

Frozen goldens do not hit a tie, but any new fixture where F1 ties and precision differs can choose different `(tau_q16,kmax)` in Rust and Python, breaking the claimed reference parity. Make the key identical (or document and test the divergence) and add a tie-case golden.

### S-3 (SHOULD-FIX) `content-export --out` only sets mode 0600 on file creation

**Files/lines:** `crates/gorca-daemon/src/content_export.rs:412-422`.

`OpenOptions::mode(0o600)` is used only when creating a file; an existing world-readable path (e.g. pre-created 0644) keeps its old permissions after truncate. ADR §4.4/checklist 2.4 require `--out` mode 600. Call `set_permissions(0o600)` on the opened handle/path (and consider symlink-safe opening) and add a pre-existing-file mode test.

### S-4 (SHOULD-FIX) Related-cache Building reservation is the full 96 MiB and evicts every warm Ready index

**Files/lines:** `crates/gorca-core/src/representation/mod.rs:2148-2167,961-982`.

Every `RelatedBuild` inserts `Building` with `reserved_bytes = related_store_budget` (full 96 MiB), then `evict_to_budget(RELATED_CACHE_BUDGET, None)` evicts all Ready indices (they are the only victims). Concurrent/pending builds for different scopes each reserve 96 MiB while none is Ready, so `bytes` can exceed the logical cap (e.g. two Building entries = 192 MiB accounted) and a single new build thrashes unrelated warm indices. Reserve the index's actual/estimated size or cap total reservations; add a two-scope pending-build accounting test.

### S-5 (SHOULD-FIX) `RawFields` and `Candidate` derived `Debug` expose raw text

**Files/lines:** `crates/gorca-core/src/representation/vectors.rs:25-36` (RawFields), `crates/gorca-features/src/privacy.rs:80-112` (Candidate), `crates/gorca-daemon/src/content_export.rs:217-238`.

No current logging path formats these values, and CB-3's log scan is clean, but a future `tracing::debug!(?raw)` or panic message would print secrets/raw text. Implement redacted `Debug` (or avoid `Debug`) for `RawFields`/`Candidate` as defense in depth, matching earlier secret-type precedent.

### S-6 (SHOULD-FIX) Docs/checklist status and stale numbers disagree with the tree and evidence

**Files/lines:** `docs/adr/0037-content-backend-070.md:1403-1407` (As-built notes "None yet — Proposed"), `docs/decisions.md:545` (claims IR/loss/label-leak eval; says semantic_alternative reserved despite 0.7c implementation), `docs/status.md:197`, `docs/user-guide/content-backend.md:223-224,252-260,283` (claims metrics line, explain top-k/ranks, 16 MiB cap), `docs/config-reference.md:584-593` (stale 0.6 cold 65.7 ms / 935-1556 ms and 124.5 MiB numbers in the 0.7 section; says CB-4/CB-5 recorded), `docs/plan/checklists/content-backend.md:3-20,147` (result cells blank; allowlist false).

Update after fixes: record actual CB-4/CB-5/calibration/perf report paths, mark CB-6/CB-7 partial conditions and missing measurements honestly, fill checklist result cells, reconcile the `semantic_alternative` "reserved" wording, and fix ADR §13 as-built notes.

### S-7 (SHOULD-FIX) CB-8 evidence scope is narrower than the checklist

**Files/lines:** `crates/gorca-testkit/tests/content_core.rs` (private-session test uses real Core + real AccessKit connector over an in-process channel), `tests/harness/content/gate_runner.py:1496-1502`, `docs/plan/checklists/content-backend.md:132-145`.

The checklist 8.1 asks for a private headless GTK3/GTK4 and web/Python fixture session with transcripts/braille; the evidence's manual check admits `full_private_gtk_daemon` is partial and the off transcript is only three lines, not a full byte-equal 0.6 transcript. Either add the GTK3/GTK4 private-session run and full off transcript or explicitly record the narrower harness as an accepted condition before release.

### S-8 (SHOULD-FIX) Missing regression tests for the defects above

Add tests for: semantic-alt cold `Missing`/`Failed Related` path and one-press warm behavior; shared cancellation during supervisor abort/revocation; semantic-alt cache failure/eviction budget; pre-existing `--out` mode; corrected canary fixture per-node zero masks; Related-v2 existing corpus and ablation rows; calibration tie parity. Current tests pass (`gorca-content` 23, `gorca-features` 20) but do not cover these failure modes.

## Verified without finding (positive checks)

- **Math core (R-1 / ADR-0037 §3.3-§3.7):** explicit-mask `fusion.v1` uniform priors `[1000;5]`, empty mask -> `None`, no finite shift, `cos_q16` round-half-up, frozen `similarity.v2` rows (text `19661`; struct/layout/code/fusion `58982`; `kmax=16`; directed), mask ceiling/effective tau arithmetic including cross-mask goldens (`4v3 51080`, `4v2 41707`, `4v1 29491`, `3v2 48159`, `3v1 34053`, `1v1 58982`), closed-form enrichment with `inferred_mask`, Related v2 weights `[1000,500,300,300,300,250] / 1000`, `K=60`, degraded-query ranking, and `semantic_alt.v1` Uncovered-only content/structural ordering all match the ADR/Python reference and existing goldens.
- **Proposition A:** `gorca-content` has no dependency on `gorca-represent`/`gorca-graph`/connectors and only `related.rs`, `semantic_alt.rs`, `mod.rs` and `content_export.rs` use it; no writes to field/psi/status/`field.v1`. `xtask deps` in evidence passes (56 crates, 338 packages; strings 1285/268; legacy clean).
- **Privacy runtime (except M-5 evidence hole):** Layout tokenization is text-free; graph snapshot X-11 streaming marks secret/prompt lines and sensitive apps redacted (confirmed in `exports/canary.jsonl` and `sensitive.jsonl`); core per-field X-11 and secret/password/editable/terminal/sensitive filters are wired; cache clearing on epoch bump/drop scope/app/doc is present (cancellation gap is M-3). No raw text in current export/explain/log paths; session key is redacted in Debug.
- **Runtime/latency evidence (latest release run):** fused lazy scan p99 10k `1.870 ms` / 100k `12.703 ms`; semantic-alt 10k `1.408 ms`; cold content build p95 2k `85.863 ms` / 10k `396.216 ms`, 0 failures; warm content query p99 2k `3.345 ms` / 10k `16.025 ms`; `runtime_graph_edges_expected_zero = 0`; RSS/VmHWM `48456 KiB`. CB-7 store cap test: budget `2,097,152 B`, bytes `2,097,152 B`, entries `3640`, partial at node `1213`, within cap true; default `100,663,296 B`. These are valid measurements for the stated synthetic fixtures, but CB-6 still lacks key->speech and CB-7 lacks overlay/soak.
- **Schema/bind/i18n:** schema 10->11 stamp-only migration preserves comments/unknowns and defaults both new keys false; safe-off forces all effective flags off; dependency warnings and safe-mode log verified by config tests; `validate_bind_target` + daemon `ControlRefusal` checks command/context before config edit, with localized en/ru diagnostics and `focus` guide example; en/ru catalogs align.

## Open questions / conditions

1. Were loss/label-leak/channels/explain intentionally deferred from 0.7.0? If so, where is the owner/orchestrator-approved ADR amendment and checklist update? As written, docs claim they ship and CB-1/CB-2 pass silently.
2. Is label/description-derived Code vector intentional? If yes, ADR §3.2 and CB goldens must be amended; if no, M-7 changes content masks/goldens and needs recalibration checks.
3. Where is the key->speech A/B perf report and the archived CB-4 calibration report? Neither is in `docs/reports/2026-12-23-*`; CB-6/CB-7 must remain `PARTIAL` until they exist.
4. CB-5 "existing corpus no regression vs v1" is currently the old 0.6 text-encoder test, not Related v2; a Related-v2 corpus run is needed before closing CB-5.

## Re-check after must-fix round (2026-12-23, second pass)

Scope: targeted static read + targeted tests of the seven must-fix findings and the listed should-fixes; doc sync by tech-writer not re-reviewed in full. Final evidence inspected: `docs/reports/2026-12-23-test-engineer-block070-results/gates-20261223T100330Z-u3BRYc/gates-result.json` (release, powersave, loadavg 2.407/2.862/3.188, head `e75a05dd`, overall PARTIAL: CB-1..CB-6 and CB-8..CB-10 PASS; CB-7 PARTIAL; CB-2 export bytes `2,565` deterministic; CB-6 fused p99 10k `1.886` / 100k `13.276` ms, semantic-alt `1.290` ms, warm content 10k `15.083` ms, cold p95 `86.4`/`403.6` ms, v1 scan `0.854`/`7.003` ms, key→speech delta `0.027` ms). Reviewer commands: `cargo test --release -p gorca-content -p gorca-features --quiet` -> 30 + 21 passed; targeted `gorca-core` lib tests for supervisor abort/token cancel, revocation cancellation, Related reservation, semantic-alt cache eviction/gauge -> 4 passed; `uncovered_semantic_alternative_cold_related` tests -> 4 passed.

| MF | Verdict | Verified change / residual |
|---|---|---|
| M-1 | FIXED | `crates/gorca-content/src/eval.rs:161-520` now implements cross-modal F1, recovery cosine, `loss_cls`, `loss_con`, combined weights and Table 4.8 `label_leak_diagnostic`; `channels.rs:9-126` has `channels.v1`; `explain.rs:42-226` has thresholds, kNN, enrichment and ranking/rank-list diagnostics; `content_export.rs:240-340,665-690` writes a text-free metrics object (`eval-1.jsonl`/`eval-2.jsonl` identical, 3,394 B); Python mirrors the functions and tests 30 pass. |
| M-2 | FIXED | `crates/gorca-core/src/representation/commands.rs:639-695` now treats Missing/Pending/Failed/Disabled Related as `(None, None)` and queues `semantic_alt_or_request` directly; four cold-related tests pass. |
| M-3 | FIXED | `crates/gorca-core/src/representation/worker.rs:248-266,807-845,904-1005` shares the cancel `Arc` with detached blocking jobs and revocation notifications; `mod.rs:3043-3180` registers/checks/cancels active jobs on `bump_epoch`/`drop_scope`/`drop_app`; targeted abort/revocation tests pass. Residual non-blocking note: `run_worker_supervised` shutdown token branch aborts the child without calling `cancel_active_all`, but process shutdown and privacy revocation are distinct paths. |
| M-4 | FIXED | `crates/gorca-core/src/representation/mod.rs:1051-1165` adds 30 s Failed retention/expiry and all-state ranked eviction; `semantic_alt_cache_bytes`/`semantic_alt_cache_entries` public gauges at `:2557-2567`; eviction test passes; final CB-7 overlay measurement 168 B/1 entry within 16 MiB. |
| M-5 | FIXED | `canary_fixture.json` now has 13 nodes with valid Code, editable (`sem_flags: 256`), editable Code, editable child, terminal (`role: 78`), password, secret, Code-X-11 and prompt-X-11 cases; `sensitive_fixture.json` has 5 nodes; `gate_runner.py:380-520,626-699` asserts per-node role/redacted/mask and 14/14 negative controls; final evidence `canary_and_sensitive.pass=true`, negative controls all detected (5 redacted/zero-mask canary nodes, 5/5 sensitive). |
| M-6 | FIXED | `crates/gorca-testkit/tests/content_gates.rs:825-945` runs `rank_related_v2` on the 60-query corpus (MRR@10 `0.9477` / P@5 `0.6267`, en `0.9833/0.6800`, ru `0.9120/0.5733`); multimodal ablations include v1 RRF/per-view/enrichment/graph and mean CI lower-bound `strict_gain` (`:504-506`), text-rich base-fused/MRR/P5 checks (`:760-800`); `gate_runner.py:1513-1555` requires old scan/occupancy/hot-path markers in non-quick runs; final key→speech measured Δp99 `0.027 ms` (pass). Residual disclosure: key→speech is the 0.6 Reader A/B under v1 Related background builds, not v2 content-worker load; old checklist/config-ref/ADR cite `gates-20261223T095122Z-KlkkNM` rather than final `100330Z`. |
| M-7 | FIXED | `crates/gorca-features/src/privacy.rs:311-331` builds Code only from non-empty non-editable `code` and excludes editable/editable-ancestor nodes; `views_tests.rs:524-580` updated (empty/label code gives no Code view, code text only); features 21 tests pass. |

Should-fix verification: `thiserror` removed from `crates/gorca-content/Cargo.toml` and `xtask/src/deps.rs:119` now allows only `gorca-vector`/`smallvec`; calibration tie-break includes precision in both `similarity.rs:721-728` and `backend_reference.py:609-618` with golden; `content_export.rs:696-724` refuses symlinks and sets 0600 on opened files (test at `:864-900`); Related cache reservations capped by headroom (`mod.rs:2243-2275`, test passes); `RawFields`/`Candidate` manual redacted `Debug` (`vectors.rs:37-45`, `privacy.rs:124-145`). No residual blocking code defect found in the seven MF items.

Residual acceptance conditions (non-blocking for the seven code findings): CB-7 remains PARTIAL (flag-off zero-allocation profiler and repeated rebuild soak unmeasured); CB-8 full GTK3/GTK4 daemon transcript remains partial; key→speech under v2 content-worker load is not separately measured; docs/checklist should point to final `gates-20261223T100330Z-u3BRYc` before release signing. Minor evidence weakness: CB-5 `code` ablation row reports 0.0 because the synthetic fixture repeats the same code key per cluster and duplicate-key exclusion removes the only code peer; not asserted by CB-5 thresholds.
