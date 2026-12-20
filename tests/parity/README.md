# M21 parity harness (R4 / helper / CH4 evidence)

This directory is the tracked home of the M21 review/object-navigation parity rig. It was moved
from the gitignored `bench/parity/` on 2026-12-21 so the harness survives `bench/` being
offloaded; historical reports that say `bench/parity/...` refer to the files here. An untracked
compatibility symlink may exist at `bench/parity -> ../tests/parity`.

Files:

- `r4_run.py` — NVDA-desktop R4 matrix runner for `gtk3`, `gtk4`, `qt5`, `shell`, `vte`,
  `firefox`, `chromium` (private headless Shell session, SSIP speech capture, Mutter virtual
  keyboard). Writes `<out>/r4.json`, `r4.md`, `run.log`, app/daemon logs.
- `probe_gtk4.py` — focused GTK4 probe (focus/click, modes, Text source, raw AT-SPI checks).
- `helper_world.sh`, `helper_e2e.py`, `read_clipboard.py` — private headless Shell with the real
  `gorca-helper@gorca` v4 extension (allow-listed daemon copy, clipboard read, pointer routing,
  CH4 secret fixture sweep).
- `fixtures/` — GTK3/GTK4/GTK4-secret/Qt5 app fixtures, `parity_page.html`, graph-export fixtures
  (`graph-doc-canary.json`, `graph-desktop-x5.json`).
- `m21_ch4_overlay.rs` — Rust overlay appended to a snapshot's
  `crates/gorca-core/src/review/tests.rs` for the CH4 canary sweep and G4 timing (restore the
  base file from `git show HEAD:...` before appending).

Usage (private session only; never the live desktop):

```
tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/r4_run.py --help
tests/shell/run_shell.sh -- /usr/bin/python3 tests/parity/r4_run.py \
    --out OUTDIR --gorca /path/to/target/release/gorca --target gtk4
bash tests/parity/helper_world.sh WORKDIR /path/to/gorca -- \
    /usr/bin/python3 tests/parity/helper_e2e.py OUTDIR WORKDIR
```

The runner builds its own private session and refuses to run outside one. See
`docs/reports/2026-12-21-test-engineer-m21-s17-final.md` and
`docs/reports/2026-12-21-test-engineer-m21-s17-final-results/` for the final acceptance matrix and
preserved results (and `docs/reports/2026-12-21-test-engineer-m21-s17.md` for the pre-fix
baseline). The `review.above`/`below` rows use the shipped NVDA desktop preset binding
(`gorca+alt+kp_left`/`gorca+alt+kp_right`); `r4_run.py` writes only `preset` and `layout` and
appends `[browse] say_all_on_load = false` for the `chromium` target only, so the initial
Document cursor row is deterministic there; Firefox and all other targets keep the shipped
default (R9-S3). Post-fix reruns are in `docs/reports/2026-12-21-rust-engineer-m21-s17-results/`
and `docs/reports/2026-12-21-lpe-m21-s17-results/`.

Test-key hygiene: fixture tests run in throwaway private state directories; any `graph-key`
files preserved under `docs/reports/` results are random 128-bit test keys kept as evidence only,
never daemon or user keys. The final S-17 run kept its key in `/tmp` and did not commit it.
