# Portable Linux x86_64 release binary

Status: implemented 2026-12-20 and shipped in the `v0.1.0` GitHub release bundle; static
libxkbcommon 1.7.0 and the UPX-compatible identity unit shipped in `v0.1.1` and continue through
`v0.11.0` (v0.1.0's
static-musl binary could not dlopen the distribution's glibc `libxkbcommon.so.0`, so
Russian/other layouts fell back to US-only quick-navigation grabs, and its identity unit set
`MemoryDenyWriteExecute=yes`, which crashed the UPX-packed helper). Companion documents: [`debian.md`](debian.md)
(Debian packages and source package), [`apt-repo.md`](apt-repo.md) (signed apt repository),
[`gitlab-ci.md`](gitlab-ci.md), [`process.md`](process.md), [`pre-publish.md`](pre-publish.md).

Release bundles ship a **portable static-musl `gorca` binary, UPX-packed by default** (the
`.deb` packages ship the static-musl daemon unpacked, built from the same source with full LTO
for byte-reproducible packages; see [`debian.md`](debian.md)). It has no
dynamic loader, no glibc dependency, no `libzstd.so`, no `libxkbcommon.so`, and no other
shared-library requirement, so the same file runs on Debian, Ubuntu, Arch, Fedora and musl-based
systems without matching the build machine's glibc. Layout-aware quick navigation still reads the
system XKB data under `/usr/share/X11/xkb` (`xkeyboard-config`, present on GNOME desktops) at run
time; a machine without that data falls back to the US-only table with one warning.

Beside the daemon the bundle ships a **host-glibc `gorca-braille-helper` sidecar** at
`libexec/gorca/gorca-braille-helper` (ADR-0009 §3.2/§8.2). The static-musl daemon cannot `dlopen`
glibc `libbrlapi`/`liblouis`, so the helper is a separate dynamically linked process that loads
them at runtime; without the helper or its optional libraries, braille reports `Unavailable` and
everything else keeps working.

The bundle also ships the optional **Web Bridge** (ADR-0040 W-2, preview, config default
`[webbridge] enabled=false`): a static-musl native-messaging host at
`libexec/gorca/gorca-webbridge` and the first-party `gorca-web` WebExtension assets at
`share/gorca/webbridge/{chromium,firefox}/` (`manifest.json`, `background.js`, `content.js`).
The installer places them at `PREFIX/libexec/gorca/gorca-webbridge` and
`PREFIX/share/gorca/webbridge`, but never loads an extension into a browser and never creates a
native-messaging manifest: the user loads the extension explicitly and runs
`gorca webbridge install --browser firefox,chromium` (see [`webbridge.md`](#web-bridge-host-and-gorca-web-webextension)).

## Portability target (measured)

| Property | Value |
|---|---|
| Architecture / ABI | x86_64, SysV Linux ELF, static-pie (`ET_DYN` with self-relocation, no `PT_INTERP`) |
| Rust target | `x86_64-unknown-linux-musl` (Rust 1.99.1) |
| libc | musl, statically linked; **0 `GLIBC_*` symbol versions** |
| Shared libraries | none: `ldd bin/gorca` reports `statically linked`; `NEEDED` is empty; libxkbcommon 1.7.0 is linked statically from upstream source with musl-gcc |
| Runtime data | `/usr/share/X11/xkb` (`xkeyboard-config`) for non-US layouts |
| CPU baseline | x86-64-v1 (SSE2); faster paths are dispatched at runtime by `gorca-cpu` |
| Kernel baseline | Linux 3.2+ x86_64 (Rust's Linux baseline; static-pie needs only ET_DYN support). In practice any distro able to run GNOME 48 / AT-SPI / Wayland works; verified on Debian 13, kernel 7.3.4+deb13-amd64 |
| Unpacked size | 46,040,736 B (v0.1.0-era build `883f1e83`, CI build-only artifact; sha256 `9ff1604c...e76de4b`) |
| UPX `--best --lzma` size | 10,698,576 B (23.24% of unpacked; UPX 4.2.4; sha256 `98ff3db3...25c8904`) |

Measured 2026-12-21 with the static libxkbcommon 1.7.0 change set on top of `488b70c9`:
**46,402,808 B** unpacked -> **10,820,292 B** UPX `--best --lzma` (23.32%; +362,072 B unpacked,
+121,716 B packed versus the v0.1.0 build). Packed sha256
`6745a9f4dd86eb21893fa2a19673c96beba77d7ecd24c706b4c3a691243a7b6a`; unpacked sha256
`834bc0a480892083298517fc23a98a6aeca71943f9559a0803713c6be58c8bb6`.

Compare the native glibc build: `GLIBC_2.39` symbols (`pidfd_spawnp`, `pidfd_getpid`) are required
by the Debian 13 toolchain, which excludes Debian 11 and Ubuntu 20.04 (glibc 2.31). An old-glibc
container/sysroot build would cap at glibc 2.31 and still require a matching static libzstd; the
static-musl build removes that baseline entirely, so that fallback was not used.

## Source adjustments needed for musl

- `crates/gorca-rt/src/sched.rs`: `sched_param` is constructed through a small helper because
  musl's struct layout carries reserved scheduling fields and cannot use the glibc struct literal.
  The priority field is the only field the kernel reads for `SCHED_OTHER`/`SCHED_FIFO`.
- `crates/gorca-rt/src/wait.rs`: allows musl's deprecated `libc::time_t` alias for the futex helper
  (it is still 64-bit on x86_64).
- `crates/gorca-diag/Cargo.toml`: `zstd` is built **vendored and statically** (`default-features =
  false`, without the `pkg-config` feature). `gorca-diag` still compresses diagnostic bundles with
  zstd, but the daemon no longer links `libzstd.so`. This also removes `pkg-config`/`libzstd-dev`
  from the build requirements for native builds.
- `crates/gorca-input-xkb`: the default native build still loads the system library with
  `dlopen("libxkbcommon.so.0")`. The `static-xkbcommon` feature (enabled only by
  `build-portable.sh` through `--features gorca-daemon/static-xkbcommon`) declares the eight
  libxkbcommon entry points directly and links `libxkbcommon.a` built by upstream meson with
  `musl-gcc`, configured with `xkb-config-root=/usr/share/X11/xkb`,
  `xkb-config-extra-path=/etc/xkb`, `x-locale-root=/usr/share/X11/locale`. A static-pie ELF has
  no dynamic loader, so the musl binary cannot dlopen the distro's glibc library; the linked copy
  also removes any runtime `libxkbcommon0` package requirement.

## Building

Prerequisites (Debian/Ubuntu):

```sh
rustup target add x86_64-unknown-linux-musl
sudo apt-get install --no-install-recommends musl-tools upx-ucl \
    meson ninja-build bison curl python3
```

`build-bundle.sh` additionally needs `python3` to build and validate the `gorca-web`
WebExtension assets with `contrib/webbridge/tools/build_extension.py`.

Other distros: any musl C compiler named `x86_64-linux-musl-gcc` or `musl-gcc` (wasmtime's C
helpers, zstd-sys and libxkbcommon need it), meson + ninja + bison (and curl or wget) to build
static libxkbcommon, and UPX 4.x if packing.

`build-portable.sh` downloads the upstream libxkbcommon 1.7.0 source tarball from a pinned
GitHub URL, verifies its pinned SHA-256, and caches it under
`<target-dir>/portable-xkbcommon/` (override the directory with `GORCA_XKBCOMMON_CACHE_DIR`, or
supply an offline copy with `--xkbcommon-tarball FILE` / `GORCA_XKBCOMMON_TARBALL=FILE`). The
built `libxkbcommon.a` is cached there too; every build is configured for the standard XKB data
paths and linked into the musl binary. The script also rejects a built binary that still contains
a `libxkbcommon.so` reference.

```sh
# Direct portable binary (defaults: target/portable/gorca + gorca.portable.env)
. ./env.sh
tools/release/build-portable.sh --target-dir /tmp/gorca-portable-target --out /tmp/gorca

# Or via make
make portable

# Release bundle (portable + UPX is the default; ext/plugins/sounds/settings/helper included)
tools/release/build-bundle.sh --target-dir /tmp/gorca-release-target --out /tmp/gorca-release
```

`build-portable.sh` options:

- `--out FILE` — output path (default `<target-dir>/portable/gorca`); writes
  `FILE.portable.env` with `format`, `target`, `libc`, `static`, `upx`, `upx_args`,
  `unpacked_size`, `unpacked_sha256`, `binary_size`, `binary_sha256`, `binary_version`.
- `--target-dir DIR`, `--jobs N` — `CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS`.
- `--xkbcommon-tarball FILE` — use this libxkbcommon 1.7.0 source tarball (same pinned SHA-256)
  instead of downloading it; `GORCA_XKBCOMMON_TARBALL` is the environment equivalent.
- `--no-upx` — leave the static musl binary unpacked.
- `--keep-unpacked` — also write `FILE.unpacked`.
- `--braille-helper-out FILE` — output path for the host-glibc `gorca-braille-helper` (default:
  `gorca-braille-helper` beside `--out`); `--no-braille-helper` skips it.
- `--webbridge-out FILE` — output path for the static-musl `gorca-webbridge` host (default:
  `gorca-webbridge` beside `--out`); `--no-webbridge` skips it.

`build-bundle.sh` builds the portable binary, the host-glibc helper and the static-musl Web
Bridge host by default and keeps `--no-portable` as the escape hatch for the previous native
glibc build (the helper and Web Bridge host are still included). `--no-upx` skips packing.
`--build-only DIR` writes `DIR/gorca` (plus `DIR/gorca.portable.env` for portable),
`DIR/gorca-braille-helper`, `DIR/gorca-webbridge`, `DIR/webbridge/` (gorca-web WebExtension
assets), `DIR/extensions/` and `DIR/plugins/`; the package job's
`--no-build --bin build-out/gorca` reads that sidecar and the sibling helper, Web Bridge host
and `webbridge/` tree automatically (or pass `--braille-helper PATH`, `--webbridge-host PATH`,
`--webbridge-ext DIR` to `build-bundle.sh`) and records in `MANIFEST.txt`:

```text
binary_static=yes
binary_portable=yes
binary_libc=musl
binary_upx=4.2.4
binary_upx_args=--best --lzma
binary_unpacked_size=46040736
binary_unpacked_sha256=<sha256>
braille_helper_path=libexec/gorca/gorca-braille-helper
braille_helper_size=<bytes>
braille_helper_sha256=<sha256>
braille_helper_libc=glibc
braille_helper_static=no
braille_helper_runtime_libs=libbrlapi.so.0.8,libbrlapi.so.0,liblouis.so.20,liblouis.so
webbridge_host_path=libexec/gorca/gorca-webbridge
webbridge_host_size=<bytes>
webbridge_host_sha256=<sha256>
webbridge_host_libc=musl
webbridge_host_static=yes
webbridge_extension_path=share/gorca/webbridge
webbridge_extension_version=<manifest version>
webbridge_extension_browsers=chromium,firefox
```

Prebuilt binaries without a sidecar are still accepted by `--no-build` for compatibility; static
and UPX are detected best-effort and libc is reported as `unknown`. The helper must be supplied
(or found as the sibling of `--bin`). The rest of the bundle layout is unchanged: `bin/gorca` is
the packed static binary, `libexec/gorca/gorca-braille-helper` is the host-glibc sidecar, with
extensions `@0.5.0`, pinned first-party plugins, sounds, settings app, helper extension, units
and `install.sh` alongside it.

## Braille helper sidecar (host glibc)

- **Path contract** (`crates/gorca-daemon/src/wire.rs`): the daemon resolves
  `GORCA_BRAILLE_HELPER`, then `<exe dir>/gorca-braille-helper`, then
  `<exe dir>/../libexec/gorca/gorca-braille-helper`. In the bundle the daemon is `bin/gorca`, so
  `libexec/gorca/gorca-braille-helper` resolves both in place and after installation to
  `<prefix>/bin/gorca` + `<prefix>/libexec/gorca/gorca-braille-helper`. The dev build uses the
  sibling `<target dir>/release/gorca-braille-helper`.
- **Build:** `cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper`
  for the host glibc target (`x86_64-unknown-linux-gnu`); never the static musl target. The
  helper `dlopen`s `libbrlapi.so.0.8` (fallback `libbrlapi.so.0`) and `liblouis.so.20` (fallback
  `liblouis.so`) at runtime, so `libbrlapi-dev`/`liblouis-dev` are not build dependencies.
  `build-portable.sh` builds it beside the portable binary by default; `build-bundle.sh` always
  packages it (and verifies it is a dynamic glibc ELF, not static musl) and `ci-env.sh` checks
  the host toolchain target, x86_64 host and `readelf`.
- **Runtime dependencies (optional):** on Debian/Ubuntu `libbrlapi0.8` (or `brltty`),
  `liblouis20` and `liblouis-data` (tables under `/usr/share/liblouis/tables`). If either library
  or its ABI is missing, the helper reports `Unavailable`; braille is unavailable and the rest of
  gorca keeps working.
- **Portability limit:** the helper is dynamically linked against the build host's glibc (for
  example `GLIBC_2.39` on Debian 13), so it targets hosts with that glibc or newer; musl-only
  systems and older-glibc hosts run the static-musl daemon without braille, or build a native
  helper (`cargo build --release -p gorca-braille-brlapi --bin gorca-braille-helper`) and point
  `GORCA_BRAILLE_HELPER` at it.
- **Installer:** `tools/install-dev.sh --system` installs the helper to
  `PREFIX/libexec/gorca/gorca-braille-helper` (source: `--braille-helper PATH`,
  `GORCA_BRAILLE_HELPER_BIN`, the sibling of `--bin`, or an automatic host-glibc build from the
  source tree); the dev layout builds/installs it beside `GORCA_BIN`. `install.sh` passes the
  bundled helper explicitly. `--verify` checks mode 0755 and that the helper is a dynamic glibc
  ELF; `--no-braille-helper` skips it. `--uninstall` removes the system-layout helper and its
  empty `libexec/gorca` directory.
- **MANIFEST:** `braille_helper_path`, `braille_helper_size`, `braille_helper_sha256`,
  `braille_helper_libc=glibc`, `braille_helper_static=no`, `braille_helper_runtime_libs`.
  `SHA256SUMS` covers the helper file like every other bundle file.
- **Pre-publish audit:** `tools/release/pre-publish-audit.sh --bundle` fails if the helper is
  missing, not executable, or not a dynamic glibc ELF.

## Web Bridge host and gorca-web WebExtension

- **Paths:** the host is `libexec/gorca/gorca-webbridge` in the bundle and
  `PREFIX/libexec/gorca/gorca-webbridge` after installation (the path expected by
  `gorca webbridge install` on a `/usr` install); the extension assets are
  `share/gorca/webbridge/{chromium,firefox}/` in the bundle and
  `PREFIX/share/gorca/webbridge/{chromium,firefox}/` after installation. The assets are plain
  unpacked files for the user to load in the browser (Chromium/Chrome: `chrome://extensions` →
  Load unpacked; Firefox: temporary add-on via `about:debugging` or a signed package).
- **Build:** the host is built statically for `x86_64-unknown-linux-musl`
  (`cargo build --release --locked --target x86_64-unknown-linux-musl -p gorca-webbridge --bin
  gorca-webbridge`) and verified static (no `PT_INTERP`/`NEEDED`, not UPX-packed).
  `build-portable.sh` builds it beside the portable binary by default; `build-bundle.sh` always
  stages it. The WebExtension assets are built by
  `python3 contrib/webbridge/tools/build_extension.py --out DIR`, which copies `extension/src`
  with the Chromium (pinned `key`, MV3 `service_worker`) and Firefox (gecko id
  `gorca-web@gorca.local`, MV3 `background.scripts`) manifests; the builder and
  `build-bundle.sh` validate both trees (exactly `manifest.json`, `background.js`,
  `content.js`, non-empty, MV3 `gorca-web`, pinned IDs).
- **Installer:** `tools/install-dev.sh --system` installs the host to
  `PREFIX/libexec/gorca/gorca-webbridge` (source: `--webbridge-host PATH`,
  `GORCA_WEBBRIDGE_BIN`, the sibling of `--bin`, or an automatic host-target build from the
  source tree) and the assets to `PREFIX/share/gorca/webbridge` (source:
  `--webbridge-ext-src DIR`, `GORCA_WEBBRIDGE_EXT_SRC`, the sibling `webbridge/` tree, or an
  automatic build into the Cargo target directory); the dev layout keeps the host beside
  `GORCA_BIN` and the assets under `XDG_DATA_HOME/gorca/webbridge`. `--webbridge-ext-dir DIR`
  overrides the asset destination; `--no-webbridge` skips host and assets. `install.sh` passes
  the bundled host and assets explicitly. `--verify` checks the host mode 0755/ELF and the
  asset tree modes and manifests; `--uninstall` removes the host and assets and their empty
  directories. The installer prints the explicit `gorca webbridge install` command (with
  `--host PREFIX/libexec/gorca/gorca-webbridge` when the prefix is not `/usr`); it never runs
  it and never touches browser profiles.
- **No post-install manifests:** neither the bundle installer nor the Debian package writes a
  native-messaging manifest or a browser profile entry. `gorca webbridge install` remains an
  explicit user action.
- **Pre-publish audit:** `tools/release/pre-publish-audit.sh --bundle` fails if the host is
  missing, not executable, not static (PT_INTERP/NEEDED), UPX-packed, or if either browser's
  three extension files are missing/empty or the manifests are invalid.

## UPX

`build-portable.sh` runs `upx --best --lzma` and `upx -t`, then checks the packed binary's
`--version`. The installer's compiled-pin check (`tools/install-dev.sh`) cannot find the pin
text with `grep` inside a packed binary, so it falls back to `gorca plugin pins`, a read-only
CLI command that prints the daemon's compiled-in pin list; both unpacked and packed binaries
self-check through it. Measured on the version `883f1e83` build:

- 46,040,736 B -> 10,698,576 B (23.24%, saving 35,342,160 B; ~28 s to pack on this host).
- Packed `--version` works; a private-session daemon smoke test with the installed extensions and
  first-party `gorca.telegram-web` reaches `plugin runtime ready plugins=["gorca.telegram-web"]`,
  loads the WASM plugin (wasmtime, mmap, threads, D-Bus) and shuts down cleanly on SIGTERM.

Trade-offs and limits:

- UPX's in-place decompressor adds startup work: `gorca --version` averaged **~825 ms** packed
  vs ~2.7 ms unpacked in 20 runs on this host (earlier run ~806 ms vs ~0.9 ms). The daemon pays this once at process start
  (systemd start or a Super+Alt+G restart); steady-state keypress-to-speech latency is unaffected
  because the code is already decompressed in memory.
- UPX-packed executables can trigger heuristic antivirus warnings and some hardened kernels
  disallow executable anonymous mappings/UPX markers; if that matters, build with `--no-upx` and
  ship the 46 MB static musl binary (same portability).
- **systemd `MemoryDenyWriteExecute=yes` is incompatible with the packed binary.** UPX unpacks
  into writable+executable memory at start-up; under that property the packed `gorca --version`
  and `gorca --identity-helper` die with SIGSEGV before `main`, while the unpacked (`--no-upx` or
  `upx -d`) binary succeeds (measured 2026-12-21 in a transient user unit: packed
  `code=dumped, status=11/SEGV`, unpacked `status=0/SUCCESS`). `gorca.service` already omitted
  W^X for RT scheduling/wasmtime JIT; `gorca-identity.service` now omits it too (v0.1.0 had
  `MemoryDenyWriteExecute=yes`, which caused an identity-helper crash loop on every start). If
  you ship an unpacked binary you may re-enable W^X on both units; the released units keep it
  off for both forms.
- UPX output is tied to the UPX version (4.2.4 here); `MANIFEST.txt` and `gorca.portable.env`
  record the version and both packed/unpacked hashes.
- The binary is run from the filesystem normally; no installer or runtime change is needed (the
  bundled `install.sh`/`tools/install-dev.sh` installs it as `/usr/local/bin/gorca`, mode 0755).

## Verification

The portable build is checked by `build-portable.sh` and can be re-checked manually:

```sh
file bin/gorca                 # ELF 64-bit ... statically linked (or "no section header" when packed)
ldd bin/gorca                  # statically linked / not a dynamic executable
readelf -l bin/gorca           # no INTERP segment; static-pie is ET_DYN
objdump -T bin/gorca           # no dynamic symbols / no GLIBC_* imports
upx -t bin/gorca               # packed: OK (UPX 4.2.4)
strings bin/gorca | grep -F 'libxkbcommon.so'  # no output: statically linked, no runtime dlopen
bin/gorca --version            # gorca <commit>
bin/gorca plugin pins          # compiled-in first-party pin list (also used by installers)

# Host-glibc braille helper sidecar:
file libexec/gorca/gorca-braille-helper       # ELF 64-bit ... dynamically linked
readelf -l libexec/gorca/gorca-braille-helper # has INTERP (not static musl)
readelf -d libexec/gorca/gorca-braille-helper | grep libc.so.6
ldd libexec/gorca/gorca-braille-helper        # libc.so.6 + libgcc_s.so.1 only (libraries are dlopen'd)
grep '^braille_helper' MANIFEST.txt
grep gorca-braille-helper SHA256SUMS

# Web Bridge host + gorca-web WebExtension assets:
file libexec/gorca/gorca-webbridge               # ELF 64-bit ... statically linked
readelf -l libexec/gorca/gorca-webbridge         # no INTERP
readelf -d libexec/gorca/gorca-webbridge         # no NEEDED
ls share/gorca/webbridge/{chromium,firefox}      # manifest.json background.js content.js
grep '^webbridge_' MANIFEST.txt
grep -E 'gorca-webbridge|share/gorca/webbridge' SHA256SUMS
tools/private-session.sh --no-display --quiet -- bin/gorca ...  # daemon + plugins smoke

# Static xkbcommon + Russian layout:
GORCA_XKBCOMMON_LIB_DIR=<target-dir>/portable-xkbcommon \
  cargo test --locked --target x86_64-unknown-linux-musl -p gorca-input-xkb \
  --features static-xkbcommon            # 7/7 tests incl. Cyrillic_er on physical H
```

## CI

Both GitHub Actions (`.github/workflows/ci.yml`) and GitLab CI (`.gitlab-ci.yml`) install
`binutils`, `musl-tools`, `upx-ucl`, `meson`, `ninja-build`, `bison` and `curl`, and add the
`x86_64-unknown-linux-musl` target alongside `wasm32-wasip2`. The build job runs
`tools/release/build-bundle.sh --build-only build-out`, which produces the portable UPX-packed
`gorca` (with statically linked libxkbcommon), its `gorca.portable.env` sidecar and the
host-glibc `build-out/gorca-braille-helper`, the static-musl `build-out/gorca-webbridge` host
and the `build-out/webbridge/` gorca-web assets; the package job runs
`build-bundle.sh --no-build --bin build-out/gorca ...` and picks up the sidecar, the sibling
helper, the Web Bridge host and the sibling `webbridge/` tree automatically. `tools/release/ci-env.sh` checks the musl target, musl compiler,
meson/ninja/bison, curl-or-wget, UPX, `readelf`, the x86_64 host and the
`x86_64-unknown-linux-gnu` host toolchain before jobs start. No `pkg-config`, `libzstd-dev`,
`libbrlapi-dev` or `liblouis-dev` package is required. The libxkbcommon tarball is cached under
the target directory (`portable-xkbcommon/`), so a job with a warm target cache does not download
it again.
