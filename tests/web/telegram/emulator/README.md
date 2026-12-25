# Telegram Web A emulator (sanitized, local only)

`emulator.html` and `edge.html` are local static fixtures shaped like Telegram Web A
(Ajaxy/telegram-tt) DOM, derived from prior sanitized fixtures and reports. They contain **no
Telegram code, account data, tokens or network resources** and use pseudonymous text only.

- `emulator.html`: `.Message` rows (`#message-1..6`), decorative `.message-select-control`
  div+svg, three-dot `.message-action-button` and `contextmenu` opening `.MessageContextMenu`
  with role=menuitem rows, selection mode classes `.is-in-selection-mode`/`.is-selected`,
  `.MessageSelectToolbar` (`#sel-count`, native `#select-all`, `#btn-delete/copy/forward`),
  custom `role=checkbox aria-checked` `#message-6 .toggle-pin`, voice play
  (`button.toggle-play`) and empty-name transcribe `div[role=button]`, href-less
  `span.text-entity-link` `@mention` with document-level delegated click, `.EmbeddedMessage`
  quote, double-click reply. `window.__tgEmulator.state` exposes sanitized counters/flags.
- `edge.html`: event-order log (`window.__eventLog`), `isTrusted` recording, `preventDefault`,
  native/custom checkboxes, `aria-expanded`, hidden/inert/aria-hidden/disabled/password/secret/
  covered/offscreen/ambiguous/removed/changed fail-closed targets, and a canary label.

Served only from a local `127.0.0.1` HTTP server started by the test harness. Results:
`results/chromium*.json` and `results/firefox*.json` (sanitized, no page text).

Run everything through the isolated sandbox (private Xvfb + private D-Bus/runtime):

```sh
contrib/webbridge/tools/run_tests.sh
# or individually:
tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_chromium.py
tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_firefox.py
tools/webbridge-sandbox.sh -- python3 contrib/webbridge/tests/test_e2e_consent_chromium.py
```

Note: Telegram Web A has no real accessibility checkbox; `.message-select-control` is decorative
and fails closed (`AriaHidden`). Real selection state is the host `.Message` row class, toggled by
row click/context menu; the architect-approved host-state-backed virtual checkbox
(`show=checkbox`, `SynthKind::Checkable`) is implemented separately by rust-engineer.
