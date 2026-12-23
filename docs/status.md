# gorca status and roadmap

As of 2026-12-23, gorca is at **0.7.0** (early alpha): a working screen reader for GNOME on
Debian 13. Block 0.7.0 (model-free content backend preview, ADR-0037, Accepted r2) is
implemented and released in 0.7.0 (0.7a–0.7c, 0.7e, including the must-fix round and reviewer
re-check); CB-7 remains partial with its conditions disclosed. The latest public release,
`v0.7.0`, is available from
[GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.7.0) as a portable static Linux
x86_64 bundle (daemon, host-glibc braille helper sidecar, extensions, first-party plugin
packages, cue sounds, settings app, Shell helper and installer). There is no apt package yet.

This page is the user-facing feature board: what works today, what is known to be rough, and how
the remaining work is grouped into release blocks. Detailed engineering records live in
`docs/plan/phase-3.md` (§1.1 ledger) and `CHANGELOG.md`; decisions are in `docs/decisions.md`.

## How to try it

- Install and verify: follow [`docs/user-guide/install.md`](user-guide/install.md). The 0.7.0
  distribution is a plain binary at `/usr/local/bin/gorca`; the installer also installs the
  host-glibc braille helper at `/usr/local/libexec/gorca/gorca-braille-helper` and verifies the
  pinned first-party plugin packages under `/usr/lib/gorca/addons`. Download
  `gorca-0.7.0-linux-x86_64.tar.gz` and its `.sha256` from
  [GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.7.0), verify the checksum,
  extract it and run `./install.sh --system` (preview with `--dry-run`, check with `--verify`);
  from a source checkout, `make release` then `tools/install-dev.sh --system` does the same. There
  is no apt package yet.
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
- Plugins are experimental and off by default: a fresh profile has no `[plugins]` section, so
  add `[plugins] enabled = true` to `gorca.toml` (and restart gorca) to load even the installed
  pinned first-party packages; the install guide covers them and the optional identity helper.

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
- **Plugins (experimental, off by default):** a WebAssembly Component Model plugin host with
  trust tiers, default-deny capabilities, budgets, strikes and a scheduler. The first first-party
  plugin, **Telegram Web**, names chat rows, structures an open chat in Firefox and Chromium,
  exposes the message menu as a non-primary virtual button after the message content, marks
  replies/quotes as blockquotes with a jump action, names the selection toolbar and menus,
  offers a selection-toggle action and live count status in selection mode,
  exposes selection state and the chat profile region, labels unnamed transcribe buttons and
  fixes virtual-action target joining and Gecko text-extents fallback. Third-party site-scoped and
  application-scoped plugins can be installed and trusted from the CLI; the plugin SDK preview
  (`gorca plugin sdk`, `new`, `build`, `docs/guide/writing-a-plugin.md`) builds standalone
  packages, application scopes use the pinned `gorca.system-scopes` data package, schema 7 adds
  `report.addon_*` add-on notices, and a plugin store/signing remain Phase 4. On a fresh profile
  there is no `[plugins]` section; add `[plugins] enabled = true` and restart gorca to load the
  installed packages.
- **Previews:** synthetic structure (plugin-declared virtual containers and buttons, off by
  default); virtual actions (partial: `gorca+Shift+A` action menu, primary actions, Telegram
  "Message menu" and "Reply", virtual buttons as browse/elements/object-navigation stops, popup
  follow/return with `ActionOrigin` and pointer `at`/`outside` geometry; key injection,
  `aria-actions`, connector menu merging, `actions.perform` and the chooser-based action menu
  remain); read-only graph seams and `gorca debug graph-export` (CLI preview on a fixture source,
  not yet a live source); fact-source runtime (wired into core/daemon in 0.2.0, with per-writer
  `FactRuntime` scopes, epochs/TTL/revocation/quarantine/release, plugin S4 admission and daemon
  `fact_grant`/safe-mode mapping; no live browser-bus fact source yet).
- **Representation preview (released in 0.6.0, off by default):** schema 10 `[experimental]`
  `representation` unlocks `info.coverage`, the "Scope coverage" chooser and
  `browse.coverage_alternative`; `related` adds the RAM-only content-keyed related index and
  `browse.related`. The field math is exact integer fixed-point over a text-free graph snapshot,
  with corrected fixed-denominator coverage, heuristic requirement/weight tables and a
  diagnostic-only channel optimisation. Related vectors are deterministic hashed n-grams with
  HMAC-SHA-256 session keys, RAM-only (96 MiB logical store accounting), no persistence, model,
  sidecar or network; sources and secret content fail closed. No default key bindings, no
  automatic announcements, no channel toggles; safe mode forces it off and changes need a
  restart. `browse.gist` and `experimental.map_surface` are reserved. Preview gate measured on
  the ru+en fixture corpus: hashed MRR@10 0.9477 and P@5 0.6267 vs lexical 0.8684/0.5533
  (Russian P@5 0.5733 under the 0.55 regression floor and below the 0.60 target, an accepted
  preview risk). `gorca debug field-export` is fixture-only in 0.6.0. See the
  [representation guide](user-guide/representation.md) and the
  [acceptance checklist](plan/checklists/representation.md). ADR-0036 is Accepted (r1.2) with
  as-built notes and accepted conditions in §12; the blind-user study and default-on are
  deferred.
- **Content backend preview (released in 0.7.0, off by default):** schema 11 adds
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
  no action or usable extents and no connector DOM-click capability exists.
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
- Representation preview (released in 0.6.0, off by default): requirement/weight tables are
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
- Content backend preview (released in 0.7.0, off by default): the same lexical hashed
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
- Distribution status: `v0.7.0` (and `v0.6.0`/`v0.5.1`/`v0.5.0`/`v0.4.2`/`v0.4.0`/`v0.4.1` and older) is a public source and binary release on
  GitHub Releases; there is no apt repository or other package yet. Settings, file formats and interfaces can still change.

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
| **0.7** (current, released as `v0.7.0`) | Block 0.7.0: Content backend (preview) | Model-free deterministic content similarity on top of the presentation field | Released as a research preview, off by default (0.7a–0.7c, 0.7e). Schema 11 `experimental.semantic_graph` (multi-view Text/Struct/Layout/Code views, mask-aware `fusion.v1`, calibrated `similarity.v2` with mask-ceiling fused threshold, lazy content kNN and one-step enrichment, Related v2 with inference disclosure and degraded queries, warm content-view counts in `info.coverage`) and `experimental.semantic_alternative` (separately scored `Uncovered` alternative: `ContentSimilar` or `StructuralRelated`, distinct wording, never `psi`). Pure `gorca-content` crate, Python reference/goldens, fixture-only `gorca debug content-export`, new `repr_*` content counters, folded `gorca ctl commands bind` command/context validation and guide example fix; off by default, safe mode off, restart, stamp-only 10→11 migration, no new commands/default bindings/modes, no model/network/persistence. ADR-0037 Accepted (r2) after the must-fix round; reviewer re-check cleared all seven must-fix findings. Final gate run `gates-20261223T100330Z-u3BRYc` PARTIAL: CB-1..CB-6 and CB-8..CB-10 pass on fixtures; CB-7 partial (allocation profiler/repeated-rebuild soak unmeasured; direct semantic-alt overlay 168 B/1 entry and RSS/VmHWM 48,504 KiB pass), CB-6 key→speech Δp99 0.027 ms under v1 Related background builds, CB-8 full GTK daemon partial. Calibration `similarity.v2`: text 0.30 (`19661`), struct/layout/code/fusion 0.90 (`58982`), `kmax = 16`; Related v2 60-query corpus MRR@10 0.9477 / P@5 0.6267 (ru P@5 0.5733). Grounded grouping/2-hop content/learned sidecar deferred (0.8.0 conditional). See the [content backend guide](user-guide/content-backend.md) and [checklist](plan/checklists/content-backend.md). |
| **0.9** | Release candidate | An installable, supported product for a wider closed cohort | Debian packages and apt repository; reproducible and signed builds; GNOME screen-reader switch takeover with reversible Orca handover; Orca settings import; first-run tutorial; command reference and user guide; 72-hour soak; security and licence audit. |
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
Accepted r1.2; 0.6a–0.6d implemented and released in 0.6.0; preview off by default); Block 0.7.0 —
model-free content backend preview (ADR-0037 Accepted r2; 0.7a–0.7c and 0.7e implemented and
released in 0.7.0, CB-7 partial; off by default); 0.9 and
1.0 — full distribution, release candidate and general availability (packaging and
release-process design records not written yet).
