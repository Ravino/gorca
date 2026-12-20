# Telegram Web A chat list: keys, focus and the cold-focus trap (2026-10-26)

## telegram-tt source facts (refs/telegram-tt, shallow clone; src/components)

* `ui/ListItem.tsx`: wrapper `div.ListItem` (no tabindex, no role) around the button element, `a.ListItem-button`
  when the row has an `href` (chat rows: `#<chatId>`), else `div[role=button]`. The button has `tabIndex=0`.
* **A chat opens on `mousedown`, not on click**: `handleMouseDown` calls `handleClick` -> `onClick` for the main
  button. The `click` handler (`handleClickEvent`) only `preventDefault()`s. There is no keydown handler on the
  row. So a native Enter on the focused link produces a `click` that does nothing: **Enter only works through a
  synthesized mouse press** (AT-SPI `click`/`jump` action; Gecko dispatches mousedown/mouseup/click). Enter handed
  to the page (focus mode, or browse grabs off) is inert. This explains "Enter does nothing" whenever gorca is not
  in browse mode.
* `left/main/ChatList.tsx`: `div.chat-list.custom-scroll` (InfiniteScroll, no tabindex, no role). Global key
  handlers: only `Alt+ArrowUp/Down` (document `keydown` through `useHotkeys`, preventDefault) and, in the desktop
  app only, `Cmd/Ctrl+Digit`; `ChatFolders` `Ctrl+Shift+Digit`. No handler for plain letters, arrows or Enter in the
  list; the list is not a roving-tabindex widget. Rows are absolutely positioned (`top: Npx`) in a window.
* No `role`/`aria-*` on the list or rows (only `aria-disabled` on disabled buttons). The scroll container is
  keyboard-focusable only because Firefox focuses scrollable containers (the live dump showed `chat-list` and,
  at times, the row wrapper as FOCUSABLE).
* Focus on refresh: nothing in the app moves it; Firefox keeps the document focus (or the restored element).

## What a screen reader must do

1. Activate rows through the page's own click path (AT-SPI action), never by forwarding Enter.
2. Stay in browse mode when focus lands on a scroll container, a wrapper or a link in the list.
3. Never leave the grabs off waiting for a focus snapshot that is not coming.

## Reproduction in a private session

`tests/web/telegram/run.sh A2 firefox chatlist OUT "?focus=link|wrapper|container|none"` (page `a2.html`: telegram-tt
markup, mousedown opens the chat, no key handlers; scenario `chatlist`: F5, optional `TG_TABS=n` Tabs, H, I, Enter),
with `TG_PLUGINS=on` and the debug build. All four focus variants (and Tab from the document onto the scroll
container and the links) stay in browse mode, H speaks the heading, Enter opens the chat (title `OPENED n id`).
**The owner's failure did not reproduce in the rig.** Traces: `/var/tmp/tgcl/<variant>/gorca.log`
(`RUST_LOG=info,gorca_core::browse=debug`).

## A core defect found while looking for the cause

`Loading { known: false }` (a focus event whose node has no directory snapshot yet) ended only on a new focus
event: the grace timer needs `known: true`, and nothing read the directory again. A page that does not move the
focus again stayed with the browse grabs off ("keys are typed", Enter handed to the page) while every other
symptom matches. Test `a_cold_focus_that_turns_out_not_to_be_a_field_ends_in_browse_mode` failed before the fix
(mode stayed `Loading { known: false }` after the snapshot said link). Fix: `web_recheck_cold_focus` re-reads the
directory on each timer tick (30 s cap, trace `what="cold_focus_resolved"`). Not proven to be the live cause; the
owner's trace shows it as `FocusPending ... known=false` followed by no `FocusIn`, or `cold_focus_resolved`.

## Detached-node rebuilds

Live journal: `doc batch rejected ... not in the document tree` appears about every few minutes (07:23, 07:32,
07:40 on 2026-10-26), not on every chat-list interaction; the rig never produced one (no churn pattern did). The
`stage=` field in the deployed build will name the op.

## Root cause from the owner's live trace (/var/tmp/tg-chatlist-trace-0926.log, 09:36-09:41 local; times UTC)

Evidence sources: the saved trace holds only `gorca_core::browse` debug lines. The `phase="web_focus" hit=false` counts below come
from `journalctl --user -u gorca` (INFO `gorca_phase`), 09:37:45-50: 11 misses in a row.

* After the refresh (`06:36:58 FocusAway`) the page keeps re-rendering and the focus lands on nodes the mirror does not hold.
  Each miss is `FocusPending ... -> Loading known=false` + `grab_set Focus Loading chords=0`: browse grabs OFF.
* The long window is the one after the reload: `06:37:46.188 FocusPending Inactive -> Loading` lasted 4.04 s with 8 keys passed to the
  page (`web_key verdict=passed_to_page_not_grabbed ... mode=Focus web_mode=Loading`). It starts from Inactive, so the 400 ms hold
  below does not apply to it; what ends such a wait early is fix (2). Keys sent to the page move the focus again, each new
  `FocusPending` restarts `since`, and the 1 s grace never ends.
* The Browse -> Loading drops in the trace were short (0.04-0.63 s) and the next key after each came 407-574 ms later, i.e. the
  owner's trace alone does not show the hold changing a key. The hold is justified by the private-session rig, where the page moves the
  focus onto unmirrored nodes every 120 ms: without the hold, fix (2) alone still leaked 1-3 letters in 3 of 3 runs
  (`KEYS:i`, `KEYS:ihi`, `KEYS:hi`); with it 0 in 3 of 3.
* Enter dead: `06:37:54.862 FirstUseful Loading -> Browse` (grace fallback) put the cursor on the document top;
  `06:37:55.190 enter outcome=click target_role=DocumentWeb subject=node 0` clicked the document itself.
* Not the cause: `focus_decision` (Link/Generic, `passes=false`), `single_letter=true`, 248-251 chords whenever in Browse; the cold-focus
  fix of 0223abb5 (those foci had snapshots or resolved in tens of ms). No `doc batch rejected` lines in the trace window.

Fix (core, no structure on the chat list needed):
1. Browse keeps its grabs for 400 ms when the web layer drops from Browse to `Loading` with a focus that is not (known to be) a field
   (`Browse::hold_browse`). Never for a focus that reads as a field (IR-3): a known password/edit field gets focus mode at once, and a
   cold focus that later reads as a field ends the hold on that reading. An early timer wake re-arms the hold deadline.
2. A `Loading` focus that is known not to be a field, with its document present, browses at once (InDocument, snapshot arrival).
3. Enter never clicks the document itself. Enter pressed while the cursor sits at the top only because the focused node is not mirrored
   yet waits (1.5 s) for the cursor to join that node and then clicks it; if it never arrives gorca says it cannot activate.

Reproduction: scenario `chatrefresh` (`a2.html?focus=link&f=hydrate`: rows re-created every 120 ms for 9 s, focus restored on the new
link; 8 H/I presses). Debug builds, private session: baseline `KEYS:hihihi` / `KEYS:hhihi` reached the page in 2 of 2 runs; with the
fix 0 in 3 of 3. `chatlist` (link, wrapper, container, none) passes. Not run on a release build (disk 86% full; the debug build has the
same logic).
