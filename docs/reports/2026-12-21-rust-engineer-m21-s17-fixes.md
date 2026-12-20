# M21 S-17 acceptance fixes — rust-engineer

Date: 2026-12-20/21. Tree: based on `d9f348e8` with the working-tree changes listed below; no
commit was made. All live checks ran in private sessions (`tools/private-session.sh` via
`tests/shell/run_shell.sh`); the live desktop was not touched. Existing s17 results under
`docs/reports/2026-12-21-test-engineer-m21-s17-results/` were preserved; new runs are in `/tmp`.

## Product fixes

### BUG-A — GTK4 object Text source fell back to flat

Three causes, all fixed:

1. **GTK4 identity placeholder.** GTK4 publishes its bus name before the application root's
   properties are readable. The connector read `app_info` once while the name was a placeholder
   (`toolkit`/`app_name` e.g. `""`/`""`), so the core classified the app as a provisional X-5
   secret and the object Text source fell back to flat. `crates/gorca-connector-atspi/src/fetch/mod.rs`
   now retries `app_info` with a bounded backoff (`APP_INFO_RETRY_MS = 200, 400, 800, 1600,
   3000, 5000` ms) and sends `IdentityUpdate::{First, Resolved}`; the app actor re-announces the
   real identity and releases the provisional X-5 mark. `fetch/caller.rs` logs the failed
   `app_info` attempt at debug level only. On the GTK4 fixture the real identity arrives in
   ~1.4 s.
2. **GTK4 line ranges exclude the terminator.** `GetStringAtOffset(LINE)` returns `0..11` for
   `alpha bravo` on GTK4 (next line starts at 12) while GTK3 returns `0..12` (next line starts at
   `end`). `crates/gorca-core/src/review/text.rs::next_line_offset` now derives the next line
   offset by comparing `range.end - range.start` with the display width: span > display means a
   terminator is included (`end`), otherwise `end + 1`. Prefetch, `ReviewNextLine`,
   `ReviewPrevLine`, next/previous unit movement and say-all pump all use it. The empty-line
   branch in `prefetch_apply` now calls `after_change()` so the model total is set at the
   forward end.
3. **`GetStringAtOffset(i32::MAX, LINE)` crashed GTK3/GTK4 apps.** The TextModel Bottom probe
   sent `offset = u32::MAX` directly to AT-SPI; the apps replied with `NoReply`/`ServiceUnknown`
   and disappeared. `crates/gorca-connector-atspi/src/text/mod.rs::wire_offset` now clamps offsets
   that do not fit `i32` to `CharacterCount` and clamps the count/range to `i32::MAX - 1`; the
   connector never sends `i32::MAX`.

Tests: `gtk4_ranges_without_terminators_walk_and_prefetch_both_ways` (text.rs),
`r8_gtk4_text_lines_without_terminators_review_and_say_all` (review/tests.rs),
`wire_numbers_are_clamped_not_wrapped` (connector text), `identity_is_placeholder` /
`placeholder_identity_matches_the_core_rule` (connector fetch).

### BUG-B — GTK4 `review.activate` said "cannot activate"

`crates/gorca-core/src/review/commands.rs`:

- `exec_act` now resolves a target with `action_candidate_from`: it starts at the cursor node and
  walks up at most 64 same-app ancestors, skipping nodes whose `NodeCaps` are known to have no
  action and nodes that are secret or gone, stopping at the application root. A node with unknown
  caps is tried (the connector's `DoAction` is the oracle), so a label above a button can activate
  the button.
- `BackendError::NotSupported` maps to the new `NavFetchError::Unsupported`
  (`review/build.rs`). `on_action_done` retries `next_action_ancestor` only on `Unsupported`,
  within the existing step budget; other failures do not walk. If no candidate/ancestor remains,
  the command still fails closed with `cannot activate`.

Tests: `r8_activate_skips_known_no_action_nodes_and_walks_ancestors_on_unsupported` and the
updated `actions_report_the_toolkit_refusal`.

### BUG-C — Screen say-all / read_window silent on GTK4, VTE say-all silent

- `node_secret_now` (`review/commands.rs:3291`) now returns `false` for `Lookup::Miss` and
  `Lookup::Gone`; a known `Hit` is still secret when sensitive/`is_secret`. Cached-text, copy,
  selection and refusal sites that must still fail closed on a deleted node use the new
  `node_secret_or_gone_now` (`Gone` or known secret). The line-zone say-all guard keeps
  `node_secret_now` so only a known secret zone aborts, and an unknown/unmirrored zone no longer
  silently aborts the whole read.
- `screen_say_start` starts a Screen say-all at the first non-blank line at/after the cursor and
  wraps to the first non-blank line when the cursor is on a blank trailing row. This fixes VTE
  say-all from the trailing prompt row (it previously spoke nothing).
- The GTK4 identity retry above also removes the false provisional-secret classification that
  caused Screen say-all/abort/read_window to be silent.

Tests: `r8_screen_say_all_ignores_unmirrored_zone_targets_and_still_aborts_known_secret`,
`r8_terminal_say_all_wraps_from_a_trailing_blank_prompt_row`.

### BUG-D — Desktop root unreachable from ordinary apps

`crates/gorca-core/src/review/desktop.rs`:

- `parent_is_desktop` accepts a surface listed by `surfaces()`, any application root, and a
  top-level window whose parent is its app root even when that root's child list is only
  `ChildList::Count(1)` and its states were dropped (`NodeSnapshot` with `have` PARENT but no
  STATES, as seen from real GTK4). Consequently `object.parent` from a window reaches
  `ReviewNode::Desktop` on GTK3/GTK4/VTE/Shell.
- `step` now performs desktop surface interception (`Next`/`NextInFlow`/`Prev`/`PrevInFlow`)
  only for nodes actually present in `surfaces()`. A window under a count-only root is not in
  that list; it gets only `Parent -> Desktop`, while child/flow moves fall through to the native
  walk. Without this, `object.next_in_flow` from a GTK3 window answered "No next" and broke
  object navigation (caught by the GTK3 parity rerun).
- Desktop `object.current`, unavailable Screen/Document mode cycling, `first_child`, `next`,
  `prev` and `review.to_focus` continue to work; `surfaces()` remains read-only over the
  directory/mirror with zero IPC.

Tests: `r8_desktop_parent_works_from_a_window_with_a_count_only_app_root` (includes the flow
fall-through), plus the existing S-14 desktop tests.

### BUG-G — G3 CLI determinism

`crates/gorca-daemon/src/graph_export.rs`, `crates/gorca-daemon/src/cli.rs`:

- The persistent key stays `state_dir/graph-key` (mode 600). The long-lived daemon still installs
  a fresh random per-run key per process.
- The short-lived `gorca debug graph-export` CLI now derives its per-run export key
  deterministically from the persistent key with `export_per_run_key`: two domain-separated
  `gorca_graph::hash::hash64` calls (`export-key-lo`/`export-key-hi`) produce 16 bytes. Exported
  hashes are therefore domain-separated from persistent `StablePath` hashes, but repeated CLI
  runs over the same fixture and state directory are byte-equal.
- Module docs and CLI help now state the exact semantics and `--state-dir`; the ADR-0035 §6
  per-run-decorrelation-vs-CLI-determinism owner question is still open (see Risks).

Tests: `cli_export_key_is_deterministic_domain_separated_and_state_dir_bound` and the updated
CLI determinism test in `graph_export.rs`.

Measured: two runs of
`gorca debug graph-export --fixture bench/parity/fixtures/graph-doc-canary.json --state-dir /tmp/r8-g3-state --out ...`
produced identical 2600-byte JSONL (`cmp` exit 0; preserved as `graph-export-a.jsonl` /
`graph-export-b.jsonl` in the results directory); `/tmp/r8-g3-state/graph-key` mode 600.

### GAP-1 — `review.above`/`below` missing from the NVDA preset

- `crates/gorca-config/presets/nvda-desktop.toml` now binds `gorca+alt+kp_left` to
  `review.above` and `gorca+alt+kp_right` to `review.below` (next to the Keypad line bindings).
- `crates/gorca-config/src/presets.rs` test `nvda_desktop_binds_review_above_and_below_to_the_keypad`.
- `crates/gorca-core/src/commands/compile.rs` closes the preset oracle: the two commands are
  removed from the NVDA "unbound by design" list.
- R4 harness config writes only `preset = "nvda"` / `layout = "desktop"` (no custom
  `[keymap.global]`), so R4-25 exercises the shipped preset. GTK3 and GTK4 R4-25 above/below
  pass.

### R4 harness expectation fixes (`bench/parity/r4_run.py`)

- `seek_word`: when the initial `object.current` already contains the word, the old code called
  `rig.step(lambda: None)` after taking a fresh mark, recording an empty utterance (the GTK4
  "seek: Name entry" failure in `r4.json`, actually a harness marker bug; the speech had already
  been captured as `said0`). It now records `said0` directly.
- Single-line Entry expectations updated to the correct boundary words `Bottom` / `Top`.
- Text say-all after `bottom` now expects `echo foxtrot`: say-all starts at the cursor (ADR-0035),
  and the previous row moved it to the last line.

## Verification

### Private-session parity runs (debug binary `/tmp/r8-engineer-target/debug/gorca`)

All runs used `tests/shell/run_shell.sh -- /usr/bin/python3 bench/parity/r4_run.py --out ... ...` with fresh outputs; public s17 results untouched. The final outputs are preserved under
`docs/reports/2026-12-21-rust-engineer-m21-s17-results/` (`r4/<target>`), together with
`cargo-tests.log`, `b1-ic-*`, `doc-mirror.log`, `xtask.log` and the two JSONL exports.

| Target | s17 baseline | After fixes | Remaining failures |
|---|---|---|---|
| GTK3 | 64 steps, 56/8 | 64 steps, 64/0 (`r4/gtk3`) | none |
| GTK4 | 64 steps, 43/21 | 64 steps, 64/0 (`r4/gtk4`) | none |
| VTE | 21 steps, 15/6 | 21 steps, 18/3 (`r4/vte`) | `vte: cur_line` (initial `no focus / Parity Term, Terminal / blank`; cursor at prompt), `caret_where` `no location`, `copy_mark` `no location` at empty prompt (all pre-existing, recorded in s17). Say-all, abort, read_window and desktop rows now pass. |
| Shell | 21 steps, 18/3 | 22 steps, 20/2 (`r4/shell`) | harness `hide overview` empty speech, `caret_where` `no location` (pre-existing). Desktop root rows pass. |

Key measured rows after fixes: GTK4 Notes `next_line`=`charlie delta`, `prev_line`=`alpha bravo`,
`bottom`=`echo foxtrot`; GTK4 `review.activate` title `Parity gtk 4 Activated`; Screen
say-all/abort/read_window speak all lines; desktop parent chain `window -> desktop`; desktop
current `desktop`, `first_child` `python 3, application` / `parity gtk 3 dot py, application` /
`gnome-shell, application`. VTE `say_all` speaks `alpha bravo`, `charlie delta`,
`echo foxtrot`; VTE parent chain `tab list -> window -> desktop`.

### Gates

- `cargo fmt --all -- --check`: pass.
- `CARGO_TARGET_DIR=/tmp/r8-engineer-target CARGO_PROFILE_DEV_DEBUG=0
  CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --workspace --all-targets -- -D warnings`: pass
  (42.58 s).
- `cargo test -p gorca-core -p gorca-doc -p gorca-mirror -p gorca-daemon -p gorca-config
  -p gorca-connector-atspi` with `ulimit -r 0` (daemon rtkit test needs it on this host), run
  once in one command:
  - config: 182 lib + 11 control_plans + 10 migration passed.
  - connector-atspi: 224 lib (3 ignored) + 4 harness_focus + 1 path_table_rss passed.
  - core: 1635 lib (10 ignored) + 7 pipeline + 9 pointer + 10 secret_x5_x6 passed
    (68 s for the lib tests; includes all new R8 tests).
  - daemon lib: 207 passed (1 ignored); daemon main: 0.
  - daemon `b1_ic`: the combined run aborts with SIGABRT at known environment case IC-17
    (`stall_reader(1_800)` exceeds `RUNTIME_STALL_ABORT = 1_000` ms in
    `crates/gorca-daemon/src/liveness.rs`, as recorded in
    `.claude/agent-memory/rust-engineer/r4-secret-fix-facts.md`); this is independent of the
    M21 changes. Re-run serially with `GORCA_IC_CASES` excluding `IC-17` and
    `--test-threads=1`: 3 tests passed, 0 failed (458.53 s), including the candidate-policy
    suite and `the_policy_hears_of_a_new_app_before_it_does_anything`.
  - other daemon integration tests (excluding `b1_ic`; run in three invocations):
    `control_server` 17, `cpu_dispatch` 3, `desktop` 6, `e2e` 9, `live_document` 0
    (1 ignored), `plugin_call_cost` 1, `plugin_cli` 8, `plugin_i18n` 1, `plugin_local` 8,
    `plugin_local_logs` 1, `shell_parity` 2, `signals` 3, `term_parity` 5 passed.
    Two pre-existing failures unrelated to M21: `plugin_latency` (0/1) and `plugin_runtime`
    (16 passed, 1 ignored, 1 failed) both panic in `crates/gorca-daemon/tests/util/mod.rs:167`
    with `inspect: Manifest("vgroup.span.until.stop names no [[selector]] id 20")` while
    installing the `gorca.telegram-web` fixture; no plugin or manifest file was changed here.
- `gorca-doc` and `gorca-mirror` (run separately after the daemon `b1_ic` abort stopped cargo):
  doc 39 lib + 7 list_rank + 1 review_probe_detached + 5 web_model passed; mirror 81 lib +
  2 apply_cost + 5 prefetch_audit + 30 prefetch_behaviour + 9 real_audit (2 ignored) passed.
- `cargo run -p xtask -- deps`, `strings`, `legacy` (target `/tmp/r8-engineer-target`):
  pass. `deps`: 48 workspace crates, 330 packages; environment/entry/host-feature/secret
  rules ok. `strings`: 1218 literals, 243 allowed, ok. `legacy`: ok, no allowlist.

## Remaining / risks

- BUG-E/BUG-F (helper pointer/clipboard) belong to linux-platform-engineer; this change only
  keeps the existing pointer/copy paths compiling and does not claim those fixes. R4 copy rows
  still say `clipboard not available` without the helper (expected).
- VTE `caret_where`/`copy_mark` report `no location` at the empty prompt line and Shell
  `caret_where` reports `no location`; these were pre-existing and are outside BUG-A/B/C/D/G.
  Qt5 remains blocked by the missing Qt AT-SPI bridge (s17 GAP-3).
- Daemon `b1_ic` IC-17 abort (liveness environment) and the two plugin manifest inspection
  failures (`plugin_latency`, `plugin_runtime`) are pre-existing/unrelated; their logs are kept
  under `2026-12-21-rust-engineer-m21-s17-results/`. No plugin or liveness code was changed.
- GTK4 identity retry adds up to ~10 s worst-case retry schedule on a permanently placeholder
  app, but requests/focus are served during the retry and the provisional X-5 mask is released
  as soon as the real identity arrives. A placeholder that never resolves stays protected as
  X-5 by design.
- G3: the CLI now derives a deterministic per-run key from the persistent state-dir key. If the
  owner prefers the opposite ADR-0035 §6 trade-off (random per-run decorrelation for CLI too),
  this is a small, isolated change in `export_per_run_key`/`command_keys`; the daemon runtime
  key remains random.
- `GetStringAtOffset` with huge offsets is now clamped; if a connector/toolkit has a different
  end-of-text convention than `CharacterCount`, the `wire_offset` test pins the intended
  behavior (never send `i32::MAX`).
- No commit was made; changes are in the working tree alongside other agents' uncommitted work.
