# Installing gorca (0.11.0)

The 0.11.0 early-alpha feature release (2026-12-25) adds the opt-in W-2 Web Bridge
(first-party `gorca-web` extension, static-musl `gorca-webbridge` native host and daemon bridge
actor, `gorca webbridge install|uninstall|status`), schema 14 `[webbridge] enabled = false`, WIT
0.12 / manifest 4 with the virtual checkable control (`show = checkbox`), terminal/desktop
representation fixes and `browse.map` in focus, on top of the 0.10.0 feature set (schema 13
defaults-on with kill-switches, universal representation coverage/cache, NVDA M7
quick-navigation/info commands, Telegram Web fixes, W-1/W-0, ADR-0040) and the 0.10.1 test-only
fix-forward patch. It provides **Debian packages and an apt repository build** on top of
the portable static-musl bundle introduced in 0.9.0. On Debian 13 (trixie) with GNOME 48, install from the gorca apt repository
once the owner has signed and published it, or install the unsigned `.deb` release assets
directly; on other x86_64 distributions, use the portable tarball. Both install the daemon,
the host-glibc braille helper sidecar, the Web Bridge host and extension assets, the WASM
extensions, the pinned first-party plugin
packages, the settings app, the GNOME Shell helper extension, the systemd user units, the
`gorca(1)` manual page and the offline `gorca-doc` guide. The Debian package also carries the
reversible GNOME screen-reader switch takeover files; the portable installer relies on an
explicit `gorca takeover enable` per-user mask.

The first-run guide, takeover/Orca-import walkthrough, key-map basics and braille helper notes
are in [Getting started with gorca](getting-started.md). Every command and CLI subcommand is in
[gorca command reference](commands.md), and settings are in
[`docs/config-reference.md`](../config-reference.md).

Supervision details, exit codes and the state layout are in
[`docs/platform/supervision.md`](../platform/supervision.md). The Shell helper contract is in
[`docs/platform/org.gorca.ShellHelper.md`](../platform/org.gorca.ShellHelper.md).

Supervision details, exit codes and the state layout are in
[`docs/platform/supervision.md`](../platform/supervision.md). The Shell helper contract is in
[`docs/platform/org.gorca.ShellHelper.md`](../platform/org.gorca.ShellHelper.md).

## Debian packages and apt repository

Six packages are built from one source package (`gorca`, `gorca-braille-helper`,
`gorca-webbridge`, `gorca-settings`, `gorca-doc`, `gorca-archive-keyring`). `gorca-webbridge` is
the optional Web Bridge native host and extension assets (see [Web Bridge](webbridge.md) for the
explicit `gorca webbridge install` step; `gorca` recommends it and it has no maintainer scripts
or profile edits). The published 0.10.1 release remains five packages. The repository layout, build pipeline and
owner signing procedure are in [`docs/release/apt-repo.md`](../release/apt-repo.md) and
[`docs/release/debian.md`](../release/debian.md). The recommended public repository is the
GitHub Pages `apt-repo` branch; the owner signs the staging tree offline with the archive key
before publishing the `apt-repo` branch (no signing key is stored in the repository or CI).

**Keyring.** Install the owner's public key package from the repository (or download
`gorca-archive-keyring.asc`/`.gpg` and verify the fingerprint out of band). The key's UID and
fingerprint are published in the release notes for the tag; the key ceremony is an owner step
and the 0.11.0 staging is unsigned until the owner signs it. Never use `apt-key` or
`[trusted=yes]`.

```sh
# after the signed repository is published at https://ravino.github.io/gorca/apt
sudo apt install gorca-archive-keyring
sudo tee /etc/apt/sources.list.d/gorca.sources >/dev/null <<'SRC'
Types: deb
URIs: https://ravino.github.io/gorca/apt
Suites: trixie
Components: main preview
Signed-By: /usr/share/keyrings/gorca-archive-keyring.gpg
SRC
sudo apt update
sudo apt install gorca
```

Prefer the classic one-line form on older apt versions:

```text
deb [signed-by=/usr/share/keyrings/gorca-archive-keyring.gpg] https://ravino.github.io/gorca/apt trixie main
# add this line too to opt into release candidates and prereleases:
deb [signed-by=/usr/share/keyrings/gorca-archive-keyring.gpg] https://ravino.github.io/gorca/apt trixie preview
```

`main` is for stable tags and carries `0.11.0-1` (`0.10.1-1`, `0.10.0-1`, `0.9.3-1`, `0.9.2-1`, `0.9.1-1` and `0.9.0-1` remain on the
immutable 0.10.1, 0.10.0, 0.9.3, 0.9.2, 0.9.1 and 0.9.0 releases); `preview` carries `-rc`/`-beta`/`-alpha` versions. `apt install`
installs and enables nothing at login: it copies the files, does not start the reader, does not
enable the user units and does not change GNOME's screen-reader GSetting. Start or stop gorca
with **Super+Alt+G** or the user unit, and opt into the GNOME switch takeover per user with
`gorca takeover enable` (see [Getting started](getting-started.md#gnome-screen-reader-switch-takeover)).

Package contents (see `docs/release/debian.md` for the complete list):

| Package | Architecture | Contents |
|---|---|---|
| `gorca` | amd64 | `/usr/bin/gorca` (unpacked static-musl, no UPX), `/usr/bin/gorca-toggle`, `/usr/bin/gorca-fallback`, `/usr/libexec/gorca/screen-reader-autostart`, the diverted `/etc/xdg/autostart/orca-autostart.desktop`, extensions, first-party add-ons, cue sounds, user units, udev rule, system-wide Shell helper extension, `gorca(1)` manual page and licence notices |
| `gorca-braille-helper` | amd64 | `/usr/libexec/gorca/gorca-braille-helper` (host-glibc dynamic ELF, `libc6 >= 2.39`) |
| `gorca-webbridge` | amd64 | `/usr/libexec/gorca/gorca-webbridge` (static-musl Web Bridge native host, no `libc6` dependency, no maintainer scripts) and `/usr/share/gorca/webbridge/{chromium,firefox}/{manifest.json,background.js,content.js}` |
| `gorca-settings` | all | `gorca-settings` GTK4/libadwaita window, catalogs, desktop entry and icon |
| `gorca-doc` | all | offline accessible HTML guide under `/usr/share/doc/gorca-doc/html/{en,ru}/` (user guide, command reference, quick reference) |
| `gorca-archive-keyring` | all | the public OpenPGP archive key for apt `signed-by=` (absent from unsigned staging) |

Dependencies follow the package policy: the daemon has no `libc6` dependency; the braille helper
needs only `libc6`/`libgcc-s1`; the braille runtime libraries are Recommends/Suggests.
`gorca-doc` has no external assets or network requirement; open
`/usr/share/doc/gorca-doc/html/en/index.html` or `.../ru/index.html` in any local browser.
`man gorca` shows the CLI generated from `gorca --help` at package build time.

**Migration from a 0.8.1 `/usr/local` install.** The plain-binary installer and the Debian
package use different paths (`/usr/local/bin/gorca` and `~/.config/systemd/user/*.service`
versus `/usr/bin/gorca` and `/usr/lib/systemd/user/*.service`). Before `apt install gorca`, stop
the old install and remove it, including the per-user Shell extension copy and any user units
that would shadow the system units:

```sh
tools/install-dev.sh --system --uninstall
# verify nothing stale remains, then install from apt
```

User configuration and data (`~/.config/gorca`, `~/.local/state/gorca`, `~/.cache/gorca`,
`~/.local/share/gorca`) stay in place; the first explicit save migrates an older schema with a
`.bak-vN` backup. The deb and the portable bundle can coexist in a scratch test, but do not run
both daemons at once.

**Upgrades and uninstall.** `apt upgrade` replaces binary, extensions, first-party add-ons and
docs together; user config, plugins, trust files, weights and onboarding state are untouched and
a running daemon keeps the old binary until you restart it (`systemctl --user restart
gorca.service`). `sudo apt remove gorca` removes the files and reverses the autostart diversion,
restoring Orca's original entry byte-identically; `purge` does the same and keeps user data.
Remove the keyring package only if you remove the repository source. A removed package leaves
the per-user marker in `~/.config/gorca/takeover-enabled` harmless; delete it for a clean slate.

**Checks and limits of the 0.9d1 packaging slice.** Source-package and two-clean-build `.deb`
reproducibility were verified locally (see `docs/release/debian.md` §5), as were `verify-debs.sh`,
apt staging verification with a throwaway test key, wrong-key failure and an isolated signed
`apt-get update`. Lintian 2.122 ran locally with `--fail-on error` (exit 0, warnings only;
`docs/release/debian.md` §4). piuparts has **not** been run (documented limitation; a tag-gated
CI `lintian` job is prepared and `debian/piuparts.conf` is ready for a clean-chroot run). The full
owner key ceremony and signed publication are pending; the `.deb` set and unsigned apt staging
are attached as release assets, and no claim is made that the signed repository is live.

## Prerequisites

- GNOME Shell 48 on Wayland, systemd ≥ 254 (Debian 13 has 257; needed for `RestartMode=direct`
  and the `StateDirectory=`/`ConfigurationDirectory=`/`CacheDirectory=` unit options).
- Layout-aware quick navigation: the portable release binary links libxkbcommon 1.7.0 statically
  (no `libxkbcommon0` shared library is needed) and reads the system XKB data under
  `/usr/share/X11/xkb` at run time; install `xkeyboard-config` (present on GNOME desktops) for
  Russian and other layouts. Without that data gorca logs one warning and falls back to US-only
  quick-navigation grabs.
- A speech server: speech-dispatcher over SSIP (speech-dispatcher 0.12 on Debian 13 is the
  compatibility backend) or voicego. The Super+Alt+G toggle speaks feedback directly with
  `espeak-ng` first (`spd-say` is its fallback); the crash-handover script announces through
  `spd-say`.
- Release installs from the `.deb` or the portable bundle need none of the build prerequisites
  below. Building from source needs Rust 1.99+ with the `wasm32-wasip2` target on the build
  machine; the repository toolchain is project-local (`. ./env.sh`, see the README).
- Settings window runtime: Python 3 with PyGObject, the GTK 4.18 / libadwaita 1.7 typelibs and
  `python3-dbus`. On Debian 13 the packages are `python3-gi`, `gir1.2-gtk-4.0`,
  `gir1.2-adw-1` and `python3-dbus` (installed on Debian 13 GNOME; the settings app runs with the
  system `/usr/bin/python3`, no pip packages). The installer checks these imports before/after
  copying files and prints a clear warning with the exact apt command if one is missing; it
  **does not install packages**. `--verify` treats missing runtime dependencies as a failure.
  The Debian `gorca-settings` package declares them as `Depends`; the portable installer only
  checks them and does not run apt.
- Optional, braille output: a running BrlAPI server with a display (usually `brltty` with your
  display's driver) and the runtime libraries `libbrlapi0.8` (or the `brltty` package),
  `liblouis20` and `liblouis-data` — on Debian 13:
  `sudo apt-get install --no-install-recommends libbrlapi0.8 liblouis20 liblouis-data` (plus
  `brltty` if no BrlAPI server is installed). The bundle and installer ship the host-glibc
  `gorca-braille-helper` sidecar at `PREFIX/libexec/gorca/gorca-braille-helper`; it `dlopen`s
  those libraries at runtime, so no `-dev` packages are needed. If the helper or either library
  is missing, braille reports Unavailable and speech and everything else keep working. `gorca`
  looks for the helper via `GORCA_BRAILLE_HELPER`, beside the executable, or at
  `PREFIX/libexec/gorca/gorca-braille-helper`. See
  [`docs/user-guide/braille.md`](braille.md).
- Optional, screen access, mouse emulation, clipboard text and settings activation: the GNOME Shell
  helper extension (installed by the installer; see
  [GNOME Shell helper extension and allow-list](#gnome-shell-helper-extension-and-allow-list))
  and the udev rule in `packaging/udev/` (the installer copies the rule to
  `/etc/udev/rules.d` and reloads udev when installing there with sudo; `--no-udev` skips it).
- First-party plugin packages are built, installed and verified together with the daemon (see
  [First-party plugins](#first-party-plugins)); third-party plugins stay a manual `gorca plugin
  install` step.

## Build

```sh
. ./env.sh
make release        # plugins -> plugins/dist + plugins/pins.txt, extensions -> target/release/extensions,
                    # then daemon -> target/release/gorca
```

`make release` runs `tools/build-plugins.sh` (all `plugins/*/Cargo.toml` as `wasm32-wasip2`
components in `plugins/dist/<id>/`) first, then `cargo xtask build-ext`, then the release daemon,
so a regenerated `plugins/pins.txt` is compiled into the same binary. If you edit a plugin and
build it by hand, run `tools/build-plugins.sh` (or `make plugins`) and rebuild the daemon before
installing: the installer refuses a package whose digest differs from `plugins/pins.txt`, and
refuses a daemon whose compiled-in pins differ from the installed packages.

The braille helper is a host-glibc dynamic binary (`x86_64-unknown-linux-gnu`), never static
musl: the static release daemon cannot `dlopen` glibc `libbrlapi`/`liblouis`. `tools/install-dev.sh`
builds it for the host glibc target from this tree when it is not already present (or use
`--braille-helper PATH` / `GORCA_BRAILLE_HELPER_BIN` to supply one, `--no-braille-helper` to
skip it). The release bundle builds and ships it under `libexec/gorca/` automatically.

When updating an existing installation across an extension interface bump (`gorca:ext` version),
rebuild the WASM extensions and reinstall them (`make release` or `cargo xtask build-ext`, then
`tools/install-dev.sh --system`). The daemon refuses components built for an older interface (for
example `gorca:ext@0.4.0` under a `gorca:ext@0.5.0` host) and names `cargo xtask build-ext` in the
warning; running the new binary with stale installed components leaves the Shell and terminal
policies unloaded.

## Install

Run as your normal user (the script uses `sudo` only for root-owned destinations; user units, the
Shell helper extension and the GNOME keybinding are written as you). Preview first, then install:

```sh
tools/install-dev.sh --system --dry-run
tools/install-dev.sh --system
```

`--bin PATH` installs another release build (`GORCA_BIN` is the environment equivalent);
`--ext-src DIR` selects the extensions directory (`GORCA_EXT_SRC`), default
`target/release/extensions`; `--plugin-src DIR` selects the first-party plugin package directory
(`GORCA_PLUGIN_SRC`), default `plugins/dist`.

The installer validates every first-party plugin package in `plugins/dist` against the repo pin
list before installing anything: the package digest must equal its `plugins/pins.txt` entry, every
package directory in the source must be pinned, and the daemon binary being installed must embed
the same pin line. A missing package, an unpinned package, a digest mismatch or a stale binary is
a hard error naming `tools/build-plugins.sh` / `make release`. It then atomically replaces
`/usr/lib/gorca/addons` with exactly the pinned packages (directories 0755, files 0644,
root-owned when installed system-wide) and verifies the installed copies again. The first-party
packages are read by the daemon only at startup, so restart gorca after installing or upgrading
them (see [First-party plugins](#first-party-plugins)).

The installer is idempotent (rerunning it replaces the installed files atomically). It **never
starts, stops or restarts gorca, Orca or any other process**, and never enables the units at
login. If `gorca.service` is already running, restart it yourself to pick up the new files:

```sh
systemctl --user daemon-reload
systemctl --user restart gorca.service     # or press Super+Alt+G twice
```

Default destinations:

| Path | Mode | What |
|---|---|---|
| `/usr/local/bin/gorca` | 0755 | the daemon and identity helper (one binary, copied atomically from the release build) |
| `/usr/local/libexec/gorca/gorca-braille-helper` | 0755 | host-glibc braille helper sidecar (`dlopen`s `libbrlapi`/`liblouis` at runtime; optional; `--no-braille-helper` skips) |
| `/usr/local/bin/gorca-toggle` | 0755 | Super+Alt+G toggle (stops/starts our units only) |
| `/usr/local/bin/gorca-fallback` | 0755 | crash-loop handover script (`OnFailure=` of `gorca.service`) |
| `/usr/local/bin/gorca-fallback.sh` | 0755 | alias of the same script under its source name |
| `/usr/local/bin/gorca-settings` | 0755 | settings window launcher (system `/usr/bin/python3`, PyGObject only) |
| `/usr/local/lib/gorca/extensions/` | 0755/0644 | `ext-gnome-shell`, `ext-vte` WASM components with their `i18n/{en,ru}.msg` |
| `/usr/lib/gorca/addons/<id>/` | 0755/0644 | first-party plugin packages pinned in `plugins/pins.txt` (root-owned; `--addons-dir` overrides; `--no-plugins` skips) |
| `/usr/local/lib/gorca/settings/` | 0755/0644 | `gorca-settings` Python app, `i18n/{en,ru}.msg`, `org.gorca.Control1.xml` |
| `/usr/local/share/applications/org.gorca.Settings.desktop` | 0644 | settings app grid entry (`org.gorca.Settings`, `Exec=gorca-settings`; `DBusActivatable=false`, no `.service` file) |
| `/usr/local/share/icons/hicolor/scalable/apps/org.gorca.Settings.svg` | 0644 | scalable settings icon (`Icon=org.gorca.Settings`) |
| `/usr/share/gorca/sounds/default/` | 0644 | default cue sound theme (71 `.wav` files; `--sound-dir` overrides) |
| `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules` | 0644 | optional idle-state lease rule for plugins (`--no-udev` skips; reload udev) |
| `~/.config/systemd/user/gorca.service` | 0644 | main unit (`Type=notify`, watchdog, sandbox, start limit) |
| `~/.config/systemd/user/gorca-identity.service` | 0644 | application identity helper (outside the sandbox; no `MemoryDenyWriteExecute` because the release binary is UPX-packed) |
| `~/.config/systemd/user/gorca-fallback.service` | 0644 | started only by `OnFailure=` after a crash loop |
| `~/.local/share/gnome-shell/extensions/gorca-helper@gorca/` | 0755/0644 | GNOME Shell helper extension (production copy, no `.dev` marker; `--no-extension` skips) |
| GNOME custom keybinding | — | `Super+Alt+G` → `/usr/local/bin/gorca-toggle` |

The sound theme default stays `/usr/share/gorca/sounds/default` regardless of `--prefix`, because
that is where the daemon looks (alongside `$XDG_DATA_HOME/gorca/sounds/default`,
`--sound-theme=DIR` and `GORCA_SOUND_THEME`). Use `--sound-dir` to place it elsewhere; set
`GORCA_SOUND_THEME` or `--sound-theme` in `gorca.toml` if the daemon should read a non-standard
path. The first-party addons directory default stays `/usr/lib/gorca/addons` regardless of
`--prefix`, because that is the daemon's compiled default first-party directory; use
`--addons-dir DIR` to place it elsewhere (for scratch tests).

Options: `--prefix DIR` (default `/usr/local`), `--bin PATH`, `--braille-helper PATH`,
`--no-braille-helper`, `--ext-src DIR`, `--plugin-src DIR`,
`--addons-dir DIR`, `--build-plugins`, `--unit-dir DIR`,
`--udev-dir DIR`, `--sound-dir DIR`, `--settings-lib DIR`, `--desktop-dir DIR`, `--icon-dir DIR`,
`--extension-dir DIR`, `--bin-dir DIR`, `--lib-dir DIR`, `--no-udev`, `--no-extension`,
`--no-plugins`, `--no-keybinding`, `--no-systemctl`, `--no-sudo`, `--dry-run`, `--verify`,
`--uninstall`, `--help`. `--build-plugins` runs `tools/build-plugins.sh` before installing (it
does not rebuild the daemon; if it changes `plugins/pins.txt`, rebuild the daemon before the
install so the pin check passes). `GORCA_BRAILLE_HELPER_BIN` is the installer's source override
for the braille helper; the daemon's runtime override stays `GORCA_BRAILLE_HELPER`. `GORCA_PYTHON`
selects the interpreter used for the settings dependency probe (default `/usr/bin/python3`).

The units are installed but **not enabled at login**. Start and stop gorca with **Super+Alt+G**
or `systemctl --user start gorca.service` / `systemctl --user stop gorca.service`.

## GNOME Shell helper extension and allow-list

The helper extension (`gorca-helper@gorca`, ShellHelper v4) provides in-memory screen crops,
window geometry, pointer emulation, settings activation and opt-in clipboard text access
(`SetClipboardText`, `GetClipboardText`, `ClipboardOwnerChanged`; UTF-8 text up to 4 MiB). The
installer copies the production extension files (no `.dev` marker) to
`~/.local/share/gnome-shell/extensions/gorca-helper@gorca/`.

GNOME Shell scans extensions **only at startup**: log out and back in once, then enable it (if
user extensions are disabled on your account, turn them on first):

```sh
gsettings get org.gnome.shell disable-user-extensions     # if true:
gsettings set org.gnome.shell disable-user-extensions false
gnome-extensions enable gorca-helper@gorca
```

If you upgraded or reinstalled an extension that was already enabled (for example from ShellHelper
v3 to v4), Shell keeps running the old code until it is reloaded: disable and re-enable the
extension, or log out and back in (next login). Then restart `gorca.service` if it is running so
the daemon reloads the matching ShellHelper client:

```sh
gnome-extensions disable gorca-helper@gorca && gnome-extensions enable gorca-helper@gorca
systemctl --user restart gorca.service     # if currently running
```

The helper denies every caller until an allow-list entry exists. The installer prints the exact
rule for your installed path and user id, but **does not write the allow-list itself**: the
capabilities are opt-in and the file decides what gorca may call. Choose one location:

- `/etc/gorca/shell-helper.json`, root-owned (authoritative if present; preferred), or
- `~/.config/gorca/shell-helper.json`, owned by you, mode `0600` (not group/world-writable).

Both entries require the executable **and** the full systemd cgroup path. For a normal
`gorca.service` in a user session with uid `1000` (replace with `id -u`):

```json
{"allowed":[{"exe":"/usr/local/bin/gorca","cgroup":"/user.slice/user-1000.slice/user@1000.service/app.slice/gorca.service","caps":["capture","pointer","activate","clipboard"],"apps":["org.gorca.Settings.desktop"]}]}
```

- `caps`: `capture` (screen crops), `pointer` (mouse emulation), `activate` (launch/raise
  `org.gorca.Settings`), `clipboard` (v4 virtual clipboard text: read/write UTF-8 text up to
  4 MiB and receive `ClipboardOwnerChanged`). Omit `pointer` if mouse emulation is not wanted,
  or `clipboard` if clipboard text access is not wanted; a rule without `capture` denies crops;
  the first matching rule decides and later rules are not merged.
- `apps`: desktop ids the rule may activate; `org.gorca.Settings.desktop` is the settings window.
- Check the real cgroup path with
  `systemctl --user show -p ControlGroup gorca.service` while the service is running; it has the
  form `/user.slice/user-<uid>.slice/user@<uid>.service/app.slice/gorca.service`.
- The helper re-reads the file when its mtime changes; key or pointer calls are refused at once
  if the file becomes unsafe. gorca works without the helper (capture, pointer emulation,
  clipboard text and helper activation are unavailable).

## First-party plugins

The installer installs and verifies every first-party plugin package pinned in `plugins/pins.txt`
(currently `gorca.telegram-web` and the data-only `gorca.system-scopes`) into
`/usr/lib/gorca/addons/<id>/`. The Telegram Web package is a WebAssembly component
(`manifest.toml`, `plugin.wasm`, catalogs); `gorca.system-scopes` is a K0 data package
(`manifest.toml`, `scopes.toml`, no component) that the daemon needs for application-scoped
plugins and the system-scope classifier. Packages are validated against their pins before
copying, installed atomically with world-readable modes (0755 directories, 0644 files,
`root:root`), and their installed digests are checked again before the installer exits.
`--verify` checks that each pinned package exists, its digest matches the pin, the daemon binary
embeds the pin, the files are readable and not group/world-writable (root-owned under the default
addons directory), and that the addons directory holds only pinned packages.

Keep old packages and backups **outside** `/usr/lib/gorca/addons` (for example
`/usr/lib/gorca/<id>.bak-<date>`): the daemon scans every subdirectory with a `manifest.toml`, so
a `.bak` directory left inside the addons directory would itself be parsed and refused. Private
third-party packages in `~/.local/share/gorca/plugins/` are not touched by the installer.

First-party packages are read only at daemon startup; after installing or upgrading them, restart
gorca (Super+Alt+G twice or `systemctl --user restart gorca.service`). Plugins are enabled by
default (`[plugins] enabled = true` from schema 13), so installed pinned first-party packages load
out of the box; set `enabled = false` in `gorca.toml` to turn the plugin runtime off. A fresh
profile has no `[plugins]` section and uses the default. `gorca plugin list --json` shows the
installed first-party packages; a private-session daemon log shows
`plugin loaded id=gorca.telegram-web tier=FirstParty` when it is accepted. `gorca plugin pins`
prints both compiled-in first-party pins; the installer uses it to verify UPX-packed binaries,
whose pin text is not visible to `grep`.

## Settings window and live control

Launch the settings window with `gorca settings`, `gorca-settings`, the "gorca Settings" app grid
entry, or `gorca+ctrl+comma` (`settings.open` in the shipped presets). `gorca settings [page]`
prefers the GNOME Shell helper (`ActivateApp`), which raises an existing window and gives a new one
an activation token, and falls back to spawning `gorca-settings` directly with any inherited
`XDG_ACTIVATION_TOKEN`. The desktop entry is not D-Bus activated (`DBusActivatable=false`, no
`org.gorca.Settings.service` is installed), so a plain launch always starts the launcher; a second
`gorca-settings --page X` (or `gorca settings X`) forwards the page to the running instance.
Raising an already running window through the GNOME Shell helper requires the `activate` cap and
`org.gorca.Settings.desktop` in the rule above; without it the window still opens directly but is
not raised over the current window.

Both the window and `gorca ctl ...` edit the running daemon through `org.gorca.Control1`: settings
are session deltas applied live and written only by Save/Revert, while dictionaries, symbols,
keymaps and `extensions.disabled` are immediate content writes that take effect through the
watcher reload (extension enable/disable needs a restart). `gorca config check` and `gorca dict`
remain available offline. See [`docs/config-reference.md`](../config-reference.md#live-settings-keymaps-and-content-edits).

## Verify

```sh
gorca --version
tools/install-dev.sh --system --verify
systemd-analyze --user verify ~/.config/systemd/user/gorca.service \
    ~/.config/systemd/user/gorca-identity.service \
    ~/.config/systemd/user/gorca-fallback.service
systemctl --user start gorca.service      # or press Super+Alt+G
systemctl --user status gorca.service
gorca safe-mode status
gorca takeover status
```

For a Debian package install, also check the package and keyring:

```sh
dpkg -l gorca gorca-braille-helper gorca-settings gorca-doc gorca-archive-keyring
apt-cache policy gorca
man gorca
test -f /usr/share/doc/gorca-doc/html/en/index.html && test -f /usr/share/doc/gorca-doc/html/ru/index.html
```

`--verify` is read-only and checks installed files and modes (binary, scripts, braille helper
0755 and dynamic glibc ELF, settings app, desktop entry keys, icon, WASM extensions, 71 cue
sounds), the three unit files (`ExecStart`
paths and `systemd-analyze --user verify`), the udev rule, the helper extension (files, uuid, no
`.dev` marker), the Super+Alt+G keybinding, the settings Python runtime dependencies, and the
first-party plugin packages (existence, digest equals `plugins/pins.txt`, daemon binary embeds
the pin, readable/non-writable root-owned files, only pinned packages in `/usr/lib/gorca/addons`
with no `.bak` entries). Pass
the same `--prefix`, `--bin-dir`, `--lib-dir`, `--addons-dir`, `--unit-dir`, `--udev-dir`,
`--sound-dir`, `--extension-dir`, `--no-udev`, `--no-extension`, `--no-plugins` and
`--no-keybinding` options used for the install. Exit code 0 means every check passed; 1 lists
each failure.

The first start creates `~/.local/state/gorca/` (`session.toml`, `ext-settings.toml`,
`counters.toml`, `crash/`, `diag/`), `~/.config/gorca/` and `~/.cache/gorca/`. Existing
`~/.config/gorca/gorca.toml` from an older schema is migrated on the first explicit save (the
original is kept as `gorca.toml.bak-vN`).

## Orca coexistence and the crash-loop fallback

- **gorca never stops, kills or replaces a running Orca.** With `--impersonate-orca` it requests
  `org.gnome.Orca.KeyboardMonitor` in queued mode and owns it only when nobody else does. If you
  switch from Orca, turn Orca off yourself first (for example with its shortcut), then start
  gorca. To switch back, stop gorca and start Orca normally. Never use `orca --replace`: it sends
  SIGKILL to every `comm=orca` process.
- **Do not stop gorca with `kill -9`.** The unit keeps `RestartPreventExitStatus=SIGKILL`: a
  SIGKILL (operator kill, OOM, Orca `--replace`) leaves the unit failed and lets
  `gorca-fallback.service` run. Use Super+Alt+G or `systemctl --user stop gorca.service`.
  SIGTERM/SIGINT is the graceful stop (`session.toml` becomes `stopped`, exit 0).
- **Crash-loop handover.** `gorca.service` allows three starts per 60 s (normal, normal restart,
  safe-mode restart). If the third start also fails, the start limit is hit and
  `gorca-fallback.service` starts `gorca-fallback`: it announces once through
  `notify-send`/`spd-say` and `exec`s Orca **without `--replace`**. If an Orca is already running,
  it is left alone; no process is ever killed by name. The spoken handover line is not governed
  by `report.*` and is not localized in 0.1.
- **Toggle from the handover.** Pressing Super+Alt+G while `gorca-fallback.service` is active
  stops **that unit only** (ours), clears the start-limit state with
  `systemctl --user reset-failed gorca.service` and starts `gorca.service` again. An Orca
  started outside the fallback unit is never touched; gorca then queues for the monitor name.
- **Safe mode.** After two unclean starts in 60 s (or with `--safe-mode`/`GORCA_SAFE_MODE=1`, or
  `gorca safe-mode on`), gorca starts without extensions, plugins and user settings and announces
  it once. Safe mode is sticky across clean restarts. Leave it with `gorca safe-mode off` or
  `gorca+Ctrl+Shift+D` (which exits 75 and restarts normally). Because the start-limit counter
  counts every start, the leave path clears it with `systemctl --user reset-failed gorca.service`
  first; a bare exit 75 at the start limit would hit `start-limit-hit` and start the fallback
  (verified on systemd 257).
- **Diagnostics.** `gorca diag [--out PATH] [--no-journal]` writes a
  local, redacted `.tar.zst` bundle (nothing is uploaded); the command `gorca+Ctrl+D` writes one
  to `~/.local/state/gorca/diag/` and announces the path. See
  [`docs/platform/supervision.md`](../platform/supervision.md) §6.
- **`disabled_quirks`** is not implemented in 0.1; safe mode is the escape hatch for a crashing
  extension or add-on. The diagnostics bundle lists quirk profiles and rule names.

## GNOME screen-reader switch takeover and Orca import

The Debian `gorca` package ships `/usr/libexec/gorca/screen-reader-autostart` and the diverted
`/etc/xdg/autostart/orca-autostart.desktop`, so takeover works after one `gorca takeover enable`.
A portable install needs the dispatcher under `/usr/local/libexec/gorca/` (or
`GORCA_TAKEOVER_DISPATCHER`); without one, `gorca takeover enable` fails closed. Nothing here
changes the GNOME screen-reader GSetting: gorca never writes `screen-reader-enabled`. The
step-by-step walkthrough is in [Getting started](getting-started.md#gnome-screen-reader-switch-takeover).

- **Takeover is per user and reversible.** The package ships
  `/etc/xdg/autostart/orca-autostart.desktop` pointing at
  `/usr/libexec/gorca/screen-reader-autostart` and diverts Orca's original file with
  `dpkg-divert` to `orca-autostart.desktop.gorca-diverted`. Installing the package alone changes
  nothing: without `~/.config/gorca/takeover-enabled` the dispatcher `exec`s Orca as before.
- **Enable, check, disable.**
  ```sh
  gorca takeover enable    # write ~/.config/gorca/takeover-enabled (no root)
  gorca takeover status    # marker, mode (system/portable), dispatcher, diversion, autostart files
  gorca takeover disable   # remove the marker; Orca returns on the next switch start
  ```
  On a packaged install (`mode = system`) `enable` also removes only our stale portable files.
  On a portable install it writes `~/.config/autostart/orca-autostart.desktop` (`Hidden=true`
  mask) and `gorca-autostart.desktop` pointing at the installed dispatcher. `disable` removes
  both of those files only if they carry our `X-GORCA-Takeover=true` marker; foreign files are
  left untouched with a warning.
- **Handover and crash fallback.** With the marker present the dispatcher runs
  `systemctl --user daemon-reload`, stops `gorca-fallback.service` if it is active (the fallback
  unit owns the Orca it started), clears the start limit with
  `systemctl --user reset-failed gorca.service`, starts `gorca.service`, and stays in the foreground
  while the unit runs. On `SIGTERM`/`SIGINT`/`SIGHUP` (switch off or logout) it stops only our
  units. A crash-loop fallback Orca is still owned by `gorca-fallback.service`; returning via the
  switch or Super+Alt+G stops that unit first. No process is ever signalled by name, and an Orca
  started manually outside our units is left alone. If the start limit is hit, the dispatcher
  exits; toggling the GNOME switch off and on restarts gorca cleanly.
- **Uninstall restores Orca.** `apt remove`/`purge` reverses the `dpkg-divert` after removing the
  package file, so Orca's original autostart entry returns even if the marker was never removed.
  For a portable install, run `gorca takeover disable` before deleting the files (otherwise the
  user mask remains and hides Orca).
- **Read-only Orca settings import.** Orca 48.1 stores its settings in
  `~/.local/share/orca/user-settings.conf` as JSON. gorca reads that file read-only (1 MiB cap)
  and maps the supported subset: speech rate, pitch, volume/gain and voice family name,
  punctuation level, capitalization style, key/character/word echo, and keyboard desktop/laptop
  layout to the Orca keymap preset. All other keys, Orca keybindings and pronunciations are
  reported as skipped; `orcaModifierKeys` is never imported or changed. Out-of-range values are
  clamped and reported.
  ```sh
  gorca import-orca --dry-run   # print the mapping and skipped keys; writes nothing
  gorca import-orca --yes       # apply after confirmation
  ```
  `--yes` writes a backup `~/.config/gorca/gorca.toml.bak-import-<UTC date>` (0600 when new), keeps
  comments and unknown keys, validates with the normal config loader (schema stays 12), and
  records `imported_from = "orca"` and the date in `~/.config/gorca/onboarding.toml`. A field you
  already customised is marked `overwrite` and only changed with `--yes`. Missing, unreadable,
  oversized or malformed files, invalid/TOML-newer gorca config, and `--dry-run --yes` together
  fail closed with one diagnostic and no change to gorca config, backups or Orca's file. The
  summary is printed in English or Russian using `[speech] language` / `LANG`; the onboarding
  flow (0.9d3) owns speaking it and offering the import in its Speech/Keyboard steps.
- **Testing.** All takeover/import checks run only in a private headless session:
  `tests/harness/takeover/run.sh` (private HOME/XDG/buses, private dconf and nested systemd user
  manager, private-root dpkg-divert). Never enable takeover or toggle the switch on a live
  session in a test; installing/enabling on the owner's desktop is an explicit owner action.

## Uninstall

For a Debian package install:

```sh
sudo apt remove gorca             # restores Orca's original autostart entry (dpkg-divert)
sudo apt purge gorca             # same, keeps user configuration and data
```

`apt remove` reverses the autostart diversion only; user data (`~/.config/gorca`,
`~/.local/state/gorca`, `~/.cache/gorca`, `~/.local/share/gorca`) is kept. Remove the
`gorca-archive-keyring` package and the source file only if you also remove the repository.
For a portable install:

```sh
tools/install-dev.sh --system --uninstall --dry-run   # preview
tools/install-dev.sh --system --uninstall
```

Run `gorca takeover disable` before uninstalling a portable install; otherwise the per-user
autostart mask remains and hides Orca.

Uninstall stops only our three units (`gorca.service`, `gorca-identity.service`,
`gorca-fallback.service`; skipped with `--no-systemctl`), removes the installed binary, scripts,
braille helper sidecar (unless `--no-braille-helper`) and empty `libexec/gorca` directories,
settings app, desktop entry, icon, extension directory, WASM extensions, first-party plugin
packages (unless `--no-plugins`), cue sounds, udev rule
(unless `--no-udev`), units, helper extension (unless `--no-extension`) and the keybinding
(unless `--no-keybinding`/gsettings unavailable), reloads systemd/udev as needed, and removes
the now-empty install directories. It never touches Orca or any process started outside our
units, and never touches private user plugins in `~/.local/share/gorca/plugins`. Pass the same
path options (`--prefix`, `--addons-dir`, `--unit-dir`, `--udev-dir`, `--sound-dir`,
`--extension-dir`, etc.) if the install used non-default locations. User configuration and data
(`~/.config/gorca`, `~/.local/state/gorca`, `~/.cache/gorca`, `~/.local/share/gorca`,
`/etc/gorca/shell-helper.json`) are kept; remove them yourself if you want a clean slate.

## Developer install (no root)

```sh
tools/install-dev.sh
```

Installs the toggle and fallback scripts into `~/.local/bin`, the three units into
`~/.config/systemd/user` with `ExecStart` rewritten to the build binary (default
`<repo>/target/release/gorca`, or `GORCA_BIN`/`--bin`), the host-glibc braille helper beside the
binary (`--braille-helper PATH` or `--no-braille-helper`; it is built from the tree when missing),
copies the cue sounds into
`~/.local/share/gorca/sounds/default`, installs `gorca-settings` into `~/.local/bin` with its app
under `~/.local/lib/gorca/settings`, desktop entry and icon under `~/.local/share`, installs the
Shell helper extension, and registers Super+Alt+G. The binary itself stays in the build tree.
First-party plugins are built into `plugins/dist` by `make release`/`tools/build-plugins.sh`; the
dev layout skips installing them into `/usr/lib/gorca/addons` (use `--system` or pass
`--addons-dir DIR` explicitly). `--uninstall` removes it, `--verify` checks it, `--dry-run`
previews it, `--no-extension` / `--no-plugins` / `--no-keybinding` / `--no-systemctl` /
`--no-braille-helper` skip those parts. `--help` lists all options.

## Testing the installer safely

`--prefix` plus explicit directories keeps every write under one scratch tree; `--no-keybinding`
and `--no-systemctl` avoid touching the GNOME session and the user service manager, and
`--no-sudo` guarantees nothing runs as root:

```sh
T=$(mktemp -d /tmp/gorca-install-test.XXXXXX)
mkdir -p "$T/usr" "$T/units" "$T/udev" "$T/sounds" "$T/ext" "$T/addons"
common="--system --prefix $T/usr --bin target/release/gorca --ext-src target/release/extensions \
  --unit-dir $T/units --udev-dir $T/udev --sound-dir $T/sounds \
  --extension-dir $T/ext/gorca-helper@gorca --addons-dir $T/addons \
  --no-keybinding --no-systemctl --no-sudo"
tools/install-dev.sh $common --dry-run
tools/install-dev.sh $common
systemd-analyze --user verify "$T"/units/*.service
tools/install-dev.sh $common --verify
tools/install-dev.sh $common --uninstall
rm -rf "$T"
```

`make release` must have built `target/release/gorca`, `target/release/extensions` and
`plugins/dist`; the installer uses the real binary to compute package digests and checks the
package's compiled-in pin. Use `--no-plugins` (and any stub binary) only when testing a layout
without the plugin step.

`--verify` uses the same options as the install. To test the keybinding without touching the
desktop, run with a temporary `HOME`/`XDG_CONFIG_HOME` and `GSETTINGS_BACKEND=keyfile`.

## Limitations (0.11.0)

- Plugins are on by default from schema 13 (`[plugins] enabled = true`); set
  `[plugins] enabled = false` to turn them off. The plain-binary
  installer **does** install and verify the pinned first-party packages under
  `/usr/lib/gorca/addons`, and a fresh profile loads them without a `[plugins]` section.
  Third-party packages via `gorca plugin install` and packages in
  `~/.local/share/gorca/plugins` remain a manual step, require an explicit trust record and are
  never touched by the installer. Application-scoped third-party plugins also stay off any
  scope containing a terminal node (slice 12h is deferred). Extension and settings catalogs
  (`en`, `ru`) are installed with their components; plugin catalogs ship inside the plugin
  package.
- Web Bridge (0.11.0, preview, opt-in) ships the native host and gorca-web extension assets but
  never loads the extension into a browser or writes native-messaging manifests: load the
  extension explicitly and run `gorca webbridge install --browser firefox,chromium`; the
  shipped manifests allow only `https://web.telegram.org/*`. The W-2a browser-emulator E2E
  predates the must-fix round and was not rerun; `gorca doctor webbridge` and Q-7 signing are
  follow-ups, and explicit `children`/`focus-or-window`/`any` verify timeouts currently speak
  "No effect" through the shared unverified path (ADR-0040 §2.6 intended report-only timeouts).
- Braille is optional and validated on a virtual display, not yet on physical braille hardware.
  It needs the optional runtime packages `libbrlapi0.8` (or `brltty`), `liblouis20` and
  `liblouis-data` (the installer does not run apt); the host-glibc helper sidecar is installed by
  default (`--no-braille-helper` skips it). Without the helper or libraries braille reports
  Unavailable and everything else works. Real-display acceptance is the open M20 checklist
  `docs/plan/checklists/braille.md`.
- Settings runtime packages are detected, not installed automatically; the helper allow-list is
  printed, not written; the helper extension needs a logout/login before GNOME Shell loads it.
- The installer never starts, restarts, stops or enables units during install.
- `systemd-coredump` is not required and not assumed; native signal deaths and watchdog aborts
  appear as unclean exits in `session.toml` and (where gorca code ran) as crash reports.
- systemd ≥ 254 is required; Debian 13 ships 257.
- The fallback and toggle messages are not localized yet (localization comes with the
  install/onboarding slice).
- `disabled_quirks` and coredump integration are out of scope. The 0.9d4 72-hour soak and the
  security/licence audit were moved to the backlog by the owner decision of 2026-12-24 and are
  not part of 0.9.0; `LICENSE-EXCEPTION` remains a draft pending legal review.
- Lintian 2.122 ran locally for the 0.9d1 packages with `--fail-on error` (exit 0, warnings
  only); piuparts has not been run (documented limitation; CI `lintian` job prepared). The signed
  apt repository awaits the owner key ceremony; the `.deb` set and unsigned apt staging are
  release assets. No qualified weights pack is bundled (the v2 candidate stays
  local-only/unqualified); implemented preview features are on by default from schema 13 with
  `false` kill-switches (`learned_weights` stays off), and attention tensor training is deferred.
  GNOME Shell 49
  is unverified, and takeover activation on a live desktop is an owner-only action.
