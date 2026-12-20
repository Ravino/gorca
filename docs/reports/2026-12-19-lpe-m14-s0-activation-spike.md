# M14 S-0 / P-13: settings app activation and focus spike (2026-12-19)

Scope: private headless GNOME Shell 48.7 Wayland session only
(`tools/private-session.sh --unsafe`), GTK 4.18.6 + libadwaita 1.7.6 +
PyGObject 3.50 under `/usr/bin/python3`. No live-session bus, desktop, unit,
grab or keybinding was touched. No file under `apps/gorca-settings/`,
`contrib/systemd/` or `contrib/gnome-shell-extension/` was modified.

Script: `tests/settings/p13_activation.py` (new, 1212 lines).
Evidence: `docs/reports/2026-12-19-lpe-m14-s0-results/p13_activation.{json,log}`
(27/27 checks PASS).

Reproduce:

```sh
cd <repo>
tools/private-session.sh --unsafe --quiet -- \
  /usr/bin/python3 tests/settings/p13_activation.py \
  --out <repo>/docs/reports/2026-12-19-lpe-m14-s0-results
```

The plan (`docs/reports/2026-12-19-architect-m14-plan.md:70`) names the report
`2026-12-19-platform-p13-activation.md`; this brief's assigned path is used.

## Chosen path

**Chosen: launch/present through a new `ShellHelper` method backed by
`Shell.AppSystem` and `Main.activateWindow`.**

- If the app has windows: `Main.activateWindow(win, global.get_current_time())`.
- If it has none: `app.activate()` (the Shell launch path, which supplies
  `XDG_ACTIVATION_TOKEN`/`DESKTOP_STARTUP_ID`), then `Main.activateWindow`
  when the window appears (or rely on the launch token).
- The daemon calls this method on the session bus from `gorca.service`; the
  Shell helper is the only production component that can mint an activation
  token or reliably raise an existing Wayland toplevel.

**Fallback: plain spawn of `gorca-settings` from the daemon/CLI, optionally
followed by the same `Main.activateWindow` helper call.** In the private
headless session a tokenless spawn still received focus, but that does not
reproduce the production focus-stealing policy; without a helper call the
window may open unfocused on a real session. A daemon-spawned child also
inherits the `gorca.service` sandbox and cgroup (verified below).

**Shortcut path:** `gorca+ctrl+comma` is a gorca chord (unbound in all four
presets), not a GNOME Shell keybinding. The Reader turns `settings.open` into
`DaemonRequest::OpenSettings`; no Shell keybinding or `org.gnome.Shell.Eval`
is involved. The spike verified the activation entry point that the daemon
must call; the chord dispatch itself belongs to S-4/S-7.

## What was measured

All launches used a minimal `Gtk.Application` with application id
`org.gorca.Settings`, `HANDLES_COMMAND_LINE` and `--page`, plus a second
`Gtk.Application` holder window used to take focus first.
`org.gnome.Mutter.RemoteDesktop.NotifyKeyboardKeycode` sent evdev 30 (`a`,
keyval 97); AT-SPI on the private a11y bus confirmed the entry was focused
and its text changed.

| Path | Result | Activation token | Focus / key |
|---|---|---|---|
| A1: `.desktop` `DBusActivatable=true`, `Gio.AppInfo.launch` | No process, no window; Gio reports success | none | no |
| A1: direct D-Bus `org.freedesktop.Application.Activate`, app not running | `ServiceUnknown: The name org.gorca.Settings was not provided by any .service files` | n/a | n/a |
| A2: `.desktop` `DBusActivatable=false`, `Gio.AppInfo.launch` | Window appears in 1.22 s (wm_class `org.gorca.Settings`) | none | focused; key reached entry |
| B: `Shell.AppSystem` `app.activate()` with `DBusActivatable=true` and no `.service` file | `activate()` returns ok, but no process/window appears after 6.12 s | none | no |
| B: `Shell.AppSystem` `app.activate()` with `DBusActivatable=false` | Window appears in 1.33 s | `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` set (UUID) | focused; key reached entry |
| C: plain spawn, no token | Window appears in 1.31 s | none | focused in headless; key reached entry |
| E: plain spawn with captured `XDG_ACTIVATION_TOKEN` | Window appears in 1.31 s | token passed through unchanged | focused; key reached entry |
| Shell associate window started outside Shell (A2) | `Shell.AppSystem` reports RUNNING, `n_windows=1`, pid matches | n/a | `Main.activateWindow` raised it over the holder |
| Single instance: second plain `gorca-settings --page speech` | Second process forwards command line to primary, exits 0; page applied | token from existing launch remains recorded on primary | focus stays on holder (no raise) |
| Reactivate existing window | `app.activate()`, `app.activate_window(win, ts)`, D-Bus `Application.Activate`, second `Gio.AppInfo.launch` all leave focus on holder | n/a | none raised |
| Reactivate existing window | `Main.activateWindow(win, global.get_current_time())` | n/a | raised; focus is `gorca Settings` |

Notes:

- `DBusActivatable=true` requires an installed
  `org.gorca.Settings.service` in a D-Bus service dir. None exists. Both Gio
  and Shell report launch success even though nothing starts, so a failure
  would be silent in production. `org.gorca.Settings.desktop:11` currently
  has `DBusActivatable=true`; **S-6 should set it to `false`** (or ship and
  test a `.service` file; the `.service` route was not tested).
- `Shell.AppSystem` picks up a desktop entry written after Shell start, but
  discovery took 3.51 s (second lookup 0.0 s). Install-time entries are
  available immediately; tests that install the desktop file after login
  must poll `lookup_app()` rather than assume it is present.
- `Shell.App.activate_window` did not raise in the headless Shell; only
  `Main.activateWindow` did. Do not implement the helper with
  `activate_window`.
- Window association works even when the app was started outside the Shell
  (A2): `wm_class`/app id `org.gorca.Settings` matched the desktop file, and
  `Main.activateWindow` then raised it.
- `Shell.AppSystem.activate()` cannot pass `--page`. S-7 must handle the
  page separately: either the helper method accepts a page/args argument and
  applies it, or the daemon/CLI invokes `gorca-settings --page X` (which
  forwards through GApplication) and separately asks the helper to
  activate/raise. The forwarding and raising pieces are each verified; their
  combined sequence was not run as one test.

## Proposed ShellHelper contract delta (for review, not implemented)

Existing interface (`contrib/gnome-shell-extension/gorca-helper@gorca/helper.js:32-90`)
has no launch/activate method. Add one small method, e.g.:

```xml
<method name="ActivateApp">
  <arg type="s" direction="in" name="app_id"/>
  <arg type="b" direction="out" name="raised"/>
</method>
```

Implementation sketch (to be reviewed as its own contract delta):

1. Run through the existing `_guard(invocation, cap, fn)` path so exe +
   cgroup allowlisting and rate limits apply (`helper.js:497`); the daemon's
   exe `/usr/local/bin/gorca` and its `gorca.service` cgroup must be in the
   allowlist. Keep `Main.sessionMode.isLocked` refusal.
2. Resolve only an allowlisted desktop id (`org.gorca.Settings.desktop`;
   prefer an explicit app-id allowlist over arbitrary ids). Return
   `no-app` if unknown.
3. If `app.get_windows().length > 0`, pick the first window and call
   `Main.activateWindow(win, global.get_current_time())`.
4. Otherwise call `app.activate()`; if a page/args argument is added, the
   method must deliver it without breaking the activation token (design in
   S-7).
5. Bump `VERSION` in `helper.js` (currently 2) and the extension metadata
   version (currently 1), update `docs/platform/org.gorca.ShellHelper.md`,
   and extend the extension's access tests.

`org.gnome.Shell.Eval` used by the spike is private-session-only (`--unsafe`),
so production code must not depend on it.

## Systemd sandbox findings (gorca.service)

The exact `gorca.service` properties were replayed in a nested private
`systemd --user` inside the private session. `contrib/systemd/gorca.service`
needs **no change** for the ShellHelper path.

- **Properties tested:** `ProtectSystem=strict`, `ProtectKernelTunables=yes`,
  `ProtectKernelModules=yes`, `ProtectControlGroups=yes`,
  `NoNewPrivileges=yes`, `RestrictSUIDSGID=yes`, `RestrictNamespaces=yes`,
  `LockPersonality=yes`, `PrivateTmp=yes`, `RestrictAddressFamilies=AF_UNIX
  AF_INET AF_INET6 AF_NETLINK`, `SystemCallArchitectures=native`,
  `StateDirectory/ConfigurationDirectory/CacheDirectory=gorca`,
  `StateDirectoryMode=0700` (`contrib/systemd/gorca.service:39-63`).
- **D-Bus and Wayland:** with the user manager inheriting the session
  environment, the unit sees `DBUS_SESSION_BUS_ADDRESS`, `AT_SPI_BUS_ADDRESS`
  and `WAYLAND_DISPLAY`; the session bus (14 names) and Wayland socket are
  reachable. A `systemd --user` manager started with a minimal environment
  supplies `DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus` itself,
  but does **not** supply `WAYLAND_DISPLAY`, `XDG_CONFIG_HOME`,
  `XDG_SESSION_TYPE` or `XDG_ACTIVATION_TOKEN`. The production user manager
  (and `gorca.service` `PartOf=graphical-session.target`) must import the
  graphical session environment; the helper path therefore does not rely on
  `WAYLAND_DISPLAY` inside the daemon for launching.
- **Python/GTK deps:** `/usr/bin/python3` inside the unit imports GTK 4.18.6
  and Adw 1.7.6; system Python/GI paths remain readable under
  `ProtectSystem=strict`.
- **Writable paths:** `HOME`, `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`,
  `$XDG_CACHE_HOME`, `$XDG_RUNTIME_DIR` and `$TMPDIR` are read-only (EROFS)
  in the unit. Only `$STATE_DIRECTORY` (`~/.local/state/gorca`),
  `$CONFIGURATION_DIRECTORY` (`~/.config/gorca`) and `$CACHE_DIRECTORY`
  (`~/.cache/gorca`) are writable. `gorca-settings` must keep its own writes
  to the Control1 daemon, or use its own state under the user's XDG dirs
  when launched by the Shell (outside the unit). It must not expect the
  `gorca.service` environment to write outside those three directories.
- **GUI child of the unit:** a `gorca-settings` stub spawned from a unit
  appeared on the private display with no `XDG_ACTIVATION_TOKEN`; it
  inherited `NoNewPrivs=1`, Seccomp 2, 27 read-only mounts, and the unit's
  cgroup; it was killed when the unit stopped. It is usable as a fallback
  but remains coupled to the daemon's sandbox lifetime.
- **PrivateTmp:** `PrivateTmp=yes` gives the unit a private `/tmp`; in this
  rig (private world under `/tmp`) only the private mount was visible. The
  production daemon should not pass file paths under `/tmp` to the settings
  process. No production dependency relies on `/tmp`.
- **Rig caveat:** transient units with `ProtectSystem=strict` and
  `HOME`/root on `/dev/shm` fail to load with "bad unit file setting"
  (systemd treats the tmpfs parent as unsafe); the spike keeps the private
  root under `/tmp`. The spike's GUI-child unit uses `PrivateTmp=no` so it
  can see the rig's sockets and scripts, while a separate `PrivateTmp=yes`
  probe verifies the private `/tmp` effect. This is a test-rig artifact, not
  a production issue.

## Constraints for downstream slices

- **S-6 (`gorca-settings`):** set `DBusActivatable=false` in
  `org.gorca.Settings.desktop` (unless a `.service` is shipped and tested);
  keep `StartupNotify=true`; keep the GApplication id equal to
  `org.gorca.Settings` so Shell associates the window by `wm_class`.
  Single-instance forwarding via `--page` works; the app must handle
  activation of an already-running instance by presenting/switching page
  without relying on it to raise itself (`Main.activateWindow` is the raise
  path). A11Y-3 search-entry focus applies once the window is active.
- **S-2/S-3 (daemon/Reader wiring):** `DaemonRequest::OpenSettings` and
  `gorca settings` must share one launch function. Preferred sequence:
  call ShellHelper `ActivateApp` (with page if the contract adds it); on
  helper unavailable/denied, spawn `gorca-settings` (which needs
  `WAYLAND_DISPLAY` and session bus in the daemon env) and optionally ask
  the helper to raise once a window exists. The daemon is inside the
  sandbox, so it cannot use `org.gnome.Shell.Eval`; do not construct that
  path. `org.gorca.Control1` is unchanged (no ADR-0011 §2.3 change).
- **S-7 (CLI):** `gorca settings [page]` from a terminal is outside the
  `gorca.service` cgroup; if it calls ShellHelper directly, the allowlist
  (exe + full cgroup path, `helper.js:380-406`) will reject it unless that
  exe/cgroup is separately allowlisted (not tested here). Either route CLI
  `settings` through the daemon/Control1 (or a helper method that does not
  require the gorca.service cgroup), or document CLI plain spawn as
  tokenless fallback. This needs an explicit decision in S-7.
- **Tests/S-8:** private-session e2e must run with `--unsafe` only if it
  needs `Shell.Eval`; production activation must be tested through the
  Helper D-Bus method. If a test installs the desktop file at runtime, poll
  for `Shell.AppSystem.lookup_app()` (up to ~4 s observed).

## Risks / open questions

- Headless Shell does not reproduce production focus-stealing prevention;
  token presence and `Main.activateWindow` behavior are the verified
  proxies. A real-session smoke check should confirm that `Main.activateWindow`
  raises the GTK4 toplevel from a maximized/fullscreen app.
- The exact Helper method signature (page/args vs separate forwarding) is
  not fixed; the spike verified `ActivateApp`-style behavior without a
  page argument, and verified GApplication `--page` forwarding separately,
  not the combined call.
- `DBusActivatable=true` with an installed `.service` file was not tested;
  `DBusActivatable=false` is the safe recommendation.
- The helper's allowlist currently has no entry for `gorca-settings`; only
  the daemon needs to call `ActivateApp`, so the settings exe should not be
  added. The helper version/contract doc and access tests must be updated
  when the method is added.

## Implementation (S-0 follow-up, 2026-12-19)

The chosen path is now implemented; this supersedes the earlier `ActivateApp(s app_id) -> b`
proposal in the "Proposed ShellHelper contract delta" section above.

### ShellHelper v3 (`contrib/gnome-shell-extension/gorca-helper@gorca/`)

- `helper.js`: `VERSION = 3`; `Capabilities` adds the opt-in cap `activate`.
  New method `ActivateApp(s desktop_id, s page) -> a{sv}` (introspection updated):
  - policy: caller must be allow-listed with cap `activate` **and** `desktop_id` must be in the
    matching rule's new `apps` array (`AccessDenied` otherwise; v2 configs without `apps` gain no
    activation);
  - `desktop_id` is validated as `Name.desktop` (<=128 chars); `page` is empty or 1-64 chars of
    `[A-Za-z0-9_.-]`;
  - `Shell.AppSystem.lookup_app(desktop_id)` resolves the app (`no-app:` otherwise); if it has
    windows, `Main.activateWindow(win, global.get_current_time())` raises it (`action = raised`);
    otherwise `app.activate()` uses the Shell launch path and its activation token
    (`action = launched`);
  - page delivery: when raised, the desktop entry's `Exec` argv is spawned immediately with an
    appended `--page=<page>` (`page = sent`); when launched, a bounded waiter (100 ms poll, 5 s
    timeout, at most 16 pending waiters) waits for the first window and then spawns the same
    GApplication forwarding invocation (`page = scheduled`). Spawn failure reports `failed`
    without undoing the activation. `Exec` field codes (`%`) are refused with `bad-args:`;
  - no `Shell.Eval`, no input injection, no blocking; locked sessions refuse; clear timers on
    `stop()`.
- `metadata.json`: extension version 1 -> 2 (helper `Ping` is 3).
- `docs/platform/org.gorca.ShellHelper.md`: v3 header, `ActivateApp` table row, activation
  semantics, `activate` cap, rule `apps`, error prefixes (`no-app:`, `disabled:`), limits and
  client notes updated.
- Existing access/pointer/flood scripts updated for `Ping == 3` / `v3 owns`; no behavior change
  for v1/v2 methods.

### Rust client (`crates/gorca-shell-helper`)

- New `src/activate.rs` (exported from `lib.rs`):
  - `ActivationClient::new(connection)` +
    `activate_app(desktop_id, page: Option<&str>, deadline) -> Result<ActivationOutcome, ActivationError>`;
  - `ActivationOutcome { action: ActivationAction, window: Option<u64>, page: PageDelivery }`,
    `SETTINGS_DESKTOP_ID = "org.gorca.Settings.desktop"`;
  - MI-7 owner check (`org.gorca.ShellHelper` owner == `org.gnome.Shell` owner) on every call,
    verified unique-name destination, reply-sender check, deadline on every step, one retry after
    250 ms on `rate:`, error mapping (`Denied`, `Locked`, `RateLimited`, `NoApp`, `BadArgs`,
    `Unavailable`, `Unsupported`, `Timeout`, `Failed`);
  - independent of the pointer actor/availability gate, so a caller with only `activate` can use it.
- `tests/fake_helper.rs`: fake helper gains `ActivateApp`; 4 new integration tests cover
  raised/launched/page outcomes, error mapping and rate retry, untrusted owner (never called),
  timeout and squatter (`20` tests pass).
- Unit tests in `activate.rs` cover outcome decoding, remote prefix mapping and D-Bus error mapping.

### Tests and evidence

- `tests/settings/p13_activation.py` adds a helper phase that starts a **nested private
  `test-rig.sh` headless Shell** (real extension, **no `Shell.Eval`**) and runs
  `tests/settings/p13_helper_probe.py` as the allow-listed `py-a` identity over the real
  `org.gorca.ShellHelper` D-Bus interface. It verifies Ping 3, caps, fresh launch with page
  forwarding, activation token, raise of existing Settings/Holder windows, page forwarding on
  raise, allowlist/cap/app denials, invalid ids/page, `no-app`, Exec field-code refusal and
  single primary process.
- Latest run: **44/44 checks PASS** (previous 27/27 spike checks unchanged).
  Evidence overwritten at `docs/reports/2026-12-19-lpe-m14-s0-results/p13_activation.{json,log}`.
- `contrib/gnome-shell-extension/test-access.sh` passes against v3 (`allowed, version 3`).
- Gates: `rustfmt --check` on changed Rust files; `cargo clippy -p gorca-shell-helper --all-targets
  -- -D warnings`; `cargo test -p gorca-shell-helper` in `private-session.sh --no-display`;
  `cargo run -p xtask -- deps|strings|legacy` all pass. Workspace-wide clippy is currently red on
  unrelated `gorca-core` files modified by another agent (`browse/commands.rs`,
  `commands/tests/cues.rs`, `feedback.rs`, `present/notification.rs`), not on this crate.

### Configuration and S-7 wiring note

`ActivateApp` is opt-in. A rule must add both the cap and the desktop id, e.g.:

```json
{"allowed":[{"exe":"/usr/local/bin/gorca","cgroup":"/user.slice/.../gorca.service",
  "caps":["capture","pointer","activate"],"apps":["org.gorca.Settings.desktop"]}]}
```

`gorca settings` / `DaemonRequest::OpenSettings` (S-7) can call
`ActivationClient::activate_app(SETTINGS_DESKTOP_ID, page, deadline)`; if the helper is
unavailable/denied/too old, fall back to the tokenless plain spawn documented above (and raise via
helper later if available). `contrib/systemd/gorca.service` and `apps/gorca-settings/` were not
modified.
