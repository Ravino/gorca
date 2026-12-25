# Static signed apt repository

Status: implemented in the 0.9d1 packaging slice (2026-12-24) against
[ADR-0012](../adr/0012-distribution.md) §2.1 and §2.6. Companion documents:
[`debian.md`](debian.md) (packages/source package), [`process.md`](process.md) (release flow).
No signing key is stored in the repository or CI; CI produces unsigned staging and the owner
signs locally with the offline key before publishing the `apt-repo` branch.

## 1. Layout

The repository is a directory of static files (no database, no server logic):

```text
apt/
  dists/trixie/{InRelease,Release,Release.gpg}
  dists/trixie/{main,preview}/binary-amd64/Packages{,.gz}
  dists/trixie/{main,preview}/source/Sources{,.gz}
  pool/main/g/gorca/<all .deb, .dsc, .orig.tar.xz, .debian.tar.xz>
  buildinfo/<version>/<files>.buildinfo
  gorca-archive-keyring.{gpg,asc}      (also in the keyring .deb)
  .channel-map                         (internal component assignment; not served)
```

`Release` is generated deterministically with `Date` from `SOURCE_DATE_EPOCH`, `Components: main
preview`, `Architectures: amd64` and MD5/SHA1/SHA256/SHA512 blocks sorted by relative path.
`Packages` and `Sources` are rebuilt from `pool/` plus `.channel-map`; gzip copies use `mtime=0`,
level 9. `Release` and `Pool` entries are sorted lexicographically so a rebuild from the same
artifacts is byte-identical. `InRelease` is the clearsigned `Release`; `Release.gpg` is the
detached ASCII-armored signature. Stale signatures are removed whenever `Release` is rebuilt.

### Channels and version mapping

| Tag | Debian version | Component |
|---|---|---|
| `v0.11.0` | `0.11.0-1` | `main` (W-2 Web Bridge / virtual checkable release; six binary packages; earlier assets unchanged) |
| `v0.10.1` | `0.10.1-1` | `main` (test-only fix-forward patch; 0.10.0 and 0.9.3–0.9.0 assets unchanged) |
| `v0.10.0` | `0.10.0-1` | `main` (schema 13 quick-win feature release; 0.9.3–0.9.0 assets unchanged) |
| `v0.9.3` | `0.9.3-1` | `main` (fix-forward patch; 0.9.2/0.9.1/0.9.0 assets unchanged) |
| `v0.9.2` | `0.9.2-1` | `main` (fix-forward patch; 0.9.1/0.9.0 assets unchanged) |
| `v0.9.1` | `0.9.1-1` | `main` (fix-forward patch; 0.9.0 assets unchanged) |
| `v0.9.0` | `0.9.0-1` | `main` |
| `v0.9.0-rc.1` | `0.9.0~rc.1-1` | `preview` (or promote manually) |
| `v0.9.0-beta.2` | `0.9.0~beta.2-1` | `preview` |
| `v0.9.0-alpha.1` | `0.9.0~alpha.1-1` | release asset only / staging; default mapping puts `~` versions in `preview` |

`build-apt-repo.sh --channel auto` (default) maps Debian versions containing `~` (and
`-alpha`/`-beta`/`-rc` strings) to `preview`, everything else to `main`. `--channel main` or
`--channel preview` overrides the component for artifacts added in that invocation, which is
how an owner promotes an RC later.

## 2. Building the unsigned staging tree

Given a directory containing the `.deb`s, `.dsc`, source tarballs and `.buildinfo`s from the
release build (and optionally the keyring files):

```sh
tools/release/build-apt-repo.sh \
  --out apt \
  --artifacts dist/debian \
  --keyring-gpg dist/keyring/gorca-archive-keyring.gpg \
  --keyring-asc dist/keyring/gorca-archive-keyring.asc \
  --epoch "$SOURCE_DATE_EPOCH"

# Staging archive for upload/CI artifact:
tools/release/build-apt-repo.sh ... --tar dist/gorca-apt-0.9.0~alpha.1.tar.gz
```

The script copies `gorca*.deb`, `gorca*.dsc`, `gorca*.orig.tar.*`, `gorca*.debian.tar.*` into
`pool/main/g/gorca/`, stores each `.buildinfo` under `buildinfo/<Version>/`, copies keyring
files when given, updates `.channel-map`, then calls `tools/release/apt_repo_index.py`. The
glob picks up the optional `gorca-webbridge` package alongside `gorca`, `gorca-braille-helper`,
`gorca-settings`, `gorca-doc` and `gorca-archive-keyring`; unsigned staging therefore has five
`.deb`s (six when the keyring is built). `Packages`/`Sources` need no per-package change.
`.buildinfo` and keyring files are optional for the unsigned smoke, but a complete staging tree
needs them from the release artifacts.

Verify any staging tree without apt (hashes, pool files, Packages/Sources and signatures):

```sh
# unsigned staging (hashes only)
tools/release/verify-apt-repo.sh --repo apt --suite trixie

# signed repository: require signatures and verify with the public keyring
tools/release/verify-apt-repo.sh --repo apt --suite trixie \
  --keyring /secure/out/gorca-archive-keyring.gpg --require-signed
```

The verifier fails on missing/mismatched files or hashes, on a missing signature when
`--require-signed` is given, and on a wrong keyring or tampered Release/index.

## 3. Signing (owner step) and key handling

The private key is generated and kept by the owner **outside the repository and CI** (offline
media plus password manager / hardware token). Recommended: an offline certify-only primary key
with an expiring signing subkey, Ed25519 or RSA-4096, UID `gorca archive signing key
<evgeniy@nekrasov.pw>` (or a dedicated address). The public key is published as
`gorca-archive-keyring.gpg` and `.asc` in the `gorca-archive-keyring` package and at the
repository root.

```sh
# One-time public keyring files (the .gpg is what apt [signed-by=] uses; .asc is for humans):
gpg --armor --export "$FPR" > gorca-archive-keyring.asc
gpg --export "$FPR" > gorca-archive-keyring.gpg

# Sign a staging tree (existing GnuPG keyring, key ID or full fingerprint):
tools/release/sign-apt-repo.sh --repo apt --suite trixie --key "$FPR"

# Or sign from an exported private key file outside the repo:
tools/release/sign-apt-repo.sh --repo apt --suite trixie \
  --key-file /secure/offline/gorca-archive-private.asc \
  --keyring /secure/out/gorca-archive-keyring.gpg \
  --passphrase-file /secure/run/passphrase

# Verify only (e.g. after downloading staging from CI):
tools/release/sign-apt-repo.sh --repo apt --suite trixie --verify-only \
  --keyring /path/to/gorca-archive-keyring.gpg
```

Environment fallbacks: `GORCA_APT_SIGNING_KEY`, `GORCA_APT_GPG_KEY_FILE`,
`GORCA_APT_GPG_PASSPHRASE_FILE`, `GORCA_APT_KEYRING`. The script refuses a private key file
inside the repository directory, imports key files into a temporary `GNUPGHOME`, signs both
`InRelease` and `Release.gpg` with SHA-256, and verifies both signatures before succeeding
(with `gpgv` when present, otherwise `gpg` against the isolated keyring). `gpgv` is not
installed by default on some Debian 13 desktops; `gnupg` is required for signing either way.

`build-apt-repo.sh` also has an optional signing hook: if `GORCA_APT_SIGNING_KEY` or
`GORCA_APT_GPG_KEY_FILE` is set and `--no-sign` is not passed, it calls the signing script after
writing metadata. Without those variables the output is unsigned and the script prints the
owner signing command.

Key rotation: publish a new `gorca-archive-keyring` package containing old+new public keys,
announce both fingerprints in release notes, switch signatures to the new key, retire the old
key after one release cycle. A compromised key is revoked and replaced with an incident note in
`docs/decisions.md`.

## 4. Client configuration

Testers install the keyring package from the repository (or verify the fingerprint out of band)
and add:

```text
deb [signed-by=/usr/share/keyrings/gorca-archive-keyring.gpg] https://ravino.github.io/gorca/apt trixie main
# to opt into prereleases/RCs:
deb [signed-by=/usr/share/keyrings/gorca-archive-keyring.gpg] https://ravino.github.io/gorca/apt trixie preview
```

`[trusted=yes]` and `apt-key` are forbidden. `apt install gorca/preview` opts into preview;
there is no automatic channel switching.

## 5. GitHub Actions and publication flow

`.github/workflows/ci.yml` produces the Debian artifacts on `v*` tags:

- `debian-source`: builds the `.dsc`, `.orig.tar.xz`, `.debian.tar.xz` in a Debian 13
  container and uploads them.
- `debian-binary`: unpacks the source package, runs
  `tools/release/build-debs.sh --twice` from the offline vendored tree (two fresh builds,
  SHA-256 comparison gate), verifies package contents, writes `.buildinfo`/`.changes`, uploads
  `.deb`s, buildinfo, reproducibility report and logs. The helper is built in the Debian 13
  container so it links glibc 2.39 (not the newer Ubuntu runner glibc).
- `lint`: runs `lintian --fail-on error --show-overrides` on the `.deb`s and always uploads
  the log (`debian/piuparts.conf` is prepared for the owner's clean-chroot/container
  install/purge/upgrade run; CI does not run piuparts, see `debian.md` §4). No unverified
  clean claim is made.
- `apt-repo`: assembles `pool/`, unsigned `dists/trixie` metadata and buildinfo from the
  source/binary artifacts, verifies them with `verify-apt-repo.sh`, and uploads
  `gorca-apt-<version>.tar.gz` (staging). No signing key is present by default. When owner
  signing secrets are configured, the job exports the public keyring (`.gpg` and `.asc`) to
  the repository root (and passes it to the build), signs the tree, then verifies signatures
  with that key before packaging the tarball.
- Optional CI signing step (disabled unless the owner creates repository secrets): if
  `GORCA_APT_GPG_KEY` (private key content), optional `GORCA_APT_GPG_PASSPHRASE` and
  `GORCA_APT_SIGNING_KEY` are configured, the job writes the key to a temporary file outside
  the repository (mode 0600, removed on exit), runs `sign-apt-repo.sh --key-file`, verifies
  the signatures and includes them in the staging tarball. ADR-0012's 0.9 default is to leave
  this unset and sign locally; enabling it is an owner decision. Never commit keys, key files
  or passphrases; rotate/delete the secrets if exposed.
- `release` (tags): keeps the existing portable tarball job and additionally attaches the
  `.deb`s, `.buildinfo`, source package, `SHA256SUMS`, `THIRD-PARTY-LICENSES.html` and the apt
  staging tarball as GitHub Release assets (prerelease flag for `-rc`/`-beta`/`-alpha`).
  A pre-existing release is never overwritten.

Owner publication (recommended hosting: GitHub Pages from an orphan `apt-repo` branch):

```sh
# on the owner's offline-signing machine, outside CI
tar -xzf gorca-apt-0.9.0.tar.gz -C /secure/staging
tools/release/sign-apt-repo.sh --repo /secure/staging --key "$FPR"
# copy /secure/staging contents (pool/, dists/, buildinfo/, keyring) into the apt-repo branch
# preserving previously published packages, commit, push; Pages deploys the static tree.
```

Prune prerelease packages from the pool after a stable supersedes them; published GitHub
Release assets stay immutable. A bad package is never re-uploaded under the same version:
publish a new Debian revision (`-2`) in the same repository.

## 6. Verification performed in this slice

Using a throwaway test key (generated only in `/var/tmp`, never committed) and the five smoke
`.deb`s:

- `build-apt-repo.sh` produced `dists/trixie/{main,preview}` indices, `pool`, `buildinfo`, keyring
  copies and `Release`; `sign-apt-repo.sh` produced `InRelease`/`Release.gpg` and verified both.
- `apt-get update` in an isolated apt state directory (no live apt state, `signed-by` keyring,
  `file://` source) succeeded against the signed repository and listed
  `0.9.0~alpha.1-1` from `preview`.
- Wrong key and unsigned (signatures removed) copies both failed closed with
  `OpenPGP signature verification failed` / `repository is not signed` and exit 100.
- Signing with `--key-file` outside the repository worked and verified; a key file inside the
  repository path was refused; the passphrase-file/isolated `GNUPGHOME` path is covered by the
  script.
- Rebuilding with the same artifacts and epoch into two separate directories produced identical
  trees (diff -r empty) and identical staging tarballs (same SHA-256); `.channel-map` preserves
  component assignments across invocations.
- With the source package artifacts added to the pool, `Sources` was generated for `preview`
  with `Directory: pool/main/g/gorca`, `Section: accessibility` and correct dsc/tarball
  checksums; `apt-get update` with a `deb-src` line and `apt-get source --download-only gorca`
  in an isolated apt state directory fetched and hash-verified the `.dsc`, `.orig.tar.xz` and
  `.debian.tar.xz`.
- The same unsigned and test-key signed checks (public keyring exported into the repository
  root, signatures verified with that keyring) passed on the four-package unsigned staging
  built from the offline source package.
- Repeated on the final source build (0.9.0~alpha.1-1, full-LTO daemon, four `.deb`s plus the
  `.dsc` and source tarballs): unsigned and test-key signed staging verified, while unsigned
  `--require-signed` and a tampered `Packages` index failed closed.

Not yet verified on this host: `apt-get install`/upgrade/purge inside a throwaway Debian 13
chroot/container (piuparts), and the full owner key ceremony with the real offline key. In the
0.9.0 release (ADR-0012 r2) those remain open owner/release items: the signing key ceremony and
signed `apt-repo` branch publication are pending, piuparts has not been run locally (CI `lintian`
job and `debian/piuparts.conf` prepared), and the owner decision of 2026-12-24 moved the 0.9d4
soak/audit to backlog. Lintian 2.122 passed locally on the `.deb`s with `--fail-on error`
(warnings only; `debian.md` §4). No signed repository is claimed live; the unsigned staging
tree is attached to the GitHub release as an asset.
