# W-2a/b Web Bridge prototype + Telegram Web A emulator

Date: 2026-12-25
Author: web-a11y-engineer
Scope: first-party WebExtension (isolated-world dispatcher), native-messaging host + bridge
daemon prototype, local sanitized Telegram Web A emulator, unit + browser E2E tests, docs.
No core/plugin crates or `plugins/telegram-web/**` were edited. No commit.

## Isolation and live-session safety

- All browser runs used `tools/webbridge-sandbox.sh`. It creates a unique Xvfb display
  (`:N`, N in 200..899; verified with `xdpyinfo` for 1920x1080 before launch), runs the child
  under `env -i` with private HOME/XDG_*/TMPDIR under `/tmp/gorca-wb.XXXXXX`, private
  session+system `dbus-daemon` sockets, no `WAYLAND_DISPLAY`, refuses `:0/:1` and
  `/run/user/1000`, starts each process in its own session, and kills only recorded process
  groups on exit (then deletes the tree). The E2E scripts also assert
  `GORCA_WEBBRIDGE_SANDBOX=1`, private DISPLAY/XDG/DBUS/HOME, and no WAYLAND_DISPLAY before
  launching a browser.
- Verification: `tools/webbridge-sandbox.sh --verify-only -- bash -c '...xdpyinfo...'` printed
  `DISPLAY=:255`, `XDG_RUNTIME_DIR=/tmp/gorca-wb.2WaKb9/run`,
  `DBUS=unix:path=/tmp/gorca-wb.2WaKb9/run/bus`, `WAYLAND=<unset>`, `dimensions: 1920x1080`.
  After the full test run no `gorca-wb.*` dirs, no sandbox browsers/hosts remain (other agents'
  Xvfb :97-:99 untouched).
- No owner Firefox profile/session, Telegram network, live display or live a11y bus was used.
  Only the local sanitized HTML emulator served on `127.0.0.1` was tested. (The earlier
  non-isolated prototype window was my `headless=False` Chromium run; it closed and no process
  or temp file remains.)

## Files

- Extension: `contrib/webbridge/extension/src/{content.js,background.js}`,
  `extension/manifests/manifest.{chromium,firefox}.json`,
  `extension/tools` -> `contrib/webbridge/tools/build_extension.py` (builds normal and `--test`
  variants; pinned Chromium key/ID `kegjemngccbbnpafcjalhainckbniakg`, Firefox ID
  `gorca-web@gorca.local`).
- Host/daemon: `contrib/webbridge/host/gorca_webbridge_protocol.py` (proto 1 framing,
  validators, descriptor/name-hash helpers, token bucket), `gorca_webbridge_daemon.py`
  (`BridgeDaemon` actor prototype: handshake, origin consent, deadlines, pending bound 8,
  one in-flight dispatch, rate bucket 20/s burst 40, content-free counters, test-only frame
  tap), `gorca-webbridge` (native messaging host relay, Python stdlib), `gorca-webbridge-install`
  (`install|uninstall|status` writing user-level native manifests; explicit only).
- Emulator/tests: `tests/web/telegram/emulator/{emulator.html,edge.html,README.md}`,
  `contrib/webbridge/tests/{e2e_common.py,test_protocol_daemon.py,test_e2e_chromium.py,test_e2e_firefox.py,test_e2e_consent_chromium.py}`,
  sanitized results in `tests/web/telegram/emulator/results/*.json`.
- Docs: `contrib/webbridge/README.md`, `docs/user-guide/webbridge.md`,
  `contrib/webbridge/tools/run_tests.sh`, `tools/webbridge-sandbox.sh`.

## Protocol and extension design (summary)

- Framing: 4-byte LE length + JSON; max 64 KiB; native host enforces 1 MiB browser direction.
- Handshake: extension `hello {proto:1, extension_id, browser, version, private, origins}`;
  daemon `hello_ack {ok, name_salt, enabled}` or `ok:false` (`VersionMismatch|Forbidden|Private`)
  then close. Extension ID pinned; origins from browser `permissions.getAll()`; permissions
  updates pushed.
- Commands: `resolve {origin, descriptor, intent, deadline_ms}` -> `resolved {handle, rect,
  flags, state}`; `dispatch {handle, recipe}` -> `dispatched {delivered, cancelled, focused,
  state, rect}`; `release`; `invalidate`; `ping`; `status`. Intent closed
  (`primary|double_click|context_menu|toggle|select|expand`), recipe closed
  (`click|double_click|context_menu|toggle|select|expand`).
- Descriptor: `{tag, id, classes[], role, ancestors[<=4], sibling_index, name_hash}`; no
  selectors/HTML/text; name_hash = sha256(salt + NUL + normalized aria-label/title) computed
  locally in both source/test and dispatcher. Exactly one match required; opaque handle
  `h_`+128 bits in isolated-world `Map` (never a DOM attribute), bound to origin + document
  generation; re-checked on dispatch (connected, unique match same element, secret/password,
  disabled/inert/aria-hidden, visible on screen, elementFromPoint hits target/descendant).
- Extension injects `content.js` on demand with `scripting.executeScript` (isolated world,
  top frame only); no persistent content script, no page listeners (`content.js` has no
  `addEventListener`), no eval/new Function/postMessage/DOM creation/mutation/network.
- Fixed recipes verified in both engines (see results): click
  (`pointerover, pointerenter, mouseover, mouseenter, pointermove, mousemove, pointerdown(0,1),
  mousedown(0,1), focus, pointerup(0,0), mouseup(0,0), click(detail=1)`); double_click
  (`click(detail=1)` then press(detail=2)+`click(2)`+`dblclick(2)`); context_menu
  (`pointerdown(2,2), mousedown(2,2), contextmenu(2,2), pointerup(2,0), mouseup(2,0)`);
  toggle/select/expand use click. All synthetic events have `isTrusted=false`; `preventDefault`
  => `delivered=true, cancelled=true`; no retry.
- Two-key consent: browser optional host permission (production manifest; toolbar action calls
  `permissions.request`) + gorca `[webbridge] enabled=false` default. Test-only build pre-grants
  localhost; production build does not connect without permission (test below).

## Test results (all run via sandbox)

Command: `contrib/webbridge/tools/run_tests.sh` (also `node --check` on both JS sources; build
smoke). System Chromium 156 via Playwright (headless, system `/usr/bin/chromium`) and system
Firefox ESR 153.8.0 via WebDriver BiDi (`webExtension.install` temporary addon, `script.evaluate`).

- `test_protocol_daemon.py`: **21/21 OK** — framing/size/JSON errors, descriptor validation and
  name hash, origin patterns, hello validation, forbidden reply keys, token bucket, handshake
  rejections (version/ID/private), disabled default zero frames, activate happy path order
  resolve/dispatch/release, secret zero frames, origin denied then permissions update,
  extension error/bad reply, deadline timeout, late reply ignored, pending queue bound Busy,
  one in-flight dispatch Busy, rate limit, malformed frame closes + reconnect, disconnect
  pending + Stale, release/invalidate, host relay native<->socket, installer
  install/status/uninstall.
- Chromium E2E: **2/2 handshake/hygiene, 16/16 emulator matrix, 17/17 edge matrix OK**,
  128 frames captured and scanned; 0 content fragments.
- Firefox ESR E2E: same **2/2, 16/16, 17/17 OK**, 128 frames scanned.
- Consent E2E (production build, no host permission): **1/1 OK** — extension loaded,
  `permissions.getAll().origins == []`, daemon connections=0, frames_in=0, frames_out=0, state
  not READY, page untouched.
- Sandbox temp: each run uses its own local `/tmp` profile; Firefox `user.js` disables telemetry/update/
  safe-browsing/captive-portal; no network calls from fixtures.

Intents proven on both browsers:
- `primary`: three-dot `.message-action-button` opens `.MessageContextMenu`; menu item Select;
  href-less `span.text-entity-link` `@mention` (document-level delegated click handler);
  `.EmbeddedMessage` quote; voice transcribe empty-name `div[role=button]`; toolbar
  copy/delete buttons; edge click sequence and focus.
- `select`: menu Select enters selection mode, `.Message` row click toggles `.is-selected`,
  `.MessageSelectToolbar-count`/toolbar visibility update; decorative `.message-select-control`
  fails closed (`AriaHidden`, no fake checkbox).
- `context_menu`: row contextmenu opens `.MessageContextMenu`; Reply menu item sets reply state;
  button=2 events and `preventDefault` -> cancelled.
- `toggle`: native `#select-all` checkbox (`checked=true/false` in snapshot, selection state
  reflected), custom `role=checkbox aria-checked` pin toggle, `button.toggle-play`
  `aria-pressed=true/false`.
- `expand`: `aria-expanded` false->true in snapshot.
- `double_click`: click(detail=1), click(detail=2), dblclick(detail=2); emulator double-click
  reply handler fires.

Fail-closed proven (both engines): hidden -> NotVisible; inert -> Inert; aria-hidden ->
AriaHidden; disabled -> Disabled; password/secret-marked -> Secret; covered -> Covered;
offscreen -> NotVisible; duplicate descriptor -> Ambiguous; secret flag -> zero frames;
ungranted origin -> Denied zero frames; missing/released/invalidated/removed handle -> Stale;
changed attributes -> Changed zero handler calls; origin mismatch at extension ->
OriginMismatch; sender title descriptor (5 ancestor levels) -> Ambiguous by design (bounded
ancestor path <=4; prerequisite for W-5 exact handles).

Privacy: canary `CANARY_TEXT_DO_NOT_LEAK_7f1e` and page labels absent from all captured
frames; daemon captures only closed data; static hygiene forbids page listeners/eval/network/
DOM mutation in content.js and eval/DOM reads in background.js.

## Exact core hook needed (not edited)

- `crates/gorca-doc-source-api/src/caps.rs`: add `ActionCaps::ACTIVATE` (`1<<5`),
  `ActivationCaps`, `BridgeState` (ADR-0040 §2.2); `SourceKind::WebExt` already exists.
- `crates/gorca-model/src/doc.rs:187` (`DocAction`) / `crates/gorca-doc-source-api/src/request.rs:34`
  (`DocRequest::Action { reply: Reply<()> }`): add `DocAction::Activate(Activation)` or a
  `DocRequest::Activate` with `Reply<ActivationOutcome>` (`mechanism`, `delivered`, `verified`);
  `ActivateIntent` already exists in `crates/gorca-model/src/vact.rs:267`.
- `crates/gorca-doc-source-atspi/src/source.rs` (`~2214`, `~2692` action handling): after L0
  engine action refusal and before pointer fallback, build descriptor from `web_attrs`
  (`TAG`, `DOM_ID`, `CLASS`, `XML_ROLES`, ancestors/sibling index, name hash with bridge salt),
  skip secret/private scope, call bridge `activate(origin, descriptor, intent)`, map
  `BridgeError`/outcome to `SourceError`/audit mechanism. No browser name in core.
- Bridge actor + config: new daemon module/crate implementing the `BridgeDaemon` API
  (`wait_ready`, `resolve`, `dispatch`, `activate`, `release`, `invalidate`, `ping`, `status`,
  `snapshot`) on `$XDG_RUNTIME_DIR/gorca/webbridge.sock` (0600, SO_PEERCRED + host allow-list),
  `[webbridge] enabled = false` (schema 14 exists in config save tests but no `[webbridge]`
  table yet), `gorca webbridge install|uninstall|status` wrapping the installer; production
  Rust binary `/usr/libexec/gorca/gorca-webbridge`.
- `crates/gorca-core/src/vact.rs:1733`: `VActStep::Activate` currently emits
  `DocAction::Invoke(a.intent.action_class())` and waits `VactWait::ActivateEngine`; route the
  new activation request through the source ladder with `VactWait::Activate` verify window
  (`within_ms` 50..=1500), no retry, audit `mech=`/`intent=`.
- Plugin `web-events` grant + manifest 4 remains wasm-engineer/WIT slice.

## Limitations / risks

- Python host/daemon are prototypes (no Cargo crate/xtask change); Rust host + packaging/signing
  (Q-7) are needed for release. Same-uid local-process threat model applies (R-8).
- `isTrusted=false` fails on trust-checking pages; L2 exact-point pointer (W-3) not implemented.
- Top frame/open DOM only; cross-origin iframes and closed shadow roots fail closed (W-5).
- Descriptor ambiguity: bounded <=4 ancestors makes Telegram sender titles fail closed;
  exact join handles (W-5) needed. No W-4 learned recipes or hover intent (Q-9).
- `activeTab` is declared for toolbar origin grant (minor deviation from ADR's "nativeMessaging
  + optional host_permissions only"); optional_host_permissions list is localhost +
  web.telegram.org in the prototype; general origin UX awaits Q-7.
- Per-origin permission prompt UI not automated in headless; consent test proves no-grant
  no-connection. Private/incognito refusal is unit-tested at daemon and coded in background,
  not E2E (temporary addons do not run in incognito by default).
- State verification in this prototype is a dispatch snapshot + test assertions; core
  mirror-driven `Verify` wait and plugin grant are W-2b/W-1b work.
