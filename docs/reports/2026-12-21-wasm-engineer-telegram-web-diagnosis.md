# Telegram Web plugin not loading after clean v0.3.2 install — diagnosis

Date: 2026-12-21. Author: wasm-engineer. Live-session actions: read-only (journalctl,
`gorca plugin list/digest/pins/config check`, read-only file inspection); no service
restart/stop, no live bus contact. Reproduction ran in `tools/private-session.sh --no-display`.

## Result

The plugin does **not** load in the live service, but the reason is the global config gate:
`[plugins] enabled` defaults to `false` and the fresh `~/.config/gorca/gorca.toml` has no
`[plugins]` section. `gorca_daemon::wire_plugins` returns before loading packages and logs
nothing in that case. The installed package, digest/pin, ownership, trust and Firefox app
identity are all fine.

## Evidence

### 1. Owner config and default gate

- `~/.config/gorca/gorca.toml` (mtime 2026-12-21 16:03) contains only:
  `schema = 7` and `[speech] language = "ru"`; no `[plugins]` table.
- `gorca config defaults` prints `[plugins] enabled = false`;
  `crates/gorca-config/src/settings.rs:1368-1377` (`PluginsSettings: Default` bool `false`),
  `:2210` schema row default `"false"`.
- `crates/gorca-daemon/src/config_task.rs:783` (`startup_plugins`) returns
  `PluginsSettings::default()` for a missing/unreadable file;
  `crates/gorca-daemon/src/lib.rs:697-710`:
  `if !settings.enabled { return core; }` — early return before any plugin log.

### 2. Live journal (read-only)

- After the clean install, every gorca start (16:00:25, 16:00:56, 16:03:07, 16:03:10,
  16:09:07 MSK) has **no** `plugin loaded`, `plugin runtime ready`, `add-on`, or `trust` line.
  Current live PID 385030 started 16:09:07 without loading any plugin.
- Pre-install development unit (13:54:48 MSK, PID 4223) did load it:
  `INFO gorca_daemon::plugins: plugin loaded id=gorca.telegram-web tier=FirstParty`
  `INFO gorca_daemon: plugin runtime ready plugins=["gorca.telegram-web", "private-addon"]`
- The clean-install purge (§4) removed `~/.config/gorca` (and `~/.local/share/gorca`, etc.); an
  earlier release install report (§11) records the old `gorca.toml` had `[plugins] enabled =
  true` (lines 91-93). The clean-install setup recreated the minimal `gorca.toml` with only the
  Russian speech language, dropping that section.

### 3. Installed package, pin and trust

- `/usr/lib/gorca/addons/gorca.telegram-web/` (root:root, 0755/0644): `manifest.toml`,
  `plugin.wasm`, `i18n/{en,ru}.msg`; `/usr/lib/gorca/addons/gorca.system-scopes/`.
- `gorca plugin digest /usr/lib/gorca/addons/gorca.telegram-web` =
  `9b7f1ba06aa40639a5333336bc87c1d8b2ba444f1dc8495ab47326a10bb37872`, equal to
  `plugins/pins.txt` and `gorca plugin pins`.
  `gorca.system-scopes` digest `e29bc067...ce08a17` also equals pin.
- Installed `plugin.wasm` and `manifest.toml` are byte-identical to
  `plugins/dist/gorca.telegram-web/` (sha256 `511ad7c8...` / `ff3c0aef...`).
- `gorca plugin list --json` -> `[{"id":"gorca.telegram-web",...,"source":"first-party"}]`.
- No `~/.config/gorca/plugin-trust.toml` / `plugin-trust.d/` exists (fresh profile). Not needed:
  first-party pinned packages load at `tier=FirstParty` without a user trust record.
- `gorca plugin check|info /usr/lib/gorca/addons/gorca.telegram-web` returns
  `package layout refused (wrong-owner)` by design: the CLI review path uses
  `OwnerPolicy::CurrentUser` for user-owned third-party packages, while the daemon loads
  pinned root-owned first-party packages with `OwnerPolicy::Any` and checks the compiled pin.
  This is not a package defect.

### 4. Firefox scope / identity

- Manifest `[match]` has `apps = ["firefox-esr", "firefox", "chromium", "chrome",
  "google-chrome"]`, `urls = ["https://web.telegram.org/a/*", "https://web.telegram.org/k/*"]`.
- `/usr/bin/firefox-esr` -> `/usr/lib/firefox-esr/firefox-esr`, so the executable identity
  name is `firefox-esr`, present in the manifest app list.
- `plugins/system-scopes/scopes.toml` intentionally has no browser entry: browsers are
  ordinary applications (SS-0), not system scopes.
- `gorca-identity.service` is active (`--identity-helper`, socket
  `/run/user/1000/gorca/identity.sock`), so URL-scoped plugins will have verified identities.
  The daemon did not log `application identities come from the identity helper` only because
  `wire_plugins` returned early before that check.
- Fresh-profile differences: `~/.config/gorca/preview.env` and the service drop-in
  `gorca.service.d/preview.conf` were purged by the clean install; `[plugins] synthetic`,
  `report.synthetic_structure` and `[vactions] enabled` all default to `false` (these gate the
  chat-header virtual region and the menu/reply virtual actions, not plugin loading).

### 5. Private-session reproduction (installed binary, installed addons)

Command (`tools/private-session.sh --no-display`, fresh temp XDG dirs, temp config
`schema = 7` + `[plugins] enabled = true`, installed `/usr/local/bin/gorca`, flags
`--no-keyboard --no-pointer --no-probe --no-cues --no-enable --speech=ssip
--ssip-socket=$TMPDIR/none.sock`, `timeout 4s`; rc 124 from timeout, no live interaction):

```
INFO gorca_daemon::plugins: plugin data loaded id=gorca.system-scopes tier=FirstParty
INFO gorca_daemon::plugins: plugin loaded id=gorca.telegram-web tier=FirstParty
INFO gorca_daemon: plugin runtime ready plugins=["gorca.telegram-web"]
```

Confirms: with the gate open, the installed v0.3.2 binary loads the installed pinned plugin
cleanly.

## Classification and fix

- **Classification:** install/config gap (clean-profile reset dropped `[plugins] enabled =
  true`); not a plugin/code bug, not a digest/pin mismatch, not a trust problem.
- **Recommended owner action:** add to `~/.config/gorca/gorca.toml`:

  ```toml
  [plugins]
  enabled = true
  ```

  then restart gorca (`systemctl --user restart gorca.service`, or Super+Alt+G twice). Check
  the journal for `plugin loaded id=gorca.telegram-web tier=FirstParty` and
  `plugin runtime ready plugins=["gorca.telegram-web"]`. If full Telegram Web virtual actions
  and the chat-header region are wanted, also enable `[vactions] enabled = true` and, for the
  header, `[plugins] synthetic = true` plus `report.synthetic_structure = true`.

- Optional follow-ups (not implemented, outside this diagnosis): mention the quick
  enable-plugins step in the clean-install/owner note or `gorca plugin list` output; a debug
  log when the plugin runtime is skipped because `[plugins] enabled = false` could aid future
  triage.
