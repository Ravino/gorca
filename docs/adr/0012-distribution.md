# ADR-0012: Distribution — Debian packaging, apt repository, GNOME switch takeover and release compliance

- **Status:** **Accepted** (r2, 2026-12-24; as-built notes in §8). Prerequisite for Block
  0.9.0 slice 0.9d (release candidate product work, ADR-0039 §8, plan report §5.3). Accepted by
  the orchestrator for the 0.9.0 release candidate with the 0.9d1 Debian packaging, 0.9d2
  takeover/Orca import and 0.9d0 fixes landed in the worktree; as-built gaps are listed in §8
  (lintian/piuparts not yet run locally, owner key ceremony pending, CI lint job prepared; the
  0.9d4 soak/security/licence audit was moved to the backlog on 2026-12-24 and is not part of
  the 0.9.0 RC). Slice details and owner confirmations are in
  `docs/reports/2026-12-24-architect-block09d-plan.md`.
- **Date:** 2026-12-24
- **Deciders:** architect (distribution, packaging layout, takeover mechanism, compliance
  process); owner for the open questions in §6 (signing key custody, repository host/URL, takeover
  mechanism confirmation, copyright/legal review, study cohort, weights pack inclusion).
- **Amends:** Phase 3 plan M17/M20 (`docs/plan/phase-3.md`), ADR-0013 §2.6 (fallback unit and
  toggle, paths now template-rendered), ADR-0009 §3.2 (braille helper package boundary), ADR-0039
  §8 0.9d (product work). Companion: ADR-0020 (plugin/weights packaging, signing and local
  catalog).
- **Related:** `docs/release/process.md`, `docs/release/portable.md`,
  `docs/release/gitlab-ci.md`, `docs/release/pre-publish.md`, `tools/release/*`,
  `tools/install-dev.sh`, `contrib/systemd/*`, `contrib/gnome-shell-extension/gorca-helper@gorca`,
  `docs/plan/checklists/braille.md`, `docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-24 | Proposed. Target matrix, binary/source package set, FHS layout and dependency policy, unpacked static-musl daemon in `.deb`, reproducible source/binary build, signed apt repository with owner-held OpenPGP key, reversible GNOME switch takeover via dpkg-divert dispatcher plus per-user marker, Orca settings import, first-run onboarding state machine, upgrade/uninstall invariants, CI and licence/security audit process. |
| r2 | 2026-12-24 | Accepted for the 0.9.0 RC: 0.9d1 packaging/apt staging, 0.9d2 P-15 + takeover dispatcher + read-only Orca import, 0.9d0 fixes and 0.9d3/d5 docs landed in the worktree; as-built gaps in §8; owner decision of 2026-12-24 moved 0.9d4 (72 h soak + security/licence audit incl. legal `LICENSE-EXCEPTION` review) to the backlog and out of 0.9.0 RC acceptance. |

## 1. Context

### 1.1 What the release candidate must deliver

Block 0.9.0 (0.9d, plan report §5.3) turns the working 0.8.1 reader into an installable product
for a closed alpha of 3–10 blind testers on Debian 13 / GNOME 48:

- `apt install gorca` installs the daemon, host-glibc braille sidecar, extensions, pinned
  first-party add-ons, cue sounds, user units, Shell helper extension and docs; no manual paths,
  no `<repo>` references.
- The GNOME screen-reader switch (`org.gnome.desktop.a11y.applications screen-reader-enabled`,
  Super+Alt+S and Settings → Accessibility → Screen Reader) starts gorca instead of Orca, with
  reversible Orca handover and automatic Orca restoration on uninstall.
- A first-run spoken tutorial, an Orca settings import and an accessible en/ru user guide with a
  generated command reference.
- Reproducible, signed builds and an apt repository; 72 h soak; security and licence audit;
  study protocol and cohort preparation.

Owner decisions already recorded: **Q1** closed alpha on Debian 13 GNOME with a signed apt
repository; **Q2** core GPL-3.0-or-later, WIT/SDK (`gorca-ext-api`, `gorca-i18n`) MIT OR
Apache-2.0, voicego separate AGPL-3.0; **Q3(b)** take over GNOME's switch, mask Orca per user,
fall back to Orca on crash loop, keep GDM on Orca; **Q6** package depends on speech-dispatcher
with voicego optional; decision 2026-10-14: gorca never writes `screen-reader-enabled` or
`org.a11y.Status.ScreenReaderEnabled`.

### 1.2 Verified state on `main` at 0.8.1 (2026-12-24)

| Area | State | Evidence |
|---|---|---|
| Distribution | Portable tarball `gorca-<ver>-linux-x86_64.tar.gz` on GitHub Releases with `bin/gorca` (static-musl, UPX `--best --lzma` by default), `libexec/gorca/gorca-braille-helper`, extensions, pinned first-party add-ons, cue sounds, settings app, Shell helper, units, `install.sh` (`tools/install-dev.sh --system`); default prefix `/usr/local` | `docs/status.md`; `docs/release/portable.md`; `tools/release/build-bundle.sh` |
| Packaging | **No `debian/` directory and no apt repository.** `packaging/` holds only cue sounds and udev rule | verified in tree |
| Binary | static-pie musl, 0 `GLIBC_*`, no shared libraries; 46.0 MB unpacked, 10.8 MB UPX; startup `--version` 825 ms packed vs 2.7 ms unpacked | `docs/release/portable.md` |
| Braille helper | host-glibc dynamic ELF `gorca-braille-helper`, dlopens `libbrlapi.so.0.8` and `liblouis.so.20`; requires glibc ≥ 2.39 (build environment maximum symbol version); path contract `GORCA_BRAILLE_HELPER` → beside exe → `../libexec/gorca/gorca-braille-helper` | `docs/release/portable.md`; `crates/gorca-daemon/src/wire.rs` |
| Units | `contrib/systemd/{gorca,gorca-identity,gorca-fallback}.service`; `ExecStart=/usr/local/bin/gorca` and `/usr/local/bin/gorca-fallback` are hard-coded (installer rewrites them); `RestartMode=direct`, `WatchdogSec=2`, `StartLimitBurst=3`, `OnFailure=gorca-fallback.service`, `MemoryDenyWriteExecute` omitted for UPX/RT/wasmtime | `contrib/systemd/*`; `docs/adr/0013` §2.1/§2.6 |
| Paths | daemon default extensions `/usr/local/lib/gorca/extensions` and `/usr/lib/gorca/extensions`; first-party add-ons `/usr/lib/gorca/addons`; cue sounds `/usr/share/gorca/sounds/default`; settings app desktop `Exec=gorca-settings`; Shell extension per-user `~/.local/share/gnome-shell/extensions/gorca-helper@gorca` (`shell-version: ["48"]`) | `crates/gorca-daemon/src/cli.rs:154-240,587`; `apps/gorca-settings`; `contrib/gnome-shell-extension/gorca-helper@gorca/metadata.json` |
| State/config | `StateLayout`: `$STATE_DIRECTORY`/`$CONFIGURATION_DIRECTORY`/`$CACHE_DIRECTORY` → `~/.local/state/gorca`, `~/.config/gorca`, `~/.cache/gorca`; config schema 12; plugins `~/.local/share/gorca/plugins`, weights `~/.local/share/gorca/weights`, trust `~/.config/gorca/plugin-trust.toml` | ADR-0013 §2.9; ADR-0031 §2.2/§2.3; ADR-0039 §6.2 |
| Onboarding/import | No first-run state machine, no Orca settings import, no `gorca-doc` package, no man page; user guides are English Markdown in `docs/user-guide/` | verified in tree |
| Switch takeover | Orca is launched from `/etc/xdg/autostart/orca-autostart.desktop` (gnome-session scope) under the same `screen-reader-enabled` GSetting (`AutostartCondition=GSettings`); no takeover code in the tree; `gorca-toggle` only toggles our unit and stops our fallback unit | `docs/platform/org.a11y.Bus-and-Status.md:28-30`; `tools/gorca-toggle.sh` |
| Licence | `LICENSE` GPL-3.0, `LICENSE-MIT`, `LICENSE-APACHE`, `LICENSE-EXCEPTION` (**draft**, legal review pending), `LICENSE-libxkbcommon`, `THIRD-PARTY.md`; core `GPL-3.0-or-later`; `gorca-ext-api`/`gorca-i18n` MIT OR Apache-2.0; `plugins/telegram-web` MIT OR Apache-2.0 | `Cargo.toml:16-18`; `THIRD-PARTY.md`; `LICENSE-EXCEPTION` |
| CI | `.github/workflows/ci.yml` `check` and `release` jobs (portable tarball only); GitLab mirror `.gitlab-ci.yml`; no secrets configured; pre-publish audit checks licence files and the draft exception | `docs/release/process.md` §4; `.github/workflows/ci.yml` |

### 1.3 Constraints and prior art that shape the decision

- **Wayland identity:** only one screen reader can own `org.gnome.Orca.KeyboardMonitor`; gorca
  impersonates Orca's identity (`--impersonate-orca`, `comm=orca`) so Chromium and Mutter accept
  it. Orca and gorca must never run together on one session. Crash-loop handover and switch
  takeover therefore need one owner and one handover path, not two parallel autostarts
  (`docs/reports/2026-10-12-linux-platform-foundation.md` §0-1, §0-8; ADR-0001 §5.5).
- **Debian policy vs a fast-moving Rust workspace:** Debian 13 ships no Rust 1.99/edition 2024
  toolchain, the workspace is not vendored, and a native glibc build needs `GLIBC_2.39`
  (`pidfd_*`) anyway. A custom apt repository serving a static-musl daemon built from a
  self-contained source package is honest and reproducible; Debian archive inclusion is Phase 4.
- **UPX trade-offs:** packed binary starts ~800 ms slower, is incompatible with
  `MemoryDenyWriteExecute`, triggers AV heuristics and is not accepted by Debian-style packaging
  expectations. The portable tarball keeps UPX for download size; the `.deb` must ship the
  unpacked static binary (xz/zstd deb compression recovers most of the size).
- **Orca auto-start path:** GNOME starts the reader through a desktop autostart entry with
  `AutostartCondition=GSettings`; GDM keeps its own Orca. Replacing the per-user autostart file
  risks leaving Orca masked after `apt remove gorca`; dpkg's diversion mechanism is the only
  root-managed, reversible substitution that survives package removal and Orca upgrades.
- **apt key hygiene:** `apt-key` is deprecated; repositories are signed with an OpenPGP key and
  selected with `signed-by=`; signing keys should not live in a repository or unprotected CI.
  The project already treats publication and tags as owner actions (`docs/release/process.md`).
- **Release/version rules:** annotated tags authored as the public identity, prerelease tags are
  GitHub prereleases, public history is append-only and published tags are immutable
  (`docs/release/process.md` §1-2).

## 2. Decision

### 2.1 Supported targets and channels

| Target | 0.9 support | Artifact | Gate |
|---|---|---|---|
| **Debian 13 (trixie), x86_64, GNOME 48, Wayland** | **Primary, supported** | signed apt repo `.deb` + source package + portable tarball | full gate: fresh-VM install, switch, tutorial, uninstall, piuparts, lintian, soak |
| Ubuntu 26.04 LTS, x86_64 (first LTS with GNOME ≥ 48) | Secondary, install-smoke only | same `.deb` (glibc ≥ 2.39, deps names shared) or dist-specific metadata | dependency resolution + install/start smoke in a clean container; Shell extension metadata must declare the verified shell version |
| Arch Linux, x86_64, GNOME current | Best effort, source/portable only | portable tarball; optional `contrib/arch/PKGBUILD` (not repo-hosted) | install/start smoke on a container; no apt metadata |
| Other glibc/musl Linux, x86_64, GNOME 48+ | Best effort | portable tarball | none claimed |
| aarch64, Flatpak, Snap, Fedora, KDE | **Out of 0.9** | — | revisit at 1.0+ |

Reasons for exclusions: Flatpak/Snap sandboxes break the `comm=orca`/KeyboardMonitor identity,
the per-user systemd units, the Shell helper allow-list and the a11y bus access; aarch64 needs a
braille helper build and CI matrix; GNOME is the product scope. Portable tarball remains the
universal fallback and keeps the UPX-packed binary for download size.

**Version mapping and channels.** Debian versions are derived mechanically from tags:

| Tag | Debian version | Channel |
|---|---|---|
| `v0.9.0` | `0.9.0-1` | `main` (stable) |
| `v0.9.0-rc.1` | `0.9.0~rc.1-1` | `preview` (opt-in) or GitHub prerelease asset |
| `v0.9.0-beta.2` | `0.9.0~beta.2-1` | `preview` |
| `v0.9.0-alpha.1` | `0.9.0~alpha.1-1` | release asset only |

`~` sorts prereleases before the final release, so `apt upgrade` to stable is monotonic. The
repository has two components, `main` (stables and RCs owner decides to promote) and `preview`
(betas/RCs for testers). `apt install gorca/preview` opts in; no automatic channel switching. The
workspace version (`Cargo.toml`) and `gorca --version` report the upstream version; the package
revision (`-1`) is Debian-only. Tags are never moved; a bad package is superseded by `-2` in the
same repository, never by reusing a version.

### 2.2 Binary packages and contents

Five binary packages (the three from Phase 3 plus two narrow boundary packages):

| Package | Architecture | Contents |
|---|---|---|
| `gorca` | amd64 | `/usr/bin/gorca` (unpacked static-musl), `/usr/bin/gorca-toggle`, `/usr/bin/gorca-fallback`, `/usr/libexec/gorca/screen-reader-autostart`, `/usr/lib/gorca/extensions/{ext-gnome-shell,ext-vte}` (WASM components), `/usr/lib/gorca/addons/<id>/` (first-party packages pinned in `plugins/pins.txt`), `/usr/share/gorca/sounds/default/*.wav`, `/usr/lib/systemd/user/{gorca,gorca-identity,gorca-fallback}.service`, `/usr/lib/udev/rules.d/70-gorca-cpu-dma-latency.rules`, `/usr/share/gnome-shell/extensions/gorca-helper@gorca/`, `/usr/share/man/man1/gorca.1.gz`, `/usr/share/doc/gorca/{copyright,THIRD-PARTY-LICENSES.html,README.md,CHANGELOG.md}` |
| `gorca-braille-helper` | amd64 | `/usr/libexec/gorca/gorca-braille-helper` (host-glibc dynamic ELF), `/usr/share/doc/gorca-braille-helper/` |
| `gorca-settings` | all | `/usr/bin/gorca-settings`, `/usr/lib/gorca/settings/` (Python GTK4 app, catalogs, `org.gorca.Control1.xml`), `/usr/share/applications/org.gorca.Settings.desktop`, `/usr/share/icons/hicolor/scalable/apps/org.gorca.Settings.svg`, `/usr/share/doc/gorca-settings/` |
| `gorca-doc` | all | `/usr/share/doc/gorca-doc/html/{en,ru}/**` (accessible user guide, generated command reference, quick-reference card), `/usr/share/doc/gorca-doc/` |
| `gorca-archive-keyring` | all | `/usr/share/keyrings/gorca-archive-keyring.gpg` and `.asc` (apt archive public key), `/usr/share/doc/gorca-archive-keyring/` |

The braille helper is a separate package because it is the only artifact with a glibc floor
(`libc6 (>= 2.39)`); `gorca` itself stays libc-agnostic and `Recommends: gorca-braille-helper`.
The keyring package is independent so key rotation does not need a daemon package rebuild.
First-party plugins are shipped as directories (canonical layout, ADR-0031 PK-1..PK-5), not
archives; the compiled `pins.txt` in the daemon is the T2 trust root (ADR-0026 §2.7), and the
apt repository signature protects both together.

**Debian packaging layout** committed in `debian/`: `control`, `changelog`, `copyright` (DEP-5),
`rules` (debhelper compat 13, `dh_auto_configure` none, `override_dh_auto_build` calling the same
`tools/release/build-portable.sh --no-upx`, `cargo xtask build-ext`, `tools/build-plugins.sh`,
and the helper build; `override_dh_auto_test` empty because tests run in the CI gate;
`override_dh_strip` disabled so ADR-0013 crash reports keep line tables, with the lintian
override documented), `source/format` (`3.0 (quilt)`), `README.source`, package-specific
`*.install`/`*.docs`, `conffiles`, and maintainer scripts only where §2.7 requires them.
Maintainer identity is the public identity `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`.

### 2.3 Installation paths (FHS) and state directories

| Path | Package | Notes |
|---|---|---|
| `/usr/bin/gorca` | gorca | static-pie musl, **unpacked**, mode 0755 |
| `/usr/bin/gorca-toggle`, `/usr/bin/gorca-fallback` | gorca | existing scripts; fallback announces via `spd-say`/`espeak-ng` |
| `/usr/libexec/gorca/screen-reader-autostart` | gorca | autostart dispatcher (§2.7) |
| `/usr/libexec/gorca/gorca-braille-helper` | gorca-braille-helper | path contract `<exe dir>/../libexec/gorca/...` resolves from `/usr/bin/gorca` with no code change |
| `/usr/lib/gorca/extensions/` | gorca | extensions found by default without `--ext-dir` |
| `/usr/lib/gorca/addons/` | gorca | first-party package directories, root-owned, pinned in the binary |
| `/usr/lib/gorca/settings/` | gorca-settings | app, catalogs, Control1 XML |
| `/usr/share/gorca/sounds/default/` | gorca | cue theme |
| `/usr/share/gnome-shell/extensions/gorca-helper@gorca/` | gorca | system-wide Shell extension; enabled per user (not by postinst) |
| `/usr/lib/systemd/user/{gorca,gorca-identity,gorca-fallback}.service` | gorca | rendered from templates: `ExecStart=/usr/bin/gorca ...`, `/usr/bin/gorca-fallback`; not enabled at login |
| `/usr/lib/udev/rules.d/70-gorca-cpu-dma-latency.rules` | gorca | `uaccess` ACL for `/dev/cpu_dma_latency` |
| `/etc/xdg/autostart/orca-autostart.desktop` | gorca | dpkg-divert replacement (§2.7), original preserved at `.gorca-diverted` |
| `/usr/share/applications/org.gorca.Settings.desktop`, `/usr/share/icons/.../org.gorca.Settings.svg` | gorca-settings | `Exec=gorca-settings` |
| `/usr/share/man/man1/gorca.1.gz` | gorca | generated from CLI usage; guide HTML in `gorca-doc` |
| `/usr/share/doc/<pkg>/copyright`, `/usr/share/doc/gorca/THIRD-PARTY-LICENSES.html` | each | Debian copyright plus generated third-party notices |
| `/usr/share/keyrings/gorca-archive-keyring.{gpg,asc}` | gorca-archive-keyring | apt keyring |

User state is never packaged and never touched by maintainer scripts:
`~/.config/gorca/` (config schema 12, profiles, plugin trust, onboarding/takeover markers),
`~/.local/state/gorca/`, `~/.cache/gorca/`, `~/.local/share/gorca/` (third-party plugins,
weights, user themes). Units are rendered with build-time paths; `tools/install-dev.sh` switches
to the same templates (`@BINDIR@`, `@LIBEXECDIR@`) instead of rewriting hard-coded lines.

### 2.4 Dependency policy

`gorca`:

- **Depends:** `at-spi2-core`, `systemd`, `gnome-shell (>= 48)`, `dbus-daemon | dbus-broker`,
  `speech-dispatcher | voicego`, `xkeyboard-config`.
- **Recommends:** `gorca-braille-helper`, `gorca-settings`, `gorca-doc`, `espeak-ng`, `rtkit`.
- **Suggests:** `brltty`, `voicego`, `libnotify-bin`, `xdg-utils`, `gnome-shell-extension-prefs`
  (or `gnome-shell` tools only if needed for extension enabling).
- **Breaks/Replaces/Conflicts:** none (coexists with Orca; takeover is per-user).

`gorca-braille-helper`:

- **Depends:** `libc6 (>= 2.39)`, `libgcc-s1`.
- **Recommends:** `libbrlapi0.8`, `liblouis20`, `liblouis-data`.
- **Suggests:** `brltty`.

Braille libraries are `Recommends`, never `Depends`: without them, or without brltty, the helper
reports `Unavailable` and speech/everything else works (ADR-0009). Default `apt install gorca`
pulls Recommends, so a tester with a display gets braille out of the box; `--no-install-recommends`
remains supported. `xkeyboard-config` is a hard dependency because layout-aware quick navigation
is core for Russian/other layouts; the daemon still degrades to US-only with one warning if the
data is absent. `gnome-shell (>= 48)` declares the GNOME-only scope and shell compatibility;
`gorca-settings` declares its Python/GTK4/adwaita dependencies:

- `gorca-settings` **Depends:** `python3`, `python3-gi`, `gir1.2-gtk-4.0`, `gir1.2-adw-1`,
  `python3-dbus`; **Recommends:** `gorca`; `Multi-Arch: foreign`.
- `gorca-doc` **Depends:** none; **Suggests:** `www-browser | xdg-utils`.
- `gorca-archive-keyring` **Depends:** none.

### 2.5 Build, source package and reproducibility

- **Source package:** `gorca_<upstream>-<rev>.dsc` + `gorca_<upstream>.orig.tar.xz` +
  `gorca_<upstream>-<rev>.debian.tar.xz` + `gorca_<upstream>-<rev>_amd64.buildinfo`.
  The orig tarball is the public tag tree **plus** a vendored Cargo tree generated with
  `cargo vendor` from `Cargo.lock` (`CARGO_NET_OFFLINE=true`) and the pinned
  `libxkbcommon-1.7.0.tar.xz` used by `build-portable.sh`; it contains no `local-agent-config/`, `bench/`,
  `refs/`, `research/` or private add-ons. `debian/README.source` documents the vendoring,
  the Rust 1.99.1 requirement (toolchain provisioned in the build image, not Debian's rustc),
  and why the package is not uploadable to the Debian archive in 0.9.
- **Build image:** a pinned Debian 13 container digest with `build-essential binutils clang lld
  musl-tools meson ninja-build bison curl ca-certificates git dpkg-dev debhelper lintian
  piuparts` and Rust 1.99.1 + `rustfmt`/`clippy`/`rust-src` + `wasm32-wasip2` +
  `x86_64-unknown-linux-musl` (reusing `tools/release/ci-env.sh` checks).
- **Build steps (`debian/rules`):** `make plugins`, `cargo xtask build-ext`,
  `tools/release/build-portable.sh --no-upx --version <upstream>` (injects version; static
  libxkbcommon from the bundled tarball), host-glibc `gorca-braille-helper` build, then
  `dh_install` of the outputs into the five packages. No network during build.
- **Reproducibility invariants:** `SOURCE_DATE_EPOCH` = annotated tag committer timestamp (fall
  back to the release commit timestamp for untagged local builds); `TZ=UTC`, `LC_ALL=C`;
  fixed build root `/build/gorca`; `RUSTFLAGS` includes `--remap-path-prefix` for build root and
  vendor dir; `CARGO_INCREMENTAL=0`, `CARGO_HOME` fixed, `--locked`, offline; deterministic
  plugin build (`rust-src` + fixed target); `dpkg-deb` with root-owner-group and deterministic
  ordering; **no UPX**; no wall-clock in generated man page or docs; `--version` from the tag.
  CI builds the binary packages **twice** in fresh containers and requires byte-identical
  `.deb`s (or records and explains any residual difference before RC; the gate is byte identity).
  `.buildinfo` is published with the artifacts.
- **Size/startup trade-off:** unpacked 46 MB binary compresses inside the `.deb` (measure at
  first build; record in `docs/release/apt-repo.md`); startup is ~2.7 ms instead of ~825 ms,
  satisfying the install→speech budget and avoiding UPX antivirus/W^X issues. The portable
  tarball continues to ship UPX.
- **Debug info:** keep release profile line tables (do not strip) so ADR-0013 crash reports keep
  line numbers; a split `-dbgsym` package is deferred. Lintian override is documented and
  audited.

### 2.6 Apt repository: layout, tooling, signing, hosting

**Layout** (static files, no server logic):

```text
apt/
  dists/trixie/{InRelease,Release,Release.gpg}
  dists/trixie/{main,preview}/{binary-amd64/Packages{,.gz},source/Sources{,.gz}}
  dists/<ubuntu-codename>/...          (only if Ubuntu metadata differs)
  pool/main/g/gorca/<all .deb, .dsc, .orig.tar.xz, .debian.tar.xz>
  pool/main/g/gorca/gorca-archive-keyring_<ver>_all.deb
  buildinfo/<version>/<files>.buildinfo
  gorca-archive-keyring.{gpg,asc}      (also in the keyring .deb)
```

**Tooling:** a small `tools/release/build-apt-repo.sh` using `dpkg-scanpackages` /
`dpkg-scansources` / `apt-ftparchive` (or `reprepro` if the owner prefers a managed database) that
rebuilds `Packages`, `Sources`, `Release` from the `pool/` and `buildinfo/` directories, so the
repository is reproducible from release artifacts and needs no mutable server state. A separate
`tools/release/sign-apt-repo.sh` produces `InRelease` (clearsign) and `Release.gpg` with the
owner's key. `reprepro` is the alternative; the choice does not change the layout or the source
line.

**Signing and key management (owner):**

- **Key:** OpenPGP archive key, Ed25519 or RSA 4096, UID `gorca archive signing key
  <evgeniy@nekrasov.pw>` (or a dedicated address), generated and kept **outside the repository
  and CI** (offline media + password manager / hardware token). Recommended: offline primary
  key (certify-only) with an expiring signing subkey used for `InRelease`/`Release.gpg`.
- **Distribution:** public key published as `gorca-archive-keyring.gpg`/`.asc` in the
  `gorca-archive-keyring` package, in the repository root, and in README/user guide with the full
  fingerprint. Testers install the keyring package from the repository's HTTPS key file (or
  verify the fingerprint out of band) and add:
  `deb [signed-by=/usr/share/keyrings/gorca-archive-keyring.gpg] https://<repo-host>/apt trixie main preview`.
  Using `[trusted=yes]` is forbidden. `apt-key` is not used.
- **Key rotation:** publish a keyring package containing old+new keys, announce fingerprints in
  release notes, switch signatures to the new key, retire the old key after one release cycle;
  a compromised key is revoked and a new keyring published with an incident note in
  `docs/decisions.md`.
- **No key material in CI in 0.9:** CI builds the source package, the two-rebuild `.deb`s,
  `.buildinfo`, `pool/` and unsigned `Packages`/`Sources`/`Release`, and uploads them as artifacts
  and the GitHub Release assets. The owner signs locally on their machine, commits the signed
  `dists/` and `pool/` to the repository branch and pushes. A password-protected signing subkey
  in an encrypted CI secret can be added later by owner decision.
- **Hosting (recommended):** GitHub Pages from an orphan `apt-repo` branch of the public
  repository (`https://ravino.github.io/gorca/apt`), static HTTPS, no server. Budget: each
  release adds ~15–25 MB; prune prerelease packages from the pool after the stable supersedes
  them (published GitHub Release assets remain immutable). If the owner prefers S3/Cloudflare
  R2/own server, only the base URL in docs and the `GORCA_APT_URL` variable change.
- **Repository tests (CI and manual):** add the source in a clean Debian 13 chroot/container,
  `apt-get update` must verify `InRelease`; install, upgrade `~rc` → stable, downgrade refusal
  check, purge, and a signature-failure test with a wrong keyring. Wrong-signature updates must
  fail closed.

### 2.7 GNOME screen-reader switch takeover and reversible Orca handover

**Goal:** the GNOME switch starts and stops gorca; on crash loop Orca takes over; disabling
takeover or uninstalling gorca restores Orca with no leftover mask; tests never touch the live
session.

**Mechanism.**

1. **System autostart entry (deb):** the `gorca` package ships
   `/etc/xdg/autostart/orca-autostart.desktop` containing the same
   `AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled` as
   Orca, with `Exec=/usr/libexec/gorca/screen-reader-autostart`. In `preinst` the package runs
   `dpkg-divert --package gorca --add --rename --divert
   /etc/xdg/autostart/orca-autostart.desktop.gorca-diverted
   /etc/xdg/autostart/orca-autostart.desktop`; in `postrm` on `remove`/`purge` it reverses the
   diversion with `dpkg-divert --package gorca --remove --rename ...` after the package file is
   gone. P-15 verifies the exact path, `AutostartCondition` and Exec of Orca 48.1 on Debian 13
   (and the corresponding path on Ubuntu/Arch) before implementation; the desktop file mirrors
   Orca's other keys (`Name`, `OnlyShowIn`, `TryExec` if any) so gnome-session treats it
   identically.
   - Consequence: diversions are owner-recorded in dpkg and removed automatically; Orca 48's
     original entry returns after `apt remove gorca` even if the user never runs a disable
     command. While gorca is installed but takeover is **not** enabled, the dispatcher simply
     `exec`s Orca with the same arguments as the original entry — zero behaviour change.
2. **Per-user marker:** `gorca takeover enable` writes `~/.config/gorca/takeover-enabled`
   (regular file, 0644, no secrets; atomic write), and `gorca takeover disable` removes it.
   `gorca takeover status` reports both the marker and the package/diversion state. No root is
   needed for enable/disable; the marker is per user, so another account on the same machine
   still starts Orca.
3. **Dispatcher** `/usr/libexec/gorca/screen-reader-autostart` (POSIX shell or tiny binary; no
   D-Bus, no config parse beyond marker existence):
   - marker absent → `exec` the original Orca reader (`command -v orca`; if Orca is absent, exit
     0; never start gorca).
   - marker present → run the takeover sequence:
     `systemctl --user daemon-reload`; if `gorca-fallback.service` is active, stop **only that
     unit** (it owns the Orca process it started); `systemctl --user reset-failed gorca.service`;
     `systemctl --user start gorca.service`; then remain in the foreground while the unit is
     active/failed (exact `systemctl start --wait` semantics verified on systemd 257 in a private
     session; fallback is a 1 s `is-active` poll) so gnome-session's app lifecycle matches the
     daemon. On SIGTERM/SIGINT/SIGHUP (switch off or logout) stop `gorca.service` and
     `gorca-fallback.service` (our units only) and exit.
   - Signals are never sent to Orca or gorca by name; stops target our own units. If Orca is
     already running outside our fallback unit, the dispatcher does not kill it; gorca reports
     the KeyboardMonitor/bus condition through its normal diagnostics and the onboarding/guide
     explains how to close Orca.
4. **Crash loop:** unchanged ADR-0013 §2.6: `OnFailure=gorca-fallback.service` after 3 starts in
   60 s starts Orca without `--replace`; the dispatcher exits when the unit fails; the fallback
   unit owns that Orca, so returning via `gorca-toggle` (Super+Alt+G) or toggling the GNOME
   switch off→on stops the fallback unit first and restarts gorca without a fight. The fallback
   spoken line stays outside the catalogue as recorded in ADR-0013 §2.6.
5. **Switch off:** gnome-session terminates the autostart app (our dispatcher), whose trap stops
   our gorca unit; if the fallback unit is active it is stopped too. Orca started manually by the
   user is untouched. gorca itself continues to never write `screen-reader-enabled`
   (decision 2026-10-14).
6. **Portable/tarball installs** (no `/etc` or dpkg): `gorca takeover enable` writes
   `~/.config/autostart/orca-autostart.desktop` with `Hidden=true` (mask), and
   `~/.config/autostart/gorca-autostart.desktop` with the same `AutostartCondition` and
   `Exec` pointing at the installed dispatcher; `disable` removes both. Uninstall requires
   `gorca takeover disable` first (documented, and `gorca doctor` warns when an old mask is
   detected without an installed dispatcher).
7. **GNOME Shell helper extension:** installed system-wide at
   `/usr/share/gnome-shell/extensions/gorca-helper@gorca` (metadata `shell-version` lists 48 and
   the verified 49/current versions). Enabling it is a user action (onboarding/guide:
   `gnome-extensions enable gorca-helper@gorca`; a Shell restart/logout is required once because
   Shell scans extensions at startup). An old per-user copy from the 0.8 installer shadows the
   system copy; the migration check and guide instruct removing it. The extension's allow-list
   remains root-owned `/etc/gorca/shell-helper.json` or user-owned
   `~/.config/gorca/shell-helper.json` (no change to ADR-0026).
8. **Switch state machine (dispatcher event table):**

| Marker | Switch | Our units | Action |
|---|---|---|---|
| off | off | none | exit (Orca entry masked? in deb path Orca is not started by GNOME either) |
| off | on | any | `exec orca` (original GNOME behaviour) |
| on | on | none | reset-failed; start gorca; foreground-wait |
| on | on | fallback active | stop fallback unit; reset-failed; start gorca |
| on | off | helper terminated | stop gorca and fallback units (ours only); exit |
| on | on | gorca crashed 3× | OnFailure starts fallback Orca; helper exits; user returns via toggle/switch |
| on→off | any | — | helper trap stops our units; marker removal is separate user action |

**Invariants.**

- **T-1** No code path writes `screen-reader-enabled`, `toolkit-accessibility` or
  `org.a11y.Status.ScreenReaderEnabled`.
- **T-2** Package install alone changes nothing for a user with the marker absent.
- **T-3** Enabling takeover is per-user, explicit, no root, and reversible by one command.
- **T-4** Uninstall/purge restores Orca's original autostart file; maintainer scripts never edit
  user home directories.
- **T-5** At most one reader runs under takeover; no process is signalled by name; only our own
  units are stopped.
- **T-6** A crash-loop fallback Orca is owned by `gorca-fallback.service` and is stopped only by
  stopping that unit.
- **T-7** P-15 and all takeover harness runs happen in a private headless GNOME session with
  private buses, dconf, `XDG_RUNTIME_DIR` and systemd user manager; on the live session, switch
  changes, masking and unit start/stop are owner actions only. Agents never run
  `gsettings set`, `systemctl --user` against the live manager or edit the live autostart
  directory.

**P-15 verification (before coding 0.9d2):** read the installed `orca-autostart.desktop` on
Debian 13 and the gnome-session path; confirm live toggle starts/stops the autostart app; confirm
`dpkg-divert` install/remove restores it; confirm `systemctl --user start --wait` on systemd 257;
confirm XDG autostart precedence for portable masks. Record results in
`docs/reports/2026-12-xx-linux-platform-engineer-p15-takeover.md`. If any assumption fails, the
fallback is the per-user-mask-only design: explicit `gorca takeover disable` before uninstall is
then a documented acceptance step and `apt` removal prints a notice; this is a regression against
T-4 and needs owner acceptance.

### 2.8 Orca settings import

- **Source:** `~/.local/share/orca/user-settings.conf` (read-only, one-shot; exact path and
  GKeyFile key names verified against Orca 48.1 in P-15 — read `settings_manager.py` from the
  Orca source or the installed file schema). Import never writes Orca files, dconf or any Orca
  state.
- **Trigger:** offered in the onboarding Speech/Keyboard steps and available as
  `gorca import-orca [--dry-run] [--yes]`; it is a user-initiated explicit command. Import is
  proposed, never silently applied; `--dry-run` prints/speaks what would change.
- **Mapping (validated and clamped; unknown keys skipped and reported):** speech rate, pitch
  and voice preference → gorca speech settings when the backend supports the same voice/voice
  family; punctuation level → punctuation setting; capitalization style → capital echo;
  key echo/word echo → echo settings; keyboard layout (desktop/laptop) → keymap preset; other
  keys are listed as skipped. Values outside gorca's valid ranges are clamped and reported; a
  setting the user already customised is never overwritten without confirmation.
- **Persistence/report:** writes through the normal config writer after an explicit backup
  `~/.config/gorca/gorca.toml.bak-import-<date>`; records `imported_from = "orca"` and date in
  the onboarding state; speaks a summary of imported and skipped settings. Missing, unreadable,
  oversized or malformed file fails closed with one spoken notice and no config change; no
  secret or password data exists in that file. Import never imports Orca's keybindings wholesale
  (preset only) and never changes the gorca modifier without confirmation.

### 2.9 First-run onboarding and "what's new"

- **State:** separate versioned file `~/.config/gorca/onboarding.toml` (does **not** bump config
  schema 12; not a conformance surface):

```rust
pub enum OnboardingState {
    NotStarted,
    Language,
    Keyboard,
    Speech,
    Practice { step: u8 },
    Done,
    Skipped,
}
```

  Persisted atomically after every transition; a corrupt/unknown file restarts at `NotStarted`
  with a diagnostic and never blocks startup. `last_version` and per-step choices live in the
  same file.
- **Trigger:** first daemon start when `onboarding.toml` is absent **and** `gorca.toml` is absent
  (fresh install; existing 0.8.x users are marked `Done` with `last_version` and get the optional
  "what's new" chooser instead). Also explicit `gorca tutorial` / `onboarding.start`. Tests and
  private sessions set `GORCA_ONBOARDING=0` or pre-write `Done`. Safe mode never runs
  onboarding.
- **Flows:** chooser-based (M15 `Mode::Chooser`, existing catalogs and `report.*` rules; no new
  GUI): Language (English/Русский; if language cannot switch live, persist and restart through
  exit 75, resuming at Keyboard); Keyboard (preset NVDA/Orca/laptop and gorca modifier);
  Speech (backend/rate/voice, with optional Orca import proposal); Practice (five essential
  commands — read focus, review, elements/chooser, where am I, help — confirmed with feedback);
  Done (points to `gorca help` and the quick reference). Escape skips at any step with one
  spoken confirmation; resume starts at the persisted step; `gorca onboarding reset` restarts it.
- **Announcements:** tutorial prompts are explicit outputs of the onboarding flow; any extra
  notice added to the daemon gets its `report.*` key and quick toggle per the owner rule. No
  automatic announcements from other layers.
- **"What's new":** after upgrade, one-time chooser when `last_version < current`; skip
  persists the version.

### 2.10 Upgrade, downgrade and uninstall

| Event | Required behaviour |
|---|---|
| Install | Files unpacked atomically by dpkg; user units installed but not enabled; no reader start; tutorial starts on first user start; Orca unchanged until per-user takeover enable |
| Upgrade | Package replaces binary, extensions, pinned add-ons and docs together; user config/plugins/trust/weights/onboarding untouched; running daemon keeps the old binary in memory until user restarts (no maintainer-script restart of user services); `gorca doctor` and `systemctl --user status` surface a pending restart; pin mismatch refuses loading of mismatched first-party add-ons; config schema migrations run by the daemon with `.bak` backup |
| Upgrade across extension interface | Same package replaces both daemon and extension WASM components; no manual rebuild needed for packaged extensions |
| Pin mismatch / broken package | T2 add-on digest mismatch refuses the add-on with a spoken notice and diagnostic; no fallback to T3 |
| Downgrade | Not supported; apt pins held; user config newer schema refuses `save` and starts with known keys (ADR-0013 SV-3) |
| Remove | Files removed; diversion reversed (Orca autostart restored); user state, trust, plugins, weights, onboarding kept; running daemon continues until logout/stop |
| Purge | Same as remove; does not delete user data (`~/.config/gorca`, `~/.local/share/gorca`, `~/.local/state/gorca`); guide documents manual reset |
| Migration from 0.8.x `/usr/local` install | Guide requires stopping and removing the dev/portable install (`tools/install-dev.sh --system --uninstall`) and the per-user Shell extension copy before `apt install gorca`; `gorca doctor` detects `/usr/local/bin/gorca`, user units shadowing system units, and duplicate extension copies |

Maintainer scripts only: diversion add/remove, `udevadm` reload trigger (or `dh_installudev`),
and systemd user-unit cache refresh best effort; they never start/stop gorca, Orca or user
processes and never touch `/home`.

### 2.11 CI, release pipeline and artifacts

- **GitHub Actions (`.github/workflows/ci.yml`, or a second `release.yml` if the file grows):**
  1. Existing `check` job unchanged.
  2. `debian-source`: builds `.dsc`/orig/debian tarball from the tag in the pinned Debian 13
     container, uploads source artifacts.
  3. `debian-binary`: builds `.deb`s twice in fresh containers; compares sha256; writes
     `.buildinfo`; fails on mismatch; uploads `.deb`s and buildinfo.
  4. `lint`: lintian on all packages; piuparts install/purge/upgrade in a clean chroot (or
     documented manual/GitLab runner step if the hosted runner cannot use debootstrap; no
     unverified claim).
  5. `apt-repo`: assembles `pool/` and unsigned `dists/` metadata; uploads as release asset
     `gorca-apt-<version>.tar.gz`; optional Ubuntu/Arch container install smokes.
  6. `release` (tags): existing portable tarball plus `.deb`s, source package, `.buildinfo`,
     `SHA256SUMS`, THIRD-PARTY-LICENSES.html, and the apt staging tarball as GitHub Release
     assets; prerelease flag for `-rc`/`-beta`/`-alpha`.
- **Owner signing/publish step:** download staging, run `tools/release/sign-apt-repo.sh` with
  the offline key, commit `pool/` + signed `dists/` + keyring to the `apt-repo` branch, push
  (Pages deploys). Documented in `docs/release/apt-repo.md` and the process checklist.
- **GitLab mirror:** optional; the same source/binary build jobs on a Debian runner; release
  job remains manual; signing stays owner-local.
- **Artifacts per target:** Debian/Ubuntu `.deb`s + source package + portable tarball; Arch gets
  the portable tarball (optional `contrib/arch/PKGBUILD` built by owner/community, not gated).
- **Version/release notes:** `tools/release/build-bundle.sh --version` and the Debian changelog
  are generated from the tag; the release section lists apt source line, key fingerprint,
  package names, install→speech measurement conditions and known issues.

### 2.12 Licence and compliance audit process

- **Licence map:** core GPL-3.0-or-later; `gorca-ext-api`, `gorca-i18n`, WIT files and first-party
  extension SDK MIT OR Apache-2.0; first-party plugins (`gorca.system-scopes`,
  `gorca.telegram-web`) confirmed per audit; Shell helper extension and scripts GPL-3.0-or-later
  unless noted; third-party-derived symbol tables attributed per `THIRD-PARTY.md`; generated
  `THIRD-PARTY-LICENSES.html` (cargo-about, `about.toml` accepted list) shipped in tarball,
  deb and docs; libxkbcommon notice, musl, wasmtime, zstd and UPX (build tool) notices recorded.
- **Audit gates before RC distribution to testers:**
  1. `LICENSE-EXCEPTION` legal review completed by owner (currently marked DRAFT); the review
     result and any wording changes are recorded; RC distribution to testers is blocked until
     resolved or the owner explicitly accepts the draft in writing.
  2. SPDX/licence header audit across tracked files (crates, apps, extensions, plugins, WIT,
     scripts where applicable); missing headers fixed; third-party files not relicensed.
  3. `cargo about generate about.hbs > THIRD-PARTY-LICENSES.html` rebuilt from the RC lockfile;
     `cargo deny check licenses advisories bans sources` (or `cargo audit` + `cargo deny check
     licenses`) clean; dependency changes reviewed.
  4. `debian/copyright` DEP-5 generated/checked against cargo metadata and source files;
     lintian copyright/dep5 checks clean; source package contains the exact corresponding
     source for the binaries (tag + vendored deps + libxkbcommon tarball).
  5. Source availability: public tag, source package in the apt pool, build instructions in
     `debian/README.source`; written offer not needed because source is public at the same URL.
  6. SBOM/provenance: publish `THIRD-PARTY-LICENSES.html`, `.buildinfo` and checksums with each
     release; a machine-readable SBOM (e.g. CycloneDX) is desirable and recorded if tooling is
     available, not a blocker for 0.9.
- **Security audit (companion to 0.9d4):** threat model (same-user, malicious app/plugin,
  helper allow-list, local D-Bus, secret fail-closed, no network, update/signing chain), review
  of permissions/capabilities, systemd sandbox (`systemd-analyze security --user`), plugin and
  weights tamper/fuzz tests, secrets canary in logs/diag/checkpoints, key handling procedure,
  dependency advisories, CI supply chain. Findings are blocking if crash, silence, secret leak
  or trust bypass; report kept in `docs/reports/`.

## 3. Alternatives considered

| Option | Why rejected / when it would win |
|---|---|
| Upload to Debian archive / native dynamic glibc build | No Rust 1.99/edition 2024 in Debian 13, no vendored crates, glibc floor 2.39; Debian policy work is Phase 4. Custom repo with static-musl daemon ships now |
| Ship UPX-packed binary in `.deb` | 800 ms startup cost inside the 10 s budget, AV false positives, W^X/MemoryDenyWriteExecute incompatibility, lintian/policy friction; deb compression recovers size. Portable tarball keeps UPX |
| Per-user `~/.config/autostart` mask only | Cannot be undone by `apt remove` without touching homes; leaves blind users with no reader after uninstall. Usable only as portable fallback |
| Dynamic glibc daemon + Debian-system libraries | Reintroduces glibc coupling and build reproducibility problems; static-musl is measured and portable |
| Flatpak / Snap for 0.9 | Sandbox blocks KeyboardMonitor identity, user units, a11y bus and Shell helper allow-list; would need platform changes |
| Separate autostart entry for gorca + masking Orca | Simpler but violates T-4 on uninstall and leaves two entries fighting on switch changes; diversion gives one dispatch point and automatic restore |
| reprepro vs apt-ftparchive script | Both fit the static layout; script keeps repository reproducible from artifacts and has no state database to lose. reprepro is acceptable if owner prefers it |
| Signing in CI with stored key | Storing a signing key in GitHub secrets at alpha increases exposure and contradicts the owner-action publication model; owner-local signing is the default, CI secret can be added later |
| Putting onboarding/takeover keys in config schema 13 | Unnecessary schema bump before 1.0; separate versioned files keep schema 12 stable and let the autostart dispatcher check takeover without parsing the full config |
| Vendored build vs network build in source package | Debian policy and reproducibility require offline build; vendoring is the only self-contained option under the pinned Rust toolchain |

## 4. Consequences

- The release pipeline gains a Debian source/binary build and an owner signing step; no secret
  enters the repository.
- `apt install gorca` installs a libc-agnostic static daemon plus an optional glibc braille
  sidecar; users on older glibc systems still get the daemon and speech.
- Installing the package alone changes nothing about the GNOME reader; takeover is one
  per-user command, and uninstall restores Orca automatically on deb systems.
- The auth path diverges between deb (dpkg-divert + dispatcher) and portable (per-user mask);
  tests cover both state tables.
- Release pages and the repository must carry the OpenPGP fingerprint and source line; key
  loss requires rotation through a new keyring package.
- `LICENSE-EXCEPTION` legal review becomes a hard RC prerequisite.
- No Flatpak/Snap/aarch64 in 0.9; portable tarball covers other x86_64 distros best effort.

## 5. Metrics to validate

| Metric | Target | How measured |
|---|---|---|
| Install → first speech (fresh Debian 13 GNOME VM, switch enabled, speech-dispatcher installed) | ≤ 10 s p95, no manual step | scripted fresh VM/container with PipeWire/speech-dispatcher loopback or log timestamps; conditions recorded |
| Switch takeover cycles | 20 on/off cycles in a private headless session: 0 double speech, 0 orphan processes, 0 reader fights | P-15 harness with fake gnome-session + real private user units/dispatcher |
| Uninstall restores Orca | original `orca-autostart.desktop` byte-identical after remove/purge; login starts Orca | chroot/piuparts + private headless session |
| `apt` repository | signed InRelease verified; wrong-key update fails; upgrade `~rc.1` → stable succeeds; piuparts clean; lintian clean (documented overrides) | clean Debian 13 container/chroot |
| Reproducibility | two clean builds produce byte-identical `.deb`s; `.buildinfo` published | CI `debian-binary` job two runs |
| Package size / startup | unpacked deb binary ~46 MB; daemon `--version` < 10 ms unpacked | measured at build; recorded in `docs/release/apt-repo.md` |
| Tutorial | completes in en and ru; resumable after kill mid-step; Escape skips with one notice | private-session transcripts |
| Orca import | read-only; no Orca file mtime/content change; imported/skipped summary spoken; malformed file fails closed | fixture tests in private session |
| Soak | 72 h: 0 core restarts, RSS slope < 1 MB/h (600 MB guard), no key→speech gate drift > 1 ms | `tests/harness/soak/**`, H5 procedure, conditions recorded |
| Audits | licence and security audit reports with no open blocking finding; LEGAL review recorded | `docs/reports/` |

## 6. Open questions for owner

1. **Signing keys:** approve generation/custody of the OpenPGP archive key and (ADR-0020)
   minisign plugin/weights keys outside the repo/CI, owner-local signing in 0.9, and the public
   identity/UID; or require CI-held encrypted subkeys now?
2. **Repository host/URL:** GitHub Pages `apt-repo` branch at `https://ravino.github.io/gorca/apt`
   (recommended, no server) or an owner-controlled S3/R2/server/custom domain? Confirm the base
   URL and the `signed-by` instructions printed in docs.
3. **Takeover mechanism:** accept dpkg-divert replacement of Orca's autostart entry (recommended;
   automatic Orca restore on uninstall) after P-15 verifies it; or keep per-user mask with an
   explicit `gorca takeover disable` before uninstall?
4. **Legal:** commission/complete the review of `LICENSE-EXCEPTION` before the RC is given to
   testers; confirm first-party plugins/Shell extension licence headers (`gorca.system-scopes`,
   `gorca.telegram-web`, `contrib/gnome-shell-extension`); approve the licence audit scope.
5. **Study cohort:** confirm 3–10 testers, recruitment channel, consent/ethics basis, data
   storage/retention and whether a pilot run precedes 1.0a; approve the finalized protocol
   (draft `docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`).
6. **Weights pack in 0.9:** the 0.8 gates did not qualify the bundled pack and 0.8.1's candidate
   is local-only; keep **no** weights pack in the 0.9 packages unless the LC-G7 gate is rerun and
   passed (sign per ADR-0020), or ship a qualified pack as an optional signed package?
7. **Channel policy:** should release candidates be published to the `preview` apt component for
   testers, or only as GitHub prerelease assets with signing? Same question for beta tags.
8. **Distro scope confirmation:** Debian 13 gated; Ubuntu 26.04 LTS and Arch best effort;
   Flatpak/Snap/aarch64 explicitly out of 0.9 — confirm no additional target is required.

## 7. Evidence index

- `<repo>/local-project-instructions.md`; `docs/status.md` (0.8.1 state, "no apt package yet", switch/Orca
  policy); `docs/plan/phase-3.md` M17/M20 and §9 Q1–Q6; `docs/adr/0039` §5.3/§6/§8;
  `docs/adr/0026` §2.7; `docs/adr/0031` §2.2–§2.3, §2.11.4; `docs/adr/0013` §2.6/§2.9.
- `docs/release/process.md`; `docs/release/portable.md` (measured sizes and glibc floor);
  `docs/release/gitlab-ci.md`; `docs/release/pre-publish.md`; `tools/release/build-portable.sh`;
  `tools/release/build-bundle.sh`; `tools/release/ci-env.sh`; `tools/install-dev.sh`;
  `contrib/systemd/*`; `contrib/gnome-shell-extension/gorca-helper@gorca/*`;
  `tools/gorca-toggle.sh`; `tools/gorca-fallback.sh`.
- Verified in code: `crates/gorca-daemon/src/cli.rs` default paths; `crates/gorca-daemon/src/
  wire.rs` helper resolution; `crates/gorca-plugin-host`/`gorca-daemon` pin handling; `plugins/
  pins.txt`; `packaging/udev/70-gorca-cpu-dma-latency.rules`; `Cargo.toml` licence/profile;
  `LICENSE*`, `THIRD-PARTY.md`, `about.toml`; `.github/workflows/ci.yml`.
- `docs/platform/org.a11y.Bus-and-Status.md` (GNOME switch/autostart mechanism);
  `docs/reports/2026-10-12-linux-platform-foundation.md` §0; `docs/reports/
  2026-12-24-rust-engineer-0.9c-study-protocol.md`; `docs/reports/licence-provenance.md`.
- No implementation code written; no command run against the live session; nothing committed.
## 8. As-built notes (0.9.0 release candidate, accepted 2026-12-24)

Status: **Accepted r2 for the 0.9.0 release candidate**, with the following as-built state. This
is not a GA acceptance: the 72-hour soak and security/licence audit (0.9d4) are backlog items by
the owner decision of 2026-12-24 and are excluded from 0.9e acceptance; no claim is made for
those gates.

- **0.9d0 quick fixes:** weights `verify` prints the actual pack format (`gorca.weights.v1` or
  `gorca.weights.v2`) in text and `--json` (`crates/gorca-daemon/src/weights.rs`); advisory
  plugin-hints runtime with provenance, hedging and retraction landed; explicit `map.source`
  selector landed (`crates/gorca-core/src/map/{source,commands}.rs`), with no default bindings.
- **0.9d1 Debian packages and apt repository:** `debian/` builds `gorca`, `gorca-braille-helper`,
  `gorca-settings`, `gorca-doc` and (when a public key is supplied) `gorca-archive-keyring`;
  the source package is offline/vendored; two clean `.deb` builds were byte-identical locally
  and `verify-debs.sh` passed; apt staging was verified with a throwaway key, while wrong-key
  and unsigned copies failed closed (`docs/release/debian.md`, `docs/release/apt-repo.md`). CI
  has tag-gated `debian-source`, `debian-binary`, `lint` and `apt-repo` jobs prepared. **Not
  yet run locally:** lintian and piuparts (CI `lint` is prepared; `debian/piuparts.conf` is ready
  for a clean-chroot run). **Owner step pending:** the real offline OpenPGP key ceremony,
  signing of the staging tree and publication of the `apt-repo` branch; the recommended base URL
  and fingerprint must be confirmed before clients rely on them.
- **0.9d2 GNOME switch takeover and Orca import:** P-15 passed in a private headless session for
  the Orca 48.1 autostart entry, `AutostartCondition` live toggle, XDG mask precedence, systemd
  257 behaviour and `dpkg-divert` byte-identical restore; the Orca settings format is JSON (not
  GKeyFile as first drafted) and the importer reads the verified JSON read-only under a 1 MiB
  cap (`docs/reports/2026-12-24-linux-platform-engineer-p15-takeover.md`). The package ships
  the diverted autostart entry and dispatcher; uninstall restores Orca byte-identically.
  GNOME Shell 49 compatibility remains unverified; `metadata.json` stays `["48"]`.
- **0.9d3 first-run tutorial and docs:** the persisted `onboarding.toml` state module (states,
  atomic/corrupt-safe parsing, `last_version`, `imported_from`/`imported_at`) is in the tree;
  user-facing guide, command reference, install and configuration docs are updated in this
  docs sync. The interactive chooser runtime is implemented and gated: `gorca tutorial`,
  `gorca onboarding start|reset|status`, `gorca help [topic]`, `gorca doctor`, the
  `onboarding.start|reset|status` commands, the startup trigger matrix (fresh install,
  existing-profile "what's new", `GORCA_ONBOARDING=0`, private-session quiet unless
  `GORCA_ONBOARDING=1`, safe mode silent), localized Orca import summary in the Speech step and
  the five-action practice with Escape skip and resume are listed by `gorca --help`. The
  `gorca(1)` man page is generated at package build time from `gorca --help` by
  `debian/gen-manpage.py` (no static `docs/man` file; packaging expects
  `debian/build/man/gorca.1`).
- **0.9d4 (backlog, not in 0.9.0 RC):** owner decision of 2026-12-24 moved the 72-hour H5 soak
  and the security/licence audit (including the legal review of `LICENSE-EXCEPTION`) to the
  backlog. The CI lint/audit jobs are prepared where applicable; no soak or audit result is
  claimed for 0.9.0. `LICENSE-EXCEPTION` is still marked DRAFT; distribution to external
  testers remains subject to that legal review and the owner's written decision.
- **0.9d5 study:** the protocol/cohort plan is finalised at `docs/plan/study-protocol.md` for
  owner approval and freezing; no participant data is collected in 0.9.0.
- **0.9e acceptance adjustment:** RC acceptance covers the 0.9a–0.9d3/0.9d5 work and the RC
  evidence gates; 0.9d4 (soak/audits) is excluded and tracked in the backlog
  (`docs/plan/checklists/0.9.0.md`). 0.8.1 remains the latest public release until the 0.9.0 RC
  tag is cut.
