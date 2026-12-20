# Pre-publish hygiene and first-push checklist

Status: nothing is pushed, no remote is configured and local history has not been rewritten.
This checklist is for the owner's manual cleanup and first push; every step is read-only until
an explicitly marked owner action. The companion dry-run audit is
`tools/release/pre-publish-audit.sh` (read-only; it never rewrites history, deletes files or
pushes).

The current release flow is in [`process.md`](process.md): public `main` keeps its published
history and each release is one sanitized commit on top of it, pushed by the owner without
force-push. The filtered-history export below (`public-export.sh`) remains an option only if the
owner explicitly decides to replace the public history from scratch.

## 1. Run the audit and gates

```sh
. ./env.sh
tools/release/pre-publish-audit.sh              # tip tree, history, refs, licences, xtask rules
tools/release/pre-publish-audit.sh --strict     # warnings also fail (optional stricter gate)
tools/release/pre-publish-audit.sh --no-history # fast tip-tree pass
tools/release/pre-publish-audit.sh --bundle /path/to/extracted/bundle
```

`--no-gates` skips the `cargo xtask deps` rule run; `--quiet` prints only FAIL/WARN and the
summary (used by `build-bundle.sh`). Exit 0 means no failures; exit 1 means findings; exit 2
means usage/environment error. It checks:

- tracked/untracked local-only paths (agent tooling directories, `CLAUDE.md`, `.toolchain`,
  `.envrc`, `.config/`, `gorca.err`, build outputs, plugins/dist);
- `.gitignore` coverage for `bench/`, `refs/`, `research/`, `gorca.err`, `target/`,
  `.toolchain/`, `plugins/dist/`, `dist/`, `build-out/`, `.envrc` and `.config/deepseek/`;
- personal login, host paths, scratch directories and the old e-mail address in the tree and
  in commit metadata/messages/content (with an allowlist only for the historical decision
  log, the old public-push preparation report, `CONTRIBUTING.md` and `tools/release/`);
- private/local-only add-on names, paths and content references;
- private-key blocks and well-known token shapes (test fixtures and the redaction
  implementation are allowlisted; old history is still scanned);
- agent-directory text references in the public tree (WARN; review);
- licence/readme/changelog files, `LICENSE-EXCEPTION` draft status (WARN), symbol-table
  provenance headers and `THIRD-PARTY.md`, generated `codes.rs`/`codes.snapshot` provenance,
  cue-sound generator and CC0 note;
- `tools/release/public-export.sh` presence/syntax and its path, identity, secret and
  attribution checks;
- `xtask` rule sources and the `cargo xtask deps` run (deps, env, entry, strings, legacy,
  hostfeature, secret);
- history: agent/private paths in any commit, author/committer identity, old e-mail, host
  paths, secret shapes, private add-on references, AI attribution, remotes, branch/tag
  clutter (WARN).

Do not delete or rewrite local history to silence the audit. The repository keeps its local
history; the public history is produced from a fresh clone by `public-export.sh`.

## 2. Clean the working tree before any commit

- Never `git add -A` or stage agent tooling directories (`tools/release/pre-publish-audit.sh`
  flags them as tracked/untracked private paths). Keep non-public files out of the index.
- Do not commit private local-only plugins (any `plugins/local.*` or private add-on name) or
  their build output. Release tooling only accepts tracked `plugins/*/manifest.toml` sources;
  the bundle script refuses private packages and extra `plugins/dist/` entries.
- Confirm `.gitignore` still covers `bench/`, `refs/`, `research/`, `gorca.err`, local
  launcher/secret files, `dist/`, `build-out/`, `.ci-cache/` and `plugins/dist/`.
- Confirm no secrets or keys are staged; keep CI variables and tokens in GitLab's protected
  settings, never in `.gitlab-ci.yml` or tracked files. `.gitlab-ci.yml` stores no credentials.
- Keep `plugins/pins.txt` tracked and regenerated only by `tools/build-plugins.sh`; never
  edit digests by hand.

## 3. History and ref cleanup (on the export clone only)

The clean public history is produced by `tools/release/public-export.sh`:

```sh
tools/release/public-export.sh --src=. --ref=main --out=/tmp/gorca-export
```

It clones into a scratch directory, drops agent tooling directories, `CLAUDE.md`,
`.toolchain` and `gorca.err` from all history, rewrites the old author e-mail to the public
identity via a mailmap, scrubs host paths / login / old e-mail in blobs, removes the origin
remote and runs its verification checks. It never modifies the source repository and never
pushes. Review the clone before any push:

```sh
cd /tmp/gorca-export/gorca-public
git log --oneline -5
git remote -v                 # must print nothing
tools/release/pre-publish-audit.sh --repo . --no-gates
```

If the clone still has scratch/worktree branches or non-release tags (the current private
repository has many), remove them **in the export clone only**, keeping `main` and release
tags (`v*`):

```sh
# Inspect first, then delete only in the filtered clone:
git for-each-ref --format='%(refname:short)' refs/heads
git branch -D <scratch-or-worktree-branch> ...
git tag -l
git tag -d <non-release-tag> ...
git reflog expire --expire=now --all
git gc --prune=now
```

Retain the decision history in `docs/decisions.md` and the reports, but review historical
reports that reference agent roles, scratch paths or private add-on names; reword or drop
them from the public tree if they should not be published. The audit's WARN list is the
starting point. Resolve the allowlisted historical notes in `docs/decisions.md` and the
old public-push report by hand if they should not name private details.

## 4. Licence and provenance review

- Licence files present and unchanged: `LICENSE` (GPL-3.0-or-later),
  `LICENSE-APACHE`, `LICENSE-MIT`, `LICENSE-EXCEPTION` (draft: legal review still required),
  `THIRD-PARTY.md`, `CONTRIBUTING.md` (DCO), `README.md`, `README.ru.md`, `CHANGELOG.md`.
- Symbol tables: `crates/gorca-speech/data/symbols-en.dic` and `symbols-ru.dic` keep their
  NVDA provenance header and `THIRD-PARTY.md` entry; the Russian table is the overlay.
- Generated tables: `crates/gorca-ext-api/src/codes.rs` and `codes.snapshot` record
  `tools/gen-sem-codes.py` and the append-only snapshot rule.
- Cue sounds: `packaging/sounds/default/README.md` states CC0-1.0 and the deterministic
  `tools/gen-cue-sounds.py` generator.
- Plugin packages: every first-party package in `plugins/dist/` matches its
  `plugins/pins.txt` digest, and the daemon embeds the same pins (verified by
  `build-bundle.sh` and by the installer's plugin check).

## 5. CI before the first push

- `.gitlab-ci.yml` and `tools/release/build-bundle.sh` contain no secrets, remotes or
  credential references; the release job is manual and tag-only.
- If you enable CI on a private mirror before exporting history, `hygiene:audit` will fail
  on the private tree as intended; run the first public pipeline on the filtered repository.
- Create the `linux` runner (bash shell, Rust 1.99 + wasm32-wasip2 + x86_64-unknown-linux-musl
  + rustfmt/clippy, clang/lld, musl-tools, upx-ucl, meson/ninja-build/bison/curl, dbus-daemon,
  git/tar/gzip/coreutils), then
  tag a release
  candidate (`v0.1.0-alpha`) only after the cleanup checkpoint below.

## 6. Cleanup checkpoints before the first push

- [ ] Working tree audit passes (or only reviewed warnings remain); no tracked/untracked
      agent tooling, personal paths, old e-mail, secret shapes or private add-on names.
- [ ] Local working tree contains no private add-on directory under `plugins/` (release
      builds accept tracked `plugins/*/manifest.toml` only).
- [ ] `tools/release/public-export.sh` run on a fresh clone; export verification result PASS.
- [ ] Export clone audit passes (`pre-publish-audit.sh --repo <clone>`); only reviewed
      warnings remain.
- [ ] Export clone has no origin remote, no scratch/worktree branches, only release tags.
- [ ] Licence and provenance files reviewed; `LICENSE-EXCEPTION` legal review noted.
- [ ] `.gitignore` coverage confirmed; `gorca.err`, `bench/`, `refs/`, `research/`, build
      outputs and local launcher/secret files remain ignored.
- [ ] CI runner prepared and tested with `tools/release/build-bundle.sh --build-only` and a
      local bundle build (`--no-build`) before enabling the pipeline.
- [ ] Owner approves adding the public remote and pushing the filtered clone (nothing in this
      repository performs that step), then creates the release tag and starts the manual
      `release` job.

## 7. After a release bundle is built

- Verify `sha256sum -c gorca-<version>-linux-x86_64.tar.gz.sha256`, extract and run
  `sha256sum -c SHA256SUMS` inside the bundle.
- Review `MANIFEST.txt` (version, commit, dirty flag, binary and plugin digests, extension
  and sound inventory).
- Test the installer without touching the live session:

  ```sh
  ./install.sh --dry-run --no-keybinding --no-systemctl --no-sudo --prefix /tmp/gorca-dry
  ```

  On a real installation use `tools/install-dev.sh --system --verify` with the same options;
  installation never starts, stops or restarts gorca, Orca or any other process.
- Keep the historical report and audit output with the release notes; never overwrite a
  failing result.
