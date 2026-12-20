# R10 re-verification on commit 980d3d15

Date: 2026-12-21. Agent: test-engineer. Scope: targeted private-session re-check after the R10
fixes (R10-M1 Gecko widths, R10-S2 wire clamp, R10-S3 zero-width blanks, R10-S4 test) in
`980d3d15` (`fix: align Gecko line widths, wire offset bounds and zero-width blanks`). No commit,
no live session/bus/display/helper touched; every runtime check ran inside
`tools/private-session.sh` (`tests/shell/run_shell.sh`, `tests/parity/helper_world.sh`). No
results were overwritten. All artifacts are preserved under
`docs/reports/2026-12-21-test-engineer-r10-recheck-results/`.

## Build (clean snapshot of 980d3d15)

- Source: `git archive 980d3d15 | tar -x -C /tmp/gorca-r10rc-src` (91 MB, no working-tree files).
- Target: dedicated `/tmp/gorca-r10rc-target`, `CARGO_PROFILE_*_DEBUG=0`, `CARGO_INCREMENTAL=0`,
  `CARGO_BUILD_JOBS=8`; host governor `powersave`, load ~1.8-3.8, RAM available 11-15 GB.
- `cargo build --release -p gorca-daemon --bin gorca`: 3m11s, 45,519,024 B binary
  (`logs/build-release.log`).
- `cargo run -p xtask -- build-ext`: 23s, installed `ext-gnome-shell` and `ext-vte`
  `gorca:ext@0.5.0` under `<target>/release/extensions/` and `<target>/debug/extensions/`
  (`logs/build-ext.log`). GTK4/Firefox/Chromium daemon logs have zero extension warnings.

## Results

| Check | Result | Evidence / numbers |
|---|---|---|
| GTK4 R4 full matrix | **64/64 PASS**, 0 failed | `r4/gtk4/{r4.json,r4.md,run.log,daemon.log}`; load 2.09, `powersave`; first-speech p50 43 ms, p95 85 ms, max 86 ms (wall capture, not gorca-side). `gorca.toml` has shipped defaults (no `[browse]`). |
| Firefox R4 44-row | **44/44 PASS**, 0 failed | `r4/firefox/*`; load 2.10; p50 43 ms, p95 85 ms, max 85 ms; `gorca.toml` has no `[browse]` override (default auto-read). |
| Chromium R4 44-row | **44/44 PASS**, 0 failed | `r4/chromium/*`; load 1.89; p50 43 ms, p95 85 ms, max 86 ms; Chromium-only `[browse] say_all_on_load = false` present. |
| Helper world (real helper v4 + clipboard + pointer) | **17/17 PASS**, 0 failed | `helper-e2e/{helper_e2e.json,run.log,daemon.log}`; load 1.80; `mouse.left_click` wall 4.62 ms (budget 50 ms); `review.activate` 294.98 ms (includes the harness's ~160 ms Insert-held chord + 5 D-Bus calls, unchanged); clipboard readback 39 B `Name entry edit alpha bravo\nalpha bravo`; text-object copy 7 B `alpha b`; secret fixture clipboard 40 B, canary absent; log/speech scan hits `[]`. As before, the copied `rs-a` binary has no adjacent extensions and logs the installed `/usr/local/lib/gorca/extensions` `@0.4.0` refusal; the helper path is unaffected. |
| R10 unit regressions in **release** (`gorca-core --lib`) | **14 passed, 0 failed** (1641 filtered) | `logs/r10-core-release.log`: includes `review::text::tests::r10_m1_gecko_phantom_expanded_lines_measure_width_in_characters`, `review::text::tests::r10_s3_forward_zero_width_blank_with_known_total_and_leading_blank_prefetch`, `review::tests::r10_s3_text_say_all_crosses_an_interior_gtk4_blank_line`. |
| R10-S2 unit regressions in **release** (`gorca-connector-atspi --lib`) | **2 passed, 0 failed** (227 filtered) | `logs/r10-connector-release.log`: `text::tests::wire_numbers_are_clamped_not_wrapped`, `fetch::review_tests::set_caret_clamps_pathological_offsets_to_the_text_length`; finished in 1.57 s. |
| Real Gecko astral-line probe (live Firefox + raw AT-SPI) | **5/5 checks PASS** | `gecko/{gecko_astral.json,run.log,gecko_astral_probe.py}`; see below. |

### R10-M1 live Gecko evidence

Probe page: `<h1>Astral Probe</h1><p>start alpha</p><p>a😀b</p><p>tail omega</p>`, real
`firefox-esr` in the private headless Shell world, raw AT-SPI `Text.GetStringAtOffset(offset, LINE)`
via `AT_SPI_BUS_ADDRESS` plus gorca Document review.

- Real Gecko returns the phantom-expanded paragraph string exactly as ADR-0008 §8 / R10-M1
  describe: pyatspi `getText` on the paragraph is `'a😀﻿b'` (4 characters); every
  `GetStringAtOffset(off, 3)` for `off` 0..4 returns `('a😀﻿b', 0, 4)` and off 5..6 returns
  `('', 0, 0)`. Other paragraphs: `('start alpha', 0, 11)` for 0..11, `('tail omega', 0, 10)`
  for 0..10. So Gecko's `LINE` range is **terminator-free** (the GTK4-style convention, width 4,
  offsets 0..4), and the non-astral lines agree; the GTK3 terminator-inclusive branch in
  `r10_m1_gecko_phantom_expanded_lines_measure_width_in_characters` (`text.rs:1785`) remains a
  synthetic-only path (live Firefox paragraphs never include a terminator in the LINE range).
- Gorca over that page (built `980d3d15`): Document `next_line` 1..4 spoke
  `heading level 1 Astral Probe`, `start alpha`, `a😀b`, `tail omega`; say-all from top spoke the
  same 4 chunks; no stall, no error words, no `U+FEFF` in speech. `display_width` for
  `TextUnit::Utf16Bom` is `text.chars().count()` at
  `crates/gorca-core/src/review/text.rs:1196`, matching the observed 4-character wire width.
- `next_line_offset`/zone ranges were exercised indirectly (no repeat/skip across the astral
  line); the unit test verifies `0..4` source range and terminator stepping.

### R10-S2 / R10-S3 status

- **R10-S2**: `WIRE_LIMIT = i32::MAX - 1`, `WIRE_MAX = i32::MAX - 2`, `wire_offset`,
  `safe_wire_offset`, `wire_offset_checked` in `crates/gorca-connector-atspi/src/text/mod.rs:50-93`,
  with `SetCaret`/`locate::target_rect`/`GetAttributeRun` using the checked helper. Release
  regressions `wire_numbers_are_clamped_not_wrapped` and
  `set_caret_clamps_pathological_offsets_to_the_text_length` PASS (see table).
- **R10-S3**: forward interior blank acceptance uses the known total that survives
  `reset_window` (`text.rs:519,664`), leading blank prefetch accepts offset 0, and the say-all
  pump crosses cached interior blanks; all three release tests PASS. Live GTK4 interior blank
  rows were **not** probed: `tests/parity/fixtures/parity_gtk4.py` notes text is
  `"alpha bravo\ncharlie delta\necho foxtrot\n"` with no blank line. The zero-width live reply
  convention stays verified only by the fake-app/unit paths.
- **R10-S4**: not re-run in this targeted pass (no runtime check requested); its release unit
  test `pointer_surfaces_merges_a_listed_window_beyond_the_live_scan_cap` was covered by the
  rust-engineer's dev run, not this pass.

## Bugs

No new product bug found in the R10 fixes on the accepted paths (GTK4, Firefox, Chromium, helper
world, real Gecko astral offsets). No regression test failed.

## Remaining gaps (unchanged from the S-17 baseline, not re-run here)

- **Shell** was 20/22: `R4-00 shell: hide overview` (harness eval step speaks nothing) and
  `R4-30 shell: caret_where` -> `no location`.
- **VTE** was 18/21: `R4-19 vte: cur_line` (initial cursor at prompt), `R4-30 vte: caret_where`
  and `R4-38 vte: copy_mark` -> `no location` at the empty prompt.
- **Qt5** blocked: `libQt5Gui5t64 5.15.15+dfsg-6+deb13u1` links no atspi/dbus and ships no Qt
  accessibility bridge; window maps, daemon reports `no focus` throughout (V-Q1 unmeasured).
- **Electron** absent on the host; only Chromium covers the engine family.
- Open R10 items: live GTK4 interior blank row (R10-S3) unprobed; R10-S4 runtime test not
  rerun here; R10-S1 docs sync was already in the working tree and is not part of this pass
  (this report is not added to `docs/reports/README.md`, left to the docs owner).

## Preservation and cleanup

Results: `docs/reports/2026-12-21-test-engineer-r10-recheck-results/` (~200 KB: R4
gtk4/firefox/chromium JSON/MD/logs, helper world JSON/logs, gecko probe JSON/log/script, release
test logs, build logs). Temporary `/tmp/gorca-r10rc-src`, `/tmp/gorca-r10rc-target`,
`/tmp/gorca-r10rc-logs`, `/tmp/gorca-r10rc-helper-work` and private session dirs were removed
after the runs; no private process or recorded PID remains.
