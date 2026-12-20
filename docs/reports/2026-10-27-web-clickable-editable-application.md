# Web browse: click-handler owners, editable generic blocks, application ancestors

Date: 2026-10-27. Three generic gaps found on a real single-page app and fixed for every page.
Fixtures are written from scratch (`tests/web/m8/pages/clickable.html`); nothing here names a site.

## 1. Click-handler owners were invisible

**Cause.** `NodeFlags::CLICKABLE` / `Cat::CLICKABLE` had no producer: the AT-SPI document source
never read action names.

**What the engines say** (probe `tests/web/m8b/dump_tree.py ... actions`, both engines, private
session):

| node | Gecko `Action.GetName(0)` | Blink `Action.GetName(0)` |
|---|---|---|
| element with a click handler (div, heading) | `click` | `click` |
| its text leaf (Blink only; Gecko has no leaf object) | n/a | `clickAncestor` |
| link / button | `jump` / `press` | `jump` / `press` |
| anything else | empty (error reply) | `doDefault` (every node) |

Sources: `refs/firefox/accessible/generic/LocalAccessible.cpp` (`ActionNameAt`, `GetActionRule`:
a registered click listener returns `eClickAction` before the ARIA role map is consulted; a
descendant gets `clickAncestor`), `refs/chromium/ui/accessibility/ax_enum_util.cc`
(`kClick` -> "click", `kClickAncestor` -> "clickAncestor").

**Layers.**

* Source (`gorca-doc-source-atspi`): `Action.GetName(0)` for the *candidate roles only*
  (`roles::wants_action`: generic containers, paragraph, heading, image, list item, cell, group,
  article, landmark, form, header, footer, block quote). Links, buttons, form controls, text
  leaves and structure are skipped. Pipelined by the same `pass` window as `GetRole`, under the
  fetch deadline and per-call timeout, as a synthetic attribute `default-action`
  (`web_attrs::DEFAULT_ACTION`). `warm.rs` also touches the Actions cache domain (Gecko answers
  the first query empty). The single-node re-read (`read_node_raw`) does the same for changed
  candidates.
* Normaliser (`gorca-sem-atspi`): `default-action == "click"` sets `SemFlags::CLICKABLE`
  (new bit 1<<22, code 4194304 appended to the ext-api codes and snapshot). `clickAncestor`,
  `press`, `jump` do not.
* Fused model -> mirror: `flags_from_parts` turns the fused flag into `NodeFlags::CLICKABLE`, so
  patches of the fused entry recompute it. A link no longer claims `Cat::CLICKABLE` by role (its
  action is `jump`; NVDA's clickable navigation does not stop on plain links).
* Quick navigation: `quicknav.next/prev.clickable` (declared, was Planned) is implemented
  (`Cat::CLICKABLE`, "no next clickable"). Orca presets already bound `a`; NVDA ships it without a
  key, so the NVDA presets get gorca's own `z` / `shift+z` (free in NVDA).
* Announcement: NVDA `speech.py` (`inClickable`) says `clickable` when it enters the outermost
  click owner of a run and nothing else is said for the field (presentation category none or
  layout). `browse/present.rs` does the same: a bare owner (not announced by role, not a
  container) says `clickable` once per run; text breaks the run. A heading or graphic owner is
  announced by its role only.
* Enter: `activation_target` (browse/commands.rs) prefers the nearest link/field/owner/focusable
  within 8 ancestors, else the nearest click owner up to 64 (a card or row can sit many wrappers
  above the text); never the document.

**Cost.** One `Action.GetName` per candidate node, no per-node cost for the rest. Measured in the
private rig (Firefox, loaded host, load average 23): 22 action calls took 0.69 ms against 1.03 ms
for 33 `GetRole` calls (31 vs 31 us per call); on the 85k-node `M8-PF1` page the first block did
277 action calls in 12.9 ms (46 us per call, same class as `GetRole` under that load). The reads
are served from Firefox's parent-process cache, so they do not stall the content process. The
fetch log line (`gorca_phase fetch`) now carries `state_calls`, `actions_ms`, `action_calls`.
`FetchOpts::actions = false` turns the whole read off.

Known limits: a handler that script adds after the node was read is seen only when the node is
re-read (no event announces it); Gecko answers the first Actions query empty and then pushes the
domain, so `warm.rs` touches it once per application before the first fetch.

## 2. An editable generic block is a text box

**Cause.** The engines export a `contenteditable` host with no role of its own: a generic block
(AT-SPI section/panel/filler) or, for a named `<section>`, the landmark role (110) with the
implicit `region` token. Two things kept it a container: (a) the source read `GetState` only for
"stateful" roles, so the host's `editable` and `focusable` were unknown; (b) the fusion quirk
row `web.contenteditable-host` only matched the `generic` role (not the `<section>` landmark).

**Fix.**

* `roles::is_stateful` now includes section, panel, filler and landmark, so `GetState` is read for
  them; the result is **kept only when the node is `editable`** (`roles::keeps_states`). Reason,
  found by the golden replay: Gecko sets `invalid-entry` on a `<form>` and a `<fieldset>` that
  hold an invalid control (CSS `:invalid`), which would have flagged every such container as an
  error stop for `W`; the sweep invariant P-1 forbids dropping that bit in the normaliser, so the
  source never hands it over for a container that is not an editing host. Every other
  container keeps exactly its old unfetched states (no new Tab stops either).
* `gorca-sem-atspi::record::is_editable_host`: a web node (has a DOM tag) that is `editable` and
  `focusable` and not `read-only`, whose role is the engine's generic, or the `region` of a
  `<section>` tag, is a `TextBox` (role source Engine, not an authored role). Keyed on the root
  editable: the engines give the lines inside a host `editable` but never `focusable`
  (verified by the probe on both engines), so they keep their roles. A read-only host (Blink's
  state), a non-web node and any other author role are untouched.
* Browse output, `E` and `F` follow from `Cat::EDIT | FORM_FIELD` of the `TextBox` role; Enter
  enters focus mode as for any text box.
* The old quirk rows stay (same result for a `generic`); the normaliser rule is the one that also
  covers the `<section>` case.

Limit: Gecko and Blink do not report `read-only` for `aria-readonly` on a role-less
contenteditable, so such a host is still an edit field (as before for focus mode).

## 3. Application ancestors

NVDA (`refs/nvda/source/browseMode.py`, `_isNVDAObjectInApplication`, line 2433, and
`virtualBuffers/gecko_ia2.py` `isNVDAObjectInBuffer`):

* the object **or any ancestor** has an application role (`APPLICATION_ROLES = application,
  dialog`) -> it is not in the browse buffer; the answer is a boolean over the whole chain, not
  nearest-only (results are cached per walked object);
* the walk runs `while obj and obj != self.rootNVDAObject`: it stops at the document of that
  buffer, so an application above a nested document does not reach into it, and the document
  itself is never "in" an application;
* also "in application": a non-edit child of a combo box (gorca models combo boxes separately).

gorca: `browse/commands.rs::in_application` implements the same walk (self, then ancestors up to
but excluding the first document node, 512 hops), and the three focus decisions
(`web_on_focus`, the grace rejoin, `web_retry_loading`) use it instead of
`forms::is_application(role)` of the focused node. A node inside `role=application` therefore
enters application focus mode (Escape reaches the page, only the toggle leaves).

Deliberate deviation: NVDA also lists `dialog` in `APPLICATION_ROLES`. gorca keeps dialogs out:
they have their own lead (`web_dialog_lead`) and browse like the page around them; the existing
dialog scenarios (`M8-APP`) depend on it. The decision is easy to flip (extend the role test in
`in_application`) if the owner wants NVDA's behaviour.

## Tests

Unit: `gorca-sem-atspi` record tests (editable host, root vs descendants, click action name),
`gorca-doc-source-atspi` role set tests and `fake_peer`
`the_default_action_of_the_candidate_roles_is_read_and_only_theirs`, `flags_sem`, and
`gorca-core/src/browse/tests/web_gap_tests.rs` (quick nav and announcement, line reading,
Enter on owners including 10 wrappers deep, editable blocks for `E`, application focus, the
walk and its document boundary).

e2e (private headless sessions only): scenario `M8-CEA` on `tests/web/m8/pages/clickable.html`.

* Firefox: `tests/web/m8/run_m8.sh cea2 --only M8-CEA` -> 21/21 steps PASS in 3 repeats
  (`bench/results/e2e/cea3`, final code; `cea2` the same before the container-state refinement).
  The first run (`cea1`) failed on the named `<section>` host before landmarks joined the
  stateful set; it is kept.
* Chromium: `M9_AT=poke tests/web/m9/run_m9.sh m8 cea-chr --only M8-CEA --repeats 2` -> 21/21
  PASS (`bench/results/e2e/cea-chr2`, final code; `cea-chr` before the refinement).
* `M8-PF1` (100k nodes) after the change: H/Shift+H p99 3.1 ms (gate 5 ms).
* Regression slice on Firefox (`bench/results/e2e/cea-reg`, `cea-cl`): M8-FM, M8-QN, M8-APP,
  M8-AF, M8-EL, M8-HD, M8-FLB all green, M8-CL green 3/3 (one single-repeat failure of
  `CL.cur.enter`, a 1.5 s live-region window under load 23, did not repeat). M8-LM steps
  `LM.d.10` to `LM.d.13` fail (an unnamed `<form>` is a `D` stop); they fail identically with the
  untouched `main` daemon binary (`bench/results/e2e/cea-base`), so they are not caused by this
  work and are left alone.

Not run against the old binary: the unit tests are the before/after proof; on `main` the
clickable steps cannot pass (no producer, command inert) and the section host stays a landmark.

## Review round 2 (F-1 to F-8)

Review: `docs/reports/2026-10-27-web-clickable-editable-application-review.md`; its three probe
tests pass and live in `web_gap_tests.rs`. This section supersedes the earlier text where they
differ (candidate roles, stateful tier, Enter target).

* **F-1.** `in_application` stops at any document boundary (`is_doc_boundary`: the root, a
  nested `DocumentWeb`, an author `role=document`, the iframe holder). A link in
  `application > document` browses (unit test and e2e step `CEA.app.doc`).
* **F-2 to F-4, activation the NVDA way.** `activation_target`: the nearest link or field at any
  depth, or a focusable within 8 hops, wins; else the innermost node with an object of its own
  (a text run has none). Never the owner for being the owner, and no walk crosses a boundary.
  Verified: `LocalAccessible.cpp DoAction` accepts any node with `HasPrimaryAction() ||
  ActionAncestor()` and clicks that element; confirmed in both engines by the fixture steps
  `CEA.enter.row` (delegated `ul` handler sees the row as `event.target`), `CEA.enter.root` (a
  root container with a listener sees a click on the paragraph, never on itself) and
  `CEA.enter.link` (deep link card follows the link, the wrapper owner is not clicked). The
  source guards the click: it asks `Action.GetName(0)` of the target and does nothing when the
  engine names no action (empty, Blink's `doDefault`); a node with no usable action has no owner
  above it in either engine, so no owner fallback exists to implement.
* **F-5, latency.** The optional pass moved after the text and the error texts (the deadline cuts
  it first), one worker per node (action, then the state only when `host_needs_state`: Blink says
  `doDefault`/`clickAncestor` for blocks that are no host). Candidates shrank to generic blocks and
  list items (`wants_action`): every other role has its own announcement. `is_stateful` is back to
  the original set. Measured on `M8-PF1` (85,726 nodes, Firefox, private session, host load
  16-22, `bench/results/e2e/r2-pf1-*`), from the reader's `first_block` and `fetch` phase lines:
  | build | first block (ms) median [min..max] | full fetch (ms) median [min..max] |
  |---|---|---|
  | main binary (n=5) | 242 [95..257] | 4099 [3711..4341] |
  | round 1 branch, wide candidates (n=3) | 273 [229..300] | 4534 [4411..4580] |
  | this branch (n=5) | 244 [102..286] | 4165 [4036..4368] |
  The optional pass is 2 to 4 ms of the first block (102 action calls, 4 state calls). Key
  latency is unchanged (`w1_100k` p99 1.3 to 1.9 ms). The round 1 numbers were throughput of a
  pipelined pass; these are wall-clock phases.
* **F-6.** An action read that times out or is cut by the deadline is unknown: the record says
  `default-action = unread` (`Notes::ACTION_UNREAD`), the node is listed in `FetchedDoc::unread`
  and marked dirty, and the re-read retries it until the page answers (test
  `an_unfinished_action_read_is_retried_until_the_page_answers`). An engine error reply ("no
  action") is "none".
* **F-7.** Checked in Firefox and Chromium (fixture `Rich editor`): a `tabindex` div inside a
  host is `editable` and `focusable` too, so it was over-promoted. The fetch now marks every node
  below an editable host `editable-inside` (top-down over the tree; the re-read path asks the
  parent) and the normaliser keeps its own role. E2e `CEA.e.4b`/`CEA.e.5`.
* **F-8.** `report.clickable` (default on), the first `report.*` key (ADR-0028 2.2.1, which
  names `report.*` as Focus-scope keys): `[report]` settings section, validator row, effective
  settings, `docs/config-reference.md`. The word is its own rule row (`ROW_BROWSE_CLICKABLE`) and
  item kind, dropped at the speech sinks when off. Test `report_clickable_off_...` and
  `report_clickable_defaults_on_and_a_bad_value_is_a_diagnostic`.

Not done: NVDA's run break on `controlEnd` (only text breaks a run here), noted in F-8.

Final gates: fmt, clippy `-D warnings`, tests of gorca-core, -sem-atspi, -doc-source-atspi,
-daemon, -config, -present, -ext-api, xtask deps/strings/legacy. E2e `M8-CEA` (28 steps) passes
on Firefox (`cea-r2c`, 3 repeats) and Chromium (`cea-r2c-chr`, 2 repeats).

## Review round 3 (R2-1 to R2-3)

* **R2-1, bounded retries.** An unfinished optional read is retried at most 3 times with
  exponential backoff (0.5, 1, 2 s), 16 nodes per refresh; then the node stays "none" until a real
  event on it (events and a rebuild clear the budget). Retries are a separate set in `DirtySet`
  (`note_retry`, `take_retry`): they are not events, never wait for a quiet period and never count
  toward `resync_threshold`. "No answer" is decided by the D-Bus error NAME
  (`NoReply`, `Timeout`, `TimedOut`, `Disconnected`, or the local deadline / I/O error), never by
  the text. Probes: one hung node is asked at most 4 times in 6 s; 450 hung nodes cause no full
  resync and the control node is not re-read.
* **R2-2, one rule for hosts of any role.** `editable-inside` no longer depends on the host being
  a candidate role: a candidate that is editable and focusable asks `parent_is_editable` (one
  `Parent`, one `GetState`), the same function for a whole block, a subtree fetched below a host
  and the single re-read. Probe `a_tabindex_block_inside_an_author_textbox_host_...` passes.
* **R2-3, clickable quick navigation.** Images, icons and table cells are read in the build
  again (eager, with generic blocks and list items). Paragraphs and headings are lazy: the build
  marks them `default-action = lazy` (`SemFlags::ACTION_UNKNOWN` -> `NodeFlags` -> `Cat`
  42) and reads nothing. Z probes the unknown nodes between the cursor and the next known owner
  (256 per step, up to 600 ms per press): `WebEffect::ProbeActions` -> `DocCtl` -> source
  `DocRequest::ProbeActions` (one `GetName` each, pipelined). Owners are re-read and pushed; the
  rest come back by name and are remembered, so they are never asked twice and the next press
  goes on from there. A probe nobody answers ends with a timer (the key is never silent). Latency
  (`bench/results/e2e/cel-r3b*`, `M8-CEL`, 1500 headings and paragraphs, one owner at the end,
  private Firefox and Chromium sessions): the worst press, 1500 nodes from the owner, speaks in
  55 to 59 ms (6 probe steps); a press that finds a known owner or probes a few nodes is 0.6 to
  3.3 ms (`M8-CEA`). Beyond 600 ms of scanning a press answers "no next clickable" for what it
  read and the next press continues (documented limit).
  Build cost with images and cells back (`bench/results/e2e/r3-pf-*`, three alternating runs):
  `M8-PF1` full fetch main 3936 to 4096 ms vs 3998 to 4261 ms; `M8-PF2` (12k cells) main 563 to
  724 ms vs 768 to 851 ms, about +150 ms, the price of reading every cell's action.

## Review round 4 (R3-1, R3-2 and the two rulings)

* **R3-1.** `probe_actions` re-reads at most 16 owners (nearest first; the rest stay unknown for
  the next press), under the remaining deadline; the text reads of the text tier are pipelined,
  each bound by `min(call_timeout, remaining)`, and an owner whose text did not come is not pushed
  (an Upsert must not clear text). The 8-hanging-owners probe now answers inside its deadline.
* **R3-2.** Retries of unfinished reads run on a task of their own (`read_many`, text included),
  started only after a refresh pushed its real deltas, one task at a time; the loop applies the
  answer (`apply_retries`). Test `a_hung_retry_never_delays_a_real_update`.
* **Rulings.** Table cells are lazy now (images and icons stay eager). A clickable press that
  scans more than 250 ms plays the new `CueId::Busy` cue once (no words, no partial result).
  M8-PF2 (12k cells) full fetch: main 591, 692 ms (one 2137 ms outlier) vs 608, 634 ms. M8-CEL:
  Firefox 48 ms for the worst press (private session, `bench/results/e2e/r4`); Chromium 55 ms
  earlier and 452 ms in the last run under load (`r4-chr`), which is why the cue exists.
* Doctests of gorca-core, -doc-source-atspi and -daemon run in a clean target
  (`/var/tmp/gorca-acde-doctest`, deleted afterwards): all pass.
