# S-6 acceptance results — attempt-20261219-173204-2513696

Attempt directory: `<repo>/docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-173204-2513696`

## Environment

```text
attempt=attempt-20261219-173204-2513696
date_start=2026-12-19T17:32:04+03:00
repo=<repo>
git_commit=dc8b628d3252b6a5985cde4ca75af544ec0bab76
git_branch=main
git_worktree_dirty_lines=91
snapshot=git archive HEAD + crates/gorca-core/src/chooser/s6.rs + crates/gorca-ext-host/tests/chooser_port.rs + #[cfg(test)] mod s6;
fix_overlay_dir=/tmp/lpe-s6-overlay
fix_overlay_files=11
fix_overlay_sha256=<repo>/docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-173204-2513696/overlay.sha256
runner=tools/private-session.sh --no-display --quiet (S6_REQUIRE_PRIVATE=1)
cargo_profile=test (debug assertions on, opt-level 0, debuginfo off)
cargo_target_dir=/tmp/gorca-te-s6-target.Iy6qaG (dedicated /tmp temporary, removed after run)
cargo_build_jobs=6
rustc=rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo=cargo 1.99.1 (5f94df478 2026-08-27)
host_kernel=7.3.4+deb13-amd64
host_nproc=16
host_mem=Mem:              30          17          10           2           5          13
host_governors=powersave,
loadavg_start=3.44 3.56 4.55 4/2564 2513771
uptime_start= 17:32:04 up 3 days,  3:01,  1 user,  load average: 3.44, 3.56, 4.55
pressure_memory_start=some avg10=0.00 avg60=0.23 avg300=0.52 total=559579116
date_end=2026-12-19T17:33:30+03:00
loadavg_end=8.08 4.81 4.89 5/2571 2522024
uptime_end= 17:33:30 up 3 days,  3:03,  1 user,  load average: 8.08, 4.81, 4.89
pressure_memory_end=some avg10=2.57 avg60=0.83 avg300=0.57 total=560304898
private_session_rc=0
build_rc=1
test_rc=0
result_dir=<repo>/docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-173204-2513696
```

## S6 metrics

| Row | Status | Detail | Log |
|---|---|---|---|
| _none_ | — | no `S6|...` lines captured | — |

S6 row totals: none

## Test functions

| Test | Status | Log | Panic / failure line |
|---|---|---|---|
| _none_ | — | — | no cargo test results captured |

## Suites

| Log | Exit | Result | Passed | Failed | Ignored |
|---|---|---|---|---|---|
| build-daemon | 101 | no test result line | 0 | 0 | 0 |
| build-ext-host-lib | 0 | no test result line | 0 | 0 | 0 |
| build-ext-host-port | 0 | no test result line | 0 | 0 | 0 |
| build | 0 | no test result line | 0 | 0 | 0 |
| runner | ? | no test result line | 0 | 0 | 0 |

Totals across logs: passed=0, failed=0, ignored=0

