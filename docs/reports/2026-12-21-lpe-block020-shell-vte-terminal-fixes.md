# Block 0.2.0: Shell/VTE R4 rows and terminal review fail-closed residuals

**Scope:** close the pre-existing Shell/VTE R4 gaps and the S-17/R7/R8/R10 residuals for
terminal copy/lookback, terminal and Shell `caret_where`, terminal `copy_mark`, and the
Shell `hide overview` harness step; triage the Qt5/Electron blocker without installing heavy
packages or touching the live session. All runs used private headless sessions only
(`tests/shell/run_shell.sh --unsafe` / `tools/private-session.sh`).

## Result

| Target | Before (S-17/R10) | After (working tree) | Results |
|---|---|---|---|
| Shell | 20/22 | **22/22** (22 steps, 0 failed) | `2026-12-21-lpe-block020-results/r4/shell/` |
| VTE | 18/21 | **21/21** (21 steps, 0 failed) | `2026-12-21-lpe-block020-results/r4/vte/` |
| Qt5 | blocked/unmeasured | **blocked/unmeasured** (Qt 5.15.15 bridge connection race, not gorca code) | `2026-12-21-lpe-block020-results/qt5/` |
| Electron | absent | **absent/unmeasured** (no Debian trixie package) | `apt-cache` triage below |

Successful Shell run (`r4/shell/run.log`, `r4/shell/r4.json`): start load
`7.65 5.11 5.30`, end load `7.24 5.43 5.40`; R4-30 speech
`object at 40 percent of the window`. Successful VTE run (`r4/vte/run.log`, `r4/vte/r4.json`):
start load `19.98 65.63 102.46`, end load `12.95 57.51 97.97`; R4-19 `echo foxtrot`, R4-30
`line 3, column 13`, R4-38 `copy start mark set`.

Conditions/preserved failures:

- `r4/vte-under-load-failed/`: first attempt ran while the shared host was heavily loaded
  (run.log start load `9.06 5.84 5.53`; r4.json end load `91.62 91.25 82.70`); daemon warnings
  `cannot reconcile with the bus; eviction is frozen` and a liveness `runtime stall` followed;
  17/21 steps failed with empty speech. Kept verbatim.
- `r4/vte-race-failed/`: second attempt (run.log start load `53.78 82.57 110.56`; r4.json end
  load `31.46 73.13 106.19`) lacked the stage focus warm-up; first KP8 raced the
  focus/terminal-layout event (`layout unavailable`), and later `where` had no cursor
  position; 2/21 failed. Kept verbatim.
- R4 binaries: `/tmp/lpe-b020-target/debug/gorca` was built after the product fixes with
  debuginfo off; the later `marks.rs`/`review/tests.rs` edits were clippy-only (behaviour
  unchanged). The dedicated target was removed afterwards; results and logs are under
  `docs/reports/2026-12-21-lpe-block020-results/`.

## Product fixes

### 1. Terminal X-11 lookback across screen snapshots (S-4 / R8-S2, S4)

The old terminal review model classified the visible screen from its top; when a password
prompt or PEM header scrolled off, its continuation rows were copied/searched as plain text.

- `crates/gorca-core/src/terminal.rs`: `TermSecretTracker` (per tracked terminal) keeps the
  previous rows, per-row secret flags, filter state before each row and tail state.
  `observe()` aligns old/new visible rows by the longest common contiguous run (scroll
  direction preferred), copies flags for matched rows and classifies new rows from the old
  tail; an unknown prefix (rows appeared above the match) or a full replacement while the
  state is still pending fails closed via `SecretLines::force_secret_prefix()`. Repeated
  identical observations preserve state. `term_fetched` observes every sanitized screen, and
  `term_secret_rows` exposes flags for the tracked node.
- `crates/gorca-core/src/review/terminal.rs`: `term_review_model` attaches the observed mask
  to `LineModel::secret_lines` (missing entries fail closed as secret); `terminal_model` also
  fills fresh flags for untracked/model-only use.
- `crates/gorca-core/src/review/model.rs`: `LineModel::secret_lines` (terminal-only; `None`
  keeps the previous top-of-model classification for other sources).
- `crates/gorca-core/src/review/marks.rs`: `project_screen` uses the carried per-line flags
  when present; `crates/gorca-core/src/find/review.rs` uses them for the find secret index.
- `crates/gorca-core/src/review/commands.rs`: a held one-line terminal model inherits the
  old row's secret flag.
- `crates/gorca-core/src/find/mod.rs`: `SecretLines::is_pending()` exposes the pending
  prompt/PEM window for fail-closed replacement handling.

Regression test updated and strengthened in `crates/gorca-core/src/review/tests.rs`: the old
`r7_s4_terminal_screen_copy_is_fail_open_when_the_prompt_scrolled_off` became
`r7_s4_terminal_screen_copy_respects_scrolled_off_secrets` (prompt + 4 rows scrolled to 5
rows: flags `[true, true, true, false, false]`, copy `"fifth line\nsixth line"`; full
replacement under a pending prompt: `[true]`, copy empty).

### 2. Terminal `caret_where`

`exec_caret_where` previously had no terminal path, so VTE returned `no location`.

- `crates/gorca-core/src/review/commands.rs`: `caret_where_terminal` uses the tracked
  terminal snapshot caret with `gorca_ext_api::terminal::Rows::locate` and reports 1-based
  `line N, column M`; on repeat it appends the resolved surface label (`Terminal`).
- `exec_caret_where` now orders Text caret -> terminal snapshot -> focus-object percent ->
  on-demand bounds fetch -> `no location`; `answer_caret_where` finishes the deferred reply.
- Regression: `s14_terminal_caret_where_reports_the_screen_caret_position` (`line 3, column
  13`; ×2 `line 3, column 13, Terminal`).

### 3. Shell/focus `caret_where` missing extents

Focused snapshots normally carry `PropMask::PRESENT` without `BOUNDS`, so Shell's focused
toggle button had no mirror extents and `caret_where` said `no location`.

- `crates/gorca-core/src/commands/state.rs`: `PendingKind::CaretWhere` (line 467).
- `crates/gorca-core/src/commands/handlers.rs`: `ask_caret_where_bounds` (line 936) issues one
  `Interactive` `Fetch { mask: BOUNDS, kind: Info }` through the existing pending-info path;
  `answer_node` and `take_pending_reply` answer the percent or fall back to `no location`
  on failure/timeout. Cached-bounds callers stay synchronous.
- `crates/gorca-core/src/review/commands.rs`: `caret_where_percent` computes the vertical
  midpoint percentage against the resolved window surface, accepting fresh reply bounds.
- Regression: `s14_caret_where_reads_missing_focus_bounds_once_and_answers_on_the_reply`
  (no speech before the reply, exactly one BOUNDS fetch, then `object at 20 percent of the
  window`). R4 Shell now reports `object at 40 percent of the window`.

### 4. Terminal copy mark surface matching

A terminal `LineModel.surface` is its terminal node, while copy marks use the window surface
from the review cursor; `copy_mark`/`copy_screen` compared them directly and missed.

- `crates/gorca-core/src/review/commands.rs`: `model_on_surface` resolves terminal models
  through `surface_of` and is used by `exec_copy_mark` and both `copy_screen` filters.
- Regression: `s14_terminal_screen_copy_mark_projects_through_the_clipboard` (prompt + 5
  lines; mark from top to bottom/EOL copies `"fifth line\nsixth line"` only; mark surfaces
  resolve).

## Harness fixes (expectations per ADR, not weakened)

`tests/parity/r4_run.py`:

- Added `Rig.setup` (line 213) for environmental setup that has no spoken review output.
  `shell: hide overview` (line 810) now validates the Shell `Eval` result instead of
  requiring speech; the Shell matrix remains 22 rows.
- `vte_target` hides the overview before launching the terminal (line 878), matching the
  Shell precondition (private headless Shell starts with the overview visible and the
  terminal maps focused only after hiding it).
- Terminal fixture printf no longer ends with `\n` (line 897), so the caret is on
  `echo foxtrot`; ADR-0018 starts flat review on the caret row, so this aligns the fixture
  with the existing expected line instead of weakening the expectation.
- Added a bare-Shift stage focus warm-up after the terminal maps (lines 912-917): headless
  Shell takes keyboard focus on the first RemoteDesktop key, so without it the first KP8
  races the focus/layout event (see `vte-race-failed/`).
- Moved R4-38 `copy_mark` before object navigation (line 952), while Screen review has a
  positioned terminal cursor; after `object.parent` the cursor is on the tab, outside the
  terminal line model, where `no location` is the ADR-0035 behaviour.

## Verification

- `cargo fmt --all -- --check`: pass (`rc=0`), `git diff --check`: pass.
- `cargo clippy -p gorca-core --lib ... -- -D warnings`: pass.
- Workspace clippy `cargo clippy --workspace --all-targets ... -- -D warnings`: **blocked
  by one unrelated concurrent X-10 edit**, `crates/gorca-core/src/doc_actor/tests.rs:1293`
  (`wildcard_enum_match_arm` in a new `PrivateWindow` notice test). That file was not edited
  by this task; all of our own clippy findings were fixed.
- `cargo test -p gorca-core --lib review::tests`: **102 passed, 0 failed, 1 ignored**
  (includes all new/updated S-14/S-4 tests; `r7_s4_terminal_screen_copy_respects_scrolled_off_secrets`,
  `s14_terminal_caret_where...`, `s14_caret_where_reads...`,
  `s14_terminal_screen_copy_mark...`).
- Full `cargo test -p gorca-core`: **1681 passed, 1 failed, 10 ignored** in each of two
  runs; the failure is an unrelated `doc_actor::fuse::tests` plugin test, a different test
  each run (`an_unverified_document_gets_no_url_scoped_plugin`, then
  `a_third_party_never_sees_across_a_frame_boundary`); each passes alone with `--exact`.
- `cargo run -p xtask -- deps`: pass — dependency rules ok (48 crates, 330 packages),
  environment rule ok, entry rule ok, strings ok (1228 literals, 253 allowed), legacy rule
  ok, host feature rule ok, secret rule ok.
- `cargo run -p xtask -- strings`: pass (1228 literals, 253 allowed).
- `cargo run -p xtask -- legacy`: pass (no legacy API; host feature rule ok).

## Qt5 / Electron triage

Evidence preserved in `docs/reports/2026-12-21-lpe-block020-results/qt5/` (`qtprobe*.log`,
`qt5-source-excerpts.txt`); no packages installed and no live changes.

- Debian trixie has Qt 5.15.15 (`python3-pyqt5`, `libqt5*`), and Qt5 **does ship** the
  AT-SPI bridge (logs show `qt.accessibility.cache` entries for the fixture widgets and
  `qt.accessibility.atspi` code). `qt5-gtk-platformtheme` is only the GTK platform theme, not
  a bridge or fix.
- The Qt5 bridge fails to register its application on the a11y bus: `qtprobe3.log:489-490`
  shows `Error in contacting registry: "org.freedesktop.DBus.Error.Disconnected" "Not
  connected to D-Bus server"` immediately followed by
  `QDBusConnectionPrivate(...) : connected successfully`. `DBusConnection::connectA11yBus`
  (`dbusconnection.cpp:146`) calls `QDBusConnection::connectToBus(address, "a11y")`; its
  manager request is asynchronous (`qdbusconnection.cpp:218-229`, `250-286`), the bridge
  emits `enabledChanged(true)` and calls `AtSpiAdaptor::registerApplication()` (registry
  `Embed`) before the connection is ready. If `Embed` fails, Qt5 never retries; the bus has
  no `/org/a11y/atspi/accessible/root` application. Reproduced with both Wayland and
  offscreen Qt platforms; it is a Qt 5.15 bridge race, not gorca code.
- Electron is absent from Debian trixie: `apt-cache search --names-only electron` returns only
  education/metadata names (`node-electron-to-chromium` etc.), no runnable Electron package.
  V-Q1 remains unmeasured; no heavy packages were installed.

## Files touched

Core (some shared files also carry concurrent edits noted below):
`crates/gorca-core/src/terminal.rs`, `review/terminal.rs`, `review/model.rs`,
`review/marks.rs`, `review/commands.rs`, `review/cluster.rs`, `review/pointer.rs`,
`review/tests.rs`, `find/mod.rs`, `find/review.rs`, `commands/handlers.rs`,
`commands/state.rs`, `commands/tests/mouse.rs`; harness `tests/parity/r4_run.py`; results
under `docs/reports/2026-12-21-lpe-block020-results/`.

Concurrent/other-owner edits preserved in `review/commands.rs` (`vact_avail().buttons` /
`WalkCtx`, `web_record_action_origin`, `DocNotice::PrivateWindow`); no other-owner files were
modified. Clippy blocker in `doc_actor/tests.rs:1293` and the flaky `doc_actor::fuse` plugin
tests are reported here, not changed.

## Remaining gaps / risks

- Qt5 and Electron remain unmeasured; a Qt5 fix would need an external fixed Qt5 bridge or an
  app built with a non-buggy Qt (out of scope here).
- Cross-node X-11 stream semantics remain pending architect confirmation (R8-S3); the
  terminal tracker carries lookback within one tracked terminal's visible-row stream and
  fails closed with bounded over-marking when an unknown prefix appears.
- Full workspace clippy is not green because of the concurrent X-10 test wildcard; full
  `gorca-core` tests have an unrelated parallel flake in `doc_actor::fuse::tests`.
- Root filesystem was at 99% used (~1.3 GB available) during the final run; the dedicated
  `/tmp/lpe-b020-target` (7.2 GB) was removed, but the root disk still needs cleanup.
