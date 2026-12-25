# gorca status and roadmap

As of 2026-12-25, the latest public release is **0.11.0**, an early-alpha feature release: it
adds the opt-in W-2 Web Bridge wired end to end through the source-neutral `Activate` ladder
(first-party `gorca-web` extension, static-musl `gorca-webbridge` native host and daemon bridge
actor, required first-party T2 `web-events` grant, up to eight concurrent extension connections,
explicit mode-0600 `gorca webbridge install|uninstall|status` manifests), schema 14
`[webbridge] enabled = false` (restart-scoped, forced off in safe/shadow mode, stamp-only 13→14
migration), WIT 0.12 / manifest 4 with `activate` and the virtual checkable control
(`show = checkbox`, ADR-0028 r5 / ADR-0029 r2 / ADR-0040 r2; Telegram Web selection checkbox
"Select message"/«Выделить сообщение» mirroring the real `.Message` row state and verifying
activation within 300 ms), terminal/desktop representation fixes (`browse.map` allowed and bound
in focus, native/desktop/terminal map fallback wording, X-7 terminal privacy boundary), and the
optional `gorca-webbridge` Debian package (six binary packages, portable host/extension assets and
explicit installer guidance). The reviewer re-check accepted the work: all four must-fix findings
fixed (web-events grant, activation routing, concurrent connections, non-web privacy), no
blocker. Residuals: the W-2a browser-emulator E2E (16/16 emulator, 17/17 edge checks) was rerun
green in the private sandbox on the final tree (protocol 21/21; no gorca daemon → Rust bridge →
emulator E2E yet); live browser verification with owner profiles, signed/policy extension
distribution and the general origin UX are pending (shipped
manifests list only `https://web.telegram.org/*`); `gorca doctor webbridge` and Q-7 signing remain
follow-ups; explicit `children`/`focus-or-window`/`any` verification speaks "No effect" through
the shared unverified path although ADR-0040 §2.6 intended report-only timeouts; the non-web
privacy allowance keys on absent web `tag` facts; a wrong-connection reply drops the pending entry
before filtering by connection (low risk). The previous **0.10.1** was a test-only fix-forward
patch over the immutable **0.10.0** quick-win batch (and immutable `v0.9.0`–`v0.9.3` releases): it
fixes the X-6 privacy-epoch unit-test timing assertion that failed the `v0.10.0` tag and main CI
core shards normal+CPU-disabled, and re-verifies the secret-only `whereami` golden in English and
Russian (`info_golden_tests` 4/4); it changes no runtime, schema, default, CLI, package layout or
asset set. **0.10.0** (early alpha, "works out of the box everywhere") added:

- universal representation coverage and a stale-while-rebuild field cache for native apps,
  terminal and desktop scopes (not only web documents), with one coalesced background rebuild and
  immediate drops on privacy/secret marks;
- schema 13 defaults-on for the implemented preview layers, plugins, virtual actions and
  synthetic structures; every one keeps a per-key `false` kill-switch, safe mode forces
  experimental flags off, `experimental.learned_weights` stays off (no qualified pack bundled),
  and all four presets bind quick-access chords (`docs/config-reference.md`);
- the remaining NVDA M7 quick-navigation and info commands (heading levels 7–9, slider, grouping,
  tab, figure, menu item, toggle button, progress bar, math, live region/last live region,
  same/different style, reference; `info.focus_shortcut`, `info.link_destination`,
  `info.details`, `browse.refresh`, `browse.live_regions_toggle`, `gorca.quit` with a 5 s
  confirmation window): command table 356, **355 implemented / 1 planned** (`debug.explain_last`,
  implemented in dev builds only);
- Telegram Web plugin selection/checkbox/menu/link fixes and a tightened decorative-control hide
  rule (pin `7f5de7e5…`);
- W-1 quick items: plugin `Check` state, browse `ListItem` selection speech, `ActionClass`
  priority and Click activation fallback; W-0 real-event and Gecko geometry measurements; and
  ADR-0040 (generic web activation event capability) as Proposed with the W-2/W-3 roadmap.

The previous **0.9.3** patch (2026-12-24) was a fix-forward release over the immutable `v0.9.2`,
`v0.9.1` and `v0.9.0` tags/releases/assets (AccessKit acceptance-metric wait, dash-shell apt
staging step, `gorca-fact-api` slice-time flake); 0.9.0 was the release candidate (0.9a–0.9c
adaptive previews, 0.9d0 fixes, 0.9d1 Debian packages and apt tooling, 0.9d2 takeover and
read-only Orca import, 0.9d3 onboarding/tutorial/help/doctor, 0.9d5 study protocol). Block 0.7.0
(model-free content backend preview, ADR-0037) and Block 0.8.0 (layered contracts, compute-layer
completion, local experience heuristics, content map, own weights pack, schema 12; ADR-0038 and
ADR-0039) are described below. Final RC evidence for 0.9.0 run `rc-gates-20261224T152230Z-reUT6s`
is **PARTIAL**: 18 gates, 13 PASS / 5 PARTIAL (LC-G4, LC-G7, LC-G8, LC-G9, STUDY-PROTOCOL) /
0 FAIL; unmeasured suggestion-query p99 and checkpoint reader-stall, local-only v2 pack (not
bundled; attention identity `W`/zero `a`), no SIGSTOP/kill injection, no learned-v2 per-result
explain, and the study protocol is a draft are disclosed. 0.9d4 is backlog and no soak/audit claim
is made; `LICENSE-EXCEPTION` remains DRAFT. See
[`docs/plan/checklists/0.9.0.md`](plan/checklists/0.9.0.md) and
[`docs/plan/study-protocol.md`](plan/study-protocol.md). 0.8.1 added the real-app corpus pipeline
and a local-only opt-in candidate pack (`gorca-own-weights-real-v1`, not bundled). The latest
public release, `v0.11.0`, is available from
[GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.11.0) as a portable static Linux
x86_64 bundle (daemon, host-glibc braille helper sidecar, Web Bridge host and extension assets,
extensions, first-party plugin packages, cue sounds, settings app, Shell helper and installer),
together with the six Debian packages (including `gorca-webbridge`), source package, `.buildinfo`
and unsigned apt staging. `v0.10.1`, `v0.10.0` and `v0.9.0`–`v0.9.3` assets remain published and
unchanged. The apt repository is not live yet: signed publication awaits the
owner key ceremony. 0.8.1 packages are not published.

This page is the user-facing feature board: what works today, what is known to be rough, and how
the remaining work is grouped into release blocks. Detailed engineering records live in
`docs/plan/phase-3.md` (§1.1 ledger) and `CHANGELOG.md`; decisions are in `docs/decisions.md`.

## How to try it

- New to gorca? Read [Getting started](user-guide/getting-started.md) (first-run onboarding,
  opening gorca, takeover, Orca import, key-map basics, braille helper) and the
  [command reference](user-guide/commands.md).
- Install and verify: follow [`docs/user-guide/install.md`](user-guide/install.md). The portable
  0.11.0 distribution is a plain binary at `/usr/local/bin/gorca`; the installer also installs
  the host-glibc braille helper at `/usr/local/libexec/gorca/gorca-braille-helper`, the Web
  Bridge host and extension assets under `/usr/local/libexec/gorca/gorca-webbridge` and
  `/usr/local/share/gorca/webbridge` (load the extension explicitly and run `gorca webbridge
  install`), and verifies the pinned first-party plugin packages under `/usr/lib/gorca/addons`.
  Download `gorca-0.11.0-linux-x86_64.tar.gz` and its `.sha256` from
  [GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.11.0), verify the checksum,
  extract it and run `./install.sh --system` (preview with `--dry-run`, check with `--verify`);
  from a source checkout, `make release` then `tools/install-dev.sh --system` does the same. The
  0.11.0 release also attaches the six `.deb` packages and unsigned apt staging; the signed apt
  repository is not live until the owner key ceremony and `apt-repo` publication, so install
  `.deb`s from the release assets or wait for the signed repository.
- Braille is optional. It needs a running BrlAPI server with a display (usually `brltty`) and the
  system libraries `libbrlapi0.8` (or `brltty`), `liblouis20` and `liblouis-data`; the bundle and
  installer ship the host-glibc helper sidecar, which `dlopen`s those libraries at runtime. If
  the helper or either library is missing, braille reports Unavailable and everything else keeps
  working. See [`docs/user-guide/braille.md`](user-guide/braille.md).
- Start and stop with **Super+Alt+G** (`gorca-toggle`). gorca does not start at login and never
  starts or stops Orca; turn Orca off yourself before switching.
- After upgrading across an extension interface change, rebuild and reinstall the WASM extensions
  (`make release` or `cargo xtask build-ext`, then `tools/install-dev.sh --system`); otherwise the
  GNOME Shell and terminal policies stay unloaded.
- The GNOME Shell helper extension is scanned only at GNOME Shell startup: log out and back in
  once, then enable `gorca-helper@gorca`. Its allow-list is opt-in — write
  `~/.config/gorca/shell-helper.json` (or the root-owned `/etc/gorca/shell-helper.json`) with the
  capabilities you want (`capture`, `pointer`, `activate`, `clipboard`) and the app id
  `org.gorca.Settings.desktop`. The installer prints the exact rule for your installation. Without
  the helper, screen access, mouse emulation, settings activation and virtual clipboard are
  unavailable.
- Plugins are on by default from schema 13: a fresh profile loads the installed pinned
  first-party packages; third-party packages still need an explicit trust record. Set
  `[plugins] enabled = false` (or `[vactions] enabled = false` / `[report] synthetic_structure =
  false`) and restart gorca to turn them off or off individually; the install guide covers them
  and the optional identity helper.

## What works today

### Reading and navigation

- **Focus, windows and text:** focus and window reading; caret, word and line echo; typing echo;
  selection and say-all in native text fields, browser editables and the terminal; one unified
  caret and word presenter across GTK3, GTK4, gedit, GNOME Text Editor, Firefox, Chromium and the
  terminal. Known issue: Backspace over a selection in a web contenteditable does not speak the
  removed text.
- **GNOME Shell and desktop:** window, dialog and notification speech, Alt+Tab, on-screen display,
  lock keys, battery and clock.
- **GNOME Terminal:** screen change reading, typing and history recall echo, password prompts
  kept silent; tested with bash, zsh and fish including wide characters (CJK, emoji, combining,
  right-to-left). Terminal review follows its line by content while output streams; X-11
  lookback carries across screen updates and copy/find fail closed, and the Block 0.2.0 fixes
  bring private-session R4 Shell 22/22 and VTE 21/21.
- **Firefox and Chromium:** browse mode with structural quick navigation, tables, live regions,
  forms, focus-mode switching and ARIA names, roles, states and descriptions; Firefox also
  announces the tab strip and address bar. Chromium uses the same web engine with per-engine
  behavior.
- **Review and object navigation everywhere:** object, document and screen review kinds; lazy
  document review and object navigation over web pages; text line review; desktop root; "where am
  I"; review copy marks.
- **Find, elements list and copy:** find over the page/document (case-folded, `ё`→`е`, wrap,
  F3/Shift+F3, history) and over review content; elements list over the page; virtual selection and
  copy through a bounded clipboard queue (needs the helper `clipboard` capability); clipboard
  reads are treated as sensitive.
- **NVDA M7 quick navigation and info (all 38 planned M7 commands, 0.10.0):** heading levels 7–9,
  slider, grouping, tab, figure, menu item, toggle button, progress bar, math, live region, last
  live region, same/different style and reference quick navigation; `info.focus_shortcut`,
  `info.link_destination`, `info.details`, `browse.refresh`, `browse.live_regions_toggle` and
  `gorca.quit` (5 s confirmation window). The command table is 356 commands: 355 implemented and
  1 planned in release builds (`debug.explain_last` is implemented in dev builds only). Secret
  nodes withhold name, state, description, value, link destination, shortcut, position and
  details. Residual: source-side `aria-details` target text mapping is not resolved yet, so a
  node with details but no resolved target answers "details unavailable".

### Braille

- **Braille output and navigation (Block 3, [ADR-0009](adr/0009-braille.md)):** braille for
  focus, windows, changes, the caret line, review and browse lines, the chooser, prompts,
  "where am I" and notices, from the same presentation as speech and translated client-side with
  liblouis (Russian and English literary, computer and opt-in contracted tables). Cursor and
  selection indicators, logical width, mode/flag status cells, panning (`brl+` display-key
  chords and per-driver keymap layers) and routing keys for focus, review and browse are in;
  seven `braille.*` commands, schema 8 `[braille]` settings and `report.braille`, English/Russian
  abbreviations. Secret content fails closed to a hidden marker with no routes. Braille never
  blocks or changes speech. The host-glibc `gorca-braille-helper` sidecar isolates BrlAPI and
  liblouis from the static daemon; the optional runtime packages are `libbrlapi0.8` (or
  `brltty`), `liblouis20` and `liblouis-data`. Validated on a virtual BrlAPI display (`brltty`
  `vr` driver, harness 14/14; final B1 focus p99 3.83 ms and caret 4.08 ms against the 5 ms
  target, B2 gorca-side 0.733 ms, B3 L1 Δp99 −0.280 ms, reconnect ≤ 1.025 s).

### Accessibility sources

- **AT-SPI and AccessKit side by side (Block 4, [ADR-0014](adr/0014-second-connector-accesskit.md)):**
  AT-SPI remains the default source and stays on. An optional AccessKit-tree connector
  (`[sources] accesskit = true`, off by default, no socket/task/thread when disabled) accepts a
  test/developer producer over a same-uid local socket with contract v1 and runs beside AT-SPI;
  both connectors can report the same application, and the core keeps a single application actor
  per verified `(pid, start)` process identity, picking the owner by `sources.prefer` (`"atspi"`
  default, restart) with deterministic preemption and preferred-only ownership for unverified
  processes. `explain` names the connector (`accesskit`). Privacy fails closed: secret roles,
  modal password subtrees and sensitive apps are masked, live-region announcements of secret
  lines are withheld and web-engine claims are refused (browsers stay on AT-SPI). See
  [`docs/user-guide/sources.md`](user-guide/sources.md). No live Newton transport, no node-level
  fusion and no source report keys yet.

### Speech and language

- **Speech servers:** speech-dispatcher over SSIP as the compatibility backend and voicego as the
  faster optional backend, with automatic fallback. Mixed-language text (Russian/English runs) is
  spoken in full with per-segment voice switching.
- **Pronunciation and symbols:** layered pronunciation dictionaries (shipped, user, per-voice,
  per-profile, per-extension, session) with `gorca dict` and live reload; layered symbol tables
  for English and Russian; punctuation levels; capital letters by pitch, word and/or sound.
- **Audio cues:** mode, error, lock-key, capital, indent and progress cues through
  speech-dispatcher. voicego cues stay silent until voicego adds the proposed cue extension.
- **Localisation:** spoken strings come from English and Russian catalogues, extensions included.

### Lists, prompts and settings

- **In-reader lists and prompts:** command list, speech history, find history, notification
  history and elements list; a type-to-filter list with pages and categories; a single-line
  prompt. They close safely on Escape, inactivity or a stall.
- **Notifications:** GNOME Shell notifications are recorded in a bounded in-memory history; Enter
  moves to the application and dismisses the record, Shift+Enter copies.
- **Settings app and live control:** `gorca-settings` (GTK4/libadwaita, 19 pages, English and
  Russian) edits the running daemon; `gorca ctl` gives the same control from a terminal. Common
  tasks (speech, echo, verbosity, keyboard, profiles, dictionaries, symbols, sounds, extensions,
  diagnostics) no longer need a TOML editor. Known limits: the settings app still has open review
  items, and raising it over another window needs the helper `activate` capability.
- **Profiles:** per-application and per-site (host and path) settings with chords to save, cycle
  and announce them.

### Safety and privacy

- **Sensitive applications:** a user-editable denylist (`[security] sensitive_apps`, shipped with
  password managers, pinentry, ssh-askpass and polkit agents) keeps their text out of speech,
  find, copy, logs, speech history and clipboard reads.
- **Modal secrets:** a modal dialog that contains a password node is marked secret as a subtree,
  including GNOME Shell lock and polkit dialogs.
- **Private browser windows:** Firefox and Chromium private/incognito windows are detected from
  the browser window frame and their chrome and document content are marked secret, so speech,
  find, copy, elements, logs and plugins mask or omit it.

### Extensions, plugins and previews

- **Extensions:** a WebAssembly extension host runs the GNOME Shell and terminal policies as
  components built against the extension interface (version 0.5.0).
- **Plugins (on by default from schema 13):** a WebAssembly Component Model plugin host with
  trust tiers, default-deny capabilities, budgets, strikes and a scheduler. The first first-party
  plugin, **Telegram Web**, names chat rows, structures an open chat in Firefox and Chromium,
  exposes the message menu as a non-primary virtual button after the message content, marks
  replies/quotes as blockquotes with a jump action, names the selection toolbar and menus,
  offers a selection-toggle action and live count status in selection mode,
  exposes selection state and the chat profile region, labels unnamed transcribe buttons and
  fixes virtual-action target joining and Gecko text-extents fallback. Since 0.10.0 the plugin
  also names links from their subtree text, targets the message row host for the message-menu
  virtual button, hides decorative `.message-select-control` nodes while keeping real interactive
  controls, labels empty-named native check/button controls, and hides an unused selection toolbar
  through the existence patch (pin `7f5de7e5…`). In 0.11.0, selection
  mode also offers a virtual **Select message** checkbox (WIT 0.12 / manifest 4) mirroring the
  `.Message` row's `Select` state and activating the real row click. Third-party site-scoped and
  application-scoped plugins can be installed and trusted from the CLI; the plugin SDK preview
  (`gorca plugin sdk`, `new`, `build`, `docs/guide/writing-a-plugin.md`) builds standalone
  packages, application scopes use the pinned `gorca.system-scopes` data package, schema 7 adds
  `report.addon_*` add-on notices, and a plugin store/signing remain Phase 4. On a fresh profile
  the installed first-party packages load by default; `[plugins] enabled = false` restarts with
  plugins off while the third-party trust rules stay unchanged.
- **0.9.0 preview additions (on by default from schema 13):** GRU experience model
  (`gorca.exp.v2`, replay/validation/rollback), experience map + full `Mode::Map` with `map.*`
  commands and `map.source`, `gorca.weights.v2` format (`learned.v2`/`similarity.v4`; attention
  identity/zero, attention training deferred), deterministic Louvain/structural grouped Related,
  `browse.gist` extractive summaries, advisory plugin hints with provenance and retraction. The
  implemented preview keys default to `true` with per-key `false` kill-switches and safe mode
  forces them off; `experimental.learned_weights` stays off because no qualified weights pack is
  bundled (see [adaptive-layers](user-guide/adaptive-layers.md)).
- **Previews (on by default from schema 13 with `false` kill-switches):** synthetic structure
  (plugin-declared virtual containers and buttons); virtual actions (partial: `gorca+Shift+A` action menu, primary actions, Telegram
  "Message menu" and "Reply", virtual buttons as browse/elements/object-navigation stops, popup
  follow/return with `ActionOrigin` and pointer `at`/`outside` geometry; key injection,
  `aria-actions`, connector menu merging, `actions.perform` and the chooser-based action menu
  remain; W-1 adds plugin `Check` state, browse list-item selection speech and `ActionClass`
  priority with Click activation fallback; 0.11.0 adds the virtual checkable
  control, a third `Checkable` synthetic leaf (`show = checkbox`, WIT 0.12 / manifest 4) that
  mirrors host `Check`/`Select` state read-only and verifies activation within 300 ms); read-only graph seams and `gorca debug graph-export` (CLI preview on a fixture source,
  not yet a live source); fact-source runtime (wired into core/daemon in 0.2.0, with per-writer
  `FactRuntime` scopes, epochs/TTL/revocation/quarantine/release, plugin S4 admission and daemon
  `fact_grant`/safe-mode mapping; no live browser-bus fact source yet).
- **Web Bridge (0.11.0, preview, opt-in; schema 14 [webbridge](user-guide/webbridge.md)):**
  an optional first-party `gorca-web` browser extension plus the `gorca-webbridge` native host
  dispatches fixed audited in-page recipes (`click`, `double_click`, `context_menu`, `toggle`,
  `select`, `expand`) for activation requests AT-SPI cannot satisfy (href-less `@mentions`,
  delegated click handlers, context menus, selection rows, native/custom checkboxes). All
  activation surfaces (browse/elements Enter, review activation, mouse item left/right clicks
  and context menu, plugin `activate` actions and virtual checkables) route through the
  source-neutral `Activate` ladder (engine action → bridge → pointer fallback only after a
  pre-dispatch refusal); the bridge rung requires the first-party T2 `web-events` grant
  (manifest 4) and a ready bridge for the browser/origin, with up to eight concurrent extension
  connections (Firefox and Chromium coexist). Two-key consent: the browser's per-origin host
  permission (shipped manifests currently only `https://web.telegram.org/*`) plus
  `[webbridge] enabled = true` (default `false`, restart, forced off in safe/shadow mode);
  manifests are written only by `gorca webbridge install` and reported by
  `gorca webbridge status`. It never executes scripts, sends page text or mutates the DOM,
  fails closed on secret/private/hidden/covered/ambiguous/ungranted targets (native/non-web
  documents are not privacy-gated; unknown-privacy web documents are refused before the engine
  rung), and verifies with the declared `state`/`children`/`focus-or-window`/`any` kinds
  (default 300 ms state for toggle/select/expand; "No effect" once, no retry, no optimistic
  flip). Released in 0.11.0; the W-2a prototype emulator E2E was rerun green on the final tree
  in the private sandbox (protocol 21/21; no daemon → Rust bridge → emulator E2E yet), and live
  browser verification, signed/policy distribution and the `gorca doctor webbridge` view remain
  follow-ups.
- **Representation preview (released in 0.6.0; on by default from schema 13):** schema 10
  `[experimental]` `representation` unlocks `info.coverage`, the "Scope coverage" chooser and
  `browse.coverage_alternative` across every scope (native apps, terminal and desktop, not only
  web documents); `related` adds the RAM-only content-keyed related index and
  `browse.related`. Since 0.10.0 a compatible Ready field is served across a revision-only live
  mirror bump while one coalesced background rebuild runs (stale-while-rebuild); epoch/revocation
  bumps and X-5/X-6/X-10 secret marks drop entries and close choosers immediately, and an open
  chooser refreshes at most once per stale state. All four presets bind the quick-access preview commands in focus, browse and
  review (`gorca+alt+c` coverage, `gorca+alt+l` coverage chooser, `gorca+alt+a` alternative,
  `gorca+alt+r` related, `gorca+alt+g` gist, `gorca+alt+m` content map in focus, browse and review). The field math is exact integer fixed-point over a text-free graph snapshot,
  with corrected fixed-denominator coverage, heuristic requirement/weight tables and a
  diagnostic-only channel optimisation. Related vectors are deterministic hashed n-grams with
  HMAC-SHA-256 session keys, RAM-only (96 MiB logical store accounting), no persistence, model,
  sidecar or network; sources and secret content fail closed. No automatic announcements or
  channel toggles; setting `experimental.representation = false` (or `related`, etc.) is the
  kill-switch, safe mode forces it off, and changes need a restart. `browse.gist` (extractive gist) is implemented in 0.9.0 and `experimental.map_surface`
  is active from schema 12 (content map; full `Mode::Map` in 0.9.0). Preview gate measured on
  the ru+en fixture corpus: hashed MRR@10 0.9477 and P@5 0.6267 vs lexical 0.8684/0.5533
  (Russian P@5 0.5733 under the 0.55 regression floor and below the 0.60 target, an accepted
  preview risk). `gorca debug field-export` is fixture-only in 0.6.0. See the
  [representation guide](user-guide/representation.md) and the
  [acceptance checklist](plan/checklists/representation.md). ADR-0036 is Accepted (r1.2) with
  as-built notes and accepted conditions in §12; the preview is on by default from schema 13 and
  the blind-user study is still deferred.
- **Content backend preview (released in 0.7.0; on by default from schema 13):** schema 11 adds
  `experimental.semantic_graph` and
  `experimental.semantic_alternative` (Base privacy keys, restart, safe mode off, stamp-only
  10→11 migration, config-check warnings for missing parents). The pure `gorca-content` crate
  implements mask-aware multi-view fusion (`fusion.v1`, D=512), per-space calibrated content
  similarity (`similarity.v2`; R-1 mask-ceiling scaling for the fused space), one-step
  enrichment (`enrich.v1`, `inferred_mask` provenance), weighted-RRF Related v2 (`related.v2`,
  degraded queries, no scores spoken), the separately scored `Uncovered` semantic alternative
  (`semantic_alt.v1`: one-hop `ContentSimilar` or ≤2-hop `StructuralRelated`, distinct wording,
  never `psi` or a typed relation; the semantic-alt job is queued independently of Related
  readiness so the structural fallback works on a cold/failed Related cache), offline IR metrics
  plus loss/label-leak/cross-modal/recovery evaluation, `channels.v1`, full `explain`
  (weights/thresholds/kNN/enrichment/rank traces) and `gorca.content.v1` export with a real
  text-free metrics object (`--include-eval`), symlink-safe `--out` and 0600 enforcement.
  `gorca-features` adds text-free Layout and symbol-preserving Code views (non-empty eligible
  non-editable `Code`/`Math` code text only; Ocr reserved); text and structure keys/goldens,
  `phi`/`psi`, field export and GV fixtures are unchanged. `info.coverage` ×2 appends warm
  content-view counts, `browse.related` upgrades in place, `gorca debug content-export
  --fixture` is fixture-only, and `gorca ctl commands bind` now validates command name and
  context. Model-free, lexical hashed vectors, RAM-only (96 MiB logical store with two-scope
  build reservation + 16 MiB content overlay; `SemanticAltCache` evicts/expires all states and
  exposes `semantic_alt_cache_bytes`/`semantic_alt_cache_entries` gauges; `repr_graph_edges =
  0` runtime by design — lazy kNN; worker supervisor abort/revocation cancels in-flight jobs).
  ADR-0037 is Accepted (r2) with as-built notes in §13; the reviewer re-check cleared all seven
  must-fix findings. Latest complete gate run (`gates-20261223T100330Z-u3BRYc`) is PARTIAL:
  CB-1..CB-6 and CB-8..CB-10 pass on fixtures; CB-7 partial (store cap/partial, flag-off zero,
  runtime index bytes and direct semantic-alt overlay 168 B/1 entry pass; allocation
  profiler/repeated-rebuild soak unmeasured; RSS/VmHWM 48,504 KiB synthetic), CB-6 key→speech
  A/B is the 0.6 v1-background test (Δp99 0.027 ms), CB-8 full GTK daemon partial. See the
  [content backend guide](user-guide/content-backend.md) and
  [checklist](plan/checklists/content-backend.md).
- **Layers, experience, map and weights preview (released in 0.8.0; on by default from schema 13 except `learned_weights`):** schema 12 adds `[experimental]` keys `experience`, `experience_heuristics`,
  `experience_model`, `experience_map` and `learned_weights`, and activates the `map_surface`
  key for the content map (effective only with `representation` and `semantic_graph`). New pure crates `gorca-layer` (typed Fact/Intent/Feedback/Output envelopes,
  L0–L7 DAG, layer descriptors/states/degrade codes, truth separation, augmentation groups),
  `gorca-exp` (deterministic integer `exp.heur.v1` heuristics and `gorca.exp.v1` checkpoint codec)
  and `gorca-map` (deterministic batch SOM with anchored/hysteresis updates). Explicit commands
  `info.suggestions` (baseline or adaptively ordered context navigation commands, Enter runs the
  validated command), `browse.map` (content-map cell chooser with live labels, filter/paging and
  JumpTo, explicit fallback to the elements list), `experience.reset` (scope/all confirmation)
  and `browse.experience_map`; six `report.*` toggles; local text-free events only on
  eligible explicit navigation, integer codes only, excluded secret/private/sensitive/terminal/
  editable contexts, HMAC scope key, `0600`/`0700` state files with atomic write and `.exp.1`
  rollback, reset and fail-closed corrupt/newer checkpoints. Own weights pack `gorca.weights.v1`
  with deterministic Python pipeline (`tools/research/weights/train_weights.py`), repository
  synthetic fixture/provenance pack (944,864 B, sha256 `d3ef28f4…af64a`, `learned.v1`,
  GPL-3.0-or-later, 19 tensors; **not quality-qualified, must not ship or be enabled as a
  production pack**), `similarity.v3`, learned projection/fusion/enrichment/ranking operators,
  daemon startup activation behind flags with closed-form fallback, and `gorca weights verify
  --weights-pack=PATH [--json]` metadata-only CLI. The final Rust weights gate test passes and emits
  `GATE_W1_PACK_NOT_QUALIFIED`; the held-out quality gate is not met:
  `in_sample_met = true`, `held_out_structural_met = true`, `held_out_met = false`,
  `no_enrich_gate_met = false`, `pack_gate_qualified = false`; held-out degraded MRR@10 delta vs
  no-enrichment mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12. `learned_weights` stays off
  by default; production use requires an own corpus and held-out validation with the included
  pipeline. In 0.8.1 the real-app corpus pipeline (`tools/research/weights/collect_corpus.py`,
  `atspi_extract.py`, `corpus_gtk_app.py`, `train_weights_v2.py`; synthetic multilingual
  scenario text rendered by Chromium, Firefox ESR, GTK 4/3, AccessKit and fakeapp; 3,708 nodes,
  5 languages) and its report were added, together with a locally trained candidate pack
  `gorca-own-weights-real-v1` (945,440 B, SHA-256 `e20b5959…ddaa4`, 19 tensors) that met all 14
  strict held-out checks on its own corpus (held-out n = 928: all MRR@10 0.8503 / P@5 0.7638 vs
  0.2275 / 0.1769 baseline; degraded 0.6797 vs 0.4520 no-enrichment, delta +0.2278 CI
  [0.1792, 0.2834]); it is not bundled, remains opt-in on synthetic scenario text, and
  `learned_weights` stays off by default. Compute layer completed in `gorca-cpu`: f32 dot/axpy/
  matvec/matvec-t/small-gemm/exp/tanh/sigmoid/softmax/top-k/l2sq with exact/exact-order/bounded
  classes, deterministic elementary functions, x86 SSE4.1–AVX2+FMA tiers and NEON code (unverified
  locally), exact-preserving screening in `gorca-vector`/`gorca-content` with bit-identical
  results, `xtask` rule 18 and CI `cpu-matrix`/manual SDE/qemu jobs. Final run caller bench host
  vs `GORCA_CPU_DISABLE=all`: fused scan 10k p99 0.670 vs 1.261 ms (earlier 0.640/1.226 and
  0.913/1.769; 0.8b2 0.954/1.628), 100k 9.375 vs 12.762 ms, semantic alt 10k 0.700 vs 1.269 ms;
  direct CB-6 host fused 10k 1.078 ms / 100k 10.353 ms pass, portable 10k 2.484 ms pass, portable
  100k 21.062 ms > 20 ms limit fail (isolated rerun 13.49 ms pass); SOM D=512 build 2k
  p95 58.75 ms / 10k 363.13 ms, update 8.20/43.64 ms, `trust@10` 0.9700, checkpoint 168 B
  `0600`/`0700`, canary 0. Final evidence run `gates-20261223T184002Z-TAZPkX` (release,
  `powersave`, load ~4.8–6.1, 0 failed steps) is PARTIAL: PASS LC-G1/G2/G3/G10, CD-T1/T2/T8,
  SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH; PARTIAL LC-G4 (key→speech Δ0.014 ms; full
  suggestion query/checkpoint reader-stall unmeasured), LC-G5 (no offline replay), LC-G6 (no
  2026-10-12 SOM baseline), LC-G7 (quality gate failed), LC-G8 (SIGSTOP/SIGKILL/disk-full not
  injected), LC-G9 (no single learned semantic-alt explain record), CD-B1/bench, nested CB-7;
  CD-P open. **Released** in 0.8.0 on 2026-12-23; reviewer re-check completed (must-fix M1/M3/M4/M5/M6
  fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed). Deferred: GRU model and
  `gorca.exp.v2`, experience map and full `Mode::Map`, plugin hint runtime, grouped Related,
  checkpoint encryption; model and experience-map flags register as `Unsupported`. See the
  [adaptive layers guide](user-guide/adaptive-layers.md),
  [config reference](config-reference.md#layer-experience-and-map-preview),
  [CPU kernels design](design/cpu-kernels.md) and
  [checklist](plan/checklists/adaptive-layers.md); ADR-0038 §7 and ADR-0039 §15 carry as-built
  notes. ADR-0038 and ADR-0039 are Accepted (r1, 2026-12-23).

### Reliability and installation

- **Supervision:** a systemd `Type=notify` unit with a liveness watchdog, restart limit and safe
  mode after repeated unclean starts; crash reports; a local redacted diagnostics bundle
  (`gorca diag`, `gorca+Ctrl+D`); config migration with a backup.
- **Fallback:** a separate unit starts plain Orca after a crash loop (never `--replace`), and the
  toggle returns from that handover safely. gorca never stops or kills Orca.
- **Installer and helper:** `tools/install-dev.sh --system` installs the binary, the host-glibc
  braille helper sidecar, pinned first-party plugin packages, settings app, sounds, user units,
  helper extension and keybinding idempotently, with `--dry-run`, `--verify` and `--uninstall`.
  It never starts, stops or restarts services, so restart gorca yourself after upgrading. A small
  Shell helper extension provides screen crops, pointer emulation, settings activation and
  clipboard text under an opt-in allow-list.
- **Identity:** a helper service verifies application identity outside the daemon sandbox for
  plugin scoping, so the main service keeps its systemd sandbox.

## Known limitations (0.5 alpha)

- No 8-hour terminal soak or 72-hour soak has been run yet; both are deferred and do not block
  0.1.
- Qt5 applications are unmeasured: Debian Qt 5.15.15 ships the AT-SPI bridge, but in this
  environment the bridge loses the a11y-bus connection race (`Error in contacting registry:
  org.freedesktop.DBus.Error.Disconnected` before `QDBusConnectionPrivate ... connected
  successfully`; no retry), so the app never registers; no Debian package fixes it. Electron is
  absent from Debian trixie and unmeasured.
- GNOME Shell and GNOME Terminal review: the pre-0.2.0 R4 gaps are closed in the committed
  0.2.0 tree (`f76d9637`, review fixes `18184b4d`): Shell 22/22 (including `caret_where` and the
  `hide overview` setup step), VTE 21/21 (`cur_line`, `caret_where`, `copy_mark`), and terminal
  copy/search secret lookback fails closed across screen updates. See
  `docs/reports/2026-12-21-lpe-block020-shell-vte-terminal-fixes.md`.
- Private/incognito browser detection uses bounded window-frame heuristics (Firefox
  non-localized chrome markers or English title suffix; Chromium title shape or localized
  chrome labels). If the browser's chrome tree cannot be read within the budget it fails open
  and retries on the next navigation; Chromium locale labels outside the shipped phrase list
  rely on the title shape. The doc/window mark is sticky once detected; see
  `docs/reports/2026-12-21-web-engineer-x10-private-and-browser-fixes.md`.
- voicego audio cues are silent; speech-dispatcher plays them.
- Accessibility sources: the AccessKit source is a developer/test feature in 0.5 — a producer must
  speak contract v1 over the local socket; there is no live Newton (Wayland/D-Bus) transport, no
  source speech/`report.*` keys, no private-window detection on AccessKit (browsers stay on
  AT-SPI) and no node-level fusion of two primaries. Skipped so far: S-8 (socket
  directory/bind→chmod race inside the 0700 directory) and S-9 (handshake decode outside the
  per-frame panic guard); both are non-blocking.
- Telegram Web live verification (quote jump, menu items, selection toolbar, selection action and
  count status, header profile, transcribe button, menu/mention locate) is owner-side unverified:
  it needs the owner's authenticated Telegram Web session; automated tests use the sanitized
  fixture/replay and mock hit tests and do not prove live AT-SPI geometry/action/pointer
  behaviour. href-less anchors (`@mentions`, sender titles) stay unfixed in 0.5.1: Gecko exposes
  no action or usable extents and no connector DOM-click capability exists; the
  0.11.0 Web Bridge adds an opt-in activation path where installed, granted and `web-events`
  allowed.
- Web Bridge (0.11.0, preview): users must load the unpacked/packaged
  `gorca-web` extension explicitly (no installer or package touches a browser profile), grant
  the site origin (the shipped manifests list only `https://web.telegram.org/*`; other origins
  need an extension build change until the general origin UX lands) and opt in with
  `[webbridge] enabled = true` plus the plugin `web-events` grant (first-party T2 only).
  Revocation applies to the next accepted request; a request already past resolve can still
  dispatch within the 150 ms window. Only top-frame targets work (cross-origin iframes, closed
  shadow roots and deep/ambiguous descriptors are unsupported), synthetic events have
  `isTrusted = false` so pages requiring trusted input fail closed or stay unverified, and the
  `gorca doctor webbridge` diagnostics view is a follow-up. The W-2a prototype emulator checks
  were rerun green in the private sandbox on the final tree (protocol 21/21; all captured frames
  clean); coverage still lacks a gorca daemon → Rust bridge actor → emulator end-to-end run and
  live browser verification. Virtual checkable controls are first-party T2 only, are
  withheld/dissolved on
  missing/conflicting state or a native checkable, and appear only when `report.virtual_buttons`
  is on.
- Plugins are experimental and may miss pages when a site changes its markup (Telegram Web is the
  example); the statistical scheduler is available but not the default. Third-party application
  plugins stay off any scope with a terminal node (slice 12h, terminal credential entry, is
  deferred); a pre-terminal watched row can still run one third-party job before the first
  Terminal row fuses and is retracted afterwards (probe D residual until 12h/SS-5). The identity
  helper wire carries no canonical path or desktop class, desktop attestation is not wired to the
  interpreter list, the flatpak proxy-peer check has only a synthetic test, RS-1 residency is a
  diagnostics-only planner without startup adoption, and the G-25 keypress latency and G-17 scale
  numbers were not measured. The plugin warm hook, one extension/plugin ABI, plugin
  store/signing and default-scheduler decision remain open.
- The live graph export source and a live browser-bus fact source are not active yet (the core
  fact runtime is wired, but no live source is registered); the combined M-14 admission p99 budget
  under a loaded host is still open, and a full daemon hit-test round trip is still pending.
- Representation preview (released in 0.6.0; on by default from schema 13): requirement/weight tables are
  heuristic and uncalibrated; related vectors are lexical hashed n-grams (aggregate quality
  gate passes at MRR@10 0.9477 / P@5 0.6267; Russian P@5 0.5733 is under the accepted per-language
  floor 0.55 and below the 0.60 target, English 0.6800); candidates are exact blocks with no
  section grouping or ANN; the nearest covered alternative is Partial-only (ADR-0036 r1.1), so
  Uncovered nodes answer "no covered alternative" and a scored fallback is deferred to 0.6.x;
  R-8 is PARTIAL: the 96 MiB cap is logical store accounting, not RSS (measured RSS/VmHWM
  ~124.3–124.5 MiB at the logical cap with glibc retaining ~124.5 MiB after drop, bounded soak
  and flag-off zero PASS), and the 50 000-node snapshot cap means a live related index reaches
  at most 50 000 entries (54.8 MB store / 64.8 MB accounted, full cap verified directly on the
  store); related builds exceed the 800 ms production deadline on large scopes (30k measured
  935–944 ms, 50k 1,556 ms with the deadline extended, so oversized scopes fail closed with
  "related unavailable"; cold 2k p95 65.7 ms passes); R-9 scan 100k measured 6.07 ms p99 under
  shared-host loadavg ~1.4–2.8 but 14.948 ms p99 in an earlier heavier-load run, so the budget
  is load-sensitive; R-7 process-level SIGSTOP/10×-slow/kill and R-10 real-GTK daemon checks
  remain manual/not-externally-measured; `gorca debug field-export` and `browse.gist` are
  fixture-only/planned; there is no blind-user study yet and default-on is not planned for
  0.6.0. See [`docs/user-guide/representation.md`](user-guide/representation.md).
- Layers/experience/map/weights preview (released in 0.8.0; on by default from schema 13 except `learned_weights`): final evidence is
  recorded (`gates-20261223T184002Z-TAZPkX`, overall PARTIAL) and reviewer re-check is complete;
  the block shipped as an opt-in preview. The heuristic policy
  is simple fixed-integer `exp.heur.v1` (weights 4/2/3/2, bounded tables), only the global scope
  is implemented (no per-site checkpoints), the 16 MiB total budget is not exercised with one
  scope, and checkpoints are `0600`/`0700` but not encrypted (Secret Service encryption deferred);
  LC-G5 offline replay is not recorded. `experience_model`, `experience_map`,
  `browse.experience_map`, `Mode::Map`, `gorca.exp.v2`, the GRU model, RAM replay and validation
  rollback are deferred to 0.9.0; `report.map_partial` and `report.map_cell` are reserved with no
  emitting path. The content map is a small deterministic SOM (at most 8×8) with structural/list
  fallback for small or degenerate scopes, RAM-only; final D=512 fixtures measured build 2k p95
  58.75 ms / 10k 363.13 ms, update 8.20/43.64 ms and `trust@10` 0.9700 (LC-G6 partial: no
  2026-10-12 baseline comparison). The own weights pack is trained only on the synthetic 50-node
  multiview fixture with fixed block embeddings (no trained encoder or user data). **It is not
  quality-qualified and must not ship or be enabled as a production pack:** `pack_gate_qualified =
  false`, `held_out_met = false`, `no_enrich_gate_met = false`; held-out degraded MRR@10 delta
  mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12; `learned_weights` stays off and own corpus
  training/held-out validation is required; the `degtyar_adapter` kind has no adapter validation
  path or shipped pack. The 0.8.1 real-corpus candidate `gorca-own-weights-real-v1` clears the
  14-check held-out gate on its own synthetic real-app corpus (3,708 nodes, 5 languages; held-out
  n = 928 all MRR@10 0.8503 vs 0.2275 baseline; degraded 0.6797 vs 0.4520 no-enrichment) but is
  opt-in and not bundled; its limits are synthetic scenario text rather than user documents, four
  held-out topics / 196 balanced degraded queries, no LibreOffice, GTK4 role collapse, AccessKit
  only through the AT-SPI side, and MRR 0 on structurally indistinguishable textless images.
  Compute: CD-P open and CD-B1/bench partial; portable CB-6 fused scan 100k
  p99 21.062 ms missed the 20 ms limit in the final run (host 10.353 ms pass; portable 10k
  2.484 ms pass; isolated rerun 13.49 ms pass), disclosed here; `axpy`/`matvec-t` do not meet
  the 2× gate at every size; `f32-gemm-small` is deferred; no AVX-512/AVX10.1 kernels; the
  dedicated `cpu_f32_equiv` fuzz target is absent; SDE/qemu jobs are manual and unverified, and
  NEON was not compiled locally. LC-G4 key→speech Δp99 0.014 ms with full suggestion-query and
  checkpoint reader-stall unmeasured; LC-G8 SIGSTOP/SIGKILL/disk-full not injected; LC-G9 has no
  single learned semantic-alt explain record; nested CB-7 and CB-8 GTK transcripts remain partial.
  `docs/design/layers.md` is not written; the full layer table is a Rust API (only two layer
  state names in counters; there is no `gorca doctor`). Plugin navigation-hint runtime and
  grouped Related are 0.8.1/0.9 items. See
  [`docs/user-guide/adaptive-layers.md`](user-guide/adaptive-layers.md).
- Content backend preview (released in 0.7.0; on by default from schema 13): the same lexical hashed
  vectors apply to all four views (no semantic model; learned sidecar deferred to 0.8.0);
  non-text similarity thresholds (struct/layout/code/fusion at 0.90) were calibrated on
  synthetic fixtures; Related v2 stays one flat list (structural section grouping, Louvain/SOM,
  2-hop content similarity and ANN deferred); runtime builds no scope-wide content graph or
  fused index (lazy per-query kNN, `repr_graph_edges = 0` by design) and keeps the 96 MiB
  logical store plus a 16 MiB content overlay (physical RSS reported separately; 0.6.0 baseline
  ~124.3–124.5 MiB at the logical cap, four-view content adds payload); the semantic alternative
  covers `Uncovered` with a separate content/structural score
  only when `semantic_alternative` is enabled, and is not a typed relation or description.
  Latest recorded gates: CB-1..CB-6 and CB-8..CB-10 pass on fixtures; CB-7 is partial
  (store cap/partial, flag-off zero, runtime index bytes and direct semantic-alt overlay 168 B/
  1 entry pass; allocation profiler for flag-off zero and repeated-rebuild soak unmeasured; RSS/
  VmHWM 48,504 KiB synthetic), CB-6 key→speech A/B uses background Related v1 builds (Δp99
  0.027 ms), CB-8 full GTK daemon is partial. See
  [`docs/user-guide/content-backend.md`](user-guide/content-backend.md).
- Braille has been validated on a virtual BrlAPI display (`brltty` virtual `vr` driver), the
  liblouis golden corpus and private-session measurements, not yet on physical braille hardware;
  the real-display checklist (`docs/plan/checklists/braille.md`) remains the M20 hardware gate.
  Routing in chooser and prompt is not implemented in 0.5.1 (ignored); B2 routing matrices were
  measured on the fake text form and helper routing, not in real Text Editor, Terminal or
  Firefox; zero-display overhead, hot-reload latency and a braille secret-canary sweep are not
  yet measured. R-1 (non-blocking, visual-only): a pending caret frame for a node can survive a
  newer same-node focus `Show` outside the duplicate-focus window and render over the newer
  focus frame for up to the 2 ms trailing window; secrets stay withheld and no secret leaks.
  The ADR-0009 §19 owner questions Q-B1..Q-B10 still follow their proposed defaults.
- Braille is optional and depends on runtime packages the installer does not install:
  `libbrlapi0.8` (or `brltty`), `liblouis20` and `liblouis-data`. Without the helper or these
  libraries braille reports Unavailable; speech and the rest of gorca are unaffected.
- Distribution status: `v0.11.0`, `v0.10.1`, `v0.10.0`, `v0.9.3`, `v0.9.2`, `v0.9.1`, `v0.9.0` (and `v0.8.1`/`v0.8.0`/`v0.7.0`/`v0.6.0`/`v0.5.1`/`v0.5.0`/`v0.4.2`/`v0.4.0`/`v0.4.1` and older) are public source and binary releases on
  GitHub Releases; 0.9.1–0.9.3 are fix-forward patches over immutable earlier releases, 0.10.0 is the quick-win feature batch, 0.10.1 is its test-only fix-forward patch (immutable 0.10.0 assets unchanged), 0.11.0 is the W-2 Web Bridge / virtual checkable feature release (immutable earlier assets unchanged), and all include Debian packages, a source package and unsigned apt staging as
  release assets, while the signed apt repository is not published yet (owner key ceremony
  pending). piuparts has not been run; GNOME Shell 49 is unverified. The 0.11.0 release
  adds an optional sixth Debian package (`gorca-webbridge`, recommended by `gorca`; five `.deb`s
  attached in unsigned staging because the keyring awaits the owner key ceremony) and the
  portable host/extension assets; the published 0.10.1 release and its five packages are
  unchanged. Settings, file formats and interfaces can still change.

## Release blocks

Each block below is a user-visible layer. When a block is finished and verified, it becomes a new
release. No dates are promised; the order is the current plan and can change with owner
priorities. 0.1, 0.9 and 1.0 keep the meaning they have in the working version ladder.

The earlier version ladder planned settings and speech for 0.2 and browser/terminal/review
completion for 0.3. Those features have already landed in the 0.1 build, so the blocks below
start from what is actually left.

| Release | Block | Goal | Main contents |
|---|---|---|---|
| **0.1** (released as `v0.1.1`) | Daily driver alpha | A GNOME reader the owner and a small technical cohort can install and use daily | Everything under "What works today", released as a plain binary bundle (portable static x86_64 tarball on GitHub Releases) and installable from source; the limitations above. |
| **0.2** (released as `v0.2.0`) | Block 1: Stability and loose ends | Close what 0.1 started | Fact runtime wired into core/daemon; virtual actions leftovers (virtual-button stops, popup return/origin, pointer geometry, review activation/confirmation); X-10 private/incognito window detection; Shell 22/22 and VTE 21/21 fixes; Block 0.2.0 review fixes; remaining CI/docs follow-ups. Open for later blocks: keys injection/connector menu merging, live fact source and M-14 loaded-host budget, Qt5 (blocked by the a11y-bus registration race) and Electron parity, 8-hour soak. |
| **0.3** (released as `v0.3.2`) | Block 2: Plugin SDK and app plugins (preview) | Let outside developers build reliable plugins | Plugin SDK preview (`sdk`, `new`, `build`, `docs/guide/writing-a-plugin.md`); application-scoped third-party plugins with identity evidence, `[[watch]]` role/accessible-id, document/peer/terminal boundaries and MV-9; pinned `gorca.system-scopes` K0 data package; schema 7 `report.addon_*` notices; RS-1 residency planner diagnostics; r1–r3 review fixes (opaque Document/DocumentWeb/Iframe boundaries, fail-closed pre-upsert opacity and parent-absent replies, AccessibleId across all fetch paths/cache dumps with bounded dump enrichment, independent graces, partial LIGHT row-attr preservation and stale row-attribute/`dom_id` invalidation); test reliability and CI fixes. Open: slice 12h terminal credential entry (deferred; pre-terminal T3 window remains), startup residency adoption, helper wire/desktop attestation wiring, one consistent extension and plugin interface with the warm hook, plugin distribution and consent beyond the CLI, and a decision on the default scheduler. |
| **0.4** (released as `v0.4.2`) | Block 3: Braille (M10) | Read by touch | Braille output over BrlAPI with client-side liblouis translation and a host-glibc helper sidecar; focus, window, change, caret line, review/browse lines, chooser, prompt, where-am-I and notices; cursor/selection indicators, status cells, panning and routing keys; seven `braille.*` commands, `brl+` display-key chords with per-driver layers; schema 8 `[braille]` settings and `report.braille`; secret content fails closed to a hidden marker; virtual-display harness and golden corpus, B1/B2/B3 gates passed, ADR-0009 Accepted (see [Braille](adr/0009-braille.md)); Telegram Web virtual-action fixes. The 0.4.1/0.4.2 patches install braille runtime packages in CI, pin liblouis 3.33.0 for the golden corpus and make missing-library tests emit explicit SKIP lines (0.4.0/0.4.1 tags/assets unchanged). Open: real-display hardware checklist (M20 gate), chooser/prompt routing, B2 routing matrices in real apps and extra §14.5 measurements, residual visual-only R-1, owner answers Q-B1..Q-B10. |
| **0.5** (released as `v0.5.1`) | Block 4: More sources | A second accessibility source running side by side | AccessKit-tree connector beside AT-SPI (ADR-0014 Accepted, M19, released in 0.5.0): opt-in `[sources] accesskit` over a same-uid local socket with contract v1 (GAK1 JSON frames), verified process-identity dedupe with `sources.prefer` (`"atspi"` default, deterministic preemption), fail-closed privacy (browser applications stay on AT-SPI until private-window detection exists), `explain` label `accesskit`, schema 9 `[sources]`, testkit producer and private-session N2 tests; M19-1..M19-12 gates pass. Telegram Web plugin fixes (non-primary message button, reply/quote action, selection state and toolbar, menus, profile region, transcribe label) with core virtual-action join, Gecko extents and hide-fact fixes. The 0.5.1 patch adds Telegram Web round-2 fixes: selection-mode select action and live count status (pin `da84f633…`), doc-source path bridge for menu/mention locate, non-occluded fail-closed locate sampling, direct-node `actions_hint` defaulting to `off` with the `verbose` preset setting `word`, selectable `ListItem` stay-browse/Selected speech and Enter resolution; href-less anchors/@mentions remain unfixed (no connector DOM-click capability). No upstream AccessKit dependency; live Newton transport (Wayland/D-Bus) remains out of scope; no node-level fusion of two primaries; additional fact sources stay future milestones. Open: Telegram live owner-side verification, residual S-8/S-9 notes, M19-10 conditions recorded. See the [sources guide](user-guide/sources.md). |
| **0.6** (released as `v0.6.0`) | Block 5: Math and immersive representation (preview) | A research preview of richer reading representations | Released as a research preview, off by default (0.6a–0.6d). Schema 10 `[experimental]`: `representation` gives the exact integer presentation field, coverage summary (`info.coverage`), coverage chooser (`browse.coverage_list`) and nearest covered alternative (`browse.coverage_alternative`, Partial-only per ADR-0036 r1.1); `related` adds the RAM-only content-keyed hashed-ngram index and `browse.related` with chooser JumpTo. Fixed-denominator coverage, per-mille/Frac16 math, versioned heuristic `req.v1`/`wt.v1` tables, no default bindings, safe mode off, restart required, no persistence/model/sidecar/network, privacy fail-closed; `gorca debug field-export --fixture` deterministic `gorca.field.v1` JSONL. Gates R-1..R-5, R-6, R-7, R-9, R-10 and config/xtask PASS; R-8 PARTIAL (logical 96 MiB cap PASS; RSS/VmHWM ~124.5 MiB and retention; 50 000-node snapshot cap; full cap verified directly on the store). Related quality on the 60-query ru+en corpus: MRR@10 0.9477 / P@5 0.6267 vs lexical 0.8684 / 0.5533; ru P@5 0.5733 under the accepted 0.55 floor and below 0.60 target. Related builds meet the 800 ms deadline at 2k (p95 65.7 ms) but 30k–50k builds take 935–1,556 ms with an extended deadline and fail closed under production deadlines; R-9 100k scan is load-sensitive (6.07 ms p99 normal, 14.948 ms p99 under heavier load). `browse.gist` and `experimental.map_surface` reserved; ONNX/sidecar/SOM/HNSW and the blind-user study are deferred. Open: live field-export scope, Uncovered structural fallback, R4b gist, blind-user study/default-on. See the [representation guide](user-guide/representation.md) and [checklist](plan/checklists/representation.md); ADR-0036 Accepted (r1.2). |
| **0.7** (released as `v0.7.0`) | Block 0.7.0: Content backend (preview) | Model-free deterministic content similarity on top of the presentation field | Released as a research preview, off by default (0.7a–0.7c, 0.7e). Schema 11 `experimental.semantic_graph` (multi-view Text/Struct/Layout/Code views, mask-aware `fusion.v1`, calibrated `similarity.v2` with mask-ceiling fused threshold, lazy content kNN and one-step enrichment, Related v2 with inference disclosure and degraded queries, warm content-view counts in `info.coverage`) and `experimental.semantic_alternative` (separately scored `Uncovered` alternative: `ContentSimilar` or `StructuralRelated`, distinct wording, never `psi`). Pure `gorca-content` crate, Python reference/goldens, fixture-only `gorca debug content-export`, new `repr_*` content counters, folded `gorca ctl commands bind` command/context validation and guide example fix; off by default, safe mode off, restart, stamp-only 10→11 migration, no new commands/default bindings/modes, no model/network/persistence. ADR-0037 Accepted (r2) after the must-fix round; reviewer re-check cleared all seven must-fix findings. Final gate run `gates-20261223T100330Z-u3BRYc` PARTIAL: CB-1..CB-6 and CB-8..CB-10 pass on fixtures; CB-7 partial (allocation profiler/repeated-rebuild soak unmeasured; direct semantic-alt overlay 168 B/1 entry and RSS/VmHWM 48,504 KiB pass), CB-6 key→speech Δp99 0.027 ms under v1 Related background builds, CB-8 full GTK daemon partial. Calibration `similarity.v2`: text 0.30 (`19661`), struct/layout/code/fusion 0.90 (`58982`), `kmax = 16`; Related v2 60-query corpus MRR@10 0.9477 / P@5 0.6267 (ru P@5 0.5733). Grounded grouping/2-hop content/learned sidecar deferred (0.8.0 conditional). See the [content backend guide](user-guide/content-backend.md) and [checklist](plan/checklists/content-backend.md). |
| **0.8** (released as `v0.8.0`) | Block 0.8.0: Layered contracts, compute completion, adaptive experience and map preview | One contract pipeline for all channels, local target experience heuristics, a content map and optional own weights, with faster compute | Implemented and released in 0.8.0 (2026-12-23); slices 0.8a–0.8f, 0.8g docs synced; must-fix round done; reviewer re-check completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed). Schema 12 `[experimental]` (`experience`, `experience_heuristics`, `experience_model`, `experience_map`, `learned_weights`; active `map_surface`), all off by default/restart/safe-mode off/stamp-only 11→12 migration; `gorca-layer` contracts/envelopes/L0–L7 DAG/states/degrade codes/truth separation/augmentation groups; `gorca-exp` `exp.heur.v1` + `gorca.exp.v1` checkpoint codec; `gorca-map` SOM + anchored update; core experience/map workers; commands `info.suggestions`, `browse.map`, `browse.experience_map` (reserved), `experience.reset` and six `report.*` toggles; en/ru; `exp_*`/`map_*`/`exp_layer_*`/`repr_weights_*` counters; `gorca.weights.v1` codec/verifier, deterministic Python pipeline, synthetic fixture pack, learned operators and `similarity.v3` with closed-form fallback; `gorca weights verify --weights-pack=PATH`; completed `gorca-cpu` f32/matrix kernels, deterministic elementary functions, exact-preserving screening, x86 tiers + NEON code, `xtask` rule 18, CI matrix and manual SDE/qemu jobs. Final evidence run `gates-20261223T184002Z-TAZPkX` (release, `powersave`, load ~4.8–6.1, 0 failed steps) is PARTIAL: PASS LC-G1/G2/G3/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH; PARTIAL LC-G4 (key→speech Δ0.014 ms; suggestion query/checkpoint stall unmeasured), LC-G5, LC-G6, LC-G7 (held-out quality gate not met: bundled pack `pack_gate_qualified = false`, held-out degraded MRR@10 delta mean −0.01111 CI [−0.03196, +0.00974] n=12; must not ship/enable in production), LC-G8, LC-G9, CD-B1/bench, nested CB-7; CD-P open. D=512 SOM build 2k p95 58.75 ms / 10k 363.13 ms, update 8.20/43.64 ms, `trust@10` 0.9700, predict p99 0.109 µs, checkpoint 168 B `0600`/`0700`, canary 0; CPU host vs `GORCA_CPU_DISABLE=all` fused 10k 0.670/1.261 ms (earlier 0.640/1.226 and 0.913/1.769; 0.8b2 0.954/1.628), 100k 9.375/12.762 ms, semantic alt 10k 0.700/1.269 ms; portable CB-6 fused 100k p99 21.06 ms > 20 ms limit disclosed (host 10.35 ms pass; isolated rerun 13.49 ms pass). Released in 0.8.0. Deferred: GRU/`gorca.exp.v2`, experience map/`Mode::Map`, plugin hint runtime, grouped Related, encryption. See the [adaptive layers guide](user-guide/adaptive-layers.md) and [checklist](plan/checklists/adaptive-layers.md); ADR-0038/0039 Accepted (r1). Patch **0.8.1** (2026-12-24) is a fix-forward release: green tag CI (CPU job toolchain components and test isolation) plus the real-app corpus training pipeline/report and an opt-in, unbundled candidate weights pack; runtime defaults and schema 12 are unchanged. |
| **0.9** (released as `v0.9.0`; patches `v0.9.1`, `v0.9.2`, `v0.9.3`) | Block 0.9.0: release candidate | An installable, supported product for a wider closed cohort | Released 2026-12-24 (0.9a–0.9c adaptive previews off by default, 0.9d0 fixes, 0.9d1 Debian packages/apt tooling, 0.9d2 takeover/read-only Orca import, 0.9d3 onboarding/tutorial/help/doctor and docs, 0.9d5 study protocol). Patch `v0.9.1` (2026-12-24) fixes the 0.9.0 tag's Debian source CI checkout/epoch and timing-sensitive CI tests (visible SKIP for debug predict latency, CI-relaxed functional worker waits) and splits/parallelizes CI/CD; `v0.9.0` tag/release/assets stay immutable; no runtime/schema/default/CLI changes. Patch `v0.9.2` (2026-12-24) fixes the Cargo 1.99 offline boolean in source-package vendoring (`GORCA_VENDOR_OFFLINE` normalized, default false; Debian defaults true), which was the only red job on the `v0.9.1` tag; `v0.9.0`/`v0.9.1` assets stay immutable; no runtime/schema/default/CLI changes. Patch `v0.9.3` (2026-12-24) fixes the two CI-only failures on the `v0.9.2` tag (AccessKit acceptance-metric wait; apt-repo container `shell: bash`) and the `gorca-fact-api` slice-time test flake exposed on main; `v0.9.0`–`v0.9.2` assets stay immutable; no runtime/schema/default/CLI changes. Schema 12; no global default bindings (map-mode defaults only in `[keymap.map]` while `Mode::Map` is active); command table 356 (317 implemented/39 planned). RC evidence `rc-gates-20261224T152230Z-reUT6s` PARTIAL (13 PASS / 5 PARTIAL / 0 FAIL): LC-G4/G7/G8/G9/STUDY-PROTOCOL partial as disclosed. Debian `.deb`s/source package/unsigned apt staging attached to the release; Lintian 2.122 passed locally (`--fail-on error`, warnings only); **piuparts not run**, **owner apt key ceremony and signed `apt-repo` publication pending**, GNOME Shell 49 unverified, live takeover owner-only, no weights pack bundled. **0.9d4 (72 h soak, security/licence audit incl. legal `LICENSE-EXCEPTION` review) moved to backlog** by the owner decision of 2026-12-24 (required before GA/1.0; `LICENSE-EXCEPTION` still DRAFT). See [checklist](plan/checklists/0.9.0.md). |
| **0.10** (released as `v0.10.0`; patch `v0.10.1`) | Quick-win batch: works out of the box everywhere | Close the schema 13 default-on bundle and the remaining planned NVDA M7 commands with a universal representation cache | Released 2026-12-25 (0.10a/b/c/e2/w1 quick batch): schema 13 defaults implemented preview layers, plugins, vactions and synthetic structures on with per-key `false` kill-switches and safe mode forcing experimental off (`learned_weights` stays false, no qualified pack bundled); four presets bind quick-access chords; universal representation coverage/cache for native apps/terminal/desktop with stale-while-rebuild and immediate privacy/secret drops; all 38 planned M7 quick-nav/info commands plus `gorca.quit` (355 implemented / 1 planned `debug.explain_last`); Telegram Web selection/checkbox/menu/link fixes, tightened decorative hide rule, pin `7f5de7e5…`; W-1 plugin Check state, browse list-item selection speech, `ActionClass` priority and Click fallback; W-0 real-event/Gecko measurements; ADR-0040 Proposed generic web activation with W-2/W-3 roadmap. Reviewer re-check accepted the batch (all 6 must-fix fixed, no blocker). Patch **0.10.1** (2026-12-25) is a test-only fix-forward over immutable `v0.10.0`: X-6 privacy-epoch test accepts the intended multi-step bump and re-verifies the secret-only `whereami` golden in en/ru; no runtime/schema/default/CLI/package changes; `v0.10.0` tag/release/assets unchanged. Residuals: `aria-details` source target mapping unavailable, "page refreshed" wording for a non-web app with browse enabled, blind-user study deferred, piuparts unrun, owner apt key ceremony pending, GNOME Shell 49 unverified, 0.9d4 backlog (`LICENSE-EXCEPTION` DRAFT). See [notes](release/0.10.0-rc-notes.md), [0.10.1 notes](release/0.10.1-rc-notes.md). |
| **0.11** (released as `v0.11.0`) | W-2 Web Bridge, virtual checkable control, terminal/desktop fixes | Optional browser activation where AT-SPI has no action, a read-only virtual checkbox mirror, and a six-package Debian set with the bridge host | Released 2026-12-25: W-2 Web Bridge wired end to end through the source-neutral `Activate` ladder (first-party `gorca-web` extension assets under `/usr/share/gorca/webbridge/{firefox,chromium}`, static-musl native host `/usr/libexec/gorca/gorca-webbridge`, daemon bridge actor and socket, closed proto-1 native messaging with fixed audited recipes `click`/`double_click`/`context_menu`/`toggle`/`select`/`expand`, two-key consent, `gorca webbridge install|uninstall|status`); reviewer must-fix round fixed: first-party T2 `web-events` grant required (manifest 4) for `activate` steps/effects and bridge dispatch, all activation surfaces route through `Activate` with the engine → bridge → pointer ladder, up to eight concurrent bridge connections (Firefox/Chromium coexist), native/non-web documents not privacy-gated while unknown-privacy web documents fail closed, and `state`/`children`/`focus-or-window`/`any` verify kinds implemented; schema 14 `[webbridge] enabled = false` (restart, safe/shadow mode off, stamp-only 13→14 migration, defaults block byte-equal); WIT 0.12 / manifest 4 `activate` and the third `Checkable` synthetic leaf (`show = checkbox`, ADR-0028 r5, ADR-0029 r2, ADR-0040 r2; Telegram Web selection checkbox, `report.virtual_buttons` gate, T3 degrades); Telegram Web manifest pin `d746a1b56fb780d8e588379d516871c34cd585d0ed4c12c0c3db14fad690`; terminal/desktop representation fixes (`browse.map` allowed and bound in focus, native/desktop/terminal map fallback wording, X-7 terminal privacy boundary wording); optional `gorca-webbridge` Debian package (six binary packages; `gorca` recommends it, no maintainer scripts or profile edits) and portable bundle host/extension assets with `gorca webbridge install` guidance. Reviewer re-check (2026-12-25): all four must-fix findings fixed, no blocker. Residuals: W-2a prototype emulator E2E was rerun green in the private sandbox on the final tree (protocol 21/21; no daemon → Rust bridge → emulator E2E yet); live browser verification, signed/policy extension distribution and general origin UX pending; `gorca doctor webbridge` and Q-7 signing open; explicit verify-kind timeout speech/ADR wording mismatch; piuparts unrun, apt key ceremony pending, GNOME Shell 49 unverified, `LICENSE-EXCEPTION` DRAFT. See [notes](release/0.11.0-rc-notes.md), [review](reports/2026-12-25-reviewer-block011.md), [Web Bridge guide](user-guide/webbridge.md). |
| **1.0** | General availability | Public release for any Debian 13 / GNOME 48 user | Stabilise 0.9; blind testers other than the developer complete onboarding and one week of use; no open crash, silence or security bug; extension interface frozen and documented; upgrade and uninstall verified. |

For traceability, each block maps to existing internal records in `docs/plan/phase-3.md` §1.1:
Block 1 — remaining review acceptance, fact-runtime wiring, virtual-action leftovers, private-window
detection, terminal and distribution follow-ups, release process and CI; Block 2 — plugin SDK
preview, application-scoped third-party plugins, `gorca.system-scopes`, warm hook and one
interface, scheduler default;
Block 3 — braille (ADR-0009 Accepted 2026-12-21, implemented in 0.4.0; real-display hardware
check listed for M20); Block 4 — AccessKit-tree connector and cross-source dedupe (ADR-0014,
M19, implemented and released in 0.5.0) and future fact sources
(later milestones); Block 5 — math and immersive representation research preview (ADR-0036
Accepted r1.2; 0.6a–0.6d implemented and released in 0.6.0; on by default from schema 13); Block 0.7.0 —
model-free content backend preview (ADR-0037 Accepted r2; 0.7a–0.7c and 0.7e implemented and
released in 0.7.0, CB-7 partial; on by default from schema 13); Block 0.8.0 — layered contracts, compute-layer
completion, experience heuristics, content map and own weights preview (ADR-0038 and ADR-0039
Accepted r1; slices 0.8a–0.8f implemented and released in 0.8.0, 0.8g docs synced, final evidence
`gates-20261223T184002Z-TAZPkX` PARTIAL with LC-G7 quality gate failed and bundled pack
non-qualified, reviewer re-check completed; on by default from schema 13 except `learned_weights`);
0.11.0 (released 2026-12-25) — W-2 Web Bridge, WIT 0.12 / manifest 4 virtual checkable
control (ADR-0028 r5, ADR-0029 r2, ADR-0040 r2), schema 14 and `gorca-webbridge` packaging; 0.9 and 1.0 — full distribution, release candidate and general availability
(packaging and release-process design records not written yet).
