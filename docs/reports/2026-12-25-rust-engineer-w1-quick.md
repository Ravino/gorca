# W-1 quick core items and W-0 quick measurements

Date: 2026-12-25 (rust-engineer). No live session was touched: recipe measurements used
Playwright system Chromium and headless Firefox via Marionette with temporary profiles; AT-SPI
measurements used `tests/web/probes/private_a11y_env.sh` (private bus + headless GNOME Shell) and
a private Firefox ESR process (own profile, process group killed on exit).

## W-1 core changes

- `plugin_port::to_write`: `Group::Check` now maps `FactValue::Code` to `Val::Check` via
  `Check::from_code` (unknown/out-of-range codes dropped); Select/Name/Role unchanged.
  End-to-end test applies a plugin Check=On patch and checks `SemEntry.sem.check == On` and
  `marker_fields` contains `StateChecked`.
- Content list-item selection speech: `gorca_present::browse::list_item_selection_field` gives
  `selected` / `not selected` for `SemRole::ListItem` with `Select::On/Off`; core browse line and
  quick-nav descriptions now append it for non-marker text rows (marker rows already got it via
  `marker_fields`, no duplicate). `NotSelectable` list items stay silent; options/tree items keep
  their focus-only rule; no selection state is synthesized by core (plugin Select facts only).
- ActionClass/G-4: `DocAction::Invoke(ActionClass)` added; vact `Invoke` steps carry their class
  (only `Unknown` fails closed at admission/execution); AT-SPI doc source resolves the class to
  the real action index through `Action.GetName(i)` (class name tables per class, max 8 names,
  Gecko empty-interface click fallback, context-menu names per MO-5b); click steps use the same
  Click-class lookup (click/press/jump/open/activate/clickAncestor). Tests cover multi-action
  index selection (context menu at index 0, click at index 1), refusal without a matching action,
  `DocAction::Invoke` forwarding for Click/Press/Activate/Toggle/Select, and Host-target menu
  pointer on a joined Telegram message row.

## W-0 quick measurements

### Event recipes (real trusted mouse vs JS/untrusted), Firefox 153.8.0esr and Chromium 156.0.8078.108

Fixture: button, checkbox, `a[href]`, `div[role=button]` (click and contextmenu handlers),
document capture log of `pointerdown/mousedown/pointerup/mouseup/click/dblclick/contextmenu/focus`.

| Input | Both engines observed order | Default effect |
|---|---|---|
| Real left click | pointerdown(t), mousedown(t), focus(t), pointerup(t), mouseup(t), click(t) | href navigates, checkbox toggles, handler runs |
| Real right click | pointerdown(t), mousedown(t), focus(t), contextmenu(t), pointerup(t), mouseup(t) | contextmenu handler runs (button 2, buttons 2, detail 1) |
| Real double click | (real click) x2 then dblclick(t) detail 2; second click detail 2 | handlers run twice, then dblclick |
| `el.click()` | click(u) only; no pointer/mouse/focus events | checkbox toggles, href navigates, handler runs |
| `dispatchEvent(new MouseEvent('click'))` | click(u) only; no pointer/mouse/focus events | checkbox toggles, href navigates, handler runs |
| `dispatchEvent(new MouseEvent('contextmenu'))` | contextmenu(u) only | handler runs |
| `dispatchEvent(new MouseEvent('dblclick'))` | dblclick(u) only (detail 2) | handler runs |

Key recipe facts: right-click `contextmenu` is dispatched after `mousedown` and before
`pointerup`/`mouseup` on both; untrusted `click` (both `dispatchEvent` and `.click()`) performs
checkbox/link default actions on both Gecko and Blink, but moves no focus and emits no
pointer/mouse events; a recipe wanting focus/trust needs trusted pointer (L2/L3).

### Gecko mention / href-less extents and viewport↔AT-SPI mapping (private Firefox ESR, dpr 1, inner viewport 1000x615)

Fixture DOM positions relative to viewport: sender (120,60,155x34), box (120,180,300x120),
block (120,360), mention `a` without `href` at (184.5,361,72.5x34), href link at (308,361,294.5x34).
AT-SPI window and screen coordinate extents were identical for every leaf.

| Node | Role / interfaces / actions | AT-SPI component extents | Text char extents | Offset vs DOM viewport |
|---|---|---|---|---|
| document web root | role document web | [-1,-1,-1,-1] (unusable) | n/a | n/a |
| sender div | section; Action iface, 0 names | [146,168,155,34] | first chars [0,0,0,0] | +26,+108 |
| box div | section; Action iface, 0 names | [146,288,300,120] | [146,288,10,23] valid | +26,+108 |
| block section | section; text with U+FFFC children | [146,468,640,36] | [146,469,18,34] valid | +26,+108 |
| mention `a` (no href) | **static** (not link); Action iface, **0 action names** | [210,469,73,34] **valid positive** | [210,469,22,34] valid | +26,+108 |
| href link | link; Action names `["jump"]` | [334,469,294,34] | [334,469,15,34] valid | +26,+108 |

Findings: (1) Gecko 153 now gives valid positive component and per-character extents for
href-less mention static nodes (old R&D negative/-1 extents not reproduced here); locate.rs's
positive-extents fallback can therefore aim L3 pointer at a patched mention/row if the native
node is joined and the hit test passes. (2) The mention has no usable engine action (`Action`
interface present, zero names) and is exposed as static text, not link; sender section also has
no action. L0 activation remains unavailable for both; L1 bridge is still required for semantics.
(3) Document-root extents are permanently -1; leaf extents are in window/screen space and carry
a constant window-content offset vs DOM viewport (+26,+108 in this private layout). Viewport→
window mapping must therefore derive the content origin from a verified leaf/window source, not
from document-root extents. (4) Some sections return zero per-character extents despite valid
component extents, so character-offset aiming needs the existing line/previous-character fallback.
