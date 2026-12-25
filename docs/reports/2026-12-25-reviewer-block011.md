# Reviewer — 0.11.0 worktree (virtual checkable / WIT 0.12 / Web Bridge / schema 14 / packaging / terminal-desktop)

Date: 2026-12-25
Reviewer: reviewer
Scope: uncommitted 0.11.0 work in `<repo>` (quick batch A+B+C+W-1 already accepted and not
re-reviewed). No files other than this report and reviewer memory were written; no commits.

## Verdict

**BLOCK — 4 must-fix items.** The virtual checkable contract and state mirror are sound, the
WIT 0.12 / manifest 4 parser and schema 14 migration are consistent, and packaging is clean.
The Web Bridge slice is not releasable as "wired end to end": the `web-events` grant is absent,
the bridge rung is unreachable from the advertised browse/review/mouse surfaces, two browsers
thrash the single-connection actor, and `activate()` fails closed for every non-browser source
because privacy is never "not applicable".

## Evidence collected in this review

No `cargo`/`rustc` was running when checked (`pgrep -a cargo`, `pgrep -a rustc` empty). Tests
were run from prebuilt binaries; newest reviewed source mtime 18:04:20 (`vact.rs`), corresponding
test binaries newer (core 18:06:27, webbridge 18:05:29, fake_peer 18:08:52, telegram_rules
17:37:36 vs source 17:36:09), so the binaries cover the reviewed sources.

| Command | Result |
|---|---|
| `./target/debug/xtask deps` (after `. ./env.sh`) | rc 0: dependency rules ok (60 crates, 342 packages), architecture, environment, entry, `xtask strings: ok (1502 literals, 285 allowed)`, legacy, host feature, secret rule all ok |
| `gorca_core-16f8bd8827354a0b checkable` | 13 passed, 0 failed |
| `gorca_core-16f8bd8827354a0b activate` | 18 passed, 0 failed |
| `fake_peer-42ea7f8eacf1a44b activation_` | 8 passed, 0 failed |
| `telegram_rules-a94dd63877656e5c` | 4 passed, 0 failed |
| Earlier in this review, same prebuilt set | webbridge actor 13, admin 12, host_bin 2; doc-source lib 70; config migration 22; mirror graph 2; plugin-host runtime checkbox 1; sdk_cli 3 — all passed |
| `pkg_digest` on `plugins/dist/gorca.telegram-web` and `gorca.system-scopes` | digests match `plugins/pins.txt` (`bdc65b7f…`, `e29bc067…`); dist/fixture wasm strings show `gorca:ext/*@0.12.0` |

## Must-fix

### MF-1 (High) — `web-events` grant does not exist; bridge dispatch is authorised by `act` alone
- Files: `crates/gorca-plugin-host/src/trust.rs:85-109` (`parse_perm` has no `web-events`; unknown
  grants are rejected), `crates/gorca-plugin-host/src/package.rs:1792-1795` (`step_grant(Activate)
  = Some(Perms::ACT)`), `crates/gorca-plugin-host/src/package.rs:926-961` (prerequisite checks;
  none for bridge/effect), `crates/gorca-daemon/src/plugins.rs:2693-2707` (`plan_allowed` only
  checks `step_grant`; T3 rejected), `crates/gorca-doc-source-atspi/src/source.rs:2951-2987`
  (L1 bridge dispatch after secret/private only), `plugins/telegram-web/manifest.toml:13,42-43`.
  Contract: ADR-0040 §2.1 table (`web-events`), §2.5 "A site plugin that offers `activate` must
  declare the `web-events` grant (plus `offer-actions` effect `activate`), shown with its reason
  at install and enable", WA-5 four-key consent (`web-events`), §7 W-2b row.
- Failure scenario: (a) a plugin that only holds `act` (no `web-events`, because the grant does
  not exist) runs `activate` steps and the source dispatches fixed in-page DOM events once the
  bridge is enabled; the install/enable consent never shows the `web-events` grant or reason, and
  revoking `web-events` per plugin is impossible. (b) A manifest written to the ADR (`grants =
  [..., "web-events"]`) fails to load with `PermError::Unknown("web-events")`, so the documented
  WIT 0.12 / manifest 4 contract is un-declarable.
- Suggested fix: add a `Perms::WEB_EVENTS` bit and `"web-events"` in `parse_perm` (T2 ceiling only;
  consent for third parties if ever allowed), require it in `parse_permissions` (manifest 4) when
  an `activate` step or `activate` effect is declared, mirror the check in daemon
  `vaction_decls_with` and guest admission in `gorca-plugin-host/src/host.rs`, pass the grant
  decision (or a source-side allowed origin/intent set) to the doc source so the L1 rung is not
  callable without it, and add it with a reason to `plugins/telegram-web/manifest.toml`. Update
  the SDK/writing-a-plugin docs and add parse/refusal tests.

### MF-2 (High) — the bridge rung is unreachable from the advertised surfaces; only a plugin `activate` step reaches it
- Files: `crates/gorca-core/src/vact.rs:1843-1851` (the only production `DocAction::Activate`
  construction); `crates/gorca-core/src/browse/commands.rs:4751-4757` (browse Enter emits
  `DocAction::Click`/`ClickAnnounced`), `crates/gorca-core/src/review/commands.rs:5765`,
  `crates/gorca-core/src/commands/mouse.rs:301-305`, `crates/gorca-core/src/browse/elements.rs:177-181`
  (elements list), `crates/gorca-doc-source-atspi/src/source.rs:2990-3015,3049-3052` (`Click` and
  `Invoke` go straight to `action_legacy`/`invoke_action`; `activate()` is never entered).
  Claims: `docs/user-guide/webbridge.md:3-6,60-63`, `docs/release/0.11.0-rc-notes.md:13-17`,
  `docs/decisions.md:573` ("wired end to end"), `docs/status.md` Web Bridge paragraph.
  Contract: ADR-0040 §2.8 ("Browse Enter... uses the unified activation request (`Primary`), which
  now includes the bridge rung"; "`review.activate` and `mouse.left_click_item`/`right_click_item`
  route doc nodes through the same request (`Primary`/`ContextMenu`)"), §7 W-2b exit
  ("Mention/sender/menu/selection/checkbox fixture matrix 100%").
- Failure scenario: a user installs the extension, grants `https://web.telegram.org`, enables
  `[webbridge] enabled = true`, and presses Enter on an href-less `@mention` (or uses
  `review.activate`, `mouse.left_click_item`/`right_click_item`, or the elements list). The core
  sends `DocAction::Click`; the source runs engine `Click` and returns `Refused` if no action
  exists. The bridge is never consulted, the activation fails, and the pointer fallback is not
  this ladder's. Only the Telegram selection checkbox (a `VActStep::Activate`) exercises L1. There
  is also no gorca-through-bridge private-session test (only fake-bridge unit tests in
  `fake_peer.rs` and the standalone extension E2E in `contrib/webbridge/tests`).
- Suggested fix: either implement the §2.8 routing now (browse Enter/review/mouse Primary &
  ContextMenu emit `DocAction::Activate` when the source advertises `ActivationCaps::EVENT_DISPATCH`
  or the node has no engine action; keep existing engine-first and pointer-fallback behaviour when
  no bridge), add a private-session test that drives daemon → bridge → emulator, or (if this is an
  explicit W-2a scope cut) remove "wired end to end" and the mention/context-menu promises from
  the guide, RC notes, status and decision line and list the gap under pending release work.

### MF-3 (High) — one connection slot; Firefox + Chromium thrash and cancel each other's requests
- Files: `crates/gorca-webbridge/src/actor.rs:433-469` (every accepted connection calls
  `fail_all` and aborts the previous reader; single `conn: Option<Conn>`), `actor.rs:63` (allow-list
  includes both `gorca-web@gorca.local` and the Chromium ID), `actor.rs:1251-1295`
  (`fail_conn_pending`/`fail_all`), `contrib/webbridge/extension/src/background.js:92-101,123-131,149-156`
  (reconnect every 500–1000 ms; `backoff` reset to 500 on `hello_ack`).
  Packaging/docs: `crates/gorca-webbridge/src/admin.rs:119-131` writes both browser manifests,
  `docs/user-guide/webbridge.md:29-32` (`--browser firefox,chromium`), manifests for both browsers.
- Failure scenario: both browsers are running and each gorca-web instance has at least one granted
  origin (the normal dual-browser setup the package suggests). A connects; B reconnects 500 ms
  later and evicts A (`fail_all`, reader abort, socket close → host exits → port disconnect); A
  reconnects 500 ms later and evicts B. The bridge ping-pongs every ~0.5 s forever: `BridgeState`
  flaps, the `connections` counter grows without bound, and any pending resolve/dispatch is failed
  with `Disconnected` on each switch, so activations fail intermittently. ADR-0040 §2.3 says one
  actor "per browser process/port".
- Suggested fix: hold connections in a map keyed by connection id (and bind hello metadata,
  pending requests, dispatch-inflight and permission updates to the connection that owns them);
  route a request by source/browser or the connection that most recently resolved the target;
  `fail_conn_pending` only that connection on disconnect. Add an actor test with two concurrent
  connections.

### MF-4 (Medium) — `activate()` fails every non-browser source with `Secret` (blocks L0 engine and pointer rungs)
- Files: `crates/gorca-doc-source-atspi/src/factory.rs:583-591` (`config.privacy` is
  `WebEngine::Gecko`/`Blink` only for recognised browsers, else `None`),
  `crates/gorca-doc-source-atspi/src/source.rs:888-889,1188-1193` (privacy probe never starts when
  `privacy == None`, so `privacy_status` stays `Unknown`), `source.rs:2917-2922` (`activate()`
  refuses anything but `PrivacyStatus::Normal` before L0), test encoding the unknown-web case
  `crates/gorca-doc-source-atspi/tests/fake_peer.rs:3896-3920`.
- Failure scenario: with WIT 0.12 / manifest 4, a first-party plugin offers `show = checkbox` or an
  `activate` step on a native GTK app (the generic contract, not Telegram). The core emits
  `DocAction::Activate`; the source's privacy status is `Unknown` because no browser privacy probe
  exists for that app, `activate()` returns `ActivationFailure::Secret` before trying the engine
  action or the pointer fallback, and the control always fails. The same happens in a web document
  in a browser the factory did not classify as Gecko/Blink. The generic virtual-checkable contract
  in ADR-0029 r2 / ADR-0040 r2 is therefore usable only on classified browsers.
- Suggested fix: distinguish "not a web document" from "web document with unknown privacy". Set a
  `PrivacyStatus::NotApplicable` (or treat `None` as not gated) only when the document has no web
  facts (`WebFacts.tag` absent) and is not a recognised browser; keep `Unknown` → fail-closed for
  web documents with an unrecognised engine. Add a source test with `privacy == None` and a
  non-web node asserting the engine action (and pre-dispatch pointer fallback) runs.

## Should-fix

### S-1 (Medium) — explicit `verify = children | focus-or-window | any` is a silent no-op
`crates/gorca-core/src/vact.rs:1806-1834` sets `state_window` only for `State`; any other kind
leaves `verify = None`, so `vact_continue` (`vact.rs:1592-1614`) finishes immediately with no wait,
no timeout and no audit entry; the source ignores `act.verify` (`source.rs:2910-2987`). ADR-0040
§2.6 says `Children`/`Any` timeouts are reported in explain/audit. Either implement the wait/audit
for these kinds or reject them in manifest/WIT validation until supported.

### S-2 (Medium) — "fails closed before any bridge call for autocomplete secret fields" is unverified in real engines
Source-side secret detection (`crates/gorca-doc-source-atspi/src/identity.rs:282,296-305`) is
belied by `redact::is_sensitive` (only `Role::PasswordEntry`) plus `autocomplete`/`type` AT-SPI
attributes whose only producer is the raw attribute interner (`wire.rs:217-221`); the test
injects them synthetically (`fake_peer.rs:3648-3652`). Real Firefox/Chromium exposure of
`autocomplete`/`type` as AT-SPI object attributes is not verified in any fixture; if absent, the
resolve frame (descriptor only, no text) is sent and the extension refuses at resolve. Also
`crates/gorca-connector-atspi/src/decode.rs:122-145` omits the two new keys although its comment
says it carries "the same attributes the document source delivers". The guide (`webbridge.md:66`)
and RC notes (`0.11.0-rc-notes.md:20-22`) overstate. Verify with a live browser fixture and add
the keys to `decode.rs`, or narrow the claim to role-based password fields.

### S-3 (Medium) — production extension manifests are Telegram/localhost-only while the guide promises arbitrary sites
`contrib/webbridge/extension/manifests/manifest.chromium.json:10-14` and
`manifest.firefox.json:14-18` list only `http://127.0.0.1/*`, `http://localhost/*`,
`https://web.telegram.org/*` in `optional_host_permissions`. A user following
`docs/user-guide/webbridge.md:40-42` on any other site cannot grant the origin. Remove localhost
from the shipped manifest and either implement a general origin list/UX or state the preview's
Telegram-only origin scope in the guide.

### S-4 (Low–Medium) — `ActionFailed` / `ActionDone` matching is too loose for `ActivateEngine`
`crates/gorca-core/src/vact.rs:2644-2669` matches `ActionFailed` for any pending `ActivateEngine`
on the same doc ignoring the node; `doc_actor/mod.rs:1803,1995` emits `ActionFailed` for failing
`Click`/`ClickAnnounced`/`Invoke` actions. An interleaved failing click/invoke on the same doc
fails the activation step. `vact.rs:2523-2560` accepts `ActionDone` (Invoke-only, `doc_actor/mod.rs:1925`)
for an `ActivateEngine` pending if the node matches. Key notices by action kind or carry the
target/request id.

### S-5 (Low) — bridge state, extension `enabled`, and revocation edge cases
`actor.rs:1056-1058` publishes `BridgeState::Ready` even when `config.enabled == false`
(`hello_ack_ok(&salt, self.config.enabled)`), so diagnostics show Ready while `precheck` refuses
`NotEnabled` (falls to `NoMechanism` → pointer). `background.js:314-326` does not re-check origin
permission on `dispatch` (only the content-script handle/origin binding and the daemon's
`permissions` frame), and the guide's "revoking either stops dispatch immediately"
(`webbridge.md:51`) is a small TOCTOU during the 150 ms resolve→dispatch window. State the
approximation or re-check origin on dispatch.

### S-6 (Low) — model/test hygiene around the checkable and bridge
`crates/gorca-model/src/synth.rs:389-393` compares `Check as u8 == Select as u8`; reordering either
enum silently breaks the truth table (the truth-table test catches it today, but compare variants
explicitly). Test gaps: `translate.rs:5845-5907` says "the shared 256 total is respected" but
asserts `synth_nodes() == 2`; no resync, container-spanning-control, or T3-writer test; no
gorca-through-bridge private-session test; `tests/web/telegram/sel.html` (referenced by the
modified `run.sh`), `tests/web/telegram/emulator/**`, `tests/harness/representation/smoke_*.py`,
`tools/webbridge-sandbox.sh`, `crates/gorca-webbridge/` and `contrib/webbridge/` are untracked and
must be committed with the work (a few `sel.html`/emulator/result artefacts are fine to keep out if
the runner does not need them; `sel.html` is needed by `run.sh`).

### S-7 (Low) — terminal/content-map boundary edge cases
`crates/gorca-core/src/representation/commands.rs:296-310` (`terminal_scope_excluded`) only peeks a
`Ready` field cache; on the first `browse.map` press in a terminal with `Missing`/`Pending` cache
the command reports the generic/native fallback and may start a related lookup, and only a later
press says the terminal-excluded message. `map/commands.rs:268-280` can still open an existing
experience snapshot when `terminal_excluded` is set (experience eligibility excludes terminals and
`app_has_terminal` apps, so currently no content leak; keep the guard explicit for future
snapshots). `representation/commands.rs:262-264` (`node_in_terminal`) returns false (fail-open)
when a snapshot lacks `PARENT`; graph snapshots always carry it today.

### S-8 (Low) — doc/comment nits
`docs/config-reference.md:577-580` says the 13→14 migration "only stamps the version and adds
`[webbridge] enabled = false`" (it only stamps; the default applies) and names only schema11/12
fixtures; `wit/gorca-ext-0.12/*` retains several "0.11" comments; untracked `wit/gorca-ext-0.10`
and `wit/drafts/gorca-ext-0.11` are stale October directories that should not be carried into the
release commit; `docs/release/0.11.0-rc-notes.md` / `webbridge.md:51` wording issues covered above.

## Verified as correct (not findings)

- **Virtual checkable**: `checkable_state` matches ADR-0029 r2's truth table (Check On/Off/Mixed,
  Select On/Off, conflict → `None`), `checkable_expected` Off/Mixed→On, On→Off; `translate.rs`
  builds a model-only `SynthKind::Checkable` leaf after the host, role Checkbox, `NameFrom::Author`,
  derived sem revision, read-only mirror (no local flip), dissolves/withholds on absent/conflicting
  state, secret host/ancestor (`speakable::secret` at `translate.rs:2214`), and any visible native
  checkable in the host subtree; at most one checkbox per host (`plugin_port.rs:1309-1322`, keeping
  the first admitted); T3 degrades/drops (`plugin_port.rs:1376-1405`, `daemon/plugins.rs:2701-2706`);
  first-party Toggle/Select non-destructive only; `synth_nodes() < MAX_SYNTH_NODES` shared budget;
  `checkable_name` bounded to 80 chars on a char boundary; `report.virtual_buttons` gate via
  `vbutton_of` (Button+Checkable); Telegram stable label `vact-select-message`, real `.Message`
  host, no synthetic toolbar/menu, exit dissolves; `VactVerify::Exact` 300 ms deadline →
  `VactError::Unverified` → `VactionsNoEffect`, no retry, and a pre-dispatch engine refusal falls to
  `vact_activate_pointer` with the Exact check retained.
- **WIT 0.12 / manifest 4**: all 0.12 packages at 0.12.0; `activate` intent/verify/step and
  `show-as.checkbox`; v4-only gates for `checkbox`, `activate`, effect `activate`; verify range
  50..=1500 with default 300; permissions parse closed with reasons; older v2/v3 manifests still
  parse; SDK/host/instance/package constants aligned 0.12.
- **Schema 14**: default `[webbridge] enabled = false`; stamp-only 13→14 (`migrate_13_to_14`);
  explicit values/comments/unknown keys preserved (migration 22/22); safe mode and shadow force off;
  restart-scoped; `classify` privacy; defaults block matches `gorca config print-default`.
- **Bridge protocol/actor (single-client behaviour)**: 4-byte LE length + JSON ≤64 KiB; closed
  validators and forbidden reply keys; `SO_PEERCRED` uid + `/proc/<pid>/exe` basename allow-list;
  socket 0600 in 0700 dir; proto/ext-id handshake; origin permission precheck against the
  extension's granted origins on resolve; fail-closed error mapping with phase (pre-dispatch
  fallback only; post-dispatch never retries/falls back); 20/s burst 40 token bucket; max pending
  8; one in-flight dispatch; 150 ms deadline; bounded channels; no network/eval/new Function/DOM
  creation or page listeners in the extension; fixed audited recipes; opaque `h_`+128-bit handles
  in the isolated-world Map; `isTrusted` never forged.
- **Daemon/config/CLI**: bridge bound only when enabled and not safe/shadow; `Arc<dyn
  ActivationBridge>` passed into the source factory; `gorca webbridge install|uninstall|status`
  writes mode-0600 manifests with pinned extension IDs and refuses a missing/non-exec host; no
  profile edits.
- **Packaging**: separate `gorca-webbridge` package (`debian/control:46-62`,
  `debian/gorca-webbridge.install`, no maintainer scripts), static-musl host checks (no
  `PT_INTERP`/`NEEDED`, no UPX), extension assets validated (exact files, MV3, pinned Chromium key
  / Firefox gecko id), Recommend from `gorca`, Suggests browsers; bundle/portable/verify-debs/
  pre-publish-audit/install-dev wired; `xtask deps` environment/entry/strings/legacy/secret ok.
- **Terminal/desktop fixes**: mirror parent-link adjacency used for lazy `Count`/`Unknown` parents
  in graph snapshots (2/2 tests), StablePath unchanged; `coverage_context` Focus/Review fallback to
  desktop; terminal boundary helpers and map/related/coverage strings; `browse.map` added to
  `ContextMask::FOCUS_BROWSE_REVIEW` and all four presets (chooser count 176); native fallback
  wording.

## Not verified / open

- Real Firefox ESR and Chromium behaviour of `GetAttributes` for `autocomplete`/`type`, and the
  real-browser E2E was run only against the local emulator by the W-2a report (not re-run here;
  sandbox/browser E2E is heavy and out of the targeted-test budget).
- No live or full private-session gorca→bridge flow: `source.rs` ladder tested only with the fake
  bridge (`fake_peer.rs:3704-4070`).
- Packaging builds (deb/bundle/portable) were inspected, not rebuilt in this review; CI/clean-clone
  evidence gates remain pending per the RC notes.
- Full workspace `cargo test` / clippy / fmt were not run (per brief: targeted tests only).

---

## Re-check of the 4 must-fix findings (2026-12-25, later worktree)

Verdict: **all four must-fix items fixed; no residual blocker.** Docs sync/re-release and the
browser emulator E2E remain pending by the coordinator's plan and were not part of this re-check.
No cargo/rustc was running; tests were run from the prebuilt binaries listed below (core binary
19:09:53 newer than the newest core source 19:09:04; webbridge binaries 19:11:52; plugin-host
19:04:39/19:11:50; daemon 19:06:16 and `plugin_runtime` 19:06:56).

| Must-fix | Status | Verification |
|---|---|---|
| MF-1 `web-events` grant | **Fixed** | `Perms::WEB_EVENTS = 1 << 14` and `"web-events"` in `trust.rs:69,104`, removed from left ceiling and T3 never holds it (`trust.rs:122,232-240`); manifest v4 prerequisite (`package.rs:933-938`), `step_grant(Activate) = WEB_EVENTS` (`package.rs:1800`), effect and every step validated (`package.rs:972-979,1853-1861,2031`); guest admission requires it (`host.rs:1383,1410`) and `web_events` is propagated from effective grants (`daemon/plugins.rs:2457,2495,2510-2513,2698`); source refuses L1 without it (`source.rs:2970-2973`); Telegram manifest/i18n and rebuilt dist (`manifest.toml:17,28`, `reason-web-events`; pin `d746a1b5…` matches `pkg_digest`). Tests: plugin-host 117, runtime 26, telegram_rules 4, sdk_cli 3, daemon `vaction` 2, `webbridge` 3, `plugin_runtime` 18; source `activation_without_the_web_events_grant_never_calls_the_bridge` passes. |
| MF-2 routing | **Fixed** | Browse Enter (`browse/commands.rs:4796`), elements (`browse/elements.rs:180`), review (`review/commands.rs:5772`), mouse left/right (`commands/mouse.rs:398-414`) now emit `DocAction::Activate` (`Primary`/`ContextMenu`, armed name carried via `announced_name` and checked in `source.rs:3228`); remaining `Click` is only the old notice path. `NoMechanism` maps to `ActionNoAction` (`doc_actor/mod.rs:1933-1936`) and each surface falls back to its pointer rung (`browse/commands.rs:3201-3257`, `review/commands.rs:6359-6367`, `commands/mouse.rs:286-318`); end states `Activated`/`ActivateFailed`/`ActionFailed`/`ActionDisplaced` handled (`browse/commands.rs:3042-3080,3183-3294`; `review/commands.rs:6359-6404`; vact `vact.rs:2705-2736`). Tests run green: `enter_on_a_link_with_no_action…`, `elements_list_activate_secondary` (2), `activate_and_move_focus_on_doc_nodes` (1), `doc_item_click_falls_back` (1), `item_clicks_try` (1), `s15_doc_pointer_rows` (1, right-click ContextMenu + pointer fallback), `virtual_checkable` (11), `explicit_non_state_verify_kinds` (1), `virtual_controls_fill_the_shared_256_node_budget` (1). |
| MF-3 actor connections | **Fixed** | `conns: HashMap<u64, Conn>` with `max_connections` default 8 and no accept eviction (`actor.rs:49-50,71,382-406,431-504`); per-connection pending (`Pending.conn`) and per-connection `dispatch_in_flight` (`actor.rs:1249-1267`); browser-hint + origin routing (`actor.rs:598-604,652-720`); disconnect fails only its own pending (`actor.rs:1108-1121,1302-1337`); state recomputed from aggregate connections (`actor.rs:506-517,1050-1106`); `snapshot` picks newest handshaken client (`actor.rs:1195-1218`); bounded channels and `max_pending` remain. Tests: lib 12, actor 15 (incl. `coexisting_browsers_route_by_hint_and_keep_pending_requests`, `connection_bound_refuses_excess_clients_without_disturbing_ready_ones`, `disconnect_fails_only_its_own_pending_and_reconnect_recovers`), host_bin 2 — all pass. |
| MF-4 privacy for non-web docs | **Fixed** | `PrivacyStatus::NotApplicable` (`source.rs:841-848`) initialised when `config.privacy == None` (`source.rs:1240-1246,1342-1346`); `activate()` allows `Unknown`/`NotApplicable` only for `privacy == None && !has_web_facts()` (`source.rs:2928-2941`, `identity.rs:543-545`); secret roles/ancestors and unknown-privacy web docs still fail closed (test `activation_refuses_secret_targets_and_secret_ancestors_before_the_bridge`, `activation_refuses_private_windows_and_unknown_privacy_before_the_bridge` pass); native engine then pointer fallback `activation_on_a_native_app_runs_engine_and_pointer_fallback_without_privacy_probe` passes. doc-source lib 70, fake_peer 69 (10 activation tests) all pass. |

Should-fix items requested in the re-check also verified: explicit verify kinds wait and time out
(`vact.rs:1882-1975`, test `explicit_non_state_verify_kinds_wait_for_their_window_and_time_out_unverified`);
`autocomplete`/`type` added to `decode.rs:144-145` with test; shipped manifests list only
`https://web.telegram.org/*` (`manifest.{chromium,firefox}.json`); `ActionFailed`/`ActionDisplaced`
carry `node` and vact matches node-keyed (`doc_actor/mod.rs:244,272,1808,1952,2003`;
`vact.rs:2705-2718`); 256-node budget test `translate.rs:5915-5946` fills the budget and passes;
`tests/web/telegram/sel.html` is staged (`git status` `A`). `xtask deps` rc 0 (60 crates, 342
packages; strings 1502/285; legacy/secret/env ok).

Residual notes (non-blocking, for the pending docs/sync pass):
- Explicit `verify = children|focus-or-window|any` now times out as `Unverified` through
  `vact_fail` and therefore speaks "No effect"; ADR-0040 §2.6 says those kinds' timeouts are
  reported only in explain/audit, not spoken. Align either the speech path or the ADR wording.
- MF-4's non-web allowance keys on "no node has a web `tag` fact". A web document in a browser
  that is neither classified Gecko/Blink nor exposes `tag` attributes would be treated as
  non-web; currently acceptable for the known engines, worth a comment/test when another engine
  is added.
- Wrong-connection replies (`actor.rs:810,825`) still `pending.remove(&rid)` before filtering
  `p.conn == cid`, which drops another connection's pending job without failing its caller;
  rids are per-daemon and pinned extensions are trusted, so low risk, but filter before remove
  is cleaner.
