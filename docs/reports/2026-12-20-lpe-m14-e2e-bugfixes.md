# M14 e2e follow-up: BUG-5, BUG-6, BUG-7, BUG-8 fixes

Agent: linux-platform-engineer. Date: 2026-12-20 (run timestamps 2026-12-19 UTC).
No commit. No live session was touched; all D-Bus/e2e runs used `tools/private-session.sh`
(unique private buses/Wayland display, only recorded process groups).

## Fixes

### BUG-5 — `Root.Save` immediately after a content edit (dropped reply / stale hash)
- `crates/gorca-core/src/commands/profiles.rs:813-829`: a `FileChanged`/`Saved` watcher reload no
  longer clears `rt.saving` / `rt.control_save` while a **Control1** save with the same id is
  in flight. The pending reply is answered when `ProfilesSaved` arrives. A stale manual
  (`CoreCmd::SettingsSave`) answer is still dropped (R-1; existing regression test preserved).
- `crates/gorca-daemon/src/config_task.rs:1949-2005`: successful content edits (`Keymap`,
  dictionary and symbol writes/imports) now reload/publish the self-written file **before**
  answering the Control1 call (`finish_content`). This makes the Reader's base/profile hashes
  and dictionary/symbol index match the file before an immediate `Save` is planned; without it
  the preserved reply came back `disk-changed` because the snapshot still held the pre-keymap
  hash. No file is written by the reload; hash-guarded `Save` semantics are unchanged.
- Regression test: `control_save_reply_survives_a_watcher_reload`
  (`crates/gorca-core/src/commands/tests/profiles.rs:958`).

### BUG-6 — speech viewer closed after 200 ms idle
- `crates/gorca-daemon/src/control/viewer.rs:184-190`: `writer` now awaits `rx.recv()` without
  the 200 ms idle timeout; only a stalled socket write (`write_all` timeout) or a full
  per-viewer queue (`fanout`) sets `overrun` and emits `closed/overflow`.
- Regression test: `idle_between_utterances_keeps_the_viewer_stream_open`
  (`crates/gorca-daemon/src/control/viewer.rs:558`): first utterance, 350 ms idle, second
  utterance delivered without `closed`/`overflow`.

### BUG-7 — profile dictionary write ignored `save-pending`
- `crates/gorca-daemon/src/control/wire.rs:721-724`: `target_save_pending` checks the full
  target id (`profile:<id>`) against `dirty_map`, whose keys are `global` / `profile:<id>`
  (`grep -n` `crates/gorca-config/src/control.rs:1372`). Applies to `Dictionaries.PutRule`,
  `DeleteRule` and `Import`.
- Regression test: `profile_dictionary_writes_refuse_with_save_pending_when_the_profile_is_dirty`
  (`crates/gorca-daemon/tests/control_server.rs:1506`).

### BUG-8 — `Profiles.Create` + `Save` wrote no file
- `crates/gorca-config/src/profiles/edit.rs:729-824`: `plan_save` iterates the union of
  `deltas.profiles`, `deltas.created` and `deltas.renamed` (empty `LayerDelta` when a created
  profile has no key delta). This also covers a pure rename with no key edits. `complete` clears
  `created` after the write, so the profile is clean.
- Regression tests: `a_created_profile_without_edits_is_written_by_save_and_cleared_on_complete`
  and `a_pure_profile_rename_without_key_edits_is_written_by_save`
  (`crates/gorca-config/tests/control_plans.rs:1268`, `:1296`).

Also fixed a clippy `collapsible_if` in `crates/gorca-daemon/src/ctl_cli.rs:179` (our S-7 file).

## Verification

- `cargo test -p gorca-config --test control_plans`: 11 passed, 0 failed.
- `cargo test -p gorca-core --lib commands::tests::profiles`: 37 passed, 0 failed.
- `cargo test -p gorca-daemon --lib control::viewer`: 6 passed, 0 failed.
- `cargo test -p gorca-daemon --test control_server`: 17 passed, 0 failed.
- `cargo test -p gorca-daemon --lib`: 181 passed, 0 failed.
- `rustfmt --edition 2024 --check` on all touched files: clean.
- `cargo clippy -p gorca-config --all-targets -- -D warnings`: clean.
- `cargo clippy -p gorca-core --lib --tests`: blocked only by concurrent `chooser/s6.rs`
  findings (14), none in our files.
- `cargo clippy -p gorca-daemon --lib --tests --no-deps`: blocked by concurrent
  `shell_policy.rs` unresolved `gorca_core::chooser` imports and the daemon was blocked at
  `ext-gnome-shell` (3 clipping findings) before `--no-deps`; our `ctl_cli.rs` finding fixed.
- `cargo run -p xtask -- deps`: exit 1 due solely to concurrent files (`rule 8` in
  `crates/gorca-core/src/chooser/s6.rs:1659,1663,1678`; strings in `chooser/s6.rs` and
  `extensions/ext-gnome-shell/src/notifications.rs`). Our files add no violations; dependency,
  entry, legacy, hostfeature and secret rules pass.

### Private-session e2e (`protocol`)

Built current working tree binary (`cargo build -p gorca-daemon --bin gorca`,
`<repo>/target/debug/gorca`); removed the dedicated `/tmp/lpe-m14-target` after targeted
tests. Root `/` had ~5.6 GB free at build time, `/tmp` had 12 GB after cleanup.

Command (per run):
```
. ./env.sh
export GORCA_BIN=<repo>/target/debug/gorca GORCA_PASSTHROUGH=GORCA_BIN
tools/private-session.sh --no-display --quiet -- \
  /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario protocol --out OUT
```

Attempts (never overwritten), under
`docs/reports/2026-12-20-lpe-m14-e2e-bugfixes-results/`:
- `protocol-run1`: PASS 177, FAIL 1, INFO 8 — BUG-6/7/8 pass; BUG-5 reply no longer dropped but
  returned `disk-changed` (stale base hash before the content-edit reload was published).
- `protocol-run2`: PASS 178, FAIL 0, INFO 8 — after `finish_content` reload-before-reply.
- `protocol-run3`: PASS 178, FAIL 0, BLOCKED 0, INFO 8 — rerun with the final rebuilt binary
  (after the `ctl_cli.rs` cleanup); all four regression checks PASS:
  - `S-3 Root.Save immediately after a content edit ... (BUG-5)` — `bind=ok save=ok reply=([],) dirty={}`
  - `S-5 viewer stream stays open between utterances (BUG-6)` — `closed=None`
  - `S-4 profile dictionary write refuses with save-pending ... (BUG-7)` — `save-pending`, `profile_written=False`
  - `S-3 Profiles.Create + Save writes the new profile file (BUG-8)` — `file_exists=True`

## Caveats / open items

- The tree was being edited concurrently by M15a/other agents during the run; the binary is a
  current-tree build, not an isolated snapshot, and scoped clippy/xtask checks hit their
  in-progress files as listed above. Re-run the full matrix after concurrent work lands.
- `Dirty` still omits created profiles (only `Profiles.List` marks `created=true, dirty=true`);
  not changed here because it was an observation, not one of the four bugs.
- Viewer redaction of secret/echo ids remains covered by core/daemon unit tests only; not
  reachable through Control1 e2e.
