# Reviewer report — Block 0.6.0 (math and immersive representation research preview)

- Date: 2026-12-22
- Scope: uncommitted working tree on `main` (HEAD `20331c54`) for release 0.6.0:
  `gorca-represent`, `gorca-vector`, `gorca-features`, `tools/research/representation`,
  `gorca-core/src/representation/**`, coverage/related chooser sources, `JumpTo`, commands/keys,
  `gorca-config` schema 10, `gorca-daemon` field export/startup, i18n catalogs, docs.
- Spec: `docs/adr/0036-math-representation-preview.md` plus the architect and math-researcher
  reports of 2026-12-22.
- No code was modified; no commit was made. Docs are being edited concurrently by tech-writer;
  only code and the listed doc claims were reviewed.

## Verdict

**FAIL / BLOCK for release 0.6.0.** Three code defects are release-blocking (privacy fail-open
for X-5 document scopes, R-7 deadline/worker-restart/cache-wedge missing, R2 uncovered
alternative impossible under the literal ψ rule), and the ADR 0.6b/0.6c/0.6d release-gate
evidence (R-4/R-5/R-7/R-9/R-10 benches, private-session test, canary/quality reports) is absent.
The core field math, exact optimiser, deterministic export, schema 10 migration, i18n parity and
xtask gates otherwise verify cleanly, and all targeted tests pass.

## Must-fix (ranked)

### MF-1 — X-5 sensitive-app Document scopes fail open in the representation worker

**Severity: must-fix (privacy, correctness).**

Locations:
- `crates/gorca-core/src/representation/worker.rs:72-75` — Document branches call
  `graph_snapshot_for_with_ids(*doc, GraphMeta::default(), ...)`.
- `crates/gorca-core/src/review/graph.rs:199-205` — the working contrast: the Reader's document
  snapshot passes `dir.handle(h.app).map(|m| m.graph_meta()).unwrap_or_default()`.
- `crates/gorca-core/src/representation/commands.rs:108-113,151-157` — Document
  `ScopeSource::Document` is created without any app metadata.
- `crates/gorca-core/src/representation/vectors.rs:122-123,202-203` — `RawFields` sets
  `sensitive_app: false` and `system_prompt: false` unconditionally; the policy checks at
  `crates/gorca-features/src/privacy.rs:261` (and the system-prompt check) are therefore
  unreachable from the live adapter.
- `crates/gorca-doc/src/web/graph.rs:279-295,685-689` — `DocProvider::privacy()` reads
  `self.meta.app_sensitive` from the passed `GraphMeta`; the X-5 test shows the meta alone
  redacts the whole document when node marks are absent.
- Test gap: `crates/gorca-core/src/commands/tests/preview.rs:908-935` uses
  `related_setup_with` (mirror `Surface` scope with `handle.graph_meta()`), never a Document.
- `crates/gorca-core/src/doc_registry.rs:629-635`, `crates/gorca-core/src/commands/handlers.rs:1478-1485`,
  `crates/gorca-core/src/app_actor.rs:429-448`, `crates/gorca-core/src/runtime.rs:1489-1505` —
  X-5 notifications: config load and `HubMsg::Appeared` notify open docs; the app actor latch
  set by the fetch dispatcher marks the mirror and graph meta but sends no `DocCtl::SensitiveChanged`
  to open documents.

Failure scenario:
1. A browser/WebDoc application becomes X-5 sensitive through the app-actor/fetch latch
   (`runtime.rs:1503` sets the shared `AppHandle.sensitive` latch; `AppActor::mark_sensitive`
   sets mirror `GraphMeta.app_sensitive = true` and force-secrets mirror records). No
   `DocCtl::SensitiveChanged` is sent to the already-open document; `DocActor` only re-checks
   in `flush()` on its next batch/control message, so the `WebDoc` nodes can remain unmarked
   (no `SemFlags::SECRET`) indefinitely while the page is idle.
2. In that window, `info.coverage` / `browse.coverage_list` / `browse.related` build a
   `ScopeSource::Document`. `worker.rs:74` supplies `GraphMeta::default()`: `app_sensitive` is
   false, the graph does not redact (`node_redacted_stream` sees neither `privacy.app_sensitive`
   nor per-node `secret`), and `related.rs:469-500` proceeds to `raw_doc_node`.
3. `raw_doc_node` (`vectors.rs:90-127`) finds no secret/fusion mark, filters each field with a
   fresh X-11 state, and returns the raw document text. `DefaultPrivacyPolicy` sees
   `sensitive_app: false` (`vectors.rs:230`, because `RawFields.sensitive_app` is hard-coded
   false), so the text is hashed into `ContentKey`s and `HashNgramV1` vectors, stored in the RAM
   `FeatureStore`, and used in Related rankings. A document-scope field also records the node
   as `Covered`/`Uncovered` instead of `Redacted`.
4. Independently of the latch window, `GraphMeta::default()` loses the real `app` and `toolkit`:
   `NodeFeatures.app_class` is derived from the default app (`gorca-graph/src/build.rs:156-160,342-345`),
   so Document structure tokens (`crates/gorca-features/src/privacy.rs:191-197`) and field
   metadata differ from the Surface/graph snapshot for the same app, breaking determinism and
   cross-scope consistency. The document X-5 test in `gorca-doc/src/web/graph.rs:685-689` proves
   the meta is the redaction switch being bypassed.

Suggested fix:
- Carry the real `GraphMeta` with `ScopeSource::Document` (the Reader has `h.app` and
  `self.dir.handle(h.app).graph_meta()` exactly as `review/graph.rs:199-205` does) and use it in
  `build_graph_from_source` and `build_related_index_with_budget`; never pass
  `GraphMeta::default()` for a live scope.
- When the app-actor latch flips, notify open docs and drop/bump the representation epoch (see
  SF-5); do not rely on the next document flush.
- Populate `RawFields.sensitive_app` (and `system_prompt` when a source exists) from the scope
  metadata so the policy is fail-closed independently of graph redaction; remove the hard-coded
  `false`s.
- Add a Document-scope X-5 canary test in `related_tests`/`preview.rs` covering both
  `GraphMeta::app_sensitive = true` with unmarked nodes and the live latch → `browse.related`
  must expose no keys/vectors and no text-derived ranking.

### MF-2 — R-7 deadlines, cancellation and worker restart are not implemented; a scope can wedge in `Building` forever

**Severity: must-fix (liveness, R-7, R-5).**

Locations:
- `crates/gorca-core/src/representation/mod.rs:194-199` — `ReprRequest` has `job/key/source/kind`,
  no absolute deadline.
- `crates/gorca-core/src/representation/worker.rs:160-171,193-204` — the timeout is created
  when a job starts executing (`runtime.deadline()`), not when the request was enqueued; queued
  work behind earlier 250/800 ms jobs therefore exceeds its deadline before the clock starts.
- `crates/gorca-core/src/representation/mod.rs:321-324,1175` — `FieldState::Building { started }`
  is written but never read (only occurrences are the declaration and construction).
- `crates/gorca-core/src/representation/mod.rs:420,436,1089-1195` — `peek`/`lookup` return
  `Pending` for any `Building`, and `lookup_or_request` returns `Pending` before checking
  `started` or the channel; there is no Reader-side timeout, failure transition or retry.
- `crates/gorca-core/src/representation/mod.rs:276,652-668,1380-1403` — `RelatedState::Building`
  has no timestamp; related build/query lookups likewise return `Pending` forever.
- `crates/gorca-core/src/representation/worker.rs:492-500` — `replies.try_send(...)` drops a
  completed reply when the background channel is full; it only increments `field_failures` and
  leaves the cache entry in `Building`.
- `crates/gorca-core/src/representation/worker.rs:399-503` — one worker task, no supervisor or
  restart; `crates/gorca-core/src/runtime.rs:828-839` spawns it once. If it is SIGSTOPped,
  killed, or exits from a panic outside `catch_unwind`, nothing restarts it or fails in-flight
  entries.
- `crates/gorca-core/src/representation/worker.rs:194-231` / `crates/gorca-represent/src/field.rs:616-620`
  / `crates/gorca-core/src/representation/related.rs:360-470` — when `tokio::time::timeout`
  fires, the `spawn_blocking` task is not cancelled (dropping a `JoinHandle` does not stop it);
  the alternative precompute and the related adjacency/parent loops have no cancellation checks,
  so timed-out builds keep consuming CPU and can accumulate.

Failure scenario (explicit R-7 case):
- With a scope build in flight, the worker task is SIGSTOPped or killed (or the background
  channel fills and `try_send` drops the reply). `FieldCache`/`RelatedCache` stay in `Building`.
  Every subsequent `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative` and
  `browse.related` for that key returns `Pending` → "coverage not ready yet"/"related not ready"
  or a permanently pending chooser, with no boundary after 250/800 ms and no retry; the only
  recovery is a different cache key (revision/availability/epoch change) or process restart.
  This violates ADR §5.3 ("Every request has an absolute deadline ... results after deadline
  are dropped; on timeout the caller gets a boundary sentence", "worker restarted") and R-7
  ("100% preview requests resolve/fail by deadline +5 ms with worker SIGSTOPped/10× slowed/
  killed ... worker restart").
- A hung queued job also delays every other scope behind the single worker; a new request can
  sit in the channel behind two 800 ms jobs, so even a healthy worker violates deadline +5 ms.
- The existing deadline tests (`representation/tests.rs`, `related_tests.rs`) only call the
  worker with an artificially zero deadline; they never exercise a SIGSTOPped/dead worker or a
  lost reply.

Suggested fix:
- Put an absolute deadline in `ReprRequest` (computed at enqueue) and enforce a Reader-side
  transition: any `Building`/query entry past deadline+5 ms becomes `Failed(Timeout)`, drops
  in-flight job state, answers a boundary, and allows the next explicit command to retry. Do
  the same for `RelatedState::Building` and query state; keep `Building` timestamps and remove
  the dead field.
- Never silently drop a reply: await the background send with a short bound, or on
  `try_send` failure mark the matching entry failed in shared state (or notify the Reader);
  add a test that fills/forces the channel and proves the cache recovers.
- Add a worker supervisor/restart path (detect task exit/panic, recreate the worker and fail
  in-flight entries), and pass cancellation checks into `precompute` and the related build's
  pre-encoding loops; measure R-7 with a SIGSTOPped/killed worker and a slow worker.
- Add Reader-side tests for a stuck `Building`, a dropped reply, worker death and queued-job
  deadline overshoot.

### MF-3 — R2 has no alternative for `Uncovered` nodes under the literal ψ rule; ADR and implementation contradict

**Severity: must-fix (spec/feature; architect decision required).**

Locations:
- `docs/adr/0036-math-representation-preview.md:366-374` — "For every node `u` with status
  `Partial` or `Uncovered`, the field build precomputes a best path of ≤ 2 hops to a `Covered`
  target ... edges with `ψ > 0` only".
- `docs/adr/0036-math-representation-preview.md:276-279` — `c(v) = φ(v, M_cur)` for
  `Covered/Partial/Uncovered`; `ψ(e) = round_half_up(min(c_i,c_j)·w/1000)`; `Uncovered` has
  `φ = 0`, so every incident edge has `ψ = 0`.
- `crates/gorca-represent/src/alternative.rs:140-163,187-200` — precompute ignores edges with
  `ψ == 0`; `crates/gorca-represent/src/tests.rs:1209-1225` freezes
  `alternatives_uncovered_has_no_psi_positive_edge_and_same_node_guard` asserting
  `field.alternative(0) == None` for an Uncovered node.
- `docs/status.md:250-251` lists "under the literal `psi > 0` rule an uncovered node has no
  precomputed covered alternative" as an open point; ADR §3.6/§4.1 and the command help still
  promise an alternative for `Partial/Uncovered` current nodes
  (`crates/gorca-core/src/representation/commands.rs:463-491`).

Failure scenario:
- The primary R2 case (`info.coverage` ×2 and `browse.coverage_alternative` on an Uncovered
  image/figure/paragraph) always answers "no covered alternative", even with a Covered
  `DescribedBy`/`LabelledBy`/`Caption` neighbour one hop away. The R1 chooser lists `Uncovered`
  first; the feature it exists to serve is unreachable. The frozen test makes the defect look
  intended and would fail any correct math change until updated.

Suggested fix: choose and record one resolution:
- (a) Math change: give `Uncovered` a nonzero endpoint coverage for ψ (e.g., a documented floor
  or a separate transparent/nearest-target rule), update `math`/tables/ADR §3.3, regenerate the
  Python vectors and `tests/vectors.json`, adjust the frozen test and goldens; or
- (b) Spec change: amend ADR §3.6/§4.1 and the user-facing command descriptions to state that
  only `Partial` nodes have alternatives (and say why), update `docs/status.md` to closed, and
  add a test asserting the `Uncovered` boundary wording. Either way align ADR, tests, docs and
  the release notes; do not release the present contradiction.

### MF-4 — Release-gate evidence and benches for 0.6 are absent (R-4/R-5/R-7/R-9/R-10)

**Severity: must-fix for release (gate, non-code).**

Locations:
- `docs/adr/0036-math-representation-preview.md:948-950,997-1003` — 0.6b/0.6c require R-4..R-9
  measured numbers (overlay build, chooser/command latency, exact scan, cold 2k, encode,
  quality) and 0.6d requires evidence reports (perf/canary/private-session/quality) with
  host/load/governor.
- `docs/status.md:287` lists "Open: review, evidence reports, live field-export scope, R2
  uncovered-alternative `psi > 0` point, release".
- `docs/reports/` contains no 0.6 representation perf/canary/private-session/quality report as
  of this review; `crates/gorca-bench/src/bin` has no representation/vector/field/related bench
  (only the pre-existing bins); `crates/gorca-core/tests/related_quality.rs` is the only new
  integration test and it runs the synthetic corpus in-process.
- No private-session e2e test exercises categories/filter/paging/Enter JumpTo + spoken
  destination and checks that mode/speech/braille settings do not change (R-10); the existing
  tests are unit/fixture tests (`commands/tests/preview.rs`).

Failure scenario: the release claims R-4..R-10 pass (docs/status, config-reference) without
measured numbers or a private-session transcript; reviewers/owners cannot verify latency,
memory, fault-deadline or chooser behaviour. This is a release blocker under the ADR's own
slice gates.

Suggested fix: run the benchmarks (overlay 10k/100k, exact scan 10k/100k, warm query, cold 2k,
encode, chooser open→page, command p99), the canary/private-session test on a private headless
display/bus, and store the reports under `docs/reports/` with host/load/governor; record the
actual numbers in `docs/status.md` and the release notes.

## Should-fix (ranked)

1. **SF-1 `browse.coverage_alternative` drops the relation word.**
   `crates/gorca-core/src/representation/commands.rs:481` destructures `(target, _kind)` and
   only jumps + `speak_jump_destination`; ADR §3.6 "Alternative speech"
   (`docs/adr/0036-math-representation-preview.md:394-397`) requires the alternative line to
   name the relation kind, and `info.coverage` ×2 uses `alternative_contents`/`relation_title`
   (`coverage.rs:84-95`). Scenario: pressing the alternative command speaks only the target
   name/role, so a blind user cannot tell whether it is a description, label or caption. Fix:
   announce `CoverageAlternativeFound` (or include relation in the jump speech) before/with
   `speak_jump_destination`, using the same `relation_title`; add a spoken-text assertion.

2. **SF-2 `info.coverage` node total includes Redacted and ExcludedStructural.**
   `crates/gorca-core/src/representation/commands.rs:297` passes `summary.total_count()`; that
   sums all six statuses (`crates/gorca-represent/src/field.rs:208-215`), while the spoken
   breakdown (`commands.rs:298-302`) lists only covered/partial/uncovered/unknown. ADR §3.4
   (`docs/adr/0036-math-representation-preview.md:297,306-308`) says redacted nodes are excluded
   from counts and never spoken as a gap, and `info.coverage` speaks "counted content nodes".
   Scenario: a document with 40 text nodes and 60 structural containers says "100 nodes, 40
   covered, 0 partial, ..." (breakdown sums to 40); redacted nodes inflate the number and
   reveal their presence. Fix: use a clearly defined content count (e.g., Covered+Partial+
   Uncovered+Unknown, or scored+unknown) and exclude Redacted/ExcludedStructural; state which
   in the message/docs and test.

3. **SF-3 `FeatureStore` posting/eviction paths are quadratic.**
   `crates/gorca-features/src/store.rs:143-146` (`has_other_encoder` scans all entries),
   `:281-283` (`entries.keys().any` per posting), `:307-312` (`list.push` then `sort_unstable`
   on every insert instead of inserting at the binary-search position), and `:165-184`
   (`make_room` scans all entries for the LRU victim per eviction). A 50k-node related build
   adds ~2 postings per node; with unique text keys that is ~10^9 key comparisons plus sorting,
   likely exceeding the 800 ms RelatedBuild deadline (R-9 cold 2k ≤ 400 ms is only the small
   case). Fix: maintain a key→encoder bitmask/set (or use `entries.contains_key`), insert at
   `Err(pos)`, and use an LRU index ordered by `(tick, key)`; add a 50k-node build benchmark.

4. **SF-4 Related RAM accounting undercounts the 96 MiB cap and allows a ~2× rebuild peak.**
   `crates/gorca-core/src/representation/mod.rs:677-688` ignores `RelatedState::Building` in
   `recompute_bytes`; `related.rs:110-112` makes `RelatedIndex::bytes()` equal only
   `store.bytes()`; the cache evicts only after a reply (`mod.rs:1490-1495`). While a warm
   96 MiB Ready index exists, rebuilding that scope allocates another store up to 96 MiB before
   the reply evicts one, and side tables (`targets`, `nodes`, `text_keys`, `struct_keys`,
   `text_slots`/`struct_slots`, `proximity`, `ExactF32` maps, though `ExactF32` shares vector
   Arcs) are not charged. Scenario: rebuild of a full related index plus another cached scope
   peaks at ~2×96 MiB + side tables, exceeding R-8 "0.6c store ≤ 96 MiB" / Q-5. Fix: charge full
   index bytes (store + side tables), count `Building` stores against the budget or reserve/
   evict before building, and measure RSS in the R-8 evidence. Also note the field
   `estimated_bytes` (`mod.rs:347-354`) charges 60 B/node (44+16) versus the ADR's ~28 B/node +
   16 B/node side table — conservative for eviction but should be reported accurately in R-8.

5. **SF-5 X-5/private-window revocation does not drop caches or bump the epoch immediately.**
   `clear_representation_cache` is called only at `commands/handlers.rs:1500` (config load) and
   `browse/commands.rs:2823-2827` (`DocNotice::PrivateWindow`); `drop_representation_app` only
   at `present/flow.rs:229-236` (AppGone/NodeRemoved); `AppActor::mark_sensitive`
   (`app_actor.rs:429-448`) and mirror private-window marking have no Reader signal. ADR §5.3
   (`docs/adr/0036-math-representation-preview.md:818-820`) requires entries dropped on
   secret/revocation/masking epoch bump. Scenario: after an X-5 latch on an idle document or a
   mirror private-window marking, the old `RelatedIndex` (ContentKeys, vectors, postings) stays
   in RAM until LRU eviction or an unrelated request replaces the scope; an in-flight reply for
   the revoked scope is accepted into the cache by `complete`/`complete_related`
   (`representation/mod.rs:1458-1490,1583-1620`) because no epoch bump occurred (the key match
   is against the old building key). Fix: emit a privacy change to the Reader that calls
   `clear_representation_cache`/`drop_scope` on X-5 latch and private-window marking; have the
   completion path reject entries whose epoch was bumped; add revocation tests.

6. **SF-6 Session key fallback is predictable.**
   `crates/gorca-features/src/hash.rs:95-110`: if `/dev/urandom` cannot be read or yields all
   zeros, the key is derived from wall-clock nanos, PID and a stack address, with a fixed
   `bytes[0] = 0x5a` last resort. ADR §3.8 (`docs/adr/0036-math-representation-preview.md:464-473`)
   requires 32 OS-random bytes; a predictable key weakens the content-key/ngram privacy boundary.
   Fix: use `getrandom`/`rustix::rand` (already in the tree) and fail closed (leave related
   disabled with an `Unavailable` counter) rather than deriving a weak key; test the failure path.

7. **SF-7 Quality gate is pooled only; Russian P@5 is below the stated 0.60 threshold.**
   `crates/gorca-core/tests/related_quality.rs:136-158` prints per-language metrics but asserts
   only pooled `h_p5 >= 0.60` and pooled MRR/P@5 vs lexical. Measured: hashed pooled MRR 0.9477
   / P@5 0.6267; en 0.6800/0.6200; ru 0.5733/0.4867 (lexical ru 0.8381/0.4867). ADR §0.6c says
   the gate is on the labelled ru+en corpus so the literal pooled assertion passes, and
   `docs/status.md:287`/config-reference disclose the Russian risk, but the test would not catch
   a Russian collapse and the feature's primary Russian users are below the advertised bar.
   Fix: add per-language assertions (or a clearly recorded owner risk acceptance and a floor
   that cannot regress), and include the per-language numbers in the quality evidence report.

8. **SF-8 `RelatedKey` omits availability/context although the related index embeds ψ-derived
   proximity.**
   `crates/gorca-core/src/representation/related.rs:38-53` derives
   `RelatedKey { scope, revision, epoch }` from `FieldKey` without `avail_mask`/`availability`/
   `context`; `related.rs:355-390` builds adjacency from `field.outgoing` ψ values, which depend
   on availability (`φ`, hence ψ). Scenario: speech/braille availability changes (e.g., speech
   paused or braille becomes ready) while a related index is warm; the field key invalidates,
   but `related_lookup` reuses the old index/ranking whose proximity weights were computed with
   the old availability. Fix: include the availability/context fingerprint in `RelatedKey` (or
   document and test why proximity is availability-independent); add an invalidation test.

9. **SF-9 Desktop snapshot can report `truncated = true` for an exact-limit complete snapshot.**
   `crates/gorca-core/src/review/graph.rs:74-80,122-126`: after consuming a surface, if
   `remaining == 0` it sets `truncated = true` and breaks even when no further surfaces/nodes
   exist; similarly the loop-top check only runs on a subsequent iteration. Scenario: a single
   surface with exactly `max_nodes` nodes (or multiple surfaces summing exactly to `max_nodes`)
   reports truncation in `FieldSummary`/`info.coverage` and the export, falsely warning of lost
   content. Fix: only mark truncated when a further live surface or `sub.truncated` actually
   exists; test exact-limit and over-limit cases.

10. **SF-10 Coverage chooser count/page total can disagree with live-secret items.**
    `crates/gorca-core/src/chooser/sources/coverage.rs:308-322` and `:393-399`: for an empty
    filter `count` returns `list.len()` and `build_page` returns `total = indices.len()` without
    checking `item_for`; `item_for` (`:260-270`) skips items that became secret/gone since the
    field was built. Scenario: while the chooser is open, a node becomes secret; the page skips
    it but the reported total still includes it (empty page with nonzero count, wrong position).
    Fix: filter visible indices through `item_for` (or re-evaluate secret state for totals) like
    `RelatedSource::visible_indices`; test a mid-open secret transition.

11. **SF-11 ADR/implementation drift on alternative kind ordering.**
    `docs/adr/0036-math-representation-preview.md:381` specifies `kind_ordinal_sequence asc` in
    the alternative key, while `crates/gorca-represent/src/alternative.rs:51-69,148-149,168`
    uses the weight table `priority` (`DescribedBy=0 < LabelledBy=1 < Controls=2 < FlowsTo=3`,
    `crates/gorca-represent/src/tables.rs:409-461`). The implementation matches the §3.7 prose
    ("priority DescribedBy first") but not the literal EdgeKind ordinal sequence; goldens freeze
    `priority`. Fix: amend the ADR key wording to `kind_priority_sequence asc` (or change the
    code and regenerate `vectors.json`/goldens); keep one definition.

12. **SF-12 Tests and evidence gaps beyond MF-1/MF-2/MF-4.**
    - `crates/gorca-core/src/representation/related_tests.rs:631-670` is named
      `raw_fields_x11_and_structure_tokens_cover_core_adapter` but never calls
      `structure_tokens` or asserts a token string; the X-11 assertion covers one field only,
      not name→desc/text or cross-sibling carry (already handled by graph redaction, but the
      adapter's fresh `SecretLines` per field, `vectors.rs:37-57`, should be tested).
    - No test verifies `browse.coverage_alternative` speaks the relation (SF-1) or that the
      `info.coverage` count excludes Redacted/ExcludedStructural (SF-2).
    - No bench/evidence for R-4/R-5/R-6/R-8/R-9; no private-session test for R-10.
    - `field_export.rs:127-134` sets mode 0600 only on create; an existing world-readable
      `--out` file keeps its mode. Tighten with `fchmod` or refuse an over-permissive existing
      file; note the export is text-free but the 0600 contract is documented.
    - `related_tests.rs:612-630` `related_source_can_validate_and_jump_and_skip_sec_retargets`
      only checks target shape, not the validate/act secret retarget path its name claims.

## Nits

- `crates/gorca-core/src/representation/mod.rs:148-175` — `FieldKey::new` takes `_params` but
  derives `params_version` from the compile-time constant `FIELD_VERSION`; harmless while
  `FieldParams` is fixed, but an unused parameter invites a stale cache if runtime params are
  ever added. Drop the parameter or include a sanitized params version/hash.
- `crates/gorca-core/src/commands/spec.rs:83-91` — `RuntimeGate::is_preview` is unused in
  production code; either use it for the preview boundary wording or remove it.
- `crates/gorca-core/src/chooser/sources/coverage.rs:133-153` — `_current` parameter to
  `CoverageSource::new` is ignored; confirm the chooser does not need the current marker.
- `xtask/src/deps.rs:113-127` — rule 15 allows `sha2`, `unicode-normalization`, `thiserror` for
  `gorca-features`, while ADR §5.1 (`docs/adr/0036-math-representation-preview.md:704`) names
  only `gorca-model`, `gorca-vector`, `smallvec`, and `blake3`/`sha2`; update the ADR crate
  table to match the chosen Q-3 fallback and pure deps.
- `crates/gorca-core/src/representation/vectors.rs:37-57` — `x11_clean_field` constructs a
  fresh `SecretLines` per field; use one carried stream over `name → desc → text` (and, where
  applicable, across nodes) to mirror `gorca-graph/src/privacy.rs:350-378`, even though graph
  redaction currently covers the normal path.
- `crates/gorca-config/tests/migration.rs:210,248` — test names still say `v7_migrates_to_v9` /
  `v8_migrates_to_v9` although they now assert schema 10; rename for clarity.

## Verification performed (fresh, targeted)

Environment: `. ./env.sh`; repo target, no `/tmp` build; `free -g` showed 21 GB available; no
cargo build was running when tests started (another agent's queue was waiting on the cargo
lock and resumed after).

Commands and results:
- `cargo test -p gorca-represent -p gorca-vector -p gorca-features` — all pass:
  `gorca-represent` 27 unit + 6 integration (`tests/vectors.rs`); `gorca-features` 10;
  `gorca-vector` 5; doc-tests 0. Vector tests include goldens vs Python, printed-Eq.4 negative,
  P1/P3/P4 properties, A1/A2 exactness, alternatives, eval, JSONL golden.
- `<repo>/target/debug/deps/gorca_core-e87326801efd4f2c representation::` — 23 passed
  (runtime/cache/worker/deadline tests, related ranking/store/canary/W-X11).
- `<repo>/target/debug/deps/gorca_core-e87326801efd4f2c commands::tests::preview` — 20 passed
  (gating, cold/warm coverage/related, chooser JumpTo, secret target, private window, partial).
- `<repo>/target/debug/deps/related_quality-8ba168389df58798 --nocapture` — passed:
  pooled hashed MRR@10 0.9477, P@5 0.6267; lexical 0.8684 / 0.5533; n=60.
  en: hashed 0.9833 / 0.6800, lexical 0.8986 / 0.6200, n=30.
  ru: hashed 0.9120 / 0.5733, lexical 0.8381 / 0.4867, n=30.
- `<repo>/target/debug/deps/gorca_config-277bb2319ed205ab` — 191 passed;
  `migration-4c78034b7a168798` — 14 passed (includes schema 9→10 stamp-only, comments and
  unknowns preserved); `control_plans-85a0bdb6f98df2cd` — 11 passed (en/ru resolvability).
- `<repo>/target/debug/deps/gorca_daemon-ec1dd12f167408ec field_export` — 3 passed
  (determinism, text-free, truncation, mode 600 on create, fixture-only refusal).
- Python reference: copied `tools/research/representation/{reference.py,vectors.json}` to a
  fresh `/var/tmp` dir, ran `/usr/bin/python3 -I reference.py`, `cmp` with committed
  `tools/research/representation/vectors.json` → identical (`cmp_rc=0`); temp dir removed.
- `./target/debug/xtask deps` — all rules ok (exit 0): dependency rules (55 workspace crates,
  337 packages), environment, entry, strings (1263 literals, 267 allowed), legacy, host feature,
  secret.
- i18n parity check on catalogs: system 310/310, commands 335/335, settings 416/416 en/ru ids
  match; no gaps.
- No default bindings: grep for the five new command names found only command table/compile/
  handlers/i18n/tests, no presets/keymap files (git diff has no preset changes); `compile.rs`
  by-design unbound test updated and passes.
- Freshness: core test binary timestamp 13:02 is newer than all sources in
  `gorca-core/gorca-represent/gorca-features/gorca-vector`; config/daemon test binaries 12:57/
  12:58 are newer than their sources (checked with `find`).

## Verified clean (no finding)

- **Exact field math:** fixed-denominator φ, per-mille/Frac16, `round_half_up`, u64/u128
  clamps and overflow property (P4), ψ endpoints (`ExcludedStructural` transparent, redacted
  weight 0), status precedence, weight/requirement tables match ADR goldens and Python
  reference; printed Eq. (4) is rejected by frozen negative tests (`tests.rs:323-354`); zero
  `unwrap`/`unsafe`/floats in `gorca-represent` field math (eval f64 and vector/feature f32
  are allowed).
- **Optimiser A1/A2:** exact subset enumeration (≤7) with exact i128 score and tie-break
  smaller |M| then mask; mean-normalised λ=150; A2 rational separability via exact BigNat and
  threshold rule; P3 property tests pass.
- **Determinism/privacy in pure crates:** JSONL byte-equal golden, no text/timestamps/keys;
  HMAC-SHA-256 domain separation (`gorca.ck.v1` + modality tag + view version, `gorca.ngram.v1`)
  and 128-bit truncation; eligibility checked before keys/encoding; store Debug counts only;
  redacted nodes skipped before raw read; X-11 canaries clean in graphs/tests; no persistence/
  network/model in the worker (fixture export only).
- **Cache/storm bounds:** bounded request channel (`REPR_REQUEST_QUEUE`), latest-wins per scope,
  coalescing tests pass, epoch/key invalidation works on config load/AppGone/Doc PrivateWindow;
  field cache LRU 32 MiB and related store hard cap 96 MiB enforced (with SF-4 caveats);
  cancellation tests pass for cooperative loops.
- **Commands/chooser/keys:** gates off by default (`Preview`/`Related`/`Summaries` bits), new
  commands unbound, no automatic speech/braille toggles, `max_press 2` for `info.coverage`,
  context mask Focus/Browse/Review bits verified (`spec.rs:99-123`: Global 1, Focus 2, Browse 4,
  Review 8 → `0b00_1110`), `TAG_REPRESENT=4` no collision, JumpTo validates live targets
  (`review/jump.rs:107-225`; coverage/related validate secret on act), boundary/chooser close
  tests pass.
- **Schema 10:** `SCHEMA=10`, `[experimental]` four keys default false, Base/privacy/restart,
  safe mode forced off in daemon (`lib.rs:954-979`), dependency diagnostics, `migrate_9_to_10`
  stamp-only preserves comments/unknowns/defaults (migration test passes); no default bindings
  added; `[experimental]` fields wired through `related_effective`/`summaries_effective`.
- **i18n and xtask:** new messages in catalog-only en/ru files, parity exact; xtask strings/
  legacy/deps/host-feature/secret rules pass with fresh binary; core imports no connector
  types.

## Risks / open questions

- **MF-3 requires an architect/owner decision** (ADR math erratum vs restricting R2 to Partial);
  the current test freezes the literal contradiction and `docs/status.md` still lists it open.
- **MF-4 evidence** is missing; latency/RAM/fault-deadline numbers in docs/status/config-reference
  are therefore not substantiated by measured runs in this tree. I did not run benches or a
  private headless session (brief: targeted tests only; no other builds; live-session rules).
- **Quality gate (SF-7):** pooled gate passes literally, Russian P@5 0.5733 is below 0.60;
  owner must accept explicitly or add a per-language floor.
- **R-7 semantics** (MF-2) may also need an ADR clarification for queueing fairness: with one
  worker, an absolute deadline per request and a latest-wins queue should be specified.
- I did not run `cargo fmt --check` or `cargo clippy --workspace --all-targets -- -D warnings`
  in this review; the implementing agent's `/gate` result was not re-verified here.
- The X-5 Document fail-open is a timing/defense-in-depth path; the fix should be tested with
  unmarked nodes + `GraphMeta.app_sensitive = true` and with the live latch, not only via
  DocActor's normal per-node SECRET marking.

---

## Re-review after must-fix fixes and gate evidence (2026-12-22, later working tree)

This section supersedes the earlier MF-1..MF-4 verdicts for the current uncommitted tree (no
commit; HEAD still `20331c54`). I read the changed code, the new harness/evidence artifacts and
ran the targeted tests below; no code was changed by this re-review.

Targeted verification run (repo debug target, `. ./env.sh`, no concurrent build):
- `<repo>/target/debug/deps/gorca_core-e87326801efd4f2c representation::` — **31 passed**,
  0 failed (includes `document_x5_meta_redacts_unmarked_nodes_and_blocks_keys_vectors`,
  `reader_side_deadlines_expire_stuck_field_buildings_and_allow_retry`,
  `reader_side_deadlines_expire_stuck_related_build_and_query_requests`,
  `queued_request_deadline_is_absolute_while_a_stalled_job_runs`,
  `supervised_worker_recovers_after_panicked_and_stalled_worker_tasks`,
  `outer_worker_supervisor_restarts_after_supervisor_exit`,
  `full_background_lane_marks_reply_in_shared_cache_instead_of_wedging`,
  `related_key_includes_availability_and_context`).
- `<repo>/target/debug/deps/gorca_core-e87326801efd4f2c commands::tests::preview` — **23
  passed** (includes `uncovered_node_beside_covered_has_no_alternative_boundary`,
  `preview_chooser_timer_turns_stuck_building_into_boundary_and_closes`,
  `related_chooser_timer_turns_stuck_building_into_boundary_and_closes`,
  `coverage_alternative_jumps_and_speaks_destination`,
  `coverage_alternative_never_leaks_a_secret_target`).
- `gorca_represent` **27 passed**, `vectors` **6 passed**, `gorca_features` **11 passed**,
  `related_quality` **1 passed** (output: pooled hashed MRR@10 0.9477 / P@5 0.6267; en
  0.9833 / 0.6800; ru 0.9120 / 0.5733; lexical 0.8684 / 0.5533).
- Evidence inspected: `docs/reports/2026-12-22-test-engineer-block060-results/gates-20261222T114823Z-8GIvdR/gates-result.json`
  (status `PARTIAL`; R-1..R-5, R-7, R-9, R-10, config, xtask `pass`; R-6 `partial` with
  `not_measured`; R-8 `partial` with full-96-MiB-RSS `not_measured`; R-10 N2 private-session
  PASS, real-GTK daemon manual `see_gate`), and
  `docs/reports/2026-12-22-perf-engineer-block060-gates.md` +
  `docs/reports/2026-12-22-perf-engineer-block060-gates/run-20261222T115751Z-a3f90d/`
  (R-6 PASS; R-8 PARTIAL with measured caveats). The R-10 N2 log/result is
  `.../gates-20261222T114823Z-8GIvdR/representation-n2/n2-result.json`
  (`r10_private_session_chooser_filter_paging_jumpto_speech_braille_flag_off` PASS;
  `settings_unchanged`, `braille_summary_delivered`, `flag_off_counters_zero`, etc.). The R-7
  runner records `not_externally_measured`: process-level SIGSTOP/10×-slow/kill and
  no-missed-focus/alerts; its in-process conditions (`dead_worker_fails_closed`,
  `expired_reply_timeout`, queue bounded 16, retry queued) are PASS.

### Per-must-fix verdict

**MF-1 — FIXED (residual should-fix below).** `ScopeSource::Document` now carries real
`GraphMeta` (`crates/gorca-core/src/representation/mod.rs:80`; `commands.rs:111-118,131,174`
uses `dir.handle(app).graph_meta()` plus `dir.app_sensitive(app)`), the worker passes it
(`worker.rs:69-71`), and the raw adapters take `sensitive_app` from it and mark modal-secret
`system_prompt` (`vectors.rs:149-150,262-263`). App-actor and fetch/fetch-latch paths bump the
representation epoch, set the mirror/ directory mark, notify open docs and send
`BackgroundMsg::PrivacyRevoked` (`app_actor.rs:455-471`, `runtime.rs:2562-2577`); the Reader
clears caches and closes an open preview chooser (`commands.rs:768-779`, `reader.rs:1010-1012`);
tests cover unmarked-node X-5 document redaction and the latch notification/epoch bump
(`app_actor/tests.rs:1862-1911`; `representation/related_tests.rs` document X-5 test; 31/31
pass).

**MF-2 — FIXED (residual external-evidence and gauge nits).** `ReprRequest` has an absolute
`deadline` (`mod.rs:204`), Reader-side `Building`/query expiry at `deadline + 5 ms`
(`mod.rs:429-436,723-731,740-756`), chooser timer arming for deadlines
(`commands.rs:729-764`) and lazy lookup expiry; the worker uses the absolute deadline at start
(`worker.rs:238-241`), runs each job under its own supervised inner task with abort/restart,
expires queued requests, bounds the pending queue at 16, falls back to `runtime.complete` when
the background lane is full (`worker.rs:488-860`), and has an outer supervisor restart
(`worker.rs:788-860`); related query checks the deadline and maps expiry/cancel to Timeout
(`worker.rs:341-386`); precompute and related loops check cancellation
(`alternative.rs:100+`; `field.rs:619-651`). The 31/31 and 23/23 tests above pass, including
stuck-building timers, queued absolute deadline, panic/stall restart, outer restart, full-lane
fallback and query deadline. Residual notes: (i) `drop_in_flight` is double-called in some
cancellation/join races (saturating `checked_sub`, gauge only); (ii) the R-7 runner explicitly
does not externally SIGSTOP/10×-slow/kill a live worker process or measure missed focus/alerts.

**MF-3 — FIXED by ADR-0036 r1.1 (docs need sync).** The ADR now rules R2 Partial-only
(`docs/adr/0036-math-representation-preview.md:3-8,34,145,373-401,617,619`); `field.rs:619-651`
forces `NO_ALTERNATIVE` for every non-Partial status; `commands.rs:368,462` only offers the
relation/alternative for Partial; tests include
`uncovered_node_beside_covered_has_no_alternative_boundary` (pass). Stale text remains in
`docs/user-guide/representation.md:93` ("Partial or Uncovered"), `docs/status.md:287` ("Open:
... R2 uncovered-alternative `psi > 0` point"), the known-limitations wording at
`docs/user-guide/representation.md:234-237` ("explicitly open for review after the preview"),
and a doc comment in `field.rs:310`; these must be updated to the r1.1 ruling before release.

**MF-4 — RESOLVED WITH CAVEATS (evidence now present; gates-result is PARTIAL).** The
test-engineer runner and artifacts exist (`tests/harness/representation/run_gates.sh`,
`gates-result.json`, N2 result, logs/fixtures), and the perf report + run artifacts exist
(`perf-engineer-block060-gates.md`, `run-20261222T115751Z-a3f90d/results.json`). R-1..R-5, R-7,
R-9, R-10 (N2 private session), config and xtask are PASS; R-6 is PASS in the perf report
(overlay 0.656/6.057 ms p99, cold 1.95/19.94 ms, scan 0.818/6.070 ms, warm query 0.432 ms,
encode 7.55 µs, chooser 0.037–0.127 ms, key→speech Δp99 0.026 ms); R-8 is PARTIAL with honest
caveats (below). This closes the "no evidence" finding; it does not by itself make the release
gate fully green.

### New blockers vs acceptable documented limitations

**No new code must-fix blockers were found.** Residual items are release conditions (docs or
explicit owner acceptance), not implementation defects:

1. **R-8 — logical 96 MiB cap PASS; physical RSS caveat must be documented/decided.**
   `FeatureStore` enforces 100,662,744 B ≤ 100,663,296 B deterministically with bounded soak;
   measured live RSS/VmHWM is ~124.32–124.52 MiB at the logical cap (+~28.5 MiB allocator/Arc/
   map overhead), RSS stays ~124.5 MiB after drop (glibc retention), LRU soak end ~130.68 MiB;
   flag-off zero, no fd/files/canary. Full-96-MiB related store is unreachable from a live scope
   because production `DEFAULT_MAX_NODES = 50,000`: 50,000 entries measured 54,799,224 B store /
   64,802,008 B accounted (partial from node cap), full cap verified directly on `FeatureStore`.
   Accept as a documented limitation **only if** ADR R-8/Q-5 and user-facing status/guide state
   that 96 MiB is logical store accounting, not process RSS, and quote the measured physical
   overhead/retention; otherwise R-8 is a real overrun.
2. **Related build >800 ms on large scopes — acceptable fail-closed behavior if documented.**
   Production `RELATED_BUILD_DEADLINE` is 800 ms; measured with an extended (120 s) deadline,
   30k builds are 934.9–944.2 ms and 50k is 1,556.1 ms (cold 2k is 59–66 ms, PASS). Under
   production deadlines these oversized scopes time out and show "related unavailable"; R-9's
   stated cold target is 2k. Document the practical scope limit/timeout behavior in the user
   guide/status (the perf report records it; user guide currently mentions only the 50,000-node
   graph truncation), or raise the related scope/deadline budget; not a code blocker for 0.6.0.
3. **R-9 load sensitivity — record as a measured risk.** Final gates run: scan 100k 5.76 ms p99
   (gates) / 6.07 ms (perf) under loadavg 1.4–4.4, PASS ≤10 ms; perf report records an earlier
   loaded gates run at 14.948 ms (FAIL). Keep the load labels in evidence and record the
   sensitivity; a representative-load rerun or acceptance note is needed before claiming R-9
   under arbitrary desktop load.
4. **Quality gate — acceptable disclosed risk with an owner decision on the per-language floor.**
   Pooled ADR §0.6c gate passes (MRR@10 0.9477 ≥ 0.8684; P@5 0.6267 ≥ 0.60 and ≥ 0.5533);
   per-language floors added in `related_quality.rs` are en 0.60 / ru 0.55 with ru P@5 0.5733
   (still below the 0.60 target; en 0.6800), disclosed in status/config-reference/user guide.
   The 0.55 floor is not in ADR §8.1/checklist (`docs/plan/checklists/representation.md:103`
   still says 0.60); record/approve it (or remove the arbitrary floor) in the ADR/checklist
   before acceptance. Not a blocker while the risk is explicitly accepted.
5. **ADR-0036 status / acceptance.** ADR-0036 remains **Proposed (r1.1)**. This review does not
   accept it; acceptance is the owner/orchestrator decision per ADR 0.6d. Recommendation:
   **accept with conditions** after syncing docs/status (MF-3 stale text, R-2/R-8/R-9/quality
   caveats) and recording the R-8 logical-vs-RSS definition; keep the ADR Proposed until that
   acceptance line is written in `docs/decisions.md`.
6. **Evidence-scope caveats.** R-10 N2 private session PASS uses real Core + in-process
   AccessKit fixture; a real GTK3/GTK4 daemon + key-injection transcript is not included
   (`manual_checks.R-10_live_gtk_daemon = see_gate`). R-7 external SIGSTOP/10×-slow/kill and
   missed-focus/alert measurement are listed `not_externally_measured` in `gates-result.json`;
   add a private-session/process-fault run or record an accepted limitation.
7. **Residual non-blocking code hardening (prior SFs not in the fixed list).**
   - `BackgroundMsg::PrivacyRevoked` and `DocCtl::SensitiveChanged` are sent with `try_send`
     (`app_actor.rs:455-471`, `runtime.rs:2562-2577`, `doc_actor/mod.rs:370-378`). A full
     64-slot background lane drops the message; `bump_epoch` clears caches, but an already-open
     chooser source binds the old epoch and its captured `GraphMeta` (`CoverageSource`/`RelatedSource`
     store `self.epoch` and `source`), and `lookup_or_request` accepts the old epoch. If the
     revocation message is dropped (or queued behind input), the old chooser can rebuild the
     revoked Document scope with the old `app_sensitive=false` meta before DocActor marks nodes.
     Fix: reject/refresh a source whose epoch differs from `runtime.epoch()` (fail closed), and
     make privacy revocation delivery retry/ sticky like the X-10 fill retry; add a full-lane
     PrivacyRevoked test. This is a defense-in-depth race, not a routine-path leak.
   - `SessionKey::generate` still has the predictable `/dev/urandom` fallback
     (`crates/gorca-features/src/hash.rs:95-110`); fail closed or use `getrandom` as previously
     suggested (non-blocking for 0.6.0 preview).
   - `alternative.rs` still uses weight `priority` while ADR §3.6's key line says
     `kind_ordinal_sequence` (SF-11); resolve by ADR wording or code, not a blocker.

### Re-review bottom line

MF-1, MF-2 and MF-3 are code-fixed and verified by tests/source; MF-4 evidence exists and is
sufficient for R-1..R-5, R-7, R-9, R-10 and perf-covered R-6, with R-8 explicitly PARTIAL.
With the documentation/status sync and explicit recording of the R-8, related-size/deadline,
R-9-load and ru-P@5 risks (and owner acceptance of ADR-0036 r1.1), the remaining issues are
non-blocking should-fixes; there are no new code must-fix blockers. Do not mark ADR-0036
Accepted in code review: it stays Proposed until the owner acceptance decision is recorded.

