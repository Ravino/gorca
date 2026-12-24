# Release process

Status: current process as of 2026-12-20. Companion documents: [`pre-publish.md`](pre-publish.md)
(hygiene checklist), [`gitlab-ci.md`](gitlab-ci.md) (GitLab runner and bundle details), and the
scripts under `tools/release/`. Nothing in this repository pushes, tags or rewrites a remote;
every publication step below is an explicit owner action.

## 1. Release model: blocks, versions and tags

Work is organised in blocks (milestones and reviews in `docs/plan/` and `docs/status.md`). Each
finished and accepted block gets a release; a release is never cut from an unfinished block.

The version ladder is `0.1 alpha → 0.2 → … → 1.0`. Before 1.0, minor bumps may break interfaces
and configuration formats; backward compatibility is not promised.

Tag names are annotated Git tags:

| Release kind | Tag form | Example |
|---|---|---|
| First alpha of a block | `v<major>.<minor>.0-alpha.1` | `v0.1.0-alpha.1` |
| Next alpha in the same block | `v<major>.<minor>.0-alpha.<n>` | `v0.1.0-alpha.2` |
| Beta / release candidate | `v<major>.<minor>.0-beta.<n>` / `v<major>.<minor>.0-rc.<n>` | `v0.1.0-rc.1` |
| Stable block release | `v<major>.<minor>.0` | `v0.1.0` |

Alpha, beta and rc tags are published as GitHub prereleases. Only stable tags are marked as
latest.

The workspace version in `Cargo.toml` (`[workspace.package] version`) tracks the release version
and starts at `0.1.0`; bump it (and all workspace packages in `Cargo.lock`) in the final
`chore(release): <version>` commit of a release series. The bundle version is resolved by
`tools/release/build-bundle.sh` in this order: `--version`; `GORCA_VERSION`; an exact release tag
at `HEAD`; the Cargo workspace version when it is not `0.0.0`; `git describe`; otherwise
`0.0.0-dev+g<sha>`. CI tag jobs pass the tag without the leading `v`
(`${GITHUB_REF_NAME#v}` on GitHub, `${CI_COMMIT_TAG#v}` on GitLab).

Tags are annotated, authored as the public identity `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`,
with a message naming the block and the main user-visible changes. No AI attribution appears in
commits, tags or files.

## 2. Public repository and history model

The local development checkout is private: it keeps `.claude/`, `CLAUDE.md`, agent memory,
internal branches, `bench/`, `refs/`, `research/`, a local `.toolchain/`, local configuration
and private add-on build output. None of that is ever pushed.

The public repository is `https://github.com/Ravino/gorca` (GitHub `main`). Its published
history is kept as-is: **never force-push, never rewrite public `main`, and never reuse or move
a published tag.** A release is published as a clean series of atomic, logical commits on top of
public `main`, grouped by component (workspace/build, crates, extensions, plugins, apps, tools and
CI, tests, docs) and ending with a `chore(release): <version>` commit that sets the workspace
version and release notes (`v0.1.0` was published this way). This preserves existing public history, needs no force-push, works with a normal pull
request, and keeps internal development history out of the public repository.

`tools/release/public-export.sh` builds a complete filtered history from a fresh clone of the
local repository (drops agent tooling, rewrites identity, scrubs paths). Use it only when the
owner explicitly decides to replace the public history from scratch; that path requires a
force-push and is not the default.

### Building the release candidate

Always work in a scratch clone outside the development checkout; the development checkout and
its history are only read.

1. Create a scratch clone containing public `main` only (`--no-tags`, no remote pointing back).
   No local branches or tags from the development checkout are imported.
2. Replace its tree with the tree of the accepted local commit (`git archive <local-sha>`),
   excluding agent tooling, `CLAUDE.md`, `.toolchain`, `.envrc`, `.config`, `gorca.err`,
   `bench/`, `refs/`, `research/`, `plugins/dist/` and private add-ons. Only tracked files are
   archived; ignored build output cannot leak.
3. Sanitize the tree:
   - replace host checkout paths with `<repo>`, the personal home path with `/home/user`,
     session scratch directories with `/tmp`/`<scratch>`, and personal login/app-id strings
     with neutral test values; keep fixture replacements the same length where hard-coded caret
     offsets depend on them (`user.tester.name@debian` for the terminal prompt fixtures);
   - update fixture and golden data consistently (for example a recorded Firefox error-path
     fixture and its golden spoken path tokens);
   - reword private local add-on mentions; never name or hash a private add-on package;
   - replace old address/login metadata only with the public identity; keep the historical
     decision log and the release-tool scripts' intentional allowlisted text as reviewed;
   - remap local-history commit hashes in tracked gate reports (`xtask/fixtures/cutover/*.md`,
     `rev:` fields) to the equivalent public-history commits with the same date and subject.
     Local history was rewritten for the public repository, so local hashes do not exist
     there and `cargo xtask legacy` (rule 12) would reject every cut-over report.
4. Add or refresh release-facing files: `.github/workflows/ci.yml`, `debian/` (if packaging
   changed), `docs/release/process.md`, `docs/release/debian.md`, `docs/release/apt-repo.md`,
   CHANGELOG release section, and any licence/provenance updates.
5. Commit the candidate as a clean series of logical commits on top of public `main`, grouped by
   component (workspace/build, each crate, extensions, plugins, tools/CI/release, tests, docs),
   each authored and committed as `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`. Finish with
   `chore(release): <version>`, which sets the workspace version in `Cargo.toml`/`Cargo.lock`,
   the `CHANGELOG.md` heading and the release/status docs. Create the annotated tag `v<version>`
   on the final merged `main` commit.

### Pre-push verification of the candidate

Run all of these in the scratch clone before asking for approval; keep the output with the
release record:

- `tools/release/pre-publish-audit.sh --repo . --no-gates` — full history and tip tree; must
  report PASS (reviewed warnings only: draft `LICENSE-EXCEPTION`, redaction fixtures, historical
  agent-role references in reports and similar text).
- `git fsck --full --strict` (no dangling or corrupt objects; the scratch clone starts clean).
- `bash -n` on every `*.sh` script changed or added, and a YAML parse of `.github/workflows/*.yml`
  and `.gitlab-ci.yml`.
- Confirm `LICENSE`, `LICENSE-APACHE`, `LICENSE-EXCEPTION`, `LICENSE-MIT`, `THIRD-PARTY.md`,
  `CONTRIBUTING.md`, `README.md`, `README.ru.md` and `CHANGELOG.md` are present and non-empty.
- Grep for `.claude/`, private add-on names, personal login/host paths, old address, token/key
  shapes and AI attribution; all must be absent outside the explicitly reviewed allowlist.
- Optional but recommended before the first tag of a block: run the packaging check
  (`tools/release/build-bundle.sh --build-only` + `--no-build` in a scratch output directory)
  and the installer dry-run from `docs/release/gitlab-ci.md` §Running locally, using a scratch
  `HOME`/prefix so the live session is never touched.
- Confirm the candidate diff against public `main` deletes `bench/` and `research/` if they are
  still tracked there and adds only the expected tree, CI files and release documents.

`LICENSE-EXCEPTION` is still marked draft; legal review is an owner prerequisite before a
stable (`v0.1.0`) release. It does not block a prerelease alpha explicitly labelled as such.

## 3. CHANGELOG and release notes

`CHANGELOG.md` follows Keep a Changelog. For a release:

1. Move the contents of `## [Unreleased]` under a new heading
   `## [<version>] - <YYYY-MM-DD>` (the version without the leading `v`), and leave an empty
   `## [Unreleased]` at the top.
2. Summarise user-visible changes and fixes; include measured conditions for performance
   claims; never delete or overwrite a failing measurement — label the conditions and rerun.
3. Add or update link definitions at the bottom:
   `[<version>]: https://github.com/Ravino/gorca/releases/tag/v<version>`.
4. Release notes on GitHub come from the release section (the workflow uses
   `gh release create --generate-notes`; paste or refine from the CHANGELOG section) and include
   the tarball name and its SHA-256.

## 4. CI/CD

### GitHub Actions (`.github/workflows/ci.yml`)

- Triggered on pull requests, pushes to `main`, and `v*` tags. Top-level permission is
  `contents: read`; only the release job adds `contents: write` to attach assets, using the
  automatic `GITHUB_TOKEN`. No repository secrets are configured or required by default;
  optional apt signing secrets are described below.
- Reusable composite setup (`.github/actions/setup/action.yml`): installs
  `build-essential clang lld musl-tools upx-ucl meson ninja-build bison curl git dbus tar gzip
  coreutils ca-certificates` plus the runtime `libbrlapi0.8`/`liblouis20`/`liblouis-data`
  packages, Rust `1.99.1` (pinned to the MSRV toolchain used for the accepted gates) with
  `rustfmt`, `clippy`, `rust-src`, and the `wasm32-wasip2` + `x86_64-unknown-linux-musl`
  targets, Cargo registry/git caching, and an optional cached Debian 13 liblouis 3.33.0 test
  prefix (SHA-256 checked). Every job still sources `tools/release/ci-env.sh`.
- Parallel push/PR/main checks (`ubuntu-latest`), all preserved as required gates:
  - `lint`: `cargo fmt --all --check`, the `xtask` rules (`deps`, `strings`, `legacy`), and the
    tree hygiene audit (`--no-history --no-gates`; the full-history audit is the local
    pre-push gate because public history is never rewritten).
  - `clippy`: `cargo clippy --workspace --all-targets --locked -- -D warnings`.
  - `build`: `cargo test --workspace --locked --no-run` once, saving the test target cache.
  - `tests`: matrix of four package shards (`core`, `daemon`, `testkit`, `rest`) ×
    `GORCA_CPU_DISABLE` normal/`all` (8 jobs) running `cargo test --locked` and the
    `plugins/pins.txt` drift check. `GORCA_CI_SKIP_SLOW=1` makes only timing-sensitive CI
    cases print a visible `SKIP:` line or scale functional waits; local runs stay strict.
  - `cpu-matrix`: the independent five-profile `gorca-cpu` matrix (`native`, `all`, `avx2`,
    `avx2,fma`, `avx2,fma,sse4.1`). Manual SDE/qemu jobs stay opt-in via `workflow_dispatch`.
  Branches/PRs cancel superseded runs; `v*` tags never cancel. Docs-only pushes/PRs are ignored
  via `paths-ignore`, but tag pushes always run the full pipeline. Every job has an explicit
  timeout; timing and trade-offs are recorded in [`ci-optimization.md`](ci-optimization.md).
- Tagged packaging jobs (only on `v*` tags, Debian 13 container where the host-glibc helper
  must link glibc 2.39): `debian-source` builds the vendored `.dsc`/orig/debian tarballs with
  `tools/release/build-source-package.sh` (workspace trusted via `safe.directory`; robust
  `SOURCE_DATE_EPOCH` falls back tag date → commit date → changelog date → `0`); `debian-binary`
  unpacks the source package and runs `tools/release/build-debs.sh --twice` plus
  `tools/release/verify-debs.sh` (two-build SHA-256 gate, `.buildinfo`, logs); `lintian` runs
  lintian `--fail-on error --show-overrides` and uploads the log (`debian/piuparts.conf` is
  prepared for the owner's clean-chroot piuparts run); `apt-repo` assembles `pool/`, unsigned
  `dists/trixie` metadata and `gorca-apt-<version>.tar.gz` with
  `tools/release/build-apt-repo.sh`. Details, package list and owner signing are in
  [`debian.md`](debian.md) and [`apt-repo.md`](apt-repo.md).
- `bundle` job (only on `v*` tags, in parallel with Debian packaging): builds and packages with
  `tools/release/build-bundle.sh` (portable static-musl + UPX binary by default; see
  [`portable.md`](portable.md)) and uploads `dist/*.tar.gz`, `dist/*.tar.gz.sha256` and
  `dist/bundle.env` as the `gorca-bundle-<tag>` artifact (90 days).
- `release` job (only on `v*` tags, after all checks, `bundle`, `debian-source`,
  `debian-binary`, `lintian` and `apt-repo`): downloads the bundle and Debian artifacts,
  uploads the combined `gorca-<tag>-linux-x86_64` artifact, and creates a GitHub Release for
  the tag. Tags containing `-alpha`, `-beta` or `-rc` are created with `--prerelease`. The
  release attaches the `.deb`s, source package, `.buildinfo`, `SHA256SUMS`,
  `THIRD-PARTY-LICENSES.html` and the unsigned apt staging tarball as assets. If a release
  already exists (for example a manually verified one), its assets are left untouched. An
  optional signing step runs only when the owner configures the `GORCA_APT_GPG_KEY` (and
  optional passphrase/key-id) repository secrets; by default no key material is present in CI
  and the owner signs locally before pushing the `apt-repo` branch.
- Pushing a workflow file or a tag may require the owner's GitHub token to carry the `workflow`
  scope; re-authenticate with `gh auth refresh -s workflow` if push is refused.

### GitLab CI (`.gitlab-ci.yml`)

- Stages: `check` (`fmt`, `clippy`, `gates`, parallel test shards `test:core`,
  `test:daemon`, `test:testkit`, `test:rest`, tag/manual `hygiene:audit`), `build`
  (`build-bundle.sh --build-only`), `package` (`build-bundle.sh --no-build`, tarball and
  checksums; manual tag-only `debian:packages`), `release` (manual, tag pipelines only:
  checksum verification, audit, GitLab Release with asset links). Superseded branch pipelines
  auto-cancel; tag jobs stay non-interruptible. No credentials, registry tokens or remotes are
  stored.
- Runner label `linux`, bash shell or Docker executor, x86_64 Debian 13-like: Rust 1.99+ with
  `rustfmt`, `clippy`, `wasm32-wasip2` and `x86_64-unknown-linux-musl`; `clang`, `lld`;
  `musl-tools`, `upx-ucl`, `meson`, `ninja-build`, `bison`, `curl`; `dbus-daemon`; `git`,
  `tar`, `gzip`, `coreutils`. Tests run only
  private buses; no desktop session is needed. Install line and cache layout are in
  [`gitlab-ci.md`](gitlab-ci.md). `gorca-diag` uses vendored static zstd and the portable
  binary links static libxkbcommon from pinned upstream source, so `pkg-config`/`libzstd-dev`
  and a runtime `libxkbcommon0` are not required.

## 5. Publishing checklist (owner actions)

1. [ ] Block accepted: local gates pass, docs/CHANGELOG updated, `docs/status.md` and roadmap
   reflect the released block; no private or personal material to publish.
2. [ ] Choose the version and tag; update `CHANGELOG.md` and release notes.
3. [ ] Prepare the scratch candidate per §2; commit with the public identity and create the
   annotated local tag; run the §2 verification list to PASS.
4. [ ] Owner approves the exact push commands and the candidate commit/tag.
5. [ ] Push the candidate branch (no `--force`):
   `git push origin HEAD:refs/heads/release/v<version>` and open a pull request against `main`
   (review the diff; it is a clean series of logical commits on top of public `main` ending with
   `chore(release): <version>`). Do not push the tag yet if the merge may rewrite the commits.
6. [ ] Merge the pull request (prefer a rebase merge to keep linear history). Fetch `main` and
   point the annotated tag at the merged release commit (`git tag -f -a v<version> -m "…"
   <merged-main-commit>` if the merge created new commits), then push the tag:
   `git push origin refs/tags/v<version>`. If the owner fast-forwards `main` to the candidate
   commit, push `main` without force and push the tag unchanged.
7. [ ] Watch the main/tag pipeline: `lint`, `clippy`, `build`, the `tests` matrix and
   `cpu-matrix` pass; on tags the Debian packaging jobs (`debian-source`, `debian-binary`,
   `lintian`, `apt-repo`) and `bundle` pass; the `release` job downloads the artifacts and
   creates the GitHub Release (prerelease for alphas) with the portable tarball and the
   Debian/source/apt-staging assets. On GitLab, start the manual `release` job.
8. [ ] Download the published tarball, verify `sha256sum -c gorca-<version>-linux-x86_64.tar.gz.sha256`,
   extract, run `sha256sum -c SHA256SUMS` inside it, inspect `MANIFEST.txt`, and run
   `./install.sh --dry-run --no-keybinding --no-systemctl --no-sudo --prefix <scratch>` (with a
   scratch `HOME`). Never touch the live session during acceptance.
9. [ ] For a Debian release: download the `.deb`s, source package, `.buildinfo` and apt staging
   tarball; verify `SHA256SUMS`/`reproducibility.txt`; run `tools/release/verify-debs.sh --debs
   <dir>`; sign the staging tree locally with the offline key (`tools/release/sign-apt-repo.sh`
   — see [`apt-repo.md`](apt-repo.md)), verify `InRelease`/`Release.gpg`, publish the updated
   `pool/`, signed `dists/`, `buildinfo/` and keyring to the `apt-repo` branch, then check
   `apt-get update`/install/upgrade/purge in a clean Debian 13 chroot or container with the
   published keyring. Wrong-key and unsigned updates must fail closed. Never install over the
   live session.
10. [ ] Verify a fresh clone of public `main` at the tag audits and builds; record the release
    decision in `docs/decisions.md` and keep the release notes, audit output, manifest,
    reproducibility and piuparts/lintian results with the release record.

## 6. Rollback and incident handling

- Never force-push or rewrite public `main`, and never move or delete a published tag. The tag
  is the immutable identifier of the published tree.
- A bad or incomplete release commit is fixed forward: revert it with a normal revert commit or
  pull request on `main`, then cut the next alpha (`v<major>.<minor>.0-alpha.<n+1>`) from the
  corrected tree. Do not reuse the withdrawn version.
- A bad artifact or wrong notes can be corrected on GitHub by editing the release notes or
  marking the release as a draft/prerelease, or by removing a broken asset with owner approval;
  publish the replacement under a new tag and say so in the notes.
- A failed pipeline is fixed in a follow-up commit or by re-running the job; artifacts expire
  after their retention window. No secrets are stored in the repository or CI configuration,
  so there is no credential rotation step; if a secret is ever exposed, rotate it at the
  provider, record the incident in `docs/decisions.md`, and rerun the full audit before the next
  release.
- Keep failing benchmark and test results with their conditions; never overwrite or delete
  them to make a release look clean.
- An unmerged candidate is discarded by deleting only its scratch clone; public `main`, tags
  and the development checkout are untouched.
