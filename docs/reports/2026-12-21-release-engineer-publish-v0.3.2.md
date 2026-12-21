# Publish gorca v0.3.2

Date: 2026-12-21 (UTC)
Role: release-engineer

## Summary

Published the 0.3.2 patch release with the Block 0.3.0 r3 review fixes (R3-M1, R3-S1, R3-S2,
R3-S4, R3-S6) and test-only reliability fixes (plugin-host watcher settle wait, daemon rtkit
child, b1_ic liveness, X-5/X-6 fixture/speech wait). Public history was built as five sanitized
atomic commits on top of public `main` `f7cdcedb` (v0.3.1), audited PASS, pushed non-force, tagged
annotated `v0.3.2`, and published with downloadable portable assets. v0.3.0 and v0.3.1 tags and
releases were left untouched. No live session or service was touched.

## Release identity

- Local `<repo>` main (`5f619760` release commit on top of `6c9903db` v0.3.1):
  1. `4ebdc548` `fix(plugins): fail closed on parent-absent replies and stale row attributes (R3)`
  2. `63d69ae7` `test(plugin-host): wait for watcher settles without draining them`
  3. `68d21491` `test(daemon): make rtkit and liveness tests host-independent`
  4. `e12d7c94` `docs(reports): record 0.3.0 R3 review, fixes, watch flake and 0.3.1 publish`
  5. `5f619760` `chore(release): 0.3.2`
- Public `main`: `5c84cd45304cfe9003225717e4f2b9f1a15a155e`, tag object
  `a3e5b30da9b590c96699fd95bb8376eab8131a6c` -> commit `5c84cd45` (annotated `v0.3.2`).
- Release: https://github.com/Ravino/gorca/releases/tag/v0.3.2
- Published: 2026-12-21T12:16:33Z, non-draft, non-prerelease.
- Commit series on public `f7cdcedb`:
  1. `8464e9a5` `fix(plugins): fail closed on parent-absent replies and stale row attributes (R3)`
  2. `5a6fe95c` `test(plugin-host): wait for watcher settles without draining them`
  3. `8c78ac50` `test(daemon): make rtkit and liveness tests host-independent`
  4. `c4d99118` `docs(reports): record 0.3.0 R3 review, fixes, watch flake and 0.3.1 publish`
  5. `5c84cd45` `chore(release): 0.3.2`
- Author/committer/tagger for all: `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`; no AI attribution.

## Release preparation changes

- Version bumped to 0.3.2 in `Cargo.toml` and all 48 workspace package entries in `Cargo.lock`
  (`cargo metadata --offline --no-deps --locked` confirms 48/48 at 0.3.2); standalone
  `tests/ext-hostile/Cargo.lock` refreshed to `gorca-ext-api`/`gorca-i18n` 0.3.2.
- `CHANGELOG.md` 0.3.2 section and version links; `README.md`, `README.ru.md`, `docs/status.md`,
  `docs/plan/phase-3.md`, `docs/user-guide/install.md`, `docs/release/portable.md`,
  `docs/adr/0031-local-third-party-plugins.md` (12g/12h notes) and `docs/decisions.md` refreshed.
- Public tree sanitization preserved existing public replacements (`local-project-instructions.md`,
  `<repo>`) in patched docs; the new `2026-12-21-release-engineer-publish-v0.3.1.md` report was
  sanitized (host checkout path replaced with `<repo>`, agent-config path references neutralized).

## Fixes in 0.3.2

- R3-M1: snapshots without `PropMask::PARENT` (normal focus/LIGHT fetch reply) no longer erase a
  known parent; unresolved ancestry stays opaque to third-party plugins unless the announced app
  root; focus/state/present/prefetch masks request `PARENT`; connector/cache-dump foreign/cyclic
  parents drop it; plugin bridge updates watch maps before invalidating tokens.
- R3-S1: stale row attributes/`dom_id` invalidation, new `PropMask::ACCESSIBLE_ID` authoritative
  read (connector timeout/unsupported no longer authoritative, `accessible-id` event mapped).
- R3-S2: cache-dump `AccessibleId` enrichment bounded to 50 ms / 512 lookups. R3-S4 decode comment;
  R3-S6 small refresh/watch-map cleanups.
- Test-only: plugin-host watcher `drain` before change / `wait` keeps queued settle (100/100 stress
  in report); daemon missing-rtkit test re-execs under `prlimit --rtprio=0`; `b1_ic` disables the
  liveness watchdog around the deliberate stall; `secret_x5_x6` fixture marks `PARENT` and
  `wait_speech` removes the presentation/speech race.
- Deferred/limits unchanged from 0.3.1 (12h, pre-terminal T3 window, desktop attestation,
  G-21/G-22/G-24/G-25 partial/synthetic, RS-1 diagnostics-only, open helper wire/warm hook/ABI/
  plugin store/default scheduler).

## Assets

| Asset | Size (bytes) | SHA-256 |
|---|---:|---|
| `gorca-0.3.2-linux-x86_64.tar.gz` | 12,010,185 | `dda10f5efdff2470664256fff940eeefbaf69be393c211361f227cd5bee096a4` |
| `gorca-0.3.2-linux-x86_64.tar.gz.sha256` | 98 | `9f764bb919231367ccc14051d9ace834b5d5a6ff3c8d6932458f0c1acf5f0990` |
| `MANIFEST.txt` | 1,544 | `f0433018ea2d999a633be1b848b6950406c7c1bff74174dd0ab3af3ccb9ecd1b` |
| `SHA256SUMS` | 16,505 | `60630b662024afad542d4bae1465e4b5632ad7137e24786a80d2d54cb7051f85` |

- `MANIFEST.txt`: version 0.3.2, commit `5c84cd45304cfe9003225717e4f2b9f1a15a155e`, short
  `5c84cd45`, `commit_dirty=no`, built 2026-12-21T12:10:10Z, rustc/cargo 1.99.1, binary version
  `gorca 5c84cd45`, packed size 11,161,060 B SHA-256
  `1fb8c1620f9c528457eaa3fb202d84321f239e60632e76b87d62240342fa5232`, static musl + portable,
  UPX 4.2.4 `--best --lzma`, unpacked 47,650,016 B SHA-256
  `d99efc8637263e03aeaa356d4932e243f19021f1ffac964453ab05732d87f1d3`; extensions
  `ext-gnome-shell` 145,633 B (sha `eba3aebb...`), `ext-vte` 623,239 B (sha `86fdf9d4...`);
  `gorca.system-scopes` digest `e29bc067...` (2 files, 1,375 B), `gorca.telegram-web` digest
  `9b7f1ba0...` (4 files, 98,930 B); 71 sounds; `docs/guide/writing-a-plugin.md` and
  `LICENSE-libxkbcommon` present.

## Deviations and toolchain notes

- Working-tree `plugins/pins.txt` had a regenerated `gorca.telegram-web` digest
  `c9267ead4cd8e270952bb5ff00eaed005329e4f41aa2092466d928d005eee7cd` from a plugin build without
  the `rust-src` component in the project toolchain. Installing `rust-src` (and the musl target)
  into the project-local toolchain and rebuilding `tools/build-plugins.sh` reproduces the published
  stable digest `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`; the bogus local
  change was not committed and `plugins/pins.txt` stays at the stable pin (CI drift check and bundle
  audit both match it).
- `tests/ext-hostile/Cargo.lock` was refreshed to workspace version 0.3.2 rather than merely 0.3.1.

## Verification

- Public candidate audit: pre-publish audit with history (`--no-gates`): 20 PASS / 0 FAIL / 4
  expected WARNs (fixture password-like literals, agent-directory text in older reports, draft
  `LICENSE-EXCEPTION`, origin remote); tip-tree (`--no-history --no-gates`): 11 PASS / 0 FAIL;
  `git fsck --full --strict` clean; YAML parse of `ci.yml`/`gitlab-ci.yml` OK; `bash -n` release
  scripts OK.
- Built release artifacts from clean public candidate `5c84cd45` with `build-bundle.sh --build-only`
  (static musl + static libxkbcommon 1.7.0 + UPX, reused cached deps, target
  `/var/tmp/gorca-v032-target`, output `/tmp/gorca-v032-build`); plugin build preserved pins.
  Packaged with `--no-build --version 0.3.2`: bundle audit PASS 9/9; `install.sh --dry-run` passed
  inside packaging.
- Independent bundle verification (`/tmp/verify_bundle_v032.sh`): tarball checksum OK; extracted
  `SHA256SUMS` OK; manifest version/commit/dirty/binary identity match; ELF static-pie with no
  `PT_INTERP`/`NEEDED`; `upx -t` OK; unpacked size/SHA match manifest; `nm` has
  `xkb_context_new`/`xkb_keymap_new_from_names`; no `libxkbcommon.so` string or `GLIBC_*` symbol
  versions; `gorca --version` = `gorca 5c84cd45`; `gorca plugin pins` matches both pins; data-only
  `gorca.system-scopes` has `manifest.toml`+`scopes.toml` and no `plugin.wasm`; 71 cue sounds;
  SDK guide and libxkbcommon licence present.
- Scratch install/verify (`/tmp/gorca-v032-install`, scratch HOME/XDG/prefix/addons/sounds, no
  udev/keybinding/systemctl/sudo): `verify: ok (30 checks)`.
- XKB smoke in private D-Bus session (live env vars unset, scratch runtime/config/data): `us,ru`
  exited under `timeout -s TERM 3s` (rc 124) with no xkb warning; `us,xx` logged
  `xkbcommon: ERROR: [XKB-338] Couldn't find file "symbols/xx"` and exited rc 124 as intended.
- Re-downloaded published assets via `gh release download`: sizes/SHA match; `sha256sum -c` OK;
  downloaded tarball/`MANIFEST.txt`/`SHA256SUMS` byte-equal to local build; nested copies match;
  release body checksum and asset names verified.
- v0.3.0 tag object `b8f79b1b...` -> `312b1b55`, v0.3.1 tag object `1d31035e...` -> `f7cdcedb`,
  all four assets of both unchanged; v0.3.2 tag `a3e5b30d...` -> `5c84cd45` confirmed.

## CI

- Public `main` run `50798601892` (push `5c84cd45`): **success** — Check job passed (format,
  clippy, rules, workspace tests, tree hygiene); "Tagged release bundle" job skipped (not a tag).
- Tag `v0.3.2` run `50798605985` (push `v0.3.2`): **success** — Check job passed; "Tagged release
  bundle" job passed (it built/packaged and uploaded the 90-day workflow artifact, then kept the
  existing published release assets because `gh release view v0.3.2` already existed). No timing
  skip or test flake occurred on either run.
- Re-downloaded v0.3.2 assets after the tag run: all four sizes/SHA-256 unchanged and the tarball
  byte-equal to the locally built/verified bundle; v0.3.0 and v0.3.1 asset sizes still unchanged.
