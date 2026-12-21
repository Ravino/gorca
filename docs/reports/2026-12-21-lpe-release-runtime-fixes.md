# Release runtime fixes: UPX + systemd W^X and static libxkbcommon (2026-12-21)

Status: fixed in the working tree on top of `488b70c9`; no commit, no live service/process
change, no install of the new binary. The verified portable binary from this change set is in
`/tmp/lpe-xkbbuild/out/gorca` (unpacked copy beside it), built against the tree before concurrent
`gorca-core` work modified the workspace.

## 1. `gorca-identity.service` SEGV on every start

### Root cause (reproduced)

`contrib/systemd/gorca-identity.service` had `MemoryDenyWriteExecute=yes`. The release binary is
UPX-packed, and UPX decompresses into writable+executable memory before `main`. systemd's W^X
sandbox denies that mapping, so the process dies with SIGSEGV.

Measured with the v0.1.0 release binary (`gorca d1f679eb`, 10,701,952 B) in transient user units
(`systemd-run --user --wait --pipe --collect --unit=... -p MemoryDenyWriteExecute=yes -- ...`):

| Command under `MemoryDenyWriteExecute=yes` | Result |
|---|---|
| UPX-packed `gorca --version` | `Finished with result: core-dump`, `code=dumped, status=11/SEGV`, 40 ms |
| Unpacked (`upx -d`) `gorca --version` | `Finished with result: success`, `status=0/SUCCESS`, 7 ms |
| UPX-packed `gorca --identity-helper` | `Finished with result: core-dump`, `code=dumped, status=11/SEGV`, 60 ms |

The same comparison on the new binary built for this change gave packed `status=11/SEGV` (43 ms)
and unpacked `status=0/SUCCESS`. `gorca.service` already omitted `MemoryDenyWriteExecute` for RT
scheduling and wasmtime JIT; the identity unit was the only unit that still set it.

### Fix

- `contrib/systemd/gorca-identity.service`: removed `MemoryDenyWriteExecute=yes`; documented why
  (UPX unpacking needs W^X; the helper has no JIT). Kept all namespace-free hardening:
  `NoNewPrivileges`, `RestrictSUIDSGID`, `RestrictNamespaces`, `LockPersonality`,
  `RestrictRealtime`, `RestrictAddressFamilies=AF_UNIX`, `SystemCallArchitectures=native`,
  `SystemCallFilter=@system-service` + `~@privileged @resources`, `UMask=0077`.
- `contrib/systemd/gorca.service`: comment now also names UPX unpacking as a reason W^X is not set.
- `tools/install-dev.sh --verify`: new check rejects `MemoryDenyWriteExecute=yes` in the installed
  `gorca-identity.service` (and prints `no MemoryDenyWriteExecute (UPX-compatible)` when absent).
- `tools/release/build-bundle.sh`: before tarring, refuses a bundle whose `gorca.service` or
  `gorca-identity.service` sets `MemoryDenyWriteExecute=yes`.
- `tests/harness/m11_gates.py` H8: checks the identity unit's required hardening lines and rejects
  `MemoryDenyWriteExecute=yes` (or `true`/`1`/`on`) on both `gorca.service` and
  `gorca-identity.service`.
- Docs: `docs/platform/supervision.md` (trade-off and verification), `docs/user-guide/install.md`,
  `docs/release/portable.md`.

### Verification

- `systemd-analyze --user verify contrib/systemd/{gorca,gorca-identity,gorca-fallback}.service`
  -> rc 0; no unit sets `MemoryDenyWriteExecute`.
- New binary `--identity-helper` started directly with `GORCA_IDENTITY_SOCK` in a temp dir:
  socket appeared mode `0600`, parent dir `0700`, log
  `gorca identity helper listening on ...`, request `ID 1 999999 0` answered `NO 1`.
- New binary in a unique transient user unit with `Type=notify`, `NotifyAccess=main` and all the
  identity unit's remaining hardening properties (no W^X): `systemd-run` rc 0, state
  `Result=success ActiveState=active SubState=running`, socket ready (`0600` in `0700`), protocol
  reply `NO 2`; `systemctl --user stop` only that unit -> inactive.
- Private-session daemon smoke with plugins enabled (`[plugins] enabled = true`), run under
  `/usr/bin/unshare -Ur` with the helper socket in the private runtime dir:
  `INFO gorca_daemon: application identities come from the identity helper`,
  `INFO gorca_daemon::plugins: plugin loaded id=gorca.telegram-web tier=FirstParty`,
  `plugin runtime ready plugins=["gorca.telegram-web"]`, and **no** missing-socket warning.
  The v0.1.0 binary in the same setup without a helper socket logs the expected warning
  (`gorca runs in a private user namespace and the identity helper socket is missing ...`).
- `tests/harness/run-m11.sh SELF`: `SELF PASS: 22/22 self checks passed` (rc 0).
- `tests/harness/run-m11.sh H8`: `H8 PASS: units verify clean; StateDirectory probe ok` (rc 0).
- Scratch-prefix install + verify of the new binary/units (no live paths, `--no-udev
  --no-extension --no-keybinding --no-systemctl --no-sudo`): `verify: ok (24 checks)`, including
  `gorca-identity.service: no MemoryDenyWriteExecute (UPX-compatible)`. Adding
  `MemoryDenyWriteExecute=yes` to the scratch unit made `--verify` fail that check (1 of 24).

## 2. `gorca_input_xkb` warning on the static-musl release binary

### Root cause (reproduced)

The release v0.1.0 binary is static-pie musl with no dynamic loader, while
`crates/gorca-input-xkb/src/lib.rs` loaded libxkbcommon with
`dlopen("libxkbcommon.so.0")`. musl's static binary cannot load the distribution's glibc-linked
`libxkbcommon.so.0`, so `Lib::open()` returned `None`:

```
# v0.1.0 binary in tools/private-session.sh --no-display --quiet -- \
#   gorca --no-probe ... --ext-dir=  with GORCA_LAYOUTS=us,ru GORCA_LOG=info
WARN gorca_input_xkb: libxkbcommon is not available: quick-navigation grabs are US-only
```

A repository-wide search found `crates/gorca-input-xkb` was the only Rust code doing runtime
`dlopen`/`dlsym` (`Cargo.lock` has no libloading/dlopen2/xkbcommon crate); other libraries in the
portable binary (vendored static zstd, wasmtime C helpers) are already statically linked.

### Chosen strategy: (b) static musl libxkbcommon 1.7.0

Option (b) was feasible and keeps the no-glibc static-musl binary. Upstream libxkbcommon 1.7.0
(from the pinned GitHub tarball, SHA-256
`20d5e40dabd927f7a7f4342bebb1e8c7a59241283c978b800ae3bf60394eabc4`) builds with meson + musl-gcc
in ~1 s; the release static archive is 611,218 B with no `dlopen` symbols. It is configured for the
same runtime data paths as the distro library:

- `xkb-config-root=/usr/share/X11/xkb`
- `xkb-config-extra-path=/etc/xkb`
- `x-locale-root=/usr/share/X11/locale`

`gorca` still reads the system `xkeyboard-config` data under `/usr/share/X11/xkb` at run time
(present on GNOME desktops); the portable binary itself no longer links `libxkbcommon.so`, so the
runtime `libxkbcommon0` package is not required. A machine without `xkeyboard-config` data still
falls back to the US-only table with the existing warning.

Changes:

- `crates/gorca-input-xkb`: new `static-xkbcommon` feature; `build.rs` links
  `libxkbcommon.a` from `GORCA_XKBCOMMON_LIB_DIR` with `cargo:rustc-link-lib=static=xkbcommon`;
  `lib.rs` declares the eight libxkbcommon entry points directly and constructs `Lib` from them
  under the feature. The native glibc build keeps its `dlopen` path unchanged.
- `crates/gorca-daemon/Cargo.toml`: feature `static-xkbcommon = ["gorca-input-xkb/static-xkbcommon"]`.
- `tools/release/build-portable.sh`: downloads/verifies/caches the pinned libxkbcommon source
  tarball under `<target-dir>/portable-xkbcommon/` (override dir with
  `GORCA_XKBCOMMON_CACHE_DIR`; offline tarball via `--xkbcommon-tarball FILE` or
  `GORCA_XKBCOMMON_TARBALL=FILE`), builds `libxkbcommon.a` with meson/ninja/musl-gcc for the
  Debian/GNOME XKB paths, and builds the daemon with `--features static-xkbcommon` and
  `GORCA_XKBCOMMON_LIB_DIR`. It rejects a built binary that still contains a
  `libxkbcommon.so` string. The sidecar format is unchanged.
- CI/build docs and tooling: `.github/workflows/ci.yml` and `.gitlab-ci.yml` package lists and
  comments, `tools/release/ci-env.sh` checks, `Makefile`, `build-bundle.sh` comments, and
  `docs/release/{portable,gitlab-ci,process,pre-publish}.md` now require
  `meson`, `ninja-build`, `bison` and `curl` (or `wget`).
- Runtime dependency docs/checks: `README.md`, `README.ru.md`, `docs/user-guide/install.md` list
  `xkeyboard-config` data; `tools/install-dev.sh --verify` checks `/usr/share/X11/xkb/symbols/{us,ru}`.
- Licensing: `LICENSE-libxkbcommon` added from the upstream source; `THIRD-PARTY.md` credits
  libxkbcommon 1.7.0; `build-bundle.sh` copies the license file into release bundles.

### Verification

- Musl static-xkbcommon crate tests (built and run against the build-portable cache library):
  `cargo test --locked --target x86_64-unknown-linux-musl -p gorca-input-xkb --features
  static-xkbcommon` -> **7 passed, 0 failed**, including
  `russian_h_key_types_cyrillic_er_and_keeps_h` (physical H types `h` and `Cyrillic_er`),
  `letter_keys_register_their_case_pairs_for_caps_lock`, `shift_digit_row_follows_the_layout` and
  `dvorak_moves_letters`.
- Clippy: `cargo clippy --locked -p gorca-input-xkb --all-targets -- -D warnings` (native dlopen
  path) and `cargo clippy --locked --target x86_64-unknown-linux-musl -p gorca-input-xkb
  --features static-xkbcommon --all-targets -- -D warnings` both pass. (A `clippy::unnecessary_wraps`
  warning in the static path was fixed with a scoped allow; `cargo fmt --all --check` currently
  fails on the untracked concurrent `crates/gorca-core/src/fact_runtime.rs`, not on these files;
  `rustfmt --check` on both touched Rust files passes.)
- New portable binary in `tools/private-session.sh --no-display --quiet -- gorca --no-probe ...
  --ext-dir=` with `GORCA_LAYOUTS=us,ru GORCA_LOG=info`: **zero**
  `libxkbcommon is not available` warnings (v0.1.0 log had one); daemon starts and stops cleanly.
- To prove the statically linked XKB compiler is actually running against the system data, the
  same smoke with `GORCA_LAYOUTS=us,ru,zz_no_such_layout` logs libxkbcommon's own diagnostics
  (`Couldn't find file "symbols/zz_no_such_layout"`, include path `/usr/share/X11/xkb`) and
  `WARN gorca_input_xkb: xkb refused the layout layout=zz_no_such_layout`.
- Binary checks on `/tmp/lpe-xkbbuild/out/gorca` (built 2026-12-21 02:48):
  - `file`: `ELF 64-bit ... statically linked` (packed) / `static-pie linked` (unpacked);
    `ldd`: `not a dynamic executable`; `readelf`: no `INTERP`, no `NEEDED`.
  - `strings`: `libxkbcommon.so` absent from both packed and unpacked binaries; `nm`/`readelf -s`
    show linked `xkb_context_new`, `xkb_keymap_new_from_names`, `xkb_keysym_to_upper`, etc.
  - Size: **46,402,808 B** unpacked -> **10,820,292 B** UPX `--best --lzma` (23.32%; +362,072 B
    unpacked / +121,716 B packed versus the v0.1.0 build); `upx -t` OK; `--version` prints
    `gorca 488b70c9`; packed sha256
    `6745a9f4dd86eb21893fa2a19673c96beba77d7ecd24c706b4c3a691243a7b6a`, unpacked
    `834bc0a480892083298517fc23a98a6aeca71943f9559a0803713c6be58c8bb6`.
  - `gorca plugin pins` matches `plugins/pins.txt` (gorca.telegram-web digest unchanged
    `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`).
  - Packed binary under `MemoryDenyWriteExecute=yes` still `status=11/SEGV`; unpacked succeeds
    (expected: W^X must stay off in the units while UPX is enabled).
- The pinned GitHub codeload URL was fetched independently and SHA-256 matched the constant in
  `build-portable.sh`.

## 3. Remaining / owner actions

- The live installation and running v0.1.0 gorca/owner processes were **not touched**. Install
  the next patch release through the normal installer; the new unit files only take effect after
  `systemctl --user daemon-reload` and a gorca restart (Super+Alt+G twice or
  `systemctl --user restart gorca.service`). The running service still has the old binary marked
  `(deleted)` until restarted.
- `xkeyboard-config` data is a runtime prerequisite for non-US quick navigation; documented in
  README and install guide and checked by `--verify`. On a GNOME desktop it is already present.
- CI runners and local portable builders need `meson`, `ninja-build`, `bison` and `curl` (or
  `wget`) in addition to the previous musl/UPX tools. The first portable build downloads and
  caches the pinned libxkbcommon tarball; offline builds can pass `--xkbcommon-tarball` or
  `GORCA_XKBCOMMON_TARBALL`.
- The final re-run of `build-portable.sh` happened while another agent's untracked
  `crates/gorca-core/src/fact_runtime.rs` was mid-edit and failed compiling `gorca-core`
  (`E0277`/`E0433`/`E0599`); it did not overwrite the verified `/tmp/lpe-xkbbuild/out/gorca`
  binary. The only change after that binary's successful build was the lint-only
  `#[allow(clippy::unnecessary_wraps)]` in `crates/gorca-input-xkb/src/lib.rs`; a clean rebuild
  is still recommended once the concurrent core work compiles.
- No commit was made. `/tmp/lpe-xkbbuild` holds task scratch (source tarball, static library,
  logs, verified binary and unpacked copy); `/tmp/gorca-release-v0.1.0.MqH66p` (release
  evidence) was left untouched.

## 4. Published v0.1.1 clean install and runtime verification (2026-12-21)

Scope: installed the published v0.1.1 release bundle over the existing v0.1.0 normal-path
installation, without restarting the live `gorca.service`, without touching Orca, and without
creating backup clutter. No commit was made for this verification.

### Asset and bundle

- Downloaded
  https://github.com/Ravino/gorca/releases/download/v0.1.1/gorca-0.1.1-linux-x86_64.tar.gz
  to a fresh temp directory: **11,659,452 B**, SHA-256
  `a00e6d20aa192f7650dad95c3d422ac3dbc66181776cf31a73bc1dbd34ea4090` (matches the published
  checksum).
- Extracted `MANIFEST.txt`: version 0.1.1, commit `fd326774`, `commit_dirty=no`, binary
  `gorca fd326774`, binary size **10,820,204 B**, binary sha256
  `d924f1037abf17379edb8bbc802475769644ace793d7a653777f254ac4079627`, UPX 4.2.4, static musl.
- Bundle `SHA256SUMS`: 155 entries, 155 OK, 0 failures; `install.sh` and `tools/install-dev.sh`
  are the bundled copies. `gorca.telegram-web` pin digest
  `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`, 71 sounds,
  `LICENSE-libxkbcommon` present.

### Install and payload verification

- Ran the bundle's `./install.sh --system` from the extracted directory (normal paths:
  `/usr/local/bin/{gorca,gorca-toggle,gorca-fallback,gorca-fallback.sh,gorca-settings}`,
  `/usr/local/lib/gorca/{extensions,settings}`, `/usr/lib/gorca/addons/gorca.telegram-web`,
  `/usr/share/gorca/sounds/default`, `/usr/local/share/{applications,icons}`,
  `~/.config/systemd/user/gorca*.service`, `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules`,
  `~/.local/share/gnome-shell/extensions/gorca-helper@gorca`, Super+Alt+G keybinding).
  Installer rc 0; it uses temp-beside-target + rename (`install_file`, `swap_stage`) and removed
  its staging directories.
- `./install.sh --system --verify`: **`verify: ok (29 checks)`** (full normal layout includes
  the udev, helper-extension, keybinding, identity-W^X-free and XKB-data checks; the earlier
  reduced scratch verification reported 27, while all 29 full-layout checks here pass).
  `systemd-analyze --user verify` on all three units rc 0.
- Installed binary `/usr/local/bin/gorca`: `gorca fd326774`, sha256
  `d924f1037abf17379edb8bbc802475769644ace793d7a653777f254ac4079627`; `upx -t` OK; no
  `INTERP`/`DYNAMIC`/`NEEDED`; no `libxkbcommon.so` string; `gorca plugin pins` prints only
  `gorca.telegram-web 9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`.
- Installed payload equals the bundle byte-for-byte: recursive `diff -r` for
  `/usr/local/lib/gorca/{extensions,settings}` and `/usr/lib/gorca/addons/gorca.telegram-web`,
  `cmp` for all scripts, sounds 71/71 byte-equal, and helper extension 3 files equal
  (`metadata.json` version 3).
- `gorca:ext` **0.5.0** confirmed in both installed WASM extensions: each contains
  `gorca:ext/{types,hooks,terminal,chooser}@0.5.0`. Private-session daemon run with the
  default `/usr/local/lib/gorca/extensions` and a temp config with `[plugins] enabled = true`
  logged `extensions loaded extensions=["ext-gnome-shell", "ext-vte"]`,
  `terminal policy: ext-vte WASM component`, `shell policy: ext-gnome-shell WASM component`,
  `plugin loaded id=gorca.telegram-web tier=FirstParty` and
  `plugin runtime ready plugins=["gorca.telegram-web"]`.
- Private plugin `private-addon` untouched: pre/post SHA-256 and mtime identical for
  `~/.local/share/gorca/plugins/private-addon/{manifest.toml,plugin.wasm,i18n/en.msg,i18n/ru.msg}`
  and `~/.config/gorca/plugin-trust.d/private-addon.manifest.toml`; `gorca.toml` unchanged.
- Clutter scan before and after over `/usr/local/{bin,lib,share,etc}`, `/usr/lib/gorca`,
  `/usr/share/{gorca,applications,icons}`, `/etc/udev/rules.d`, `~/.config/{gorca,systemd/user}`,
  `~/.local/{share/gorca,state/gorca,share/gnome-shell/extensions,bin,lib}`: **no** gorca
  `.bak*`, `.old`, `.orig`, `*.tmp`, `*.gorca-*`, `.gorca-addons-*` or `/tmp/gorca-unit.*`
  entries. Installed binaries/units are atomic replacements; no backups were created.

### Identity helper and live state

- Installed `~/.config/systemd/user/gorca-identity.service` has no `MemoryDenyWriteExecute`
  (the commented rationale remains); all namespace-free hardening
  (`NoNewPrivileges`, `RestrictSUIDSGID`, `RestrictNamespaces`, `LockPersonality`,
  `RestrictRealtime`, `RestrictAddressFamilies=AF_UNIX`, `SystemCallArchitectures=native`,
  `SystemCallFilter`, `UMask=0077`) and `Type=notify` are present.
- Private-session test of the installed `/usr/local/bin/gorca --identity-helper` (socket
  under private `XDG_RUNTIME_DIR`, `GORCA_IDENTITY_CLIENT_UNIT=`): started without SEGV,
  socket mode **0600**, parent dir **0700**, log
  `gorca identity helper listening on ...`, protocol request `ID 1 999999 0` answered `NO 1`;
  SIGTERM waited with exit 143 (clean signal stop), no core dump.
- Live services were not started/stopped/restarted by this verification. `gorca.service`
  remains active/running with the same MainPID **2785754** (started 02:34:18); its
  `/proc/2785754/exe` still reads `/usr/local/bin/gorca (deleted)` because the running process
  has the old v0.1.0 executable mapped. The old `gorca-identity.service` remains in its
  pre-existing failed state (`Result=core-dump`, `ExecMainStatus=11`, `NRestarts=5`,
  start-limit log from 02:34:24); `daemon-reload` loaded the new unit
  (`Need Daemon Reload: no`, `MemoryDenyWriteExecute: no`).

### XKB US+RU private-session smoke

- `GORCA_PASSTHROUGH='GORCA_LAYOUTS GORCA_LOG' GORCA_LAYOUTS=us,ru GORCA_LOG=info
  tools/private-session.sh --no-display --quiet -- timeout -s TERM 3 /usr/local/bin/gorca
  --no-probe --no-pointer --no-cues --no-keyboard --speech=ssip
  --ssip-socket=/nonexistent/ssip.sock --ext-dir=`: daemon started and stopped cleanly
  (`SIGTERM received...`, `gorca stopped`; `timeout` rc 124 expected). Count of
  `libxkbcommon is not available` / `quick-navigation` warnings: **0** (the v0.1.0 log had
  one); the only WARN was `speech backend changed notice=Unavailable` for the deliberately
  nonexistent SSIP socket.

### Toggle stub test

- Installed `/usr/local/bin/gorca-toggle` is byte-identical to bundle `tools/gorca-toggle.sh`.
  Ran it with stub `systemctl`, `espeak-ng`, `spd-say`, `notify-send` first in PATH and a temp
  `XDG_RUNTIME_DIR` (no live systemctl calls): `off` rc 0 (reset-failed, start, `espeak-ng -- gorca on`),
  `on` rc 0 (stop, `espeak-ng -- gorca off`), `fallback` rc 0 (stop fallback, reset-failed,
  start gorca), `espeak_fail` rc 0 (`espeak-ng` then `spd-say -w -- gorca on`), start failure
  rc 1 (`notify-send ... gorca failed to start`, `espeak-ng -- gorca start failed`).
  `espeak-ng` was preferred over `spd-say`; lock file stayed in the temp runtime dir.

### Owner action and expected confirmation

- **Owner restart step: press Super+Alt+G twice**: the first press stops the active old
  `gorca.service`; the second press starts the new v0.1.1 `gorca.service`. No manual
  `daemon-reload` is needed (the installer already ran it), and the old identity start-limit
  interval (10 s) has long elapsed; `Wants=gorca-identity.service` pulls the new helper in.
- Expected after the restart: `gorca --version` -> `gorca fd326774`; `systemctl --user
  is-active gorca.service` -> `active`; `systemctl --user is-active gorca-identity.service`
  -> `active` (running, no SEGV); new MainPID with `/proc/<pid>/exe` -> `/usr/local/bin/gorca`
  (not deleted); journal shows the helper listening and the daemon using the identity helper.
  If the old failed identity unit still reports a start-limit failure, run
  `systemctl --user reset-failed gorca-identity.service` and then restart gorca (Super+Alt+G
  twice or `systemctl --user restart gorca.service`); this touches only our units, never Orca.
- Task download/extraction, toggle stubs and verification logs were temporary and removed
  after this report; no installed temp files remain.

## 5. Published v0.2.0 clean install and runtime verification (2026-12-21)

Scope: installed the published v0.2.0 release bundle over the existing normal-path v0.1.1
installation, keeping owner config/trust/private `private-addon`, without restarting live
gorca or touching live Orca, and without backup clutter. No commit was made.

### Asset and bundle

- Downloaded
  https://github.com/Ravino/gorca/releases/download/v0.2.0/gorca-0.2.0-linux-x86_64.tar.gz
  to a fresh temp directory: **11,904,178 B**, SHA-256
  `fb1bc8235c352ffd24194abdc0b9ca9c441fd1b3735f0bc964f4385589a6d17a` (matches the published
  checksum).
- Extracted `MANIFEST.txt`: version 0.2.0, commit
  `dbd3833173c4f82871679526a30551ff5b2d7e3d` (`dbd383317`), `commit_dirty=no`, built
  2026-12-21T05:18:46Z, binary `gorca dbd383317`, packed size **11,064,316 B**, packed sha256
  `ebe59c99a819351b6e75f797dcb1513dcc7517f55357c34dc52aafdd31ee095a`, unpacked size
  47,299,184 B, unpacked sha256
  `394c22010c6e8177d282aa80e6279f7856401cf0ab5a9806768fd7ddde1c9408`, UPX 4.2.4, static
  musl; `gorca.telegram-web` pin digest
  `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`, 71 sounds,
  `LICENSE-libxkbcommon` present.
- Bundle `SHA256SUMS`: **155 entries, 155 OK, 0 failures**; `install.sh` is the bundled
  wrapper around `tools/install-dev.sh --system`.

### Live state observed before install (read-only)

- Installed binary was v0.1.1: `/usr/local/bin/gorca` `gorca fd326774`, sha256
  `d924f103...079627`.
- `gorca.service` was already **failed** (`Result=timeout` since 04:38:34 MSK; old
  `ExecMainPID=754514` killed with SIGKILL/status 9 after a crash/restart/timeout sequence).
- `gorca-fallback.service` was **active (running)** since 04:38:37, MainPID `754572`
  (`/usr/bin/python3.13 ... orca`).
- `gorca-identity.service` was **active (running)** since 03:35:54, MainPID `3874640`
  (`/usr/local/bin/gorca --identity-helper`).
- These states were not modified by the install: after install gorca.service still failed,
  fallback still active/running with the same PID 754572 (Orca untouched), and identity still
  active/running with PID 3874640, whose `/proc/3874640/exe` now reads
  `/usr/local/bin/gorca (deleted)` because the new binary replaced the old path on disk.

### Install and payload verification

- Ran the bundle's `./install.sh --system` from the extracted directory (normal paths:
  `/usr/local/bin/{gorca,gorca-toggle,gorca-fallback,gorca-fallback.sh,gorca-settings}`,
  `/usr/local/lib/gorca/{extensions,settings}`, `/usr/lib/gorca/addons/gorca.telegram-web`,
  `/usr/share/gorca/sounds/default`, `/usr/local/share/{applications,icons}`,
  `~/.config/systemd/user/gorca*.service`, `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules`,
  `~/.local/share/gnome-shell/extensions/gorca-helper@gorca`, Super+Alt+G keybinding).
  Installer rc 0; atomic file replace and staging-directory swaps only; the installer ran
  `systemctl --user daemon-reload` but did not start/stop/restart any process or Orca.
- `./install.sh --system --verify`: **`verify: ok (29 checks)`**, all 29 OK. (The release
  report's 27-check scratch run used `--no-udev --no-keybinding --no-systemctl --no-sudo`,
  which omits the udev and keybinding checks; the full normal layout has 29 and all pass.)
  `systemd-analyze --user verify` on all three units rc 0.
- Installed `/usr/local/bin/gorca`: `gorca dbd383317`, sha256
  `ebe59c99a819351b6e75f797dcb1513dcc7517f55357c34dc52aafdd31ee095a`; `file` statically linked;
  no `PT_INTERP`/`DYNAMIC`/`NEEDED`; `upx -t` OK (UPX 4.2.4); no `libxkbcommon.so` string;
  `gorca plugin pins` prints only
  `gorca.telegram-web 9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`.
- Installed payload equals the bundle byte-for-byte: recursive `diff -r` for
  `/usr/local/lib/gorca/{extensions,settings}` and `/usr/lib/gorca/addons/gorca.telegram-web`,
  `cmp` for all scripts, sounds 71/71 byte-equal, helper extension 3 files equal.
- Both installed WASM extensions expose `gorca:ext/{types,hooks,terminal,chooser}@0.5.0`.
  Private-session daemon smoke with default `/usr/local/lib/gorca/extensions` and a temp
  `[plugins] enabled = true` config logged `extensions loaded
  extensions=["ext-gnome-shell", "ext-vte"]`, `terminal policy: ext-vte WASM component`,
  `shell policy: ext-gnome-shell WASM component`, `plugin loaded
  id=gorca.telegram-web tier=FirstParty` and `plugin runtime ready
  plugins=["gorca.telegram-web"]`.
- Owner data untouched: pre/post SHA-256 and mtime identical for
  `~/.local/share/gorca/plugins/private-addon/{manifest.toml,plugin.wasm,i18n/en.msg,i18n/ru.msg}`
  and `~/.config/gorca/plugin-trust.d/private-addon.manifest.toml`; `gorca.toml` unchanged.
- Clutter scan before and after over all normal install/config/state paths found **no**
  gorca `.bak*`, `.old`, `.orig`, `*.tmp`, `*.gorca-*`, `.gorca-addons-*` or
  `/tmp/gorca-unit.*` entries.

### Identity helper, XKB and toggle stub tests

- Installed `gorca-identity.service` has no `MemoryDenyWriteExecute`, keeps the namespace-free
  hardening and `Type=notify`; `systemd-analyze --user verify` rc 0.
- Private-session test of installed `/usr/local/bin/gorca --identity-helper` (private runtime
  dir, `GORCA_IDENTITY_CLIENT_UNIT=`): started without SEGV, socket mode **0600**, parent dir
  **0700**, log `gorca identity helper listening on ...`, request `ID 1 999999 0` answered
  `NO 1`; SIGTERM wait rc 143, no core dump.
- XKB US+RU private session: `GORCA_PASSTHROUGH='GORCA_LAYOUTS GORCA_LOG'
  GORCA_LAYOUTS=us,ru GORCA_LOG=info tools/private-session.sh --no-display --quiet --
  timeout -s TERM 3 /usr/local/bin/gorca --no-probe --no-pointer --no-cues --no-keyboard
  --speech=ssip --ssip-socket=/nonexistent/ssip.sock --ext-dir=`: started/stopped cleanly
  (`timeout` rc 124 expected), **0** `libxkbcommon is not available`/`quick-navigation`
  warnings (only `speech backend changed notice=Unavailable` for the nonexistent SSIP socket).
  Bad-layout probe `GORCA_LAYOUTS=us,ru,zz_no_such_layout` logged libxkbcommon errors for
  `symbols/zz_no_such_layout` searching `/usr/share/X11/xkb` and
  `gorca_input_xkb: xkb refused the layout layout=zz_no_such_layout`, confirming the static
  parser is active.
- Toggle stub test: installed `/usr/local/bin/gorca-toggle` is byte-identical to bundle
  `tools/gorca-toggle.sh`; run with stub `systemctl`, `espeak-ng`, `spd-say`, `notify-send`
  first in PATH and a temp `XDG_RUNTIME_DIR` (no live calls): `off` rc 0 (reset-failed, start,
  `espeak-ng -- gorca on`), `on` rc 0 (stop, `espeak-ng -- gorca off`), `fallback` rc 0
  (stop fallback, reset-failed, start gorca), `espeak_fail` rc 0 (`espeak-ng` then
  `spd-say -w -- gorca on`), start failure rc 1 (`notify-send ... gorca failed to start`,
  `espeak-ng -- gorca start failed`).

### Owner action and expected confirmation

- **Current live state is the crash-loop fallback**, so the exact owner step is **press
  Super+Alt+G once** (not twice): the toggle stops only our `gorca-fallback.service` (ending
  the Orca process that unit started), clears `gorca.service` failed/start-limit state with
  `systemctl --user reset-failed gorca.service`, and starts the new v0.2.0 `gorca.service`.
  A second press would stop the newly started gorca. No manual `daemon-reload` is needed.
  Equivalent explicit sequence, if preferred:
  `systemctl --user stop gorca-fallback.service && systemctl --user reset-failed gorca.service
  && systemctl --user start gorca.service`.
- The live identity helper is still the old v0.1.1 process (mapped as deleted). It is
  protocol-compatible and already active; to also make the helper process run the v0.2.0
  binary, run `systemctl --user restart gorca-identity.service` (brief socket rebind; no
  gorca/Orca impact) before or after the start above.
- Expected confirmation after the owner action: `gorca --version` -> `gorca dbd383317`;
  `systemctl --user is-active gorca.service` -> `active`;
  `gorca-fallback.service` -> `inactive`; `gorca-identity.service` -> `active` (and its
  `/proc/<pid>/exe` is `/usr/local/bin/gorca`, not deleted after the optional restart); new
  gorca MainPID whose `/proc/<pid>/exe` -> `/usr/local/bin/gorca`; journal shows the helper
  listening. If gorca starts in safe mode after the prior crash loop, leave it with
  `gorca safe-mode off` (or `gorca+Ctrl+Shift+D`) once the stability issue is cleared.
- Task download/extraction, toggle stubs and verification logs were temporary and removed
  after this report; no installed temp files remain.
