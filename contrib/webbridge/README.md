# gorca Web Bridge (W-2a/b prototype)

First-party WebExtension + native-messaging host + local bridge prototype implementing the
activation capability of ADR-0040 (`docs/adr/0040-web-activation-event-capability.md`).
It lets gorca perform a **semantic activation intent** on a real DOM node (menu button,
href-less `@mention`, selection row, context menu, native/custom checkbox, quote, voice
button) by dispatching a fixed, audited event recipe from the extension's isolated world.

The bridge is an optional accelerator over AT-SPI; the core never names a browser or recipe
(WA-9), and plugins never send selectors, coordinates, text or scripts (WA-2, VS-5).

## Components

| Path | Role |
|---|---|
| `extension/src/content.js` | Isolated-world dispatcher: descriptor -> opaque handle in an in-memory `Map`, target checks, fixed recipes, state snapshot. No page text in replies, no DOM mutation, no page listeners, no `eval`, no main-world injection. |
| `extension/src/background.js` | Native messaging port, handshake, per-origin permission checks, on-demand injection (`scripting.executeScript`, top frame only), reply relay. |
| `extension/manifests/` | Chromium MV3 (`service_worker`, pinned `key` -> ID `kegjemngccbbnpafcjalhainckbniakg`) and Firefox MV3 (`background.scripts`, gecko ID `gorca-web@gorca.local`). |
| `host/gorca_webbridge_protocol.py` | Closed proto-1 framing, validators, descriptor/hash helpers, token bucket. |
| `host/gorca_webbridge_daemon.py` | Python prototype of the bridge actor, kept for the prototype tests; production uses the Rust `gorca-webbridge` crate. |
| `host/gorca-webbridge` | Python prototype native host; production is the Rust `gorca-webbridge` binary installed at `/usr/libexec/gorca/gorca-webbridge` and built from `crates/gorca-webbridge/src/bin/gorca-webbridge.rs`. |
| `host/gorca-webbridge-install` | Python prototype installer; production is `gorca webbridge install|uninstall|status`, never run by package post-install. |
| `tests/` | Unit tests (`test_protocol_daemon.py`) and private-sandbox E2E tests (`test_e2e_chromium.py`, `test_e2e_firefox.py`, `test_e2e_consent_chromium.py`). |
| `tests/web/telegram/emulator/` | Sanitized local HTML replica of Telegram Web A DOM (no account, no network) + results. |

## Build and run

```sh
python3 contrib/webbridge/tools/build_extension.py --out contrib/webbridge/dist   # normal
# test-only variant with localhost host permissions pre-granted:
python3 contrib/webbridge/tools/build_extension.py --test --out /tmp/gorca-wb-ext
contrib/webbridge/tools/run_tests.sh                                               # all checks
```

- **Extension load:** Chromium/Chrome: `chrome://extensions` -> Developer mode -> Load unpacked
  `dist/chromium` (Chrome 137+ blocks `--load-extension` for branded builds; enterprise policy or
  Web Store is the shipping path, Q-7). Firefox: temporary add-on via `about:debugging` or
  signed unlisted AMO package.
- **Native host manifest:** `contrib/webbridge/host/gorca-webbridge-install install --browser firefox,chromium --home ~`
  writes `~/.mozilla/native-messaging-hosts/com.gorca.webbridge.json` and
  `<chromium-user-data-dir>/NativeMessagingHosts/com.gorca.webbridge.json` (default
  `~/.config/chromium`; pass `--chromium-user-data-dir` for Chrome/Playwright profiles).
  Chromium reads user-level hosts from `<user-data-dir>/NativeMessagingHosts` (verified against
  system Chromium 156).
- **Browser tests *only* through `tools/webbridge-sandbox.sh`**: creates a unique Xvfb display,
  private `env -i`, private HOME/XDG/TMP and private D-Bus pair, refuses live `:0/:1`/
  `WAYLAND_DISPLAY`/`/run/user/1000`, kills only recorded process groups, deletes the tree.
  The E2E scripts additionally assert the sandbox env before launching a browser.

## Protocol v1 (closed, data-only)

Frames: 4-byte little-endian length + UTF-8 JSON object; max 64 KiB (native host also enforces
the 1 MiB browser bound). Handshake: extension sends
`{v:1,type:"hello",proto:1,extension_id,browser,version,private,origins}`; daemon replies
`{v:1,type:"hello_ack",proto:1,ok,name_salt,enabled}` (or `ok:false,error` for
`VersionMismatch|Forbidden|Private|Malformed` and closes). Major mismatch refuses.

Commands daemon -> extension:
- `resolve {id, origin, descriptor, intent, deadline_ms}` ->
  `resolved {id, ok, handle, rect, flags, state}` (or `{ok:false,error}`)
- `dispatch {id, handle, recipe, deadline_ms}` ->
  `dispatched {id, ok, delivered, cancelled, focused, state, rect}` (or error)
- `release {id, handle}` -> `released`; `invalidate {id}` -> `invalidated`; `ping` -> `pong`;
  `status` -> `status_reply`. Extension pushes `{type:"permissions", origins}` on change.

`intent` is closed: `primary|double_click|context_menu|toggle|select|expand`; `recipe` is closed:
`click|double_click|context_menu|toggle|select|expand` (daemon maps intent to recipe).
`flags`: `visible,onScreen,hitTest,disabled,inert,ariaHidden,password,secret,focusable,covered`.
`state`: `checked,ariaChecked,ariaExpanded,ariaSelected,ariaPressed,activeElement`
(`self|descendant|other|none`) — no text/HTML/attributes/names.

Errors are a closed enum (`NotFound, Ambiguous, Denied, NotPermitted, OriginMismatch, Private,
Secret, Disabled, Inert, AriaHidden, NotVisible, Covered, Stale, Changed, BadDescriptor,
BadHandle, BadRecipe, BadIntent, Malformed, FrameTooLarge, Busy, Unsupported, Timeout,
Disconnected, NotReady, NotEnabled, VersionMismatch, Forbidden, RateLimited, NotInjected,
Internal`).

### Descriptor and handle

`descriptor = {tag, id?, classes[], role?, ancestors[<=4]{tag,id?,classes[]}, sibling_index,
name_hash}`. The extension matches only if exactly one element matches (never a CSS selector from
gorca; `id` lookup or tag scan + field comparison). `name_hash = sha256(salt + "\0" +
normalize(aria-label || title || ""))`; only `aria-label`/`title` are read locally and hashed,
never sent. The salt comes from `hello_ack` (prototype: per daemon run; production: per-install
HMAC key). Matching elements must pass: origin match, connected, descriptor still unique and
unchanged, not secret (`input[type=password]`, `autocomplete=current-password/new-password`,
`data-gorca-secret`), not disabled/inert/`aria-hidden`, visible non-empty rect on screen, and
`elementFromPoint` at a point inside the rect returns the target or a descendant (else Covered).
Handle = `h_` + 128 random bits, kept in `Map` in the isolated world (never a DOM attribute),
bound to origin and document generation; re-checked on dispatch.

### Fixed recipes

- **click** (used by `primary` and as the base for `toggle|select|expand`):
  `pointerover, pointerenter, mouseover, mouseenter, pointermove, mousemove,
  pointerdown(0,1), mousedown(0,1), focus (focusable, preventScroll), pointerup(0,0),
  mouseup(0,0), click(0,0,detail=1)`.
- **double_click**: hover + press(detail=1)+click(1) + press(detail=2)+click(2)+dblclick(2).
- **context_menu**: hover + `pointerdown(2,2)`, `mousedown(2,2)`, `contextmenu(2,2)`,
  `pointerup(2,0)`, `mouseup(2,0)`.
- **toggle/select/expand**: click recipe; caller verifies state through the mirror.
Events are synthetic (`isTrusted=false`), `bubbles/cancelable/composed/view` set, coordinates
taken from the validated in-page hit point (never from gorca). `preventDefault` reports
`delivered=true, cancelled=true`; no retry and no double activation. Native checkbox/link
default actions fire on dispatched `click` in both Chromium 156 and Firefox ESR 153.8 (verified).

## Consent, security, privacy

- **Two-key per-origin consent plus the plugin grant:** (1) browser optional host permission for
  the origin, requested by the toolbar action (`permissions.request`); (2) gorca
  `[webbridge] enabled = true` (default `false`), plus the plugin `web-events` grant now required
  for an `activate` step or effect (first-party T2 only; manifest version 4) — without it the
  source refuses the bridge rung. The shipped manifests list only `https://web.telegram.org/*` in
  `optional_host_permissions`; the test build pre-grants localhost for the private fixture tests.
  The production build does not connect without granted host permissions (verified by
  `test_e2e_consent_chromium.py`: zero connections and zero frames). `activeTab` is declared so
  the toolbar action can read the current tab origin for the permission prompt (prototype
  deviation from the ADR's "nativeMessaging + optional host permissions only"; report this to
  the reviewer). Revocation is checked on the next accepted request; a request already past
  resolve can still dispatch within the 150 ms window (no origin re-check at dispatch).
- **Fail closed:** secret/password/disabled/inert/aria-hidden/hidden/offscreen/covered/ambiguous
  targets produce zero dispatch frames; stale/changed handles are refused; private
  (`incognitoContext` / `private:true` hello) is refused by daemon and background; secret flag is
  refused before any frame; unknown origin is refused before any frame. No automatic probing.
  Source-side pre-dispatch checks cover password roles and exposed secret attributes; a
  descriptor-only resolve (no text) may reach the extension, which refuses password/
  autocomplete/`data-gorca-secret` targets at resolve before any dispatch.
- **No page access by the bridge:** isolated world only, top frame only, on-demand injection,
  no page listeners (content.js contains no `addEventListener`), no `eval`/`new Function`/
  `postMessage`/DOM creation/mutation, no network/D-Bus in host; host logs nothing. Frames are
  validated against forbidden content keys and the E2E tests scan all captured frames for
  canaries and page labels (absent).
- **Host/socket trust:** socket 0600 under 0700 dir; daemon checks `SO_PEERCRED` uid and
  executable/script allow-list (`gorca-webbridge`); extension ID pinned; browser native manifests
  pin `allowed_extensions` / `allowed_origins`. Same-uid local processes remain outside the
  threat model (ADR R-8).
- **Limits:** deadlines (150 ms default, 1..1500 ms accepted), up to `max_connections` 8
  concurrent extension connections (Firefox and Chromium coexist; requests routed to a matching
  ready connection and pending work bound to its owning connection), `max_pending` 8, one
  in-flight dispatch per connection, token bucket 20/s burst 40, reconnect backoff ≤1 s in
  background only while granted origins exist, no retry.

## Emulator and results

`tests/web/telegram/emulator/emulator.html` is a sanitized structural replica of Telegram Web A
(no account, no Telegram network, pseudonymous data): `.Message` rows, decorative
`.message-select-control` div+svg (`pointer-events:none`, `aria-hidden=true`), three-dot
`.message-action-button` and `contextmenu` -> `.MessageContextMenu` with `role=menuitem` items,
selection mode classes `.is-in-selection-mode`/`.is-selected`, `.MessageSelectToolbar` count and
batch buttons, native `#select-all` checkbox, custom `role=checkbox aria-checked` pin toggle,
voice play (`button.toggle-play`) and empty-name transcribe `div[role=button]`, href-less
`span.text-entity-link` `@mention` with a document-level delegated click handler,
`.EmbeddedMessage` quote, and double-click reply. `edge.html` covers event order, `isTrusted`,
`preventDefault`, native/custom checkboxes, `aria-expanded`, and fail-closed cases.

Results (identical for Chromium 156 and Firefox ESR 153.8; sanitized JSON in
`tests/web/telegram/emulator/results/`): 16/16 emulator checks and 17/17 edge checks pass on both,
plus handshake/static hygiene and consent checks. Intents proven: `primary` (menu button, menu
item, mention, quote, transcribe, toolbar buttons), `select` (selection row + menu Select),
`context_menu` (row -> menu -> Reply), `toggle` (native checkbox, custom checkbox, voice
`aria-pressed`), `expand` (`aria-expanded`), `double_click` (reply). `select`/`toggle`/`expand`
share the audited click recipe; state verification uses the snapshot and DOM assertions.
These W-2a results predate the integration must-fix round and were **not rerun** on the current
worktree; current coverage is protocol/actor tests, fake AT-SPI source activation, core
verification tests and the host relay binary, not a full live or emulator end-to-end run of the
wired bridge.

## Integration with gorca (implemented in W-2)

The Rust implementation lives in `crates/gorca-webbridge` plus the doc-source/core seams:

1. **`gorca-doc-source-api`**: `ActionCaps::ACTIVATE`, `ActivationCaps`, `BridgeState`, the
   source-neutral `Activation`/`ActivationOutcome` types, `DocAction::Activate`, and the
   `ActivationBridge` port. The bridge protocol is data-only.
2. **`gorca-doc-source-atspi`**: builds the structural descriptor from allowed web facts
   (`tag`, `id`, `class` tokens, `aria` role, up to four ancestors, sibling index, salt-based
   name hash) and runs the fixed ladder: secret/private/X-10 fail-closed precheck (native/non-web
   documents are not privacy-gated; unknown-privacy web documents are refused before L0) → engine
   action by `Action.GetName(i)` → bridge resolve+dispatch (only when the action holds the
   `web-events` grant and a ready bridge matches browser/origin) → pre-dispatch refusal returns
   `NoMechanism` for the core's pointer fallback. A post-dispatch failure never retries or falls
   back.
3. **`gorca-webbridge`**: daemon bridge actor on `$XDG_RUNTIME_DIR/gorca/webbridge.sock` (0600,
   `SO_PEERCRED` uid + host executable allow-list, protocol v1 handshake, pinned extension IDs,
   origin grants, up to 8 concurrent connections, 8-request bound, one in-flight dispatch per
   connection, 20/s burst 40 token bucket, 150 ms resolve+dispatch budget, content-free counters,
   `Stale` on disconnect), the Rust native-messaging relay host binary, and the explicit manifest
   installer.
4. **Core (`gorca-core/src/vact.rs`, `doc_actor`, `browse`, `review`, `commands/mouse`)**: all
   activation surfaces (browse/elements Enter, review activation, mouse item clicks and context
   menu, plugin `activate` steps and virtual checkables) route through the source-neutral
   `DocAction::Activate` ladder, record the `engine|dispatch|pointer` audit mechanism, and
   implement the declared verify kinds: `state` (default for `toggle`/`select`/`expand`, 300 ms;
   explicit `verify = state`), `children`, `focus-or-window` and `any` (scope snapshot over the
   declared window), plus exact expected state for checkables. A timeout speaks "No effect" once;
   state is never retried or flipped optimistically.
5. **Config and CLI**: schema 14 `[webbridge] enabled = false` (restart-scoped, forced off in
   safe mode / shadow mode); `gorca webbridge install|uninstall|status` writes only user-level
   native-messaging manifests and never edits browser profiles. With the setting off the daemon
   creates no socket and behavior equals the no-bridge path. Tests cover protocol validity,
   fake-socket actor behavior, fake AT-SPI source activation, core/virtual-checkable verification
   and the host relay binary.

## Limitations / risks

- DOM dispatch is untrusted (`isTrusted=false`); pages that check it need L2 trusted pointer
  (W-3, not implemented). Top frame/open DOM only; cross-origin iframes and closed shadow roots
  fail closed (W-5). Learning (W-4) and hover intent (Q-9) not implemented.
- Descriptor ambiguity: ancestor paths are bounded to 4 levels, so very deep matches (e.g.
  Telegram sender titles five levels below `.Message`) fail closed as `Ambiguous` until exact
  handles (W-5). Name matching uses only an explicit accessible name hash against aria-label or
  title; matching facts the extension cannot carry fail closed.
- `gorca webbridge status` reports the explicit native-messaging manifests; live daemon
  snapshot/counters are available through the `BridgeHandle` API with content-free counters, but
  a `gorca doctor webbridge` CLI surface that queries the running actor is still a packaging /
  diagnostics follow-up.
- Per-origin permission request via toolbar click needs browser UI interaction and was not
  exercised in headless tests; test builds pre-grant localhost. The shipped manifests list only
  `https://web.telegram.org/*`; a general release still needs the origin-grant UX/Q-7
  distribution decision and extension signing.
- Verification implements `state`, `children`, `focus-or-window` and `any` in the core (mirror
  state or scope snapshot over the declared window; exact expected state for checkables); W-0
  real-input recipe ground truth remains a goldens follow-up.
- Source-side secret checks use password roles and exposed secret attributes; the extension
  independently refuses password/autocomplete/`data-gorca-secret` targets at resolve, so a
  descriptor-only resolve (no text) can be sent before that refusal. Revocation is not re-checked
  at dispatch (a request already past resolve can dispatch within the 150 ms window).
- The W-2a emulator E2E checks predate the integration must-fix round and were not rerun; there
  is no full live or emulator end-to-end claim for the wired bridge yet.
- Private/incognito is covered by daemon/fake-extension unit tests, source X-10 tests and
  background code; not E2E because temporary extensions do not load in incognito by default.
- Browser E2E tests remain only for private sandboxes (`tools/webbridge-sandbox.sh`); never run
  them against the live display/profile.
