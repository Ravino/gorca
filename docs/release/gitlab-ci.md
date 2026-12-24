# GitLab CI and release bundles

Status: prepared for a future GitLab mirror. The canonical public repository is on GitHub
(`Ravino/gorca`); no GitLab remote or token is configured and the pipeline has not run on a
GitLab instance yet. The first public push and the history cleanup remain manual (see
[`pre-publish.md`](pre-publish.md)). Portable-binary details (static musl target, UPX and
measured sizes) are in [`portable.md`](portable.md); the 0.9.1/0.9.2 CI changes are shared with
the GitHub workflow (see [`ci-optimization.md`](ci-optimization.md)).

## Pipeline overview

`.gitlab-ci.yml` defines four stages. No credentials or registry tokens are stored in the
file; the release job is manual and only exists on tag pipelines.

| Stage | Job | What it runs | Notes |
|---|---|---|---|
| check | `fmt` | `cargo fmt --all --check` | no cache needed |
| check | `clippy` | `cargo clippy --workspace --all-targets --locked -- -D warnings` | cargo cache |
| check | `gates` | `cargo run -p xtask -- deps`, `strings`, `legacy` | ADR-0001 dependency, env, entry, strings, legacy, hostfeature and secret rules |
| check | `test:core` | `cargo test --locked -p gorca-core`, then `git diff --exit-code -- plugins/pins.txt` | parallel shard; workspace tests only; private-session tests are `#[ignore]`d |
| check | `test:daemon` | `tools/build-plugins.sh`, then `cargo test --locked -p gorca-daemon`, then pins drift check | parallel shard |
| check | `test:testkit` | `cargo test --locked -p gorca-testkit -p gorca-connector-atspi -p gorca-connector-accesskit -p gorca-connector-api -p gorca-braille -p gorca-braille-brlapi`, then pins drift check | parallel shard |
| check | `test:rest` | `tools/build-plugins.sh`, then `cargo test --locked --workspace --exclude ...` (the remaining workspace packages), then pins drift check | parallel shard; the four shards cover every workspace package exactly once |
| check | `hygiene:audit` | `tools/release/pre-publish-audit.sh --quiet --no-gates` | automatic on tags, manual on branches |
| build | `build` | `tools/release/build-bundle.sh --build-only build-out` | needs the check jobs including all four test shards; uploads `build-out/` (portable static-musl `gorca`, `gorca.portable.env`, host-glibc `gorca-braille-helper`, extensions, plugins) |
| package | `package` | `tools/release/build-bundle.sh --no-build ... --out dist` | needs `build`; picks up the sibling `gorca-braille-helper` automatically; uploads `dist/` and a dotenv report (`bundle.env` + `PACKAGE_JOB_ID`) |
| package | `debian:packages` | `build-source-package.sh`, unpacked source + `build-debs.sh --twice`, `verify-debs.sh`, unsigned `build-apt-repo.sh` + `verify-apt-repo.sh` | manual, only on tags; needs a Debian 13 runner with `dpkg-dev debhelper fakeroot python3`; uploads `dist/source/`, `dist/debian/`, `dist/apt/` and `dist/gorca-apt-<version>.tar.gz`; signing stays owner-local ([`debian.md`](debian.md), [`apt-repo.md`](apt-repo.md)) |
| release | `release` | verifies the checksum, runs the audit, creates a GitLab Release with asset links | manual, only on tags |

`default.before_script` marks `$CI_PROJECT_DIR` as a git safe directory and sources
`tools/release/ci-env.sh`. It selects the project-local `.toolchain/` when present, otherwise
the runner's rustup/cargo, points Cargo at the CI cache and fails early with an actionable
message when a required capability is missing (Rust < 1.99, missing
rustfmt/clippy/rust-src/wasm32-wasip2 + x86_64-unknown-linux-musl, clang/lld, musl-tools,
meson/ninja/bison + curl-or-wget, upx-ucl, `readelf`, an x86_64 host with the
`x86_64-unknown-linux-gnu` host toolchain for the braille helper, dbus-daemon, coreutils).
In CI it also unsets `DBUS_SESSION_BUS_ADDRESS`, `AT_SPI_BUS_ADDRESS`, `WAYLAND_DISPLAY`,
`DISPLAY`, `XDG_RUNTIME_DIR` and `GSETTINGS_BACKEND` so no job can reach a live session.
`workflow:auto_cancel` cancels superseded interruptible branch/MR pipelines; tag pipelines
keep `release` non-interruptible. `GORCA_CI_SKIP_SLOW=1` is set for shared runners, and
`CARGO_PROFILE_DEV_DEBUG`/`CARGO_PROFILE_TEST_DEBUG` are `0` in CI to keep target caches
smaller (local builds keep debuginfo).

## Runner requirements

The jobs are tagged `linux`. A shell or Docker runner on x86_64 Linux with the following
capabilities works; a Debian 13 host or image matches the development environment best:

- **Shell:** bash (the job scripts source `ci-env.sh` and use bash arrays in the release
  scripts). GitLab's shell executor must be configured with `shell = "bash"`.
- **Rust 1.99+** (`stable`, matching `rust-toolchain.toml` and `rust-version = "1.99"` in
  `Cargo.toml`) with `rustfmt`, `clippy`, `rust-src` (reproducible plugin package digests),
  and the `wasm32-wasip2` and `x86_64-unknown-linux-musl` targets:
  `rustup toolchain install stable --component rustfmt,clippy,rust-src && rustup target add wasm32-wasip2 x86_64-unknown-linux-musl`
  (or provision a project-local `.toolchain/` the same way the development machine does).
  The pipeline does not install toolchains or packages and does not need network access once
  the Cargo registry cache and the pinned libxkbcommon source tarball cache under
  `.ci-cache/target/portable-xkbcommon/` are warm (`CARGO_NET_OFFLINE=true` can be added to job
  variables; `GORCA_XKBCOMMON_TARBALL=FILE` supplies the tarball offline).
- **Linker:** `clang` and `ld.lld`. `.cargo/config.toml` sets `linker = "clang"` and
  `-C link-arg=-fuse-ld=lld` for `x86_64-unknown-linux-gnu`; the portable musl build uses
  rustc's self-contained musl objects.
- **Portable build tools:** a musl C compiler (`x86_64-linux-musl-gcc` or `musl-gcc` from
  `musl-tools`, used by wasmtime's C helpers, zstd-sys and libxkbcommon), `meson`, `ninja-build`,
  `bison` and `curl` (or `wget`) to build static libxkbcommon 1.7.0 from the pinned upstream
  tarball, and `upx` (`upx-ucl`, UPX 4.2.4). `gorca-diag` compiles vendored static zstd, so
  `pkg-config` and `libzstd-dev` are no longer build requirements.
- **Braille helper build:** the host-glibc `gorca-braille-helper` is compiled natively for
  `x86_64-unknown-linux-gnu` beside the static-musl daemon. The runner must be x86_64 Linux with
  a glibc host Rust toolchain; `readelf` (binutils) verifies the helper is a dynamic glibc ELF.
  The helper `dlopen`s `libbrlapi`/`liblouis` at runtime, so `libbrlapi-dev` and `liblouis-dev`
  are **not** build dependencies.
- **Tests:** `dbus-daemon` (Debian package `dbus`). The workspace tests start their own private
  daemon/socket fixtures and never touch a live bus. `dbus-broker` and
  `systemd-socket-activate` are optional; the real-bus fixture skips those cases when absent.
- **Packaging basics:** `git`, `tar`, `gzip`, `sha256sum` and standard coreutils. Full git
  history is requested (`GIT_DEPTH: "0"`) for version stamping, `git describe` and the
  history audit.
- **Not needed on the runner:** a desktop session, GNOME Shell, PipeWire, speech-dispatcher,
  a live AT-SPI bus, or the settings app's Python GTK runtime. Python 3 and
  `python3-gi gir1.2-gtk-4.0 gir1.2-adw-1 python3-dbus` are target-machine runtime
  dependencies of the settings app, not build dependencies.
- **Resources:** the cargo target cache is several GB; give the workspace disk room for
  `.ci-cache/target/`, `build-out/` and `dist/`. Adjust `CARGO_BUILD_JOBS` and
  `RUST_TEST_THREADS` (default `4`) to the runner's cores and RAM. The `debian:packages` job
  builds the daemon/helper with full LTO for reproducible symbols: the fat-LTO `rustc` link
  peaks at ~6.3 GB RSS and takes several minutes per clean build, so allow at least 8 GB RAM
  and enough job timeout for the two-build gate.

Suggested Debian package line (root, on the runner only):

```sh
apt-get install --no-install-recommends build-essential binutils clang lld musl-tools upx-ucl \
  meson ninja-build bison curl git dbus tar gzip xz-utils coreutils ca-certificates \
  dpkg-dev debhelper fakeroot python3 lintian
```

The pipeline never touches the owner's live desktop or a11y buses and has no access to the
live machine's session.

## Caching

The cargo jobs use one GitLab cache keyed by `Cargo.lock` and `rust-toolchain.toml`
(`prefix: cargo-v2`, bumped for the 0.9.1 cache format/debuginfo change). Paths:

- `.ci-cache/cargo/registry/`, `.ci-cache/cargo/git/` — Cargo registry cache (`CARGO_HOME`),
- `.ci-cache/target/` — compiled artifacts (`CARGO_TARGET_DIR`),
- `.toolchain/cargo/registry/`, `.toolchain/cargo/git/` — registry cache when a shell runner
  provides the project-local toolchain (then `env.sh` selects `.toolchain/cargo`).

The Rust toolchain itself is a runner capability (see above); caching a multi-GB rustup tree
per project is intentionally left to the runner image or a pre-provisioned `.toolchain/`.

## Build and package script

`tools/release/build-bundle.sh` is shared by CI and humans. It is self-contained and fails on
missing tools or artifacts instead of guessing. It supports:

- full build + package (default; uses `--target-dir` or `CARGO_TARGET_DIR` or `target/`),
- `--build-only DIR` — the CI `build` job: writes `DIR/gorca`, `DIR/gorca.portable.env`
  (portable), `DIR/gorca-braille-helper`, `DIR/extensions/`,
  `DIR/plugins/dist/` and `DIR/plugins/pins.txt`,
- `--no-build` — package prebuilt `--bin`, `--braille-helper`, `--ext-src`, `--plugins-src` and
  `--pins` (defaults to `target/release/gorca`, `gorca-braille-helper` beside `--bin`,
  `target/release/extensions`, `plugins/dist`, `plugins/pins.txt`; `--pins` defaults to
  `pins.txt` beside `--plugins-src`),
- `--braille-helper PATH` — prebuilt host-glibc `gorca-braille-helper` (skips the helper build;
  defaults to the sibling of `--bin`).

Release build flags: the default build calls `tools/release/build-portable.sh`, which builds
static musl `libxkbcommon.a` 1.7.0 from the pinned source tarball, then
`cargo build --release --locked --target x86_64-unknown-linux-musl -p gorca-daemon
--features static-xkbcommon` (`GORCA_XKBCOMMON_LIB_DIR`, `CARGO_PROFILE_RELEASE_DEBUG=0`,
`CARGO_INCREMENTAL=0`), and packs it with `upx --best --lzma` (use `--no-upx` or `--no-portable`
to change that). It also builds the host-glibc `gorca-braille-helper` natively
(`cargo build --release --locked -p gorca-braille-brlapi --bin gorca-braille-helper`) and places
it beside the portable binary (`--braille-helper-out FILE` / `--no-braille-helper` override);
`build-bundle.sh` always packages the helper into `libexec/gorca/` and verifies it is a dynamic
glibc ELF, never static musl. WASM extensions via `cargo run --quiet --locked -p xtask --
build-ext --dest DIR`; first-party plugins via `tools/build-plugins.sh <tracked plugin dirs>`
before the daemon (so the pins compiled into the daemon match the generated packages). Build
machine: Debian 13 x86_64; the shipped daemon is static musl with no glibc/shared-library
dependencies, including statically linked libxkbcommon, while the helper sidecar is host glibc
(see [`portable.md`](portable.md)).

### Version

Resolved in this order: `--version`; `GORCA_VERSION`; exact release tag (`v*` or a
digit-prefixed tag) at `HEAD`; Cargo workspace version if not `0.0.0`; `git describe` against
release tags; `0.0.0-dev+g<short-sha>` (plus `.dirty` when tracked files are modified). In
CI, tag pipelines pass `${CI_COMMIT_TAG#v}`; branch pipelines use the same fallback as a
human build. Version resolution never reads a secret or a remote.

### First-party plugins and pins

The bundle always includes the first-party plugin packages; they are not optional:

1. The allow-list is the **tracked** `plugins/<dir>/manifest.toml` files (`git ls-files`).
   Every other directory under `plugins/` (except the ignored build output `plugins/dist/`)
   causes a hard failure, and a private/local-only package name (any `local.*` id or a
   private add-on name) is refused before and after the build.
2. `tools/build-plugins.sh` builds only that allow-list into `plugins/dist/<id>/`.
   The build fails if the script rewrites `plugins/pins.txt` (the tracked pin list must be
   committed and up to date) or if `plugins/dist/` contains extra packages.
3. `plugins/pins.txt` must be `# gorca-pins v2`, contain exactly one 64-hex SHA-256 digest
   per tracked first-party plugin, and each package digest is recomputed with the same
   `gorca-plugin-host` `pkg_digest` example that generated the pins. No digests, no bundle.
4. The staged bundle is verified again: package directories exactly match the tracked ids,
   no symlinks, manifest id equals directory name, component packages have a non-empty
   `plugin.wasm`, data-only packages (`world = "data"`) have a non-empty `scopes.toml` and no
   `plugin.wasm`, and every digest matches `bundle/plugins/pins.txt`.

`plugins/pins.txt` is compiled into the daemon (`include_str!` in
`crates/gorca-daemon/src/plugins.rs`), so plugins are built before the daemon and each test
shard checks that running `tools/build-plugins.sh` inside tests does not drift the tracked
pins. The `test:daemon` and `test:rest` shards first run `tools/build-plugins.sh` without
arguments so tests that rebuild a single plugin cannot make the tracked pin list lose the
other package.

### Bundle layout

`gorca-<version>-linux-x86_64.tar.gz` contains `gorca-<version>-linux-x86_64/`:

- `install.sh` — wrapper around `tools/install-dev.sh --system` with the bundled binary,
  extensions and `--plugin-src <bundle>/plugins/dist` (auto-detected when the installer
  exposes a plugin source flag; otherwise `plugins/dist` is the installer's default);
- `bin/gorca` — portable static-musl release daemon, UPX-packed by default (`--no-portable` /
  `--no-upx` produce the native/unpacked variants); no glibc, no shared libraries, statically
  linked libxkbcommon 1.7.0 (reads `/usr/share/X11/xkb` at run time);
- `libexec/gorca/gorca-braille-helper` — host-glibc braille helper sidecar (`cargo build
  --release -p gorca-braille-brlapi --bin gorca-braille-helper`), dynamic glibc ELF that
  `dlopen`s `libbrlapi.so.0.8`/`libbrlapi.so.0` and `liblouis.so.20`/`liblouis.so` at runtime.
  The daemon finds it as `<exe dir>/../libexec/gorca/gorca-braille-helper` (both in the extracted
  bundle and installed under `PREFIX/libexec/gorca/`), or via `GORCA_BRAILLE_HELPER`. Runtime
  packages on Debian/Ubuntu are optional: `libbrlapi0.8` (or `brltty`), `liblouis20`,
  `liblouis-data`; if absent, braille reports `Unavailable` and the rest of gorca keeps working;
- `lib/gorca/extensions/ext-gnome-shell/`, `ext-vte/` — WASM components, `ext.toml`,
  `i18n/{en,ru}.msg`;
- `plugins/dist/<id>/` — first-party plugin packages (`manifest.toml`, `plugin.wasm` and
  `i18n/*.msg` for components; `manifest.toml` and `scopes.toml` for the data-only
  `gorca.system-scopes` package), world-readable modes;
- `plugins/pins.txt` — the v2 pins the binary was built with;
- `apps/gorca-settings/` — Python app (`gorca_settings/`, launcher, catalogs,
  `org.gorca.Control1.xml`), desktop entry and icon;
- `tools/` — `install-dev.sh`, `gorca-toggle.sh`, `gorca-fallback.sh`;
- `contrib/systemd/` — `gorca.service`, `gorca-identity.service`, `gorca-fallback.service`;
- `contrib/gnome-shell-extension/gorca-helper@gorca/` — production helper files (no `.dev`
  marker);
- `packaging/udev/70-gorca-cpu-dma-latency.rules` + README,
  `packaging/sounds/default/*.wav` (71 cue files) + README;
- `README.md`, `README.ru.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `THIRD-PARTY.md`,
  `LICENSE`, `LICENSE-APACHE`, `LICENSE-EXCEPTION`, `LICENSE-MIT`, `LICENSE-libxkbcommon`,
  `docs/user-guide/*.md`, `docs/platform/*.md`, `docs/guide/*.md`, `docs/config-reference.md`;
- `MANIFEST.txt` — format, version, target, release profile, commit/commit date, dirty flag,
  built UTC time, rustc/cargo versions, binary version/size/sha256, portability fields
  (`binary_static`, `binary_portable`, `binary_libc`, `binary_upx`, `binary_upx_args`,
  `binary_unpacked_size`, `binary_unpacked_sha256`), braille helper fields
  (`braille_helper_path`, `braille_helper_size`, `braille_helper_sha256`,
  `braille_helper_libc=glibc`, `braille_helper_static=no`,
  `braille_helper_runtime_libs`), extension and plugin digest/size
  summaries, sound count, install path;
- `SHA256SUMS` — SHA-256 of every bundle file except itself (verify with
  `cd gorca-*-linux-x86_64 && sha256sum -c SHA256SUMS`).

Beside the tarball the script writes `gorca-<version>-linux-x86_64.tar.gz.sha256` and
`bundle.env` (`GORCA_VERSION`, `GORCA_BUNDLE`, `GORCA_BUNDLE_SHA256`). `MANIFEST.txt` and
`bundle.env` contain no host paths, login names or secrets; `install.sh --dry-run` is run on
the staged bundle with a scratch `HOME`/prefix and `GORCA_PYTHON=/nonexistent`, and the staged
bundle runs `tools/release/pre-publish-audit.sh --bundle` before tarring. The tar itself is
reproducible in metadata (`--sort=name`, owner/group 0, mtime from `SOURCE_DATE_EPOCH` or the
commit time, `gzip -n`).

### Staged bundle safety checks

`build-bundle.sh` fails if the staged bundle contains any forbidden path (agent directories,
`.toolchain`, `.envrc`, `.config`, `gorca.err`, `.git`, caches, key files, private add-on
names/paths), symlinks or non-regular files, or if the pre-publish audit or installer dry-run
fails. It also verifies the braille helper is present, executable and a host-glibc dynamic ELF
(not static musl); the pre-publish bundle audit repeats that check. Private local-only add-ons
under `plugins/` are refused before any build; they are never copied into the bundle or
committed to the repository.

## Running locally

From the repository root (`. ./env.sh` is optional; the script sources it when `.toolchain/`
exists):

```sh
# Full release build + bundle in /tmp (portable static musl + UPX by default; use a dedicated
# target dir; do not fill the root disk):
tools/release/build-bundle.sh --target-dir /tmp/gorca-release-target \
  --out /tmp/gorca-release --jobs 8

# Re-package already-built artifacts (quick packaging test / CI package job):
tools/release/build-bundle.sh --no-build \
  --bin target/release/gorca --braille-helper target/release/gorca-braille-helper \
  --ext-src target/release/extensions \
  --plugins-src plugins/dist --pins plugins/pins.txt \
  --out dist --version 0.1.0-alpha

# CI build job equivalent:
tools/release/build-bundle.sh --build-only build-out
```

Clean `/tmp/gorca-release-target` (several GB) when done. The portable binary is ~46 MB
unpacked and ~10.7 MB after UPX (`--best --lzma`); `--no-upx` keeps the static binary unpacked
and `--no-portable` builds the previous native glibc binary. `--build-only DIR` also writes
`DIR/gorca.portable.env`, which the package job's `--no-build --bin build-out/gorca` reads
automatically.

## Tagging and releasing

1. Finish the cleanup checklist and push the filtered history first (owner action; nothing in
   this repository pushes or rewrites history).
2. Ensure the runner tag `linux` exists in the GitLab project and the runner has the
   capabilities above.
3. Create an annotated release tag on the clean commit, for example `v0.1.0-alpha` (use a
   protected tag if the project enables protected tags). The tag pipeline runs `fmt`,
   `clippy`, `gates`, the four test shards, `build` and `package` automatically;
   `hygiene:audit` runs on the tag; `debian:packages` and `release` stay manual.
4. Review the `package` job artifacts (`dist/`), then start the manual `release` job. It
   re-verifies `dist/<bundle>.sha256`, runs the read-only pre-publish audit and creates a
   GitLab Release whose asset links point to the `package` job artifacts.
5. Download and verify:

   ```sh
   sha256sum -c gorca-<version>-linux-x86_64.tar.gz.sha256
   tar -xzf gorca-<version>-linux-x86_64.tar.gz
   cd gorca-<version>-linux-x86_64
   sha256sum -c SHA256SUMS
   ./install.sh --dry-run --no-keybinding --no-systemctl --no-sudo
   ```

Artifacts of the `package` job expire after 30 days, and the Release asset links point to
that job's artifact URL. For permanent downloads, a follow-up job can upload the tarball to
the GitLab Generic Package Registry with the automatic `CI_JOB_TOKEN` (no stored credentials)
or attach it to Release assets through a package registry; that upload is intentionally not
enabled yet. Signing (GPG/minisign) is also not configured; publish checksums alongside the
tarball manually if needed.

## What remains manual

- Runner provisioning/registration and the `linux` tag; no runner packages are installed by
  this repository.
- GitLab project/remote creation and credentials; `.gitlab-ci.yml` contains no tokens,
  remotes or registry credentials. The canonical repository is on GitHub; the GitLab mirror
  has not been created or pushed.
- History/branch/tag cleanup and the first public push (`tools/release/public-export.sh`,
  `docs/release/pre-publish.md`, `tools/release/pre-publish-audit.sh`).
- The owner's final review of `LICENSE-EXCEPTION` (still marked draft) and of historical
  reports that mention agent roles or old host paths.
- Installation of the resulting bundle on the owner's machine and the post-install checks
  (`tools/install-dev.sh --system --verify`); the pipeline never touches the live session.
- Permanent release asset storage (Generic Package Registry or website) and optional
  signing; the current Release links are job artifact URLs with 30-day retention.
- First-party plugin install/verify lives in `tools/install-dev.sh` (`--plugin-src`,
  `--addons-dir` default `/usr/lib/gorca/addons`, `--verify` checks package digests, the
  daemon's embedded pins and permissions). `install.sh` passes
  `--plugin-src <bundle>/plugins/dist`; the bundle always contains the built packages and
  verified pins, and `build-bundle.sh`'s dry-run exercises the installer's plugin validation.
