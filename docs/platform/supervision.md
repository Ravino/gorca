# Supervision, crash recovery and diagnostics (M11, ADR-0013)

Verified on the dev host (Debian 13, systemd **257.13-1~deb13u1**): the unit contract, the
`sd_notify` datagram protocol, exit-code semantics, the XDG/StateDirectory layout, the fallback
and toggle scripts, and the `systemd-analyze --user verify` result. Decisions and rationale:
`docs/adr/0013-supervision-and-diagnostics.md`; implementation plan:
`docs/reports/2026-12-19-architect-m11-plan.md`.

**Requirement:** systemd **>= 254** for `RestartMode=direct` and the directory options
(`StateDirectory=`, `ConfigurationDirectory=`, `CacheDirectory=`). Debian 13 ships 257.

## 1. Process supervision model

systemd is the supervisor. gorca never spawns a supervisor child or restarts itself after a
core-task crash: the reader exits and systemd restarts it 200 ms later (session restore is the
first focus re-read). The units live in `contrib/systemd/` and are user units (no root needed to
run; root is only needed once to copy binaries/scripts into `/usr/local/bin`).

### 1.1 `gorca.service` properties

`contrib/systemd/gorca.service` (installed unit; `ExecStart` is rewritten by the installer):

| Property | Value | Why |
|---|---|---|
| `PartOf=graphical-session.target` | — | stops with the session |
| `After=` / `Wants=gorca-identity.service` | — | identity helper (ADR-0026 2.7); gorca still runs unverified without it |
| `OnFailure=gorca-fallback.service` | — | crash-loop handover; not triggered by explicit stop |
| `StartLimitIntervalSec=60`, `StartLimitBurst=3` | 3 starts / 60 s | run 1 normal, run 2 normal (1 failure), run 3 safe mode (2 failures); a 4th start is refused and `OnFailure=` fires |
| `Type=notify`, `NotifyAccess=main` | — | readiness and watchdog pings via `sd_notify` (no libsystemd) |
| `ExecStart=/usr/local/bin/gorca --speech=auto --impersonate-orca` | 0.1 install path | `default_ext_dirs` finds `/usr/local/lib/gorca/extensions` without `--ext-dir` |
| `Restart=on-failure`, `RestartMode=direct`, `RestartSec=200ms` | — | direct restarts skip the failed/inactive state so `OnFailure=` fires only on the start limit |
| `SuccessExitStatus=75`, `RestartForceExitStatus=75` | — | exit 75 (leave safe mode) restarts without a failed state |
| `RestartPreventExitStatus=SIGKILL` | — | Orca `--replace` sends SIGKILL to `comm=orca`, operator kill and OOM must not loop (ID-3) |
| `TimeoutStartSec=10`, `TimeoutStopSec=5` | — | bounded start/stop |
| `WatchdogSec=2` | 4× the 250 ms ping period | backstop for a process hung where the in-process liveness thread cannot see it |
| `StateDirectory=gorca`, `StateDirectoryMode=0700` | `~/.local/state/gorca` | writable state under `ProtectSystem=strict`, exported as `$STATE_DIRECTORY` |
| `ConfigurationDirectory=gorca` | `~/.config/gorca` | exported as `$CONFIGURATION_DIRECTORY` |
| `CacheDirectory=gorca` | `~/.cache/gorca` | exported as `$CACHE_DIRECTORY` |

Hardening is unchanged from ADR-0001 §17.2: `NoNewPrivileges=yes`, `ProtectSystem=strict`,
`ProtectKernelTunables/Modules/ControlGroups=yes`, `RestrictSUIDSGID=yes`,
`RestrictNamespaces=yes`, `LockPersonality=yes`, `PrivateTmp=yes`,
`RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`,
`SystemCallArchitectures=native`. Deliberately not set: `PrivateDevices` (evdev/libei fallback,
audio), `PrivateNetwork`/`PrivateUsers` (D-Bus sockets under `XDG_RUNTIME_DIR`),
`RestrictRealtime`/`MemoryDenyWriteExecute` (RT scheduling, wasmtime JIT, and UPX unpacking:
the portable release binary decompresses into writable+executable memory at start-up, so a
W^X-denying unit kills it with SIGSEGV before `main`; verified 2026-12-21 on the UPX-packed
v0.1.0 binary under a transient `MemoryDenyWriteExecute=yes` unit: packed `status=11/SEGV`,
unpacked `status=0/SUCCESS`).
`ProtectSystem=strict` + `PrivateTmp` in a user unit creates a user namespace, so `/proc/<pid>/exe`
of processes outside it is refused; that is why `gorca-identity.service` runs outside the
sandbox. `gorca-identity.service` keeps the namespace-free hardening (`NoNewPrivileges`,
`RestrictSUIDSGID`, `RestrictNamespaces`, `LockPersonality`, `RestrictRealtime`,
`RestrictAddressFamilies=AF_UNIX`, `SystemCallArchitectures=native`, `SystemCallFilter`,
`UMask=0077`) but deliberately omits `MemoryDenyWriteExecute`: it runs the same UPX-packed
binary (`gorca --identity-helper`), which died with SIGSEGV under that property in v0.1.0. The
helper has no JIT; the trade-off is no W^X for a tiny process that only reads `/proc` and serves
one Unix socket. `StateDirectory`/`ConfigurationDirectory`/`CacheDirectory` are exempt from
`ProtectSystem=strict`.

The unit is **not enabled at login**; it is toggled with Super+Alt+G (`gorca-toggle`).

### 1.2 Exit codes

| Code | Meaning | Unit outcome |
|---|---|---|
| 0 | clean stop after SIGTERM/SIGINT, or clean success | stays inactive |
| 1 | fatal startup/runtime error that is not a crash | failure → restarted by `Restart=on-failure` (counts toward the start limit) |
| 2 | CLI usage error | failure (counts toward the start limit) |
| 70 | internal crash: unhandled panic, dead core task, dead reader lane, stalled lane, fatal startup | failure → restarted; crash report written where gorca code ran |
| 75 | intentional clean restart (leaving safe mode) | restarted via `SuccessExitStatus=75` + `RestartForceExitStatus=75`; does not trigger `OnFailure=` **unless** the start limit is already spent (see below) |

SIGKILL (operator kill, OOM, Orca `--replace`) is not restarted: the unit fails and `OnFailure=`
runs the fallback. Use `systemctl --user stop gorca.service` or the toggle for a graceful stop.

**Exit 75 and the start limit (V-1/Q-1, verified on systemd 257).** The start-limit counter counts
every start attempt, including the restart forced by `RestartForceExitStatus=75`. A transient user
unit with `Restart=on-failure`, `RestartMode=direct`, `SuccessExitStatus=75`,
`RestartForceExitStatus=75`, `StartLimitIntervalSec=20`, `StartLimitBurst=3` that exited
70, 70, 75 was not started a fourth time: it ended with `result: start-limit-hit` and
`status=75/TEMPFAIL` (Type=notify with `READY=1` behaves the same). A unit that has reached the
limit therefore fires `OnFailure=` even on a clean exit 75. Verified mitigation: calling
`systemctl --user reset-failed <unit>` from inside the running unit before exiting 75 clears the
counter; the fourth start then ran and the unit finished `result: success` with no failed state.
Consequence for the daemon/CLI: the leave-safe-mode path (`session.safe_mode_off` / `gorca
safe-mode off`) must clear the start limit with `systemctl --user reset-failed gorca.service`
before exiting 75 or restarting the unit at the limit; the CLI/command path owns that call.
The SELF gate in `tests/harness/run-m11.sh` models both cases (with and without reset-failed).

### 1.3 `sd_notify` protocol

gorca implements the `sd_notify(3)` datagram protocol itself with
`std::os::unix::net::UnixDatagram` (`std::os::linux::net::SocketAddrExt` for abstract addresses),
no libsystemd. `NOTIFY_SOCKET` is read once in daemon startup; `WATCHDOG_USEC` and `WATCHDOG_PID`
are honored when present. Without `NOTIFY_SOCKET` (dev, tests) notifications are a no-op and the
in-process liveness supervisor still runs.

- Socket: `NOTIFY_SOCKET` is either an absolute filesystem path or `@name` for the Linux abstract
  namespace (sent as a leading NUL byte in `sockaddr_un.sun_path`). The daemon connects to that
  address and sends one datagram per notification.
- Messages sent (newline-terminated key=value lines, UTF-8):
  - `READY=1` once the core is wired (at the "gorca started" point);
  - `WATCHDOG=1` after every fully healthy liveness round (every 250 ms);
  - `STOPPING=1` on SIGTERM/SIGINT before graceful shutdown;
  - optional `STATUS=...` text (never contains presentation text, typed text or window titles).
- `WATCHDOG_USEC` is the ping period from systemd; `WATCHDOG_PID`, when set, must equal the
  daemon PID or the daemon ignores the watchdog variables. The unit sets `WatchdogSec=2`, so the
  daemon pings at ≤ 250 ms (systemd.service(5) recommends pinging at half the timeout or less).
- Signals: SIGTERM/SIGINT graceful shutdown (write `session.toml` phase `stopping`, then
  `stopped`, exit 0); SIGUSR1 is logged and ignored (Orca `--setup` sends it, ID-3); no new
  signals.

### 1.4 Liveness supervisor (in-process)

Probed lanes: `reader`, `input`, `speech`, `drain`, `ext` (per-application actors are not
probed). A dedicated highest-priority message per lane loop replies on a oneshot; reply proves
the loop is turning, not just that the thread is alive. `PROBE_PERIOD = 250 ms`,
`PROBE_TIMEOUT = 250 ms`, abort after 2 consecutive failed rounds, `RUNTIME_STALL_ABORT = 1000 ms`.
Worst-case stall-to-abort ≤ 1 s. One failed round logs `tracing::error!` with lane, queue depths
and backtrace; round 2 writes a `stall` crash report and calls `std::process::abort()`. An OS
thread outside tokio checks a lock-free "last completed round" stamp every 50 ms and aborts after
1000 ms without one. `WatchdogSec=2` is the last-resort backstop.

## 2. State, config and cache directories

`StateLayout::resolve` precedence: explicit `--state-dir` (tests) → `$STATE_DIRECTORY` (first
component if colon-separated) → `$XDG_STATE_HOME/gorca` → `$HOME/.local/state/gorca`; the same
rule for `$CONFIGURATION_DIRECTORY`/`$XDG_CONFIG_HOME` and `$CACHE_DIRECTORY`/`$XDG_CACHE_HOME`.
Outside systemd the XDG fallback yields the same paths, so existing files keep working without a
move.

```
$STATE_DIRECTORY/ (= ~/.local/state/gorca, mode 0700 under the unit)
  session.toml            supervisor record: schema, boot_id, phase (running|stopping|stopped),
                          start_unix_ms, safe_mode, failures[] within 60 s; atomic temp+rename, 0600
  counters.toml           latest stats snapshot (<= 64 KiB, every 10 s, atomic)
  crash/report-*.toml     crash reports, newest 10 (<= 64 KiB each, 0600, fsync)
  diag/gorca-diagnostics-*.tar.zst   bundles from session.save_diagnostics (newest 5 kept)
  ext-settings.toml       extension KV, version = 1
$CONFIGURATION_DIRECTORY/ (= ~/.config/gorca)
  gorca.toml, gorca.toml.bak-v1, profiles/*.toml, plugin-trust.toml
$CACHE_DIRECTORY/ (= ~/.cache/gorca)
  plugins-cwasm/
```

`~/.local/share/gorca` (plugins, sounds) and `/usr/local/lib/gorca` stay read-only under the unit.
Unclean exit detection: previous `phase == "running"` with the same `/proc/sys/kernel/random/boot_id`
is unclean; `phase == "stopping"` is clean (a later SIGKILL during shutdown does not count).
`failures.len() >= 2` within 60 s enters safe mode; the safe-mode flag is sticky until cleared.
Crash reports are written to `$STATE_DIRECTORY/crash/report-<YYYYMMDDTHHMMSSZ>-<pid>.toml` with
fields `schema`, `kind` (`panic|task-panic|reader-lane|stall|startup-fatal`), `gorca_rev`,
`build_profile`, `time_utc`, `pid`, `boot_id`, `thread`, `location`, `message`, `backtrace`,
`stats`, `events` (last 256 event kinds, never payloads), `last_lane_verdicts`. Never payloads,
node names, window titles, typed text, config, environment, argv, or paths under `$HOME`.

## 3. Safe mode

Entered when `failures.len() >= 2` in the 60 s window at startup, or with `--safe-mode` /
`GORCA_SAFE_MODE=1` (this run), or `gorca safe-mode on` (persistent flag). It skips extensions,
plugins and user config/profiles (built-in defaults only); the watchdog, crash capture, session
record, state dir and diagnostics stay on. The state dir and extension settings are not modified.
Entry is announced once (`report.safe_mode`); leaving is `session.safe_mode_off` (bound
`gorca+ctrl+shift+d` in all four presets) or `gorca safe-mode off`, which clears the sticky flag
and exits 75 (clean forced restart; the CLI restarts the unit when it is active). A clean restart
never silently re-enables a crashing extension. Since the start-limit counter counts every start
(including exit 75), clearing the counter with `systemctl --user reset-failed gorca.service` is
part of the leave path; without it a leave while on the third start hits `start-limit-hit` and
starts `gorca-fallback.service` instead (see §1.2).

## 4. Crash-loop handover to Orca

`contrib/systemd/gorca-fallback.service` is a user unit: `Type=simple`, `After=gorca.service`,
`PartOf=graphical-session.target`, `Restart=no`, `TimeoutStopSec=3`,
`ExecStart=/usr/local/bin/gorca-fallback`. It runs **only** from `OnFailure=` of
`gorca.service` (start limit hit); an explicit stop never triggers it.

`tools/gorca-fallback.sh` (installed as `/usr/local/bin/gorca-fallback`, with
`/usr/local/bin/gorca-fallback.sh` as an alias of the same script):

1. resolves the reader: `$GORCA_FALLBACK_READER` when set (must be an absolute path; private
   session stub), else `orca` from `PATH`;
2. if there is no reader: speaks "no fallback screen reader is available" and exits 1;
3. if the resolved reader is `orca` and an `orca` process is already running (read-only
   `pgrep -x orca`, else scan `/proc/*/comm`; never signals anything), exits 0 and leaves it
   alone;
4. announces once through `notify-send` (best effort, 2 s) and `spd-say` (5 s timeout; espeak-ng
   fallback if spd-say fails): "gorca stopped after repeated crashes; starting Orca";
5. `exec`s the reader **without `--replace`** (with gorca dead a plain start succeeds; `--replace`
   would SIGKILL every `comm=orca`, ID-3).

The spoken handover line is outside the message catalogue and not governed by `report.*` (no
gorca config is available in that state); recorded as an exemption in ADR-0013 §2.6/2.7.

## 5. Toggle (`gorca-toggle`, Super+Alt+G)

`tools/gorca-toggle.sh` (installed as `/usr/local/bin/gorca-toggle`), serialized by a `flock` on
`$XDG_RUNTIME_DIR/gorca-toggle.lock` (a second press while busy is dropped):

1. `gorca-fallback.service` active → stop **that unit** (ours only; never an Orca started outside
   it), `reset-failed gorca.service`, start `gorca.service`;
2. else `gorca.service` active → stop it;
3. else → `reset-failed gorca.service`, start it.

`reset-failed` clears the start-limit counter for a deliberate restart and is **best-effort**
(`|| true`): on an inactive/unloaded unit systemd exits non-zero with `Unit gorca.service not
loaded`, which must not skip the `start` attempt — `start` alone decides whether the toggle
succeeds in the start branches. In the fallback branch the fallback stop must also succeed.
Safe mode remains sticky until cleared. Feedback stays `spd-say`/`espeak-ng` + `notify-send`,
independent of gorca. The script never kills Orca by name.

## 6. Diagnostics bundle (`gorca-diag`)

Pure leaf crate `crates/gorca-diag` (std + `tar` + `zstd`, no tokio, no zbus, no sockets). Entry
points: `gorca diag [--out PATH] [--no-journal]` (default
`$HOME/gorca-diagnostics-<UTC>.tar.zst`, non-zero on failure) and the command
`session.save_diagnostics` (bound `gorca+ctrl+d`, blocking thread with 10 s deadline, writes
`$STATE_DIRECTORY/diag/gorca-diagnostics-<UTC>.tar.zst` because the service cannot write `$HOME`
under `ProtectSystem=strict`, keeps the newest 5, announces the path).

Bundle `tar.zst` (deterministic headers, temp file next to `out` then rename) contains only:

`manifest.toml`, `config/gorca.toml`, `config/keymap.toml` (resolved chord → command name),
`versions.toml`, `state/session.toml`, `state/counters.toml`, `crash/report-*.toml`,
`extensions.toml` (settings namespaces/keys/value lengths only, quirk profile and rule names),
`journal/gorca.log` (last 2000 lines of `journalctl --user -u gorca.service -o cat`, 2 s timeout,
≤ 1 MiB). When the extension host is loaded, `state/counters.toml` carries `[extra]`
`extension_faults`, `extension_resets`, `extension_disabled`, `extension_rebuilds` and
`extension_degraded`; `GORCA_TEST_PLUGIN_TRAP=1` (H3 test knob) injects three bounded
`Fault::Trap` calls into each attached slot's call boundary, exercising the real reset, rebuild
and disable-in-process path with one spoken notice. `presentation.log` (say-all text, window titles) is **not** included by the CLI or the
in-daemon command; the lower-level `BundleInput::presentation` API remains opt-in for library
callers and still replaces secret samples with `<secret>`.
The bundle file is created `0600` (tar entries `0600`, newly created parent directories `0700`)
atomically with a same-directory rename and parent-directory fsync.

Redaction rules in `crates/gorca-diag/src/redact.rs`: allowlisted inputs only; `$HOME` → `~`;
user name and hostname → `<user>`/`<host>`; credential-looking `key=value` fields and PEM private
keys → `<secret>`; no environment, argv, clipboard, speech history, undo buffers, `ext-settings`
values, or plugin/extension state. `write_bundle` discovers the redactor from the state/config
directory layout and `/proc`/`/etc/passwd` (the library never reads the environment, rule 8);
callers that resolved `$HOME` from their environment getter (CLI/daemon `main.rs`, e.g. a
private-session `HOME` outside the XDG dirs) pass `Redactor::from_system().with_home(home)` to
`write_bundle_with_redactor`. Host probes (`gnome-shell --version`, `dpkg-query`,
`speech-dispatcher --version`, `uname`) are bounded to 500 ms with a spawned child killed on
timeout. "Nothing leaves the machine": no network, no upload, only the file the user asked for.

## 7. Known limitations and host facts

- **No coredumps by default.** `systemd-coredump` is not installed and
  `/proc/sys/kernel/core_pattern` is `|/bin/false` on the dev host; native signal deaths
  (SIGSEGV, systemd's SIGABRT on watchdog timeout) cannot run gorca code. They appear as unclean
  exits in `session.toml`; a bundle records `coredumpctl`/journal evidence only if the host has
  systemd-coredump, else "no crash report". M11 does not depend on coredumps.
- **`kill -9` / OOM** ends in the Orca handover because `RestartPreventExitStatus=SIGKILL` is
  kept (ID-3). Use the toggle or `systemctl --user stop gorca.service` to stop gorca.
- **Exit 75 and `OnFailure=`** (`Q-1`/`V-1`, now verified): the start-limit counter counts exit-75
  restarts too, so at burst 3 an exit 75 without `reset-failed` ends in `start-limit-hit` and
  `OnFailure=` (verified on systemd 257; see §1.2). The leave path must run `systemctl --user
  reset-failed gorca.service` before exiting 75 / restarting; with that reset the fourth start
  runs normally. Crash behaviour is unchanged.
- **Unit `ExecStart` paths** are the 0.1 install paths (`/usr/local/bin/gorca`,
  `/usr/local/bin/gorca-fallback`). `tools/install-dev.sh --system` installs to those paths
  (prefix overridable, see §9); `tools/install-dev.sh` without `--system` rewrites both for a
  build-tree install (`GORCA_BIN`, default `target/release/gorca`; scripts in `~/.local/bin`).
- **`systemd-analyze --user verify`** exits 0 for the units; before the binaries/scripts are
  installed it reports `Command ... is not executable: No such file or directory` for the
  installed paths (expected on a tree without the 0.1 install).
- **`disabled_quirks`** (ADR-0008) is not implemented on `main` and is deferred out of 0.1
  (ADR-0013 §2.11); safe mode is the escape hatch for a crashing extension or profile.

## 8. Verification checklist (never run against the live gorca.service)

```bash
systemd-analyze --user verify contrib/systemd/gorca.service \
    contrib/systemd/gorca-identity.service contrib/systemd/gorca-fallback.service
bash -n tools/gorca-toggle.sh tools/gorca-fallback.sh tools/install-dev.sh

# sd_notify receiver (private-run gorca sets NOTIFY_SOCKET to the printed path):
/usr/bin/python3 -I tools/platform-probes/sdnotify_probe.py listen \
    --ready-file /tmp/gorca-notify.path --timeout 8 --require READY=1 --require WATCHDOG=1

# Transient StateDirectory + ProtectSystem=strict + PrivateUsers=yes sandbox probe (unique unit
# and unique ~/.local/state/gorca-m11probe-<rand> directory, removed afterwards):
/usr/bin/python3 -I tools/platform-probes/sdnotify_probe.py state-dir

# Unit contract (read-only):
systemctl --user show gorca.service -p Type -p Restart -p RestartMode -p WatchdogSec \
    -p StateDirectory -p SuccessExitStatus -p RestartForceExitStatus -p OnFailure
```

Private-session M11 gates (supervisor emulator, fallback stub, H1-H9, SELF, M1, M3):

```bash
tests/harness/run-m11.sh SELF          # emulator, stubs, fallback script (no daemon needed)
tests/harness/run-m11.sh H8            # unit verify + unique transient StateDirectory sandbox probe
tests/harness/run-m11.sh all           # everything; results under /tmp/gorca-m11-results.*
```

Every gate except H8's static verify and unique transient unit probe runs inside
`tools/private-session.sh --no-display` (private session/system/a11y buses, registryd, private
HOME/XDG/TMPDIR, env -i, live-bus leak check). Fault injection targets only harness-started
processes; no live bus, grab, monitor name, live gorca process or live gorca unit is touched.
A gate whose daemon knob has not landed yet reports `SKIP` (exit 77) with the reason.

## 9. Installing the 0.1 alpha

`tools/install-dev.sh --system` installs the plain-binary layout under `/usr/local` (or
`--prefix DIR`): `bin/gorca`, `bin/gorca-toggle`, `bin/gorca-fallback` (+ `gorca-fallback.sh`
alias), `lib/gorca/extensions/`, the `gorca-settings` app with its desktop entry and scalable
icon, `/usr/share/gorca/sounds/default/`, the three user units in `~/.config/systemd/user` with
`ExecStart` rewritten to the prefix, the `gorca-helper@gorca` GNOME Shell extension
(`ShellHelper v4`, unless `--no-extension`), `/etc/udev/rules.d/70-gorca-cpu-dma-latency.rules`
(unless `--no-udev`) and the Super+Alt+G keybinding (unless `--no-keybinding`). It probes the
python3/PyGObject/GTK 4/libadwaita runtime, prints the helper allow-list rule without writing it,
supports `--dry-run` and `--verify`, uses `sudo` only for root-owned destinations, never enables
the units at login, never starts/stops/restarts Orca and never kills a process by name.
`--uninstall` removes the same files and stops only our three units. `--no-systemctl`,
`--no-sudo`, `--unit-dir`, `--udev-dir`, `--sound-dir`, `--icon-dir`, `--extension-dir`,
`--bin`, `--ext-src` exist for testing under a scratch prefix. Step-by-step user guide, Orca
coexistence rules, verification and limitations:
[`docs/user-guide/install.md`](../user-guide/install.md).
