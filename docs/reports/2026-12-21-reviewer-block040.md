# Block 0.4.0 review — Braille + Telegram Web fixes (uncommitted tree)

Date: 2026-12-21
Reviewer: reviewer (adversarial)
Scope: uncommitted working tree in `<repo>` against `docs/adr/0009-braille.md` (the spec),
the Telegram Web fixes in `doc_actor/`, `vact.rs`, `plugins/telegram-web`, `plugins/pins.txt`,
and the new crates/tests. `tools/release`, CI, `docs/release/*`, `docs/config-reference.md`,
`docs/user-guide/braille.md`, `docs/plan/checklists/braille.md` were ignored per brief.

## Verdict

**MUST-FIX (6 blocking findings).** The architecture matches ADR-0009 well and the pure crates,
helper process lifecycle, protocol bounds and secret handling are largely sound, but there are
six correctness/contract defects that must be fixed before acceptance, two of which break core
user-facing behaviour (modal modes and blank displays).

## Evidence run in this review

- Read ADR-0009 in full, the architect report, `docs/decisions.md` tail, and every changed or new
  file in the braille block (pure crate, helper, service/client/watchdog, core present/commands/
  input/daemon wiring, config/i18n/xtask, harness) plus the Telegram diffs.
- Verified BrlAPI/libbrlapi facts against extracted Debian headers in
  `/tmp/brl-adr-debs/x-brlapi/usr/include/` (range types 0..4, `RANGE_COMMAND=2`,
  `RANGE_KEY=3`, `BRLAPI_KEY_FLG_MOTION_ROUTE=0x0400`, `ERROR_LIBCERR=11`, parameter ids and
  `getParameter` length semantics, `DEVICE_ONLINE`/`DEVICE_CELL_SIZE` types,
  `brlapi__setExceptionHandler`). No finding.
- Ran targeted tests (`. ./env.sh && cargo test --offline -p gorca-braille -p gorca-braille-brlapi -p gorca-input-api --lib`):
  - `gorca-braille`: 84 passed, 0 failed
  - `gorca-braille-brlapi` (lib: service/watchdog): 10 passed, 0 failed
  - `gorca-input-api` (lane/keymap/input): 78 passed, 0 failed
- Verified the Telegram package pin with the built digest tool:
  `./target/debug/examples/pkg_digest plugins/dist/gorca.telegram-web` →
  `ad18408426323f9fbf77fe24df1df49628b14fc186a8af447c33de6b35049a08`, identical to
  `plugins/pins.txt:4`; `plugins/dist/gorca.telegram-web/manifest.toml` is byte-identical to
  `plugins/telegram-web/manifest.toml`.
- Not run: the private-brltty harness (`tests/harness/braille/run.sh`), full workspace gate and
  `xtask` rules. Findings below are from code inspection and the unit tests above; the harness
  facts cited are those recorded and measured in `tests/harness/braille/README.md`.

---

## Must-fix

### MF-1 — Second `InputLane` for braille reuses stale idle/stall state: modal modes abort immediately or at fixed wall-clock, and braille-lane stall safety never fires

Locations:
- `crates/gorca-daemon/src/wire.rs:181-226` (`wire_braille_input`; new lane at `:192`)
- `crates/gorca-daemon/src/lib.rs:984-1003` (braille lane wired before main input lane)
- `crates/gorca-input-api/src/lane.rs:123-160` (`last_key_at = now` at `:153`, `sent = 0` at
  `:155`), `:399-466` (`on_braille` never updates `last_key_at`), `:875-915`
  (`prune_acked`/`stall_reference`/`next_deadline`, idle at `:913`), `:921-952` (`tick`, idle
  abort at `:944-946`)
- `crates/gorca-daemon/src/input.rs:157-176` (`handle_alert`: safe grab + `ControlMsg::Mode`
  abort/exit)
- `crates/gorca-core/src/commands/keys.rs:27` (global cumulative `reader_ack`)

Failure scenario (both directions):
1. **Idle abort.** `wire_braille_input` constructs its own `InputLane` once at daemon start.
   `last_key_at` is set at construction and only updated by `on_key` (main keyboard lane events
   never reach this lane) and by `tick` when it fires. `next_deadline` in Chooser/Prompt uses
   `last_key_at + MODE_IDLE (300 s)`; in InputHelp `last_key_at + HELP_IDLE (60 s)`. The loop
   wakes every 250 ms in Focus; as soon as the mode becomes modal, `next_deadline` returns a past
   instant (if the daemon has been up ≥ 60 s / 300 s) and `tick` immediately returns
   `HelpIdle`/`ModeIdle`. `handle_alert` then sets `safe_focus_grab` and sends
   `ModeMsg::Abort`/`InputHelpExit`. Consequence: InputHelp (learn mode) opened after 60 s uptime
   closes within one wake (≤ 250 ms); Chooser/Prompt opened after 300 s uptime aborts within
   ≤ 250 ms; if opened earlier, it aborts at daemon-start + 60/300 s even while the user is
   actively typing or navigating. Also fires repeatedly every 60/300 s while the modal stays open.
2. **Missing stall abort.** `sent` starts at 0 per lane while `reader_ack` is a shared,
   monotonically increasing counter incremented by the Reader for every key intent (main lane
   included). `prune_acked(ack)` clears the braille queue whenever `ack >= self.sent`, and
   `stall_reference` returns `None` whenever `ack >= self.sent`. Almost immediately after
   startup `reader_ack > 0`, so braille key intents in a modal mode are treated as acknowledged
   on the next tick and `ModeStall`/`HelpStall` never fires; a wedged Reader is not backed out by
   the safety path when the last input was a display key.

Fix: do not create a second independent `InputLane`. Feed `BrailleInput` into the same lane
instance that handles keyboard events (single owner task, or feed via the same channel with a
message enum), so idle time, mode-entry time and the ack sequence are shared. If a second lane
must exist, it needs: `last_key_at` updated from the shared input-activity clock and reset when
the modal mode is entered (watch the committed view), and a per-lane send/ack sequence or a
shared queue, never the global `reader_ack`.

Test gap: no test drives `wire_braille_input`; lane tests construct a fresh lane and call
`on_key` before `tick`, so the stale-construction case is never exercised.

### MF-2 — A stuck BrlAPI connect/enterTty is undetectable; helper is never killed and the link stays Waiting forever

Locations:
- `crates/gorca-braille-brlapi/src/helper/server.rs:336-361` (`ClientMsg::Ping` → `Pong`
  handled on the IPC thread, `:360`)
- `crates/gorca-braille-brlapi/src/helper/brlapi.rs:915-940` (`watchdog.begin()` around
  `openConnection`; `watchdog.set_fd(fd)` only after the call returns, `:939`),
  `:612-623` (`watchdog_loop` calls `shutdown(fd)` only when `fd >= 0`), `:973-992`
  (`enterTtyMode` guarded the same way), `:1475-1518` (`BrlCommand::Open` runs on the single
  BrlAPI thread, so a blocked call blocks all later commands)
- `crates/gorca-braille-brlapi/src/watchdog.rs:84-86,100-103,143-166` and
  `crates/gorca-braille-brlapi/src/service.rs:504-515` (client `Shown` deadline only arms when
  Ready and a Show is sent; Pong is only a liveness check of the IPC thread)
- `crates/gorca-braille/src/state.rs:381-455` and `server.rs:302-313,908-937`: the 250 ms
  `Connecting` deadline only dispatches `Failed`/`OpenConnection` again; the new `Open` is queued
  behind the blocked call.

Failure scenario: `brlapi__openConnection` blocks (hung brltty, auth/polkit prompt, stalled Unix
socket) or `enterTtyMode` blocks. Hello succeeded; the IPC thread keeps answering Ping with Pong
within 1 s, so the client Pong deadline never fires; link is `Connecting`/`Waiting`, so no Show
is sent and the `Shown` deadline never arms; the internal watchdog cannot call `shutdown(fd)`
because the fd is unknown until `openConnection` returns. The link stays Waiting forever, no
`helper_stall` counter, no restart, violating ADR §8.2, §13 ("BrlAPI write/connect stuck |
Pong/Shown/Hello deadline | client kills helper; restart + backoff; reconnect <= 2 s") and B-6.

Fix: enforce the connect deadline in the client (`Watchdog` arms a deadline when
`LinkWire::Connecting` is received/opened and kills the helper if not Ready within the
connect+AUTH budget, e.g. 500 ms–1 s), and/or route the liveness ping through the BrlAPI thread
so Pong proves that thread is responsive. The helper-side `shutdown(fd)` cannot cover the pre-fd
window; kill is the only backstop there.

Test gap: harness has no scenario where the BrlAPI server accepts and hangs during handshake;
`helper_kill` covers SIGKILL/SIGSTOP of the helper, not a stuck helper-side call.

### MF-3 — Display stays blank (or shows stale content) when the link becomes Ready without `last` or after focus changed

Locations:
- `crates/gorca-core/src/present/braille.rs:387-398` (`on_braille_msg(State)`: only re-emits
  `self.braille.last` when `Some`, never calls `braille_represent`)
- `crates/gorca-core/src/present/braille.rs:312-335` (`braille_on_settings`: returns when link
  not Ready; clears `last` when disabled, `:326-329`), `:338-384` (`braille_represent` exists but
  is only called from settings and route handling)
- Ready gates: `present/braille.rs:101-105,156,182,234,259,285`; `flow.rs` builds braille only
  when `braille_ready()`
- `crates/gorca-braille-brlapi/src/service.rs:650-674` (service re-sends its stored
  `last_presentation` only if it ever received one)

Failure scenarios:
1. **Late display / first Ready.** Focus/change/text events arrive while the helper is still
   starting or brltty is not yet running (very common: gorca starts before brltty or brltty is
   started later). All presentation builders return early and `last` stays `None`. When the link
   goes Ready, the State handler sees no `last` and does nothing; the service has no stored
   presentation. The display remains blank until the next focus/change/text event. ADR §6.1
   ("`Ready` triggers a re-presentation of the last presentation, so a late display or reconnect
   shows content") and §13 ("display appears when brltty starts") require content immediately.
2. **Disable then enable.** `braille_on_settings` with `enabled=false` clears `last` (`:327`).
   Re-enabling goes Waiting→Ready with `last == None`; again everything stays blank until an
   event.
3. **Reconnect after state change.** While Lost/Waiting the user moves focus, opens review or a
   prompt; those presentations are skipped and `last` is the pre-loss presentation. On Ready the
   Reader re-emits that stale `last` with a fresh id, so the display shows old content instead of
   the current focus/review/prompt.

Fix: in the Ready transition call `braille_represent(fx)` (it already dispatches Focus, Review,
Browse, Chooser, Prompt and rebuilds from current state) rather than (or in addition to)
re-emitting `last`; it must run even when `last` is `None` and for a settings enable transition.
The service's `last_presentation` resend can remain as a pre-reader-draw bridge.

Test gap: braille tests construct `BrailleRecord` with `link: Ready` from the start
(`browse/tests.rs:710-735`, `review/tests.rs:4445-4465`), so the Waiting→Ready path with no
prior presentation and the stale-last path are untested.

### MF-4 — Review-line braille cursor is computed with the wrong formula for multi-zone lines (screen and document models)

Locations:
- Screen: `crates/gorca-core/src/present/braille.rs:1168-1178` (`flat_cursor_scalar`) adds
  `1` total when `p.zone != 0` (`.saturating_add(u32::from(p.zone != 0))`), but `LineModel`
  zones are joined by one space per boundary (`review/model.rs:141-153,311-329`,
  `zone_at` advances `cur = end + 1` per zone).
- Document: `crates/gorca-core/src/present/braille.rs:1547-1549` (`flat_cursor_scalar_doc`)
  returns `p.offset`, which is zone-relative (`review/document.rs:341-362` `zone_at`, `:693-707`
  `zone_pos` clamps to zone length), while the displayed region text is the whole joined line
  (`:797-799`, `line_data(p.line).text`).
- Used at `present/braille.rs:789-790,799,803`.
- Correct existing helpers: `review/flat.rs:451-463` (`column_of`: `+1` per preceding zone) and
  `review/document.rs:786-800` (`doc_column_of`, same). Braille duplicated the logic instead of
  reusing it.

Failure scenario: a line with ≥2 zones (common in documents/browser: heading text + role/label
zones). Screen model: cursor reported at `len0 + 1 + offset` for zone 1 is correct only for
zone 1; for zone 2+ the result is short by `zone - 1` cells (all previous zones counted, only
one separator). Document model: a cursor at zone k ≥ 1 offset o yields offset `o`, so the
cursor dot lands in zone 0 (or earlier), not at the position under the review cursor; routing
with a routing key in Document review (`route_review` doc branch `:1427-1444` sets the correct
`FlatPos`, then `braille_review_current` re-brailles with the wrong cursor) makes the cursor
jump away from the cell just pressed. ADR §6.2 requires the cursor from the review position.

Fix: delete `flat_cursor_scalar_doc`/`flat_cursor_scalar` and call a shared column helper
(export `doc_column_of`/`column_of`, or use `review::marks::line_column` where it applies).
Add tests with 3-zone lines for both models.

### MF-5 — `braille.computer_braille = "never"` is a no-op: terminals, editable fields, text lines and the prompt still use computer braille

Locations:
- `crates/gorca-braille/src/tables.rs:335-344` (`resolve`: `StyleHint::Computer => true`
  unconditionally, before consulting `self.computer`), test at `:555-561` explicitly asserts
  "Explicit style hints still override the policy" (encodes the violation).
- Core emits only `StyleHint::Auto` and `StyleHint::Computer`, never `Literary`:
  `crates/gorca-core/src/present/braille.rs:462-476` (`braille_style_for`: Terminal role or
  EDITABLE → Computer), `:592` (text/caret line always Computer), `:1118` (prompt buffer
  Computer).
- ADR §5.1 lines 530-536: "`computer_braille = "always"` forces Computer except on 6-dot
  fallback; `"never"` forces Literary everywhere (contracted if the configured table is
  contracted)"; §9.1 line 1058.

Failure scenario: user sets `braille.computer_braille = "never"` (e.g., wants contracted/literary
braille in terminal and text fields). Core keeps sending `StyleHint::Computer`, `resolve`
returns `en-us-comp8.ctb`/`ru.ctb` regardless. Because the helper always translates with
`SourceKind::Prose` (`helper/translate.rs:362-367`) and core never sends `Literary`, `"never"`
produces exactly the same tables as `"auto"` for every core output: the setting has zero
observable effect.

Fix: in `resolve`, when `self.computer == ComputerBraille::Never` treat every request as
Literary (including `StyleHint::Computer`), or make the core style hint depend on the setting
and reserve `StyleHint::Computer` for policy-independent content (e.g., explicit user choice).
Update the test to assert `"never"` yields `en-us-g1.ctb` for `StyleHint::Computer`.

### MF-6 — `extended_keys = true` accepts `RESTARTBRL`; brltty defers its driver restart on unplug by 2.5–2.8 s, exceeding B-6/B-3

Locations:
- `crates/gorca-braille-brlapi/src/helper/brlapi.rs:1076-1089` (`apply_keys`: extended uses
  `RANGE_ALL` / accept-all, which accepts `RESTARTBRL = 0x2000004a`)
- Measured platform fact: `tests/harness/braille/README.md:134-139` ("if a BrlAPI client
  accepts `RESTARTBRL` ... brltty defers restarting its braille driver on display unplug until
  that client disconnects (measured 2.5–2.8 s) ... The helper should ignore `RESTARTBRL` even
  with `extended_keys=true`.")
- ADR §8.5/B-6: reconnect completes within 2 s; §8.3 extended keys contract.

Failure scenario: user enables `braille.extended_keys` (needed for `brl:*` bindings to fn1–fn12,
pref_menu, info, help). On display unplug or brltty restart, brltty waits for this client (which
holds RESTARTBRL) before re-listening; reconnection takes ≥2.5 s, failing the 2 s B-3 target
(and the harness fact is already documented, so this was known). Fix in the helper: do not
accept `RESTARTBRL`. If a follow-up `ignoreKeys` after `acceptAllKeys` is verified on brltty
6.7, use it; otherwise build the extended accept set explicitly (basic commands, routing
blocks, function-key syms, pref_menu/info/help) instead of `RANGE_ALL`. Add a harness scenario
for unplug/replug with `extended_keys = true`.

---

## Should-fix

### SF-1 — Reader mode is not carried in the protocol: status-cell mode glyph is wrong for Notice/withheld and PassThrough/InputHelp are unreachable

- `crates/gorca-braille-brlapi/src/helper/server.rs:995-1014`: `mode_for_kind` maps
  Focus/Change/Info/Notice → `BrailleMode::Focus`, and `layout_policy` passes only that;
  `BraillePresentation`/`Show` on the wire have no Reader mode (`proto.rs:330-422,634-758`).
- ADR §4.5 lines 482-484: left status cell shows the Reader's current mode; "For a Notice flash
  or withheld presentation the mode glyph remains the Reader's current mode passed in the
  layout policy"; PassThrough `t` and InputHelp `h` are specified.
- Scenario: status cells on; notice/withheld during Review/Chooser/Prompt shows `f` not `r`/`c`/`p`;
  in PassThrough or InputHelp mode the glyph is `f` (`t`/`h` can never be produced).
- Fix: add the Reader's `BrailleMode` to `BraillePresentation` (or the Show message, append-only
  protocol field) and use it for `LayoutPolicy.mode`; keep `mode_for_kind` as fallback.

### SF-2 — Reader gates on a cached `BrailleLink` fed by droppable messages instead of one atomic `out.link()` load

- `crates/gorca-core/src/present/braille.rs:95-105` (`braille_ready` reads `self.braille.link`,
  updated only at `:89` and on `BrailleMsg::State` `:389-391`);
- `crates/gorca-daemon/src/wire.rs:143-148` (`DaemonBrailleSink::link` uses `try_send` on the
  64-slot Reader channel; a full channel drops the State and only increments `msg_dropped`);
- ADR §6.1 lines 604-605 ("Cheap atomic snapshot, one load on the Reader path") and B-10.
- Scenario: `State(Ready)` is dropped because the Reader channel is full (e.g., burst of
  notices). The service is Ready and stores Shows, but the Reader believes `Waiting` and builds
  no presentations; there is no resync path, so braille stays dead until the next link
  transition (which may never come). Similarly a missed `Lost` leaves the Reader emitting
  presentations to a non-ready service.
- Fix: have `braille_ready`/presentation gates call `out.link().is_ready()` (ArcSwap load, one
  atomic read); keep the cached link only for Debug/notices. Also handle `Ready` via MF-3 fix.

### SF-3 — Helper-internal channels are unbounded (hostile/flood input can grow helper RSS)

- `crates/gorca-braille-brlapi/src/helper/server.rs:127` (`std::sync::mpsc::channel()`), stdin
  reader `:175-205` sends decoded `ClientMsg` (up to 1 MiB frame each) with no bound;
- `crates/gorca-braille-brlapi/src/helper/brlapi.rs:737` (`channel()` for `BrlCommand`;
  writes are coalesced only inside the thread's `pending` slot, the queue itself is unbounded);
  `:1160-1215` `drain_keys` sends unbounded `BrlEvent`s;
- `server.rs:208-221` `emit` does blocking `write_all`/`flush` on stdout: if the client stops
  reading, the server blocks and the stdin channel grows without bound.
- ADR B-11 / §6.5 (bounded queues, never unbounded memory).
- Fix: use `sync_channel` with a small bound for stdin→server and server→BrlAPI commands; a full
  channel makes the client's 100 ms `send_msg` timeout fail and restart the helper (bounded
  behaviour); coalesce `Write` in the server before enqueueing; treat stdout write failure/block
  with the client's kill deadline already in place.

### SF-4 — Required counters are computed and then discarded; several drop paths have no counter at all

- `TranslateStats` (`present_truncated`, `map_invalid`, `table_dots_fallback`,
  `long_word_split`, `translate_bad_output`, `dots_overflow`) are produced by
  `translate_presentation` (`gorca-braille/src/translate.rs:382-447`), sent in
  `TranslatedPresentation.stats`, and ignored by the helper (`helper/server.rs:806-850`;
  `helper/translate.rs:442-460` sets defaults for the empty case); no log line or status
  exposes them (ADR §4.2, §5.2, §9.2 "runtime status/counters are logged").
- Core `BrailleState` counters (`route_stale`, `route_denied`, `shows`, `shows_withheld`,
  `notices_spoken`, `present/braille.rs:41-45`) are never read or logged.
- Helper drops `RouteLine` (`server.rs:773`) and `IgnoredFlags`/`Unknown` keys
  (`brlapi.rs:1193-1197`) with no counter (ADR §8.3 `key_flags_ignored`, Q-B10 for ROUTE_LINE).
- Fix: log/count at the point of increment in the helper (one `tracing`/stderr line or a periodic
  summary; helper has no tracing, add a small counter log on exit/notice) and expose core
  counters through `ReaderCounters`/debug status; increment helper counters for every drop.

### SF-5 — `render_braille` drops extension message content and has no `route_map_mismatch` counter

- `crates/gorca-present/src/braille.rs:86-102`: `Content::Ext(_) => return None`; speech
  resolves extension messages via `RenderOpts::ext` (`render.rs:99-102`). `BrailleRenderCtx`
  (`:23-37`) carries no `ExtCatalogs`.
- ADR §6.3 / B-2: one source; at `verbosity = full` words equal speech.
- Scenario: a PresIr field whose content is an extension catalog reference (`Content::Ext`,
  produced by extensions per `present-ir` docs) is silently omitted from braille while spoken.
- Also `:143-150`: a TEXT/VALUE field whose `span` length differs from the rendered text length
  gets no route and no counter (`route_map_mismatch` is required by ADR §6.3); the cursor then
  disappears for that field.
- Fix: add the extension catalog snapshot to `BrailleRenderCtx` and resolve `Content::Ext`
  exactly like `render.rs::text_of`; increment `route_map_mismatch` when `len != span.len()` and
  decide the fallback (prefix route or explicit mismatch count).

### SF-6 — Routing hits dropped in the helper never reach the core counters

- `crates/gorca-braille-brlapi/src/helper/server.rs:751-773`: routes are silently ignored
  during flash, with no current frame, no matching shown frame, mismatched frame id, or
  `CellRoute::None`; no `HelperMsg`/counter is produced.
- Core `route_stale`/`route_denied` (`present/braille.rs:1188-1200`) only increments for events
  that actually arrive.
- ADR §6.4/§13 line 1319: "Routing on stale/secret/status cell ... ignored with counter".
- Fix: count each of these helper-side paths and either include counters in a helper notice/log
  or emit the denied/stale route to the core (which already counts it). A route against
  `CellRoute::None` on a row/status cell should still be counted as denied.

### SF-7 — Client watchdog busy-spins while a Pong is outstanding

- `crates/gorca-braille-brlapi/src/watchdog.rs:100-103` (`on_ping_sent` sets
  `ping_at = now + 500 ms` and `pong_due = now + 1 s`), `:129-145` (`next_deadline` includes
  `ping_at` unconditionally);
- `crates/gorca-braille-brlapi/src/service.rs:417-424` (returns `Some(now)` when `ping_due`),
  `:440-476` (`on_timer` cannot send a new ping while `pong_due` is `Some`, and
  `next_timer` keeps returning the stale past `ping_at`).
- Scenario: helper Pong takes > 500 ms or is lost. From t+500 ms to t+1 s the driver's
  `sleep_until` returns immediately every iteration; `on_timer` does nothing but `next_timer`
  again returns the past ping instant — a hot loop for up to 500 ms on a runtime worker.
- Fix: `next_deadline` should ignore `ping_at` while `pong_due.is_some()` (or advance
  `ping_at` when the deadline is missed); `next_timer` should only force `now` when
  `ping_due(now)` is true.

### SF-8 — Mailbox eviction can discard a queued `Configure` (including `enabled=false`)

- `crates/gorca-braille-brlapi/src/service.rs:138-156` (`push_show`), `:159-188`
  (`push_configure`), `:190-217` (`push_control`): on a full queue, if there is no queued
  `Show`, `st.queue.pop_front()` evicts whatever is oldest — which can be the single queued
  `Configure` (e.g., after a burst of pan/refresh controls, or Configure followed by controls).
- Scenario: user turns braille off (or changes table) while the driver is busy and the mailbox
  is full of controls; the `Configure(enabled=false)` is popped and counted as
  `controls_dropped`; helper stays running/old table indefinitely because the Reader sends
  Configure only on settings changes.
- Fix: reserve one coalesced `Configure` slot that is never evicted (latest wins); evict a
  `Control` or an older `Show` instead. `push_show/push_control` should never `pop_front` a
  `Configure`.

### SF-9 — `braille_represent` shows the tracked text line even outside text modes (or with a stale tracked object)

- `crates/gorca-core/src/present/braille.rs:359-383`: `Mode::Focus | PassThrough | InputHelp`
  fall through and `:383` calls `self.braille_text_line(fx)` unconditionally; compare
  `text/mod.rs:443-445` (`text_active` = Focus/PassThrough only) and `:565-567` (guard used by
  the text update path).
- Scenario: on Ready/settings re-presentation while in InputHelp (or with a tracked object not
  belonging to the current focus), the last tracked line is emitted after the focus IR and
  overwrites it with stale content.
- Fix: guard with `if self.text_active() && self.text.caret.tracked().is_some()` and check the
  tracked node matches the current focus where appropriate.

### SF-10 — `active_braille_chords` does not apply context/global shadowing or driver layers

- `crates/gorca-input-api/src/keymap.rs:307-341`: iterates `[specific, global]` and merges
  user/preset per table with a fresh `HashSet`, so a tombstone in a specific table does not
  hide a global binding in the command list (unlike lookup and unlike `active_chords`
  `:374-409`); driver layer entries are omitted entirely.
- ADR §10.4: the commands chooser shows braille bindings; showing an unreachable global chord
  (hidden by a Browse/Chooser tombstone) or omitting driver chords is misleading.
- Fix: apply the same "specific table hides global" rule per layer and include driver tables
  (or document that the list is general-only); add a test with a tombstone + global chord.

### SF-11 — Telegram: vact re-resolution covers ancestors of touched nodes, but not ancestors of a list parent whose list changed with no touched member

- `crates/gorca-core/src/doc_actor/translate.rs:926-931` (`vact_list_parents` collects
  `c.lists.keys()`), `:1148-1171`: `extra` gets `vact_list_parents` and
  `ancestor_srcs` is run only on the original `vact_cands` (upserts, list members, changed).
  For a batch where a parent's child list becomes empty (or is replaced with no new/removed
  ids), the parent itself is re-resolved but its ancestors up to the ADR-0028 depth are not,
  so an ancestor host whose `Sub` target lived under that parent keeps stale virtual actions.
- Added test (`:4785-4858`) covers only the descendant-arrives-later direction; no test for
  removal, empty list, or the depth-8 boundary.
- Fix: compute `ancestor_srcs` for `vact_list_parents` and `removed_vact_ancestors` too (or
  iterate `extra` after building it, before filtering by vacts), and add tests for removal and
  empty-list replacement.

### SF-12 — Withheld notices bypass the `braille.flash` gate and persist

- `crates/gorca-core/src/present/braille.rs:278-295`: when `withheld` is true the function
  calls `braille_show_withheld(PresentKind::Notice, ...)` before the `braille_notice_ir` flash
  gate (`:293-295`); `braille_show_withheld` sets `flash = false`.
- Scenario: `braille.flash = false`; a sensitive notification arrives; the current reading
  position is replaced by the "hidden" marker (not a flash) and stays until the next event.
- Fix: decide the intended policy (fail-closed marker even with flash off vs respect flash) and
  if the marker is shown, make it a flash or check the gate first; ADR §6.2 says notices are
  shown only if `braille.flash`.

---

## Nits / minor

- `crates/gorca-config/src/patch.rs:505` accepts any string for `braille.table`; invalid syntax
  is accepted by `gorca ctl set`/settings and only diagnosed on next load. Validate with
  `TableOverride::parse` (allow `"auto"`), as `parse_value` does.
- `crates/gorca-braille/src/present.rs:623-683`: when truncation drops regions, `cursor` and
  `selection` referencing dropped regions are left in place (downstream `get` returns None, so
  safe), and the dropped-region count is `scalars.max(1)` plus another `+1` at `:679`
  (double counts); tidy counter/clear anchors.
- `crates/gorca-present/src/braille.rs:170`: `caret < end` means a caret at the end of a
  TEXT/VALUE field yields no cursor anchor; ADR §4.4 says an anchor at `src_len` maps to the
  last cell. Clamp caret == end to `offset = len`.
- `crates/gorca-core/src/present/braille.rs:867-898`: when the browse line text is empty and
  the presentation falls back to `items` text, the route still maps to `line_start` in the
  document, which does not correspond to the joined item text; consider no route for the
  fallback text.
- `crates/gorca-braille-brlapi/src/helper/brlapi.rs:997`: `self.apply_keys()` return value is
  ignored in `enter_tty_and_apply`; a failed accept/ignore leaves the link Ready with unknown
  key filtering. Log/count or fail.
- `crates/gorca-braille-brlapi/src/helper/server.rs:46,231-252`: `HELLO_LIB_WAIT = 250 ms`
  versus the client's 300 ms Hello deadline leaves only 50 ms for process startup + dlopen under
  load; a slow machine can trigger a spurious `helper_stall` and restart loop. Lower the wait
  (e.g., 150 ms) or raise the documented budget.
- `crates/gorca-core/src/runtime.rs:218-223`: `with_braille` silently does nothing when
  `Arc::get_mut` fails; log/assert so wiring order mistakes are visible.
- `crates/gorca-input-api/src/keymap.rs:219-239`: modal modes consult only the driver's own
  context table, not driver-global (ADR §10.3 step 2 lists driver global); currently ambiguous
  vs ADR-0034 modal rules — decide and document/test.

---

## Telegram Web fixes — verified

- `crates/gorca-core/src/doc_actor/mod.rs:765-776`: `join_del` is applied before `join_add`;
  test `a_key_reissued_to_a_new_node_in_the_same_batch_names_the_new_node`
  (`doc_actor/tests.rs:376-401`) proves the new node wins. Correct.
- `crates/gorca-core/src/doc_actor/translate.rs:60-71,1150-1171,1543-1554`: ancestor vact
  re-resolution and `sync_children` detached-subtree reuse rule match the intended fix; see
  SF-11 for the remaining narrow gap/test coverage.
- `crates/gorca-core/src/vact.rs:277-296,966-980`: `native_target` check via `activation_target`
  + `natively_activatable_view` correctly prevents a host primary action from stealing Enter
  inside a native control; tests added in `browse/tests/vaction_tests.rs:1412-1462` cover both
  directions (button image vs message text). `KeyClass::BrailleRoute(_)` handling in the vact
  key path (`:825-831`) is consistent.
- `plugins/telegram-web/manifest.toml:161` (`show = "button"`): parsed by
  `gorca-plugin-host/src/package.rs:1842-1846`; synthetic button placement appends after host
  content (`doc_actor/translate.rs:1945-1950`, `buttons_after` `:230-234`); test
  `plugin_runtime.rs:1222-1235` asserts `ShowAs::Button`.
- Pin digest verified against `plugins/dist/gorca.telegram-web` (see Evidence). No false
  positives or missing pin update found.

---

## Test gaps (beyond per-finding notes)

1. No daemon-level test of the braille input task (MF-1); `wire.rs` tests only sink forwarding
   and helper resolution.
2. No test of Waiting→Ready with no previous presentation, stale-last reconnect, or
   disable→enable (MF-3); all braille fixtures start with `BrailleLink::Ready`.
3. No multi-zone review braille cursor test for screen (3 zones) or document models (MF-4).
4. No test that `computer_braille = "never"` reaches a terminal/editable field (existing test
   asserts the opposite).
5. No helper test for `Connecting` hang (MF-2), `RESTARTBRL` with `extended_keys = true`
   (MF-6), or route/flash drop counters (SF-6); harness has no handshake-hang or extended-key
   unplug scenario.
6. No test that `Configure` survives mailbox saturation (SF-8), or that counters are emitted
   (SF-4).
7. `tests/harness/braille` isolation verified by reading `bin/braille-ns.sh`,
   `brltty_launcher.py`, `helper_client.py`, `run_all.py`: private user/mount/net namespace,
   tmpfs over `/var/lib/BrlAPI`, private loopback, recorded-PID-only kills, no `pkill`/`killall`
   (only `pgrep -x cargo` to wait for other builds). The harness itself was not executed in
   this review.

## Process note

No implementer reports exist in `docs/reports/` for slices 0.4a/0.4b/0.4c or the Telegram Web
fixes (only `2026-12-21-architect-block040-braille.md` and
`2026-12-21-wasm-engineer-telegram-web-diagnosis.md`); the detailed evidence lives only in
agent memory files. The architect report, ADR and code are enough to review, but future slices
should leave their report in `docs/reports/` as required by the operating contract.

---

## Re-check of MF-1..MF-6 (targeted, 2026-12-21)

Scope: only the six must-fix findings and new defects introduced by their fixes. No other
findings were re-audited.

| MF | Verdict | Where fixed | Notes |
|---|---|---|---|
| MF-1 | fixed | `crates/gorca-daemon/src/input.rs:30-56` single `pump_input`; `crates/gorca-daemon/src/wire.rs:333-350`; `crates/gorca-daemon/src/lib.rs:984-1003`; `crates/gorca-input-api/src/lane.rs:191-221,423-517` | One `InputLane` owns keyboard+braille. `advance_send` counts every intent (incl. mirrored) and records modal sends; `on_send_failed` (`lane.rs:208-221`) is called on both `try_send` failures (`input.rs:140-143,166-169`) and repairs `sent`/unacked. Braille key/route update `last_key_at` before classification. Tests: `merged_pump_shares_modal_stall_state_between_keyboard_and_braille_inputs` (`input.rs:668`), lane ack/stall/idle tests (`lane.rs:2290-2335`). |
| MF-2 | fixed | `crates/gorca-braille-brlapi/src/helper/server.rs:360-367`; `crates/gorca-braille-brlapi/src/helper/brlapi.rs:86-91,568-588,685-722,1032-1041,1087-1105` | Ping is forwarded to the BrlAPI thread (`server.rs:363-364`) and Pong is emitted only from that thread (`brlapi.rs:795,1668-1669`); IPC fallback only when no worker exists. Watchdog guards `openConnection` (`begin/end` at 1032-1037), soft `shutdown(fd)` at 200 ms, hard `_exit(75)` at 1500 ms (`WATCHDOG_HARD_TIMEOUT_MS`, `watchdog_force_exit`). `EnterTty` checks `fired()` and treats it as failure (`1090-1100`). Protocol test `stalled_brlapi_connect_does_not_mask_pings_and_watchdog_exits` (`tests/protocol/server.rs:509-568`) verifies no Pong while blocked and exit status 75; passed. |
| MF-3 | fixed | `crates/gorca-core/src/present/braille.rs:415-425,356-409,125-131` | `BrailleMsg::State` with Ready always calls `braille_represent`, rebuilding from current mode/state (Focus, Review, Browse, Chooser, Prompt); no longer re-emits `last`. `braille_ready` now checks `enabled` + atomic `out.link().is_ready()` (`125-131`), so link gating no longer depends on droppable State messages; text-line rebuild is guarded by `text_active()` and matching tracked node (`397-406`, SF-9 fixed collaterally). Tests `late_ready_and_reconnect_represent_current_state_not_stale_last` (`2285`), `disable_then_enable_rebuilds_the_current_presentation` (`2317`), `braille_ready_uses_the_atomic_sink_link_not_stale_messages` (`2339`). |
| MF-4 | fixed | `crates/gorca-core/src/present/braille.rs:1206-1209,837`; canon `crates/gorca-core/src/review/flat.rs:451-462`, `crates/gorca-core/src/review/document.rs:786-800` | Screen cursor uses `review::flat::column_of` after `zone_at` validation; document cursor uses `review::document::doc_column_of` on the full joined line (zone-relative `pos.offset` is no longer passed as cursor). Tests `multi_zone_screen_review_cursor_uses_the_joined_line_column` (`present/braille.rs:2445`, 3 zones, cursor 8) and `doc_column_of_counts_every_zone_boundary` (`review/document.rs:1459`). |
| MF-5 | fixed | `crates/gorca-braille/src/tables.rs:335-344`; `crates/gorca-core/src/present/braille.rs:491-497` | `resolve` now matches `(ComputerBraille::Never, _)` to Literary for every style (Auto/Literary/Computer); `Always` remains Computer except 6-dot fallback; core `braille_computer_style` emits Literary when Never and Computer otherwise (helper uses `Prose`). Tests: `computer_braille_modes` (`tables.rs:536`) asserts `never.resolve(Computer)` = `en-us-g1.ctb`/Literary; `computer_braille_never_makes_terminal_and_editable_braille_literary` (`present/braille.rs:2363`). |
| MF-6 | fixed | `crates/gorca-braille-brlapi/src/helper/brlapi.rs:285-299,1184-1228`; test `:1850` | `apply_keys` calls `ignoreAllKeys(RANGE_ALL)` then accepts explicit `RANGE_KEY` codes (`basic_key_codes` + extended commands and `SYM_FUNCTION..=SYM_FUNCTION_LAST`) and, when routing, two `RANGE_COMMAND` blocks. `RESTARTBRL` (0x2000004a) is not in any accepted set and `decode_key` returns Unknown; test asserts absence. Harness: `display_keys` (extended_keys=true) and `routing` pass; `unplug_replug` reconnect 0.033 s. |

### Residual notes (non-blocking)

1. **ADR not updated for the two deliberate deviations.** `docs/adr/0009-braille.md:924` still
   mandates `brlapi__acceptAllKeys` for `extended_keys=true`; the code intentionally does
   ignore-all + explicit accepts (justified by the harness brltty quirk at
   `tests/harness/braille/README.md:134-139`). Consequence: unknown extended commands/functions
   are no longer accepted/counted/dropped by the helper; they stay with brltty (plausibly
   desirable, but a behavior change). ADR §8.2 also does not mention the helper's own hard
   `_exit(75)` at 1500 ms. Amend ADR-0009 / `docs/decisions.md` to record both.
2. **Harness coverage for extended_keys unplug.** `tests/harness/braille/scenarios.py:503`
   still configures `unplug_replug` with `extended_keys=False`; the extended case is covered by
   the unit test plus `display_keys` (explicit accept works) but not by an unplug/replug
   scenario. Add one when convenient.
3. **MF-4 document end-to-end test.** `doc_column_of` is unit-tested and the review Document
   cursor path calls it (`present/braille.rs:837`), but no `braille_review_current` test with a
   multi-zone Document asserts the emitted cursor anchor; current coverage is adequate, noted as
   a minor gap.
4. MF-2 hard-exit path produces `ClientEvent::Closed` rather than a Pong/Hello/Shown miss if the
   helper exits before the client's 1 s Pong deadline; that path does not increment
   `helper_stall`. Harmless for behaviour; count it if the counter must match ADR §8.2.

No new defect introduced by the six fixes was substantiated. SF-2 (atomic link snapshot) and
SF-9 (stale tracked text on re-present) were fixed collateral to MF-3.

### Re-check evidence (2026-12-21)

- `. ./env.sh && cargo test --offline -p gorca-input-api -p gorca-braille -p gorca-braille-brlapi --lib`:
  gorca-braille 84 passed, gorca-braille-brlapi 11 passed, gorca-input-api 80 passed; 0 failed.
- `cargo test --offline -p gorca-daemon --lib input::`: 6 passed.
- `cargo test --offline -p gorca-core --lib braille`: 23 passed.
- `cargo test --offline -p gorca-braille-brlapi --test protocol`: 9 passed (includes blocked
  `openConnection` Pong/exit-75 test).
- Harness (private namespace, recorded PIDs only):
  `tests/harness/braille/run.sh --only display_keys` PASS (17 basic + 14 extended);
  `--only routing` PASS; `--only unplug_replug` PASS
  (`reconnect_s=0.033`, `unplug_to_redraw_s=0.433`, `helper_ready_ms=32.2`, `helper_redraw_ms=32.5`).
- Re-check verdict: all six must-fix findings fixed; no residual blocker.

---

## §6.6 immediate braille rendering review (targeted, static, 2026-12-21)

Scope: ADR-0009 §6.6 / ADR-0001 §7.1 change in `present/braille.rs`, `present/flow.rs`,
`present/node.rs`, `text/mod.rs`, `text/caret.rs`, `reader.rs` and tests. Static review only (the
workspace gate was running elsewhere); no cargo build was run. Perf report numbers were checked
against `docs/reports/2026-12-21-perf-engineer-block040-b3.md` (rerun #2: B1 focus p99 3.61 ms,
caret p99 3.69 ms, B2 0.28 ms, B3 +0.12 ms, harness 14/14).

Verdict: **must-fix** (2 findings; the core §6.6 design and most tests are sound).

### What checks out

- **Speech unchanged.** `begin_focus` (`flow.rs:360-386`) still advances the epoch first,
  computes `STORM_HOLD` from a cache hit + rapid focus, keeps role `settle_delay`
  (`settle.max(hold)`), duplicate-focus drop, E-2 cancellation and the speech timer. `view()`
  vs `lookup()` hit semantics are equivalent for live entries (`directory.rs:421-434`,
  `gorca-mirror/src/store/mod.rs:484-521`); only LRU touch differs. `build_focus`/
  `build_change_ir` (`node.rs:208-313,494-523`) produce the same IR/utterance fields as before.
  No speech caret/held/expectation mutation from braille.
- **Focus bypass scope.** Early braille requires `hold > 0`, `settle.is_zero()`, `Mode::Focus`,
  cache hit, and `focus_cached_presentable` (`flow.rs:377-385,555-561`; same NAME/ROLE
  missing/stale rule as `begin_present`). The render re-checks ready/mode/epoch, menu redirect
  and mirror wait, secret, gate and Settling `{candidate, epoch}` (`present/braille.rs:878-947`).
  Role settle, duplicate focus, gate-off, non-Focus, secret and withheld cases have negative
  tests (`present/braille.rs:2914-3001`).
- **Caret.** `text_step` (`text/mod.rs:495-595`) renders the incoming held offset via the same
  `braille_text_line_at` path, validates/clamps against the tracked line, never fetches, never
  emits the old caret on a key/timer (`In::Key`/`In::Timer` excluded), ignores invalid offsets
  (`text_caret_valid`, `present/braille.rs:1862-1871`), keeps `t.caret`/`held` unchanged for key
  correlation and fails closed on secret/gate. Tests cover held render, key correlation,
  out-of-range, secret, storm coalescing, superseded timer, stale reply and pending epoch
  (`text/tests.rs:3885-4165`).
- **Coalescer.** One shared `pending` slot and `pending_deadline`; leading edge immediate;
  trailing deadline `last_show + 2 ms` (absolute, re-armed when early); latest replaces pending;
  `braille_render_visual` re-validates focus/epoch/mode or tracked node; timers use the Reader's
  `BTreeSet` timer set (`runtime.rs:1892,2049-2062`), so multiple `ArmTimer` effects do not
  overwrite each other. 10k/s test renders <=501 and last focus wins
  (`present/braille.rs:3004-3055`).

### Must-fix

**M1 — Shows can carry a stale epoch; `on_state_reply` and settled focus ignore the current
epoch.**
- `crates/gorca-core/src/present/flow.rs:1472`: `on_state_reply` builds the change IR with
  `self.epoch.current()` (`:1455`) but calls `self.braille_change(&ir, new, p.epoch, fx)`.
  `p.epoch` is the epoch of the original focus presentation; any key press that advanced the
  shared epoch (`lane.rs:872-889`, adopted in `commands/keys.rs:18`) leaves `p.epoch` old while
  the state-change reply (issued at the new epoch) passes `on_reply`'s `r.epoch < current` check
  (`flow.rs:898`). Every state change after a key then emits a `Show` with an old epoch.
- `crates/gorca-core/src/present/flow.rs:815`: `speak_focus` passes the `FocusEffect::Speak
  { epoch }` (the epoch stored when the focus began settling) to `braille_focus`, which never
  checks `self.epoch.current()`. A key arriving during a 4 ms `STORM_HOLD` (or 30 ms role
  settle) advances the epoch; the timer then settles and emits a focus `Show` with the old
  epoch. The early pending path correctly rejects a stale epoch (`present/braille.rs:879,916`),
  so the settled path is the one that emits it.
- Same class: `on_state_reply` can emit a `Change` for the previously presented node after a new
  focus's early `Show` (its `p` is updated only at settle), overwriting the newer visual state.
- Violates §6.6 "Every `Show` carries the current `PresentId`/Epoch; ... an older
  `PresentId`/Epoch never overwrites a newer one" and the equal-epoch dedupe assumption.
- Fix: pass `self.epoch.current()` to `braille_focus`/`braille_change` (and either guard stale
  focus presentation or tag with current epoch); in `on_state_reply`, skip/ignore when `p.node`
  is not the current settled/pending focus or `r.epoch != self.epoch.current()`. Add tests: key
  advancing epoch during focus hold/role settle; state reply after key-advanced epoch; early
  focus followed by state reply of the old presented node.

**M2 — Any committed `Show` silently discards the pending focus/caret slot, so a newer accepted
caret state may never render.**
- `crates/gorca-core/src/present/braille.rs:214-216` (`braille_commit_inner`) clears `pending`
  and `pending_deadline` on every commit. Notices (`braille_notice_text`, `braille_notice_ir`),
  info answers, chooser changes and `braille_change` commit directly and therefore wipe a
  pending `BraillePending::Caret`/`Focus` queued inside the 2 ms window.
- Scenario: caret event `off=2` arrives 0.5 ms after the previous `Show` and is queued
  (`braille_request_visual`, `:861-869`); a notice/info/change `Show` commits at 1 ms and clears
  the slot; at the 2 ms deadline there is no pending state; at the 5 ms `HOLD` expiry
  `In::Timer` is excluded from `braille_step` (`text/mod.rs:502`), so no duplicate/late
  render happens; speech `t.caret` moves to 2 but braille stays on the old caret (the helper's
  flash restore returns the previous frame). This contradicts "further changes inside the window
  replace the pending slot, which renders once at window expiry" and latest-wins.
- Fix: only clear pending when the committing presentation supersedes the pending state (the
  pending state itself or a newer visual state of the same focus/caret channel); a flash/notice
  commit must leave the pending slot (or re-present the current focus/caret after the flash).
  Add a test: pending caret, notice/info commit inside the window, deadline timer still renders
  the caret; pending focus likewise.

### Should-fix / residual

1. **Duplicate compose/policy/extension work.** Early `build_focus_braille`
   (`node.rs:304-313`) and settled `build_focus` (`flow.rs:749`) both call `compose_focus_ir`
   (`node.rs:208-269`), invoking extension `present` and `policy` hooks twice per rapid cached
   focus and doing the IR work twice; a stateful extension sees two calls and may return
   different words, defeating dedupe parity (`ext-host/src/host.rs:811-838`,
   `reader.rs:756-772`). Cache the early IR/pending snapshot and reuse it at settle when
   snapshot+epoch match, or keep extension/policy composition once (speech-owned) and make the
   early braille path consume its IR. Test with a recording extension asserting one `present` /
   `policy` call per focus.
2. **Dedupe is applied only to focus and caret.** `braille_change` uses
   `braille_show_ir_full`/`braille_show_withheld` with `dedupe=false`
   (`present/braille.rs:659-688,221-245`) and `braille_represent` also forces a `Show`; repeated
   state replies or changes whose fields are not rendered in braille emit duplicate `Show`s not
   counted in `shows_duplicate`. Consider visual-equality suppression for change/name/follow-up
   paths too (not for Ready re-present).
3. **Rate/test bound.** `a_10k_focus_storm...` asserts `shows <= 501` for a 1 s window starting
   with a leading edge at t0; inclusive 2 ms slots yield 501 in a 1 s window, technically 501/s.
   Either accept the leading-edge+500 convention explicitly in §6.6 or assert the long-run rate.
   Also no test covers the mixed focus+caret pending slot replacement, or the M2 notice/caret
   interleaving.
4. **Coalescer timer re-arm.** `braille_request_visual` pushes `ArmTimer(deadline)` on every
   pending event (`present/braille.rs:868`); the same instant is deduplicated by the runtime's
   `BTreeSet`, so it is cheap, but arming only when `pending_deadline` is newly set would avoid
   effect-vector churn under a storm.
5. **Minor:** `on_state_reply` progress-percentage early return updates `presented` without any
   braille value update (pre-existing path; not a §6.6 focus/caret requirement); `braille_focus`
   in `speak_focus` runs even when speech is suppressed by `web_suppress_focus` (consistent with
   gate rules); `text_effective_caret` falls back to `t.caret`/base without validating `t.caret`
   (existing behaviour).

### Evidence

- Static inspection of the files above; `cargo` not run (per brief; another agent held the
  workspace gate).
- Perf numbers corroborated in `docs/reports/2026-12-21-perf-engineer-block040-b3.md:244-360`
  (run #2 after §6.6: B1 focus p99 3.61 ms, caret 3.69 ms; B2 0.28 ms; B3 +0.12 ms; harness
  14/14).
- No files modified; no commit.

## §6.6 re-check of M1/M2 and should-fixes (targeted, static, 2026-12-21)

Verdict: **M1 fixed, M2 fixed**; no residual blocker. One residual should-fix (R-1) in the
channel-supersede rule. Static read only (no cargo build per brief; perf-engineer held the
quiet-host rerun).

### M1 — stale-epoch Shows: fixed

- `crates/gorca-core/src/present/flow.rs:835-838` (`speak_focus`) now requires
  `focus_is_current(snap.key())` and passes `self.epoch.current()` to `braille_focus`.
- `crates/gorca-core/src/present/flow.rs:1408-1411` (`on_state_reply`) rejects
  `r.epoch != epoch || !self.focus_is_current(p.node)`; `:1481` builds the change IR with the
  current epoch and `:1497` calls `braille_change(..., epoch, fx)` with it, so an old presented
  node's reply can no longer overwrite a newer early focus.
- `crates/gorca-core/src/present/braille.rs:702` (`braille_focus`) and `:747`
  (`braille_change`) reject `self.epoch.current() != epoch`. Other call sites pass current:
  `flow.rs:1086,1180-1182,1323-1327`.
- Tests: `key_during_focus_hold_or_role_settle_emits_only_the_current_epoch`
  (`braille.rs:3238`), `a_state_reply_after_a_key_uses_the_current_epoch_and_old_presented_node_is_ignored`
  (`braille.rs:3302`).

### M2 — pending slot cleared by any Show: fixed

- `crates/gorca-core/src/present/braille.rs:52-59` adds `BrailleCommitChannel::{Focus(NodeKey),
  Caret(NodeKey), Other}`; `braille_commit_inner` (`:214-269`) clears pending only on a
  same-channel same-node Show (`:222-232`, `:255-257`), dedupe branch clears only if supersedes
  (`:241-244`), and otherwise preserves pending and reschedules absolute `now + 2 ms` with
  `ArmTimer` (`:258-265`).
- Channels are wired: focus/withheld `Focus(snap.key())` (`:713,734,1032`); change/notice/info/
  represent `Other` (`:758,278,326`); secret and normal caret line `Caret(data.node)`
  (`:818,854`). Notices/info therefore no longer wipe pending focus or caret.
- Tests: `a_notice_inside_the_window_preserves_a_pending_focus` (`braille.rs:3367`),
  `the_shared_pending_slot_replaces_a_queued_caret_with_the_latest_focus` (`:3428`),
  `a_notice_or_info_show_inside_the_window_preserves_a_pending_caret` (text/tests.rs:4163).

### Should-fixes verified

- **CachedFocus one compose:** `flow.rs:755-765` reuses `cached_focus` only when node, epoch,
  ctx, policy and snapshot equality all match; `node.rs:292-315` (`build_focus_from_ir` /
  `finish_focus`) has the same `last_ir`/utterance side effects as `build_focus`; cache is
  cleared on `begin_focus` (`flow.rs:352`) and stored from early render (`braille.rs:1047-1055`).
  Test `a_rapid_cached_focus_composes_its_ir_once_for_braille_and_speech` (`:3478`) asserts one
  extension `present` and one policy call across early + settle.
- **Timer armed only when newly set:** `braille.rs:958-966` (`newly_set`) and
  `braille_timer` re-arms absolute deadline on early wake (`:1065-1080`).
- **Storm bound:** `a_10k_focus_storm...` (`:3119`) now counts `trailing = shows - 1` and asserts
  `trailing <= 500` (`:3163-3167`), matching the leading-edge convention.

### Residual should-fix

- **R-1 — cross-kind same-node Show does not supersede an older pending state.**
  `braille_commit_inner`'s `supersedes` (`present/braille.rs:222-232`) matches only the same
  variant and node. A pending `Caret{node X}` queued before a focus-change event for the same
  text field X (outside `DUPLICATE_FOCUS_WINDOW`: `flow.rs:343-366`; `text_untrack` at `:356`
  does not clear braille pending) survives the newer `Focus(X)` Show (`:734`), is rescheduled
  (`:258-265`), and at its deadline revalidates only `text_active` + tracked node
  (`:992-999`). Because `text_track` (`flow.rs:841-843`) tracks X again synchronously, and if
  the new window is filled before the extra 2 ms expiry, the old caret offset renders
  `braille_text_line_at(Some(old_caret), true)` over the newer focus frame. Fix: carry node/epoch
  (or a request generation) in the pending entry and let any newer Focus/Caret Show for the same
  node supersede it, or clear a pending caret on focus untrack; add a same-node pending-caret +
  same-node focus test. Narrow race and visual-only (no secret leak; secret caret is withheld),
  so not a blocker for the original M1/M2 findings.
