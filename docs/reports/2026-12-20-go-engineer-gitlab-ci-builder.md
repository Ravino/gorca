# 2026-12-20 — GitLab CI builder and release bundle tooling (go-engineer)

Scope: prepare a GitLab CI pipeline and shared release tooling for publishing a complete
Linux x86_64 binary bundle (daemon, WASM extensions, first-party plugin packages with verified
pins, settings app, cue sounds, units, Shell helper extension, udev rule, docs and licences).
Nothing was committed, pushed, tagged or configured (no remotes, no tokens, no registry
credentials). No live session, bus, unit or installed file was touched. All build and
verification writes outside the working tree were in `/tmp` and cleaned up at the end.

Concurrent changes from other agents were present in the working tree during verification
(`tools/install-dev.sh` plugin install/verify support with `--plugin-src`, `--addons-dir`,
`--verify` plugin checks; `tools/build-plugins.sh` target-dir fix; `Makefile`; docs and Rust
changes). This report covers the files below; the build used the current working tree, so
`MANIFEST.txt` records `commit_dirty=yes`.

## Files added or changed

| File | Change |
|---|---|
| `.gitlab-ci.yml` | New four-stage pipeline (`check` → `build` → `package` → `release`), runner tag `linux`, cargo/target caching, explicit `needs`, artifacts and expiries, manual tag-only release, no secrets. |
| `tools/release/ci-env.sh` | New sourced runner check: project `.toolchain/` or runner rustup, Rust ≥ 1.99, rustfmt/clippy, wasm32-wasip2 target, clang/lld, pkg-config/libzstd, dbus-daemon, coreutils; unsets desktop/bus variables in CI. |
| `tools/release/build-bundle.sh` | New shared build + package script (full, `--build-only`, `--no-build`, prebuilt overrides, `--target-dir`, `--jobs`, `--out`, `--version`); builds plugins before the daemon, verifies pins/digests, stages and audits the bundle, runs `install.sh --dry-run`, produces deterministic-metadata tarball, `.sha256`, `bundle.env`, `MANIFEST.txt`, `SHA256SUMS`. |
| `tools/release/pre-publish-audit.sh` | New read-only tree/history/bundle leak audit with PASS/FAIL/WARN sections, allowlists for documented historical notes and redaction test fixtures, `--bundle`, `--no-history`, `--no-gates`, `--strict`, `--quiet`. |
| `docs/release/gitlab-ci.md` | Pipeline, runner requirements, caching, bundle/plugin layout, local commands, tagging/releasing, manual steps and cleanup checkpoints. |
| `docs/release/pre-publish.md` | History/branch cleanup instructions, leak checklist, export workflow, licence/provenance checks, pre-push checkpoints. |
| `env.sh` | Selects the project-local `.toolchain/` only when its subdirectories exist; otherwise preserves the runner's rustup/cargo/Go environment so `make check` and `tools/check-deps.sh` work on a CI runner without `.toolchain`. Local behaviour is unchanged. |
| `.gitignore` | Added `gorca.err`, `/dist/`, `/build-out/`, `.ci-cache/`, `.envrc`, `/.config/deepseek/` (local launcher/secret files mirroring `.git/info/exclude`). `bench/`, `refs/`, `research/` were already ignored. |

## Pipeline design

- `check`: `fmt`; `clippy`; `gates` (`xtask deps`, `strings`, `legacy`); `test` (`cargo test
  --workspace --locked`, then `git diff --exit-code -- plugins/pins.txt`); `hygiene:audit`
  (automatic on tags, manual on branches, `--quiet --no-gates`).
- `build` (needs all four check jobs): `tools/release/build-bundle.sh --build-only build-out`;
  uploads `build-out/` (binary, extensions, plugins/dist, plugins/pins.txt) for 7 days.
- `package` (needs build artifacts): `build-bundle.sh --no-build` into `dist/`; tag pipelines
  pass `${CI_COMMIT_TAG#v}`; uploads `dist/` for 30 days plus dotenv `dist/release.env`
  (`GORCA_VERSION`, `GORCA_BUNDLE`, `GORCA_BUNDLE_SHA256`, `PACKAGE_JOB_ID`).
- `release` (manual, tag pipelines only, `interruptible: false`): checksum verify, pre-publish
  audit, GitLab `release:` with asset links to the package job artifacts. No stored credentials.
- Cache: key `Cargo.lock` + `rust-toolchain.toml`, paths `.ci-cache/cargo/{registry,git}`,
  `.ci-cache/target/`, and `.toolchain/cargo/{registry,git}` for shell runners with a local
  toolchain. Runner requirements and Debian packages are documented in `docs/release/gitlab-ci.md`.

## Bundle contents and plugin pin verification

Tarball root `gorca-<version>-linux-x86_64/`:

- `install.sh` (wrapper passing `--bin`, `--ext-src`, `--plugin-src` and user options to
  `tools/install-dev.sh --system`),
- `bin/gorca`, `lib/gorca/extensions/{ext-gnome-shell,ext-vte}` (manifests, components, catalogs),
- `plugins/dist/gorca.telegram-web/{manifest.toml,plugin.wasm,i18n/{en,ru}.msg}` and
  `plugins/pins.txt` (v2 format),
- `apps/gorca-settings/` (launcher, Python package, catalogs, Control1 XML, desktop entry,
  icon; no tests or `__pycache__`),
- `tools/{install-dev.sh,gorca-toggle.sh,gorca-fallback.sh}`,
  `contrib/systemd/{gorca,gorca-identity,gorca-fallback}.service`,
  `contrib/gnome-shell-extension/gorca-helper@gorca/`,
- `packaging/udev/70-gorca-cpu-dma-latency.rules` + README, `packaging/sounds/default/` (71
  `.wav` + README),
- READMEs, CHANGELOG, CONTRIBUTING, THIRD-PARTY, four licence files, `docs/user-guide/*.md`,
  `docs/platform/*.md`, `docs/config-reference.md`,
- `MANIFEST.txt` and `SHA256SUMS`; beside the tarball `*.tar.gz.sha256` and `bundle.env`.

Plugin rules enforced by `build-bundle.sh`:

1. Allowed sources are tracked `plugins/<dir>/manifest.toml` files; any other directory
   under `plugins/` (except `dist`) fails, and private/local-only names (`local.*` or the
   private add-on fragment) are refused before and after the build.
2. `tools/build-plugins.sh` builds only the allow-list. The build fails if `plugins/pins.txt`
   changes, or if `plugins/dist` has extra packages.
3. Pins must be `# gorca-pins v2` with one 64-hex SHA-256 per tracked plugin; each package
   digest is recomputed with the `gorca-plugin-host` `pkg_digest` example and compared.
4. The staged bundle is re-verified (ids exactly match, manifest id equals directory, non-empty
   `plugin.wasm`, no symlinks), then passed through `pre-publish-audit.sh --bundle` and
   `install.sh --dry-run` (which also runs the installer's plugin digest and binary-pin
   checks). The tarball is extracted and `SHA256SUMS` re-verified.

Build order: plugins → pins verification → WASM extensions → release daemon
(`CARGO_PROFILE_RELEASE_DEBUG=0`, `CARGO_INCREMENTAL=0`, `--locked`). Version resolution:
`--version` → `GORCA_VERSION` → exact release tag at HEAD → Cargo workspace version (if not
`0.0.0`) → `git describe` release tags → `0.0.0-dev+g<short>[.dirty]`.

## Local verification

| Check | Command / result |
|---|---|
| Shell syntax | `bash -n tools/release/{ci-env,build-bundle,pre-publish-audit}.sh` — ok |
| CI YAML | parsed with Python PyYAML; jobs `fmt`, `clippy`, `gates`, `test`, `hygiene:audit`, `build`, `package`, `release` with expected stages/needs |
| CI env check | `. tools/release/ci-env.sh` — rc 0; rustc/cargo 1.99.1, clippy 0.1.99, rustfmt 1.10.0, clang/lld 19.1.7, libzstd 1.5.7 |
| Plugin build determinism | `tools/build-plugins.sh telegram-web` with temp `CARGO_TARGET_DIR` — rc 0; `plugins/pins.txt` unchanged; package 4 files, 98,978 B, digest `0597fc37…4de3` |
| Full release build + package | `tools/release/build-bundle.sh --out /tmp/gorca-bundle-test --target-dir /tmp/gorca-bundle-target --jobs 8 --version 0.1.0-test` — rc 0; daemon `Finished release` 3m21s; binary 45,521,496 B, sha256 `8240c3e4…1571`; ext-gnome-shell 145,633 B `eba3aeb…2b2b`, ext-vte 623,239 B `86fdf9d…3f6a`; 71 sounds; bundle audit PASS 9/9; tar size 16,523,823 B, sha256 `92a1175c…12a0` after permission fix |
| Extracted bundle | `sha256sum -c` and `sha256sum -c SHA256SUMS` OK; `bin/gorca --version` → `gorca 761208a3`; 155 files, 46 MB unpacked; modes stored 0644/0755 (tar extraction applies the caller umask) |
| Installer scratch install | extracted bundle `install.sh` dry-run rc 0 (plugin install line present); real scratch install rc 0 (122 files), `--verify` rc 0 with **25 checks** including first-party plugin digest/permissions/binary pin; `--uninstall` rc 0; only scratch dirs used |
| Version fallback | `--no-build` without `--version` produced `gorca-0.0.0-dev+g761208a3.dirty-linux-x86_64.tar.gz` (rc 0) |
| CI build-only flow | `build-bundle.sh --build-only /tmp/gorca-build-out --target-dir /tmp/gorca-bundle-target --jobs 8` — rc 0 (2m33s with concurrent source changes); layout `gorca`, `extensions/`, `plugins/dist/`, `plugins/pins.txt`; packaging from `build-out` rc 0 |
| Cleanup | Removed `/tmp` target (4.8 GB), bundle/extract/install test dirs (~0.15 GB), logs; no repo artifacts left outside ignored `target/`/`plugins/dist/` |

Not run by me: full `cargo clippy --workspace --all-targets`, `cargo test --workspace`, `cargo
fmt --check` (other agents were changing Rust sources concurrently; the pipeline runs those
jobs, and `cargo xtask deps` passed during the audit). No real GitLab runner was used; the
pipeline was validated by running its equivalent scripts locally.

## Pre-publish audit (full run, ~60 s, read-only)

Result: **FAIL** — 11 failing checks, 5 warning checks, 10 passing checks. Findings are
expected on the private working repository; `tools/release/public-export.sh` is the intended
remediation for history and the checklist in `docs/release/pre-publish.md` covers the rest.
No history was rewritten, no files deleted, nothing pushed.

Failures:

- **Tracked agent/private paths (359):** 358 files under the agent tooling directory plus the
  root orchestration instructions file (`CLAUDE.md`).
- **Unignored local-only files that `git add .` would stage (6):** untracked agent
  hooks/skills/orchestrator file plus one new untracked agent-memory note.
- **Personal login, host paths or old e-mail outside allowlisted history notes (226 files):**
  203 under `docs/reports/`, 7 under `tests/fixtures/`, 7 in `extensions/ext-vte` fixtures and
  tests, 6 under `tests/web/`, plus `tests/term/m16_scenarios.py`, `tests/settings/README.md`
  and `tools/private-session.md` (old scratch paths, login strings and a host path).
- **Private local-only add-on references (3 files):** one tracked agent-memory file and two
  platform reports containing the private add-on name/path.
- **History private paths (363 unique paths):** agent tooling, root instructions, `.toolchain`
  and `gorca.err` present in past commits; dropped by `public-export.sh`.
- **Author/committer identity:** 1 non-public identity string; 622 commits use the old
  personal e-mail address (mailmap rewrite in `public-export.sh`).
- **Old e-mail in history content (7 commits); host paths/scratch dirs in history content
  (356 commits); token/key shapes in history content (5 commits, test fixtures/redaction
  examples); private add-on references in history content (1 commit).**
- Passing: no key/credential filenames tracked; no secret/key shapes in the tip tree (after
  allowlisting the redaction-test source and fixtures); licence/readme/changelog files present;
  license exception draft (WARN); symbol-table/generator/cue provenance; `public-export.sh`
  checks; `xtask` rule sources; `cargo xtask deps` PASS; no AI attribution in commit messages;
  no personal paths in commit messages; `.gitignore` coverage PASS (after adding `gorca.err`
  and local build outputs); no remotes configured.

Warnings: 6 files with password-like literals (redaction fixtures/bench expected); 37 tracked
files with text references to the agent directory (including historical reports and
bake-off specs; exported tree currently keeps them unless reworded); `LICENSE-EXCEPTION`
still marked draft (legal review); 187 branches including 142 scratch/worktree branches; 8
legacy non-release tags.

## Open items for the owner

1. Run `tools/release/public-export.sh` on a fresh clone, review the filtered history, delete
   scratch/worktree branches and legacy tags **in the clone only**, run
   `pre-publish-audit.sh --repo <clone>`, then push when ready (no remote/tag/push was done).
2. Scrub or decide on the 226 personal-path/login hits outside `docs/reports/`, the two
   platform reports with private add-on references, the agent-directory text references, and
   the root orchestration file; never commit agent tooling or private local add-ons.
3. Legal review of `LICENSE-EXCEPTION`; confirm symbol-table provenance statement in
   `THIRD-PARTY.md` is acceptable for the public repository.
4. Provision the `linux` GitLab runner with bash shell, Rust 1.99 + rustfmt/clippy +
   wasm32-wasip2, clang/lld, pkg-config/libzstd-dev, dbus-daemon, git/tar/gzip/coreutils and
   enough disk for the cargo cache; register the project/remote in GitLab (owner action).
5. Create the first release tag after cleanup; review `package` artifacts, then start the
   manual `release` job. Release asset links point at `package` job artifacts (30-day
   expiry); add a permanent Generic Package Registry upload and optional signing later.
6. Install the resulting bundle on the live machine when convenient (`./install.sh --system`
   or `tools/install-dev.sh --system --verify`); the installer never starts/stops gorca or
   Orca and was not run against live destinations here.
