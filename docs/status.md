# gorca status and roadmap

As of 2026-12-21, gorca is at **0.3.2** (early alpha): a working screen reader for GNOME on
Debian 13. The latest public release, `v0.3.2`, is available from
[GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.3.2) as a portable static Linux
x86_64 bundle (daemon, extensions, first-party plugin packages, cue sounds, settings app, Shell
helper and installer). There is no apt package yet.

This page is the user-facing feature board: what works today, what is known to be rough, and how
the remaining work is grouped into release blocks. Detailed engineering records live in
`docs/plan/phase-3.md` (§1.1 ledger) and `CHANGELOG.md`; decisions are in `docs/decisions.md`.

## How to try it

- Install and verify: follow [`docs/user-guide/install.md`](user-guide/install.md). The 0.3.2
  distribution is a plain binary at `/usr/local/bin/gorca`; the installer also installs and
  verifies the pinned first-party plugin packages under `/usr/lib/gorca/addons`. Download
  `gorca-0.3.2-linux-x86_64.tar.gz` and its `.sha256` from
  [GitHub Releases](https://github.com/Ravino/gorca/releases/tag/v0.3.2), verify the checksum,
  extract it and run `./install.sh --system` (preview with `--dry-run`, check with `--verify`);
  from a source checkout, `make release` then `tools/install-dev.sh --system` does the same. There
  is no apt package yet.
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
- Plugins are experimental and off by default (`[plugins] enabled = true` in `gorca.toml`); the
  install guide covers the pinned first-party package and the optional identity helper.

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
  plugin, **Telegram Web**, names chat rows and structures an open chat in Firefox and Chromium.
  Third-party site-scoped and application-scoped plugins can be installed and trusted from the
  CLI; the plugin SDK preview (`gorca plugin sdk`, `new`, `build`, `docs/guide/writing-a-plugin.md`)
  builds standalone packages, application scopes use the pinned `gorca.system-scopes` data
  package, schema 7 adds `report.addon_*` add-on notices, and a plugin store/signing remain
  Phase 4.
- **Previews:** synthetic structure (plugin-declared virtual containers and buttons, off by
  default); virtual actions (partial: `gorca+Shift+A` action menu, primary actions, Telegram
  "Message menu" and "Reply", virtual buttons as browse/elements/object-navigation stops, popup
  follow/return with `ActionOrigin` and pointer `at`/`outside` geometry; key injection,
  `aria-actions`, connector menu merging, `actions.perform` and the chooser-based action menu
  remain); read-only graph seams and `gorca debug graph-export` (CLI preview on a fixture source,
  not yet a live source); fact-source runtime (wired into core/daemon in 0.2.0, with per-writer
  `FactRuntime` scopes, epochs/TTL/revocation/quarantine/release, plugin S4 admission and daemon
  `fact_grant`/safe-mode mapping; no live browser-bus fact source yet).

### Reliability and installation

- **Supervision:** a systemd `Type=notify` unit with a liveness watchdog, restart limit and safe
  mode after repeated unclean starts; crash reports; a local redacted diagnostics bundle
  (`gorca diag`, `gorca+Ctrl+D`); config migration with a backup.
- **Fallback:** a separate unit starts plain Orca after a crash loop (never `--replace`), and the
  toggle returns from that handover safely. gorca never stops or kills Orca.
- **Installer and helper:** `tools/install-dev.sh --system` installs the binary, pinned
  first-party plugin packages, settings app, sounds, user units, helper extension and keybinding
  idempotently, with `--dry-run`, `--verify`
  and `--uninstall`. It never starts, stops or restarts services, so restart gorca yourself after
  upgrading. A small Shell helper extension provides screen crops, pointer emulation, settings
  activation and clipboard text under an opt-in allow-list.
- **Identity:** a helper service verifies application identity outside the daemon sandbox for
  plugin scoping, so the main service keeps its systemd sandbox.

## Known limitations (0.3 alpha)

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
- Distribution status: `v0.3.2` is a public source and binary release on GitHub Releases; there is
  no apt repository or other package yet. Settings, file formats and interfaces can still change;
  braille is not implemented.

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
| **0.3** (current, released as `v0.3.2`) | Block 2: Plugin SDK and app plugins (preview) | Let outside developers build reliable plugins | Plugin SDK preview (`sdk`, `new`, `build`, `docs/guide/writing-a-plugin.md`); application-scoped third-party plugins with identity evidence, `[[watch]]` role/accessible-id, document/peer/terminal boundaries and MV-9; pinned `gorca.system-scopes` K0 data package; schema 7 `report.addon_*` notices; RS-1 residency planner diagnostics; r1–r3 review fixes (opaque Document/DocumentWeb/Iframe boundaries, fail-closed pre-upsert opacity and parent-absent replies, AccessibleId across all fetch paths/cache dumps with bounded dump enrichment, independent graces, partial LIGHT row-attr preservation and stale row-attribute/`dom_id` invalidation); test reliability and CI fixes. Open: slice 12h terminal credential entry (deferred; pre-terminal T3 window remains), startup residency adoption, helper wire/desktop attestation wiring, one consistent extension and plugin interface with the warm hook, plugin distribution and consent beyond the CLI, and a decision on the default scheduler. |
| **0.4** | Block 3: Braille | Read by touch | Braille output over brlapi/liblouis; routing keys; braille for focus/change, review, browse and navigation; secret handling; braille settings; testing on a real display. |
| **0.5** | Block 4: More sources (Newton) | A second accessibility source running side by side | Newton (Wayland-native, AccessKit-based) connector alongside AT-SPI; additional fact sources once the runtime is wired; both sources active on one fused model with no core dependency on a connector. |
| **0.6** | Block 5: Math and immersive representation (preview) | A research preview of richer reading representations | Experimental preview based on the deferred vision study; timing depends on the dissertation and may slip or be reordered; non-blocking for 1.0. |
| **0.9** | Release candidate | An installable, supported product for a wider closed cohort | Debian packages and apt repository; reproducible and signed builds; GNOME screen-reader switch takeover with reversible Orca handover; Orca settings import; first-run tutorial; command reference and user guide; 72-hour soak; security and licence audit. |
| **1.0** | General availability | Public release for any Debian 13 / GNOME 48 user | Stabilise 0.9; blind testers other than the developer complete onboarding and one week of use; no open crash, silence or security bug; extension interface frozen and documented; upgrade and uninstall verified. |

For traceability, each block maps to existing internal records in `docs/plan/phase-3.md` §1.1:
Block 1 — remaining review acceptance, fact-runtime wiring, virtual-action leftovers, private-window
detection, terminal and distribution follow-ups, release process and CI; Block 2 — plugin SDK
preview, application-scoped third-party plugins, `gorca.system-scopes`, warm hook and one
interface, scheduler default;
Block 3 — braille (braille design record not written yet); Block 4 — Newton connector and future
fact sources (connector design record not written yet); Block 5 — deferred representation
research; 0.9 and 1.0 — full distribution, release candidate and general availability (packaging
and release-process design records not written yet).
