# gorca braille virtual-display harness

Headless, isolated harness for the braille helper (ADR-0009 §14.4, slices
0.4b/0.4d). It drives a **private `brltty`** with the virtual braille display
driver (`vr`), a **virtual display peer** implementing the `vr` protocol
(P-10), and (when built) the `gorca-braille-helper` binary over its protocol
v1 framing (§8.7). No desktop, D-Bus, a11y bus, system `brltty.service` or
real braille hardware is touched.

## Quick start

```sh
tests/harness/braille/run.sh                      # self-tests + all scenarios
tests/harness/braille/run.sh --selftest-only      # protocol/peer/launcher tests
tests/harness/braille/run.sh --only connect       # one scenario
tests/harness/braille/run.sh --build              # cargo build the helper first
tests/harness/braille/run.sh --list               # scenario names
GORCA_BRAILLE_HELPER=/path/to/helper tests/harness/braille/run.sh
tests/harness/braille/run.sh --json /tmp/braille-report.json
```

Use the system `/usr/bin/python3` (harmless stdlib only in the harness itself;
the optional self-test oracle uses the system `python3-brlapi` module). The
helper is resolved from `--helper`, `GORCA_BRAILLE_HELPER`,
`CARGO_BIN_EXE_gorca-braille-helper`, `$CARGO_TARGET_DIR/{debug,release}` and
`target/{debug,release}`; it is never built implicitly (use `--build`; that
waits for other `cargo` processes first and runs one build at a time).
Scenarios that need a missing binary/dependency print an explicit `SKIP ...`
line. Exit status is 0 when no test failed (1 with `--fail-on-skip` if
anything was skipped; 1 on failure).

## Files

| File | Role |
|---|---|
| `bin/braille-ns.sh` | namespace wrapper: `unshare -Urmn`, private loopback, tmpfs over `/var/lib/BrlAPI`, unique `/tmp/gorca-brl.XXXXXX`, env isolation |
| `vr_peer.py` | virtual `vr` display peer: `cells`, dots/Visual/Status parsing, `Route`/keys/`cells` injection, unplug/replug, reconnect |
| `brltty_launcher.py` | private brltty launcher (unique socket/pidfile/log/prefs/runtime dirs), recorded-PID stop/kill/restart |
| `braille_proto.py` | helper protocol v1 framed codec (client encode, helper decode, bounds) |
| `helper_client.py` | spawns `gorca-braille-helper`, sends Hello/Configure/Show/Control/Ping, collects events with timestamps |
| `scenarios.py` | end-to-end scenarios and assertions (see below) |
| `selftest.py` | pure codec/`vr` parser tests + environment test with a Python BrlAPI oracle |
| `bin/oracle_brlapi.py` | test-only oracle using system `python3-brlapi` (self-test only) |
| `run_all.py`, `run.sh` | test grid runner, JSON report, SKIP handling |

## Isolation model

Everything runs inside `bin/braille-ns.sh`:

* `unshare -Urmn` gives a private unprivileged user, mount and network
  namespace (verified on this host: `unshare -Urmn` works; `bwrap` is not used
  because it cannot bring loopback up without `CAP_NET_ADMIN` in its netns).
* Loopback is brought up inside the namespace only; brltty's BrlAPI TCP
  listener `127.0.0.1:4101` is unreachable from the host.
* `/var/lib/BrlAPI` is replaced by a private tmpfs, so BrlAPI's Unix socket and
  lock files never touch the live `/var/lib/BrlAPI`.
* Fresh temp root `/tmp/gorca-brl.XXXXXX` (mode 700) with private
  `HOME/XDG_*/TMPDIR`; brltty gets `-W`, `-U`, `-F`, `-P`, `-L` inside it.
* `BRLAPI_HOST=127.0.0.1`, `BRLAPI_AUTH=none`, `CONTROLVT=0` are exported;
  `DBUS_*`, `AT_SPI_*`, `WAYLAND_DISPLAY`, `DISPLAY` are unset.
* Only PIDs recorded by the launcher/helper client are signalled; the temp root
  is removed on success and kept on failure for debugging
  (`GORCA_BRAILLE_KEEP=1` or `--keep` keeps it on success too).
* brltty is started as `-b vr -d server:<socket> -x no -s no -A auth=none -n`
  (screen/speech drivers `no`). The system `brltty.service` is never started or
  touched.

## Scenarios

`connect`, `write` (abc/hello/xyz/Привет exact cells + `Shown`), `routing`
(caret/browse/review, 0-based cells, `routing_keys=false`, withheld),
`display_keys` (17 basic + 14 extended canonical keys: `fn2`..`fn12`,
`pref_menu`, `info`, `help`; F13/F14 and unbound `KEY_ENTER` dropped;
`extended_keys=false` ignores function keys), `resize` (20x1 → 12x2 → 10x1),
`unplug_replug` (peer closes/reopens; `Lost`/`Disconnected` + `Ready` +
cached-presentation `Shown` redraw ≤ 2 s, then a changed frame),
`brltty_restart` (SIGKILL recorded brltty + restart; `Ready` + redraw + dots
≤ 2 s), `helper_kill` (SIGKILL helper + replacement; changed `Show` frame
≤ 2 s; SIGSTOP/SIGCONT),
`malformed_input` (10 truncated/oversized/unknown-tag/bad-field frames; no
panic, bounded RSS, Error or clean close). Each scenario prints measured
reconnect timings in its metrics. `selftest/environment` also measures
vr-only unplug/replug and brltty-restart timing with the Python oracle.

## Verified `vr` / BrlAPI facts (brltty 6.7, 2026-12-21)

* `vr` cell routing is **1-based** on the wire: `Route 1` reaches a BrlAPI
  client as key `0x20010001` (ROUTE block arg = 1); `Route 3` → arg 3, `Route
  21` with 20 cols × 2 rows → arg 21. The helper must convert to a 0-based
  display cell before resolving routes.
* `vr` key command name is `KEY_FUNCTION <n>` (not `Function`); `KEY_FUNCTION n`
  reaches the client as keysym `0xFFBE + n` (SYM type): `KEY_FUNCTION 3` →
  `0xffc1` = XK_F4, `KEY_FUNCTION 12` → `0xffca` = XK_F13, `KEY_FUNCTION 13` →
  `0xffcb` = XK_F14. `KEY_FUNCTION 0`, `KEY_F1`, `F1` and `Function 1` are
  ignored by brltty 6.7, so XK_F1 (canonical `fn1`) is not reachable through
  the virtual driver; the `display_keys` scenario covers `fn2`..`fn12` plus
  dropping F13/F14. `KEY_ENTER` → `0xff0d`, `KEY_PAGE_DOWN` → `0xff56`.
  `PREFMENU`/`INFO`/`HELP` are CMD codes 52/50/49. Basic names are
  case-insensitive (`LnDn`, `WinUp`, `Top`, `Bot`, `LnBeg`, `LnEnd`, `Home`,
  `Back`, `Refresh`, `FWINLT/FWINRT`, `HWINLT/HWINRT`, `CHRLT/CHRRT`,
  `Route_Line`).
* `Braille "..."` lines contain `cols*rows` cells flattened row-major; each
  cell is `|`-separated dot numbers 1–8 (blank token = 0). `Status` and
  `Visual` lines are also recorded.
* `enterTtyMode(BRLAPI_TTY_DEFAULT)` fails without a controlling TTY
  ("Can't determine tty number"); `CONTROLVT=0` makes it succeed. The harness
  exports `CONTROLVT=0`.
* `watchParameter` for `DEVICE_ONLINE`/`DISPLAY_SIZE` requires
  `PARAMF_GLOBAL`; unplug makes brltty emit `DEVICE_ONLINE=false` and
  `DISPLAY_SIZE=[0,0]`, and replug restores them.
* Consecutive `vr` input lines sent back-to-back without pacing can be
  coalesced/dropped by brltty 6.7 (`Route 3` immediately followed by `LnDn`
  delivered only the route in probing); the harness waits for each key/route
  event and inserts a short gap in the oracle self-test.
* **libbrlapi 0.8.6 display-size cache (resize caveat):** the handle caches
  `cols x rows` from connection. Parameter reads/watches report new
  `DISPLAY_SIZE`, but `brlapi__getDisplaySize` and the Python
  `handle.displaySize` stay stale, and `brlapi__writeDots` sizes its region
  from the cached value. Growing 20x1 -> 12x2 succeeds with the old 20-cell
  region (brltty pads the frame to 24 cells); shrinking 12x2 -> 10x1 fails
  with server error 6 `(rsiz >= 1) && (rsiz <= displaySize) ... invalid region
  size`. libbrlapi's default exception handler then prints `Crashing the
  client now. You may want to use brlapi_setExceptionHandler...` and terminates
  the process; the helper must install an exception handler (or avoid server
  exceptions entirely by refreshing the handle size on shrink). The `resize`
  scenario checks both grow and shrink, so the helper must refresh the handle
  size (for example reconnect/reopen or an explicit region-size write path) on
  shrink.
* The `vr` driver suppresses `Braille` output when dots are unchanged. After
  helper SIGKILL/restart or unplug/replug, a cached frame can therefore not
  prove the helper redrew. The scenarios assert the helper's `Shown` redraw ack
  plus a subsequent changed `Show` frame (`unplug_replug`, `brltty_restart`,
  `helper_kill`).
* **brltty quirk:** if a BrlAPI client accepts `RESTARTBRL` (0x2000004a, e.g.
  via `acceptAllKeys()`), brltty defers restarting its braille driver on
  display unplug until that client disconnects (measured 2.5–2.8 s). A client
  that accepts only the basic command set (or ignores `RESTARTBRL`) makes
  brltty re-listen in ~40–120 ms. The helper should ignore `RESTARTBRL` even
  with `extended_keys=true`.
* `brltty -V` does not list drivers; vr presence is checked via
  `/usr/lib/brltty/libbrlttybvr.so`.

## Gaps / out of scope for 0.4b harness

* End-to-end scenarios print an explicit SKIP until `gorca-braille-helper` is
  built (or found via `--helper`/`GORCA_BRAILLE_HELPER`); the self-tests run
  regardless and cover the `vr` peer, launcher, namespace isolation, codec,
  and vr-only reconnect timing.
* `fn1` cannot be produced through the brltty 6.7 virtual display (see the
  `KEY_FUNCTION` mapping fact above); `display_keys` covers `fn2`..`fn12` and
  leaves `fn1` to the helper's unit tests.
* Full §14.4 matrix not in the 0.4b slice brief (pan/tables/flash/chooser,
  hot reload, secret canary sweep) awaits 0.4b/0.4c implementation; the daemon
  side (`BrailleOut` service, deadline kill, watcher) is 0.4c.
* Real-display checklist items are M20 hardware work.
