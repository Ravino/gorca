# Gate cleanup note (rust-engineer)

Date: 2026-12-19/20. Scope: uncommitted M15a S-4/S-6, ADR-0029 and M14 tree. Test/lint fixes
only, no product behavior change, no commit, no live-session access. Dedicated target
`/tmp/gorca-gate-clean` (debuginfo/incremental off) was used and removed.

## Fixes

- `crates/gorca-core/src/chooser/s6.rs`
  - Exhaustive `ReaderEffect` matches for speech extraction (`speech_intent` helper) instead of
    wildcard arms (fixes `wildcard_enum_match_arm` in `speaks` and two CH4 `find_map`s).
  - `Stats` fields renamed `p50`/`p99`/`p999`/`min`/`max` (fixes `struct_field_names`); emitted
    `S6|row|...` keys are unchanged.
  - Method references for `Chooser::{cursor,phase,malformed_pages,stale_dropped}` (redundant
    closure), explicit semicolon in one match arm, `en == c.help` (`op_ref`).
- `crates/gorca-core/src/plugin_port/tests.rs:1727`: `map_idx` keeps `Option<u64>` to mirror
  `PluginBridge::groups_for`'s fallible map; added a justified `#[allow(clippy::unnecessary_wraps)]`
  with a comment.
- `crates/gorca-daemon/tests/control_server.rs:1509`: `ControlReadView` built with struct-update
  syntax instead of field reassignment after `Default::default()`.
- `xtask/strings.allow`: whole-file `crates/gorca-core/src/chooser/s6.rs | *` entry (test-only
  module: S-6 metric lines, localized speech read-backs and assertion messages are not messages).
  Rule check unchanged.
- `xtask/src/envrule.rs`: added the test-only `chooser/s6.rs` to `EXEMPT` with a comment; the
  three private-session `env::var`/`var_os` checks are test-runner inspection, not product reads.
- `tests/ext-hostile/src/lib.rs:9`: raw wasm import module `gorca:ext/host@0.4.0` ->
  `gorca:ext/host@0.5.0` to follow S-4's WIT bump. This was the only cause of the `hostile` test
  link failure (`failed to resolve import gorca:ext/host@0.4.0::speak`).

## Verification

- `cargo fmt --all -- --check`: pass (after all edits).
- `cargo clippy --offline --workspace --all-targets -- -D warnings`: pass, exit 0.
  (`tests/ext-hostile` is a separate manifest, not a workspace member.)
- `cargo run -p xtask -- deps`: pass; dependency rules ok (47 crates, 329 packages), environment
  rule ok, entry rule ok, strings ok (1075 literals, 206 allowed), legacy ok, host feature ok,
  secret rule ok.
- `cargo test --offline -p gorca-core --lib` (`ulimit -r 0`): 1403 passed, 0 failed, 6 ignored,
  66.69s.
- `cargo test --offline -p gorca-ext-host` (`ulimit -r 0`): all suites pass (lib 36, backstop 4,
  chooser_port 8, core_path 2, ext 28, fuzz 4, hostile 2, s4_chooser 2, shipped 1, term 7).
- `cargo test --offline -p gorca-daemon --lib`: 184 passed, 0 failed.
- `cargo test --offline -p gorca-config`: 178 + 11 + 9 passed, 0 failed.
- `cargo test --offline -p gorca-plugin-host`: all suites passed (98, 4, 3, 2, 1 ignored, 12, 3,
  25).
- `S6_FIX_OVERLAY_DIR=/tmp/lpe-s6-overlay tests/chooser/run_s6.sh`: exit 0, all 35 matrix rows
  PASS, 59 tests passed, 0 failed. Attempt preserved at
  `docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-181229-2619449/`.
  Snapshot was `git archive HEAD` + current `chooser/s6.rs` (sha256
  `3f976e74a4e0ec7f5a1f6bbcccc9ce58caf374eebcb75ae4a68ca31514901f12`) and current
  `ext-host/tests/chooser_port.rs` (sha256
  `47143a96dcfd0b4cb2bb9c5cf3625ae03c52aa02b530a20f2cd02feaa6957cbc`) + the existing 10-file
  `/tmp/lpe-s6-overlay` (hashes in the attempt's `overlay.sha256`).

## Remaining / risks

- The S-6 runner snapshots HEAD plus overlay, not the whole uncommitted S-4/ADR-0029 worktree;
  full worktree S-6 tests ran under the normal `gorca-core --lib` suite (not in a private session,
  so the private-session isolation check was skipped there).
- `tests/ext-hostile/src/lib.rs` has pre-existing rustfmt differences and is not part of the
  workspace `cargo fmt`; only the WIT module line was changed.
- `hostile.rs`, `shipped.rs`, `common/mod.rs` still build wasm components into repo-root
  `target/ext-wasm`; monitor root disk before rerunning them.
