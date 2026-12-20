# M15a S-6 chooser/prompt acceptance

Acceptance tests for ADR-0034 (chooser, prompt, lists, find, copy) and plan §S-6. Nothing here
touches the live desktop or buses: the runner executes every cargo command inside
`tools/private-session.sh --no-display --quiet` with `S6_REQUIRE_PRIVATE=1` (the in-crate
`chooser::s6::s6_private_session_isolation_holds_when_required` test asserts the private
`/tmp/gorca-h.*` paths).

## Files

- `crates/gorca-core/src/chooser/s6.rs` — in-crate acceptance module (`#[cfg(test)] mod s6;` in
  `chooser/mod.rs`): K2 open/close/abort and prompt budgets, CH1 provisional/refined 10k filter
  latency and generation cancellation, CH2 prompt echo, CH3 lane stall/idle + safe Focus grab, CH4
  canary exclusion, braille virtual presenter equality, reserved keys, 4 presets × layouts, report
  flags (`chooser_status`/`chooser_timeout`), command list / speech history / notifications
  checklists in en and ru, invalid item/actions, stale/late/aborted pages. Every measured or
  acceptance check prints an `S6|row|status|detail` line.
- `crates/gorca-ext-host/tests/chooser_port.rs` — extension chooser source port
  (`ExtChooserSource` + `ExtChooserPort`) with a fake slow/broken host and a real `Reader`
  (`notifications.list` is the public named-source hook): 250 ms deadline, late reply dropped,
  stale generation, unavailable/crash, over-64-item and over-32-KiB malformed pages, sanitization,
  action mapping/validation.
- `tests/chooser/run_s6.sh` — runner: clean `git archive HEAD` snapshot plus only the two test
  files above and the `mod s6;` line, dedicated `CARGO_TARGET_DIR` under `/tmp` (removed after the
  run), results in a new timestamped directory under
  `docs/reports/2026-12-20-test-engineer-m15a-s6-results/` (never overwritten), host load/governor
  and commit metadata in `meta.txt`. `tests/chooser/run_s6_inside.sh` is the part executed inside
  one private session (build first, then serial test runs; logs one file per step and
  `private-env.txt`).
- `tests/chooser/summarize.py` — builds `matrix.md` from the attempt logs.

## Run

```sh
tests/chooser/run_s6.sh
```

Status: 0 all suites passed, 1 test failures (results preserved), 2 build failed, 3 setup failure.
Knobs: `S6_KEEP=1`, `S6_BUILD_JOBS=N`, `S6_RESULTS_ROOT=DIR`, `S6_SKIP_SUPPORT=1`.

The snapshot isolates S-6 from other agents' uncommitted work. S-4 (native notification source
content and the WIT/runtime extension registry) is not in HEAD; the notifications checklist
exercises the registry absent/present paths and records S-4 content as PENDING.
