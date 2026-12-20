# Portable UPX-packed gorca release binary

Date: 2026-12-20. Author: linux-platform-engineer. Base commit: `883f1e83` (working tree,
uncommitted as requested). Scope: reusable portable release build, UPX packing, bundle/CI
integration, documentation. No commit, push or live-session restart.

## 1. Result in one page

- **Approach:** static `x86_64-unknown-linux-musl` Rust binary (`-static-pie`, no `PT_INTERP`,
  no `NEEDED`, no `GLIBC_*` symbols), packed with `upx --best --lzma` (UPX 4.2.4).
- **Portability:** runs on any x86_64 Linux with SSE2 baseline; no glibc version, no
  `libzstd.so`, no other shared libraries. The previous native Debian 13 binary required
  `GLIBC_2.39` (`pidfd_spawnp`, `pidfd_getpid`), which excludes Debian 11 and Ubuntu 20.04
  (glibc 2.31). The old-glibc container fallback was not needed.
- **Size:** 46,040,736 B unpacked -> 10,698,576 B UPX-packed (23.24% of original, 35,342,160 B
  saved; final CI-style build-only artifact). Startup decompression cost: `--version` averages
  ~825 ms packed vs ~2.7 ms unpacked in 20 runs (earlier run ~806 ms vs ~0.9 ms); paid once at
  daemon start, not per keypress.
- **Verification:** packed binary passes `upx -t`, `--version`, `plugin pins`, a private-session
  daemon + wasmtime plugin smoke test, and a `gorca diag` zstd bundle round trip. Bundle build,
  audit and scratch install/verify pass with the portable binary.
- **Bundle/CI:** `build-bundle.sh` now builds the portable UPX binary by default (with
  `--no-portable` and `--no-upx` escapes), records a sidecar/manifest, and keeps all extensions,
  first-party plugins, sounds, settings, helper extension, units and `install.sh`. GitHub Actions,
  GitLab CI, `ci-env.sh` and `Makefile` are updated.

## 2. Approach: static musl vs old-glibc fallback

### Evidence from the native binary

`objdump -T /usr/local/bin/gorca` (native glibc build from this host, Debian 13) shows a
maximum symbol version of `GLIBC_2.39`, including `pidfd_spawnp` and `pidfd_getpid`. A binary
built this way cannot start on Debian 11 / Ubuntu 20.04, whose glibc is 2.31. Building in an
older-glibc container would cap at glibc 2.31 but would still leave a glibc dependency and
require a matching static `libzstd` or system `libzstd-dev` in every build environment.

### Chosen: static musl

- Rust target `x86_64-unknown-linux-musl` produces a static-pie `ET_DYN` executable with its own
  musl libc and startup code: `readelf -l` has no `INTERP`, `readelf -d` has no `NEEDED`,
  `ldd` reports `statically linked`, and `objdump -T` has no dynamic symbols and no `GLIBC_*`.
- CPU baseline is x86-64-v1 (SSE2); runtime dispatch in `gorca-cpu` still selects faster paths.
- Kernel baseline is Rust's x86_64 Linux baseline (Linux 3.2+); static-pie needs only ordinary
  ET_DYN support. Practically, any distro that can run GNOME 48 / AT-SPI / Wayland works.
  Verified on Debian 13, kernel 7.3.4+deb13-amd64; not booted on an older distro in this task.

### Changes required to build on musl

1. `musl-tools` installed via apt (see section 8); wasmtime's build script compiles `helpers.c`
   and zstd-sys compiles C, so `x86_64-linux-musl-gcc` / `musl-gcc` must be present.
   `build-portable.sh` detects the compiler and exports `CC_x86_64_unknown_linux_musl`.
2. `crates/gorca-rt/src/sched.rs`: musl's `libc::sched_param` layout has reserved scheduling
   fields, so the glibc struct literal does not compile. Added
   `sched_param_with_priority()` (cfg-selected: zero-initialized struct on musl, literal on
   glibc) and used it in `policy_of`, `set_policy` and the `SIGXCPU` handler.
3. `crates/gorca-rt/src/wait.rs`: `#[cfg_attr(target_env = "musl", allow(deprecated))]` on the
   futex helper for musl's deprecated `libc::time_t` alias warning.
4. `crates/gorca-diag/Cargo.toml`: dropped the `zstd` `pkg-config` feature so `zstd-sys` builds
   vendored static zstd. Leaving `pkg-config` on musl pulled the system glibc `libzstd.a` and
   glibc `libc.a` into the link (undefined `log2`/`pow`/`__gcc_personality_v0`), and also made
   native builds depend on `pkg-config`/`libzstd-dev`. Vendored zstd removes both the link
   problem and the build dependency; `gorca diag` zstd output is verified in section 4.
5. UPX compresses the compiled-in `plugins/pins.txt` strings, so the installer's literal `grep`
   check cannot see first-party pins. Added read-only `gorca plugin pins` CLI
   (`crates/gorca-daemon/src/cli.rs`, `main.rs`, `plugins.rs::first_party_pins_text`), and
   `tools/install-dev.sh::plugin_binary_has_pin` falls back to it when `grep` misses. Unpacked
   binaries still satisfy the fast `grep` path; both work.

## 3. Build tooling

### `tools/release/build-portable.sh` (new)

Reusable local/CI script. It:

- sources `env.sh` when present, checks rustc >= 1.99, the musl target and a musl C compiler;
- builds `cargo build --release --locked --target x86_64-unknown-linux-musl -p gorca-daemon`
  with `CARGO_PROFILE_RELEASE_DEBUG=0`, `CARGO_INCREMENTAL=0` and the requested target dir/jobs;
- checks the result is static (no `INTERP`, no `NEEDED`, fallback `ldd`);
- packs with `upx --best --lzma`, checks `upx -t` and `--version` of the packed binary;
- writes the binary and `FILE.portable.env` sidecar with `format=gorca-portable/1`, target,
  libc, static, UPX version/args, unpacked/packed size and sha256, and version.

Options: `--out FILE`, `--target-dir DIR`, `--jobs N`, `--no-upx`, `--keep-unpacked`.

### Bundle and manifest integration

- `tools/release/build-bundle.sh`: portable build is the default for `--build-only` and full
  builds. `--no-portable` keeps the previous native build; `--no-upx` leaves the static musl
  binary unpacked. `--build-only DIR` writes `DIR/gorca` and `DIR/gorca.portable.env`. The package
  step (`--no-build --bin ...`) reads the sidecar automatically, validates format/target/libc/
  static/upx and unpacked+binary size/sha/version against the actual file, and records
  `binary_static`, `binary_portable`, `binary_libc`, `binary_upx`, `binary_upx_args`,
  `binary_unpacked_size`, `binary_unpacked_sha256` in `MANIFEST.txt`. Prebuilt binaries without
  a sidecar are still accepted (detected best-effort; libc `unknown`).
- `Makefile`: new `portable` target runs `tools/release/build-portable.sh`; `release` target
  unchanged in intent (extensions and plugins built first).
- `.github/workflows/ci.yml` and `.gitlab-ci.yml`: install `musl-tools` and `upx-ucl`, remove
  `pkg-config`/`libzstd-dev`, add the `x86_64-unknown-linux-musl` rustup target. Existing
  `--build-only` / `--no-build` commands now produce and package the portable UPX binary.
- `tools/release/ci-env.sh`: checks the musl target, musl compiler and `upx`; no longer checks
  `pkg-config`/`libzstd`; prints `upx 4.2.4`.
- `docs/release/portable.md` (new) and updates to `gitlab-ci.md`, `process.md`,
  `pre-publish.md`, `docs/user-guide/install.md`.

## 4. UPX measurements and verification

Host: Debian 13, kernel 7.3.4+deb13-amd64, UPX 4.2.4, Rust 1.99.1, project-local toolchain.

Measured on the final portable binary built from `883f1e83`:

| Item | Value |
|---|---|
| Unpacked static-musl binary | 46,040,736 B, sha256 `9ff1604cbc4d7b51cc98457cd145866a5a76e3f6b24bf79da823c2bf3e76de4b` (`file`: static-pie linked) |
| Packed (`upx --best --lzma`) | 10,698,576 B (23.24%), sha256 `98ff3db3e868bc0a960b72c94d729a6ab6680d132e8586c87e6de6c2e25c8904` |
| Packing time (host, 14 jobs context) | ~28 s (first measured UPX pass 27.97 s) |
| `file` (packed) | ELF 64-bit LSB pie executable, x86-64, statically linked, no section header / UPX |
| `upx -t` | OK (UPX 4.2.4) |
| `--version` | `gorca 883f1e83` |
| Startup `--version` (20 runs) | packed avg 824.842 ms vs unpacked 2.651 ms |
| Dynamic deps | none (`ldd`: statically linked / not a dynamic executable; `readelf -l`: no INTERP; `readelf -d`: no NEEDED; `readelf -V`: no version info; `objdump -T`: no dynamic symbols, 0 GLIBC) |

Functional checks performed on the packed binary:

- `gorca plugin pins` prints the exact compiled-in pin line for `gorca.telegram-web`
  (`gorca.telegram-web 0597fc37...`), matching `plugins/pins.txt`.
- Private-session daemon smoke (`tools/private-session.sh --no-display --quiet -- ...`, unique
  private runtime/bus/display): daemon started, 16 workers, speech `Ssip`, topology `single`,
  extensions `ext-gnome-shell` and `ext-vte` loaded, clean shutdown on `SIGTERM`. With
  `[plugins] enabled = true` and `/usr/lib/gorca/addons`: `plugin loaded id=gorca.telegram-web
  tier=FirstParty`, `plugin runtime ready plugins=["gorca.telegram-web"]` (wasmtime, mmap,
  threads, D-Bus all work after UPX), clean `SIGTERM` stop.
- `gorca diag --out ... --no-journal` in the private session wrote a valid zstd diagnostic
  archive (2,997 B; `file`: Zstandard compressed data; `tar --zstd -tf` listed 7 entries),
  proving vendored zstd works in the static binary.
- Scratch install/verify with the UPX binary and temporary install prefixes: `install rc=0`,
  `verify: ok (22 checks)` (custom paths, `--no-udev --no-extension --no-keybinding
  --no-systemctl --no-sudo`); first-party plugin digest and pin checks pass through
  `gorca plugin pins`.
- Bundle packaging from the CI-style `--build-only` output (`--no-build --bin ...`, version
  `0.1.0-portable-ci`): audit PASS 9/9, pre-publish checks and `install.sh --dry-run` pass,
  tarball 11,529,335 B sha256 `02461938ba4930fc937cb32f89f53851cb6e02ea5a3da8ae71e1fdbc0d324543`,
  `SHA256SUMS` verified; MANIFEST carries `binary_static=yes`, `binary_portable=yes`,
  `binary_libc=musl`, `binary_upx=4.2.4`, `binary_upx_args=--best --lzma`,
  `binary_unpacked_size=46040736`, `binary_unpacked_sha256=9ff1604c...`.
- Legacy `--no-build --bin /usr/local/bin/gorca` (native glibc, no sidecar) still packages and
  audits (rc 0): `binary_version=gorca b8ff6b9c`, `binary_static=no`, `binary_portable=unknown`,
  `binary_libc=unknown`, `binary_upx=none`.

## 5. Files changed

New:

- `tools/release/build-portable.sh`
- `docs/release/portable.md`
- `docs/reports/2026-12-20-lpe-portable-upx-binary.md` (this report)

Modified:

- `crates/gorca-rt/src/sched.rs`, `crates/gorca-rt/src/wait.rs`
- `crates/gorca-diag/Cargo.toml`
- `crates/gorca-daemon/src/cli.rs`, `crates/gorca-daemon/src/main.rs`,
  `crates/gorca-daemon/src/plugins.rs`
- `tools/install-dev.sh`
- `tools/release/build-bundle.sh`, `tools/release/ci-env.sh`
- `Makefile`
- `.github/workflows/ci.yml`, `.gitlab-ci.yml`
- `docs/release/gitlab-ci.md`, `docs/release/process.md`, `docs/release/pre-publish.md`
- `docs/user-guide/install.md`

No changes to `.claude/agents/`, skills or settings; no commit or push.

## 6. Checks and gates

- `cargo fmt --all --check`: pass.
- `cargo test -p gorca-daemon --lib cli`: 47 passed, 0 failed, 1 ignored (includes new
  `plugin pins` parser asserts).
- `cargo test -p gorca-rt --lib`: 50 passed, 0 failed.
- `cargo test -p gorca-diag --lib`: 29 passed, 0 failed.
- `cargo clippy -p gorca-daemon -p gorca-rt -p gorca-diag --all-targets --locked -- -D warnings`:
  pass (36.31 s).
- `cargo run -q -p xtask -- deps|strings|legacy`: all pass (`strings: ok 1218 literals, 243
  allowed`; `legacy: ok`; dependency/env/entry/host/secret rules ok).
- `bash -n` on modified/new shell scripts: pass.
- YAML parse of both CI files (PyYAML): pass.
- `tools/release/ci-env.sh`: pass, reported `upx 4.2.4` and musl compiler/target.
- `git diff --check`: pass.
- Build-only and bundle packaging run via `tools/release/build-bundle.sh` (see section 7).
- Full `cargo clippy --workspace --all-targets` / `cargo test --workspace` were not run: the
  targeted clippy added ~3.5 GB to the shared `target/`, leaving the root filesystem at 98%
  (2.4 GB free), so a full workspace build/test was not risked on the live host. The changed
  crates, xtask rules and a private-session runtime smoke were all checked.
- No live-session tests, no live gorca restart, no grabs, no screen capture, no live bus writes.

## 7. Final CI-style verification

Run after all edits (base `883f1e83`, uncommitted working tree):

1. **Build-only**:
   `tools/release/build-bundle.sh --build-only /tmp/gorca-build-out-test --target-dir
   /tmp/gorca-portable-build --jobs 14` -> `BUILD_ONLY_RC=0`, wall **4m21.791s** (plugins +
   extensions + musl release build 2m32s + UPX ~28 s). Output: `gorca` (10,698,576 B),
   `gorca.portable.env`, `extensions/{ext-gnome-shell,ext-vte}` (145,633 B / 623,239 B),
   `plugins/dist/gorca.telegram-web/` (4 files, 98,978 B), `plugins/pins.txt` unchanged
   (`0597fc37...`). Sidecar `format=gorca-portable/1`, `libc=musl`, `static=yes`, `upx=4.2.4`,
   `upx_args=--best --lzma`, unpacked size/sha and binary size/sha as in section 4.
2. **Static/UPX checks** on the build-only binary: `upx -t` OK; `ldd` "not a dynamic executable";
   `readelf -l` no `INTERP`; `readelf -d` no dynamic section on the packed binary; `readelf -V`
   no version information; `objdump -T` no dynamic symbols; `file` static ELF pie, no section
   header. Unpacked binary: `file` static-pie linked; `ldd` statically linked; `readelf -l` no
   `INTERP`; `readelf -V` none; `objdump -T` 0 GLIBC symbols; dynamic section has no `NEEDED`.
3. **Packaging**: `build-bundle.sh --no-build --bin /tmp/gorca-build-out-test/gorca --ext-src
   /tmp/gorca-build-out-test/extensions --plugins-src /tmp/gorca-build-out-test/plugins/dist
   --pins /tmp/gorca-build-out-test/plugins/pins.txt --target-dir /tmp/gorca-portable-build
   --out /tmp/gorca-bundle-ci-test --version 0.1.0-portable-ci` -> rc 0, 6.04 s; audit PASS
   9/9; tarball 11,529,335 B, sha256 `02461938ba4930fc937cb32f89f53851cb6e02ea5a3da8ae71e1fdbc0d324543`;
   manifest records all portable/UPX fields, 2 extensions, plugin digest, 71 sounds, settings
   app, helper extension, 3 units, `install.sh`. Extracted tarball `SHA256SUMS` all OK;
   `install.sh --dry-run` rc 0. Extensions are built against `gorca:ext@0.5.0`.
4. **Runtime smoke** (private session): packed `gorca --version` = `gorca 883f1e83`; `plugin pins`
   exact match; private daemon with plugin enabled log: `plugin loaded
   id=gorca.telegram-web tier=FirstParty`, `plugin runtime ready plugins=["gorca.telegram-web"]`,
   `gorca started workers=16 speech=Ssip topology="single"`, `SIGTERM received, shutting down`,
   `gorca stopped` (timeout rc 124 as expected). `gorca diag --out ... --no-journal` rc 0,
   2,997 B zstd archive; `tar --zstd -tf` lists `manifest.toml`, `config/gorca.toml`,
   `config/keymap.toml`, `versions.toml`, `state/session.toml`, `state/counters.toml`,
   `extensions.toml`.
5. **Scratch install/verify**: extracted bundle `install.sh` into `/tmp/gorca-scratch-install`
   (all destinations overridden, `--no-udev --no-extension --no-keybinding --no-systemctl
   --no-sudo`) -> rc 0; `--verify` -> rc 0, 22 checks, including first-party plugin digest and
   "gorca binary embeds pin".
6. **Startup timing**: 20 runs `--version`: packed 824.842 ms avg, unpacked 2.651 ms avg.
7. **Legacy prebuilt path**: `--no-build --bin /usr/local/bin/gorca` without sidecar packages
   and audits (rc 0), manifest `binary_static=no`, `binary_portable=unknown`,
   `binary_libc=unknown`, `binary_upx=none`, preserving `--no-build` compatibility.
8. **Conflicting flags**: `--no-upx --no-build` and `--no-upx --no-portable` exit 1 with clear
   errors. `build-portable.sh --help` and `build-bundle.sh --help` show the new flags.

## 8. System/host changes

- Installed Debian packages `musl-tools` (pulls `musl`, `musl-dev`; musl 1.2.5-3.1~deb13u1)
  via `sudo apt-get install --no-install-recommends -y musl-tools`; apt post-install reported no
  services requiring restart.
- Added the Rust target `x86_64-unknown-linux-musl` to the project-local toolchain
  (`RUSTUP_HOME=.toolchain/rustup` under `<repo>/.toolchain`), not globally.
- No changes to system services, live session, installed `/usr/local/bin/gorca`, helper
  extension, plugins or configuration. No live gorca restart.
- Temporary build/test directories under `/tmp` were removed after verification (section 9).

## 9. Cleanup and disk

All task temporary paths were removed: `/tmp/gorca-portable-build` (5.0 GB target),
`/tmp/gorca-build-out-test`, `/tmp/gorca-bundle-ci-test`, `/tmp/gorca-bundle-ci-extract`,
`/tmp/gorca-bundle-legacy-test`, `/tmp/gorca-bundle-portable-test`,
`/tmp/gorca-scratch-install`, and task logs (`/tmp/lpe-*`). `/tmp` is 16 GB tmpfs shared with
other agents; after cleanup it is at 3.8 GB used / 12 GB free. Root filesystem baseline was
3.3 GB free; targeted clippy/tests grew the shared `<repo>/target` cache (8.9 GB debug
artifacts), and the 2.8 GB of incremental artifacts created by this run were removed, leaving
root at 2.4 GB free (98% used). No other agents' temp dirs or files were touched; no live
session files were written.

## 10. Risks and limits

- **UPX startup overhead:** ~825 ms per process start in the final 20-run measurement (~806 ms
  in an earlier run; Huffman/LZMA decompression of 10.7 MB). It is paid once when the service
  starts, not per event, but it is noticeable on a service restart; `--no-upx` produces the same
  portable binary at 46 MB with ~2.7 ms startup.
- **UPX heuristics:** some antivirus/EDR and hardened kernels (W^X / anonymous executable
  mappings) can flag or block UPX-packed binaries. `--no-upx` is the escape hatch and keeps the
  same static musl portability.
- **Packed binaries change byte layout:** tools that `grep` compiled strings cannot inspect
  them; the new `gorca plugin pins` command covers first-party pin verification. Any future
  tooling should not rely on scanning packed binaries.
- **Kernel/distro coverage:** verified only on this Debian 13 host with kernel 7.3.4, plus static
  analysis (no GLIBC versions, no shared libs). Not booted on Debian 11/Ubuntu 20.04/Arch;
  systemd unit and AT-SPI/D-Bus runtime requirements are unchanged from the native build.
- **musl-tools requirement:** builders need a musl C compiler for wasmtime/zstd C code;
  `ci-env.sh` and docs check/document it. Runtime users need nothing extra.
- **UPX reproducibility:** packed size/hash depends on UPX version (4.2.4). Sidecar and
  manifest record both packed and unpacked hashes and UPX version/args.
- **`libzstd` link behavior:** switching `gorca-diag` from pkg-config to vendored zstd changes
  the native binary to link zstd statically too; the diagnostics bundle format and CLI are
  unchanged (verified by zstd archive round trip).
