# Getting started with gorca (0.11.0)

gorca is an asynchronous screen reader for Linux GNOME. It reads the AT-SPI2 accessibility bus
(or an AccessKit-tree connector when enabled), speaks through voicego or speech-dispatcher, and
can drive a braille display through an optional helper. This guide covers the first run, the
GNOME screen-reader switch takeover, Orca settings import, key-map basics and braille helper
notes. Installation details (Debian packages and apt repository, or the portable bundle) are in
[Installing gorca](install.md); every bindable command and CLI subcommand is in
[gorca command reference](commands.md).

> **Status of the 0.11.0 release.** `v0.11.0` (2026-12-25) adds the opt-in W-2 Web Bridge wired
> through the source-neutral `Activate` ladder (first-party `gorca-web` extension, static-musl
> `gorca-webbridge` native host and daemon bridge actor, required first-party T2 `web-events`
> grant, up to eight concurrent bridge connections, explicit mode-0600 `gorca webbridge
> install|uninstall|status` manifests), schema 14 `[webbridge] enabled = false` (restart-scoped,
> forced off in safe/shadow mode, stamp-only 13→14 migration), WIT 0.12 / manifest 4 with
> `activate` and the virtual checkable control (`show = checkbox`, ADR-0028 r5 / ADR-0029 r2 /
> ADR-0040 r2; Telegram Web selection checkbox mirroring the real `.Message` row state and
> verifying activation within 300 ms), terminal/desktop representation fixes (`browse.map` in
> focus, native/desktop/terminal fallback wording, X-7 terminal privacy wording) and the
> optional `gorca-webbridge` Debian package (six binary packages). The reviewer re-check accepted
> the work (all four must-fix findings fixed, no blocker). Residuals: the W-2a browser-emulator
> E2E predates the must-fix round and was not rerun after the final fixes; live browser
> verification, signed/policy extension distribution and general origin UX are pending; `gorca
> doctor webbridge` and Q-7 signing remain follow-ups; explicit
> `children`/`focus-or-window`/`any` verification speaks "No effect" through the shared
> unverified path although ADR-0040 §2.6 intended report-only timeouts. The previous `v0.10.1`
> was a test-only fix-forward over the immutable `v0.10.0` quick-win batch (schema 13
> defaults-on with per-key `false` kill-switches and safe mode forcing experimental flags off;
> universal representation coverage/cache; all 38 remaining NVDA M7 quick-navigation/info
> commands; 356 commands, 355 implemented / 1 planned `debug.explain_last` in release builds;
> Telegram Web fixes with pin `7f5de7e5…`; W-1 plugin `Check` state, browse selection speech and
> `ActionClass` priority; ADR-0040 Proposed). The `v0.9.3` patch fixed forward over immutable
> `v0.9.2`, `v0.9.1` and `v0.9.0`; 0.9.0 shipped Debian packages and apt repository build
> (0.9d1), reversible GNOME switch takeover and read-only Orca import (0.9d2), first-run
> onboarding and this guide (0.9d3), the 0.9a–0.9c model/map/weights previews and 0.9d0 fixes.
> The interactive tutorial, `gorca tutorial`, `gorca onboarding start|reset|status`, `gorca help
> [topic]` and `gorca doctor` are part of the 0.9d3 runtime and listed by `gorca --help`. The
> 0.9d4 72-hour soak and security/licence audit were moved to the backlog by the owner decision
> of 2026-12-24 and are not part of this release; no soak/audit gate is claimed. The `.deb`s and
> unsigned apt staging are release assets; the signed apt repository awaits the owner key
> ceremony, piuparts has not been run, GNOME Shell 49 is unverified, and live takeover remains
> an owner-only action. Residual limits: source-side `aria-details` target mapping is not wired
> yet, "page refreshed" wording can apply to a non-web app with browse enabled, and the Web
> Bridge is preview/opt-in with the limits described in [Web Bridge](webbridge.md).

## Install and open gorca

On Debian 13 (trixie) with GNOME 48, the supported path is the signed apt repository once the
owner publishes it; the 0.11.0 release currently provides the six `.deb` packages (including
`gorca-webbridge`) and unsigned apt staging as release assets, and the repository signing key ceremony is pending:

```sh
sudo apt install gorca-archive-keyring   # from the gorca apt repository, or verify the fingerprint
sudo apt install gorca
```

Until the signed repository is live, install the released `.deb` files with `sudo apt install
./gorca*.deb` after verifying `SHA256SUMS` (the unsigned staging is not a trusted source).

The package installs the daemon at `/usr/bin/gorca`, the extensions, first-party add-ons, units,
the Shell helper and the `gorca(1)` manual page; `gorca-doc` installs the offline HTML guide under
`/usr/share/doc/gorca-doc/html/`. The portable tarball installs under `/usr/local` with
`tools/install-dev.sh --system`; both paths are described in [install.md](install.md).

Installing gorca does **not** start it, enable the units at login, or change the GNOME
screen-reader setting. Open it in one of these ways:

- **Toggle:** press **Super+Alt+G** (`gorca-toggle`). It starts `gorca.service` if stopped and
  stops our units if running; it never starts or stops an Orca outside our fallback unit.
- **systemd user unit:** `systemctl --user start gorca.service` and
  `systemctl --user stop gorca.service`. `gorca.service` is `Type=notify` with a watchdog and
  start limit; a crash loop hands over to `gorca-fallback.service`, which announces once and
  starts Orca without `--replace`.
- **GNOME screen-reader switch:** after you enable takeover for your user (see
  [GNOME screen-reader switch takeover](#gnome-screen-reader-switch-takeover)), the Super+Alt+S
  shortcut and Settings → Accessibility → Screen reader start gorca instead of Orca. The switch
  state itself is the standard GNOME GSetting and is never written by gorca.
- **Settings window:** `gorca settings`, `gorca-settings`, the "gorca Settings" app-grid entry,
  or `gorca+Ctrl+,` (`settings.open`). The window edits the running daemon through
  `org.gorca.Control1`.

The first start creates `~/.config/gorca/`, `~/.local/state/gorca/` and `~/.cache/gorca/`.
Existing `gorca.toml` files migrate on the first explicit save, keeping a `.bak-vN` copy.

## First-run onboarding (chooser-based)

The first-run tutorial is a resumable state machine driven by the normal chooser and catalogs
(no separate GUI):

```text
NotStarted → Language → Keyboard → Speech → Practice{step 0..4} → Done | Skipped
```

State is stored in `~/.config/gorca/onboarding.toml` (its own versioned file; it does **not**
bump the settings schema). Every step is written atomically under the settings lock with mode
`0600`; a corrupt or unknown file is reset with one spoken diagnostic and never blocks startup.
`last_version` records the last version whose "what's new" was shown or closed, and
`imported_from`/`imported_at` record an Orca import.

**When it runs** (checked at daemon startup):

- **Fresh install:** both `onboarding.toml` and `gorca.toml` are absent → the tutorial starts at
  Language.
- **Existing install:** `gorca.toml` exists but `onboarding.toml` does not (for example an
  upgrade from 0.8.x) → the tutorial is not shown; the state is saved as `Done` and the one-time
  "What's new in gorca <version>" chooser is shown instead.
- **After a tutorial:** `Done` or `Skipped` with an older `last_version` → the "what's new"
  chooser is shown once per version; closing it (or Escape) records the version.
- **Resume:** `NotStarted`, or any step from Language to Practice, starts or resumes the tutorial
  at the exact persisted step. A save failure is announced and does not block the daemon.
- **Disabled:** `GORCA_ONBOARDING=0` (also `off`, `false`, `no`) disables automatic onboarding
  and writes no state. A private session (`GORCA_PRIVATE_SESSION=1`) stays quiet unless it sets
  `GORCA_ONBOARDING=1`. Safe mode never runs onboarding.

**Steps:**

- **Language:** English or Русский. The choice switches the spoken catalog live and is saved to
  `[speech] language`; it does not restart the daemon.
- **Keyboard:** eight choices combining the NVDA or Orca preset, desktop or laptop layout, and
  modifiers with caps (`Insert`, `KP_Insert`, `Caps_Lock`, the default) or without caps
  (`Insert`, `KP_Insert`). The choice is saved to `[keyboard]` in `gorca.toml`.
- **Speech:** choose the backend (auto = voicego, then speech-dispatcher; or force voicego/ssip),
  the system-default voice, slower/faster speech, lower/higher pitch, quieter/louder speech,
  import Orca settings read-only (the localized summary is spoken and the Speech chooser reopens),
  or continue to practice. The current backend, rate, pitch and volume are shown on the
  "Continue to practice" item, and every change is saved to `[speech]`.
- **Practice:** five essential actions, each confirmed with "Correct." spoken feedback — read the
  focused object (`gorca+Tab` in the NVDA presets), move the review cursor (keypad review keys),
  open the elements list or a chooser (`gorca+F7`), ask where you are (`info.where_am_i`), and
  show help and commands (`input.command_list`). After the fifth action the tutorial announces
  that it is complete and points at `gorca help`.
- **Skip and resume:** Escape (or cancelling the chooser) at any tutorial step skips with one
  spoken confirmation and persists `Skipped`; `gorca tutorial` restarts it later. Killing the
  daemon mid-step and starting it again resumes from the persisted step. Escape in the
  "what's new" chooser closes it and records the version.

**Entry points:**

```sh
gorca tutorial                # start the tutorial (sets the state to language)
gorca onboarding start        # same: state set to language
gorca onboarding reset        # back to not_started; choices cleared, import marker kept
gorca onboarding status       # print state, last_version, imported_from, path (+ diagnostics)
gorca help                    # local guide index in the UI language
gorca help tutorial           # alias for getting-started; also commands, install, braille, ...
gorca help topics             # list available topics
gorca doctor                  # pending restart, add-on pins, old /usr/local or duplicate units
```

The `gorca onboarding` / `gorca tutorial` commands write `onboarding.toml` from the CLI; if the
daemon is already running, restart gorca to pick up the tutorial (the CLI prints
"Tutorial state set to language. Restart gorca if it is running."). The same start, reset and
status actions are available in the running reader as the commands `onboarding.start`,
`onboarding.reset` and `onboarding.status`, which take effect immediately; they answer that
onboarding is unavailable in safe mode. `gorca help` prints the installed HTML guide when
`gorca-doc` is installed and falls back to Markdown in a source tree; `GORCA_DOC_DIR` overrides
the search root.

### Configuring the same choices manually

The tutorial only records the choices above; you can set them directly in
`~/.config/gorca/gorca.toml` instead:

1. **Language:** `[speech] language = "en"` or `"ru"`, or rely on your locale
   (`LC_ALL`/`LC_MESSAGES`/`LANG`).
2. **Keyboard:** `[keyboard] preset = "nvda"` or `"orca"`, `[keyboard] layout = "desktop"` or
   `"laptop"`, and `[keyboard] modifiers = [...]`; then restart gorca.
3. **Speech:** `[speech] backend`, `rate`, `pitch`, `volume` and `voice`; use `gorca ctl
   set`/`save` while gorca runs, or `gorca settings`.
4. **Orca settings:** run `gorca import-orca --dry-run` and then `gorca import-orca --yes` (see
   [Orca settings import](#orca-settings-import)).
5. **Suppress the tutorial:** write `state = "done"` and `version = 1` in
   `~/.config/gorca/onboarding.toml`, or set `GORCA_ONBOARDING=0`.

## Orca settings import

gorca can read your Orca 48.1 settings **read-only** and apply the supported subset, with a
spoken or printed summary of what was imported and skipped. Orca stores its settings in
`~/.local/share/orca/user-settings.conf` as JSON; gorca opens that file read-only with a 1 MiB
cap and never modifies Orca's file, backups or keybindings.

```sh
gorca import-orca --dry-run   # print the planned changes and skipped keys; writes nothing
gorca import-orca --yes       # apply after confirmation
```

Imported fields: speech rate, pitch, volume/gain, voice family name, punctuation level,
capitalization style, key/character/word echo, and the keyboard desktop/laptop layout mapped to
the matching gorca preset. Everything else — other Orca keys, Orca keybindings and
pronunciations — is reported as skipped; `orcaModifierKeys` is never imported or changed.
Out-of-range values are clamped and the clamp is reported.

The tutorial's Speech step uses the same apply path (`--yes` with the localized summary).
With `--yes`, gorca writes `~/.config/gorca/gorca.toml.bak-import-<UTC date>` (mode 0600 when
new), keeps comments and unknown keys, validates the result with the normal config loader
(schema stays 12), replaces the file atomically and records `imported_from = "orca"` and the date
in `onboarding.toml`. A field you already customised is marked `overwrite` and only changed
after confirmation. Missing, unreadable, oversized or malformed files, invalid or newer-schema
gorca config, and `--dry-run --yes` together fail closed with one diagnostic and no change to
gorca config, backup files or Orca's file. The summary follows `[speech] language` / `LANG`
(English or Russian).

## GNOME screen-reader switch takeover

Takeover makes the standard GNOME screen-reader switch start gorca for your user. It is
**per-user and reversible**:

```sh
gorca takeover status    # marker, mode (system/portable), dispatcher, diversion, autostart files
gorca takeover enable    # write ~/.config/gorca/takeover-enabled (no root)
gorca takeover disable   # remove the marker; Orca is used again on the next switch start
```

- **How it works on the Debian package (`mode = system`):** the package installs a diverted
  `/etc/xdg/autostart/orca-autostart.desktop` whose `Exec` points at
  `/usr/libexec/gorca/screen-reader-autostart`; Orca's original file is preserved as
  `orca-autostart.desktop.gorca-diverted` by `dpkg-divert`. With no marker the dispatcher
  `exec`s Orca exactly as before. With the marker present it stops only our
  `gorca-fallback.service` if active, clears the start limit, starts `gorca.service` and stays
  in the foreground while the unit runs; on switch-off or logout (`SIGTERM`/`SIGINT`/`SIGHUP`),
  it stops only our units.
- **How it works on a portable install (`mode = portable`):** `enable` writes
  `~/.config/autostart/orca-autostart.desktop` with `Hidden=true` and a matching
  `gorca-autostart.desktop` entry pointing at the installed dispatcher; `disable` removes both
  only if they carry gorca's marker. There is no `dpkg-divert` on a portable install, so run
  `gorca takeover disable` **before** deleting the files.
- **Uninstall restores Orca:** `apt remove`/`purge` reverses the diversion after removing the
  package file, so Orca's original autostart entry returns byte-identically even if the marker
  was never removed.
- **One reader at a time:** gorca never stops, kills or replaces a running Orca. If you switch
  from Orca manually, turn Orca off first, then start gorca; to go back, stop gorca (`Super+Alt+G`
  or the switch) and start Orca normally. Never use `orca --replace` (it kills every `orca`
  process).
- **Crash fallback:** after three failed starts in 60 s, `gorca-fallback.service` announces once
  and starts Orca without `--replace`. Pressing Super+Alt+G while the fallback is active stops
  that unit only and returns to gorca; toggling the GNOME switch off and on also returns cleanly.
- **Scope:** the P-15 verification was done in a private headless session on Debian 13, GNOME
  Shell 48.7, gnome-session 48.0, systemd 257.13 and Orca 48.1. GNOME Shell 49 compatibility is
  unverified; the helper extension metadata lists Shell 48 only.

## Key-map basics

gorca uses its own command IDs (for example `info.where_am_i`, `browse.elements_list`) layered
over a shipped preset and your `[keymap.*]` tables:

- **Presets:** `[keyboard] preset = "nvda"` (default) or `"orca"`; `[keyboard] layout =
  "desktop"` (default) or `"laptop"`. The shipped files are
  `crates/gorca-config/presets/{nvda,orca}-{desktop,laptop}.toml` plus the shared
  `braille.toml`.
- **gorca modifier:** `Insert`, `KP_Insert` and `Caps_Lock` by default
  (`[keyboard] modifiers`). `caps_lock_layout_guard = true` drops Caps Lock as a modifier when it
  switches keyboard layouts.
- **Common NVDA desktop bindings:** `gorca+Tab` where am I; `gorca+Up` current line;
  `gorca+Down` say all; `gorca+F7` elements list; `gorca+Space` toggle browse/focus mode;
  `gorca+1` learn mode (speak a command's description); `gorca+Ctrl+F` find; `gorca+Ctrl+,`
  settings window; keypad `kp_*` keys for review and object navigation; `gorca+Q` quit.
- **Global system shortcut:** **Super+Alt+G** starts/stops gorca (the GNOME custom keybinding
  installed by the package/installer).
- **Contexts:** `global`, `focus`, `browse`, `review`, `chooser`, `prompt` and `map`. A binding
  is refused in a context the command does not allow.
- **Learning and discovery:** `input.command_list` lists every command with its description and
  current binding; learn mode speaks the description of the command under your chord. The full
  list is in [commands.md](commands.md) and `gorca ctl commands list`.
- **Binding your own:** edit `[keymap.<context>]` in `gorca.toml` or run, for example,
  `gorca ctl commands bind focus "gorca+alt+shift+n" notifications.list`. The presets bind the
  quick-access preview commands in focus/browse/review (`gorca+alt+c/l/a/r/m/s/e/g`) and
  `map.open`/`map.source` on
  `gorca+alt+shift+m`/`s`; Map navigation has defaults in `[keymap.map]` including
  `map.exit` on `q`. Override or unbind them in a context they allow. A user-bound chord is
  grabbed only while the feature's kill-switch is on, and reaches the application while it
  is off.

## Braille helper notes

Braille is optional and does not block speech. The daemon is a static binary, so braille
translation and BrlAPI run in a small host-glibc helper, `gorca-braille-helper`:

- **Packages:** the Debian `gorca-braille-helper` package provides
  `/usr/libexec/gorca/gorca-braille-helper`; a portable install has it under
  `<prefix>/libexec/gorca/` or beside `gorca`. The daemon looks at `GORCA_BRAILLE_HELPER`,
  then beside the executable, then `<prefix>/libexec/gorca/gorca-braille-helper`.
- **Runtime libraries:** a running BrlAPI server with a display (usually `brltty`) and the
  libraries `libbrlapi0.8` (or `brltty`), `liblouis20` and `liblouis-data`. These are
  Recommends/Suggests, never hard dependencies; install them with
  `sudo apt install --no-install-recommends libbrlapi0.8 liblouis20 liblouis-data` (plus
  `brltty` if needed).
- **Enable:** set `[braille] enabled = true` and restart, or use
  `gorca ctl set braille.enabled true` where available. Without the helper or the libraries,
  braille reports Unavailable and speech and everything else keep working; the helper is
  restarted after a crash or stall (50→500 ms backoff).
- **Keys and privacy:** display keys use `brl+<key>` chords in the same keymap tables; secret
  text never reaches the helper, its cache, logs, diagnostics or speech. See
  [braille.md](braille.md) for tables, status cells, routing keys and troubleshooting.

## Optional 0.9 preview surfaces

The 0.9a–0.9c adaptive layers, representation/related/summaries, content/experience maps and
plugin hints are **on by default** from schema 13, restart-scoped and forced off in safe mode;
each `[experimental]` key is a `false` kill-switch. Preview commands are bound in focus, browse
and review, and map mode has defaults in `[keymap.map]` active only while the map is open:

- **Experience model and experience map:** `experimental.experience_model` and
  `experimental.experience_map` are active from 0.9.0 (GRU `gorca.exp.v2` checkpoint, local
  text-free replay, validation rollback, and a context SOM over experience features). See
  [adaptive-layers.md](adaptive-layers.md).
- **Full map mode:** `map.open`, `map.move_up/down/left/right`, `map.zoom_in/out`,
  `map.members_next/prev`, `map.activate`, `map.where`, `map.lens`, `map.focus`, `map.exit` and
  `map.source` (choose content or experience map when both are ready) navigate content and
  experience maps. `browse.experience_map` opens the experience map chooser.
- **Learned v2, gist, grouped Related and hints:** `gorca.weights.v2` packs, `similarity.v4`,
  deterministic Louvain/structural grouping in Related, `browse.gist` extractive summaries
  (requires `representation + related + summaries`) and advisory plugin hints in elements and
  suggestions. `gorca weights verify` now prints the actual pack format (`gorca.weights.v1` or
  `gorca.weights.v2`). Attention tensors in the v2 pack are identity `W` and zero `a` (uniform
  neighbour attention); attention training is deferred.
- **Weights packs:** no qualified weights pack is bundled. The 0.8.1 real-corpus candidate
  remains opt-in and manual; `learned_weights` stays off by default. Verify a pack with
  `gorca weights verify PATH --json`.
- **Kill-switches:** set any `[experimental]` key to `false` to turn that layer off; safe mode
  forces every preview layer off without changing the file. The blind-user study protocol is in
  [`docs/plan/study-protocol.md`](../plan/study-protocol.md).

## Next steps and troubleshooting

- [Installing gorca](install.md) — apt repository, keyring, migration from 0.8.1, portable
  bundle, uninstall.
- **After an upgrade:** run `gorca doctor`; it reports a pending restart, first-party add-on
  pin mismatches and leftover `/usr/local/bin/gorca`, user units or duplicate Shell extension
  copies without stopping anything. `gorca help` opens this guide offline.
- [gorca command reference](commands.md) — every bindable command and CLI subcommand.
- [Configuration reference](../config-reference.md) — every setting and its default.
- [Adaptive layers](adaptive-layers.md), [representation](representation.md),
  [content backend](content-backend.md), [braille](braille.md), [profiles](profiles.md),
  [mouse](mouse.md), [sources](sources.md).
- **Diagnostics:** `gorca diag [--out PATH]` writes a local, redacted bundle (nothing is
  uploaded); `gorca+Ctrl+D` writes one to `~/.local/state/gorca/diag/`. `gorca safe-mode
  status|on|off` shows or sets the safe-mode marker; safe mode starts without extensions,
  add-ons or user settings and announces it once. See
  [`docs/platform/supervision.md`](../platform/supervision.md).
- **Offline docs:** the `gorca-doc` package installs the HTML guide at
  `/usr/share/doc/gorca-doc/html/en/index.html` and `.../ru/index.html`; the manual page is
  `man gorca` (from `gorca --help`).
