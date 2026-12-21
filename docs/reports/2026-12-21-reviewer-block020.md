# Reviewer — Block 0.2.0 stability block (`52ab413d`, `f76d9637`)

Date: 2026-12-21. Agent: reviewer. No repository code was modified, no commit made, no live
session touched. All builds/tests and probes ran in a disposable `git archive HEAD` copy under
`/tmp/gorca-review-src` with a dedicated target dir under `/tmp` (removed after the run); probe
sources and notes are left in `/tmp/gorca-probes-saved/`.

Reviewed commits:

- `52ab413d` — `feat(fact): wire the M23-0 fact runtime into the core and daemon`
- `f76d9637` — `feat: close the 0.2.0 stability block — X-10 private windows, Shell/VTE fixes,
  vactions and fact wiring`

Cross-checked implementer reports:

- `docs/reports/2026-12-21-wasm-engineer-m23-0-core-wiring.md`
- `docs/reports/2026-12-21-web-engineer-x10-private-and-browser-fixes.md`
- `docs/reports/2026-12-21-lpe-block020-shell-vte-terminal-fixes.md`
- `docs/reports/2026-12-21-rust-engineer-block020-vactions-remaining.md`

and the recorded artifacts under `docs/reports/2026-12-21-web-engineer-x10-results/`,
`...-lpe-block020-results/` and `...-wasm-engineer-m23-0-core-wiring-results/`.

## Verdict

**PASS WITH FIXES — 3 must-fix, 8 should-fix, 6 nits.**

The block lands a large amount of correct work: M23-0 fact-runtime wiring, X-10 document-level
secret marking, X-11 lookback carry, terminal/Shell `caret_where`, virtual-button stops, L3 popup
follow/return, pointer aim geometry, class-token await, and the Block 8 fact-grant fixes. The
baseline suites and clippy are green on HEAD and all implementer reports match the tree except
where noted below.

The must-fixes are all in X-10: one over-marking defect that breaks normal Chromium windows
permanently, and two fail-open paths in the window/direct-fetch secret guards when the app mirror
lacks an ancestor snapshot. All three are reproduced by probes (P1–P3). Should-fixes cover the
X-10 probe error/timeout semantics, terminal X-11 over-marking on scroll-up, the pre-existing
`SecretLines` window-renewal gap, hidden-popup close, review activation of virtual buttons,
destructive confirmation from the elements list, the open M-14 p99 budget, and stale docs.

## Ranked findings

| ID | Severity | Area | Finding |
|---|---|---|---|
| **B20-M1** | Must-fix (functional over-marking; privacy-safe) | `crates/gorca-doc-source-atspi/src/privacy.rs:188-250` | X-10 Chromium/Firefox chrome-marker scan inspects the **whole** `Collection.GetTree` reply of the window frame, which on Chromium/Firefox includes the web page subtree and page-tab titles. Any normal page or tab whose accessible name/description contains a phrase from `INCOGNITO_PHRASES` (`privacy.rs:128-178`: "incognito", "private browsing", "private window", "privater modus", "инкогнито", …) marks the normal window private, permanently. Reproduced by probe P1 with the recorded normal fixture's shape. |
| **B20-M2** | Must-fix (privacy fail-open) | `crates/gorca-core/src/runtime.rs:1281-1284,1625-1647,1666-1694,1735-1747` | X-10 direct-fetch guard fails open when the mirror ancestry of a fetched node is incomplete: `snapshot_chain_in_private_roots` and `in_private_roots` `break` on a mirror `Miss` and return false, and the X-6 gap fallback (`mirror_has_prompt_root`) explicitly excludes private roots; nothing then marks the reply secret unless its *direct* parent is a private root. A first fetch of a nested native node (address bar/toolbar child) inside a private window with a missing intermediate parent is spoken, logged to speech history and the presentation log unmarked. Reproduced by probe P2. |
| **B20-M3** | Must-fix (privacy fail-open) | `crates/gorca-core/src/app_actor/fuse.rs:925-938,1008-1039,1041-1105` | X-10 app-actor subtree marking misses descendants when the private window frame `W` is not yet fused (or never fetched) at hint time: `in_private_window` checks only `snap_parent == W` and the fused engine parent chain (orphans store `parent = None`), so a grandchild `G` under a direct child `D` is unmarked; when `W` later fuses, `D` is already SECRET, so the "non-secret direct child" trigger does not set `private_dirty` and `enforce_private` does not run. Probes P3a and P3b fail as expected. |
| **B20-S1** | Should-fix (privacy; timing-dependent) | `crates/gorca-doc-source-atspi/src/privacy.rs:371-389`; `source.rs:921-940,943-986,1199-1204` | X-10 probe: fast D-Bus errors on both frame name and chrome tree classify as `Detection::Normal` (no retry); a probe exceeding the 100 ms first-content wait is dropped (`*job = None`, task detached) so its late positive result is lost, contrary to the comment "its later positive answer still marks the doc and window". Retries only start ≥300 ms later; repeated timeouts leave the private window unmarked for ~2.1 s, or until navigation once retries stop at `Unknown`. |
| **B20-S2** | Should-fix (functional; X-11 scope) | `crates/gorca-core/src/terminal.rs:216-225,402-406`; `crates/gorca-core/src/find/mod.rs:366-406` | Terminal X-11: any `Some(_)` alignment where the matched run does not start at the new top (scroll-up in review/scrollback, TUI repaint, resize reflow) calls `force_secret_prefix()` (`prompt_following = 3`, `pem_remaining = 200`), marking the whole visible screen and the next ~200 classified rows secret. Probe P5: 5 plain rows become `[true×5]` after a scroll-up and remain secret after scrolling back down; copy/find silently drop normal text and X-11 cannot be disabled. |
| **B20-S3** | Should-fix (privacy recall; pre-existing `5f8ceb23`) | `crates/gorca-core/src/find/mod.rs:366-379` | `SecretLines::is_secret` returns true immediately when `prompt_following > 0` or `pem_remaining > 0`, so a prompt or credential line inside a pending window never sets/renews the window. Probe P6: `API_KEY=…`, `Password:`, … gives `[true,true,true,true,false,false]` where prompt + 3 lines requires `[true,true,true,true,true,false]`; the third line after the prompt (or after a credential line inside a window) becomes searchable/copyable. |
| **B20-S4** | Should-fix (functional; L3 contract VA-14) | `crates/gorca-core/src/browse/commands.rs:1787-1790,2051-2075` | A followed popup closed by hiding (`display:none`, `aria-hidden`, `aria-expanded=false`; Chromium keeps hidden nodes attached with `NodeFlags::HIDDEN`, see `chr_normal_full.txt:21,124,185`) is still `is_attached`, so `web_origin_changed` returns early: `origin.popup` stays `Some`, `popup_open` stays true (Escape keeps going to the page), the cursor stays in the hidden subtree and the origin return never runs. Probe P4 reproduces. |
| **B20-S5** | Should-fix (functional; ADR-0028 §2.2, VA-6) | `crates/gorca-core/src/review/commands.rs:5668-5680`; `review/docwalk.rs:563-570`; `browse/commands.rs:4299-4316`; `browse/elements.rs:96-116` | Review activate (`review.activate`) on a visible virtual button never runs its action: `exec_act_doc` uses `activate_target`, which skips synthetic nodes and returns `None` (probe P7: `activate_target=None`), so the user hears "Cannot activate"; `review.move_focus` uses `focus_target`, which returns the synthetic node (`focus_target=Some(button)`), and the doc actor silently drops the synthetic `DocAction::Focus` (no source id). Object navigation reaches virtual buttons per ADR-0028, and Enter on it must run the action. |
| **B20-S6** | Should-fix (functional; VS-8) | `crates/gorca-core/src/vact.rs:743-760,952-1023`; `browse/elements.rs:96-116`; `chooser/reader.rs:383-393` | A destructive virtual-button action activated from the elements list can never be confirmed: the first `ChooserActivate` arms `Confirming { from_activate: true }`; the second `ChooserActivate` goes through `vact_on_key`, where `same_gesture` only accepts `BrowseActivate` for `from_activate`, so it calls `vact_cancel_silent()`; `elements_activate` then re-arms a fresh confirmation instead of executing. Warning repeats forever (code-inspected; not probed). |
| **B20-S7** | Should-fix (performance budget / evidence) | `crates/gorca-core/src/fact_runtime.rs`; `docs/reports/2026-12-21-wasm-engineer-m23-0-core-wiring.md:106-124,145-148` | M-14 combined admission p99 (offer + slice/admitted) is **3.224 µs vs the ≤1 µs budget (FAIL)** on a loaded host (slice wall p99 6.09 µs PASS); M-11a loaded p50/p99 4.01/16.43 µs is FAIL (baseline 3.94/16.76 µs, pre-existing under load). K2 idle A/B p99 0.890→0.891 ms (+0.001 ms) is the only live check; no K2s flood or quiet-host B-FUSE/M-14 rerun. `fact_runtime_tick` (`runtime.rs:1071`) takes the shared state mutex every 1 ms. |
| **B20-S8** | Should-fix (docs honesty) | `docs/status.md:116,140-146`; `docs/plan/phase-3.md:166-172,181`; `docs/decisions.md:521` | Stale/contradictory docs at HEAD: `status.md:116` says the fact-source runtime is "not yet wired into the daemon" and `phase-3.md:181` says "M23-0 is not wired into core/daemon" (contradicts `52ab413d`, `decisions.md:519`, `phase-3.md:127`); `phase-3.md:166-170`, `status.md:140-146` and `decisions.md:521` call Block 0.2.0 work "uncommitted working tree" although it is in `f76d9637`. |
| **B20-N1** | Nit (policy verification) | `crates/gorca-core/src/fact_runtime.rs:1259-1290`; `gorca-fact-api/src/runtime.rs:1382-1418`; `state.rs:727-740`; `doc_actor/fuse.rs:738-760` | `FuseStage::reset` calls `close_scope` → `forget_scope`, which clears per-scope quarantine/pause/revocation memory for `doc_scope(app, doc)`. Source-wide (`quarantines`, peer) memory is untouched, so this is likely intended, but if a `DocDelta::Reset` can occur in the same `DocId` after quarantine, that source reopens with a clean scope book. Confirm or regenerate the scope on navigation. `close_scope` also leaves empty mailbox map entries (small, per-writer keys; cleaned on `take_events`). |
| **B20-N2** | Nit (bounded privacy mark drop) | `crates/gorca-core/src/runtime.rs:2282-2325` | `send_secret_window` retries a full fill queue under a process-wide static cap of 4 and only when `tokio::runtime::Handle::try_current()` succeeds; otherwise the app-actor mark is dropped (logged). The handle set is updated synchronously, so direct-fetch guard still sees it, but `FuseWriter.private_windows` would miss it. Prefer per-window retry or resend on the next fill-loop turn. |
| **B20-N3** | Nit (recheck loss) | `crates/gorca-doc-source-atspi/src/source.rs:1199-1204` | `std::mem::take(&mut live.privacy_refetch)` consumes the flag before checking `privacy_job.is_none() && live.private.is_none()`; a root reset while a probe is running loses the recheck (same scope as B20-S1). |
| **B20-N4** | Nit (known X-10 limits) | `crates/gorca-doc-source-atspi/src/privacy.rs:68-177` | Detection depends on a finite localized Chromium phrase list and untranslated product/Latin frames; Firefox title suffix is English-only. ADR-0002 records this; residual risk for locales outside the list. Prefer Chromium chrome structure (avatar button class/role without page descendants, once B20-M1 is fixed) over localized text where possible. |
| **B20-N5** | Nit (perf, unmeasured) | `crates/gorca-core/src/browse/commands.rs:1713-1762,1821-1823`; `chooser/sources/elements.rs` | L3 records a full preorder ID snapshot per action and rebuilds a `HashSet` of all IDs on each `Changed` within 1 s; the elements source with `report.virtual_buttons=false` scans all `Cat::BUTTON` nodes per count/page. Not measured on large documents; benchmark or cache. |
| **B20-N6** | Nit (process / stale reports) | `docs/reports/2026-12-21-web-engineer-x10-private-and-browser-fixes.md:168-174`; lpe/rust reports | Web report admits the first failing Firefox R4 output directory was overwritten by the retry (contrary to the keep-failures rule; only the pass is preserved). LPE kept its failures verbatim and the harness changes (`r4_run.py`: `setup` row R4-00, VTE printf without trailing newline, SHIFT focus warm-up, R4-38 moved before object nav) are fixture/alignment changes that do not relax assertions. LPE/rust reports list `doc_actor/tests.rs:1293` as a clippy blocker; at HEAD clippy passes clean (it was fixed in the final commit). |

## Must-fix detail

### B20-M1 — X-10 marker scan runs over web content, marking normal windows private

- Where: `crates/gorca-doc-source-atspi/src/privacy.rs:128-178` (`INCOGNITO_PHRASES`,
  `is_incognito_label`), `:188-206` (`firefox_chrome_marked`), `:209-221`
  (`chromium_chrome_marked`), `:224-250` (`classify_window`), called from `:371-389`.
- Mechanism: `detect_private_window` calls `Collection.GetTree` on the window frame with
  `fetch::tree_args()` (`crates/gorca-doc-source-atspi/src/fetch.rs:966-982`: empty match rule,
  props Name/ChildCount/Attributes/Description). That returns the frame's **whole descendant
  tree**, including the page. The recorded normal Chromium probe (`x10_collect.py:36-45` uses the
  same empty rule; `docs/reports/2026-12-21-web-engineer-x10-results/atspi-probes/chr_normal_full.txt`)
  has 260 nodes containing `document web 'Parity Page'` (line 138), `heading 'Parity Heading'`
  (140), the static text, and the page tab `'Parity Page - Memory usage'` (243). Both marker
  scans iterate `&tree.nodes` with no chrome/page filter.
- Failure scenario: a user opens a normal Chromium window on any page or tab whose accessible
  name/description contains "incognito", "private browsing", "private window", "privater modus",
  "инкогнито", etc. (e.g. a Wikipedia article "Incognito mode", a tab about private browsing, a
  page containing the words "private window"). `classify_window(Blink, …)` returns
  `Some(ChromiumChrome)`, `DocHint::PrivateWindow` is emitted, the document actor sets
  `sensitivity = MarkedDirty`/`tr.set_sensitive_app(true)` sticky (`doc_actor/mod.rs:634-650`),
  and the app/runtime private-window sets (`app_actor/fuse.rs:1000-1006`,
  `runtime.rs:2287-2295`) are insert-only and never cleared. The whole window (and subsequent
  navigations in it) stays masked from speech/find/copy/elements until the browser restarts.
  Firefox is exposed the same way for a page element carrying `id="reset-pbm-toolbar-button"` or
  a class token starting `private-browsing-indicator` (`privacy.rs:188-206`), and for the
  title-suffix check only on the frame name (safe).
- Evidence: probe P1 (`privacy::tests::probe_normal_chromium_page_mentioning_incognito_is_marked_private`)
  passed, i.e. `classify_window(WebEngine::Blink, Some("Incognito mode - Wikipedia - Chromium"),
  Some(&tree_with_page_nodes)) == Some(PrivateMark::ChromiumChrome)`.
- Suggested fix: exclude the document-web subtree from both marker scans (do not inspect nodes
  at or below a node whose role/class is `document web`/`document`, or classify by ancestor
  role), and restrict the Chromium label check to chrome nodes outside page content (e.g. the
  browser-root chrome branch). Keep the title-shape rule as fallback. Add negative tests built
  from `chr_normal_full.txt`/`ff_normal_full.txt` with a page heading "Incognito mode - …".

### B20-M2 — Direct-fetch X-10 guard fails open on an incomplete mirror ancestry

- Where: `crates/gorca-core/src/runtime.rs:1274-1284` (`private_roots` from the handle,
  `intrinsic_secret`), `:1625-1647` (`in_private_roots`: `let Lookup::Hit(s) … else { break; }`),
  `:1666-1694` (`snapshot_chain_in_private_roots`: starts at `snap.parent()`, `break` on `Miss`
  returns false), `:1735-1747` and `:1543-1591` (`mirror_has_prompt_root` skips nodes in
  `scan.private_roots` and their descendants).
- Failure scenario: the document source reports private window frame `W` (`send_secret_window`
  inserts `W` into `handle.private_windows` synchronously). The app mirror does not yet contain
  the parent chain of a native chrome node the Reader fetches next (first fetch of the address
  bar entry, or any descendant under an unfetched ancestor, inside `W`). The reply's snapshot
  parent `P` is not the frame itself and is absent from the mirror:
  `snapshot_chain_in_private_roots` hits `Lookup::Miss(P)` and breaks → false. The X-6
  incomplete-ancestry fallback scans the live mirror, but its only matches inside the private
  window are excluded by `in_private_roots`, and no other X-6 prompt root exists → false.
  `sticky_x5` is false, so the reply is returned unmarked and is spoken, stored in speech history
  and the presentation log. `in_private_roots` itself also breaks on a `Miss`, so even its
  exclusion logic is incomplete for deep nodes. Only a node whose *direct* parent is `W` is
  caught.
- Evidence: probe P2 (`runtime::tests::probe_x10_direct_fetch_under_private_window_with_missing_ancestor_fails_open`)
  passed: with `W` (3, SECRET), child 4 (SECRET) in the mirror and fetched node 7 with parent 5
  absent, `snapshot_sticky_secret(&7) == false`,
  `snapshot_chain_in_private_roots(&dir, 7, &snap, &[3]) == false`, and
  `x6_ancestor_is_secret_with_roots(&dir, &snap, false, &[3]) == false`.
- Suggested fix: fail closed on an incomplete ancestry walk when the application has private
  window roots (treat the reply as secret unless ancestry reaches the application root without
  a private root), or make the X-6 fallback not exclude private roots when an explicit private
  root exists for the app (accepting same-app over-marking in the rare gap), and never
  `break → false` on a `Miss` in `snapshot_chain_in_private_roots`/`in_private_roots` while
  `private_roots` is non-empty. Add the probe as a regression test.

### B20-M3 — App-actor private-window subtree marking misses late/unfused descendants

- Where: `crates/gorca-core/src/app_actor/fuse.rs:1008-1039` (`in_private_window`),
  `:925-938` (`private_dirty` set only when `private_node` and a direct ivm child is
  non-secret), `:1041-1105` (`enforce_private` skips a root missing from `self.index`),
  `:578-610` (`reset` keeps `private_windows`, sets `private_dirty`).
- Failure scenario: the X-10 hint reaches the app actor before the window frame's own snapshot
  is fused, or the frame is never fetched (the doc source hint is derived from AT-SPI paths, not
  from a frame snapshot). `enforce_private` skips the missing root and clears `private_dirty`.
  A direct child `D` of `W` fused later is marked secret via `snap_parent == W`, but its stored
  engine parent is `None` (orphan; `remember_orphan` only keeps the link for future linking).
  A grandchild `G` (snapshot parent `D`) fused next is not marked: `in_private_window` walks
  `D`'s engine parent (None), and `private_dirty` is not set because `apply_one` checks only
  `private_node` for direct non-secret children. When `W` finally fuses, `D` is already SECRET,
  so the non-secret-direct-child trigger does not fire and `G` stays visible/not-secret in the
  app engine (no rescan of descendants). Native nodes in a private window subtree remain
  unmarked in app fusion/plugins; later snapshots are not required to re-apply them.
- Evidence: probes P3a
  (`app_actor::fuse::tests::probe_x10_private_mark_before_frame_fused_leaves_grandchild_visible`)
  and P3b (`probe_x10_late_private_frame_does_not_rescan_a_secret_direct_child`) failed with
  "PROBE: grandchild under the private frame is NOT marked secret" and "PROBE: descendant stays
  visible even after the frame snapshot fuses" (direct child 11 was SECRET).
- Suggested fix: keep the snapshot parent key per fused node (not only the engine parent idx)
  and make `in_private_window` walk snapshot-parent keys even when the parent is unfused; set
  `private_dirty` whenever any newly fused node's snapshot ancestry reaches a private root (or
  whenever a private root fuses without all descendants already secret); in `enforce_private`,
  rescan all known nodes whose stored snapshot ancestry or children closure is under any
  private root (not only direct non-secret children). Add both probes as tests.

## Should-fix detail (summary)

- **B20-S1** — `detect_private_window` returns `Detection::Normal` when both `name_of` and
  `GetTree` fail quickly (only a timeout yields `Unknown`, `privacy.rs:381-389`). A transient
  failure during startup/teardown therefore ends probing with no retries. Separately,
  `settle_privacy_initial` (`source.rs:921-940`) sets `*job = None` on `Err(_)` (100 ms wait),
  detaching the task and losing a late positive result; the comment says otherwise. Retries are
  300/600/1200 ms (`source.rs:966-986`), up to four attempts; if all time out the document is
  fail-open until navigation (ADR-0002 accepts fail-open on Unknown, but the lost result and
  error-as-Normal are defects). Fix: classify both-missing as Unknown unconditionally; keep the
  in-flight probe and await its result after the wait rather than dropping the handle; schedule
  retries only when a probe completed Unknown; rework `privacy_refetch` consumption
  (B20-N3). Suggested tests: fake peer that times out, one that returns an error reply, one
  that answers positively at 150 ms.
- **B20-S2** — Terminal `TermSecretTracker::observe` (`terminal.rs:185-235`) treats every
  alignment that starts below the new top as an unknown prefix and forces the pending window
  (`force_secret_prefix`, 3 prompt-following + 200 PEM rows). Probe P5 (review scroll-up
  `"zero\none\ntwo\nthree\nfour"` after `"one\n…\nfive"`, then scroll down `"two\n…\nsix"`):
  flags were `[true,true,true,true,true]` both times, where plain text should be `[false×5]`.
  Routine scrollback or TUI redraw therefore makes the screen unsearchable/uncopyable and keeps
  ~200 new rows secret. If fail-closed must stay, at least do not re-arm on pure scroll-up
  (rows appeared above a known run): carry the known suffix and classify the new prefix rows
  fresh, and only force when the previous tail `is_pending()` and the alignment is absent.
- **B20-S3** — Pre-existing `SecretLines::is_secret` pending-state early return
  (`find/mod.rs:366-379`). Probe P6 outputs and the fix are in the table; renew the window from
  detectors on the current line even while pending (take the max remaining window).
- **B20-S4** — Hidden popup close (probe P4): check `HIDDEN` (and `d.node(p.root)` flags) in
  `web_origin_changed` and `web_refresh_popup`; run the same "popup gone" return path when the
  root or an ancestor becomes hidden, and clear `popup_open`.
- **B20-S5** — Review activate/focus on virtual buttons (probe P7). Add a `vbutton_of` branch in
  `exec_act_doc`/`exec_act` calling `vact_activate_button` for `Activate`, mirroring browse and
  elements; refuse or redirect `Focus` on synthetic nodes instead of sending a synthetic
  `DocAction::Focus`.
- **B20-S6** — Destructive confirmation from elements list: record the actual activating
  command/gesture in `VactRun::Confirming` and accept it in `same_gesture`, or treat
  `ChooserActivate` on the elements list as the same activation gesture; add a test that opens
  the elements list, activates a destructive virtual button twice and asserts the action runs.
- **B20-S7** — M-14 combined p99 3.224 µs vs 1 µs budget (`wasm-engineer-…valid…:112-124`);
  quiet-host rerun and K2s flood missing; M-11a loaded FAIL is pre-existing (baseline 3.94/16.76
  vs wired 4.01/16.43 µs). If quiet-host still exceeds, optimize the offer/slice/anchor lookup
  path or revisit the budget with the owner; do not treat the loaded number as a pass.
- **B20-S8** — Refresh `docs/status.md:116,140-146`, `docs/plan/phase-3.md:166-172,181` and
  `docs/decisions.md:521` to say the fact runtime is wired (commit `52ab413d`) and Block 0.2.0
  is committed (`f76d9637`), not "uncommitted working tree".

## Verification performed (all on HEAD in a disposable archive copy)

| Check | Result |
|---|---|
| `cargo test -p gorca-core --lib` | **1682 passed, 0 failed, 10 ignored** (67.88 s) |
| `cargo test -p gorca-doc-source-atspi --lib` | 63 passed, 0 failed (0.34 s) |
| `cargo test -p gorca-connector-atspi --lib` | 228 passed, 0 failed, 3 ignored (75.88 s) |
| `cargo test -p gorca-fact-api --lib` | 54 passed |
| `cargo test -p gorca-fuse --lib` | 68 passed |
| `cargo test -p gorca-plugin-host --lib` | 104 passed |
| `cargo test -p gorca-mirror --lib` | 81 passed |
| `cargo test -p gorca-core --test secret_x5_x6` | 10 passed |
| `cargo test -p gorca-daemon --test plugin_runtime` | 19 tests: 18 passed, 1 ignored (`live_tree_probe`, needs live tree), 49.18 s |
| `cargo clippy -p gorca-core -p gorca-doc-source-atspi -p gorca-connector-atspi --all-targets -- -D warnings` | clean (22.84 s) |
| `cargo fmt --all -- --check` | clean |
| `cargo run -p xtask -- legacy` (fresh target build in `<repo>`) | `legacy rule: ok (no use of a legacy API; no allowlist)`; host-feature rule ok |
| `cargo run -p xtask -- strings` | ok (1228 literals, 253 allowed) |
| Added `unwrap()`/`expect()`/`panic!()` in non-test code across `52ab413d~1..f76d9637` | none (all hits are inside `#[cfg(test)]` modules) |

Not independently rerun (reviewer did not touch the live/private desktop session or benchmarks):
the browser/Shell/VTE R4 passes (44/44 Firefox, 44/44 Chromium, Shell 22/22, VTE 21/21), the
X-10 live probes, the fake-peer integration suite in `gorca-doc-source-atspi/tests/`, and the
M-23 benches/K2 numbers; those are cited from the implementer reports and inspected artifacts.

Note on `doc_actor/tests.rs:1293`: the clippy blocker reported by the LPE and rust-engineer
reports is stale at HEAD — `cargo clippy --all-targets -D warnings` is clean.

## Probe evidence (P1–P7)

Probe source files and notes: `/tmp/gorca-probes-saved/` (privacy.rs, runtime.rs,
app_actor/fuse.rs, review/tests.rs, browse/tests/vaction_tests.rs with P4+P7,
find/tests.rs with P6). The archive copy with probes applied is `/tmp/gorca-review-src`
(target removed).

- **P1** `privacy::tests::probe_normal_chromium_page_mentioning_incognito_is_marked_private`
  — **passed** (asserted the false-positive classification `Some(ChromiumChrome)`).
- **P2** `runtime::tests::probe_x10_direct_fetch_under_private_window_with_missing_ancestor_fails_open`
  — **passed** (all three secret guards return false).
- **P3a** `app_actor::fuse::tests::probe_x10_private_mark_before_frame_fused_leaves_grandchild_visible`
  — **failed** at `PROBE: grandchild under the private frame is NOT marked secret`.
- **P3b** `app_actor::fuse::tests::probe_x10_late_private_frame_does_not_rescan_a_secret_direct_child`
  — **failed** at `PROBE: descendant stays visible even after the frame snapshot fuses`.
- **P4** `browse::tests::vaction_tests::probe_popup_closed_by_hiding_is_not_returned_to_origin`
  — **failed**: `PROBE: popup hidden (still attached) never closes the origin; popup_open=true`.
- **P5** `review::tests::probe_terminal_scroll_up_then_plain_rows_become_secret` — **failed**:
  `PROBE after scroll-up flags=[true, true, true, true, true]`,
  `PROBE after scroll-down flags=[true, true, true, true, true]`.
- **P6** `find::tests::probe_secret_prompt_inside_a_pending_window_does_not_renew_the_window`
  — **failed**: left `[true, true, true, true, false, false]`, right
  `[true, true, true, true, true, false]`;
  `find::tests::probe_credential_line_inside_a_pending_window_does_not_renew_the_window`
  — **failed**: left `[true, true, true, true, false, false]`, right `[true, true, true, true, true, true]`.
- **P7** `browse::tests::vaction_tests::probe_review_targets_on_a_virtual_button_skip_the_core_action`
  — **failed**: printed
  `PROBE review activate_target=None focus_target=Some(DocNodeId { slot: 14, gen_: 0 }) host=DocNodeId { slot: 1, gen_: 0 } button=DocNodeId { slot: 14, gen_: 0 }`,
  assertion `PROBE: review.move_focus on the virtual button targets the synthetic node`.

## Test-honesty notes

- The only removed assertions in existing tests are in
  `plugin_port/tests.rs` `vaction_admission_refuses_unsupported_aim_class_and_unowned_selectors`:
  the old "all three refused" checks were replaced by the new ADR-0028 G-2 contract
  (`at`/`outside` admitted, non-click `Invoke` refused, foreign/owner-mismatched selectors
  refused, T3 await-after-focus rule); the third-party Pointer refusal test at `:1493` remains.
  Not a weakening.
- `r7_s4_terminal_screen_copy_is_fail_open_when_the_prompt_scrolled_off` became
  `r7_s4_terminal_screen_copy_respects_scrolled_off_secrets` with stricter expectations
  (`[true,true,true,false,false]`, copy `"fifth line\nsixth line"`, full replacement `[true]`).
- `tests/parity/r4_run.py` changes are setup/fixture alignment (a validated `setup` row for
  R4-00, VTE printf without trailing newline so the caret sits on `echo foxtrot`, a bare Shift
  focus warm-up, R4-38 moved before object navigation with an explanatory comment). No
  expectation was removed; all steps still record PASS/FAIL.
- Process deviation: the first failing Firefox R4 Chromium/Firefox attempt directory was
  overwritten by the retry (web report admits it); the failing result cannot be re-inspected.
  LPE preserved its two failing VTE runs verbatim.
- Docs claims: `status.md`/`phase-3.md` stale statements are listed in B20-S8; the ADR-0002
  implementation note claims X-10 marks "all document records, translations and plugins secret
  sticky" true via `doc_actor/mod.rs:642-650` + `mark_sensitive_app`, but the window-frame/app
  subtree claim is incomplete per B20-M2/M3.

## Open questions / not covered

- Architect confirmation is still pending on the cross-node X-11 pre-order stream (R8-S3);
  carried from R8 and noted in the ADR-0002 note.
- No live Chrome/Firefox probe was run by the reviewer to confirm the hidden-popup close
  sequence and Chromium hidden-node retention against a running browser; the fixture
  `chr_normal_full.txt` shows hidden nodes kept in the frame tree, and the doc source maps
  AT-SPI `visible=false` to `NodeFlags::HIDDEN` (`doc_actor/flags_sem.rs:108-115`).
- The exact behavior of Chromium's `GetTree` scroll/slow path under load (whether 80 ms is ever
  routinely exceeded) is unmeasured; B20-S1 is derived from the code paths and the documented
  retry timing.
- Whether `DocDelta::Reset` can be delivered to the same `DocId` after a per-scope quarantine
  (B20-N1) was not exercised.
- B20-S6 (elements-list destructive confirmation) was reasoned from `on_key` → `vact_on_key`
  and `same_gesture` code, not executed in a chooser test.
