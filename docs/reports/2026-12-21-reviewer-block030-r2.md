# Block 0.3.0 review — round 2 (98c6b270 review fixes)

Date: 2026-12-21. Reviewer: reviewer. Input: `docs/reports/2026-12-21-reviewer-block030.md`
(r1, FAIL), commit `98c6b270` ("fix(plugins): enforce app-scope document, terminal and peer
boundaries"), implementer report `docs/reports/2026-12-21-wasm-engineer-block030-review-fixes.md`.

**Verdict: FAIL.** M1 is verified fixed (code, unit tests and an external probe). M2 and M3 are
only partially fixed: a T3 application plugin still receives embedded-document rows in two
concrete paths that are reproduced below (M2-1, M2-2), and `[[watch]] accessible-id` for
applications is not functional on ordinary rows because the AccessibleId fetch is gated on the
`ATTRS` mask that default fills do not request (M3-1), plus the new grace `join!` can discard
`GetAttributes` (M3-2) and partial replies erase `dom_id`/`class` from plugin rows (M3-3).
**5 must-fix findings remain** (MF-1..MF-5); 7 should-fix findings follow.

Commit note: HEAD moved to release commit `0ae61e3f` ("chore(release): 0.3.0") during the
review. `git diff --stat 98c6b270 0ae61e3f -- crates` is empty; only docs, tests/settings,
README and release scripts differ. All measurements below are against crate code identical to
`98c6b270`.

## Evidence

Dedicated target `/tmp/gorca-review-030-r2-target` (debuginfo off, incremental off),
`CARGO_TARGET_DIR` only, after `. ./env.sh`. Targeted checks only; workspace clippy was not
run (tmpfs/root disk was at ~3.6 GB free, RAM available 4 GB; building clippy workspace
artifacts was not safe). `cargo fmt --all -- --check` exits 0.

Tests (all passed unless noted):

| Command | Result |
|---|---|
| `cargo test -p gorca-core --lib -- plugin_port::tests` | 46 passed |
| `cargo test -p gorca-core --lib -- app_actor::fuse::tests` | 12 passed |
| `cargo test -p gorca-core --lib -- commands::tests` | 194 passed |
| `cargo test -p gorca-core --lib -- doc_actor::fuse::tests::a_navigation_to_another_origin_delivers_no_row_of_the_new_generation doc_actor::fuse::tests::an_origin_change_without_a_reset_closes_the_scope_and_retracts_the_facts` | 2 passed (G-8 multi-origin doc-scope test) |
| `cargo test -p gorca-plugin-host --lib` | 115 passed, **1 failed**: `watch::tests::it_reports_trust_changes_package_edits_and_new_packages` — see Notes |
| `cargo test -p gorca-plugin-host --test mv9_check` | 2 passed |
| `cargo test -p gorca-sem-atspi --lib` | 71 passed |
| `cargo test -p gorca-connector-atspi --lib` (233 passed / 4 ignored; `proc::tests` 20 passed / 2 ignored) | passed |
| `cargo test -p gorca-daemon --test plugin_local` | 17 passed (65.4 s; `g28` alone 10.87 s) |
| `cargo xtask deps` / `strings` / `legacy` / `hostfeature` / `secret` | all ok |
| External probe `/tmp/gorca-review-030-r2-probe` (bin `app_probe`, `merge_probe` and the M1 `probe-reply-r2`) | outputs below |

### Probe: M1 terminal fail-closed (external crate, `gorca-core::plugin_port::PluginBridge` + fake `ScopeRunner`)

```
jobs after pre-terminal change: 1 targets=[1]
after terminal: pending=0 live=0 cancel_calls=1
ops after late reply: 0 patches=[]
live tokens after terminal = 0
stats terminal_dropped=1 stale_dropped=0
jobs after post-terminal attribute change: 1 (was 1)
pending after post-terminal change = 0
VERDICT probe1: FAIL-CLOSED
open with terminal: cancel_calls=1
jobs sent with has_terminal=true: plugins=[0] (want only first party 0)
VERDICT probe2: FAIL-CLOSED first-party intact
probe3 opaque in-flight: ops=0 live=0 VERDICT: FAIL-CLOSED
probe4 after terminal: live=1 retracts=[(1, 1)] patches=[] (want T3 fact retracted, first-party intact)
```

`PATCH ... Name("LEAKED FROM TERMINAL")` from an in-flight third-party job is not admitted,
`live_len` stays 0, no post-terminal job is scheduled, the runner's `cancel_third_parties` is
called, and first-party tokens survive.

### Probe: AppActor (public `AppActor` + fake `PluginService`/`ScopeRunner`, T3 only, watch class `watch`)

```
A DocumentWeb+child same batch: jobs=0 targets=[]
B child before DocumentWeb root: jobs=1 targets=[[2]]
B' child changes, root never fetched: jobs=2 targets=[[2], [2]]
B'' after DocumentWeb root fuses: jobs=2 targets=[[2], [2]]
C Document (DocumentFrame) + child same batch: jobs=1 targets=[[3]]
D pre-terminal row: jobs=1 targets=[[0]]
D' after Terminal row: jobs=1 targets=[[0]]
D'' after later pre-terminal-row change: jobs=1 targets=[[0]]
```

A shows the boundary works when the DocumentWeb root fuses first. B/B' and C show page rows
reaching a T3 job. D shows the r1 "additional gap" still exists for pre-terminal rows.

### Probe: mirror partial-reply merge (`merge_probe`)

```
before: have_attrs=true dom_id=Some("ticket-1") class=Some("ticket-row")
after partial LIGHT reply: have_attrs=true dom_id=None class=None
```

## Must-fix (ranked)

### MF-1 (M2-1). `SemRole::Document` is not a document boundary; AT-SPI `DocumentFrame` subtrees leak to T3

- Files: `crates/gorca-core/src/app_actor/fuse.rs:972-976` (only
  `SemRole::DocumentWeb | SemRole::Iframe` are inserted into `document_boundaries`);
  `crates/gorca-sem-atspi/src/roles.rs:65,94,100` (raw AT-SPI role 82 `DocumentFrame`, and
  92..=94/96, map to `SemRole::Document`; raw 28 `InternalFrame` maps to `SemRole::Iframe`);
  `crates/gorca-connector-atspi/src/role_map.rs:17-21` (`Raw::DocumentFrame` -> `Role::Document`);
  `crates/gorca-connector-atspi/src/fetch/strategy.rs:684-692` (ancestry stops at
  `Role::Document | Role::DocumentWeb` and does not include that node).
- Failure scenario: a T3 app-module plugin trusted for Firefox/Chrome receives the rows of an
  HTML frame exposed as AT-SPI `ROLE_DOCUMENT_FRAME` (role 82, the AT-SPI description says HTML
  frames are often this role). `apply_one` does not mark the `Document` node as a boundary, so
  its whole subtree is watched and read by the third party; `ancestry` also omits the frame
  row, so the boundary can be missing entirely. Probe C: a batch with
  `Window -> Document("Frame") -> Button("Inner", class watch)` in root-first order still sends
  a T3 job targeting the inner row (`jobs=1 targets=[[3]]`). First-party rows are unaffected,
  but the SC-5/AS-3 guarantee ("an app plugin matched to a browser sees the browser's own UI
  and nothing of any page") does not hold for `Document`/`DocumentFrame`.
- Suggested fix: treat `SemRole::Document` as an embedded-document boundary in app scopes
  alongside `DocumentWeb | Iframe` (or mark it when nested under a web/document ancestor; a
  fail-closed all-`Document` rule is simpler and matches SC-5). Align the connector stop set
  with the semantic boundary set. Add a test that feeds `SemRole::Document` (and the raw role-82
  normaliser path) in root-first order and asserts no T3 row/job leaves the subtree.

### MF-2 (M2-2). Boundary ordering: page rows reach T3 before the DocumentWeb/Iframe root fuses (repeated; indefinite if the root is never fetched)

- Files: `crates/gorca-connector-atspi/src/fetch/strategy.rs:660-692` (`ancestry` deliberately
  breaks before pushing a `Document | DocumentWeb` node at `level > 0`); `crates/gorca-mirror/src/fill/prefetch.rs:455-530`
  (lazy ancestry; the omitted document root is requested only on a later round, if at all);
  `crates/gorca-core/src/app_actor/fuse.rs:951-1021` (`apply_one` inserts the boundary only
  when a DocumentWeb/Iframe row is applied, and calls `bridge.upsert` immediately at
  `:1020`); `crates/gorca-core/src/app_actor/fuse.rs:1349-1352` (`sync_opaque` runs after the
  whole queue batch, so it cannot help rows already upserted in an earlier step);
  `crates/gorca-core/src/app_actor/fuse.rs:1575-1645` (the only boundary test puts the
  DocumentWeb root first in the same batch).
- Failure scenario: the focused page element is fetched by the cold focus path while its
  DocumentWeb ancestor is not yet in the engine (ancestry omits it; prefetch fetches it later,
  or never if focus moves first). The page row fuses and is matched/watched by T3; a T3 derive
  runs on page text. Probe B: child (key 4, parent key 3 DocumentWeb not yet fused) yields
  `jobs=1 targets=[[2]]`; B' changing the page row yields a second job; B'' finally fusing the
  DocumentWeb root stops further jobs but the earlier jobs already carried the page row. If
  the root is never fetched the leak persists indefinitely. A T3 fact admitted in that window
  is retracted only once the root fuses (later or never).
- Suggested fix (defence in depth): make the ancestry reply include the document boundary node
  itself (without descending into it) so the root row fuses with its descendants, or have the
  app actor fail closed for third parties on any node whose snapshot ancestor chain is
  unresolved/not yet fused (e.g. hide rows whose parent key is unknown or whose document
  ancestor is not known to be non-document until the chain resolves). Add a child-before-root
  test and an ancestry reply test that includes the boundary row. Even with the connector fix,
  the core should not expose orphan rows to T3 before their ancestry is known.

### MF-3 (M3-1). AT-SPI `AccessibleId` is fetched only when `PropMask::ATTRS` is requested; default application fills never request it

- Files: `crates/gorca-connector-atspi/src/fetch/strategy.rs:92-110,112-126,144-155`
  (`if !want.contains(PropMask::ATTRS) { return (None, None); }`; `raw.accessible_id` is only
  set inside the `ATTRS` grace batch; `sem_attrs` is only populated when `attrs` arrived);
  `crates/gorca-connector-atspi/src/fetch/items.rs:185` (CacheDump items set
  `accessible_id: None`); `crates/gorca-connector-atspi/src/fetch/strategy.rs:726-728`
  (`subtree` WANT = PRESENT|CHILDREN|PARENT, no ATTRS);
  `crates/gorca-mirror/src/fill/prefetch.rs:94-99,562,986,1008-1010` (LIGHT/ANCESTORS for
  siblings, children, ancestors, dirty parents and rename refetch do not include ATTRS);
  `crates/gorca-core/src/present/flow.rs:125-138` (`FOCUS_FIELDS_LAZY` has no ATTRS;
  `--lazy-attrs` selects it); `crates/gorca-connector-atspi/src/decode.rs:172-180` and
  `crates/gorca-sem-atspi/src/record.rs:248-266` (the neutral `accessible-id` reaches
  `dom_id` only if the reply carried it); daemon test
  `crates/gorca-daemon/tests/plugin_local.rs:786-838` (builds `Row { dom_id: Some("ticket-1") }`
  by hand; never runs the connector); connector test
  `crates/gorca-connector-atspi/src/fetch/strategy_ref_tests.rs:130-145` (explicitly requests
  `PRESENT | ATTRS`).
- Failure scenario: a T3 application plugin declares `[[watch]] accessible-id = "ticket-1"`.
  In a browser or ordinary GTK app, the target row is first delivered by prefetch (`LIGHT`),
  `subtree` (no ATTRS), or a CacheDump (`CACHE_ITEM`); none requests ATTRS, so `raw.accessible_id`
  is `None`, the source record has no `accessible-id`, `Row.dom_id` is `None`, and
  `watch_hits` (`daemon/src/plugins.rs:2315`) never matches. Only a row fetched by the cold
  focus path with `FOCUS_FIELDS` (and without `--lazy-attrs`) gets `dom_id`. The "real-ish"
  g23 test proves the daemon's watch matching when a Row already contains `dom_id`, not the
  AT-SPI path.
- Suggested fix: decouple `AccessibleId` from `ATTRS`: read it in a separate pipelined property
  call for every fetched node (bounded by the same deadline, kept even if `GetAttributes`
  fails), or include `ATTRS`/a dedicated `ACCESSIBLE_ID` bit in the masks that feed application
  rows (prefetch LIGHT/ANCESTORS, subtree, cache items). Add a fake-app test using a default
  prefetch/subtree mask that asserts `source_record.dom_id`; a daemon test must inject a Row
  produced from a real `gorca-sem-atspi` normalise (or the connector test harness), not a
  hand-built Row.

### MF-4 (M3-2). `attrs_fut` `tokio::join!` makes a slow `AccessibleId` discard already-arrived attributes

- Files: `crates/gorca-connector-atspi/src/fetch/strategy.rs:92-110` (the select races
  `join!(attributes_of, accessible_id_of)` against the 3 ms `ATTRS_GRACE`; the grace branch
  returns `(None, None)`); before `98c6b270` the select raced `attributes_of` alone against
  grace (`git show 98c6b270^:...:strategy.rs` lines 88-103).
- Failure scenario: a toolkit answers `GetAttributes` quickly but hangs or is slow on
  `Properties.Get(AccessibleId)` past `required + 3 ms` (the same slow-toolkit class U-1/M-6b
  is designed for). At the grace timeout the `join!` future is dropped and `(None, None)` is
  returned, so `have` lacks `ATTRS`, the node's class/attributes are lost for this reply, it
  stays `Partial` and revalidates repeatedly. The existing tests cover only slow
  `GetAttributes` (`strategy_ref_tests.rs:155-175`), not slow `AccessibleId`.
- Suggested fix: race each property independently against the same grace timer, e.g. pin one
  grace future and `join!(select(attributes_of, &mut grace), select(accessible_id_of, &mut grace))`,
  so a slow AccessibleId no longer cancels a completed GetAttributes. Add a fake-app test with
  a fast `GetAttributes` and a delayed/never-answered `AccessibleId`.

### MF-5 (M3-3). Partial replies overwrite the bridge Row with no `dom_id`/`class`; mirror merge keeps `have` ATTRS but loses the source record

- Files: `crates/gorca-core/src/app_actor/fuse.rs:226-239` (`row_of` reads `rec.class` and
  `rec.dom_id` directly from the reply snapshot); `crates/gorca-core/src/app_actor.rs:830-831,1058-1060,1103-1106`
  (the FuseWriter is enqueued with the incoming reply snapshots, not the merged mirror
  snapshot); `crates/gorca-mirror/src/store/mod.rs:800-826,1071-1074` (`merge` keeps
  `old.have`'s `ATTRS` bit but deliberately does not copy attributes/source record; the new
  snapshot's `sem.rec` is kept); `crates/gorca-mirror/src/fill/prefetch.rs:94-99,1005-1010,562`
  (rename and sibling/ancestor refetches request LIGHT without ATTRS);
  `crates/gorca-connector-atspi/src/decode.rs:172-200` (a reply without ATTRS produces a
  `SrcRecord` with no `accessible-id`/class).
- Failure scenario: the focused row was fetched with `FOCUS_FIELDS` and has a
  `dom_id`/`class` (a watched row). A name change triggers the prefetch rename refetch with
  `LIGHT`; the reply's rec lacks attributes. `merge` leaves `have_attrs=true` on the mirror
  snapshot while its rec has `dom_id=None, class=None` (probe `merge_probe`:
  `before ... dom_id=Some("ticket-1") class=Some("ticket-row")`; `after partial LIGHT reply:
  have_attrs=true dom_id=None class=None`). The FuseWriter receives the reply snapshot and
  upserts a Row with `dom_id=None`/`class=None`; `watch_hits` stops matching and existing
  class/id watches are detached (or lose their live token). This also undermines the claim
  that a row keeps its accessible-id for the session.
- Suggested fix: preserve attribute-derived record fields across partial replies: in
  `merge`, when `ATTRS` is preserved from the old snapshot, carry the old record's attribute
  fields (or the old record) into the new snapshot; and/or in `FuseWriter::apply_one` if the
  snapshot's rec has no ATTRS-known fields, reuse the previous row's `class`/`dom_id`/attrs
  (subject to invalidation). Add a mirror test asserting `dom_id`/`class` survive a LIGHT
  partial reply and an app actor test asserting a T3 accessible-id watch still matches after
  a rename refresh.

## Should-fix (ranked)

### SF-1 (M1 residual). Pre-terminal rows still schedule T3 work before the first Terminal row fuses

- Files: `crates/gorca-core/src/app_actor.rs:1172-1191` (`Appeared` opens the scope with
  `has_terminal = self.fuse.has_terminal()`, which is false before any row);
  `crates/gorca-core/src/app_actor/fuse.rs:475,513,972-982`; `crates/gorca-core/src/plugin_port.rs:2075-2077`.
- Scenario: a terminal application's `Appeared` opens the T3 scope before any snapshot; a
  pre-terminal row matching a watch (window title, toolbar, menu) is delivered in an earlier
  step than the `Terminal` row -> a T3 job runs on it (probe D: `jobs=1 targets=[[0]]`). Once
  the Terminal row fuses, end_third_parties cancels further work (probe D' jobs remains 1;
  D'' no new job). This is the r1 "additional gap" and is documented as AP-3/SS-5-deferred,
  but the fix report does not mention that the initial open still runs T3 on pre-terminal
  rows. Consider delaying third-party activation for a terminal-looking application until the
  first tree scan, or at least document the residual explicitly and test it. (M1 primary
  bypass is fixed.)

### SF-2 (S4, G-21..G-25). Gates remain partial and several test names overclaim what is exercised

- G-21: `crates/gorca-connector-atspi/src/proc.rs:380-396` (`verified_evidence` never calls
  `desktop_attestation`); `desktop_attestation` is still `#[allow(dead_code)]` at `:401-403`;
  the new desktop tests (`:1054-1130`) exercise only the dead function. The connector test
  `g21_identity_matrix_rejects_spoofs_and_keeps_the_canonical_exe_path` covers `/proc/exe`
  spoofs/argv0/comm/cmdline, and `sysscope::g21_identity_evidence_matches_its_selector_forms`
  covers selector matching, but the desktop/interpreters cases are not integration-tested.
- G-22: `crates/gorca-daemon/tests/plugin_local.rs:961-996` uses two synthetic scope strings
  and only checks plugin metas; it is not a two-process fixture and never checks "never
  receives a row of the second peer" (no rows are fed).
- G-23: `crates/gorca-core/src/app_actor/fuse.rs:1575-1645` is one synthetic root-first
  batch; there is no browser/AT-SPI test, no two-peer `Boundary::Peer` test, and no
  multi-origin app-scope test. The existing document-actor origin tests
  (`doc_actor/fuse.rs:2302-2340`) pass, but they are not an application-scope browser test.
  Probe MF-1/MF-2 show the missing cases fail.
- G-24: `proc.rs:840-861` tests `flatpak_identity` on strings, not the synthetic `/proc` tree
  promised by the gate; `live_flatpak_proxy_probe` (`:863-876`) is `#[ignore]`, and no
  flatpak was available to run it.
- G-25: `plugin_port/tests.rs:2418-2451` inserts the Terminal row first and then runs 10k
  terminal-name/text upserts; zero jobs after terminal is trivially true, not the gate's
  10k text-change/s storm on a watched terminal-like node before/without the terminal latch.
  No keypress delta-P99 measurement and no O-3 warm property test were run; app rows have
  `Row.text = None` (documented in the guide/ADR), so AP-2 text-only is not exercised on
  native rows. G-17 (scale) is also still unmeasured, as the ADR acknowledges.
- Fix: rename/annotate tests to their real scope and either implement the missing fixtures
  (two-process GTK/fake-app, real AT-SPI accessible-id row, cross-process embed/portal dialog,
  storm + latency metric) or keep the ADR's 12g status explicitly open for these gates rather
  than "Done".

### SF-3 (S5). Desktop attestation is unwired, trusts `argv[0]`, and its matcher is unbounded/synchronous

- Files: `crates/gorca-connector-atspi/src/proc.rs:403-458` (dead code; synchronous
  `std::fs::symlink_metadata`/`read_to_string` in `trusted_root_dir`/`read_trusted_desktop`);
  `crates/gorca-connector-atspi/src/proc.rs:594-617` (`desktop_exec_matches` checks
  `argv.first() == Some(program)` and `is_trusted_system_path(program)`, but never compares
  the process's `/proc/<pid>/exe` or inode); `:620-640` (`exec_pattern_matches` recursively
  tries every split for `ExecPart::Many`, exponential with multiple `%U`/`%F` placeholders).
- Scenario (when wired): a process executes a user copy but sets `argv[0]` to a trusted
  program path (execve allows an arbitrary argv[0]); `desktop_exec_matches` accepts it because
  it only sees `argv` and checks the path exists in a root-owned tree. G-21's "spoofed argv0"
  case is therefore only rejected by the non-desktop `/proc/exe` path. A root-owned desktop
  entry with several `%U` placeholders can also make the recursive matcher blow up on a long
  attacker-supplied argv. The function is currently dead, so this is not a live 0.3.0
  vulnerability, but it must be fixed before wiring.
- Fix: pass the verified executable (`/proc/<pid>/exe` canonical path or pid+start) into the
  attestation and require `program` to be that file (and same device/inode); bound/memoize the
  placeholder matcher; run the filesystem checks off the async executor (identity helper /
  `spawn_blocking`) with a deadline.

### SF-4 (S2 follow-through). App-scope `[[input]]` policies are computed but never consumed by the app actor

- Files: `crates/gorca-daemon/src/plugins.rs:2690-2731` (`input_decls` turns pass-key/input
  declarations into `InputDecl`), `crates/gorca-core/src/plugin_port.rs:1090-1107,1851-1941`
  (bridge `policy_of`/`policy_nodes`/`take_policy_dirty`), but the only consumers are
  `crates/gorca-core/src/doc_actor/fuse.rs:577-581,1352,1378-1385`; no corresponding call
  exists in `app_actor.rs` or `app_actor/fuse.rs`. Also `end_third_parties`
  (`plugin_port.rs:2339-2400`) does not call `refresh_policy`/`refresh_policies_of` for nodes
  with third-party policies.
- Scenario: the S2 daemon test proves `declares_pass` now sees a T3 app plugin and the toggle
  writes `addon-keys-off`; but in an application scope the plugin's pass-key set was never
  attached to any node/mirror data, so the pass keys are not actually active before the
  toggle. This makes the safety toggle observe a plugin whose input policy is inert (and if
  the app actor later consumes policies, terminal end must retire them).
- Fix: either wire bridge policies into app-actor/mirror node data (and clear them in
  `end_third_parties`), or explicitly state app-scope `[[input]]` is not supported and make
  `declares_pass`/the guide consistent; add an app-actor test.

### SF-5 (M2 Peer). Peer boundary is only the connector's foreign-ref cut; no end-to-end Peer test

- Files: `crates/gorca-connector-atspi/src/fetch/items.rs:130-160,390-398`,
  `fetch/strategy.rs:540-555,637-648,684-712` (foreign bus refs dropped in children,
  siblings, ancestry; parent dropped), `fetch/mod.rs:168-184` (`resolve_ref` rejects
  other bus names), `fetch/mod.rs:75-78` (label only same bus),
  `fetch/caller.rs:288-305` (error-message target only same bus). No separate peer registry
  was added.
- Scenario: correctness relies on every future connector path using `resolve_ref`/same-bus
  checks; there is no app-scope test feeding a foreign parent/embed or a portal transient
  dialog, and g22 does not exercise rows. A regression in a new connector fetch path would
  silently cross `Boundary::Peer`.
- Fix: add a two-peer private-session/fake-app test (foreign parent/child refs, portal
  dialog transient) and a connector invariant test that every `NodeKey` from a reply
  resolves to the app's bus; keep the per-peer actor isolation test.

### SF-6 (performance). `sync_opaque` walks the whole document subtree on every step; reset passes stale boundary indices

- Files: `crates/gorca-core/src/app_actor/fuse.rs:529-561,1352` (`opaque_set` rebuilds a
  `FastSet` by DFS over every boundary subtree each `step`, whenever any boundary exists or
  the bridge has an opaque set; `set_opaque` compares sets but the DFS/allocation is per
  step); `fuse.rs:646-672` (`reset` calls `reopen_plugins` at `:651`/`:656` before clearing
  `document_boundaries` at `:671`, so `reopen_plugins` passes stale old-engine `NodeIdx`
  values to `bridge.set_opaque` until the next `sync_opaque`).
- Scenario: a browser with a 10k-node page and an app-scope plugin pays an O(subtree) DFS
  allocation per FuseWriter step; no benchmark covers it. After an engine reset, stale
  opaque indices can transiently mask wrong new nodes for third parties.
- Fix: update the opaque set incrementally on boundary add/remove and node parent/child
  changes, or cache it keyed by a structure revision; clear/rebuild boundaries before
  `reopen_plugins` in `reset` (or pass an empty set).

### SF-7 (test coverage). App-actor wiring for terminal/evidence and `ScopeInfo` is untested end to end

- Files: `crates/gorca-core/src/app_actor.rs:960-966,1179-1208` (`publish_terminal_evidence`
  sets only `true`; `Appeared` writes evidence/same_uid/has_terminal into `Directory`);
  `crates/gorca-core/src/commands/input_profile.rs:292-303,840-856`.
- Scenario: the core `the_toggle_scope_carries_the_third_party_application_evidence` test
  captures `ScopeSpec` from a manually populated directory; daemon `g28` accepts a manually
  set `has_terminal`. No test drives `AppActor` through `Appeared` + terminal row and asserts
  `Directory::app_has_terminal`/`app_evidence` and the next `ScopeInfo`/`declares_pass`
  scope, nor the reset/reopen case where `terminal_seen` must survive. A regression in
  `publish_terminal_evidence` or the `Appeared` wiring would pass all current tests.
- Fix: add an app-actor test with fake plugin service + `Directory` asserting publication
  after a terminal row and on reopen/reset.

## Verified fixed / verified correct

- **M1 terminal fail-closed (must-fix from r1): verified.** Gates in `PluginBridge`:
  `app_has_terminal` (`plugin_port.rs:891,940,943,995`) consulted by `upsert`/`touch`/
  `third_sees`/`mark_dirty`/`jobs_for`/`interactive`/`background`/`admit` (`:2817-2820`)/
  `admit_done` (`:2956-2970`, target filter to still-watched, opaque reads filter, effects/
  extensions opaque checks `:3050-3051,3158-3161`), `set_opaque` left branch
  (`:2219-2249`), `policy_for`/`input_matches`/`groups_for`/`refresh_vacts`; `end_third_parties`
  (`:2339-2400`) drops tokens/retracts facts, clears pending/inflight/watch/vact/group/extent
  claims and calls `ScopeRunner::cancel_third_parties`; daemon `ScopePlugin` marks third
  parties ended, cancels jobs, drops late replies (`plugins.rs:3010-3062,3094-3165`); scope
  latch `terminal_seen` -> `ScopeSpec.has_terminal` (`fuse.rs:475,513,564,980`), `Directory`
  and `ScopeInfo` wired (`app_actor.rs:960-966,1189-1208`, `directory.rs:300-355`,
  `input_profile.rs:174-176,292-303,840-856`). Probe output above (probe1/probe2/probe4) and
  `ap3_*`, `g25_*`, `a_terminal_node_ends_third_party_work...`, `g28_...` pass. `has_terminal`
  now propagates (probe2 opened with `has_terminal=true` and delivered only the first-party
  plugin; `fuse.rs:1714-1734` asserts `scope.has_terminal` at reopen).
- **S1 MV-9 fail-closed: fixed.** `package.rs:2556-2572` refuses a third-party
  `World::AppModule` when `scopes` is `None` with `MV-9`; `admin.rs:466-467` returns `None`
  for missing/unparsable system scopes; `admin.rs:686,719,898,994` and daemon
  `plugins.rs:1010`, `reload.rs:233` pass `scopes`; `mv9_check.rs:92-115` covers check+trust.
  Runtime reload uses `l.scopes`; missing data refuses the package. (Install path uses
  `inspect_dir_with` with `sys_scopes`, line 898.)
- **S2 toggle evidence: fixed at the `ScopeInfo` boundary.** `input_profile.rs:174-176,
  292-303,840-856` passes `plugin_evidence`, `plugin_same_uid`, `plugin_has_terminal` into
  `input_addon_declares`/`ScopeSpec`; core test `input_profile.rs:166-211` and daemon
  `s2_declares_pass_sees_a_third_party_application_plugin` (`plugin_local.rs:844-896`) pass.
  See SF-4 for the app-actor policy consumer gap.
- **S3 `--ext-dev`: fixed in user-facing docs/scaffold.** `docs/guide/writing-a-plugin.md:149-156`
  and `sdk.rs:455-460` use `gorca plugin build --install --trust` with temp XDG directories;
  no `--ext-dev` remains in guide/README/scaffold (ADR/design mentions remain by design).
- **S4 gate tests added (partial, see SF-2):** `mv9_check.rs`, `sysscope.rs:610`,
  `proc.rs:807-861,1054-1130`, `plugin_local.rs:786-1065`, `plugin_port/tests.rs:2307-2451`,
  `fuse.rs:1575-1740`, `residency.rs:224`, `commands/tests.rs:1752`. Multi-origin document
  actor tests `doc_actor/fuse.rs:2302-2358` pass.
- **S5 attestation hardening (dead code, see SF-3):** `parse_app_scope`/`valid_desktop_id`/
  `trusted_root_dir`/`read_trusted_desktop`/`parse_exec`/`desktop_exec_matches` require
  root-owned dirs/files, trusted absolute `argv[0]`, fixed script arguments in order, and
  refuse unknown field codes; `flatpak_identity` is tightened to exact
  `app-flatpak-<id>-<digits>.scope` (`proc.rs:180-190`); tests at `:1054,1113` pass.
- **S6 RS-1:** `residency.rs:12-70` `ActivationCounter` 24 h half-life, cap 1024, 0.5
  threshold; daemon `ActivationLedger` keyed by plugin id shared across reloads
  (`plugins.rs:530-550,1358,reload.rs:272`), counted only after T3 cap and actor start
  (`plugins.rs:1348-1359`); planner documented diagnostics-only (`residency.rs:5-6`); tests
  `rs1_activation_counter_decays_caps_and_orders` and `s6_rs1_counts_only_opened_entries_and_survives_a_reload`
  pass.
- **S7 startup notices:** `reader.rs:524-527,640-641`, `handlers.rs:1263-1269,1454-1456,
  1549-1595`; `on_plugin_notice` queues until `Loaded(Startup)`; `flush_startup_notices`
  drains after `StartupNotice` with loaded `report.*`; `startup_notices_done` prevents
  re-announcement; startup error path still sends `Loaded` (`config_task.rs:1399-1401`);
  `startup_addon_notices_wait_for_the_settings_snapshot` passes.
- **Nits:** N2 `tools/build-plugins.sh:47-48` unconditional stale `i18n` removal; N4
  `admin.rs:1166-1220` symlink-refusing `ensure_real_dir`/`out_dir`; N6 `v7.toml` comment.
  N1/N3/N5 remain as previously noted/accepted.

## Notes and residual gaps

- Unrelated pre-existing failure: `gorca-plugin-host` `watch::tests::it_reports_trust_changes_package_edits_and_new_packages`
  fails "timed out waiting for trust settle" (`watch.rs:391`, called at `:423`) both in the
  full run and alone; `watch.rs` is untouched by `98c6b270` and the test's `wait()` drains
  an already-sent settle then waits for a second one. Not caused by this commit; should be
  fixed separately (do not hide it as a pass).
- `g28_a_terminal_application_scope_keeps_third_party_plugins_off` takes 10.87 s alone
  (two 5 s `collect` loops with no ops) and was >60 s under parallel test load; it is
  timing-heavy, not a hang.
- Remaining gaps acknowledged by the ADR/report: desktop attestation not wired (and SF-3
  hardening issues); RS-1 startup adoption not wired; flatpak live probe ignored; G-25
  keypress delta-P99 not measured; G-17 scale not measured; Peer boundary relies on the
  connector's foreign-ref cut; G-21..G-25 tests are synthetic/partial (SF-2).
- Workspace clippy was not run in this re-review because of the disk/RAM limit; formatting
  and the targeted test suites above were run.
- Files touched by this review: only this report. Probe sources are under
  `/tmp/gorca-review-030-r2-probe` (read-only evidence, to be cleaned with the target dir).
