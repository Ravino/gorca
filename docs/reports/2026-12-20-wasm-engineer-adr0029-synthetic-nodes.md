# ADR-0029 synthetic nodes: implementation report (2026-12-20)

Agent: wasm-engineer. Scope: implement ADR-0029 SN-1 (virtual containers), virtual buttons on
the same mechanism, SN-TG1 manifest slice, WIT 0.11 host bindings, manifest/manifest data,
config/commands/i18n, tests. No commits; no live-session writes.

## What landed

- **Model** (`crates/gorca-model/src/synth.rs`, re-exported from `lib.rs`): `SynthKey` (owner FNV
  slot + anchor hash + local id), `SynthKind::{Container, Button}`, `SynthInfo`, `SynthRole`
  codes 1–4, 16–22, `MemberSpec`, `SpanSpec`, `VGroupSpec`, `SynthState`/`SynthNode`, bounds
  (`MAX_VGROUPS_PER_OWNER` 64, `MAX_SYNTH_NODES` 256, `MAX_VGROUP_MEMBERS` 256,
  `MAX_SYNTH_DEPTH` 2). `NodeData.synth` and `NodeView::synth()` carry the identity; WebDoc
  counts synthetic nodes (`synth_nodes()`), maintained through insert/patch/free.
- **Manifest and host** (`gorca-plugin-host`): `[permissions.structure] roles`, `[[vgroup]]`
  parsing in v3 (`parent` watch/selector, `id`, `role` from the granted roles, catalog `name`
  — required for `region`, optional for other roles — `span` range/until/set), closed-schema and
  version/grant/selector/duplicate checks. WIT `structure::Host`: `group`/`ungroup` decode
  node targets and spans, verify handles and limits (16 offers/call), buffer `Effect::Group` /
  `Effect::Ungroup`.
- **Bridge resolution** (`gorca-core/src/plugin_port.rs`, `gorca-doc/.../fuse.rs`): manifest and
  guest declarations are resolved natively on every children change (`groups_for`), T3 advisory
  / skipped, T3-trusted tainted, T2 built; SN-1 contiguity, SN-2 nesting ≤ 2 and overlap,
  SN-4 secret subtree and third-party opaque check, SN-6 bounds, SN-7 role/name checks. Guest
  effects admitted under the call token, withdrawn by `ungroup`, dropped on token loss/mask.
  `[plugins] synthetic` gate via `PluginService::structure_enabled`; dirty parents flow through
  `FuseStage` (`SemLookup::{groups, structure_parents, has_structure}`).
- **Writer** (`gorca-core/src/doc_actor/translate.rs`): structure pass after fusion/vacts.
  Containers are ordinary nodes of their role with `SYNTHETIC` flag and a fused entry
  (category feed is the same as every node — `D`/`L`/`I` find them in the publish revision);
  stable DocNodeIds for members and containers, re-anchor on parent changes, dissolve hoists
  members back, `List` only when every member is `Cat::LIST_ITEM`; nested containers deepest
  first, then parent sync; buttons from first-party `show = button` offers follow the host and
  leave on withdrawal. No markers/anchors on containers.
- **Config / commands / i18n**: `[plugins] synthetic = false`, `report.synthetic_structure = false`
  (QS-2; stored, schema rows, overlay, save/reload); `report.synthetic_structure_toggle` (unbound)
  with `CmdSyntheticStructureOn/Off`, en/ru catalog keys, settings labels/help. At startup the
  daemon builds containers only when both `[plugins] synthetic` and `report.synthetic_structure`
  are true (`wire_plugins`).
- **SN-TG1**: `plugins/telegram-web/manifest.toml` adds `[permissions.structure] roles =
  ["region"]`, selector 20 `Transition`, `[[vgroup]]` on watch 5 (`messages-layout`) id 1,
  `span = { until = { first = "first-child", stop = 20 } }`, name `vgroup.chat_header`
  (en/ru messages); rebuilt plugin package and `plugins/pins.txt`.
- **Prerequisite category feed**: verified the existing regression test
  `doc_actor::translate::tests::roles_that_arrive_as_facts_after_the_load_reach_the_quick_nav_categories`
  passes; synthetic nodes use the same meta/SetProps path and are covered by new quick-nav tests.

## Verification

Commands run with `. ./env.sh` and `CARGO_TARGET_DIR=/tmp/we-target CARGO_INCREMENTAL=0`:
- `cargo fmt --all -- --check` — clean.
- `cargo clippy -p gorca-core --lib -p gorca-model --all-targets -p gorca-plugin-host --all-targets -p gorca-config --all-targets -p gorca-doc --all-targets -p gorca-i18n --all-targets -- -D warnings` — clean for these crates
  (workspace `-p` loop: model, plugin-host, config, doc, i18n clean; core lib clean). Remaining
  workspace clippy failures are in `crates/gorca-core/src/chooser/s6.rs` and
  `crates/gorca-daemon/tests/control_server.rs` from concurrent M15a work (not touched here).
- `cargo test -p gorca-core --lib` — 1403 passed, 0 failed, 6 ignored (full run before final
  style-only clippy edits; targeted reruns after: synthetic container/list, virtual button,
  plugin_port 36 tests, command spec pass).
- `cargo test -p gorca-config --lib` — 178 passed; `cargo test -p gorca-doc --lib` — 32 passed.
- `cargo test -p gorca-plugin-host --lib package::tests::` — 27 passed; new
  `vgroup_tables_parse_in_manifest_v3_and_are_refused_when_bad` covers valid/unnamed roles,
  role/grant/version/duplicate/selector/span refusals.
- `cargo test -p gorca-daemon --test plugin_runtime the_telegram_manifest_groups` — passed (real
  Telegram wasm plugin, manifest `[[vgroup]]` resolves the constructed header run to a region
  named "Chat header").
- `cargo test -p gorca-daemon --lib` — 183 passed, 1 failed: unrelated
  `topology::tests::a_missing_rtkit_does_not_stop_the_arm` (`fifo:15` vs `none`, host scheduling
  environment).
- `cargo run -q -p xtask -- legacy` — ok; `deps`/`strings` — only pre-existing violations in
  `crates/gorca-core/src/chooser/s6.rs` (env::var and literals, not this change); our stage
  literal `synthetic nodes` added to `xtask/strings.allow`.
- `cargo run -q -p xtask -- build-ext --dest /tmp/we-ext` — both extensions built.
- Private-session tests not run (no D-Bus/AT-SPI surface added).

## New tests

- `gorca-model`: key/role round trips.
- `gorca-plugin-host`: manifest `[[vgroup]]` parse/refusals; Telegram manifest (3 selectors, 1
  vgroup, roles).
- `gorca-core` bridge: until/range/contiguous-set, T2/T3/T3-trusted taint, advisory, gate,
  secret, opaque, partial overlap, nesting depth 2, duplicate spans, guest admission/withdrawal.
- `gorca-core` translator: container insert/re-anchor/dissolve id preservation and quick-nav;
  list item requirement and nesting; virtual button add/withdraw.
- `gorca-daemon`: SN-TG1 manifest group resolution.
- Config: two new rows, defaults false, overlay/save/load; command table/chooser counts.

## Remaining / gaps

- **Runtime report toggle:** `report.synthetic_structure_toggle` updates effective config and
  persists it, but does not rebuild already-open documents; the startup gate reads the setting
  once. Dissolve-all on toggling off while running is not wired.
- **`explain`:** synthetic attribution (`SynthInfo` plugin/owner/taint) is stored on the node
  data but no node-level explain output names it yet.
- **Guest wasm structure fixture:** guest `structure.group`/`ungroup` decoding is implemented and
  bridge-admitted; no rebuilt fixture wasm exercises `HostState::group` through the runtime.
- **Metrics SM-1..SM-4:** not benchmarked; correctness bounds are tested, no latency numbers.
- **SN-TG1 fixture:** `tests/fixtures/web/telegram-a-open-chat.json` has one header child before
  `div.Transition`, so the group is refused there (needs ≥ 2 members); a fresh live dump with the
  full header (QS-1) is still needed for an on-fixture assertion.
- `report.synthetic_structure` default is OFF per owner QS-2; ADR body §2.4 still says default
  true (QS-2 decides false; implementation follows QS-2). ADR status left Proposed; implementation
  note updated.
