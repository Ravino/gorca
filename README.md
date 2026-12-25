# gorca

Русская версия: [README.ru.md](README.ru.md)

*GO, Read, CArry on.*

gorca (Gorca Orchestrates Real-time Concurrent Accessibility) is a screen reader for Linux, written in Rust. It targets the GNOME desktop on Wayland and is
meant to be a fast, stable replacement for Orca: it runs on an async event loop with explicit state
machines and is designed to stay responsive when the desktop or an application misbehaves.

**Status: 0.11.0 early alpha (released 2026-12-25).** It adds the opt-in W-2 Web Bridge wired
through the source-neutral `Activate` ladder (first-party `gorca-web` extension, static-musl
`gorca-webbridge` native host and daemon bridge actor, required first-party T2 `web-events` grant,
up to eight concurrent bridge connections, explicit `gorca webbridge install|uninstall|status`
manifests), schema 14 `[webbridge] enabled = false`, WIT 0.12 / manifest 4 with the virtual
checkable control (`show = checkbox`; Telegram Web selection checkbox mirroring the row's real
`Select` state and verifying activation within 300 ms), terminal/desktop representation fixes,
`browse.map` bound in focus, and the optional `gorca-webbridge` Debian package. The reviewer
re-check accepted the work (all four must-fix findings fixed, no blocker); the W-2a prototype
emulator E2E was rerun green in the private sandbox on the final tree (protocol 21/21; no
daemon-to-Rust-bridge E2E yet), and `gorca doctor webbridge` and Q-7 signing remain follow-ups. Phase 2
closed on 2026-12-19, and the version ladder (0.1 alpha to 1.0) is the working plan (see
[Status](#status)). The previous [`v0.10.1`] was a test-only fix-forward over the immutable
[`v0.10.0`] quick-win batch "works out of the box everywhere": it fixed the X-6 privacy-epoch
unit-test timing assertion that failed the `v0.10.0` tag and main core CI shards and re-verified
the secret-only `whereami` golden in English and Russian, with no runtime, schema, default, CLI,
package or asset changes. 0.10.0 ships schema 13: implemented preview
layers, plugins, virtual actions and synthetic structures are on by default with per-key `false`
kill-switches and safe mode forcing experimental flags off (`learned_weights` stays off because no
qualified weights pack is bundled), and the four presets bind quick-access chords. 0.10.0 adds
universal representation coverage and a stale-while-rebuild field cache for native apps, the
terminal and the desktop; all 38 remaining planned NVDA M7 quick-navigation/info commands plus
`gorca.quit` (356 commands: 355 implemented / 1 planned `debug.explain_last` in release builds);
Telegram Web selection, checkbox, menu and link fixes with a tightened decorative-control hide
rule (pin `7f5de7e5…`); W-1 plugin Check state, browse list-item selection speech and
`ActionClass` activation priority with W-0 measurements; and ADR-0040 (generic web activation
event capability) as Proposed with the W-2/W-3 roadmap. The previous [`v0.9.3`] was a fix-forward
patch over the immutable [`v0.9.2`], [`v0.9.1`] and [`v0.9.0`] releases; 0.9.0 added the adaptive
preview surfaces (schema 12), reversible GNOME screen-reader switch takeover, read-only Orca
settings import, first-run onboarding/tutorial/help/doctor, Debian packaging and apt staging, and
the study protocol. The portable static Linux x86_64 release bundle carries the daemon, the
host-glibc braille helper sidecar, the Web Bridge host and extension assets, extensions,
first-party plugin packages (Telegram Web and the system scopes data package), cue sounds, the
settings app, the Shell helper and the installer, plus the six Debian packages (`gorca`,
`gorca-braille-helper`, `gorca-webbridge`, `gorca-settings`, `gorca-doc`,
`gorca-archive-keyring`), source package and unsigned apt staging (signed apt repository pending
the owner key ceremony), on
[GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.11.0). No qualified weights pack
is bundled; the v2 candidate has identity attention `W`/zero `a` and stays local-only. RC evidence
for 0.9.0 is PARTIAL (13 PASS / 5 PARTIAL / 0 FAIL); 0.9d4 (72 h soak and security/licence audit)
is backlog, piuparts is unrun, GNOME Shell 49 is unverified, and `LICENSE-EXCEPTION` remains a
draft. It is developed and tested on a single Debian 13 machine. Expect rough edges and settings
and interfaces that can still change; backward compatibility with older formats and interfaces is
not a goal. Braille output over BrlAPI/liblouis is implemented (ADR-0009); it is optional and
needs the helper sidecar plus optional runtime libraries, and is validated on a virtual display so
far.

[`v0.11.0`]: https://github.com/Ravino/gorca/releases/tag/v0.11.0
[`v0.10.1`]: https://github.com/Ravino/gorca/releases/tag/v0.10.1
[`v0.10.0`]: https://github.com/Ravino/gorca/releases/tag/v0.10.0
[`v0.9.3`]: https://github.com/Ravino/gorca/releases/tag/v0.9.3
[`v0.9.2`]: https://github.com/Ravino/gorca/releases/tag/v0.9.2
[`v0.9.1`]: https://github.com/Ravino/gorca/releases/tag/v0.9.1
[`v0.9.0`]: https://github.com/Ravino/gorca/releases/tag/v0.9.0

## About the name

The name is a recursive backronym: Gorca Orchestrates Real-time Concurrent Accessibility. The tagline
"GO, Read, CArry on" is the playful reading of the same letters.

## Goals

- **Latency.** The target is gorca-side processing of less than 15 ms at the 99th percentile from a
  keypress to the start of speech. Stale speech is cancelled as soon as a newer event arrives.
- **Never block.** No IPC call runs without a deadline. A hung or flooding application degrades only
  its own handler, never the reader.
- **Event storms.** Events are coalesced, deduplicated and dropped when superseded, so the reader
  keeps up with tens of thousands of AT-SPI events per second.
- **Crash isolation.** Extensions and plugins run as WebAssembly components with CPU, memory and
  call-size limits; a faulty extension, plugin or per-application handler cannot take down the
  core. A plugin that keeps exceeding its budget is struck and then switched off.

Resource use, measured on a private session with a release build and synthetic event storms
(`docs/reports/resource-usage.md`): idle about 0.4 % of one core and about 15 MiB of memory;
memory stays flat up to 100k events per second; CPU grows about 0.55 to 0.6 % of a core per 1,000
events per second; key to speech stays at p99 0.3 to 1 ms up to 100k events per second. Real
applications such as Firefox hold more state: a live session shows about 40 MiB.

The measured numbers and the conditions they were taken under are in `docs/reports/`. Latency gates
are unreliable on a loaded host; see `docs/decisions.md`.

## Status

Phase 1 (focus reader, speech, event ingress, test harness) and Phase 2 are closed (Phase 2 closed on
2026-12-19; the 8 h and 72 h soaks are deferred and do not block 0.1). Phase 3 is active with 0.1 as
the first closed alpha; the milestone ledger is in `docs/plan/phase-3.md` §1.1. In the tree today
(main plus the 2026-12-19/22 work):

- Command layer: the gorca modifier (Insert or Caps Lock), NVDA-style and Orca-style key maps in
  desktop and laptop layouts, "where am I", speech controls and speech history, all configured as
  data in a TOML file with hot reload.
- Text: caret, word and line echo, typing echo, selection and say-all in native text fields,
  Firefox editables included.
- Unified editing: one caret and word presenter for GTK3 and GTK4 entries and text views, gedit,
  GNOME Text Editor, Firefox and Chromium editables and the terminal, with per-toolkit quirk rows.
  A late terminal caret event is spoken as a single utterance. Known issue: Backspace over a
  selection in a web contenteditable does not speak the removed text.
- Review and object navigation everywhere (M21, ADR-0035 proposed): object, document and screen
  review kinds with a three-kind mode cycle; lazy document review and document object navigation
  over the web mirror; a `Text` line source over whole text for object review; desktop root;
  review copy marks; M4b commands (`say_all`, pages, above/below, follow toggles, selection,
  `read_window`, `review.where`, `info.caret_where`); pointer targets per review kind and source;
  and read-only graph seams (`gorca-graph`, `StablePath`, `NodeFeatures`, `JumpTo`,
  `gorca debug graph-export`). S-17 post-fix parity runs pass GTK3 64/64, GTK4 64/64, Firefox
  44/44 and Chromium 44/44, and the helper world 17/17; the Block 0.2.0 follow-up closes Shell
  22/22 and VTE 21/21, including `caret_where`, `cur_line` and `copy_mark`. Qt5 remains blocked
  by the Qt 5.15.15 a11y-bus registration race (the bridge is present, but its registry connection
  fails before completing, so V-Q1 is unmeasured) and Electron is not installed. The parity
  harness lives in `tests/parity`; the live graph export source is still a fixture seam; no full
  daemon AT-SPI hit-test round trip was run yet; G1 10k p99 is 2.8–3.5 ms on the synthetic bench
  and the CLI graph export is deterministic.
- GNOME Shell and desktop: window, dialog and notification speech, Alt+Tab, on-screen display,
  lock keys, battery and clock.
- GNOME Terminal (VTE): screen change reading, typing and history recall echo, password prompts
  kept silent; terminal secret lookback and copy/find fail closed across screen updates, and
  terminal `caret_where`/`copy_mark` and Shell `caret_where` are fixed (Block 0.2.0).
- Firefox: the tab strip and address bar are announced (page title on tab switch, address bar
  autocomplete), and browse mode with structural quick navigation, tables, live regions, forms and
  focus-mode switching, and ARIA names, roles, states and descriptions modelled on NVDA.
- Chromium and Chrome: browse mode on the same web engine as Firefox, with per-engine quirk rows.
  gorca wakes the browser's accessibility tree itself, and flat review works. Known issues are listed in
  `docs/reports/m9-fixround-verify.md`.
- Speech: punctuation levels and layered per-language symbol tables (English and Russian),
  pronunciation dictionaries (shipped, user, per-voice, per-profile, per-extension and session
  layers, `schema = 1` TOML, live reload, `gorca dict list|check|add|remove|import|export|preview`),
  capital letters announced by pitch, word and/or sound, language, output module and voice
  selection. Speech switches language and voice per segment by document `lang` and by script
  (Cyrillic/Latin runs) when `speech.auto_switch` is on. Settings schema is version 7.
- Localisation: every spoken string comes from a message catalogue (English and Russian,
  ADR-0010), also for extensions.
- Terminal review follows its line by content while output streams (ADR-0018), and a terminal
  whose tracking degraded is tracked again at the next key.
- Copy (M15, ADR-0021/ADR-0034): browse virtual selection defaults to `virtual`; Ctrl+C projects
  the selection through one bounded clipboard queue to the GNOME Shell helper v4 `clipboard` cap
  (`SetClipboardText`, `GetClipboardText`, `ClipboardOwnerChanged`; UTF-8 text up to 4 MiB), and
  `info.clipboard` reads the clipboard as a sensitive, deadline-bounded operation. Review copy
  marks use the same sink. `native` keeps the browser's own copy. The live helper grants
  clipboard access only after the owner adds `"clipboard"` to its allow-list; without the helper
  or cap, copy reports that the clipboard is unavailable.
- Find and elements list (M15, ADR-0034 proposed): find over a lazy folded document index
  (NFC + case fold, `ё`→`е`, wrap once, `report.find_wrap`/`report.find_count`, F3/Shift+F3,
  X-11 line filter) and over the review model; the elements list opens over the document mirror
  and filters lazily. M15 S-10 acceptance passes M8-EL 7/7 in both browsers, M8-RD 26/26, W4/W5
  latency gates and the CH4 X-5/X-6 canary sweep (known gaps: `RD.sa.stop` Firefox flake,
  full e2e corpus not rerun, live clipboard cap owner-side).
- Web semantics: icon-only buttons are reachable in browse mode, mixed (half-checked) checkboxes
  are spoken, and Firefox focus names and flat review follow the browser's accessible name.
- **Web Bridge (W-2 preview, opt-in):** an optional first-party bridge activates controls that
  AT-SPI cannot reach in Firefox/Chromium (href-less `@mention` links, delegated `document`
  click handlers, context menus, selection rows, custom checkboxes) by dispatching a fixed,
  audited event recipe through the `gorca-web` WebExtension and native host. All activation
  surfaces route through source-neutral `Activate` (engine action → bridge → pointer fallback).
  Two-key consent plus the plugin grant: a browser per-origin (site URL) host permission granted
  from the toolbar (shipped manifests currently allow only `https://web.telegram.org/*`), schema
  14 `[webbridge] enabled = true` (default `false`, restart-scoped, forced off in safe/shadow
  mode), and the first-party T2 `web-events` grant on the action (manifest 4). Manifests are
  written only by an explicit `gorca webbridge install --browser firefox,chromium` (`gorca
  webbridge status` prints a JSON report; `uninstall` removes them); no package post-install
  touches browser profiles. The host and extension assets ship in the
  optional `gorca-webbridge` Debian package or the portable bundle under
  `libexec/gorca/gorca-webbridge` and `share/gorca/webbridge/{firefox,chromium}`. See
  [`docs/user-guide/webbridge.md`](docs/user-guide/webbridge.md).
- One semantic model and one presentation pipeline (ADR-0022). Every source of facts (AT-SPI
  state, web attributes, computed facts) is fused into a single typed model, and every surface
  reads only that model and speaks through one presentation record (`PresIr`, version 1):
  focus and change, browse mode, quick navigation and say-all, review and object navigation,
  where-am-I, window titles and notifications, extension words and "explain". The older
  presenters and attribute-map read paths were cut over one surface at a time, each behind an
  automated replay gate (English and Russian, zero unclassified differences), and then deleted;
  the last commit before each deletion is tagged `legacy/<surface>-last`. A lint in
  `cargo xtask legacy` (rule 12) fails the build if new code reads the old carriers.
- Passwords and secrets: a secret mark on a node is sticky, one shared test decides what is
  secret for every spoken or logged output, and browse-mode text reading is secret-aware.
  Schema 6 added the user-editable `[security] sensitive_apps` denylist (ADR-0002 X-5, shipped:
  password managers, pinentry, ssh-askpass, polkit agents) matched on app name, toolkit and
  verified executable; matching applications are marked secret for speech, find, copy, logs,
  speech history and clipboard reads. X-6 marks the subtree of a modal dialog holding a password
  node secret (including GNOME Shell lock/polkit dialogs), including direct Reader fetch replies.
  Another lint (rule 14) bans hand-written password checks. Private/incognito browser windows
  (X-10) are detected in Firefox and Chromium from window-frame chrome markers, title shapes and
  a bounded localized label list; the document and the browser window subtree are marked secret
  stickily, so speech, find, copy, elements, logs and plugins mask or omit them (detection fails
  open with bounded retries if the chrome tree cannot be read).
- Extensions: a WebAssembly extension host (wasmtime). The GNOME Shell and terminal policies ship
  as extensions. The extension interface is `gorca:ext` 0.5.0 (pre-1.0 clean bump adding the
  `chooser` export for extension lists such as notification history; 0.4.0 is superseded); plugins
  use `gorca:ext` 0.12.0 (`wit/gorca-ext-0.12/`, adding the `activate` step and
  `show-as.checkbox`, manifest version 4; 0.11.0 is superseded).
  Unifying both on one ABI is still planned. An installed extension component
  built for 0.4.0 (for example `ext-vte`) is refused until `cargo xtask build-ext` rebuilds it for
  0.5.0.
- Plugins (on by default from schema 13): a WebAssembly Component Model plugin runtime
  (ADR-0026) that lets a plugin contribute facts about a web page or application, such as better
  names for chat rows, to the semantic model. Each plugin runs as its own actor with a bounded
  wait on the key path, under trust tiers, default-deny capabilities, fuel and wall-clock budgets,
  and strikes. First-party plugins are pinned by SHA-256 in the daemon. Third-party site-scoped
  plugins are supported: install a package, trust it with `gorca plugin install` / `gorca plugin
  trust` (ADR-0031; the trust review shows the digested bytes), and it loads with plugins enabled
  (the default from schema 13; set `[plugins] enabled = false` to turn the runtime off). Application-scoped plugins need the pinned first-party data package
  `gorca.system-scopes` installed under `/usr/lib/gorca/addons/gorca.system-scopes`; third-party
  plugins never run in system scopes (Shell, authentication, gorca, terminals) and terminal
  credential entry remains deferred. The plugin SDK preview is `gorca plugin sdk --out DIR`,
  `gorca plugin new` and `gorca plugin build` (see `docs/guide/writing-a-plugin.md`); schema 7
  adds the `report.addon_found`, `report.addon_changed` and `report.addon_incompatible` notice
  toggles for local add-ons. A plugin store is Phase 4. A
  statistical plugin scheduler (SPS) is available with `[plugins] scheduler = "sps"`;
  the default stays `"labels"` because SPS has not yet met its acceptance gate on every
  measure (`docs/reports/m18a-3-sps.md`). On hybrid-CPU machines `[plugins] placement` steers
  plugin workers to suitable cores, and `[plugins] idle_lease` can hold a `/dev/cpu_dma_latency`
  request while plugins are active (needs the optional udev rule, see Run). See
  `docs/config-reference.md`.
- Telegram Web plugin (early and experimental): the first first-party plugin, for Telegram Web
  A and K in Firefox and Chromium. Chat-list rows are named "name, unread count, last message,
  time", without the avatar's initials. In Web A an open chat becomes a list: the messages are
  list items (so you hear a position such as "3 of 40"), your own messages are described as
  "Your message", the chat title is a level-1 heading, date separators are level-2 headings, and
  the open chat has regions named Messages and Message input (the chat list is only named, not restructured). The words come from the
  plugin's message catalogue (English and Russian). The message menu is a non-primary virtual
  button after the message content (0.5.0); replies/quotes are blockquotes with a jump action,
  selection mode exposes a select action on rows and the selection count as a status (0.5.1),
  and in 0.11.0 selection mode offers a virtual **Select message**
  checkbox (`show = checkbox`, stable label plus bounded message-name context) that mirrors the
  row's real `Select` state and is verified after activation (no fake state; absent outside
  selection mode or when a native checkable exists), the selection toolbar/menus are named, the
  chat profile has an action and region, unnamed transcribe buttons are labelled, and virtual
  actions re-resolve when descendants of their host change. href-less anchors (`@mentions`,
  sender titles) remain unfixed in 0.5.1 (no action or extents from Gecko; no connector
  DOM-click capability); the 0.11.0 Web Bridge adds an opt-in activation path where
  installed and granted. The plugin was fixed several times after live
  use, is validated mostly in private-session tests, and may still miss pages or break when
  Telegram changes its markup (`docs/reports/telegram-web-live-diagnosis.md`); the 0.5.0/0.5.1 live
  checks are still owner-side pending. To use it, set
  `[plugins] enabled = true`, run the identity helper (see Application identity below), and
  install the plugin package root-owned under `/usr/lib/gorca/addons/gorca.telegram-web` with
  every directory and file, including `i18n/`, readable by your user
  (`tools/build-plugins.sh` prepares such a package in `plugins/dist/`). A fresh profile has no
  `[plugins]` section at all, so plugins stay off until you add `[plugins] enabled = true` and
  restart gorca. gorca logs a warning when it cannot read a plugin's message catalogues.
- Application identity: plugin activation relies on a verified application identity, not on the
  name an application reports about itself. A small helper unit, `gorca-identity.service`
  (`gorca --identity-helper`), reads `/proc` outside any user namespace and answers over a
  private socket, so the main `gorca.service` keeps its complete systemd sandbox. Without the
  helper every application is treated as unverified and only non-URL first-party plugins apply.
- Input lane: a held gorca modifier no longer makes the keyboard thread spin until the real-time
  CPU limit demotes it (`docs/reports/input-lane-sigxcpu.md`).
- Mouse emulation (opt-in): NVDA-style click, drag lock and route-to-review keys, using the
  `gorca-helper` GNOME Shell extension. See the [mouse guide](docs/user-guide/mouse.md).
- Profiles: per-application settings with chords to save, cycle and announce them, including
  site triggers (host and path), extension settings schemas, extension defaults and
  `browse.mode_default`. See the [profiles guide](docs/user-guide/profiles.md).
- Supervision and diagnostics (M11, ADR-0013 proposed): systemd `Type=notify` unit with a
  liveness watchdog, restart limit and safe mode (second unclean start in 60 s), crash reports
  in `$STATE_DIRECTORY/crash/`, a local redacted diagnostics bundle (`gorca diag`,
  `gorca+Ctrl+D`), config schema v1→v2 migration with `.bak-v1` backup, and
  `gorca-fallback.service` starting plain Orca after a crash loop. The M11 harness passes
  11/11 gates on a release build (H3 real plugin trap; M2 K2 delta is load-sensitive).
- Settings app (M14, ADR-0011 proposed): `gorca-settings` is a separate GTK4/libadwaita Python
  (PyGObject) window generated from the `org.gorca.Control1` schema, with 19 pages (speech, echo,
  verbosity, keyboard, profiles, dictionaries and symbols, sounds and cues, extensions,
  diagnostics, speech viewer and advanced settings), an accessible-name and keyboard-walk audit,
  en/ru catalogs, and `gorca+ctrl+comma` (provisional) to open it. It now works against the real
  daemon `org.gorca.Control1` server (`gorca ctl` gives the same control from the terminal):
  session deltas apply live and are written by Save/Revert; keymaps, dictionaries, symbols and
  `extensions.disabled` are immediate content edits; a private-session e2e run passes the
  protocol matrix (181 PASS) and the GUI render, keyboard, safe-mode and activation scenarios.
  Known limits: real ShellHelper activation depends on the helper `activate` allow-list; choosing
  a file in the GUI Import dialog is not covered headless; `gorca ctl --json` for `get`/`layers`
  prints D-Bus debug values; some review findings remain open. The Shell helper interface v4
  provides `ActivateApp` for focus-safe activation and the opt-in `clipboard` cap
  (`SetClipboardText`, `GetClipboardText`, `ClipboardOwnerChanged`; UTF-8 text up to 4 MiB).
- Terminal completeness (M16 partial): a real-VTE corpus for zsh, fish and bash with wide
  characters (CJK, emoji, combining, RTL) passes 15/15 scenarios and 94/94 checks; six terminal
  product gaps were fixed in `ext-vte` (fish ghost text, menu candidate speech, multiline
  recall, Ctrl+R search UI, right prompt, `➜ ` prompt marker, `<XXXX>` combining placeholder),
  and the eight gap tests are active. Remaining: V4 daemon review e2e, TUI items (`tmux`/`screen`/
  `vim`/`htop`/`mc`), and the deferred 8 h soak.
- List and set positions (ADR-0030, implemented): the core counts positions over the published
  document structure and speaks them in focus mode and "where am I" (`report.position`,
  `report.list_item_count`); the WIT 0.11 `extent` fact, plugin `setpos` refusal, verdict memo
  and RL-3/RL-4 churn suspicion are in (LP-c), with browse-mode `always` deferred.
- Input policy (ADR-0032, implemented in part): plugins declare item focus and pass-through key
  sets as data (manifest version 3), and `report.addon_keys` controls their announcement.
  Persistent per-app/per-site input profiles (`[[input.profile]]`, `gorca+Shift+F2`,
  `gorca input list|reset`, `report.input_profile`) are implemented in unit/storage form; the
  private-session e2e gates, the hover command and key injection are open.
- Runtime CPU feature dispatch (ADR-0027, implemented in part): `gorca-cpu` detects CPU features
  once and selects AVX2 kernels for three hot text operations, with a portable fallback and
  `--cpu-disable`; it is wired into the daemon, core, text and connector. More kernels and cache
  slices are open.
- Chooser and prompt modes (M15a, ADR-0034 proposed): an in-reader spoken list (`gorca` command
  list from learn mode ×2, speech-history list, find-history list, notification history,
  elements list) with type-to-filter, paging, category tabs and a 64-item lazy page, and a
  single-line text prompt; both close on Escape, a 1 s Reader stall or 5 min idle and hand the
  keyboard back safely. `ext-gnome-shell` records read Shell notifications in a bounded
  in-memory ring (no disk, obvious-secret banners dropped); Enter moves to the application and
  dismisses the record, Shift+Enter copies through the clipboard queue. Extension list sources
  come through `gorca:ext` 0.5.0.
- Fact runtime (M23-0, ADR-0024 proposed): `gorca-fact-api` carries the source runtime
  (per-writer `FactPort`, scope router, epoch join, TTL wheel, admission slices, grant policy,
  redacted metrics, scripted fixture) with unit, integration and fault tests. In 0.2.0 it is
  wired into `gorca-core` and the daemon: app and document writers own `FactRuntime` scopes,
  pump bounded slices and apply epochs, TTL, revocation, quarantine and release to their IVM;
  plugin S4 facts pass through admission, the daemon maps effective `fact_grant` with safe
  mode, and redacted counters appear in liveness/diagnostics. No live browser-bus fact source is
  active yet; the combined M-14 admission p99 budget under loaded hosts remains open.
- Audio cues (ADR-0033, done on speech-dispatcher): cues go to the speech server only, never
  in-process. speech-dispatcher plays the 69 cue ids (mode, error, lock keys, capital, 48 indent
  steps, 10 progress ticks; CC0 WAV theme in `packaging/sounds/default`) through `SOUND_ICON` with
  a short stock icon, a `notification` priority and an output-module allowlist; the queued-cue
  delay measured 1801.6 ms before the fixes and 2.9 ms after (S-1..S-3). voicego cues stay silent
  until it supports the proposed `SOUND_THEME` extension.
- Accessibility sources (M19 / 0.5.0, ADR-0014 accepted): an optional AccessKit-tree connector
  runs beside AT-SPI over a same-uid local socket (contract v1, a developer/test source, off by
  default and zero-cost when disabled: no socket, task or thread). Applications announced by both
  connectors are deduplicated on the verified process identity `(pid, start)` with
  `sources.prefer` (`"atspi"` default, deterministic preemption); privacy fails closed (secret
  roles, modal password subtrees, sensitive apps and secret live announcements are withheld;
  browser web-engine claims stay on AT-SPI). Schema 9 adds `[sources]`; no live Newton transport,
  node-level fusion or source report keys yet. See [`docs/user-guide/sources.md`](docs/user-guide/sources.md).
- Braille output and navigation (M10 / 0.4.0, ADR-0009 accepted): braille for focus, windows,
  changes, the caret line, review and browse lines, the chooser, prompts, "where am I" and
  notices, built from the same presentation as speech and translated client-side with liblouis
  (Russian/English literary, computer and opt-in contracted tables). Cursor and selection
  indicators, logical width, status cells, panning (`brl+` display-key chords with per-driver
  keymap layers) and routing keys for focus, review and browse; seven `braille.*` commands,
  schema 8 `[braille]` settings and `report.braille`, English/Russian abbreviations. Secrets fail
  closed to a hidden marker with no routes; braille never blocks speech. Because the portable
  daemon is static musl, a host-glibc `gorca-braille-helper` sidecar (`libexec/gorca/`) `dlopen`s
  `libbrlapi` and `liblouis`; if the helper or libraries are missing, braille reports Unavailable
  and the rest of gorca keeps working. See [`docs/user-guide/braille.md`](docs/user-guide/braille.md).
- Representation preview (0.6.0, Block 5 / ADR-0036 accepted r1.3; on by default from schema 13
  with `false` kill-switches): schema 10 `[experimental]` `representation` unlocks
  `info.coverage`, the "Scope coverage" chooser (`browse.coverage_list`) and
  `browse.coverage_alternative` (nearest covered alternative for `Partial` nodes); `related`
  adds a RAM-only content-keyed hashed-ngram index and the "Related here" chooser
  (`browse.related`). Coverage and the field cache cover native apps, terminal and desktop as
  well as web documents; a compatible Ready field is served across a revision-only live mirror
  bump while one coalesced background rebuild runs (stale-while-rebuild), and privacy/secret
  marks drop cached entries immediately. Exact integer field math, heuristic versioned tables,
  preset quick-access bindings, safe mode forces preview flags off, restart required, privacy fail-closed, no persistence,
  model, sidecar or network; `gorca debug field-export --fixture` writes deterministic text-free
  JSONL. Evidence is PARTIAL only on R-8 memory (logical 96 MiB store cap passes; measured RSS
  ~124.5 MiB with retention and the 50 000-node snapshot cap; related builds >800 ms at 30k–50k
  fail closed; R-9 scan is load-sensitive; Russian P@5 0.5733 under the accepted 0.55 floor).
  See [`docs/user-guide/representation.md`](docs/user-guide/representation.md).
- Content backend preview (0.7.0, Block 0.7.0 / ADR-0037 accepted; on by default from schema 13): schema 11
  `[experimental]` `semantic_graph` adds model-free multi-view content vectors (Text, Struct,
  text-free Layout, symbol-preserving Code; Ocr reserved), explicit-mask `fusion.v1`, calibrated
  `similarity.v2`, lazy content kNN, one-step enrichment, Related v2 in `browse.related` with
  inferred-view disclosure, warm content-view counts in `info.coverage`, fixture-only
  `gorca debug content-export` and `repr_*` content counters; `semantic_alternative` adds the
  separately scored `Uncovered` alternative (`ContentSimilar` or `StructuralRelated`). No new
  commands or modes; preview flags on by default with `false` kill-switches; safe mode forces
  them off, restart required, RAM only, no model/network/persistence. Final gate run is PARTIAL only on CB-7 (allocation profiler and
  repeated-rebuild soak unmeasured; store cap, flag-off zero, direct semantic-alt overlay and
  runtime index bytes pass), with v2-content-worker key→speech load and full GTK3/GTK4 daemon
  transcripts disclosed; `gorca ctl commands bind` validates command name and context. See
  [`docs/user-guide/content-backend.md`](docs/user-guide/content-backend.md).
- Layers, experience, map and compute preview (0.8.0, Block 0.8.0 / ADR-0038 and ADR-0039
  accepted r2; on by default from schema 13 except `learned_weights`): schema 12 `[experimental]`
  `experience`, `experience_heuristics`, `experience_model`, `experience_map`, `learned_weights`
  and active `map_surface` (flag keys on by default with `false` kill-switches, `learned_weights`
  stays false, restart, safe mode forces off, stamp-only 11→12 and 12→13 migrations); new `gorca-layer` contracts,
  `gorca-exp` integer `exp.heur.v1` heuristics and `gorca.exp.v1` checkpoints, `gorca-map`
  deterministic SOM with anchored updates; explicit commands `info.suggestions`, `browse.map`,
  `browse.experience_map` (reserved) and `experience.reset`; completed `gorca-cpu` f32/matrix
  kernels, deterministic elementary functions, exact-preserving screening and runtime x86/NEON
  dispatch; `gorca.weights.v1` codec/verifier, deterministic Python training/eval pipeline,
  `learned.v1` operators, `similarity.v3` and `gorca weights verify --weights-pack=PATH`. Final
  gate run `gates-20261223T184002Z-TAZPkX` is PARTIAL (LC-G7 held-out quality gate not met: the
  bundled pack is a synthetic fixture/provenance example, `pack_gate_qualified = false`, must
  not ship/enable in production and `learned_weights` stays off; portable CB-6 100k 21.06 ms
  > 20 ms limit disclosed, isolated rerun 13.49 ms pass; LC-G4..G9, CD-B1/bench and nested CB-7
  partial; CD-P open). See [`docs/user-guide/adaptive-layers.md`](docs/user-guide/adaptive-layers.md).

Planned, not done:

- Live Newton transport (M19 / ADR-0014; the AccessKit-tree connector skeleton is implemented in
  0.5.0 as a developer/test source; node-level source fusion, private-window detection and the
  live Newton transport remain open).
- A plugin warm hook (`gorca:ext` 0.11, ADR-0026 r7.1), which the scheduler would call to
  keep a plugin's code warm, and one ABI for both extensions and plugins (the extension
  interface is 0.5.0 and the plugin package is 0.11 at `wit/gorca-ext-0.11/`).
- Virtual actions (ADR-0028, implemented in part): plugins declare mouse-only actions as data
  (manifest v3 `[[vaction]]` rows or the `vactions` import); browse mode hints "has actions",
  gorca+Shift+A opens the actions menu, Enter runs a first-party primary action, and pointer,
  await-node, focus, cursor, scroll-into-view and hover steps run through the core executor, with
  destructive confirmation and `report.actions_hint` / `report.virtual_buttons` /
  `report.destructive_warning`. The 0.2.0 slice adds virtual buttons as browse, elements and
  object-navigation stops, popup follow/return and `ActionOrigin`, pointer `At`/`Outside`
  geometry (including Telegram "Reply"), hidden-popup return and review activation/confirmation
  fixes. The telegram-web plugin declares "Message menu" and "Reply". Keys injection, connector/
  native L1 merging in the menu, `aria-actions`, the chooser-based action menu and the
  `actions.perform` R-lane entry are still open.
- Synthetic nodes (ADR-0029, proposed; implementation landed in part): a plugin can declare
  virtual containers and virtual buttons (`[[vgroup]]` in manifest v3 or the WIT 0.11 `structure`
  interface), such as a "Chat header" that groups the avatar, title and status; 0.11.0 adds
  the third kind, a read-only virtual checkable control (`show = checkbox`,
  manifest 4 / WIT 0.12, ADR-0029 r2). The WebDoc-first
  implementation is in the model, bridge and translator, gated by `[plugins] synthetic` and
  `report.synthetic_structure` (both on by default from schema 13; either set to `false` is the
  kill-switch; the report toggle applies live); the
  Telegram Web manifest declares a chat-header group. Open: `explain` attribution, a guest-WASM
  group fixture, a live SN-TG1 fixture and safety metric numbers.
- A plugin store, signing and plugin distribution beyond the CLI (ADR-0019, ADR-0031, ADR-0026);
  terminal credential-entry detection (ADR-0031 slice 12h, deferred by the owner); Debian
  packaging, onboarding and a release process (M17).
- Open parts of the partial items above: M13 S-8 benches/e2e and the SSIP cue CU-2 exception
  (ADR-0017 is Proposed), the M14 S-8 review/acceptance (ADR-0011 is Proposed), M21 S-18
  acceptance (ADR-0035 is Proposed; live graph export source, owner StablePath key split,
  cross-node X-11 confirmation), live browser-bus fact source and combined M-14/M-15
  measurements under load (ADR-0024 is Proposed), more CPU dispatch kernels (ADR-0027),
  input-policy e2e gates, hover and keys (ADR-0032), virtual-action keys injection, connector
  menu merging and chooser action menu (ADR-0028), voicego `SOUND_THEME` (ADR-0033), terminal
  TUI items (M16), an installed `ext-vte` 0.4.0 component rebuild for 0.5.0, the deferred host
  soaks and GPU execution for the perception layer.
- Forward-looking research: the 0.6.0/0.7.0/0.8.0 previews are opt-in; live field/content export
  scope, grouped Related categories, 2-hop content similarity, R4b gist, learned
  encoders/projections and an optional local model sidecar with explicit model fetch, OCR/visual
  views, HNSW/ANN, experience map/GRU model, plugin hint runtime, checkpoint encryption,
  persistence and the blind-user study/default-on remain deferred
  (ADR-0036 §8.3/§8.4; ADR-0037 §10; ADR-0038 §7; ADR-0039 §15).

See [`docs/status.md`](docs/status.md) for the user-facing feature board and release blocks,
`docs/plan/phase-3.md` for the plan and its milestone ledger, and `CHANGELOG.md` for the detail.

## Architecture

The core is an API: a backend-agnostic engine with the object model, event bus, state machines,
speech and braille output and navigation. It never imports the types of an accessibility source.

Text description of the architecture: accessibility sources feed the core. Today there are two
sources: the AT-SPI2 connector (default) and an optional AccessKit-tree connector (a
developer/test source in 0.5); live Newton transport is planned, and they are meant to run side
by side.
The core fuses what the sources report, and what plugins contribute, into one semantic model.
Every output surface reads that model and builds a presentation record that the reader renders
as speech, through a speech client that talks to voicego or speech-dispatcher. Extensions plug
into the core through the `gorca-ext-api` WIT interface, and plugins through the plugin host.

```
AT-SPI2 connector --\                                  /--> voicego (native protocol)
                     >--> core --> speech client ------<
AccessKit connector /      ^                           \--> speech-dispatcher (SSIP)
(optional, 0.5)            |
     WASM extensions (gorca-ext-api) and plugins
```

- **Connectors** are pluggable accessibility sources. The AT-SPI2 connector is implemented. An
  AccessKit-tree connector (contract v1, local socket; a developer/test source in 0.5) runs beside
  it, and live Newton (Wayland-native, AccessKit-based) transport is planned.
- **Extensions** carry app-specific behaviour (GNOME Shell, terminal). They are WebAssembly
  components built against the WIT interface in `crates/gorca-ext-api/wit/`; a native build of the
  same source is the fallback if a component is missing.
- **Plugins** (experimental) add facts to the semantic model for a given site or application,
  through `crates/gorca-plugin-host` and the scheduler in `crates/gorca-plugin-sched`; the core
  has no special case for any of them. The first-party plugin source is in `plugins/`.
- **Speech is a separate process.** gorca never synthesizes in-process. It talks to a speech
  server over a socket.
- Rules for the crate layout and dependencies are in `docs/adr/0001-core-architecture.md`
  and are checked by `cargo xtask deps`. Other design records are in `docs/adr/`, platform contracts
  in `docs/platform/`.

### Speech servers

- **speech-dispatcher** over SSIP is the compatibility backend.
- **voicego** is an optional, separate speech server with a faster native protocol. It is its own
  program under AGPL-3.0; gorca only speaks its socket protocol and shares no code with it.
- `--speech=auto` (the default) tries voicego first and falls back to speech-dispatcher.

## Requirements

- Debian 13 (other distributions are untested), GNOME Shell 48 on Wayland, the AT-SPI2 stack
  (`org.a11y.Bus`).
- `xkeyboard-config` data under `/usr/share/X11/xkb` for layout-aware quick navigation (Russian
  and other layouts; present on GNOME desktops). The portable release binary links libxkbcommon
  statically, so no `libxkbcommon0` shared library is required; without the data gorca logs one
  warning and uses US-only quick-navigation grabs.
- A speech server: speech-dispatcher with a working output module, or voicego.
- Settings window (optional): Python 3 with PyGObject, GTK 4 and libadwaita typelibs and
  python3-dbus (`python3-gi`, `gir1.2-gtk-4.0`, `gir1.2-adw-1`, `python3-dbus` on Debian 13);
  the installer checks them and prints the apt command if one is missing.
- Braille output (optional): a BrlAPI server with a display (usually `brltty`) and the runtime
  libraries `libbrlapi0.8` (or the `brltty` package), `liblouis20` and `liblouis-data`; the
  bundle and installer provide the host-glibc `gorca-braille-helper` sidecar. Without them
  braille is unavailable and everything else runs. Builds need the x86_64 glibc host toolchain
  for the helper and `readelf`/`ldd`; no libbrlapi/liblouis development packages are needed.
- Rust 1.99 or newer with the `wasm32-wasip2` target (for the extensions).
- For the tests: `dbus-daemon`, `at-spi2-core` and `python3` with PyGObject.

## Build

The repository uses a project-local toolchain: `env.sh` points `CARGO_HOME`, `RUSTUP_HOME` and
related variables at a `.toolchain/` directory, which is not part of the repository. Without it,
use your own rustup installation and skip `env.sh`.

```sh
. ./env.sh              # only with a project-local .toolchain/
make build              # debug build of the workspace
make release            # extensions as WASM components, then the release daemon
```

`make release` produces `target/release/gorca` and the extensions in `target/release/extensions`,
where the daemon finds them by default. `tools/install-dev.sh` builds the host-glibc
`gorca-braille-helper` beside the binary when it is missing (or pass `--braille-helper PATH` /
`--no-braille-helper`); the release bundle builds and ships it in `libexec/gorca/`.

## Run

```sh
target/release/gorca config print-default   # every setting with its default and a comment
target/release/gorca --help
```

- The settings file is `~/.config/gorca/gorca.toml` (or `$XDG_CONFIG_HOME/gorca/gorca.toml`, or
  `--config=PATH`). It is reloaded when it changes. `gorca config check [PATH]` reports problems.
  The settings are documented in `docs/config-reference.md`.
- **Switching from Orca.** gorca never stops or replaces a running Orca. Turn Orca off first (for
  example with Super+Alt+S), then start gorca with `--impersonate-orca`. That makes it own
  `org.gnome.Orca.KeyboardMonitor`, which GNOME's key monitoring and Chromium's assistive
  technology detection expect. To go back, stop gorca and start Orca.
- gorca does not set `org.a11y.Status.ScreenReaderEnabled`, because GNOME starts Orca when that
  key is set. It sets `IsEnabled` only.
- `contrib/systemd/gorca.service` is the user unit (0.1 alpha paths: `/usr/local/bin/gorca`,
  `/usr/local/lib/gorca/extensions`; `tools/install-dev.sh` rewrites them for a build-tree
  install). It keeps the full systemd sandbox and wants a second unit,
  `contrib/systemd/gorca-identity.service` (`gorca --identity-helper`, started automatically),
  which verifies application identity outside the sandbox; both must run the same binary. A third
  unit, `contrib/systemd/gorca-fallback.service`, starts Orca without `--replace` only after a
  crash loop (start limit hit). The units are not enabled at login; `gorca-toggle` toggles
  `gorca.service` with Super+Alt+G.
- **Install (0.11.0):** download `gorca-0.11.0-linux-x86_64.tar.gz` and its `.sha256` from
  [GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.11.0), verify the checksum,
  extract the tarball and run `./install.sh --system` (preview with `--dry-run`, check with
  `--verify`) from the extracted directory; or build from source with `make release` and run
  `tools/install-dev.sh --system`. The installer puts the binary at `/usr/local/bin/gorca`, the
  host-glibc braille helper at `/usr/local/libexec/gorca/gorca-braille-helper` (unless
  `--no-braille-helper`), the Web Bridge host at `/usr/local/libexec/gorca/gorca-webbridge` and
  extension assets at `/usr/local/share/gorca/webbridge` (unless `--no-webbridge`; load the
  extension explicitly and run `gorca webbridge install`), the toggle and fallback scripts, the WASM extensions under
  `/usr/local/lib/gorca/extensions`, the pinned first-party plugin packages under
  `/usr/lib/gorca/addons` (unless `--no-plugins`), the `gorca-settings` app with its desktop
  entry and icon under `/usr/local`, the cue sounds under `/usr/share/gorca/sounds/default`, the
  three user units in `~/.config/systemd/user`, the GNOME Shell helper extension under
  `~/.local/share/gnome-shell/extensions/gorca-helper@gorca`, the udev rule (unless `--no-udev`)
  and the Super+Alt+G keybinding. It checks the settings Python runtime, never
  starts/stops/restarts gorca or Orca and never enables the units at login; restart a running
  service yourself after upgrading. Plugins are on by default from schema 13 (a fresh profile has
  no `[plugins]` section and loads the installed first-party packages; set `[plugins] enabled =
  false` and restart gorca to turn the runtime off); the installer
  installs and verifies the pinned first-party packages (`gorca.telegram-web` and the data-only
  `gorca.system-scopes`) and checks their digests against `plugins/pins.txt`. Braille is
  optional: install `libbrlapi0.8` (or `brltty`), `liblouis20` and `liblouis-data` if you use a
  display; without them braille reports Unavailable. See
  [`docs/user-guide/install.md`](docs/user-guide/install.md) for the checklist, the helper
  allow-list rule (`caps` incl. `activate` and opt-in `clipboard`, `apps` with
  `org.gorca.Settings.desktop`), Orca coexistence rules and uninstall;
  [`docs/user-guide/braille.md`](docs/user-guide/braille.md) covers braille;
  `tools/install-dev.sh` without `--system` is the no-root developer install.
- Optional, for plugins only: `packaging/udev/70-gorca-cpu-dma-latency.rules` lets your user open
  `/dev/cpu_dma_latency` for the idle-state lease. `tools/install-dev.sh --system` installs it
  (unless `--no-udev`) and reloads udev; without it gorca logs one line and carries on, and
  `[plugins] idle_lease = "off"` disables the feature. Steps are in `packaging/udev/README.md`.
- A small GNOME Shell helper extension is in `contrib/gnome-shell-extension/` (the installer
  copies it to the user extension directory; see its README and
  [`docs/user-guide/install.md`](docs/user-guide/install.md) for enabling and the allow-list).

## Test

```sh
make check                   # rustfmt, clippy -D warnings, extension build, cargo test, dependency rules
cargo test --workspace       # unit and integration tests only
tests/harness/run-smoke.sh   # AT-SPI smoke tests on a private, headless session bus
```

The tests and benchmarks start their own D-Bus and AT-SPI sessions and never touch your running
desktop. The end-to-end latency harness lives in `crates/gorca-bench`, the AT-SPI harness is
described in `tests/harness/README.md`, and the manual acceptance walk-through is in
`docs/plan/checklists/phase2-acceptance.md`.

## Contributing

See `CONTRIBUTING.md`. Contributions are accepted under the Developer Certificate of Origin
(`Signed-off-by` on every commit); there is no CLA. Open an issue before sending large changes.

## Licence

- The gorca core is licensed under the **GNU General Public License, version 3 or (at your option)
  any later version** (`LICENSE`).
- The core and the built-in extensions (`extensions/`) are GPL-3.0-or-later.
- The extension SDK is licensed under **MIT OR Apache-2.0**: the `gorca-ext-api` crate with its
  WIT files in `crates/gorca-ext-api/`, and `gorca-i18n`, the only workspace crate it depends on
  (`LICENSE-MIT` and `LICENSE-APACHE` sit in each crate directory).
- `LICENSE-EXCEPTION` adds a GPL-3.0 section 7 additional permission: a WebAssembly extension that
  talks to gorca only through the extension SDK may be distributed under any licence. This text is
  a draft and has not yet had a legal review. Any licence (open, closed, free or paid) is allowed for such add-ons.
- Third-party references and the origin of the symbol tables are listed in `THIRD-PARTY.md`.
- voicego is a separate AGPL-3.0 program that gorca communicates with over a socket; no voicego
  code is part of this repository.
