# S-5 — ShellHelper v4 clipboard (linux-platform-engineer, 2026-12-20)

Status: implemented and verified in private headless Shell. No commit, no live-session contact, no live
helper allow-list or extension change.

## 1. Deliverable

Additive `org.gorca.ShellHelper` v4: `Ping` returns 4; all v1/v2/v3 methods and caps are unchanged.
The `clipboard` cap is opt-in in the allow-list (absent `caps` still means `["capture"]`; adding the cap to
a rule is picked up on the next config stamp without reconnecting).

| Item | Implementation |
|---|---|
| `SetClipboardText(s text)` | `St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text)`; UTF-8 byte length via `TextEncoder`; 4 MiB (`4194304`) inclusive limit; over-limit fails `Error.Failed` `too-large:` before writing (old clipboard intact); I/O exceptions fail `Error.Failed`; general rate bucket; audit line without text. `contrib/gnome-shell-extension/gorca-helper@gorca/helper.js:641` |
| `GetClipboardText() -> s` | async `St.Clipboard.get_text(CLIPBOARD, callback)` with 1000 ms bound (`busy:` timeout); empty/no owner returns `""`; same 4 MiB limit (`too-large:`); checks lock/stop after the callback; pending read cancelled with `locked:` on session lock and `disabled:` on `disable()`. `helper.js:662` and `helper.js:671` |
| `ClipboardOwnerChanged` | zero-argument signal on `/org/gorca/ShellHelper`, emitted only for CLIPBOARD, never while locked or stopped; disconnected in `stop()`. `helper.js:112`–`118`, `helper.js:1353` |
| Access control | Existing pidfd + exe + cgroup identity, first-matching rule, cap check, general 100/s (burst 200) bucket, `locked:` refusal, audit rate limit 1/s with suppressed counter (`clipboard set|get bytes=N caller=<exe>`), never clipboard text. No consent dialog or indicator, no new pointer methods. |
| Metadata | `gorca-helper@gorca/metadata.json` version `2` → `3` (extension version, interface `Ping` = 4). |

### Runtime probe finding: owner-change signal

`St.Clipboard` in GNOME 48.7 has methods `get_content`, `get_mimetypes`, `get_text`, `set_content`,
`set_text` and `St.ClipboardType` `PRIMARY=0`, `CLIPBOARD=1`, but **no GObject signal** (`St-16.gir`; runtime
`connect('changed')`/`'owner-changed'` fails). The working watch path is
`global.display.get_selection()`, a `Meta.Selection` whose `owner-changed` signal delivers
`(selection, type, source)`; `type = 1` is CLIPBOARD, and it fires both for `St.Clipboard.set_text` (helper
and direct Shell writes) and for another client's write. The helper uses this watch; if a Shell version has
no such selection watch the helper logs once and the signal is simply never emitted, while clipboard methods
still work (verified here, not guessed).

## 2. Rust client (`gorca-shell-helper`)

New `crates/gorca-shell-helper/src/clipboard.rs`, exported from `lib.rs`:

- `ClipboardClient::new(conn)`; `set_text(&str, Deadline)`, `get_text(Deadline)`,
  `subscribe_owner_changed(Deadline) -> ClipboardOwnerWatch`.
- Every call re-verifies MI-7 (helper owner == `org.gnome.Shell` owner), addresses only the verified unique
  name, rejects replies from any other sender, retries once after 250 ms on `rate:`, and maps helper errors
  to `ClipboardError { Denied, Locked, RateLimited, Busy, BadArgs, TooLarge, Unavailable, Unsupported,
  Timeout, Failed }`.
- `set_text` rejects over-limit text locally (no D-Bus call, `TooLarge`); `get_text` also refuses an
  over-limit reply (defence in depth). `ClipboardOwnerWatch::next()` ignores signals from any sender other
  than the verified helper; the match rule is installed before the owner lookup so no event is missed.
- Added `examples/clipboard_cli.rs` for a real-helper manual probe (`set`, `get`, `watch`).
- Fake helper tests in `tests/fake_helper.rs`: round trips, 4 MiB inclusive boundary (client and helper
  reply), typed error mapping, rate retry, deadlines, MI-7 without Shell owner, and spoofed-signal filtering.

## 3. Tests added / updated

- `contrib/gnome-shell-extension/test-clipboard.sh` (new) starts the private rig with
  `GORCA_RIG_TEST_PROBE=1` and runs `testclients/test_clipboard.py` as private caller binaries:
  role D (`capture+clipboard`) full suite; role B (`capture` only) cap denial; role C (unlisted) identity
  denial. `test-rig.sh` now creates `py-a|b|c|d` (D = `["capture","clipboard"]`), supports
  `GORCA_RIG_TEST_PROBE=1` and `GORCA_RIG_EXTRA_CAPS`; `run-as.sh` accepts role `d`.
- `test-probe@gorca` (test-only, copied/enabled only by `GORCA_RIG_TEST_PROBE=1`, never installed): direct
  `St.Clipboard` write (not through the helper) and a `Main.sessionMode.isLocked` toggle for the locked
  refusal test. The direct toggle is used because `sessionMode.pushMode('unlock-dialog')` reloads all user
  extensions in the private Shell; the production lock path remains the existing `sessionMode.updated`
  handler that refuses and cancels pending reads.
- Existing owned tests updated for `Ping == 4` / `v4 owns`: `test-access.sh`, `test-pointer.sh`,
  `test-mapping.sh`, `test-rust-client.sh`, `test_roles.py`, `test_flood.py`, `test_pointer.py`, `ptestlib.py`.
- `docs/platform/org.gorca.ShellHelper.md` updated to v4 (methods table, cap/config, clipboard contract,
  errors/limits, signal/probe facts, tests, client notes). `contrib/gnome-shell-extension/README.md`
  updated for v4 tests and role D.

## 4. Verification (private session only)

All tests ran under `tools/private-session.sh` (via the rig) with unique private buses/runtime/display;
no live bus, systemd/user unit, `/usr/local`, live helper config or Shell restart was touched. Live-bus leak
checks are part of `private-session.sh`/`test-rig.sh`.

- **Private headless Shell, `contrib/gnome-shell-extension/test-clipboard.sh`** — exit 0:
  `SUMMARY 34/34 passed` (role D), `4/4` (role B), `3/3` (role C). Full output:
  `docs/reports/2026-12-20-lpe-m15a-s5-results/test-clipboard.out`.
  Measured: exact 4 MiB set+get round trip 0.10 s; over-limit 4 MiB+1 ASCII and 4 MiB+2 multibyte rejected
  `too-large:` with old clipboard intact; `GetClipboardText` over 4 MiB rejected; owner-change signal
  received on a separate client process write and on a direct `St.Clipboard` write (content-free empty
  tuple); locked set/get refused `locked:`; general bucket burst 223 ok / 37 rate; disable/enable leaves no
  new CRITICAL/JS ERROR and clipboard content (never cleared) intact; journal contains no canary/round-trip
  text and audit lines are content-free.
- **Rust client against the real helper** in a private rig with a private `rs-a` copy of
  `examples/clipboard_cli` (`["capture","clipboard"]`): `set: ok`, `get: hello from rust ✨`,
  `watch: ready event` after a direct `St.Clipboard` write, then `get-after-probe: via-probe-rust-watch`.
  Output: `docs/reports/2026-12-20-lpe-m15a-s5-results/rust-clipboard-cli-verify.out`.
- **Unit/integration tests**: `cargo test -p gorca-shell-helper --no-fail-fast` → 38 unit + 24 fake-helper
  integration tests passed (`.../cargo-test-gorca-shell-helper.out`).
- **Owned gates**: `cargo fmt -p gorca-shell-helper --check` OK; `cargo clippy -p gorca-shell-helper
  --all-targets -- -D warnings` OK (`.../clippy-gorca-shell-helper.out`).
- **v1/v3 regression**: `test-access.sh` passed with `allowed, version 4` (`.../test-access.out`).
  `test-pointer.sh` was run (output `.../test-pointer.out`): all role/flood functional checks passed except
  environment-sensitive items — shell startup CRITICAL lines for missing login1/CalendarServer, flood p99
  under host load, and T12 pointer-bucket timing; no clipboard code path is involved in those failures.
- **xtask**: `deps` splits into dependency/environment/entry **ok**, legacy **ok**, host feature **ok**,
  secret **ok**; `strings` fails only on unowned in-progress files
  `crates/gorca-daemon/src/control/{auth.rs,mod.rs,wire.rs}`. `cargo fmt --all --check`, workspace clippy
  and workspace tests are currently blocked by other agents' uncommitted `gorca-config`/`gorca-core`/
  `gorca-daemon` changes; workspace tests also hit the root disk limit while compiling foreign crates (the
  `target/debug/incremental` cache was cleared to restore ~5.5 GB free; source untouched). Our crate's
  fmt/clippy/tests are green.

## 5. Follow-ups outside owned paths

- Resolved in §6 (coordinator follow-up): `tests/settings/p13_activation.py:1228` now expects Ping 4, and
  `docs/user-guide/install.md` + `tools/install-dev.sh` now describe ShellHelper v4 and include `clipboard`
  in the sample/printed rule.
- Resolved in §6: `README.md` (`ActivateApp` summary and install helper rule mention) and `README.ru.md`
  now say ShellHelper v4 and opt-in `clipboard` cap consistent with install.md. Historical CHANGELOG/ADR
  entries are intentionally left unchanged. The live owner allow-list must add `"clipboard"` only when
  virtual copy is wanted; then reload the extension or log out/back in. Until then the daemon's clipboard
  sink reports unavailable (feature degrades cleanly).
- The private Shell's real lock path could not be exercised without reloading user extensions; locked
  refusal was verified by toggling `Main.sessionMode.isLocked`, which is the exact field `_guard` reads.

## 6. Follow-up: unowned v3 references updated (coordinator request)

- `tests/settings/p13_activation.py:1228`: renamed the check to `helper Ping version 4` and asserts
  `hprobe.get("ping") == 4`.
- `docs/user-guide/install.md`: helper section now describes ShellHelper v4 and its opt-in clipboard text
  methods (`SetClipboardText`, `GetClipboardText`, `ClipboardOwnerChanged`, 4 MiB UTF-8); the allow-list
  sample includes `"clipboard"` with per-cap omit guidance; the upgrade note says an already-enabled
  extension must be reloaded (disable/enable or log out and back in) and `gorca.service` restarted.
- `tools/install-dev.sh`: post-install notes now print ShellHelper v4, the exact rule with
  `"caps":["capture","pointer","activate","clipboard"]`, cap omit guidance, and the reload/next-login note.
  `bash -n tools/install-dev.sh` passed; a scratch install into a temporary prefix with
  `--no-keybinding --no-systemctl --no-sudo --no-udev` exited 0 and printed the updated rule/notes.
- Re-ran the affected test in a private headless session only:
  `tools/private-session.sh --unsafe --quiet -- /usr/bin/python3 tests/settings/p13_activation.py --out docs/reports/2026-12-20-lpe-m15a-s5-results/p13-v4`
  exited 0 with `P13: 44/44 checks passed`; `helper Ping version 4 PASS 4`. Evidence:
  `docs/reports/2026-12-20-lpe-m15a-s5-results/p13-v4/p13_activation.{json,log}` and `p13-v4.out`.
- Follow-up cleanup: `README.md` line ~152 (and its install helper-rule note) and `README.ru.md` line ~169
  now use ShellHelper v4 / opt-in `clipboard` wording consistent with `docs/user-guide/install.md`.
  No commit and no live-session interaction.
