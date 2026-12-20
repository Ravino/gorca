# M14a profiles P7–P8: site triggers, extension schemas, `browse.mode_default`

Date: 2026-12-19. Owner: rust-engineer. Scope: ADR-0016 tail slices (site triggers, extension
schemas / data-only vendor rows, `browse.mode_default` application and save command). No commit.

## What landed

### Site triggers (P7)

- `crates/gorca-config/src/profiles/trigger.rs`: `SiteAddress::parse` turns an `http`/`https` URL
  into host + path only (ASCII-lowercased host, port and IPv6 brackets handled, query and fragment
  dropped, credentials/other schemes/control chars/overlong input rejected). `SiteFacts` matching
  was already data-only; parser and match tests added.
- `crates/gorca-core/src/doc_actor/mod.rs`: the doc actor tracks `Reset{n}`, `Hint(RouteChanged)`
  and emits coalesced `DocNotice::Site { doc, site }` only when host/path changes. A new
  navigation without a usable URL clears the site. No URL, query or fragment is logged.
- `crates/gorca-core/src/doc_registry.rs`: URL reporting (`set_report_url`) is enabled when the
  profile snapshot has a Site-trigger profile, at hub start and before each document creation.
- `crates/gorca-core/src/browse/mod.rs`, `browse/commands.rs`: `BrowseState` keeps
  `doc_sites: HashMap<DocId, SiteAddress>` and `doc_defaults: HashMap<DocId, ModeDefault>`;
  `DocNotice::Site` updates it and `Gone` cleans it.
- `crates/gorca-core/src/commands/{state,profiles}.rs`: `ProfileFocus`/`Inputs` carry host and
  path; `set_document_host` kept as the host-only entry point and `set_document_site` added;
  profile inputs sync from the focused document's site; site path affects triggers and the
  profile edit target (existing PE-1a/PE-2 routing).

### Extension schemas and vendor rows (P8)

- NEW `crates/gorca-config/src/profiles/ext_manifest.rs`: pure parser for `ext.toml` and plugin
  package `manifest.toml`: `[settings]` typed schema (`bool`, `int` with min/max, `str`,
  `str-list`, `enum`) with `profileable`/`privacy`/`default` metadata and validation, `[[profile]]`
  rows through the existing row parser/confinement/limits (PF-1, PF-4, PF-6), duplicate extension
  id conflict (first wins + diagnostic), and `parse_global_ext` validating `[ext.<id>]` values
  against the installed schema (uninstalled keys stay inactive with one diagnostic).
- `crates/gorca-config/src/profiles/file.rs`: `ExtSchema` gained metadata (`ExtKeyMeta`),
  `profileable`/`privacy`/`defaults()`/`ext_id_of_path`, longest-id handling for dotted package ids,
  and row rejection of privacy/non-profileable extension keys.
- `crates/gorca-config/src/profiles/build.rs`: `ExtLayers` + `build_layers_with` fold extension
  schema, L2 defaults, L3/L4 rows and L5 `[ext]` values into `BuiltLayers`; `build_layers` kept as
  a wrapper. `save.rs` segments extension keys by the last dot so dotted package ids write/remove
  under their own table (`[ext."gorca.signal"]`). `load.rs` leaves `[ext]` to this validation.
- `crates/gorca-daemon/src/config_task.rs`: new `ConfigSource.ext_dir`, scanned off the event loop
  with a 1 s deadline (`<name>/ext.toml`, `<name>/manifest.toml`, top-level `*.toml`; symlinks and
  devices skipped, size capped). Manifest hash participates in change detection; a failed/slow
  read keeps the last good contributions. Diagnostics join `LoadedSettings.problems`;
  `wire.rs` passes `--ext-dir` (off in safe mode).
- Core consumes the result through the normal snapshot: `ProfileSnapshot::resolve_*` gives
  `Effective.ext` values with origins; app/site edits, row toggles and saves already use the
  schema. The extension host's runtime KV is unchanged.

### `browse.mode_default` and the save command

- `browse/mod.rs`: `WebEv::FirstUseful` carries the latched default; `mode_default = "focus"`
  enters `FocusCause::Manual` at the focused node or root. `WebEv::FocusIn` carries a default that
  applies only to a document's first focus (Inactive/Loading), so later focus returns keep session
  state; role `application` keeps `FocusCause::Application`.
- `commands/profiles.rs`: `doc_mode_default` latches the resolved Doc key at first focus (app/site
  facts); `first_focus_default` latches without re-applying to later focus returns. DL-1 holds:
  new snapshots do not change an open document's latched mode.
- `browse_save_mode_default` implemented: saves the current page mode through PE-1/PE-2 (app
  profile, or site profile when the edit target is Site) and updates the focused document's latch;
  speaks `profile-mode-saved` plus the target note; "no web page is focused" outside a document.
- `commands/table.rs`: `browse.save_mode_default` moved from planned to implemented; handlers arm
  added; chord `gorca+ctrl+shift+space` added in all four presets; chord test and implemented
  command count updated. User guide, config reference, settings help, ADR errata and phase-3
  ledger updated.

## Verification

Commands run through `. ./env.sh` with `CARGO_TARGET_DIR=/tmp/gorca-target-m14a-p78`:

- `cargo fmt --all -- --check` — clean.
- `cargo clippy -p gorca-config -p gorca-core -p gorca-testkit --all-targets -- -D warnings` — clean.
- `cargo clippy -p gorca-daemon --no-deps --all-targets -- -D warnings` — clean.
- `cargo test -p gorca-config` — 154 lib + 6 migration tests pass.
- `cargo test -p gorca-testkit` — 116 passed, 8 ignored.
- `cargo test -p gorca-core --lib` — 1217 passed, 6 ignored; failures are from concurrent
  unrelated work (see below); two fuse timing tests failed once under load and pass individually.
- `cargo test -p gorca-daemon --lib config_task::tests` — 22 pass.
- `cargo run -p xtask -- legacy` — ok.
- `cargo run -p xtask -- deps` / `strings` — our rules pass; see unrelated blockers.

New tests cover: URL parsing/rejection, site match with path, doc actor Site notice (query/fragment
dropped, navigation clears), registry enabling URL reporting when a Site profile exists (including
one published after hub start), Reader site path switching and edit routing, module `mode_default`
resolution/latching, DL-1 latch with suspend and save-to-site, save command speech/target/profile
creation, pure and Reader mode-default entry paths, extension manifest schema/defaults/rows,
row rejection of voice/privacy/non-profileable keys, duplicate extension conflict, package manifest
and quoted dotted global keys, extension directory scanning (symlinks/bad manifest), daemon config
task schema+row+global values and uninstall/reinstall SG-6, and saving/removing dotted extension
keys.

## Unrelated blockers observed in the shared workspace

- `cargo clippy --workspace --all-targets -- -D warnings` fails in `crates/gorca-diag`:
  `bundle.rs:25` `0o400000` unreadable literal and `redact.rs:308` unnested or-pattern.
- `cargo run -p xtask -- deps` and `strings` fail on `crates/gorca-daemon/src/lib.rs:951`
  (`env::var_os` + literal `GORCA_TEST_NO_LIVENESS`, environment/PR-7 rules), outside this task.
- `cargo test -p gorca-core --lib` fails
  `commands::tests::every_implemented_command_does_something` on `session.safe_mode_off`
  (handler no-ops outside safe mode; introduced by concurrent work).
- `cargo test -p gorca-daemon --lib` fails `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
  (`fifo:15` vs `none`) on this host, unrelated to profiles.

## Remaining / follow-ups

- `ProfileFocus::facts` still leaves `exe` and `desktop_id` unknown, and window-title triggers have
  no input; those parts of ADR-0016 P7 remain open.
- Safe mode has no profile signal yet (`Reader::set_profiles_safe_mode`), so PC-2 stays as noted in
  ADR-0016 §10; `settings.explain_current` and PC-4 voice fallback remain.
- The config task reads `--ext-dir` as first-party (L4). Third-party package directories are not
  wired into `ConfigSource`; the parser and L3 layer semantics exist and are unit-tested.
- The extension directory is not inotify-watched; manifest changes apply on the next config reload
  or save rather than by watching the extension directory.
- A Site profile added while a document is already open does not turn URL reporting on for that
  existing source until a new document is created (new documents and hub start are covered).
- No private-session e2e was added: no existing profiles e2e harness is present in the workspace.
