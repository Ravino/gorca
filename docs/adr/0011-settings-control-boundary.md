# ADR-0011: Settings control boundary (`org.gorca.Control1`) and settings app

- **Status:** Proposed (2026-12-19). Owner: architect. Milestone **M14** (`docs/plan/phase-3.md`,
  0.2 Alpha 2 in `docs/reports/2026-12-18-architect-anamnesis-roadmap.md`). No owner question blocks
  the implementation; the GUI stack confirmation in §7 is the only preference question.
  Implementation status (2026-12-21): S-0 activation spike and ShellHelper v3 `ActivateApp` done,
  S-6 `gorca-settings` implemented (`docs/reports/2026-12-19-python-engineer-m14-s6-gui.md`,
  `docs/reports/2026-12-19-lpe-m14-s0-activation-spike.md`); S-1/S-2 landed
  (`docs/reports/2026-12-20-rust-engineer-m14-s12.md`); S-3/S-4/S-5/S-7 landed
  (`docs/reports/2026-12-20-lpe-m14-s3457.md`), with e2e protocol 181 PASS and GUI scenarios
  passing (`docs/reports/2026-12-20-test-engineer-m14-e2e-rerun.md`) and BUG-5..8 fixed
  (`docs/reports/2026-12-20-lpe-m14-e2e-bugfixes.md`); Block 7 restored the safe-mode global write
  path per §2.9 and made content-edit reloads silent (CTL-4)
  (`docs/reports/2026-12-21-rust-engineer-block7-fixes.md`). S-8 (review/acceptance) is pending;
  the live session still needs the helper `activate`/`clipboard` allow-list and a real ShellHelper
  smoke test.
- **Date:** 2026-12-19
- **Deciders:** architect; owner sign-off on this draft.
- **Supersedes:** where they differ, the outline in `docs/plan/phase-3-features.md` §11 (typed
  signatures instead of bare `a{sv}`, explicit edit targets instead of focused-app inference,
  `Pins` instead of `SetManual`, fd export direction, plugin scope, and the GUI language choice)
  and the `gtk4-rs` toolkit wording in `docs/plan/phase-3.md` M14 (the toolkit is GTK4 +
  libadwaita; the binding language is §2.7).
  **Refines:** ADR-0005 §6.3/§7.6 (single writer, explicit save, `ArcSwap` cells), ADR-0010
  (catalog ids and the known gap for settings labels and diagnostics), ADR-0013 (safe mode,
  diagnostics bundle, restart exit 75), ADR-0016 (layers, profiles, explicit targets, PK-1,
  vendor rows are data only), ADR-0017 (dictionaries, symbols, cues; CLI and file formats),
  ADR-0031 TP-5 (plugin trust stays with `gorca plugin`), ADR-0032 (input profiles are not
  edited by Control1 in M14), ADR-0033 (cues go through the speech server only).
- **Related:** `docs/plan/phase-3.md` M14 and §2.1 gate G1; `docs/plan/phase-3-features.md` §11;
  `docs/platform/org.gorca.ShellHelper.md` (peer-check pattern);
  `tools/private-session.md`; `docs/config-reference.md`; `docs/user-guide/profiles.md`;
  `docs/reports/2026-12-19-architect-m14-plan.md` (slices); owner decisions in `docs/decisions.md`
  (no backward compatibility, plain-binary 0.1 distribution, no soaks, speech-dispatcher first).

## 0. Changelog

| Date | Change |
|---|---|
| 2026-12-19 | First draft (Proposed): `org.gorca.Control1` session-bus control boundary owned by the daemon, typed interfaces with explicit targets and session deltas, same-UID peer checks, bounded queues/rates/deadlines, fd-based dictionary import/export and speech-viewer stream, Python + PyGObject GTK4/libadwaita `gorca-settings` client generated from the schema, `gorca ctl` CLI parity, slices S-0..S-8. |

## 1. Context

Verified on the working tree before M13 merges (2026-12-19; M13/ADR-0017 is in flight and bumps
the settings schema to 3):

- **Settings are data with one writer.** `gorca-config` is pure: `SETTINGS` rows, `KeyId`,
  `Value`, `SettingsPatch`, `ProfileSnapshot` with layers L0–L6 and per-layer session deltas
  (`crates/gorca-config/src/profiles/snapshot.rs`), `plan_edit`/`plan_save` with PE-6 naming and
  hash checks (`profiles/edit.rs:269,645`), `save.rs` (`set_keys`, `remove_keys`,
  `set_profile_enabled`). The daemon's config task is the only file writer, watches the files
  and publishes `ArcSwap` cells (`crates/gorca-daemon/src/config_task.rs:1097,1187`). The Reader is the
  single writer of `ProfileSnapshot`, the effective `Arc<Settings>` and the edit deltas
  (`crates/gorca-core/src/commands/profiles.rs`, `runtime.rs:567-572`); `Core::profile_cell()`
  already exposes the snapshot outside the Reader.
- **Reading state without the Reader is possible.** `ProfileSnapshot::focus_key_for` and
  `resolve_focus` are public (`profiles/resolve.rs:276,287`); `Effective` carries `origin:
  Box<[LayerRef]>` and extension entries (`resolve.rs:46-70`); `FocusFacts`, `Trigger`,
  `AppMatcher`, `ContextSet` are public (`profiles/mod.rs:35-46`). Read-only queries can be
  answered from `ProfileCell` and the config task's view without waking the Reader.
- **No control surface exists.** There is no `org.gorca.Control1` object; no process can change a
  running daemon's session deltas, list the schema, resolve a value with its origin, preview a
  voice, list cues, or tail speech. The CLI is offline-only: `gorca config|plugin|diag|input|
  safe-mode` (`crates/gorca-daemon/src/cli.rs:356,1051`), plus `gorca dict` from M13.
- **No settings app.** `gorca-settings` does not exist. Settings diagnostics and `print-default`
  text are English literals (`crates/gorca-config/src/settings.rs` DESCRIPTION table, `load.rs`);
  ADR-0010 records that the settings app (M14) owns their localisation. There is no per-key
  label/help lookup and no schema introspection.
- **Not every exposed item has an API yet.** `SpeechClient` has no voice inventory
  (`crates/gorca-output-api/src/speech.rs:253-275`); both servers accept `LIST SYNTHESIS_VOICES`
  (`docs/platform/voicego-protocol.md:108`), about 14.8k lines for espeak-ng. Cue kinds and
  `theme_names()` are being added by ADR-0017 (`CueId` has five variants today). The speech
  history ring exists in the Reader (`crates/gorca-core/src/quick.rs:21,80-124`) with a secret/echo
  filter in `after_message` (l.352-413), but the speech lane has no observer and the only log is
  an in-memory presentation ring for diagnostics (`present/log.rs`). Extensions have a schema
  parser in manifests (`profiles/ext_manifest.rs:68`); there is no enable/disable key for WASM
  extensions (`ExtHost::builder().skip(name)` is the existing hook, `wire.rs:338,365-368`); third-party
  plugin trust/enable is CLI-owned by design (ADR-0031 TP-5).
- **Runtime and packaging facts (measured 2026-12-19).**
  - The daemon runs as a hardened systemd user unit: `ProtectSystem=strict`,
    `NoNewPrivileges=yes`, `StateDirectory=gorca`, `ConfigurationDirectory=gorca`,
    `CacheDirectory=gorca` (`contrib/systemd/gorca.service`). Configuration writes are writable
    under `~/.config/gorca`; `~/.local/share` is not, so plugin packages remain read-only to the
    daemon.
  - The offline cargo registry (`~/.cargo` under `.toolchain`, 327 crates) contains **no**
    `gtk4`, `libadwaita`, `glib`, `gio` or `gdk` crates; `pkg-config gtk4` and
    `libadwaita-1` are not installed. The GTK4/libadwaita Python bindings are installed
    system-wide: `/usr/bin/python3` imports `Gtk 4.18.6` and `Adw 1.7.6` (`python3-gi 3.50`,
    `gir1.2-gtk-4.0`, `gir1.2-adw-1` on Debian 13). GTK4 apps are already driven in the private
    headless session over AT-SPI (`tests/harness/c1a_gtk4.py`) and by the Mutter RemoteDesktop
    virtual keyboard (`tests/shell/p1_wired.py:156-170`).
  - zbus 5.19 supports Unix fd passing (`zvariant::OwnedFd`, handshake `cap_unix_fd`),
    `org.freedesktop.DBus.GetConnectionCredentials` (`ConnectionCredentials::unix_user_id`,
    `process_fd`, `process_id`; zbus 5.19 `src/fdo/dbus.rs:150-210,320`) and
    `RequestNameFlags::DoNotQueue`.
  - `gorca+ctrl+comma` is unbound in all four presets (`crates/gorca-config/presets/*.toml`).
- **Requirements and owner constraints.** Changes must apply live, be saved explicitly, and be
  usable without a text editor; the settings app must itself be screen-reader usable (gorca or
  any AT-SPI reader), keyboard-only, with no pointer-only interaction; plain-binary 0.1
  distribution (`/usr/local/bin/gorca`, no apt repository); no backward-compatibility obligation;
  no telemetry or network (PR-8); every user-facing string through a catalog (PR-7); every
  persisted format versioned and migratable (PR-9); a feature that can silence the user ships its
  escape (PR-12); every IPC call has a deadline and a frozen client must not affect reading
  (CLAUDE.md, gate G1: change applied + spoken/announced ≤ 50 ms wall, daemon L1 unchanged while
  the GUI is stopped).

### 1.1 Prior art and its failures

| System | What it does | Lesson for gorca |
|---|---|---|
| Orca | Preferences are a GTK dialog inside the reader process; settings are GSettings/dconf layered app → profile → default (`refs/orca/src/orca/gsettings_registry.py:923-985`); profiles are loaded from that dialog; keymap is Python (`*_command_definitions.py`). | In-process UI dies with and can block the reader; a dconf schema is not hand-editable and needs compiled schemas installed (rejected by ADR-0005 U-4). Keep the UI a separate process and the files the source of truth. |
| NVDA | In-process modeless settings dialog; add-ons inject settings panels as Python subclasses of `gui.settingsDialogs.SettingsPanel` (`docs/reports/addon-platform-architecture.md:56`, `refs/nvda/source/gui/settingsDialogs.py:515-522`); profile triggers are suspended while NVDA's own dialogs are focused (`appModuleHandler.py:425-434`); edits go to the top profile (`config/__init__.py:478-480`). | Untrusted add-on code in the reader's UI is both a stability and a security problem; add-on settings must be **data** (schema) rendered by our own UI. In-process dialogs block focus and need trigger suspension; gorca's settings app is an ordinary application, so no trigger suspension is needed. |
| GNOME Settings / libadwaita | `AdwPreferencesWindow` with adaptive pages, search and accessible rows; launched from the Shell with an activation token; `AdwAlertDialog` is an alert-dialog child of the same toplevel, not a separate surface (`docs/reports/2026-10-14-adr0006-platform-checks.md:45`). | Use libadwaita page/row widgets for native AT-SPI exposure. Flat review in the settings app sees a dialog subtree inside one window; tests account for it. Wayland focus needs an activation path (spike P-13). |
| AT-SPI2 / GSettings / D-Bus config services | AT-SPI is a cross-process event/action bus reachable by every sandboxed app; D-Bus services on the session bus are reachable by same-UID peers and through `xdg-dbus-proxy` allowlists. ShellHelper checks peer credentials (pidfd, exe, cgroup) because it moves the pointer and captures the screen (`docs/platform/org.gorca.ShellHelper.md:45-53`). | Do not put control on the a11y bus. A dedicated session-bus name, not in any sandbox allowlist, with same-UID verification. ShellHelper's allowlist is about compositor privileges; settings files are already user-owned, so same-UID is the boundary (explained in §2.2). |
| AccessKit / Newton | Consumer-side presentation only; no settings concept. | Not applicable; no new wire format is invented. |
| VoiceOver | Settings live in the system settings app and Activities bundle settings per app/site. | Confirms an out-of-process settings client; gorca's files remain the store. |
| Odilia | `config` crate layering in a TOML file; no settings app. | Confirms TOML as the store; the missing piece is a control surface with live state. |

`refs/` was offloaded on 2026-12-19; the `refs/...` paths above are the citations recorded in
ADR-0005 §1.2, ADR-0016 §1.1 and `docs/reports/addon-platform-architecture.md:56`.

## 2. Decision

### 2.1 One boundary, one writer per state cell

1. **`org.gorca.Control1` is the only live control boundary.** It is owned by the running
   `gorca` daemon on the session bus at `/org/gorca/Control1`. The GUI (`gorca-settings`), the
   live CLI (`gorca ctl`) and any future helper are clients of this one interface. There is no
   second control mechanism (no sockets, no file polling by the GUI, no a11y-bus extension).
2. **Writes keep the existing owners.** The control task never writes a file itself and never
   mutates the Reader's snapshot. Settings/profile mutations go to the **Reader** as
   `ControlMsg::Control(ControlRequest)` and are answered through a bounded reply channel (R3:
   the Reader never awaits, the reply is a message). `Save`, `Revert`, `Reload` and profile
   CRUD run through the Reader's existing snapshot/delta/save code and the config task's
   save plan (`SaveProfiles`/`ProfileSaveOutcome`); the config task stays the only file writer.
   Dictionary, symbol and keymap edits are content operations on separate files (or on
   `gorca.toml` keymap tables) that the control task sends to the config task's own bounded edit
   queue; the config task performs them with the same lock/atomic/hash discipline.
3. **Reads do not wake the Reader.** `GetSchema`, `GetEffective`, `GetLayer`, `Dirty`,
   `Profiles.List`, `Profiles.Active`, `Speech.Cues`, `Commands.List`, dictionary/symbol listings
   are answered from the published `ProfileCell`, the effective-settings cell and a config-task
   read view (dictionary/symbol/extension index), using the pure `gorca-config` and
   `gorca-speech` functions. A fold is ≤ 200 µs on the control task; nothing touches a hot lane.
4. **The daemon is the only live writer of settings files** (`gorca.toml`, `profiles/*.toml`,
   `dictionaries/*.toml`, `symbols-*.dic`). Plugin packages and `plugin-trust.toml` stay with
   `gorca plugin` (ADR-0031 TP-5); the offline CLI commands of ADR-0005/0017 remain and are the
   recovery path when the daemon is not running.

### 2.2 Transport, identity, isolation and bounds

- **Bus and name.** Session bus (`DBUS_SESSION_BUS_ADDRESS`, `Options::session_address`),
  bus name `org.gorca.Control1`, object `/org/gorca/Control1`. The daemon requests the name
  with `RequestNameFlags::DoNotQueue`; if another process owns it, the daemon logs once and runs
  without Control1 (it never steals the name, and two daemons cannot fight over the bus). The
  control connection is its own zbus connection, never the AT-SPI connector's or the input
  lane's (ADR-0001 D-3/F-3: replies must not share a socket with an event flood). Disabled in
  shadow mode (`GORCA_SHADOW=1`) and when no session bus address is known; in safe mode it is
  served read-only except global L5 (see §2.9).
- **Peer check on every method.** The server reads the sender's unique name from the message
  header and asks the bus daemon for `GetConnectionCredentials` (cached per unique name until
  `NameOwnerChanged`, negative and positive entries bounded to 512). It requires:
  - a present `UnixUserID` equal to the daemon's effective UID; missing credentials, a different
    UID, or an unreachable bus daemon **fails closed** with
    `org.gorca.Control1.Error.AccessDenied`;
  - a pidfd where the bus supplies `ProcessFD`; the pid is read from the pidfd's fdinfo and the
    pidfd kept for the connection's lifetime so a pid cannot be recycled under a cached decision;
    start time and exe (`/proc/<pid>/exe`, 50 ms deadline) are recorded for logs and diagnostics
    only, never used as an allowlist.
  - **Why no exe allowlist (unlike ShellHelper).** ShellHelper guards compositor privileges
    (pointer, pixels). Every same-UID process can already read and edit `~/.config/gorca` and
    call `systemctl --user`; a path allowlist would break scripts invoking the same `gorca`
    binary through wrappers and the Python interpreter path is shared by unrelated processes.
    The same-UID check is the trust boundary; the viewer stream and all content are opt-in and
    never cross it. Clients verify in the other direction that the name owner's UID equals their
    own (cheap consistency check; log and refuse otherwise).
- **No arbitrary code.** Every argument is validated against a closed schema: keys are
  `SETTINGS` rows or installed `ext.<id>.<key>` rows; values are typed variants; triggers are
  matchers using GL-1 globs and the NS-1 matrix; chords are parsed and checked by KC-1..KC-10;
  commands are names in the command table; dictionary rules go through the ADR-0017 parser and
  silence guard; format names are enums; ids are looked up in the listed set (`global`,
  `profile:<id>`, a listed dictionary id, a listed symbol tag, a listed extension id). No method
  takes a filesystem path from the client; no subprocess is spawned with client data; extension
  vendor rows/profiles and extension schema labels are untrusted **data** (sanitised, length-
  capped, never code, never writable through Control1). `Diagnostics` writes only under the
  state directory.
- **Bounds (hard limits, checked before allocation).** Strings: key path ≤ 128 B, target/id ≤
  160 B, name ≤ 128 scalars, chord/cmd ≤ 128 B, `lang` ≤ 35 B (BCP-47), `Preview` text ≤ 4 KiB,
  `PreviewVoice` text ≤ 256 scalars, rule pattern/replacement ≤ 1 KiB each (ADR-0017 DF-2),
  triggers ≤ 16 per profile, ≤ 16 globs per matcher, glob ≤ 256 B. Lists/keys: `keys` ≤ 1024,
  page `limit` ≤ 500, `offset` ≤ 1 000 000. FD payloads: import ≤ 4 MiB; export ≤ 4 MiB
  (memfd, sealed); JSONL viewer line ≤ 8 KiB. Concurrent viewers ≤ 4.
- **Rate limits and backpressure.** Per unique name token buckets, checked before any work:
  all calls 100/s burst 200; mutating calls (`Set`, `Reset`, `Save`, `Revert`, `Reload`,
  profile CRUD, `PutRule`, `DeleteRule`, `Import`, `Export`, `Bind`, `Unbind`, `SetEnabled`,
  `SetPin`, `PlayCue`, `PreviewVoice`, `SetSafeMode`, `Restart`, `Diagnostics`) 20/s burst 40;
  `GetSchema` 10/s burst 20; `OpenSpeechViewer` 1/s burst 2. Over the limit answers
  `org.gorca.Control1.Error.Busy` immediately; nothing queues unboundedly. Unknown peers draw on
  their own bucket before the credential lookup; one global lookup bucket (10/s, burst 20)
  protects the broker. At most 16 method calls in flight (semaphore); the 17th answers
  `Busy`. The Reader has a bounded control inbox (32); full → `Busy` reply, no state change.
- **Deadlines.** Each method is wrapped in a `tokio::time::timeout` on the control task; a
  timed-out call answers `Error.Timeout` and its future is dropped (a client that never reads
  its reply cannot hold resources). Classes: **quick** (all reads and in-memory mutations) 250 ms,
  of which the Reader round-trip must complete within 250 ms and the Reader does ≤ 50 µs of
  work; **file** (`Save`, `Reload`, `Import`, `Export`) 2 s; **diagnostics** 10 s (matching
  `BUNDLE_DEADLINE`, `crates/gorca-daemon/src/diag.rs:17-19`). Parsing, compiling, import/export,
  bundle writing and dictionary previews run on `spawn_blocking`, never on the control
  task's async worker; the Reader is never involved in file I/O.
- **Cancellation and lost replies.** A client disconnect or timeout drops the pending future;
  a mutation already applied in the Reader is **not** rolled back (it is valid user state).
  Clients therefore treat Control1 as a pull-reconciled API: no automatic retries of mutations,
  and every state change is followed by a re-read (`Dirty`, `GetLayer`, `GetEffective`,
  `Profiles.List`) driven by the `Changed` signal and the properties. `Create` and `PutRule`
  return the new id; if the reply is lost, the object is visible in the next listing.
- **Signals.** Only one content-free signal, `Changed(as kinds)`, emitted on settings reload,
  delta change, profile/extension/dictionary/symbol change, coalesced to at most one signal per
  100 ms with the union of kinds (`settings`, `profiles`, `dictionaries`, `symbols`, `commands`,
  `extensions`). No text, no values and no titles travel in signals. Properties `Dirty`,
  `SafeMode`, `UiLanguage` emit the standard `PropertiesChanged` when they change. Focus changes
  are **not** pushed: the settings app knows its own context through `GetEffective(ctx)` and
  `Profiles.Active(ctx)`.

### 2.3 Wire types and interfaces

All types are typed D-Bus signatures; **version 1 is the only version** and there is no
backward-compatibility obligation (owner 2026-12-19): an incompatible change bumps `Version` and
is shipped in the same gorca build as its clients. Values use a D-Bus `v` carrying exactly one
of `b` (bool), `x` (int64; `int`), `s` (string/enum canonical name), `as` (string list) and
`a{sb}` (map). Anonymous structs below are D-Bus structs.

```
KeyDef     = (s path, s ty, v default, a{sv} bounds, s label, s help, s section, u flags, u since)
Diag       = (s code, s severity, s path, s message)      severity: "error" | "warning"
Resolved   = (s layer, s source, v value, b dirty)
ProfileInfo= (s id, s name, s kind, b enabled, b dirty, b created, b pending_delete, a(a{sv}) triggers)
DictInfo   = (s id, s kind, s path, u rules, b writable, b active, a(Diag) diags)
Rule       = (u id, s match, s pattern, s replace, b case_sensitive, s lang)
SymInfo    = (s tag, s path, u rules, b writable, b shipped)
SymRule    = (u id, s key, s name, s level, s preserve)
VoiceInfo  = (s name, s language, s variant, s source)    source: "current"|"configured"|"backend"
CueInfo    = (s id, s name, s label, b audible)
CmdInfo    = (s name, s chord, s help, b available, b overridden)
ExtInfo    = (s id, s name, s version, s kind, b enabled, b running, a(Diag) diags)
```

- **Result convention.** Mutations return `a(Diag)` (or a value plus `a(Diag)`):

  | Codes | Meaning |
  |---|---|
  | `[]` | applied |
  | warnings only (`severity = "warning"`, e.g. `shell-conflict`, `restart-required`) | applied; the GUI shows the warning |
  | any `severity = "error"` | **nothing was changed**; `code` is the stable machine code, `message` is localized in the request's `lang` or the daemon's current UI language (`UiLanguage`), `path` names the key/file/rule |

  Stable error codes: `unknown-key`, `wrong-type`, `range`, `forbidden-layer`, `read-only`,
  `volume-floor`, `bad-trigger`, `bad-chord`, `chord-conflict`, `save-pending`, `disk-changed`,
  `newer-schema`, `parse`, `silence-guard`, `rejected-rule`, `not-found`, `not-audible`,
  `speech-off`, `restart-required`, `safe-mode`, `io`. Protocol failures (bad signature, unknown
  method, auth, rate, timeout, concurrency) are D-Bus errors under
  `org.gorca.Control1.Error.*`: `AccessDenied`, `Invalid`, `NotFound`, `Forbidden`, `Conflict`,
  `Busy`, `Timeout`, `Failed`, `Unavailable`. A diagnostic message is never logged with content
  (PR-8); codes and paths only.
- **Timeouts and `lang`.** Every human-readable string is catalog-resolved: setting labels,
  help, section titles, option labels, command help, cue labels, diagnostics. Methods with a
  `lang` parameter resolve in that language; others use the daemon's current `UiLanguage`
  (falling back to English). A missing catalog id for a `SETTINGS` row fails `cargo test`
  (§5 C4).

**`org.gorca.Control1`** (root; `/org/gorca/Control1`):

| Member | Signature | Notes |
|---|---|---|
| property `Version` | `u` (read-only) | 1 |
| property `UiLanguage` | `s` (read-only) | BCP-47 tag of the daemon catalog (ADR-0010) |
| property `SafeMode` | `b` (read-only) | ADR-0013 safe mode |
| property `Dirty` | `b` (read-only) | any unsaved delta, revert or profile deletion |
| `Ping` | `() -> u` | returns `Version` |
| `Save` | `() -> a(Diag)` | writes every dirty delta, pending key removal and pending profile deletion; reuses `plan_save`/`SaveProfiles` with hash checks, atomic rename, `.bak-vN` on migration; empty = saved |
| `Revert` | `() -> a(Diag)` | drops all session deltas, pending removals and deletions; files untouched |
| `Reload` | `() -> a(Diag)` | discards session changes and re-reads every file (existing `ConfigRequest::Reload`); returns load diagnostics (warnings are normal, e.g. a skipped bad key) |
| `SetSafeMode` | `(b on) -> a(Diag)` | writes/removes the ADR-0013 safe-mode marker; takes effect on `Restart` |
| `Restart` | `() -> a(Diag)` | replies, then exits 75 (systemd clean restart); a unitless daemon run simply ends after the reply |
| `Diagnostics` | `() -> (s path, a(Diag) diags)` | writes one redacted bundle to `$STATE_DIRECTORY/diag` (`diag::save_bundle`, rotation kept); 10 s class |
| signal `Changed` | `(as kinds)` | §2.2 |

**`org.gorca.Control1.Settings`**:

| Member | Signature | Notes |
|---|---|---|
| `GetSchema` | `(s lang) -> (a(KeyDef) keys, a(ss) sections)` | every `SETTINGS` row plus installed `ext.<id>.<key>`; `ty` ∈ `bool|int|enum|str|strlist|map`; `bounds`: `min`/`max`/`step` (`x`), `options` (`a(ss)` value + localized label), `max_len` (`u`); `flags` bits: 1 base, 2 app, 4 doc, 8 focus, 16 vendor, 32 privacy, 64 restart, 128 advanced; `since` = schema version; `section` is a stable section id (`keyboard`, `ext.<id>`) and `sections` maps those ids to localized titles |
| `GetEffective` | `(a{sv} ctx, as keys) -> a{s(ssvb)}` | key → `(layer, source_id, value, dirty)`; `layer` ∈ `default|preset|ext-default|third-party|first-party|user-base|profile`; `source_id` is the ext id, row id or profile id (empty otherwise); `keys` empty = all schema keys; `ctx` keys: `app`, `exe`, `desktop_id`, `window`, `window_kind`, `context` (FocusContext name), `host`, `path`; absent = no match; unknown ctx key → `Error.Invalid`. Folds `ProfileCell` with `focus_key_for`/`resolve_focus`; no Reader wake |
| `GetLayer` | `(s target) -> a{sv}` | own values (file ⊕ delta, pending removals applied) of `global`, `profile:<id>`, or read-only `defaults`, `preset`, `row:<id>`, `ext-defaults:<ext-id>` |
| `Dirty` | `() -> a{sas}` | target → keys with unsaved changes (set delta or pending removal); created/deleted profiles are flagged in `Profiles.List` |
| `Set` | `(s target, s key, v value) -> a(Diag)` | target `global` or `profile:<id>`; validates type, range (out-of-range is an error, not a clamp, matching `plan_edit`), PK-1 (profile keys are global-schema keys and pass the NS-1 matrix for every trigger of the profile; `Base` keys only in `global`), and the PC-1 volume floor; stores an unsaved delta on that layer, applies it live (new snapshot generation, SW-3 speech ordering), persists only on `Save`; the Reader emits no speech (no duplicate announcement: the focused control and the GUI status are the announcement) |
| `Reset` | `(s target, s key) -> a(Diag)` | drops the layer's delta for `key`; if the layer's file sets `key`, records a pending **removal** (applied live as absent from that layer, written by `Save` with `remove_keys` preserving comments) |

- **Explicit targets, not the focused app.** ADR-0016 PE-1 sends command edits to the focused
  application's profile. The settings app has focus while it runs, so PE-1 would target the
  settings app itself. Control1 therefore requires an explicit target on every write: `global`
  (L5 `gorca.toml`) or `profile:<id>` (L6). The GUI presents "Global (all apps)" and each
  profile as the edit target; creating an app profile is an explicit `Profiles.Create` with an
  App trigger. Reader commands (gorca+Ctrl+Up etc.) keep PE-1 unchanged.
- **Session deltas and explicit save.** `Set`/`Reset`/profile CRUD modify the Reader's
  `Deltas` (new sets `removed: BTreeSet<KeyRef>` per `LayerDelta` and `deleted: BTreeSet<String>`
  in `Deltas`); `Save` writes them, `Revert` clears them, and HR-4 on an external file reload
  drops the delta for keys whose file value changed. A pending removal of a key that is not in
  the file and has no delta is a no-op success. A pending delete removes the profile from the
  live snapshot at once and deletes the file on `Save` only if its hash still matches (`O_NOFOLLOW`,
  inside the profiles directory).
- **`ctx` resolution example.** `GetEffective({"app":"firefox"}, ["speech.rate"])` returns
  `("profile", "firefox-1a2b3c4d", 60, true)` when the Firefox profile's delta set it, or
  `("first-party", "gorca/vscode", false, false)` for `browse.enabled` on VS Code.

**`org.gorca.Control1.Profiles`**:

| Member | Signature | Notes |
|---|---|---|
| `List` | `() -> a(ProfileInfo)` | user profiles (L6) and product/extension rows (L4/L3) from `ProfileCell`; `kind` ∈ `user|first-party|third-party`; rows are read-only except `SetEnabled`; triggers losslessly encoded as `a{sv}` (§ below) |
| `Create` | `(s name, a(a{sv}) triggers) -> (s id, a(Diag) diags)` | new unsaved user profile (L6) created in memory with the PE-6 safe id (`slug-<8hex>`), never a path join of the name; empty triggers = manual-only profile (`manual = true`); display name sanitised (control chars dropped, ≤ 128); matrix/model validation with no focused app (rules of ADR-0016 NS-1 taken from the triggers) |
| `Rename` | `(s id, s name) -> a(Diag)` | user profiles only; the id is fixed at creation (PE-6) |
| `Delete` | `(s id) -> a(Diag)` | user profiles only; pending deletion (§ above); rows → `forbidden-layer` |
| `SetEnabled` | `(s id, b on) -> a(Diag)` | user profile: `enabled` delta; row: `profiles.rows` map in the global delta; extension profile rows vanish when the extension is disabled |
| `Pins` | `() -> a{ss}` | session pins per app: absent = auto, `"global"` = global only, else profile id (ADR-0016 PS-1) |
| `SetPin` | `(s app, s pin) -> a(Diag)` | session only; `""` clears to auto; validated against existing profiles |
| `Active` | `(a{sv} ctx) -> a(ss)` | `(id, name)` of the rows and user profiles matching `ctx`, in fold order (lowest first); pure read |

- **Trigger encoding** (`a{sv}`): `kind` (`s`: `app|window|context|site`); `app` (`a{sv}` with
  `name`, `exe`, `desktop_id` as string lists); `window` adds `title` (`s`) and optional
  `window_kind` (`normal|dialog|popup`); `context` adds `context` (`s`, a `FocusContext` name);
  `site` adds `app`, `host` (`s`), optional `path` (`s`). Globs follow GL-1. User profiles are
  checked against the NS-1 matrix for every key they hold; a key that no trigger admits is
  rejected at `Set` time with `forbidden-layer`.

**`org.gorca.Control1.Dictionaries`** and **`org.gorca.Control1.Symbols`**:

| Member | Signature | Notes |
|---|---|---|
| `Dictionaries.List` | `() -> a(DictInfo)` | ids: `default`, `voice:<voice>`, `profile:<id>`, `temporary`, `ext:<ext>:<file>`; `writable` true for user layers (`default`, `voice`, `profile`, `temporary`); `active` follows the focused app/DL-4 rules |
| `Dictionaries.Rules` | `(s id, u offset, u limit) -> (a(Rule) rules, u total)` | paged; rule ids stable from file or generated per ADR-0017 |
| `Dictionaries.PutRule` | `(s id, a{sv} rule) -> (u rule_id, a(Diag) diags)` | `rule` keys `match`, `pattern`, `replace`, `case`, `lang`; parsed/compiled/guarded by the ADR-0017 engine; writes the target file immediately (atomic, hash check, 0600, symlink refused) or the session temporary layer; applies ≤ 100 ms (profile file ≤ 300 ms) through the existing watches |
| `Dictionaries.DeleteRule` | `(s id, u rule_id) -> a(Diag)` | same write path |
| `Dictionaries.Import` | `(s id, s format, h fd) -> (b applied, u imported, u skipped, a(Diag) diags)` | `format` ∈ `nvda|orca`; reads ≤ 4 MiB from `fd` on `spawn_blocking` (2 s class); all-or-nothing per ADR-0017 IM-5: any error-severity diag leaves the target untouched; warnings list skipped lines |
| `Dictionaries.Export` | `(s id, s format) -> (h fd, a(Diag) diags)` | returns a readable memfd (offset 0, ≤ 4 MiB) with the exported bytes; unrepresentable rules produce warnings |
| `Dictionaries.Preview` | `(s text, s lang, s app) -> s` | pure pipeline with the current compiled snapshot and the scope of `app` (empty = global); text ≤ 4 KiB, output capped 8 KiB |
| `Symbols.List` | `() -> a(SymInfo)` | tags from shipped and user files |
| `Symbols.Rules` | `(s tag, u offset, u limit) -> (a(SymRule) rules, u total)` | tab format rows (SY-4) |
| `Symbols.PutRule` / `DeleteRule` | `(s tag, a{sv}) -> (u, a(Diag))` / `(s tag, u) -> a(Diag)` | writes `symbols-<tag>.dic`; shipped tables read-only; ten complex `@` rules overridable as data |
| `Symbols.Import` | `(s tag, s format, h fd) -> (b, u, u, a(Diag))` | same fd/limit/atomicity as dictionaries |

- **Content edits are immediate; settings are delta+Save.** Dictionaries, symbols and keymap
  bindings are content files whose semantics (ADR-0017 CS-2, PI-4) are "edit file → live
  reload". Their Control1 methods write through the config task's serialized writer and return
  after the write and its reload are scheduled. To keep the hash-guarded `Save` from ever racing
  them, a content edit that would touch a file with an unsaved settings delta (or while a save
  is in flight) is refused with `save-pending` ("save or revert settings first"):
  - `Dictionaries`/`Symbols` on `profile:<id>` when that profile has a dirty delta;
  - `Commands.Bind`/`Unbind` when the global base delta is non-empty or a save is running.
  Other dictionary/symbol files are independent of `gorca.toml` and may be edited even with a
  pending global delta.

**`org.gorca.Control1.Speech`**:

| Member | Signature | Notes |
|---|---|---|
| `Voices` | `(s lang, u offset, u limit) -> (a(VoiceInfo) voices, u total, b complete)` | configured/current voices always; backend inventory when available (additive speech-lane query, §2.5), cached ≤ 60 s, probed off the lane with a 500 ms deadline, never blocking speech; `complete = false` when the backend cannot list or the inventory is capped (per-language parse cap 256, total cap 4096); the GUI always allows free text |
| `PreviewVoice` | `(s voice, s text) -> a(Diag)` | text ≤ 256 scalars (empty = catalog sample); Reader emits one `Prio::Notification` utterance at the current epoch with a fresh id (normal speech queue, stoppable, never bypasses the speech server); `speech-off` diag when speech is muted/disconnected |
| `Cues` | `() -> a(CueInfo)` | from `CueId` kinds and `theme_names()` (ADR-0017): `id`/`name` = theme name, `label` localized, `audible` = active sink `caps().audible` |
| `PlayCue` | `(s id) -> a(Diag)` | Reader emits `ReaderEffect::Cue` (AC1 path); `not-audible` diag when the active cue support is `None` (ADR-0033) |
| `OpenSpeechViewer` | `() -> h` | returns the client end of a `SOCK_STREAM` socketpair; JSON Lines events (§2.6); at most 4 viewers; `Error.Busy` beyond |

**`org.gorca.Control1.Commands`**:

| Member | Signature | Notes |
|---|---|---|
| `List` | `(s lang, s app) -> a(CmdInfo)` | every command of the command table with its effective chord for the global or `app` keymap; help from the catalog in `lang`; `overridden` when a user binding applies; unavailable commands flagged |
| `Bind` | `(s ctx, s chord, s cmd) -> a(Diag)` | `ctx` ∈ `global|focus|browse|review`; chord syntax and KC-1..KC-10 validation; writes the user keymap override to `gorca.toml` through the config task (immediate, hash-guarded), then the existing keymap compile/reload applies it live; KC-7 yields a `shell-conflict` warning; `save-pending` rule above |
| `Unbind` | `(s ctx, s chord) -> a(Diag)` | writes `"none"` (KC-3) |

App-specific keymaps (`[keymap."app:<x>".<ctx>]`) stay a file edit in M14; the GUI's command
page edits the four global contexts.

**`org.gorca.Control1.Extensions`**:

| Member | Signature | Notes |
|---|---|---|
| `List` | `() -> a(ExtInfo)` | WASM extensions loaded by the daemon (`kind = extension`: id, name, version, enabled from `extensions.disabled`, running) and local plugin packages known to the plugin runtime (`kind = plugin`: read-only state from the plugin layer) |
| `SetEnabled` | `(s id, b on) -> a(Diag)` | `extension`: edits the global delta `extensions.disabled` (new Base/`Restart` key, schema 4); returns a `restart-required` warning; `plugin`: refused with `forbidden-layer`, message naming `gorca plugin enable|disable` (ADR-0031 TP-5 — the daemon does not write plugin trust state, and `~/.local/share` is read-only in the unit) |

- **Extension settings** are ordinary schema rows `ext.<id>.<key>` shown by `GetSchema`/`Set`
  (L2 defaults from the manifest, L5 user values, L6 overrides allowed by PK-1). Manifests may
  carry `label`/`help` for each key (already parsed and ignored, `profiles/ext_manifest.rs:262-
  265`); `ExtKeyMeta` gains optional `label`/`help` strings, sanitised and capped at 256 scalars.

### 2.4 Edit, save and revert semantics (summary)

| Action | Live effect | File effect | Failure modes |
|---|---|---|---|
| `Settings.Set(target,key,v)` | delta on target, new snapshot `gen`, SW-3 `SetParams` before next speech, `Dirty` true | none until `Save` | error diag (`unknown-key`, `wrong-type`, `range`, `volume-floor`, `forbidden-layer`), nothing changes |
| `Settings.Reset(target,key)` | delta removed or pending removal added; re-resolved | `remove_keys` on `Save` | `save-pending`/`forbidden-layer` |
| `Profiles.Create/Rename/Delete/SetEnabled/SetPin` | snapshot updated immediately (Pin is session only) | on `Save` (Pin never) | `bad-trigger`, `forbidden-layer`, `not-found`, `save-pending` |
| `Settings.Save` / root `Save` | on success Reader completes snapshot with what was written | `plan_save` per file: hash check, atomic temp+fsync+rename, comments kept, `.bak-vN` on migration | `disk-changed`, `newer-schema`, `io` → nothing written for that file; partial-write diagnostics (`io` with `done/total` in message) |
| `Revert` | deltas/removals/deletions cleared; effective = files | none | none (refused `Busy` while a save is in flight) |
| `Reload` | deltas cleared; files re-read; language/keymap/dictionaries reload | none | returns diagnostics from the load (never fatal, PR-9) |
| `Dictionaries.*` / `Symbols.*` / `Commands.Bind` | via watcher reload ≤ 100–300 ms | immediate atomic write through config task | `parse`, `silence-guard`, `rejected-rule`, `bad-chord`, `chord-conflict`, `disk-changed`, `save-pending` |

### 2.5 Voice inventory and cue listing (additive)

- **Voice inventory.** `SpeechClient` gains an optional, defaulted query capability (no change
  to `SpeechCmd` semantics for speech): `fn voices(&self) -> ...` is not required; instead each
  client answers `LIST SYNTHESIS_VOICES` (SSIP and voicego share the verb,
  `docs/platform/voicego-protocol.md:108`) on its control path with a 500 ms deadline, parsed
  with a hard cap (16k lines read, 256 entries kept per language, 4096 total) and cached by
  `(backend, output module, language)` for 60 s. The speech lane exposes a non-blocking
  `voices(lang)` accessor to the Control1 task; a missing answer yields the configured/current
  voices with `complete = false`. No voice listing runs on the speech lane or the Reader; a
  slow or dead server never affects speech.
- **Cues.** `Cues` is derived from the single ADR-0017 table (`CueId` kinds, `theme_names()`,
  `ssip_icon`); no second list is maintained. `PlayCue` reuses `ReaderEffect::Cue` and the
  lane's cue queue/dedup/gap/epoch rules; on `CueSupport::None` it returns `not-audible`
  without sending anything.

### 2.6 Speech viewer stream

- **Transport.** `OpenSpeechViewer()` creates a `socketpair(AF_UNIX, SOCK_STREAM|SOCK_CLOEXEC)`,
  keeps the server end in the daemon, and returns the client end as a Unix fd (`h`). The
  client reads newline-delimited UTF-8 JSON; nothing is ever sent as a bus signal, so other
  bus clients cannot listen (an opt-in per client, session-only, gone after a restart).
- **Tap point and privacy.** The Reader already decides, in `after_message` before effects are
  dispatched, which utterances are secret (password field or terminal secret prompt) or are
  key/typing echo (`quick.rs:352-413`). That verdict is extracted into one shared helper used
  by both the history ring and a bounded `ViewerGate` (a set of utterance ids, no text). The
  speech lane gets an optional `SpeechTap` observer (disabled unless at least one viewer is
  attached, one atomic load on the path): when it hands a `SpeechCmd::Speak` to the active
  client, after the verbalizer and M12 run split, it offers the utterance id, epoch, priority,
  language and the `Verbalized` text; the tap drops the record if the id is in `ViewerGate`.
  Secret and echo utterances therefore never reach the viewer at all, not even as a
  placeholder; a stop-all/cue is recorded from the lane's own branch. No secret, no typed text,
  no dictionary input text leaves the daemon. The existing presentation ring for diagnostics is
  not reused (it carries node snapshots, not synthesis text).
- **Events** (one JSON object per line, ≤ 8 KiB; text cut at a scalar boundary with
  `"truncated":true`):

  ```
  {"v":1,"t":<unix_ms>,"type":"speak","id":<u64>,"epoch":<u64>,"prio":"interrupt|queue|notification","lang":"ru","text":"..."}
  {"v":1,"t":<unix_ms>,"type":"stop","scope":"all"}
  {"v":1,"t":<unix_ms>,"type":"cue","cue":"lock-on","audible":true}
  ```
- **Backpressure and lifecycle.** Each viewer has a bounded queue (256 events / 256 KiB); a
  dedicated writer task per viewer writes to the socket. If a viewer does not read and its
  queue overflows, the daemon closes that viewer (best-effort final
  `{"type":"closed","reason":"overflow"}`) and never blocks the speech lane or the Reader; the
  lane's `try_send` simply drops. Closing the client fd, client disconnect (`NameOwnerChanged`)
  or shutdown closes the viewer. Max 4 viewers; opening beyond answers `Error.Busy`.

### 2.7 GUI client: `gorca-settings`

- **Language and toolkit: Python 3 + PyGObject, GTK 4.18 (libgtk-4) with libadwaita 1.7.**
  Separate process `gorca-settings`, a thin client of Control1, installed by the 0.1 plain-binary
  installer. Rationale:
  - The accessibility of the UI is decided by GTK4/libadwaita and its AT-SPI exposure, not by
    the binding language; the Python binding uses the same `Gtk`/`Adw` widgets and the same
    accessible metadata. It is the same environment in which the host's GTK4 apps are already
    tested (`tests/harness/c1a_gtk4.py`).
  - `python3-gi` 3.50, `gir1.2-gtk-4.0` (Gtk 4.18.6) and `gir1.2-adw-1` (Adw 1.7.6) are
    installed on Debian 13 GNOME (verified in §1). No new cargo crates, no `pkg-config` dev
    headers, no network fetch: the offline registry has **no** gtk4-rs/libadwaita/glib crates
    and `pkg-config gtk4` is absent. A Rust gtk4-rs client would need ~60 fetched crates plus
    `libgtk-4-dev`/`libadwaita-1-dev` and would add a second dependency island; the control
    boundary is D-Bus, so the GUI can be rewritten in Rust later without touching the daemon or
    the interface.
  - Packaging impact: the installer copies `gorca-settings` (a Python script), its `.desktop`
    entry and its `i18n/{en,ru}.msg` files under `/usr/local/lib/gorca/settings` and a launcher
    to `/usr/local/bin/gorca-settings` (plain-binary layout; `install-dev.sh`). The 0.1 install
    documents the runtime requirement on those three Debian packages (present on Debian 13
    GNOME; the future `.deb` in M17 declares them as `Depends`). Startup cost (~0.2–0.4 s) is
    paid only when the settings window opens; nothing on the reading path changes.
- **Generated from the schema, never hand-wired per setting.** On start the app calls
  `Settings.GetSchema(lang)` and builds one row per key: `bool` → `Adw.SwitchRow`, `int` →
  `Adw.SpinRow` (bounds/step), `enum` → `Adw.ComboRow` (localized option labels), `str` →
  `Adw.EntryRow`, `strlist` → an `Adw.ExpanderRow` list editor, `map` → an `Adw.ExpanderRow`
  of switches. Specialised pages claim known keys and render them richer (Speech: rate/pitch/
  volume sliders + spin rows, voice per language, output module, preview, punctuation, caps,
  dictionaries toggle; Profiles: list with triggers, diff view against global, enable toggle,
  pin, create/rename/delete; Dictionaries and Symbols: paged rule lists, add/delete, import/
  export, preview; Sounds & Cues: per-event mode rows, cue list, play; Keyboard: preset/layout/
  modifier rows, chord list with bind/unbind; Extensions: per-extension settings and enable;
  Diagnostics: save bundle, restart, safe mode); any key not claimed by a specialised page is
  rendered automatically from its section, so **a new `SETTINGS` key appears without GUI code**.
  A test audits that every schema key appears exactly once.
- **Target and dirty model.** The header shows a target selector ("Global (all applications)"
  or a profile) and a Save/Revert pair enabled by `Dirty`; every edit goes to the selected
  explicit target through `Settings.Set`, debounced 100 ms and serialized per key (one in flight
  per key, latest wins); on an error diag the widget reverts to the server value and the
  diagnostics are shown. Dictionary/symbol/keymap pages commit per action as §2.3 describes.
  An error dialog or status line is always reachable and focusable (not only a toast).
- **Localisation.** All setting labels, helps, section titles, option labels, command helps,
  cue labels and diagnostic messages come from the daemon in the requested `lang`. The app's own
  chrome uses its own catalog `apps/gorca-settings/i18n/{en,ru}.msg` in the same
  `key = template` format (placeholders, no selector language); `cargo xtask strings` is
  extended to scan the app and to fail on an untranslated key or a literal outside `_()`. The
  UI language follows `UiLanguage`; switching `ui.language` and saving refetches the schema in
  the new language.
- **Accessibility requirements** (each has a test, §5 C7):
  - **A11Y-1** Every interactive control has an accessible name (not icon-only, not
    placeholder-only), an accessible description (help) and, where it opens a menu/dialog or
    toggles, the standard accessible action/state.
  - **A11Y-2** Keyboard-only: every action is reachable with Tab/Shift+Tab, arrows, Space,
    Enter, Escape and accelerators (Save/Revert, page switch, search); no interaction depends on
    a pointer, hover, drag or gesture; sliders have spin-box equivalents; the search entry
    filters pages and rows and Enter moves focus to the first match. Mnemonics are used where
    GTK exposes them.
  - **A11Y-3** Deterministic focus: focus goes to the search entry on open; removing a row
    moves focus to a defined neighbour (never lost); modal `AdwAlertDialog`s trap focus and
    return it; Escape closes the top dialog; the window never steals focus from the reader
    without an activation path (§2.8).
  - **A11Y-4** Results and errors are announced: async outcomes (save result, diagnostics path,
    import summary, validation error) are written into a persistent status area that is
    focusable and exposed to AT-SPI; on error focus moves to it. A control's new value is its
    own accessible state, so the screen reader reads it without a daemon utterance.
  - **A11Y-5** No braille-specific UI yet: the schema-driven pages show braille keys when M10
    adds them; no placeholder page with empty controls is shown.
  - **A11Y-6** Window title and page titles are localized; the app exposes the
    `org.gorca.Settings` application id; only one instance runs (`Gio.Application` unique), a
    second launch presents the existing window.
- **Opening and focus (P-13).** `gorca-settings` is launched (a) from the app grid / `.desktop`
  entry (`org.gorca.Settings.desktop`, localized `Name`), where GNOME supplies the activation
  token; (b) by `gorca settings [page]` from a terminal; (c) by the `settings.open` command
  (bound to `gorca+ctrl+comma` in all four presets, free; provisional) → Reader emits
  `DaemonRequest::OpenSettings` → daemon asks the ShellHelper to launch/activate the app if the
  helper offers it, else spawns `gorca-settings` with any `XDG_ACTIVATION_TOKEN` it has and
  announces "settings opened" (catalog). Spike **P-13** (private headless Shell 48, no live
  session) verifies on GNOME 48 Wayland which path gives focus: `DBusActivatable=true` +
  `org.freedesktop.Application.Activate` from the Shell extension, `Shell.AppSystem` launch, or
  plain spawn; the result is a helper method or a documented fallback and does not change the
  Control1 boundary.

### 2.8 CLI parity and recovery

- **Offline commands stay.** `gorca config check|defaults|print-default`,
  `gorca dict ...` (ADR-0017), `gorca input ...`, `gorca plugin ...`, `gorca diag`,
  `gorca safe-mode on|off` remain file-based and daemon-free. They are the PR-12 recovery path
  when the daemon is hung, crash-looping or in safe mode. `gorca dict` and Control1 share the
  same parser/compiler/guard and writer rules; both are hash-guarded and both are picked up by
  the watcher.
- **Live CLI: `gorca ctl ...`.** Every Control1 operation is available as a subcommand of the
  same `gorca` binary (no new crate; zbus is already allowed in `gorca-daemon`), through the
  same deadline helper (`gorca-dbus::call_method`, forbidden `Proxy::call*` stays forbidden):
  `status`, `schema [--lang]`, `get KEY... [--app X] [--host H] [--context C]`,
  `set KEY VALUE [--global | --profile ID]`, `reset KEY [--global | --profile ID]`,
  `layers`, `dirty`, `save`, `revert`, `reload`, `profiles list|create|rename|delete|enable|
  disable|pins|pin|active`, `dict list|rules|add|remove|import|export|preview`,
  `symbols list|rules|add|remove|import`, `voices`, `preview-voice`, `cue list|play`,
  `commands list|bind|unbind`, `extensions list|enable|disable`, `viewer` (reads JSON lines
  from the fd until interrupted), `diag`, `restart`, `safe-mode on|off`. Output: one record per
  line or `--json` (the exact D-Bus reply mapped to JSON); exit codes 0 success, 1 refused
  (diagnostics printed), 2 usage, 3 daemon unavailable/timeout. It never writes a config file
  directly.
- **`gorca settings [page]`** launches `gorca-settings` (single instance; activation path
  P-13). The existing `gorca` run flags are unchanged.
- **Parity rule.** A feature is done only when it works through the GUI, `gorca ctl` and the
  offline path where one exists; the same validation code runs on the daemon for all clients.
  `gorca ctl` output stays English like the other terminal commands (PR-7 covers spoken and
  displayed product strings; the terminal CLI keeps its documented English output).

### 2.9 Failure modes, safe mode and security

| Failure | Behaviour |
|---|---|
| daemon not running / name unowned | GUI/`gorca ctl` show "gorca is not running" and exit 3; offline CLI still works |
| name owned by another process | daemon logs once, runs without Control1; clients verify the owner's UID and refuse a mismatched owner |
| foreign or unidentifiable peer | `AccessDenied`; no state touched; per-caller bucket only |
| client flood / 17th concurrent call | `Busy`; Reader and lanes untouched; K2/L1 unchanged (G1, C1) |
| client frozen mid-call | call times out (`Timeout`), future dropped; G1 proves the daemon unaffected |
| Reader stalled or restarting | control call times out; state may or may not have been applied; client re-reads |
| save while file changed on disk | `disk-changed` diagnostics; file untouched; `Reload` re-reads (discards deltas) |
| file from a newer gorca | `newer-schema`; save refused (SV-3) |
| Reader save in flight | a second `Save`, `Revert` or `Reload` answers `Busy`; edits answer `save-pending`, matching today's command path (`begin_save`/`busy` in `commands/profiles.rs`) |
| dictionary rule trips the silence guard | error diag `silence-guard`; file untouched |
| import over limit / bad lines | `applied=false` on error diags, target untouched; warnings list skipped lines; ≤ 4 MiB |
| viewer slow or dead | its queue overflows and the viewer is closed; the speech lane never blocks |
| secret or echo utterance | never in the viewer (id-gated) and never in diagnostics; history keeps its placeholder |
| extension profile row tries to set voice/rate/privacy | rows are L3/L4 data, read-only; PK-1/NS-1 reject such rows at load; Control1 cannot write them |
| plugin enable requested through Control1 | `forbidden-layer`; `gorca plugin enable|disable` is the owner (TP-5) |
| safe mode | the global `gorca.toml` stays readable and editable: reads and `global` L5 edits/save work so a bad global setting can be repaired (profiles, dictionaries, symbols, extension settings and plugins stay off); profile, dictionary, symbol, keymap, extension-enable and pin mutations answer `Error.Unavailable` ("safe mode"); the GUI shows a safe-mode banner and the reasons from ADR-0013 |
| shadow mode / no session bus | Control1 not owned; no listener; nothing else changes |
| restart requested | daemon replies and exits 75 (systemd restarts; private run ends); a user-started unitless daemon simply exits as documented |

- **Hardening recap.** No client path, no shell, no code from extensions; all writes go through
  the config task with hash check + atomic replace; dictionaries/symbols use the ADR-0017
  bounded parsers and silence guard; export/import through fds only; the viewer is per-connection
  fd passing with no bus signals; peer credentials are verified before any work; logs carry
  codes, ids and counters, never setting values, dictionary text or spoken text (PR-8); the
  control task has its own connection and its own tokio task, so a stuck or hostile client
  cannot reach the Reader, input lane, speech lane or a11y connector.
- **Sandbox compatibility.** Under the systemd user unit (`ProtectSystem=strict`,
  `ConfigurationDirectory=gorca`, `StateDirectory=gorca`, `CacheDirectory=gorca`): the daemon
  needs only the inherited session-bus socket, reads/writes under `~/.config/gorca` and the
  state/cache directories; it does not write `~/.local/share` (plugins), `/usr` or `/proc`
  (peer exe reads are read-only and already used by the identity helper pattern). No new
  privileged operation is introduced. The GUI is a normal user-session process and uses
  portals/`Gtk.FileDialog` for import/export file selection; the chosen file is opened by the
  GUI and passed as an fd to Control1, so the daemon never resolves a user path.

### 2.10 Invariants

- **CTL-1** The Reader is the single writer of settings/profile state; the config task is the
  single writer of settings/dictionary/symbol/keymap files; Control1 has no other writer.
- **CTL-2** No Control1 method runs on the Reader's or any hot lane's thread/task; the Reader's
  work per control message is ≤ 50 µs, has no I/O and no `await`.
- **CTL-3** Every client call is authenticated (same UID) and bounded (rate, concurrency,
  deadline, size); over-limit answers immediately, never queues without bound.
- **CTL-4** The settings app announces values through its own accessible controls; the Reader
  produces no extra confirmation for Control1 mutations, so nothing is double-spoken.
- **CTL-5** No secret or key/typing-echo utterance reaches the viewer, diagnostics or logs; the
  viewer is a per-connection fd stream, never a bus signal.
- **CTL-6** Extension-provided data (vendor rows, schema labels, command help, dictionaries)
  is data only, sanitised and bounded; no extension code is loaded by the settings app or
  Control1.
- **CTL-7** Every persisted change goes through the hash-guarded atomic writer, and every
  schema change has a pure migration and a fixture (PR-9); every spoken/displayed product
  string has a catalog entry without which the build's string check fails (PR-7).

### 2.11 Slices and test strategy (summary; details in the M14 plan)

| Slice | Content | Owner |
|---|---|---|
| **S-0** | P-13 spike: activation/focus path for `gorca-settings` on GNOME 48 Wayland (private headless Shell only) | linux-platform-engineer |
| **S-1** | Config/model groundwork: settings labels/help/diagnostic catalog (`settings.msg` en+ru), `Schema` metadata (flags, bounds, option labels, `ExtKeyMeta` label/help), `LayerDelta.removed`, `Deltas.deleted`, plan_save removals/deletes, control edit planning with explicit targets, `extensions.disabled` (schema 4 + v3→v4 fixture) | rust-engineer |
| **S-2** | `gorca-daemon/src/control.rs`: zbus object `/org/gorca/Control1`, interfaces, peer credentials cache, buckets, semaphore, deadlines, name ownership, read paths (`GetSchema`, `GetEffective`, `GetLayer`, `Dirty`, read-only lists), `Changed`/properties; private-bus server tests | rust-engineer |
| **S-3** | Reader control path: `ControlMsg::Control`, `ControlRequest`/`ControlReply`, `commands/control.rs` (Set/Reset/Create/Rename/Delete/SetEnabled/SetPin/Save/Revert/Reload/PreviewVoice/PlayCue), config task custom `Save` reply, removal/deletion writes; Reader/config tests | rust-engineer |
| **S-4** | Content operations: Dictionaries/Symbols via the ADR-0017 engine and shared writer, temporary layer, `Commands` bind/unbind + keymap patch, `Extensions` list/`SetEnabled` + `wire_ext` skip, `settings.open` command + `DaemonRequest::OpenSettings` + preset chord | rust-engineer |
| **S-5** | Speech viewer: speech-lane `SpeechTap`, Reader `ViewerGate` from the shared history filter, fd socketpair stream task, bounded per-viewer queues | rust-engineer |
| **S-6** | `gorca-settings` (Python/Gtk4/Adw): schema-generated pages, specialised pages, target/dirty/save/revert, i18n catalog, accessibility rules, `org.gorca.Settings.desktop`, installer changes; built against a fake Control1 service then the real one | python-engineer (GUI) |
| **S-7** | CLI parity: `gorca ctl ...`, `gorca settings`, exit codes/`--json`, client owner check; offline CLI untouched | rust-engineer |
| **S-8** | Private-session e2e, gates G1/C1–C7, `docs/platform/org.gorca.Control1.md` + introspection XML check, user guide/checklist M14 (en/ru), reviewer round | test-engineer, perf-engineer, tech-writer, reviewer |

## 3. Alternatives considered

| Alternative | Why not |
|---|---|
| Settings UI inside the daemon (Orca preferences, NVDA GUI) | A GTK main loop in the reader couples UI stalls/crashes to speech; breaks crash isolation and the never-block rule; needs trigger suspension. The separate-process client is the whole point of Control1. |
| GUI reads/writes config files directly and relies on inotify | Two writers, lost updates, no validation, no session deltas or live preview, hash races, no origin/effective resolution; would duplicate the config task. |
| GSettings/dconf store (Orca) | Not hand-editable, needs compiled schemas, rejected by ADR-0005 U-4. |
| Rust + gtk4-rs client now | No gtk4/libadwaita/glib crates in the offline registry and no pkg-config dev files (§1); needs a network fetch, ~60 crates and apt dev packages; same accessibility outcome as the Python binding. Reversible later behind the same D-Bus API. |
| Web UI (local HTTP/browser) or TUI | A browser is not an accessible native GNOME settings surface and opens a network listener (PR-8 spirit); a TUI cannot be read by other AT-SPI readers and gives no standard controls. |
| Control API as an AT-SPI interface on the a11y bus | Every sandboxed application already talks AT-SPI; no fd passing semantics and no same-UID gate; mixes product control with assistive tech traffic. |
| Exe/cgroup allowlist like ShellHelper | Not the trust boundary: any same-UID process can edit the user's config files; breaks wrappers and scripts; ShellHelper needs it for compositor privileges only. |
| Bare `a{sv}` everywhere (sketch) | No compile-time shape, easy to drift; typed signatures plus a `Version` and a checked introspection XML are cheaper to test. |
| Control1 writes with focused-app PE-1 targeting | The settings app is itself the focused app, so PE-1 would edit a `gorca-settings` profile. Explicit targets are required. |
| Automatic retry of mutations / client transaction ids | Pull-reconciled state on a local bus is simpler and cannot duplicate `Create`; lost replies are reconciled by re-reading. |
| Bus-signal speech viewer | Any same-UID bus client could subscribe; the viewer is opt-in per client over a passed fd. |
| Control1 manages plugin install/trust/enable | Violates ADR-0031 TP-5 and the unit's read-only `~/.local/share`; plugins stay with `gorca plugin`; only extension settings keys and `extensions.disabled` are exposed. |
| Add braille keys now | M10 is not written; the schema-driven GUI shows them automatically when they exist. |

## 4. Consequences

- New `gorca-daemon/src/control.rs` plus a `ctl`/`settings` CLI path in the same binary; no new
  Rust crate and no change to the zbus allowlist (rule 2).
- `gorca-core` gains `ControlMsg::Control`/`ControlRequest`/`ControlReply` and
  `commands/control.rs`; `ReaderEffects` and the Reader's hot path semantics are unchanged; the
  Reader gains a bounded reply `try_send` and a shared private-id `ViewerGate`.
- `gorca-config`: new catalog-backed schema metadata helpers, removal/deletion delta fields,
  plan/apply for control edits and profile file deletion, `extensions.disabled` (schema 4,
  migration + fixture), optional `ExtKeyMeta` label/help, keymap override editing in `save.rs`.
- `gorca-speech`: optional `SpeechTap` observer and a bounded, cached voice-inventory query;
  the speech lane, `SpeechClient`, `Verbatim`/`SpeechCmd` semantics and both clients' wire
  formats are otherwise unchanged.
- `gorca-i18n`: new `settings.msg` catalog (labels, helps, section titles, option labels,
  diagnostics, `cmd-settings-open`, cue labels) in en and ru — fixes the ADR-0010 known gap;
  `cargo xtask strings` also scans `apps/gorca-settings/`.
- New app directory `apps/gorca-settings/` (script, i18n, desktop entry, tests) and installer
  changes; Python GTK4/libadwaita is a documented runtime dependency (present on Debian 13
  GNOME; declared by M17 packaging).
- `gorca` CLI: `ctl` and `settings` subcommands; presets gain `gorca+ctrl+comma` (`settings.open`);
  `shadow` mode owns no control name.
- Users gain one place for settings, profiles, dictionaries, cues, commands, extensions and
  diagnostics; the old offline CLI and hand editing continue to work and remain the escape hatch.
- Deferred: app-specific keymap editing in the GUI, plugin enable in the GUI, braille pages
  (until M10), speech viewer window in the GUI (Phase 4 — M14 delivers the stream and
  `gorca ctl viewer`), per-role verbosity tables (M22d), RL/RTL and IME in entry rows as
  documented in ADR-0005/0010.

## 5. Metrics and how to validate

All gates are p99 gorca-side unless stated; measured on the quiet-host procedure where latency
is claimed, with load and governor recorded (PR-10); no soak is required for M14 (owner
2026-12-19).

| Id | Stimulus → end | Target / ceiling |
|---|---|---|
| **G1** (existing) | change a setting in the settings app → applied in the daemon and announced/spoken by gorca reading the changed control; with the settings app frozen (`SIGSTOP` of the PID we started), run L1h/K2 | ≤ 50 ms wall to applied; first SPEAK announces the new value; daemon L1 Δp99 ≤ 0.2 ms while frozen; 0 lost work |
| **C1** control isolation | a 10 s flood at 1000 req/s from two clients, one client holding calls open, one slow viewer | K2/L1 Δp99 ≤ 0.2 ms; excess answered `Busy`/`Timeout`; Reader control work ≤ 50 µs each; 0 hot-path drops |
| **C2** auth | same-UID client accepted; injected foreign UID / missing credentials / mismatched name owner refused | 100 % refused with `AccessDenied` (unit with injected credentials; no second system UID needed) |
| **C3** save/revert/reset | property/e2e matrix over Set/Reset/Create/Delete/SetEnabled/Pin/Save/Revert/Reload with hash mismatch, newer schema, partial save, disk change | never a lost or torn file; `remove_keys` removes exactly the pending keys and keeps comments; hash mismatch writes nothing |
| **C4** schema and text | every `SETTINGS` row + installed ext key has label/help/options in en and ru; introspection XML equals the shipped `org.gorca.Control1.xml`; `xtask strings` clean | 0 missing ids; 0 literal UI strings; XML diff empty |
| **C5** viewer privacy and cost | scripted password field typing, terminal secret prompt, typed/key echo, dictionaries, cues, stop; 4 viewers; slow viewer | 0 secret/echo text or ids in the stream; lines ≤ 8 KiB; overflow closes only the slow viewer; K2 Δp99 ≤ 0.1 ms when no viewer, ≤ 0.2 ms with a viewer |
| **C6** dictionary/symbol/keymap parity | identical fixtures through `gorca dict` and Control1 `Dictionaries.*`/`Symbols.*`; import/export round-trip; guard; bind/unbind KC-1..KC-10 | byte-identical files and diagnostics; `save-pending` refusal leaves both files untouched |
| **C7** accessibility and keyboard | AT-SPI tree audit of every page (en, ru); keyboard-only walk with the private RemoteDesktop virtual keyboard; real gorca reading the app with a recording mock speech server | 0 unnamed interactive controls; every schema key reachable and operable by keyboard; every control's name/help/state/value spoken in the right language; Save/Revert/errors announced |
| **Regression** | K2, L1h, D1, P1, AC1, `cargo xtask deps/strings/legacy`, full workspace tests | unchanged vs baseline |

Exit for M14: `org.gorca.Control1` and `gorca-settings` usable in both languages; G1 and C1–C7
green (C4, C7 also as checklist `docs/plan/checklists/M14.md` en/ru passed with the user);
offline CLI paths still pass their tests; reviewer round merged. Detailed slices, owned paths
and exit criteria are in `docs/reports/2026-12-19-architect-m14-plan.md`.

## 6. Open questions (owner, non-blocking)

| # | Question | Default if unanswered |
|---|---|---|
| Q1 | May `gorca-settings` require the system Python GTK4/libadwaita packages (`python3-gi`, `gir1.2-gtk-4.0`, `gir1.2-adw-1`, present on Debian 13 GNOME), or must it be a self-contained Rust/gtk4-rs binary (needs crate fetch + dev headers)? | Python PyGObject (§2.7); the D-Bus boundary makes a later Rust rewrite mechanical. |
| Q2 | Confirm `gorca+ctrl+comma` for `settings.open` (free in all four presets) and that first-party extension enable/disable may require a restart (`restart-required` warning). | As recommended. |
