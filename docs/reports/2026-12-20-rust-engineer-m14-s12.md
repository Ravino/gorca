# M14 S-1 + S-2: settings schema 4, Control1 metadata and `org.gorca.Control1` server

Date: 2026-12-20
Owner: rust-engineer
Status: implemented, not committed; gates green (see Verification).

## What landed

### S-1: config, schema 4 and control metadata

- `crates/gorca-config` (new `src/control.rs`, changes in `diag.rs`, `load.rs`, `patch.rs`,
  `save.rs`, `settings.rs`, `profiles/{edit,ext_manifest,file,mod,resolve,snapshot}.rs`):
  - `SCHEMA = 4` with pure `migrate_3_to_4` and the Base/`Apply::Restart` key
    `extensions.disabled` (default `[]`, since 4); `docs/config-reference.md` refreshed;
    fixture `tests/fixtures/v4.toml`.
  - `ControlKeyMeta` for every `SETTINGS` row (flags, bounds, max lengths, canonical options,
    localized labels/helps/sections/options) and `ExtKeyMeta` with sanitized `label`/`help`
    (control chars dropped, max 256 scalars).
  - Structured diagnostics `(code, path, args)` rendered from the `gorca-i18n` catalog;
    `crates/gorca-i18n/catalog/{en,ru}/settings.msg` (labels, helps, sections, options,
    diagnostics, errors, `cmd-settings-open`, cue labels; every row/option resolves in en+ru).
  - Session edit model: `LayerDelta.removed`, `Deltas.deleted`, pending rename `renamed` +
    `renamed_from`; fold applies removals as absent; pending renames survive `reload`, are
    re-applied to rebuilt sets and cleared by `revert` or a disk hash change; `Deltas::revert`
    clears sets, removals, deletions and renames; `Dirty` includes removals.
  - `plan_save` emits remove steps (comment preserving) and hash-checked delete steps;
    `WriteStep` gained the delete form; config task uses `O_NOFOLLOW` + profiles-dir `unlinkat`.
  - Explicit targets (`global`, `profile:<id>`), `plan_control_set`/`plan_control_reset`
    (a clean reset is a true no-op: same generation, no dirty flag), `plan_profile_*`,
    keymap bind/unbind plans, refusal codes mapped 1:1 to ADR-0011.
  - D-Bus-neutral `TriggerSpec` (≤16 triggers, ≤16 globs each, ≤256 B globs) validated through
    the existing trigger parser/KC rules and converted losslessly to/from `Trigger`.
- `xtask/src/strings.rs`: Python-aware `.py` scanner for `_()`/`t()` catalog calls, scanning
  `apps/gorca-settings`; `xtask/strings.allow` entries for the control modules.
- Tests: `crates/gorca-config/tests/control_plans.rs` (9), `tests/migration.rs` (8), config unit
  tests (176); stale schema-3 expectations in daemon `config_task.rs`/`input_file.rs` updated to 4.

### S-2: Control1 server shell

- New `crates/gorca-daemon/src/control/`:
  - `mod.rs`: `ControlConfig`, `ControlState`, `MethodSpec`, dispatch (per-caller token buckets,
    16 in-flight semaphore, deadlines 250 ms / 2 s / 10 s), auth cache, coalescer, `start`,
    `StartOutcome`, `wire_control` (off in shadow mode or without a session bus; `DoNotQueue`,
    logs once and keeps running when the name is owned).
  - `wire.rs`: the eight interfaces (`org.gorca.Control1` root + `Settings`, `Profiles`,
    `Dictionaries`, `Symbols`, `Speech`, `Commands`, `Extensions`) at `/org/gorca/Control1` on
    a dedicated session-bus connection; `Version = 1`; `Changed(as)` content-free coalesced
    (100 ms union) and `PropertiesChanged` for `Dirty`/`UiLanguage`; all reads from cells,
    all writes pre-validated with S-1 plans and forwarded as `ControlMsg::Control` with a
    bounded reply; safe mode allows reads, root save/revert/reload and global L5 Set/Reset,
    refusing profile/content/extension-enable mutations with `Unavailable("safe mode")`;
    size/type caps before allocation.
  - `auth.rs`: `SystemCredentials` via `GetConnectionCredentials` on the control connection,
    fail-closed same-UID check, bounded positive+negative cache per unique name invalidated by
    `NameOwnerChanged`, pidfd kept, pid/exe/start only logged; injected `CredentialSource`
    for tests.
  - `limits.rs`: token buckets (all 100/s burst 200, mutating 20/s burst 40, GetSchema 10/s
    burst 20, viewer 1/s burst 2, global lookup 10/s burst 20), bounded caller map.
- `crates/gorca-daemon/src/lib.rs` / `wire.rs`: wiring of `ProfileCell`, effective-settings cell,
  config-task `ArcSwap<ControlReadView>`, `ChangedNotifier` and `wire_control`.
- `crates/gorca-core`: `ControlMsg::Control`, `ControlRequest`, `ControlOp`, `ControlReply`,
  `ControlWireDiag`; Reader placeholder answers `Unavailable` until S-3.
- Tests: `crates/gorca-daemon/tests/control_server.rs` (13) on a per-test private `dbus-daemon`
  with a unique config under `CARGO_TARGET_TMPDIR`, killing only its own child; unit tests in
  `control/tests.rs`, `auth.rs`, `limits.rs`. Coverage: real `SystemCredentials` same-UID allow;
  injected foreign/missing UID refusal and caching; rate busy; 17th in-flight Busy + permit
  release; held reader 250 ms Timeout + dropped reply sender; size/type caps and wrong-type
  diagnostic; Dirty/UiLanguage coalescing and no duplicate Changed; name-owned fallback;
  shadow/no-session gate; safe-mode matrix; Save/Revert/Reload/Set/Reset/Extensions.SetEnabled
  forwarding through a fake reader; SetSafeMode marker + Restart stopping the runtime;
  introspection XML compared field-by-field with `apps/gorca-settings/org.gorca.Control1.xml`;
  Python/Gio client smoke (Ping, GetSchema, GetEffective, Dirty, Invalid error, Changed signal).

## Verification

All commands ran with `. ./env.sh` and `CARGO_TARGET_DIR=/tmp/m14-s12-target`.

- `cargo fmt --all` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test -p gorca-config -p gorca-i18n -p gorca-core -p xtask` — config 176 + 9 + 8;
  i18n 28; core 1305 (6 ignored) + pipeline 7 + pointer 8; xtask 70.
- `ulimit -r 0; cargo test -p gorca-daemon --lib` — 167 passed. (`ulimit -r 0` is required in
  this shell because `ulimit -r` is 95; without it the pre-existing topology test
  `a_missing_rtkit_does_not_stop_the_arm` succeeds at `SCHED_FIFO` instead of refusing.)
- `tools/private-session.sh --no-display -- /tmp/m14-s12-target/debug/deps/control_server-... --test-threads=1`
  — 13 passed.
- `cargo run -p xtask -- deps` — ok (47 workspace crates, 329 packages; environment, entry,
  strings, legacy, host-feature and secret rules pass). `xtask strings` — 665 literals, 171
  allowed. `xtask legacy` — ok.

## Remaining for later slices

- **S-3:** Reader `ControlMsg::Control` receiver (handler at `gorca-core/src/commands/handlers.rs`
  answers `Unavailable`); real snapshot/save/revert/reload execution, content-edit queue and
  speech playback/preview.
- **S-4:** dictionary/symbol/rule/keymap writes and import/export (currently pre-validate then
  `Unavailable`), `Dictionaries`/`Symbols` lists are read-view placeholders, `Extensions.List`
  name/version are id/empty placeholders, config-task content-edit queue.
- **S-5:** speech viewer fd and real voice inventory (`Speech.Voices` lists configured voices
  only, `complete = false`).
- **S-7:** `gorca ctl` CLI and e2e acceptance.

## Notes / risks

- `SafeMode` is fixed for a run by ADR-0011 (`SetSafeMode` takes effect on `Restart`), so no
  live `PropertiesChanged` for it is observable on this connection; `Dirty`/`UiLanguage` are
  tested.
- Real cross-UID refusal is covered with the injected credential source; the real bus path is
  tested for the same-UID allow with `SystemCredentials` (dbus-daemon `GetConnectionCredentials`
  round-trip).
- The Python smoke depends on `/usr/bin/python3` with PyGObject, guaranteed by this project's
  environment.
