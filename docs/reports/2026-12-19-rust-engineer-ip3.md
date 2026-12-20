# ADR-0032 IP-3: persistent user input profiles

Date: 2026-12-19. Implementer: rust-engineer. Scope: ADR-0032 §3.1 UP-1..UP-9 and §10 slice IP-3.

## What landed

### Settings, parsing and storage (`gorca-config`)
- `crates/gorca-config/src/input_profile.rs`: `InputMode` (`pin-focus`, `addon-keys-off`),
  `ProfileKey` (`Site(origin)` / `App(identity)`), `InputProfiles` map (sorted `entries`,
  one-lookup Site/App getters), `app_key`/`app_key_owned`, strict URL origin normalisation
  (`parse_url`/`parse_origin`): scheme lower-case, host lower-case, IDN punycode per label,
  default port elided, IPv6 bracketed, query/fragment/path ignored for the key, controls,
  whitespace, credentials and forbidden host characters refused; application values are
  escaped literals (PE-6), non-empty, ≤ 512 bytes, no control characters, matched literally.
- `crates/gorca-config/src/load.rs`: `[[input.profile]]` array parser. Exactly one of `site` or
  `app` and a known `mode`; unknown keys are warnings; invalid entries are skipped with an
  error diagnostic naming only the 1-based index and reason; duplicates keep the last and emit a
  warning diagnostic naming only the index (UP-9: no host, URL or application name in any
  diagnostic).
- `crates/gorca-config/src/save.rs`: `edit_input_profiles(original, edit)` with
  `InputProfileEdit::{Set, Remove, Clear}`. Targeted `toml_edit` edit: only `input.profile` is
  touched, comments/decor and every other section keep their bytes, duplicates collapse, an
  implicit `input` table is created when absent, an empty array/table is dropped; refuses a
  non-table `input` / non-array-of-tables `profile` (`SaveError::InputProfileShape`), a newer
  schema and invalid TOML.
- `crates/gorca-config/src/settings.rs` / `patch.rs`: `report.input_profile` setting
  (`cue` default | `word` | `off`) with cycler support; `SiteAddress` gained the normalised
  `origin` field (`profiles/trigger.rs`) and `from_host_path`.
- `crates/gorca-config/src/diag.rs`: two new diagnostics, index/kind/mode only.

### Daemon writer, config task and CLI (`gorca-daemon`)
- `crates/gorca-daemon/src/input_file.rs`: shared locked editor used by both writers. Exclusive
  `flock` on `<settings>.lock` (mode 0600), read under the lock, optional content-hash check
  (ADR-0016 PE-5), pure edit, atomic replace via a sibling temp file + fsync + rename + directory
  fsync (symlink followed, permissions preserved), write skipped when the text is unchanged.
  `run_input_cmd` implements `gorca input list` (key, mode, verified/unverified; `no input
  profiles`) and `gorca input reset <key> | --all`.
- `crates/gorca-daemon/src/cli.rs` / `main.rs`: `gorca input list|reset ... [--config PATH]`
  parser, usage text and dispatch.
- `crates/gorca-daemon/src/config_task.rs`: `ConfigRequest::SaveInputProfile` runs the locked
  editor in `spawn_blocking` under `WRITE_DEADLINE`, updates the recorded hash, rebuilds the
  settings snapshot (`LoadCause::Saved`), updates `last_good` when the file is valid, answers
  `SettingsMsg::InputProfileSaved { id, outcome, profiles }` (Written / FileChanged /
  NewerSchema / Failed), and logs only `what = "input_profile_written"` (UP-9). No second
  `Loaded` message is emitted, so the toggle does not self-announce as a reload.
- `crates/gorca-daemon/src/plugins.rs`: `PluginService::declares_pass` implemented on
  `PluginRuntime` (candidate scope, matches, `input-policy` grant, non-empty pass keys and an
  `[[input]]` pass-keys row), used by the toggle to choose `addon-keys-off`.

### Core runtime (`gorca-core`)
- `crates/gorca-core/src/commands/input_profile.rs`:
  - pure UP-4 precedence table (`DecisionLayer`, `PrecedenceFacts`, `PrecedenceDecision`,
    `precedence()`; exported from the crate root) and the real scope lookup:
    `input_scope_info` (web Site origin from `doc_sites`, App verified identity or
    `name:<app>`; none for gorca modes and the gorca process), `lookup_scope`
    (Site before App, suspension only for `pin-focus`), `input_pin_for_web`,
    `input_pin_active`/`input_addon_off` (fast paths when no profiles are configured, G-P8).
  - `input_profile_after`: reconciles every message with the effective profile, enters/leaves
    pinned mode via `WebEv::Pin`/`WebEv::Unpin`, updates the grab set (pinned set or normal set),
    prunes stale suspensions, announces entry once per pinned scope under
    `report.input_profile`, silent on `addon-keys-off`, drops stale mode words.
  - `gorca+Space` (`input_pin_suspend_toggle`): suspends/re-pins a pinned scope in reader state,
    says “Pin suspended” on suspend, sticky browse for documents, normal grabs for apps, one
    `input-pinned` announcement on resume; suspension is pruned when a reload removes the entry
    or changes its mode.
  - `input.profile_toggle` (`profile_toggle`): removes an existing entry of the scope, else
    writes `addon-keys-off` when an add-on declares a pass set in scope, else `pin-focus`;
    confirmation names the site host or the app display name (+ “, all its pages” in a
    document); busy while a write is pending (10 s deadline, timeout says “settings could not
    be saved”); refusal texts; “Not available here” for no focus, gorca modal modes, the gorca
    process, secret focus (web `speakable::secret` and native snapshot/entry) and safe mode;
    nothing is written in those cases.
  - `input_profile_explain`: active profile line for the explain output.
- `crates/gorca-core/src/mode.rs` + `commands/compile.rs`: `HatchGrabs`,
  `ModeKeys::hatch`, `hatch_grabs()`, `ModeKeys::pinned_grab_set(ctx)` = gorca modifiers plus
  the non-gorca hatch chords of the current mode (gorca-modifier chords are covered by the
  grabbed modifiers).
- `crates/gorca-core/src/browse/mod.rs`: `FocusCause::Pinned`, `WebEv::Pin { doc, node, resume,
  scope }` and `WebEv::Unpin { sticky }`; `FocusIn`/`FirstUseful` take `pinned`; a pinned
  document enters `Focus { cause: Pinned }` regardless of pass rules, application containers,
  `browse.mode_default`, Escape or focus removal; announcements are muted for pinned transitions.
- `browse/commands.rs`: all web focus/loading paths pass `pinned`; `current_grabs` returns the
  pinned set in every mode while pinned (except InputHelp/PassThrough); `BrowseToggle` first
  calls `input_pin_suspend_toggle`; pass probe rejects `addon-keys-off` and pinned profiles.
- `browse/passkeys.rs`: old session toggle store removed; `web_sync_pass` silent when a profile
  turns pass sets off.
- `commands/state.rs` / `handlers.rs` / `reader.rs` / `runtime.rs` / `plugin_port.rs` /
  `directory.rs` / `app_actor.rs` / `doc_registry.rs`: snapshot map plumbing, `SaveInputProfile`
  request/answer with queue-full failure fallback, `Reader::with_plugins`, app executable
  identity recorded in the directory, document sources always read the URL/origin now (needed
  for Site keys even without site add-ons).
- `commands/table.rs` + four presets: `input.addon_keys_toggle` renamed to
  `input.profile_toggle` (same `gorca+Shift+F2` chord), help text updated.
- `commands/profiles.rs`: `set_profiles_safe_mode` sets the profiles-off flag; `profiles_announce`
  on the second press appends the input profile explain line (see deviations).

### i18n and cue assets
- `crates/gorca-i18n/catalog/{en,ru}/system.msg` and `commands.msg`: all new speech, confirmations,
  explain line, CLI output (`input-cli-*`) and the renamed command help, in English and Russian.
- `CueId::InputPinned` (`input-pinned`), `tools/gen-cue-sounds.py` generates
  `packaging/sounds/default/input-pinned.wav` (three rising notes, 185 ms, 16 358 bytes), README
  row; SSIP maps it to the existing `pisk-up.wav` icon.

### E2E expectations updated (not run)
- `crates/gorca-bench/src/e2e/m8_steps.rs` M8-IP toggle steps now expect IP-3: first press
  “Add-on keys off for 127.0.0.1”, second press “Input profile removed for 127.0.0.1”.

## Deviations / design notes
- `settings.explain_current` (ADR-0016 PE-4) does not exist in the repository; UP-7's explain
  line is provided by `Reader::input_profile_explain` and appended to `profiles.announce` when
  pressed with repeat ≥ 2. No separate command was invented.
- `[[input.profile]]` write answer is a dedicated `SettingsMsg::InputProfileSaved` carrying the
  new map instead of a `Loaded` snapshot: the toggle confirmation is command feedback, and a
  `Loaded` would speak “settings reloaded” and trigger the report cue.
- CLI text uses the catalog with its default language (CLI does not initialise a locale);
  previously raw CLI strings were allow-listed under `cli.rs`/`main.rs`. The new `input_file.rs`
  strings were moved into the catalog rather than allow-listed.
- M8-IP fixture confirmation uses the site host without the port: `ParsedUrl.host` is
  `127.0.0.1` while the origin key includes `:PORT`.
- `SiteAddress.origin` was added to share one URL normaliser between add-on site triggers and
  input profiles.

## Verification
- `cargo fmt --all -- --check`: clean.
- `cargo check -p gorca-daemon --lib` on the shared worktree: pass (after concurrent agents'
  WIP settled).
- `cargo clippy ... --all-targets --no-deps -- -D warnings` on the touched crates: blocked on
  the shared worktree by concurrent WIP lints in `crates/gorca-core/src/doc_actor/translate.rs`
  and `plugin_port.rs` (not IP-3 files) and in `crates/gorca-doc/src/web/doc.rs`. On a scratch
  copy of the workspace with only those foreign compile/lint sites patched, the same clippy run
  over `gorca-config`, `gorca-core`, `gorca-daemon`, `gorca-output-api`, `gorca-speech-ssip`,
  `gorca-i18n` passes cleanly.
- Core tests (`gorca-core --lib`): on the real worktree, the IP-3/related filter
  (`commands::tests::input_profile`, `browse::tests::input_profile_tests`,
  `browse::tests::policy_tests`, `commands::input_profile::tests`,
  `commands::passkeys::tests::g_p2_`) = 45 passed, 0 failed; G-P2 took ~81 s (10 000 random
  keymaps over the four presets, exactly modifiers ∪ non-gorca hatch chords, mandatory escape
  hatches present). Full core unit suite on a scratch copy (foreign one-line `fuse.rs` borrow
  patched in the copy only, golden fixtures copied): 1 240 passed, 0 failed.
- `gorca-daemon --lib`: 4 targeted tests pass (`input_file` x2, config-task save/reload,
  CLI parser); full lib 107 passed, 1 failed — `topology::tests::a_missing_rtkit_does_not_stop_the_arm`
  fails with `left: "fifo:15", right: "none"`, an environment/foreign test unrelated to IP-3.
- `gorca-config` (172 unit + 6 doc tests), `gorca-i18n`, `gorca-output-api`,
  `gorca-speech-ssip`: all tests pass; the private-speech-dispatcher SSIP test remains ignored
  as designed.
- `xtask`: `legacy`, `hostfeature`, `secret`, `deps` environment/entry rules pass. `xtask strings`
  passed for IP-3 files (`419 literals, 159 allowed` at that point) and now reports three
  literals from concurrent WIP (`translate.rs` “list extents”/“list churn”, `plugins.rs`
  “position({index} of {count})”), none in IP-3 files.

## Not done / open
- G-P3 (Firefox ESR `keylogger.html` private-session e2e), G-P4 (native GTK key-logger),
  G-P5 (IP-2 fixture restart with `addon-keys-off`), G-P7 (journal scan) and G-P8 (p99 lookup
  measurement) were not run. The M8-IP steps were updated but not executed.
- No live desktop or bus was touched; no private session was started.
