# M17 slice 1: 0.1 plain-binary install/uninstall slice (2026-12-20)

Author: linux-platform-engineer. Scope: finalize the 0.1 distribution/install flow for the
plain-binary product (no apt repository, no back-compat). No live session, live gorca, live
systemd/user unit, live bus, `/usr/local` installation or `~/.config/gorca/preview.env` was
touched; all writes were in temp dirs or `tools/private-session.sh --no-display`. No crate was
edited and no cargo build was run. No commit was made.

## 1. What landed

| File | Change |
|---|---|
| `tools/install-dev.sh` | Rewritten installer: system (0.1 plain-binary) and dev layouts, `--bin PATH` / `--ext-src DIR`, `--dry-run`, `--verify`, `--icon-dir`, `--extension-dir`, `--no-extension`, atomic per-file installs and staged directory swaps, mode normalization (0644 files / 0755 scripts+dirs), smart root/user split (`sudo` only for non-writable destinations), Python runtime dependency probe, GNOME Shell helper install/update, helper allow-list note, never stops/starts/restarts processes during install, complete uninstall cleanup, `bash -n` clean. Usage errors exit 64, install/verify failures exit 1. |
| `apps/gorca-settings/org.gorca.Settings.svg` | New scalable settings icon (original work, CC0-1.0), installed to `PREFIX/share/icons/hicolor/scalable/apps/`. |
| `apps/gorca-settings/org.gorca.Settings.desktop` | `Icon=org.gorca.Settings`, `StartupWMClass=org.gorca.Settings` (kept `DBusActivatable=false`, `Exec=gorca-settings`). |
| `docs/user-guide/install.md` | Rewritten for 0.1: prereqs/runtime packages and detection, build, dry-run/install, destination table with modes, restart-yourself instruction, helper extension enable/logout and allow-list rule (`caps` incl. `activate`, `apps` with `org.gorca.Settings.desktop`), settings window, `--verify`, Orca coexistence, uninstall/what is kept, dev install, safe scratch-prefix test, limitations/plugins. |
| `README.md` | Requirements (settings runtime), 0.1 install bullet (settings app/icon/helper extension/deps check/dry-run/verify/restart instruction/no plugins), udev bullet (installer installs unless `--no-udev`), helper extension bullet. |
| `packaging/udev/README.md`, `packaging/sounds/default/README.md` | Note `tools/install-dev.sh --system` installs the rule/theme. |

`contrib/systemd/*.service` needed no change: install rewrites the `ExecStart` executable token to
`$PREFIX/bin/gorca` (or `$PREFIX/bin/gorca-fallback` for the fallback unit), keeping the unit
contract (`Type=notify`, watchdog, sandbox, start limit, `OnFailure=`, `PartOf=`).

Minimal data decision for 0.1: install the 71 cue `.wav` files (`packaging/sounds/default`) to
`/usr/share/gorca/sounds/default` (or `--sound-dir`); extension and settings catalogs
(`i18n/{en,ru}.msg`) ship inside their directories. Do **not** install plugin packages or
`/usr/lib/gorca/addons`: the plugin runtime is experimental and off by default; first-party
packages from `plugins/dist/` and third-party `gorca plugin install` remain manual. No top-level
locale files apart from the settings/extension catalogs exist in the tree.

Helper allow-list note printed by the installer (and documented in `install.md`; not written
automatically because capabilities are opt-in and the file is security-sensitive):

```json
{"allowed":[{"exe":"/usr/local/bin/gorca","cgroup":"/user.slice/user-<uid>.slice/user@<uid>.service/app.slice/gorca.service","caps":["capture","pointer","activate"],"apps":["org.gorca.Settings.desktop"]}]}
```

## 2. What the owner does to upgrade the live installation

The live installation already uses `/usr/local/bin/gorca`, `/usr/local/lib/gorca/extensions` and
Super+Alt+G -> `/usr/local/bin/gorca-toggle`; no live change was made here. To upgrade when
ready (after reviewing, with a release build):

```sh
make release
tools/install-dev.sh --system --dry-run
tools/install-dev.sh --system            # uses sudo for /usr/local, /usr/share, /etc/udev
# does not stop/restart anything; then, when convenient:
systemctl --user daemon-reload && systemctl --user restart gorca.service
# (or press Super+Alt+G twice)
```

Notes:
- Existing unit drop-ins under `~/.config/systemd/user/gorca.service.d/` are left intact; the
  three main unit files are replaced atomically with `ExecStart=/usr/local/bin/gorca...`.
- Existing user settings/config/state (`~/.config/gorca`, `~/.local/state/gorca`) are untouched.
- The installer installs/updates `gorca-helper@gorca` in
  `~/.local/share/gnome-shell/extensions/`; GNOME Shell loads it only after the next login.
  `/etc/gorca/shell-helper.json` (or `~/.config/gorca/shell-helper.json`) is not written; if the
  file exists, add `activate` to `caps` and `org.gorca.Settings.desktop` to `apps` as in the
  snippet above.
- Settings window runtime packages are present on this host
  (`python3-gi`, `gir1.2-gtk-4.0`, `gir1.2-adw-1`, `python3-dbus`); nothing was installed by apt.

## 3. Verification (all scratch/temp/private; no live writes)

### 3.1 Full scratch-prefix install with the release binary

Command shape: `tools/install-dev.sh --system --prefix $T/usr --bin target/release/gorca
--ext-src target/release/extensions --unit-dir $T/units --udev-dir $T/udev --sound-dir $T/sounds
--extension-dir $T/ext/gorca-helper@gorca --no-systemctl --no-sudo --no-keybinding`
(temp `HOME`, temp dirs; `target/release/gorca` = 153,398,648 bytes, sha256 compared).

| Step | Result |
|---|---|
| `--dry-run` | rc 0; 0 files created under scratch tree |
| install | rc 0; 117 files installed (binary, 4 scripts, 8 extension files, settings package 5+ files, desktop, icon, 71 sounds, 3 units, udev rule, 3 helper files); every file mode 0644 or 0755 (0 others); `gorca` mode 0755, size 153,398,648, sha256 equal to `target/release/gorca`; installed `--version` = `gorca 8259c9d4`; `helper.js` byte-identical to source; no `.dev` marker |
| install again | rc 0; full file/mode snapshot identical (idempotent) |
| `--verify` (same path options) | rc 0, `verify: ok (21 checks)` (binary/scripts modes, settings app/desktop keys/icon, 8 extension files + dir 0755, 71 sounds 0644, 3 units `ExecStart` exact + mode, `systemd-analyze --user verify` 3 units rc 0, udev rule, helper extension files/dir/uuid/no `.dev`, settings Python runtime Gtk 4.0/Adw 1/PyGObject/python3-dbus) |
| `systemd-analyze --user verify $T/units/*.service` | rc 0 |
| uninstall | rc 0; all installed files and directories removed; only the empty parent `$T/ext` created by the test's custom `--extension-dir` remained, then the test removed `$T`; `$HOME` empty |
| `--verify` after uninstall | rc 1 with missing-file failures (expected) |

### 3.2 Keybinding via GSettings keyfile backend

With temp `HOME`/`XDG_CONFIG_HOME` and `GSETTINGS_BACKEND=keyfile` (writes only
`$XDG_CONFIG_HOME/glib-2.0/settings/keyfile`, no dconf/D-Bus):
- install twice: snapshots identical; keybinding `custom0` created once,
  `binding='<Super><Alt>g'`, `command='.../bin/gorca-toggle'`.
- verify: rc 0, **22 checks** including keybinding.
- uninstall: rc 0; `custom-keybindings` back to `@as []`; only the test keyfile and empty HOME
  dirs remained (no installer files).

### 3.3 `tools/private-session.sh --no-display`

Script inside private session (private buses/HOME/XDG/TMPDIR, live-bus leak check): fake
`gorca` binary, real `target/release/extensions`, scratch prefix/units/udev/sounds/extension dir,
keyfile backend. Install, `--verify` (`verify: ok (22 checks)`), `systemd-analyze --user verify`
all rc 0; uninstall left no installer files; `tools/private-session.sh` exited 0 (no live-bus
leak).

### 3.4 Developer layout and process-safety shims

- Dev install (temp HOME): 107 files under HOME; units `ExecStart` point to `GORCA_BIN`
  (`<repo>/target/release/gorca --...`) and fallback to `~/.local/bin/gorca-fallback`;
  `--verify` rc 0 (`verify: ok (16 checks)`); `--uninstall --dry-run` removed nothing (82 "would
  remove" lines, files still present); uninstall rc 0 with no leftovers besides empty `.config`.
- `systemctl`/`udevadm` PATH shims: during system **install** only
  `systemctl --user daemon-reload` was called (no start/stop/restart); during **uninstall**
  `stop` was called for `gorca.service`, `gorca-identity.service`, `gorca-fallback.service`
  followed by `daemon-reload`. Custom udev dir did not call `udevadm`.
- Missing Python runtime simulation (`GORCA_PYTHON=/nonexistent`): install rc 0 with warning
  naming missing `python3` and the exact Debian apt command; `--verify` rc 1 with that check
  failing.

### 3.5 Icon/desktop parsing

`org.gorca.Settings.svg` parsed by Python `xml.etree.ElementTree`; desktop file parsed by GLib
`KeyFile`: `Exec=gorca-settings`, `Icon=org.gorca.Settings`, `DBusActivatable=false`. The full
private-display GUI `desktop_activation.py` test was not rerun (no display-mode changes to the
app; only Icon/StartupWMClass keys added).

## 4. System changes and host dependencies

- Host system changes by this task: **none** (no apt installs, no sudo used, no live unit/config/
  gsettings/udev changes; temp dirs and private session cleaned).
- Host runtime dependencies already present: `/usr/bin/python3` imports PyGObject, Gtk 4.0,
  Adw 1 and `dbus`; `/usr/bin/{gsettings,systemd-analyze,udevadm,notify-send,spd-say,espeak-ng}`
  exist.
- Repo-side only: the installer warns and prints the apt command; it never runs apt.

## 5. Risks / unverified

- The sudo path for root-owned `/usr/local`, `/usr/share` and `/etc/udev` was not exercised
  (scratch tree is user-writable; `--no-sudo`); the script uses `install`/`cp -R` + chmod and
  sudo only when a destination is non-writable. Owner should run `--dry-run` then the real
  install when ready.
- udev reload (`udevadm control --reload`/`trigger`) was not exercised against the live rules
  directory (custom udev dir skips reload).
- Live helper extension load/enable requires a GNOME Shell login cycle and was not performed;
  `/etc/gorca/shell-helper.json` provisioning is left to the owner (printed rule/docs).
- The docs snippet for the helper cgroup assumes the standard user-service slice
  `.../user@<uid>.service/app.slice/gorca.service`; `install.md` notes how to confirm with
  `systemctl --user show -p ControlGroup gorca.service`.
- `docs/platform/supervision.md` §9 still describes the earlier, smaller install slice (outside
  this task's assigned files); it can be synced in a docs pass.
- `python3-dbus` is checked as requested even though the current settings app imports only
  `gi` (`Gtk`, `Adw`, `Gio`, `GLib`); it is present on the host.
- Plugins are intentionally not installed in 0.1; enabling the experimental plugin runtime
  requires manually placing first-party packages under `/usr/lib/gorca/addons` or
  `gorca plugin install`.
