# M21 parity harness move (bench/parity → tests/parity)

Date: 2026-12-21. No commit; no live session; `bench/` remains gitignored and was not force-added.

`bench/` is gitignored/offloaded, so the M21 R4 parity rig was copied to the tracked path
`tests/parity/` and `bench/parity` replaced by an untracked compatibility symlink
(`bench/parity -> ../tests/parity`). The previous `bench/parity` tree contained only this rig;
no `bench/` file was added to git.

Moved files (all under `tests/parity/`):

- `r4_run.py`, `probe_gtk4.py`, `helper_e2e.py`, `helper_world.sh`, `read_clipboard.py`,
  `m21_ch4_overlay.rs`, `README.md` (new usage/pointer).
- `fixtures/parity_gtk3.py`, `parity_gtk4.py`, `parity_gtk4_secret.py`, `parity_qt5.py`,
  `parity_page.html`, `graph-doc-canary.json`, `graph-desktop-x5.json`.

Internal references fixed: usage/docstrings in `r4_run.py`, `helper_world.sh`, `helper_e2e.py`
and `probe_gtk4.py` now name `tests/parity/...`; `HERE/ROOT` resolution is unchanged because
`tests/parity` is at the same two-level depth as `bench/parity`. `tests/parity/README.md` maps
historical `bench/parity/...` references in older reports to `tests/parity/...`; the S-17 report
`docs/reports/2026-12-21-test-engineer-m21-s17.md` was updated to the new paths. Existing
architect/LPE/rust-engineer reports were left as historical records.

Smoke verification (private sessions only, reaped on exit):

- `/usr/bin/python3 -m py_compile tests/parity/*.py tests/parity/fixtures/*.py` → OK.
- `tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/r4_run.py --help` → RC 0, usage
  printed inside a fresh private Shell session (`results/logs/parity-move-help.log`).
- `tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/probe_gtk4.py /tmp/parity-move-smoke
  <repo>/target/release/gorca` → RC 0: fixture launched/focused via click, 22 AT-SPI nodes
  enumerated from `tests/parity/fixtures`, `RAW_GSO_OK`, app `CLICK` observed
  (`results/logs/parity-move-probe.log`). The probe used the existing working-tree release
  binary `<repo>/target/release/gorca`, not the S-17 HEAD snapshot, so it proves the moved
  harness paths and private-session wiring only, not S-17 acceptance behavior.
- `/tmp/parity-move-*` and `__pycache__` removed; no private session or recorded PID remains.
