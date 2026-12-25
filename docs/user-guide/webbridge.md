# Web Bridge (preview, opt-in)

gorca can optionally activate controls that AT-SPI cannot reach in Firefox/Chromium (href-less
`@mention` links, delegated `document` click handlers, right-click context menus, selection rows,
native/custom checkboxes, voice/transcribe buttons) by asking its first-party **gorca-web**
extension to dispatch a fixed, audited event recipe on the real DOM node.

In 0.11.0 every activation surface routes through the same source-neutral
activation ladder: browse and elements-list Enter, review activation, mouse item left/right
clicks and context menu, plugin `activate` actions and virtual checkable controls. It tries the
engine action by action name, then the bridge resolve+dispatch rung (only with the plugin
`web-events` grant and a ready bridge), then the pointer fallback only after a pre-dispatch
refusal. The shipped extension manifests currently allow only the `https://web.telegram.org/*`
origin; the bridge mechanism is generic, but other sites need an origin added to the extension
build until the general origin UX lands.

## Enabling (two-key consent)

1. Install the extension and the native host. Packaged installs ship them; the user still loads
   the extension explicitly (no installer or package touches a browser profile):
   - **Debian (`gorca-webbridge` package, recommended by `gorca`):** host
     `/usr/libexec/gorca/gorca-webbridge` and extension assets under
     `/usr/share/gorca/webbridge/{firefox,chromium}/` (`manifest.json`, `background.js`,
     `content.js`).
   - **Portable bundle / dev install:** host `PREFIX/libexec/gorca/gorca-webbridge` and assets
     `PREFIX/share/gorca/webbridge/{firefox,chromium}/` (`PREFIX=/usr` for a system install, or
     the bundle's sibling `webbridge/` directory).
   - **From source (contrib):** build with
     `python3 contrib/webbridge/tools/build_extension.py --out contrib/webbridge/dist` and use
     `contrib/webbridge/dist/{firefox,chromium}`.

   Load the extension: Chromium/Chrome via `chrome://extensions` → Developer mode → Load
   unpacked `.../webbridge/chromium` (a signed/store or policy build is the shipping path); Firefox
   via a temporary add-on in `about:debugging` or a signed package from `.../webbridge/firefox`.
2. Write the user-level native-messaging manifests explicitly (nothing is installed
   automatically and browser profiles are not touched):

   ```sh
   gorca webbridge install --browser firefox,chromium
   gorca webbridge status        # JSON manifest report; also `uninstall`
   ```

   `install` defaults the host to `/usr/libexec/gorca/gorca-webbridge`; use `--host PATH` for a
   portable/dev install (for example `--host /usr/local/libexec/gorca/gorca-webbridge`), and
   `--chromium-user-data-dir` / `--google-chrome-user-data-dir` for non-default profiles. It
   refuses a missing or non-executable host, writes mode-0600 manifests under
   `~/.mozilla/native-messaging-hosts/` and `<user-data-dir>/NativeMessagingHosts/`, and never
   edits browser profiles. `uninstall` removes only those manifests.
3. Grant the site from the gorca-web toolbar action (the browser's optional per-origin URL host
   permission; the extension does not connect for ungranted origins). The current shipped
   manifests list only `https://web.telegram.org/*` as an optional host permission. Approval is
   per site origin and can be revoked in the browser's extension settings.
4. Enable the preview flag in gorca's config (schema 14, default off; restart required; safe
   mode and shadow mode force it off), and make sure the plugin offering the action holds the
   `web-events` grant (first-party T2 only; manifest version 4; required for an `activate` step
   or `activate` effect):

   ```toml
   [webbridge]
   enabled = true
   ```

The `web-events` grant is part of the plugin's manifest and install/enable consent; without it
the action's `activate` step or effect is refused and the bridge rung is never entered. Revoking
the browser permission or `enabled` takes effect on the next accepted request/connection; a
request already past resolve can still dispatch within the 150 ms window because the extension
does not re-check the origin permission at dispatch. With the flag off the daemon opens no bridge
socket and every activation behaves exactly as without the bridge. The bridge actor accepts up to
eight concurrent extension connections (Firefox and Chromium coexist); requests are routed to a
matching ready connection for the browser/origin and pending work stays bound to the connection
that owns it. `gorca webbridge status` reports the explicit native-messaging manifests (the
manifest paths and whether they are present/valid); the daemon's bridge actor keeps content-free
counters and a read-only snapshot for diagnostics (a `gorca doctor webbridge` CLI view is still a
follow-up).

## What it does and does not do

- Runs a source-owned activation ladder for every activation surface (browse/elements Enter,
  review, mouse item clicks/context menu, plugin `activate` steps and virtual checkable
  controls): engine action by action name, then the bridge resolve+dispatch of a fixed recipe
  (`click` for primary, `double_click`, `context_menu`, `toggle`, `select`, `expand`; requires
  the `web-events` grant), then the existing pointer fallback only after a pre-dispatch refusal.
  A delivered activation is never retried or followed by a pointer fallback.
- Dispatches fixed recipes on an element resolved from a structural descriptor; never executes
  scripts, never sends page text, never creates/mutates DOM, never installs page listeners.
- Fails closed before dispatch: source-side checks cover password roles, exposed
  password/autocomplete/type attributes, private or unknown private-window state (X-10),
  secret/sensitive app marks (X-5/X-6) and nodes the mirror marks secret. Native/non-web
  documents (no web facts) are not privacy-gated, so their engine and pointer rungs work; a web
  document with an unrecognised engine or a privacy probe still `Unknown` is refused before the
  engine rung. The extension independently refuses password/autocomplete/`data-gorca-secret`
  targets at resolve (a descriptor-only resolve may be sent first; it carries no text). The
  source-side attribute checks rely on the browser exposing `autocomplete`/`type` through
  AT-SPI; role-based password fields are always refused, while real Firefox/Chromium exposure of
  those attributes has not been separately verified. The extension also refuses
  disabled, inert, `aria-hidden`, hidden/offscreen, covered or ambiguous targets, ungranted
  origins, changed handles and extension private context. No automatic probing.
- Verification uses the mirror and the declared `verify` kind: `state` (default for
  `toggle`/`select`/`expand`, 300 ms; or explicit `verify = state`) compares the target's
  semantic state, `children`, `focus-or-window` and `any` compare the document size, host child
  count and focus snapshot over the declared window, and a virtual checkable uses its exact
  expected state. A timeout (including explicit `children`/`focus-or-window`/`any`) speaks "No
  effect" once through the shared unverified path; the real state is never flipped
  optimistically and no request is retried. ADR-0040 §2.6 intended the explicit non-state kinds
  to report timeouts only in explain/audit; aligning that wording/reporting is a follow-up.
- Synthetic events have `isTrusted = false`; pages that require trusted input are refused or left
  unverified (the trusted-pointer exact-point rung is a later slice).
- Works in the top frame only; cross-origin iframes, closed shadow roots and very deep or
  ambiguous descriptors are not supported yet.
- Diagnostics: `gorca webbridge status` reports the explicit manifests. The daemon actor keeps
  content-free counters and a read-only snapshot (state, versions, origin grants, connections,
  counters) for diagnostics; they never include page text, names or URLs.

See `contrib/webbridge/README.md` for the protocol, security model, emulator and implementation
details. Evidence note: the W-2a prototype emulator checks were rerun on the final 0.11.0 tree on
2026-12-25 in the private sandbox and all passed (protocol/daemon 21/21; Chromium 156 handshake
2/2, emulator 16/16, edge 17/17, consent 1/1; Firefox ESR 153.8 handshake 2/2, emulator 16/16,
edge 17/17; captured frames clean). They cover the Python prototype daemon/host plus the final
extension; a full gorca daemon → Rust bridge actor → emulator end-to-end run and live browser
verification are still pending.
