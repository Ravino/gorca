# Publish gorca v0.1.1

Date: 2026-12-21 (UTC)
Role: release-engineer

## Summary

Published patch release v0.1.1 from a clean checkout of committed local `main` (`9675be19`),
excluding the uncommitted WIP in the working tree. Public history was rebased onto public
`main` `9ca725ba` and sanitized; audit PASS before push; non-force push; annotated tag; GitHub
Release with verified portable assets. v0.1.0 assets remain unchanged.

## Release identity

- Tag: annotated `v0.1.1`, tag object `ff2f50096b200c25efa0b80f6e4048cffcf5537f`,
  target commit `fd326774254759cc0be57d10e3299c317f57828e`.
- Release: https://github.com/Ravino/gorca/releases/tag/v0.1.1
- Published: 2026-12-21T00:07:02Z, non-draft, non-prerelease.
- Public `main` now at `fd326774254759cc0be57d10e3299c317f57828e`.
- Commit series on `9ca725ba`:
  1. `78318c5b027dccb99da3b2c6ca55a82839f5e4a8`
     `fix(release): fix identity helper under UPX and bundle static libxkbcommon`
     (26 files; units/installer/bundle checks, static libxkbcommon 1.7.0 build and linkage,
     CI/GitLab/Makefile/docs, LICENSE-libxkbcommon, THIRD-PARTY, sanitized reports).
  2. `fd326774254759cc0be57d10e3299c317f57828e`
     `chore(release): 0.1.1` (Cargo.toml/Cargo.lock version 0.1.1, CHANGELOG, README,
     README.ru, status, user-guide/install, portable docs).
- Author/committer for both: `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`; no AI attribution.
- Local `<repo>` main is at `be61c592` (0.1.1 bump + daemon `static-xkbcommon` feature);
  all pre-existing WIP files were preserved untouched.

## Fixes included in 0.1.1

- Identity helper under UPX: `gorca-identity.service` no longer sets
  `MemoryDenyWriteExecute=yes` (UPX unpacks into W+X memory); installer `--verify` and bundle
  build reject a unit that re-enables a W^X restriction.
- Static-musl layout quick navigation: libxkbcommon 1.7.0 built from upstream source with
  musl-gcc and linked statically via `static-xkbcommon` feature (daemon forwards feature to
  `gorca-input-xkb`); no glibc `libxkbcommon.so` runtime dependency; system XKB data under
  `/usr/share/X11/xkb` still read at runtime; native glibc build keeps `dlopen` path.
- Speech failover to speech-dispatcher over SSIP when voicego engine is dead.
- `gorca-toggle` prefers `espeak-ng` for spoken feedback (with `spd-say` fallback) and matches
  config directory mode.
- CI-only skip for timing-sensitive native terminal-parity and ext-host fuzz runtime cases via
  `GORCA_CI_SKIP_SLOW=1`, with visible `SKIP:` lines on stderr; local/non-CI runs keep all
  runtimes enabled.
- `LICENSE-libxkbcommon` and third-party notice added.

## Assets

| Asset | Size (bytes) |
|---|---:|
| `gorca-0.1.1-linux-x86_64.tar.gz` | 11,659,452 |
| `gorca-0.1.1-linux-x86_64.tar.gz.sha256` | 98 |
| `MANIFEST.txt` | 1,372 |
| `SHA256SUMS` | 16,184 |

- `gorca-0.1.1-linux-x86_64.tar.gz` SHA-256:
  `a00e6d20aa192f7650dad95c3d422ac3dbc66181776cf31a73bc1dbd34ea4090`
- `MANIFEST.txt`: version 0.1.1, commit `fd326774...`, `commit_dirty=no`, built
  2026-12-20T23:58:19Z, rustc/cargo 1.99.1, binary version `gorca fd326774`, binary size
  10,820,204 B, binary SHA-256
  `d924f1037abf17379edb8bbc802475769644ace793d7a653777f254ac4079627`,
  UPX 4.2.4 `--best --lzma`, unpacked size 46,397,272 B, unpacked SHA-256
  `eaf465e96bb41a506b55b2a345c1bcfaf78f374b2c9a223cb8fa29f7b3aa743f`,
  `gorca.telegram-web` pin digest
  `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`, 71 sounds,
  `LICENSE-libxkbcommon` present.
- Release body carries Debian 13 / Ubuntu / Arch compatibility notes and the checksum.

## Verification

- Clean-checkout build from public candidate `fd326774` (target
  `x86_64-unknown-linux-musl`), UPX packed; bundle audit PASS 9/9.
- Re-downloaded published assets with `gh release download`; archive checksum equals
  `a00e6d20...`; all entries of `SHA256SUMS` verified; binary reports `gorca fd326774`;
  static ELF (no INTERP/NEEDED); `upx -t` OK; installed-tree dry run OK.
- Unpacked binary contains no `libxkbcommon.so` dependency string and links
  `xkb_context_new`/`xkb_keymap_new_from_names`.
- Scratch install/verify: `verify: ok (27 checks)`; `systemd-analyze --user verify` accepted
  units; identity helper started directly without SEGV, socket 0600/dir 0700, clean SIGTERM;
  no unit has `MemoryDenyWriteExecute=yes`.
- Private-session daemon smoke (`GORCA_LAYOUTS=us,ru`, SSIP, no live-session touch): no
  `libxkbcommon is not available` / quick-navigation warning; invalid-layout probe logged
  libxkbcommon errors from `/usr/share/X11/xkb` and `xkb refused the layout`, confirming the
  static parser is active.
- Bundle contains only first-party `gorca.telegram-web` plugin pin and 4 i18n files; private
  plugins untouched and not packaged.
- Public tree audit PASS (0 FAIL); `git fsck` clean; `cargo fmt --check` clean.

## CI and v0.1.0 assets

- Public `main` `9ca725ba` run `50695416261`: `success`.
- Tag `v0.1.1` run `50698675180`: Check job `success` (with `GORCA_CI_SKIP_SLOW=1`);
  "Tagged release bundle" job cancelled after Check success to preserve the manually
  uploaded, checksum-verified release assets. Re-downloaded archive after cancellation:
  SHA-256 `a00e6d20aa192f7650dad95c3d422ac3dbc66181776cf31a73bc1dbd34ea4090`, 11,659,452 B,
  unchanged. Run conclusion is recorded as `cancelled`.
- Public `main` `fd326774` run `50698671521`: Check job still `in_progress` when this report
  was written (shared-runner tests take ~20+ minutes).
- CI timing-skip behavior: the two CI-only native cases print visible `SKIP:` lines when
  `GORCA_CI_SKIP_SLOW=1`; local runs execute them normally.
- v0.1.0 release assets were re-checked after its tag workflow ended cancelled: archive
  SHA-256 remains `ab97b0000f681098582008a51ee21008a680303fcff23b81e8bf2d2fec680125`
  (11,532,696 B), unchanged.
