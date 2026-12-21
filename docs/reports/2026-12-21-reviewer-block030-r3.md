# Block 0.3.0 review — round 3 (0.3.1 fixes for 0024a7ad)

Date: 2026-12-21. Reviewer: reviewer. Input: `docs/reports/2026-12-21-reviewer-block030-r2.md`
(r2, FAIL), fix report `docs/reports/2026-12-21-wasm-engineer-block030-r2-fixes.md`, commits
`0024a7ad` ("fix(plugins): finish app-scope document and AccessibleId boundaries (0.3.1)"),
`182dc242` (desktop attestation tests portable), `571cd9f0` (CI apt-source cleanup), and the later
release/CI commits that moved HEAD.

**Verdict: FAIL.** One must-fix remains: **R3-M1 (M2-2 residual)**. `FuseWriter` still treats a
snapshot whose `PropMask::PARENT` bit is absent as a parentless root and overwrites the known
`snap_parent` with `None`; the connector's normal `Fetch` replies (focus `FOCUS_FIELDS`, prefetch
`LIGHT`/`ANCESTORS`, rename/dirty refreshes, `ReaderFetch`) never request `PARENT`. A T3
application plugin therefore receives and derives on embedded-document rows, both on an existing
row under a fused `DocumentWeb` and child-before-root, reproduced below. Everything else in r2's
must-fix list (M2-1, M3-1, M3-2, M3-3), the app-scope input inertness decision, the portability
tests and the CI YAML check are verified fixed/correct; remaining items are should-fix and the
already documented gate residuals.

Commit note: HEAD moved during review to `6c9903db` ("chore(release): 0.3.1") with `8146624b`
("ci: keep published release assets on tag runs"). `git diff --stat 0024a7ad HEAD -- crates tests`
is empty (only docs, version/changelog, and ci.yml differ); all builds/tests below ran on HEAD,
whose crate/test code is identical to `0024a7ad`. The extra CI change keeps already-published
release assets on tag runs (sensible; YAML re-parsed on HEAD).

## Evidence

Dedicated target `/tmp/gorca-review-030-r3-target` (debuginfo off, incremental off,
`CARGO_BUILD_JOBS` 6–10), after `. ./env.sh`; cleaned after the review. Probe source kept at
`/tmp/gorca-review-030-r3-probe` (probe target removed). Workspace-wide clippy was not rerun
(disk/RAM limits; targeted clippy below).

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | ok |
| `cargo test -p gorca-core --lib` | **1711 passed**, 10 ignored |
| `cargo test -p gorca-core --lib -- app_actor::fuse::tests` | 17 passed (includes Document boundary, child-before-root, partial reply, reset/terminal, probe-D residual) |
| `cargo test -p gorca-mirror --lib -- store::tests` | 42 passed |
| `cargo test -p gorca-connector-atspi --lib` | **237 passed**, 4 ignored |
| `cargo test -p gorca-connector-atspi --lib -- proc::tests --nocapture` | 21 passed, 2 ignored, **no SKIP lines** (desktop fixture tests exercised the genuine path) |
| `cargo test -p gorca-daemon --test plugin_local` | **17 passed**, 0 failed (g23 first standalone run 48.0 s: builds fixture packages; full suite 13.33 s cached) |
| `cargo clippy -p gorca-core -p gorca-connector-atspi -p gorca-mirror --lib --tests -- -D warnings` | ok (daemon target not clippy'd; workspace-wide clippy not rerun) |
| `cargo run -p xtask -- deps` (runs strings/legacy/hostfeature/secret) | ok: 1230 literals / 254 allowed; no legacy API; host feature ok; secret rule ok |
| `python3 -c 'yaml.safe_load(open(".github/workflows/ci.yml"))'`; `bash -n` on lines 64–84 and 147–166 | ok, ok |
| Probe `/tmp/gorca-review-030-r3-probe` (public `AppActor` + fake T3 `PluginService`; `on_fill_reply(BackendReply::Node)` = exact reply enqueue path) | outputs below |

### Probe: parent-absent snapshots defeat Document/DocumentWeb opacity

Model: application root, window, `DocumentWeb` boundary (all with `have PARENT`), then page
`Button` class `"watch"` (parent fetched). A fake T3 plugin watches class `watch`.

```
SCENARIO A (1): base_jobs=0 under_doc_jobs=0 after_reply_jobs=1 rows=[[3]]
  opened scopes: 1 doc=false
SCENARIO B (3): base_jobs=0 under_doc_jobs=0 after_reply_jobs=1 rows=[[3]]
  opened scopes: 1 doc=false
SCENARIO 2 (child before root, parent absent): jobs=1 rows=[[1]]
```

- `under_doc_jobs=0` confirms a parent-carrying snapshot under the fused `DocumentWeb` is opaque.
- **Scenario A**: a focus/prefetch-shaped reply for the same row with `parent() == None` and
  `have = PRESENT|ATTRS` (no `PARENT` bit) — exactly what `BackendOp::Fetch` produces — makes the
  row non-opaque; a T3 job runs with node idx 3 (the page row) and derives on it.
- **Scenario B**: the same with `have = PRESENT` and no class (LIGHT reply); `row_attrs`
  preservation keeps `class = "watch"`, so the leak still happens.
- **Scenario 2**: child-before-root where the first snapshot of the page row has no `PARENT` bit
  (focus reply before ancestry) yields `jobs=1` and rows `[[1]]` — the child-before-root test only
  covers `parent = Some(unknown)`.

## Must-fix

### R3-M1 (M2-2 residual). Parent-absent replies (the normal connector `Fetch` shape) make Document/DocumentWeb/Iframe descendants visible to T3

- Files:
  - `crates/gorca-core/src/app_actor/fuse.rs:1043` (`let snap_parent = q.snap.parent();` used
    unconditionally, ignoring whether `q.snap.have()` contains `PropMask::PARENT`);
    `:1062` (`alloc` updates `node.snap_parent = snap_parent`, erasing a known parent);
    `:1119-1129`, `:557-583` (`node_third_opaque` returns `false` when `snap_parent` is `None`);
    `:1639-1663` (test helper `snap` sets `parent = Some(...)` with `have = PRESENT`, no `PARENT`
    bit, so all boundary tests miss this shape).
  - `crates/gorca-core/src/present/flow.rs:125-130` (`FOCUS_FIELDS = PRESENT - DESCRIPTION +
    ATTRS`; `PRESENT` at `crates/gorca-model/src/node.rs:94-98` has no `PARENT`);
    `crates/gorca-mirror/src/fill/prefetch.rs:94-99` (`LIGHT`, `ANCESTORS` have no `PARENT`);
    `crates/gorca-connector-atspi/src/fetch/strategy.rs:52-190` (`parent_fut` only runs when
    `want.contains(PARENT)` or `known_parent`; otherwise `raw.parent = None` and `have` lacks
    `PARENT`); `crates/gorca-connector-atspi/src/fetch/mod.rs:735-743`
    (`BackendOp::Fetch` -> `snapshot(n.key, &raw, now)` -> `.with_parent(raw.parent)` = `None`);
    `crates/gorca-core/src/runtime.rs:1303-1309` (`do_fetch` sends the reply to the app actor as
    `FillMsg::ReaderFetch`); `crates/gorca-core/src/app_actor.rs:1071-1090` and `:810-833`
    (both enqueue the raw reply snapshot into `FuseWriter` before the mirror/driver merge).
- Failure scenario: the user focuses (or a rename/event refresh fetches) a row inside a browser
  page (`Document`/`DocumentWeb`/`Iframe` subtree). `FOCUS_FIELDS`/`LIGHT` omit `PARENT`, so the
  reply snapshot has `parent = None` and no `PARENT` in `have`. `apply_one` overwrites the node's
  `snap_parent` with `None`; `node_third_opaque` treats `None` as an app root and clears opacity;
  `sync_opaque` sends the removal delta, `upsert` attaches the T3 class/accessible-id watch and
  `interactive`/`background` derives on the page row. If the row arrives first (child before
  root) the same happens immediately. For a rename refresh of an already-anchored row the mirror
  merge preserves `PARENT` (`crates/gorca-mirror/src/store/mod.rs:806,819`), so `walk_chain`
  considers the chain complete and never requests ancestry: the page row stays visible to T3
  until some later `PARENT`-carrying fetch. The fused engine parent link (`ivm.parent`) is even
  still the boundary, but `node_third_opaque` ignores it because the overwritten `snap_parent` is
  `None`. This violates SC-5/AS-3 ("an app plugin matched to a browser sees the browser's own UI
  and nothing of any page").
- Suggested fix (defence in depth):
  1. In `FuseWriter::apply_one`, only update `snap_parent` when `q.snap.have().contains(PARENT)`;
     otherwise keep the previous `snap_parent`. Track whether a node's parent chain was ever
     resolved (a `PARENT`-carrying snapshot); for a node with no known/resolved parent that is not
     the known application root (pass `AppInfo.root` into the writer), treat it as opaque for
     third parties (fail closed) until a `PARENT`-carrying reply (ancestry/subtree/child
     snapshots/cache dump) resolves it. Optionally also use the fused parent when the snapshot
     has no parent.
  2. Consider having the connector request `PARENT` in `FOCUS_FIELDS`/prefetch `LIGHT`/`ANCESTORS`
     (or have `strategy::fetch_node` request the parent ref on a `Fetch` without `known_parent`),
     so ordinary replies carry a parent; the core rule still covers partial/event snapshots.
  3. Update the core test helper `snap`/`snap_attrs` to set `PropMask::PARENT` for snapshots with
     `parent = Some` (real replies) and add regression tests feeding `have = PRESENT|ATTRS,
     parent = None` through `AppActor::on_fill_reply`/`FillMsg::ReaderFetch`: (a) existing page
     row under a fused `DocumentWeb` stays opaque and no T3 job runs; (b) child-before-root with
     absent `PARENT` stays opaque; (c) a later ancestry reply with `PARENT` resolves an ordinary
     chrome row and only then derives.

## Should-fix (ranked)

### R3-S1. Stale attribute-derived row fields are never invalidated in `FuseWriter`; `dom_id` becomes sticky

- Files: `crates/gorca-core/src/app_actor/fuse.rs:855-880` (`invalidate`/`invalidate_all` never
  clear `row_attrs`), `:1130-1162` (partial reply reuses `row_attrs` when `ATTRS` is absent;
  `dom_id` reused whenever `None`), `:823-825` (cleared only on release/reset);
  `crates/gorca-mirror/src/store/mod.rs:834-885` (`merge_source_attrs`: early return on
  `old_stale & ATTRS` also drops independent `dom_id`; `dom_id` carried whenever the new rec has
  `None`, even if the property was successfully read as empty).
- Failure scenario: a `PropertiesChanged` event with an `ATTRS` mask
  (`crates/gorca-core/src/app_actor.rs:59-73`: `ATTRS` is `EVENTED` and `FUSED_FIELDS`) triggers
  mirror invalidation; mirror drops `class` on the next `LIGHT` reply (its test asserts this), but
  `FuseWriter` receives the raw `LIGHT` reply and re-applies the old `class`/`aria_role`/`dom_id`
  from `row_attrs` to the bridge row. The T3 watch stays attached and keeps deriving on a row
  whose class changed/removed. Likewise an element whose `AccessibleId` property is removed or
  changes to empty keeps its old `dom_id` forever (the connector cannot distinguish an empty
  successful `Get` from a timeout in `Row`/`SrcRecord`); a stale accessible-id watch remains
  matched. Stale data, not a boundary/secret leak, but it undermines MF-5's correctness and the
  "accessible-id stays for the session" claim.
- Fix: pass the invalidation mask into `FuseWriter::invalidate` (and clear `row_attrs` on
  `invalidate_all`), clearing `tag`/`class`/`aria_role` on `ATTRS` (and `dom_id` on an
  accessible-id invalidation if one exists); in the mirror, preserve `dom_id` independently of
  `old_stale & ATTRS` and/or add an `ACCESSIBLE_ID` known bit so a successful empty read can
  clear it while a timeout/unsupported property preserves it. Add tests for invalidation + LIGHT
  reply and for cleared `AccessibleId`.

### R3-S2. `cache_dump` AccessibleId enrichment waits for every lookup up to the full deadline and silently caps at 512 items

- Files: `crates/gorca-connector-atspi/src/fetch/strategy.rs:29-32,848-889` (lookups for the first
  `MAX_DUMP_ID_LOOKUPS = 512` decoded items, concurrency 8, each call gets `dl`, `map_concurrent`
  awaits all).
- Scenario: an application that answers `Cache.GetItems` quickly but hangs on
  `Properties.Get(AccessibleId)` stalls `cache_dump` until the whole deadline (Background 2 s;
  dump policy is `Background` in `prefetch.rs:1015-1026`) although all decoded data was ready;
  the comment "a slow, failing or expired lookup only leaves that item without its id" holds only
  after the deadline. The dump path is currently off by default (`shell_dump` false) and only for
  verified Shell, lowering impact, but enabling it adds up to 512 extra property calls on the
  compositor main loop and stalls on a hostile answer. Also, apps with more than 512 dumped items
  silently lack `accessible-id` on items after 512; this cap is not documented in ADR-0031/guide,
  and the connector test covers only 65 items.
- Fix: give dump enrichment its own short grace/overall cap (e.g. `now + ATTRS_GRACE` or
  `min(dl, now + 50 ms)`) and skip/spawn-detached once expired; document the 512-item cap (or
  raise/prioritize) and add a >512 dump test asserting bounded work and `truncated`/id coverage.

### R3-S3. Unconditional `AccessibleId` property call adds a 3 ms grace to every fetch and one extra D-Bus call per node

- Files: `crates/gorca-connector-atspi/src/fetch/strategy.rs:99-130,173` (`accessible_id_fut`
  always races its call against `required_done + ATTRS_GRACE`); used by `fetch`, child snapshots,
  siblings, ancestry, subtree (`map_concurrent` batches).
- Scenario: a toolkit that hangs on `Get(AccessibleId)` now delays every non-`ATTRS` fetch
  (`LIGHT`, subtree/children batches, ancestry levels) by up to 3 ms; a 1000-node subtree at
  concurrency 8 can add ~375 ms of grace waits, and even healthy toolkits get one extra property
  call per node on every tree walk. No G-17 scale or keypress ΔP99 measurement was taken for this
  (G-25 remains partial); the fix report does not quantify cost. Bounded by deadlines and
  pipelined with the required calls, so not a blocking violation.
- Fix: measure subtree/focus latency on fake-app/GTK with and without a hung property; consider
  skipping the grace (or shortening it) when the reply's required calls are done and the caller did
  not ask for optional props, or only requesting `AccessibleId` when the scope has an
  accessible-id watch. Add the numbers to the perf gates.

### R3-S4. Connector boundary test uses raw roles while the core uses semantic roles (author overrides)

- Files: `crates/gorca-connector-atspi/src/decode.rs:47-56` (`is_document_boundary(raw)` maps the
  raw role through `engine_role`); `crates/gorca-core/src/app_actor/fuse.rs:243-248`
  (`SemRole::Document | DocumentWeb | Iframe`, after author `xml-roles` resolution).
- Scenario: a raw `DocumentFrame` with an author `xml-roles="button"` resolves to semantic
  `Button`: the connector stops ancestry/subtree (conservative) but the core does not mark a
  boundary; descendants reachable by focus fetch are then only protected by R3-M1's fix.
  Conversely a raw `Generic` element with `xml-roles="document"` is a core boundary but the
  connector ancestry/subtree descends through it. Core fail-closed opacity limits the second
  direction; align the boundary predicate (or document that raw-role stops are conservative and
  core semantic opacity is the enforcement).

### R3-S5. Documented remaining gaps (not fixed by 0024a7ad; tracked for owner/LPE)

- Desktop attestation is still dead code (`crates/gorca-connector-atspi/src/proc.rs:401-458`,
  `#[allow(dead_code)]`, not called by `verified_evidence`), still matches `argv[0]` only in
  `desktop_exec_matches` (spoofable via `execve`), and does synchronous filesystem reads
  (`trusted_root_dir`, `read_trusted_desktop`). The new DP matcher (`exec_pattern_matches`,
  `proc.rs:627-680`) removes the exponential blow-up and matches the old semantics; the trust
  note is documentation only. G-21 desktop/interpreters integration, G-24 synthetic `/proc`
  flatpak tree, flatpak live probe (`#[ignore]`), G-25 pre-terminal storm/keypress ΔP99, G-17
  scale, startup adoption and cross-process peer/embed tests remain partial as ADR-0031 12g now
  states honestly.
- App-scope `[[input]]` is inert by decision; if the app actor ever gains a policy consumer,
  `end_third_parties` retirement is already wired and tested (core
  `a_terminal_node_retires_third_party_input_policies`).

### R3-S6 (low). `refresh_opaque_subtree` cost and opacity/dirty ordering

- `crates/gorca-core/src/app_actor/fuse.rs:601-614`: for every new node the root chain is walked
  twice (`node_opaque` at `:1120` and again inside `refresh_opaque_subtree`), and
  `self.ivm.children(n).to_vec()` allocates a `Vec` even for leaves; steady-state replies pay
  one hash-chain walk per snapshot (depth up to `MAX_DEPTH` = 512). Acceptable but worth
  measuring on a 10k-node browser page; cache the chain result or skip the `to_vec` for empty
  children.
- `crates/gorca-core/src/app_actor/fuse.rs:1163` calls `sync_opaque()` before `b.upsert(row)` in
  the same node's `apply_one`. A node that leaves opacity in that step is re-matched by
  `opaque_leave` (`crates/gorca-core/src/plugin_port.rs:2272-2316`) against the *previous* row,
  potentially queueing a dirty watch id that the new row no longer matches; `background` does not
  re-check the `watched` map. Low likelihood (role/attribute changes coinciding with boundary
  exit), but moving `sync_opaque` after the upsert or re-checking watches in `background` removes
  the stale pending.

## Verified fixed / verified correct

- **M2-1 Document boundary: fixed (parent-present path).** Core
  `is_document_boundary_role` (`fuse.rs:243-248`) covers `Document`, `DocumentWeb`, `Iframe`;
  connector `decode::is_document_boundary` (`decode.rs:49-56`) covers raw `DocumentFrame` (82),
  `DocumentText/Email/Spreadsheet/Presentation` (92..=94, 96), `DocumentWeb` (95) and
  `InternalFrame` (28); `strategy::ancestry` pushes the boundary node before truncating
  (`strategy.rs:676-735`); `subtree` includes boundary rows but does not descend (`:745-800`);
  opacity is synced before upsert (`fuse.rs:1163-1166`, `plugin_port.rs:2190-2316`, `upsert`
  `hide_third` `:2115-2120`, `snapshot(hide_opaque)` `:2616-2639`, `jobs_for` `:2682-2733`);
  core tests `a_document_role_is_an_opaque_boundary_for_third_parties` and
  `a_child_row_is_opaque_until_its_ancestry_resolves` pass; connector
  `ancestry_and_subtree_stop_at_document_boundaries` passes; probe `under_doc_jobs=0` for a
  parent-carrying row. Caveat: R3-M1 parent-absent path.
- **M3-1 AccessibleId all fetch paths: fixed.** `fetch_node` always requests the property
  (`strategy.rs:117-130,173`), independent of `ATTRS`; `cache_dump` enriches decoded items bounded
  in count/concurrency (`:848-889`); tests in `strategy_ref_tests.rs` assert `raw.accessible_id`
  and `source_record.dom_id` on PRESENT/ATTRS/child snapshots/ancestry/subtree/cache dump; daemon
  `g23_watch_accessible_id_matches_an_application_row` (`plugin_local.rs:786-860`) now decodes
  real raw nodes via `RawAtspiNode -> snapshot_from_raw -> Row::from_snapshot` and passes.
  Caveats: R3-S2 cap/deadline, R3-S3 cost.
- **M3-2 independent optional grace: fixed.** `attrs_fut` and `accessible_id_fut` each race their
  own call against a watch-channel grace (`strategy.rs:99-130`); connector
  `slow_optional_calls_keep_each_other_s_result` passes (slow `AccessibleId` keeps `ATTRS`, slow
  `GetAttributes` keeps `AccessibleId`, each < 60 ms); `tests/harness/fakeapp.py:126-135,924`
  matches `Get:<property>` for hang policies without breaking method-only matching.
- **M3-3 partial LIGHT preserves attrs: fixed.** Mirror `merge_source_attrs`
  (`store/mod.rs:834-885`) carries `tag`/`class`/`aria_role`/author role and `dom_id` on partial
  replies; `FuseWriter` `row_attrs` (`fuse.rs:1130-1162`) does the same for the bridge row and
  its accessible-id watch; mirror test `a_partial_reply_keeps_the_attribute_derived_record_fields`
  and core `a_partial_reply_keeps_the_previous_row_attributes_and_watch` pass. Caveat R3-S1.
- **SF-4 app-scope input inert: fixed and consistent.** `declares_pass` returns false for
  `!scope.doc` (`plugins.rs:1269-1274`); `PluginScope.doc` carried from the opened scope
  (`:1402,1664,1705-1735`) and `inputs`/`input_watches` return empty/refuse for app scopes
  (`:2808-2816,2903-2907`); guide §2 and ADR-0031 12g say document-scope only; daemon
  `s2_app_scope_input_policies_are_inert_and_document_scope_declares_pass` passes (app false, site
  document scope true, app bridge has no policy); core terminal policy retirement test passes.
- **SF-1 probe-D residual: documented and honestly tested.** `sf1_pre_terminal_rows_can_run_one_third_party_job_until_the_terminal_fuses`
  asserts the one pre-terminal job and post-terminal quiescence; ADR-0031 12g reads
  "Partial / done with explicit limits"; no claim that the pre-terminal window is closed.
- **SF-2 gate honesty: improved.** G-25 renamed `g25_post_terminal_upserts_schedule_no_third_party_work`
  with an explicit partial comment; G-22 feeds rows and checks per-peer derivation isolation while
  labelled synthetic; G-23 labelled connector-decode + fake-app peer (no cross-process embed/portal
  dialog); G-21/G-24/G-25 limits stated in ADR-0031 12g. Tests do not overclaim what ran.
- **SF-3 matcher: fixed; wiring remains (R3-S5).** `exec_pattern_matches` is now the O(pattern ×
  argv) DP (`proc.rs:627-680`), preserving `Lit`, `Opt`, `Icon`, `Many` semantics, with
  `desktop_exec_placeholders_are_polynomial_on_long_argv`; trust note added at `:398-410`.
- **SF-5 second peer: backed by connector + daemon tests.**
  `a_second_peer_on_the_same_session_is_never_resolved` starts a second FakeApp on the same
  private session and asserts `resolve_ref`/`key_of_ref` refuse its bus name and keys stay on the
  first app; daemon `g22_each_application_peer_gets_its_own_scope` feeds rows to each bridge and
  checks derivation isolation (synthetic, annotated). Cross-process embed/portal fixture remains
  open (R3-S5).
- **SF-6 incremental opacity/reset order: fixed.** `set_opaque_delta`/`opaque_enter`/`opaque_leave`
  (`plugin_port.rs:2188-2316`); `FuseWriter::reset` clears indices/boundaries/opaque/row_attrs
  before `reopen_plugins` (`fuse.rs:718-755`), and `a_terminal_latch_survives_a_writer_reset_and_reopen`
  passes; no per-step full-subtree rebuild.
- **SF-7 evidence/terminal wiring: fixed.** `app_actor_publishes_evidence_and_terminal_to_directory_and_scope`
  passes in the full core suite: `Appeared` opens the app scope with evidence/same_uid and no
  terminal, a fused `Terminal` publishes `app_has_terminal`, re-announcement reopens with
  `has_terminal` and the directory fact stays sticky.
- **182dc242 desktop tests portable without weakening attestation.** Only tests changed;
  `desktop_attestation` logic is untouched except the DP matcher and doc comment. `proc::tests`
  run here with **no SKIP lines** (genuine trusted program and genuine installed desktop entry
  assertions ran); the helper searches candidates and `/usr/bin`, and `visible_skip` writes to
  `/dev/stderr` so a skip is visible in CI rather than a silent pass. Assertions for untrusted
  dir, spoofed `argv[0]`/later program, wrong program, interpreter script and bad field codes are
  retained.
- **571cd9f0 CI apt cleanup valid.** `ci.yml` parses as YAML (PyYAML) and both new blocks pass
  `bash -n`; `shopt -s nullglob`, quoted paths, `if` conditions under `set -e`, GNU `sed -E
  '/.../Id'`, and `apt-get -o Acquire::Retries=3 update/install` are valid; the Microsoft entries
  are disabled/removed in both jobs that run `apt-get`. The later `8146624b` change (keep published
  release assets instead of `--clobber`) is separately reasonable.
- **Hygiene:** added non-test lines contain no `unwrap`/`expect`/`panic`/`unsafe`, no blocking
  filesystem or `block_on` calls (grep of the commit diff; `proc.rs` fs reads are pre-existing dead
  code covered by the trust note); `xtask deps` (strings/legacy/hostfeature/secret) passes; full
  `gorca-core` lib (1711), `gorca-connector-atspi` lib (237), mirror store (42), daemon
  `plugin_local` (17) and targeted clippy pass. `cargo fmt --check` passes.

## Notes and residual gaps

- Workspace clippy and full `gorca-daemon --lib` were not rerun here (disk/RAM limits; targeted
  clippy on the changed crates and daemon integration tests passed). The r2 report's unrelated
  pre-existing `gorca-plugin-host` watch flake and the fix report's unrelated daemon
  `topology::tests::a_missing_rtkit_does_not_stop_the_arm` failure were not investigated in this
  round.
- Probe source `/tmp/gorca-review-030-r3-probe/src/main.rs` retained; its build target and the
  dedicated review target `/tmp/gorca-review-030-r3-target` were removed after the runs.
- Files touched by this review: only this report (plus reviewer memory); no code changed, no
  commit, no live session used.
