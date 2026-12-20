# M21 S-17 helper-path fixes (BUG-E, BUG-F, browser triage, extension note)

Date: 2026-12-20/21 UTC. Agent: linux-platform-engineer. No commits, no live-session
interaction, no live installs. Based on HEAD `d9f348e8` (R7 fixes on top of `42404f17`);
the working tree also contains concurrent rust-engineer edits in `crates/gorca-core/src/review/*`
and other agents' graph/daemon work. This report covers only the helper-path slice in the
brief: AT-SPI app identity, review-to-pointer mapping, browser expectations, docs/gates.
Results are preserved under
`docs/reports/2026-12-21-lpe-m21-s17-results/` (S-17 original results untouched).

## Root causes and fixes

### BUG-F / BUG-E client identity (AT-SPI late GTK4 root)

`crates/gorca-connector-atspi/src/fetch/mod.rs`

- At `NameOwnerChanged`, GTK4 exports its bus name about 0.6 s before the root accessible
  answers `ToolkitName`/`Name`; the one-shot `app_info` got `UnknownMethod`/no answer and the
  connector permanently announced an empty placeholder `Appeared`. Core marked every node
  with the X-5 provisional secret, so review copy said "nothing to copy", say-all/marks were
  refused, and pointer rows had no location. The process id was also dropped
  (`AppInfo { pid: None }`), so core's `Owner::Pid` WM-1 filter could not match the helper's
  pointer window.
- Fix: `IdentityUpdate` channel (`First`/`Resolved`), a bounded retry task
  (`APP_INFO_RETRY_MS = [200, 400, 800, 1600, 3000, 5000]`), placeholder filtering mirroring
  core (`identity_is_placeholder`), re-announcement of the resolved identity, toolkit quirks
  applied on both answers, blink wake once, `Ready` once, and `app_pid = self.caller.pid()`
  passed in every `AppInfo`. Unit test `placeholder_identity_matches_the_core_rule` added.
- Verified in the helper world: the core logs "provisional X-5 released" for real GTK4/GTK3
  apps, and copy/activate/pointer now operate on live nodes.

### BUG-E review_to_pointer candidate discovery

`crates/gorca-core/src/runtime.rs`

- After the identity/pid fix, `mouse.route_to_review` ("Mouse moved"), `say_position`,
  `mouse.left_click` and `review.activate` worked, but `mouse.review_to_pointer` still said
  `No location`. Debug traces showed `desktop::surfaces(&mirrors)` returning the application
  root (child list not yet `Known`), `build::locate` failing on that root, leaving zero inverse
  candidates though the helper reported the right window (`pid`, frame `(380,206,520,420)`,
  pointer `(266,234)`).
- Fix: `pointer_surfaces` scans the live mirror snapshots of the pointer-owner applications
  for surface roles (`any_live`, capped at 4096 nodes), falls back to the desktop listing if
  none are found, and dedupes; `hit_review` iterates these windows under the same WM-1..4 and
  WM-3 rules and still performs exactly one hit test on the selected surface.
- Diagnostic `tracing::debug!` lines added while investigating were removed before the final
  tree (the strings gate rejects uncatalogued log literals); the final diff is only surface
  discovery plus the loop change.

### Browser R4 triage (Firefox/Chromium caret_where and first Document line)

`bench/parity/r4_run.py` (gitignored harness)

- `info.caret_where` -> `no location` in a non-editable page is allowed by ADR-0035 §2.7 when
  there is no tracked text caret and no usable focused-object bounds; the browser row now
  accepts `no location` as a valid outcome.
- Chromium's first document line was `Last paragraph delta echo foxtrot.` even after focusing
  the title bar. Debug trace (`gorca_core::browse`) showed the cause is the product default
  `browse.say_all_on_load = true`: Chromium focuses the document root, auto-read starts on
  load, `web_scroll` advances the browse cursor to the last line, and Document review enters
  at the browse cursor per ADR-0035 §2.3. Firefox did not auto-read in the same timing.
  This is product behavior, not a core cursor bug; the R4 config now writes
  `[browse] say_all_on_load = false` so the initial cursor test is deterministic.
- `spawn_app` now supports `focus_top=True` (`click_window_top`) for browsers, clicking the
  title bar instead of the page centre so focusing the window does not move the page cursor.

### Extension ABI / helper allow-list documentation

`docs/user-guide/install.md`

- Added an upgrade note: after a `gorca:ext` interface bump, rebuild and reinstall the WASM
  extensions (`make release` / `cargo xtask build-ext`, then `tools/install-dev.sh --system`);
  the daemon refuses old components such as `@0.4.0` under `@0.5.0` and names the build
  command; stale components leave Shell/VTE policies unloaded.
- Live host check (read-only, no changes): installed `/usr/local/lib/gorca/extensions/*` are
  `@0.4.0` and are refused by the current `@0.5.0` host; the live user helper extension has no
  v4 clipboard and the live `~/.config/gorca/shell-helper.json` allow-list lists only
  `capture`/`pointer`. The user helper docs already describe v4, the full `capture`, `pointer`,
  `activate`, `clipboard` caps and the extension reload requirement; the operator must rebuild,
  reload the extension and add the caps when installing the new helper.

## Verification

Release binary built in a dedicated `CARGO_TARGET_DIR=/tmp/gorca-lpe-s17-target`
(`CARGO_PROFILE_RELEASE_DEBUG=0`, `CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=8`). Private sessions
used only `bench/parity/helper_world.sh` / `tests/shell/run_shell.sh`; no live buses or display
were touched.

### Real helper world (`helper-e2e-fix3`)

Command:

```
bash bench/parity/helper_world.sh /tmp/lpe-hw-fix3 /tmp/gorca-lpe-s17-target/release/gorca -- \
  bash -c 'export P1_LOG="debug,gorca_core::present=info"; exec /usr/bin/python3 \
  <repo>/bench/parity/helper_e2e.py "$@"' _ \
  <repo>/docs/reports/2026-12-21-lpe-m21-s17-results/helper-e2e-fix3 /tmp/lpe-hw-fix3
```

Result: **17 checks, 0 failed** (`helper-e2e-fix3/helper_e2e.json`, `run.log` in
`fix-gates/helper-e2e-fix3-run.log`).

- `review.copy`: spoke `copied`, clipboard readback 39 B
  `Name entry edit alpha bravo\nalpha bravo`; text-object copy 7 B `alpha b`.
- Secret CH4 fixture: copy spoke `copied`, clipboard 40 B
  `Parity Secret Close button\nVisible alpha`, no canary in speech, logs or clipboard
  (scan 0 hits).
- `mouse.route_to_review`: `Mouse moved`; `say_position`: `window, 266, 234`;
  `mouse.left_click`: app CLICK in 5.54 ms wall; `review.activate`: AT-SPI action in
  294.86 ms wall; `mouse.review_to_pointer`: `Activate me, label` (66 ms first speech).
- Lock toggles on/off, GTK4 focus, review kind switching and secret line navigation all pass.

Earlier attempts are preserved: `debug2` (original S-17 diagnostics, 9 failed),
`helper-e2e-fix1` (identity/pid fix before pointer surface fallback, 1 failed),
`helper-e2e-fix2` (same with pointer diagnostics, 1 failed). Failures were never overwritten.

### R4 browser targets (private Shell world)

- `r4-browser-fix/firefox`: 44 steps, 0 failed (with caret_where acceptance, before
  auto-read config).
- `r4-browser-fix/chromium`: 44 steps, 1 failed (the initial cursor row, before auto-read
  config; caret_where passed). Failure preserved.
- `r4-browser-fix2/firefox`: **44 steps, 0 failed**.
- `r4-browser-fix2/chromium`: **44 steps, 0 failed**; first `document: cur_line` is now
  `main landmark heading level 1 Parity Heading`, and `document: caret_where` is `no location`
  accepted by ADR-0035 §2.7.

### Gates

Run with `. ./env.sh` and the dedicated target directory:

| Gate | Result | Evidence |
|---|---|---|
| `cargo fmt --all -- --check` | PASS | `fix-gates/fmt.log` (exit 0) |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS | `fix-gates/workspace-clippy.log` (exit 0). Also fixed one pre-existing `clippy::single_match_else` in `crates/gorca-connector-atspi/src/text/mod.rs:203` exposed by this run (`if let` rewrite, no behavior change). |
| `cargo test --release -p gorca-connector-atspi` | PASS | 224 lib + 4 harness_focus + 1 path_table_rss passed, 3 ignored; `fix-gates/connector-tests.log` |
| `cargo test --release -p gorca-core --lib` | 1634 passed, 1 failed, 10 ignored | `fix-gates/core-lib-tests.log`; failure is unrelated `commands::tests::chooser_prompt::command_list_opens_from_focus_filters_and_runs_a_command` expecting `144 items`, observed `143` while the concurrent tree was changing the command registry (under `gorca-core/src/commands`). |
| `cargo test --release -p gorca-core --lib runtime::tests::hit_review` | PASS | 5 passed; `fix-gates/core-hit-review-tests.log` (rerun after final runtime edit) |
| `cargo run --release -p xtask -- deps` | PASS | 48 crates / 330 packages, env/entry/strings/legacy/host-feature/secret rules ok; `fix-gates/xtask-deps.log` |
| `cargo run --release -p xtask -- strings` | PASS | 1218 literals, 243 allowed; `fix-gates/xtask-strings.log` |
| `cargo run --release -p xtask -- legacy` | PASS | no legacy API use; no allowlist; `fix-gates/xtask-legacy.log` |

## Remaining / risks

- Core lib's `chooser_prompt` command-list count failure (144 vs 143) is outside this slice and
  was observed while concurrent edits changed the command list; owner of that change should
  rerun. The targeted `hit_review` tests and connector tests pass after the final edit.
- The real-helper `helper-e2e-fix3` run used the release binary built before the final
  diagnostic-tracing removal and the `single_match_else` `if let` rewrite; both are behavior
  neutral, but a rebuild is needed for a byte-for-byte final-tree binary.
- Shell/VTE `caret_where` expectations in S-17 were not changed here; only the Firefox/Chromium
  triage was in scope. The helper world docs still require the operator to rebuild/reinstall
  extensions and grant `activate`/`clipboard` in the allow-list; no live install was performed.
- Temporary build target `/tmp/gorca-lpe-s17-target`, helper workdir `/tmp/lpe-hw-fix3` and
  temporary logs were removed after preserving the results above.
