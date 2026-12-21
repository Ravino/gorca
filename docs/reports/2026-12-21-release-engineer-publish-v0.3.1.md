# Publish gorca v0.3.1

Date: 2026-12-21 (UTC)
Role: release-engineer

## Summary

Published the 0.3.1 application-scope boundary/AccessibleId fixes and CI repair release from a
clean checkout of public `main` at `312b1b55` (v0.3.0). The sanitized public commit series was
audited PASS, pushed non-force, tagged annotated `v0.3.1`, and published with downloadable
portable assets. v0.3.0 and older tags/releases were left untouched. No live session or service
was touched.

## Release identity

- Tag: annotated `v0.3.1`, tag object `1d31035e10f209eb3341e727238f3954cf080363`, target commit
  `f7cdcedbeae14b608adebfd002fd9c7b16ad380c`.
- Release: https://github.com/Ravino/gorca/releases/tag/v0.3.1
- Published: 2026-12-21T08:38:49Z, non-draft, non-prerelease, name `gorca 0.3.1`.
- Public `main`: `f7cdcedbeae14b608adebfd002fd9c7b16ad380c`.
- Commit series on public `312b1b55`:
  1. `48dd9106` `test(connector-atspi): make desktop attestation tests host-portable`
  2. `eb286f6e` `ci: disable problematic third-party apt sources on runners`
  3. `1657e1bb` `fix(plugins): finish app-scope document and AccessibleId boundaries (0.3.1)`
  4. `ee164b50` `ci: keep published release assets on tag runs`
  5. `f7cdcedb` `chore(release): 0.3.1`
- Author/committer/tagger for all: `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`; no AI attribution.
- Local `<repo>` main: `182dc242`, `571cd9f0`, `0024a7ad`, `8146624b`, `6c9903db` (release)
  on top of `0ae61e3f`; local-only workspace files left untouched.
- Public history/audit: pre-publish audit PASS with history (`--no-gates`: 20 PASS / 0 FAIL) and
  tip-tree (`--no-history --no-gates`: 11 PASS / 0 FAIL); expected WARNs only (existing fixture
  password-like literals, older report agent-directory text, draft LICENSE-EXCEPTION, origin
  remote); `git fsck --full` clean. Public v0.3.0 report sanitized (no host paths or agent-dir
  references).

## Release preparation changes

- Version bumped to 0.3.1 in `Cargo.toml` and all 48 workspace package entries in `Cargo.lock`;
  `cargo metadata --offline --locked --no-deps` confirms all workspace packages at 0.3.1.
- CHANGELOG 0.3.1 section (r2 fixes, CI fixes, deferred/limits) and version links; README,
  README.ru, status, install, phase-3 ledger, ADR-0031 12h notes and portable runtime doc
  refreshed to v0.3.1.
- Tag workflow publishes only when no release exists: an existing manually verified release keeps
  its assets (no `--clobber`), so tag CI can finish green without replacing MANIFEST/SHA256SUMS.

## Fixes in 0.3.1

- Block 0.3.0 r2 review fixes (ADR-0031 12d–12g): opaque `Boundary::Document` for
  `SemRole::Document`, `DocumentWeb` and `Iframe` in core fusion and connector ancestry/subtree;
  pre-upsert opacity in `FuseWriter` so child-before-root fails closed and ancestry keeps the
  boundary row; `AccessibleId` independent of `PropMask::ATTRS` on all fetch paths and bounded
  cache dumps + real connector G-23 path; independent `GetAttributes`/`AccessibleId` graces;
  partial LIGHT replies preserve tag/class/aria_role/dom_id; polynomial desktop `Exec=`
  placeholder matcher; inert app-scope input/pass-keys; peer isolation, incremental opacity/reset
  and evidence/terminal directory tests.
- CI: Microsoft third-party apt sources disabled/removed before `apt-get update` in both check
  and release jobs (with retries); connector desktop-attestation tests discover trusted system
  fixtures dynamically and visibly skip only when the host lacks one; tag workflow preserves
  published assets; deterministic ext-host Wasm settings capability ordering test included.
- Residual limits documented in CHANGELOG/ADR-0031: pre-terminal T3 window (probe D) remains
  until 12h/SS-5; desktop attestation remains unwired (needs verified `/proc/<pid>/exe` identity
  and off-executor filesystem checks); helper wire lacks canonical path/desktop class;
  G-21/G-22/G-24/G-25 partial/synthetic; RS-1 diagnostics-only; warm hook/one ABI/plugin
  store/signing/default scheduler open.

## Assets

| Asset | Size (bytes) | SHA-256 |
|---|---:|---|
| `gorca-0.3.1-linux-x86_64.tar.gz` | 12,003,673 | `db3a03f3719b672f6f82e58ebc1c76122f36947af860375786ce7d31ea8668f9` |
| `gorca-0.3.1-linux-x86_64.tar.gz.sha256` | 98 | `480ec60ffafdd8b3c312b9097e172348a8ee892fe28d6e4da70eba6d0bda01dc` |
| `MANIFEST.txt` | 1,544 | `904aaea575276503c8beea9082b22cbd211f8ae2cab8ca19d9f893e493a516e3` |
| `SHA256SUMS` | 16,505 | `2461b9af3495273390cfc953a2cce7166c425b1fc764cd0a1d8bd214931d57a0` |

- `MANIFEST.txt`: version 0.3.1, commit `f7cdcedbeae14b608adebfd002fd9c7b16ad380c`,
  `commit_dirty=no`, built 2026-12-21T08:31:27Z, rustc/cargo 1.99.1, binary version
  `gorca f7cdcedb`, packed size 11,156,228 B SHA-256
  `dae9ba70f2edc8cc192193e93d97c447b36e58e2f77847f7695c7f88d8f9c9fd`, UPX 4.2.4
  `--best --lzma`, unpacked 47,639,480 B SHA-256
  `5b31ddfe66d5ef538001a9347bfd4ca3936009b53ca38033c1890e8478b0204b`,
  `gorca.system-scopes` digest `e29bc067...` (2 files, 1,375 B), `gorca.telegram-web`
  digest `9b7f1ba0...` (4 files, 98,930 B), extensions `ext-gnome-shell` 145,633 B /
  `ext-vte` 623,239 B, 71 sounds, `docs/guide/writing-a-plugin.md` and
  `LICENSE-libxkbcommon` present.
- Release body states static-musl + static libxkbcommon 1.7.0 + UPX, Debian 13 / Ubuntu / Arch /
  Fedora compatibility, 0.3.1 changes, deferred/limits; asset sizes/SHA and manifest commit match
  uploaded bytes.

## Verification

- Built from clean public clone at `f7cdcedb` (no `local-agent-config`/`local-project-instructions.md`), reused cached deps and
  static libxkbcommon tarball (`sha256 20d5e40d...`); bundle audit PASS 9/9; clean public clone
  remained clean.
- Independent bundle verification (`/tmp/verify_bundle_v031.sh`): archive checksum OK; extracted
  `SHA256SUMS` OK; manifest version/commit/dirty/binary fields match; static ELF no
  `PT_INTERP`/`NEEDED`; `upx -t` OK; unpacked size/SHA match manifest; `nm` has
  `xkb_context_new`/`xkb_keymap_new_from_names`; no `libxkbcommon.so` string or `GLIBC_*`
  symbol versions; `gorca f7cdcedb --version`; `gorca plugin pins` and recomputed digests match
  both pinned packages; data-only `gorca.system-scopes` package has `manifest.toml`+`scopes.toml`
  no `plugin.wasm`; 71 cue sounds present.
- Scratch install/verify with `install-dev.sh --system --prefix ... --no-udev --no-keybinding
  --no-systemctl --no-sudo`: `verify: ok (30 checks)` including both plugin pins/digests,
  embedded pins, addons permissions; identity helper started from bundle: socket 0600, runtime
  dir 0700, SIGTERM rc=143.
- XKB smoke in private D-Bus session (no live session touched): `GORCA_LAYOUTS=us,ru` produced
  no xkb warning; `us,xx` logged `xkb refused the layout`/xkbcommon errors; both timed out
  under `timeout -s TERM 3s` (rc 124) as intended.
- Re-downloaded published assets via `gh release download`: sizes/SHA match; `sha256sum -c` OK;
  downloaded `MANIFEST.txt`/`SHA256SUMS` byte-equal to local extracted copies; release body
  checksum/commit text verified.
- v0.3.0 tag object `b8f79b1b...` -> `312b1b55` and all four v0.3.0 asset sizes unchanged;
  v0.3.1 tag object `1d31035e...` -> `f7cdcedb` confirmed with `git ls-remote`.

## CI

- Public `main` run `50761955102` (push `f7cdcedb`): **success** — Check job passed
  (format, clippy, rules, tests, tree hygiene); "Tagged release bundle" job skipped (not a tag).
- Tag `v0.3.1` run `50761959914` (push `v0.3.1`): **failure in Workspace tests**; fmt/clippy/
  rules and apt setup passed (Microsoft source cleanup confirmed). `gorca-plugin-host --lib`
  failed one timing-sensitive test: `watch::tests::it_reports_trust_changes_package_edits_and_new_packages`
  panicked at `crates/gorca-plugin-host/src/watch.rs:391:33` with `timed out waiting for trust
  settle` (115 passed, 1 failed). The `Tagged release bundle` job was skipped, so published
  assets were not touched.
  - Likely test-only race: the `wait()` helper drains already-queued settle callbacks, but the
    watcher can call `on_settled` after sending `Change::Trust` and before the test calls
    `wait()`; the helper then discards the only settle and waits 5 s for another. Under runner
    load this manifests as the observed timeout (main run passed the same test). Candidate
    0.3.2 CI fix: do not discard the settle belonging to the just-observed change (or use a
    sequenced settle/count channel) and consider a longer timeout.
- Post-run re-check of v0.3.1 release assets: all four sizes/SHA-256 still match
  `/tmp/gorca-v031-dist` byte-for-byte (CI release job never ran). HOLD arrived after v0.3.1
  was published; v0.3.1 tag/release/main were left untouched thereafter.
