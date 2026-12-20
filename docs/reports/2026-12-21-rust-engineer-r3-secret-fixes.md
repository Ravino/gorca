# Block 8 round-3 secret fixes (R3-1, R3-2, R3-3, L-R3-1)

Date: 2026-12-21
Scope: `crates/gorca-core`, `crates/gorca-mirror`, `crates/gorca-connector-atspi`, ADR-0002.
No commit, no live session, no live bus; all builds/tests used a private `/tmp` target.
Concurrency: avoided `review/**`, `tests/chooser/**` and `fact-api`; touched no file owned by
the concurrent M21/S-12 work except the small `commands/handlers.rs` X-5 notification hook.

## Fixes

### R3-1 — X-6 direct Focus fetch replies and same-pump ordering
- `runtime.rs:1105` (`do_fetch`): every raw `BackendReply::Node` reply is marked before it is sent
  to the Reader (`reply()`) or the app fill driver: the X-5 identity/latch check and an X-6
  ancestry check (`runtime.rs:1323`) force `NodeSnapshot::force_secret()` on the reply. The check
  trusts mirror SECRET marks first and independently applies the X-6 structural rule from the
  cached mirror (`mirror_is_prompt_root`, bounded to depth `MAX_DEPTH` / 2048 scanned nodes).
- `app_actor.rs:794` (`pump`): a bounded `fuse.step` now runs after control/fill application and
  before focus routing/ingress, so a pushed modal/password tree is marked before a same-pump
  `FocusChanged` reaches the Reader. The end-of-pump step remains for invalidations.
- All fetch kinds share `do_fetch`; fill replies (`on_fill_reply`, `ReaderFetch`, `ReviewApply`)
  already pass through `secret_snapshot`/`secret_batch`.
- Regression: integration probe `x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret`
  (`crates/gorca-core/tests/secret_x5_x6.rs:449`) injects the exact canary
  `x6-fetch-canary-91ab2f, label` on a cold Focus fetch (node absent from cache, parent = modal
  dialog) and asserts presentation sink secret=true, no non-secret leak, and speech still
  contains the text (PR-0). Unit `x6_structural_fallback_matches_shell_shapes_without_a_prior_secret_mark`
  (`runtime.rs:2693`) covers the no-prior-mark structural path.

### R3-2 — X-5 before `Appeared(info)` and live denylist reload
- Connector (`events/router.rs:607`): the announcement placeholder now uses fresh `/proc`
  evidence — `/proc/<pid>/exe` basename, else `comm`, else the bus name (`proc.rs:107,120`),
  keeping `toolkit = "unknown"` as the provisional marker. `/proc/<pid>/stat` parsing adds
  `comm` and validates the full stat line; `read_proc_evidence_async` has the same 250 ms
  blocking deadline.
- Core identity (`runtime.rs:192,832`): `AppHandle.info` is now `Arc<ArcSwap<AppInfo>>` plus an
  `identity_resolved` flag, updated by the app actor on every `Appeared` (`app_actor.rs:1045`).
- Fail-closed before `Appeared` (`app_actor.rs:450`, `runtime.rs:1180`): an unresolved placeholder
  (`toolkit == "unknown"` or `:bus-name`) marks snapshots and direct fetch replies secret
  provisionally without setting the sticky latch, so an ordinary app becomes visible once its
  resolved identity arrives. The latch is monotonic: `Gone`/`Appeared` never clear it
  (`mark_sensitive`, `app_actor.rs:395`).
- Live reload for running app handles/trees: the dispatcher re-reads the current settings cell
  and current identity on every fetch; the app actor compares the settings Arc pointer and
  identity generation on every pump (`refresh_sensitive`, `app_actor.rs:411`). On a match it marks
  the fusion writer (`set_force_secret`), marks the existing mirror tree in place
  (`MirrorWriter::force_secret_all`, `gorca-mirror/src/store/mod.rs:1064`; byte-budget
  accounting preserved) and sets the shared latch.
- Live reload for open browser documents: `DocSecurity` (`doc_actor/mod.rs:419`) shares the
  settings cell, mutable identity cell and sticky latch; the app registry creates/updates these
  cells (`doc_registry.rs`). Reader `on_loaded` sends `DocCtl::SensitiveChanged`
  (`commands/handlers.rs`); `FuseStage::mark_sensitive_app` (`doc_actor/fuse.rs:357`) and
  `Translator::mark_all_secret` (`doc_actor/translate.rs:804`) mark existing source/synthetic
  nodes and keep future nodes secret. The actor also re-checks on every flush.
- Tests: integration `x5_unresolved_placeholder_fetch_reply_is_fail_closed_before_appeared`
  (exact canary `x5-preauth-canary-62df7a, label`) and
  `x5_live_denylist_reload_marks_running_app_tree_and_fetches` (`secret_x5_x6.rs:509,545`);
  document reload unit `x5_live_denylist_reload_marks_an_open_document_and_future_nodes`
  (`doc_actor/tests.rs:1011`); mirror unit `force_secret_all_marks_live_nodes_and_keeps_the_accounting_exact`;
  connector tests `placeholder_announcement_uses_fresh_process_evidence`,
  `parse_stat_keeps_comm_with_spaces_and_parentheses`,
  `proc_evidence_reads_this_process_comm_and_exe_name`.

### R3-3 — GNOME Shell prompt shapes (no `MODAL`, lock role `window`)
- Heuristic (documented in ADR-0002 X-6 row, `docs/adr/0002-multimodal-perception-layer.md:370`):
  - any application: a `Dialog`/`AlertDialog` with `SemFlags::MODAL` containing a password node
    (existing rule);
  - verified Shell only (`AppInfo.verified_shell`, protected-process identity): any
    `Dialog`/`AlertDialog` containing a password node (polkit dialog, no `modal`), or a nested
    `Window` (a `Window` with a `Window` ancestor, the lock prompt over Main stage) containing a
    password node. The outermost Shell window, passwordless dialogs, non-modal dialogs in other
    apps and ordinary outer windows stay visible; password nodes remain X-1 secret.
- App fusion (`app_actor/fuse.rs:371,832`) and document fusion (`doc_actor/fuse.rs:349,753`)
  implement the same predicate; `Appeared(info)` calls `set_shell_prompt(verified_shell)` and
  re-checks an already fused tree. Doc specs carry `shell_prompt` from the registry.
- Fixtures reproduce the recorded run6 D3/L1 shapes (polkit dialog role `Dialog` without modal,
  nested `Window` lock prompt with password/error/label), plus negative controls: app fusion
  (`app_actor/tests/fuse_tests.rs:697`) three tests (Shell true, ordinary app false, late Shell
  flag recheck), doc fusion (`doc_actor/fuse.rs:2613`), and core pipeline lock prompt
  (`secret_x5_x6.rs:639`).

### L-R3-1 — oversized node cap before allocation
- `browse/copy.rs:472`: `line_classification_text` checks the clipboard cap before appending each
  character and marker name, so a single pathological node is refused without materialising it.
- Test `one_oversized_marker_name_is_refused_at_the_cap` (`browse/copy.rs:804`).

## Verification (commands run under `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/rust-r3-target`,
`CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`)

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | ok |
| `cargo clippy --workspace --all-targets -- -D warnings` | ok (after fixing new lints) |
| `cargo test -p gorca-core --lib` | 1547 passed, 0 failed, 10 ignored (68.04 s) |
| `cargo test -p gorca-core --test pipeline --test pointer --test secret_x5_x6` | 7 + 8 + 4 passed (4.04 s total; secret 0.04 s) |
| `cargo test -p gorca-connector-atspi --lib` | 223 passed, 0 failed, 3 ignored (75.94 s) |
| `cargo test -p gorca-mirror --lib` | 73 passed, 0 failed (1.07 s) |
| `cargo test -p gorca-daemon --lib` | 197 passed, **1 failed** (`topology::tests::a_missing_rtkit_does_not_stop_the_arm`, host grants `fifo:15`), 1 ignored |
| `ulimit -r 0; cargo test -p gorca-daemon --lib` | 198 passed, 0 failed, 1 ignored (5.20 s) — confirms the only failure is the documented host RLIMIT_RTPRIO condition |
| `cargo run -p xtask -- deps` | dependency/environment/entry/strings/legacy/hostfeature/secret rules ok |
| `cargo run -p xtask -- strings` | ok (1137 literals, 243 allowed) |
| `cargo run -p xtask -- legacy` | ok, no legacy API |

Logs: `/tmp/rust-r3-clippy3.log`, `/tmp/rust-r3-core-lib-final.log`,
`/tmp/rust-r3-connector.log`, `/tmp/rust-r3-mirror.log`, `/tmp/rust-r3-daemon.log`,
`/tmp/rust-r3-daemon-ulimit.log`, `/tmp/rust-r3-xtask-*.log`.

## Remaining / risks
- No private-Shell run was made in this task (no live session used); real Shell prompt shapes are
  covered by recorded-shape fixtures and the unit/core-pipeline tests. The reviewer's caveat that
  D3/L1 were synthetic/partially hand-built still applies; a private-Shell verification remains
  for the test-engineer/linux-platform path.
- The X-6 structural fallback in `do_fetch` is bounded (depth/2048 nodes) and needs known child
  lists; the primary path is fusion marking mirror snapshots, which the pre-route step and
  ancestry check consume.
- The provisional fail-closed mark intentionally marks early snapshots/replies secret (never
  sticky at the app latch) until `Appeared`; ordinary apps can show conservative secret flags on
  objects touched during the placeholder window.
- Document live reload is triggered by `Reader` configuration loads (`on_loaded`) and also checked
  on every document flush; an open document whose owning app is changed by an out-of-band
  settings write without a Reader load would only update on its next flush.
