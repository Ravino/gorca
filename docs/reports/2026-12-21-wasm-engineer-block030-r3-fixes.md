# Block 0.3.0 R3 review fixes (0.3.1)

Date: 2026-12-21. Agent: wasm-engineer. Input: `docs/reports/2026-12-21-reviewer-block030-r3.md`
(r3 FAIL, R3-M1 must-fix). Base commit `0024a7ad`/HEAD `6c9903db`; no commit made. No live
session used; no release/CI files touched.

## R3-M1 (must-fix): parent-absent snapshots no longer clear Document opacity

- **Core `FuseWriter`** (`crates/gorca-core/src/app_actor/fuse.rs`):
  - `FusedNode.parent_known` records whether any snapshot carried `PropMask::PARENT`.
  - `apply_one` only takes `snap.parent()` when `have` contains `PARENT`; otherwise it keeps the
    previous `snap_parent`/`parent_known` (a focus/LIGHT refresh cannot erase a known parent). A
    new node without `PARENT` is unresolved unless it is `AppInfo.root` (passed via new
    `FuseWriter::set_app_root`, wired from `AppIdentity` in `app_actor.rs`).
  - `node_third_opaque` fails closed for any node whose ancestry is unresolved (`!parent_known`
    and not the announced root); a chain through an unfused parent stays opaque; the private
    window walk also sees the preserved parent.
  - Opacity is refreshed when `parent_known` changes; T3 jobs/watch matches remain suppressed
    because `sync_opaque` runs before `upsert`.
- **Connector/masks** request `PARENT` wherever a reply can create/update fused ancestry:
  - `FOCUS_FIELDS` and `FOCUS_FIELDS_LAZY` (`present/flow.rs`), `STATE_READ`, `PRESENT`
    info fetches (`commands/handlers.rs`), prefetch `LIGHT` (and `ANCESTORS`) in
    `gorca-mirror/src/fill/prefetch.rs`.
  - `strategy::fetch_node`: `PARENT` is set in `have` only when the parent resolved to a key or
    the node is the application root; a foreign/absent parent ref on a non-root leaves `PARENT`
    out (fail-closed). Cache-dump items with foreign/cyclic parents likewise drop `PARENT`
    (`fetch/items.rs`).
- **Regression (exact probe A/B/2)** in
  `crates/gorca-core/src/app_actor/tests.rs::parent_absent_replies_keep_document_opacity_and_unresolved_children_opaque`
  (public `AppActor` + fake T3 `PluginService`, `on_fill_reply(BackendReply::Node)`):
  - page row under a fused `DocumentWeb`: parent-absent reply with/without ATTRS → `jobs=0`;
  - child-before-root without `PARENT` → `jobs=0`;
  - control: ordinary chrome row unresolved without `PARENT` (`jobs=0`), a `PARENT` reply
    resolves it (`jobs=1`), a later parent-absent refresh keeps it visible (`jobs=2`).
  - Fuse test helpers (`snap`, `snap_attrs`, `snap_of`, `snap_custom`, `snap_recorded`, reader
    `snap`) now mark real `PARENT`-carrying replies.

## Should-fix done

- **R3-S1 stale row attributes / sticky `dom_id`**:
  - `FuseWriter::invalidate(key, seq, mask)` and `invalidate_all` drop preserved `row_attrs`
    fields named by the invalidation (`ATTRS` → tag/class/aria_role/dom_id; `ACCESSIBLE_ID` →
    dom_id), sequence-aware.
  - New `PropMask::ACCESSIBLE_ID` (`gorca-model/src/node.rs`): set by the connector when the
    `AccessibleId` property was actually answered (even empty); timeout or unsupported property
    (`caller::accessible_id_of` now returns an error, not `Ok(None)`) leaves it out. Core row
    preservation and mirror `merge_source_attrs` treat an `ACCESSIBLE_ID` reply as authoritative
    (clears `dom_id`) and carry `dom_id` independently of an `ATTRS` invalidation.
  - `PropertyChange` detail `accessible-id` maps to `ACCESSIBLE_ID`
    (`gorca-dbus/src/drain/map.rs`); `EVENTED` includes it.
  - `PluginBridge::upsert` now updates `watched`/`vact`/`vgroup` maps before invalidating live
    tokens, so a row that no longer matches a watch does not queue one more job on the old watch.
  - Tests: `fuse_tests::invalidation_drops_stale_class_and_dom_id_until_a_full_reply_returns`,
    `fuse_tests::accessible_id_read_clears_dom_id_and_absent_read_preserves_it`,
    `store::tests::a_partial_reply_clears_dom_id_only_on_an_authoritative_accessibility_id_read`.
- **R3-S2 cache-dump enrichment budget/cap**:
  - `DUMP_ID_BUDGET = 50 ms` overall budget for `AccessibleId` lookups (`id_dl` clamped to `dl`);
    `dump_id_lookups` caps at `MAX_DUMP_ID_LOOKUPS = 512` (documented limit; items beyond it lack
    `dom_id` until a later fetch).
  - Tests: `strategy::tests::dump_id_lookups_are_capped_at_512_items`,
    `strategy_ref_tests::cache_dump_enrichment_is_bounded_by_count_and_its_own_budget`
    (600-item dump: ≤512 enriched, tail never enriched; hanging property 100 ms completes
    well under 600 ms and leaves items without ids).
- **R3-S4**: connector `decode::is_document_boundary` comment now states the raw-role stop is
  conservative and core semantic opacity is the enforcement in both directions.
- **R3-S6 (partial)**: `refresh_opaque_subtree` avoids a `Vec` allocation for leaves; watch-map
  order fix above removes the stale pending on row match removal. `sync_opaque` stays before
  `upsert` (required so newly opaque rows never schedule T3 work).

## Verification (after final edits; fresh target `/tmp/gorca-wasm-r3-target`, debuginfo off)

- `cargo test -p gorca-core --lib -- app_actor::` → **79 passed**, 0 failed (includes R3-M1 probe
  regression and 23 fuse tests).
- `cargo test -p gorca-core --lib -- reader::tests::` → **70 passed**, 1 ignored.
- `cargo test -p gorca-connector-atspi --lib -- fetch::strategy` → **32 passed**, 0 failed.
- `cargo test -p gorca-mirror -- store::tests` → **43 passed**; `--test prefetch_behaviour` →
  **30 passed**.
- Earlier full runs before the host crash: `gorca-core --lib` 1713 passed + 1 load-sensitive
  `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` timing failure (reran alone:
  pass, 0.44 s); `gorca-connector-atspi --lib` 240 passed, 4 ignored; `gorca-mirror` all 129
  passed; `gorca-dbus` 33 passed; `gorca-plugin-host` 116 + integrations passed;
  `gorca-plugin-sched` 21 passed; workspace `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- Not run this round after the crash: xtask `deps`/`strings`/`legacy`, full workspace gate (per
  coordinator instruction another agent runs it), daemon `plugin_local` integration test.

## Remaining / notes for owners

- **R3-S3 (3 ms optional grace per fetch)** not tuned: needs G-17 scale / G-25 keypress ΔP99
  measurement (fake-app/GTK, hung `AccessibleId`); left as documented residual.
- **R3-S5 / owners**: desktop attestation still unwired dead code (`proc.rs`); G-21 desktop/
  interpreter integration, G-24 synthetic `/proc` flatpak tree and live flatpak probe, G-25
  pre-terminal storm/keypress ΔP99, G-17 scale, startup adoption, cross-process peer/embed
  remain open as ADR-0031 12g states.
- **R3-S4 residual**: raw `DocumentFrame` with author `xml-roles="button"` is a connector
  conservative stop but core semantic opacity does not mark it boundary; focus-reached children
  are still fail-closed until a `PARENT` chain resolves, then visible to T3. Documented, not
  aligned further (`fetch` masks do not carry `ATTRS` on ancestry/subtree).
- Pre-existing/load-sensitive gate: `gorca-core` `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time`
  can exceed its bound under concurrent load on this host.

## Post-gate fix (2026-12-21)

- `cargo fmt --all` applied; `cargo fmt --all -- --check` clean.
- `crates/gorca-core/tests/secret_x5_x6.rs::snap_of` now marks `PropMask::PARENT` like a real
  connector reply with a parent read. The scripted connector's fixture previously set `parent`
  without the `PARENT` bit, so the new fail-closed `apply_one` dropped parent links and the X6
  modal/password ancestry walk never saw the password (the three reported tests timed out at
  `wait_until("... secret")`). This is a fixture realism fix, not a weakening of the secret
  assertions. `cargo test -p gorca-core --test secret_x5_x6` → 10 passed, 0 failed; repeated ten
  times, all 10/10 passed (`x6_verified_shell_lock_prompt_shape_is_secret_at_core_pipeline`,
  `x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret`,
  `x6_fetch_with_missing_intermediate_parent_fails_closed` included).
- Repeat runs exposed a separate pre-existing test race in
  `x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret`: it read `speech.texts()` right
  after `wait_presented`, but `PresentationSink::record` runs inside `Reader::handle` before the
  runtime loop submits the Speak effect, so the record can be observed first (1/8 failures at the
  speech assertion). Added `Rig::wait_speech` (same 5 s poll as `wait_presented`, assertion
  kept); 10 consecutive suite runs then passed 10/10 each.
