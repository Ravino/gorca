# Publish gorca v0.1.0

Date: 2026-12-20 (UTC)
Role: release-engineer

## Summary

Published the first public release of gorca from a sanitized public history on top of the
public `main` base `3fe6ed00`. The public tree passed the pre-publish audit before push; no
private tooling, agent configuration, private plugins, tokens or personal paths were included.

## Release identity

- Tag: annotated `v0.1.0`, tag object `85b61de4c1cfa928df730375b5fb0f20d934268b`,
  peeled commit `d1f679ebc8f0aab21080e6a270a7dddba8dabae2`
  (`fix(release): restore executable bit on build-portable.sh`).
- Release: https://github.com/Ravino/gorca/releases/tag/v0.1.0
- Published: 2026-12-20T23:30:53Z, non-draft, non-prerelease.
- History: clean component-grouped public commit series ending at `d1f679eb` on public `main`.

## Assets

| Asset | Size (bytes) |
|---|---:|
| `gorca-0.1.0-linux-x86_64.tar.gz` | 11,532,696 |
| `gorca-0.1.0-linux-x86_64.tar.gz.sha256` | 98 |
| `MANIFEST.txt` | 1,372 |
| `SHA256SUMS` | 16,097 |

- `gorca-0.1.0-linux-x86_64.tar.gz` SHA-256:
  `ab97b0000f681098582008a51ee21008a680303fcff23b81e8bf2d2fec680125`
- Bundle: static musl x86_64 binary, UPX 4.2.4 `--best --lzma`, `MANIFEST.txt`,
  `SHA256SUMS`, install script, extensions and sounds.

## Verification

- Pre-publish audit PASS (sanitized clone).
- Release assets re-downloaded and checksum-verified; archive checksum and every entry in
  `SHA256SUMS` checked.
- Scratch install/verify/uninstall from the release archive.
- Tag CI run `50694570890`: Check job `success`; release job cancelled after the check so the
  manually uploaded, checksum-verified bundle would not be replaced by a differently built one.
  The published v0.1.0 assets therefore remain unchanged at the SHA-256 above.

## Notes

- Public CI required the timing-sensitive slow-runner handling and later release-runtime fixes;
  those landed on public `main` and in v0.1.1. v0.1.0 assets were intentionally kept as-is.
