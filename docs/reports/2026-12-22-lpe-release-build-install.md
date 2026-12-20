# 2026-12-22 — Release build and system install for the owner (linux-platform-engineer)

Scope: build a fresh release from `main` `6f1ced71` in a dedicated `/tmp` target and install it with
`tools/install-dev.sh --system` into the existing 0.1 plain-binary layout, plus the Shell helper
extension v4 and the user helper allow-list. No process was started/stopped/restarted, no live
session, unit state or Shell extension was toggled, and nothing was committed. The report file is
the only repository change.

## 1. Build

Toolchain: `. ./env.sh` (rustc/cargo 1.99.1, `wasm32-wasip2` target installed), 16 CPUs, release
debuginfo off. The build target was `/tmp/gorca-release-build` (tmpfs, 16 GB); `<repo>/target`
was not written.

| Step | Command (after `. ./env.sh`) | Result |
|---|---|---|
| Daemon release | `CARGO_TARGET_DIR=/tmp/gorca-release-build CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_INCREMENTAL=0 cargo build --release -p gorca-daemon` | rc 0, **3m13.270s** (`Finished release in 3m 13s`), binary `/tmp/gorca-release-build/release/gorca`, 45,519,400 bytes (old: 153,398,648), `--version` = `gorca 6f1ced71` |
| WASM extensions | `CARGO_TARGET_DIR=/tmp/gorca-release-build cargo run --quiet -p xtask -- build-ext --dest /tmp/gorca-release-build/extensions` | rc 0, **24.549s**, `ext-gnome-shell` (145,633 B) and `ext-vte` (623,239 B) with `i18n/{en,ru}.msg` and `ext.toml`; `ext-gnome-shell/ext.toml` now `hooks = ["policy", "chooser"]` |
| Interface check | `strings` on both `.wasm` and the daemon binary | components export `gorca:ext/chooser|hooks|terminal|types@0.5.0`; daemon contains `gorca:ext@0.5.0` |

Build hashes: daemon `5e24e048353812fa4a68470e1934ea8733855b294b2fd2a4f6cb4bb1e5ac392c`;
`ext_gnome_shell.wasm` `eba3aebbc7fd6bded6395a015b49f6fe43003c87b282da5ca87e5a241aaa2b2b`;
`ext_vte.wasm` `86fdf9d401a9a59d80caf6293344fc2c7e5e727b88202f659893d04ff7bb3f6a`.

## 2. Installation

Dry run first (`tools/install-dev.sh --system --bin .../gorca --ext-src .../extensions --dry-run`,
rc 0), then the same without `--dry-run` (rc 0, 3.8 s). The installer used `sudo` only for root
destinations and ran `systemctl --user daemon-reload` plus `udevadm control --reload` /
`udevadm trigger --subsystem-match=misc --sysname-match=cpu_dma_latency`; it never invoked
start/stop/restart. The udev rule bytes are identical before and after (still backed up).

### Installed / replaced

| Path | Change |
|---|---|
| `/usr/local/bin/gorca` | replaced atomically, mode 0755, 45,519,400 B, sha256 equals build (`5e24e048…`), `--version` `gorca 6f1ced71` |
| `/usr/local/bin/gorca-toggle` | replaced, mode 0755 |
| `/usr/local/bin/gorca-fallback`, `/usr/local/bin/gorca-fallback.sh` | newly installed, mode 0755 |
| `/usr/local/lib/gorca/extensions/` | staged swap; 8 files (2 WASM + manifests + 4 catalogs), all `@0.5.0`, mode 0755/0644 |
| `/usr/local/bin/gorca-settings` | newly installed launcher, mode 0755 |
| `/usr/local/lib/gorca/settings/` | newly installed Python app, catalogs and `org.gorca.Control1.xml` |
| `/usr/local/share/applications/org.gorca.Settings.desktop` | newly installed, mode 0644 |
| `/usr/local/share/icons/hicolor/scalable/apps/org.gorca.Settings.svg` | newly installed, mode 0644 |
| `/usr/share/gorca/sounds/default/` | newly installed, 71 `.wav` files, mode 0644 |
| `~/.config/systemd/user/gorca.service` | replaced with new unit (`Type=notify`, `WatchdogSec=2`, `RestartMode=direct`, `OnFailure=gorca-fallback.service`); existing drop-ins untouched |
| `~/.config/systemd/user/gorca-identity.service` | replaced (same `ExecStart=/usr/local/bin/gorca --identity-helper`) |
| `~/.config/systemd/user/gorca-fallback.service` | newly installed |
| `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules` | rewritten with identical content, mode 0644 |
| `~/.local/share/gnome-shell/extensions/gorca-helper@gorca/` | staged swap, mode 0755/0644; `metadata.json` version **3** (old: 1), `helper.js` `const VERSION = 4` (old: 2), no `.dev` marker (old copy had `.dev`) |
| GNOME custom keybinding `custom1` | same values rewritten: name `gorca toggle`, binding `<Super><Alt>g`, command `/usr/local/bin/gorca-toggle` |

Result: `tools/install-dev.sh --system --verify` rc 0, **`verify: ok (22 checks)`**;
`systemd-analyze --user verify` on the three units rc 0.

### Backups (all `*.bak-2026-12-22`)

| Original | Backup |
|---|---|
| `/usr/local/bin/gorca` (sha `50e8db02…`, 153,398,648 B) | `/usr/local/bin/gorca.bak-2026-12-22` (hardlink to old inode, no extra disk) |
| `/usr/local/bin/gorca-toggle` | `/usr/local/bin/gorca-toggle.bak-2026-12-22` |
| `/usr/local/lib/gorca/extensions/` (`@0.4.0`, helper copies) | `/usr/local/lib/gorca/extensions.bak-2026-12-22/` |
| `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules` | `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules.bak-2026-12-22` |
| `~/.config/systemd/user/gorca.service` | `~/.config/systemd/user/gorca.service.bak-2026-12-22` |
| `~/.config/systemd/user/gorca-identity.service` | `~/.config/systemd/user/gorca-identity.service.bak-2026-12-22` |
| `~/.local/share/gnome-shell/extensions/gorca-helper@gorca/` (metadata v1, helper v2, `.dev`) | `~/.config/gorca/gorca-helper@gorca.bak-2026-12-22/` (kept outside the Shell extensions dir so Shell never scans it) |
| `~/.config/gorca/shell-helper.json` | `~/.config/gorca/shell-helper.json.bak-2026-12-22` |
| `custom1` keybinding | `~/.config/gorca/custom1-keybinding.bak-2026-12-22.ini` (`dconf dump` format) |

No `/etc/gorca/shell-helper.json` existed.

## 3. Shell helper allow-list

File: `~/.config/gorca/shell-helper.json`, owned by the user, mode `0600` (unchanged). The
running service is `/usr/local/bin/gorca` in cgroup
`/user.slice/user-1000.slice/user@1000.service/app.slice/gorca.service`, while the previous file
only listed `<repo>/target/release/gorca` (stale after the 2026-12-19 move), so capture/pointer
would have been denied. The existing entry was kept and extended, and an entry for the installed
path was added (first matching rule wins; both have the same caps/apps).

Before:

```json
{"allowed":[{"exe":"<repo>/target/release/gorca","cgroup":"/user.slice/user-1000.slice/user@1000.service/app.slice/gorca.service","caps":["capture","pointer"]}]}
```

After:

```json
{"allowed": [{"exe": "<repo>/target/release/gorca", "cgroup": "/user.slice/user-1000.slice/user@1000.service/app.slice/gorca.service", "caps": ["capture", "pointer", "activate", "clipboard"], "apps": ["org.gorca.Settings.desktop"]}, {"exe": "/usr/local/bin/gorca", "cgroup": "/user.slice/user-1000.slice/user@1000.service/app.slice/gorca.service", "caps": ["capture", "pointer", "activate", "clipboard"], "apps": ["org.gorca.Settings.desktop"]}]}
```

## 4. Live-session state (unchanged)

- `gorca.service` still active with PID **3363859**, started `2026-12-19 00:38:21 MSK`; the
  running process still maps the old deleted inode (`/proc/3363859/exe` →
  `/usr/local/bin/gorca (deleted)`), i.e. the old `gorca 8259c9d4` until the owner restarts it.
- `gorca-identity.service` PID **3363850**, same start time, active; `gorca-fallback.service`
  inactive.
- `gsettings get org.gnome.shell enabled-extensions` still `['gorca-helper@gorca']`,
  `disable-user-extensions` `false`; Shell is still running the old helper v2 code in memory
  until the extension is reloaded or the owner logs in again.
- `gorca-settings` runtime probe: Gtk 4.18, libadwaita 1.7, PyGObject 3, `python3-dbus` present
  (`/usr/bin/python3 -I`), so no apt packages were needed.

## 5. Owner steps to switch

1. Reload the Shell helper extension so Shell stops running v2:
   - log out and back in (recommended, picks up the new production extension files), or
   - `gnome-extensions disable gorca-helper@gorca && gnome-extensions enable gorca-helper@gorca`.
2. Restart gorca so the new binary and `@0.5.0` components are loaded:
   - press **Super+Alt+G twice** (stop, then start), or
   - `systemctl --user restart gorca.service`.
   Do step 2 after step 1 (if gorca is restarted first, it connects to the old v2 helper until the
   extension reloads; restart gorca once more after reloading).
3. Check: `gorca --version` should print `gorca 6f1ced71`; `systemctl --user status gorca.service`
   should show `active (running)` with a new PID and `Type=notify`.

## 6. Rollback

Stop gorca first with Super+Alt+G or `systemctl --user stop gorca.service` and restore:

```sh
sudo cp -p /usr/local/bin/gorca.bak-2026-12-22 /usr/local/bin/gorca
sudo cp -p /usr/local/bin/gorca-toggle.bak-2026-12-22 /usr/local/bin/gorca-toggle
sudo rm -rf /usr/local/lib/gorca/extensions
sudo cp -a /usr/local/lib/gorca/extensions.bak-2026-12-22 /usr/local/lib/gorca/extensions
cp -p ~/.config/systemd/user/gorca.service.bak-2026-12-22 ~/.config/systemd/user/gorca.service
cp -p ~/.config/systemd/user/gorca-identity.service.bak-2026-12-22 ~/.config/systemd/user/gorca-identity.service
rm -f ~/.config/systemd/user/gorca-fallback.service
cp -p ~/.config/gorca/shell-helper.json.bak-2026-12-22 ~/.config/gorca/shell-helper.json
chmod 600 ~/.config/gorca/shell-helper.json
rm -rf ~/.local/share/gnome-shell/extensions/gorca-helper@gorca
cp -a ~/.config/gorca/gorca-helper@gorca.bak-2026-12-22 \
      ~/.local/share/gnome-shell/extensions/gorca-helper@gorca
dconf load /org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom1/ \
      < ~/.config/gorca/custom1-keybinding.bak-2026-12-22.ini
systemctl --user daemon-reload
```

The old binary is also still at `<repo>/target/release/gorca` (same sha256 `50e8db02…`). The
new files (`gorca-settings`, `/usr/local/lib/gorca/settings`, `/usr/share/gorca/sounds/default`,
desktop/icon, fallback scripts) can remain on rollback or be removed with
`tools/install-dev.sh --system --uninstall` (which would also remove the current install).

## 7. Caveats

- **Schema:** `~/.config/gorca/gorca.toml` is still `schema = 1`. The new daemon loads it through
  the 1→6 in-memory migration chain on the next start; the on-disk rewrite to schema 6 (with
  `gorca.toml.bak-v1` kept) happens on the first explicit save (settings Save or CLI edit), per
  `docs/user-guide/install.md:205` and `crates/gorca-config/src/save.rs:13-14`. Not forced here.
- **WIT / components:** both WASM components were rebuilt for `gorca:ext@0.5.0` and installed
  (`ext-gnome-shell` manifest now includes `chooser`); stale `@0.4.0` copies are only in
  `extensions.bak-2026-12-22`.
- **Helper extension metadata:** `metadata.json` says `version: 3` (repo source; extension
  manager version), while the D-Bus contract is `Ping` = 4 with the `clipboard` cap/methods and
  `ActivateApp` from v3. Shell loads the files only on reload/next login; it was already enabled.
- **Helper allow-list:** both cap `activate` and `clipboard` are granted, plus
  `org.gorca.Settings.desktop`; `clipboard` is opt-in and can be removed from caps if unwanted.
  Configured only in `~/.config/gorca/shell-helper.json`; no system `/etc/gorca` file was created.
- **Disk:** cleanup removed `/tmp/gorca-release-build` (and temp logs); `/tmp` is back to 1.3 GB
  used / 15 GB available. Root disk is 4.7 GB available (was 4.8 GB; new install ~45 MB binary +
  ~1.2 MB extensions/settings/sounds). The old binary backup is a hardlink, not a 147 MB copy.
- **Binary size:** built with `CARGO_PROFILE_RELEASE_DEBUG=0` (debuginfo off) as requested; it is
  not stripped, 45.5 MB (vs 153.4 MB old build).
- The installer reloaded udev (rule content identical) and rewrote the same `custom1` keybinding
  values; no other system configuration was changed.

## 8. Addendum (same day): Super+Alt+G `reset-failed` bug

Symptom: the owner stopped gorca with Super+Alt+G (stop recorded at 10:36:10), after which every
start press reported "gorca start failed".

Root cause: `systemctl --user reset-failed gorca.service` exits non-zero (`Unit gorca.service not
loaded`) when the unit is inactive/unloaded with no failed state. `tools/gorca-toggle.sh` chained
it with `&&` before `start`, so the non-zero reset skipped the start in both the inactive branch
and the fallback-active branch. The live failure was observed by the coordinator; the stub-PATH
regression tests reproduce the same non-zero reset-failed exit path.

Fix:

- `tools/gorca-toggle.sh`: both start branches now run
  `systemctl --user reset-failed gorca.service >/dev/null 2>&1 || true` as a separate best-effort
  step before `systemctl --user start gorca.service`; `start` is the only success condition in
  the start branches (the fallback branch still requires stopping `gorca-fallback.service` first).
  Header comment documents the rule.
- `tests/harness/m11_gates.py` SELF gate: 5 new stub-PATH checks (checks 16-20):
  `toggle_inactive_reset_failed_failure_still_starts` (inactive + reset rc 1 ->
  `reset-failed` then `start`, rc 0, "gorca on"),
  `toggle_start_failure_reported` (start rc 1 -> rc 1, both failure announcements),
  `toggle_fallback_active_reset_failed_failure_still_starts` (fallback active + reset rc 1 ->
  stop fallback, start gorca, rc 0, no stop gorca),
  `toggle_fallback_stop_failure_reported` (stop fallback rc 1 -> rc 1, no start), and
  `toggle_active_gorca_stops` (gorca active -> stop, rc 0, "gorca off").
- `docs/platform/supervision.md` §5 documents `reset-failed` as best-effort. No M11 fixture shim
  needed changing: `tests/harness/supervisor.py`'s systemctl shim models a loaded unit and always
  returns 0 for `reset-failed`.

Verification:

- `bash -n tools/gorca-toggle.sh tools/gorca-fallback.sh tools/install-dev.sh` rc 0;
  `python3 -m py_compile tests/harness/m11_gates.py` rc 0.
- `tests/harness/run-m11.sh SELF` (private session): **RESULT SELF PASS: 20/20 self checks**.
- Installed `/usr/local/bin/gorca-toggle` atomically (0755 root:root, sha256
  `c2a932beecb551e2ba5f39b30b69aa7f491460f7a544af22dc47c65b67ae0ac9`, equal to source); backup of
  the previous installed script: `/usr/local/bin/gorca-toggle.bak-2026-12-20` (sha256
  `ec125fa9…`, the pre-fix 2026-12-20 install). A stub-PATH test against the installed script
  passed 3/3: inactive + reset rc 1 -> start called and succeeds; start rc 1 -> reported failure;
  fallback active + reset rc 1 -> stop fallback, start gorca succeeds.
- `tools/install-dev.sh --system --verify` rc 0 (`verify: ok (22 checks)`). No process was
  stopped/started/restarted by this fix; gorca remained active (PID 1751945, started
  2026-12-20 10:37:02 MSK) and `gorca-fallback.service` inactive.

Observed but not addressed (separate items): `gorca.telegram-web` digest mismatch warning, and
Orca holding the keyboard monitor (`org.gnome.Orca.KeyboardMonitor`).

## 9. Addendum: first-party `gorca.telegram-web` digest mismatch

Warning: `plugin package refused id="gorca.telegram-web" digest=Some("336533986b58") error=package
digest ... does not match its first-party pin`.

Cause: the installed package at `/usr/lib/gorca/addons/gorca.telegram-web` was the 2026-10-31 copy
(digest `336533986b5831215fe0b5b66605af06225b21dfffea2b478754043aef9729d8`, the old pin in git
history `bc797760`), while the current repository pin (`plugins/pins.txt`) and the freshly
installed daemon (`gorca 6f1ced71`, compiled-in pin string verified with `strings`) expect
`0597fc37d05a63851854bddf5fd88a2e2fba344b420843ad753ddc087a6c4de3`.

No rebuild was needed: `plugins/dist/gorca.telegram-web` (built 2026-12-20 03:56) has digest
`0597fc37…`, exactly equal to `plugins/pins.txt`; its `manifest.toml`, `i18n/en.msg` and
`i18n/ru.msg` are byte-equal to `plugins/telegram-web/`.

Installed (atomic stage + rename, root-owned, world-readable):

| Path | Mode/owner | Size |
|---|---|---|
| `/usr/lib/gorca/addons/gorca.telegram-web/plugin.wasm` | 0644 root:root | 90,271 B |
| `/usr/lib/gorca/addons/gorca.telegram-web/manifest.toml` | 0644 root:root | 5,248 B |
| `/usr/lib/gorca/addons/gorca.telegram-web/i18n/en.msg` | 0644 root:root | 1,252 B |
| `/usr/lib/gorca/addons/gorca.telegram-web/i18n/ru.msg` | 0644 root:root | 2,207 B |
| directories `gorca.telegram-web/`, `gorca.telegram-web/i18n/` | 0755 root:root | — |

Backup of the old package: `/usr/lib/gorca/gorca.telegram-web.bak-2026-12-20` (digest
`33653398…`, kept outside `/usr/lib/gorca/addons` so it is not part of the first-party scan).
Verification: `gorca plugin digest /usr/lib/gorca/addons/gorca.telegram-web` =
`0597fc37d05a63851854bddf5fd88a2e2fba344b420843ad753ddc087a6c4de3` = pin = dist; every installed
file byte-equal to dist; no world-unreadable file; no stage leftover. The private
local add-on package under `~/.local/share/gorca/plugins/` and `plugin-trust.toml` were not touched.
Live gorca (PID 1751945, started 10:37:02) was not restarted or signalled.

Next gorca restart is enough: the first-party directory is read at startup, the matching pin is
compiled into the installed binary, and the `.cwasm` cache is keyed by the new digest. No unit,
config or daemon rebuild is needed.

## 10. Addendum: installer installs and verifies first-party plugins

Requirement: a finished build/install must install and verify every first-party plugin package
(and its digest/pin) as one unit, not piecemeal; the earlier manual replacement in §9 could
regress on the next installer run.

Changes:

- `tools/install-dev.sh`:
  - Options: `--plugin-src DIR` (default `plugins/dist`, env `GORCA_PLUGIN_SRC`), `--addons-dir
    DIR` (default `/usr/lib/gorca/addons` for `--system`, empty for dev unless given), `--build-plugins`
    (run `tools/build-plugins.sh` before installing; rejected with `--verify`/`--uninstall`),
    `--no-plugins` (skip plugin install/verify/uninstall).
  - Source validation before any install step: `plugins/pins.txt` must be `# gorca-pins v2` with
    valid `<id> <64-hex digest>` lines; every pinned package must exist under the plugin source
    (`manifest.toml`, `plugin.wasm`), its digest computed by the binary being installed
    (`gorca plugin digest DIR`) must equal the pin, every package directory present in the source
    must be pinned, and the binary must embed the exact `<id> <digest>` pin string (so a stale
    daemon from before a plugin rebuild is refused with a rebuild instruction). Any failure aborts
    before touching the target tree.
  - Install: stages `.gorca-addons-new.$$` beside the addons directory (outside the scanned
    directory), copies only the pinned packages, sets directories 0755 and files 0644, and swaps
    atomically (`rename`, old tree parked as `.gorca-addons-old.$$` outside the directory, removed
    on cleanup). Old backups remain outside `/usr/lib/gorca/addons` because the daemon scans every
    subdirectory with `manifest.toml`.
  - Post-install check (fail loudly) and `--verify` checks: each pinned package exists, installed
    digest equals pin, binary embeds pin, files readable and not group/world-writable, root-owned
    for the system default addons directory, addons directory 0755, no unexpected/`.bak` entries,
    addons directory root-owned for the default path. `--verify` also reports the digest line.
  - Uninstall removes the installed first-party addons directory when active; private
    `~/.local/share/gorca/plugins` are never touched.
- `Makefile`: new `plugins` target (`tools/build-plugins.sh`), and `release: plugins ext` so
  regenerated `plugins/pins.txt` is compiled into the release daemon first. Comment documents the
  ordering.
- `tools/build-plugins.sh`: the digest helper (`cargo run -p gorca-plugin-host --example
  pkg_digest`) now uses `CARGO_TARGET_DIR="$tgt"` so it does not write the repo target directory.
- `docs/user-guide/install.md`: Build, Install destinations/options, new "First-party plugins"
  section, Verify, Uninstall, Developer install, safe-testing snippet (real binary + temp addons
  dir) and Limitations updated.

Scratch tests (temp prefix/units/udev/sounds/extension/addons, `--no-sudo --no-systemctl
--no-keybinding --no-udev`, real `/usr/local/bin/gorca` binary): install rc 0, verify rc 0 with
25 checks. Negative paths all failed loudly (rc 1) with the installed tree unchanged: corrupt
installed package -> verify digest FAIL; extra `.bak` entry inside addons -> verify FAIL; writable
installed file -> verify digest/permission FAIL; source package digest changed -> install aborts
before copying; unpinned extra package directory in source -> install aborts; binary with stale
pin -> install aborts.

Live system run (no service start/stop/restart; gorca PID 2102418 active since 2026-12-20
10:52:00 MSK, fallback inactive, untouched):

- `tools/install-dev.sh --system --bin /usr/local/bin/gorca --ext-src /usr/local/lib/gorca/extensions`
  rc 0 (4.051 s). Installed `/usr/lib/gorca/addons/gorca.telegram-web` atomically; addons dir
  contains only `gorca.telegram-web` (dirs 0755 root:root, files 0644 root:root, digest
  `0597fc37d05a63851854bddf5fd88a2e2fba344b420843ad753ddc087a6c4de3` = pin = dist). Old package
  backup remains at `/usr/lib/gorca/gorca.telegram-web.bak-2026-12-20` (outside addons).
- `tools/install-dev.sh --system --verify` rc 0: **`verify: ok (27 checks)`**, including:
  - `first-party plugin gorca.telegram-web: digest matches pin (0597fc37...)`
  - `first-party plugin gorca.telegram-web: gorca binary embeds pin`
  - `first-party plugin gorca.telegram-web: readable, root-owned (/usr/lib/gorca/addons/gorca.telegram-web)`
  - `first-party addons directory contains only pinned packages: /usr/lib/gorca/addons`
  - `first-party addons directory permissions: /usr/lib/gorca/addons (0755)`
- Private-session daemon check (installed `/usr/local/bin/gorca` with temp config
  `[plugins]\nenabled = true`, `GORCA_PLUGINS_FIRST_PARTY_DIR=/usr/lib/gorca/addons`, empty private
  user plugin/cache dirs, `--no-keyboard --no-pointer --no-probe --no-cues --no-enable
  --speech=ssip --ssip-socket=nonexistent`, timeout 4 s; process ended by its own timeout, no live
  interaction): log `INFO gorca_daemon::plugins: plugin loaded id=gorca.telegram-web
  tier=FirstParty`, then `plugin runtime ready plugins=["gorca.telegram-web"]`; no `plugin package
  refused` line. `gorca plugin list --json` reports `gorca.telegram-web` source `first-party` and
  the untouched private local add-on state `active`.

Owner restart note: first-party packages are read by the daemon at startup, so one gorca restart
(Super+Alt+G twice or `systemctl --user restart gorca.service`) picks up the installed package;
`[plugins] enabled = true` must be set in `~/.config/gorca/gorca.toml`. No commit was made; the
private local add-on plugin was not installed or touched.

## 11. Final release build and install (commit `b8ff6b9c`)

Built from `b8ff6b9cc367fc9e1b604bcce287a6a0215e1ad9` (2026-12-20 11:10 +0300, "fix: restore
full speech on mixed text and voicego notifications; add GitLab CI bundle and plugin install
checks") with `CARGO_TARGET_DIR=/tmp/gorca-release-build` and `CARGO_PROFILE_RELEASE_DEBUG=0`,
after removing the old `/tmp/gorca-release-build`. The committed `Makefile` `release` target only
depends on `ext` (the `plugins` prerequisite is a local uncommitted Makefile change, left
untouched), so the same steps were run with the out-of-tree target directory:

| Stage | Command | Result |
|---|---|---|
| First-party plugins | `. ./env.sh && CARGO_TARGET_DIR=/tmp/gorca-release-build CARGO_PROFILE_RELEASE_DEBUG=0 tools/build-plugins.sh` | 49.676 s, `built gorca.telegram-web`; `plugins/pins.txt` unchanged (`0597fc37…`) |
| WASM extensions | `cargo xtask build-ext` (env above) | 24.025 s; `ext-gnome-shell` (145,633 B) and `ext-vte` (623,239 B) + manifests/catalogs in `/tmp/gorca-release-build/release/extensions` |
| Release daemon | `cargo build --release -p gorca-daemon` (env above) | 3 m 08 s (3 m 09 s wall); binary 45,521,104 B, exported `gorca:ext@0.5.0` |

Built binary: sha256 `a71d6d694ea5ab92b2a9be5985a353e2085f4ff393fa9c7294a44ebd7aa451e3`,
`gorca b8ff6b9c` (previous installed `6f1ced71`: 45,519,400 B, sha256 `5e24e048…`, backed up).

Install: `tools/install-dev.sh --system --bin /tmp/gorca-release-build/release/gorca
--ext-src /tmp/gorca-release-build/release/extensions --plugin-src <repo>/plugins/dist`
(rc 0, 4.021 s). Plugins were already built above, so `--build-plugins` was not needed; the
installer validated source digests, binary-embedded pin and installed digests.

Backups created this run (`*.bak-2026-12-20-1114`): `/usr/local/bin/gorca` (hardlink to the
previous inode), `gorca-toggle`, `gorca-fallback`, `gorca-fallback.sh`, `gorca-settings`,
`org.gorca.Settings.desktop`, `org.gorca.Settings.svg`, the udev rule,
`/usr/local/lib/gorca/{extensions,settings}`, the three user units, `shell-helper.json`, and
`~/.config/gorca/gorca-helper@gorca.bak-2026-12-20-1114/` (outside the Shell extensions scan
dir). Earlier `*.bak-2026-12-22` backups remain.

Installed state (all installer writes atomic; no service start/stop/restart):

- `/usr/local/bin/gorca` root:root 0755, sha256 equal to built binary, `gorca --version` =
  `gorca b8ff6b9c`.
- `/usr/local/lib/gorca/extensions/` 8 files, 0755 dir / 0644 files; both components export
  `gorca:ext/{chooser,hooks,terminal,types}@0.5.0`.
- `/usr/lib/gorca/addons/` contains only `gorca.telegram-web/` (dirs 0755 root:root, files 0644
  root:root with `manifest.toml`, `plugin.wasm`, `i18n/{en,ru}.msg`), digest
  `0597fc37d05a63851854bddf5fd88a2e2fba344b420843ad753ddc087a6c4de3` = pin = dist; old backup
  stays outside at `/usr/lib/gorca/gorca.telegram-web.bak-2026-12-20`.
- Helper extension: 3 files 0644, dir 0755, `metadata.json` version 3, `helper.js`
  `const VERSION = 4`, no `.dev` marker. Allow-list `~/.config/gorca/shell-helper.json` unchanged
  (mode 0600; both entries retain `caps: ["capture","pointer","activate","clipboard"]` and
  `apps: ["org.gorca.Settings.desktop"]`).
- Settings app/desktop/icon, toggle/fallback scripts, units, udev rule, sounds and helper files
  were byte-identical to the pre-install backups; `gorca.toml` has `[plugins] enabled = true`
  (line 91-93). The private local add-on files under `~/.local/share/gorca/plugins/` were not touched (all four
  file sha256 values unchanged before/after).

Verification:

- `tools/install-dev.sh --system --verify` rc 0: **`verify: ok (27 checks)`**, including the five
  first-party plugin/addons checks (digest matches pin, binary embeds pin, readable root-owned,
  only pinned packages, addons dir 0755) plus binary/scripts/extensions/helper/keybinding/settings
  dependency checks.
- `systemd-analyze --user verify` on the three units rc 0.
- `gorca plugin list --json`: `gorca.telegram-web` source `first-party`; the private
  local add-on `state: "active"`. The private add-on's own package check passed
  (layout, manifest and ABI).
- `gorca plugin digest /usr/lib/gorca/addons/gorca.telegram-web` = pin `0597fc37…`.
  `gorca plugin check /usr/lib/gorca/addons/gorca.telegram-web` returns rc 1
  `package layout refused (wrong-owner): .` and `gorca plugin check plugins/dist/gorca.telegram-web`
  returns rc 1 `reserved-id`: by design the CLI review/check path is only for user-owned local
  third-party packages (`OwnerPolicy::CurrentUser`, `crates/gorca-plugin-host/src/admin.rs:660`,
  reserved `gorca.*` ids), whereas the daemon loads first-party packages with
  `OwnerPolicy::Any` and verifies the compiled pin (`crates/gorca-plugin-host/src/package.rs:2287`).
  Not a package defect; installer + independent digest check + daemon log confirm it.
- Private-session daemon (installed binary, temp config with `[plugins] enabled = true`, temp
  `XDG_*` dirs, `GORCA_PLUGINS_FIRST_PARTY_DIR=/usr/lib/gorca/addons`, no keyboard/pointer/probe/
  cues/enable, `--speech=ssip --ssip-socket=$T/nonexistent.sock`, `timeout 4s`): log lines
  `plugin loaded id=gorca.telegram-web tier=FirstParty` and `plugin runtime ready
  plugins=["gorca.telegram-web"]`; no `plugin package refused`. The daemon was ended only by our
  own timeout (rc 124); private wrapper rc 0.
- Live service untouched: `gorca.service` active, PID 2102418, started 2026-12-20 10:52:00 MSK;
  `gorca-fallback.service` inactive. No signals, no live session interaction, no commit.

Cleanup/disk after removing `/tmp/gorca-release-build` and temporary logs: `/` 3.7 GB avail
(97% used), `/tmp` 1.3 GB used / 15 GB avail, `/dev/shm` 432 KB used / 16 GB avail.

Owner step:

1. Restart gorca once to load `b8ff6b9c` and re-read first-party plugins (the running service
   still has `6f1ced71` from 10:52):

```sh
systemctl --user daemon-reload && systemctl --user restart gorca.service
# or press Super+Alt+G twice
```

2. The Shell helper files on disk are the installed v3/v4 files (byte-identical to before this
   install), but gnome-shell has been running since 2026-12-16 and still holds the old extension
   in memory (`gnome-extensions info gorca-helper@gorca` reports `Version: 1`, old description).
   Reload it without touching Shell from here: either log out and back in, or run
   `gnome-extensions disable gorca-helper@gorca && gnome-extensions enable gorca-helper@gorca`,
   then restart gorca once more if it is already running so it reconnects to the v4 helper.
