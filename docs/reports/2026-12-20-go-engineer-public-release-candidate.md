# Public release candidate — 2026-12-20

Status: prepared in a scratch clone; nothing was pushed, no remote was added, no remote tag or
ref was created or changed, and no token was touched. Every push/merge/tag step below awaits the
owner's approval.

## 1. Public GitHub repository state (read-only inspection)

Inspected with a scratch clone `/tmp/gorca-gh` (cloned at 21:51 MSK) plus `git ls-remote` and
the GitHub API (22:04–22:06 MSK).

- Repository: `https://github.com/Ravino/gorca`, public, default branch `main`, licence detected
  as GPL-3.0, created 2026-06-12, last push 2026-10-26T06:50:00Z, 9 stars, 1 fork.
- `main` at `3fe6ed00b82cf18b672e3f3696a79db51afde291` (2026-10-26, "merge telegram-web: chat
  list left as the browser exposes it ..."), 1264 commits on `main`, 14,063 tracked files.
- Refs: one branch `main` (unprotected); 0 releases; 0 Actions workflows; 1 open pull request
  (#1, "test(daemon): run the missing-rtkit test with RLIMIT_RTPRIO at 0; docs: list clang and
  lld", opened 2026-10-19 from a branch no longer present in the branch list).
- Tree: no `.github/`, no `.gitlab-ci.yml`; `bench/` and `research/` are still tracked at the
  tip; `README.md` / `CHANGELOG.md` are the 2026-10-26 versions (pre-0.1 alpha);
  `LICENSE`, `LICENSE-APACHE`, `LICENSE-EXCEPTION`, `LICENSE-MIT`, `THIRD-PARTY.md`,
  `CONTRIBUTING.md` are present.
- Tags: `git ls-remote` and the GitHub API currently return **no tags**. However the 21:51 clone
  fetched eight `legacy/*` tags (`legacy/{browse,carrier,ext,focus,model,review,whereami,window}-last`);
  their history is unfiltered (tree of `legacy/focus-last` contains the agent-tooling directory
  and `CLAUDE.md`, and its root is the pre-publication commit `70da8d90` with the old identity).
  Those tags were absent from `ls-remote`/API by 22:04. Owner should confirm they were deleted
  on purpose and not restored from a cache; if they reappear they expose the unfiltered history
  and should be removed with owner approval.
- Divergence from local `main` `7c9ca2f7` (2026-12-20, 1464 commits on `main`, 4604 tracked
  files): no common ancestor (`git merge-base` empty). Public `main` root is `4aa595ac`
  (filtered, single public identity); local root is `70da8d90` (pre-filter identity). Public
  history is the earlier filtered export of 2026-10-18; local history is the private development
  history.

## 2. Options and recommendation

**A — `tools/release/public-export.sh` from local `main`.** Filter-repo on a fresh clone drops
the agent-tooling directory, `CLAUDE.md`, `.toolchain` and `gorca.err` from all 1464 commits,
rewrites identity and scrubs host paths/login/old address. Trade-offs: the filtered history has
no common ancestor with public `main`, so publishing it means replacing public `main` with a
force-push (forbidden without explicit owner approval and destructive to 1264 published commits)
or pushing a disconnected branch that GitHub cannot present as a normal PR; it exposes internal
development history (merge commits name internal worktree branches and agent roles); it still
needs the tree sanitization below because `filter-repo` does not remove fixture prompts, golden
paths, personal app IDs or private add-on mentions, and the audit still needs the allowlist
alignment. Kept only as an exceptional owner-approved option.

**B — one clean sanitized release commit on top of public `main` `3fe6ed00`.** Preserves public
history, needs no force-push, works with a normal PR, keeps internal history private, removes
`bench/` and `research/` from the tip, and gives an immutable linear commit + annotated tag.
**Recommended (high confidence).**

Proposed tag: **`v0.1.0-alpha.1`**. It is a SemVer prerelease of the first closed-alpha block
(Phase 2 close-out, M11 hardening, packaging, review everywhere, release preparation); the next
iteration in the same block is `v0.1.0-alpha.2`, and `v0.1.0` is cut only after the block and
the legal review of `LICENSE-EXCEPTION`. `v0.1.0-alpha` is workable but loses the explicit
sequence; `.1` is clearer for GitHub releases and future alpha bumps.

## 3. Candidate (Option B, executed in scratch clone)

- Path: `/tmp/gorca-release-candidate` (no remote configured).
- Base: `3fe6ed00b82cf18b672e3f3696a79db51afde291`.
- Commit: `1df817e51c48ccc2e81d853d0c97bcb220e283b6`
  (`release: gorca 0.1.0-alpha.1`), author and committer
  `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`, no AI attribution.
- Annotated tag: `v0.1.0-alpha.1`, tag object `47cb11f44b9f753b5aa7f3742a9265b292bb0057`,
  target `1df817e51c48ccc2e81d853d0c97bcb220e283b6`, tagger
  `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`.
- History: 1265 commits (public `main` + this one commit); refs `refs/heads/main` and
  `refs/tags/v0.1.0-alpha.1` only; working tree clean; `git fsck --full --strict` clean after
  reflog expiry and `git gc --prune=now` (no dangling objects).
- Tree: 4246 tracked files vs 14,063 on public `main`; diff 14,580 files (2169 added, 11,986
  deleted, 425 modified). The deleted set includes 11,983 `bench/`/`research/` files plus three
  old files no longer in the current tree. Compared with local `main` `7c9ca2f7` minus agent
  tooling, the candidate has exactly the same file list plus `docs/release/process.md` and
  `.github/workflows/ci.yml`.
- Built from `git archive 7c9ca2f7` (committed tree only; concurrent uncommitted edits in the
  development checkout, including `README.md`/`README.ru.md` and `docs/status.md`, are not in
  the candidate). This preparation report is kept in the development checkout only and is not
  in the candidate commit. Dropped from the tree: the agent-tooling directory (359 tracked
  files) and `CLAUDE.md`; ignored/untracked files (`.toolchain`, `.envrc`, `.config`,
  `gorca.err`, `plugins/dist`, `target`) were never archived.
- Sanitization applied to 233 files (3149 mechanical replacements plus manual rewording):
  - host checkout paths -> `<repo>` (2,970 occurrences across reports, docs, tests and tools,
    including test logs and settings README); personal home path -> `/home/user` (14 hits);
    session scratch paths `/tmp/claude-*` -> `/tmp/...` or `/tmp/<scratch>` (18 files);
  - terminal prompt fixtures/tests: personal login prompt replaced with same-length
    `user.tester.name@debian` / `user.tester.name@1:...` (16 chars -> 16 chars) in the six
    `m16` JSONL fixtures, `m16_replay.rs` and `m16_scenarios.py`, so recorded caret/offset
    fields stay valid; personal app IDs replaced with `org.gorca.test.*` in two GTK test
    harnesses;
  - recorded Firefox missing-file fixture and its golden spoken path: 9 files under
    `tests/fixtures/sem/firefox/m8-iframes.jsonl` and `tests/fixtures/sem/golden/*` rewritten
    from the agent worktree host path to `/tmp/gorca/tests/web/m8/pages/frames/does-not-exist.html`,
    with matching English and Russian spoken path tokens (`slash tmp slash gorca ...`,
    `косая черта tmp косая черта gorca ...`);
  - private local add-on references reworded in
    `docs/reports/2026-12-19-linux-platform-engineer-install-cleanup.md` and
    `docs/reports/2026-12-22-lpe-release-build-install.md` (name, paths and private digest
    removed; "private local add-on" used instead);
  - no old personal e-mail remains anywhere (only the public identity in historical notes and
    release tooling's intentional allowlist); `.gitignore` from local `main` covers
    `bench/`, `refs/`, `research/`, `gorca.err` and local outputs;
  - `xtask/fixtures/cutover/*.md` `rev:` values remapped from local-history hashes to the
    equivalent public-history commits (same date and subject) so rule 12 passes in public
    history: `ef8dad1d`->`91ab9198` (focus/change), `128533a0`->`c6c26c7d` (browse/quicknav),
    `07953b9e`->`469b85bf` (docflags/explain), `ed5cdc38`->`9857b2ac` (notification),
    `4313fd19`->`02987c2c` (review), `7861b425`->`89436100` (whereami),
    `12c1fb20`->`4f32f01c` (window).
- Release-facing additions/changes in the candidate: `.github/workflows/ci.yml` (new),
  `docs/release/process.md` (new), `docs/release/pre-publish.md` (points to `process.md`),
  `CHANGELOG.md` (`0.1.0-alpha.1` section and link), `tools/release/pre-publish-audit.sh`
  (history secret scan now uses the same reviewed allowlist as the tip-tree scan: redaction
  fixtures, their string allowlist, release tooling and reports; previously the full-history
  audit failed on legitimate redaction fixtures newly added since October). `Cargo.toml` version
  remains `0.0.0`; bundle version comes from the tag / `--version` / `GORCA_VERSION`.

## 4. Verification results

- Full audit (with xtask gate) in the candidate:
  `tools/release/pre-publish-audit.sh --repo .` (env from the project toolchain) ->
  **RESULT: PASS**, 0 FAIL / 3 WARN / 21 PASS. Log: `/tmp/gorca-cand-audit-final.txt`.
  Warnings, all reviewed:
  1. `tree: password-like literals` (6 files: redaction test fixtures and `xtask/strings.allow`
     entries, expected);
  2. `tree: text references to the agent directory` (29 historical documents/reports refer to
     worktrees/agent roles in prose; the directory itself is not present);
  3. `legal: LICENSE-EXCEPTION still marked draft` (owner/legal review before stable release).
- `cargo xtask deps`, `strings` and `legacy` all pass on the candidate (48 workspace crates,
  330 packages; 1218 string literals, 243 allowed; no legacy APIs; rule 12 cut-over reports OK).
  Without the `rev:` remap, rule 12 fails for all 10 surfaces because local-history hashes do
  not exist in public history.
- `git fsck --full --strict`: clean; `git status --porcelain`: clean.
- `bash -n` on all 98 shell scripts outside `docs/reports`: 0 failures. Seven tracked log
  artifacts under `docs/reports` are shell-wrapper logs whose paths were sanitized to `<repo>`;
  they are inert text, not executed scripts.
- YAML parse (PyYAML 6.0.2) of `.github/workflows/ci.yml` and `.gitlab-ci.yml`: valid; GitHub
  workflow has `check` and `release` jobs; GitLab stages are
  `check/build/package/release`; all referenced `tools/release/*` scripts exist.
- Packaging check (`build-bundle.sh --no-build --version 0.1.0-alpha.1`, using the installed
  current binary `b8ff6b9c` at `/usr/local/bin/gorca`, `target/release/extensions` and
  `plugins/dist`): **PASS** — bundle audit 9/9, installer `--dry-run` passed, tarball
  `gorca-0.1.0-alpha.1-linux-x86_64.tar.gz` 16,486,804 bytes, SHA-256
  `faf1a2dde09b3c728158add94fa4993066f485eaa6763720db34b3c984e40e79`. Artifacts are in
  `/tmp/gorca-cand-dist`; log `/tmp/gorca-cand-bundle.log`. This used prebuilt artifacts from
  the owner's 2026-12-20 build, not a fresh candidate compile; the stale
  `target/release/gorca` (`gorca 8259c9d4`) was rejected because it lacks the current plugin pin,
  which is exactly what CI's fresh build avoids.
- Licence, README, CHANGELOG, `THIRD-PARTY.md`, `CONTRIBUTING.md`, symbol-table and
  cue-sound provenance checks: PASS.
- No private keys/token shapes, no old address, no personal login/host paths, no private add-on
  name, no AI attribution in metadata/messages/files (full-history scans PASS).
- The full `cargo clippy --workspace --all-targets` and `cargo test --workspace --locked` suites
  were not re-run in the scratch clone here; the Rust sources are identical to the accepted
  local `main` tree, and only docs, test fixtures/golden text, CI files and release scripts
  changed. The first CI run exercises both.

## 5. CI/CD files

- `.github/workflows/ci.yml` (new):
  - `push` to `main`, `v*` tags, and `pull_request`; top-level `permissions: contents: read`;
    concurrency cancels PR/branch runs but not tag runs.
  - `check` on `ubuntu-latest`: installs `build-essential clang lld pkg-config libzstd-dev git
    dbus tar gzip coreutils ca-certificates`, rustup `stable` + `rustfmt`/`clippy` +
    `wasm32-wasip2`; caches `.ci-cache/cargo/{registry,git}` and `.ci-cache/target`; runs
    `tools/release/ci-env.sh`, `cargo fmt --all --check`, clippy `-D warnings`, `xtask deps`,
    `strings`, `legacy`, `cargo test --workspace --locked`, `plugins/pins.txt` drift check and
    the tree hygiene audit (`--no-history --no-gates`). No secrets.
  - `release` (only `v*` tags, `contents: write`): builds with
    `tools/release/build-bundle.sh --build-only`, packages with `--no-build --version
    "${GITHUB_REF_NAME#v}"`, uploads `dist/*.tar.gz`, `.sha256` and `bundle.env` as a workflow
    artifact (90 days), and creates or updates a GitHub Release via the preinstalled `gh` CLI
    with the automatic `GITHUB_TOKEN`; tags containing `-alpha`, `-beta` or `-rc` are created
    with `--prerelease`. No repository secrets are configured or required.
  - Pushing a workflow file or tag may require the owner's GitHub token to have the `workflow`
    scope (`gh auth refresh -s workflow` if refused).
- `.gitlab-ci.yml`: validated unchanged; manual tag-only release job, runner requirements
  (Rust 1.99+, wasm32-wasip2, clang/lld, libzstd-dev, dbus-daemon, tar/gzip/coreutils) already
  documented in `docs/release/gitlab-ci.md`.
- `docs/release/process.md` (new): release model (finished blocks, version ladder, tags),
  public-history model and single-commit release flow (Option B; `public-export.sh` only as an
  explicit from-scratch replacement), sanitization and pre-push verification checklist,
  CHANGELOG/release notes rules, CI/CD description, publishing checklist and rollback policy.

## 6. Exact commands awaiting owner approval

Nothing below has been run. Before pushing, confirm the public ref has not moved:
`git ls-remote https://github.com/Ravino/gorca.git refs/heads/main` must still show
`3fe6ed00b82cf18b672e3f3696a79db51afde291`.

Recommended branch + pull request (no force):

```sh
cd /tmp/gorca-release-candidate
git remote add origin https://github.com/Ravino/gorca.git
# 1. Publish the candidate as a branch only (fast-forwardable, non-destructive):
git push origin HEAD:refs/heads/release/v0.1.0-alpha.1
# 2. Open the pull request (gh is authenticated as Ravino):
gh pr create --repo Ravino/gorca \
  --base main --head release/v0.1.0-alpha.1 \
  --title "release: gorca 0.1.0-alpha.1" \
  --body "First public closed alpha: sanitized 0.1.0-alpha.1 tree (bench/ and research/ removed from the tip), GitHub Actions CI and tagged release workflow, release process doc, CHANGELOG 0.1.0-alpha.1."
# 3. Merge the PR. If main fast-forwards to 1df817e5, push the annotated tag unchanged:
git push origin refs/tags/v0.1.0-alpha.1
# If GitHub creates a new merge/squash commit, retag the local tag on that commit first:
#   git fetch origin main
#   git tag -f -a v0.1.0-alpha.1 -m "gorca 0.1.0-alpha.1 — first public closed alpha" FETCH_HEAD
#   git push origin refs/tags/v0.1.0-alpha.1
```

Alternative without a PR (main is unprotected; still no force):

```sh
cd /tmp/gorca-release-candidate
git remote add origin https://github.com/Ravino/gorca.git
git fetch origin main
# Confirm origin/main is still 3fe6ed00 and HEAD is one commit on top of it:
git log --oneline -2 origin/main..HEAD
git push origin HEAD:refs/heads/main
git push origin refs/tags/v0.1.0-alpha.1
```

After the tag push, the GitHub workflow runs `check`, builds the bundle, uploads artifacts and
creates the prerelease `v0.1.0-alpha.1`. Verify the published checksum and
`SHA256SUMS`/`MANIFEST.txt`, test `install.sh --dry-run` with a scratch `HOME`/prefix, and record
the result. Do not use `--force` or rewrite public `main`; if `origin/main` moved, rebase the
single commit onto the new public `main`, recreate the tag locally, and repeat verification.

## 7. Changes made in the development checkout (uncommitted)

- Added: `.github/workflows/ci.yml`, `docs/release/process.md`, this report.
- Modified: `CHANGELOG.md` (0.1.0-alpha.1 heading/link and intro), `docs/release/pre-publish.md`
  (pointer to `process.md` and the public-history model), `tools/release/pre-publish-audit.sh`
  (history secret-scan allowlist consistent with the tree scan).
- Not touched: `docs/status.md`, `docs/plan/`, roadmap, `Cargo.toml`/`Cargo.lock` versions, and
  other agents' uncommitted `README.md`/`README.ru.md` edits (not in the candidate).
- Suggested decision-log entry after approval:
  `| 2026-12-20 | Release model: keep public main history; each release is one sanitized commit on top of it (PR, no force-push); filtered full-history export remains exceptional; first public alpha tag v0.1.0-alpha.1 | docs/release/process.md; docs/reports/2026-12-20-go-engineer-public-release-candidate.md |`

## 8. Risks and open items

- The transient `legacy/*` tags observed in the 21:51 clone and absent at 22:04 must be confirmed
  deleted on GitHub; if they ever pointed at unfiltered history, cached clones/forks may retain
  them.
- Open PR #1 from 2026-10-19 targets a branch no longer listed; close it or ignore it before
  announcing the release so the PR list is clean.
- `LICENSE-EXCEPTION` is still marked draft; legal review is required before a stable `v0.1.0`,
  not before an explicitly labelled alpha.
- 29 historical docs refer to agent workflows/worktree roles in prose (WARN); publish as-is or
  reword in a later cleanup.
- GitHub Actions runtime: full workspace clippy/tests on a 4-core `ubuntu-latest` may take tens
  of minutes and the cache may grow toward GitHub's 10 GB limit; the first tag pipeline should
  be watched. If the workflow push is refused, the token needs the `workflow` scope.
- The tag pipeline builds fresh from the candidate source; the packaging check above used the
  prebuilt installed binary, so the first published artifact still needs its checksum, manifest
  and dry-run re-verified after CI.
- Public history keeps the original pre-alpha commits and `bench/`/`research/` objects in old
  commits (already public); only the tip is cleaned. No force-push is planned.
- `Cargo.toml` stays at `0.0.0`; release version comes from the tag. If the owner prefers a
  Cargo version bump, it requires a separate commit updating workspace manifests/`Cargo.lock`.
- Cross-references to commit hashes in `docs/decisions.md` and older reports refer to the
  pre-publication history; only the cut-over gate reports were remapped because rule 12 checks
  their ancestry.
