# Publish gorca v0.3.0

Date: 2026-12-21 (UTC)
Role: release-engineer

## Summary

Published the 0.3.0 plugin SDK preview and application-scoped plugins release from a clean
checkout of committed local `main` (`0ae61e3f`), with the source matching the public commit
series on top of public `main` `dbd38331` (v0.2.0). The public tree was sanitized, audited PASS,
pushed non-force, tagged annotated `v0.3.0`, and published with downloadable portable assets.
v0.1.0, v0.1.1 and v0.2.0 assets remain unchanged. No live session or service was touched.

## Release identity

- Tag: annotated `v0.3.0`, tag object `b8f79b1b88208a5d9a2bf28802d262b8458b639e`, target commit
  `312b1b55c17f007388852fdb2238c8156b050694`.
- Release: https://github.com/Ravino/gorca/releases/tag/v0.3.0
- Published: 2026-12-21T07:41:08Z, non-draft, non-prerelease, marked latest.
- Public `main`: `312b1b55c17f007388852fdb2238c8156b050694`.
- Commit series on `dbd38331`:
  1. `b87b25cf` `test(ext-host): make the Wasm settings capability order deterministic`
  2. `cd29d82a` `feat: add plugin SDK preview and app-scope plugin slices (0.3.0 block)`
  3. `5717ab94` `fix(plugins): enforce app-scope document, terminal and peer boundaries`
  4. `312b1b55` `chore(release): 0.3.0`
- Author/committer/tagger for all: `Evgeniy Nekrasov <evgeniy@nekrasov.pw>`; no AI attribution.
- Local `<repo>` release commit `0ae61e3f` (`chore(release): 0.3.0`) is on local `main` on
  top of `98c6b270`; all pre-existing local-only workspace files were left untouched.
- Public history/audit: pre-publish audit PASS with history scans (`--no-gates`, 0 FAIL) and
  tip-tree audit with `cargo xtask deps` gates (`--no-history`, 12 PASS / 0 FAIL); only existing
  WARNs about fixture password-like literals, agent-directory text in older reports and draft
  LICENSE-EXCEPTION; `git fsck --full` clean; all 111 changed public files match the local release
  commits under sanitization.

## Release preparation changes

- Version bumped to 0.3.0 in `Cargo.toml` and all workspace packages in `Cargo.lock`.
- CHANGELOG 0.3.0 section; README/README.ru, status, phase-3 ledger, ADR-0026/0031 slice tables,
  config/install/release docs refreshed; schema 7 and pinned first-party packages documented.
- Release scripts updated for the data-only `gorca.system-scopes` package (`world = "data"` has
  `manifest.toml` + `scopes.toml`, no `plugin.wasm`): `tools/release/build-bundle.sh` accepts and
  verifies it, `tools/install-dev.sh` validates it, and the release bundle now includes
  `docs/guide/writing-a-plugin.md`.

## Fixes/features in 0.3.0

- Plugin SDK preview (ADR-0031 12d): `gorca plugin sdk/new/build`, standalone site/application
  scaffold, writing-a-plugin guide, no workspace-only dev flag.
- Application-scoped third-party plugins (12d–12g): identity evidence and `ScopeSpec`, `[[watch]]`
  role/accessible-id (AT-SPI `AccessibleId` to `dom_id`), AS-1..AS-5, opaque embedded-document
  (`Boundary::Document`) and connector foreign-peer (`Boundary::Peer`) boundaries, terminal
  fail-closed gates, MV-9 system-identity refusal, schema 7 `report.addon_*` notices, RS-1
  decayed activation ledger and diagnostics-only residency planner.
- System-scopes K0 data package `gorca.system-scopes` pinned in `plugins/pins.txt`; daemon
  SS-0..SS-4 classifier fail-closed; installer verifies both first-party packages.
- Review fixes M1–M3, S1–S7, N2/N4/N6 and deterministic ext-host Wasm settings capability test.
- 12h (SS-5 terminal credential entry) deferred; see CHANGELOG known limitations.

## Assets

| Asset | Size (bytes) |
|---|---:|
| `gorca-0.3.0-linux-x86_64.tar.gz` | 11,977,679 |
| `gorca-0.3.0-linux-x86_64.tar.gz.sha256` | 98 |
| `MANIFEST.txt` | 1,544 |
| `SHA256SUMS` | 16,505 |

- `gorca-0.3.0-linux-x86_64.tar.gz` SHA-256:
  `131d40e294edbab2aaabb850e9b1fe5a3e3d8cada95e112ee1b0784f32843a92`
- `.sha256` SHA-256 `ea199781b399247a45c1d0f1553e1da451b86c96037f1469e16b2bcf3db1db4a`;
  `MANIFEST.txt` SHA-256 `db250e6bb00f944ab4850fd35d8adb125036ff8af998a70c9cae42ad6d8d4300`;
  `SHA256SUMS` SHA-256 `3b23a9f890e12ebf3e4d3dc5593d6925da8e4f2c346591b10f969eb64bed4ea6`.
- `MANIFEST.txt`: version 0.3.0, commit `312b1b55c17f007388852fdb2238c8156b050694`,
  `commit_short=312b1b55`, `commit_dirty=no`, built 2026-12-21T07:31:58Z, rustc/cargo 1.99.1,
  binary version `gorca 312b1b55`, packed size 11,130,408 B, packed SHA-256
  `88a0a1e1ce41fa33257ef5799946c9fd057411f14a15a6ec22bc0b097239ec5e`, UPX 4.2.4
  `--best --lzma`, unpacked size 47,495,784 B, unpacked SHA-256
  `aa9ccb6a657f3945cec1eb02a627af7509a471648c94d4a5e7ecf81556ab2fa7`,
  `gorca.system-scopes` digest
  `e29bc0677c5ae9168853c90feadd32fd0887c845c8e599f74fd9aaa84ce08a17` (2 files, 1,375 B),
  `gorca.telegram-web` digest
  `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872` (4 files, 98,930 B),
  extensions `ext-gnome-shell` 145,633 B / `ext-vte` 623,239 B, 71 sounds,
  `docs/guide/writing-a-plugin.md` and `LICENSE-libxkbcommon` present.
- Release body states Debian 13 / Ubuntu / Arch / Fedora compatibility, static musl + static
  libxkbcommon + UPX packaging, the 0.3.0 changes and deferred 12h limits; bundle SHA matches
  the uploaded `.sha256` and release notes.

## Verification

- Built from the clean public commit `312b1b55c17f007388852fdb2238c8156b050694` (clone with no
  `local-agent-config`/`local-project-instructions.md`) using portable static-musl + static libxkbcommon + UPX build; bundle
  audit PASS 9/9; `MANIFEST` commit matches public tag target; public clone stayed clean.
- Independent bundle verification (`/tmp/verify_bundle_v030.sh`): archive checksum OK; all
  `SHA256SUMS` entries OK; manifest commit/version/dirty fields match; static ELF with no
  `PT_INTERP`/`NEEDED`; `upx -t` OK; unpacked SHA/size matches manifest; unpacked links
  `xkb_context_new`/`xkb_keymap_new_from_names`, no `libxkbcommon.so` string or `GLIBC_*`
  symbol versions; binary reports `gorca 312b1b55`; `gorca plugin pins` and recomputed package
  digests match both pins (`gorca.system-scopes`, `gorca.telegram-web`); plugin package set is
  only those two (data package has `manifest.toml` + `scopes.toml`, no `plugin.wasm`);
  `docs/guide/writing-a-plugin.md`, `LICENSE-libxkbcommon` and 71 WAV sounds present.
- Scratch install with `install-dev.sh --system --prefix ... --no-udev --no-keybinding
  --no-systemctl --no-sudo`: dry-run/install/verify PASS, `verify: ok (30 checks)` including
  both first-party package digests/pins and addons directory permissions; identity helper
  started from the bundle without SEGV, socket mode 0600, runtime dir 0700, clean SIGTERM
  exit 143.
- XKB smoke in a private D-Bus session (no live session touched): `GORCA_LAYOUTS=us,ru` logged
  no `libxkbcommon is not available`/`xkb refused the layout`/keysym-table warning;
  `GORCA_LAYOUTS=us,xx` logged `xkb refused the layout` / xkbcommon errors searching
  `/usr/share/X11/xkb`, confirming the static parser is active; both runs timed out under
  `timeout -s TERM 3s` (rc 124) as intended.
- Re-downloaded published assets with `gh release download`: all sizes/SHA match; `sha256sum -c`
  and extracted `SHA256SUMS` PASS; `MANIFEST.txt`, `SHA256SUMS` and `.sha256` byte-equal to
  bundle copies; release body checksum/static/Debian/Ubuntu/Arch text present.
- v0.1.0, v0.1.1 and v0.2.0 release asset sizes/digests verified unchanged after publication.
- Pre-publish audit full PASS on public clone; bundle audit PASS; `git fsck` clean.

## CI

- Public `main` run `50753300363` (push `312b1b55`): **failure in Workspace tests**
  (`gorca-connector-atspi --lib`: 231 passed, 2 failed, 4 ignored; fmt/clippy/deps passed).
  Both failures were host-fixture assumptions in new desktop-attestation tests, not production
  logic:
  - `proc::tests::desktop_exec_matches_only_the_attested_program_and_arguments` (`proc.rs:1056`):
    assumed `/usr/bin/sleep` is a trusted regular root-owned system file; the Ubuntu runner image
    does not present it as trusted.
  - `proc::tests::desktop_attestation_requires_root_owned_entries_and_matching_argv`
    (`proc.rs:1169`): assumed the first `/usr/share/applications` entry with a trusted `Exec=`
    program (`python3.14`) also has a root-owned `.desktop` file that passes attestation; it
    does not on the runner.
  Fixed on local `main` by commit `182dc242` (`test(connector-atspi): make desktop attestation
  tests host-portable`): tests now discover root-owned trusted system programs dynamically, skip
  entries that are not trusted system fixtures, keep all positive/negative attestation and trust
  assertions, and emit a visible `/dev/stderr` `SKIP: ...` only if a host truly lacks a fixture.
  Verified locally: `cargo test -p gorca-connector-atspi --lib --locked` 233 passed / 0 failed /
  4 ignored; targeted desktop tests pass; `cargo fmt --all -- --check` and
  `cargo clippy -p gorca-connector-atspi --all-targets --locked -- -D warnings` pass.
- Tag `v0.3.0` run `50753304139`: **failure before code checks** in step "Install system
  packages" (`sudo apt-get update -qq`): the Ubuntu runner's preconfigured Microsoft apt source
  returned `E: Failed to fetch https://packages.microsoft.com/ubuntu/26.04/prod/dists/resolute/InRelease 403 Forbidden`
  and `no longer signed` (exit 100). All subsequent steps were skipped; the "Tagged release
  bundle" job was skipped, so the manually verified uploaded assets were not touched. Fixed on
  local `main` by commit `571cd9f0` (`ci: disable problematic third-party apt sources on
  runners`): both check/release apt steps disable Microsoft `.list`/`.sources` files (and remove
  Microsoft lines from `/etc/apt/sources.list`) before `apt-get update`, with apt retries;
  workflow YAML and both embedded shell scripts validated locally. The failed v0.3.0 run and its
  published tag/release were left untouched; both fixes go into 0.3.1.
