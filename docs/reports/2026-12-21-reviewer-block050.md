# Block 0.5.0 adversarial review — M19 AccessKit connector + Telegram Web fixes

- **Date:** 2026-12-21
- **Reviewer:** reviewer
- **Scope:** uncommitted working tree in `<repo>` (107 tracked files changed,
  +4405/−3186, plus untracked new crates/tests/docs) for release **0.5.0**:
  Block 0.5.0 (M19 second connector / AccessKit, ADR-0014) and the Telegram Web
  fixes in the same tree (`plugins/telegram-web`, `tests/web/telegram/rnd-fixture.json`,
  `gorca-plugin-host/tests/telegram_rules.rs`, core `vact.rs`, `plugin_port.rs`,
  `doc_actor/{translate,fuse}.rs`, `connector-atspi/fetch/locate.rs`, and the
  `Effect::Hide` fused existence patch).
- **Verdict: BLOCK — not release-ready for 0.5.0.**
  **5 must-fix** (4 code/safety, 1 release-evidence gate), **11 should-fix**, nits.
- No code was rewritten or committed. One cargo build/test chain at a time; no
  live-session access; all probes were standalone and read-only w.r.t. the repo.

---

## 1. Must-fix findings (ranked)

### M-1 — Secret text leaks through live-region announcements (X-1 / X-5 / X-6)

**Severity:** must-fix (privacy, security).
**Locations:**
- `crates/gorca-sem-accesskit/src/state.rs:1163-1199` (`announcement_of`)
- `crates/gorca-sem-accesskit/src/state.rs:1615-1621` (announcement push in `plan`)
- `crates/gorca-connector-accesskit/src/session.rs:970-975` (`emit_batch` pushes `NodeEvent::Announcement`)
- `crates/gorca-core/src/app_actor.rs:1378-1388` (forwards `BackgroundMsg::Announcement { app, text, politeness }`, dropping the node)
- `crates/gorca-core/src/present/notification.rs:245-278` (`on_announcement` speaks raw text; no secret check)

**Failure scenario:** an AccessKit producer marks a `password_input` (or any node that
is secret by role/property, inside an X-6 modal password subtree, or in an X-5 sensitive
app) with a live-region property (`live=polite`, `live=assertive`) and changes its
label/text. `announcement_of` does not consult the node's secret role/props or its
ancestors; it emits the raw label/text. The connector sends `NodeEvent::Announcement`,
the app actor turns it into `BackgroundMsg::Announcement` with only `{app, text,
politeness}`, and the presenter speaks the text verbatim. There is no node identity
left in the core to re-check `SemFlags::SECRET` / X-5 / X-6.

**Verified by probe** (`/var/tmp/gorca-review-probes/probe`, standalone crate against
the working tree):
```
u1 events: 2
LEAK announcement node=LocalId(2) text="SUPERSECRET-PW" politeness=Polite
password node role=password_input secret_view=true
```
The node at `LocalId(2)` has `is_secret_view == true` and still produced a `Polite`
announcement carrying `"SUPERSECRET-PW"`. This directly contradicts ADR-0014 §9
(X-1/X-5/X-6 fail-closed; M19-9 canary sweep) and the product privacy guarantee.

**Suggested fix:**
1. In `announcement_of`, refuse to emit an announcement when the target node is
   secret by contract role/property (`is_secret_view`), has a secret ancestor in the
   tree, or the app is X-5 sensitive / inside an X-6 modal password subtree; also
   verify the text does not come from a secret node's value.
2. Carry `node: Option<LocalId>` (or the semantic node key) in `NodeEvent::Announcement`
   and `BackgroundMsg::Announcement`, and re-check `SECRET`/sensitivity in the core
   before speaking (defense in depth; also covers AT-SPI announcements).
3. Add negative canary tests at both the normaliser (`announcement_of` on a password
   live region and a descendant of a modal password dialog) and the presenter (never
   speak announcement whose node is secret), and include them in the M19-9 sweep.

---

### M-2 — Unbounded memory, connection, frame, decode and multi-tree DoS

**Severity:** must-fix (availability / R3 never-block, ADR-0014 §4 limits and §4.6).

**Locations:**
- `crates/gorca-connector-accesskit/src/transport.rs:50,52,330,334-376`
  (`UNIX_FRAME_QUEUE = 64`; reader preallocates `vec![0u8; hdr.len]` and queues raw
  packet payloads; a 64 MiB frame occupies up to 64 MiB in the queue)
- `crates/gorca-connector-accesskit/src/connector.rs:139-163` (accept loop spawns an
  unbounded number of session tasks; no connection limit)
- `crates/gorca-connector-accesskit/src/protocol.rs:803-818` (`decode_update` parses
  the complete JSON into `Vec<WireNode>` before checking `max_update_nodes` and
  string/line caps)
- `crates/gorca-connector-accesskit/src/session.rs:39,334-368`
  (`MAX_PRE_HELLO_UPDATES = 64`; pre-Hello frames are decoded into `TreeUpdate`s and
  queued before Hello/limits are established)
- `crates/gorca-sem-accesskit/src/state.rs:424-429,1231-1245,560-607`
  (each new/unreferenced `TreeId` leaves a live tree; no global tree, node, text or
  memory cap; `remove_tree` is only called for explicit removal, not for old TreeIds)

**Failure scenarios:**
1. A same-uid malicious or buggy producer sends a single 64 MiB frame header plus
   payload; the Unix reader allocates 64 MiB immediately, and with the 64-slot queue
   can pin up to ~4 GiB of payload per session (independently of the session task's
   decode rate). A few connections multiply this without limit because the accept
   loop spawns sessions without a cap.
2. A pre-Hello or in-flight update with 300 000 nodes / 8.9 MB of JSON is fully
   decoded before any limit check. Probe measurement:
   ```
   payload bytes=8888931 nodes=300000 limit=200000
   decode_update ACCEPTED 300000 nodes in 294.349057ms (VmHWM: 200272 kB); now apply:
   apply result: Some(TooManyNodes { count: 300000, max: 200000 }) in 3.354µs (VmHWM: 200272 kB)
   ```
   The rejection happens only in `apply`, after ~294 ms of blocking decode and
   ~200 MiB RSS in the session task (which shares the tokio runtime with everything
   else in the daemon). A hostile producer can repeat this; per-app isolation only
   contains the session actor if the memory/decode budget is enforced.
3. Each new `TreeId` adds another tree forever. Probe:
   ```
   trees after 5 new TreeIds: 5 total nodes 5
   ```
   The contract limit is per tree (500 000 nodes, 16 MiB per text container), not
   global; a producer cycling TreeIds grows memory without bound. This also conflicts
   with V-11 (see S-4).

**Suggested fix:**
- Enforce hard per-session and global budgets before allocation/queueing: maximum
  frame count/bytes in the raw queue (drop/close rather than buffering 64×64 MiB),
  streaming or size-bounded decode that checks node counts and string lengths before
  materialising the full JSON (or cap JSON input size at the contract limit), and
  check counts/caps before building `Vec<WireNode>`.
- Cap concurrent sessions (and/or total buffered bytes across sessions); reject new
  connections with a counted refusal when over budget.
- Bound pre-Hello updates by bytes/nodes and do not decode pre-Hello updates at all
  until Hello/limits are known, or enforce the same limits immediately.
- Enforce total live trees/nodes/text bytes in `TreeState` (per app and global), and
  decide TreeId replacement consistently with V-11 (S-4). Count and expose every
  drop/refusal in diagnostics.

---

### M-3 — 2 ms tick budget does not cover decode/apply; incremental apply is O(tree)

**Severity:** must-fix (R3 never-block / C-2 / ADR-0014 §4.6 / M19-5).

**Locations:**
- `crates/gorca-connector-accesskit/src/session.rs:40-44,691-760`
  (`TICK_BUDGET = 2 ms` is checked only while collecting up to `MAX_BATCH_FRAMES = 64`
  inbound items; `while items.len() < MAX_BATCH_FRAMES && Instant::now() < tick_end`)
- `crates/gorca-connector-accesskit/src/session.rs:762-829` (`process_inbounds` /
  `apply_update` decode and apply the whole batch synchronously on the tokio task)
- `crates/gorca-connector-accesskit/src/session.rs:1004-1033` (drains 32 requests
  with O(tree) queries, no deadline/budget check)
- `crates/gorca-sem-accesskit/src/state.rs:1201-1495` (`plan` rebuilds `live_ids`,
  `parent_of`, reachability, cycle checks and sorts over the whole tree on every
  update; node limit is checked at line 1209 after decode)

**Failure scenario:** a producer sends a batch of updates (or one large incremental
update) on a 10 000–500 000-node tree. The session task collects frames until 2 ms,
then spends an unbounded time decoding + planning + committing synchronously; the
Unix reader has already drained frames out of the kernel, so kernel backpressure
does not apply. `plan` is O(tree) per update even when only ≤200 nodes changed,
whereas M19-5 requires p99 ≤ 2 ms for ≤200 changed nodes and R3/C-2 require the
connector event loop never to block. Request handling has the same issue: 32 tree
queries without yielding or a wall-clock check. The passing storm test exercises a
10-node tree at ~10 k updates/s (`sent=20000 rate=9997/s ... nodes_live=10`); it does
not exercise large trees, hostile decode, or the request lane. The probe 294 ms
decode above is already far beyond the 2 ms budget.

**Suggested fix:**
- Move JSON decode out of the session task (bounded worker) or stream-check and size-
  cap before decode (M-2), and apply work in slices with a real wall-clock budget
  across decode+apply+query.
- Make incremental `plan` proportional to changed nodes: maintain `live_ids`/
  `parent_of`/reachability incrementally rather than rebuilding the full tree each
  update; validate cycles on touched paths.
- Budget `handle_requests` similarly and test large-tree p99 with JSON decode included
  and excluded (M19-5), plus a hostile large-frame/CPU test.

---

### M-4 — Locate char-extents fallback hit test fails open (G-3)

**Severity:** must-fix (wrong-node click / safety, ADR-0028 G-3).
**Locations:**
- `crates/gorca-connector-atspi/src/fetch/locate.rs:200-331` (`locate_path`;
  showing read at 213-217, target rect at 218; line 282 returns early for non-target
  showing; line 300-301 hit-test condition)
- `crates/gorca-connector-atspi/src/fetch/locate.rs:333-421` (`choose_target_rect`;
  `showing == Some(false)` requires a Text rect, `showing == None` allows text
  fallback)
- `crates/gorca-connector-atspi/src/fetch/locate.rs:440-514` (`hit_test_ok`; line
  452 `let open = !strict;`; returns open/true on errors and missing top-level hits;
  `hit_accepts` 529-535)
- `crates/gorca-core/src/runtime.rs:3060` (`let strict = req.fallback;`, so normal
  vaction/pointer requests are non-strict)

**Failure scenario:** for a node whose state is not SHOWING (or unknown), the new
char-extents fallback derives a Text rectangle and permits a click. Because
`hit_test_ok` is called with `strict == false` for normal pointer/vaction steps,
`open = !strict` is true: if `accessible_at_point` fails, the parent lookup fails, or
the app returns no hit, the code accepts the click instead of refusing. A stale or
mismapped Text rectangle can therefore click the wrong node (or a secret/other
element) when the application cannot confirm the hit. Additionally, when `showing`
is `None`, line 300 skips the hit test entirely for non-strict device-less paths and
falls back to text rects. This violates ADR-0028 G-3 ("pointer target must pass
application hit test") and the brief's explicit requirement that the fallback must
not click the wrong node or leak secrets.

**Suggested fix:**
- Make the char-extents fallback fail-closed: require an application hit test that
  succeeds and covers the target node (no `open = !strict` acceptance on errors/None
  for fallback targets); if `showing` is unknown, either require a successful hit
  test or refuse.
- Never take the text fallback for `showing == Some(false)` without a verified app hit
  test; keep `strict` semantics for fallback paths and add tests for an app whose
  hit test errors/returns nothing and for a stale text rect, asserting no click.

---

### M-5 — Release acceptance evidence missing (M19-4..M19-12, N2, Telegram live)

**Severity:** must-fix (release gate; ADR-0014 §12 says the numbers are gates for 0.5d).
**Evidence:**
- `docs/reports/` has no perf or test-engineer report for Block 0.5.0. Only
  `2026-12-21-architect-block050.md` mentions M19. The only recorded measurement found
  is the ignored storm test run for 2 s in this review (see §5); there is no
  `bench/b1/quiet-host.sh` A/B, no labelled host/load/governor record.
- M19-4: acceptance tests cover counters/local query latency only; full C-1/C-2
  conformance p99/deadline numbers are not recorded.
- M19-5/M19-6: no update-apply p99, memory/RSS or 60 s churn measurements (and M-3
  predicts M19-5 fails by construction).
- M19-7: storm test is `#[ignore]`, uses a 10-node tree for 2 s; the 60 s,
  10 000 updates/s, p99 lag and other-app isolation criteria are not evidenced.
- M19-8: no fuzz target exists for the AccessKit decoder (`find` shows only
  `gorca-ext-host/tests/fuzz.rs` and `ext-vte/tests/fuzz.rs`); no 10 000 mutated
  frame/1 000 invalid tree run.
- M19-10: no disabled-mode A/B or process/thread check numbers.
- M19-12: no recorded golden `SrcRecord` / full mapping coverage evidence.
- N2 (`crates/gorca-testkit/tests/accesskit_n2.rs`, `tests/harness/accesskit/run_n2.sh`)
  skips unless `GORCA_PRIVATE_SESSION=1` and `/gorca-h.` paths; normal `cargo test`
  counts the skipped tests as passed. No run artifact exists for both `sources.prefer`
  values/orders.
- Telegram live verification (quote jump, menu items, selection toolbar, header
  profile) is explicitly "not completed" in
  `docs/reports/2026-12-21-web-engineer-telegram-web-rnd.md`; no live acceptance run.

**Suggested fix:** run and record the M19-4..M19-12 gates on a labelled host (keep
the results), add a fuzz/property target for contract decoding, run N2 in a private
session and save its presentation-log evidence, and complete the Telegram live
checklist before cutting 0.5.0.

---

## 2. Should-fix findings (ranked)

### S-1 — Preemption retires the old actor asynchronously; old actor can write stale directory/events

**Locations:** `crates/gorca-core/src/runtime.rs:900-930`; `crates/gorca-core/src/app_actor.rs:1206-1220`.
**Scenario:** on preemption the runtime cancels the old token, removes `mirrors`/`apps`,
sends `FocusLaneMsg::AppGone(old)`, and spawns the new actor without awaiting the old
actor's exit. Before the old actor observes cancellation, it can process an `AppInfo`
update and call `set_root`/`set_pid`/`set_app_name` on the directory, or emit
focus/events after `AppGone`, leaving an orphan directory entry or dead focus lane
state. Existing tests wait for settle and do not observe the race window.
**Fix:** await/join old actor shutdown (or gate directory/event writes on token
liveness and a retired flag), and assert no post-`AppGone` writes/emissions in a
preemption test.

### S-2 — Arbitration double ownership and non-policy preferences

**Locations:** `crates/gorca-connector-api/src/registry.rs:283-303` (unverified branch
inserts without consulting owners); `:307-352` (verified branch).
**Scenarios:**
- AT-SPI registers unverified (process unknown) under default `prefer=atspi`, then
  AccessKit registers verified for the same pid/start: the verified branch checks
  `owners`, which has no entry for the unverified AT-SPI registration, so both
  owners exist (potentially different scopes) → duplicate speech. The reverse with
  `prefer=accesskit` (AccessKit unverified + AT-SPI verified) behaves similarly.
- `policy_kind = matches!(Atspi | AccessKit)` and `is_preferred = !policy_kind ||
  kind == preferred_kind`: future Newton/Fake connectors are always preferred and can
  preempt a policy owner regardless of preference.
**Fix:** track unverified owners per scope/process evidence and enforce single
ownership; restrict preference policy to the real source kinds by explicit kind
matching, not "not policy = preferred". Add order-independence tests for mixed
verified/unverified identities.

### S-3 — X-10 web detection ignores TreeInfo toolkit

**Location:** `crates/gorca-connector-accesskit/src/identity.rs:163` (`web_engine`
derived only from `hello_toolkit`); `crates/gorca-sem-accesskit/src/state.rs:833-834`
(stores TreeInfo toolkit but does not update/check AppInfo); `snapshot.rs` updates
do not reconcile AppInfo.
**Scenario:** a producer sends Hello with `toolkit: gtk4` (or absent) and then an
update whose TreeInfo says `gecko`/`webkit`; `web_engine` stays empty, so a browser
web app can bypass the X-10 permissionless web-app refusal. ADR §5.1 says Hello and
TreeInfo claims feed `web_engine`.
**Fix:** validate/update `web_engine` on TreeInfo and reject or re-evaluate the
registration when a later claim implies a web engine; add a test for a mismatched
Hello/TreeInfo.

### S-4 — V-11 TreeId semantics contradict the ADR and leak trees

**Locations:** `crates/gorca-sem-accesskit/src/state.rs:1231-1245,560-607` (old
TreeId never removed on new TreeId); `crates/gorca-connector-accesskit/src/channel.rs:1153`
(test asserts multi-tree); ADR-0014 V-11 (~line 501) vs §6 (~line 578).
**Scenario:** a new TreeId leaves the old tree alive (probe: 5 TreeIds → 5 trees).
The ADR text in V-11 says the old tree is removed while §6 allows multiple trees.
Implementations and tests follow multi-tree, so the norm is contradictory and
unbounded (see M-2).
**Fix:** decide the contract (remove old tree vs bounded multi-tree), update ADR,
cap total trees/nodes, and align tests.

### S-5 — Hide/unhide token retraction across tokens; selector hides silently dropped

**Locations:** `crates/gorca-core/src/plugin_port.rs:3281-3293` (retract old token
facts if absent from the current token's `new_facts`, without checking other live
tokens of the same plugin); `:3313-3340` (explicit unhide scans all live tokens);
`crates/gorca-core/src/plugin_port.rs:3860-3920` (`PluginSources::apply` calls
`ivm.set_computed`/`retract_computed`, and `crates/gorca-fuse/src/ivm.rs:1806-1875`
stores one computed slot per `(node, plugin, group)`); `crates/gorca-daemon/src/plugins.rs:2063-2081`
(`hides_of` only maps `Target::Node`; `Target::Selector` is ignored).
**Scenario:** two live watch tokens of the same plugin both hide the same node; one
token re-derives without the hide → its old fact is retracted and the computed patch
is cleared even though the other token still asserts the hide, so a shared read node
becomes visible again. Conversely, a plugin that emits `facts.hide` for a selector
target has the effect silently dropped (comment acknowledges it is not resolved for
the W facts lane). No plugin currently calls hide; tests are unit-level only.
**Fix:** retract a hide only when no other live token of the plugin asserts it (or
key computed patches by token), and either resolve selector targets or report/count
the unsupported drop; add a multi-token and selector-hide test.

### S-6 — Unknown state names are dropped and not counted

**Locations:** `crates/gorca-connector-accesskit/src/protocol.rs:302-337`.
**Probe:** `states:["FOCUZED"]` yields `bits=0` and `stats.unknown_state_bits=0`, while
an unknown bit in a mask counts as 1. ADR §4.2 says unknown bits are ignored and
counted. A typo or new contract state silently loses semantics without a diagnostic.
**Fix:** count unknown state names (or reject them as invalid) and keep the unknown
bit counter consistent; add a test.

### S-7 — Telegram tests use an inline fixture; new manifest vactions untested end-to-end

**Locations:** `crates/gorca-plugin-host/tests/telegram_rules.rs:3` claims replay
over `tests/web/telegram/rnd-fixture.json` but constructs an inline `Fixture`; the
fixture file is not read anywhere (`grep` confirms) and is untracked.
`plugins/telegram-web/manifest.toml` adds 4 vactions (menu button pointer,
reply double-click, quote Invoke Host `"click"`, profile pointer); tests exercise
the guest facts and an audio vaction offer, but no test sends the manifest vactions
through `plugin_port` admission/daemon pointer resolution. Guest heuristics that need
live confirmation: `chat_info` wrapping a heading in a Button, `transcribe_button`
renaming an unnamed sibling primary button, hidden selection toolbar relying on
Gecko state changes, profile/quote actions.
**Fix:** load the real `rnd-fixture.json` in the test (or delete the claim/file),
add a manifest-vaction admission test through `plugin_port` (target joinability,
secret/synthetic exclusion), and complete live verification.

### S-8 — UnixSource parent permissions and bind→chmod race

**Location:** `crates/gorca-connector-accesskit/src/transport.rs:194-244`.
**Scenario:** if the runtime parent directory already exists with looser mode, it is
not tightened (0700 is only set when newly created); between `bind` and `chmod 0600`
the socket can briefly have default umask permissions. Same-uid peer credentials
limit impact, but the socket directory should be hardened.
**Fix:** verify/tighten the parent mode, set umask or use `OpenOptionsExt`/umask-
guarded bind before chmod, and refuse a pre-existing foreign-owned parent.

### S-9 — Handshake decode runs outside the panic guard

**Location:** `crates/gorca-connector-accesskit/src/session.rs:270-388` (decode at
343-368 outside `catch_unwind`), while V-12 says each frame is guarded; the join
handler catches the panic, but close accounting/metrics are skipped.
**Fix:** wrap the whole per-frame decode/handshake path in the same panic guard, and
count panics per session.

### S-10 — Diagnostics/counters minor inaccuracies

**Locations:** `crates/gorca-core/src/commands/handlers.rs:974-987` (explain log
connector inferred from `last_spoken_node`, defaults to AT-SPI when absent or
preempted); `crates/gorca-core/src/runtime.rs:974-1000` (`sources_deduped` counts
attempts rather than distinct dedupe decisions); `supervise_accesskit` retries
forever on a bad socket with warning logs.
**Fix:** report the actual source kind of the diagnostic entry when known, count
distinct decisions, and bound/back off supervision retries.

### S-11 — Testkit dev-dependency wording vs rule 14

**Locations:** `crates/gorca-testkit/Cargo.toml` adds `gorca-sem-accesskit`/`gorca-connector-accesskit` dev-deps; `xtask/src/deps.rs` checks production edges only; `crates/gorca-testkit/src/accesskit.rs` does not import them (only tests do).
**Assessment:** acceptable if rule 14 is explicitly production-only; document the
exception in the ADR/rule text so the intent is unambiguous.

---

## 3. Nits

- `tests/web/telegram/rnd-fixture.json` is untracked and unreferenced; either wire it
  into `telegram_rules.rs` or remove it before release.
- `docs/decisions.md` still records ADR-0014 as Proposed while the implementation is
  in the tree; update status when the ADR is accepted.
- `plugins/pins.txt` pin for `gorca.telegram-web` matches the package digest, while
  the built dist wasm sha differs by construction; note the digest algorithm in the
  plugin build docs.
- `gorca-connector-accesskit` debug logs contain only enum names/lengths (no text);
  verified no connector text logs, good.

---

## 4. ADR-0014 conformance checklist

| Area | Result | Notes |
|---|---|---|
| Framing/limits (V-1..V-12) | **Fail** | Decode-before-check (M-2), multi-tree/V-11 contradiction (S-4), unknown state names uncounted (S-6), handshake decode not panic-guarded (S-9); framing header/length/string caps basic tests pass. |
| Identity (same-uid, verified) | **Pass with gap** | `/proc` pid/start + SO_PEERCRED direct and helper paths present; X-10 TreeInfo gap (S-3); unverified mixed ownership (S-2). |
| Deadlines / non-blocking R3 | **Fail** | 2 ms only bounds frame collection; decode/apply/query unbounded synchronously (M-3). |
| Per-app isolation / storm bounds | **Partial** | Actor isolation exists; connection count/raw queue/decode/memory unbounded (M-2); storm only small-tree short run (M-5). |
| Scope arbitration / preemption | **Partial** | Deterministic table/preemption tests pass; unverified/ownership and non-policy preference gaps (S-2); old-actor race (S-1). |
| Web-app refusal (X-10) | **Partial** | Refusal implemented and tested for Hello toolkit; TreeInfo claim ignored (S-3); browser refused test passes. |
| Config schema 8→9, migration, comments | **Pass** | Stamp-only migration preserves comments/unknowns/defaults; 8→9 test and `sources_keys_load_validate_and_mark_restart` pass; safe mode disables AccessKit. |
| Privacy X-1/X-5/X-6 fail-closed | **Fail** | Live-region announcement leaks secret (M-1); role/state mapping itself maps password/secret/modal correctly. |
| No connector text logs | **Pass** | Only enum/length debug fields; no raw text in logs. |
| Core imports no connector types | **Pass** | xtask rules 1/2/3/14 clean; tests confirm isolation. |
| i18n PR-7/PR-11 | **Pass** | All Telegram message keys present in `en.msg`/`ru.msg` (package test passes). |
| Metrics/gates M19-1..M19-12 | **Fail** | M19-4..M19-12 evidence missing, no fuzz target, N2 skipped without artifact (M-5). |

---

## 5. Verification evidence

All commands were run from `<repo>` after `. ./env.sh`; one cargo build at a time.

- `cargo test -p gorca-connector-api --lib -p gorca-sem-accesskit --tests` — pass
  (engine/mapping/validate suites; exit 0).
- `cargo test -p gorca-connector-accesskit` — pass (7 lib + 13 channel + 6 unix).
- `cargo test -p gorca-core --lib plugin_port::` — 56 passed.
- `cargo test -p gorca-core --lib doc_actor::fuse::tests` — 30 passed.
- `cargo test -p gorca-core --lib doc_actor::translate::tests` — 41 passed, 1 ignored.
- `cargo test -p gorca-core --lib browse::tests::vaction_tests` — 27 passed.
- `cargo test -p gorca-daemon --test accesskit_wiring` — 1 passed.
- `cargo test -p gorca-testkit --test accesskit_acceptance` — 7 passed, 1 ignored.
- `GORCA_AK_STORM_SECS=2 cargo test -p gorca-testkit --test accesskit_acceptance storm -- --ignored --nocapture` — pass:
  `sent=20000 rate=9997/s elapsed=2.000519769s updates_applied=20001 invalid=0 protocol_errors=0 nodes_live=10 max_send=175.423µs events=905 focus_events=1 prop_mask_bits=903 panics=0` (10-node tree, 2 s; not the 60 s M19-7 gate).
- Standalone probe (`/var/tmp/gorca-review-probes/probe`, built with
  `CARGO_TARGET_DIR=<repo>/target`):
  - `LEAK announcement node=LocalId(2) text="SUPERSECRET-PW" politeness=Polite`,
    `password node role=password_input secret_view=true` (M-1).
  - `trees after 5 new TreeIds: 5 total nodes 5` (M-2/S-4).
  - `payload bytes=8888931 nodes=300000 limit=200000`,
    `decode_update ACCEPTED 300000 nodes in 294.349057ms (VmHWM: 200272 kB)`,
    `apply result: Some(TooManyNodes { count: 300000, max: 200000 }) in 3.354µs` (M-2).
  - `unknown state name bits=0 stats unknown_state_bits=0`; unknown mask bit counts 1 (S-6).
- Full workspace gate was reported in the task brief as 5288 passed/1 failed
  (`b1_ic` IC-23 stale `MissReply`, passed isolated); not rerun here.

---

## 6. Verified-good areas / non-findings

- **Effect::Hide / unhide semantics (single-token path):**
  `gorca-fuse/src/strata.rs:944-960` ORs the HIDDEN flags patch; `flags_sem.rs:113-115`
  combines `!visible || HIDDEN`; `translate.rs` hidden propagation, `fuse.rs`
  subtree/mirror/invalidation hooks (`403-436`, `1151-1178`, `1413-1437`, `1479-1485`)
  and `objnav.rs:57-63` `Unavailable` mapping are covered by tests; hidden nodes are
  excluded from navigation discovery. The multi-token retraction gap is S-5.
- **Telegram vaction joinability/safety:** `vact.rs:1692-1770` fallback requires
  attached/non-synthetic/local nodes with owner check; selector secret/synthetic
  exclusion (1825); `plugin_port.rs:1424-1515` joins and drops secret/opaque targets;
  `translate.rs:2529-2538` excludes secret/synthetic/no-local nodes; synthetic button
  ordering and parent-follow tests pass.
- **Select mapping:** `plugin_port.rs:3706-3714` maps Off=1/On=2 as intended.
- **Config/safe mode:** schema 9 keys Base/privacy/restart, socket path validation,
  migration 8→9 stamp-only, safe mode disables AccessKit, daemon wiring and docs
  reviewed; tests pass.
- **Mapping:** password role/props/secret flags, MODAL, live-region handling (except
  the secret leak) map as contract requires.
- **No non-test `unwrap()`/`expect` in the new AccessKit crates** (scan), identity
  `/proc` + helper consistent, no connector text logs, core has no AccessKit imports.

---

## 7. Open questions / unverified

- N2 private-session tests were not run here (they require
  `tools/private-session.sh` and `/gorca-h.` bus/socket paths); their pass/skip
  behavior under the normal gate needs an explicit artifact.
- Telegram live acceptance (real Telegram Web in Firefox/Chromium: quote jump, menu
  items, selection toolbar, profile header, transcribe button) remains unverified;
  the web-engineer report itself says "not completed".
- Whether `Effect::Hide` selector targets are required by any current plugin: the
  daemon currently ignores them; confirm the WIT contract expectation before release.
- Decision on V-11 (remove old tree vs bounded multi-tree) is an ADR change for the
  architect; M-2/S-4 are coupled to it.
- Full workspace gate under parallel load showed one stale `b1_ic` failure; passed
  isolated, treated as known flaky, but not re-tested in this review.

---

## 8. Re-check of the 5 must-fix findings — 2026-12-22

**Verdict: all 5 must-fix findings verified fixed; no residual must-fix blocker.**
Targeted re-review on the current tree (source files last modified 2026-12-22 00:08–00:09
local, before the 00:26–00:35 local gate run; no source file newer than the gate artifacts).
No code was changed or committed by the reviewer.

### M-1 — secret live-region announcements: **FIXED**

- `crates/gorca-sem-accesskit/src/state.rs:1358` (`announcement_of`) with
  `node_is_secret_target` (`:1318`) and `is_secret_local` (`:532`) withholds secret nodes,
  secret ancestors, modal-dialog subtrees containing a secret node; counts
  `announcements_withheld`.
- `crates/gorca-connector-accesskit/src/session.rs:1347` rechecks `is_secret_local`
  before forwarding `NodeEvent::Announcement` and counts withheld.
- Core defense in depth: `crates/gorca-core/src/app_actor.rs:569`
  (`announcement_withheld`) withholds before extension hooks (`ext_verdict`) and sends
  empty text + `withheld`; `crates/gorca-core/src/present/notification.rs:169` rechecks
  X-1/X-5/X-6/X-10/ancestry and replaces speech with only the braille withheld marker
  (`present/notification.rs:309-313`, `present/braille.rs:272`).
- `crates/gorca-core/src/doc_actor/live.rs:381` skips secret fields/subtrees and secret
  region roots.
- Tests present and passing: `sem-accesskit/tests/diff.rs:636`,
  `connector-accesskit/tests/channel.rs:1923`, core
  `present::notification::tests::a_secret_password_announcement_is_withheld_before_speech`
  plus X-5/X-6/X-10 tests, acceptance canary (`accesskit_acceptance.rs:815`).
- Non-blocking observation: a genuinely node-less announcement
  (`NodeEvent::Announcement { node: None }`) is withheld only for X-5 sensitive apps or
  private-window apps; both production connectors always supply `Some(node)`, so this
  is not a current leak, but a future connector should be required to name the node or
  be withheld unconditionally.

### M-2 — unbounded memory/connection/frame/decode/tree DoS: **FIXED**

- `crates/gorca-connector-accesskit/src/protocol.rs:824,1155-1157`: streaming
  `JsonPrecheck` checks frame length, top-level `nodes`/`removed` array counts, string
  cap, array cap and JSON depth before `serde_json` materialises anything.
- `crates/gorca-connector-accesskit/src/transport.rs:373,377,417`: raw Unix queue is 4
  slots; payload bytes are charged against a per-session `max_frame_bytes` semaphore
  before allocation/read, permits held until the session finishes with the decoded
  update. Large updates decode on `spawn_blocking`.
- `crates/gorca-connector-accesskit/src/session.rs:40-42`: pre-Hello updates are raw and
  capped (8 updates, 1 MiB raw, 4096 nodes) before decode.
- `crates/gorca-connector-accesskit/src/connector.rs:18`: hard 16-session cap
  (`sessions_refused` counted).
- `crates/gorca-sem-accesskit/src/state.rs:1449,1691,1885` (and fast path `:1449`):
  `max_trees`, `max_tree_nodes`, `max_total_nodes`, `max_total_text_bytes` enforced.
- Test `protocol::tests::json_precheck_rejects_node_bomb_before_materialising` passes
  (0.10 s); old probe's 300k-node/8.9 MB payload is rejected by precheck now.
- Non-blocking residual: the daemon-wide ceiling is now bounded but still
  16 sessions × per-session 64 MiB raw budget + per-app caps; a single shared budget
  would be a future hardening item.

### M-3 — tick budget / blocking apply / O(tree) incremental / requests: **FIXED**

- `crates/gorca-sem-accesskit/src/state.rs:601` (`apply_budgeted`) checks the wall-clock
  deadline after `plan` and aborts before `commit`; `:1407` adds a non-structural fast
  path proportional to changed nodes; `:1691` gates it.
- `crates/gorca-connector-accesskit/src/session.rs:50-51,1124` offloads large
  updates/trees to `spawn_blocking` with a 100 ms budget and awaits the join; frames are
  not read while an apply is offloaded (bounded queues/kernel backpressure).
- `crates/gorca-connector-accesskit/src/session.rs:1387` drains requests in ≤32 batches
  under a 2 ms deadline with `req.deadline` checks and `Busy` while applying; query
  loops use `QueryEnv::tick` (`query.rs:44,49`).
- Gate M19-5: incremental total p99 0.150 ms (apply p99 0.071 ms), full 20k total max
  31.4 ms (apply max 21.2 ms), release; M19-4 p99 0.0146 ms, all replies within
  deadline+5 ms.

### M-4 — locate char-extents fallback fail-open: **FIXED**

- `crates/gorca-connector-atspi/src/fetch/locate.rs:363` (`choose_target_rect`): any
  char-extents fallback (`!SHOWING`, unknown SHOWING, invalid component extents) sets
  `fallback: true`.
- `locate.rs:224`: `must_verify = strict || target.fallback`; `:279-283` refuses
  unverified/fallback targets unless the top-level is `ACTIVE`.
- `locate.rs:530,543`: `hit_test_ok` takes `verified = must_verify`; `open = !verified`,
  so fallback/strict targets fail closed on D-Bus errors, empty answers, parent-lookup
  errors and disagreements; runs in every engine when `must_verify`.
- Tests at `locate.rs:794+` (`a_fallback_hit_test_error_or_empty_answer_refuses_the_click`,
  `a_stale_text_rect_answering_another_node_or_a_container_is_refused`,
  `gecko_negative_component_extents_fall_back_to_char_zero_without_showing`) pass (16/16).

### M-5 — M19 acceptance evidence: **FIXED (AccessKit gates verified)**

- Artifacts exist under
  `docs/reports/2026-12-21-test-engineer-block050-results/gates-20261221T212646Z-Doj80a/`:
  `gates-result.json` shows M19-1..M19-12 all `pass`; N2 `n2_driver.log` runs 6/6 tests
  pass including 4 preference/order combos (20 moves, 20 utterances, 0 duplicates) and
  privacy canary/web refusal; evidence `n2/evidence/present-*.jsonl` present.
- Fuzz target `crates/gorca-testkit/tests/accesskit_fuzz.rs` runs 10 s/26.93M frames
  + 1000 invalid trees, 0 panics, 0 crashes, 1000/1000 rejected (`fuzz/fuzz-result.json`).
- `docs/reports/2026-12-22-perf-engineer-block050-m19-gates.md`: M19-10 interleaved A/B
  800 samples/arm, disabled p99 1.3364 ms, enabled 1.3757 ms, Δ+0.0393 ms ≤ 0.1 ms;
  process check disabled no socket/thread, identical thread inventory. Gate runner
  originally left M19-10 partial and `gates-result.runner-original.json` remains; the
  merge is documented in `post_processing` in `gates-result.json`. Conditions recorded
  (governor powersave, loadavg, memory pressure); `bench/b1/quiet-host.sh` absent from
  this checkout (noted in the report).
- Residual (owner-side, not an AccessKit code blocker): Telegram live verification is
  recorded `not_verified_owner_side` in `gates-result.json`; requires the owner's
  authenticated Telegram Web session.

### Re-check test commands run (all pass)

- `cargo test -p gorca-sem-accesskit --test diff secret_live_regions_are_withheld_fail_closed`
- `cargo test -p gorca-connector-accesskit --test channel secret_live_region_announcements_are_withheld_fail_closed`
- `cargo test -p gorca-connector-accesskit --lib protocol::tests::json_precheck_rejects_node_bomb_before_materialising`
- `cargo test -p gorca-core --lib present::notification::tests::a_secret_password_announcement_is_withheld_before_speech`
- `cargo test -p gorca-connector-atspi fetch::locate::tests` (16 passed)

Residual SF notes from the fix summary (S-8 bind→chmod race inside 0700 dir; S-9 handshake
decode panic guard) remain non-blocking and documented by the coordinator.
