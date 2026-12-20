# Real Control1 + gorca-settings end-to-end harness

`tests/settings/e2e_control1_gui.py` verifies the real `gorca` daemon's Control1 D-Bus
server (`org.gorca.Control1`, current settings schema 6; older fixture files are
upgraded on Save with a backup of their own schema) together with the real GTK4 `gorca-settings`
application. It never uses the fake Control1 server, never touches the live desktop or
buses, and only terminates process groups it started itself.

Everything runs inside a private session from `tools/private-session.sh` (own
`XDG_*`/HOME, unique Wayland display, private session bus, empty system bus, private
AT-SPI bus and a headless GNOME Shell). Display scenarios need the display mode and
`--unsafe` (Shell Eval to focus the GUI window). Protocol-only runs use `--no-display`.

Statuses in the JSON/log results:

| Status | Meaning |
|---|---|
| `PASS` | contract verified against the real server/GUI |
| `FAIL` | real mismatch or product bug (preserved in results) |
| `BLOCKED` | interaction cannot be automated in the private session (for example a real headless `FileChooserDialog` waiting for input), or the session lacks the external peer; exact reason kept |
| `INFO` | measurement/context, not an assertion |

## Build a test binary

The harness needs a `gorca` binary to launch. To test a clean committed state without
touching `refs/` or the repository, snapshot it into a temporary directory and build with
a dedicated target directory under `/tmp` (`. ./env.sh` first; one cargo build per agent):

```sh
. ./env.sh
SRC=$(mktemp -d /tmp/gorca-e2e-src.XXXXXX)
TGT=$(mktemp -d /tmp/gorca-e2e-target.XXXXXX)
git archive HEAD | tar -x -C "$SRC"
cd "$SRC"
CARGO_TARGET_DIR="$TGT" CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 \
    CARGO_PROFILE_DEV_DEBUG=0 cargo build -p gorca-daemon --bin gorca
```

When verifying landed-but-uncommitted work, snapshot the working tree instead of
`git archive HEAD`, record the base commit and dirty state, and keep the same dedicated
`CARGO_TARGET_DIR`. `CARGO_PROFILE_DEV_DEBUG=0` keeps the debug binary much smaller
(about 167 MB in the M14 rerun) for tight root disks. The private session strips most
environment variables, so pass the binary path through `GORCA_PASSTHROUGH`. Remove
`$SRC`/`$TGT` when done (the target directory is ~1.5 GB).

## Run

From `<repo>`:

```sh
. ./env.sh
export GORCA_BIN=/tmp/gorca-e2e-target.XXXXXX/debug/gorca
export GORCA_PASSTHROUGH="GORCA_BIN"
OUT=<repo>/docs/reports/2026-12-20-test-engineer-m14-e2e-rerun-results/final

# Raw D-Bus protocol scenario (no display needed)
tools/private-session.sh --no-display --quiet -- \
    /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario protocol --out "$OUT"

# GUI scenarios (one private session per scenario; display mode, Shell Eval for focus)
tools/private-session.sh --unsafe --quiet -- \
    /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario gui-render --out "$OUT"
```

Use `/usr/bin/python3` (system PyGObject/GTK4/AT-SPI); the project venv does not ship
GTK introspection. Run one scenario per private session; each scenario starts its own
real `gorca` daemon (with `--speech=ssip --ssip-socket=... --no-probe --no-pointer
--no-enable --ext-dir=... --config=... --state-dir=...`) and, where relevant, its own
`gorca-settings` process in a new session. `GORCA_BIN` is the only required variable;
the launcher receives `GORCA_SETTINGS_PKG` automatically.

Print the matrix over all result JSON files:

```sh
/usr/bin/python3 tests/settings/e2e_control1_gui.py --summary --out "$OUT"
```

## Scenarios

| Scenario | Display | What it checks |
|---|---|---|
| `protocol` | no | Introspection vs shipped XML, schema 6 (`GetSchema` en/ru, dynamic 18-section/91-key counts, BUG-1 section ids) vs `gorca config defaults`, effective/layer resolution, profiles/commands/voices/cues/dictionaries/symbols/extensions reads, pre-validation diagnostics before any write, S-3 Save/Revert/Reload/Reset/profile CRUD (`pending_delete`, pending Reset, save-pending refusal, BUG-5/8 regressions), S-4 keymap/dictionary/symbol immediate writes + NVDA/Orca import/export + temporary layer + read-only/save-pending refusals (BUG-7 regression) + extension disabled toggle and Save, S-5 speech viewer fd stream against a fake SSIP backend (speak event + BUG-6 stays-open regression), S-7 `gorca ctl` CLI parity and exit codes 0/1/2/3, `gorca settings` fallback and fake ShellHelper preference, diagnostics bundle + redaction, rate limiter `Error.Busy`, external config reload + `Changed`, `SetSafeMode`/`Restart` and BUG-2 sticky marker, safe-mode refusals |
| `gui-render` | yes | Real GUI connected to real daemon: all 19 pages derived from schema section ids (BUG-1), schema label/help coverage in AT-SPI, claimed/extension/advanced controls, extension row from real list, BUG-3 unique cue Play names, BUG-4 fallback descriptions for empty help, S-4 real dictionary/symbol rules and localized Import buttons, chrome and per-page accessibility audit |
| `gui-ru` | yes | Same as `gui-render` with `speech.language = "ru"` (Russian schema, chrome, page titles, AT-SPI text, localized Import buttons) |
| `gui-keyboard` | yes | Keyboard-only flow through RemoteDesktop: focus order, sidebar arrows, search + Enter, target selector (profile disables base rows with reason), Diagnostics bundle save (real file), Cues Play (`not-audible`), S-3 schema-row edit then Ctrl+S (`KEY_S = 31`; keycode 44 is `Z`, i.e. Ctrl+Z Revert) reaches daemon, saves `gorca.toml` and clears Dirty, S-4 extension toggle reaches daemon, stays in memory until Ctrl+S, then Save writes `extensions.disabled` |
| `gui-unavailable-retry` | yes | `gorca-settings --check` exit 3 with no daemon, unavailable view + Retry focus, daemon started later, Retry connects, external config edit reaches the retried client (MF-12 signal binding) |
| `gui-safemode` | yes | Daemon `--safe-mode`: banner, Diagnostics switch ON (MF-13 CamelCase `SafeMode`) and stays ON across a real `Changed` refresh, bundle save, disabled profile/content controls with safe-mode reason, global control enabled, extensions skipped (no `ext-test` rows/switches; either empty row or installed read-only first-party plugins), switch-off warning/marker |
| `activation` | yes | Desktop entry fields, `GDesktopAppInfo` PATH launch, second-instance `--page=diagnostics` forwarding, `--impersonate-orca` KeyboardMonitor owner, `settings.open` chord (`gorca+ctrl+comma`) and `gorca settings <page>` plain-spawn fallback. Real `ShellHelper` is not present in a standard private session (reported `INFO`); the verified-owner ShellHelper preference is tested with a fake helper in `protocol` |
| `file-dialog-probe` | yes | Standalone GTK4 `Gtk.FileDialog.open` in the private headless session; records portal absence and toplevel window; notes that S-4 lists populate and GUI Import is enabled (`gui-render`), while selecting a file in the in-process `FileChooserDialog` still needs interactive input not automated by this probe (`BLOCKED`) |

## Outputs

`--out DIR` writes per scenario:

- `DIR/<scenario>.json` — checks, statuses, counts, data paths;
- `DIR/<scenario>.log` — human-readable check lines;
- `DIR/data/<scenario>-*.json|txt|xml|tar.zst` — raw schema, pages, effective values, commands,
  introspection XML, diagnostics bundle, probe output;
- `DIR/logs/<scenario>/` — daemon and GUI stdout/stderr (`app.out`/`app.err`).

Scenarios can share one `--out` directory (file names are scenario-prefixed). Failing
results are never deleted or overwritten by a passing rerun: pick a new `--out`
directory when comparing builds, or archive the previous directory first. (Within one
output directory a rerun of the same scenario replaces that scenario's JSON/log.)

## Limitations and notes

- The tested binary is whatever `GORCA_BIN` points at. The tracked harness now covers
  landed M14 S-3/S-4/S-5/S-7 behavior; older binaries will fail or report `BLOCKED` with
  the exact D-Bus/CLI error. Record binary provenance (base commit, dirty state, build
  time, `sha256sum`) with the results.
- Safe mode runs the default config with extensions skipped (ADR-0013), so the private
  fixture's user profile and `ext-test` extension disappear there by design; `gui-safemode`
  adapts its assertions to the shipped first-party profile row and reports that as
  `INFO`. Installed first-party plugin packages live in `/usr/lib/gorca/addons` (outside
  private-session isolation) and can appear read-only on the Extensions page; the check
  allows those read-only rows but requires no `ext-test` rows or switches.
- The fixture extension manifest deliberately omits optional `label`/`help` on two keys
  to exercise schema fallbacks (BUG-4); described controls are checked, not hidden.
- `ShellHelper` is not present in a standard private session (no live helper). The
  protocol scenario launches a fake helper owning both `org.gorca.ShellHelper` and
  `org.gnome.Shell` to verify the owner pre-check and `ActivateApp` forwarding; activation
  tests the `GORCA_SETTINGS_BIN` spawn fallback and reports ShellHelper availability as
  `INFO`.
- Viewer redaction of secret/echo utterance ids is not reachable through Control1 (no
  trigger creates secret/echo utterances), so the protocol scenario reports it as `INFO`;
  the redaction logic is covered by `gorca-core` viewer unit tests. A `PreviewVoice`
  utterance has no explicit language (`Utterance.lang` is `None`), so the viewer `speak`
  event carries `"lang":""`; the harness accepts `""`/`"en"` and records the reason.
- `gorca ctl get <key> --json` currently emits `value` as a D-Bus `OwnedValue(...)` debug
  string rather than typed JSON (`INFO` in `protocol`); the CLI parity checks assert the
  record shape/layer/dirty/read-back rather than a typed scalar.
- Known real bugs are asserted by regression checks rather than relaxed: BUG-5 (dropped
  `Control1.Save` reply when a reload overlaps a content edit), BUG-6 (viewer stream emits
  spurious `closed`/`overflow`), BUG-7 (profile dictionary write ignores `save-pending`),
  BUG-8 (`Profiles.Create` then Save returns no diagnostics but writes no file). See
  `docs/reports/2026-12-20-test-engineer-m14-e2e-rerun.md`.
- Never run these scenarios against the live session bus: the harness asserts
  `GORCA_PRIVATE_SESSION=1` and display scenarios require `WAYLAND_DISPLAY` and
  `GORCA_HARNESS_DIR` from `tools/private-session.sh`.
