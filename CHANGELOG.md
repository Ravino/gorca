# Changelog

All notable changes to gorca are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The workspace
version in `Cargo.toml` is `0.11.0`; release bundles take their version from the release tag
(see `docs/release/process.md`). The first public release is `0.1.0` (the first closed alpha:
Phase 2 close-out, M11 hardening, the packaging slice and the public release preparation); the
current release is `0.11.0`.
The entries below summarise the work since the project started on 2026-10-12. The detailed record
is `docs/decisions.md`.

## [Unreleased]

## [0.11.0] - 2026-12-25

Early-alpha feature release. W-2 Web Bridge, virtual checkable controls / WIT 0.12 / manifest 4,
schema 14 `[webbridge]`, terminal/desktop representation fixes and the optional `gorca-webbridge`
Debian package. The reviewer re-check accepted the work: all four must-fix findings fixed, no
blocker. The published `v0.10.1`, `v0.10.0` and older tags, releases and assets remain unchanged.

### Added

- **W-2 Web Bridge (preview, opt-in; ADR-0040):** first-party `gorca-web` browser extension for
  Firefox and Chromium plus the static-musl `gorca-webbridge` native-messaging host, wired end to
  end through the daemon bridge actor and the source-neutral `Activate` request. Every activation
  surface (browse/elements Enter, review activation, mouse item left/right clicks and context
  menu, plugin `activate` steps and virtual checkables) uses the ladder: engine action, then
  bridge resolve+dispatch of fixed audited in-page recipes (`click`, `double_click`,
  `context_menu`, `toggle`, `select`, `expand`) on a resolved real DOM node, then the pointer
  fallback only after a pre-dispatch refusal. The bridge rung requires the first-party T2
  `web-events` grant (manifest version 4, shown in install/enable consent; without it an
  `activate` step or effect is refused) and a ready bridge for the browser/origin. The actor
  accepts up to eight concurrent extension connections (Firefox and Chromium coexist), binds
  pending work to its owning connection and routes by browser/origin. Closed proto-1 native
  messaging: structural descriptor to opaque handle, no scripts, page text, DOM creation/mutation
  or page listeners. Fails closed on password roles, exposed password/autocomplete/type
  attributes, private/unknown private windows (X-10), secret/sensitive app and modal marks
  (X-5/X-6), hidden/covered/ambiguous targets, ungranted origins, changed handles and extension
  private context; native/non-web documents are not privacy-gated, while unknown-privacy web
  documents are refused before the engine rung. Two-key consent: browser per-origin host
  permission (shipped manifests list only `https://web.telegram.org/*`) plus `[webbridge] enabled
  = true`; user-level mode-0600 manifests are written only by `gorca webbridge
  install|uninstall|status` (no package post-install or browser-profile edits). Verification
  implements `state` (default 300 ms for toggle/select/expand), `children`, `focus-or-window`
  and `any`; timeout speaks "No effect" once with no retry and no optimistic flip.
- **Virtual checkable control (WIT 0.12 / manifest 4; ADR-0028 r5, ADR-0029 r2, ADR-0040 r2):**
  third synthetic leaf (`Checkable`, role Checkbox) built from a first-party T2 `show = checkbox`
  action for non-destructive `Toggle`/`Select` actions. Model-only leaf after its real host, no
  owned state and never sent to a connector or the bridge; checked value is a read-only mirror of
  the host's published `Check`/`Select` state, withheld or dissolved on absent/conflicting state,
  secret host or an existing native checkable; T3 degrades to Attached. Stable action label plus
  bounded 80-character host context; activation verifies real host state within 300 ms (timeout
  speaks "No effect" once, no retry, no optimistic flip); governed by `report.virtual_buttons`
  with no new grant or report key. Telegram Web selection mode offers the "Select message" /
  «Выделить сообщение» checkbox over the real `.Message` row click and `Select` facts; the
  selection toolbar, count and batch actions remain the real page controls (plugin pin
  `d746a1b56fb780d8e588379d516871c34cd585d0ed4c12c0c3db14fad690`).

### Changed

- **Schema 14 `[webbridge] enabled = false`:** restart-scoped preview flag, off by default and
  forced off in safe and shadow mode; stamp-only 13→14 migration preserves comments, unknown
  keys and explicit values, and the config-reference defaults block is byte-equal to `gorca
  config print-default` for schema 14.
- `browse.map` is allowed and bound in focus as well as browse and review (all four presets).
  Native, desktop and terminal map fallbacks use "content map is not available" without the
  web-only elements-list suggestion; terminal content (X-7 off) reports the terminal privacy
  boundary for coverage, related and the content map instead of a map result. Terminal/desktop
  coverage fixes include mirror parent-link adjacency for lazy `Count`/`Unknown` parents in graph
  snapshots and desktop fallback for coverage in focus/review.
- WIT 0.12 (`wit/gorca-ext-0.12/`, `gorca:ext@0.12.0`) / manifest 4 for plugins: `activate`
  intent/verify/step and `show-as.checkbox` (0.11.0 packages superseded); older v2/v3 manifests
  still parse.

### Packaging

- Optional `gorca-webbridge` Debian package (static-musl host at
  `/usr/libexec/gorca/gorca-webbridge`, gorca-web extension assets under
  `/usr/share/gorca/webbridge/{firefox,chromium}`; `gorca` recommends it; no libc6 dependency,
  no maintainer scripts, no browser-profile edits). The 0.11.0 source builds six binary
  packages (`gorca`, `gorca-braille-helper`, `gorca-webbridge`, `gorca-settings`, `gorca-doc`,
  `gorca-archive-keyring`; the keyring `.deb` is omitted from unsigned staging until the owner
  key ceremony, so the release attaches five `.deb`s); 0.10.1 remains five.
- Portable bundle adds `libexec/gorca/gorca-webbridge` and
  `share/gorca/webbridge/{chromium,firefox}`, records `webbridge_*` MANIFEST fields, and the
  installer prints the explicit `gorca webbridge install` command (with `--host` when the prefix
  is not `/usr`).

### Known limitations and residuals

- The W-2a browser-emulator end-to-end checks were rerun on the final 0.11.0 tree in the
  private sandbox on 2026-12-25 and all passed: protocol/daemon 21/21; Chromium 156 handshake
  2/2, emulator 16/16, edge 17/17 and default-off consent 1/1; Firefox ESR 153.8 handshake 2/2,
  emulator 16/16, edge 17/17; all captured frames scanned clean. They exercise the Python
  prototype daemon/host plus the final extension, not a full gorca daemon → Rust bridge actor →
  emulator end-to-end run or a live browser. Live browser verification with owner profiles, a
  signed/policy extension distribution path and the general per-origin UX are pending; shipped
  manifests list only `https://web.telegram.org/*`. Synthetic events have `isTrusted = false`;
  top frame only (no cross-origin iframes/closed shadow roots/deep or ambiguous descriptors).
  The `gorca doctor webbridge` diagnostics view and Q-7 signing remain open.
- Residual notes from the reviewer re-check (non-blocking): explicit
  `children`/`focus-or-window`/`any` verification currently speaks "No effect" through the
  shared unverified failure path, whereas ADR-0040 §2.6 intended those kinds' timeouts to be
  reported only in explain/audit (speech/ADR wording mismatch); the non-web privacy allowance
  keys on the absence of web `tag` facts (acceptable for recognised Gecko/Blink engines); a
  wrong-connection reply removes the pending entry before filtering by connection id (low risk;
  pinned first-party extensions are trusted).
- Unchanged project-wide limits: piuparts has not been run; the apt repository is unsigned until
  the owner key ceremony; GNOME Shell 49 is unverified; 0.9d4 (72 h soak and security/licence
  audit) is backlog; `LICENSE-EXCEPTION` remains a draft; no qualified weights pack is bundled.

### Validation

- Full local gate: `cargo fmt`, `cargo clippy --workspace --all-targets -D warnings`,
  `cargo test --workspace --no-fail-fast`, `xtask deps/strings/legacy`, `build-ext`, config
  defaults byte-equality (schema 14) and plugin pin verification are recorded in the release
  report alongside clean-clone, bundle, Debian reproducibility, source package, lintian, apt
  staging and checksum verification.
- Reviewer re-check (2026-12-25, `docs/reports/2026-12-25-reviewer-block011.md`): all four
  must-fix findings fixed (web-events grant, activation routing, concurrent connections, non-web
  privacy), no blocker; targeted core/webbridge/plugin-host/doc-source/config test sets passed.

## [0.10.1] - 2026-12-25

### Changes in 0.10.1

Fix-forward patch over the immutable `v0.10.0` tag, GitHub Release and assets (and the immutable
`v0.9.0`–`v0.9.3` releases). **0.10.1 is test-only:** it changes no runtime behaviour,
configuration schema (13), defaults, CLI, package layout or release asset set.

### Fixed

- **X-6 privacy-epoch test timing flake:** `app_actor::tests::fuse_tests::x6_mark_revokes_representation_cache_and_notifies_reader`
  asserted an exact privacy-epoch increment (`epoch_before + 1`), but the fuse step budget is a
  200 µs wall-clock slice and on slower CI runners the X-6-marked subtree can be published over
  two steps; `take_x6_marked` intentionally reports the mark again while entries remain pending,
  so the epoch can bump twice (observed 3 vs expected 2). The `v0.10.0` tag and main CI both
  failed `Tests (core)` normal and CPU-disabled on this test; the tag's release job was skipped
  and the release was published manually after local verification. The test now still asserts
  that the mark notified the Reader and that the privacy epoch advanced (`epoch_after > epoch_before`),
  with no runtime code change. Local runs passed 20/20 isolated and in the full workspace before
  the fix because the fast local step handled the subtree in one slice.
- **Secret-withholding golden consistency:** the `whereami` golden corpus for the seven secret
  nodes (password edits) was re-blessed secret-only in 0.10.0 (28 rows changed in `en` and 28 in
  `ru`, 56 +/- diff lines per language: name/state/description/details withheld, r3 "no name"),
  then re-verified against the
  current binary in both languages (`info_golden_tests` 4/4); no secret value is spoken by any
  `whereami` row and no further golden change was needed for 0.10.1.

### Validation

- Full workspace test run (`cargo test --workspace --no-fail-fast`) is green on 0.10.1 (including
  `gorca-core` X-6, `gorca-connector-atspi` info goldens, `weights_gates` and preset/chord
  conflict tests); `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --
  -D warnings`, `xtask deps/strings/legacy` and `build-ext` pass.
- Assets (portable static-musl bundle, Debian packages, source package, unsigned apt staging)
  rebuilt from the clean public `v0.10.1` tag; same 21 asset families, reproducible two-build
  checks, bundle audit 11/11, `verify-debs.sh` PASS, lintian `--fail-on error` RC 0. The
  `v0.10.0` tag, release and assets remain unchanged.

## [0.10.0] - 2026-12-25

### Changes in 0.10.0

Quick-win release "works out of the box everywhere". **0.10.0 is a feature release:** it adds
configuration schema 13 (implemented preview layers, plugins, virtual actions and synthetic
structures default on with kill-switches), universal representation coverage and cache for native
apps/terminal/desktop, the remaining NVDA M7 quick-navigation/info commands, Telegram Web
selection/checkbox/menu/link fixes, W-1 plugin/action/selection items and ADR-0040 Proposed. The
published `v0.9.0`–`v0.9.3` tags, GitHub Releases and assets remain immutable.

### Added

- **Universal representation coverage and cache:** `info.coverage`, the "Scope coverage" chooser,
  `browse.coverage_alternative` and related/summary commands cover every scope (native apps,
  terminal and desktop, not only web documents). The field cache serves a compatible `Ready`
  field across a revision-only live mirror bump while one coalesced background rebuild runs
  (stale-while-rebuild); incompatibility, privacy/revocation epoch bumps, X-5/X-6/X-10 secret
  marks and config loads drop cached entries and close choosers immediately. An open coverage
  chooser refreshes at most once per stale state.
- **Schema 13 defaults** (`schema = 13`): `experimental.representation`, `related`, `summaries`,
  `map_surface`, `semantic_graph`, `semantic_alternative`, `experience`, `experience_heuristics`,
  `experience_model`, `experience_map`, `plugins.enabled`, `plugins.synthetic`,
  `vactions.enabled` and `report.synthetic_structure` default to `true`. Every key keeps a `false`
  kill-switch, safe mode forces every `[experimental]` effective value off, and
  `experimental.learned_weights` stays `false` because no qualified weights pack is bundled.
  Schema 12 migrates to 13 as a stamp-only edit preserving comments, unknown keys and explicit
  values (including explicit `false`).
- **Default key bindings:** all four keyboard presets bind quick-access commands in focus,
  browse and review (`gorca+alt+c` coverage, `gorca+alt+l` coverage chooser, `gorca+alt+a`
  alternative, `gorca+alt+r` related, `gorca+alt+s` suggestions, `gorca+alt+e` experience map,
  `gorca+alt+g` gist, `gorca+alt+n` notifications, `gorca+alt+h` command list, `gorca+alt+o`
  onboarding, `gorca+alt+x` experience reset, `gorca+alt+shift+m` `map.open`,
  `gorca+alt+shift+s` `map.source`; `gorca+alt+m` opens `browse.map` in browse/review), with
  `map.exit` on `q`/`gorca+alt+shift+m` in `[keymap.map]`; preset tests check there are no
  duplicate-chord conflicts.
- **NVDA M7 quick navigation and info (all 38 planned commands):** heading levels 7–9, slider,
  grouping, tab, figure, menu item, toggle button, progress bar, math, live region, last live
  region, same/different style and reference quick navigation; `info.focus_shortcut`,
  `info.link_destination`, `info.details`, `browse.refresh`, `browse.live_regions_toggle` and
  `gorca.quit` (5 s confirmation window, disarmed by another command or key press). Command table
  356: **355 implemented / 1 planned** (`debug.explain_last`, implemented in dev builds only).
  `info.*` withholds secret-node name, state, description, value, link destination, shortcut,
  position and details; `info.details` uses `has_details` and never speaks an unrelated
  description; `browse.refresh` relatches `browse.enabled` from the focused app without an open
  document.
- **W-1 quick items:** plugin `Group::Check` maps codes to `Val::Check`; browse `ListItem`
  selection speech (`selected`/`not selected`) from plugin `Select` facts;
  `DocAction::Invoke(ActionClass)` resolves the real AT-SPI action index by priority
  (`Action.GetName`, up to 8 names) and Click falls back to action 0 for non-`doDefault`/`none`
  names (including Qt toggle/check/select/expand). W-0 real-event and Gecko geometry measurements
  are recorded in `docs/reports/2026-12-25-rust-engineer-w1-quick.md`.
- **Telegram Web plugin (pin `7f5de7e583dcf67fad02252c8a74e908c30148599cb9ef4bf819d42815426283`):**
  decorative `.message-select-control` nodes are hidden only when role-less or non-interactive
  with no action/focus (interactive roles are kept and empty-named native check/button controls
  get the selection label); links without an accessible name are named from subtree text; the
  message-menu virtual button targets the message row host; an unused selection toolbar is hidden
  through the existence patch; selection state is exposed with a reachable select action.
- **ADR-0040 Proposed:** generic web activation/event-dispatch capability (semantic intents,
  activation ladder, Web Bridge W-2, exact-point pointer W-3, opt-in learned recipes W-4, two-key
  per-origin consent, fail-closed privacy). Design only; no bridge code in 0.10.0.

### Changed

- ADR-0036 amended r1.3 (stale-while-rebuild cache and schema 13 default-on flags) and ADR-0039
  r2 (default-on as-built note); earlier "off by default" statements are superseded in place.
- Config reference defaults block regenerated and verified byte-equal to `gorca config
  print-default` for schema 13; user guides, status, phase-3 and decisions updated to the
  as-built schema 13 behaviour.
- X-6/per-node secret marks now notify the app actor, bump the privacy epoch and drop cached
  fields/choosers; the quick-batch reviewer re-check accepted the batch (all 6 must-fix findings
  fixed, no blocker).

### Fixed

- Secret info leakage: `info.link_destination`/`info.focus_shortcut`/`info.details` and
  where-am-i withhold secret metadata including record/web fallbacks; `gorca.quit` no longer
  depends on the 500 ms multi-press window; `browse.refresh` no longer fails early with no open
  document; AT-SPI action selection honours class priority and restores Click fallback;
  stale-ready coverage chooser no longer retries/rewrites every 255 ms.
- Telegram Web hide rule preserves real interactive controls and hides role-less decorative
  nodes; selection checkbox/button naming and menu host targeting fixed.
- Quick-batch reviewer re-check residual fixes: X-6 secret invalidation, ADR/decisions records,
  and the Telegram hide rule.

### Known residuals

- Source-side `aria-details` target mapping is not wired yet: a real `aria-details` node with no
  resolved target answers "details unavailable".
- "Page refreshed" wording can apply to a non-web app with browse enabled.
- Blind-user study deferred; no qualified weights pack bundled (`learned_weights` stays off);
  attention training deferred; piuparts not run; owner apt key ceremony and signed `apt-repo`
  publication pending; GNOME Shell 49 unverified; live takeover owner-only; 0.9d4 (72 h soak and
  security/licence audit incl. legal `LICENSE-EXCEPTION` review) remains backlog and
  `LICENSE-EXCEPTION` is DRAFT.
- Non-blocking should-fixes left unchanged: `SemRole::SpinButton` missing `Cat::SLIDER`;
  same-style scan cap 4096; multi-item line selection attachment; config dependency warnings on
  default-on children; quit `try_send`/500 ms sleep; refresh/quit edge wording.

## [0.9.3] - 2026-12-24

### Changes in 0.9.3

Fix-forward patch release. **0.9.3 changes no runtime behavior, configuration schema (12),
defaults, CLI, package layout or release asset set relative to 0.9.2.** The published `v0.9.0`,
`v0.9.1` and `v0.9.2` tags, GitHub Releases and assets remain immutable. 0.9.3 fixes the two
CI-only failures on the `v0.9.2` tag and a slice-time test flake exposed on main.

Fixed

- **AccessKit acceptance-metric CI race:** `metrics_counters_explain_labels_and_local_query_latency`
  now waits up to 5s for the fused AccessKit entry (`find_node(app, "Submit")` with
  `snap.sem().entry.is_some()`) before reading it; the v0.9.2 tag `Tests (testkit)` shard failed
  at `crates/gorca-testkit/tests/accesskit_acceptance.rs:1080` ("the core fused the AccessKit
  node") after `wait_texts(1)`.
- **Apt staging container shell:** the `Static apt repository staging` build step now sets
  `shell: bash`. GitHub container jobs (`debian:trixie`) default to `sh` (dash), which cannot
  parse the bash array in `tools/release/deb-common.sh` (`Syntax error: "(" unexpected
  (expecting "}")`); v0.9.2 tag apt staging failed in 30s on that. The exact step passed under
  bash in a fresh `debian:trixie` container with v0.9.2 assets.
- **`gorca-fact-api` slice-budget test flake:**
  `order_independence_of_admission_and_register_state` offered four facts then called `pump`
  once under the hard 50 us wall-clock cap; under load one delivery admitted only Name facts
  while another admitted Name + Description. It now drains `pump` while `report.more` (bounded)
  before comparing snapshots. Main run `51653580307` failed only this test; main run
  `51656080590` at the fixed head `ac9166a9` passed all 16 active jobs.

Changed

- **CI/CD record:** `docs/release/ci-optimization.md` and `docs/release/0.9.3-rc-notes.md`
  record measured `v0.9.2` tag timings (29m35s wall, 102.6 runner-min; source 143s, bundle 480s,
  Debian binary 1552s, lintian 48s; testkit 322s and apt staging 30s failed; release skipped),
  the follow-up main runs, and the complete red-CI history for `v0.9.0`, `v0.9.1` and `v0.9.2`.
- **Validation carried from 0.9.2:** fresh `debian:trixie` Cargo 1.99.1 / empty `CARGO_HOME`
  validation of `GORCA_VENDOR_OFFLINE` and offline source builds remains valid; the v0.9.2 tag
  source job passed in 143s.

> **Tag CI note (0.9.3):** the published `v0.9.2` tag, release and assets remain immutable. Tag
> run `51648633895` passed source, bundle, Debian binary and lintian, but failed `Tests (testkit)`
> and `Static apt repository staging`, skipping `release`. 0.9.3 fixes those CI-only failures
> without runtime changes; main `ac9166a9` is green.

## [0.9.2] - 2026-12-24

### Changes in 0.9.2

Fix-forward patch release. **0.9.2 changes no runtime behavior, configuration schema (12),
defaults, CLI, package layout or release asset set relative to 0.9.1.** The published `v0.9.0`
and `v0.9.1` tags, GitHub Releases and assets remain immutable; 0.9.2 supersedes the red
`v0.9.1` tag CI run, whose only failed job was `Debian source package`.

Fixed

- **Debian source package CI:** Cargo 1.99 accepts only `true`/`false` for `CARGO_NET_OFFLINE`;
  `v0.9.1` exported legacy `0`, so `cargo vendor` failed in the fresh `debian:trixie` container
  with ``error in environment variable `CARGO_NET_OFFLINE`: provided string was not `true` or `false` ``
  (the warm local cache had masked it). `tools/release/build-source-package.sh` now defaults
  `GORCA_VENDOR_OFFLINE` to `false`, normalizes true/false case-insensitively while accepting
  legacy `1`/`0`, fails closed on any other value, and passes the normalized boolean to Cargo.
  `debian/rules`, `debian/build-payload.sh`, `debian/README.source` and `docs/release/debian.md`
  default to `true` instead of `1`.
- **Validation:** verified in a fresh `debian:trixie` container with Cargo 1.99.1 and an empty
  `CARGO_HOME`: default `false` vendors online; legacy `0` maps to online; legacy `1` and `true`
  vendor offline from a warm cache; offline `true` on an empty cache fails closed; invalid
  values fail before vendoring; `dpkg-source -x` plus `cargo metadata --offline --locked`
  succeeds.

Changed

- **CI/CD record:** `docs/release/ci-optimization.md` records measured `v0.9.1` timings (main
  15m39s wall / 61.4 runner-min, tag 15m17s wall / 75.8 runner-min with the source job failing
  at 41s) and the 0.9.2 source fix. `docs/release/0.9.2-rc-notes.md` explains the red
  `v0.9.0` and `v0.9.1` tag CI runs and the unchanged asset set.

## [0.9.1] - 2026-12-24

### Changes in 0.9.1

Fix-forward patch release. **0.9.1 changes no runtime behavior, configuration schema (12),
defaults, CLI or bundle layout relative to 0.9.0.** The published `v0.9.0` tag, GitHub Release
and assets remain immutable; 0.9.1 supersedes the red 0.9.0 CI runs.

Fixed

- **Debian source package CI:** container checkouts owned by another uid now work with an
  explicit `safe.directory` step and `git -c safe.directory=...` in the release helpers;
  `SOURCE_DATE_EPOCH` resolves from the tag creator date, then commit date, then
  `debian/changelog` date, and finally `0`, never an empty fatal value. The same helper is used
  by `debian-source`, `debian-binary` and `apt-repo`.
- **Timing-sensitive CI tests:** `gorca-exp --test model
  predict_latency_stays_within_budget_in_debug` prints an explicit visible `SKIP:` line and
  returns when `GORCA_CI_SKIP_SLOW=1` (local runs keep the strict 100 µs p99 assertion). The six
  new functional worker tests in `gorca-core` use CI-relaxed wait deadlines (6× under
  `GORCA_CI_SKIP_SLOW=1`, unchanged locally); cancellation/timeout regression tests keep their
  strict deadlines. The 0.9.0 `Check` failures (p99 latency on the tag, the 5 s worker flush on
  `main`) are fixed.

Changed

- **CI/CD optimization:** GitHub Actions replaces the single `Check` job with parallel `lint`
  (fmt, xtask rules, tree audit), `clippy`, `build` (compile test binaries once) and a
  `tests` matrix of four package shards × normal/`GORCA_CPU_DISABLE=all`, eliminating the
  sequential duplicate full-workspace passes; the CPU matrix stays independent. Tag jobs split
  the portable `bundle` build from `release`, parallel with Debian packaging. Added a composite
  setup action (apt packages, pinned Rust, Cargo registry and pinned liblouis 3.33.0 caches),
  `paths-ignore` for docs-only pushes/PRs, per-job timeouts, concurrency cancellation for
  branches/PRs (never tags) and smaller CI target profiles (`dev/test` debuginfo off). GitLab CI
  splits tests into `test:core`, `test:daemon`, `test:testkit` and `test:rest`, with
  auto-cancel, `safe.directory`, cache `cargo-v2` and the robust epoch helper. All required
  gates are preserved; measurements and trade-offs are in `docs/release/ci-optimization.md`.

> **Tag CI note (0.9.2):** the published `v0.9.1` tag, release and assets remain immutable. Tag
> run `51644330556` failed only `Debian source package` because Cargo 1.99 rejects
> `CARGO_NET_OFFLINE=0`; all other tag jobs passed, while `debian-binary`, `lintian`, `apt-repo`
> and `release` were skipped. 0.9.2 fixes that infrastructure failure without runtime changes.

## [0.9.0] - 2026-12-24

### Changes in 0.9.0

Block 0.9.0 release candidate: the adaptive previews (0.9a GRU experience model, 0.9b
experience map and `Mode::Map`, 0.9c learned v2/similarity.v4/Louvain grouped Related/gist/
plugin hints/2-hop), 0.9d0 quick fixes, 0.9d1 Debian packages and apt repository tooling,
0.9d2 GNOME switch takeover and read-only Orca import, 0.9d3 onboarding/tutorial/help/doctor,
and 0.9d5 study protocol. All adaptive preview flags remain off by default and safe mode is
off; schema stays 12, no global default bindings are added, and map-mode navigation defaults
exist only in `[keymap.map]` and are grabbed only while `Mode::Map` is active. ADR-0012 and ADR-0020 are Accepted
(r2) with as-built notes. Final RC evidence run `rc-gates-20261224T152230Z-reUT6s` is **PARTIAL**
(18 gates: 13 PASS, 5 PARTIAL, 0 FAIL); the PARTIAL gates and unmeasured items are disclosed
below. By the owner decision of 2026-12-24, **0.9d4 (72 h soak + security/licence audit including
the legal `LICENSE-EXCEPTION` review) is moved to the backlog** and is not part of 0.9.0; no
soak, security or licence-audit result is claimed, and `LICENSE-EXCEPTION` remains DRAFT.

Added

- **Debian packages and apt repository build (0.9d1):** five packages (`gorca`,
  `gorca-braille-helper`, `gorca-settings`, `gorca-doc`, `gorca-archive-keyring`), FHS layout, an
  unpacked static-musl daemon in the `.deb`, systemd unit templates, offline vendored source
  package and a deterministic two-clean-build `.deb` gate. CI prepares tag-gated `debian-source`,
  `debian-binary`, `lint` and `apt-repo` jobs. **Owner step:** sign the apt staging tree offline
  with the owner-held OpenPGP key (`tools/release/sign-apt-repo.sh`) and publish the `apt-repo`
  branch; no key is in the repository or CI. Lintian 2.122 was run locally with `--fail-on
  error` (exit 0, warnings only; `docs/release/debian.md` §4). **piuparts has not been run**
  (documented limitation; `debian/piuparts.conf` and the tag-gated CI `lint` job are prepared),
  and the real owner key ceremony and signed apt publication are pending; no signed repository
  is claimed live. The `.deb` set and unsigned apt staging are attached to the release as
  unsigned release assets.
- **Reversible GNOME screen-reader switch takeover (0.9d2):** the `gorca` package diverts
  `/etc/xdg/autostart/orca-autostart.desktop` to a dispatcher; `gorca takeover enable|disable|
  status` manages the per-user `~/.config/gorca/takeover-enabled` marker. Without the marker the
  dispatcher runs Orca unchanged; with it, it runs `gorca.service` and stops only our units.
  Uninstall restores Orca's original entry byte-identically. Portable installs use a per-user
  mask and must run `gorca takeover disable` before removal. P-15 was verified on GNOME Shell
  48.7/systemd 257.13 in a private headless session; GNOME Shell 49 stays unverified.
- **Read-only Orca settings import (0.9d2):** `gorca import-orca [--dry-run] [--yes]` reads Orca
  48.1 JSON settings read-only under a 1 MiB cap, maps the supported speech/echo/keyboard subset
  with clamping and a skipped-keys report, writes an import backup and records
  `imported_from = "orca"` in `onboarding.toml`; it never modifies Orca files.
- **First-run onboarding runtime, state and docs (0.9d3):** `onboarding.toml` state machine
  (`NotStarted → Language → Keyboard → Speech → Practice → Done|Skipped`, atomic 0600 locked
  writes, resumable, corrupt reset with a spoken diagnostic, Escape skip), startup trigger matrix
  (fresh tutorial, one-time "what's new" for an existing 0.8 profile, `GORCA_ONBOARDING=0`,
  private sessions quiet unless `GORCA_ONBOARDING=1`, safe mode silent), localized read-only
  Orca import summary in the Speech step and five practice actions with feedback. CLI:
  `gorca tutorial`, `gorca onboarding start|reset|status`, `gorca help [topic]` and
  `gorca doctor`; commands `onboarding.start|reset|status` (table 356 commands: 317 implemented,
  39 planned). `docs/user-guide/getting-started.md`, `docs/user-guide/commands.md`, updated
  install/adaptive/representation/content guides and Debian man page generation from
  `gorca --help`.
- **Adaptive previews (0.9a–0.9c), all off by default:** GRU experience model (`gorca.exp.v2`,
  replay/validation/rollback), experience map and full `Mode::Map` (`map.open`, `map.move_*`,
  `map.zoom_in/out`, `map.members_*`, `map.activate`, `map.where`, `map.lens`, `map.focus`,
  `map.exit`, `map.source`), `gorca.weights.v2` format (`learned.v2`/`similarity.v4`),
  deterministic Louvain/structural grouped Related, `browse.gist` extractive summaries and
  advisory plugin hints with provenance/retraction. No weights pack is bundled; attention
  tensors in the v2 candidate are identity `W` and zero `a` (attention training deferred).
- **Study protocol (0.9d5):** `docs/plan/study-protocol.md` — pre-registered blind-user study
  v1.0 (en/ru tasks, real apps, baseline vs preview surfaces, D(A)/ILT/IRS/FASR/SCI/MRE and
  NASA-TLX boundaries, TOST margins, privacy/trust, cohort/consent/data management, owner
  decision points); no participant data is collected in 0.9.0.

Fixed

- `gorca weights verify` now prints the actual pack format (`gorca.weights.v1` or
  `gorca.weights.v2`) in text and `--json` instead of always printing `gorca.weights.v1`; v1/v2
  tests added (0.9d0). Advisory plugin-hints runtime residual and the explicit `map.source`
  selector also landed (0.9d0).

Changed / known limits in the 0.9.0 release

- By the owner decision of 2026-12-24, **0.9d4 (72 h soak + security/licence audit, including the
  legal `LICENSE-EXCEPTION` review) is moved to the backlog and is not part of the 0.9.0
  release**; 0.9e acceptance excludes it and records no soak/audit result. `LICENSE-EXCEPTION`
  remains DRAFT; external distribution requires the owner's legal review. piuparts has not been
  run (documented limitation), and the real apt key ceremony and signed `apt-repo` publication
  are pending; the Debian packages and apt staging are attached as unsigned assets.
- **RC evidence PARTIALs (`rc-gates-20261224T152230Z-reUT6s`, 13 PASS / 5 PARTIAL / 0 FAIL):**
  LC-G4 key→speech pass but full suggestion-query p99 and checkpoint reader-stall unmeasured;
  LC-G7 learned v2 candidate pack is local-only and not bundled, 1-NN absent, attention tensors
  identity `W`/zero `a` (training deferred); LC-G8 SIGSTOP/SIGKILL not injected; LC-G9 learned-v2
  has no single per-result explain record; STUDY-PROTOCOL is a draft (no participant data).
  GNOME Shell 49 is unverified (metadata stays `["48"]`); live takeover remains an owner-only
  action; `gorca --version` prints the git revision by design, and `gorca weights verify` help
  text in the CLI still says v1 while the command accepts v1 and v2.
- Preview flags stay off by default; no default-on decision is made and no default bindings are
  added. The `experimental.*` settings catalog comments still carry "Reserved" wording for some
  0.9 keys while the docs describe them as active; the defaults block remains byte-equal to
  `gorca config print-default`.

## [0.8.1] - 2026-12-24

### Changes in 0.8.1

Fix-forward patch release for 0.8.0: makes the tagged CI matrix green and adds the own
real-corpus training pipeline and held-out results. No runtime setting, default or schema
changes; the 0.8.0 preview remains off by default and no candidate pack is bundled.

Fixed

- Tagged CI `cpu-matrix` and manual CPU jobs: install Rust with `rustfmt`, `clippy` and the
  `wasm32-wasip2`/`x86_64-unknown-linux-musl` targets (plus `aarch64-unknown-linux-gnu` for the
  qemu job) and full build prerequisites so `tools/release/ci-env.sh` passes on tag runs. The
  v0.8.0 tag CI failed in all five CPU matrix jobs because the tagged workflow installed Rust
  with `--profile minimal` only; fixed forward on `main` (`f726b7dc`) and shipped in the v0.8.1
  tag tree.
- Test isolation exposed by shared CI runners: `gorca-exp` checkpoint failure injection is now
  thread-local instead of a process-global atomic shared by parallel tests, and the `s4_chooser`
  native and WASM cases are serialized so the native source-registration test does not race the
  sibling cargo build. The v0.8.0 tag Check job failed on `s4_chooser`; fixed forward on `main`
  (`da05c4c9`) and shipped in v0.8.1.
- Documentation release references updated from 0.8.0 to 0.8.1.

Added

- Own real-corpus weights pipeline under `tools/research/weights/`: `collect_corpus.py`
  (isolated private-session collection from Chromium, Firefox ESR, GTK 4/3, AccessKit dual_app
  and fakeapp over synthetic multilingual scenario documents; 16 topics × 5 languages, 3,708
  selected nodes), `atspi_extract.py`, `corpus_gtk_app.py` and `train_weights_v2.py`
  (deterministic numpy-only per-view projection/LayerNorm/fusion/enrichment/RRF training,
  validation-only selection, held-out MRR@10/P@5/Recall@10 with bootstrap CIs, calibrated
  `similarity.v3`, byte-deterministic `gorca.weights.v1` pack writer). Report:
  `docs/reports/2026-12-24-python-engineer-real-corpus-weights.md`; sanitized public sample
  fixture `tools/research/weights/fixtures/real_corpus_public_sample.json` (105 Chromium held-out
  nodes, synthetic text, 5 languages, no personal data).
- Locally trained candidate own pack `gorca-own-weights-real-v1` (945,440 bytes, SHA-256
  `e20b5959b6c5818a9e08422711eebe219f4898241486b66c65e4ef603dfddaa4`, 19 tensors): on held-out
  topics t13–t16 (n = 928; bootstrap 95% CI) all MRR@10 0.8503 / P@5 0.7638 vs 0.2275 / 0.1769
  for the closed-form hash baseline; degraded MRR@10 0.6797 vs 0.1900 hash baseline and 0.4520
  no-enrichment ablation (+0.2278 [0.1792, 0.2834]); it clears all 14 checks of the strict
  held-out gate (`pack_gate_qualified = true`, `failed_checks = []`), and a temporary Rust
  runtime test confirmed 0 mask mismatches and metrics matching the Python report. **The
  candidate is not bundled and `learned_weights` stays off by default**; it is opt-in, trained on
  synthetic scenario text rendered by real apps (not real user documents) with four held-out
  topics / 196 balanced degraded queries, and must be installed manually (see
  `docs/user-guide/adaptive-layers.md`). The bundled fixture pack remains non-qualified; no raw
  corpus or personal data is committed.

Known limitations in 0.8.1:

- The published `v0.8.0` tag CI remains red on its immutable tagged tree (missing CPU job
  toolchain components and the `s4_chooser` test race); `v0.8.1` is the fix-forward release.
- The real-corpus candidate is a synthetic-corpus research result: no LibreOffice source, GTK4
  role collapse, AccessKit only through the AT-SPI side, and a structurally indistinguishable
  textless subset (MRR 0 there). `gorca config check` always warns when `learned_weights = true`
  because it cannot inspect the installed pack; that warning is expected.

## [0.8.0] - 2026-12-23

### Changes in 0.8.0

Research preview of the Block 0.8.0 layered contracts, completed compute layer, local adaptive
experience heuristics, content map and own weights pack (ADR-0038 and ADR-0039 Accepted r1), off
by default, opt-in and restart-scoped with schema 12 `[experimental]` keys and no default key
bindings. Nothing changes normal speech, braille, focus, browse, review, the presentation field
(`phi`, `psi`, statuses, `M*`, `gorca.field.v1`) or GV snapshots when the preview flags are off.

Added

- `gorca-layer` (pure contract crate): typed `Fact`/`Intent`/`Feedback`/`Output` envelopes,
  contract-version registry, L0–L7 layer dependency DAG, descriptors/states, 14 `DegradeCode`s,
  truth-separation helpers, augmentation groups and schema-12 flag descriptors; no hot-path calls.
- `gorca-cpu` compute layer completion: `KernelClass` (`Exact`/`ExactOrder`/`Bounded`), safe f32
  `vector`/`matrix`/`elem`/`topk` modules and `AlignedF32`; dot, axpy, matvec/matvec-t, small
  GEMM, deterministic in-crate `exp`/`tanh`/`sigmoid`, masked softmax and top-k/l2sq; x86
  SSE4.1/AVX/AVX2/AVX2+FMA tiers and aarch64 NEON code (unverified locally); `GORCA_CPU_DISABLE`/
  `--cpu-disable`; exact-preserving screening in `gorca-vector` (`knn_screen_exact`, blocked-SoA
  `ExactF32`) and `gorca-content` (`knn_fused`, semantic alternative) with bit-identical
  canonical results and 10^5 fuzz cases per wrapper; `xtask` rule 18; CI `cpu-matrix`, workspace
  disable-all and manual SDE/qemu jobs.
- `gorca-exp`: deterministic integer `exp.heur.v1` heuristics (prior/freq/recency/transition/
  outcome, bounded tables, 4096 contexts, 256 KiB aggregate cap) and `gorca.exp.v1` checkpoint
  codec (`GEXP`, 56-byte header, SHA-256, fail-closed decode, 4 MiB cap), atomic `0600` writer
  with `0600` directory and `.exp.1` rollback, HMAC-SHA-256 scope tag from a `0600` per-install
  key; `experience.reset` removes checkpoints/caches.
- `gorca-map`: deterministic batch SOM (`map.v1`: PCA fixed-sign init, 30 iterations, bounded
  grid, BMU tie by cell index), anchored incremental update with sufficient statistics and
  hysteresis, fallback reasons (`empty`, `small-data`, `degenerate`, `few-cells`), QE/TE/empty/
  load metrics and `trust@10`, bounded snapshots (≤ 2 MiB, ≤ 65,536 items, D ≤ 512); core
  RAM-only content-map worker with 8 MiB / 4-scope cache, 500 ms debounce, 2 s build and 200 ms
  update deadlines, revocation purge and `browse.map` chooser (live labels, filter/paging,
  `JumpTo`, explicit elements-list fallback).
- Core integration: supervised experience and map workers; experience collector with privacy gate
  before keys/events, integer-only events, excluded secret/private/sensitive/editable/terminal
  contexts, 256-slot drop-oldest ring, 16-entry worker queue, 300 s saves, 750 ms I/O deadline and
  fail-closed corrupt/newer checkpoints; commands `info.suggestions` (baseline or adaptive
  ordering, Enter through `ChooserEffect::RunCommand`), `browse.map`, reserved
  `browse.experience_map` and `experience.reset` (confirmation); six `report.*` toggles;
  `exp_*`/`map_*`/`exp_layer_*`/`repr_weights_*` counters; en/ru catalogs.
- Schema 12 `[experimental]` adds `experience`, `experience_heuristics`, `experience_model`,
  `experience_map`, `learned_weights` and activates `map_surface`; all five default `false`,
  Base privacy, restart-scoped and forced off in safe mode; effective rules and config-check
  warnings for missing parents/unverified pack; comment-preserving stamp-only 11→12 migration
  with fixture.
- Own weights pack `gorca.weights.v1` (`GWGT` format 1): sorted-header JSON, 64-byte aligned f32
  tensors, trailing SHA-256, hard 64 MiB / own 16 MiB caps, licence/provenance validation;
  deterministic Python training/evaluation pipeline `tools/research/weights/train_weights.py`
  with `eval_report.json`; `learned.v1` projection/fusion/enrichment/ranking operators with a
  500M MAC / 50 ms budget and closed-form fallback; `similarity.v3` (text 42598, struct/layout
  58982, code 62258, fusion 45875, `kmax = 16`); daemon startup pack loading behind
  `representation && semantic_graph && learned_weights` with closed-form fallback;
  `gorca weights verify --weights-pack=PATH [--json]` metadata-only CLI; repository synthetic
  fixture/provenance pack `crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt` (944,864 bytes,
  SHA-256 `d3ef28f4…af64a`, `learned.v1`, GPL-3.0-or-later, 19 tensors, byte-identical repro).
- Docs: `docs/user-guide/adaptive-layers.md`, `docs/plan/checklists/adaptive-layers.md`,
  `docs/design/cpu-kernels.md`, `docs/adr/0038-compute-layer-completion.md` and
  `docs/adr/0039-layered-contracts-adaptive-experience-and-map.md` (Accepted r1 with §7/§15
  as-built), `docs/config-reference.md` schema 12 defaults, README/status/phase-3/decisions.

Changed

- Performance (final gate run `gates-20261223T184002Z-TAZPkX`, release, powersave, 16 CPUs,
  loadavg 4.798/5.489/6.095): caller bench host vs `GORCA_CPU_DISABLE=all`: fused scan 10k p99
  0.670 vs 1.261 ms, 100k 9.375 vs 12.762 ms, semantic alternative 10k 0.700 vs 1.269 ms, warm
  Related rank 10k 4.709 vs 5.053 ms; direct CB-6 gate host fused 10k 1.078 ms / 100k 10.353 ms
  pass, portable 10k 2.484 ms pass, **portable 100k 21.062 ms > 20 ms limit** (mean 14.656,
  p50 12.725 ms; isolated rerun 13.49 ms pass; disclosed; earlier run retained); runtime warm
  content query 10k host 12.508 vs portable 17.205 ms; cold build 10k p95 host 431.3 vs portable
  426.8 ms. D=512 SOM: build 2k p95 58.75 ms / 10k 363.13 ms, update 8.20/43.64 ms, `trust@10`
  0.9700, predict p99 0.109 µs, checkpoint 168 B `0600`/`0700`, canary 0. key→speech A/B
  (0.6 v1-background test): baseline 0.135 / loaded 0.121 ms p99, Δp99 0.014 ms.
- CI: `cpu-matrix` job over `""`, `all`, `avx2`, `avx2,fma`, `avx2,fma,sse4.1`, workspace tests
  under `GORCA_CPU_DISABLE=all`, and manual SDE/qemu jobs.
- Docs typo fix: the 0.7.0 CHANGELOG evidence link now points to
  `docs/reports/2026-12-23-reviewer-block070.md` (`review-block070.md` was a typo).

Evidence and known limitations in 0.8.0

- Evidence: `docs/reports/2026-12-23-architect-block080-plan.md`,
  `docs/reports/2026-12-23-asm-simd-engineer-block08b.md`, `-block08b2.md`,
  `docs/reports/2026-12-23-reviewer-block080.md` and
  `docs/reports/2026-12-23-test-engineer-block080-results/` (all ten run directories retained,
  including earlier failing/loaded runs). Final run `gates-20261223T184002Z-TAZPkX` (release,
  powersave, 16 CPUs, loadavg 4.798/5.489/6.095, 0 FAIL steps) is **PARTIAL**: PASS
  LC-G1/G2/G3/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH; PARTIAL LC-G4
  (key→speech Δ0.014 ms; full suggestion-query and checkpoint reader-stall unmeasured), LC-G5
  (no offline replay), LC-G6 (no 2026-10-12 SOM baseline), LC-G7, LC-G8 (SIGSTOP/SIGKILL/
  disk-full not injected), LC-G9 (no single learned semantic-alt explain record), CD-B1/bench
  (portable CB-6 100k over budget disclosed) and nested CB-7 (allocation profiler and
  repeated-rebuild soak unmeasured); CD-P open. Reviewer re-check: must-fix M1/M3/M4/M5/M6 fixed;
  M2/M7 resolved in release staging; R2-1 fixed (weights gate exits 0 with
  `GATE_W1_PACK_NOT_QUALIFIED`); R2-2 disclosed.
- **LC-G7 held-out quality gate is NOT met:** `in_sample_met = true`,
  `held_out_structural_met = true`, `held_out_met = false`, `no_enrich_gate_met = false`,
  `pack_gate_qualified = false`; held-out degraded MRR@10 delta vs no-enrichment mean −0.01111,
  95% CI [−0.03196, +0.00974], n = 12. The bundled pack is a synthetic fixture/provenance
  example only and **must not be shipped or enabled as a production pack**; `learned_weights`
  stays off by default and production use requires an own corpus and held-out validation with
  `tools/research/weights/train_weights.py`.
- Preview stays off by default: all schema-12 experimental flags are `false`; the block shipped
  as an opt-in preview (no blind-user study/default-on). `experience_model`/`experience_map`
  register as `Degraded { reason: Unsupported }`, `browse.experience_map` answers unavailable and
  `Mode::Map`/GRU/`gorca.exp.v2`/plugin hint runtime/grouped Related/checkpoint encryption are
  deferred to 0.8.1/0.9. Only the global experience scope is implemented; `report.map_partial`
  and `report.map_cell` have no emitting path; `docs/design/layers.md` is not written.
- Compute/CD-B1: CD-P open; full PX-7 v3-vs-default measurement open; `axpy`/`matvec-t` below the
  2× gate at some sizes; `f32-gemm-small` deferred; no AVX-512/AVX10.1 kernels; dedicated
  `cpu_f32_equiv` target absent; SDE/qemu jobs manual and unverified; NEON not compiled locally.
  `degtyar_adapter` kind has no adapter validation path or shipped pack.
- Carried 0.7 residuals: nested CB-7 partial; CB-6 key→speech uses the 0.6 v1-background test;
  CB-8 full GTK3/GTK4 daemon transcript partial.

## [0.7.0] - 2026-12-23

### Changes in 0.7.0

Research preview of the model-free content backend (Block 0.7.0, ADR-0037 Accepted r2), on top
of the 0.6.0 presentation field, off by default, opt-in and restart-scoped with no new commands,
modes or default key bindings. The 0.6 presentation field (`phi`, `psi`, statuses, `M*`,
`gorca.field.v1`, GV snapshots) and the Text/Struct encoders and keys are unchanged; nothing
changes normal speech, braille, focus, browse or review output when the flags are off.

Added

- `gorca-content` (pure deterministic content-backend math, neutral and tokio-free; depends only
  on `gorca-vector` and `smallvec`): 5-view availability masks (`Text`, `Struct`, `Layout`,
  `Code`, reserved `Ocr`), explicit-mask block fusion `fusion.v1` into a common D=512 space with
  uniform per-mille priors renormalised over present views (`sum w = 1`, empty mask -> `None`, no
  finite-shift fallback), per-space calibrated `similarity.v2` thresholds (text `19661`/0.30,
  struct/layout/code/fusion `58982`/0.90, `kmax = 16`, directed; `tau = 0.6` rejected for the
  text encoder) with the mask-ceiling scaled fused predicate for cross-mask pairs, closed-form
  one-step enrichment `enrich.v1` (`beta_milli = [250,250,250,250,0]`, `inferred_mask`
  provenance), weighted-RRF `related.v2` ranking (fused 1.0/text 0.5/struct 0.3/layout 0.3/code
  0.3/graph 0.25, K = 60), `semantic_alt.v1` helper for `Uncovered`, offline evaluation helpers
  (IR metrics, `L_mask`/`L_cls`/`L_con`, label-leak diagnostic, cross-modal F1, recovery cosine),
  `channels.v1` crosswalk, full structured `explain`, and deterministic text-free
  `gorca.content.v1` export. Python reference `tools/research/representation/backend_reference.py`
  and goldens `content_vectors.json`; properties, goldens and negative tests.
- `gorca-features` views: text-free Layout encoder (`HashLayout`, D=64; role/selected flags/depth/
  children/coarse bounds shape/size only; no names, descriptions, text lengths, hashes, app
  class, raw coordinates or pixels) and symbol-preserving Code encoder (`HashCode`, D=64; only
  non-empty, eligible, non-editable `Code`/`Math` code text after privacy/X-11 filtering; names
  and descriptions never synthesize a Code view), Ocr reserved, multi-view pipeline; policy
  exclusions drop all views before key derivation.
- Schema 11 `[experimental]` adds `semantic_graph` and `semantic_alternative` (both `false`,
  Base privacy keys, `Apply::Restart`, safe mode forces all six experimental keys off). Effective
  rules: `semantic_graph_eff = representation && semantic_graph`,
  `related_v2_eff = related && semantic_graph_eff`,
  `semantic_alt_eff = representation && semantic_graph && semantic_alternative`; stamp-only
  comment-preserving 10→11 migration with fixture; `gorca config check` warns for missing parent
  keys; generated default config and `docs/config-reference.md` updated (schema 11).
- Core runtime integration: content worker/index with `node_views` prebuilt once, lazy per-query
  fused kNN (no scope-wide fused index, no runtime content graph; `repr_graph_edges = 0` by
  design), bounded 16 MiB content overlay with all-state `SemanticAltCache` expiry/eviction and
  public `semantic_alt_cache_bytes`/`semantic_alt_cache_entries` gauges, two-scope build
  reservation within the 96 MiB logical store, worker abort/revocation cancellation, semantic-alt
  job independent of Related readiness. `browse.related` upgrades in place to Related v2
  (degraded/partial-view queries, inferred-view disclosure, "related index partial"/"related
  unavailable", no scores spoken); `info.coverage` second press appends warm content-view counts;
  `browse.coverage_alternative` adds the separately scored `Uncovered` semantic alternative
  (`ContentSimilar` one-hop or `StructuralRelated` ≤2 UI hops ignoring `psi`; distinct wording,
  never a typed relation or description; `Partial` and `psi` unchanged). New `repr_*` content
  counters; fixture-only `gorca debug content-export --fixture` (deterministic byte-equal
  `gorca.content.v1` JSONL, optional text-free `--include-eval` metrics, symlink-safe `--out`,
  mode 0600); en/ru catalog entries.
- Folded 0.6.x fix: `gorca ctl commands bind` validates the command name and its context against
  the core command table and installed extension commands (`validate_bind_target`); unknown or
  context-disallowed commands are refused with localized diagnostics before any config edit, and
  the user-guide example now uses `focus`.
- Evidence: `docs/reports/2026-12-23-{math-researcher-degtyar-070.md, reviewer-block070.md}`,
  `docs/reports/2026-12-23-test-engineer-block070-results/` (all run directories retained,
  including earlier failing/loaded runs), final gate run `gates-20261223T100330Z-u3BRYc`
  (release, powersave, 16 CPUs, loadavg 2.407/2.862/3.188, head `73950e2c`): CB-1..CB-6 and
  CB-8..CB-10 PASS on fixtures; **CB-7 PARTIAL** (store cap/partial, flag-off zero, runtime index
  bytes and direct semantic-alt overlay 168 B/1 entry pass; allocation profiler for flag-off zero
  and snapshot-level repeated-rebuild soak unmeasured; RSS/VmHWM 48,504 KiB synthetic); CB-6
  key→speech A/B is the 0.6 Reader test under background Related v1 builds (baseline 0.202 ms /
  loaded 0.229 ms p99, Δp99 0.027 ms; v2 content-worker load not separately measured); CB-8 full
  GTK daemon partial (real Core + AccessKit in-process harness). Reviewer re-check verified all
  seven must-fix findings fixed with no residual blocker.

Changed

- Calibration `similarity.v2`: `tau_q16` per space (text 0.30; struct/layout/code/fusion 0.90)
  with mask-ceiling scaled fused threshold; `kmax = 16`, directed; uncalibrated
  spaces fail closed. Related v2 on the existing 60-query ru+en corpus: pooled MRR@10 0.9477 /
  P@5 0.6267 (en 0.9833 / 0.6800, ru 0.9120 / 0.5733 under the accepted 0.55 floor and below the
  0.60 target); multimodal `related_quality_multiview.json` ablations show fused+enrichment
  MRR@10 0.9792 / P@5 0.8417 with gains on textless/mixed/degraded subsets and no text-rich
  regression (synthetic corpus; code ablation row 0.0 due to duplicate-key exclusion, not
  asserted).
- Performance (final gate run, release build, powersave, shared host loadavg
  2.407/2.862/3.188, synthetic fixtures): fused lazy scan p99 1.886 ms at 10k / 13.276 ms at
  100k (limits 3/20 ms); warm semantic-alt p99 1.290 ms at 10k (limit 50 ms); warm content
  query p99 3.164 ms at 2k / 15.083 ms at 10k (limit 30 ms); cold content build p95 86.4 ms at
  2k / 403.6 ms at 10k (targets 150/800 ms); v1 scan 0.570/6.227 ms and field overlay
  0.789/5.661 ms p99; key→speech Δp99 0.027 ms.
- Docs: `docs/user-guide/content-backend.md`, `docs/user-guide/representation.md`,
  `docs/config-reference.md` (schema 11), `docs/plan/checklists/content-backend.md`,
  `docs/adr/0037-content-backend-070.md` (Accepted r2, §13 as-built), `docs/status.md`,
  `docs/plan/phase-3.md`, `docs/decisions.md`, `docs/reports/README.md`.

Known limitations in 0.7.0

- All four views are lexical deterministic hashed n-grams (no semantic model; learned encoders,
  projections, weight packs and an optional local sidecar remain conditional 0.8.0 roadmap items
  behind the owner model/licence/budget gate). ru P@5 0.5733 stays below the 0.60 target.
- Non-text thresholds (struct/layout/code/fusion at 0.90) were calibrated on synthetic/small
  fixtures; they are calibrated heuristics, not user-validated defaults.
- CB-7 remains partial: no allocation profiler measurement for flag-off zero (verified
  behaviourally) and no snapshot-level soak over repeated content rebuilds; CB-6 key→speech was
  measured under Related v1 background builds; CB-8 full GTK3/GTK4 daemon transcript is partial.
- Related stays one flat list (structural section grouping, Louvain/SOM, 2-hop content
  similarity, HNSW/ANN deferred); runtime has no scope-wide content graph or fused index; the
  50 000-node snapshot cap and the 800 ms related build limit still bound very large scopes.
- Preview remains off by default and not default-on (no blind-user study); `gorca debug
  content-export` and `field-export` are fixture-only; no live-scope export yet.

## [0.6.0] - 2026-12-22

### Changes in 0.6.0

Research preview of math and immersive representation (Block 5, ADR-0036 Accepted r1.2), off by
default, opt-in and restart-scoped with no default key bindings. Nothing changes normal speech,
braille, focus, browse or review output.

Added

- `gorca-represent` (pure fixed-point presentation field): fixed-denominator coverage `phi`,
  per-mille/Frac16 exact integer math, statuses (`Covered`/`Partial`/`Uncovered`/`Unknown`/
  `Redacted`/`ExcludedStructural`), versioned heuristic `req.v1`/`wt.v1`/`field.v1` tables,
  exact channel-optimisation diagnostics (A1/A2) kept diagnostic-only, nearest covered
  alternative precompute (ADR-0036 r1.1: `Partial` nodes only; `Uncovered` answers "no covered
  alternative" and a scored structural fallback is deferred to 0.6.x), `D(A)` evaluation helper
  and deterministic text-free `gorca.field.v1` JSONL. Python reference and golden vectors in
  `tools/research/representation/`; property, golden and frozen printed-Eq.-(4) negative tests.
- `gorca-vector` (`ExactF32`) and `gorca-features`: keyed HMAC-SHA-256 over existing `sha2`
  as the Q-3 fallback (`blake3` is not in the lock/cache), 32-byte per-process session key
  zeroised on drop, eligibility checked before any normalisation/key/hash, `HashNgramV1` text
  (D=256) and structure (D=64) encoders, RAM-only `FeatureStore` with 96 MiB logical cap, LRU
  eviction, postings and diagnostics counters. No files, sockets, models, network or logs of
  keys/vectors/text; secret lines, sensitive apps, private windows, terminal content and
  unfetched or redacted nodes excluded.
- Schema 10 `[experimental]` (`representation`, `related`, `summaries`, `map_surface`): all
  default `false`, Base privacy keys with `Apply::Restart`, safe mode forces all effective values
  off, `gorca config check` diagnostics for dependent keys, stamp-only 9→10 migration preserving
  comments/unknown keys/values; generated default config and `docs/config-reference.md` updated.
- Preview commands (no default bindings, discoverable in the command list/learn mode):
  `info.coverage` (second press adds role-class counts and the nearest covered alternative for
  `Partial` nodes), `browse.coverage_list` ("Scope coverage" chooser), `browse.coverage_alternative`
  (jump + normal destination speech) and `browse.related` ("Related here" chooser, requires
  `representation` and `related`); `browse.gist` reports "not available yet". Coverage and
  Related are chooser sources with additive `ChooserEffect::JumpTo` and `TAG_REPRESENT`; preview
  output uses the existing PresIr/speech/braille pipeline and append-only `Reason::Preview`, with
  English/Russian catalog entries and `repr_*` diagnostics counters.
- `gorca debug field-export --fixture PATH` writes deterministic, text-free `gorca.field.v1`
  JSONL (fixture-only in 0.6.0; without `--fixture` it fails closed).
- Evidence reports: `docs/reports/2026-12-22-{architect-block060.md,
  math-researcher-dissertation-060.md, reviewer-block060.md, perf-engineer-block060-gates.md,
  test-engineer-block060-results/, perf-engineer-block060-gates/}` (all runs kept, including
  earlier loaded/failing runs).

Changed

- Core representation worker/cache: absolute per-request deadlines, Reader-side expiry at
  deadline +5 ms for stuck `Building`/query states with boundary answers and retry, supervised
  worker restart after panic/stall plus outer supervisor, blocking-background fallback, bounded
  request queue (latest-wins), 32 MiB field cache LRU; app-actor/fetch privacy latch updates open
  documents, bumps the representation epoch, clears caches and closes an open preview chooser;
  `RelatedKey` includes availability/context.
- Review graph snapshot gained an id-parallel builder; web/mirror/x5 privacy notifications feed
  the representation epoch; `xtask deps` adds the neutral pure-crate rules (55 workspace crates,
  337 packages). No connector types in the pure crates.
- ADR-0036 marked Accepted (r1.2) with as-built notes and accepted conditions; docs updated:
  `docs/user-guide/representation.md`, `docs/adr/0036-math-representation-preview.md`,
  `docs/plan/checklists/representation.md`, `docs/config-reference.md` (schema 10),
  `docs/design/modes.md`, `docs/status.md`, `docs/plan/phase-3.md`, `docs/decisions.md`.

Evidence (2026-12-22, shared host, powersave governor): gates R-1..R-5, R-6, R-7, R-9, R-10 and
config/xtask PASS; R-8 PARTIAL. Field overlay 10k/100k p99 0.656/6.057 ms; cold 10k/100k p95
1.952/19.940 ms; warm `info.coverage` 0.127 ms, `browse.coverage_alternative` 0.037 ms,
`browse.coverage_list` 0.081 ms p99; cold chooser page 0.496 ms; related scan 10k/100k
0.818/6.070 ms p99, warm query 0.432 ms p99, cold 2k p95 65.7 ms, encode p99 7.55 us;
key->speech delta p99 +0.0257 ms (target <= 0.2 ms, ceiling <= 0.5 ms); R-10 private-session
chooser/filter/paging/JumpTo/speech/braille PASS. Related quality on the 60-query ru+en corpus:
hashed MRR@10 0.9477, P@5 0.6267 vs lexical 0.8684/0.5533; English P@5 0.6800, Russian P@5
0.5733 (per-language regression floors en 0.60 / ru 0.55 accepted).

Known limitations in this release:

- R-8 is PARTIAL: the 96 MiB cap is logical `FeatureStore` accounting (enforced at
  100,662,744 B <= 100,663,296 B deterministically; LRU soak and flag-off zero PASS), not
  process RSS. Measured RSS/VmHWM at the logical cap is ~124.3–124.5 MiB (+~28.5 MiB allocator/
  `Arc`/posting-map overhead) and glibc retains ~124.5 MiB after drop (soak end ~130.7 MiB,
  bounded growth); the 50 000-node graph snapshot cap means a live related index holds at most
  50 000 entries (54.8 MB store / 64.8 MB accounted), with full-cap behaviour verified directly
  on the store.
- Related build deadline scope limit: the production related build deadline is 800 ms; cold 2k
  meets the target (p95 65.7 ms), but 30k builds measured 935–944 ms and 50k 1,556 ms with the
  deadline extended to 120 s, so oversized live scopes fail closed ("related unavailable").
- R-9 load sensitivity: the 100k exact scan measured 6.07 ms p99 at shared-host loadavg
  ~1.4–2.8 (PASS <= 10 ms), while an earlier loaded gates run measured 14.948 ms p99 (FAIL);
  both runs are kept and the budget is not guaranteed on an arbitrary loaded desktop.
- Russian related P@5 is 0.5733: under the accepted 0.55 per-language regression floor but
  below the 0.60 target (English 0.6800), accepted as a risk for the preview. Requirement/weight
  tables are heuristic and uncalibrated; related vectors are lexical hashed n-grams; candidates
  are exact blocks with no section grouping or ANN; 4096-scalar text truncation.
- Nearest covered alternative is `Partial`-only (ADR-0036 r1.1); `Uncovered` nodes answer "no
  covered alternative". `gorca debug field-export` is fixture-only; `browse.gist`/`summaries`
  and `map_surface` are reserved; live field-export scope, ONNX/sidecar, SOM, HNSW, persistence
  and the blind-user study/default-on are deferred; the preview stays off by default.
- Evidence scope: R-7 covers in-process deadlines/stuck-state expiry/dropped replies/supervised
  and outer worker restart, while process-level SIGSTOP/10x-slow/kill and missed-focus/alert
  measurement are recorded not externally measured; R-10 N2 uses the real Core with an
  in-process AccessKit fixture (real GTK daemon + key injection remains a manual check).
- Residual non-blocking hardening noted by review: session-key `/dev/urandom` deterministic
  fallback if the OS read fails; `try_send` privacy revocation delivery under a full background
  lane; exact-limit snapshot truncation wording.

The 0.5.1 and older releases, tags and assets are unchanged.

## [0.5.1] - 2026-12-22

### Changes in 0.5.1

Added

- Telegram Web plugin: in selection mode each message row offers a primary `select` virtual
  action ("Select message"/"Deselect message", with English and Russian catalog entries) backed
  by the row's real click; the selection toolbar count span (`MessageSelectToolbar-count`, the
  only selection-toolbar node Gecko exposes) becomes a live status, and manifest watch 25 plus
  permission `select` are added (the toolbar watch stays for Chromium/future Gecko trees). Plugin
  pin updated to `da84f633…`. Host tests load the sanitized `tests/web/telegram/rnd-fixture.json`
  and cover the derived R&D rules, selection-mode transitions, toolbar visibility/count
  transitions and manifest watches.

Changed

- `report.actions_hint` now defaults to `off`; the `verbose` verbosity preset sets `word`
  (`brief` and `normal` keep `off`; `brief` still sets `destructive_warning = "brief"`). An
  explicit file value for the preset-controlled `report.*` keys beats the preset even when equal
  to the static default (ADR-0028 UB-1 exception); ADR-0028 and `docs/config-reference.md`
  updated.
- The "has actions" hint is reported only for the node that itself carries the actions, never
  for descendants; functional action lookup still resolves the nearest host.
- A selectable `ListItem` stays in browse mode on focus (selection is its content state, not a
  widget), speaks Selected/NotSelected in focus and browse, and Enter runs its primary action;
  ordinary list items stay silent and `Option`/`TreeItem` keep the previous rules.
- Enter's primary virtual action resolves an unjoined cursor leaf through the document tree and
  refuses when the host is unjoined (no wrong-node click).
- ADR-0014 is marked Accepted.

Fixed

- Locate for joined document nodes: `gorca-doc-source-atspi` hands fetched node paths to the
  connector's reverse path table through a bounded per-owner document bucket (FIFO eviction,
  separate from event/focus paths, late-insert guard, app bind migration), so Telegram
  menu/mention pointer actions resolve joined document keys.
- Non-occluded locate: centre and outside aims sample up to nine interior points of the visible
  target rectangle; the primary point keeps the legacy hit-test policy, every fallback sample is
  fail-closed and rejects interactive descendants and the target's direct parent; a covered
  target with no safe exposed point refuses the click. `Locate` logs unresolved targets by
  internal ids only.
- `fetch` rejects virtual-action targets from another application; the document path table is
  bounded and cleared safely on app departure.
- Block 0.5.1 review must-fixes MF-1..MF-3 fixed and re-checked (fail-closed fallback samples,
  interactive descendant/direct-parent rejection, explicit report key versus verbosity preset).

Known limitations in this release:

- href-less anchors (`@mentions`, sender titles) remain unfixed: Gecko exposes no action and often
  no component or Text extents, the plugin patches only role `Link`, and no connector/DOM-click
  capability exists; pointer fallback still returns no location when extents are missing.
- Telegram live owner-side verification remains pending; the round-2 fixes are validated by
  fixture, unit and mock hit-test tests, not by a live Telegram Web session (Gecko DOM nesting,
  hit-test answers and mention char extents remain unverified live).
- Residual non-blocking notes: the batch path-insertion performance follow-up remains; the
  profiles test oracle filter does not yet model the preset-key exception for the global file
  (latent because the focus keys omit the three report keys); the braille R-1 visual-only
  residual from 0.4.0 remains.

The 0.5.0 and older releases, tags and assets are unchanged.

## [0.5.0] - 2026-12-22

### Changes in 0.5.0

Added

- Block 4: More sources — a second connector (AccessKit-tree, M19, ADR-0014). Three new crates:
  `gorca-sem-accesskit` (pure versioned AccessKit tree-update contract v1, validation, tree
  state and diff, text-run flattening, role/state/property mapping and the `accesskit` source
  profile), `gorca-connector-accesskit` (in-process test channel and same-uid AF_UNIX GAK1 JSON
  transport, one session per connection, local query answering and actions), and
  `gorca-identity` (shared verified process identity from `/proc` and the identity helper, also
  used by the AT-SPI connector). Core registrar deduplicates applications on the verified
  process identity `(pid, start)` with `sources.prefer` (`"atspi"` by default), deterministic
  preemption and preferred-only ownership for unverified processes; `explain` names the
  connector (`accesskit`). There is no upstream `accesskit` dependency, no node-level fusion of
  two primaries, and no live Newton transport in 0.5.
- Config schema 9 adds `[sources]`: `accesskit = false`, `accesskit_socket = ""` and
  `prefer = "atspi"`, read once at startup (restart), classified as Base privacy keys.
  Migration 8→9 is stamp-only; safe mode disables the AccessKit connector; when disabled
  there is no socket, task or thread. The printed default config and
  `docs/config-reference.md` include the new keys, and `docs/user-guide/sources.md` documents
  the source, ownership and privacy rules.
- AccessKit privacy fails closed for X-1/X-5/X-6 (secret roles, modal password subtrees,
  sensitive applications), including live-region announcements (withheld in the normaliser,
  connector and core); X-10 web-engine claims are refused so browsers stay on AT-SPI. The
  connector logs no labels, values, text or accessible ids.
- Dependency isolation: `cargo xtask deps` rules 1, 2, 3, 10 and the new rule 14 confine the
  AccessKit normaliser and connector to the daemon path and prove `gorca-core` has no path to
  `gorca-sem-accesskit`, `gorca-connector-accesskit` or `gorca-identity`; `Cargo.lock` contains
  no `accesskit*` packages.
- Telegram Web plugin fixes: the message menu is an explicit non-primary virtual button after
  the message content (Enter on non-native message content no longer starts the menu pointer
  action); reply/quote blocks are blockquotes with a primary jump action that invokes the
  host's click action, and quote titles are excluded from the sender-link patch; selection mode
  exposes the real `Select` state on message rows; the selection toolbar and header/portal menus
  are named toolbars/menus; chat header info opens the profile and the right column is a named
  complementary region; unnamed voice-message transcribe buttons get a name. Plugin pin updated
  to `45bb4595…`.
- Core document fixes for Telegram Web: virtual-action selector targets resolve to joined real
  nodes (synthetic text runs excluded) with re-resolution on descendant changes; Gecko negative
  component extents fall back to character extents under fail-closed application hit testing
  (no wrong-node or secret clicks; unverified fallback refused); activation from a non-activatable
  media child resolves to its native button ancestor; synthetic button ordering is covered for
  multi-message groups; `facts.hide`/`facts.unhide` effects reach the fused flags lane in call
  order as the `HIDDEN` semantic flag, with selector-target hides counted as unsupported.

Changed

- AccessKit transport and scheduling are bounded: streaming JSON precheck before materialising
  (frame size, node count, string cap, depth), a 4-slot raw queue charged against a per-session
  frame budget, a 16-session cap, bounded pre-Hello updates, per-app tree/node/text caps, large
  updates offloaded with a 100 ms budget, an incremental apply fast path, and a 2 ms request
  batch deadline with wall-clock checks before commit.
- Telegram Web R&D findings, sanitized DOM fixtures and plugin/rules regression tests added
  (`docs/reports/2026-12-21-web-engineer-telegram-web-rnd.md`,
  `tests/web/telegram/rnd-fixture.json`).

Fixed

- Block 0.5.0 review must-fixes: secret live-region announcement leak (X-1/X-5/X-6); unbounded
  frame, connection, decode and multi-tree memory/CPU denial of service; unbounded O(tree)
  update/apply and request-lane work; fail-open locate char-extents fallback (G-3); missing
  M19 gate and N2 evidence. Review should-fixes S-1 (preemption retirement), S-2 (unverified
  ownership and preference policy), S-3 (TreeInfo web-engine claim), S-4 (bounded multi-tree
  contract), S-5 (hide retraction across tokens), S-6 (unknown state names counted), S-7
  (Telegram fixture test), S-10 (diagnostics) and S-11 (dependency-rule wording) are also
  addressed.
- M19 gate evidence (M19-1..M19-12) recorded in
  `docs/reports/2026-12-21-test-engineer-block050-results/` and
  `docs/reports/2026-12-22-perf-engineer-block050-m19-gates.md`: dependency isolation; N2 dual
  exposure (4 prefer/order combinations, one app actor, 20 moves/20 utterances, 0 duplicates);
  arbitration table; C-1/C-2 (local query p99 0.0146 ms, replies within deadline+5 ms);
  update apply (10k tree, 200 changed nodes: incremental total p99 0.150 ms, apply p99
  0.071 ms); memory (23.0 MiB RSS delta, 0.25 MiB 60 s churn); 60 s event storm at
  9,999.95 updates/s; 10 s fuzz (26,932,672 frames, 1,000 invalid trees rejected, 0 panics);
  privacy canaries; zero-overhead disabled A/B (800 samples per arm, disabled p99 1.3364 ms,
  enabled p99 1.3757 ms, Δp99 +0.0393 ms); schema 9 migration; mapping and text identity.

Known limitations in this release:

- The AccessKit source is a developer/test source in 0.5: a producer must speak contract v1
  over the local socket; there is no live Newton (Wayland/D-Bus) transport, no speech or
  `report.*` keys for sources, no private-window detection on this source (browsers stay on
  AT-SPI) and no node-level fusion of two primaries.
- Telegram Web live verification (quote jump, menu items, selection toolbar, header profile,
  transcribe button) is recorded as `not_verified_owner_side`: it needs the owner's
  authenticated Telegram Web session, and the automated fixture/replay cannot prove live
  AT-SPI geometry, action and pointer behaviour.
- M19-10 zero-overhead A/B was measured on the shared host with the live desktop running
  (CPU governor `powersave`, loadavg 1m 2.45–3.47, `bench/b1/quiet-host.sh` unavailable),
  800 interleaved samples per arm; Δp99 +0.0393 ms is the gate number and absolute p99 is
  about 1.3–1.4 ms.
- Residual non-blocking review notes: S-8 (socket directory/bind→chmod race inside the 0700
  directory; same-uid peer checks limit the impact) and S-9 (handshake decode sits outside the
  per-frame panic guard).
- Residual from 0.4.0 (non-blocking, visual-only): braille R-1 — a pending caret frame for a
  node can survive a newer same-node focus `Show` outside the duplicate-focus window and
  render over the newer focus frame for up to the 2 ms trailing window; secrets stay withheld.
- Braille remains validated on a virtual BrlAPI display only; the real-display hardware
  checklist remains the M20 gate. Plugins remain experimental.

The 0.4.2 and older releases, tags and assets are unchanged.

## [0.4.2] - 2026-12-21

### Changes in 0.4.2

Fixed

- CI: the GitHub Actions Check job now installs a pinned liblouis 3.33.0 user-space for the
  braille golden corpus. Ubuntu 26.04 (`ubuntu-latest`, resolute) ships liblouis20/liblouis-data
  3.36.0, while the committed `tables.tsv` fixture is pinned to Debian 13's 3.33.0 (ADR-0009
  section 14.2). The job downloads the Debian trixie `liblouis20_3.33.0-1_amd64.deb` and
  `liblouis-data_3.33.0-1_all.deb` (SHA-256 verified), extracts them with `dpkg-deb -x` into a
  job-local prefix, and sets `LD_LIBRARY_PATH` (for `liblouis.so.20`) and `LOUIS_TABLEPATH`
  (for the tables) on the workspace tests step. `libbrlapi0.8` from Ubuntu remains the helper's
  BrlAPI library. The golden corpus runs against 3.33.0 on CI and the helper protocol tests run
  with the pinned liblouis instead of skipping; the 0.4.1 missing-library visible SKIP behavior
  and ABI-failure checks remain in place.
- GitLab CI runner requirements now document the pinned liblouis 3.33.0 requirement for the
  golden-liblouis tests.

The 0.4.0 and 0.4.1 releases, tags and assets are unchanged.

## [0.4.1] - 2026-12-21

### Changes in 0.4.1

Added

- CI: the GitHub Actions Check job installs the optional braille runtime packages
  `libbrlapi0.8`, `liblouis20` and `liblouis-data` on ubuntu-latest so the braille helper
  protocol and golden-liblouis tests run on the runner instead of being skipped (brltty is not
  required: protocol tests use a closed local port, and the virtual-display harness already
  emits explicit SKIP lines when brltty/liblouis/libbrlapi or the helper binary are absent).
  The GitLab CI runner requirements document the same runtime packages.

Changed

- Braille helper protocol and golden-liblouis integration tests now report an explicit visible
  `SKIP:` line when `libbrlapi`, `liblouis` or `liblouis-data` tables are absent from the host,
  instead of failing with `Unavailable(MissingLib)`. The three protocol tests that require real
  libraries (`configure_disabled_then_enabled_connect_state_machine`,
  `invalid_table_override_falls_back_with_notice` for liblouis,
  `stalled_brlapi_connect_does_not_mask_pings_and_watchdog_exits`) skip only for missing
  libraries; an ABI-incompatible library still fails, and all tests run normally when the
  libraries are present. The golden liblouis corpus already skipped when liblouis was absent and
  now also detects missing `liblouis-data` tables with a visible SKIP.

The 0.4.0 release, its tag and its assets are unchanged.

## [0.4.0] - 2026-12-21

### Changes in 0.4.0

Added

- Block 3: Braille (M10, ADR-0009 Accepted). A pure `gorca-braille` crate provides the cell model,
  regions, routing map, layout, cursor/selection/status cells, liblouis table registry, protocol
  codec and state machines. `gorca-braille-brlapi` is split into a supervising daemon-side client
  (`BrailleOut`, latest-wins, deadlines) and a host-glibc `gorca-braille-helper` sidecar that
  `dlopen`s libbrlapi 0.8 / liblouis 3.33, translates client-side with `lou_translate`, writes
  dots and wide text, reconnects (50→500 ms), runs a hard-exit watchdog, and accepts display keys
  explicitly without `RESTARTBRL`. Braille renders focus, windows, changes, the caret line, review
  and browse lines, chooser, prompts, "where am I" and notices from the same presentation as
  speech, with cursor/selection indicators, status cells, panning and routing keys. Secret
  content fails closed to a hidden marker with no routes; braille never blocks or changes speech.
  Seven `braille.*` commands and `brl+<key>` chords are merged into the keymap with per-driver
  data layers; schema 8 adds `[braille]` (13 keys, all Live) and `report.braille`; English and
  Russian braille abbreviations are catalogued. The virtual `brltty` `vr` private-session harness,
  liblouis golden corpus, real-display checklist and B1–B3 measurement suite are included.
- Braille packaging: release bundles and `tools/install-dev.sh --system` install the host-glibc
  helper sidecar (`libexec/gorca/gorca-braille-helper`); install script options
  `--braille-helper`, `--no-braille-helper`, `GORCA_BRAILLE_HELPER_BIN`; `build-portable.sh`
  builds it beside the portable binary; `build-bundle.sh` verifies it is a dynamic glibc ELF,
  packages it and records `braille_helper_*` MANIFEST fields; the pre-publish bundle audit
  requires it; CI installs `binutils` for `readelf`. Runtime packages are optional:
  `libbrlapi0.8` (or `brltty`), `liblouis20` and `liblouis-data`; without the helper or libraries
  braille reports Unavailable and the rest of gorca keeps working.
- Documentation: `docs/user-guide/braille.md`, `docs/plan/checklists/braille.md`,
  `docs/config-reference.md` braille settings/keys, ADR-0009 with amendments, ADR-0001
  cross-reference, status/roadmap updates and reports.
- Telegram Web plugin: the message menu is a virtual button at the end of each message
  (`show = "button"`); virtual actions re-resolve when descendants of their host change, and
  translator updates handle reordered joins and detached-subtree children correctly. Plugin pin
  updated to `ad184084…`.

Changed

- Braille visual output is a latest-wins observer decoupled from the speech coalescing holds
  (ADR-0009 §6.6): accepted cached focus and held caret offset render immediately with a shared
  pending slot and a 2 ms trailing coalescing window (leading edge immediate, bounded builds
  under a 10k events/s storm); speech `STORM_HOLD`/caret `HOLD`, key correlation, duplicate
  suppression, epoch advance and E-2 cancellation are unchanged.
- Config schema 8 (migrates schema 7) adds `[braille]`, `report.braille` and `brl+` keymap
  support; settings help texts and the config reference were refreshed.

Fixed

- Braille gate evidence: final run #3 on a shared host (powersave, loadavg ~3–4) measured B1
  focus p99 3.83 ms and caret p99 4.08 ms against the 5 ms target (15 ms ceiling), B2 gorca-side
  p99 0.733 ms, B3 L1 Δp99 −0.280 ms and reconnect max 1.025 s, with the functional harness
  14/14 (0 FAIL, 0 SKIP). Run #1 pre-§6.6 (B1 focus 6.49 / caret 7.28 ms) and the §6.6 rerun #2
  are retained in `docs/reports/2026-12-21-perf-engineer-block040-b3-results/`.
- Review fixes: stale-epoch shows cannot overwrite a newer focus/caret; an unrelated `Show` no
  longer discards a pending braille slot; helper watchdog, explicit key acceptance, stale
  pending-caret handling, secret canary and table fallback tests (see the reviewer report).

Known limitations in this release: braille has been validated on a virtual BrlAPI display
(`brltty` `vr` driver), the liblouis golden corpus and private-session measurements, not yet on
physical braille hardware; the real-display checklist (`docs/plan/checklists/braille.md`) is the
open M20 hardware gate. Routing in chooser/prompt is not implemented (ignored); B2 routing
matrices were measured on the fake text form and helper routing, not in real Text Editor,
Terminal or Firefox; zero-display overhead, hot-reload latency and a braille secret-canary sweep
are not yet measured. R-1 (non-blocking, visual-only): a pending caret frame for a node can
survive a newer same-node focus `Show` outside the duplicate-focus window and render over the
newer focus frame for up to the 2 ms trailing window; secret caret content is withheld and no
secret leaks. Q-B1..Q-B10 in ADR-0009 §19 still follow their proposed defaults. Limitations from
0.3.2 are otherwise unchanged: slice 12h (SS-5 terminal credential entry) remains deferred;
desktop attestation is unwired; G-21/G-22/G-24/G-25 remain partial/synthetic; RS-1 residency is
a diagnostics-only planner without startup adoption; the plugin warm hook, one extension/plugin
ABI, plugin store/signing and default-scheduler decision remain open. A fresh profile has no
`[plugins]` section, so plugins stay off until `[plugins] enabled = true` is added and gorca is
restarted.

## [0.3.2] - 2026-12-21

### Changes in 0.3.2

Fixed

- Block 0.3.0 r3 review fixes (ADR-0031 12d–12g, R3-M1): a snapshot without
  `PropMask::PARENT` (the normal focus/LIGHT fetch reply shape) no longer erases a known
  parent, and nodes whose ancestry is unresolved stay opaque to third-party plugins unless they
  are the announced application root. Focus, state, present and prefetch fetches request `PARENT`
  where they can create or update ancestry; connector and cache-dump items with foreign or cyclic
  parents drop it; the plugin bridge updates watch maps before invalidating live tokens so a row
  that no longer matches a watch does not schedule one more job.
- Stale row attributes and `dom_id` are invalidated (R3-S1): attribute updates drop the fields
  named by the invalidation, a new `PropMask::ACCESSIBLE_ID` marks an authoritative `AccessibleId`
  read (clearing `dom_id`, including the `accessible-id` property-change event), and connector
  timeouts or unsupported `AccessibleId` properties are no longer treated as authoritative.
- Cache-dump `AccessibleId` enrichment is bounded to a 50 ms budget and at most 512 lookups
  (R3-S2); the connector document-boundary decode comment states the conservative stop (R3-S4);
  opaque-subtree refresh and watch-map cleanup (R3-S6).
- Test-only reliability fixes: the plugin-host watcher test wait no longer discards the settle of
  the change it is waiting for; the daemon rtkit test re-execs under `RLIMIT_RTPRIO=0` so it
  exercises the missing-rtkit path on real-time hosts; the daemon invalidation suite disables the
  liveness watchdog around its deliberate worker stall; the X-5/X-6 scripted fixture marks
  `PropMask::PARENT` and waits for speech submission.

Known limitations are unchanged from 0.3.1: slice 12h (SS-5 credential entry in terminals) is
deferred by the owner, so third-party application plugins stay off any scope containing a terminal
node and the pre-terminal T3 window (probe D) remains; desktop attestation is unwired, G-21/G-22/
G-24/G-25 remain partial/synthetic, RS-1 residency is a diagnostics-only planner without startup
adoption, and the plugin warm hook, one extension/plugin ABI, plugin store/signing and
default-scheduler decision remain open.
## [0.3.1] - 2026-12-21

### Changes in 0.3.1

Fixed

- Block 0.3.0 r2 review fixes (ADR-0031 12d–12g): application-scope `Boundary::Document` now
  treats `SemRole::Document`, `DocumentWeb` and `Iframe` as opaque boundaries in core fusion and
  connector ancestry/subtree traversal; `FuseWriter` computes node opacity before upsert so
  children arriving before their non-document ancestry resolves fail closed, and ancestry keeps
  the boundary row while truncating; `AccessibleId` is fetched independently of `PropMask::ATTRS`
  across fetch, ancestry, subtree, sibling/child snapshots and bounded cache dumps, with the real
  connector path exercised by G-23; optional `GetAttributes` and `AccessibleId` calls race
  against independent graces; partial LIGHT replies preserve attribute-derived row fields
  (`tag`, `class`, `aria_role`, `dom_id`); desktop `Exec=` placeholder matching is polynomial; app-scope
  `[[input]]`/`[[pass-keys]]` policies are inert (document scopes only), peer isolation and
  incremental opacity/reset behavior are tested, and evidence/terminal directory publication is
  covered.
- CI: Ubuntu runner apt setup disables/removes third-party Microsoft sources before
  `apt-get update` (with retries) in both check and release jobs; connector desktop-attestation
  tests discover trusted system fixtures dynamically instead of hard-coding one distro layout and
  emit a visible `SKIP:` only when the host lacks such a fixture; the tag release workflow keeps
  an already published release's verified assets instead of clobbering them; the flaky ext-host
  Wasm settings capability ordering test is deterministic across pooled worker commands.

Known limitations in this release: slice 12h (SS-5 credential entry in terminals) remains
deferred by the owner, so third-party application plugins stay off any scope containing a
terminal node. The pre-terminal T3 window (probe D) remains until 12h/SS-5: a pre-terminal
watched row can run one third-party job before the first Terminal row fuses, after which the
fact is retracted and later changes schedule nothing (documented and tested; no reliable
pre-terminal terminal detection exists in core without 12h/SS-5). Desktop attestation is still
unwired (`verified_evidence` does not call it; wiring needs kernel-verified `/proc/<pid>/exe`
identity with same device/inode and off-executor filesystem checks), the identity helper wire
carries no canonical path or desktop class, G-21/G-22/G-24/G-25 remain partial/synthetic, and
RS-1 residency is a diagnostics-only planner without startup adoption; the plugin warm hook, one
extension/plugin ABI, plugin store/signing and default-scheduler decision remain open.

## [0.3.0] - 2026-12-21

### Changes in 0.3.0

Added

- Plugin SDK preview (ADR-0031 slice 12d, M18): `gorca plugin sdk --out DIR` emits the pinned
  WIT 0.11 package, manifest schema, semantic codes and licenses; `gorca plugin new` scaffolds a
  standalone site or application plugin project outside the workspace; `gorca plugin build`
  compiles for `wasm32-wasip2`, assembles the closed package, checks it and can install and trust
  it; `docs/guide/writing-a-plugin.md` covers scaffolding, manifest, guest, scope/privacy and
  shipping. The old workspace-only `--ext-dev` dev flag is removed from the guide and scaffold.
- Application-scoped third-party plugins (ADR-0031 slices 12d–12g): identity evidence (`Exe`
  canonical path/name, Snap, Flatpak, and a hardened Desktop matcher) and `ScopeSpec` evidence,
  same-uid and terminal flags; `[[watch]]` gains `role` and `accessible-id` (AT-SPI
  `AccessibleId` populates `dom_id`); application scopes AS-1..AS-5 activate only on verified
  `Ordinary` peers; embedded document subtrees are an opaque `Boundary::Document` and foreign
  peer references are cut by the connector (`Boundary::Peer`); an application scope containing a
  terminal node fails closed and stops all third-party work; MV-9 rejects a third-party
  application package naming a system identity or interpreter, and fails closed when system
  scopes are unavailable.
- System-scopes K0 data package: `world = "data"` first-party packages and `plugins/system-scopes/`
  (`gorca.system-scopes`, schema-1 `scopes.toml`) pinned in `plugins/pins.txt`; the daemon loads
  it at startup for the SS-0..SS-4 classifier (shell, authentication, consent, gorca, uid
  mismatch, secret nodes, terminals), failing closed if missing, unpinned or unparsable.
  Installers and release scripts install, package and verify both pinned first-party packages
  (`gorca.telegram-web` and the data-only `gorca.system-scopes`).
- Schema 7 config adds `report.addon_found`, `report.addon_changed` and `report.addon_incompatible`
  (all `true`) for once-per-session local add-on notices; startup notices wait for the loaded
  report settings.
- RS-1 residency: `gorca-plugin-host::residency` plans the third-party startup share after
  first-party packages within the 32 MiB / 50 ms budget using a 24 h half-life activation ledger
  (saturating cap, persistent across entry reloads); the planner is diagnostics-only for now and
  startup adoption remains open.

Fixed

- Block 0.3.0 review findings (M1–M3, S1–S7, N2/N4/N6): terminal fail-closed gates cover every
  third-party admission, scheduling and in-flight reply path and cancel the runner; application
  `Boundary::Document` hides embedded document subtrees from third parties and retracts facts
  when a watched row moves under a document; `[[watch]] accessible-id` works for application rows
  through AT-SPI `AccessibleId`; MV-9 fails closed without system scopes; the input toggle scope
  carries evidence, same-uid and terminal facts; `--ext-dev` is gone from guide and scaffold;
  G-21..G-25 synthetic/property tests and AP-2 native-name notes are added; the desktop
  attestation matcher is hardened; the RS-1 ledger decays/caps and counts only opened entries;
  startup notices wait for settings.
- Ext-host Wasm settings capability test made deterministic across pooled extension worker
  commands (test-only; flaky in the v0.2.0 tag CI).
- Release documentation bundle includes `docs/guide/` so the SDK guide link in the bundled README
  resolves offline.
- Documentation: README/README.ru, status, phase-3 ledger, ADR-0031/ADR-0026 slice tables and
  decisions updated for the SDK preview and application-scoped plugins; config reference schema 7.

Known limitations in this release: slice 12h (SS-5 credential entry in terminals) remains
deferred by the owner, so third-party application plugins stay off any scope containing a
terminal node; the identity helper wire carries no canonical path/desktop class, desktop
attestation is not wired to the interpreter list, and the flatpak proxy-peer live probe is ignored
(synthetic test only); RS-1 residency is diagnostics-only (no startup adoption); G-25 keypress
latency and G-17 scale were not measured; the plugin warm hook, one extension/plugin ABI, plugin
store/signing and a default-scheduler decision remain open.

## [0.2.0] - 2026-12-21

### Changes in 0.2.0

Added

- Fact runtime wired into the core and daemon (M23-0, ADR-0024 proposed): a process-wide
  `FactEngine` owns per-writer `FactRuntime` scopes for app and document actors; writers pump
  bounded `FactPort` slices and apply epochs, TTL, revocation, quarantine and release to their
  IVM, with rebuild restore, reset/close/shutdown cleanup, plugin S4 facts through runtime
  admission, daemon effective `fact_grant` mapping with safe mode, and redacted fact counters
  in liveness and diagnostics.
- Private/incognito browser windows (X-10, ADR-0002): Firefox and Chromium private windows are
  detected from non-localized chrome markers, title shapes and localized chrome labels with a
  bounded probe, first-content wait and retries; `DocHint::PrivateWindow` marks the document
  secret stickily and the app window-frame subtree secret through the shared X-5/X-6 model
  (direct-fetch guard, X-6 gap-fallback exclusion, fail-open on unknown), with no new config key.
- Virtual actions slice (ADR-0028): virtual buttons as browse, elements and object-navigation
  stops; L3 `ActionOrigin`, popup follow and return; pointer `Aim::At`/`Aim::Outside` geometry
  (visible-rect clipping, strip/hit tests) including Telegram "Reply" `aim=outside`; whole-token
  class await matching; hidden-popup closure now closes the origin and returns focus.
- Release runtime remains portable: static-musl binary with statically linked libxkbcommon 1.7.0,
  UPX-compatible identity unit and third-party notices from 0.1.1.

Fixed

- Block 0.2.0 review findings: X-10 marker scanning is limited to browser chrome (page text no
  longer marks a normal window private); the X-10 direct-fetch and app-actor guards fail closed
  when mirror or fused ancestry is incomplete, including late/unfused descendants; X-10 probes
  retry fast errors and retain late positive results after the first-content wait; terminal
  X-11 lookback carries across screen updates and secret prompt/credential windows renew
  correctly; scroll alignment no longer force-secrets the whole screen; terminal copy/find
  fail closed; Shell/VTE `caret_where`, terminal `copy_mark` and harness focus/setup fixes
  bring private-session R4 Shell 22/22 and VTE 21/21; review activation and elements-list
  destructive confirmation work for visible virtual buttons; fact runtime tick no longer takes
  the shared state lock every millisecond.
- Shared GitHub runners: timing-sensitive native terminal-parity and ext-host fuzz cases print
  a visible `SKIP:` line and skip only their wall-clock-sensitive native runtime when
  `GORCA_CI_SKIP_SLOW=1` is set; local and non-CI runs keep all runtimes enabled by default.
- Documentation: refreshed status/phase-3/decisions for the wired fact runtime and committed
  Block 0.2.0 work.

Known limitations in this release: the combined M-14 admission p99 budget under a loaded host
and live browser-bus fact registration remain open; Qt5 is blocked by the Qt 5.15.15 a11y-bus
registration race and Electron is absent; M-21 S-18 acceptance and the 8 h/72 h soaks remain
deferred.

## [0.1.1] - 2026-12-21

### Changes in 0.1.1

Fixed

- The identity helper no longer crashes under the UPX-packed release binary:
  `gorca-identity.service` had `MemoryDenyWriteExecute=yes`, but UPX unpacks into
  writable+executable memory before `main`, so the process died with SIGSEGV on every start.
  The unit now omits W^X (keeping its other sandbox properties), the other units document the
  UPX trade-off, and the installer (`--verify`) and bundle build reject a unit that re-enables
  `MemoryDenyWriteExecute`.
- Layout-aware quick navigation in the static-musl release binary: `libxkbcommon` 1.7.0 is now
  built from upstream source with musl-gcc and linked statically by `build-portable.sh` instead
  of attempting to `dlopen` the distribution's glibc `libxkbcommon.so.0`, which cannot work in a
  static binary. US and Russian layouts work without the `libxkbcommon0` runtime package; the
  system XKB data under `/usr/share/X11/xkb` (`xkeyboard-config`) is still read at run time.
  The native glibc build keeps its `dlopen` path.
- Speech failover: when the voicego engine is dead, gorca now fails over to speech-dispatcher
  over SSIP instead of losing speech.
- `gorca-toggle` prefers `espeak-ng` for its spoken feedback (with `spd-say` fallback) and
  matches the config directory's mode.
- CI: timing-sensitive native extension cases (terminal parity and ext-host fuzz) print a
  visible `SKIP:` line and omit only their wall-clock-sensitive native runtime when
  `GORCA_CI_SKIP_SLOW=1` is set on shared GitHub runners; local and non-CI runs keep all
  runtimes enabled by default.

Added

- `LICENSE-libxkbcommon` and the third-party notice for the statically linked libxkbcommon
  1.7.0; release docs describe the portable build, static XKB and CI checks.

## [0.1.0] - 2026-12-20

### Changes in 0.1.0

Added

- Config schema 6 (`[security] sensitive_apps`, ADR-0002 X-5): a base, privacy-safe-mode-editable
  denylist of application globs matched against app name, toolkit and verified executable
  (shipped: KeePassXC, Bitwarden, Seahorse, gcr-prompter, pinentry, ssh-askpass, polkit agents).
  Matching applications mark their snapshots, fetch replies and fused/document records secret, so
  speech, find, copy, logs, speech history and clipboard reads omit their text (elements list
  keeps only exposed names). X-6 marks the subtree of a modal dialog holding a password node
  secret, including the verified-Shell `Dialog`/nested-`Window` shapes, at direct fetch and across
  app and document fusion.
- M15 browse completeness closed (S-7..S-10, ADR-0034 proposed; commits `5f8ceb23`, `d013332b`,
  `9247eec6`, `962d411a`): folded find index and find flow (NFC + case fold, `ё`→`е`, wrap once,
  F3/Shift+F3, X-11 line filter, find history), lazy elements list, virtual selection with
  `CopyProjection`, one bounded clipboard sink queue and `info.clipboard` (sensitive, deadline-
  bounded read) using the ShellHelper v4 `clipboard` cap (built on `gorca:ext@0.5.0`, the 0.4.0
  pre-1.0 bump; installed 0.4.0 extension components such as `ext-vte` must be rebuilt with
  `cargo xtask build-ext`). S-10 final acceptance: M8-EL 7/7 in both Firefox and Chromium
  (`EL.find.go` 1.4 ms), M8-RD 26/26 each (`RD.copy.say` 2.2 ms), W4 p99 43.2 µs, W5 p99
  1.016 ms next / 1.011 ms prev (100k), W6 private-Shell sink p99 24.8 ms, CH4 canary sweep PASS
  including X-5 and X-6, CH5 reads 2.6 ms (10k) / 64.7 ms (4 MiB), SM-3 200/200, SM-7 PASS, 0
  SKIP rows.
- M21 review everywhere (S-11..S-17, ADR-0035 proposed; commits `c510dc9f`, `464852a3`,
  `06584128`, `42404f17`, `d9f348e8`, `8a3303cd`): one review cursor with
  `ReviewNode::{Node,Doc,Desktop}` and `ReviewKind::{Object,Document,Screen}` (mode cycle
  Object → Document → Screen); lazy document review over `WebDoc` and document object navigation
  across `WebJoin`; `Text` line source over a bounded `AtOffset` window; M4b completion
  (`say_all`, pages, above/below, follow toggles, selection start/end, `read_window`,
  `review.where`, `info.caret_where`, surface stepping), desktop root and review copy marks;
  pointer integration per review kind and source with no new helper method or cap; read-only
  graph seams GV-1..GV-5 (`gorca-graph` crate, `StablePath`, `NodeFeatures`, CSR
  `GraphSnapshot`, `ReviewMsg::JumpTo`, `gorca debug graph-export`) with one pre-order X-11
  stream over nodes for snapshots and stable paths; S-17 parity matrix and acceptance fixes
  (commit `8a3303cd`; details under Fixed).
- M21 parity harness moved from the gitignored `bench/parity/` to tracked `tests/parity/`
  (`r4_run.py`, `helper_e2e.py`, `helper_world.sh`, fixtures, CH4 overlay) so it survives a
  `bench/` offload; historical `bench/parity/...` paths in older reports refer to it. The install
  guide now states that an extension interface bump (`gorca:ext` 0.4.0 → 0.5.0) requires
  rebuilding and reinstalling the WASM extensions (`make release` or `cargo xtask build-ext`,
  then `tools/install-dev.sh --system`); stale installed components leave the Shell and terminal
  policies unloaded.
- M23-0 fact runtime (ADR-0024 proposed): `gorca-fact-api` now carries the runtime — per-writer
  `FactPort` coalescing/token bucket/caps, scope router, `SourceRuntime` with epoch join,
  admission slices ≤ 50 µs, priority pump, parked anchors, timer-wheel TTL, grant policy,
  redacted metrics, `ScriptedSource` fixture and the plugin-host grant bridge — with unit,
  integration, fault-injection and equivalence tests plus the M-14..M-16 benchmark example. Not
  yet wired into `gorca-core`/daemon.

Fixed

- Block 8 and R3..R6 review findings: key release no longer cancels a pending find; deep secret
  ancestry walks to the root instead of stopping at 64 ancestors; X-6 direct fetch replies and
  pre-`Appeared` modal snapshots are marked before presentation (same-pump fuse step, bounded
  fail-closed ancestry scan); placeholder `Appeared` no longer releases provisional X-5 marks;
  elements-list rescans and review find-index builds moved off the Reader; X-11 filters keep
  prompt context across secret nodes and Text window slides; reverse document copy ranges, Text
  page moves at a window edge and the suspended mode-switch resume cycle fixed; clipboard helper
  calls keep deadlines and never log content.
- M23-0 fact runtime Block 8 fixes: wide quarantine applies per stable identity and
  `process_fact` fails closed for a quarantined identity; event ordering is deterministic; the
  sequence-collision hash is keyed; grant policy validates caller limits; tombstone accounting is
  O(1) amortized and bounded, including revive-only cycles.
- R7/R8 review fixes (commits `d9f348e8`, `8a3303cd`): Screen pointer hits use only a model
  belonging to the hit node (never another window's); failed builds and interrupting `JumpTo`
  clear stale mode-switch state; inverse pointer-window matching honours WM-3 ambiguity and does
  one hit test; graph X-11 redaction is a cross-node pre-order stream shared by snapshots, doc and
  mirror adapters and `StablePath`; the graph key loader accepts only regular files; G1 10k p99
  dropped from 5.45 ms to 2.8–3.5 ms by hashing improvements; a nameless node keeps
  `name_hash = 0`; `gorca debug graph-export` derives a deterministic per-run export key from the
  persistent state-dir key while the daemon keeps a random per-run key.
- M21 S-17 acceptance fixes (commit `8a3303cd`): GTK4 identity retry for placeholder `app_info`
  (releasing provisional X-5 and restoring pid); GTK4 text lines without terminators and offsets
  clamped to `i32`; `review.activate` walks same-app ancestors when the action is unsupported or
  caps are unknown; Screen say-all/read-window ignore unmirrored zones while still aborting known
  secrets; VTE say-all starts at the first non-blank line after the cursor; desktop parent works
  from windows behind a count-only app root; NVDA desktop binds `gorca+alt+kp_left/right` to
  `review.above`/`below`; R4 harness expectations fixed (the Chromium-only
  `say_all_on_load = false` harness write landed in `4cbd3c96`).
  Post-fix private-session runs: GTK3 64/64, GTK4 64/64, Firefox 44/44, Chromium 44/44, helper
  world 17/17; VTE 18/21 and Shell 20/22 keep pre-existing gaps.
- R9 review fixes (commit `73109d73`): cached plaintext fails closed on `Miss`/`Gone` for
  mirror-backed Screen/Terminal models and all cached-text callers (R9-M1); exact `i32::MAX`
  wire offsets are clamped in the connector and core `next_line_offset` (R9-M2); AT-SPI identity
  retry is bounded by one 10 s wall-clock budget (R9-S1); pointer surface discovery always
  merges desktop-listed windows (R9-S4); the R4 harness writes `say_all_on_load = false` for
  Chromium only (R9-S3, landed in `4cbd3c96`).
- R10 review fixes (commit `980d3d15`; `docs/reports/2026-12-21-reviewer-r10.md`,
  `-rust-engineer-r10-fixes.md`): Gecko `Text` line widths measure characters of the
  phantom-expanded app string (the wire offsets) instead of UTF-16 code units, fixing the R9-S2
  regression (R10-M1); connector wire offsets clamp to `WIRE_MAX = i32::MAX - 2` behind
  `WIRE_LIMIT = i32::MAX - 1` across `wire_offset`/`wire_offset_checked`, `SetCaret`,
  `target_rect` and `GetAttributeRun`, and core `MAX_LINE_OFFSET` matches (R10-S2); forward and
  leading zero-width blank lines advance and say-all crosses interior GTK4 blanks (R10-S3);
  `pointer_surfaces` has a regression test for a desktop-listed window beyond the 4096-node live
  scan (R10-S4); the release-profile `chooser_prompt` test expects 143 commands plus the
  debug-only one (`2026-12-21-rust-engineer-release-chooser-test.md`). R10-S5 recheck on clean
  `980d3d15` (`docs/reports/2026-12-21-test-engineer-r10-recheck.md`): GTK4 64/64, Firefox 44/44,
  Chromium 44/44 (Chromium-only `say_all_on_load = false`), helper 17/17 (`mouse.left_click`
  4.62 ms, secret clean), release R10 regressions 14/14 core + 2/2 connector, live Gecko astral
  probe PASS (terminator-free `LINE` range width 4); first-speech p50 43 ms / p95 85 ms
  (`powersave`); Shell 20/22, VTE 18/21, Qt5 blocked, Electron absent, live GTK4 interior blank
  unprobed. M21 S-17 final acceptance on clean
  `8a3303cd` (results in `docs/reports/2026-12-21-test-engineer-m21-s17-final-results/`): R1 p99
  2.143 µs, R2 Document p99 199.725 µs / Text 373 ns, R3 click 6.03 ms wall, G1 10k median
  2.404 / p99 3.115 ms and 100k median 22.465 / p99 23.511 ms, G2 recall 96.7%, G3 byte-equal
  2601 B, G4 p99 0.0007/0.0033 ms, CH4 clean, helper 17/17, GTK3/GTK4 64/64, Firefox/Chromium
  44/44, Shell 20/22, VTE 18/21; dev workspace lib tests 4030 passed.
Known issues

- X-10 private/incognito browser windows are not detected (no source signal yet).
- M21: S-18 acceptance is pending; the final S-17 acceptance on clean `8a3303cd` passed the
  gates above, while VTE keeps `cur_line`/`caret_where`/`copy_mark` at the prompt and Shell
  keeps the `hide overview` harness step and `caret_where`. Qt5 is blocked by the missing
  AT-SPI bridge in the Debian Qt5 package (V-Q1 unmeasured); Electron is not installed. The
  pre-existing release-only `chooser_prompt` test failure is fixed (143 commands plus the
  debug-only one). R10-S5 recheck on clean `980d3d15` passed GTK4/Firefox/Chromium/helper and
  release regressions; real GTK4 interior blank replies remain unprobed (Firefox `LINE` ranges
  confirmed live as terminator-free); desktop pointer surface listing caps at 64 surfaces and
  256 scanned children per app root; `graph_export` existing-output mode-600 tightening remains
  minor open. G1 numbers are from
  the synthetic bench (a real adapter/cpu-pool run is unmeasured). G3 CLI export is
  deterministic from the persistent key, but the live `gorca debug graph-export` source is
  still a fixture seam and the persistent-vs-per-run key split needs owner confirmation.
  Cross-node X-11 pre-order stream semantics need architect confirmation; terminal copy and
  terminal-screen lookback stay fail-open pending owner/ADR acceptance; no full daemon AT-SPI
  hit-test round trip was run; the AT-SPI connector never sets `pid_is_proxy`; terminal
  row/column mapping uses the visible-line grid; R4-4, R4-7, R5-9
  (`DocCtl::SensitiveChanged` send drop), R5-10 (Text `search_surface` local indices) and R8-S6
  carried items remain open; the daemon suite needs `ulimit -r 0` on this host and committed S-17
  test graph keys remain in the results directory (random 128-bit test keys kept as evidence,
  not user keys).
- M15 closure stands: the `RD.sa.stop` Firefox step failed once in 5 repeats under host load
  (kept as a P0 flake); S-6 CH1 sync 10k p99 is 2.653 ms, above the 2 ms target but under the
  5 ms ceiling on the loaded host; W6 was measured at the private-Shell sink boundary, not as a
  full browser e2e; the full e2e-m8 corpus and baseline xfails were not rerun; the live helper
  `clipboard` cap and a combined real-Shell + browser run are owner-side; SM-6 watches the Shell
  AT-SPI tree, not pixels.
- M23-0 is not wired into core/daemon; the combined M-14/M-15 runs with the core loop, quiet-host
  slice p99 and M-16 100k equivalence are pending. M-14/M-15 numbers are isolated runtime
  measurements on a loaded host.
- Open owner decisions: ADR-0021 QS-1..QS-3/QF-5, ADR-0035 StablePath key split, ADR-0017 CU-2
  SSIP cue exception, live helper allow-list caps (`activate`, `clipboard`). Telegram `reply`
  `aim=outside` stays dropped; a `ext-vte` component built for 0.4.0 is refused until rebuilt;
  GPU execution for the perception layer stays deferred.

### Changes 2026-12-20 to 2026-12-21

Added

- M14 Control1 and settings app (ADR-0011, proposed; commits `a17ab7b4`, `dc8b628d`, `b075f934`,
  `07312045`): config schema 4 with `[extensions] disabled` and localized `ControlKeyMeta`/catalog
  rows; `org.gorca.Control1` daemon server on the session bus (root plus Settings, Profiles,
  Dictionaries, Symbols, Speech, Commands, Extensions; fail-closed same-UID peer credentials,
  per-caller token buckets, 16 in-flight calls, 250 ms/2 s/10 s deadlines, coalesced content-free
  `Changed`); Reader control path (Save/Revert/Reload/Set/Reset, profile create/rename/delete/pin,
  silent Control1 reloads); content edits for keymaps, dictionaries and symbols through a bounded
  queue; speech viewer stream and real voice inventory; `gorca ctl` for every Control1 method;
  `gorca settings [page]`, `settings.open` (`gorca+ctrl+comma`) with ShellHelper `ActivateApp`
  and plain-spawn fallback. `gorca-settings` now runs against the real daemon (19 pages); private
  e2e protocol 181 PASS, GUI render/ru/keyboard/safe-mode/activation pass. ShellHelper v4 adds the
  opt-in `clipboard` cap (`SetClipboardText`, `GetClipboardText`, `ClipboardOwnerChanged`, 4 MiB
  UTF-8) and its Rust client.
- M15a chooser and prompt modes (ADR-0034, proposed): `Mode::Chooser`/`Mode::Prompt` with reserved
  Escape/Return, `KeyClass::Entry`, `chooser`/`prompt` keymap contexts, per-mode bypass, lane stall
  (1 s) and idle (5 min) safe grab release driven by exact deadlines; chooser engine (64-item
  pages, category tabs, folded filter, 2 000-item cold background key build with generation
  cancellation) and prompt editing with history; command list, speech-history and find-history
  sources; `PresIr` `Reason::ListEntry`; config schema 5 (`report.chooser_status`,
  `chooser_timeout`, `find_wrap`, `find_count`, `review_follows`, `review_marks`, `report.synthetic_structure`,
  `[review]` keys, `browse.selection_model`, `[keymap.chooser]`/`[keymap.prompt]` in all presets,
  toggle commands); S-6 acceptance suite (35/35 rows on the final tree).
- ADR-0029 synthetic nodes, WebDoc-first implementation: `gorca-model::synth` containers and
  virtual buttons with bounds; manifest v3 `[[vgroup]]` and WIT 0.11 `structure::Host`
  offer/withdraw; bridge resolution (taint tiers, contiguity, nesting, secret/opaque, per-owner
  cross-parent 64 bound, ancestry depth); translator pass; `[plugins] synthetic` and
  `report.synthetic_structure` (default off) with live toggle; Telegram Web chat-header group;
  `ext-gnome-shell` notification history ring (32 records in memory, X-11 secret drop, Enter
  move/dismiss, Shift+Enter copy) as a chooser source.
- Extension interface `gorca:ext@0.5.0` (pre-1.0 clean bump from 0.4.0): `chooser` export
  (`sources`, `page`, `act`, `notice`) with resolved, sanitised and capped extension titles;
  native and WASM paths share it. WIT 0.11 at `wit/gorca-ext-0.11/` is unchanged.
- M17 0.1 install slice: rewritten `tools/install-dev.sh` (system and developer layouts,
  `--bin`, `--ext-src`, `--dry-run`, `--verify`, `--icon-dir`, `--extension-dir`, `--no-extension`,
  atomic installs, staged directory swaps, mode normalization, Python runtime probe, uninstall);
  scalable settings icon and desktop entry; `docs/user-guide/install.md` rewritten for 0.1.
- ADR-0034 (chooser/prompt, lists, find, copy) and ADR-0035 (review everywhere, graph seams)
  design and Block 7 slice plan; ADR-0032 implementation note; M15/M21 hand-off plan.

Fixed

- Block 6 (M13/ADR-0028): grants/consent per `[[vaction]]` step, secret-target refusal, destructive
  confirmation expiry, unknown-kind >= 64 destructive, decl/match index alignment, actions/confirm
  cues, pointer/keys availability in hints, `[vactions] enabled`/`pointer`; M13 review fixes
  (D2 layer order, symbol scope, U+FFFC object-only text for every `How`, extension read cap).
- Block 7 (commit `07312045`): pure profile rename/delete and created profiles saved; manual
  `settings.save` matches Control1 Save; safe-mode global Save restored per ADR-0011 §2.9 with
  profiles/content/plugins off (ADR-0013 wording aligned); Control1 content edits publish silently
  while external changes announce; extension chooser titles resolved/sanitised/capped (WASM/native
  parity); chooser deferred navigation and `no_matches` only when ready; lane late-ack stall
  reference; cancelable bounded fd reads; `Speech.Voices` language filter and `Dictionaries.Preview`
  app scope; synthetic per-scope owner bound and cross-parent depth; cold `ListSource` no-listener
  synchronous fallback; extension chooser timers, deterministic slot, action diagnostics, notice
  skip counter; live `report.synthetic_structure` toggle; async bounded `Extensions.List`.
- M14 e2e follow-ups: BUG-5 Save reply after content edit, BUG-6 viewer idle close, BUG-7 profile
  dictionary `save-pending`, BUG-8 `Profiles.Create` + Save; GUI BUG-3 unique cue Play names and
  BUG-4 extension empty-help fallback; safe-mode marker survives clean stop/restart.
- M15a S-6 fixes: exact lane stall/idle deadlines, background key build for large lists, Russian
  match-count plural, abort `SurfaceGone` revalidation, history self-record, refined status.

Known issues

- M13: the review fixes (D2 order, symbol scope, U+FFFC object-only text for every `How`, read cap)
  are in the tree and verified by Block 6; final review sign-off and S-8 benches/e2e remain, and the
  SSIP cue CU-2 distinct-icon rule needs an owner-accepted exception (12 discrete cues, 11 short
  stock WAVs; `Actions`/`Confirm` aliases, 350 ms ceiling).
- M15 S-7 (find) is in progress by rust-engineer; elements list, virtual selection/clipboard sink
  and M15 acceptance (S-8..S-10) are not started. M21 (ADR-0035) is not started.
- ADR-0028: pointer geometry `aim=at/outside` fails closed (Telegram `reply` `aim=outside` dropped),
  keys injection, L3 origin/popup follow, connector L1 merging, `aria-actions` and `actions.perform`
  remain open. ADR-0029: `explain` attribution, guest-WASM group fixture, live SN-TG1 fixture and
  SM metrics remain open.
- An installed `ext-vte` component built for 0.4.0 is refused by a 0.5.0 host and must be rebuilt
  with `cargo xtask build-ext`; the live helper allow-list needs `activate` (and opt-in `clipboard`)
  and a real ShellHelper/Shell smoke test; GUI file-dialog selection is untested headless; `Dirty`
  omits created profiles; `gorca ctl --json` for `get`/`layers` prints D-Bus debug values; prompt
  abort wording, `Commands.Bind` unknown-command validation and some Block 7 nits remain open.
### Changes 2026-12-19 to 2026-12-20

Added

- M11 hardening (ADR-0013, proposed): supervision and diagnostics slices S-1..S-8. `gorca-diag`
  writes a local, redacted `.tar.zst` diagnostics bundle (`gorca diag`, `gorca+Ctrl+D`, 0600 file
  and 0700 directories, no presentation log by default); config schema v2 with pure v1→v2
  migration, `.bak-v1` backup and corrupt recovery; state/config/cache layout with `session.toml`
  and crash reports; sd_notify liveness watchdog, capture-only panic hook and per-task
  supervision; systemd units with `Type=notify`, restart limit and `gorca-fallback.service`
  starting plain Orca after a crash loop; sticky safe mode on the second unclean start in 60 s
  (leave via `gorca safe-mode off` or `gorca+Ctrl+Shift+D`); `report.restart`, `report.safe_mode`,
  `report.diagnostics`. The M11 harness passes 11 PASS / 0 FAIL / 0 SKIP on a release build
  (H3 with a real plugin trap, H6 with `reset-failed`); review must-fixes MF-1..MF-5 fixed.
- M13 speech completeness (ADR-0017, proposed), arms A/B/C: layered pronunciation dictionaries
  (temporary, active profiles, voice, user, extension, shipped; TOML `schema = 1` with a literal
  Aho-Corasick and bounded regex engine, `gorca dict list|check|add|remove|import|export|preview`,
  NVDA/Orca import/export, live reload); generalised BCP-47 symbol tables; the pure text pipeline
  and Reader integration; speech settings schema 3 with `speech.dictionaries`, `[sounds]`
  (`enabled`, `mode`, `error`, `lock_keys`), `report.indentation`, `report.progress`,
  `text.tab_width`; profile and extension `[[dictionary]]`/`[[symbols]]` contributions; 69 cue
  ids (11 discrete, 48 indent steps, 10 progress ticks) with stock-icon mapping and a regenerated
  CC0 theme of 69 WAV files; cue/word decision helpers and producers for lock keys, errors, mode
  words, capitals, indentation and progress.
- M12 per-segment language and voice switching by `lang` and by script (Cyrillic/Latin runs,
  minimum run length, capped alternation, `speech.auto_switch`, per-language voices in
  `speech.voices`).
- M14 settings (ADR-0011, proposed): S-0 activation spike and ShellHelper v3 `ActivateApp`
  (opt-in desktop-id allowlist, 27/27 private-session checks); S-6 `gorca-settings`, a separate
  GTK4/libadwaita Python (PyGObject) client generated from the `org.gorca.Control1` schema
  (`apps/gorca-settings`, 14 pages, en/ru catalogs, accessible-name and keyboard-walk audit),
  verified against the fake Control1 server; `gorca+ctrl+comma` is the provisional
  `settings.open` binding; defaults Q1 Python/PyGObject, Q2 provisional chord.
- M14a profiles P7–P8: site triggers (host and path, URL reporting only when a site profile
  exists), extension settings schemas and data-only vendor rows, `browse.mode_default` latches
  and save command.
- ADR-0032 IP-3 persistent user input profiles: `[[input.profile]]` with strict origin
  normalisation and app keys, targeted `toml_edit` writer with shared lock, hash check and
  `.bak-vN` migration backups, session suspension, `gorca+Shift+F2` write-at-once toggle,
  `report.input_profile` and `gorca input list|reset`.
- ADR-0030 LP-c: the WIT 0.11 `extent` fact (package live at `wit/gorca-ext-0.11/`), plugin
  `setpos` refusal (`NotAdmitted`), Reader-scoped verdict memo, RL-3 churn suspicion and RL-4
  per-identity memory, Telegram plugin open-ended assertions; Chromium Enter pointer fallback
  refused.
- ADR-0028 virtual actions, first implementation slice: WIT 0.11 `vactions` in the plugin host,
  manifest v3 `[[selector]]`/`[[vaction]]` and grants (`offer-actions`, `keys`, `hover`),
  `gorca-model::vact` and the fused side table, L3 admission/degradation, actions menu and core
  executor with destructive confirmation, `PresIr` field 15 `ACTIONS`, report settings
  (`actions_hint`, `virtual_buttons`, `destructive_warning`), and Telegram Web "Message menu"
  and "Reply". See the report for the remaining gaps.
- ADR-0033 speech-dispatcher cues S-1..S-3: pending cues die on stop/replace/mute,
  `notification` priority with short stock icons, `GET OUTPUT_MODULE` allowlist re-read after
  `Configure`; measured cue-queue delay 1801.6 ms median before, 2.9 ms median after.
- M16 terminal corpus and fixes: real-VTE scenarios for zsh, fish and bash with CJK, emoji,
  combining and RTL (15/15 scenarios, 94/94 checks), 15 fixtures, replay and probe harness;
  six product gaps fixed in `ext-vte` and the eight gap tests un-ignored.
- `gorca-settings` packaging in `tools/install-dev.sh` (system and developer installs), desktop
  entry and catalogs; system packages zsh 5.9, fish 4.0.2 and zsh-autosuggestions 0.7.1
  installed for the M16 corpus.
- Docs: Phase 3 milestone ledger updated; reports index completed; ADR implementation notes for
  0011, 0013, 0017, 0028, 0030, 0032, 0033; `docs/config-reference.md` covers dictionaries,
  symbols, cues and virtual actions.

Fixed

- Block 4 review MF-1..MF-3: UTF-8-safe diagnostics redactor (non-ASCII panic), duplicate
  `[[input.profile]]` row index in the targeted writer, and schema-1 upgrade path with strict
  UTF-8 and `.bak-vN` backups; SF-2..SF-4 fixed (extent token ownership, M12 continuation/cue
  clearing, site URL attribution), SF-1 mostly fixed with documented residuals, SF-5 partial.
- M13 review must-fixes in the tree (D2 profile precedence order, S2 symbol-table scoping,
  U+FFFC object-only text, extension read cap) and should-fixes; final review verification
  pending.
- M11 review must-fixes: default diagnostics bundle excludes presentation text and the CLI flag
  was removed, 0600/0700 bundle modes, redactor slash/Bearer/JSON-key holes, safe-mode-leave
  no-op outside safe mode, missing gates and honest SKIP reporting.

Known issues

- M11 gate M2 K2 delta is load-sensitive at the 0.1 ms level (0.126 ms at load ~9, 0.037 ms at
  load ~3.6; 0 lost and 0 false aborts in all runs); keep both numbers and rerun on a quiet host
  if a margin is required.
- M13 S-8 measurement gates (D1, D2, SY1, AC1, AC2b, UX) are not yet run; M13 review fixes await
  final verification.
- M14 daemon-side `org.gorca.Control1` slices S-1..S-5, S-7 and S-8 are pending, so
  `gorca-settings` currently runs only against the fake Control1 server; `gorca+ctrl+comma` is
  provisional.
- M16 V4 daemon review e2e and TUI items (`tmux`, `screen`, `vim`, `htop`, `mc`) remain; the 8 h
  terminal and 72 h run soaks are deferred by owner decision.
- ADR-0028 virtual actions still lack virtual button nodes, L3 origin/popup follow, keys
  injection, connector L1 merging, `aria-actions`, `actions.perform`, and the `[vactions]`
  feature gate; no live Telegram run.
- M18/M19 timing is deferred by owner decision; backward compatibility is explicitly not a goal.

### Earlier changes (2026-10-27 to 2026-12-19)

Added

- List and set positions (ADR-0030, slices LP-a and LP-b): a signed-weight set rank on the `WebDoc`
  treap (`list_count` O(1), rank and k-th O(log n + D)), the position resolver in `gorca-present`,
  positions in focus and "where am I", `report.position` and `report.list_item_count` with quick
  toggles, browse-entry item count from the index, and e2e `M8-LP` (11/11). Recorded deviations:
  browse-mode `always` deferred, no pending extent, RL-1 checks the first and last member
  (`docs/reports/2026-10-27-adr-0030-lp-a-b.md`).
- Add-on input policy (ADR-0032, slices IP-1 and IP-2, data only with no WIT bump): manifest version
  3 (`[[input]]`, `[[pass-keys]]`, grant `input-policy`), `NodePolicy` in the mirror node data,
  `PassIndex` compiled with the keymap, active pass-key subtraction, and a `hatch` flag on core
  commands. The add-on keys toggle is `gorca+Shift+F2`; `report.addon_keys` defaults to `cue`; the
  toggle state is keyed by application identity and site host for slice IP-3, which persists a
  per-app/per-site `[[input.profile]]` entry (`docs/reports/2026-10-27-adr-0032-ip1-ip2.md`).
  The hover command and the WIT 0.11 package (`wit/drafts/gorca-ext-0.11/`) are specified, not
  implemented.
- Audio cues through the speech server only (ADR-0033): `SpeechCmd::Cue` and `CueSink`,
  per-connection `CueSupport` (none, in-stream, overlap), speech-dispatcher playing stock
  `SOUND_ICON` icons when they exist, a proposed voicego `SET self SOUND_THEME` extension (cues
  stay silent on voicego until then), and a generated CC0 default theme in `packaging/sounds`.
- Third-party site-scoped plugins (ADR-0031, slices 12a–12c): package digest over manifest,
  component and catalogues (pins v2), a closed package layout read once into memory, manifest v2
  and ASCII-only plugin identity rules, a trust store (`plugin-trust.toml`) written only by
  `gorca plugin trust`, hot reload with inotify, host-side origin generation binding and
  fail-closed opaque foreign frames, and the `gorca plugin install/info/trust` CLI
  (`docs/reports/2026-10-27-m18a-12a.md`, `2026-10-27-m18a-12bc.md`).
- Web browse polish: a clickable flag with quick navigation (`report.clickable`), focus mode inside
  `role=application`, a focusable editable host treated as a text box, fused node names in browse,
  and Enter falling back to a pointer click when an operable node has no AT-SPI action (hardened
  against stale clicks, third-party and secret nodes, and uninspectable windows).
- Telegram Web plugin follow-ups: sender names and mentions as links (including Gecko's leaf
  message title), message action plans specified, and the tab-flapping/Enter fixes.
- Release-profile clippy fix: `debug_check` in `gorca-mirror` and its call sites are now
  `#[cfg(debug_assertions)]` instead of an allow attribute, so release builds carry no debug
  invariant check.
- C1hs lost-probe diagnostics: failed probes are labelled `late` (spoken after the next key) or
  `absent` (no speech), and the shutdown `core stats` line reports `coalesced` caret events folded
  for the focused application (`docs/reports/2026-12-19-rust-engineer-clippy-c1hs.md`).
- B-1 acceptance harness: `B1-L4.announce` has a real producer and is a 500 ms median gate again;
  service-time fidelity measures the median of three alternating rounds with a documented 0.15 ms
  noise floor; `--quick` is confirmed (`docs/reports/2026-12-19-test-engineer-b1-acceptance-fixes.md`).
- Install layout for the alpha: the binary is installed at `/usr/local/bin/gorca`, extensions at
  `/usr/local/lib/gorca/extensions`, the user units run `/usr/local/bin/gorca`, and the Super+Alt+G
  toggle shortcut runs `/usr/local/bin/gorca-toggle`
  (`docs/reports/2026-12-19-linux-platform-engineer-install-cleanup.md`).
- Docs: Phase 2 closed on 2026-12-19 (8 h and 72 h soaks deferred, not blocking 0.1); the roadmap
  version ladder (0.1 alpha to 1.0 GA) and the Phase 3 milestone ledger are in
  `docs/plan/phase-3.md` §1.1 and `docs/reports/2026-12-18-architect-anamnesis-roadmap.md`;
  ADR statuses updated (ADR-0018 and ADR-0026 accepted, ADR-0019 narrowed, slice tables for
  ADR-0031/0032). Backward compatibility is not a goal.

Changed

- The `bench/`, `refs/` and `research/` offload was dropped from the repository tree; `xtask` rules
  are self-contained. Existing benchmark results stay outside the tree.
- ADR-0026: DP-1 idle-state policy is (b), a `/dev/cpu_dma_latency` lease held only while plugins
  are active; SPS is implemented behind `[plugins] scheduler = "sps"` with default `"labels"`.

Fixed

- Chromium flat review `M8-FL`/`M8-FLS` (already fixed on `main` in `eb6edfbf`): text extents in
  screen coordinates, repeated static leaves skipped, container names on the first child row,
  validated paging. Verified 11/11 and 3/3 on current `main`.
- Firefox `M8-FLS` test setup: the Ctrl+Home step scrolled the page back to the top after the
  browse cursor started following; the setup now moves the cursor to the end (`FLS.end`) before the
  model is built (test-only change; `docs/reports/2026-12-19-web-chromium-flat-review-fix.md`).
- A mode word is no longer repeated for the same mode (Browse -> Loading -> Browse is not a
  change; re-announced only after 2 s away); a Gecko document runs one focus-miss repair after a
  600 ms settle.
- C1hs flake root cause: under CPU starvation, a character can be spoken after the next key (counted
  lost by the harness window) or folded by the per-app caret coalescer before the reader sees it;
  no lost-key race and no product change to the caret or speech state machine.
- `install-dev.sh` and the development units warn and point at the installed binary; the toggle
  script is also installed outside the repository as `/usr/local/bin/gorca-toggle`.

Known issues

- Chromium focus latency FC1 is about 7.2 ms (inside the 15 ms gate, about 12x Firefox); watch.
- C1hs loss is load-dependent under CPU starvation (8 lost of 1200 across 10 repeats at load up to
  21.7, 0 at baseline); the gate was not relaxed.
- Firefox `M8-FL` produced one chrome-only repeat under host load 18; 3/3 passed at load 5–11.
- The speech-dispatcher cue path can queue a long default icon before speech (review fixes
  S-1..S-3); voicego cues are silent until `SOUND_THEME` exists.
- `cargo test --workspace` fails one expired-deviation test in `gorca-present`
  (`deviations::tests::no_row_of_the_checked_in_list_is_expired`, 59 expired rows on 2026-12-18).
- `cargo xtask legacy` reports rule 12 cut-over reports missing while `bench/results/cutover/` is
  absent from the tree; the offload removal is pending the self-contained rule work.

### Older changes (2026-10-24 to 2026-10-26)

Added

- One semantic model and one presentation pipeline (ADR-0022). Every surface now reads only the
  fused model and speaks through the shared presentation record `PresIr` (version 1): focus and
  change, browse mode, quick navigation and say-all, review and object navigation, where-am-I,
  window titles and notifications, extension words and "explain". Each surface was cut over
  behind a replay gate (`cargo xtask cutover <surface>`: every corpus family, English and
  Russian, zero unclassified differences, byte-identical reruns and shuffled arrival order) and
  its old path was then deleted. The last commit before each deletion is tagged
  `legacy/<surface>-last` (focus, browse, window, whereami, review, ext, carrier, model).
- No-legacy rule (`cargo xtask legacy`, rule 12): the allowlist file is gone, and any use of a
  banned legacy API (`Role`, `StateSet`, raw attribute maps) in ported code fails the build. The
  node snapshot fields are private and the mirror node holds the fused entry only.
- Secrets: a secret mark on a node is sticky, one shared question decides what is secret for
  every speak and log sink, and browse-mode text reading is secret-aware. A review path that
  spoke the contents of a toolkit password entry whose fused role was a text box was found by a
  security scan and fixed. Rule 14 bans hand-written password checks.
- WebAssembly plugin system (ADR-0026), experimental and off by default (`[plugins] enabled`):
  wasmtime Component Model runtime, trust tiers, default-deny capabilities, system scopes that
  third parties cannot reach, fuel and wall-clock budgets with strikes, a MAC-verified `.cwasm`
  cache in a 0700 directory, and each plugin as its own actor with a bounded wait on the key
  path. Third-party plugins are not loaded in the product yet.
- Statistical plugin scheduler (SPS) behind `[plugins] scheduler = "labels" | "sps"`. The default
  stays `"labels"` because SPS did not meet its acceptance gate on every measure
  (`docs/reports/m18a-3-sps.md`).
- Hybrid-CPU placement of plugin workers (`[plugins] placement = "auto" | "off"`, effective with
  `scheduler = "sps"`) and an optional `/dev/cpu_dma_latency` idle-state lease
  (`[plugins] idle_lease = "auto" | "off"`) with a shipped udev rule,
  `packaging/udev/70-gorca-cpu-dma-latency.rules`, that you install yourself. See
  `docs/reports/m18a-5-placement.md` for the measurements and the cases where the goal was not
  met.
- First-party `telegram-web` plugin for Telegram Web A and K in Firefox and Chromium (early and
  experimental): chat-list rows are named "name, unread count, last message, time" without the
  avatar's initials. In an open Web A chat the messages are a list of list items, your own
  messages are described as "Your message", the chat title is a level-1 heading, date separators
  are level-2 headings, and the open chat has regions named Messages and Message input (the chat list is only named, not restructured) (all in
  English and Russian). To use it set `[plugins] enabled = true`, run the identity helper and
  install the package root-owned under `/usr/lib/gorca/addons/gorca.telegram-web` with every
  directory, including `i18n/`, readable by your user.
- Planned, recorded as design decisions (no code yet): ADR-0028 (accepted), virtual actions, which
  make mouse-only affordances reachable from the keyboard through one actions menu opened with
  gorca+Shift+A; and ADR-0029 (proposed), synthetic nodes, which let a plugin declare virtual
  regions such as a chat header. ADR-0022 (one semantic model and presentation pipeline) is
  marked Accepted.
- Application identity helper: `gorca-identity.service` (`gorca --identity-helper`) verifies
  application identity outside any user namespace, so `gorca.service` keeps its full sandbox
  (`ProtectSystem`, `PrivateTmp`, `ProtectKernel*`). It uses a tagged, pipelined protocol with a
  cache, deadlines and retry; 200 applications were verified in about 25 ms in the report's
  measurement (`docs/reports/2026-10-26-linux-platform-identity-helper.md`). Without the helper
  applications are unverified and only non-URL first-party plugins apply.
- Extension interface `gorca:ext` 0.4.0: extensions read the fused entry (`role-code`, `flags`,
  `policy-view`, and a `read-group` accessor). Secret nodes withhold every text group. The
  interface is frozen until extensions and plugins share one ABI.
- Generic fixes from the Telegram Web study: re-anchoring the browse cursor after a removed pane,
  the page following the browse cursor so virtual lists load, a content-named scroll container,
  and an inferred label for nameless web fields (a port of Orca's label inference) stored as a
  low-trust fact.

Changed

- `install-dev.sh` installs both units; with `GORCA_BIN` both run the same binary.
- Web menu popups: the extra focus Gecko fires on a `role=menu` popup is folded into the item,
  which is now spoken with the menu name and role (Chromium too).

Fixed

- Doubled typing echo: Mutter 48.7 delivers keys routed through the input method twice about 1 ms
  apart; the input lane drops an identical event within 8 ms. Synthetic input faster than 8 ms
  would lose events.
- A plugin job that was too large faulted (Watchdog or Malformed) on live Telegram pages;
  background jobs are now sized from measured cost, retried smaller, and facts are owned by their
  target.
- `info.window_title` climbs to the window by fetching parents when the mirror lacks the
  ancestry.
- The input lane no longer spins on the real-time keyboard thread while a gorca modifier is held
  for more than 1.5 s: the stale-key deadline was left in the past, so the session loop never
  slept, and the kernel's real-time CPU limit (SIGXCPU) demoted the lane for the rest of the run.
  See `docs/reports/input-lane-sigxcpu.md`; the lane is still not promoted again after a
  demotion.
- Telegram Web plugin on a live session: gorca warns when plugins run inside a private user
  namespace, where application identity cannot be verified; an unreadable plugin message
  catalogue now produces a warning instead of silently dropping the chat names; and a fact on a
  node a plugin only read is admitted once (`docs/reports/telegram-web-live-diagnosis.md`).

Known issues

- Object navigation `next` at the end of a GTK4 list, and `next` or `previous` from a Firefox
  check box, can say "not responding" instead of "no next" (present before the cut-over).
- Shell flat review reads the actor "layout" as unavailable.
- The `term_parity` test can fail under load when the first Terminal call of the VTE native hook
  exceeds its limit.
- Plugin latency gates were measured on a loaded, `powersave` host and are not yet confirmed on a
  quiet one; the SPS and idle-lease goals are met on the median in some cases and not in others.

### Older changes (2026-10-19 to 2026-10-23)

Added

- Mouse emulation through the `gorca-helper` GNOME Shell extension (opt-in: the `pointer`
  capability in the helper allow-list). See [the mouse guide](docs/user-guide/mouse.md).
  - NVDA-style keypad keys on the desktop presets (Num Lock off) and gorca chords on the laptop
    presets: left and right click at the pointer, drag lock for each button with automatic release
    after 120 seconds, move the pointer to the review position, move the review cursor to the
    pointer, and say the pointer position.
  - Item clicks (`mouse.left_click_item`, `mouse.right_click_item`, unbound by default) that use the
    application's own action first and the pointer second.
  - Safe clicks at monitor scales 1, 1.25 and 2 in GTK 3, GTK 4, XWayland, Firefox, Chromium and
    Electron: visibility, hit-test and occlusion checks, and a deadline and expiry on every call.
- Configuration profiles: per-application settings that are created by edits, a rule that
  profiles override only keys of the global settings, and chords to save, save to global, cycle,
  switch off, choose the edit target and announce. See [the profiles guide](docs/user-guide/profiles.md).
- Web-app modes: browse mode works in Chrome, Chromium and Electron applications, and
  gorca+Space (gorca+A in the Orca presets) is a sticky focus mode there, so arrow keys go to the
  application. A built-in row turns browse mode off for the Visual Studio Code family.

Fixed

- Firefox: gorca+Space after a window is activated no longer says "not in a web page".
- Firefox: Enter clicks only the item that was announced; if the item changed, the first Enter
  announces it and the next one clicks.
- Firefox: Ctrl+C copies the page selection when a text field holds the focus.
- Chromium and Electron editors (Signal-style composers): Backspace and Delete runs are heard, and
  typing is echoed once.
- Mutter 48.7 crash mitigation: gorca can no longer trigger the `rebuild_all_grabbed_modifiers`
  crash when the keyboard monitor connection is slow (see the earlier entry below).

Known issues

- Firefox sometimes drops the first click after start-up (an item click succeeded on the first
  try in 9 of 12 measured runs); the second click works.
- Chromium and Electron: the application hit test is skipped for item clicks.
- `browse.mode_default` is saved but not yet applied when a document first gets focus, and there
  is no built-in Signal row yet.

### Added

Phase 1 (foundation)

- Cargo workspace with enforced dependency rules between crates (`cargo xtask deps`), and a
  headless test harness: a private session bus, a real AT-SPI bus and fake AT-SPI applications.
- AT-SPI2 connector, with a raw-socket event drain and a lock-free ingress ring that coalesces and
  bounds events per application. It was chosen in a bake-off against two other designs.
- Focus reader: name, role and state speech, keyboard echo, per-application quotas, protection of
  the focused application, and a request deadline on every call.
- Speech clients for voicego (native protocol) and speech-dispatcher (SSIP), with automatic
  fallback from voicego to speech-dispatcher.
- Daemon with a development service unit and a Super+Alt+G toggle script, and a GNOME Shell
  helper extension.
- End-to-end latency harness; measured gorca-side p99 of 2.0 ms for focus to speech, 0.9 ms for
  cancelling stale speech and 3.1 ms under a 50k events/s storm, with no lost events.

Phase 2 (daily-driver reader)

- Command layer: gorca modifier (Insert or Caps Lock), keymap as data with NVDA-style and
  Orca-style presets in desktop and laptop layouts, "where am I", window title, repeat last
  speech, speech rate, volume, pause and mute controls, learn mode, TOML settings with hot reload
  (`gorca config check`, `config defaults`, `config print-default`).
- Mirror: per-application object cache with invalidation and focus-window prefetch.
- Unified editing model: one shared caret and word presenter with per-toolkit quirk rows for
  GTK3/GTK4 entries and text views, gedit, GNOME Text Editor, Firefox and Chromium editables and
  the terminal; a late terminal caret event is spoken as one utterance. Known issue: Backspace
  over a selection in a web contenteditable does not speak the removed text.
- Native text: caret, word, line and character echo, typing echo, selection, say-all; Firefox
  text fields and rich editables.
- Review: object navigation and flat review, with a numpad layout and a laptop layout.
- GNOME Shell and desktop: window activation and dialog speech, notifications, on-screen display,
  Alt+Tab switcher, lock-key announcements, battery and date and time commands, per-application
  sleep mode, speech history.
- GNOME Terminal (VTE): screen-change reading after a settle period, typing, erase and history
  recall echo, review, and password prompts that stay silent.
- Firefox: browse mode for web documents (virtual cursor, quick navigation by element type,
  tables, lists, landmarks, live regions, forms, browse and focus mode switching, say-all) and
  ARIA names, roles, states and descriptions modelled on NVDA.
- Extension host on wasmtime with a WIT interface (`gorca-ext-api`), per-extension and
  per-application stores, CPU, memory and call-size limits, and a native fallback. The GNOME
  Shell policy and the terminal policy ship as WASM components.
- Speech: language, output module and voice settings; punctuation levels and per-language symbol
  tables (English, Russian); combinable capital-letter indication (pitch, word, sound).
- Chromium and Chrome support (M9): the same browse mode and quick navigation as Firefox, per-engine
  quirk rows, accessibility tree woken by gorca itself, off-screen frames woken on scroll.
- Message catalogue (`gorca-i18n`, M12a): every spoken string localised, English and Russian.
- Firefox tab and address bar announcements; Firefox focus names and flat review follow the
  accessible name.
- Web semantics: icon-only buttons reachable in browse mode, mixed (half-checked) checkboxes.
- Browse-mode selection model: the page selection is mirrored so that Ctrl+C copies it.
- Chromium and Chrome flat review (text extents in screen coordinates, repeated static leaves
  skipped, container names on their first child row).
- Editing polish: the key that leaves review is echoed in terminals and fields; clipboard and
  undo confirmations are spoken only when the application confirms them; boundary indication is
  combinable (off, cue, say) like capital-letter indication; word-granularity levels; extension
  interface `gorca:ext@0.3.0`.
- Terminal focus-protection watch: while a terminal is unprotected its focus is re-confirmed,
  and a stale reply fails over instead of being trusted.
- Acceptance harness fixes (resume across commits, Chromium and Firefox rigs).
- Resource-usage measurements (`docs/reports/resource-usage.md`) and an add-on platform design
  (ADR-0019, proposed); ADR-0021 (copy) and ADR-0022 (semantic model) are planned.
- `CONTRIBUTING.md` (DCO), `LICENSE-EXCEPTION` and licence files.
- Runtime topology with real-time scheduling through rtkit and core pinning, selected
  automatically (`--topology`), chosen in a bake-off.
- Model-based state tests for the reader's modes, and an acceptance gate runner (since moved out of
  the repository tree with the dropped offload).

### Changed

- Extension policies for GNOME Shell and the terminal moved from the core into extensions behind
  the `gorca-ext-api` interface; the core no longer imports them.
- The mirror fill policy defaults to prefetching the focus window (measured in a bake-off).
- Key names are echoed only with `echo.command_keys`; before, they were spoken whenever typed
  characters were on.
- Keyboard grabs cover the keysyms of every configured input source, so shortcuts work with
  several layouts.
- The repository is licensed GPL-3.0-or-later; the extension SDK is MIT OR Apache-2.0. The symbol
  table headers now state their NVDA origin.

### Fixed

- Caps Lock no longer breaks single-letter browse navigation: the quick-navigation grabs also
  cover the opposite-case keysym of every letter, including Cyrillic.
- Insert, KP_Insert and Caps Lock now behave as one gorca modifier, so the same chord runs the
  same command with any of them under every lock state. The double tap passes the modifier key
  itself, and keypad zero types `0` only with Num Lock on.
- Key and typed-text diagnostics are redacted: logs no longer contain typed characters or keypad
  digits.
- Protection against a GNOME Shell (Mutter 48.7) crash that a reader reconnect could trigger:
  `SetKeyGrabs` is sent first on every new keyboard-monitor connection, a slow reply is retried
  on the same connection instead of counting as lost, reconnects wait for the old connection to
  close, and grabs change only when needed. Details in `docs/reports/shell-segfault-20261019.md`.
- The terminal no longer goes silent after Alt+Tab.
- Firefox single-page applications: Enter no longer activates a stale or wrong node after the
  page re-renders. If the item under the browse cursor was replaced or relabelled (other than a
  toggle whose pressed, checked or expanded state flipped), the first Enter announces it instead
  of activating it; the next Enter activates. A click is retried only when the target is
  unambiguous. gorca+T falls back to the last known window title.
- voicego stability (stop and speak race, panic containment, sink reopen and fast-fail open),
  fixed upstream in the separate voicego project.
- Alt+Tab and Ctrl+Alt+Tab no longer say "unknown" when the Shell floods events; nameless
  buttons are named from their label relation.
- A terminal whose tracking stayed degraded is tracked again at the next key.
- Ctrl+C not copying the page selection in browse mode.
- Terminal flat review jumping to the line start while output streams: the cursor now follows its
  line by content.
- Stale terminal screen in flat review; terminal output not spoken until the first key after a
  focus change; terminal tracking that stayed degraded after the policy slot was busy; lost
  baseline read in the terminal extension.
- Typed keys spoken as key names after flat review; review now ends when a key goes to the
  application.
- Mutter 48.7 stuck modifier after a grab change; ambiguous double-tap chords are no longer
  executed.
- Several load-dependent test flakes (fixture pacing, wall-clock bounds in unit tests, a busy
  loop on a vanished session bus).

[Unreleased]: https://github.com/Ravino/gorca/commits/main
[0.11.0]: https://github.com/Ravino/gorca/releases/tag/v0.11.0
[0.10.1]: https://github.com/Ravino/gorca/releases/tag/v0.10.1
[0.10.0]: https://github.com/Ravino/gorca/releases/tag/v0.10.0
[0.9.1]: https://github.com/Ravino/gorca/releases/tag/v0.9.1
[0.9.0]: https://github.com/Ravino/gorca/releases/tag/v0.9.0
[0.8.1]: https://github.com/Ravino/gorca/releases/tag/v0.8.1
[0.8.0]: https://github.com/Ravino/gorca/releases/tag/v0.8.0
[0.7.0]: https://github.com/Ravino/gorca/releases/tag/v0.7.0
[0.6.0]: https://github.com/Ravino/gorca/releases/tag/v0.6.0
[0.5.1]: https://github.com/Ravino/gorca/releases/tag/v0.5.1
[0.5.0]: https://github.com/Ravino/gorca/releases/tag/v0.5.0
[0.4.2]: https://github.com/Ravino/gorca/releases/tag/v0.4.2
[0.4.1]: https://github.com/Ravino/gorca/releases/tag/v0.4.1
[0.4.0]: https://github.com/Ravino/gorca/releases/tag/v0.4.0
[0.3.2]: https://github.com/Ravino/gorca/releases/tag/v0.3.2
[0.3.1]: https://github.com/Ravino/gorca/releases/tag/v0.3.1
[0.3.0]: https://github.com/Ravino/gorca/releases/tag/v0.3.0
[0.2.0]: https://github.com/Ravino/gorca/releases/tag/v0.2.0
[0.1.1]: https://github.com/Ravino/gorca/releases/tag/v0.1.1
[0.1.0]: https://github.com/Ravino/gorca/releases/tag/v0.1.0
