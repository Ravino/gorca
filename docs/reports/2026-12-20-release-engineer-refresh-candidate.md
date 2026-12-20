# Release candidate refresh — 2026-12-20

Status: refreshed in a fresh scratch clone from public GitHub `main`; nothing was pushed, no remote
was added to the development checkout or candidate, no remote tag, branch or PR was created, and
no token was touched. Every push/PR/tag step below awaits the owner's approval.

## 1. Candidate

- Path: `/tmp/gorca-release-candidate-2` (no git remote configured; clean working tree).
- Base: public GitHub `main` `3fe6ed00b82cf18b672e3f3696a79db51afde291` (fresh
  `git clone --no-tags https://github.com/Ravino/gorca.git`; `git ls-remote` re-checked at the end
  of the session and still showed `3fe6ed00` for `refs/heads/main` and no tags).
- Source snapshot: local `main` `b295d23d377162aa11bda1331368d77b96a034f4`. The tree is the
  previously verified sanitized tree of `7c9ca2f7` plus the nine files changed or added by
  `b295d23d` (byte-identical to local `main`): `.github/workflows/ci.yml`, `CHANGELOG.md`,
  `README.md`, `README.ru.md`, `docs/release/pre-publish.md`, `docs/release/process.md`,
  `docs/reports/2026-12-20-go-engineer-public-release-candidate.md`, `docs/status.md`,
  `tools/release/pre-publish-audit.sh`. All 243 remaining file differences from local `b295d23d`
  are in the inherited sanitized set from the previous candidate; zero unexpected differences.
  Excluded: `.claude/` and `CLAUDE.md`; `bench/`, `refs/`, `research/`, `.toolchain`, `.envrc`,
  `.config/`, `gorca.err`, `plugins/dist` are not tracked in the local commit and are covered by
  `.gitignore`. Tree file list is exactly local `b295d23d` minus `.claude/` and `CLAUDE.md`
  (4248 files vs 4610 tracked locally). This new report is uncommitted in the development
  checkout and is not in the candidate.
- Commit: `dbdd71dcbc743a2345f3191e0602b9cd7c5e7195` (`release: gorca 0.1.0-alpha.1`, parent
  `3fe6ed00`), author and committer `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`, no AI attribution.
- Annotated tag: `v0.1.0-alpha.1`, tag object
  `c31ba0572588b19b18eef2cf138d549c5bd73e51`, target
  `dbdd71dcbc743a2345f3191e0602b9cd7c5e7195`, tagger
  `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`, message `gorca 0.1.0-alpha.1 — first public closed
  alpha`.
- History: 1265 commits (public `main` + one release commit); refs are only `refs/heads/main`
  and `refs/tags/v0.1.0-alpha.1`; `git fsck --full --strict` clean; no dangling objects.
- Diff vs public `main`: 14491 files changed (695,413 insertions, 2,395,250 deletions):
  2080 added, 11,895 deleted, 425 modified, 91 renamed. The deleted set is the pre-alpha tree
  removed from the tip (including 11,983 `bench/`/`research/` files still tracked on public
  `main`).
- Version metadata: `Cargo.toml` workspace version remains `0.0.0` per `docs/release/process.md`;
  bundle version comes from the tag / `--version` / `GORCA_VERSION` (`0.1.0-alpha.1` in the
  package check below). `CHANGELOG.md` has `## [0.1.0-alpha.1] - 2026-12-20` under an empty
  `## [Unreleased]` and the `[0.1.0-alpha.1]` GitHub release link.

## 2. Verification results

- Full audit with gates in the candidate (using the project toolchain from `<repo>/env.sh`):
  `tools/release/pre-publish-audit.sh --repo /tmp/gorca-release-candidate-2` ->
  **RESULT: PASS**, 0 FAIL / 3 WARN / 21 PASS. Log: `/tmp/gorca-cand2-audit-full.txt`.
  `--no-gates` run also PASS (0 FAIL / 3 WARN / 20 PASS; log
  `/tmp/gorca-cand2-audit-nogates.txt`). Warnings, all reviewed:
  1. `tree: password-like literals` (6 files): `crates/gorca-bench/src/e2e/m3.rs`,
     `crates/gorca-bench/src/e2e/m6.rs`, `crates/gorca-core/src/browse/copy.rs`,
     `crates/gorca-daemon/src/plugins.rs`, `crates/gorca-diag/src/redact.rs`,
     `tests/fixtures/sem/expect.toml` — all redaction/benchmark/test literals such as
     `let secret = "hunter2-the-message-text"`, `let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789"`
     and semantic `aria_token` fixture fields.
  2. `tree: text references to the agent directory` (29 historical documents/reports mention
     `.claude`/agent worktree roles in prose; the directory itself is absent from the tree).
  3. `legal: LICENSE-EXCEPTION still marked draft` (owner/legal review required before stable
     `v0.1.0`; does not block an alpha prerelease).
- Gates: `cargo xtask deps` (dependency/env/entry/strings/legacy/hostfeature/secret rules) PASS
  via the audit; standalone `cargo run --locked -p xtask -- strings` (1218 literals, 243
  allowed) and `-- legacy` (no legacy API) and host-feature rule all PASS. Rule 12 cut-over
  reports pass with the public-history `rev:` mapping inherited from the previous candidate.
- YAML: PyYAML 6.0.2 parses `.github/workflows/ci.yml` (jobs `check`, `release`; 10 and 7 steps)
  and `.gitlab-ci.yml` (stages `check/build/package/release`; jobs `fmt`, `clippy`, `gates`,
  `test`, `hygiene:audit`, `build`, `package`, `release`).
- Scripts: `bash -n` on `tools/release/{ci-env,pre-publish-audit,build-bundle,public-export}.sh`
  all OK; `git ls-files -s` mode `100755` for all four; `.github/workflows/ci.yml` and
  `.gitlab-ci.yml` present.
- Packaging sanity (`tools/release/build-bundle.sh --help` OK; full package check with
  `--no-build --version 0.1.0-alpha.1 --bin /usr/local/bin/gorca --ext-src
  <repo>/target/release/extensions --plugins-src <repo>/plugins/dist --pins
  plugins/pins.txt --out /tmp/gorca-cand2-dist`): **PASS**, bundle audit 9/9 PASS, plugin pins
  verified, installer `--dry-run` passed, tarball
  `gorca-0.1.0-alpha.1-linux-x86_64.tar.gz` 16,486,653 bytes, SHA-256
  `8e135e8bcff33b537e930969502f0cb9d99de2d7a762315305412652fd132e66`. Log:
  `/tmp/gorca-cand2-bundle.log`; artifacts `/tmp/gorca-cand2-dist`. This used the owner's
  prebuilt installed binary `gorca b8ff6b9c` plus existing extensions/plugins, not a fresh
  candidate compile; the tag CI performs the fresh compile.
- Hygiene files present and non-empty: `LICENSE`, `LICENSE-APACHE`, `LICENSE-EXCEPTION`,
  `LICENSE-MIT`, `THIRD-PARTY.md`, `CONTRIBUTING.md`, `README.md`, `README.ru.md`,
  `CHANGELOG.md`, `docs/status.md`, `docs/release/process.md`.

## 3. CI/CD review

- `.github/workflows/ci.yml` design checked against a GitHub-hosted `ubuntu-latest` runner: no
  project-local `.toolchain` is required (`ci-env.sh` selects the runner rustup/cargo and sets
  `.ci-cache/{cargo,target}`); the package list (`build-essential clang lld pkg-config
  libzstd-dev git dbus tar gzip coreutils ca-certificates`) covers the `.cargo/config.toml`
  clang+lld linker, `pkg-config`/`libzstd` (gorca-diag) and `dbus-daemon` (private test buses);
  Rust is installed with `rustup toolchain install stable --profile minimal` +
  `rustfmt`/`clippy` + `wasm32-wasip2`; `rust-toolchain.toml` channel `stable` is compatible.
  `check` runs fmt, clippy `-D warnings`, `xtask deps/strings/legacy`, `cargo test --workspace
  --locked`, `plugins/pins.txt` drift check and the tree audit (`--no-history --no-gates`). The
  `release` job runs only on `refs/tags/v*`, needs `check`, uses `contents: write` with the
  automatic `GITHUB_TOKEN` and no repository secrets; `build-bundle.sh --build-only build-out`
  produces exactly `build-out/{gorca,extensions/,plugins/dist/,plugins/pins.txt}`, matching the
  subsequent `--no-build` arguments; artifacts `dist/*.tar.gz`, `.sha256`, `bundle.env` are
  uploaded; `gh release create/upload` marks `-alpha`/`-beta`/`-rc` tags `--prerelease`. No
  clearly broken issue found; no edits were made, so `.github/workflows/ci.yml` and
  `.gitlab-ci.yml` remain identical to local `main` `b295d23d`.
- `.gitlab-ci.yml` references only existing paths (`tools/release/ci-env.sh`,
  `build-bundle.sh`, `pre-publish-audit.sh`); stages, dotenv `dist/release.env`, manual tag-only
  release job and runner requirements match `docs/release/gitlab-ci.md`.

## 4. Exact commands awaiting owner approval

Nothing below has been run. Confirm first that public `main` has not moved:
`git ls-remote https://github.com/Ravino/gorca.git refs/heads/main` must show
`3fe6ed00b82cf18b672e3f3696a79db51afde291`.

Branch + pull request (no force):

```sh
cd /tmp/gorca-release-candidate-2
git remote add origin https://github.com/Ravino/gorca.git
# 1. Publish the candidate as a branch only:
git push origin HEAD:refs/heads/release/v0.1.0-alpha.1
# 2. Open the PR (gh is authenticated as Ravino):
gh pr create --repo Ravino/gorca \
  --base main --head release/v0.1.0-alpha.1 \
  --title "release: gorca 0.1.0-alpha.1" \
  --body "First public closed alpha: sanitized 0.1.0-alpha.1 tree (bench/ and research/ removed from the tip), GitHub Actions CI and tagged release workflow, docs/status.md, release process doc, CHANGELOG 0.1.0-alpha.1."
# 3. Merge the PR. If main fast-forwards to dbdd71dc, push the annotated tag unchanged:
git push origin refs/tags/v0.1.0-alpha.1
# If GitHub creates a new merge/squash commit, retag the local tag on that commit first:
#   git fetch origin main
#   git tag -f -a v0.1.0-alpha.1 -m "gorca 0.1.0-alpha.1 — first public closed alpha" FETCH_HEAD
#   git push origin refs/tags/v0.1.0-alpha.1
```

Direct push to unprotected `main` (still no force):

```sh
cd /tmp/gorca-release-candidate-2
git remote add origin https://github.com/Ravino/gorca.git
git fetch origin main
# Confirm origin/main is still 3fe6ed00 and HEAD is one commit on top of it:
git log --oneline -2 origin/main..HEAD
git push origin HEAD:refs/heads/main
git push origin refs/tags/v0.1.0-alpha.1
```

After the tag push, watch the GitHub workflow, verify the published checksum and
`SHA256SUMS`/`MANIFEST.txt`, and run `install.sh --dry-run --no-keybinding --no-systemctl
--no-sudo --prefix <scratch>` with a scratch `HOME`; record the result. Never force-push or
rewrite public `main`.

## 5. Risks and open items

- The previously observed transient `legacy/*` tags are absent from `ls-remote` now; confirm
  they remain deleted on GitHub (cached clones/forks could retain unfiltered history).
- Open PR #1 from 2026-10-19 targets a branch no longer present; close or ignore it before
  announcing the release.
- `LICENSE-EXCEPTION` is still marked draft; legal review is required before stable `v0.1.0`.
- `docs/status.md` still says there is no public release/package/tag and `CHANGELOG.md` groups
  entries under "Changes 2026-12-21 to 2026-12-22" inside the 2026-12-20 alpha section; decide
  whether to adjust these in local `main` and rebuild the candidate before publishing.
- Moving GitHub `stable` toolchain: a newer rustfmt/clippy than 1.99.1 could surface new
  formatting/lint failures; the first CI run is the first full clippy/test run of the candidate
  sources (they are identical to the accepted local `main` sources, only docs/CI/release files
  and test fixtures changed). Full workspace clippy/tests were not re-run in the scratch clone;
  the tag pipeline's clean build is the definitive check. On a 4-core `ubuntu-latest` the full
  suite and release build may take tens of minutes and the cache may approach the 10 GB limit.
- The packaging check above used the owner's prebuilt `b8ff6b9c` binary and existing extension
  and plugin artifacts, not a fresh candidate build; the tag CI artifact still needs its
  checksum, manifest and installer dry-run verified after publishing.
- Pushing `.github/workflows/ci.yml` or the tag may require the owner's `gh` token to carry the
  `workflow` scope (`gh auth refresh -s workflow` if refused).
- Public history retains the original pre-alpha commits and `bench/`/`research/` objects; only
  the tip is cleaned (no force-push planned). References to commit hashes in historical docs
  other than the remapped cut-over reports refer to the pre-publication history.
- `Cargo.toml` stays at `0.0.0`; a version bump would be a separate workspace commit.

## 6. Disk usage / cleanup

- `/tmp/gorca-release-candidate-2`: 161 MB (including 71 MB `.git`); its 1.8 GB `target/`
  scratch build directory was removed after verification; working tree clean.
- `/tmp/gorca-cand2-dist`: 16 MB (packaging test artifacts kept for reference); logs
  `/tmp/gorca-cand2-audit-full.txt`, `/tmp/gorca-cand2-audit-nogates.txt`,
  `/tmp/gorca-cand2-bundle.log`. Temporary diff/archive trees `/tmp/cand1-tree`,
  `/tmp/cand1-base7`, `/tmp/local-b295-tree` were removed.
- The older `/tmp/gorca-release-candidate` (1.7 GB, base commit `1df817e5`) is superseded and
  left untouched; do not push it.
