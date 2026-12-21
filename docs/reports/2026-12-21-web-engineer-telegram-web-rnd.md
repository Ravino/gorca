# Telegram Web A plugin R&D — DOM, ARIA and AT-SPI findings and plan

Date: 2026-12-21
Author: web-a11y-engineer
Scope: `gorca.telegram-web` first-party plugin (`plugins/telegram-web/**`) against Telegram Web A (`https://web.telegram.org/a/`), Firefox ESR on Linux, gorca v0.4.2.
Deliverable intended for: orchestrator; implementation splits to `wasm-engineer` (plugin manifest/guest) and `rust-engineer` (core/doc-source fixes), tests to `test-engineer`.

This report contains no account data, chat names, message text, session cookies or tokens. All probes used a private copy of a browser profile in a temporary directory; the copy was deleted after the investigation. The live session, live a11y bus, owner's profile and Firefox were not modified.

## 1. Method and evidence base

Three independent probes were used:

1. **Playwright** (project venv, Playwright 1.66.1, Playwright Firefox and Chromium builds from `/var/tmp/tg-pw-browsers`) with a disposable profile copy: authenticated page DOM, geometry, class changes, click/selection behavior, source inspection.
2. **Real Firefox ESR** (version 153) with a disposable profile copy in a private headless GNOME Shell session (`tests/shell/run_shell.sh`), Marionette for DOM, `/usr/bin/python3` + PyGObject Atspi for the Gecko AT-SPI tree, extents, states and actions on the same page.
3. **Real gorca daemon** (`/usr/local/bin/gorca`, v0.4.2, installed first-party addon `/usr/lib/gorca/addons/gorca.telegram-web`) in a private headless Shell with a mock SSIP speech server, private a11y bus, key injection, and the real pointer helper (`tests/parity/helper_world.sh` / gnome-shell extension v4) for pointer-dependent actions. `dbus-monitor` on the private a11y bus was used around one activation.

Telegram Web A source was also read read-only as untrusted reference at `/var/tmp/tg-tt-src` (selection toolbar, context menu, header menu, reply/quote, message/audio components). That tree was deleted with the temporary probe data.

Relevant gorca code inspected: `plugins/telegram-web/{manifest.toml,src/lib.rs}`, `crates/gorca-core/src/{vact.rs,doc_actor/translate.rs,doc_actor/mod.rs,plugin_port.rs,doc_actor/fuse.rs,runtime.rs,review/build.rs,browse/commands.rs}`, `crates/gorca-doc-source-atspi/src/{source.rs,fetch.rs,locate.rs,runs.rs}`, `crates/gorca-connector-atspi/src/fetch/{locate.rs,review.rs}`, `crates/gorca-shell-helper/src/{matcher.rs,client.rs}`, `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js`, `crates/gorca-model/src/{vact.rs,sem/role.rs,sem/codes.rs}`.

### Preconditions that affect any owner test

A clean v0.4.2 configuration has plugins disabled and synthetic/virtual-action reporting off. For the plugin and its virtual actions to run at all, the effective config must include:

```ini
[plugins]
enabled = true
synthetic = true

[vactions]
enabled = true

[report]
virtual_buttons = true
synthetic_structure = true
```

and the pointer helper (`gorca-helper` GNOME Shell extension) must be active for the `pointer` steps. The live probe with these settings showed:

- `plugin loaded id=gorca.telegram-web tier=FirstParty`
- `plugin scope opened app=firefox-esr doc=true plugins=1`
- the synthetic message action button present in browse output (`Меню сообщения, кнопка`), and the reply vaction declared.

If the owner's build does not have a newer manifest, the installed addon manifest was checked to contain ``show = "button"`` for the menu action. Any report about "nothing happens" should first verify these gates.

## 2. Sanitized DOM / ARIA / AT-SPI facts

Coordinates below are examples of shape/relative placement only; they are not account data.

### 2.1 Message rows and the text wrapper

- Message host: `.Message` containing `.message-content-wrapper` (and `no-selection`, `is-selected`, `is-in-selection-mode` variants applied on the root/list classes depending on state). Gecko prunes some wrapper layers such as `messages-container`/`message-date-group`; the Message node is exposed as a list/ListItem after the plugin patches it.
- `.message-content-wrapper` is a real container div. In the plugin manifest it is watch selector 10 and the right-click pointer target for the message menu vaction.
- Text inside messages is not exposed by Gecko as ordinary static text leaves in this tree: containers carry hypertext with U+FFFC and RunLayer splits it into synthetic `StaticText` run leaves. Those run leaves have `local: None`, `rec: None`, synthetic role, and are interleaved as `[run0, child0, run1, child1, ...]` under the real container. A virtual-action target that accidentally resolves to a run leaf/placeholder has no join key. This matters for section 3.3.
- The hover action strip is `.message-action-buttons` inside the message content area; it is not a persistent visually static menu button. The real message actions menu is opened by context-menu/long-press (`.MessageContextMenu`) or by selection/header menus.

### 2.2 Voice message controls

- Container: `.Audio` with `.toggle-play` button and sibling transcription controls.
- Play button: `button.toggle-play`, 48x48 CSS px, accessible role button, accessible name from label/title (`Воспроизвести`-style localized string), AT-SPI action `press`. Its children include `.play-pause-morph` and `canvas.tlottie-canvas`; the canvas is exposed as an image-ish node with action name `clickAncestor`.
- Transcribe: `div.Button.default.primary` (or button-like child) with icon `i.icon-transcribe`; role button, AT-SPI action `press`, but in the live tree its name length was 0 (icon is aria-hidden / no aria-label text exposed). It is clickable from DOM and AT-SPI `DoAction` succeeded.
- In one real Gecko probe the play button's AT-SPI component extents were `-1,-1,-1,-1` even though the DOM box was valid and `Action.DoAction` worked. Another visible node had valid extents. Gecko extents/`SHOWING` are not a reliable proxy for "clickable native control" here.
- The plugin's message menu vaction is declared with `primary = true`. Enter on a non-native descendant of a message (for example the audio canvas/duration/meta line or text line) therefore walks to the Message host's primary virtual action and attempts the menu pointer step.

### 2.3 Links, mentions and sender titles

- Real URL link: `<a class="text-entity-link word-break-all" href="https://..." target="_blank" data-entity-type="MessageEntityUrl">`. Gecko exposes role link, states include focusable/showing, action `jump`; live gorca Enter performed a native jump and log `doc_action_result action="click" ok=true result="ok"`. Multiline URLs have a bounding box whose center can fall in an inter-line gap, but the link action bypasses hit-testing; pointer fallback uses char-0 extents, which are inside line 1.
- Mention: `<a class="text-entity-link" dir="auto" data-entity-type="MessageEntityMention">` with **no href**. Gecko exposes role static/generic, no action (`actions = []`), and in multiple probes its AT-SPI extents were `[-1,-1,-1,-1]` even when the DOM box was visible and states sometimes included `SHOWING`. DOM `elementFromPoint(center)` hit the anchor, so visibility is real; only Gecko extents/action are unreliable.
- Sender title: `span.sender-title` has no native action; Gecko exposes it as generic/section. The plugin patches it to `SemRole::Link` (role 31). A patched role does not create a native AT-SPI action, so activation goes through pointer fallback.
- The plugin watch 14 (`class="message-title"` -> title leaf link) also matches `.message-title` inside `.EmbeddedMessage` reply/quote blocks. Those are not sender links and have no usable click action; patching them to Link directs Enter into a refused/pointer-fallback path.

### 2.4 Reply / quote block

- Real DOM: `.EmbeddedMessage[data-testid="embedded-message"]` (classes include `no-selection`, `is-quote`, `with-thumb`), with children `.embedded-text-wrapper`, `.message-text`, `.message-title`, `.embedded-sender-wrapper`, `.embedded-sender`, `.embedded-thumb`.
- It is a real clickable wrapper; Gecko exposes role `section`, action `click`, valid component extents in the probe. The React click handler calls the real `focusMessage(...)`/jump-to-reply path (in the tested same-chat case vertical scroll changed, e.g. ~4500 to ~4250 px). For private quotes it may show a notification instead; that is the web client's own behavior.
- It has no ARIA role, no href, no link/blockquote semantics. The current plugin has no watch for `EmbeddedMessage`; it only accidentally touches its inner `.message-title` through watch 14.

### 2.5 Selection mode and floating selection bar

- Telegram Web A has a real multi-select mode, entered from the real UI:
  - message context menu item `.MenuItem` with `role="menuitem"` and label "Select" (`toggleMessageSelection`), or
  - header More menu item "Select messages" (`enterMessageSelectMode`).
- In selection mode, `.Message` gets `is-in-selection-mode`; selected messages get `is-selected`. Clicking a message row toggles selection. `.message-select-control` is a decorative `div` with an icon; it is **not** an `<input type=checkbox>` and has no native checked state exposed through semantics.
- The selection toolbar is `.MessageSelectToolbar` with layout classes `with-composer` / `shown` (and `hidden` when inactive). Source CSS positions it absolutely at the **bottom** of the message column (above the composer gap). In the Playwright 1400x900 probe its box was `[557, 836, 652, 48]` — bottom-center of a 1400x900 viewport. No top-of-page selection modal was found in source or in this viewport.
- Toolbar contents: count text and real `div role="button" tabindex="0"` items with `aria-label`/`title` (delete, flag/report, download, copy, forward, etc., with `destructive` variants). Their click handlers are React onClick; keyboard shortcuts are capture listeners on the page: Backspace/Delete acts on selection, Escape exits, Ctrl+C copies. The toolbar does not have a menu role/name or a region wrapper in the DOM.
- The "management menu" the owner sees at the bottom may be either this bottom-docked selection toolbar or the header More menu/portal near the bottom in a narrow window; source shows header title click opens the profile side panel, not a management menu. This needs one clarification from the owner (see section 6).

### 2.6 Menus, chat header and profile

- Message context menu: `.MessageContextMenu` is watched and patched to `SemRole::Menu` (40), name `menu-message`; its `.MenuItem` children have real `role="menuitem"`, `tabIndex=0`, and Enter/Space key handlers. Gecko may expose action `click`/`clickAncestor` depending on the item; native activation needs live verification.
- Header "More" trigger: a real button with aria-label; opens `.HeaderMenuContainer` containing `.MenuItem` rows (Select messages, etc.). The wrapper is not watched by the plugin and may lack menu semantics.
- Chat title/header: `.chat-info-wrapper` (data-testid `chat-header-info`) with click/long-press handler opening the chat profile in the right column (`#RightColumn`, profile component). It is not watched or exposed as a button/link by the plugin; the child `h3.fullName` is patched to heading level 1 through vgroup 1.
- The current plugin watches `.Transition` (selector 20) and `.MessageContextMenu` (watch 17) only; it does not watch selection toolbar, header menu container, chat header info or right-column profile.

## 3. Root causes per owner issue

### Issue 1 — Message action button placement and clarity

Observed live output: the synthetic button appears as a separate `Меню сообщения, кнопка` stop after message content in ordinary single-message cases. The plugin also sets `primary = true` on the message menu vaction, so **the whole Message host is treated as the action**: Enter on any non-native part of a message (text, duration, audio canvas, quote) starts the menu action instead of doing nothing or activating the content. That is the confusing/random placement in practice: the action is not only the virtual button, it is also the message host's primary Enter path.

Secondary risk: synthetic buttons are inserted in `buttons_pass`/`structure_pass` as siblings after the host in the observed parent (`sender-group-container`). Single-message tests show the button after the host, but a multi-message group with inline keyboard buttons and quote descendants was not covered by a regression test; ordering must be asserted for all message shapes. The visible "in beginning/random" report may also come from a different/newer manifest build than the one probed, or from the message host primary firing before the synthetic button is reached in browse order.

### Issue 2 — Play / voice message says "Нет местоположения"

The play and transcribe buttons themselves are native AT-SPI buttons and work through `Action.DoAction` (`press`), as does the transcribe path. The failure is on the **non-native path**:

1. Enter on a voice-message container/descendant that Gecko does not expose as a native button (canvas/morph, duration/meta, transcript text, etc.) finds the Message host's `primary = true` menu vaction.
2. That vaction starts its pointer step targeting `.message-content-wrapper` (`vact_continue`).
3. The pointer step fails synchronously with `NoLocation` before any D-Bus call, as proven in issue 3 below. The user hears "Нет местоположения" while expecting playback.

Contributing facts: the play button's Gecko component extents can be `-1` even when the DOM is visible, so a pointer-fallback route for media controls is unreliable; the transcribe button has an empty accessible name; and the canvas child's `clickAncestor` action is not a usable native button activation. This is not evidence of CSS overlap/covered geometry at the DOM level (the buttons are real, visible 48x48/32x24 boxes); the blocking layer is the host primary vaction and Gecko action/extents behavior.

### Issue 3 — Links, @mentions and Enter

- URL links with `href` work natively via Gecko action `jump` (live `ok=true`), including multiline URLs; no plugin change is needed for them.
- @mentions (and hashtags) are `<a>` without `href`: Gecko exposes them as static/no-action; the plugin patches role Link but **role patching does not add an AT-SPI action**. Activation is refused by the AT-SPI source (`has_usable_action`) and falls through to pointer fallback. Gecko gives these nodes inconsistent/negative component and text extents and sometimes omits `SHOWING`, so pointer fallback fails with "Нет местоположения"/no location.
- Sender `.sender-title` spans are patched to Link the same way and have no native action; they take the same pointer fallback. Quote `.message-title` links (watch 14) are patched even though they are not links.
- **Proven virtual-action failure layer (decisive evidence):** in a private headless gnome-shell + helper_world run, Enter on the live synthetic `Меню сообщения` button produced:
  - `web_key BrowseActivate` at `19:26:49.859413`;
  - `gorca_vact: vaction run owner=gorca.telegram-web action=1 kind=2 steps=3,6,1 outcome="failed" error=NoLocation ms=0` at `19:26:49.859651` (0.238 ms later);
  - the private a11y bus `dbus-monitor` showed **no Firefox AT-SPI method calls** between Enter and the failure.

  Therefore the failure is synchronous inside `vact_continue`, before the pointer review task, connector `locate`, shell helper or any AT-SPI call. `vact_activate_button` had first resolved the host key (`web_key_of(doc, host)` succeeded, otherwise the error would be `Changed`). In `vact_continue`, the `Sub` target passed `vact_resolve_target` (node exists in subtree, non-secret, depth <= 8), so the only remaining synchronous `NoLocation` is `vact_node_key(doc, Ok(target))` -> `join.key_of(doc, target)` returning `None`: the resolved mirror node for `.message-content-wrapper` is not in the shared `WebJoin` map (or has a source without a joinable local/path). The exact cause inside the doc actor/join lifecycle (synthetic RunLayer leaf/placeholder selected by selector matching, or stale/recreated DocNodeId/missing join after re-render) cannot be identified without one instrumentation log in `vact_node_key`; it is not a pointer-helper or AT-SPI geometry failure for this action.

### Issue 4 — Popups, selection bar, chat title and menus

- Real objects exist and have real React behavior, but the plugin does not expose several of them:
  - selection toolbar `.MessageSelectToolbar` is not watched and has no toolbar/menu semantics; its buttons are real `div role=button` with labels, but keyboard/pointer activation must work through gorca's activation fallback;
  - header `.HeaderMenuContainer` and generic portal `.Menu` are not patched to `Menu` with a name (only `.MessageContextMenu` is);
  - chat title `.chat-info-wrapper` is not exposed as a button/action; it opens the right-column profile (`#RightColumn`), which is not exposed as a region;
  - message selection state is not reflected via the `Select` fact group on message list items.
- Menu items themselves already have real `role="menuitem"` and labels in DOM; the context menu wrapper is patched. The "bottom management menu" on activating a chat title in owner's report is not reproduced as title behavior in source: title click opens the profile panel; the header More button opens the header menu. What the owner sees may be the bottom-docked selection toolbar or a narrow-window menu placement; the plugin must handle real DOM popup/menu objects regardless of screen position, not assume a top/bottom layout.

### Issue 5 — Reply/quote access and jump to original message

- `.EmbeddedMessage` is a real clickable `section` with a working AT-SPI `click` action in Gecko; clicking it calls the web client's `focusMessage` jump/scroll path. The plugin does not watch `EmbeddedMessage`, does not expose a Blockquote role/name, and does not offer a jump action. Worse, watch 14 patches the quote's inner `.message-title` to `Link`, producing a link that has no native action and therefore fails like mentions.
- The correct contract-compliant fix is a real blockquote semantic wrapper plus a primary virtual action that invokes the host's real click (`Invoke`/click), or a labelled action button that invokes it; no synthetic DOM is needed. Private-quote behavior where the web client shows a notification instead of jumping is the web client's real behavior and should not be faked.

### Issue 6 — Selection/copy UX

- The web client already has a full real selection mode, real selected state and a real action toolbar. There are no native checkbox inputs to surface, and adding fake checkboxes would violate the synthetic-node rules.
- The plugin currently exposes none of the selection state (no `Select::On/Off`, no toolbar/menu names, no header menu/More entry semantics) and no explicit way for a keyboard/screen-reader user to enter selection mode other than the context menu/header menu (which are not fully exposed). Copy/delete/forward/flag actions are real toolbar buttons; their activation must work through native/ARIA action or pointer fallback, not synthetic actions.

## 4. Proposed changes

### 4.1 Plugin-side changes (manifest + guest; small/clear, for wasm-engineer)

`plugins/telegram-web/manifest.toml` and `src/lib.rs`:

1. **Message menu action**
   - Remove `primary = true` from vaction 1 on watch 3 (or set `primary = false`). Keep it as an explicit action shown as a button and in the actions menu. This immediately stops Enter on non-native message content (voice media, duration, quote, text) from starting a broken pointer menu action.
   - Keep `show = "button"` and use a clear action label/name (i18n, e.g. "Действия с сообщением" / existing `Меню сообщения`; keep consistent with docs). Verify placement after the end of the entire Message including inline buttons and quote content after core test; if core ordering is wrong for multi-message groups, fix core before changing plugin structure.
   - Keep the pointer target selector `class="message-content-wrapper"` only once core join resolution is fixed; do not work around the core join bug with a different node unless verified joinable in live probe.

2. **Reply/quote watch and action**
   - Add a selector/watch for `EmbeddedMessage` (class token match) mapping to `SemRole::Blockquote` (7), with a localized accessible name/description (e.g. "Ответ на сообщение" / "Цитата") or meaningful child text; expose the quoted sender/text as content.
   - Add a `[[vaction]]` on EmbeddedMessage, `kind = "open"` (or documented reply/open kind), label "Перейти к сообщению", `primary = true`, `show = "button"` optional, with a single `invoke` step targeting the host with class `click` (Gecko exposes action `click`, so no pointer step is required). Test that activation scrolls/focuses the original message in same chat and that private-quote notification is left to the client.
   - Exclude `.message-title` inside `.EmbeddedMessage` from watch 14's link patch (`title_leaf` / `message_title` guest code): only patch a message-title leaf when it is not inside an EmbeddedMessage ancestor (or restrict watch 14 selector/guest check to message sender titles). This removes the false link on quote sender titles.

3. **Message selection state and toolbar**
   - In `message_row` derive handler, read classes:
     - in selection mode (`is-in-selection-mode` on row/ancestor/root) set `Select` group (`group 6`) to `Select::On` when `is-selected`, `Select::Off` when in selection mode but not selected;
     - outside selection mode retract/reset the Select group (`Code`/unset) so list items are not falsely selectable/checked.
     Use existing facts API (`set_code` with group 6; values 1=Off, 2=On as defined in `gorca-model`). Watch class changes are already observed; ensure the plugin scope receives row class updates (watch 3 matches Message; checking class token changes).
   - Add watch for `MessageSelectToolbar` and patch `SemRole::Toolbar` (73) with a localized name when `shown`, and suppress/hide it when not `.shown` (patch role to presentation/generic or description only, according to plugin facts model) so hidden toolbar is not announced. Its real `.div-button` children already carry `role="button"` and `aria-label`/`title`; do not fabricate buttons, but verify names/actions and add a virtual click action only if native/ARIA action is missing after core check.
   - Do **not** expose `.message-select-control` as a fake checkbox. Either leave it decorative (hide via Presentation semantics if it is a noisy child), or, only if live AT-SPI/click verification shows its click bubbles reliably, patch it as a Checkbox bound to real selection state. The preferred contract-compliant representation is `Select` state on the Message listitem + real toolbar/menu actions.
   - Add watch/role for `HeaderMenuContainer` (and `.Menu` portal where feasible) -> `SemRole::Menu` (40) with localized name/context; existing `.MenuItem` rows already have `role="menuitem"`. Keep `.MessageContextMenu` as Menu; ensure menu items are reachable and activatable.
   - Add watch for `.chat-info-wrapper` / chat header info and a real action for "Открыть профиль" (invoke host click or pointer step targeting it, native click path if Gecko exposes it) and patch `#RightColumn`/profile as `SemRole::Region`/complementary with localized name. Do not create a fake management menu: header More menu and chat profile are separate real objects.
   - Add accessible name for the transcribe control if the plugin can label the real button node from its icon/class (e.g. "Расшифровать голосовое сообщение") without adding a synthetic node; likewise check play button already named. Prefer fixing the click/activation path in core for canvas/child targets over hiding media children.

4. **Mentions/sender links**
   - Keep role Link patching for `a.text-entity-link` without href and `.sender-title` (useful for quick navigation), but activation must be fixed in core locate/pointer fallback; plugin cannot add a native AT-SPI action to a static-role Gecko node. Do not add a pointer vaction per mention unless core geometry is fixed and tested; no fake nodes.

5. **Config/documentation**
   - Document the required `[plugins]`, `[vactions]`, `[report]` and pointer-helper prerequisites for Telegram features; update plugin docs/tests accordingly.

### 4.2 Core-side changes (for rust-engineer; needed for real failures)

1. **Virtual-action target resolution/join bug (highest priority; blocks all pointer vactions)**
   - Add diagnostics in `vact_node_key` failure: log action id, source/doc node id, whether target is synthetic/real, `NodeData.local`/source id, host key and `WebJoin::key_of` result; run once against the private probe shape or a unit fixture.
   - Root fix direction: a resolved `Sub`/`SubMatch` target used by a pointer step must be a real, joined node. Exclude synthetic RunLayer text runs (and placeholders with no local/join) from selector target resolution unless they can be mapped to a joined real ancestor; if a selector matches multiple nodes, pick a joined real node; re-resolve actions when children/classes/IDs or join entries change, analogous to the recent ancestor re-resolution in `doc_actor/translate.rs` (commit 5c78d53f). If a target cannot be joined, fail with a diagnostic state (`Changed`/`NotAvailable`) rather than silently generic `NoLocation`, and/or fall back to the joined host only if semantically valid for the action.
   - Add regression tests using the live-shaped hierarchy: `MessageList` -> sender group container -> `Message` -> `.message-content-wrapper` containing RunLayer synthetic runs + children, virtual button attached to Message, pointer action on wrapper. Assert the pointer step emits `PointerAtReq` with a joined key (or a clear non-NoLocation error), both on first render and after descendant/class updates.
   - Check join lifecycle on `SyncChildren`/`Reap`/detached-root reuse and `local` propagation for Gecko containers; ensure `resolve_vacts`' `Sub` mapping cannot point at a node whose `local` is absent or whose join was removed during the same batch. The observed failure happened at first menu activation after browse setup, so test both warm and fresh scope.

2. **Gecko AT-SPI geometry fallback for mentions/links/text anchors**
   - In `gorca-connector-atspi` locate (`locate_path`/`target_rect`) / `gorca-doc-source-atspi`, when a node is text-bearing and its component extents are invalid/`-1` (or `SHOWING` is inconsistent), query `Text.GetCharacterExtents(0, 1)` / range extents and use that rect for offset-0/char-0 targeting; do not reject solely on missing `SHOWING` if a valid character extents rect exists and the node is in the a11y tree. Keep component extents as the first source, and keep hit-test / target-point outside checks strict enough to avoid clicking wrong elements.
   - Prefer offset `Some(0)` for text anchors (already used by `pointer_click_node`); ensure `vact` pointer steps on text targets can request char-0 when component extents are unavailable. Consider `GetAccessibleAtPoint` descending into static/text runs so hit-test accepts the anchor itself when Gecko returns the text child; live hit-test at DOM center did return the anchor in the Playwright/AT-SPI probe, but the a11y node extents were negative.
   - Add connector/source tests with a fake Gecko-like node: states lacking `SHOWING`, component extents `-1`, valid Text character extents; assert `PointTarget::Window` generated from char rect and click target is within viewport; also test genuinely offscreen nodes still fail/scroll.

3. **Activation target and child controls**
   - For media/native controls, ensure Enter on a non-activatable child (canvas/morph/icon inside a native button) resolves to the native activatable button ancestor before considering a host virtual primary action. Live play/transcribe buttons worked when directly targeted; the canvas child with `clickAncestor` fell to refused/pointer path.
   - Remove/verify the dangerous combination of primary host vaction + non-activatable descendants (plugin removes `primary=true`; core should still avoid running primary host actions for descendants that are part of native controls).
   - Check menu items and `div role=button` click actions (context/header items, selection toolbar): if Gecko exposes `clickAncestor`/no action, ensure `Invoke`/`click` path or pointer fallback works; do not treat `doDefault`/empty action as usable. Verify `Action.DoAction` return handling in `has_usable_action` and document which Gecko action names are accepted.

4. **Synthetic button ordering**
   - Add a test for `buttons_pass`/`structure_pass` order with multiple messages in one observed parent, inline keyboard buttons, replies/quote descendants, and RunLayer leaves; assert the synthetic action button is emitted immediately after the complete host subtree and not before siblings/at an unrelated group boundary. Verify whether the observed inline button ordering in a group is caused by source sibling structure; if so, ensure plugin selector choice or core placement follows the message content end.

## 5. Tests and fixtures proposal

- Add sanitized HTML/DOM fixture(s) under `tests/web/telegram/` (or the existing web fixture layout) with no personal data:
  - message list with multiple messages in one group;
  - URL link with href, multiline link, mention without href, hashtag, sender title;
  - voice message with play/transcribe controls and canvas child;
  - reply/quote `EmbeddedMessage.is-quote` with inner `.message-title` and click handler recording jump;
  - selection mode: `.Message.is-in-selection-mode` + `.is-selected`, `.message-select-control`, `.MessageSelectToolbar.shown` with real role=button items and count;
  - `.MessageContextMenu` with `.MenuItem role=menuitem`, header `.chat-info-wrapper`, `#RightColumn` profile, `.HeaderMenuContainer` menu.
- Plugin tests: manifest/guest derive unit tests for roles Links, Blockquote, Toolbar, Menu, `Select` On/Off/retract, quote title exclusion, transcribe label. Add plugin fixture replay against manifest selectors.
- Core tests: virtual action `Sub` target joinability on Telegram-shaped tree with RunLayer runs; pointer step request/result; stale/re-render action re-resolution; synthetic button ordering; activation target from media child to button.
- Connector tests: Gecko-negative-extents/text-extents locate fallback, missing SHOWING tolerance with valid char rect, hit-test at text anchor, offscreen still rejected.
- Integration: private headless Shell + helper_world fixture (or existing e2e harness) covering menu button, quote jump, mention click, selection mode entry/toolbar, chat header/profile; assert no `VactionsNoLocation` sync failure.
- Acceptance checks per owner issue:
  1. synthetic action is after end of each message, clearly named, not triggered by Enter on message body;
  2. play/transcribe via native button or descendant works without "Нет местоположения";
  3. URL, mention and sender link activation works (native or pointer locate);
  4. context/header menus, selection toolbar and header profile exposed as real roles/names; no fake menu;
  5. quote is Blockquote/action and invokes real jump;
  6. selection state/toolbar/actions reflect real web client state; no fake checkbox.

## 6. Risks, open questions and blocked items

- **Exact join miss node**: proven synchronous `WebJoin::key_of`/`vact_node_key` failure for the resolved wrapper target, but the exact `DocNodeId`/source local and whether it is a RunLayer synthetic leaf, a placeholder, or a stale join entry requires the core diagnostic log/unit fixture. Core fix should not be guessed without that instrumentation.
- **Owner "top" selection bar**: source and 1400x900 Playwright probe show `.MessageSelectToolbar` docked at the bottom; the owner's "top floating bar/modal" may be a narrow-layout variant, a different popup, or the old build/config. Needs one clarification (viewport width/which action opened it) before treating it as a separate layout bug.
- **Live verification not completed** for: EmbeddedMessage `DoAction("click")` jump, menu item click/clickAncestor activation, selection toolbar button activation and keyboard shortcuts through gorca, header profile/right-column exposure. These are concrete follow-ups in a private session with a fresh disposable profile copy.
- **Auth/session**: authenticated probes used a copied profile; no credentials are stored in the repo. A fresh live verification requires a new disposable copy; 2FA/session expiry may block automated runs. Playwright/Firefox profile compatibility was sufficient only with the copied profile and Playwright Firefox build; no owner profile changes were made.
- **Chromium** Telegram Web A behavior was not separately probed (Firefox ESR is the primary target); plugin app-match includes Chromium, but core fixes should remain browser-agnostic, with Gecko-specific geometry fallback isolated in the connector.
- **Config gates**: with clean defaults the plugin/vactions/synthetic reporting are off; owner must have the documented config and pointer helper for pointer steps. Re-verify installed addon version/manifest before reproducing.
- **Temporary data**: all copied profiles, probe scripts, logs and raw snapshots were deleted after this report; no session data or credentials remain in the repo or report. No source files were modified and no commits were made.

## 7. Next handoff

1. `rust-engineer`: instrument `vact_node_key` join miss, fix real/synthetic target joinability and re-resolution, add core regression fixture; implement Gecko text-extents/SHOWING locate fallback and activation-child-to-button logic.
2. `wasm-engineer`: small manifest/guest changes — remove message `primary=true`, quote `EmbeddedMessage` Blockquote watch + invoke-click jump action, exclude quote titles from link patch, selection state/toolbar/menu/header/profile watches and labels, transcribe accessible name.
3. `test-engineer`: sanitized `tests/web/telegram` fixture + private-session integration coverage for menu, voice, mention/link, quote, selection, headers; verify config gates and pointer helper.
4. Orchestrator to clarify owner's "top" selection bar/viewport and which management menu is meant if the bottom toolbar repro does not match.
