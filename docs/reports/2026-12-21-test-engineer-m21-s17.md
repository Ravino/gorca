# M21 S-17 — Parity matrix R4, R2/R3 measurement and acceptance evidence

Date: 2026-12-21 (test run 2026-12-20/21 UTC). Agent: test-engineer. No commits; no live
session or live bus touched. Results are kept under
`docs/reports/2026-12-21-test-engineer-m21-s17-results/`.

Snapshot: HEAD `42404f1786c750232e648b77b4827c5ca4857a1c` via `git archive HEAD` into
`/tmp/gorca-s17-src` (81 MB), release binary built with a dedicated
`CARGO_TARGET_DIR=/tmp/gorca-s17-target` (`--release`, debuginfo off for the daemon build).
`cargo xtask build-ext` was then run from the snapshot so `ext-gnome-shell`/`ext-vte`
`gorca:ext@0.5.0` components were next to the binary; the pre-existing
`/usr/local/lib/gorca/extensions` copies are @0.4.0 and the HEAD daemon refuses them
(`built for gorca:ext@0.4.0, this host speaks gorca:ext@0.5.0`). With the freshly built
extensions, Shell and VTE daemon logs have no extension warning.

System-wide change: installed `python3-pyqt5` and `qtwayland5` (`apt-get install
--no-install-recommends`) to attempt the Qt row. Nothing else was installed; the packages were
not removed (reported as required).

## Gate summary

| Gate | Result | Evidence |
|---|---|---|
| R1 review step ≤3 ms p99 | PASS | S-11 release test; `cargo test --release -p gorca-core --lib review::tests::r1_` passed again in this build (`results/logs/extra-gates.log`); 212 existing `review::` release tests passed (`results/logs/core-review-release.log`). |
| R2 Document/Text first line (15 ms / 5 ms) | PASS | This build release: Document p50 134.565 µs / p99 226.091 µs; Text p50 287 ns / p99 723 ns (`results/logs/extra-gates.log`). |
| G4 where/caret_where ≤1 ms | PASS | `s17_g4_where_and_caret_where_release_timing` (2000 samples each): `review.where` p50 0.0006 ms, p99 0.0006 ms, max 0.0062 ms; `info.caret_where` p50 0.0033 ms, p99 0.0035 ms, max 0.0208 ms (`results/ch4-overlay.log`). |
| R3 navigator click → action/pointer delivered (50/20 ms) | FAIL end-to-end | S-15 raw real-helper round trip passed (max click 5.5 ms, window 7.9 ms) and is the only passing part. In this S-17 real-helper private-Shell run `mouse.route_to_review` and `mouse.review_to_pointer` both said `No location` on a GTK4 button; `mouse.left_click` delivered no app CLICK; `review.activate` said `cannot activate` (GTK4). See `results/helper-e2e/run.log` and BUG-E/BUG-B. |
| R4 40 steps × 8 surfaces, 0 GAP at P0 | FAIL | GTK4 and desktop root have P0/P1 gaps; Qt/Electron blocked/unavailable; see matrix. |
| G1 10k/100k snapshot ≤5/50 ms | PASS median (p99 10k over) | S-16 report: 10k best 4.535 ms / median 4.624 ms / p99 5.451 ms at load 9.6; 100k best 43.498 ms / median 44.361 ms / p99 48.511 ms. Best/median pass; 10k p99 5.45 ms is over 5 ms under shared load. Not rerun. |
| G2 StablePath recall ≥95% | PASS | S-16 SPA reload/app-restart fixtures and 20 `gorca-graph` tests (re-run in release here: 20 passed). |
| G3 JSONL canary, raw text, determinism | MIXED | Canary/raw text: PASS (S-16 + this run: 0 canary matches in `results/graph/*.jsonl`). Determinism: fixed-key unit test byte-equal; two CLI exports of the same fixture differ in 1312 bytes / 1 byte length because of the fresh per-run export key (BUG-G). |
| JumpTo smoke | PASS | `cargo test --release -p gorca-core --lib review::jump`: 3 passed (surface stale/desktop/document). |
| CH4 review/marks/say-all/find/clipboard + X-5/X-6 | PASS in core; real-app gaps | Overlay sweep: 0 canary bytes in speech, say-all chunks, clipboard, Text fetches and Review Debug for Object/Screen/Text/Terminal-X-11/X-5/X-6; secret all-line Screen model fails closed (zero chunks); non-secret control speaks all lines; Screen copy of a mixed model copied `Cancel` with secret zones dropped (`results/ch4-overlay.log`). Helper world CH4 secret fixture: no canary in speech, logs or clipboard (clipboard was empty because copy said `nothing to copy`, BUG-F). Existing S-10 X-5/X-6 gates remain in `tests/chooser/s10_m15_gates.rs:349,690`. |
| xtask deps | PASS except snapshot git check | Snapshot: dependency (48 crates/330 packages), environment, entry, strings (1187 literals/243 allowed), host-feature and secret rules ok; legacy rule reports 10 cut-over violations because `git archive` has no `.git` history for the ancestor check. S-16 ran the full-tree rule pass. |

Graph export commands (release binary, fixture mode; exit 0 each, files mode 600, keys 600/33 B):

```
gorca debug graph-export --fixture tests/parity/fixtures/graph-doc-canary.json --format jsonl --out .../doc-canary.jsonl --state-dir .../state-doc
gorca debug graph-export --fixture tests/parity/fixtures/graph-desktop-x5.json --format jsonl --out .../desktop-x5.jsonl --state-dir .../state-x5
```

`doc-canary.jsonl` = 2601 B; second run = 2602 B; `cmp` differs in 1312 bytes. `desktop-x5.jsonl`
= 1140 B (app-sensitive X-5 fixture, `redacted:true` rows). No `S17CANARY`/`CH4_SECRET` matches.
Live daemon graph source remains the S-16 open fixture-seam decision (no live export CLI).

## R4 parity matrix

Runner: `tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/r4_run.py --out ... --gorca
/tmp/gorca-s17-target/release/gorca --target <t>` (private headless Shell/dbus-daemon/a11y bus,
NVDA desktop preset, SSIP capture, Mutter virtual keyboard). Each target dir holds `r4.json`,
`r4.md`, `run.log`, app/daemon logs. `review.above`/`below` are absent from `nvda-desktop.toml`;
the harness added `[keymap.global]` bindings `gorca+alt+kp_left/right` for those two rows only
(see GAP-1). Observed e2e first-speech times (key mark to SSIP capture, not gorca-side) were p50
43 ms on every target, p95 47–115 ms, max 136 ms; these are wall/capture numbers and do not
replace R1/R2 measurements.

| Surface | Steps | Pass / Fail | Coverage and failures |
|---|---|---|---|
| GTK3 (`r4/gtk3`) | 64 | 56 / 8 | Object nav, object Text source (Entry and multiline Notes; cur/next/prev/top/bottom/word/char/where), `review.activate` (title becomes `Parity gtk 3 Activated`), Screen lines/top/bottom/words/chars/pages/above/below/where/caret_where/follow toggles, Screen say-all/abort, `info.read_window`, mode cycle, copy mark/to_mark, to_focus. Failures: 2 are harness expectations for a single-line Entry (next_line=`Bottom`, prev_line=`Top` are correct); 1 is text say-all started at the last line (spoke `echo foxtrot`); 5 are the desktop-root block (BUG-D). No other product failure. |
| GTK4 (`r4/gtk4`) | 64 | 43 / 21 | Screen review passes (31 rows incl. above/below with custom binding, pages, where/caret_where, toggles); object nav passes. Failures: Entry/Notes object Text source flat fallback (`Name entry edit`, `Notes text edit`, `Bottom`, `Top`, `no location`) — 8 product + 2 single-line Entry boundary expectation errors (next/prev `Bottom`/`Top`); object text say-all `blank`; `review.activate` `cannot activate`; Screen say-all silent, abort fails, read_window silent; 5 desktop-root rows; 1 `seek: Name entry` `object.current` returned empty after mode switch (probe v3 returned it; recorded as intermittent/harness-visible). See BUG-A/B/C/D. |
| Qt5 (`r4/qt5`; attempts 1/2) | 22 | 16 / 6 (all blocked) | BLOCKED: window maps and takes focus, but the daemon sees `no focus` for the entire run and review never becomes active. Qt5 package `libqt5gui5t64 5.15.15+dfsg-6+deb13u1` links no `libatspi` and ships no Qt AT-SPI bridge plugin (`ldd`/file search empty); `QT_ACCESSIBILITY=1` did not change it. V-Q1 extents therefore unmeasured. The 16 "PASS" rows only matched non-empty `no focus`/`no action`; treat as 0 meaningful coverage. Both attempts preserved (`qt5-attempt1-no-atspi-focus`, `qt5`). |
| Electron | — | — | GAP: no Electron binary installed (Chromium covers the engine family only). |
| Shell (`r4/shell`) | 21 | 18 / 3 | Private Shell quick settings: object current/next/prev/parent/first_child, flat Screen lines/top/bottom/word/char/where, say-all, read_window, mode cycle, copy mark pass. Fails: harness `hide overview` eval step (no speech, not a review command); `info.caret_where` `no location`; desktop root (BUG-D). |
| VTE (`r4/vte`) | 21 | 15 / 6 | Real `gnome-terminal-server` + gnome-terminal: Screen top/next/prev/word/char/where, `info.read_window` (`alpha bravo`, `charlie delta`, `echo foxtrot`, `caret left bracket`), mode cycle, object nav, copy mark pass; `say_all` silent and abort misbehaves (first chunk only after stop); `caret_where` `no location`; `copy_mark` `no location` at the empty prompt line; first `cur_line` after focus spoke `no focus / Parity Term, Terminal / blank` (cursor at prompt; harness expectation was alpha/charlie); desktop root BUG-D. Extension loaded (no daemon warning). |
| Firefox (`r4/firefox`) | 44 | 43 / 1 | Document review lines/words/chars/top/bottom/pages, where (line 19 col 1), mode cycle Document→Screen→Object→Document, doc object nav, find `alpha` (match 1–2 of 4, F3/Shift+F3), Document say-all/abort/read_window, follow toggles, copy mark/to_mark, Text field/textarea lines and where, desktop root (application→window→desktop) all pass; password canary not spoken. Fail: `info.caret_where` `no location` in Document (focus not in an editable; likely expectation N/A). |
| Chromium (`r4/chromium`) | 44 | 42 / 2 | Same coverage as Firefox; find, say-all/abort/read_window, text field/textarea and desktop root pass; password canary not spoken. Fails: first `document: cur_line` spoke `Last paragraph delta echo foxtrot.` (initial document cursor at last paragraph; expectation wanted parity/alpha/heading — likely N/A); `info.caret_where` `no location`. |

Other R4 rows/gaps: `review.next_surface`/`prev_surface` are unbound in presets (covered by
S-14b unit tests, not e2e); `review.toggle`, `review.simple`, `review.move_focus` e2e not driven
(helper route failed); copy-marks clipboard through the real helper failed BUG-F; pointer rows
failed BUG-E; `review.above/below` preset gap GAP-1. Expected-fail table currently has no
documented-toolkit entry for the failures below; they are product or environment gaps.

## Helper world (real gorca-helper@gorca v4 + clipboard + pointer)

`bash tests/parity/helper_world.sh /tmp/gorca-s17-helper-work /tmp/gorca-s17-target/release/gorca
-- /usr/bin/python3 tests/parity/helper_e2e.py results/helper-e2e /tmp/gorca-s17-helper-work`
(private headless Shell, allow-listed daemon copy `rs-a` with capture/pointer/clipboard, py-d
clipboard reader). Attempt 2: 17 checks, 9 failed; attempt 1 kept under `helper-e2e-attempt1`
(chord mistakes corrected in attempt 2: lock toggle is plain Shift+KP_Div, not Insert+Shift).

- PASS: GTK4 focus; review entered and Screen kind set; screen cur_line; copy_mark sets phrase;
  next_line `alpha bravo`; end_of_line `o`; to_mark `moved to start mark, Name entry edit`;
  lock toggles `Left button locked` / `Left button unlocked`; secret fixture launch and lines
  (`Password field password edit`, `visible line`, top `Parity Secret Close button`, bottom
  `Visible omega`); secret copy_mark, copy, say_all; CH4 canary absent from speech/logs/clipboard.
- FAIL: `review.copy` after mark→next_line→end_of_line says `nothing to copy`, clipboard len 0
  (BUG-F), both for the visible text and the secret fixture; text-object copy also `nothing to
  copy` (flat fallback); `mouse.route_to_review` `No location`; `say_position` `window, 260, 210`
  (passes, pointer not on the button); `mouse.left_click` speaks `Left click` and moves focus to
  `Notes text, edit`, no app CLICK, R3 wall None; after re-entering Object review and seek
  `Activate me`, `review.activate` says `cannot activate`, no CLICK; `mouse.review_to_pointer`
  `No location`; secret fixture copy yields empty clipboard (no leak, but unusable).

## Bugs for owners (HEAD line numbers; product code not changed)

- **BUG-A (P0, GTK4) Object Text source always falls back to flat presentation.**
  Repro: GTK4 fixture, focus Name entry, Insert+KP7 → `object review`, KP8 → `Name entry edit`
  (expected `alpha bravo`); seek Notes text, KP8 → `Notes text edit`, KP9 → `Bottom` (expected
  `charlie delta`), KP7 → `Top`, where → `no location`. GTK3 target passes the same rows; probe v3
  raw AT-SPI `GetStringAtOffset(0,3)` on the Notes TextView path returns `('alpha bravo',0,11)`,
  while `GetText` path-based VisibleLines works (Screen review speaks `alpha bravo`). Likely the
  connector per-node AtOffset path fails/returns an error that `review_text_fetched` treats as
  failure and `mark_text_failed` pins flat. Code: `crates/gorca-core/src/review/commands.rs:2510`
  and `:2677`, `crates/gorca-core/src/review/text.rs:1253`,
  `crates/gorca-connector-atspi/src/text/mod.rs:181`, `fetch/caller.rs:658`; probe evidence
  `results/probe-gtk4-v3/run.log`.
- **BUG-B (P0, GTK4) `review.activate` cannot activate a real GTK4 button.**
  Repro: GTK4 `Activate me` Object navigator, gorca+KP_Enter → `cannot activate` in 43 ms; no
  CLICK in app log and title unchanged. Raw pyatspi `queryAction().doAction(0)` succeeds; the
  same script on GTK3 changes the title to `Parity gtk 3 Activated` (R4-11 PASS).
  Code: `commands.rs:5311` (`exec_act` only calls `ActionReq::DoDefault` on the current node; it
  does not walk ancestors as ADR-0035 §2.6 says), connector `fetch/review.rs:457`/`:523`,
  `fetch/caller.rs:854`.
- **BUG-C (P0, GTK4 + VTE) Screen `review.say_all` and `info.read_window` silently produce
  nothing.**
  Repro GTK4: Screen review cur_line works (`alpha bravo`, `Activate me button`), KP_Add gives
  no speech, Insert+B gives no speech; GTK3/Shell say-all+read_window and Firefox/Chromium
  Document say-all pass. Repro VTE: Screen top/read_window speak the terminal lines, KP_Add is
  silent (abort path then speaks `caret left bracket` only after the stop key). Core unit
  non-secret Screen model emits chunks; unit model whose lines all carry secret zones fails
  closed with zero chunks (`results/ch4-overlay.log`). Probable cause: `line_say_all_line_secret`
  (`commands.rs:3898`) uses `node_secret_now` (`:3242-3249`, `Lookup::Miss` → `true`), so a
  real-app model zone whose key is not a mirror hit aborts say-all. Needs owner confirmation and
  a distinction between "model zone whose snapshot was not mirrored" and secret.
- **BUG-D (P0/P1) Desktop root unreachable from GTK3/GTK4/Shell/VTE windows.**
  Repro: any GTK3/GTK4 run, Object navigator at the window, Insert+KP8 (`object.parent`) →
  `No containing object` on the first press; walking 16 steps never says `desktop`. Firefox and
  Chromium reach `application` → `desktop` (R4-12 PASS). `review/desktop.rs:23-76` `surfaces()`
  expands an application root to its window children only when the mirror child list is
  `Known`; when the app root has no known children it returns the root itself, so
  `parent_is_desktop` (`desktop.rs:79-80`) is false for the real window and `objnav` stops at the
  surface root. `is_app_root` is `crates/gorca-core/src/nodekind.rs:21`. This violates ADR-0035
  §2.6 "from an app root, object.parent reaches ReviewNode::Desktop".
- **BUG-E (P1) Pointer review round trip fails in the real helper world.**
  Repro: helper_e2e on GTK4 `Activate me` Object navigator; Insert+KP_Div (`mouse.route_to_review`)
  → `No location`; `say_position` works (`window, 260, 210`); KP_Div (`mouse.left_click`) clicks
  at the current pointer (focus moves to Notes, no app CLICK); Insert+KP_Mul
  (`mouse.review_to_pointer`) → `No location`; review.activate also fails BUG-B. S-15's raw helper
  v4 round trips (5.5 ms click / 7.9 ms window) pass; S-15 explicitly left the full private AT-SPI
  rig round trip unrun. Code: `crates/gorca-core/src/review/pointer.rs`,
  `crates/gorca-core/src/runtime.rs` `hit_review`, `crates/gorca-shell-helper/src/client.rs`.
- **BUG-F (P1) Screen/text copy marks produce `nothing to copy` on GTK4 in the helper run.**
  Repro: helper attempt 2 `copy_mark` (PASS phrase), KP9 next_line `alpha bravo`, KP3 shift
  end_of_line `o`, gorca+F10 (`review.copy`) → `nothing to copy`, clipboard empty; `to_mark`
  works; secret fixture also `nothing to copy`; text-object flat mark→next_word→copy also
  `nothing to copy`. Core unit Screen copy over a mixed model copies visible `Cancel` with secret
  zones dropped, so this is a real-app model/anchor mismatch (model id or `by_node` target)
  in `commands.rs:4685-4773` and `copy_screen` `:4960-5005` / `exec_copy` `:5009`.
- **BUG-G (P1, open design) G3 CLI determinism.** Repeated `gorca debug graph-export` on the same
  fixture writes different bytes (1312 differing bytes, 2601 vs 2602 B) because each CLI process
  uses a fresh per-run export key; the fixed-key unit test is byte-equal. ADR-0035 G3 says
  "byte-equal for same input"; S-16 notes the persistent-vs-per-run key split is awaiting owner
  confirmation. Results `results/graph/*`.
- **GAP-1 (preset) `review.above`/`below` are not bound in `nvda-desktop.toml`** (only
  orca-desktop/laptop). R4-25 passed only with the harness's `[keymap.global]` custom binding
  `gorca+alt+kp_left/right`; a user with the NVDA preset has no chord. S-14a said bindings in
  four presets; docs/config-reference should either list this or presets should add it.
- **GAP-2 (build/deploy) stale installed extensions @0.4.0** are rejected by HEAD host @0.5.0;
  `cargo xtask build-ext` is required next to the binary (fixed for this run; not a product code
  change).
- **GAP-3 (environment) Qt5 has no AT-SPI bridge on this Debian package** (`ldd libQt5Gui` has no
  atspi/dbus; no Qt accessibility plugin), so the Qt row and V-Q1 are blocked; Electron absent.

## Preserved failures / results

- `results/r4/gtk4-attempt1-screen-kind-and-harness` (early Screen-kind/harness run),
  `gtk4-attempt2-spawn-race` (launch failed), `gtk4-attempt3-object-mode-spawn-fixed` (12 fails;
  before final strict expectations), `gtk4` (attempt 4, 21 fails), `gtk3`, `qt5-attempt1-no-atspi-focus`,
  `qt5`, `shell`, `vte`, `firefox`, `chromium` — all kept with `r4.json`, `r4.md`, `run.log`.
- `results/helper-e2e-attempt1`, `results/helper-e2e` (attempt 2), `results/graph`,
  `results/probe-gtk4{,-v2,-v3}`, `results/ch4-overlay.log`, `results/logs/` (build, core review,
  extra gates, diag, xtask deps), `results/helper-e2e/*.log`.
- Cleanup: `/tmp/gorca-s17-src`, `/tmp/gorca-s17-target`, helper work dirs and temporary logs
  removed; results dir 552 KB; no private session or recorded PID left running by S-17.
