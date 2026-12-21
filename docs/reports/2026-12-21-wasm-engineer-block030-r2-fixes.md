# Block 0.3.0 r2 review fixes (wasm-engineer)

Date: 2026-12-21
Input: `docs/reports/2026-12-21-reviewer-block030-r2.md` (5 must-fix, 7 should-fix).

## Must-fix fixed

- **MF-1 (M2-1) `SemRole::Document` boundary.**
  - `crates/gorca-core/src/app_actor/fuse.rs`: `is_document_boundary_role` treats
    `Document`, `DocumentWeb` and `Iframe` as opaque boundaries for third parties; one boundary
    helper is used on every snapshot.
  - `crates/gorca-connector-atspi/src/decode.rs`: `is_document_boundary(raw)` uses the semantic
    engine role mapping of the raw AT-SPI role (`DocumentFrame` 82, `DocumentWeb` 95,
    `InternalFrame` 28, etc.); `fetch/strategy.rs` uses it in `ancestry` and `subtree`.
  - Regression: core `a_document_role_is_an_opaque_boundary_for_third_parties`
    (T3 sees no Document subtree / no job; first party sees it); connector
    `ancestry_and_subtree_stop_at_document_boundaries` with the fake app `review` build tree
    using raw roles 95, 82 and 28 (ancestry includes the boundary row then stops truncated;
    subtree includes boundary rows but does not descend; a boundary root is not expanded).

- **MF-2 (M2-2) ancestry bound + pre-upsert opacity.**
  - `ancestry` pushes the boundary node itself before breaking (`level > 0`), so the core can
    fuse the boundary and descendants.
  - `FuseWriter::apply_one` computes node opacity before `bridge.upsert`; a node is opaque while
    its snapshot-parent chain is unresolved or reaches a document boundary (`node_third_opaque`,
    fail closed); structural changes re-walk the subtree, steady-state replies walk only the
    chain. `sync_opaque()` applies the incremental opaque delta (`set_opaque_delta`) before the
    row upsert. Children arriving before their boundary root run no third-party job; once the
    non-document parent fuses they become visible and derive.
  - Regression: core `a_child_row_is_opaque_until_its_ancestry_resolves` (probe B: child first
    jobs=0; change jobs=0; DocumentWeb root fuses jobs=0; control generic parent resolves and
    derives); connector boundary test above.

- **MF-3 (M3-1) AccessibleId in all fetch paths + real connector g23.**
  - `fetch_node` always requests `org.a11y.atspi.Accessible.AccessibleId` in parallel with the
    required calls, independent of `PropMask::ATTRS` (default/PRESENT/LIGHT/ancestry/subtree/
    siblings/child snapshots).
  - `cache_dump` enriches up to `MAX_DUMP_ID_LOOKUPS = 512` decoded items with concurrency
    `DUMP_ID_CONCURRENCY = 8` (bounded cost), keeping `truncated`.
  - `crates/gorca-daemon/tests/plugin_local.rs`: `g23_watch_accessible_id_matches_an_application_row`
    now decodes real raw AT-SPI nodes (`RawAtspiNode` raw roles 23/43 + `AccessibleId`) through
    `gorca_connector_atspi::snapshot_from_raw` -> `Row::from_snapshot` (sem-atspi normalise), not
    a hand-filled `Row`.
  - Regression: connector tests assert AccessibleId/`dom_id` on PRESENT, ATTRS, child snapshots,
    ancestry, subtree and cache dump (`fetch_asks_for_attributes_only_when_wanted`,
    `child_snapshots...`, `ancestry_climbs...`, `subtree_is_breadth_first...`,
    `cache_dump_decodes...`).

- **MF-4 (M3-2) independent optional-call grace.**
  - `fetch_node` races `GetAttributes` and `AccessibleId` independently against their own grace
    after the required calls (`watch::channel`), instead of one `join!` gating both.
  - `tests/harness/fakeapp.py`: `HangPolicy.applies(member, args)` also matches
    `"Get:<property>"` so a test can delay only `Get:AccessibleId`.
  - Regression: `slow_optional_calls_keep_each_other_s_result` (slow AccessibleId keeps
    `ATTRS`; slow GetAttributes keeps `AccessibleId`; both <60 ms).

- **MF-5 (M3-3) partial LIGHT reply preserves row attrs.**
  - `crates/gorca-mirror/src/store/mod.rs`: `merge_source_attrs` preserves `tag`, `class`,
    `aria_role` when ATTRS was not in the reply and preserves `dom_id` when omitted (unless
    ATTRS was invalidated).
  - `FuseWriter` keeps `row_attrs` per node and fills omitted attribute-derived row fields on a
    partial reply; `Row::from_record`/`Row::from_snapshot` added.
  - Regression: mirror `a_partial_reply_keeps_the_attribute_derived_record_fields`; core
    `a_partial_reply_keeps_the_previous_row_attributes_and_watch` (merge_probe: class/dom_id
    preserved; accessible-id watch still matches and derives after the partial refresh).

## Should-fix handled

- **SF-1 (probe D residual):** documented explicitly in ADR-0031 12g status and tested by
  `sf1_pre_terminal_rows_can_run_one_third_party_job_until_the_terminal_fuses`: a pre-terminal
  watched row can run one T3 job before the first Terminal row; after Terminal the fact is
  retracted and later changes schedule nothing. No reliable pre-terminal terminal detection
  exists in core without 12h/SS-5.
- **SF-2:** ADR-0031 12g status changed from Done to explicit partial limits and gate table
  notes for G-21..G-25; G-25 test renamed/annotated
  (`g25_post_terminal_upserts_schedule_no_third_party_work`); G-22 now feeds rows and checks
  per-peer derivation, commented as synthetic (not two-process); G-23 now real connector path
  + core/connector boundary tests; G-21/G-24 limits stated.
- **SF-3:** `exec_pattern_matches` rewritten as O(pattern × argv) DP (was exponential with
  multiple `%U`/`%F`) + regression
  `desktop_exec_placeholders_are_polynomial_on_long_argv`; `desktop_attestation` doc carries the
  explicit wiring trust note: `argv[0]` is attacker-chosen under `execve`, wiring must pass the
  kernel-verified `/proc/<pid>/exe` (or pid+start via the helper) and require same device/inode,
  and filesystem reads must run off the async executor under a deadline (owner/LPE item).
- **SF-4:** app-scope `[[input]]` / `[[pass-keys]]` explicitly unsupported and inert:
  `PluginRuntime::declares_pass` returns false when `!scope.doc`; `PluginScope` tracks `doc` and
  returns no `inputs`/`input_watches` for an application scope; `end_third_parties` recomputes
  and retires third-party node policies; guide §2 and ADR-0031 status say document scopes only.
  Regression: daemon test `s2_app_scope_input_policies_are_inert_and_document_scope_declares_pass`
  (app false, site document scope still true, app bridge has no policy) and core
  `a_terminal_node_retires_third_party_input_policies`.
- **SF-5:** connector test `a_second_peer_on_the_same_session_is_never_resolved` starts a
  second FakeApp on the same isolated session, checks `resolve_ref`/`key_of_ref` refuse its bus
  name and count foreign refs, and subtree/ancestry keys stay on the first `AppId`; hostile_refs
  invariant retained. Daemon g22 feeds separate rows to each peer bridge and checks derivation
  isolation.
- **SF-6:** opacity updated incrementally (`set_opaque_delta` with added/removed delta sets;
  steady-state apply_one is O(depth), subtree walk only on structural/opacity changes); `reset`
  clears boundaries/opaque state before `reopen_plugins`, which now passes the empty new set.
  Regression: `a_terminal_latch_survives_a_writer_reset_and_reopen` (also covers reopen scope
  `has_terminal`, SF-7).
- **SF-7:** `app_actor_publishes_evidence_and_terminal_to_directory_and_scope`: Appeared writes
  evidence/same_uid to `MirrorDirectory` and opens app scope with evidence/same_uid/no terminal;
  a fused Terminal row publishes `app_has_terminal`; re-announced Appeared reopens the scope
  with `has_terminal` and the directory fact is sticky.

## Verification (dedicated `CARGO_TARGET_DIR=/tmp/gorca-r2-fix-target`, debuginfo off, incremental off)

- `rustfmt --edition 2024` on all changed Rust files.
- `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test -p gorca-mirror --lib store::tests`: 42 passed.
- `cargo test -p gorca-core`: lib 1711 passed, 10 ignored; pipeline 7, pointer 9,
  secret_x5_x6 10 passed; app_actor subset 76 passed.
- `cargo test -p gorca-plugin-host`: all suites passed (lib 116 passed; audit/handoff/runtime/sdk
  suites passed; 0 failed).
- `cargo test -p gorca-connector-atspi`: lib 237 passed, 4 ignored; harness_focus 4 passed;
  path_table_rss 1 passed. New strategy/proc tests 21/21 and 21 passed (2 ignored live probes).
- `cargo test -p gorca-daemon --test plugin_local`: 17 passed;
  `plugin_local_logs`: 1 passed; `plugin_runtime`: 18 passed, 1 ignored; `e2e`: 9 passed.
- `cargo test -p gorca-daemon --lib`: 207 passed, 1 ignored, **1 unrelated failure**
  `topology::tests::a_missing_rtkit_does_not_stop_the_arm` (`left: "fifo:15", right: "none"` at
  `crates/gorca-daemon/src/topology.rs:1151`, environment RT/scheduling; not touched by this
  change).
- `cargo run -p xtask -- deps`, `strings`, `legacy`, `build-ext`: all ok (48 workspace crates,
  330 packages; strings 1230 literals/254 allowed; no legacy API).

## Remaining / risks

- Pre-terminal T3 window (probe D) remains by design until 12h/SS-5; documented and tested.
- App-scope `[[input]]` is inert, not consumed by the app actor; guide/ADR/daemon now agree.
- Desktop attestation remains dead/unwired and must be wired with verified executable identity
  and off-executor filesystem checks (owner/LPE note in `proc.rs`).
- G-21 desktop/interpreters integration, G-24 synthetic `/proc` flatpak tree, G-25 pre-terminal
  storm/keypress ΔP99 and startup adoption are still open; ADR-0031 12g status is partial.
- Shared test harness `tests/harness/fakeapp.py` gained `Get:<property>` hang matching (needed
  for MF-4).
- No commit, no release/CI files touched, no live session used; dedicated target cleaned after
  verification. Results and reviewer report preserved.
