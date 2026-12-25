# ADR-0040: Web activation and event-dispatch capability (generalizing DOM-click)

- **Status:** Proposed (r1, 2026-12-25; **r2 amendment 2026-12-25**, §10: virtual checkable
  controls, `show-as.checkbox`, WIT 0.12 timing). Design only; no code is implemented by this ADR.
- **Date:** 2026-12-25
- **Deciders:** architect (contract, layers, security/privacy, slices); owner for Q-1..Q-8 in §9;
  orchestrator for slice order and whether W-3 ships before or with W-2.
- **Amends:** ADR-0028 (adds one semantic effect, `activate`, to the closed step set; keeps
  `invoke` as the engine-native action only; extends the executor state machine and audit line),
  ADR-0029 (synthetic nodes may host actions but can never be activation targets; virtual
  buttons map to real observed handlers), ADR-0032 (new step shares PA-1..PA-5 abort rules,
  per-step deadlines and the tier table), ADR-0025 (reuses the helper pointer as the last rung
  of the activation ladder and as the exact-point trusted path; no new helper method required),
  ADR-0002 (adds a second local sidecar class, `gorca-webbridge`, with the same no-network /
  private-socket / deadline discipline), ADR-0035 (unifies Enter, `review.activate`,
  `mouse.left_click_item`/`right_click_item` and virtual buttons on one activation request),
  ADR-0039 (the browser add-on channel begins as an activation capability; no facts or content
  enter through it in this ADR; L0/L1 contracts apply), ADR-0031 (per-origin scope and
  generation binding extend to the bridge), ADR-0019/0026/0020 (WIT 0.12, manifest version 4,
  packaging/signing of the extension and native host), ADR-0012 (new binary and extension paths).
- **Related:** `docs/reports/2026-12-25-architect-block-domclick.md` (full design notes, source
  walk, slice matrix, test plan); `docs/reports/2026-12-21-web-engineer-telegram-web-rnd.md`;
  `docs/reports/2026-10-27-telegram-clickables-links-actions.md`;
  `docs/reports/2026-10-27-web-clickable-editable-application.md`;
  `docs/reports/2026-10-12-web-source-layer.md`;
  `docs/reports/2026-10-12-web-a11y-browsers.md`;
  `docs/reports/2026-12-23-architect-block080-plan.md` Q-4; `docs/decisions.md:536`.
- **Milestones:** W-0 measurement; W-1 fast minimal (no bridge); W-2 Web Bridge MVP
  (DOM dispatch); W-3 exact-point trusted pointer; W-4 learned recipes; W-5 WebExt identity and
  frames/shadow DOM; W-6 beyond web / upstream contracts.
- **WIT / manifest / config:** one breaking bump `gorca:ext@0.12.0` adds the `activate` step
  and (r2) `show-as.checkbox`, landing with W-1b (§10); manifest version 4 adds `show =
  checkbox`, the `activate` effect and (at W-2b) the `web-events` grant; config schema 14 (next free after 0.10.0's schema 13) adds
  `[webbridge] enabled = false` (preview flag) and bridge diagnostics.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-25 | Proposed. Generalizes the Telegram-specific "DOM-click" workaround into a source-owned activation contract: semantic `activate` step in the closed effect set, Web Bridge (WebExtension content script + native-messaging host) that dispatches fixed event recipes on resolved real DOM nodes, opt-in learned recipes from real user gestures, exact-point pointer through the helper, fail-closed/consent/privacy rules, W-0..W-6 slices. |
| r2 | 2026-12-25 | Owner challenge: virtual checkable controls (ADR-0029 r2, ADR-0028 r5). WIT 0.12 adds `show-as.checkbox` together with `activate` and can land in W-1b; checkable activation uses `activate` with state verification; native checkboxes stay native; selection facts unchanged. |

## 1. Context

### 1.1 The owner's request

The Telegram Web plugin has been carrying a site-specific "DOM-click" workaround: pointer
steps with CSS selectors (`plugins/telegram-web/manifest.toml:203-246`), plus a core fallback
that clicks an operable node with the helper pointer when the engine exposes no action. The
owner wants this generalized into a **contract-compliant event/action capability for web
content and beyond**: learn or simulate the JS events a real mouse/keyboard would produce
(`click`, `mousedown`, `pointerdown`, `contextmenu`, `dblclick`, `keydown`, ...), so href-less
@mentions, sender titles, message menu buttons, selection rows, checkboxes and similar controls
activate as a real user's mouse would; and virtual buttons/actions map to **real DOM handlers**,
never fake objects.

### 1.2 Why the current paths fail

- **Engine action APIs are insufficient for delegated apps.** Gecko reports a click action only
  when the element itself has a listener (`LocalAccessible::GetActionRule`; `click` for
  `click`/`mousedown`/`mouseup`, `clickAncestor` on descendants). Chromium reports
  `clickAncestor` on everything. Telegram's Teact registers one `click` listener on `document`
  (see 2026-10-27 clickables report §1.1): Firefox lists **no action at all** on message content,
  mentions, sender titles and menu triggers; Chromium's `clickAncestor` has ~0 precision.
  `DoAction` only dispatches a click — never `contextmenu`, `dblclick` or key handlers
  (`refs/firefox/accessible/generic/LocalAccessible.cpp:1983-1990`; private research note).
- **AT-SPI geometry is unreliable where a handler exists.** Gecko returns negative component
  extents and inconsistent `SHOWING` for visible href-less anchors/mentions (R&D report §2.3);
  Chromium's `GetAccessibleAtPoint` does not return the element at its centre (clickables report
  F-3/F-4). The I-1 pointer fallback therefore fails on exactly the nodes that need it.
- **The vact executor never reached the pointer for the Telegram menu.** The proven failure was
  synchronous in `vact_node_key` (`join.key_of` miss → `NoLocation` before any IPC; R&D §3
  Issue 3). The diagnostic and an attached-local key fallback are now in
  `crates/gorca-core/src/vact.rs:1713-1790`; the Gecko character-extents fallback is in
  `crates/gorca-connector-atspi/src/fetch/locate.rs:1-15`. They improve the fallback but cannot
  make `DoAction` exist or dispatch `contextmenu`.
- **Hover and keyboard-only handlers are invisible.** Telegram's hover action strip and
  composer shortcuts (Ctrl+Up) show that some commands are pointer-hover or key events; the
  closed step set already has `hover` and `keys`, but the bridge is where exact hover geometry
  and in-page key/keyboard semantics can be produced without guessing.
- **Plugins must not name coordinates or inject code.** ADR-0028 VS-5 forbids a plan supplying
  coordinates; the plugin API cannot execute JS (WASM guest, WIT 0.11). The capability must
  belong to the source/connector layer, not to core special cases or plugin code.

### 1.3 What prior art and the existing system already say

- **Browser source reports (2026-10-12):** AT-SPI tuned is the source of record; a WebExtension
  content script is an *optional accelerator* for what AT-SPI cannot express — never a
  replacement; the user requirement is "flawless Firefox out of the box". A browser bus for
  add-on facts is reserved (ADR-0022/0031/0039), `SourceKind::WebExt` exists in
  `crates/gorca-doc-source-api/src/caps.rs` but is **not built** (TBD-S2).
- **Automation protocols are not a user path:** CDP is slow and Chrome 136+ refuses
  `--remote-debugging-*` on the default profile; Firefox Marionette requires
  `-remote-allow-system-access` and an unauthenticated loopback port; Firefox RDP is unstable;
  `chrome.automation` is Chromium-only and policy-install only. They stay test oracles.
- **Native messaging is the available browser↔process channel:** browser→host up to 4 GB,
  host→browser 1 MB, length-prefixed messages (MDN, cited in web-source-layer §4.3); commands
  from gorca are tiny. WebSocket on loopback would expose a local port and needs auth — rejected.
- **Existing contracts to preserve:** "never fake objects" (ADR-0029: synthetic nodes are model
  nodes only, never sent to a connector); plugin plans are data, no plugin code at activation
  (ADR-0028 VS-2); Enter/Space rule VA-P1; pointer is first-party only (ADR-0028 §2.4, ADR-0032
  §4.5); no artificial step/time caps, per-step deadlines and abort rules PA-1..PA-5 (ADR-0032
  §4.1); owner verbosity rule (every new spoken announcement is a `report.*` field, ADR-0028
  §2.2.1); privacy X-1..X-11 (ADR-0002 §6.2, X-10 implementation note).

## 2. Decision

The capability is a **source-owned activation request**, not a DOM-click script and not a
plugin feature. The core and plugins express a semantic intent (`primary`, `context-menu`,
`toggle`, `select`, ...) on a real observed target; the document/app source fulfils it by the
best mechanism it has, in a fixed ladder, and reports which mechanism ran. The web mechanism is
an optional first-party **gorca Web Bridge**: a WebExtension content script plus a native
messaging host that resolves a real element and dispatches a fixed, audited event recipe; a
trusted-pointer rung uses the existing ADR-0025 helper only when the bridge can supply exact,
cross-checked geometry.

### 2.1 Capability layers

| Layer | Mechanism | Where | Availability | Tiers | Role |
|---|---|---|---|---|---|
| **L0 Engine action** | AT-SPI `Action.DoAction(i)` looked up by `Action.GetName(i)`; AccessKit action | existing connector/doc source | present | existing `act` | native links, buttons, fields, menu items; unchanged, generalizes `ActionClass` beyond Click |
| **L1 In-page event dispatch** | gorca Web Bridge: content script resolves the real element, dispatches a fixed event recipe | `gorca-webbridge` host + extension (W-2) | extension installed, origin granted, bridge enabled, plugin grant `web-events` | T2 first-party only in r1; T3 never initially (Q-3) | href-less anchors/@mentions, sender titles, context menus, `div[role=button]`, custom selection rows, checkboxes/switches, hover-only controls |
| **L2 Exact-point trusted pointer** | bridge returns element rect + `elementFromPoint` hit test; connector maps to window/AT-SPI coordinates using the document root; helper clicks the real point | ADR-0025 helper + bridge (W-3) | L1 + helper `pointer` cap + `mouse.enabled` | T2 first-party only | pages that check `isTrusted`, native default actions, drag, double-click, keyboard-focus side effects |
| **L3 AT-SPI geometry pointer** | existing resolver: component/char extents + strict `GetAccessibleAtPoint` + helper | existing ADR-0025 | helper `pointer` | T2 | last rung; offline fallback when no bridge |
| **L4 Automation protocols** | CDP `Input.dispatch*`, Marionette/WebDriver BiDi, Playwright | test/private-session harness only | never shipped | — | oracle, recipe goldens, fixture tests |
| **L5 Beyond web** | same activation request fulfilled by files/artifacts/AccessKit/Newton; upstream contract proposals | W-6 | future | — | "and beyond": one core verb for every source |

**Ladder for an `activate` step (source-owned):**
1. engine-native action matching the intent (L0), if the live object exposes it;
2. bridge event dispatch (L1), if connected, origin permitted, target uniquely resolved and
   target checks pass;
3. bridge exact-point pointer (L2), if enabled, measured, helper and policy allow it;
4. AT-SPI geometry pointer (L3), if policy allows and strict hit test succeeds;
5. otherwise fail closed with a closed error (`NotAvailable`, `Changed`, `Covered`,
   `NoLocation`, `Secret`, `Unverified` — see §2.7).

The ladder is **per intent**, not universal: `ShowContextMenu` has no L0 in Gecko; `Toggle` may
prefer L0 on a native checkbox and L1 on a custom control; `Focus` stays the existing `focus`
step. A plan cannot select a rung, event type or coordinate (WA-3). `explain` and the VS-9
audit line record rung and intent, never text or names.

### 2.2 Contract shape (paper only)

```rust
// gorca-doc-source-api (shared with connector API for non-document sources; names indicative)

/// What the user asked to happen, not how.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivateIntent {
    Primary,       // left click / press / activate
    DoubleClick,
    ContextMenu,   // right click / menu key / long press
    Toggle,        // checkbox, radio, switch, aria-pressed
    Select,        // list/menu/tab item selection
    Expand,        // disclosure / tree item / combobox
    // W-4 may add Key(KeyChord) for learned key-only recipes; never text.
}

/// Explicit post-condition; default is derived from intent (see §2.6).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verify {
    None,
    State { within_ms: u16 },        // checked/selected/pressed/expanded changed on target
    Children { within_ms: u16 },     // new node/window/menu appeared in scope
    FocusOrWindow { within_ms: u16 },
    Any { within_ms: u16 },          // any observable mirror change
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Activation {
    pub intent: ActivateIntent,
    pub verify: Option<Verify>,      // None = intent default
    pub trusted_only: bool,          // policy gate for L2 (never supplied by a plugin)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivationMechanism {
    EngineAction { index: u16, name_class: ActionClass },
    EventDispatch { recipe: RecipeId, learned: bool },
    ExactPoint,
    PointerFallback,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivationOutcome {
    pub mechanism: ActivationMechanism,
    pub delivered: bool,             // source ran the effect without transport refusal
    pub verified: Option<bool>,      // Some(true/false) when verification was declared/derived
}

bitflags! {
    pub struct ActionCaps: u8 {
        const FOCUS            = 1 << 0;
        const CLICK            = 1 << 1;
        const SCROLL_INTO_VIEW = 1 << 2;
        const SET_CARET        = 1 << 3;
        const SET_SELECTION    = 1 << 4;
        // New: the source accepts Activate requests with a semantic intent.
        const ACTIVATE         = 1 << 5;   // engine or source-level activation ladder
    }
}

// DocAction gains: Activate(Activation), and existing Click/ClickAnnounced stay for compatibility.
```

- **Doc source / connector:** `DocRequest::Action` and `BackendOp::Action` carry the intent; the
  source advertises `ActionCaps::ACTIVATE` plus a detail enum
  (`ActivationCaps::{EngineActions, EventDispatch, ExactPoint, Learned}`) and a `BridgeState`
  (`Absent | Connecting | Ready { proto } | Denied | Stale`). The core never names a browser,
  extension or recipe (WA-9).
- **Virtual actions (WIT 0.12, W-1b per r2):** the closed `step` set gains
  `activate(activation-step)` and `show-as` gains `checkbox` (ADR-0028 r5, ADR-0029 r2) where
  ```wit
  enum activate-intent { primary, double-click, context-menu, toggle, select, expand }
  record activation-step {
    target: step-target,
    intent: activate-intent,
    verify: option<verify-spec>,   // none/state/children/focus-or-window/any + within-ms 50..=1500
  }
  ```
  `invoke(target, action-code)` remains **engine-native action only** (G-4 completed for the
  classes `ActionClass` already declares at `crates/gorca-model/src/vact.rs:127-137`).
  `pointer`, `hover`, `keys`, `await-node`, `focus`, `scroll-into-view`, `cursor` are unchanged.
  New step code in the audit line `steps=<kinds>`; manifest permission grant `web-events` (W-2b)
  and offer-actions effect `activate` (manifest version 4).
- **Targets:** `Host`, `Sub`, `SubMatch` (manifest selector), `Awaited` — exactly the existing
  `step-target`. A synthetic node (`NodeKey::Synth`, ADR-0029) is never a target and never
  reaches a source (WA-1). A virtual button or virtual checkable (ADR-0029 r2, ADR-0028 r5) is
  a presentation leaf whose action's `target` is the real host or descendant; running it
  executes the real handler on the real node and, for a checkable, verifies the real host state.

### 2.3 Web Bridge architecture

Three components, all first-party, separately packaged and explicitly installed:

1. **WebExtension `gorca-web`** (vanilla ES2022, no build step, pinned ID via manifest key /
   `browser_specific_settings.gecko.id`; no dependencies). It requests only `nativeMessaging`
   and **optional** `host_permissions` per origin; no `<all_urls>`, no persistent content
   scripts, no `tabs`/`debugger`/`webRequest`. On a user click of its toolbar action on a site,
   it requests permission for that origin (`permissions.request({origins})`), then opens a
   native port and reports `{origin, tab session}` to the host. It injects its audited
   dispatcher function on demand via `scripting.executeScript` in the **isolated world** of the
   top frame only (frames and closed shadow roots fail closed in W-2; W-5 may add per-frame
   grants). It never injects into the page's main world and exposes no `window.postMessage`
   channel. It reports `private`/incognito context (`browser.extension.inIncognitoContext`)
   truthfully; gorca treats private pages as secret (X-10) independently.
2. **Native host `gorca-webbridge`** (small Rust binary, `/usr/libexec/gorca/gorca-webbridge`).
   Launched by the browser via its native-messaging manifest (user-level; installed only by an
   explicit `gorca webbridge install` command, never silently by the package). It connects to
   the gorca daemon over a private Unix socket
   (`$XDG_RUNTIME_DIR/gorca/webbridge.sock`, mode 0600, `SO_PEERCRED` uid check and host
   executable allow-list, like the shell helper) and relays versioned, length-prefixed frames.
   No network, no D-Bus, no logging of node content, exits when the browser closes the port;
   the extension reconnects with bounded backoff only while a granted tab exists.
3. **Daemon bridge actor** (one per browser process/port, like any connector actor). Owns
   connection state, protocol version handshake (`Hello { proto, extension_id, browser,
   version }`), tab sessions, resolve/dispatch requests with per-request deadlines, rate
   buckets, and the `BridgeState` published to doc sources. It never blocks the Reader or the
   document actor; all replies return as messages (R3).

**Protocol (closed, data-only):**
- `Resolve { origin, page_hint, descriptor, intent } -> { handle, rect, flags }`
- `Dispatch { handle, recipe, point? } -> { dispatched, cancelled, focused, state_snapshot, rect }`
- `Release { handle }`; `Invalidate { generation }`; `Ping`/`Status`.
- `descriptor` is built by the **source** from the fused/mirror node's allowed web attributes
  (`tag`, `id`, `class`, `aria role`, bounded ancestor path and sibling index, plus an
  accessible-name hash computed against a per-install key — never raw text). The bridge
  resolves only if **exactly one** connected element matches; 0 or ≥2 fails closed. The handle
  is an opaque page-side token (WeakMap entry, not a DOM attribute) bound to the document
  generation and origin.
- No frame carries HTML, text content, attribute maps, scripts or selectors authored at
  dispatch time; the only strings are origin (hashed where logged), protocol enums and opaque
  handles (Q-4: no DOM/HTML leakage into facts beyond the click target).

### 2.4 Event recipes and "learning"

A page handler can listen at any phase and on any of pointer/mouse/context/key events. The
bridge therefore dispatches the **full real user sequence**, not a lone synthetic `click`.
Recipes are fixed, audited data in the content script, keyed by intent; a probe slice (W-0)
records the real sequences on Firefox ESR and Chromium/Linux and freezes them as goldens:

- **Primary** (left click): `pointerover`, `pointerenter`, `mouseover`, `mouseenter`, `mousemove`,
  `pointerdown(button=0,buttons=1)`, `mousedown(0,1)`, focus if focusable and not
  `preventScroll`-sensitive, `pointerup(0,0)`, `mouseup(0,0)`, `click(detail=1)`, with correct
  `bubbles/cancelable/composed/view/clientX/Y` and single activation-behaviour execution.
- **ContextMenu**: pointer/mouse enter + `pointerdown(2)`, `mousedown(2)`, `contextmenu`
  (position of contextmenu relative to mouseup is measured per engine/platform), `pointerup(2)`,
  `mouseup(2)`. Telegram's `handleContextMenu` needs `contextmenu` with correct target and
  client coordinates.
- **DoubleClick**: Primary ×2 with `detail=1`, `detail=2` and `dblclick`.
- **Toggle / Select / Expand**: the Primary recipe on the real control; verification decides
  whether the state changed.
- **Key (W-4, opt-in)**: focus + measured `keydown`/`keyup` pair (`Enter`, `Space`) for controls
  whose only handler is a key listener.

**Honesty about trust:** DOM-dispatched events have `isTrusted = false` by browser design. Some
pages check it; we never attempt to forge trust (no debugger/CDP in user browsers). Such pages
fall to L2 exact-point pointer (trusted compositor input) when enabled, or fail closed. W-0
measures which recipe events native default actions accept (`dispatchEvent(click)` vs
`HTMLElement.click()` on checkbox/radio/link); the recipe table records the correct primitive.

**Learning** has two forms, both source-side and privacy-bounded:

1. **Static affordance hints (always, no persistent state):** the bridge's resolve result and
   the doc source's existing web attributes (role, tag, `href`, `aria-expanded/checked`,
   `tabindex`, disabled/inert, computed `cursor: pointer`) tell the source which intents are
   plausible. They are per-handle metadata, not saved; they choose/verify, never read content.
2. **Learned recipe from a real user gesture (W-4, opt-in per site):** the user arms
   "learn this action" through an explicit command (no default binding). For at most 10 s the
   bridge installs capture listeners for the closed event-type set, filtered to events whose
   `composedPath()` contains the target handle. The user performs the real gesture; the bridge
   records only the event order, button/detail and whether the target or an ancestor received
   it, then disarms. gorca saves a compact recipe per (origin, target descriptor hash) in
   `$XDG_DATA_HOME/gorca/web-actions/` (`0600`, no text, no URL path/query, no coordinates;
   TTL/revocable/clearable). At action time the learned recipe is replayed only if the handle
   still resolves; otherwise the default recipe is used or the action fails closed. Learning is
   refused on secret/private/password/sensitive contexts and adds zero persistent page listeners.

**No automatic probing:** we never fire an event to "see what happens" on a live page — an
activation can have irreversible side effects. Developer/test probes run only in the private
fixture harness (L4).

### 2.5 Consent, trust and scope

- **Install is explicit and revocable.** The extension is installed by the user (browser
  store/AMO unlisted or policy; see §2.9). The native-messaging manifest is written only by an
  explicit `gorca webbridge install`. gorca never auto-installs browser extensions or policy
  files. Extension ID is pinned in the host allow-list; an unknown extension is refused.
- **Two-key per-origin consent.** Browser optional host permission for the origin (requested
  from the extension action) **and** gorca global enablement (`[webbridge] enabled`, default
  `false` until preview acceptance, plus safe-mode off). Revoking either stops dispatch;
  revocation is checked before every request (bridge state + scope origin match SC-2). No
  other origin can be targeted; cross-origin iframes are opaque as in ADR-0031 SC-3.
- **Plugin permission.** A site plugin that offers `activate` must declare the
  `web-events` grant (plus `offer-actions` effect `activate`), shown with its reason at install
  and enable as today. T2 first-party only in r1; T3/T3-trusted are refused by the host
  (`Never` for dispatch and exact-point pointer) until a later owner decision (Q-3). `invoke`
  (native action) keeps its existing `act` grant.
- **Scope pinning.** A request is accepted only for the doc actor, document generation and
  origin bound at admission (ADR-0031 SC-2), not secret (X-1/X-2/X-5/X-6/X-10), not inside a
  foreign frame, not in a system scope, and with the target signature unchanged since the
  announcement (ADR-0028 VS-4). Secret includes password fields and their subtrees, private
  windows (X-10 sticky secret), and any node the mirror marks secret; the bridge is never
  called for them (not merely refused after a call).
- **No code execution.** The bridge protocol has no script, expression, selector or eval
  field; the extension has no `eval`/`new Function`/`javascript:` and no main-world injection.
  The page cannot call the extension (isolated world, no page channel); page scripts may
  preventDefault or remove elements, which yields a fail-closed refusal or unverified effect,
  never a retry on another node.
- **Fail closed on target state.** Before dispatch the bridge re-checks: handle connected, same
  document/generation, same origin, visible (`getBoundingClientRect` non-empty), at least one
  hit point inside the element, `elementFromPoint` returns the target or a descendant (not an
  overlay/modal), not `disabled`/`inert`, not inside `aria-hidden="true"`, and target still
  matches the descriptor hash. Any failure → refused; no "click anyway". For L2, the connector
  additionally maps the viewport rect to window coordinates using the document root's AT-SPI
  extents, requires the viewport CSS size and root extents to agree within tolerance, and the
  helper applies its window and occlusion guards (`if_covered: Refuse`). Unverifiable mapping
  → `NoLocation`, never a guessed point.
- **Rate and audit.** New activation runs obey existing limits (≤ 2 runs/s per scope; pointer
  ≤ 2/s); bridge adds a token bucket (20/s burst 40) and coalesces duplicate resolves. One INFO
  audit line per run (VS-9) extends `steps=<kinds>` with `mech=<engine|dispatch|exact|pointer|
  learned>` and `intent=<class>`; no label, text, name, URL, origin path or coordinates.
- **Browser private/incognito.** Content scripts report `inIncognitoContext`; gorca also holds
  X-10 secret marks. Either being true (or unknown) → no resolve, no dispatch, no learning.

### 2.6 Verification and outcome semantics

Delivery is not effect. `Dispatch` returns transport-level `delivered` plus an immediate,
text-free snapshot of the target's own state (`checked`, `aria-checked`, `aria-expanded`,
`aria-selected`, `aria-pressed`, `activeElement` relationship) and an optional rect/point.
Effect is then verified through the existing mirror: doc revision/state updates, focus, new
window, or an awaited node.

- **Default verification by intent:** `Toggle`/`Select`/`Expand` ⇒ `State` (default 300 ms,
  50..=1500); `ContextMenu`/`DoubleClick` ⇒ `Children` or the plan's following `await-node`;
  `Primary` ⇒ `None` unless the plan declares one or the source knows a navigation (generation
  change) is expected.
- **Timeout semantics:** `State` timeout → `Failed(Unverified)` with one spoken sentence
  ("No effect", catalog `vactions.msg`; failure text, not a `report.*` field). `Children`/`Any`
  timeout with no following `await-node` is reported only in `explain`/audit, not spoken — the
  normal event pipeline is authoritative (a network-opened dialog may arrive later). A plan
  that needs a hard wait uses `await-node` as today.
- **No retry.** A delivered activation is never retried (a click toggles; a second click undoes
  it). The user repeats the gesture explicitly.
- **No double activation.** One recipe execution per step; the bridge records which event
  carried the activation (e.g. default action from the click) and does not call a second
  primitive. W-0 fixes the exact rule per element kind.
- **Outcome speech:** existing ADR-0028 §2.2 rules apply unchanged (silent when focus/cursor
  moves; label confirmation under `verbosity.confirmations` otherwise; failures always spoken).
  No new announcement kind is introduced; if any later slice adds one (e.g. bridge connected),
  it must be a `report.*` key with quick toggle (owner rule).

### 2.7 Failure modes and cancellation

`Activate` is a step like any other: PA-1..PA-5 apply. State additions to the ADR-0028 §2.3
table:

```rust
pub enum VactWait { ..., Activate { req: ReqId, deadline: Instant } }
```

| Step state | Event | Next | Effect |
|---|---|---|---|
| Validating | signature/capability/scope ok | Stepping{i} | emit `Activate` request with deadline |
| Stepping{i} (Activate pending) | reply delivered+verified true | Stepping{i+1} | outcome speech per §2.2 |
| Stepping{i} | reply delivered, verify pending | Stepping{i} (wait) | arm timer `within_ms`; no retry |
| Stepping{i} | verify deadline | Failed(Unverified) | "No effect" (State only); audit |
| Stepping{i} | refused/changed/covered/no location/secret | Failed(reason) | spoken reason; audit |
| Stepping{i} | bridge disconnected/timeout/rate | Failed(NotAvailable/Busy) | spoken reason; no fallback if rung was forced, else ladder continues only on pre-dispatch refusal |
| any active | new gesture / any key / focus left scope / action withdrawn / doc reset or generation change / scope closed | Cancelled | late replies dropped by RunId/generation |

Pre-dispatch failures (no bridge, origin denied, target not resolvable) may advance down the
ladder within the same step deadline only if the step permits fallback (default for T2, policy
`prefer`); post-dispatch failures never fall back. The whole activation is bounded by the step
deadline (150 ms for the request plus the declared verify window; no whole-plan cap per owner
QW-13). The bridge never queues unbounded work: per-doc queue ≤ 8, latest-wins for resolves,
one in-flight dispatch per doc; overflow returns `Busy`. A disconnected bridge marks
`BridgeState::Stale`, fails pending requests at their deadline, and reconnects with backoff
without blocking any actor.

### 2.8 Integration with existing surfaces

- **Browse Enter (VA-P1):** a natively activatable node keeps its path; an operable node whose
  engine action is missing/refused uses the unified activation request (`Primary`), which now
  includes the bridge rung instead of only the pointer fallback. This is what makes a patched
  Link/`@mention` work on Enter when the bridge is present, and keeps the existing pointer
  fallback when it is not.
- **Review and mouse commands:** `review.activate` and `mouse.left_click_item`/
  `right_click_item` route doc nodes through the same request (`Primary`/`ContextMenu`) before
  the pointer fallback; `mouse` semantics (right-click on the joined native node) are preserved.
- **Actions menu (L4, ADR-0028):** native actions first; offered actions grouped by owner; an
  action containing `activate` appears normally. Its hint/availability counts the capability
  when any rung is available (L3 pointer counts only if helper is allowed).
- **Virtual buttons, virtual checkables and synthetic nodes (ADR-0029 r2):** a synthetic button
  runs its host's action (usually `activate` on a real descendant). A virtual checkable
  (ADR-0028 r5, `show = checkbox`) is a synthetic leaf whose checked state is a read-only mirror
  of the host's published `Check`/`Select` facts and whose activation is a host action verified
  against the real state; it is withheld/dissolved when state is absent, conflicting, secret or
  a native checkable exists (SN-I7..SN-I9). Containers never host actions; synthetic nodes never
  enter a descriptor or handle. Real checkbox inputs stay native (L0/L1); host `Select` facts
  remain the only source of truth (no invented state).
- **Chooser / commands:** no new default bindings. `actions.perform` (plugin command, AC-3)
  and `ChooserEffect::RunCommand` use the same executor and permissions; an explicit
  `web.events` status command may be added for diagnostics without a binding (Q-6).
- **Graph/content/experience (ADR-0035/0037/0039):** activation produces no content facts and
  no experience events. Learned recipes are source-level action data, never `gorca-exp`
  checkpoint data or graph annotations; they contain no text and are not user content.
- **W-1 offline cover:** Telegram's message menu (fix join/pointer path), quote reply (native
  `invoke click`), selection state/toolbar/menu/header/profile and native media buttons work
  without the bridge where the engine gives an action or usable geometry. W-1b adds the virtual
  checkable (ADR-0029 r2) and `activate` with engine/pointer rungs, so message selection works
  offline; href-less mentions and sender titles remain unavailable offline until W-2, stated
  not hidden.

### 2.9 Delivery and packaging

- **WIT/manifest/config:** WIT 0.12 (W-1b per r2) adds `activate` and `show-as.checkbox`;
  manifest version 4 adds `show = checkbox` and the `activate` effect, and (W-2b) the
  `web-events` grant and reason; config schema 14 (next free) adds `[webbridge] enabled = false` (preview)
  and read-only status counters for `gorca doctor`. No config key is required for per-origin
  permission (the browser is the source of truth; gorca reads the bridge's granted-origin
  list). Any new user-visible notice follows the `report.*` rule.
- **Binaries/files (per ADR-0012 FHS):** `/usr/libexec/gorca/gorca-webbridge`; extension source
  under `contrib/webbridge/extension/` (plain JS, pinned ID); docs/user guide; user-level
  native-messaging manifests written by `gorca webbridge install --browser firefox,chromium`
  and removed by `--uninstall`; `gorca doctor webbridge` prints host/extension versions, origin
  grants and state. No package post-install touches browser profiles.
- **Signing/distribution (ADR-0020):** the extension is signed for Firefox (AMO unlisted or
  self-distribution), and for Chromium either Web Store or enterprise policy/`ExtensionSettings`;
  branded Chrome blocks `--load-extension` since 137 and default-profile remote debugging since
  136, so the install path is an explicit user action (Q-7). The native host is part of the
  signed gorca release. Extension/host protocol major mismatch refuses to connect.
- **Optionality:** the bridge is an accelerator. With it absent, denied, or disabled, every
  plan degrades to L0/L3 and the no-bridge behavior is byte-identical to W-1; the flag-off
  default changes nothing.

## 3. Alternatives considered

| Option | Why not (now) |
|---|---|
| **A. Keep the Telegram-specific DOM-click/pointer hack in plugin + core** | Coordinates in plans violate VS-5; fails on Gecko negative extents and Chromium hit test; cannot dispatch `contextmenu`/`dblclick`; no checkboxes/selection; per-site special case in core; owner explicitly asked to generalize. |
| **B. Core JS injection via CDP / Marionette / RDP** | Not usable on a user's normal browser: Chrome 136+ refuses remote debugging on default profiles; Marionette needs `-remote-allow-system-access` and an unauthenticated loopback port; RDP unstable; debugger attachment shows an infobar. Security model bypasses browser extension consent. Test-oracle only. |
| **C. Extend AT-SPI actions only; ask engines upstream** | Gecko's action model exposes only direct-listener `click`/`clickAncestor`; delegated `document` listeners are invisible by design; no `contextmenu`/`dblclick`/key dispatch. Valuable long-term (W-6) but cannot deliver the owner's controls today. |
| **D. `chrome.automation` privileged extension API** | Chromium-only; Linux desktop supported, but install restricted to policy/privileged extensions; no Firefox equivalent; no raw DOM event dispatch for context menu/hover; would still leave Firefox unsolved. |
| **E. WebExtension + native messaging host (chosen, with helper pointer rung)** | User-installed, explicit per-origin consent, works in both target browsers, isolated world, no network; DOM events are untrusted (`isTrusted=false`), mitigated by fail-closed verification and the optional exact-point helper rung. |
| **F. Loopback WebSocket instead of native messaging** | Requires a listening port and token; reachable by other local processes/pages; native messaging has OS-level browser→host launch and no port. |
| **G. Permanent content script on all sites + page-wide listener learning** | Violates least privilege and X-1..X-11; observer would see every site; optional host permission per origin and on-demand injection are required. |
| **H. Fake DOM elements / synthetic bridge-side nodes** | Violates ADR-0029 ("synthetic nodes are model-only, never sent to a connector"); page handlers atomically reject or mishandle fabricated elements; owner explicitly forbids fake objects. |
| **I. Automatic probing ("click and see")** | Side effects can be irreversible (delete/send); never on live pages. |

No `/bakeoff` is requested now: the viable route is constrained by browser policy. Two
quantities remain genuinely open and need measurement, not competing implementations: recipe
fidelity/ordering on each engine (W-0) and viewport→window coordinate mapping under Wayland
scaling/zoom (W-3). If either fails its gate, the corresponding rung stays off; the contract and
W-2 still stand.

## 4. Consequences

**Positive.** One semantic verb covers web and non-web sources; plans stop hard-coding pointer
coordinates and CSS-specific workarounds; href-less links, delegated handlers, context menus,
checkboxes and selection controls activate through the page's real handlers; virtual buttons
remain presentation-only over real nodes; bridge is optional, revocable and separate from
AT-SPI truth; no new core app/browser special case; exact-point pointer reuses ADR-0025 safety
guards.

**Negative / costs.** Two extra moving parts (browser extension + native host) to install,
sign, version and support; browser permission UX is a real onboarding step; DOM dispatch is
untrusted and fails on `isTrusted`-checking pages unless W-3 is enabled; recipes depend on
browser event semantics and need maintenance as engines change; the native host is another
local IPC peer; WIT 0.12 is a breaking bump and manifest/config bumps follow; some pages use
closed shadow DOM/cross-origin frames that W-2 cannot reach (fail closed, documented).

**Neutral.** AT-SPI remains the document source of record; no browser bus facts or content
enter through the bridge in this ADR; experience/content layers are untouched.

## 5. Invariants

- **WA-1 Real node only.** Activation acts on an observed live node mapped to a real
  element/object; synthetic model nodes (`NodeKey::Synth`) are never targets and never reach the
  bridge; the bridge creates no DOM elements and mutates no page DOM.
- **WA-2 No code at activation.** Plans are data; the bridge protocol carries closed enums,
  descriptors and opaque handles only; no script, eval, expression or page-visible channel.
- **WA-3 Source owns mechanism.** Plugins choose semantic intent and optional verification, not
  coordinates, event types, recipes or mechanism; the source applies the fixed ladder.
- **WA-4 Fail closed.** Ambiguous/unresolvable/secret/private/out-of-origin/hidden/covered/
  disabled/inert/`aria-hidden` targets are never dispatched and never retried; refusal is
  spoken.
- **WA-5 Consent is two-key and explicit.** Extension install + per-origin browser permission +
  global gorca enablement + plugin `web-events` grant; T3 never in r1; private windows never;
  no auto-install of browser artifacts.
- **WA-6 Deadlines and cancellation.** Every call has a 150 ms deadline (verify up to declared
  50..=1500 ms); one run per scope; new gesture/any key/scope change cancels; stale replies are
  dropped by RunId/doc generation; no actor blocks; bounded queues.
- **WA-7 No content leakage.** No text/HTML/attributes leave the page beyond match results,
  rect and flags; logs, explain, audit and learned files contain no text, names, URL paths or
  coordinates; learned files have origin and event names only.
- **WA-8 Honest state.** Delivery is not effect; verification uses mirror events; no retry; no
  fabricated success; failures always spoken.
- **WA-9 Source-neutral core.** The request/capability lives in the doc-source/connector API;
  core has no browser or extension branch; AT-SPI, bridge, AccessKit and Newton are
  interchangeable providers.
- **WA-10 Trusted events are never forged.** `isTrusted=false` is accepted and disclosed; L2
  uses real compositor input through the helper, with cross-checked geometry and helpers'
  guards; otherwise fail closed.
- **WA-11 No page-wide observation by default.** No persistent content script or capture
  listener; learning is armed ≤ 10 s by explicit command, opt-in per site, refused on excluded
  contexts, and records only closed event metadata.
- **WA-12 No double activation.** One recipe per step; timeout/unverified never retried.
- **WA-13 Invoke vs activate.** `invoke` is engine-native only; `activate` is the ladder and
  requires its grant/effect; audit and explain name the rung.
- **WA-14 Optionality.** Absent/denied bridge yields the W-1 behavior; flag-off changes no
  existing transcript.

## 6. Metrics / how to validate

| Area | Metric / gate | Where |
|---|---|---|
| Activation success | Sanitized Telegram fixture (private session, real Firefox ESR + bridge): @mention, sender title, message context menu, menu item, selection row toggle, toolbar button, quote jump, voice controls — 100% of reachable cases dispatched to the right node, 0 wrong-target activations; same matrix on SPA delegated-listener fixture both engines | W-0, W-2b, tests/web/events, tests/web/telegram |
| Fail closed | Ambiguous descriptor (0/2 matches), hidden/off-screen, overlay-covered, disabled/inert/aria-hidden, foreign frame, closed shadow, secret node, private window, ungranted origin, missing grant: refusal in 100% of cases, **zero** dispatch frames | private fixture + unit/fake bridge |
| Latency | Bridge resolve+dispatch p95 ≤ 40 ms, p99 ≤ 80 ms quiet host (deadline 150 ms); key→speech p99 unchanged (< 15 ms); Reader/doc actor never stalled > 1 ms by bridge; verify bounded by declared window | perf-engineer quiet-host run, private session |
| Transport vs effect | `isTrusted`-checking page: DOM dispatch refuses/unverified (spoken), L2 exact-point succeeds after W-3 gate; native checkbox/link default action works with chosen primitive | W-0, W-3 |
| Coordinate mapping (W-3 gate) | Viewport→window mapping within ≤ 2 CSS px (or 1 device px) across 100%/125%/150% scaling, 100%/200% browser zoom, maximized/normal window, two monitors; mismatch → refuse | private headless shell, measured report |
| Privacy | Canary text planted in page and in learned target: zero canary bytes in bridge frames, logs, explain, audit, learned files, daemon state; zero bridge requests for secret/private/password/sensitive contexts; zero persistent page listeners by default (runtime assertion) | test-engineer canary suite, X-1/X-5/X-6/X-10 extension |
| Robustness | Bridge hang/kill/disconnect/version-mismatch/fuzz: pending fails at deadline, reconnect ≤ 1 s backoff, no crash/leak, no unbounded queue; 10k AT-SPI event storm causes zero bridge calls; malformed frames refused and counted | fake bridge + fuzz, private session |
| Overhead | Extension bundle ≤ 50 KB minified (no deps); idle CPU ~0%; per activation page main-thread work attributable to bridge p95 ≤ 5 ms excluding page handlers; host RSS reported | perf-engineer |
| Compatibility | Flag off and bridge absent: existing Telegram/Pointer/review tests byte-equal to W-1; recipe goldens pinned to browser versions and rerun on upgrade | cargo tests, private-session matrix |

## 7. Roadmap slices

Slices are ordered by user-visible value; W-1 needs no WIT bump and no bridge. Detailed
file/agent matrix is in the report §5.

| Slice | Content | Depends | Exit |
|---|---|---|---|
| **W-0 Measurement & recipe goldens** | Private session with Firefox ESR + Chromium: record real event sequences for primary/context/double/toggle/key; test `dispatchEvent` vs `.click()` default actions; resolve descriptor feasibility on sanitized Telegram DOM; measure viewport↔AT-SPI mapping; Gecko mention extents re-probe | — | Report with recipe tables and Go/No-go for W-2/W-3; fixtures in `tests/web/events/` |
| **W-1 Fast minimal (no bridge)** | Complete `Invoke` `ActionClass` wiring via `Action.GetName(i)` (G-4); unify Enter/`review.activate`/mouse item activation on an `ActivationRequest` with L0 + L3; Telegram plugin R&D 4.1 fixes (remove primary menu, quote blockquote `invoke click`, exclude quote title from link patch, selection state/toolbar/menu/header/profile, transcribe label); synthetic button ordering; residual join/pointer tests | — | Telegram menu/quote/selection/toolbar/profile work offline; mentions/sender explicitly still unavailable; tests green |
| **W-1b (r2) Virtual checkable + WIT 0.12** | Third synthetic kind `Checkable` (ADR-0029 r2), `show = checkbox` (ADR-0028 r5), read-only host `Check`/`Select` mirror, verified toggle, name composition, admission/bounds/dissolve, Telegram selection checkbox migration to `activate(toggle)` with engine/pointer rungs; WIT 0.12 adds `activate` + `show-as.checkbox`, manifest 4; no bridge | — | Private-session selection checkbox matrix (toggle flips real Select, no effect → "No effect", decode/decorative handled); SN-I7..SN-I9 unit tests |
| **W-2a Bridge transport** | `gorca-webbridge` host, daemon socket actor + `BridgeState`, extension skeleton with pinned ID, native-messaging manifests + `gorca webbridge install/uninstall/status`, fake bridge in testkit, protocol versioning, rate limits | W-0 (Go) | Fake bridge tests: deadlines, disconnect, queue bounds; no page injection yet |
| **W-2b Dispatch MVP** | Resolve→handle, recipes primary/context-menu/double-click/toggle/select/expand, verification, ladder insertion, bridge rung for `activate` (WIT 0.12 already landed in W-1b) and `web-events` grant, config schema 14 `[webbridge]`, per-origin optional permission UX, Telegram manifest migration to `activate`, exact-point hook reserved off | W-1b, W-2a | Mention/sender/menu/selection/checkbox fixture matrix 100%; privacy/refusal gates; flag-off identical |
| **W-2c Closure** | Canary/fuzz/malformed-frame hardening, audit/explain fields, `gorca doctor webbridge`, docs/user guide, packaging/signing steps, reviewer round | W-2b | Reviewer pass; all §6 gates recorded incl. failing runs |
| **W-3 Exact-point trusted pointer** | Bridge rect + `elementFromPoint`, AT-SPI document-root mapping with tolerance check, helper click (`if_covered: Refuse`), `isTrusted` page test; only after W-3 measurement gate | W-2b, W-0 measurement | Mapping accuracy gate; first-party only; exact-point enabled per setting/preview |
| **W-4 Learned recipes** | Arm/record/replay from real gesture, `learn-action` explicit command (no default binding), per-site opt-in storage `0600`, clear command, privacy canaries | W-2b; owner Q-4 | Learned recipe success on key-only/hover controls; zero bytes on excluded contexts |
| **W-5 Identity, frames, shadow DOM** | WebExt as full source / exact join keys (TBD-S2) or stronger descriptors; per-frame origin grants and `all_frames` policy; open shadow roots; closed shadow fail closed; route-change hints if needed | W-2b | Cross-origin frame matrix, exact identity tests |
| **W-6 Beyond web / upstream** | Source-neutral activation in connector API for AccessKit/Newton; upstream proposals (Gecko/listener action exposure, AccessKit/DOM activation contracts); no code special cases | W-1/W-2 contract | Design note + upstream issues; Newton adapter when available |

Quick wins in W-1 are independent of the bridge and should ship before W-2 if scheduling forces
a split; they fix Telegram and generic web apps today with existing permissions.

## 8. Sources and prior art

- **Repository:** `crates/gorca-core/src/vact.rs` (steps, ladder hooks, `vact_node_key`),
  `crates/gorca-core/src/plugin_port.rs` (manifest vactions),
  `crates/gorca-model/src/vact.rs` (`VActStep`, `ActionClass`),
  `crates/gorca-doc-source-api/src/{caps.rs,web.rs,request.rs}` (`SourceKind::WebExt` reserved,
  `DEFAULT_ACTION`, `ActionCaps`),
  `crates/gorca-doc-source-atspi/src/source.rs` (`has_usable_action`, `action`),
  `crates/gorca-connector-atspi/src/fetch/{locate.rs,review.rs}`,
  `crates/gorca-shell-helper/`, `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js`
  (`KNOWN_CAPS` pointer/keyboard/activate/clipboard),
  `plugins/telegram-web/manifest.toml`, `tests/web/{telegram,clickables,spa}`,
  `wit/gorca-ext-0.11/vactions.wit`.
- **Reports:** 2026-12-21 Telegram Web R&D (failure catalog, Gecko negative extents, delegated
  listeners); 2026-10-27 clickables (delegation matrix, Gecko `GetActionRule`, Chromium
  `clickAncestor`, NVDA/Orca parity); 2026-10-27 clickable/editable app (direct-action
  producers, pointer fallback F-1..F-8); 2026-10-12 web-source-layer (CDP/`chrome.automation`/
  WebExtension limits, native-messaging sizes); 2026-10-12 web-a11y-browsers (§4.8 extension
  scope); 2026-12-23 block080 plan Q-4.
- **Engine sources (via refs, cited in reports):** Firefox
  `accessible/generic/LocalAccessible.cpp` (`GetActionRule`, `DoAction` at 1983-1990),
  `accessible/basetypes/Accessible.cpp` (`ActionAncestor`), `base/nsCoreUtils.cpp`
  (`HasClickListener`); Chromium `ui/accessibility/ax_enum_util.cc` (`click`/`clickAncestor`),
  `ui/accessibility/platform/ax_platform_node_auralinux.cc`; NVDA
  `source/virtualBuffers/gecko_ia2.py`, `source/browseMode.py`; Orca
  `src/orca/ax_utilities_collection.py`; MDN native messaging limits and WebExtension
  permissions/`scripting`/`inPrivate` docs.
- **Related ADRs:** 0001 (actors, deadlines, R3), 0002 (privacy X-1..X-11, sidecar pattern),
  0003 (web mirror/join), 0012 (FHS/distribution), 0014 (AccessKit connector), 0016 (config
  profiles), 0019/0020/0026 (extensions, packaging/signing, WASM tiers), 0022/0024 (facts,
  browser bus reserved), 0025 (helper pointer), 0028/0029/0031/0032/0035/0037/0039.

## 9. Open questions (owner / orchestrator)

- **Q-1 (consent UX).** Is a per-origin prompt from the extension's toolbar action acceptable,
  with `[webbridge] enabled` default off until the owner enables preview? (Recommended yes;
  default off, two-key consent.)
- **Q-2 (default).** When the extension is installed and a first-party plugin holds
  `web-events`, should dispatch be on by default or behind a preview flag (`[webbridge]
  enabled`)? (Recommended: preview flag first; promote after W-2c gates.)
- **Q-3 (tiers).** Should T3-trusted plugins ever get `activate` event dispatch with explicit
  consent, or stay T2-only like pointer? (Recommended: T2-only in 0.12; revisit after audit.)
- **Q-4 (learning).** Is opt-in per-site recording of the user's next real gesture acceptable
  (closed event names only, ≤10 s, no text/coordinates/paths)? Command name/binding? (Recommended:
  yes, W-4 after W-2; no default binding.)
- **Q-5 (trusted pointer).** Is moving the real pointer (existing ADR-0025 behavior) for L2 on
  `isTrusted`-checking pages acceptable once W-3's mapping gate passes? (Recommended: yes,
  first-party only, `if_covered: Refuse`.)
- **Q-6 (diagnostics).** Add read-only `gorca doctor webbridge`/`gorca webbridge status` and a
  `web.events` status command with no default binding? (Recommended yes; no new announcements.)
- **Q-7 (Chromium distribution).** Web Store vs enterprise policy vs documented manual
  developer-mode sideload for the Chromium extension; who holds signing keys (ADR-0020)?
- **Q-8 (scope of WIT 0.12).** WIT 0.12 carries `activate` + `show-as.checkbox` (both needed
  for W-1b) and nothing else; `web-events` is a manifest grant added at W-2b. (Recommended: one
  breaking bump, no unrelated plugin-surface items.)
- **Q-9 (hover).** Should hover-only controls be a later `activate(hover)` intent routed through
  the bridge, or remain the existing pointer `hover` step? (Recommended: later; not in r1.)

## 10. Amendment r2 (Proposed 2026-12-25): virtual checkable controls and WIT 0.12 timing

Where this section and earlier text differ, this section wins. Details and exact changes:
`docs/reports/2026-12-25-architect-virtual-checkbox.md`; model/declaration in ADR-0029 r2 and
ADR-0028 r5.

- **Owner challenge accepted, with the boundary that made "no fake checkbox" right.** A
  first-party virtual checkable control is allowed when it is a **model-only synthetic leaf**
  backed by a real observed host's real action and real published `Check`/`Select` state. It is
  not a fake control: no invented state, no local toggle, no DOM element, never sent to a
  connector or the bridge, and withheld/dissolved when state is absent, conflicting, secret,
  or a native checkable exists. "No fake checkbox" continues to forbid unbacked checkboxes.
- **Model and declaration.** ADR-0029 r2 adds `SynthKind::Checkable { host, action }` (third
  kind, role Checkbox, same 256-node budget); ADR-0028 r5 adds `show-as.checkbox` (WIT 0.12;
  manifest 4 `show = "checkbox"`), T2-first-party only, `Toggle`/`Select` non-destructive only,
  ≤1 per host, stable label + bounded host-name context. T3 degrades to `Attached`.
- **Activation and verification.** A checkable action carries the same plan/executor; expected
  host state is read at run start (Off→On, On→Off, Mixed→On) and the run succeeds only after
  the host's published state equals it within 300 ms. Timeout is `Failed(Unverified)` ("No
  effect"), no retry, no optimistic flip. Preferred plan is one `activate { target = host,
  intent = toggle|select, verify = state }` step; existing `invoke`/`pointer` plans work in
  W-1b and are verified by the core. The bridge rung (L1/L2) is added in W-2b without changing
  the plugin.
- **WIT 0.12 timing.** WIT 0.12 carries both `activate` and `show-as.checkbox` and lands with
  **W-1b** (engine action + pointer rungs + virtual checkable + Telegram selection checkbox);
  W-2b adds the bridge rung, `web-events` grant (manifest 4) and bridge dispatch under the same
  WIT. Config schema 14 (next free after 0.10.0's schema 13) `[webbridge]` remains W-2b. W-0/W-1 remain as written; W-1b is inserted
  after W-1 and before W-2a (it is independent of W-0's bridge Go/No-go; only its private
  session tests use the existing private harness).
- **Selection facts unchanged.** Telegram's `Select::On/Off` facts remain the truth; the
  synthetic Checkbox mirrors them and the host row keeps its `Select`/select action. Selection
  toolbar, count and batch actions stay the real page controls/buttons with existing
  invocations; no synthetic toolbar or batch menu is invented. W-1b updates
  `plugins/telegram-web/src/lib.rs` `offer_selection_action` to the stable-label `show =
  checkbox` offer and the guest SDK/WIT generated types.
- **Tests/metrics additions:** SN-I7..SN-I9 truth table and dissolve tests; verified toggle
  success/timeout/no-retry/no-optimistic-state; native-checkable suppression; name composition;
  private-session selection checkbox matrix (toggle flips real Select and toolbar count;
  no-op handler → "No effect"; secret/private → absent/no bridge call; exit mode dissolves);
  regression that virtual buttons/containers and existing transcripts are unchanged.
