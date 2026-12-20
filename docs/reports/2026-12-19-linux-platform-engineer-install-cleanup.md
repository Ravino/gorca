# gorca install move and disk cleanup — 2026-12-19

## Discovery (read-only before changes)

### What launches gorca
- Live user service: `~/.config/systemd/user/gorca.service` (regular file, not a symlink):
  `ExecStart=<repo>/target/release/gorca --speech=auto --impersonate-orca`.
- Companion helper: `~/.config/systemd/user/gorca-identity.service`,
  `ExecStart=<repo>/target/release/gorca --identity-helper`.
  There is no separate `gorca-identity` binary: it is the same `gorca` binary with `--identity-helper`.
- Drop-ins:
  - `~/.config/systemd/user/gorca.service.d/identity-helper.conf`: `Wants=gorca-identity.service`, `After=gorca-identity.service`.
  - `~/.config/systemd/user/gorca.service.d/preview.conf`: `EnvironmentFile=-%h/.config/gorca/preview.env`.
- Keybinding (GNOME custom keybindings, `dconf dump /org/gnome/settings-daemon/plugins/media-keys/`):
  - `custom0/`: `<Primary><Alt>t` -> `gnome-terminal --maximize`
  - `custom1/`: `name='gorca toggle'`, `binding='<Super><Alt>g'`, `command='<repo>/tools/gorca-toggle.sh'`
  - `custom2/`: `<Primary><Shift>b` -> `~/.local/bin/cliptrim`
  - **No Super+Alt+S binding exists.** The actual gorca shortcut is **Super+Alt+G** (as documented in `gorca.service` and `tools/install-dev.sh`).
- `<repo>/tools/gorca-toggle.sh` only runs `systemctl --user is-active/start/stop gorca.service`
  (with lock and spd-say/espeak-ng + notify-send feedback); it has no hard-coded binary path, so it
  needs no change.
- Other references to `<repo>/target/release/gorca` found:
  - a private test rig copy under `~/.local/share/gorca-private/` (not live launch; left untouched).
  - `<repo>/tools/install-dev.sh:53` (warning message only; left untouched).
- Running processes at discovery (not restarted or signalled):
  - PID 1811182 `<repo>/target/release/gorca --identity-helper`
  - PID 1811191 `<repo>/target/release/gorca --speech=auto --impersonate-orca`
- Installed runtime data:
  - `/usr/lib/gorca/addons/gorca.telegram-web/` exists (manifest.toml, plugin.wasm, i18n); it is the
    binary's default addons directory and needs no change.
  - No `/usr/lib/gorca/extensions`; extensions lived only in `<repo>/target/release/extensions`.
    `gorca` searches `<exe dir>/extensions`, `<exe dir>/../lib/gorca/extensions`,
    `/usr/local/lib/gorca/extensions`, `/usr/lib/gorca/extensions` (`crates/gorca-daemon/src/cli.rs:197-212`).
    With the binary in `/usr/local/bin`, `/usr/local/lib/gorca/extensions` is therefore required to keep
    the WASM Shell/VTE policy components.

## System changes made

1. Binary install (atomic: install to `.gorca.tmp` on the same filesystem, then rename):
   - `/usr/local/bin/gorca`, owner `root:root`, mode `0755`, 153,398,648 bytes.
   - sha256 `50e8db02f35d7b8c732d7e6129dfabfa832d19f7e942539362b7e8b3a1bb14c2`
     (identical to `<repo>/target/release/gorca`).
   - `/usr/local/bin/gorca --help` exits 0 and prints usage.
   - `gorca-hog` / `gorca-stub-reader` in `target/release` are test binaries and were not installed.
2. Extensions installed:
   - `/usr/local/lib/gorca/extensions/` (root:root, files 0644, dirs 0755): `ext-gnome-shell` and
     `ext-vte` with `ext.toml`, `*.wasm`, `i18n/{en,ru}.msg` (8 files, ~688 KB).
3. User unit edits (backups saved to `~/.config/gorca/gorca.service.bak-2026-12-19` and
   `~/.config/gorca/gorca-identity.service.bak-2026-12-19`):

   `~/.config/systemd/user/gorca.service`:
   ```diff
   -ExecStart=<repo>/target/release/gorca --speech=auto --impersonate-orca
   +ExecStart=/usr/local/bin/gorca --speech=auto --impersonate-orca
   ```

   `~/.config/systemd/user/gorca-identity.service`:
   ```diff
   -ExecStart=<repo>/target/release/gorca --identity-helper
   +ExecStart=/usr/local/bin/gorca --identity-helper
   ```

4. `systemctl --user daemon-reload` run (no stop/start/restart). `systemctl --user show -p ExecStart`
   now reports `/usr/local/bin/gorca` for both units; both remain `active`, still running the old
   inode from `<repo>/target/release/gorca`.
5. Old `<repo>/target/release/gorca` left in place.

## Disk space cleanup

Before (start of task, 00:31): `df -h /` = 100G total, 96G used, **900M avail**, 100%.
(The brief reported ~340 MB free; by task start it was 900 MB.)

Removed by this task (all regenerable / stale):
- `<repo>/target/debug` — ~5.3–5.5 GB (`du` at start 5.3G; 5.5G at removal).
- `<repo>/target/ext-wasm` — 195 MB (WASM build output; installed copy kept in `/usr/local/lib/gorca/extensions`).
- `<repo>/target/flycheck0` — 360 KB; `<repo>/target/tmp` (empty).
- `/tmp/gorca-wa-chr/gorca-clean` — 146 MB (duplicate gorca executable); `/tmp/gorca-wa-chr/results`
  and the two run scripts were preserved (test results kept).
- `/tmp/gorca-h.23zkMs`, `/tmp/gorca-h.fVnkjA` — 156 KB (stale private headless session dirs).
- `/tmp/b1-rundir-{idle,invalid,walk}-{3233046,3295449,3304273}` — 36 KB (stale run dirs; PIDs gone).
- Left untouched: `/tmp/systemd-private-...-gorca.service-rhHf2I` (live service PrivateTmp),
  `/tmp/gorca-wa-chr/results`, all non-gorca `/tmp` files, `/www/templehouse.packed`, other `/www`
  projects, `.git`, `.toolchain`, `bench/`, `refs/`, `research/`.

After (00:34): `df -h /` = 100G total, 94G used, **3.7G avail**, 97% (net +2.8G available).
Measured removal by this task ≈ 5.7 GB, offset by concurrent activity: another agent ran
`cargo clippy --release ...` and `cargo test --workspace` during the window (the latter rebuilt
`target/debug` to ~126 MB, removed again after it exited) and `<repo>/target/release/{deps,build}`
(~2.2 GB) disappeared concurrently at 00:32 (not by this task). `target` is now 185 MB:
`release/gorca` (153 MB), `release/extensions` (688 KB), test binaries (`e2e`, `e2e-m8`, `gorca-hog`,
`gorca-stub-reader`, ~25 MB), fingerprint/d files.

## Owner step to switch

1. Press **Super+Alt+G** twice (off, then on), or run:
   `systemctl --user stop gorca.service && systemctl --user start gorca.service`
   (stopping gorca.service stops gorca-identity too via `PartOf=`; starting uses `/usr/local/bin/gorca`
   for both).
2. Confirm with `ps -eo pid,args | grep /usr/local/bin/gorca` and `systemctl --user status gorca.service`.
3. After confirming speech/keyboard/identity work, the old `<repo>/target/release/gorca` can be
   deleted in a later cleanup.

## Rollback

- Restore units: copy `~/.config/gorca/gorca.service.bak-2026-12-19` and
  `~/.config/gorca/gorca-identity.service.bak-2026-12-19` back to `~/.config/systemd/user/`
  (same names without `.bak-...`), run `systemctl --user daemon-reload`, then toggle gorca off/on.
- Remove `/usr/local/bin/gorca` and `/usr/local/lib/gorca/extensions` if desired.
- `<repo>/target/release/gorca` is still present and unchanged (sha256 matches), so rollback works.
  Note deleted `target/debug` / release build intermediates only affect rebuild time, not the binary.

## Risks / notes

- Keybinding discrepancy: owner expected Super+Alt+S; configured binding is Super+Alt+G. No change made
  to the binding.
- The keybinding command still points into the repo: `<repo>/tools/gorca-toggle.sh`. A later repo-tree
  cleanup must not remove/move it, or the shortcut should be moved to a stable path (e.g. `/usr/local/bin/gorca-toggle`).
- Concurrent builds by other agents occurred during cleanup; `cargo test --workspace` started at 00:32
  while `target/debug` was being removed and may have been affected. No live gorca/gnome-shell/dbus
  process was signalled or restarted.
- `/usr/local/lib/gorca/extensions` keeps WASM Shell/VTE policies; if absent, gorca falls back to its
  native policy implementations.
- Cue sounds dir `~/.local/share/gorca/sounds/default` does not exist (unchanged from before).

## Follow-up: stable toggle script outside the repo (2026-12-19 00:34)

- Installed `/usr/local/bin/gorca-toggle`, owner `root:root`, mode `0755`, 1247 bytes, sha256
  `816a7342959ee93809092bc2de730a6b0c5adb1fe975d4a8ad0ca2fd5880f2ec` (identical to
  `<repo>/tools/gorca-toggle.sh`; atomic install via `.gorca-toggle.tmp` + rename).
- Script has no repo-relative paths (checked for `/www`, `/home`, `target/`, `../` — none), passes
  `bash -n`, and still runs `systemctl --user start/stop gorca.service` using `XDG_RUNTIME_DIR` for
  its lock and `spd-say`/`espeak-ng`/`notify-send` for feedback.
- GNOME keybinding `custom1` updated:
  - Before: `command='<repo>/tools/gorca-toggle.sh'`, `binding='<Super><Alt>g'`, `name='gorca toggle'`.
  - After: `command='/usr/local/bin/gorca-toggle'`, `binding='<Super><Alt>g'`, `name='gorca toggle'`
    (verified with `gsettings get`).
  - Backup of the pre-change dconf subtree:
    `~/.config/gorca/custom1-keybinding.bak-2026-12-19.ini` (`[/]` with binding/command/name).
- Rollback: `gsettings set
  'org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom1/'
  command '<repo>/tools/gorca-toggle.sh'`, or `dconf load
  /org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom1/ <
  ~/.config/gorca/custom1-keybinding.bak-2026-12-19.ini`; optionally remove
  `/usr/local/bin/gorca-toggle`. The repo copy `<repo>/tools/gorca-toggle.sh` is intentionally
  kept for now and can be removed in the later repo-tree cleanup (shortcut no longer depends on it).
