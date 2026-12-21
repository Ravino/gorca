# X-10 private/incognito browser windows and browser R4/S-17/R10 residuals

Date: 2026-12-21. Agent: web-a11y-engineer. Block 0.2.0 ("Stability and loose ends").

No commit, no live session/bus/display/helper touched. Every runtime check used
`tools/private-session.sh` (never the live desktop). Build artifacts used a dedicated
`CARGO_TARGET_DIR=/tmp/x10-target` with `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`,
`CARGO_BUILD_JOBS=6`; host conditions were shared and heavily loaded during part of the work
(load average 12-175, available RAM 2-7 GB), so the checks are correctness evidence, not latency
numbers.

## TL;DR

- X-10 is implemented end to end for Firefox (Gecko) and Chromium (Blink): the document source
  probes the top-level browser window frame, classifies private/incognito windows, emits
  `DocHint::PrivateWindow`, and the existing shared sticky-secret path marks the document and the
  window-frame subtree secret (records, semantics, plugins, direct fetch, logs/history/find/copy/
  elements). Bounded and fail-open on an unreadable/hung chrome tree, with retries and late-hint
  handling.
- Real private-session browser probes confirm the source classification and that a canary page
  in a Firefox private window and a Chromium incognito window is not spoken.
- Browser residuals from R4/S-17/R10 need no product change: browser `caret_where` `no location`
  is accepted by ADR-0035 §2.7, and R10-M1/S2/S3 are already fixed in `980d3d15` (verified in
  source and in the preserved R10 recheck). Browser R4 parity on this tree passed Firefox 44/44
  and Chromium 44/44 with the debug binary.

## 1. What Firefox and Chromium expose (private-session AT-SPI probes)

Raw probe outputs and scripts are preserved under
`docs/reports/2026-12-21-web-engineer-x10-results/atspi-probes/` (`ff_private2.txt`,
`ff_normal2.txt`, `chr_private_full.txt`, `chr_normal_full.txt`, `*_collect.txt`,
`*_parents.txt`, `x10_probe.py`, `x10_parents.py`, `x10_collect.py`, `x10_run3.sh`).

| Engine / window | Window-frame accessible name | Chrome `Collection.GetTree` | Non-localized marker |
|---|---|---|---|
| Firefox 153.8esr private | `Parity Page — Mozilla Firefox Private Browsing` | 115 nodes, 4.7-5.6 ms | node class `private-browsing-indicator-icon` / `private-browsing-indicator-label`; node DOM id `reset-pbm-toolbar-button` |
| Firefox normal | `Parity Page — Mozilla Firefox` | same chrome shape, no private node | none (no class/id; page title not relied on) |
| Chromium 156 incognito | `Parity Page - Chromium (Incognito)` | 260 nodes, 6.2-7.0 ms | avatar node name `Incognito`, description `You're Incognito`, class `AvatarToolbarButton`, id `view_1018` |
| Chromium normal | `Parity Page - Chromium` | same chrome shape, no incognito label | avatar name `You`; no non-localized attribute difference |

Neither engine exposes a private-browsing state on the document object or in
`Document.GetAttributes`; the signal is on the top-level window `frame`. Parent chains observed:
Firefox document web -> internal frame -> scroll pane -> panel -> frame -> application; Chromium
document web -> panel(View) x3 -> frame(RootView) -> application.

Locale notes: Firefox's chrome markers are DOM class/id strings and are not localized; its
English title suffix is a fallback only. Chromium's avatar label is localized, while its window
title has the shape `<page title> - <product> (<profile/incognito suffix>)`; a normal page title
ending in parentheses still has the product appended after the parentheses.

## 2. Implementation

### 2.1 Source detection (`gorca-doc-source-atspi`)

- New module `crates/gorca-doc-source-atspi/src/privacy.rs`:
  - `classify_window(engine, frame_name, tree) -> Option<PrivateMark>` and
    `detect_private_window(conn, root_path, engine, budget) -> Detection` (`Private`, `Normal`,
    `Unknown`).
  - Firefox/Gecko: non-localized chrome tree markers first (`FirefoxChrome`), then the English
    `Mozilla Firefox Private Browsing` title suffix (`FirefoxTitle`).
  - Chromium/Blink: title shape `<title> - <product> (<localized suffix>)` with product list
    Chromium/Chrome/Google Chrome/Brave/Microsoft Edge (`ChromiumTitle`), then chrome
    name/description against a shipped localized incognito phrase list (`ChromiumChrome`).
  - The parent walk is bounded at 64 hops; the frame name and `Collection.GetTree` run
    concurrently under the same deadline.
- `crates/gorca-doc-source-atspi/src/source.rs`:
  - `SourceConfig.privacy` is set by the factory for Gecko/Blink; `None` for other engines.
  - One probe budget is 80 ms; the first build waits at most 100 ms for the probe before
    publishing content. The job is not cancelled on timeout: a late positive still emits the
    hint. `Unknown` schedules retries at 300/600/1200 ms (three retries, four probes total).
  - Positive result emits `DocHint::PrivateWindow { window }` once and logs only
    `phase="private_window"` with `doc` and `mark` (never a title/name). New-root resync
    (navigation) triggers a fresh probe; `Done`/`Unknown` fail open rather than blocking.
- `crates/gorca-model/src/doc.rs`: new `DocHint::PrivateWindow { window: NodeKey }`.
- No configuration key was added: detection is always on for the two known web engines and
  schema stays 6. This matches X-10 being a default exclusion rule, not a user preference.

### 2.2 Shared sticky secret path (`gorca-core`)

- `doc_actor`: a `PrivateWindow` hint marks the whole document sensitive through the existing
  X-5 path (`mark_all_secret`, fused records, translations, plugin masking) and stays sticky for
  the document; the hint is processed before a batched content flush if both arrive together.
  After a successful publish it sends `DocNotice::PrivateWindow { doc, window }` once.
- `browse`: the Reader turns that notice into `WebEffect::SecretWindow { window }`.
- `runtime`: the app handle records the window frame in `private_windows` (shared with direct
  fetch) and sends `FillMsg::SecretWindow`; if the fill queue is full, a bounded retry task sends
  it off the caller's thread instead of dropping a privacy mark. Direct fetch replies are
  fail-closed if the node's joined document is secret or its ancestry is under a private window.
  The X-6 incomplete-ancestry fallback excludes private-window subtrees, so secret marks in a
  private window do not over-secret a normal window of the same browser process.
- `app_actor` / `FuseWriter`: `mark_private_window` records the window frame sticky across
  resets; existing subtree nodes (including child-first arrivals) are marked `SemFlags::SECRET`
  in the fused engine and plugin rows are masked; later snapshots under the window are marked in
  `apply_one` by ancestry. Nodes that arrive under an already-private ancestor are marked
  directly, so a streaming private page does not rescan its whole subtree per step.
- `review`/`vact` notice matches ignore the new notice variant; existing secret handling for
  speech, find, copy, elements, history and logs is inherited through the shared secret flags.

### 2.3 Known limits / bounds

- Detection starts at document creation; browser chrome that was already fused before any
  document in that window existed is marked only when the `SecretWindow` notice reaches the app
  actor (it then marks the existing window subtree).
- A hung or unreadable browser chrome tree fails open after at most 100 ms before first content
  and retries three times in the background; a late answer still marks existing content.
- Chromium chrome labels are localized and matched against the shipped phrase list; a locale
  outside that list relies on the title shape. The title shape assumes the untranslated browser
  product and would treat any other parenthesized suffix after the product as private (fail-closed
  secret, never a leak).
- Firefox's title fallback is English; its primary chrome class/id markers are not localized.
- Only real Firefox ESR and Chromium were probed; Chromium forks (Brave/Edge) are covered only by
  the product-name list and structural shape, not live-tested. Non-web document sources do not
  probe windows.
- The tracked test suite exercises the detector with a fake AT-SPI peer and the core secret
  paths; the real-browser private-window probe is preserved under
  `docs/reports/2026-12-21-web-engineer-x10-results/private_window_probe.py` and is not a CI
  target.

## 3. Real private-window probe evidence

Run inside `tools/private-session.sh --unsafe` against `/tmp/x10-target/debug/gorca` (debug build
with this tree):

| Engine | Probe | Daemon log | Speech canary |
|---|---|---|---|
| Firefox ESR `--private-window` | `x10-firefox/probe.json` | `phase="private_window" doc=1 mark=FirefoxChrome` | `canary_in_speech: false`; speech: window title/panel, `X10 Private Probe, document`, `browse mode`, `main landmark` |
| Chromium `--incognito` | `x10-chromium/probe.json` | `phase="private_window" doc=1 mark=ChromiumTitle` | `canary_in_speech: false`; speech: `main landmark` |

Both probes opened `page.html` with `X10_PRIVATE_CANARY_5c31` (and `x10privatecanary`) and
pressed say-all plus Document review line navigation; the canary was not spoken. Full logs,
daemon logs and page are preserved under
`docs/reports/2026-12-21-web-engineer-x10-results/x10-{firefox,chromium}/` and `.log`.

## 4. Browser residuals from R4/S-17/R10

No browser-side product code needed changing for these residuals:

- **R4 browser `caret_where` -> `no location`**: allowed by ADR-0035 §2.7 when a non-editable
  document has no tracked text caret and no usable focused-object bounds. `tests/parity/r4_run.py`
  already accepts `no location` for both browser targets (`document: caret_where` expectation at
  `tests/parity/r4_run.py:651-653`), and the S-17 final acceptance and R10 recheck both record
  Firefox 44/44 and Chromium 44/44. The S-17 report explicitly lists `no location` as accepted
  product behavior. Expectations were not weakened for Shell/VTE and no product bug was found
  behind this row.
- **R4 Chromium initial Document line**: product default `browse.say_all_on_load = true` makes
  Chromium auto-read and move the browse cursor; the harness writes
  `[browse] say_all_on_load = false` for Chromium only. This is existing harness behavior
  (`r4_run.py:64-72`) and is not a product bug.
- **R10-M1 (Gecko astral line width)**, **R10-S2 (wire offset clamps)** and **R10-S3
  (zero-width blank navigation)** are already fixed in `980d3d15`
  (`crates/gorca-core/src/review/text.rs:1196` uses `text.chars().count()` for `Utf16Bom`;
  R10-S2/S3 fixes in connector/core), verified by the preserved
  `docs/reports/2026-12-21-test-engineer-r10-recheck.md` and its results (R10 unit regressions
  14/14 core + 2/2 connector, real Gecko astral probe 5/5, Firefox/Chromium 44/44). No further
  product fix was made here.
- **R10-S1 stale README/CHANGELOG**: the working tree already has the corrected
  `tests/parity/README.md` Chromium-only wording; this pass did not commit docs and added the
  X-10 notes to `docs/status.md`, `docs/config-reference.md`, `docs/plan/phase-3.md`,
  `docs/decisions.md` and ADR-0002.

### Browser R4 rerun on this tree

`tools/private-session.sh --unsafe -- /usr/bin/python3 tests/parity/r4_run.py ... --gorca
/tmp/x10-target/debug/gorca`:

- **Chromium: 44 steps, 0 failed** (`r4-chromium/{r4.json,r4.md,run.log,daemon.log}`).
- **Firefox: 44 steps, 0 failed** (`r4-firefox/{r4.json,r4.md,run.log,daemon.log}`).
- An earlier debug Firefox attempt during high host load failed 2 steps (`R4-32 document:
  cur_line`, `R4-12 desktop: object.current`) with daemon warnings `grab call timed out; the
  manager is slow generation=... call="SetKeyGrabs"` and `grabbed modifier predicted stuck in
  Mutter`. It was a private-session/Mutter environment failure under load; the retry after load
  dropped passed. **Process note:** the first attempt's output directory was overwritten when
  the retry was written into the same path, contrary to the keep-failures rule; the final
  passing artifacts are preserved and this condition is recorded here. A first Chromium debug
  attempt aborted during setup (`RemoteDesktop Start failed: Timeout was reached`) before any
  steps; its partial directory was also replaced by the successful rerun.

## 5. Tests and gates

All build/test gates were run with the dedicated target and `CARGO_BUILD_JOBS=6`; logs are in
`docs/reports/2026-12-21-web-engineer-x10-results/`.

| Check | Result | Evidence |
|---|---|---|
| `cargo test -p gorca-doc-source-atspi` | **63 lib + 54 fake_peer passed, 0 failed** | `doc-source-tests.log`; 6 new fake-peer tests: Firefox private markers hint before content, Firefox normal no hint, Chromium localized title hint, Chromium avatar incognito label hint, Chromium normal page parentheses no hint, hung window frame does not hold first content; 4 new privacy unit tests |
| `cargo test -p gorca-core --lib` | **1682 passed, 0 failed, 10 ignored** (68.16 s) | `core-lib-tests.log`; includes 6 X-10 tests (doc actor pre-first-content and late hint, app fuse subtree sticky and child-first, app actor FillMsg, runtime local marks/X-6 exclusion) and browse notice test. An earlier full run under heavier load had 1 failure in the unrelated existing `doc_actor::fuse::tests::a_navigation_to_another_origin_delivers_no_row_of_the_new_generation`; it passed on isolated rerun and in the final full run. |
| `cargo test -p gorca-core --test secret_x5_x6` | **10 passed, 0 failed** | `secret-x5-x6-tests.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | **PASS (exit 0)** | `workspace-clippy.log` (after fixing our X-10 lints; earlier failures in concurrent files were fixed by their owners) |
| `cargo fmt --all -- --check` | **PASS (exit 0)** | `fmt-check.log` |
| `cargo run -p xtask -- deps` | **PASS**: 48 crates, 330 packages; env/entry strings/legacy/host feature/secret rules ok; 1228 literals, 253 allowed | `xtask.log` |
| `cargo run -p xtask -- strings` | **PASS**: 1228 literals, 253 allowed | `xtask.log` |
| `cargo run -p xtask -- legacy` | **PASS**: no legacy API use, no allowlist | `xtask.log` |
| Real X-10 Firefox/Chromium private-window probes | **2/2 detected, canary absent** | `x10-firefox/`, `x10-chromium/`; logs above |
| Browser R4 debug rerun | **Firefox 44/44, Chromium 44/44** | `r4-firefox/r4.json`, `r4-chromium/r4.json` |

## 6. Files changed

Source (this task's slice; other agents changed unrelated files concurrently):

- `crates/gorca-doc-source-atspi/src/privacy.rs` (new)
- `crates/gorca-doc-source-atspi/src/source.rs`, `factory.rs`, `lib.rs`
- `crates/gorca-doc-source-atspi/tests/fake_peer.rs`
- `crates/gorca-model/src/doc.rs`
- `crates/gorca-core/src/doc_actor/{mod.rs,fuse.rs,tests.rs}`
- `crates/gorca-core/src/app_actor.rs`, `app_actor/{fuse.rs,tests.rs}`
- `crates/gorca-core/src/browse/{commands.rs,tests.rs}`
- `crates/gorca-core/src/runtime.rs`
- `crates/gorca-core/src/vact.rs`, `review/commands.rs` (exhaustive `DocNotice::PrivateWindow`
  arms only; `review/commands.rs` also carries other agents' in-flight edits)
- Docs: `docs/adr/0002-multimodal-perception-layer.md`, `docs/config-reference.md`,
  `docs/status.md`, `docs/plan/phase-3.md`, `docs/decisions.md`, `docs/reports/README.md`

Results (not committed): `docs/reports/2026-12-21-web-engineer-x10-results/` (logs, R4 browser
outputs, real private-window probes, probe script, raw AT-SPI probes).

## 7. Remaining / risks

- Host load caused one transient core-lib flake and the initial Firefox R4/Chromium setup
  failures; final runs are clean but were not a quiet-host benchmark.
- Real-browser private-window probe covers Firefox ESR `--private-window` and Chromium
  `--incognito` only; Firefox ESR/Chromium versions on this host (153.8esr / 156). Chromium forks
  and non-English Chromium chrome labels outside the phrase list remain heuristic.
- Full-queue retry for `FillMsg::SecretWindow` is implemented but not fault-injected in a test.
- Temporary build/probe directories under `/tmp` were removed after preserving results; no
  private session or recorded process remains.
