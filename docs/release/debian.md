# Debian packages and source package

Status: implemented in the 0.9d1 packaging slice (2026-12-24) against
[ADR-0012](../adr/0012-distribution.md). Companion documents:
[`apt-repo.md`](apt-repo.md) (static apt repository, owner signing), [`process.md`](process.md)
(release flow), [`portable.md`](portable.md) (tarball) and [`gitlab-ci.md`](gitlab-ci.md).
Nothing here installs over a live session: all builds, installs and piuparts runs use a scratch
root, container or chroot.

## 1. Packages

`debian/control` builds six binary packages from one source package (`gorca`,
`0.11.0-1` for the current `v0.11.0` release (`0.10.1-1`, `0.10.0-1`, `0.9.3-1`, `0.9.2-1`,
`0.9.1-1` and `0.9.0-1` remain attached to the immutable `v0.10.1`, `v0.10.0`, `v0.9.3`,
`v0.9.2`, `v0.9.1` and `v0.9.0` releases); the Debian version is generated from the release
tag: `v0.9.0-rc.1` → `0.9.0~rc.1-1`, `v0.11.0` → `0.11.0-1`; the §5 tables record the earlier
`0.9.0~alpha.1-1` slice measurements):

| Package | Architecture | Contents |
|---|---|---|
| `gorca` | amd64 | `/usr/bin/gorca` (unpacked static-musl, no UPX, no `NEEDED`, no `PT_INTERP`), `/usr/bin/gorca-toggle`, `/usr/bin/gorca-fallback`, `/usr/libexec/gorca/screen-reader-autostart` and `/etc/xdg/autostart/orca-autostart.desktop` (when the 0.9d2 takeover sources exist), `/usr/lib/gorca/extensions/{ext-gnome-shell,ext-vte}`, `/usr/lib/gorca/addons/<id>/` (first-party packages pinned in `plugins/pins.txt`), `/usr/share/gorca/sounds/default/*.wav`, `/usr/lib/systemd/user/{gorca,gorca-identity,gorca-fallback}.service`, `/usr/lib/udev/rules.d/70-gorca-cpu-dma-latency.rules`, `/usr/share/gnome-shell/extensions/gorca-helper@gorca/`, `/usr/share/man/man1/gorca.1.gz`, `/usr/share/doc/gorca/{copyright,THIRD-PARTY-LICENSES.html,README.md.gz,changelog.gz,changelog.Debian.gz}` |
| `gorca-braille-helper` | amd64 | `/usr/libexec/gorca/gorca-braille-helper` (host-glibc dynamic ELF, `libc6 (>= 2.39)`, `libgcc-s1`), `/usr/share/doc/gorca-braille-helper/` |
| `gorca-webbridge` | amd64 | `/usr/libexec/gorca/gorca-webbridge` (static-musl Web Bridge native-messaging host, no `libc6` dependency, not UPX-packed), `/usr/share/gorca/webbridge/{chromium,firefox}/{manifest.json,background.js,content.js}` (gorca-web MV3 assets), `/usr/share/doc/gorca-webbridge/`; no maintainer scripts and no per-user native-messaging manifests; `gorca` Recommends it |
| `gorca-settings` | all | `/usr/bin/gorca-settings`, `/usr/lib/gorca/settings/` (Python GTK4 app, en/ru catalogs, `org.gorca.Control1.xml`), `/usr/share/applications/org.gorca.Settings.desktop`, icon, `/usr/share/doc/gorca-settings/` |
| `gorca-doc` | all | `/usr/share/doc/gorca-doc/html/{en,ru}/**` (user guide, generated command reference, quick-reference card), `/usr/share/doc/gorca-doc/copyright` |
| `gorca-archive-keyring` | all | `/usr/share/keyrings/gorca-archive-keyring.{gpg,asc}` (owner public key, not committed; omitted from unsigned staging when no key is supplied) |

Dependency policy follows ADR-0012 §2.4: the daemon has no `libc6` dependency; the braille
helper has only `libc6`/`libgcc-s1`; braille runtime libraries (`libbrlapi0.8`, `liblouis20`,
`liblouis-data`, `brltty`) are **Recommends/Suggests only**. The helper path is the sibling
`../libexec/gorca/gorca-braille-helper` resolution already implemented in
`crates/gorca-daemon/src/wire.rs`, no daemon code change is needed.

`gorca-webbridge` is a separately packaged optional Web Bridge (ADR-0040 W-2, preview) so the
static host and browser extension assets can be installed or omitted independently of the
daemon; `gorca` Recommends it. It has no `libc6` dependency (the host is static musl), only
`${misc:Depends}`, and `Suggests: firefox-esr | firefox, chromium | google-chrome`. It ships no
maintainer scripts: no post-install hook writes per-user manifests or touches browser profiles.
The user explicitly loads/unpacks `/usr/share/gorca/webbridge/{chromium,firefox}` and runs
`gorca webbridge install --browser firefox,chromium` (default host
`/usr/libexec/gorca/gorca-webbridge`, `gorca webbridge uninstall` removes the manifests).

Maintainer scripts are minimal: `debian/gorca.postinst` only reloads udev rules from
`/run/udev` when present and not under `DPKG_ROOT`; it never starts/stops user units, touches
`/home` or signals a running desktop. The takeover diversion scripts are the 0.9d2 files
`contrib/autostart/preinst` and `contrib/autostart/postrm` (owned by the takeover slice,
wired in `debian/rules` only when both the replacement desktop entry and dispatcher exist).
The diverted `/etc/xdg/autostart/orca-autostart.desktop` is deliberately not a dpkg conffile:
`dpkg-divert --rename` preserves Orca's original and `postrm` restores it byte-for-byte; the
lintian override records that choice. The preinst adds the diversion even when Orca is absent;
postrm removes it safely in both cases. If the path is already diverted by another package or by
`LOCAL`, preinst refuses before unpack with an explicit diagnostic naming the owner and target
(rather than clobbering the existing diversion or failing inside `dpkg-divert`); postrm then exits
without touching it because the owner is not `gorca`.

## 2. Building locally

Prerequisites (Debian 13 + project toolchain):

- `dpkg-dev`, `debhelper` (compat 13), `fakeroot`, `python3`, `tar`, `gzip`, `xz-utils`;
- Rust 1.99.1 with `rustfmt`, `clippy`, `rust-src`, `wasm32-wasip2`,
  `x86_64-unknown-linux-musl` (via `. ./env.sh` on the development host; do not install
  toolchains globally);
- `build-essential binutils clang lld musl-tools meson ninja-build bison curl` for the
  static-musl daemon, static libxkbcommon 1.7.0 and the WASM plugins/extensions.

Binary packages (default: two fresh builds, byte-for-byte `.deb` comparison):

```sh
. ./env.sh
tools/release/build-debs.sh \
  --out dist/debian \
  --version "$(git describe --tags --exact-match)" \
  --keyring-asc /path/to/gorca-archive-keyring.asc \
  --keyring-gpg /path/to/gorca-archive-keyring.gpg
```

Useful options: `--once` (smoke only, not the release gate), `--without-keyring` (unsigned
staging without `gorca-archive-keyring`), `--prebuilt DIR` (development smoke only: packages a
`build-bundle.sh --build-only` directory, unpacking UPX if present; this is what the fast
packaging smoke test uses and never replaces the source build in CI). Outputs in `--out`:
six `.deb`s (five in unsigned `--without-keyring` staging), `.buildinfo`, `.changes`,
`build1.log`, `build2.log`, `SHA256SUMS` and `reproducibility.txt`. The script fails if any
two-build hash differs.

Package contents and policy checks (scratch unpack only, no install):

```sh
tools/release/verify-debs.sh --debs dist/debian
```

The verifier checks metadata/dependency policy, static/no-UPX daemon, glibc helper, Web Bridge
host (static, no `libc6` dependency, no UPX) and gorca-web extension manifests for both browsers,
no maintainer scripts or per-user manifest paths in `gorca-webbridge`, FHS paths, rendered
systemd units, extension/addon/sound/man/doc/settings/keyring presence, file modes, takeover
diversion scripts/non-conffile policy and forbidden private paths. Pass
`--expect-keyring` when `gorca-archive-keyring` is required, or `--allow-missing-keyring` for
unsigned staging; use `--help` for the full list.

Source package (self-contained offline build: public tree + `vendor/` Cargo crates + pinned
`3rdparty/xkbcommon-1.7.0.tar.gz`, `3.0 (quilt)`):

```sh
tools/release/build-source-package.sh --out dist/source --version "$(git describe --tags --exact-match)"
```

It exports tracked files plus non-ignored untracked files (no `.git`, `.claude`, `bench`, `refs`,
`research`, private add-ons, build output or key material), runs
`cargo vendor --locked --sync plugins/telegram-web/Cargo.toml`, verifies both lock files did not
change, adds `source.crates-io` replacement in `.cargo/config.toml` and
`plugins/telegram-web/.cargo/config.toml`, embeds the pinned libxkbcommon tarball
(SHA-256 `20d5e40dabd927f7a7f4342bebb1e8c7a59241283c978b800ae3bf60394eabc4`), creates a
deterministic `.orig.tar.xz` and runs `dpkg-source -b`. Outputs `.dsc`, `.orig.tar.xz`,
`.debian.tar.xz` and `SHA256SUMS`. Build source packages from a clean public exported
checkout (as the tag CI does): the exporter removes only the listed private/build paths,
includes non-ignored untracked reports or raw evidence, and does not rewrite host paths or
logins that a private working tree's docs/tests may still contain.

### Fast local smoke without a full Rust build

`--prebuilt` accepts an existing `build-bundle.sh --build-only` output (`gorca`,
`gorca-braille-helper`, `gorca-webbridge`, `webbridge/`, `extensions/`, `plugins/dist/`,
optional `plugins/pins.txt`). It is a
development shortcut only; it still renders units, man page, HTML docs and notices and runs
the full reproducibility and verification checks. The source-build results are in §5.

## 3. Reproducibility

- `debian/rules` sets `TZ=UTC`, `LC_ALL=C`, `CARGO_INCREMENTAL=0`, `CARGO_NET_OFFLINE ?= true`;
  `SOURCE_DATE_EPOCH` comes from the environment, else the exact tag's committer time, else
  `HEAD` commit time, else the changelog date (offline source package fallback).
- `debian/build-payload.sh` compiles with remapped paths
  (`--remap-path-prefix` and `-ffile-prefix-map` to `/build/gorca`), a fixed Cargo target dir,
  a fixed `portable-xkbcommon/build-work` directory (no random `mktemp` suffix in compiler
  paths), no UPX (`build-portable.sh --no-upx --keep-debug`) and records the build's
  `SOURCE_DATE_EPOCH` for generated man/docs files.
- `debian/build-payload.sh` sets `CARGO_PROFILE_RELEASE_LTO=fat` for the package
  daemon/helper build. rustc 1.99.1's ThinLTO backend can emit nondeterministic
  `.llvm.<hash>` local-symbol suffixes and symbol-table order; two clean ThinLTO builds
  differed only in `.symtab`, `.strtab` and `.note.gnu.build-id` while `.text`, `.rodata` and
  the `.debug_*` line tables were identical (adding `-C llvm-args=--threads=1` did not fix
  it). Full LTO emits no `.llvm.<hash>` suffixes and makes the package `.deb`s byte-identical;
  the portable tarball build keeps the project's ThinLTO profile.
- `override_dh_strip`/`override_dh_dwz` are empty so release line tables survive; `dh_shlibdeps`
  is skipped because dependencies are hardcoded by policy.
- `override_dh_builddeb` touches every staged file to `SOURCE_DATE_EPOCH` and builds each `.deb`
  with `-Zxz --root-owner-group --threads-max=1`; `.buildinfo` is produced by dpkg.
- `tools/release/build-debs.sh` builds twice in separate fresh tree copies and compares every
  `.deb` SHA-256; mismatch fails the gate.

Known limitation: `gorca --version` embeds `GORCA_GIT_REV` from `crates/gorca-daemon/build.rs`.
A git checkout build prints the short commit; an unpacked source package without `.git` prints
`gorca unknown` in both reproducible builds. Honouring an explicit revision environment variable
is a small Rust follow-up outside this packaging slice.

## 4. Lintian and piuparts

Lintian overrides are in `debian/gorca.lintian-overrides` and
`debian/gorca-braille-helper.lintian-overrides` and
`debian/gorca-webbridge.lintian-overrides` (static/unstripped/unprerequisite tags for the Web
Bridge host). Debian's `dh_lintian` installs them into
`/usr/share/lintian/overrides/<pkg>` inside the `.deb`s, and the CI `lintian` job also checks out the
source tree so source-level overrides are present. Contexts use the required literal brackets:

- `statically-linked-binary [usr/bin/gorca]` — documented static-musl packaging form;
- `unstripped-binary-or-object` for daemon and helper — release line tables are kept for
  ADR-0013 crash reports (`dh_strip` disabled);
- `shared-library-lacks-prerequisites [usr/bin/gorca]` — static-pie has a `PT_DYNAMIC` note but
  no shared-library prerequisites;
- `no-manual-page` for `usr/bin/gorca-toggle` and `usr/bin/gorca-fallback` — `gorca(1)`
  documents these small scripts;
- `file-in-etc-not-marked-as-conffile [etc/xdg/autostart/orca-autostart.desktop]` — the entry is
  installed through `dpkg-divert` and must not be a conffile (see §1).

`debian/piuparts.conf` is a minimal trixie/amd64 configuration for a clean chroot/container:

```sh
sudo piuparts --config-file debian/piuparts.conf \
  --log-file /var/tmp/piuparts-gorca.log \
  --tmpdir /var/tmp/piuparts-gorca \
  --basetgz /var/tmp/piuparts-gorca/trixie.tar.gz \
  gorca*.deb
```

Lintian 2.122.0+deb13u1 was installed on the development host (temporarily moving the unrelated
secure-boot dpkg post-invoke hook aside and restoring it immediately afterwards) and run with
`lintian --fail-on error --show-overrides` on both the source-built packages and an independent
`--prebuilt` two-build set: **exit 0**, no errors. Remaining warnings are
`initial-upload-closes-no-bugs`, `unknown-section accessibility`, `gorca-settings`'s
`no-manual-page` and AppStream `appstream-metadata-missing-modalias-provide` for the udev rule;
the expected overridden tags appear as `O:` lines. `piuparts` is not installed and has not been run;
`debian/piuparts.conf` is prepared for a clean-chroot/container piuparts run by the owner or a
future runner with chroot privileges. The `lint` CI job on Debian 13 reruns lintian at tag time
and uploads its log. Do not claim piuparts clean until that run actually reports it.

### Manual checks that were run here

- `bash -n` on all new/modified shell scripts; `python3 -m py_compile` on the new Python
  helpers (`debian/{gen-manpage,md2html,build-guide,build-notices}.py`,
  `tools/release/apt_repo_index.py`).
- Two clean `--prebuilt` builds produced byte-identical `.deb`s (see §5); `verify-debs.sh`
  passed all checks including keyring. The post-review prebuilt run from a clean candidate
  snapshot with no keyring arguments also passed `--twice` (auto-omitting the keyring package),
  `verify-debs.sh --allow-missing-keyring` and `lintian --fail-on error`.
- Takeover diversion scripts exercised in a scratch `DPKG_ROOT`: with Orca's original present,
  `preinst` moves it to `.gorca-diverted`, `postrm` after removal restores the exact bytes and
  removes the diversion; with Orca absent, `preinst` adds the diversion and `postrm` removes it
  cleanly. With a pre-existing foreign package diversion and with a `LOCAL` diversion, `preinst`
  exits 1 before unpack, names the owner and target, leaves the diversion database and files
  byte-identical, and `postrm abort-install` leaves them intact. No host file was touched.
- `dpkg-deb --extract` inspection of all packages in the set; dependency fields, unit
  `ExecStart` lines (`/usr/bin/gorca`, `/usr/bin/gorca-fallback`), daemon `--version` (< 10 ms
  unpacked smoke) and helper ELF properties were checked. The 0.11.0 packaging adds the static
  `gorca-webbridge` host and gorca-web assets, verified by `verify-debs.sh` and the pre-publish
  bundle audit (see [`portable.md`](portable.md#web-bridge-host-and-gorca-web-webextension)).
- The full source build from the final source package is byte-reproducible (table §5);
  `verify-debs.sh` passed; the unsigned and throwaway-test-key signed apt staging trees built
  from the final source package and `.deb`s passed `verify-apt-repo.sh`; unsigned
  `--require-signed` and a tampered `Packages` copy both failed closed.

## 5. Measured results (source build, version 0.9.0~alpha.1-1)

`tools/release/build-debs.sh --source-dir ... --twice --without-keyring` from an unpacked
source package with `SOURCE_DATE_EPOCH=1798098954` (no `.git` and no `GORCA_DEB_COMMIT`, so
the changelog revision and `gorca --version` record `unknown`) produced identical SHA-256 in
both clean builds:

| Package | Size (bytes) | SHA-256 |
|---|---:|---|
| `gorca_0.9.0~alpha.1-1_amd64.deb` | 34,173,684 | `a1935e58daddb97195e409d7f8f6f6a127fc01f2a1df697e0656e63c73cee7dd` |
| `gorca-braille-helper_0.9.0~alpha.1-1_amd64.deb` | 783,924 | `269a7d1e5c9e7c8e98f5d418ca65bf60b75b2371340102df61c0f659c09d1b7b` |
| `gorca-settings_0.9.0~alpha.1-1_all.deb` | 108,016 | `a90700c323dd88cd94c00b9d611088efc469c4ac5b1134f1cde6675eb93ff8be` |
| `gorca-doc_0.9.0~alpha.1-1_all.deb` | 162,888 | `a810b622bcbdfe577ef0808676210bf7e83fcbabae8151ccd2c16d17662a7168` |

Daemon in the package: 206,361,976 B unpacked static-pie with release line tables and full LTO
(no `.llvm.<hash>` symbols), `gorca --version` prints `gorca unknown`. `verify-debs.sh
--debs ... --allow-missing-keyring` passed, including the 0.9d2 takeover files. The two clean
builds took about 14 min total on 14 jobs; the fat-LTO `rustc` link peaked at ~6.3 GB RSS, so
CI Debian containers should provide at least 8 GB RAM and allow the 180 min job timeout.
`gorca-archive-keyring` is omitted when no owner key is supplied (`--without-keyring`); the
keyring build path is covered by the prebuilt-keyring smoke run.

The source package (two clean runs of `tools/release/build-source-package.sh` with the same
`SOURCE_DATE_EPOCH`) produced byte-identical `.dsc`, `.orig.tar.xz` and `.debian.tar.xz`;
`dpkg-source -x` unpacked it and the offline vendored build produced the table above. That table
predates the post-review preinst conflict guard, lintian override syntax fix and documentation
edits; the final `v0.9.0` rebuild from the tagged public tree (with the release `SOURCE_DATE_EPOCH`)
is recorded in the release notes and asset checksums.

Post-review `--prebuilt` two-build from a clean candidate snapshot (no keyring arguments,
`SOURCE_DATE_EPOCH=1798098954`, version `0.9.0~alpha.1-1`) was byte-identical:

| Package | Size (bytes) | SHA-256 |
|---|---:|---|
| `gorca_0.9.0~alpha.1-1_amd64.deb` | 13,003,976 | `129854da899428e08b0d3b8b6e4588b67c91f532ee7f391530e6d0fb52fd63ee` |
| `gorca-braille-helper_0.9.0~alpha.1-1_amd64.deb` | 325,656 | `8cbbec6b2193b2b538c42610331f7fbeea20b4fd011fa1efbe64d9986008796f` |
| `gorca-settings_0.9.0~alpha.1-1_all.deb` | 110,056 | `f695d40d5e73fccd83856b882e265315ab1be269b8ef1eabf535f585e13437c0` |
| `gorca-doc_0.9.0~alpha.1-1_all.deb` | 185,364 | `4f5e55ba64e80b23cde4c4a6e8e6f71969d226c52c6d112d942787352a6ceab8` |

### Prebuilt v0.8.1 smoke (development shortcut)

`tools/release/build-debs.sh --prebuilt ... --twice --version 0.9.0-alpha.1` with
`SOURCE_DATE_EPOCH=1798098954` and the throwaway test keyring produced identical SHA-256 in
both builds:

| Package | Size (bytes) | SHA-256 |
|---|---:|---|
| `gorca_0.9.0~alpha.1-1_amd64.deb` | 13,001,524 | `c48b4322185a42695dd4976f6a7defeca52d6fdc4a879be3105e56448a313ba0` |
| `gorca-braille-helper_0.9.0~alpha.1-1_amd64.deb` | 323,456 | `f58fa43a38f62aa616933f8aefaa20d604670302d12eed2408d9a78501c4cc85` |
| `gorca-settings_0.9.0~alpha.1-1_all.deb` | 108,028 | `45e1971b17cc4bd7025c046ec21c9638236056c91855812f8aa6709b5929c5ff` |
| `gorca-doc_0.9.0~alpha.1-1_all.deb` | 161,444 | `7e500cf6434347cdf92f1e78531556f7d153f25ae9b468a53adf9675b5e7322e` |
| `gorca-archive-keyring_0.9.0~alpha.1-1_all.deb` | 48,752 | `01eaeb5d607440607e26813467de3bdf8c7da1da3a0fe75e8c403a62962e200c` |

The prebuilt daemon is 51,307,928 B unpacked (UPX-packed 12,078,772 B was unpacked from the
bundle input; the installed binary is never UPX-packed), `gorca --version` ~1 ms. This path is
only a development smoke and does not replace the source build.

## 6. CI and ownership notes

`.github/workflows/ci.yml` adds tag-gated `debian-source`, `debian-binary`, `lint`,
`apt-repo` and extends `release` (portable job unchanged; see `apt-repo.md` §5 for signing
secrets and artifacts). The full source build in CI runs in a Debian 13 container so the
host-glibc helper links against glibc 2.39 rather than a newer Ubuntu glibc. GitLab mirror jobs
are documented in [`gitlab-ci.md`](gitlab-ci.md); signing stays owner-local.

Overlap with the other 0.9d slices:

- 0.9d2 (`linux-platform-engineer`): `contrib/autostart/{orca-autostart.desktop,preinst,postrm}`
  and `tools/gorca-autostart` are owned by the takeover slice. Packaging installs them
  conditionally in `debian/rules` (fails closed if only one side is present) and owns only the
  `.install`/`preinst`/`postrm` wiring, lintian override and the policy that the autostart file
  is not a conffile. The earlier duplicate `debian/takeover/` drafts were removed in favour of
  the 0.9d2 files.
- 0.9d0 (`rust-engineer`): no packaging changes; the `--version` git revision gap in §3 is
  reported rather than patched here.
- User-guide installation instructions (`docs/user-guide/install.md`) and the command reference
  (`docs/user-guide/commands.md`) are owned by the guide slice; `debian/build-guide.py` now keeps
  the maintained `commands.md` page as `commands.html` and writes the raw `gorca --help` capture
  as `cli-help.html`. The Russian landing page is `docs/user-guide/ru/index.md`; the remaining ru
  pages are built from the English guide pages plus `README.ru.md` until the full localized guide
  lands. The man page stays generated from `gorca --help` by `debian/gen-manpage.py` into
  `debian/build/man/gorca.1` (installed as `/usr/share/man/man1/gorca.1.gz`).
- **0.11.0 status (2026-12-25):** adds the separate `gorca-webbridge` package (static Web
  Bridge host + gorca-web assets, no maintainer scripts or per-user manifests), bringing the
  Debian binary set to six packages (five `.deb`s in unsigned staging without the keyring);
  extends `build-portable.sh`/`build-bundle.sh`/`install-dev.sh`/`verify-debs.sh`/the bundle
  audit and updates `debian/control`, `.install`, lintian overrides, `debian/clean` and export
  excludes. Extension signing/distribution and browser origin-grant UX remain follow-ups (not
  packaging blockers); the existing owner key ceremony/signing/secrets are unchanged. See
  [`0.11.0-rc-notes.md`](0.11.0-rc-notes.md).
- **0.10.1 status (2026-12-25):** `v0.10.1` is a test-only fix-forward patch over the immutable
  `v0.10.0` release, with the same Debian packaging and asset families. It fixes the X-6
  privacy-epoch test timing assertion that kept the `v0.10.0` tag/main core CI shards red and
  re-verifies the secret-only `whereami` golden in en/ru; no runtime, schema, default, CLI or
  packaging changes (see [`0.10.1-rc-notes.md`](0.10.1-rc-notes.md)).
- **0.10.0 status (2026-12-25):** `v0.10.0` is the quick-win feature release (schema 13
  defaults-on with kill-switches and safe mode, universal representation coverage/cache, NVDA M7
  quick-navigation/info commands, Telegram Web fixes and pin `7f5de7e5…`, W-1/W-0, ADR-0040
  Proposed). Debian packaging and asset families are unchanged (see
  [`0.10.0-rc-notes.md`](0.10.0-rc-notes.md)).
- **0.9.3 patch status (2026-12-24):** `v0.9.3` is the fix-forward patch over the immutable
  `v0.9.2`, `v0.9.1` and `v0.9.0` releases, with the same Debian packaging and assets. It fixes
  the `v0.9.2` tag testkit wait and apt-repo container `shell: bash` step plus the
  `gorca-fact-api` slice-time test flake (see [`0.9.3-rc-notes.md`](0.9.3-rc-notes.md) and
  [`ci-optimization.md`](ci-optimization.md)); no runtime or packaging layout changes.
- **0.9.2 patch status (2026-12-24):** `v0.9.2` is the fix-forward patch over the immutable
  `v0.9.1` and `v0.9.0` releases, with the same Debian packaging and assets. It fixes the Cargo
  1.99 offline boolean in source-package vendoring: `GORCA_VENDOR_OFFLINE` defaults to `false`,
  is normalized to Cargo `true`/`false` (legacy `1`/`0` accepted, other values fail closed), and
  `debian/rules` / `debian/build-payload.sh` default `CARGO_NET_OFFLINE` to `true` (see
  [`0.9.2-rc-notes.md`](0.9.2-rc-notes.md) and [`ci-optimization.md`](ci-optimization.md)); no
  runtime or packaging layout changes.
- **0.9.1 patch status (2026-12-24):** `v0.9.1` is the fix-forward patch over the immutable
  `v0.9.0` release, with the same Debian packaging and assets, the fixed container
  `safe.directory`/epoch handling and the CI split (see [`ci-optimization.md`](ci-optimization.md)
  and [`0.9.1-rc-notes.md`](0.9.1-rc-notes.md)); no runtime or packaging layout changes. The
  published `v0.9.1` tag/assets remain immutable; its tag CI failed only `Debian source package`
  (Cargo 1.99 rejects `CARGO_NET_OFFLINE=0`), fixed in 0.9.2.
- **0.9.0 release status (2026-12-24):** this slice is accepted under ADR-0012 r2 and shipped
  in the `v0.9.0` release with the `.deb` set, source package, `.buildinfo` and unsigned apt
  staging attached as release assets. Lintian 2.122 passed locally with `--fail-on error`
  (warnings only, §4); piuparts has not been run (the tag-gated CI `lintian` job and
  `debian/piuparts.conf` are ready); the real owner OpenPGP key ceremony and signed `apt-repo`
  publication are pending. Per the owner decision of 2026-12-24, the 0.9d4 72 h
  soak/security/licence audit is backlog and not part of 0.9.0.
