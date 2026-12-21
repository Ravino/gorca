# Block 0.3.0 review: plugin SDK preview and application-scoped plugins (`c90a5cee`)

Date: 2026-12-21. Reviewer. Scope: commit `c90a5cee` (ADR-0031 slices 12d–12g, schema 7
`report.addon_*`, RS-1 planner, K0 `world = "data"` + `gorca.system-scopes`, identity evidence,
application-scoped T3 plugins, `[[watch]] role / accessible-id`, AP-2/AP-3, SDK `sdk/new/build`,
developer guide). Cross-checked against
`docs/reports/2026-12-21-wasm-engineer-block030-sdk-app-plugins.md`, ADR-0031, ADR-0019,
ADR-0026, ADR-0032, `docs/plan/phase-3.md`.

## Verdict: **FAIL** (12d–12f pass with small fixes; 12g must not be marked Done as-is)

Must-fix: **3** (M1 terminal fail-closed is bypassed by an in-flight reply, proven by probe;
M2 no `Boundary::Document`/`Boundary::Peer` for application scopes, so a T3 plugin trusted for a
browser reads all web-document rows across origins; M3 `[[watch]] accessible-id` is never
populated for application rows, so the advertised 12g watch key silently never matches).
Should-fix: 7 (MV-9 skipped when the data package is absent; input-policy toggle blind to T3 app
plugins; docs promise a nonexistent `--ext-dev`; 12g gate set G-21..G-25 missing and AP-2 only
tested on web-style rows; dead desktop attestation is spoofable when wired; RS-1 counter has no
decay and counts over-cap matches; startup add-on notices can race the settings load). Nits: 6.

## Verification performed (all in `/tmp/gorca-review-030-target`, `debug=0`, cleaned after)

- `cargo test -p gorca-plugin-host --test sdk_cli` -> 3 passed in 11.28 s (G-15 `new`+`build`
  genuinely compiled the scaffold; `wasm32-wasip2` is installed).
- `cargo test -p gorca-plugin-host --test mv9_check` -> 1 passed.
- `cargo test -p gorca-plugin-host` -> full suite green (114 lib + 25, 13, 12, ...; 1 ignored).
- `cargo test -p gorca-config --test migration` -> 11 passed.
- `cargo test -p gorca-core --lib plugin_port::tests` -> 43 passed;
  `commands::tests::addon_notices` -> 1 passed.
- `cargo test -p gorca-daemon --test plugin_local -- g10_ g18_ g20_ g16_` -> 5 passed;
  `g14_ g5_` -> 2 passed.
- `cargo clippy -p gorca-plugin-host -p gorca-config --all-targets -- -D warnings` -> clean
  (24.9 s). `cargo run -p xtask -- deps|strings|legacy` -> all ok.
- No `unwrap()`/`expect()`/`panic!` added in non-test production code (all added hits are in
  `#[cfg(test)]` modules). No blocking IPC on a hot path; the only new blocking work is in the
  documented blocking plugin load and CLI paths.
- Probe `/tmp/probe-reply` (external crate depending on `gorca-core`, `PluginBridge` +
  fake `ScopeRunner`, app-scope default `ScopeSpec`) reproduced M1; output:

```
job sent plugin=0 t=2 targets=[1]
after terminal: pending=0 live=0
ops after late reply: 1
PATCH node=1 plugin=p0 write=Val(Name("LEAKED FROM TERMINAL"))
live tokens after terminal = 1
jobs scheduled after a post-terminal attribute change: 1
  job plugin=0 targets=[1]
VERDICT: FAIL-OPEN (fact admitted after terminal)
```

## Must-fix

### M1. Terminal fail-closed is bypassed by an in-flight third-party reply (AP-3 / G-28 / SS-5-deferred)

- Files: `crates/gorca-core/src/plugin_port.rs:2310-2345` (`end_third_parties`), `:2732-2854`
  (`admit`, `ReplyBody::Done` at `:2818-2833`), `:2857-3045` (`admit_done`, `live.insert` at
  `:3039`), `:2231-2233` (`set_opaque` left branch), `crates/gorca-core/src/app_actor.rs:1177`
  (`has_terminal: false` always).
- Failure scenario: a T3 app-module plugin is active on an Ordinary application and a
  background job for a watched node is in flight in the runner when a `role = "terminal"` row
  is upserted. `upsert` (`:2058`) sets `app_has_terminal` and `end_third_parties` clears
  `pending`/`inflight`/watched entries, but the runner still returns the job's reply.
  `admit`/`admit_done` never consult `app_has_terminal` (or that the target is still watched):
  the `Done` reply is admitted, a `FactOp::Patch` is emitted and a live third-party token is
  re-created (`live.insert`). That token enters `rev`; a later attribute change on the node
  calls `touch_with(true)` -> `invalidate`, which sees the residual empty `watched` entry of the
  node (removed only after `touch_with` at `:2077-2086`) and calls `mark_dirty` for the third
  party, so new third-party jobs are scheduled **after** the terminal was seen (probe above:
  1 patch admitted, `live_len = 1`, 1 new job). Same root cause: `set_opaque`'s "left" branch
  (`:2231-2233`) and `ReplyBody::Unmasked` mark third-party dirty with no terminal gate;
  a late `Done` can also inject `guest_vacts`/`guest_groups` and `extent_claims`, which are
  only filtered by `opaque`, not by `app_has_terminal` (`:1175-1210`, `:1560-1600`).
- Additional gap: `app_actor.rs:1177` hard-codes `has_terminal: false`, so
  `classify_app(..., has_terminal)` (`sysscope.rs:520-549`) and daemon `Entry::matches`
  (`daemon/src/plugins.rs:625-640`) never see a terminal at scope open; a T3 plugin is
  instantiated and can be scheduled on pre-terminal rows (window title, menus) before the
  terminal row arrives. G-28 ("a scope containing a `terminal` node classifies `Unknown` for
  T3") is therefore only approximated.
- Fix: gate every admission and scheduling path on `app_has_terminal` for third parties
  (`admit_done`, `admit` Mask/Unmask/Failed, `mark_dirty` or its callers, `touch_with`,
  `set_opaque` left branch, action/policy refresh); drop replies for targets that are no longer
  watched by that plugin; notify the runner to cancel/ignore ended third-party jobs when the
  terminal arrives; consider a `terminal_seen` latch in `ScopeSpec` set by the writer so the
  scope closes cleanly at the first terminal row, and add the in-flight-reply test (extend
  `plugin_port/tests.rs:2336-2376`).

### M2. Application scopes have no `Boundary::Document` / `Boundary::Peer` (AS-3, SC-5 absorbed, G-23)

- Files: `crates/gorca-core/src/app_actor/fuse.rs:507-514` (`reopen_plugins` never calls
  `set_opaque`; unlike `doc_actor/fuse.rs:613-635` `sync_opaque`), `crates/gorca-daemon/src/plugins.rs:589-641`
  (`Entry::matches` lets any Ordinary app scope open a T3 app plugin, including browsers),
  `crates/gorca-core/src/app_actor/fuse.rs:953` (every app snapshot row is upserted into the
  bridge), guide `docs/guide/writing-a-plugin.md:134-136`, `README.md:149-153`.
- Failure scenario: a user trusts an app-module plugin with `apps = ["firefox-esr"]` (or
  `exe:/usr/bin/chromium`). The browser peer classifies `Ordinary` and the bridge opens over
  the application mirror, which contains the browser's web-document subtrees (`SemRole::DocumentWeb`
  and children; X-10 exists in `app_actor/fuse.rs:1034-1150` precisely because those rows are
  in this actor). `Row.name` carries web accessible names (StaticText names are the text), and
  every app row is delivered; there is no opaque set, so a T3 plugin with `read-names` and
  `[[watch]] role = "statictext"` receives page content from **all tabs and origins** (only
  X-10 private windows and X-5/X-6 secrets are marked), bypassing the site-plugin exact-host
  and origin/generation binding (`SC-2`) the trust review is based on. The same absence means
  foreign peers referenced from the app tree are not cut either. The implementer report lists
  "per-peer boundary enforcement pass-through" as a known limit, but the ADR marks 12g to
  include `Boundary::{Peer, Document}` and G-23, and the guide states "An application plugin
  sees only the application process it matched; embedded web documents are opaque" while
  `README.md:151` states third parties never run in terminals (also untrue per M1).
- Fix (choose one before shipping 12g): implement the opaque sets in `app_actor` (document
  nodes / DocumentWeb role subtrees + foreign relation targets -> `set_opaque`) and test G-23;
  or fail closed by refusing T3 `app-module` scopes on any peer whose tree contains a
  `DocumentWeb`/`Document`/`Iframe` node (or excluding browser toolkits) until boundaries
  exist. Correct the guide/README claims in either case.

### M3. `[[watch]] accessible-id` never matches application nodes (AP-8 feature dead)

- Files: `crates/gorca-daemon/src/plugins.rs:2277-2287` (`watch_hits` passes `row.dom_id` as
  `accessible_id`), `crates/gorca-core/src/plugin_port.rs:170` (`attr("id"|"accessible-id")`
  maps to `dom_id`), `crates/gorca-core/src/app_actor/fuse.rs:235` (`dom_id: rec.dom_id`),
  `crates/gorca-connector-atspi/src/decode.rs:153-165` (`keep_sem_attrs` keeps only
  `wants_attr`), `crates/gorca-sem-atspi/src/attrs.rs:81-116` (`WANTED_ATTRS` has no `id`/
  `accessible-id`), `crates/gorca-sem-atspi/src/record.rs:251-260`. The only producer of
  `dom_id` is the document source (`crates/gorca-doc-source-atspi/src/source.rs:1487-1500`,
  HTML `id`), and the AT-SPI `AccessibleId` property/attribute is never read anywhere in the
  connector (`grep accessible-id|AccessibleId` has no connector hit).
- Failure scenario: an author writes `[[watch]] accessible-id = "send"` or
  `accessible-id = "ticket-list"` as documented in the guide (`docs/guide/writing-a-plugin.md`,
  manifest schema) and ADR-0031 AP-8. In an application scope every row has `dom_id == None`,
  so the watch never matches, `derive` is never called, and `model::attr("accessible-id")`
  returns nothing — silently, with no check/trust warning. Only `role` works for apps. Tests
  only exercise `Watch::matches_ext` (`package.rs:3703`) and never an app row
  (`g10` uses `apps` selectors, not watches).
- Fix: request/expose AT-SPI `AccessibleId` in the connector (bounded, into `SrcRecord.dom_id`
  or a dedicated field), wire it through `Row` to `watch_hits`, and add a daemon test where an
  app row with an accessible id matches; or remove the key from the manifest schema/guide
  until the connector supports it.

## Should-fix

### S1. MV-9 is skipped (fail-open) whenever `gorca.system-scopes` is absent/unloadable at check/trust/install

- Files: `crates/gorca-plugin-host/src/package.rs:2560-2565` (`if let Some(scopes) = scopes`
  guards `check_mv9`), `crates/gorca-plugin-host/src/admin.rs:466-468` (`sys_scopes` returns
  `None` silently), callers `admin.rs:686,719,898,994`.
- Scenario: portable/older install without `/usr/lib/gorca/addons/gorca.system-scopes`, or a
  tampered/unparsable data package: `gorca plugin check` and `trust` accept an app-module
  manifest naming `gnome-shell`, `pinentry-gnome3` or `python3`; the user gets no
  `system-identity` refusal and can trust it. Runtime is still fail-closed (daemon
  `load_system_scopes` fails -> `system_scopes = None` -> `classify_app` `Unknown`, and
  activation re-validates if the data later loads), but the ADR requires MV-9 at check and
  trust, and the user sees a green check on a forbidden manifest. `mv9_check.rs` only tests
  with the data installed.
- Fix: when the data package cannot be loaded, refuse third-party `app-module` inspection with
  an explicit code (e.g. `system-identity`/`scopes-unavailable`) at check/trust/install, or at
  minimum fail when `world == AppModule && tier.is_third_party()`; add the missing-data test.

### S2. Input-policy toggle cannot detect T3 application plugins (`addon-keys-off` is never written)

- Files: `crates/gorca-core/src/commands/input_profile.rs:831-848` builds a `ScopeSpec` with
  `evidence: Unknown, same_uid: false, has_terminal: false`; `daemon/src/plugins.rs:1244-1255`
  `declares_pass` -> `Entry::matches` -> `classify_app(...)` returns `Unknown` for a third-party
  app scope, so `input_addon_declares` is always `false` for T3 app-module plugins.
- Scenario: a trusted T3 app-module plugin declares `input-policy` + `pass-keys` for an
  ordinary app. When the user toggles add-on keys off in that app, the code writes `pin-focus`
  instead of `addon-keys-off` (`:697-701`), so the T3 pass-key set stays active. The bridge's
  own policy refresh uses the real scope with evidence, so the keys themselves do work — only
  the safety toggle is blind to them.
- Fix: carry the verified evidence/same_uid/has_terminal (or the resolved scope) into
  `ScopeInfo` and reuse the same classifier in `declares_pass`; add a test with a T3 app
  plugin declaring pass keys.

### S3. Developer guide and generated scaffold README document a nonexistent `--ext-dev` flag (AU-6)

- Files: `docs/guide/writing-a-plugin.md:147-149`, `crates/gorca-plugin-host/src/sdk.rs:459-461`
  (scaffold README), compared with `crates/gorca-daemon/src/cli.rs:400-500` and `parse_args`
  (`--ext-dev` is not parsed, `PluginOptions` has no dev field, `Source::DevDir` is only used
  in `log_refusal`/`classify` and no package loader reads a dev directory).
- Scenario: every author following the guide's "Development loop" runs `gorca --ext-dev DIR`
  and gets "unknown argument `--ext-dev`". The section says it "is the inner loop". G-15 covers
  `new`+`build`, not the dev loop.
- Fix: either implement `--ext-dev` (T3-dev, `dev.<id>`, session-only trust, as ADR-0031 AU-6
  specifies) or remove the flag from the guide and scaffold README and point authors at
  `build --install --trust` with a temp XDG dir.

### S4. 12g gates G-21..G-25 are missing, and AP-2's text-only path is not tested on application rows

- Files: `crates/gorca-core/src/app_actor/fuse.rs:226-237` (`row_of` always sets `text: None`
  for application rows), `crates/gorca-core/src/plugin_port/tests.rs:2303-2376` (AP-2/AP-3 tests
  injects web-style rows with `text`), report §Landing ("new tests: ... core AP-2/AP-3 ..."),
  ADR-0031 §2.10 gates table.
- Scenario: G-21 identity matrix (binary copy, unshare impostor, user-writable desktop file,
  spoofed `app-gnome-*` scope, spoofed name/comm/cmdline), G-22 multi-process fixture, G-23
  boundaries, G-24 flatpak proxy unit + ignored live probe, G-25 10k/s storm and no-O-3-warm
  property all have no test in the commit. In application scopes every `Row.text` is `None`, so
  AP-2's "text-only change never triggers a T3 derive" can never fire there (`text_only` is
  always `false` because both old and new text are `None`); a native node's content arrives
  as `name`, and by ADR AP-2 a name change does trigger a derive. The text-only test therefore
  proves only the document-scope shape, and `model::text`/`read-text` is inert for application
  plugins (worth stating in the guide/ADR).
- Fix: add at least the pure-fixture gates (G-21/22/24 synthetic `/proc`, G-25 storm property at
  the bridge with app-shaped rows) and be explicit in the ADR/report that AP-2 only governs
  document scopes while native content lives in `name` (or implement row text for app scopes
  and test the storm there).

### S5. Desktop attestation is dead code and spoofable as written (before helper wiring)

- Files: `crates/gorca-connector-atspi/src/proc.rs:396-475` (`#[allow(dead_code)]`
  `desktop_attestation`, `desktop_exec`), `:286-302` (`evidence_from_identity` drops the
  canonical path on the helper wire), `fetch/mod.rs:661` (`evidence` always from the
  connector's own evidence).
- Scenario (when wired): any user process can create a scope named
  `app-gnome-org.gnome.gedit-3.scope` (`systemd-run --user --scope --unit=...`) and pass
  `/usr/bin/gedit` anywhere in its argv; `desktop_attestation` checks only that the Exec=
  program appears in argv (`:446-448`), not argv[0] or the script argument of an interpreter,
  and `desktop_exec` does not parse quoted Exec values. Helper-path evidence (`Snap`/`Flatpak`/
  `Desktop`) is trusted from the prefix alone, while native `exe:` selectors and canonical
  paths stay unavailable (`path: ""`). ADR-0031 §2.11.1 accepts that a user-namespace/scope
  forger only reaches plugins on its own content, but the attestation should not over-approve.
- Fix: before wiring, require the interpreter to run the attested program as its script/entry
  argument (or match full argv pattern), parse Exec with quoting, and add the G-21 negative
  cases; carry canonical path and class in the helper reply (`ID` version bump) so `exe:`
  selectors can match on the helper path.

### S6. RS-1 residency counter: no decay, counts over-cap matches, resets on reload, and the plan is never consulted

- Files: `crates/gorca-daemon/src/plugins.rs:1276-1295` (`activations.fetch_add` before the
  T3 cap of 8, so a 9th plugin that never runs is counted as activated), `:1147-1164`
  (`residency_plan` has no production caller), `plugins/reload.rs:274` (new entries start at
  `activations: 0`, so any trust/reload resets history), `crates/gorca-plugin-host/src/residency.rs:49-90`
  (raw count, no decay, although ADR RS-1 says "decayed activation count").
- Scenario: a reload after a package change reorders residency; an over-cap package is
  preferred as resident despite never running. The report/ADR honestly say startup adoption
  remains per scope and G-17 was not benchmarked, so this is not a security issue, but the
  "decayed activation count" claim and the counter placement are wrong.
- Fix: increment only for entries actually opened (after the cap), add time decay or store
  counts across reloads keyed by id, and either wire the plan into startup warm-up or label
  the module a diagnostics-only planner.

### S7. Startup `report.addon_*` notices can race the settings load

- Files: `crates/gorca-daemon/src/lib.rs:748-786` (notice sink spawned; `PluginNotice` sent on
  the control channel as soon as the runtime has loaded), `crates/gorca-core/src/commands/handlers.rs:1263-1287`
  (`on_plugin_notice` reads `self.cmd.effective.report.addon_*`), `:1446-1447` (startup
  notices are explicitly deferred until `Loaded`).
- Scenario: a user has `report.addon_found = false`; if `PluginNotice` is processed before
  `SettingsMsg::Loaded` (config task read lags plugin load; `wire_plugins` loads plugins and
  sends notices from a different sender clone than `wire_config`), the reader's effective
  settings are defaults (`addon_found = true`) and the notice is spoken. G-16 says each field
  off means no speech. Probability is low (config read normally finishes first) but the
  ordering is not enforced.
- Fix: queue plugin notices until `startup_notices_done`/first `Loaded` (like
  `StartupNotice`), or read the field from the loaded settings snapshot in the daemon.

## Nits

- N1 `crates/gorca-plugin-host/src/admin.rs:769-830` (`read_source`, match arm `:813-823`): it has no
  `SCOPES_PATH` arm, so `gorca plugin install plugins/system-scopes` fails `[extra-entry]`;
  and `gorca plugin check/info plugins/system-scopes` fails MV-2 because `inspect_files_with`
  inspects as `Source::User` with no pins (`package.rs:2645-2663`). Acceptable (data packages
  are first-party only) but the shipped package cannot be validated with the CLI.
- N2 `tools/build-plugins.sh:47`: previously `rm -rf dist/$id/i18n` ran on every build; now it
  runs only when the source has `i18n/`, so removing a catalog leaves a stale, pinned
  `i18n/*.msg` in `dist/` and the digest.
- N3 `crates/gorca-daemon/src/plugins/reload.rs:40-90`: `addon_notice` recomputes
  `digest_dir` (full read of the package including the component) for every Found/Changed
  package on every reload *before* the `(id, kind, digest)` dedupe check; a large user
  directory makes each inotify event re-read all bytes. Cache or use the inspection digest.
- N4 `crates/gorca-plugin-host/src/admin.rs:1160-1200`: `sdk_cmd --out DIR` overwrites into an
  existing tree and follows directory symlinks below `DIR` (`cur.exists()`), while files
  themselves are `O_NOFOLLOW`; only affects the author's own directory.
- N5 `crates/gorca-connector-atspi/src/fetch/mod.rs:659`: `same_uid` does two synchronous
  `std::fs::metadata` calls on the fetch task; tiny procfs reads on the identity path, but it
  could ride the existing `spawn_blocking` identity job.
- N6 `crates/gorca-config/tests/fixtures/v7.toml:1`: comment still says "a schema 6 file".

## Assessment of the report's known limits and honesty

- Reported honestly and confirmed: 12h SS-5 deferred; helper wire keeps the old `ID` string
  (no canonical path, no desktop/class wire; `evidence_from_identity` synthesises `Exe{path:""}`);
  `desktop_attestation` implemented but not wired; flatpak proxy-peer (AS-4/V-1) not probed;
  RS-1 is a planner without persistent adoption; G-17 not benchmarked; per-peer boundaries not
  added for application trees.
- Understated or inaccurate:
  - "terminal node in an app scope ends all third-party jobs and retracts their live facts
    (fail closed until 12h)" — false for an in-flight reply (M1, probe) and before the terminal
    row arrives (`has_terminal` is always `false` from the core).
  - AS-3 boundaries are listed as a known limit, yet ADR-0031 slice 12g is marked "Done
    (limits noted)" in the same commit and the guide states "embedded web documents are
    opaque"; M2 shows a concrete Ordinary browser scope receives all web rows.
  - The block report claims `[[watch]] role/accessible-id` without noting that
    `accessible-id` has no connector source yet (M3); tests only cover parsing.
  - Gate claims: G-15, G-16, G-18, G-19, G-20 are covered by real tests and pass; G-21..G-25
    (12g) are not present, and G-28 is not met as written.

## What is solid

- Schema 7: `migrate_6_to_7`, save upgrade backup, load/patch/overlay/control table all
  consistent; en/ru catalogs present; migration tests cover v1..v7 round-trip and future
  refusal.
- K0 data package: closed layout, no component enforced, pin/digest deterministic, malformed/
  tampered/missing data fails closed (G-18 test), `load_scopes_dir`/`load_system_scopes` closed
  parse and duplicate checks; `classify_app` order and fail-closed table (G-19); MV-9 at
  activation re-validation (G-20 test with changed data).
- Notices: core `report.addon_*` gating and always-speak `trust-unusable` tested (G-16);
  daemon dedupe per `(id, kind, digest)` and live sink tested; no duplicate notice on reload.
- SDK: `sdk/new/build` outside the workspace tested end-to-end with a real wasm build (G-15);
  `sdk` embedded WIT/schema/codes/licenses; scaffold validated by the real parser/third-party
  rules.
- No added non-test unwrap/panic; clippy clean on reviewed crates; xtask deps/strings/legacy ok.
- `SETTINGS` 94 entries, i18n, config reference updated; `PrivateTmp`/`CacheDirectory` already
  present as claimed.
