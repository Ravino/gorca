# Telegram Web A: clickables (Z), sender and mention links, message actions

Date 2026-10-27. Author: web-a11y-engineer. Branch `worktree-agent-a5ae961ccf6ef4f20`, rebased on main `8d2d9d46`.
No personal data: the live tab was observed read-only, only counts and tag/class/role/action names are recorded;
the action log is `/var/tmp/tg-study/web-a5ae-actions.log` (outside the repo). The tab was not changed.

## 1. Why Z finds nothing, and what is generic

### 1.1 Facts

**Telegram's own code (public source `Ajaxy/telegram-tt`, studied copy `/var/tmp/tg-study/tt`).** Its UI library
Teact does not put listeners on the elements. `src/lib/teact/dom-events.ts`: `addEventListener(element, 'onClick', h)`
for every bubbling event type calls `addDelegatedListener`, which runs `document.addEventListener(eventType,
handleEvent)` once and keeps a `Map<Element, Handler>`; only capture, non-bubbling events, `VIDEO` and `IFRAME` get a
direct listener. So `onClick` of `span.sender-title` (`Message.tsx`, `handleSenderClick`), of the avatars, of the
reply preview and of the message itself is one `click` listener on the **document node**.

**What the engines say about a listener on each possible host** (synthetic page `tests/web/clickables/delegation.html`,
runner `tests/web/clickables/run.sh chromium|firefox <mode>`, raw output in `tests/web/clickables/results/`; Chromium
headless-new and Firefox ESR in a private session, private headless gnome-shell for Firefox; one silent warm-up pass
then the measured pass, because Gecko fills its remote action cache lazily). Column = where the shared delegated
click listener of the run lives; numbers are the nodes (of 16 in Firefox, 18 in Chromium, all with ids) that report an
action name:

| shared listener on | Firefox `click` | Firefox `clickAncestor` | Chromium `click` | Chromium `clickAncestor` |
|---|---|---|---|---|
| none (direct listeners only) | 6 | 0 | 5 | 1 |
| the app root container (React 17+) | 6 | 1 (descendants of the root only) | 5 | 2 |
| `document` (Teact, React 16, jQuery) | 6 | **0** | 6 | **11 (everything)** |
| `window` | 6 | **0** | 6 | 11 (everything) |
| `body` | 6 | 9 (everything under body) | 6 | 11 |
| `documentElement` | 6 | 9 | 6 | 11 |

Per-case results of the "none" run (same in both engines unless noted):

- a direct `click` or `mousedown` listener gives `click` (Chromium: also for an `onclick` property);
- `pointerdown`, `touchstart`, `keydown` only: no `click` (Chromium says `doDefault` for every plain block);
- `role=button` gives `press` (Gecko) / `doDefault` (Blink); an `<a>` without `href` and a direct listener gives
  `click` in Gecko, `jump` in Blink; descendants of a `click` owner give `clickAncestor`;
- `cursor: pointer`, `tabindex=0` and `tabindex=-1` change **nothing** in the action list, and **no AT-SPI object
  attribute carries the cursor** (all attributes dumped with `--all-attrs`: `class, tag, id, display, text-align,
  level, name-from, xml-roles`).

**The live Telegram tab** (520 nodes in the current view, action name of each node): `clickAncestor` on 287
(the descendants of the links and buttons, which have `jump`/`press`), 142 with no action, `jump` on 33, `press` on 52,
`activate` on 2 and **`click` on 1** (the composer's contenteditable). Message nodes (`div.Message`,
`message-content-wrapper`, `text-content`, `message-time`, `quick-reaction`, `message-action-buttons`) report **no
action and no `clickAncestor`**. Telegram's cursor hook, class `interactive`, sits on 4 nodes outside links and
buttons (two avatars, the sticky date, the sender-name container): all four have no action. This matches the table:
Teact's `document` listener is invisible to Gecko.

**Gecko code (refs/firefox/accessible):** `LocalAccessible::GetActionRule` returns `eClickAction` only when
`nsCoreUtils::HasClickListener(mContent)` is true for that element (`click`, `mousedown` or `mouseup` listener,
`base/nsCoreUtils.cpp:63`); `Accessible::ActionAncestor` (`basetypes/Accessible.cpp:568`) walks the parents and takes
the first with a primary action; `LocalAccessible::DoAction` (1983) therefore works only where the engine lists an
action.

### 1.2 The hypothesis, checked

"React delegates to its root, so `click` is only on the root" is true for React 17+ (row 2: `clickAncestor` for the
root's descendants, `click` nowhere). It is **not** what Telegram does: Teact delegates to `document`, where Gecko
reports nothing at all (no `click` on the root, no `clickAncestor` on any message node). Chromium reports the
opposite extreme (`clickAncestor` on every node).

### 1.3 gorca's mirror and probe: no bug

- Click owners: `flags_sem.rs:108-112` marks `NodeFlags::CLICKABLE` only for the engine's `click`; a
  `clickAncestor` descendant carries no flag, as designed.
- Build reads actions of `SECTION | PANEL | FILLER | LIST_ITEM | IMAGE | ICON` (`gorca-doc-source-atspi/src/roles.rs:202`);
  paragraphs, headings and cells are `lazy` and probed by Z ahead of the cursor (`roles.rs:211`). Telegram's blocks
  are `section`s, read at build: they have no action, so Z has nothing to find.
- The one `click` is the composer, an `entry` role: its action is not read at build (fields are found by `E`/`F`
  anyway), so even that one is not a Z stop. Not worth changing.
- Enter on text without an action is refused by design (`gorca-doc-source-atspi/src/source.rs:2357`,
  `has_usable_action`; journal: `doc_action_result action="click" ok=false result="refused"`).

### 1.4 What NVDA, Orca (and JAWS) do

- **NVDA**: quick-nav "clickable" matches `IAccessibleAction_click` not empty
  (`refs/nvda/source/virtualBuffers/gecko_ia2.py:489`; the vbuf copies every IA2 action name into the node,
  `nvdaHelper/vbufBackends/gecko_ia2/gecko_ia2.cpp:855-880`). Same signal as gorca: on Telegram NVDA says "no next
  clickable element" too.
- **Orca**: `find_all_clickables` = non-focusable descendants that have an action named `click`
  (`refs/orca/src/orca/ax_utilities_collection.py:289-330`). Same signal, same result.
- **JAWS**: I do not know how it detects clickables; I will not guess (it is commonly said to read DOM `onclick`
  through the browser's object model, which would see only direct listeners too, and nothing delegated to the
  document). Not verified here.

So the hole is shared by every AT-SPI/IA2 screen reader: the signal does not exist in the accessibility tree.

### 1.5 Proposal for a generic core heuristic (NOT implemented, for the architect)

**Verdict: with AT-SPI alone the core path is not viable for document-delegated apps.** Firefox gives no signal
(0 of 14 delegated nodes in the matrix, 0 on Telegram); Chromium gives `clickAncestor` on every node (11 of 18
nodes, so "has `clickAncestor`" has about 0 precision there). `cursor: pointer` and `tabindex` are not in the tree
(table above). Every candidate that needs the cursor or the listener registry needs a **page-side source**.

Signals and where they could come from:

| Signal | AT-SPI (tree today) | Page-side source (Firefox privileged actor / CDP) |
|---|---|---|
| direct `click`/`mousedown` listener | yes (`click`) | yes |
| listener delegated to root/`body`/`html` | indistinguishable (`clickAncestor` on all descendants) | no (registry is app code) |
| listener delegated to `document`/`window` | Firefox: nothing; Chromium: `clickAncestor` everywhere | no |
| computed `cursor: pointer` | **no** | yes (`getComputedStyle`, CDP `DOMSnapshot` `computedStyles`) |
| `tabindex`, `role`, `contenteditable` | focusable state / role yes | yes |
| framework root marker (`_reactRootContainer`, `__vue_app__`) | no | yes, but says nothing about which element |

Candidate rule (page-side source, then fused as an inferred `CLICKABLE`, Z only):

1. take elements whose computed `cursor` is `pointer`;
2. **keep the run root**: `cursor` is inherited, so every descendant of a pointer element is pointer too; keep the
   element whose parent is not pointer (the one that set it). This is the owner, and it avoids a candidate per
   descendant;
3. drop run roots that are already links, buttons, form fields, `role=button|link|tab|menuitem...` or focusable
   (they have their own quick-nav keys), and roots with neither text nor an image/`aria-label` (empty overlays);
4. drop nodes hidden or off-screen-clipped, and `disabled`/`aria-disabled`.

Estimates (not measured; stated so the architect can reject them): on Telegram's current view the residual after
steps 3-4 would be the `interactive` set (avatars, sender names, date separator, reply preview, reactions,
~4-12 per screen against 520 nodes), recall of the true click targets ~85-95 % (misses: handlers on non-pointer
elements, e.g. the message itself for double click), precision ~80-90 % (false positives: pointer CSS on decorative
wrappers, hover-only buttons). On a typical React/Vue app the same rule is the Vimium/Surfingkeys proxy
(literature figures are in the same range). Z noise is kept down by steps 2-4 and by the cap that Z already has
(it speaks one target per press). **Phase 0 of the proposal must measure these, on the SPA corpus
(`tests/web/spa`) plus Telegram, before any claim**; I could not build the corpus here (no `npm install`, no
network) and made no private React/Vue run, only the delegation matrix above, which is framework-neutral
(React 17 root delegation, React 16/jQuery/Teact document delegation, Vue/Angular direct listeners).

Activation is a second gap, not solved by Z: on these nodes `DoAction` does not exist in Gecko, so Enter must be a
**pointer click at the node** (ADR-0025/0028 `pointer` step). The two belong together (see section 3).

**Which path is viable: the core path needs a new page-signal source (AGP-style, Firefox privileged actor; CDP for
Chromium) and the pointer step. Until then the plugin stopgap is the only way**, and it is limited: the plugin API
cannot send the `flags` group (`plugin_port::to_write` admits role, name, description, level, value text,
placeholder only), so a plugin cannot mark `CLICKABLE`. Cheapest stopgap: admit a first-party-only
`CLICKABLE` bit; or make the parts links by role (done for sender names and mentions, section 2).

## 2. Sender names and @mentions as links (implemented)

Observed live and in the source (no names recorded):

- sender name: `div.message-title > span.message-title-name-container.interactive > span.message-title-name >
  span.sender-title` (`Message.tsx:1795-1860`); AT-SPI: `section`, no action, name from content. Also the `via @bot`
  and `for ...` variants (`span.interactive.via-sender > span.sender-title`) have the same class.
- @mention: `a.text-entity-link` WITHOUT `href`; Gecko exposes it as static text (role `static`, no action, not
  focusable). A URL is the same class WITH `href`: a link (`jump`, focusable) already.

Plugin (`plugins/telegram-web`): watch `sender-title` (id 12) gives role `link`; watch `text-entity-link` (id 13)
gives role `link` unless the node already is one. Both go through the ordinary role patch (the bridge guard of
ADR-0022 §8.7 does not refuse them: their native role is not interactive). New pin in `plugins/pins.txt`. Test
`the_sender_name_and_an_at_mention_are_links_and_a_real_link_is_left_alone` on the synthetic
`tests/web/telegram/links-fixture.json`.

**Enter on these links** was refused by the core (the click handler is the document-level Teact listener; Gecko
lists no action on the nodes, `source.rs` `has_usable_action`). Section 5 adds the generic fallback that clicks them
with the pointer, as NVDA does. (An earlier draft of this report said the numpad `/` mouse command clicks the
browse cursor's node: wrong. `mouse.left_click` clicks at the CURRENT pointer position; the node-targeted
commands are `mouse.left_click_item` / `right_click_item` (unbound by default) and route-to-review.)

## 3. Virtual actions of a Telegram message: spec

Source: telegram-tt f67a408 (`/var/tmp/tg-study/tt`), plus the live tree. Terms: step names are the ADR-0028 r4
closed set (`invoke`, `focus`, `scroll-into-view`, `pointer`, `keys`, `await-node`, `cursor`, `hover` of ADR-0032).

### 3.1 How actions are reached in Web A

| Route | Handler | Keyboard reachable? |
|---|---|---|
| right click on `div.Message` | `useContextMenuHandlers.handleContextMenu` (uses `e.clientX/Y`) -> `MessageContextMenu` portal; items `div[role=menuitem][tabindex=0].MenuItem` with an `<i class="icon icon-NAME">` per item (locale independent); `Menu` focuses the first item (`useKeyboardListNavigation`, arrows move) | the menu: yes. Opening it: only through a `contextmenu` event whose target is inside the message |
| Shift+F10 / Menu key | the browser fires `contextmenu` at the **focused element**; `div.Message` has no `tabindex` and no `role` (`Message.tsx` root props), so it is never focused; the event lands on `body`/the composer | **no**, except on a focusable thing inside a message (a link in the text): untested, would open that message's menu through delegation |
| double click on the message container (outside the content) | `useOuterHandlers.handleContainerDoubleClick` -> reply draft | no |
| hover | `message-action-buttons` (forward / focus, channels and pinned lists), `quick-reaction` heart; `onMouseMove/Enter` | no (and Gecko lists no action on them) |
| composer, empty | `Ctrl+Up/Down`: `replyToNextMessage(-1/+1)` (`MessageInput.tsx:613`); `Up`: `editLastMessage()` (:625) | **yes, today** (focus mode, gorca passes keys) |
| global | `Alt+Up/Down` next/previous chat (`ChatList.tsx:119`), `Mod+K` quick chat picker, `Mod+F` search in chat, `Mod+Shift+F` global search, `Mod+0` saved messages, `Esc` closes menu/reply/edit | yes |

Context menu items (icons in `MessageContextMenu.tsx`): `reply`, `replies` (thread), `edit`, `pin`/`unpin`, `copy`
(text/link/image variants), `forward`, `select`, `flag` (report), `download`, `delete` (red), plus reactions bar
and "Show original"/language items.

### 3.2 Pass-through today

- **Reply to the last/previous message and edit your last message work now**: focus the composer (gorca focus
  mode), keep it empty, `Up` = edit the last message, `Ctrl+Up` = reply to it, again `Ctrl+Up` = the one before.
  gorca passes all of these keys; what is missing is feedback (the reply preview is not announced) and replying to an
  arbitrary message.
- **The message context menu needs a pointer today**: `mouse.right_click_item` (unbound by default; or route the
  pointer to the browse cursor with `mouse.route_to_review`, then the NVDA-preset numpad `*` right-clicks there)
  opens it when the helper `pointer` capability is allowed; the menu is then ordinary page content (focus on the
  first item, arrows/Enter/Esc are Telegram's) and gorca's focus follow handles it. Not run live (it would change
  the owner's session beyond the permitted set of actions).
- Shift+F10 / Menu key do not help (section 3.1). No keyboard path to the menu exists in the page.

### 3.3 Plans (ADR-0028 r4 / 0032 r3 vocabulary), each against the fused message node

| Action (label) | Primary? | Plan | Notes |
|---|---|---|---|
| Message menu / Меню сообщения | yes (first party) | `pointer{target: content wrapper, button: right, aim: centre}`; `await-node{selector: .MenuItem, 800 ms}`; `focus(awaited)` | L3 then announces the menu; Esc closes and re-anchors on the message |
| Reply / Ответить | no | A: menu plan + `await-node{.MenuItem with icon-reply}` + `invoke` (menu item has its own role=menuitem and a click). B (no menu): `pointer{host, left, clicks: 2, aim: outside content}` | B is the one-step form (ADR-0028 §2.7); A is robust to layout |
| Edit / Изменить (own messages only) | no | menu plan + item `icon-edit`; or `focus(composer)`; `keys[Up]` only if this is the last own message and the composer is empty | the `own` class marks outgoing messages |
| Forward / Переслать | no | menu plan + item `icon-forward`, then Telegram's own chat picker | |
| Pin / Закрепить | no | menu plan + item `icon-pin` | |
| Copy text / Копировать | no | menu plan + item `icon-copy`; or select message text (browse selection) + the existing copy | |
| React / Реакция | no | `hover(host)`; `await-node{.quick-reaction.visible}`; `pointer{that node, left}` (Gecko lists no action, so a pointer click is the only effect) | `hover` is ADR-0032; the heart is `img` in `div.quick-reaction` |
| Open profile of the sender | yes on the sender link | `pointer{host, left, clicks: 1, aim: centre}`; `await-node{profile panel}` | what Enter needs on sender and @mention links (section 2) |
| Delete / Удалить, Report | no, **destructive** | menu plan + item `icon-delete` / `icon-flag`, behind the core confirmation | never primary |
| Reply to previous/next (composer) | no | `focus(composer)`; `keys[Ctrl+Up]` | needs VA-5 key injection |

Item selection should use the item's icon class (`icon-reply`, `icon-pin`, ...), not its text (localised).

### 3.4 What can be done now / what needs what

Now (no new code): the composer shortcuts and the node-targeted mouse commands as above; and Enter on a link or button with no AT-SPI action now falls back to a pointer click (section 5). Everything else
needs VA-1 (side table, manifest parsing G-7), VA-2 (pointer steps, `await-node`), ADR-0032 hover, and VA-5 for
key steps. The plugin manifest rows in ADR-0028 §2.7 already match this table except `open-profile`, the reply
variants and the item-by-icon selectors.

## 4. Reproduce / artifacts

- `tests/web/clickables/{delegation.html, run.sh, walk.py, results/}`: the matrix (`run.sh chromium|firefox
  none|root|document|window|body|html`), private sessions only.
- `tests/web/telegram/links-fixture.json`: synthetic message for the link test.
- Plugin: `plugins/telegram-web/{manifest.toml, src/lib.rs}`, pin in `plugins/pins.txt`.
- Not verified: Firefox other than the installed ESR, JAWS, React/Vue/Svelte builds (no network for `npm install`), live
  context menu via pointer.

## 5. Enter fallback: pointer click when the engine lists no action (implemented in the core)

Rule (NVDA `browseMode.py _activateNVDAObject`, line 687: `doAction()`; on `NotImplementedError`, if the object has
a relevant location, move the mouse to its centre and click, then put the pointer back; with no location, retry on
the parent): browse Enter on a node whose **fused role is operable** (`SemRole::is_interactive`: link, button,
fields, checkbox/radio/switch, slider/spin, menu items, tab; plugin facts included) and which has no usable action
now clicks it with the pointer.

Flow: Enter -> `WebEffect::Act{Click}` -> the source refuses (`SourceError::Refused`, no usable action) -> the doc
actor sends the new `DocNotice::ActionNoAction` (instead of `ActionFailed`) -> the Reader (`browse/commands.rs`)
checks the operable role and the pointer gate: if the helper pointer capability is off or unavailable it says why
(`mouse_unavailable_text`, one message of the existing catalog), else it sends
`PointerAtReq { act: Click(Left), if_covered: Refuse, item: None, scroll: true }`
(`commands/mouse.rs pointer_click_node`). The runtime (existing ADR-0025 path, all calls under deadlines) locates the
node: the connector resolver reads the extents, clips them to the viewport and scrolling ancestors, checks the
application's own hit test (`Component.GetAccessibleAtPoint`: the point must be on the node or inside it, else "hit
test disagrees" = no location), and the helper sink applies its window guard and occlusion check
(`if_covered: Refuse`, never through an overlay). When the node has no location (scrolled out), the runtime scrolls
it in once (`Component.ScrollTo`), waits 60 ms and locates again (`PointerAtReq.scroll`, the branch item clicks
already used). The outcome is spoken (clicked, covered, not responding, no location): never silent. A non-operable
node (a heading, text) keeps "can't activate that".

Differences from NVDA, on purpose: the click is refused when something covers the point (NVDA clicks regardless);
no parent retry (one attempt, one spoken reason); the pointer is not restored (the helper owns the pointer; that is
an ADR-0025/0032 question); the user gesture is the Enter itself, so a plugin-marked node on a third-party site is
clicked only by the user's key, never by the plugin (T3 rule unchanged: the plugin only changes roles).

Tests:
- `browse::tests::enter_on_a_link_with_no_action_clicks_it_with_the_pointer_and_says_why_when_it_cannot` (reason
  spoken without the helper; with it: one `PointerAt` with `scroll`, `Refuse`, left click on the link's node;
  browse mode kept) and `enter_on_text_that_is_not_operable_keeps_the_plain_refusal`;
- `tests/pointer.rs an_item_out_of_view_is_scrolled_in_once_and_then_clicked_with_the_pointer` (scripted fake
  connector, new `ScriptedNode::offscreen()` knob: locate fails, `ScrollTo`, locate, click);
- the existing fake-peer test `a_click_is_made_only_on_an_object_with_a_usable_action` (doc source: no usable
  action -> `Refused`, the trigger of the fallback).

End to end (private headless gnome-shell with the REAL helper, `contrib/gnome-shell-extension/test-mapping.sh`,
`MODE=test_resolver`, new kind `firefox-doc` with `testclients/delegated_click.html`: a synthetic element whose
click handler lives in a registry dispatched by ONE listener on `document`, the Teact way, so it has no action):
the connector resolver (`locate_cli`, code of `BackendOp::Locate`, including the hit test) found the element, the
helper's pointer click landed on it and the page handler fired (`CLICKED`): `PASS firefox-doc: resolver target
clicks exactly the button` (3/3 with the existing Firefox case). What the e2e does NOT cover: the Reader and runtime
wiring around it (covered by the unit and fake-connector tests above) and a Telegram page; a full daemon + Firefox +
helper run in one private session was not built.

### Helper pointer capability in the owner's setup (read-only check)

- `~/.config/gorca/shell-helper.json` allows exe `<repo>/target/release/gorca` in the cgroup of `gorca.service`
  with caps `capture` and `pointer`: granted.
- The extension `gorca-helper@gorca` is installed in `~/.local/share/gnome-shell/extensions/`, `gnome-extensions
  info`: Enabled, ACTIVE; its `helper.js` is identical in size to the repository's and has the pointer methods
  (`PointerClickAt`, `PointerMove`, ...).
- `gorca.toml` has no `[mouse]` section: `mouse.enabled` defaults to true.
- So the capability is on. The journal shows two `MouseLeftClick` presses (20:38, 20:42) consumed by gorca; their
  outcome is not logged, so I cannot say they clicked anything. I changed nothing.

### 5.1 Review fixes (F-1 .. F-8, 2026-10-31)

Review: `docs/reports/2026-10-27-enter-pointer-fallback-review.md`.
- F-1: the refusal names its node (`DocNotice::ActionNoAction { doc, node }`). The Reader keeps `click_pending = (node, time)` set by Enter and answers only a refusal of exactly that node within 900 ms (`FALLBACK_WINDOW`); anything else is dropped (debug trace). A repeat is dropped (the pending click is spent).
- F-2: no pointer fallback when the fused role is T3-untrusted or Inferred, or the node is secret: "can't activate that".
- F-3/F-4/F-5: the fallback locates strictly (`BackendOp::Locate.strict`): the window must be active (else `Stale`), the hit test runs on every engine (device-pixel engines too), a different node at the point is `Covered`, and hit-test errors refuse instead of failing open. Measured: Chromium `GetAccessibleAtPoint` at an element centre does not return the element, so on Chromium the fallback currently refuses with "Covered" (safe, not useful there).
- Runtime also scrolls and relocates once, then locates a second time after 40 ms and clicks only if the point did not move and the Enter is still current (else `Stale`, silent).
- F-6: the pointer position is read before and restored after a successful fallback click.
- F-7: success is silent (`Pending::Fallback`); stale is silent; covered/no-location/errors speak a short reason.
- F-8: doc-actor test `only_a_refused_click_asks_for_the_pointer_fallback_and_it_names_the_node` (Refused click emits it; refused Focus, Timeout and Gone do not); fake doc source gained `ScriptHandle::action_error`.
- Sender-name link: the plugin Link over the name span holds the name once (content only, node has no own name), test `a_plugin_link_over_a_name_span_holds_the_name_once`; speech-level double-speak not testable in the rig.
- Caveat: e2e `firefox-doc` covers the non-strict resolver click (PASS); `locate_cli` takes `LOCATE_STRICT=1` for the strict path (rig window is inactive, so it refuses). No automated Reader-to-runtime strict test beyond unit/fake tests; no live Telegram run.
