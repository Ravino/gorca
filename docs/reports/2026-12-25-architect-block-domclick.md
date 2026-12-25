# Block DOM-click: generalizing DOM-click into an activation/event capability

Date: 2026-12-25
Author: architect
Status: design notes for ADR-0040 (`docs/adr/0040-web-activation-event-capability.md`); no code
implemented. Related decision row in `docs/decisions.md` (2026-12-25).
Intended readers: orchestrator; implementers `web-a11y-engineer`, `wasm-engineer`,
`rust-engineer`, `linux-platform-engineer`, `test-engineer`, `perf-engineer`; reviewer.

## 1. What was read and what the evidence says

### 1.1 Brief inputs (verified in the repo)

- `docs/reports/2026-12-21-web-engineer-telegram-web-rnd.md`: from Telegram Web A R&D, the
  decisive failure is not pointer geometry on the menu path but the synchronous
  `vact_node_key` join miss (`RND` §3 Issue 3, lines 119-124); @mentions/sender titles have
  no Gecko action and negative/unreliable extents (lines 66-72); the real Teact listener is on
  `document` (see clickables report below), so no AT-SPI action exists for message content or
  menu triggers.
- `docs/reports/2026-10-27-telegram-clickables-links-actions.md`: the delegation matrix proves
  Gecko exposes no action for `document`/`window`-delegated listeners; Chromium exposes
  `clickAncestor` on everything (precision ~0). It also records the existing L3 fallback
  (browse Enter on an operable node with no usable action → strict pointer click, F-1..F-8).
- `docs/reports/2026-10-27-web-clickable-editable-application.md`: `DEFAULT_ACTION` production
  (`web_attrs::DEFAULT_ACTION`), `click` vs `clickAncestor` engine mapping, editor-host role
  fix. Current data path: `crates/gorca-doc-source-api/src/web.rs:88-100`.
- `docs/reports/2026-10-12-web-source-layer.md` (§3, §4.3): CDP not viable for end-user Chrome
  (Chrome 136 default-profile refusal, slow); `chrome.automation` Chromium-only,
  policy-install; WebExtension has no a11y API in Firefox; native messaging limits
  (browser→host 4 GB, host→browser 1 MB); a WebExtension recomputing the tree is not a source.
- `docs/reports/2026-10-12-web-a11y-browsers.md` §4.8: extension is an optional accelerator
  over AT-SPI, plugs in as a transport-agnostic hints channel; not a replacement.
- `docs/reports/2026-12-23-architect-block080-plan.md` Q-4 (line 110): "DOM-click capability
  for href-less anchors/@mentions (Telegram): browser doc-source/connector action capability,
  fail-closed, scope-pinned, no DOM/HTML leakage into facts beyond click target" — this ADR is
  the design for Q-4.
- `docs/decisions.md:536-537`: 0.5.1 fixed doc-source path bridge, locate fail-closed policy,
  `report.actions_hint`, selection-mode ListItem; known limitation explicitly says href-less
  anchors/@mentions and sender titles remain unfixed because there is no connector DOM-click
  capability.

### 1.2 Current code state (as of 2026-12-25)

- `crates/gorca-core/src/vact.rs`: closed step set handled in `vact_continue`; `Invoke`
  supports only `ActionClass::Click` today (lines ~1387-1400; non-Click returns
  `NotAvailable`); `Keys` is `NotAvailable` (line ~1521); `vact_avail` gates pointer capability.
  `vact_node_key` (lines 1713-1790) now logs a join miss and accepts an attached non-synthetic
  node with `local` when `join.get(key)` is absent or owned by the same node; otherwise
  `Changed`.
- `crates/gorca-connector-atspi/src/fetch/locate.rs:1-15`: the resolver already accepts valid
  `Text` character extents when component extents are negative/inconsistent `SHOWING`, with
  the hit test still required. This closes part of R&D §4.2 item 2; the remaining mention
  problem (no object or no sane char rect on Gecko) must be re-probed in W-0.
- `crates/gorca-model/src/vact.rs:127-137`: `ActionClass` already declares Click, Press,
  Activate, Open, ShowContextMenu, Expand, Toggle, Select, Focus, Unknown — the vocabulary
  exists but is not wired through the source/executor.
- `crates/gorca-doc-source-api/src/caps.rs`: `SourceKind::{Atspi, Cdp, WebExt, Hybrid}` with
  `WebExt` reserved as TBD-S2 (unbuilt); `ActionCaps` has FOCUS/CLICK/SCROLL_INTO_VIEW/
  SET_CARET/SET_SELECTION; `JoinKeyCaps::{EXACT, HEURISTIC}` reserved.
- `crates/gorca-doc-source-atspi/src/source.rs:2548-2612`: `has_usable_action` accepts any
  non-empty action name except `doDefault`/`none`; Click executes `Action.DoAction(0)` only;
  there is no lookup by action name/index and no activation concept.
- `plugins/telegram-web/manifest.toml`: manifest version 3; vactions at lines 203-246 still use
  pointer steps for the message menu (right-click `sub-match 10`), reply (double-click
  `outside sub-match 10`) and profile (left-click host); the quote reply uses native
  `invoke click`; grants include `pointer`.
- `wit/gorca-ext-0.11/vactions.wit`: closed `step` variant, comment at line 80 says a new
  effect is a breaking bump; current package `gorca:ext@0.11.0`.
- `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js`: `KNOWN_CAPS` =
  `['capture','pointer','activate','clipboard']`; pointer methods with `not-after`, window
  guard/family, occlusion, hit test (ADR-0025). No new helper method is needed for this ADR.
- `tests/web/telegram/{a.html,a2.html,k.html,echo.html,run.sh}` and `tests/web/clickables/`:
  sanitized fixture worlds already exist; private headless shell is the only test venue.

### 1.3 Core insight

There are two different gaps that must not be conflated:

1. **Semantic activation gap:** the core has no verb for "activate this real node as the user
   would, by the best mechanism the source has". `invoke` is only engine action index 0 for
   Click; `pointer` requires coordinates and first-party coordinates are only derivable from
   engine extents; `keys` has no backend. Virtual actions therefore encode site-specific
   pointer choreography.
2. **Signal gap:** on many SPAs (React/Teact, Vue, jQuery), the actionable signal exists only
   in the page's JS listener registry, not in the accessibility tree (Gecko silent for
   delegated listeners; Chromium noisy). Engine action APIs and geometry cannot recover it.

The chosen design fixes (1) in the contract for every source, and (2) with an optional
first-party browser bridge that stays on the source side of the boundary. It does not add a
core app/browser special case and does not make plugins supply scripts, events or coordinates.

## 2. Options considered (expanded)

| Option | How it would work | Blockers | Verdict |
|---|---|---|---|
| Telegram-specific hack | Keep pointer steps + plugin CSS selectors; fix join/extents | Coordinates in plans (VS-5), no contextmenu/dblclick, fails on Chromium hit test and negative extents, no checkboxes/selection, not general | Rejected as target; W-1 keeps it as offline fallback |
| Core-side JS/DOM injection | Add CDP/Marionette/RDP attach in gorca; execute script | Chrome 136 blocks default-profile remote debugging; Firefox Marionette requires insecure loopback + system-access flag; RDP unstable; debugger infobar; no consent model | Rejected; test oracle only |
| Engine actions only | Wire `Action.GetName(i)` + more classes | Gecko has no action for delegated listeners, no contextmenu/dblclick; Chromium `clickAncestor` meaningless | Partial (W-1); insufficient alone |
| `chrome.automation` | Privileged extension API | Chromium-only, policy install, no raw event dispatch | Rejected as primary |
| WebExtension + native host (chosen) | Content script dispatches fixed recipes on a resolved element via native messaging to gorca | Untrusted `isTrusted=false`; browser install/signing/consent UX; frame/shadow limits | Chosen; optional, fail-closed, with trusted-pointer rung |
| Loopback WebSocket | Extension connects to gorca listener | Open local port, token/auth, web-origin attack surface | Rejected |
| Fake DOM nodes | Create an element/bridge node and click it | Violates ADR-0029; handlers may reject or operate on wrong node; owner forbids | Rejected |
| Auto-probe | Click and observe on live page | Irreversible side effects | Rejected |

No `/bakeoff` is proposed. Two measurement gates are recommended instead (W-0 recipes,
W-3 coordinate mapping); if a gate fails, that rung stays disabled and the contract remains.

## 3. Design details beyond the ADR

### 3.1 Activation request and source ladder

The doc-source/connector API gets one request: `Activate { node, activation: { intent,
verify?, trusted_only? }, deadline } -> ActivationOutcome { mechanism, delivered, verified }`.

Intent is semantic (Primary, DoubleClick, ContextMenu, Toggle, Select, Expand). The source
publishes `ActionCaps::ACTIVATE` plus an `ActivationCaps` detail (EngineActions,
EventDispatch, ExactPoint, Learned) and `BridgeState`. The mechanism ladder is fixed in the
source:

1. **Engine action** matching intent: `Action.GetName(i)` → class mapping
   (`click`→Click, `press`→Press, `jump`→Open/Activate, `activate`→Activate, etc.);
   `DoAction(i)` with the real index (G-4 completion of ADR-0028 §2.3). If Gecko says
   `clickAncestor`, dispatch on that node (engine already routes to the action owner); if
   nothing, continue.
2. **Bridge event dispatch** if `BridgeState::Ready`, origin permitted, target resolved to one
   real handle and all fail-closed checks pass.
3. **Bridge exact-point pointer** (W-3, off until measured): exact rect + in-page hit test,
   mapped by the connector using the document root's AT-SPI extents with a tolerance check,
   clicked by the ADR-0025 helper with `if_covered: Refuse`.
4. **AT-SPI geometry pointer** (existing L3).
5. Fail closed.

Pre-dispatch refusal can continue down the ladder within the same 150 ms request budget (no
bridge, origin denied, resolution ambiguous). Once an effect is delivered, a failure or
verification timeout never continues or retries. `trusted_only` skips rungs 1–2 (used only by a
policy setting, never by a plugin).

### 3.2 WebExtension boundaries (what the extension may and may not do)

- **May:** request optional host permission for the current tab origin on a user click of its
  toolbar action; inject one audited dispatcher function into the isolated world of the top
  frame via `browser.scripting.executeScript`; keep an in-memory `WeakMap` handle table;
  resolve a descriptor against the live DOM; return rect, visibility/hit flags and a small
  state snapshot; dispatch a closed recipe to a handle; report `inIncognitoContext`.
- **May not:** run on `<all_urls>` by default; inject into the main world; expose
  `window.postMessage`; use `eval`, `new Function`, `javascript:`; read page globals,
  frameworks or React/Vue internals (no `_reactRootContainer`; only DOM/CSSOM APIs);
  enumerate all listeners; install persistent capture listeners (except while learning is
  armed); send page text/HTML/attributes back; create or mutate DOM elements; attach debugger;
  read clipboard; touch hidden/private windows; use network.
- **Native host:** pin extension ID in `allowed_origins`/`allowed_extensions`; the daemon
  verifies host executable + uid over the private socket; protocol major version handshake;
  no network/D-Bus; exits with the browser's port.

### 3.3 Descriptor resolution (no tree mirror, no content)

The source builds a descriptor from attributes already in the mirrored web node
(`gorca-doc-source-api/src/web.rs`): tag, `id`, class tokens, ARIA role, bounded ancestor path
(≤ 4 levels, tag/id/class), sibling index, accessible-name hash (HMAC with per-install key).
The bridge resolves only if exactly one connected element matches and passes:
same origin as the granted session, connected in the same document generation, not
`disabled`/`inert`, not inside `aria-hidden=true`, non-empty visible rect, target or descendant
at a chosen point via `elementFromPoint`, not inside a password field. Handle = WeakMap token
(never a DOM attribute, never durable). On navigation/generation change handles are revoked.
When W-5 builds the WebExt source, exact join handles replace descriptor matching for those
documents; descriptor matching stays as the bridge-less-tree path.

Note: descriptor matching is deterministic data, not a plugin-supplied selector at dispatch
time; `SubMatch` selectors resolve in the mirror to a node first, then the source maps that
node to a descriptor/handle. This keeps "no arbitrary selector execution in the page" while
reusing existing `[[watch]]`/`[[vaction]]` selector ids.

### 3.4 Recipes: details and unknowns to calibrate in W-0

Linux/Firefox and Linux/Chromium differ in pointer/mouse event order and in which event
triggers `contextmenu` relative to `mousedown`/`mouseup`, and in whether
`dispatchEvent(new MouseEvent('click'))` triggers checkbox/link default activation versus
`HTMLElement.click()`. W-0 must record ground truth with a fixture page that logs
`type,isTrusted,button,buttons,detail,target` at document capture for real
helper/Playwright input, then compare candidate recipes. Recipes are frozen as versioned
tables in the extension and golden-tested. The ADR lists the expected shape; exact ordering is
a W-0 output, not guessed here.

Additionally W-0 must answer:

- Does the mention anchor expose a sane `Text.GetCharacterExtents` rect on Gecko (R&D said
  component extents -1; locate.rs fallback added since)? If yes, L3 may cover some mentions
  offline; if no, W-1 honestly reports mentions unavailable without bridge.
- Does Telegram's `handleContextMenu` require a `clientX/Y` computed from the target rect?
  (The bridge supplies coordinates on the synthetic event from the validated point; no
  coordinates are sent back or stored.)
- Does React 17+/Teact accept untrusted bubbling `click` on the element with correct `target`
  and `composed` path? (Expected yes for click; verify contextmenu/dblclick.)
- What happens when an event's `preventDefault` is called: report `cancelled`, still count as
  delivered; do not treat as failure unless verification fails.

### 3.5 Verification state and speech

- Source returns `delivered`, immediate target state snapshot and optional rect. Core starts
  a bounded verify wait only when verification is declared or derived by intent:
  Toggle/Select/Expand → target state change (`checked`, `aria-checked`, `aria-pressed`,
  `aria-selected`, `aria-expanded` through mirror events) within 300 ms default; ContextMenu/
  DoubleClick → new child/menu/window or plan's `await-node`; Primary → none unless declared.
- `State` timeout = `Failed(Unverified)` spoken "No effect" (new catalog entry in
  `vactions.msg`, en/ru; failure text, not a report field). `Children/Any` timeout with no
  `await-node` is logged/explained only; the normal pipeline remains authoritative.
- No new announcement is introduced by this feature, so no new `report.*` key is required;
  if implementation adds a status notice, apply ADR-0028 §2.2.1.

### 3.6 Learning design (W-4)

- Arm via an explicit command (no default binding) on the current target: bridge installs
  capture listeners for the closed set (`pointerdown`, `mousedown`, `mouseup`, `pointerup`,
  `click`, `dblclick`, `contextmenu`, `keydown`, `keyup`, `keypress`) on `document` in the
  isolated world, filtered to `event.composedPath().includes(handle)`. Auto-disarm after
  10 s or first accepted gesture. Records event type order, button, detail, key name and the
  deepest path node that equals target or an ancestor; discards coordinates and text.
- Saved recipe: `{ version, intent, events: [{type, button?, detail?, key?, phase?}],
  target_descriptor_hash, origin, learned_at }` in `$XDG_DATA_HOME/gorca/web-actions/` mode
  `0600`, per-origin files, bounded/size capped, clear command. No URL path/query, no names,
  no text; descriptor hash uses the install HMAC key.
- Replay only on the same origin and when the descriptor resolves; if the handle cannot be
  resolved, fail closed or use the default recipe only when intent matches a default (never
  guess). Refused entirely in secret/private/password/sensitive contexts and when private
  window flags are set/unknown.
- This is the only legitimate "learn listener" mechanism available to unprivileged
  WebExtensions (no listener enumeration, no debugger). Static DOM hints complement it.

### 3.7 Privacy and security mapping

| Rule | Effect |
|---|---|
| X-1/X-2 password nodes/subtrees | No descriptor, handle, resolve or dispatch; refused before bridge call; bridge also refuses inside `input[type=password]` |
| X-5 sensitive apps | App-level secret marks prevent doc scope activation; no bridge requests from marked scopes |
| X-6 system prompts | Same secret path; bridge not involved in prompt dialogs |
| X-10 private/incognito | Source sticky secret marks + extension `inIncognitoContext`; either true/unknown refuses; no learning |
| X-11 obvious secrets | Bridge carries no content, so no secret text can propagate; canary tests cover frames/logs/files |
| Q-4 no DOM leakage | Only match result, rect, flags, handle, closed enums cross the bridge; no HTML/attributes/text; logs carry origin hash/mechanism only |
| Scope pinning ADR-0031 SC-2 | Origin + doc generation match at request; revocation checked live; cross-origin frames opaque |
| VS-4/VS-5 ADR-0028 | Target signature unchanged since announcement; descriptor/handle bound to node; no coordinates from plugins; host-owned point only |
| No code execution | Closed protocol; no eval/Function/main-world; page cannot reach extension |
| Rate/audit | Existing run/pointer buckets + bridge 20/s burst 40; VS-9 audit line extended with mechanism/intent, no content |

### 3.8 Deadlines, backpressure, cancellation

- Resolve/dispatch request deadline 150 ms (same as existing steps); verify wait up to
  declared 50..=1500 ms; no whole-plan cap (owner QW-13). Bridge actor uses tokio timers; a
  late reply is dropped by `RunId`/`(doc, gen, rev)`; never blocks Reader/doc/app actors.
- One in-flight dispatch per doc; resolve queue bounded (8), duplicate resolves coalesced
  (latest-wins), stale resolves superseded on cursor/focus change. Over budget → `Busy`.
- Disconnect: `BridgeState::Stale`; pending fail at deadline; reconnect backoff ≤ 1 s while a
  granted tab exists; no user-visible spam (state visible in doctor/explain).
- Abort rules PA-1..PA-5 apply unchanged: any user key, focus/scope leave, action withdrawal,
  doc reset/generation change, scope close; any failed re-check cancels before dispatch.

## 4. Integration walk (current surfaces)

- **Browse Enter (VA-P1)** → `doc_action_result` path: operable node with no usable engine
  action → unified activation (`Primary`) instead of only pointer fallback. With bridge, a
  patched Link on an href-less anchor dispatches through the page; without bridge, pointer
  fallback as today.
- **Virtual action step** → new `activate` step (W-2b) or existing `invoke` for native
  actions. Telegram migration once WIT 0.12 lands:
  - menu: `activate(sub-match 10, context-menu, verify children)` + `await-node(11)` + `focus awaited`
    (or keep pointer step as fallback rung; ladder handles it);
  - reply quote: `invoke(host, click)` (already native in Gecko) or `activate(host, primary)`;
  - sender/mention links: `activate(host, primary)` (primary on Enter only if no native link);
  - profile: `activate(host, primary)`;
  - selection row: `activate(host, select, verify state)`; toolbar buttons: `activate(awaited, primary)`;
  - checkbox-like native input: L0 press/click; custom `aria-checked`: `activate(toggle, verify state)`.
- **Virtual buttons**: presentation leaf (ADR-0029) → same plan; host/real node target only;
  never a synthetic node to bridge. Buttons remain visible under `report.virtual_buttons`.
- **Synthetic containers**: no actions, never targets; unchanged.
- **Selection/checkbox model**: real state through facts (`Select`); no unbacked fake checkbox;
  a first-party virtual checkable leaf backed by the real host action/state is allowed by the
  later 2026-12-25 ruling (`2026-12-25-architect-virtual-checkbox.md`, ADR-0029 r2 / ADR-0028
  r5 / ADR-0040 r2); custom row toggles verified via mirror state.
- **Chooser/commands**: `actions.perform`/`ChooserEffect::RunCommand` use the same executor
  and grants; no default bindings; no new mode.
- **Graph/content/experience**: no content facts or experience events from activation; learned
  recipes are action data only, never checkpoints/maps/labels.

## 5. Slice matrix (ownership, disjoint paths, exits)

| Slice | Work | Paths / agents | Depends | Exit evidence |
|---|---|---|---|---|
| **W-0** | Recipe ground truth, descriptor feasibility, mention extents re-probe, coordinate mapping probe; fixtures | `tests/web/events/**`, `tests/web/telegram/**`, reports; web-a11y-engineer, test-engineer, perf-engineer | — | Report with tables; Go/No-go W-2/W-3; no production behavior change |
| **W-1** | Activation unification (engine-only ladder + L3); `Invoke` ActionClass wiring/G-4; Telegram R&D 4.1 fixes; synthetic button order; regression tests | `crates/gorca-doc-source-api/**`, `gorca-doc-source-atspi/**`, `gorca-connector-atspi/**`, `gorca-core/src/vact.rs`, `plugin_port.rs`, `plugins/telegram-web/**`, tests; rust-engineer, wasm-engineer, test-engineer | — | Telegram menu/quote/selection/toolbar/profile private-session pass; mentions explicitly listed unavailable offline |
| **W-2a** | `gorca-webbridge` binary, daemon socket actor + BridgeState, extension skeleton + pinned IDs, native manifest install/uninstall/status, fake bridge, protocol | new `crates/gorca-webbridge/**`? (or `gorca-daemon` module + `crates/gorca-web-bridge` host), `contrib/webbridge/**`, config keys; rust-engineer, web-a11y-engineer, test-engineer | W-0 Go | Fake-bridge deadline/disconnect/queue tests; no page injection yet |
| **W-2b** | Resolve/dispatch MVP, recipes, verification, ladder insertion, WIT 0.12 `activate`+grant, manifest 4, schema 14 `[webbridge]`, optional host permission UX, Telegram migration | extension + host + source + WIT + plugin; web-a11y-engineer, wasm-engineer, rust-engineer, test-engineer | W-2a | Telegram mention/sender/menu/selection/checkbox matrix; refusal/privacy gates; flag-off identical |
| **W-2c** | Hardening, canaries, fuzz, audit/explain, doctor, docs, signing/package | tests, docs, packaging; test-engineer, perf-engineer, reviewer, tech-writer | W-2b | Reviewer pass; metrics §6 ADR recorded incl. failures |
| **W-3** | Exact-point trusted pointer: rect/point verification, document-root mapping, helper click, `isTrusted` test | connector locate/sink + extension rect + settings; linux-platform-engineer, web-a11y-engineer, test-engineer | W-2b + W-0 mapping | Mapping accuracy gate across scaling/zoom; gate off by default until pass |
| **W-4** | Learned recipes: arm/record/replay, command, storage, clear, canaries | core command + bridge actor + extension recorder + source storage; rust-engineer, web-a11y-engineer, test-engineer | W-2b, owner Q-4 | Key-only/hover recipe success; zero excluded-context bytes |
| **W-5** | WebExt full source/exact join (TBD-S2), per-frame grants/all_frames, shadow DOM policy | doc-source WebExt + bridge + extension; web-a11y-engineer, rust-engineer | W-2b | Cross-origin frame matrix; exact identity |
| **W-6** | Source-neutral activation for AccessKit/Newton; upstream proposals | connector API + upstream notes; architect, linux-platform-engineer | W-1/W-2 | Design note + upstream issues; no core special cases |

Suggested order: W-0 → W-1 (quick wins, shippable alone) → W-2a → W-2b → W-2c; W-3/W-4/W-5
after W-2c unless owner prioritizes W-3 earlier; W-6 ongoing design.

## 6. Test and fixture plan

- **Recipe/unit:** versioned recipe tables; event-order golden tests in Playwright/private
  Firefox ESR & Chromium; default-action matrix (`dispatchEvent` vs `.click()`) for checkbox,
  radio, button, href, href-less anchor, role=button/menuitem, custom div; `preventDefault`
  cases.
- **Fixture corpus (`tests/web/events/`):** direct and delegated listeners (root, body,
  document, window), pointerdown-only, mousedown-only, click-only, dblclick, contextmenu,
  keydown-only; href-less anchors; checkbox/radio/switch and aria-checked custom; selection
  rows and toolbar; disabled/inert/aria-hidden/hidden/overlap; duplicate-matching elements;
  password field; open and closed shadow DOM; same- and cross-origin iframe; `isTrusted`
  checker; navigation/link; menu portal opened on contextmenu.
- **Telegram replay:** extend sanitized `tests/web/telegram` fixtures (no account data) with
  mention anchor, sender title, context menu, selection row/toolbar, quote, voice controls;
  private headless Shell + real Firefox ESR + dev extension + fake speech; assert handler
  invocation and absence of wrong-node activation, no DOM creation by bridge.
- **Fake bridge tests (testkit):** scripted latency/hang/crash/disconnect, malformed/oversize
  frames, out-of-order replies; assert deadlines, queue bounds, coalescing, RunId/gen drops,
  no actor stalls.
- **Privacy canaries:** plant unique strings in page text/accessible names/URL paths; assert
  zero bytes in bridge frames, logs, explain, audit, learned files; secret node and X-10
  private window produce zero bridge calls; learning armed on secret refuses; no persistent
  listeners assertion (runtime counter in extension test build).
- **Security:** fuzz protocol; descriptor ambiguity/spoofing; page monkeypatching
  EventTarget in main world has no effect on isolated world dispatcher; extension cannot be
  messaged from page; ungranted origin no injection; host ID pin; rate limits.
- **No live session:** all browser tests use private headless Shell, disposable profile
  copies, unique runtime dir; never touch owner's browser or live a11y bus. Playwright/Firefox
  builds already exist under `/var/tmp/tg-pw-browsers` per R&D; tests must use private temp
  profiles and clean up.

## 7. Open risks and questions

- **R-1 `isTrusted` pages.** DOM dispatch is untrusted; some sites may ignore events. L2
  exact-point pointer is the answer but needs W-3 mapping proof (Wayland fractional scaling,
  zoom, chrome height). Keep L2 off until measured; never forge trust.
- **R-2 Recipe drift.** Browser updates or framework checks can change accepted events; recipes
  need versioned goldens and retest on browser upgrades. Verification catches no-effect cases.
- **R-3 Descriptor ambiguity.** A DOM attribute set may match multiple elements or be absent
  (no class/id). Fail closed by design; W-5 WebExt source/exact IDs reduce misses. Some pages
  will remain unactivatable; report as honest limitation.
- **R-4 Extension distribution friction.** Firefox AMO unlisted signing and Chromium install
  path remain owner/CI work (Q-7); without an easy install path, users get W-1 only.
- **R-5 Page-side interference.** Pages can remove elements, attach capture listeners,
  preventDefault, or be mid-animation; refusals/unverified outcomes must be clear and safe.
- **R-6 Frames/shadow DOM.** W-2 handles top frame/open DOM only; cross-origin frames and
  closed shadow roots fail closed until W-5. Telegram Web A main UI is top frame; embedded
  widgets may be outside.
- **R-7 Privacy of learning.** Even event-name/timing recipes are behavioural metadata; keep
  opt-in, local, text-free, revocable, excluded contexts zero, and never feed `gorca-exp`.
- **R-8 Native host peer trust.** Same-uid local processes can connect to sockets; mitigate
  with 0600 runtime socket, SO_PEERCRED uid check and executable allow-list (shell-helper
  model), not a security boundary against same-uid malware (same as session bus).
- **Open questions Q-1..Q-9** are listed in ADR-0040 §9; the blocking ones for W-2 are Q-1/Q-2
  (consent/default), Q-3 (tiers), Q-7 (Chromium distribution); W-3 needs Q-5; W-4 needs Q-4.

## 8. Immediate handoff

1. **Orchestrator:** accept ADR-0040 or collect owner answers Q-1..Q-8; schedule W-0 then W-1.
2. **web-a11y-engineer + test-engineer:** W-0 private-session measurement (recipes, default
   actions, mentions extents, coordinate mapping, Telegram fixture) before any bridge code.
3. **rust-engineer + wasm-engineer:** W-1 activation unification + engine action classes +
   Telegram R&D 4.1 fixes (no bridge needed); keep existing pointer fallback behavior.
4. **After W-0 Go:** W-2a transport + extension skeleton, then W-2b dispatch MVP and WIT 0.12.
5. **Reviewer:** review ADR and W-0 report for fail-closed/consent/privacy claims before W-2b.
