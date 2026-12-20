# Portable Linux x86_64 release binary

Status: implemented 2026-12-20 and shipped in the `v0.1.0` GitHub release bundle. Companion
documents: [`gitlab-ci.md`](gitlab-ci.md), [`process.md`](process.md),
[`pre-publish.md`](pre-publish.md).

Release bundles ship a **portable static-musl `gorca` binary, UPX-packed by default**. It has no
dynamic loader, no glibc dependency, no `libzstd.so`, and no other shared-library requirement,
so the same file runs on Debian, Ubuntu, Arch, Fedora and musl-based systems without matching the
build machine's glibc.

## Portability target (measured)

| Property | Value |
|---|---|
| Architecture / ABI | x86_64, SysV Linux ELF, static-pie (`ET_DYN` with self-relocation, no `PT_INTERP`) |
| Rust target | `x86_64-unknown-linux-musl` (Rust 1.99.1) |
| libc | musl, statically linked; **0 `GLIBC_*` symbol versions** |
| Shared libraries | none: `ldd bin/gorca` reports `statically linked`; `NEEDED` is empty |
| CPU baseline | x86-64-v1 (SSE2); faster paths are dispatched at runtime by `gorca-cpu` |
| Kernel baseline | Linux 3.2+ x86_64 (Rust's Linux baseline; static-pie needs only ET_DYN support). In practice any distro able to run GNOME 48 / AT-SPI / Wayland works; verified on Debian 13, kernel 7.3.4+deb13-amd64 |
| Unpacked size | 46,040,736 B (version `883f1e83`, CI build-only artifact; sha256 `9ff1604c...e76de4b`) |
| UPX `--best --lzma` size | 10,698,576 B (23.24% of unpacked; UPX 4.2.4; sha256 `98ff3db3...25c8904`) |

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

## Building

Prerequisites (Debian/Ubuntu):

```sh
rustup target add x86_64-unknown-linux-musl
sudo apt-get install --no-install-recommends musl-tools upx-ucl
```

Other distros: any musl C compiler named `x86_64-linux-musl-gcc` or `musl-gcc` (wasmtime's C
helpers and zstd-sys need it), and UPX 4.x if packing.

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
- `--no-upx` — leave the static musl binary unpacked.
- `--keep-unpacked` — also write `FILE.unpacked`.

`build-bundle.sh` builds the portable binary by default and keeps `--no-portable` as the escape
hatch for the previous native glibc build. `--no-upx` skips packing. `--build-only DIR` writes
`DIR/gorca` plus `DIR/gorca.portable.env`; the package job's `--no-build --bin build-out/gorca`
reads that sidecar automatically and records in `MANIFEST.txt`:

```text
binary_static=yes
binary_portable=yes
binary_libc=musl
binary_upx=4.2.4
binary_upx_args=--best --lzma
binary_unpacked_size=46040736
binary_unpacked_sha256=<sha256>
```

Prebuilt binaries without a sidecar are still accepted by `--no-build` for compatibility; static
and UPX are detected best-effort and libc is reported as `unknown`. The bundle layout is otherwise
unchanged: `bin/gorca` is the packed static binary, with extensions `@0.5.0`, pinned first-party
plugins, sounds, settings app, helper extension, units and `install.sh` alongside it.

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
bin/gorca --version            # gorca <commit>
bin/gorca plugin pins          # compiled-in first-party pin list (also used by installers)
tools/private-session.sh --no-display --quiet -- bin/gorca ...  # daemon + plugins smoke
```

## CI

Both GitHub Actions (`.github/workflows/ci.yml`) and GitLab CI (`.gitlab-ci.yml`) install
`musl-tools` and `upx-ucl` and add the `x86_64-unknown-linux-musl` target alongside
`wasm32-wasip2`. The build job runs `tools/release/build-bundle.sh --build-only build-out`, which
now produces the portable UPX-packed `gorca` and its `gorca.portable.env` sidecar; the package
job runs `build-bundle.sh --no-build --bin build-out/gorca ...` unchanged and picks the sidecar
up. `tools/release/ci-env.sh` checks the musl target, musl compiler and UPX before jobs start.
No `pkg-config` or `libzstd-dev` package is required.
