# M15 S-10 acceptance results

Attempt: `<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-results/attempt-20261219-202858-2864112`

## Environment

```text
attempt=attempt-20261219-202858-2864112
date_start=2026-12-19T20:28:58+03:00
repo=<repo>
git_commit=5f8ceb2381464f15fc4f1c29bf30b5ecb2f0a35f
git_branch=main
snapshot=git archive HEAD + tests/chooser/s10_find_ch4.rs appended to browse/tests.rs + crates/gorca-bench/src/e2e/m8_steps.rs (S-10 EL.find update)
cargo_target_dir=/tmp/gorca-te-s10-target.AnpGlO (dedicated /tmp temporary, removed after run)
cargo_build_jobs=6
rustc=rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo=cargo 1.99.1 (5f94df478 2026-08-27)
firefox=Mozilla Firefox 153.8.0esr
chromium=Chromium 156.0.8078.108 built on Debian GNU/Linux 13 (trixie)
host_kernel=7.3.4+deb13-amd64
host_nproc=16
host_governors=powersave,
loadavg_start=1.86 2.57 3.56 2/2554 2864181
pressure_memory_start=some avg10=0.00 avg60=0.00 avg300=0.03 total=620884338
date_end=2026-12-19T20:34:26+03:00
loadavg_end=4.23 4.58 4.26 2/2570 2882005
pressure_memory_end=some avg10=0.00 avg60=0.01 avg300=0.14 total=622199929
status_build=1
status_browser=1
status_tests=0
status_session=0
result_dir=<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-results/attempt-20261219-202858-2864112
```

## Status

```text
browser_firefox_rc=1
browser_chromium_rc=1
private_session_rc=0
canary_log_files_with_hits=0
```

## e2e M8-EL: firefox

Source: `e2e-firefox/20261219T173318Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| EL.open | P0 | XFAIL | - | gorca+F7: the elements list opens | elements list | (silent) browse.elements_list is Planned(M7): not implemented on main |
| EL.find | P1 | PASS | 0.7 | gorca+Ctrl+F: find in page | find |  |
| EL.find.l | P1 | FAIL | - | the find prompt takes typed characters (echo) | l | (silent)  |
| EL.find.a | P1 | FAIL | - | the find prompt takes typed characters (echo) | a | (silent)  |
| EL.find.g | P1 | FAIL | - | the find prompt takes typed characters (echo) | g | (silent)  |
| EL.find.go | P1 | FAIL | - | Enter: the matching line is spoken with its count | The biggest complaint is lag + match 1 of 1 | (silent)  |
| EL.h | P1 | FAIL | - | H still works after the dialogs | heading | (silent)  |

## e2e M8-EL: chromium

Source: `e2e-chromium/20261219T173355Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| EL.open | P0 | XFAIL | - | gorca+F7: the elements list opens | elements list | (silent) browse.elements_list is Planned(M7): not implemented on main |
| EL.find | P1 | PASS | 0.6 | gorca+Ctrl+F: find in page | find |  |
| EL.find.l | P1 | FAIL | - | the find prompt takes typed characters (echo) | l | (silent)  |
| EL.find.a | P1 | FAIL | - | the find prompt takes typed characters (echo) | a | (silent)  |
| EL.find.g | P1 | FAIL | - | the find prompt takes typed characters (echo) | g | (silent)  |
| EL.find.go | P1 | FAIL | - | Enter: the matching line is spoken with its count | The biggest complaint is lag + match 1 of 1 | (silent)  |
| EL.h | P1 | FAIL | - | H still works after the dialogs | heading | (silent)  |

