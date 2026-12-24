# P-15: GNOME switch takeover and Orca handover assumptions

Date: 2026-12-24. Scope: ADR-0012 §2.7–2.8 (slice 0.9d2). All checks ran inside
`tools/private-session.sh --no-display` (private HOME/XDG, private session/system/a11y buses,
live-bus leak check at teardown); no live session, host user manager, host dconf or autostart
directory was touched. Signals went only to PIDs/process groups started by the harness.

Host: Debian 13, GNOME Shell 48.7, gnome-session 48.0, systemd 257.13,
Orca 48.1-1+deb13u2, dconf 0.40.0. Harness: `tests/harness/takeover/` (`run.sh`,
`p15_probes.py`, `takeover_tests.py`, `import_tests.py`).

## Results per assumption

| Assumption | Result | Evidence |
|---|---|---|
| Orca 48.1 autostart path/Exec/AutostartCondition | **PASS** | `/etc/xdg/autostart/orca-autostart.desktop` exists, mode 0644, root-owned, 2303 bytes. `Exec=orca`; `AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled`; `Type=Application`, `NoDisplay=true`, `X-GNOME-AutoRestart=true`, `OnlyShowIn=GNOME;MATE;Unity;Cinnamon;`; no `TryExec`; 60 keys (English + 58 localized `Name[...]`, name, type, etc.). `contrib/autostart/orca-autostart.desktop` mirrors `Type`, `NoDisplay`, `AutostartCondition`, `X-GNOME-AutoRestart`, `OnlyShowIn` and changes only `Exec` (plus en/ru `Name` and marker). |
| gnome-session live toggle behaviour for the GSettings condition | **PASS** | Private `gnome-session-binary --session=gnome-dummy` with a private `dconf-service` on the private session bus. `screen-reader-enabled false` at start: no app start. `gsettings set ... true`: autostart app START and alive (PID recorded). `gsettings set ... false`: STOP. Session SIGTERM: app stopped. `gnome-session-binary` is 48.0; `--autostart` and standard XDG dirs honoured. |
| XDG autostart mask precedence (portable `Hidden=true`) | **PASS** | Private `gnome-session` scanning `$XDG_CONFIG_HOME/autostart` and `$XDG_CONFIG_DIRS/autostart` (fake system dir, no `/etc/xdg`). With user `orca-autostart.desktop` containing `Hidden=true`, the same-named system entry did not start (`masked_events=[]`). After removing the user mask, the system entry started (`START`, alive, `STOP` on session exit). |
| systemd 257 `systemctl --user start --wait` | **PASS** | Nested private `systemd --user` in the private `XDG_RUNTIME_DIR` (never the host manager). `start --wait` on a 2 s `Type=simple` service returned 0 after **2.051 s**; `is-active` then `inactive` (exit 3). Plain `start` on a long-running unit returned in **0.007 s**, `is-active` `active`, `stop` returned and `is-active` exit 3. `systemctl --help` lists `--wait`. The dispatcher uses the documented 1 s `is-active` poll loop instead of `start --wait` so the TERM/INT/HUP trap stops our units deterministically (verified in state-table tests). |
| `dpkg-divert` add/remove restores Orca byte-identically | **PASS** | Real `dpkg-divert` under a private `--root` (unprivileged, private admin dir), driven by the real `contrib/autostart/preinst` and `postrm` via a wrapper that adds `--root`. `preinst install` moved the original to `.gorca-diverted` (bytes matched); after simulating package-file removal, `postrm remove` restored the original byte-for-byte, removed the diversion and `.gorca-diverted`, and left the private HOME empty. Repeated `postrm purge` and `preinst install` are idempotent. Full chroot was not needed: the root layout and real scripts/dpkg-divert behaviour are exercised; package wiring remains release-engineer's. |
| Orca settings format is GKeyFile (first ADR draft) | **DRIFT, resolved** | Installed Orca 48.1 uses the JSON backend: `/usr/lib/python3/dist-packages/orca/backends/json_backend.py` reads `~/.local/share/orca/user-settings.conf` as JSON with `general`, `profiles`, `pronunciations`, `keybindings`; `getGeneral()` merges `profiles[startingProfile[1]]` over `general`, replacing `voices` wholesale. The importer reads this JSON with a 1 MiB cap and the installed key names (`voices.default.{rate,average-pitch,gain,family.name}`, `enableEchoByCharacter`, `enableEchoByWord`, `enableKeyEcho`, `capitalizationStyle`, `verbalizePunctuationStyle`, `keyboardLayout`); golden fixtures cover profile override, clamps, skips, malformed/missing/oversized/unreadable, read-only Orca file (bytes and mtime asserted). |
| Extension metadata `shell-version` lists 48 and verified 49/current | **UNVERIFIED for 49** | `gnome-shell --version` on this host is 48.7 (Debian 13 package); GNOME Shell 49 is not available to test. `metadata.json` stays `["48"]` rather than claiming an unverified version. Needs an owner/architect decision or a 49 test image. |

## Conclusion

No assumption required the per-user-mask-only fallback: `dpkg-divert` replacement works,
`gnome-session` honours `AutostartCondition` and user masks, and `systemctl --user` behaves as
specified on systemd 257. The only change from the ADR draft is the Orca settings format
(JSON, not GKeyFile); the importer implements the verified JSON schema.

Harness results at the time of this report: P-15 probe sections 6/6 pass (the 49 compatibility
note remains unverified), takeover dispatcher/CLI 25 checks pass (20 switch cycles, 0 double
starts, 0 fallback starts, 0 Orca invocations, 0 orphan processes), import CLI 18 checks pass.

## Follow-ups

- GNOME Shell 49 extension compatibility remains unverified; decide whether to add `49` to
  `shell-version` only after testing on a 49 image.
- The CLI `import-orca` prints the localized summary; speaking it and the onboarding chooser
  hook belong to 0.9d3 (state `imported_from`/`imported_at` is already recorded in
  `onboarding.toml`).
- Packaging (`debian/preinst`, `debian/postrm`, dispatcher install path, unit templating) is
  release-engineer's 0.9d1 wiring; `contrib/autostart/README.md` records the expected copies.
