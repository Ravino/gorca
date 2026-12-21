# Block 0.3.0 review fixes (ADR-0031 12d–12g)

Date: 2026-12-21. Owner: wasm-engineer. Input: `docs/reports/2026-12-21-reviewer-block030.md`
(verdict FAIL, 3 must-fix, 7 should-fix, 6 nits). No commit; no live-session interaction. Tests
ran in `/tmp/wasm-fix-target` with debuginfo off and incremental off; results below.

## Must-fix

### M1 — terminal fail-closed (AP-3 / G-28)

- `crates/gorca-core/src/plugin_port.rs`: `app_has_terminal` now gates every third-party path —
  `mark_dirty`/`third_sees`, `jobs_for`, `interactive`, `background`, `upsert` (watch/vact/vgroup
  matches), `set_opaque` left branch, `refresh_vacts` (manifest and guest), `policy_for`,
  `input_matches`, `groups_for`, `admit` (all reply bodies), and `admit_done` (early drop plus
  target filtering to still-watched nodes and non-opaque reads). `end_third_parties` drops live
  tokens/retracts facts, clears pending/inflight/vact/group/extent claims and cancels the runner.
  New `ScopeRunner::cancel_third_parties` default hook; daemon `PluginScope` implements it by
  marking third-party plugins `ended`, removing/cancelling their queued jobs, dropping warm and
  synthetic work, and ignoring late replies/faults; first-party plugins are unchanged.
- `crates/gorca-core/src/app_actor/fuse.rs`: sticky `terminal_seen` latch set on a `Terminal` row,
  propagated into `ScopeSpec.has_terminal` on `set_plugins`/`reopen_plugins`/reset, and exposed
  through `FuseWriter::has_terminal`; `app_actor` publishes it to the Directory and passes it in
  the `ScopeSpec`. `crates/gorca-core/src/directory.rs` stores evidence, same-uid and terminal
  facts per app. `commands/input_profile.rs` carries them in `ScopeInfo` so the toggle's
  `declares_pass` sees T3 app plugins (S2).
- Regression tests: core `plugin_port::tests::ap3_an_in_flight_third_party_reply_is_dropped_after_a_terminal`,
  `a_reply_for_a_target_behind_a_new_boundary_is_dropped`, `g25_a_terminal_storm_never_schedules_a_third_party`;
  app fuse `a_terminal_node_ends_third_party_work_and_is_reported_in_the_scope`; daemon
  `g28_a_terminal_application_scope_keeps_third_party_plugins_off` (scope with terminal refuses
  T3; in-flight job dropped; later change schedules nothing).

### M2 — application `Boundary::Document` / `Boundary::Peer` (AS-3, G-23)

- `crates/gorca-core/src/app_actor/fuse.rs`: tracks embedded document roots (`SemRole::DocumentWeb`
  and `Iframe`) and computes their whole subtrees as the opaque set (`opaque_set`); `sync_opaque`
  feeds `PluginBridge::set_opaque` on every step and `reopen_plugins` passes it at open. Rows,
  watches, facts, actions, groups and input rows in those subtrees are hidden/retracted from T3;
  first-party plugins still see them. A watched row moved under a document later loses its fact.
- `Boundary::Peer`: the connector's existing foreign-bus-ref cut (`fetch/items.rs` drops foreign
  GetItems entries and foreign parents; `strategy` ancestry/dump tests) is the per-peer boundary:
  one app actor/scope per AT-SPI peer, foreign peer references never enter the tree. No separate
  peer registry was added.
- Regression tests: app fuse `a_third_party_app_plugin_never_sees_an_embedded_document_subtree`
  (T3 vs first party, snapshots, retraction on move) plus existing connector
  `foreign_refs_are_dropped_and_counted`, `hostile_refs_are_dropped_and_counted`. Guide/README
  claims corrected where needed (embedded documents opaque; terminals/system scopes off).

### M3 — `[[watch]] accessible-id` for applications (AP-8)

- Connector reads AT-SPI `AccessibleId`: `fetch/caller.rs::accessible_id_of` does a bounded
  `Properties.Get(org.a11y.atspi.Accessible, AccessibleId)` (MethodError = none, timeout/dead
  connection = error); `fetch/strategy.rs` requests it in the `ATTRS` grace batch and keeps it
  even if `GetAttributes` failed or timed out; `decode.rs::source_record` injects it as the
  `accessible-id` neutral attribute unless already present; `gorca-sem-atspi` parses
  `accessible-id` (`attrs.rs`, `WANTED_ATTRS` 43), `normalise` maps `id` (document) or
  `accessible-id` (application, even without ATTRS) to `dom_id`; `Row`/`watch_hits` already map
  `dom_id` to `accessible-id`.
- Tests: `gorca-sem-atspi` `accessible_id_is_kept_as_dom_id_and_html_id_wins`; connector
  `source_record_carries_accessible_id_into_dom_id` and fakeapp strategy
  `fetch_asks_for_attributes_only_when_wanted` asserts `raw.accessible_id == "fake-5"` and
  `source_record.dom_id == "fake-5"`; daemon `g23_watch_accessible_id_matches_an_application_row`
  (app plugin with `accessible-id = "ticket-1"` derives only on the matching row and
  `attr("accessible-id")` returns it).

## Should-fix

- **S1 MV-9 fail-closed:** `package.rs` `validate` refuses a third-party `app-module` when
  `scopes` is `None` with rule `MV-9`; `mv9_check.rs` adds
  `mv9_missing_system_scopes_refuse_an_app_package` (check and trust).
- **S2 input toggle:** `ScopeInfo`/`input_addon_declares` carry evidence, same-uid and
  `has_terminal`; core `the_toggle_scope_carries_the_third_party_application_evidence` captures
  the `ScopeSpec`; daemon `s2_declares_pass_sees_a_third_party_application_plugin` runs a real
  T3 v3 app plugin declaring `input-policy`/pass-keys and asserts Ordinary true, terminal false,
  unverified false.
- **S3 `--ext-dev`:** removed from the guide and scaffold README; loop is
  `gorca plugin build --install --trust` with temporary `XDG_DATA_HOME`/`XDG_CONFIG_HOME`.
- **S4 gates G-21..G-25 / AP-2:**
  - G-21: connector `g21_identity_matrix_rejects_spoofs_and_keeps_the_canonical_exe_path`
    (copy/spoofed argv0/comm/cmdline vs genuine `Exe` canonical path), existing copy/unshare
    tests, sysscope `g21_identity_evidence_matches_its_selector_forms`, hardened desktop
    attestation tests (`desktop_attestation_requires_root_owned_entries_and_matching_argv`,
    `desktop_exec_matches_only_the_attested_program_and_arguments`) cover user-writable dirs,
    spoofed `app-gnome-*` scope/argv, quoted Exec and fixed interpreter arguments.
  - G-22: daemon `g22_each_application_peer_gets_its_own_scope` (two synthetic peers, scopes
    independent, one matching each/both).
  - G-23: M2 tests above plus connector foreign-ref tests.
  - G-24: connector `g24_flatpak_proxy_peer_uses_info_and_scope_not_program_name`, tightened
    `flatpak_identity` to exact `app-flatpak-<id>-<n>.scope`, and ignored
    `live_flatpak_proxy_probe` (`GORCA_FLATPAK_PID`).
  - G-25: bridge `g25_a_terminal_storm_never_schedules_a_third_party` (10k terminal updates, 0
    new jobs) and existing AP-2 document test; guide/ADR/report now state explicitly that
    application rows carry native content in `name` (`Row.text` is empty), so AP-2 text-only
    applies to document rows and native name changes derive. Keypress ΔP99 was not measured.
- **S5 desktop attestation:** rewrote `proc::desktop_attestation` internals: `Exec=` parser
  with quoting/escapes and `%f/%F/%u/%U/%i/%c/%k/%v/%m/%%` field codes (unknown codes refused);
  matcher requires trusted absolute `argv[0]` equal to the program, fixed arguments in order,
  wildcard field codes bounded, exact match when no placeholders; desktop dirs/files must be
  real, root-owned, non-group/world-writable; scope parser handles `app-<launcher>-<id>-<n>.scope`
  including `gnome-`/`kde-`, exact numeric suffix, validated desktop id. Still **not wired**
  into `verified_evidence` because the connector lacks the `interpreters` list; kept
  `#[allow(dead_code)]` with an explicit comment and unit tests.
- **S6 RS-1:** `residency::ActivationCounter` decays with a 24 h half-life, saturates at 1024,
  decays on each note; daemon `ActivationLedger` keeps counts per id across entry reloads; only
  entries that actually opened (after T3 cap of 8 and successful actor start) are noted; planner
  is explicitly documented as diagnostics-only until startup adoption is wired. Tests:
  residency `rs1_activation_counter_decays_caps_and_orders`, daemon
  `s6_rs1_counts_only_opened_entries_and_survives_a_reload`.
- **S7 startup notices:** `Reader.startup_plugin_notices` queues `PluginNotice` until the first
  startup settings load, drained after `StartupNotice` with the loaded `report.addon_*` fields;
  core `startup_addon_notices_wait_for_the_settings_snapshot` covers silent off, spoken default
  and queued trust-unusable.
- **Nits fixed:** N2 `tools/build-plugins.sh` always removes stale `dist/<id>/i18n`; N4
  `sdk_cmd`/`write_tree` refuse symlinked output directories/components; N6 v7 fixture comment.
  N1/N3/N5 remain as noted in the review (acceptable/performance-only).

## Verification

All commands run under `CARGO_TARGET_DIR=/tmp/wasm-fix-target`, `CARGO_PROFILE_*_DEBUG=0`,
`CARGO_INCREMENTAL=0`, after `. ./env.sh`.

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test -p gorca-plugin-host` — green (lib 116; audit 4+3+2+1; handoff 12; mv9_check 2;
  placement 3; runtime 25; sdk_cli 3).
- `cargo test -p gorca-config` — green (lib 182; control_plans 11; migration 11).
- `cargo test -p gorca-sem-atspi` — green (lib 71; corpus 1; evidence 1; quirks 6; sweep 2).
- `cargo test -p gorca-connector-atspi` — green (lib 233, 4 ignored; harness_focus 4;
  path_table_rss 1); includes private-session fakeapp ATTRS test.
- `cargo test -p gorca-core`: one run had 1703 passed, 1 failed
  (`doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time`, timing 740 ms under load);
  the test passes alone (`cargo test -p gorca-core --lib -- ...` 1 passed, 0.43 s). All plugin
  tests green.
- `cargo test -p gorca-daemon --lib -- --skip a_missing_rtkit_does_not_stop_the_arm` — 207
  passed, 1 ignored. The skipped test fails on this host because RLIMIT_RTPRIO=95 lets
  `sched_setscheduler` grant FIFO without rtkit (`left: "fifo:15", right: "none"`); unrelated
  to this change. `b1_ic` (unrelated invalidation suite) aborted with SIGABRT while available
  RAM was ~2 GB; not rerun.
- `cargo test -p gorca-daemon --test plugin_local --test plugin_local_logs --test plugin_cli
  --test plugin_runtime --test plugin_i18n --test plugin_call_cost --test plugin_latency` —
  green (plugin_local 17, cli 8, runtime 18+1 ignored, logs 1, i18n 1, call_cost 1, latency 1).
- `cargo run -p xtask -- deps`, `strings`, `legacy`, `build-ext` — all ok.
- `tools/build-plugins.sh` — regenerated packages; sha256 of `plugins/pins.txt` and all
  `plugins/dist/*/{plugin.wasm,manifest.toml,scopes.toml}` identical before/after, no git diff
  under `plugins/`.

## Remaining limits / risks

- Desktop attestation is hardened but still not wired: the connector has no `interpreters` list
  (the helper wire also still lacks canonical path/desktop class); `Desktop` selector evidence
  therefore remains unreachable in production until wiring.
- Flatpak proxy-peer live verification (V-1) is an ignored probe only; G-25 keypress ΔP99 and
  G-17 scale benchmark were not measured.
- RS-1 planner is diagnostics-only; startup adoption of residents is not implemented.
- `Boundary::Peer` relies on connector foreign-ref dropping (existing tests), not on a
  per-app-actor peer relation check; the app actor still trusts rows from its own connector
  snapshot.
- `b1_ic` and the host RLIMIT-dependent topology test were not part of this fix's green run;
  the load-sensitive doc-fuse timing test should be rerun on a quiet host.
