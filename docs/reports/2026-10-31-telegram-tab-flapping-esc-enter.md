# Telegram Web A: "browse mode" repeated on Tab, and Enter dead after leaving a chat (2026-10-31)

Build under test: main at cf3eb824 (owner's), Firefox ESR. Evidence: the owner's debug journal of one evening
(about 8000 lines, `gorca_core::browse` and `gorca_daemon::plugins` at debug; no names or message text kept here)
and the private rig (`tests/web/telegram/run.sh A2 firefox <scenario> <out> <query>`, headless GNOME Shell, real keys).

## Bug 1: "browse mode, browse mode ..." while tabbing through the chat list

### What the journal shows

Web-layer transitions in the evening: 626 `web_mode` lines, 89 of them carry `Announce(Browse)`. 54 of those are
`FirstUseful Loading -> Browse`. A Tab (or Shift+Tab) run looks like this, 15 to 30 ms per step, one per key:

```
FocusPending  Browse  -> Loading   (focus on a node the mirror does not hold, hit=false)
browse_grabs_held
FirstUseful   Loading -> Browse    effects=[Announce(Browse)]   focus=None, cursor placed at the page top
```

The longest run is 22:35:33 to 22:35:45: 17 rounds in 12 s. Rows the mirror already held gave the quiet
`FocusIn Browse -> Browse` instead (148 lines), which is why it "sometimes reads fine".

### Root cause

`WebMode::kind()` is `None` for `Loading` (a non-field focus), so `step()` saw `Browse -> Loading -> Browse` as two
changes of the spoken mode and queued `Announce(Browse)` each time the layer came back. The mirror then caught up,
`web_rejoin_after_grace` joined the focus and said the line at the cursor again with the pending word in front
("browse mode, link, <avatar initials>"), a second, shorter utterance of a row that had just been spoken from the
directory snapshot.

### Fix (`crates/gorca-core/src/browse/commands.rs`, `mod.rs`)

1. A mode word is never repeated for the same mode: `Browse::announced` remembers the last queued word and when the
   layer last went `Inactive` since. The same word is dropped (trace `what="mode_word_repeat_dropped"`) unless the
   layer was away for `REANNOUNCE_AFTER` (2 s): leaving the page for good and coming back still announces.
2. The grace rejoin no longer says the line when the focus utterance of that very node already went out
   (`presented.node == grace.focus`), it only places the cursor.

### Evidence

* Rig: scenario `tabflap`, page `?focus=link&f=rerender` (the app re-creates a row as it takes the focus; every Tab then
  lands on an unmirrored node). 8 Tabs through the list.
  * before (kept: `/var/tmp/tgo/keep/run-tabflap-base`): 7 mode words in 8 Tabs, each as "browse mode, link, <initials>"
    (`FAIL the browse mode word is spoken at most once ... count=7`).
  * after (`/var/tmp/tgo/keep/run-tabflap-fix1`): 0 mode words, every Tab speaks the row (`PASS` x2, 8/8 rows).
* Unit tests (`browse/tests.rs`): `a_tab_onto_an_unmirrored_row_does_not_say_browse_mode_again` (failed before, passes),
  `the_mode_word_is_said_again_after_the_page_was_left_for_a_while` (guards the other direction).

## Bug 2: after leaving a chat with Escape, Enter on a chat in the list does nothing, only a restart or F5 helps

### What the journal shows

Twelve `BrowseActivate` keys in the evening. Ten activated. One (22:37:52) logged
`enter outcome="deferred_until_the_focus_is_mirrored"`: the cursor sat at the page top only because the focus had not
been mirrored, and Enter waited for the mirror to catch up; it never did (the user kept pressing Tab, the focus moved
on, 1.5 s later "can't activate that"). Before it, 17 consecutive Shift+Tab stops had each been `FocusPending ->
FirstUseful focus=None`: the rows the user walked over were not in the mirror, for seconds, repeatedly.
No `repair_start` appears anywhere in the journal: the 10 `repair_fetch` lines are rebuilds, not repairs.

### Root cause (inferred from the code and the journal, see Risks)

`RepairPolicy::for_engine(Gecko)` was `NONE` ("Gecko sends the structural events, a refetch only delays the
incremental update", review F-1). So when the incremental update misses nodes (a list that re-creates its rows while
the event stream is busy), nothing ever repairs the mirror: the focus-miss path in `doc_registry::on_located` calls
`request_repair(FocusMiss)` and the gate answers `Refused`. Every later Tab or K lands on a node the mirror does not
hold, the cursor falls back to the top of the page, Enter has no target and the state is permanent until the page is
reloaded (a new document, a new mirror) or gorca restarted. Chromium (policy `ALL`) recovers from the same situation.

### Fix (`crates/gorca-core/src/doc_actor/repair.rs`, `mod.rs`, `doc_registry.rs`)

Gecko documents now run exactly one repair trigger, `FocusMiss`, with a settle period:
* `RepairPolicy::GECKO`: `focus_miss = true`, `focus_miss_settle = 600 ms`; LoadComplete, Orphans, Young, RootState stay off.
* The request is deferred by the settle period (F-1 stays honoured: the incremental update gets its time first). When
  the timer fires the actor checks the node of the last miss (`Orphans::note_focus` / `take_focus`): if the join knows it
  by now, nothing is fetched. Otherwise the existing gate runs the refetch (cost-metered, 400 ms minimum gap, back-off
  on fruitless runs). The mirror then catches up, `web_rejoin_after_grace` joins the focus and the deferred Enter
  (1.5 s window) activates it.

### Evidence

* Rig: scenarios `escenter` (K to a row, Enter, Escape twice, back to the top, repeat; pages with `churn`, `incoming`,
  `rerender`, `reroll`) and `tabenter` (Tab, Enter 150 ms later, Escape twice, repeat) pass on main and on the fix
  (4 of 4 rounds each). **The rig did not reproduce the owner's failure on main**: Firefox in the private session always
  delivered the structural events, so the mirror never stayed stale. The rig runs show the repair only fires when needed
  (`repair_start reason="focus_miss"` seen, none when the join caught up) and breaks nothing.
* Kept failing-looking runs `/var/tmp/tgo/keep/{bch,bc2,bc3,bc4}` (rounds 2 to 4 "can't activate that") come from a rig mistake, not the bug: the scenario used Home, which is "line start" in browse mode, not "top of page" (use Ctrl+Home): the cursor
  ended after the last link and Enter correctly said "can't activate that". `bc5` is the corrected scenario on main (passes).
* Pre-fix unit failures: `/var/tmp/tgo/keep/unit-before-fix.txt` (3 of 3 new tests fail with the fixes disabled).
* Unit tests that failed before and pass now: `doc_actor::tests::a_gecko_document_repairs_only_a_focus_it_still_misses_after_the_settle_period`,
  `...a_gecko_focus_miss_that_the_incremental_update_joined_is_not_repaired`, `repair::tests::a_gecko_document_repairs_a_missed_focus_and_nothing_else`
  (the old `a_gecko_document_never_repairs` was rewritten, it asserted the old policy).

## Rig additions

* `tests/web/telegram/a2.html`: `?f=rerender` (a row is re-created the moment it takes the focus, the focus follows),
  `?f=reroll` (leaving a chat re-creates every row twice).
* `tests/web/telegram/tg_drive.py`: scenarios `tabflap`, `escenter`, `tabenter` (`TG_PACE`, `TG_TABS`).
* Use short output dirs (`/var/tmp/tgo/<name>`): the SSIP socket path limit (108 bytes) breaks long ones.

## Risks / open questions

* Bug 2 is not proven on the live page. The journal fits (unmirrored foci for seconds, no repair possible on Gecko,
  deferred Enter expiring), the rig cannot make Firefox drop structural events. If the owner still sees dead Enter after
  this build, the next trace to take is `repair_start`/`repair_fetch` around the failure plus the `enter` outcome.
* One extra whole-document refetch (about 60 to 700 ms of source time in the owner's journal) per unresolved focus miss,
  at most one per 400 ms and cost-metered; large Telegram documents are the expensive case.
* `Announce` dedupe is per web session, not per document: switching between two tabs with the same mode within 2 s stays silent.
