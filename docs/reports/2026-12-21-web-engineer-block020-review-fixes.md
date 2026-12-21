# Block 0.2.0 review fixes — X-10 privacy (B20-M1, M2, M3, S1, N3)

Date: 2026-12-21. Agent: web-a11y-engineer. No commit, no live session/bus/display touched.
All runtime probes used `tools/private-session.sh` (through `tests/web/probes/private_a11y_env.sh`);
builds/tests used `CARGO_TARGET_DIR=/tmp/wab020-target`, `CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=6`. The target directory is removed after the run.

## TL;DR

- **B20-M1 fixed**: browser window-frame `GetTree` scans now ignore the web page subtree
  (Chromium `tag=#document`, Firefox `tag=browser`), and Chromium's localized incognito label is
  matched only on chrome avatar/profile buttons (`Avatar*` class), so page text and page-tab
  titles mentioning "incognito"/"private window" no longer mark a normal window private.
- **B20-M2 fixed**: direct-fetch private-window ancestry now fails closed on an incomplete mirror
  ancestry (`Miss`, cross-app link, depth bound) in an application that has a private window root;
  the reply snapshot's mirror-cached parent is used as a fallback first.
- **B20-M3 fixed**: fused app-actor nodes keep their snapshot parent key, so private ancestry is
  walked through fused descendants even while a frame/intermediate parent is unfused; late/root
  merges and existing subtrees are re-marked (dirty roots + full rescan on late marks).
- **B20-S1 / B20-N3 fixed**: fast errors on both frame name and chrome tree classify `Unknown`
  (retried); the first-content wait keeps the in-flight probe handle so a late positive still
  marks the document/window; `privacy_refetch` is consumed only when a new probe starts.

## B20-M1 — chrome-marker scan over page content

Measurement (private-session probes, saved under
`docs/reports/2026-12-21-web-engineer-block020-review-results/m1_{chr,ff}_full.txt`):
- Chromium 156 normal window frame: `Collection.GetTree` returns 264 nodes, including the web
  page subtree 133..178 rooted at a node with `tag=#document`; the page tab (`class=Tab`) echoes
  the page title.
- Firefox 153.8esr normal window frame: `GetTree` returns 145 nodes, with each tab's page content
  under a node with `tag=browser` (66..97 and 99..143).
- Neither engine returns a `Role` property even when `Role` is appended to the `GetTree`
  properties list (both ignore it).

Fix (`crates/gorca-doc-source-atspi/src/privacy.rs`):
- `page_content_mask` reconstructs DFS subtrees from the reply's preorder + `ChildCount`, marking
  every node at/below a page-content root (`tag == "#document"` or `tag == "browser"`).
- `firefox_chrome_marked` and `chromium_chrome_marked` skip masked nodes.
- `chromium_chrome_marked` additionally requires the avatar/profile-button structure
  (`AvatarToolbarButton` or `Avatar*` class token) before matching the localized phrase list, so
  page titles echoed by tab/bookmark/history chrome cannot match.
- Title-shape rules are unchanged and still run on the frame name only.

Tests: `normal_chromium_page_mentioning_incognito_is_not_private`,
`chromium_private_avatar_is_detected_with_page_text_present`,
`normal_firefox_page_with_private_markers_is_not_private`,
`firefox_private_chrome_marker_outside_page_is_detected` (privacy unit tests), and the fake-peer
`chromium_normal_window_with_incognito_page_content_and_tab_emits_no_private_hint`.

## B20-M2 — direct-fetch guard on incomplete ancestry

Fix (`crates/gorca-core/src/runtime.rs`):
- `snapshot_chain_in_private_roots` starts at the reply's parent (falling back to the mirror-cached
  snapshot's parent) and returns `true` (fail-closed secret) on a missing mirror ancestor, a
  cross-application link, or the depth bound while `private_roots` is non-empty; it returns
  `false` only for a complete chain reaching the application root without a private root.
- `in_private_roots` similarly returns `true` on `Miss`/depth bound instead of breaking to false.
- X-6 gap-fallback exclusion of private roots is unchanged for complete chains, so a normal
  window in the same browser process stays visible when its chain is complete.

Test: `runtime::tests::x10_direct_fetch_under_private_window_with_missing_ancestor_fails_closed`
(reproduces P2 and asserts the complete-chain normal sibling stays false, and no private roots
means no fail-closed mark).

## B20-M3 — app-fusion descendants before/without the private frame

Fix (`crates/gorca-core/src/app_actor/fuse.rs`):
- Added `FusedNode { key, parent, snap_parent }`; `alloc` stores the snapshot parent key (kept up
  to date on re-fusion), `link`/`release`/fact index updated.
- `in_private_window` walks stored snapshot-parent keys through fused nodes, independent of the
  engine parent link or whether the frame/intermediate has fused yet.
- `apply_one` computes privacy from snapshot ancestry, marks the node's own record SECRET, and
  queues a dirty root for a private window frame (always, when it has children) or any private
  node with an existing non-secret child.
- `enforce_private` processes `private_dirty` (full rescan: fused private roots plus every fused
  node whose snapshot ancestry reaches a private root, so an unfused frame still marks known
  descendants) and `private_dirty_roots` (newly relevant subtrees), marking the whole subtree
  closure and masking plugin rows.

Tests: `x10_private_mark_before_frame_fused_marks_grandchild` (P3a),
`x10_late_private_frame_snapshot_marks_descendants` (P3b),
`x10_private_mark_without_frame_snapshot_marks_existing_descendants`,
`x10_private_mark_child_first_under_unfused_frame_marks_descendants`; existing X-10 tests pass.

## B20-S1 / B20-N3 — probe errors, late positives, refetch flag

Fix:
- `privacy::detect_private_window`: when both the frame name and the chrome tree are unreadable
  (`GetTree` error/empty and no name), the verdict is `Detection::Unknown` regardless of elapsed
  time, so retries run; a readable frame/title still classifies `Normal`/private as before.
- `source.rs::settle_privacy_initial`: on the 100 ms wait timeout the `JoinHandle` is kept in
  `privacy_job` instead of being dropped; the main loop awaits it and applies a late positive.
- `source.rs::refetch_privacy_if_ready`: `privacy_refetch` is cleared only when a new probe is
  actually started (or the document is already private); it is retried after a probe completes,
  and resets the retry counter for the new document.

Tests: `source::privacy_settle_tests::a_late_positive_privacy_answer_is_kept_after_the_initial_wait`
and fake-peer `a_fast_privacy_probe_error_is_unknown_and_schedules_a_retry` (a peer refusing
`Name` and `GetTree` yields `Unknown`, then the 300 ms retry emits the hint once unrefused).

## Files changed

- `crates/gorca-doc-source-atspi/src/privacy.rs`
- `crates/gorca-doc-source-atspi/src/source.rs`
- `crates/gorca-doc-source-atspi/tests/fake_peer.rs`
- `crates/gorca-core/src/runtime.rs`
- `crates/gorca-core/src/app_actor/fuse.rs`

Not touched: vact/browse/review/terminal/find/chooser files (owned by rust-engineer in this block).

## Verification

Logs under `docs/reports/2026-12-21-web-engineer-block020-review-results/`.

| Check | Result |
|---|---|
| `cargo test -p gorca-doc-source-atspi` | **68 lib + 56 fake_peer passed, 0 failed** |
| `cargo test -p gorca-core --lib` | 1692 passed, **2 failed** outside this slice: `browse::tests::vaction_tests::elements_list_confirms_a_destructive_virtual_button_with_a_second_activation` (vact/elements, rust-engineer in progress) and a timing-flaky `doc_actor::fuse::tests::an_origin_change_without_a_reset_closes_the_scope_and_retracts_the_facts` (passes 3/3 isolated) |
| `cargo test -p gorca-core --test secret_x5_x6` | **10 passed** on rerun; first run had one timing flake (`x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret`, passed isolated 2/2 and on rerun) |
| `cargo clippy -p gorca-doc-source-atspi --all-targets -- -D warnings` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | blocked only by 2 pre-existing/in-flight `wildcard_enum_match_arm` errors in `crates/gorca-core/src/chooser/reader.rs:216,389` (rust-engineer's file; not edited) |
| `cargo run -p xtask -- deps` / `strings` / `legacy` | all ok (48 crates, 330 packages; 1228 literals/253 allowed; legacy no use/allowlist) |
| Private-session GetTree probes (Chromium/Firefox) | confirmed page subtrees and `Role`-less reply; outputs preserved |

## Remaining / risks

- B20-M1 relies on Chromium's page-root `tag=#document` and Firefox's `tag=browser`; a fork or
  future browser changing those tags would need the subtree detection revisited (the title-shape
  rule still backstops Chromium/Firefox private titles).
- Chromium avatar-label detection is gated on `Avatar*` class; if a fork renames it, the localized
  label fallback stops matching, while the title-shape rule still covers the standard title.
- A private frame with an unfused intermediate parent that never fuses cannot connect a deeper
  descendant to the frame in app fusion; runtime direct-fetch still fails closed for the reply.
- B20-S2/S3/S4/S5/S6/S7/S8 are outside this slice (other owners).
