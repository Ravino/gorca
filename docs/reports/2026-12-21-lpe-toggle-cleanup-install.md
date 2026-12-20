# Toggle feedback fix, backup cleanup and final v0.1.0 install

Date: 2026-12-21. Author: linux-platform-engineer. Local commit `359e4a7d` on `main`
(`fix(toggle): prefer espeak-ng feedback and match config dir mode`, not pushed by this
agent); it is included in release tag `v0.1.0` (`d1f679eb`). No live-session start/stop/
restart, and no Orca or gorca signals were sent by this task.

## 1. Summary

- Super+Alt+G feedback now speaks with `espeak-ng -- "$text"` first and uses `spd-say -w`
  only as fallback. Installed `/usr/local/bin/gorca-toggle` matches the fixed release file
  (sha256 `dc8f5416...79bb53`); stub tests cover both the preferred espeak-ng path and the
  spd-say fallback (`M11 SELF PASS: 22/22`).
- `contrib/systemd/gorca.service` now sets `ConfigurationDirectoryMode=0770`, matching the
  actual `~/.config/gorca` mode `0770`. The installed unit reports mode `0770`, daemon-reload
  was run, no restart was done, and no mode-mismatch warning appears in the journal since the
  unit update.
- Removed **35** old gorca backup files/directories across system and user paths; **0** gorca
  `*.bak-*`/legacy copies remain. Protected config, trust store, private directories and the
  active `private-addon` plugin were preserved and verified unchanged.
- Downloaded GitHub release **v0.1.0** assets, verified the bundle `.sha256` and in-tar
  `SHA256SUMS`, and clean-installed the release bundle to normal paths. Installer `--verify`
  passes **27 checks**; binary `gorca d1f679eb` (static musl + UPX), extensions `gorca:ext@0.5.0`,
  plugin digest equals pin, 71 sounds, helper extension, units and settings are installed.
- Live state at end: **Orca is not running**; `gorca.service` is **active** (PID 993737, started
  01:21:14 MSK by the owner/another session, running the pre-install binary inode). This task
  did not touch it; owner should restart gorca once to pick up the new release files.

## 2. Toggle fix and stub tests

`tools/gorca-toggle.sh` (committed in `359e4a7d`):

```sh
say() {
    local text=$1
    # espeak-ng speaks directly and is independent of speech-dispatcher/gorca. spd-say -w can
    # return success while speech-dispatcher 0.12 plays nothing, so it is only the fallback.
    if command -v espeak-ng >/dev/null 2>&1 && timeout 5 espeak-ng -- "$text" >/dev/null 2>&1; then
        return 0
    fi
    if command -v spd-say >/dev/null 2>&1; then
        timeout 5 spd-say -w -- "$text" >/dev/null 2>&1
    fi
}
```

Wording remains concise: `gorca on`, `gorca off`, `gorca start failed`, `gorca stop failed`.
`tools/gorca-fallback.sh` was left unchanged (still announces once via spd-say/notify-send;
not part of this toggle fix). `docs/user-guide/install.md` prerequisite updated accordingly.

`tests/harness/m11_gates.py`:

- `make_announce_stubs` also installs an `espeak-ng` stub logging its arguments.
- `toggle_feedback_prefers_espeak_ng`: inactive->start logs `espeak-ng -- gorca on` and no
  `spd-say` line.
- `toggle_feedback_falls_back_to_spd_say`: with an espeak-ng stub exiting 1, logs
  `espeak-ng -- gorca on` then `spd-say -w -- gorca on`.
- H8 unit content requires `ConfigurationDirectoryMode=0770`.

Verification runs (all inside `tools/private-session.sh --no-display --quiet`):

- `m11_gates.py SELF`: `SELF PASS: 22/22 self checks passed` (includes the two new toggle stub
  checks and existing reset-failed/fallback checks).
- `m11_gates.py H8`: `H8 PASS: units verify clean; StateDirectory probe ok` (static content,
  `systemd-analyze --user verify` rc 0; state-dir probe skipped in private session as designed).
- Installed `/usr/local/bin/gorca-toggle` `cmp` equals the release bundle's fixed script
  (`dc8f5416...79bb53`, 2485 B, mode 0755); no `.bak` created.

## 3. Systemd ConfigurationDirectoryMode

- Measured modes: `~/.config/gorca` = `0770`; `~/.local/state/gorca` = `0700` (unit
  `StateDirectoryMode=0700` matches); `~/.cache/gorca` = `0755` (default matches).
- Added `ConfigurationDirectoryMode=0770` after `ConfigurationDirectory=gorca` in
  `contrib/systemd/gorca.service`.
- Installed unit (0644, content identical to release bundle unit); `systemctl --user daemon-reload`
  was run only. `systemctl --user show gorca.service` reports
  `ConfigurationDirectoryMode=0770`, `ConfigurationDirectory=gorca`,
  `StateDirectoryMode=0700`, `CacheDirectory=gorca`. `systemd-analyze --user verify` on the three
  installed units exits 0. Journal since 00:49 has no `ConfigurationDirectory`/mode warning.

## 4. Cleanup: 35 old gorca backups removed

Removed 16 root-owned and 17 user-owned backups first, plus 2 trust-store backup copies after
confirming the active trust store remains intact. **0** gorca backup candidates remain.

- Root-owned (`sudo`): `/usr/local/bin/gorca.bak-*` (2), `gorca-toggle.bak-*` (3),
  `gorca-fallback.bak-*`, `gorca-fallback.sh.bak-*`, `gorca-settings.bak-*`;
  `/usr/local/lib/gorca/extensions.bak-*` (2 dirs), `settings.bak-*` (dir);
  `/usr/lib/gorca/gorca.telegram-web.bak-2026-12-20` (old addon dir);
  `/usr/local/share/applications/org.gorca.Settings.desktop.bak-*`;
  `/usr/local/share/icons/hicolor/scalable/apps/org.gorca.Settings.svg.bak-*`;
  `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules.bak-*` (2).
- User-owned: `~/.config/gorca/custom1-keybinding.bak-*.ini` (2),
  `gorca-helper@gorca.bak-*` (2 dirs), `gorca.service.bak-*`, `gorca-identity.service.bak-*`,
  `gorca.toml.bak-*` (2), `shell-helper.json.bak-*` (3);
  `~/.config/systemd/user/gorca-{service,identity.service,fallback.service}.bak-*` (5);
  `~/.local/share/gorca/private-addon.bak-2026-12-20`.
- Trust-store backup copies (old copies, not active): `plugin-trust.toml.bak-2026-12-20` and
  `plugin-trust.d/private-addon.manifest.toml.bak-2026-12-20`; the latter was byte-identical
  to the active manifest. Active `plugin-trust.toml`, `plugin-trust.d/private-addon.manifest.toml`
  and private `~/.local/share/gorca/plugins/private-addon` remain untouched.
- `/usr/share/gorca` has only the expected 71 `.wav` cue sounds (no stale files).
- Protected after cleanup (identical to before): `gorca.toml` 0660 sha256 `b148c20a...982521`;
  `preview.env` 0660 `0e6e8d87...16c7eb`; `shell-helper.json` 0600 `476659c3...b76fe1`;
  `plugin-trust.toml` 0600 `4bb634ca...61b5c7`; `plugin-trust.d` 0700; `private-addon`
  manifest `a6f27e6d...5fba8c9f`, wasm `25b67e47...112640`; `~/.local/share/gorca-private`
  present. Unrelated `templehome-*` and `huawei-ont.bak` files were untouched.

## 5. Release v0.1.0 asset and clean final install

Release: <https://github.com/Ravino/gorca/releases/tag/v0.1.0>, tag `v0.1.0` -> commit
`d1f679ebc8f0aab21080e6a270a7dddba8dabae2`. Downloaded to
`/tmp/gorca-release-v0.1.0.MqH66p/` (release evidence kept):

- `gorca-0.1.0-linux-x86_64.tar.gz`: 11,532,696 B; `.sha256` verified OK; actual sha256
  `ab97b0000f681098582008a51ee21008a680303fcff23b81e8bf2d2fec680125` (matches release notes).
- `MANIFEST.txt` (identical inside tarball): `version=0.1.0`, `commit=d1f679eb...`,
  `commit_dirty=no`, `binary_version=gorca d1f679eb`, `binary_size=10701952`,
  `binary_sha256=3414094029dd9511a51e59f489075fbda56525342944e3965fd89df6c7c7f0d5`,
  `binary_static=yes`, `binary_portable=yes`, `binary_libc=musl`, `binary_upx=4.2.4`,
  `binary_upx_args=--best --lzma`, `plugin.gorca.telegram-web.digest=9b7f1ba0...bb37872`,
  `sounds=71`.
- Extracted bundle: `sha256sum -c SHA256SUMS` all OK. Bundle binary: `upx -t` OK; `ldd` "not a
  dynamic executable"; `--version` prints `gorca d1f679eb`; `gorca plugin pins` prints
  `gorca.telegram-web 9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`.
  Bundle includes the fixed toggle script and `ConfigurationDirectoryMode=0770`.

Install: `./install.sh --dry-run` rc 0; `./install.sh --system` rc 0 from the extracted
bundle, normal paths, no live restart. Installed files compared against bundle: extensions,
addon, settings package/i18n/XML, desktop/icon/udev, launcher, helper extension and all three
units match; installed binary sha256 equals `34140940...c7c7f0d5`.

Verification:

- `./install.sh --verify` -> `verify: ok (27 checks)`: binary/toggle/fallback/settings modes,
  settings app/desktop/icon, 8 WASM extension files, 71 sounds, plugin digest matches pin +
  binary embeds pin + root-owned/readable, addons dir only pinned, three units +
  `systemd-analyze --user verify`, udev rule, helper extension 3 files/uuid, keybinding
  Super+Alt+G -> `/usr/local/bin/gorca-toggle`, settings runtime deps ok.
- Extensions: both installed WASM components contain `gorca:ext/types@0.5.0` and
  `hooks/chooser/terminal@0.5.0` (`gorca:ext@0.5.0`).
- Plugin: `/usr/local/bin/gorca plugin digest /usr/lib/gorca/addons/gorca.telegram-web` =
  `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872` (equals pin).
- Private-session smoke with installed binary and `[plugins] enabled = true`:
  `extensions loaded ["ext-gnome-shell", "ext-vte"]`, `plugin loaded
  id=gorca.telegram-web tier=FirstParty`, `plugin runtime ready plugins=["gorca.telegram-web"]`,
  `gorca started workers=16 speech=Ssip topology="single"`, clean SIGTERM stop.
- `gorca diag --out ... --no-journal` in private session rc 0: valid 2,999 B zstd archive,
  `tar --zstd -tf` lists 7 entries (vendored zstd works).
- Protected config after install: modes/hashes unchanged (`gorca.toml`, `preview.env`,
  `shell-helper.json`, `plugin-trust.toml`, `plugin-trust.d`, `private-addon`).

## 6. Live state and owner steps

State at task start: Orca PID 3953639 running, `gorca.service` inactive. During the long
release wait the owner/another session changed state; final read-only check:

- `orca`: not running.
- `gorca.service`: `active` (running), MainPID 993737, started 2026-12-21 01:21:14 MSK;
  `/proc/993737/exe` -> `/usr/local/bin/gorca (deleted)` because the release install replaced
  the binary atomically while this old process kept running. No process was signaled and no
  service was started/stopped/restarted by this task.
- The installer did run `systemctl --user daemon-reload` (unit config reload only) and reloaded
  udev; it updated the Super+Alt+G keybinding.

Owner steps:

1. If Orca is running when you read this, turn it off with **Super+Alt+S** first (Orca is
   currently not running).
2. To run the new v0.1.0 files now, restart our unit once: press **Super+Alt+G twice**
   (off then on) or run `systemctl --user restart gorca.service`. This is required only because
   the running process holds the pre-install (deleted) binary inode; the new binary, extensions
   and pinned plugin will be loaded on that restart.
3. For an audible on/off check, press **Super+Alt+G** while gorca is off to hear `espeak-ng`
   say "gorca on", and again to hear "gorca off" (espeak-ng must be installed; spd-say is the
   fallback). With Orca off, gorca takes the keyboard monitor.
4. The helper extension was updated in place; if it was already enabled and Shell still runs
   the old code, disable/re-enable `gorca-helper@gorca` or log out/back in on the next login
   (not needed if its files were unchanged; installer reports the same procedure).

## 7. Checks, risks and limits

- Checks run: M11 `SELF` 22/22 and `H8` PASS in private session; `systemd-analyze --user
  verify` rc 0; release checksum and `SHA256SUMS`; release install `--verify` 27/27; installed
  binary `--version`/`plugin pins`/`upx -t`/`ldd`; plugin digest=pin; extension WIT 0.5.0
  strings; private-session daemon + plugin + diag smoke; protected-file hashes/modes.
- No push or live-session change was made by this agent beyond installing release files and
  daemon-reload (plus the earlier requested `/usr/local/bin/gorca-toggle` install). Local commit
  `359e4a7d` is on `main` and in tag `d1f679eb`.
- Risks: live gorca (PID 993737) still runs the old inode until the owner restarts; if Orca is
  started again it must be turned off before gorca can take the keyboard monitor; fallback
  script still uses spd-say first (not changed); espeak-ng is required for toggle speech on
  this system; `~/.config/gorca` must remain mode 0770 to match the unit.
- Release evidence kept at `/tmp/gorca-release-v0.1.0.MqH66p/` (asset, checksum, MANIFEST,
  SHA256SUMS, extracted bundle); task logs under `/tmp/lpe-*` and `/tmp/gorca-scratch-*` were
  removed after verification.
