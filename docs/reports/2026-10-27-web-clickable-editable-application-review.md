# Review: click owners, editable blocks, application ancestors (r1)

Date: 2026-10-27. Branch `worktree-agent-acde2cae0d219dd0e`, tip `90aa7cfc`.
Implementer report: `docs/reports/2026-10-27-web-clickable-editable-application.md` (in the branch).
Probe patch: `docs/reports/2026-10-27-web-clickable-editable-application-review-probes.patch`
(3 tests appended to `crates/gorca-core/src/browse/tests/web_gap_tests.rs`, module `review_probes`;
**all 3 fail on 90aa7cfc**, run: `cargo test -p gorca-core --lib review_probes`).

## Verdict: MERGE-WITH-FIXES

The source/normaliser/fused-model plumbing is clean and gated. Two of the three behaviour changes
have boundary bugs that are regressions or NVDA divergences (F-1 to F-3), and they are cheap to fix.

## Findings (ranked)

### F-1 High: `role=document` inside `role=application` now forces application focus mode (regression)
`crates/gorca-core/src/browse/commands.rs` `in_application` stops only at `is_document`
(`root || SemRole::DocumentWeb`, commands.rs:740). An authored `role="document"` maps to
`SemRole::Document` and does not stop the walk.
- **NVDA:** `NVDAObjects/IAccessible/ia2Web.py`: `Document.shouldCreateTreeInterceptor` is
  `READONLY in states`, and `Application.shouldCreateTreeInterceptor = False`. An ARIA document
  inside an application therefore becomes its own browse buffer, and `_isNVDAObjectInApplication`
  stops at that buffer's `rootNVDAObject`.
- **Failure:** the Gmail pattern (`application > document (message body) > link`). On main, focus
  on the link browses. On the branch it is application focus mode, Escape passes through, and only
  the toggle leaves it.
- **Probe:** `probe_a_document_role_inside_an_application_is_a_browse_boundary`.
- **Fix:** treat `SemRole::Document` (not editable, i.e. read-only like NVDA's test) as a boundary
  in `in_application`.

### F-2 Medium-High: the 64-hop click-owner fallback crosses the document boundary
`activation_target` (commands.rs:692-701) filters the *result* with `!is_document`, but the
second `up_to(.., Cat::CLICKABLE, 64)` walks straight through a nested `DocumentWeb`. It also runs
exactly when the first pass stopped at the inner document and that result was filtered out.
- **Failure:** Enter on text in an iframe with nothing clickable clicks an owner in the outer
  document, for example a wrapper around the iframe or the app's root container.
- **Probe:** `probe_enter_in_a_nested_document_never_clicks_an_owner_of_the_outer_document`.
- **Fix:** stop both walks at the first `is_document` node.

### F-3 Medium: the fallback skips a nearer link, field or focusable beyond 8 hops
The fallback searches `Cat::CLICKABLE` only, so a link 9+ wrappers above the text (an `<a>` card
with deep markup, common with utility-CSS frameworks) is passed over for any outer click owner.
- **Gecko:** `HasClickListener` (`refs/firefox/accessible/base/nsCoreUtils.cpp:63`) counts
  `click`, `mousedown` and `mouseup` listeners. React 17+ registers these on the root container,
  so that `div` reports `click` and is always found.
- **Failure:** Enter in a deep link card clicks the app root instead of following the link. On
  main it did nothing.
- **Probe:** `probe_enter_deep_inside_a_link_card_never_clicks_an_owner_above_the_link`.
- **Fix:** make the second pass use the same mask (`LINK|FORM_FIELD|CLICKABLE|FOCUSABLE`), bounded
  by the document.

### F-4 Medium (behavioural, not engine-verified): the click lands on the owner, not where the cursor is
- **NVDA** (`browseMode.py:687 _activateNVDAObject`): calls `doAction()` on the innermost object
  at the cursor. Gecko accepts `DoAction` on a `clickAncestor` node
  (`LocalAccessible.cpp:1983 DoAction`: `HasPrimaryAction() || ActionAncestor()`) and dispatches the
  click on *that* element (`DispatchClickEvent`, `HandleEventWithTarget(.., mContent, ..)`), so the
  DOM event bubbles with the right `event.target`.
- **gorca:** dispatches on the owner (`event.target == owner`).
- **Failure 1:** a delegated handler (`ul`/root listener using `e.target.closest('li')`) gets a
  target with no item, and the click does nothing.
- **Failure 2:** a page-wide owner (`main`/root with mousedown or "click outside" listeners) now
  fires on Enter over any plain text. Before, Enter there was a logged no-op.
- **Fix:** keep `clickAncestor` as a fact (a separate bit or attr), and when the owner is not the
  cursor's own element, `DoAction(0)` on the innermost `clickAncestor` element at the cursor.
  At minimum, do not take an owner through the fallback when it is a landmark, the document's
  only child, or has a subtree above N nodes.

### F-5 Medium (perf): extra serial fetch stage and state reads for every generic container; text is cut first
`fetch.rs` step 3b inserts the action pass serially between states and text, under the same fetch
`deadline`. Text, which reading needs, now runs last and is what the deadline cuts on a slow app.
`roles::is_stateful` now includes SECTION/PANEL/FILLER/LANDMARK: `GetState` is issued for every
generic container (the most common node on div-soup pages) and then discarded unless the node is
editable (`keeps_states`). With `wants_action`, a generic `div` now costs 3 calls instead of 1.
That contradicts "no per-node cost for the rest".
- **Measured** (branch logs, `bench/results/e2e/cea-pf1/reader-*.log`, load ~23): PF1 first block
  `roles_ms=15.2`, `states_ms=10.8` (176 calls), `actions_ms=12.9` (277 calls), `text_ms=19.5`. The
  new stage is about 85% of the roles pass, serial.
- **The 31-46 µs claim** is wall time per call of a *pipelined* pass (0.69/22, 12.85/277), i.e.
  throughput, not per-call latency. It is consistent with the logs, but it does not bound the
  added first-paint latency (~13 ms on PF1).
- **Fix:** run the action pass concurrently with the state pass (`tokio::join!`, both only need
  roles), or after text. Gate container `GetState` behind a cheaper signal if one is available.

### F-6 Low: silent failure of action reads
`pass(..)` failures for `GetName` are discarded (`let (res, _)`), so a timeout is indistinguishable
from "no action". A slow or hung app silently loses `CLICKABLE`, and the node is not re-read.
`read_node_raw` (source.rs:442) adds one more serial RTT per candidate re-read and `.ok()`-swallows
errors. Fix: count timeouts separately (Gecko's error reply for "no action" is not a timeout) and
mark the node for revalidation.

### F-7 Low: editable-host heuristic edges (unverified in engines)
`record::is_editable_host` cannot tell a host from a `tabindex` element inside an editable region
(editable + focusable + generic). If the engine reports such a descendant as focusable, a widget
inside a rich editor becomes a nested TextBox. `aria-readonly` on a role-less host is not honoured;
the report acknowledges this. Role-carrying editors (CodeMirror 6 `role=textbox`) are untouched.
Suggest an e2e fixture with a `tabindex=-1` div inside a contenteditable.

### F-8 Low: verbosity
- **No toggle:** NVDA has a user toggle (`formatConfig["reportClickable"]`, Document formatting);
  gorca has none. On click-heavy SPAs every list row says "clickable".
- **Run breaking:** NVDA also breaks the run on `controlEnd` (`speech/speech.py:1841`); gorca only
  on text (`present.rs` `in_click = false`).
- **App root:** the React root container (Gecko `click`, see F-3) says "clickable" at the top of
  every such app; NVDA does the same.

Fix: add a setting, default on, to match NVDA.

### Info: dialog omission is consistent with NVDA in practice
NVDA lists `dialog` in `APPLICATION_ROLES`, but `WebDialog` gets the document class and its own
tree interceptor, and the outer vbuf does not render the children of a non-root dialog or
application (`nvdaHelper/vbufBackends/gecko_ia2/gecko_ia2.cpp:748,851`). Focus inside a web dialog
ends up browsing in NVDA too. Keeping dialogs out of `in_application` is fine. gorca still renders
the content of an application in the outer buffer, unlike NVDA; that is acceptable (more browsable).

## Checked and fine
- **SemFlags:** `CLICKABLE = 1 << 22` in a `u32` bitflags, appended. `codes.rs` and
  `codes.snapshot` are appended (4194304), and no existing code changed.
- **Flags group:** `Group::Flags` is marked known for the bit, and the fused flag turns into
  `NodeFlags::CLICKABLE` in `flags_from_parts`.
- **Attributes:** `DEFAULT_ACTION` is AttrKey(25), new, below FIRST_DYNAMIC, and `WANTED_ATTRS` is
  extended.
- **Legacy APIs:** none used.
- **Deadlines:** every new IPC call carries a deadline (`pass` per-call `dl`, `read_node_raw` `dl`,
  warm `dl(800)`). The warm probe is one more serial call within the warm budget.
- **Walk bounds:** `in_application` is bounded (512 hops), in-memory, once per focus event; its
  cost is negligible.
- **Links:** they lose `Cat::CLICKABLE` by role. The Enter mask still contains `LINK`, so link
  activation is unchanged.
- **Presets:** `z`/`shift+z` (NVDA presets) and `a` (Orca presets, pre-existing) are bound.
- **M8-LM LD.10-13:** these failures are pre-existing. They fail identically on the base binary
  (`bench/results/e2e/cea-base`, git_rev 461ff49c, an ancestor of main). They also fail
  independently in `bench/results/e2e/b2-m8-ff-main/20261024T063949Z.txt` (main, 2026-10-24,
  `LM.d.10 P1 FAIL`). They are not caused by this branch.

## Gates (rerun by reviewer)
- `cargo fmt --all -- --check`: rc=0.
- `cargo clippy --workspace --all-targets -- -D warnings`: rc=0 (`/var/tmp/gorca-shared-target`,
  before the disk move).
- `cargo test -p gorca-core -p gorca-sem-atspi -p gorca-doc-source-atspi -p gorca-daemon`
  (`/var/tmp/gorca-review-target`, `CARGO_INCREMENTAL=0`, debug info off, load high): all 24 test
  binaries green, gorca-core lib 1084 passed / 5 ignored, 0 failed.
  - The gorca-daemon doctest failed once with `E0463 can't find crate`. The target was wiped
    mid-run; it passed on rerun.
  - Two earlier runs failed `E0599 Tier::Trusted` in gorca-daemon. That came from a stale
    gorca-plugin-sched rlib written into the shared target by another worktree at a different
    commit; the branch source has the variant, and it is not a branch defect.
- `cargo run -p xtask -- deps | strings | legacy`: rc=0 each.
- Probes: `cargo test -p gorca-core --lib review_probes` -> 3 failed (expected; see F-1..F-3).

---

## Round 2 (fb1c76bc, rebased on main): MERGE-WITH-FIXES

Probe patch r2: `docs/reports/2026-10-27-web-clickable-editable-application-review-r2-probes.patch`.
It strengthens the r1 probes to `assert_eq` and adds 3 `fake_peer` probes; **all 3 new probes fail on
fb1c76bc**.

### r1 items
- **F-1 fixed.** `is_doc_boundary` = root | `DocumentWeb` | author `Document` | `Iframe`.
- **F-2 and F-3 fixed, for the right reason.** In the strengthened probes, Enter in the iframe
  clicks nothing (`act_node == None`), and Enter deep in the link card clicks the link itself
  (`== Some(link)`). `review_probes` passes 15/15.
- **F-4 fixed.** The target is the innermost node with an object of its own; nearest link or field
  at any depth; focusable within 8. The source guards with `GetName(0)` and refuses `""`,
  `doDefault` and `none`. This matches NVDA `_activateNVDAObject` minus its mouse-click fallback,
  which is safer.
  - Cost: one more serial RTT on Enter, under the action deadline.
  - Note: Blink focusables that say `doDefault` (a `tabindex` div with no handler) are now
    refused where they were clicked before. That is acceptable, since a click on them did nothing
    useful.
- **F-5 fixed.** The optional pass runs after text; candidates are narrowed. Table (n=5): first
  block 244 ms vs main 242 ms. I did not re-measure; the numbers are from the implementer's
  `r2-pf1-*` logs.
- **F-8 fixed.** The `report.clickable` key works, applied to line, tail and say-all items.
  `controlEnd` breaking a run is still open (Low).

### New findings
**R2-1 Medium: unbounded ACTION_UNREAD retries and resync amplification.**

`source.rs` re-notes every `ACTION_UNREAD` node dirty after each per-node re-read (around
source.rs:1386), and `register_locals` re-notes `doc.unread`. There is no retry cap or backoff.

- **Probe** `probe_r2_a_never_answering_action_read_is_retried_a_bounded_number_of_times`: one
  hung node is asked `GetName` **20 times in ~6 s** (every ~300 ms) with no event on it.
- **Probe** `probe_r2_unread_re_marks_never_trigger_a_full_resync`: with 450 hung nodes the dirty
  set exceeds `resync_threshold` (400), and a quick control node is re-read (count 1 -> 2) within
  6 s, i.e. a **full resync**.

A hung or hostile page keeps its source in a refresh/resync loop, against "a hung app degrades
only its own actor".

- **Error classification:** `fetch::is_unknown` classifies timeouts by substring of the error text
  (`"NoReply" | "Timeout" | "Disconnected"`). An app can return a custom error name containing
  "Timeout" and be retried forever.
- **Fix:**
  - (a) bound per-node retries (2-3, exponential backoff), then treat the node as "none" until a
    real event on it;
  - (b) exclude unread re-marks from `resync_threshold` (a separate low-priority set);
  - (c) classify by the D-Bus error name (`org.freedesktop.DBus.Error.NoReply`, `.Timeout`,
    `.TimedOut`, `.Disconnected`, plus the local `DbusError::Timeout`), not by text.

**R2-2 Medium: `editable-inside` misses author-role hosts (F-7 only partly fixed).**

The top-down pass feeds a node's own `editable` only from the optional state read, and only
`is_host_candidate` roles (generic/landmark) get one. A host with an author role
(`role=textbox contenteditable`: CodeMirror 6, Quill, chat composers; raw ENTRY) is not fed, so a
`tabindex` block inside it is still a nested text box.

- **Probe:** `probe_r2_a_tabindex_block_inside_an_author_textbox_host_keeps_its_role` gives
  `TextBox`.
- **Fix:** seed `editable_node` from `states_raw` too (ENTRY/TEXT are already in the stateful
  tier).
- **Same gap on frontier blocks:** the block's top node has no parent in `parent_of`. A subtree
  fetched below a host (frontier split, children-changed refetch inside a big editor) is not
  marked. Seed the top node from its parent the way `read_node_raw` does (`editable_ancestor`).

**R2-3 Low-Medium, ruling on the quick-nav narrowing.**

NVDA's clickable quick nav (`virtualBuffers/gecko_ia2.py:489`) matches
`IAccessibleAction_click` on **any** node. Clickable headings, paragraphs, images and cells are
stops in NVDA, so `wants_action` = generic + list item diverges. Enter is unaffected, since it
asks at click time.

Ruling: acceptable to merge (NVDA ships the command unbound; it is little used), but as a
follow-up restore IMAGE/ICON and TABLE_CELL now. They are low-count and high-value: icon-only
`<img onclick>` controls and clickable table rows/cells. Make paragraph and heading lazy (resolve
at `z` press over the next N candidates) instead of a per-node fetch cost.

### Gates (reviewer, `/var/tmp/gorca-review-target`, no incremental, debug=0, load 17-22)
- fmt rc=0; clippy `--workspace --all-targets -D warnings` rc=0.
- Tests, with `--no-fail-fast`, for gorca-core, -sem-atspi, -doc-source-atspi, -daemon, -config,
  -present and -ext-api: 35 binaries ok, gorca-core lib 1090 passed / 2 failed.
  - The 2 failures are `doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` and
    `storm::a_streaming_leaf_costs_a_bounded_number_of_fusions`. They are wall-time asserts, and
    `fuse.rs` is untouched by the branch. The whole `fuse::tests` group passed 16/16 alone, three
    times in a row.
  - In the first run, `a_later_batch_changes_only_what_it_touches_and_equal_input_changes_nothing`
    also failed under load ("an equal record is cut off: [SrcNodeId(1)]"). This is a
    time-dependent result in a supposedly deterministic test, and pre-existing; it is worth its
    own ticket.
- xtask deps, strings and legacy: rc=0 each.

---

## Round 3 (f0b24e94, rebased on main): MERGE-WITH-FIXES (one fix, small)

Probe patch r3: `docs/reports/2026-10-27-web-clickable-editable-application-review-r3-probes.patch`
(fake `text_delay` plus 1 probe; **fails on f0b24e94**).

### r2 items
- **R2-1 fixed, for the right reason.**
  - Retry cap: `schedule_unread` caps at 3 attempts with 0.5/1/2 s backoff; `take_retry` takes 16
    per refresh. Retries live in their own `DirtySet::retry` set, have their own wake time, and
    are kept outside `taken.map`, so they never count toward `resync_threshold`. A real event
    clears the budget.
  - Classification: `is_unknown` matches on `MethodError` *name*, the local timeout and
    `InputOutput`. It no longer searches the error text.
  - My r2 probes pass unchanged (only rustfmt layout differs).
- **R2-2 fixed.** `parent_is_editable` is one rule for a whole block, a frontier subtree and a
  single re-read, and it is independent of the host's role. The author-textbox probe passes.
- **R2-3 fixed.** Images, icons and cells are eager; paragraphs and headings are lazy, probed on
  Z (256 per step, 600 ms scan, 250 ms wait). A newer key supersedes a probe in flight, nodes
  already found to have no handler are never re-asked, and the next press continues the scan.

### New findings
**R3-1 Medium: the probe's owner re-read escapes its deadline and blocks the source loop.**

In `probe_actions` (source.rs:2122-2139), `read_nodes(owners)` runs under
`timeout(remaining budget)`, but `node.text = self.read_text(&p).await` then runs **serially per
owner**, outside that budget. Each text read has its own `call_deadline()` (300 ms), and the
owners are uncapped (up to the 256-node batch).

- **Probe** `probe_r3_a_probe_answers_within_its_deadline_even_when_owner_text_hangs`: 8 owners
  whose `GetText` hangs make a probe with a **500 ms deadline answer after 2.42 s**. With 256
  owners that would be about 77 s.
- The request loop awaits this call, so the document's refreshes and Enter (`Action`) wait behind
  it. A slow page stalls its own source, against the "never block" goal. The key itself is
  released after 250 ms (`PROBE_WAIT`), so other documents are unaffected.
- **Fix:**
  - one remaining-deadline bound over the whole re-read, text included. Alternatively, pipelined
    text reads with per-call `min(call_deadline, deadline)` that stop at expiry, emitting the
    owner without text-tier refresh (or the old text) when cut;
  - cap owners per probe (for example 16; the press needs only the first one in its direction).

**R3-2 Low: retries piggy-back on event refreshes.**

Retries due at refresh time are appended to that refresh's `prop_targets` (source.rs:1382) and
joined with event-driven reads. A retry of a still-hung node can delay the real deltas of the same
refresh by up to `call_timeout` (300 ms), at most 3 times per node. This is from reading the code;
I did not measure it. Suggest running due retries in their own refresh after the event deltas are
pushed.

### Rulings on the two costs
1. **Worst Z press of 55-59 ms on 1500 lazy nodes: acceptable.**
   - The 15 ms goal is gorca-side processing from keypress to speech start. This press is bound
     by IPC to the app, on an explicit search command.
   - It is capped (600 ms scan), it is superseded by the next key, and it never blocks other
     documents once R3-1 is fixed. Typical presses are 0.6-3.3 ms.
   - Do **not** stream announcements: a partial result is not a result, and speaking scan progress
     is noise. If a press ever exceeds ~250 ms, give a short "searching" earcon rather than words.
     NVDA's equivalent is a vbuf lookup with no IPC; there is nothing to stream there either.
2. **+150 ms full fetch on 12k cells: make cells lazy too.**
   - Cells are the largest candidate class on data pages. A handler on a cell matters only to Z
     and to the "clickable" word, and Enter asks at click time anyway.
   - Keep images and icons eager: they are few, and an icon-only clickable is the case that needs
     to be found.
   - The same lazy probe already exists, so this is a one-line move in `wants_action` plus the
     lazy role set.

### Gates (reviewer: `/var/tmp/gorca-review-target`, no incremental, debug=0, load ~17-19)
- fmt rc=0.
- `cargo test --no-fail-fast -p gorca-core -p gorca-doc-source-atspi -p gorca-daemon`: **22 test
  binaries ok**, gorca-core lib 1098 passed / 0 failed. All r1 and r2 probes pass.
- Doctests of the three crates fail with `E0463 can't find crate` twice in a row. The shared target
  holds several same-name rlibs from other worktrees (for example 3x `libgorca_doc-*.rlib`), which
  rustdoc's `-L dependency` cannot disambiguate. That is environmental, and the branch adds no
  doctests. Rerun in a clean target before merge.
