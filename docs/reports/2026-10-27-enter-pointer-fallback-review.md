# Review: Enter pointer fallback + telegram-web links (r1)

- Branch `worktree-agent-a5ae961ccf6ef4f20`, tip `e439722f`, merge base `8d2d9d46`.
- Reviewed on a local merge with main `27e2fd58` (only `docs/decisions.md` conflicted; doc-only, resolved locally, not committed anywhere shared).
- Scope: the `DocNotice::ActionNoAction` fallback (doc actor -> Reader -> `PointerAtReq{scroll}` -> resolver -> helper) and the telegram-web `sender-title` / `text-entity-link` link roles.
- Report under review: `docs/reports/2026-10-27-telegram-clickables-links-actions.md` section 5.
- Probes: `docs/reports/2026-10-27-enter-pointer-fallback-review-probes.patch`. It applies cleanly to `e439722f` and adds two tests to `crates/gorca-core/src/browse/tests.rs`. Both fail on the branch, and both fail for the reason stated.

**Verdict: MERGE AFTER FIXES.** F-1 and F-2 must be fixed before merge. F-3 and F-4 are strongly recommended: as a minimum, restrict the fallback to Gecko and to an active window. The plugin change itself is fine.

## Gates (merged tree, `CARGO_TARGET_DIR=/var/tmp/gorca-review-target`)

| Gate | Result |
|---|---|
| `cargo fmt --all --check` | ok |
| `cargo clippy --workspace --all-targets -- -D warnings` | ok |
| `cargo test -p gorca-core` | 1112 passed. The only 2 failures are the review probes below; all other gorca-core test binaries are green. |
| `cargo test -p gorca-daemon -p gorca-doc-source-atspi` | green, including `plugin_runtime` (15 passed, the new `the_sender_name_and_an_at_mention_are_links_and_a_real_link_is_left_alone` among them; the test builds `plugins/dist` from source, so the new pin is reproducible). `term_parity` failed 2 cases at load 26 (known load-flaky) and passed 5/5 when run alone. The `--doc` failure in the shared target is environmental and passed when rerun. |
| `xtask deps / strings / legacy` | ok / ok (335 literals) / ok |

## Findings (ranked)

### F-1 HIGH: a late refusal pointer-clicks the target of a *later* Enter
- Code: `crates/gorca-core/src/doc_actor/mod.rs:1506` and `crates/gorca-core/src/browse/commands.rs:2140-2172`.
- What happens: `ActionNoAction { doc }` carries only the document. The Reader clicks whatever `activated_node` is *now*.
- Why that is not always the refused node: click requests are not serialised. Each `spawn_action` task runs on its own, has a 500 ms deadline, and waits for `Action.GetName` before `DoAction`. On a busy page, such as Telegram, the refusal of Enter #1 can arrive after Enter #2.
- Effect: Enter #2's target gets a synthetic pointer click on top of its own `DoAction`, which is a double activation (send twice, toggle back). If #2 is also refused, its target is clicked twice.
- Probe `review_probe_a_late_refusal_never_clicks_the_target_of_a_later_enter`:
  - Steps: Enter on the link, move to a "Send" button, press Enter, then deliver the link's refusal.
  - Result: `PointerAtReq { node: 1015 (the button), act: Click(Left), .. }`.
- Fix:
  - Put the refused `DocNodeId` and a per-click sequence number in `ActionNoAction`, for example `{ doc, node, seq }`.
  - Click only when `activated_node` has the same target and seq, and `now - at <= ACTION_DEADLINE + slack`. Otherwise say nothing.
  - Clear `activated_node` (or mark it consumed) once the fallback has fired.

### F-2 HIGH (policy): a T3-tainted role earns a synthetic pointer click
- Code: `crates/gorca-core/src/browse/commands.rs:2150-2157` gates on `v.role.is_interactive()` only.
- How a T3 plugin gets there: `plugin_port.rs:1361-1376` refuses only *downgrades*, so a user-trusted T3 plugin may turn any non-secret node (a paragraph, a generic div) into `Link`. That fact is an S1 Patch, tainted `T3Untrusted` (`plugin_port.rs:1380-1392`).
- What the ADRs say:
  - ADR-0031 §2.5 and ADR-0028 VA-5: third parties get "never pointer, keys or Enter". ADR-0032 keeps "pointer clicks and Enter still never".
  - ADR-0024 §2.3.3: acting on tainted winners is the UI-redress case.
- Why the report's claim does not hold: section 5 says "the plugin only changes roles". Here the role *is* the grant. Before this branch, Enter on such a node did nothing (the engine has no action). Now it injects a trusted pointer click at that node, and Enter (VA-5) is exactly the path.
- Probe `review_probe_a_t3_tainted_role_never_earns_a_pointer_click`:
  - Control: the same page with a first-party (`T0Core`) role is clicked, as it should be.
  - With `T3Untrusted` taint on `Group::Role`: `PointerAtReq { node: 3007, Click(Left) }`, i.e. "Delete account" is clicked.
- Fix:
  - Require that the role group's winner is untainted (`entry.taint.get(Group::Role) == TrustTier::T0Core.code()`) and not `Inferred`/S4. In other words, the source is native, first-party (T2) or user.
  - Otherwise keep "can't activate that".
  - Also make `ProvCode::Inferred` roles ineligible.

### F-3 MEDIUM: on Chromium/Electron nothing detects an in-page overlay
- Code: `crates/gorca-connector-atspi/src/fetch/locate.rs:134-138` skips the application hit test whenever children are in device pixels, and `toolkit.rs:77-80` sets that for Chromium.
- The helper's `if-occluded: refuse` (`contrib/gnome-shell-extension/gorca-helper@gorca/helper.js:745-764`) only compares compositor windows.
- Effect: a sticky header, toast, cookie banner or modal backdrop drawn by the page over the node's centre is clicked instead of the node.
- Telegram case: the floating date bubble sits over the first visible message, and `ScrollTo(SCROLL_ANYWHERE)` can park the node under that header.
- Status: established from the code; I have not reproduced it on a live page.
- The report's line "never through an overlay" holds only for windows, and for Gecko.
- Fix: disable the fallback where `ChildSpace::DevicePixels` (Chromium) until there is a Blink hit test. One option is to test `GetAccessibleAtPoint` with `COORD_SCREEN`, or Chromium's `HitTest` via the doc source. Say the reason instead of clicking.

### F-4 MEDIUM: no active-window or freshness guard on a click that can land about 1.1 s after Enter
- Worst-case chain, with every step bounded:
  - action GetName + DoAction: 500 + 50 ms (`doc_actor/mod.rs:63`)
  - locate: 120 ms
  - ScrollTo: 120 ms
  - sleep: 60 ms
  - locate: 120 ms
  - helper `PointerClickAt`: 150 ms (`runtime.rs:1470`, `deadline.rs:26`)
- `ToplevelHint.active` is computed (`locate.rs:120-124`) but used only to break ties. The helper's `_target` has no focus check.
- Scenario: the user presses Enter and then Alt+Tab to a window that does not cover the browser's point (side-by-side, or a second monitor). Then:
  - the helper clicks the browser anyway;
  - the browser is raised;
  - focus is stolen.
- Fix:
  - For this fallback, refuse when `!active`.
  - Pass a `not-after` derived from the Enter's time (for example Enter + 700 ms), not from the last hop.
  - Drop the pending `PointerAt` when the active window changes.

### F-5 LOW-MEDIUM: the Gecko hit test is not independent of stale geometry, and it fails open on errors
- The cache: `RemoteAccessible::ChildAtPoint` (`refs/firefox/accessible/ipc/RemoteAccessible.cpp:721-790`) answers from the parent process's cached bounds and viewport cache, which is the same cache `GetExtents` reads.
- Consequence: while content re-renders or auto-scrolls (Telegram scrolls to new messages), extents and hit test agree on the old position, and the click hits what is there now.
- The stale case right after the fallback's own scroll fails closed, because the stale rectangle is still off-screen.
- Fail-open paths in `hit_test_ok`: it returns *agree* on any `GetAccessibleAtPoint` error (`locate.rs:229-231`), on a `Parent` error (`:253`) and on a role error (`:265`). Before this branch these paths were reached only by explicit mouse commands. Now plain Enter reaches them.
- Fix:
  - For the Enter fallback, treat errors as a disagreement.
  - Optionally locate twice, about one frame apart, and require the same rectangle.

### F-6 LOW (design answer): pointer restore
- NVDA restores the pointer (`refs/nvda/source/browseMode.py:709-712`). The branch leaves it parked on the node.
- Consequences of parking:
  - Hover-only UI stays open (Telegram's message hover actions). That can insert nodes and displace the browse cursor.
  - `title` tooltips appear.
  - Later explicit mouse commands start from an unexpected place.
- Restore does not close a click-opened menu any differently from NVDA.
- Recommendation: restore by default for this fallback only, since the helper already answers `PointerDone::Pos`. Read the position first, then move back after `done`, refusing to move back if the old position is in another window. This is not a blocker.

### F-7 LOW: speech
- Every successful fallback says "Left click" (`mouse.rs:407-411`, `item_text`), which NVDA does not.
- `mouse.enabled` defaults to true, so every user without the helper now hears a helper or capability message on Enter instead of "can't activate that".
- Suggestion: stay silent on `Done`, and use a short "can't click: <reason>" for refusals.

### F-8 LOW: coverage and defence in depth
- Untested: `spawn_action`'s `Refused -> ActionNoAction` mapping, including the paths where it must *not* fire (Focus `Refused`, Timeout, Displaced).
- The e2e drives only `locate_cli` + helper. The Reader -> runtime path is covered by unit and fake-connector tests, which is acceptable once F-1 has a seq test. A doc-actor test is still needed.
- `pointer_click_node` has no `SemFlags::SECRET` check. Password roles pass through to focus mode, so nothing reaches it today. Add the check as a cheap invariant.

## Checked and fine
- **IPC deadlines:** every hop is under a deadline (see F-4 for the total).
- **State handling:** the new `DocNotice` variant is matched; the `match` on `PointerAtReq` stays exhaustive.
- **Error handling:** no `unwrap`/`expect` was added outside tests.
- **Window placement:** a moved window is handled, because the helper recomputes stage coordinates from the live frame rectangle (`helper.js:731-737`). Multi-monitor and HiDPI mapping is the existing ADR-0025 path and is unchanged.
- **Secret and system scopes:** passwords and editable fields go to focus mode and are never clicked. There are no T3 jobs on system scopes. Browse mode exists only in web documents.

## Plugin (telegram-web)
- The URL anchor already has native `link`, so `entity_link` asserts nothing on it (test: no role op).
- The sender span and the @mention become `Link`. Link names come from content, and the plugin asserts a role only, never a name, so double speech is unlikely. I did **not** verify the rendered line ("link Alice Example" spoken once). Add a browse golden over the fixture.
- The real click owner is `.message-title-name-container.interactive`, the parent of the parent. A centre click on `sender-title` lands inside it, which is fine.
- `text-entity-link` without an href also covers hashtags and bot commands. They are clickable, so this is acceptable.
- The fixture is synthetic (Alice Example, @bob_example, example.org).
- As first-party (T0), these roles pass the F-2 gate once it is added.

## Probe summary

| Probe | Result on `e439722f` | Expected after fix |
|---|---|---|
| `review_probe_a_late_refusal_never_clicks_the_target_of_a_later_enter` | FAIL: clicks node 1015 | pass |
| `review_probe_a_t3_tainted_role_never_earns_a_pointer_click` | FAIL: clicks node 3007. The T0 control passes. | pass |

## Round 2 (2026-10-31, branch 96c26ce3, delta 0186b904..96c26ce3)

Verdict: MERGE, with one non-blocking follow-up.

- Probes: both `review_probe_*` (late refusal vs later Enter; T3-tainted role) now pass, and for the right reasons. EP-1 passes because `ActionNoAction` carries `node` and `click_pending=(node,time)` is matched, consumed and expired (900 ms). EP-2 passes because the gate reads the Role-group taint tier, the provenance code and SECRET on the fused entry (browse/commands.rs). The T0 control still clicks. The extra tests (repeat dropped, old refusal dropped, doc_actor refused-click-only) pass.
- F-1..F-8 each addressed: F-1 node-named refusal plus pending window; F-2 trust gate; F-3/F-4/F-5 `Locate{strict}` (active window else Stale, hit test on every engine, errors count as Covered); stale-after (`not_after`) plus a second locate after 40 ms and a `same_point` check; F-6 pointer position restored after a click that returned Ok; F-7 success is silent.
- F-2 policy. ADR-0031 §2.5 table: a user-trusted package is "T3-trusted", virtual actions "never pointer, keys or Enter (VA-5)"; I-L7: "Trust changes facts, never input power ... a user-trusted package has exactly the T3 key, action and output rules." ADR-0028 VA-5: "T3 owners never inject pointer clicks, never bind Enter, never create virtual nodes." Code: plugin_port.rs maps `FirstParty -> T0Core` and `TrustedThirdParty | Untrusted -> T3Untrusted` as the S1 taint. So a user-trusted plugin's role is tainted T3Untrusted and is blocked. The fallback can fire for: an unfused node (source role), or a Role group whose taint is T0/T1/T2, provenance not Inferred, not SECRET. First-party plugin patches (T0) can. The implementer's rule is correct and matches the ADRs.
- Merge: `git merge-tree` against 27e2fd58 is clean (tree 86e2ab34). `cargo clippy --workspace --all-targets -- -D warnings` on that tree (CARGO_TARGET_DIR=/var/tmp/gorca-review-target, INCREMENTAL=0, DEBUG=0): clean, 38 s.
- Follow-up FU-1 (non-blocking): Chromium (device-pixel engine) has no usable app hit test, so a strict locate maps "cannot confirm" to Covered and the fallback never clicks there. It fails closed and speaks "covered". Needs a Chromium-specific hit-test path or an owner-approved looser check (hit test unavailable plus a stable point plus the helper window-level occlusion check).
- Minor: the pointer is not restored when the click itself returns Err after moving it; no automated Reader-to-runtime strict test (e2e covers the non-strict path only; the rig window is inactive).
