# M11 reviewer must-fix follow-up (S-7 harness and diagnostics)

Date: 2026-12-19. Author: linux-platform-engineer. Scope: the five must-fix items in
`docs/reports/2026-12-19-reviewer-m11.md` (MF-1..MF-5). No commit was made. No live session,
live bus, live unit or live gorca process was touched: all runtime checks ran inside
`tools/private-session.sh --no-display` (except H8's unique transient StateDirectory probe).
Preserved results: `docs/reports/2026-12-19-lpe-m11-review-results/` (including the
exploratory M2 debug runs `m2dbg`, `m2dbg2`, `m2dbg3`, which are kept as failing measurements).

## Result summary

| Item | Status | Evidence |
|---|---|---|
| MF-1 presentation.log in default bundle | fixed | no CLI/command opt-in; H7/M3 bundles lack `presentation.log`, manifest `presentation = false` |
| MF-2 bundle file/dir/entry modes | fixed | 0600 entries/file, 0700 newly created dirs; H7/M3 + unit test |
| MF-3 redactor slash / Bearer / quoted JSON keys | fixed | unit tests + H7/M3 journal/crash scan, 0 leaks |
| MF-4 safe-mode leave outside safe mode | fixed | core + daemon guards; H6 normal chord is a no-op, CLI off no restart/systemctl |
| MF-5 missing gates M2, H3 trap, H7 daemon, H4 backup | fixed/honest | H7 daemon scenario real and PASS; H4 backup test run; H3 and M2 report SKIP (not PASS) |

Final M11 harness run (`tests/harness/run-m11.sh all`): 12 gate entries, **10 PASS, 2 SKIP,
0 FAIL** (exit 77 because H3 and M2 are honestly pending; H8 runs host-side and passed).
`run.log` and per-gate `.json`/`.log` are in the results directory.

## MF-1 — never bundle presentation text by default

- `crates/gorca-diag/src/lib.rs`: removed `DiagCli::with_presentation_log` and the
  `--with-presentation-log` parser branch; the flag is now rejected as an unknown option.
- `crates/gorca-daemon/src/diag.rs:74,107`: both `gorca diag` and the in-daemon command pass
  `presentation: None`. `BundleInput::presentation` remains a library-only opt-in API (secret
  samples still become `<secret>`).
- `crates/gorca-daemon/src/lib.rs`: removed `PresentationRingSink`, the presentation ring and
  its wiring into `Core`/diagnostics saves; `save_bundle` no longer takes a presentation
  snapshot.
- `crates/gorca-daemon/src/cli.rs` help, `crates/gorca-diag/src/bundle.rs` docs,
  `docs/platform/supervision.md`, `docs/user-guide/install.md` updated; tests assert the CLI
  rejects the flag (`crates/gorca-daemon/src/cli.rs:1274`, `crates/gorca-diag/src/lib.rs:269`).
- Deviation to record: ADR-0013 §2.10 / H7 still name `--with-presentation-log`. The reviewer
  allowed removing a non-working CLI flag and stopping the `presentation = true` claim; an
  ADR/plan wording update is still needed.

## MF-2 — private bundle modes and safe creation

- `crates/gorca-diag/src/bundle.rs:261`: `create_private_dir_all` creates each missing parent
  with mode 0700, leaves existing directories untouched and rejects non-directory/symlink
  components.
- `crates/gorca-diag/src/bundle.rs:292,325`: temp file uses `create_new` + mode 0600 +
  `O_NOFOLLOW` (`0o400_000`) with a collision-resistant name, final `set_permissions(0600)`,
  atomic rename and parent-directory `sync_all`; tar entry headers are 0600.
- Unit test `bundle_file_directory_and_entries_are_private` (`crates/gorca-diag/tests/bundle.rs`)
  asserts 0700/0600/0600; H7 and M3 assert the same on real CLI and daemon bundles under umask
  022.

## MF-3 — redactor credential shapes

- `crates/gorca-diag/src/redact.rs:301`: accepts quoted JSON keys (`"password":`), matches the
  separator after an optional closing quote, and for unquoted values consumes the whole token
  to whitespace/line end (including `/ ? & # = +`), keeping `Bearer`/`Basic` second-token
  handling. Over-redaction is intentionally preferred.
- New test `credential_shapes_with_slashes_and_quoted_json_keys_are_redacted` covers base64-ish
  slash values, URL query values, `Authorization: Bearer eyJ/PAYLOAD` and quoted JSON keys.
- H7/M3 feed those shapes through a fake `journalctl` (so the host journal is not read) and a
  crash report; the bundle scan finds 0 secret hits and the journal shows `<secret>`.

## MF-4 — safe-mode leave only in safe mode

- `crates/gorca-core/src/commands/handlers.rs:1087`: `safe_mode_active()` checks the retained
  `StartupNotice::SafeMode`; `flush_startup_notices` clones rather than taking the notices so
  the marker survives while `startup_notices_done` prevents duplicate announcements.
  `CoreCmd::SessionSafeModeOff` (line 307) announces and emits `LeaveSafeMode` only when active.
- `crates/gorca-daemon/src/lib.rs:515`: `serve_daemon_requests` receives the startup
  `safe_mode` flag and ignores `LeaveSafeMode` when it is false (logs and continues; no flag
  clearing, no failures clearing, no exit 75, no systemctl).
- `crates/gorca-daemon/src/lib.rs:412`: `safe_mode_cmd` wrapper makes the CLI restart
  conditional on a persisted safe-mode flag actually being cleared; `main.rs` failures remain
  unmasked (Option A behavior preserved).
- Core unit tests (`crates/gorca-core/src/commands/tests.rs`) split no-op vs active cases; the
  generic "every command does something" test lists `SessionSafeModeOff` as intentionally quiet
  outside safe mode.
- H6 now verifies: CLI `safe-mode off` outside safe mode runs no `systemctl` command and stays
  off; the normal-mode `gorca+ctrl+shift+d` chord leaves the daemon running, speaks nothing,
  writes no systemctl call and keeps `safe_mode = false`; `--safe-mode`/`GORCA_SAFE_MODE=1`
  chord still clears and exits 75 with `reset-failed`; reset/restart failures still return
  non-zero and are not masked.

## MF-5 — real scenarios and honest gate statuses

- **H7 (PASS):** `gate_h7` now runs both the CLI default bundle and a real daemon scenario:
  FakeApp text scenario with a secret window title, scripted focus and password entry
  (`LIVE-PASSWORD-SECRET-9`), `gorca+Down` say-all (first speech `Line 0000 text`), a panic
  report containing slash/Bearer/JSON secrets, then `gorca+ctrl+d`; it asserts 9 entries,
  positive config/versions/state/crash/extensions/journal entries, no `presentation.log`,
  `manifest presentation = false`, 0600/0700/0600 modes, 0 secret/document/title hits, redacted
  journal and HOME, and that `journalctl` was invoked by default.
- **H4 (PASS):** added daemon-level `first_save_keeps_bak_v1_and_writes_schema_2`
  (`crates/gorca-daemon/src/config_task.rs:1987`), which exercises `ConfigRequest::Save` on a
  schema-1 file and asserts `.bak-v1` keeps the original, the new file has `schema = 2`, and
  comment/rate/pitch survive. H4 runs that test with `CARGO_TARGET_DIR` and no longer claims
  pending backup coverage.
- **H3 (SKIP, not PASS):** the five lane stalls are green (reader 0.587 s, input 0.587 s,
  speech 0.609 s, drain 0.850 s, ext 0.606 s; all ≤ 1.0 s ADR budget, restart speech ≤ 1.74 s).
  `GORCA_TEST_PLUGIN_TRAP` is still parsed and unused (`crates/gorca-daemon/src/cli.rs:500`),
  and there is no in-process plugin `Degraded` trap path; H3 now reports SKIP with the lane data
  retained as informational, never PASS. Implementing that path is outside this slice (needs
  plugin-host/daemon work).
- **M2 (SKIP, not PASS):** `gate_m2` and `run-m11.sh M2` exist and run a same-tree A/B on the
  debug binary using the new test knob `GORCA_TEST_NO_LIVENESS=1` (parsed in `cli.rs:505`,
  applied in `lib.rs:949` to skip spawning the liveness round task/backstop). It measures
  K2-like chord→SPEAK (`gorca+f12`), L1h-like focus→SPEAK, and a FakeApp storm (~150k events in
  3 s), then checks lost=0, false_aborts=0, post-storm responsiveness and storm exercise. The
  final run: dK2=+0.398 ms, dL1h=−0.038 ms, 0 lost, 0 false aborts, 149,933 events; because
  the 0.1 ms Δ threshold is below this shared host's end-to-end scheduling noise (debug binary;
  exploratory rounds showed ±0.4–3 ms spread), M2 reports SKIP with the data instead of PASS.
  An authoritative release-binary, quiet-host K2/L1h A/B is still needed for a PASS.
- `tests/harness/run-m11.sh` passes the M2 tuning variables into the private session and lists
  M2 in its usage/selection sets.

## Gates run

- `cargo fmt --all -- --check`: PASS.
- `cargo clippy --workspace --all-targets -- -D warnings` (in `/dev/shm/gorca-lpe-target`):
  PASS.
- `cargo test -p gorca-diag`: 27 unit + 7 bundle tests PASS.
- `cargo test -p gorca-daemon --lib` (with `ulimit -r 0` for the host RT limit): 104 PASS.
- `cargo test -p gorca-core --lib`: 1219 PASS, 6 ignored; the first run also had a
  load-sensitive fuse timing flake that passed standalone and on rerun.
- `cargo test -p gorca-daemon --test signals`: 3 PASS.
- `cargo run -p xtask -- deps`, `strings`, `legacy`: PASS (no new allowlist entry needed for
  this follow-up; the Option A allowlist entry remains).
- Full `cargo test -p gorca-daemon` (including `b1_ic` integration) was attempted once and
  aborted in its nested `b1-fakeapp` cargo build after >60 s under shared-host contention;
  targeted unit/signals tests and H7 exercise the changed paths. Not counted as a pass.
- `tests/harness/run-m11.sh all` inside `tools/private-session.sh --no-display`: SELF, H1, H2,
  H4, H6, H7, H8, H9, M1, M3 PASS; H3 SKIP; M2 SKIP; exit 77. See
  `docs/reports/2026-12-19-lpe-m11-review-results/`.

## Concurrency / remaining risks

- `crates/gorca-daemon/src/config_task.rs` was being edited concurrently by rust-engineer
  (profiles/extension manifests). The H4 test was added there at line 1987 and its fixture
  updated to include `schema = 1` (absent `schema` means current per SV-1). Their compile
  errors at lines ~2092/2128 were fixed in the file before the final run; final daemon tests
  and H4 pass. Re-check the test survives any later rebase/merge.
- Files touched beyond the reviewer's literal list for test/knob plumbing:
  `crates/gorca-daemon/src/cli.rs` (help line, M2 env parsing), `crates/gorca-core/src/commands/tests.rs`
  (quiet-command expectation), `crates/gorca-daemon/src/config_task.rs` (H4 test), docs.
- H3 plugin-trap degradation and a release/quiet-host M2 remain open; both are now reported as
  SKIP and block declaring M11 fully green.
- The CLI presentation opt-in was removed rather than made real; ADR-0013/plan wording still
  mentions it and should be updated by the architect/tech-writer.

## Follow-up — real H3 plugin trap, release M2, wording, full harness (2026-12-19)

This section supersedes the H3/M2/wording caveats above. No commit, no live session, live
bus/unit/gorca process untouched. Runtime checks ran inside `tools/private-session.sh`.

### H3 plugin trap (PASS)

- `GORCA_TEST_PLUGIN_TRAP=1` is now wired through `Options::test_plugin_trap`
  (`crates/gorca-daemon/src/cli.rs`) to `wire_ext` (`crates/gorca-daemon/src/wire.rs:355`) and
  `ExtHostBuilder::test_trap` (`crates/gorca-ext-host/src/host.rs`). On each attach,
  `InstShared::arm_test_trap(3)` (`crates/gorca-ext-host/src/instance.rs`) arms three bounded
  traps; `WasmInstance::call`/`call_term` (`crates/gorca-ext-host/src/wasm.rs`) return
  `Fault::Trap("GORCA_TEST_PLUGIN_TRAP")` at the instance-call boundary before guest execution.
  The normal slot fault policy resets/rebuilds and disables after 3 faults, staying in-process.
- The extension host exposes `ExtHost::stats_handle()`; the daemon reads the live snapshot into
  counters/diagnostics `[extra]`: `extension_attached`, `extension_hook_calls`,
  `extension_faults`, `extension_resets`, `extension_disabled`, `extension_rebuilds`,
  `extension_busy_skips`, `extension_degraded`. In-daemon `gorca+ctrl+d` bundles carry them in
  `state/counters.toml`; the status-line snapshot also includes `ext=`.
- `crates/gorca-ext-host/tests/ext.rs` adds
  `the_test_trap_knob_traps_three_wasm_calls_and_disables_in_process` (passed): 3 faults,
  3 resets, 1 disabled, 3 hook calls, `stats_handle` snapshot, one non-interrupting
  `Extension ext test disabled for gnome-terminal` notice, no further fault after disable.
- `tests/harness/m11_gates.py` H3 now runs the five lane stall checks plus a real plugin
  scenario (FakeApp named `gnome-terminal`, real `--ext-dir`, `ext-vte` WASM). Full-harness
  result: fault detected in 0.021 s (≤1 s), disable notice at 0.163 s (≤2 s), process stayed
  in-process, no crash/stall report, diagnostics bundle written; counters extra:
  attached 1, hook_calls 3, faults 3, resets 3, disabled 1, rebuilds 2, busy_skips 0,
  degraded true. H3 is PASS, no longer SKIP; the other lanes abort in 0.567–0.828 s and speak
  after restart in 0.221–0.340 s.
- `xtask/strings.allow` updated for the new status/counter/`trap` literals; `xtask strings`
  passes (416 literals, 159 allowed).

### M2 authoritative release measurement (honest result: load-sensitive threshold)

`gate_m2` remains interleaved base (no liveness `GORCA_TEST_NO_LIVENESS=1`) vs probe, 3 rounds,
labels binary profile, CPUs, governor, start/end load; threshold is unchanged at Δp99 ≤ 0.1 ms.
Two release-binary measurements are preserved:

1. Targeted high-load run (`GORCA_M11_M2_SAMPLES=120 GORCA_M11_M2_ROUNDS=3
   GORCA_M11_M2_STORM_SECS=3`; release binary, 16 CPUs, powersave, load 1m 9.29→4.51):
   K2 base p99 1.273/1.258/1.406 ms, probe 1.348/1.399/1.399 ms; L1h base 1.721/1.912/2.004
   ms, probe 1.943/1.794/1.916 ms. `dK2=+0.126 ms` (above 0.1 ms), `dL1h=+0.004 ms`;
   0 lost, 0 false aborts, post-storm responsive, 149,761–150,014 storm events per arm.
   Gate returned **SKIP** (exit 77) with the residual; not forced PASS. Preserved in
   `docs/reports/2026-12-19-lpe-m11-m2-release-load9/`.
2. Full-harness default run (60 samples, 3 rounds, 3 s storm; same release binary, load
   3.55→4.99): K2 base p99 1.856/1.419/1.295 ms, probe 1.456/1.289/1.473 ms; L1h base
   1.952/1.902/2.021 ms, probe 1.987/1.930/1.884 ms. `dK2=+0.037 ms`, `dL1h=−0.022 ms`;
   0 lost, 0 false aborts, 149,854–150,009 storm events per arm -> **PASS**. Preserved in the
   final results directory.

Interpretation: the 0.1 ms K2 threshold is at the host scheduling-noise floor; the high-load
run exceeded it by 26 µs while the lower-load run passed. Both runs show zero false aborts and
zero lost events across K2/L1h/storm. Keep both numbers; if M2 is required to pass at high
load, more samples or host isolation are needed, not a weaker threshold.

### ADR/plan wording

- `docs/adr/0013-supervision-and-diagnostics.md` no longer mentions `--with-presentation-log`;
  bundle description now states CLI/daemon never include presentation.log, library-only
  `BundleInput::presentation` opt-in, 0600/0700 modes, journal default, extension counters,
  and H3/H7 real scenarios.
- `docs/plan/phase-3.md` diagnostics bullet updated accordingly; `docs/platform/supervision.md`
  documents the `[extra]` extension counters and `GORCA_TEST_PLUGIN_TRAP=1`.
- Only tests asserting the rejected flag still contain the string
  (`crates/gorca-daemon/src/cli.rs:1353`, `crates/gorca-diag/src/lib.rs:269`).

### Full M11 harness — final result

Command (inside `tools/private-session.sh --no-display` via `tests/harness/run-m11.sh all`):
release binary `/dev/shm/gorca-lpe-target/release/gorca`, `TMPDIR=/dev/shm`,
`CARGO_TARGET_DIR=/dev/shm/gorca-lpe-target`, `CARGO_BUILD_JOBS=6`, fresh output dir.

**11 PASS, 0 FAIL, 0 SKIP** (SELF, H1, H2, H3, H4, H6, H7, H8, H9, M1, M2, M3; exit 0).
H3 PASS with plugin trap; M2 PASS at load 3.55→4.99 (see load caveat above); H7 PASS both CLI
and daemon bundles; H4 backup test and H8 state-directory probe pass. Results:
`docs/reports/2026-12-19-lpe-m11-review-results-final/` (per-gate `.json`/`.log` and `run.log`).
H3 debug-binary exploratory result: `docs/reports/2026-12-19-lpe-m11-h3-plugin-debug/`; M2
debug-label result: `docs/reports/2026-12-19-lpe-m11-m2-debug-label/`.

### Gates / concurrency / risks (follow-up)

- `cargo test -p gorca-ext-host` passed including the new trap test.
- `cargo fmt -p gorca-ext-host -p gorca-daemon -p gorca-diag -- --check` passed;
  `cargo fmt --all -- --check` is currently red in rust-engineer's in-progress
  `crates/gorca-config/src/input_profile.rs` (not edited here).
- Full release build succeeded after rust-engineer's transient mid-edit compile failures
  resolved. Their concurrent ADR-0032 IP-3 work touches `gorca-config`, `gorca-core` input
  policy/catalogs and `gorca-daemon/src/input_file.rs`; those files were not edited.
  Transient workspace compile failures during the session were not caused by this slice.
- `H4`/`H7` cargo-test sub-runs passed in the final full harness, so the concurrent tree was
  buildable at run time.
- Remaining risk: M2 K2 Δ is host-noise sensitive at the 0.1 ms level (0.126 ms at load ~9,
  0.037 ms at load ~3.6); all runs had 0 lost and 0 false aborts. Re-run M2 in the final
  integrated tree/quiet conditions if a margin is required. No live-session changes were made.
