# M15 S-10 acceptance results

Attempt: `<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results/attempt-20261219-214627-3352043`

## Environment

```text
attempt=attempt-20261219-214627-3352043
date_start=2026-12-19T21:46:27+03:00
repo=<repo>
git_commit=d013332be69e152f4fc68cfe9a6ac3f739b3e716
git_branch=main
snapshot=git archive HEAD + e2e web.rs/apps.rs typing fix + m8_steps.rs (EL open/move/activate/typed find) + s10_find_ch4.rs + s10_m15_gates.rs appended to browse/tests.rs + test s10_shell_rig.rs
cargo_target_dir=/tmp/gorca-te-s10-target.94yX0V (dedicated /tmp temporary, removed after run)
cargo_build_jobs=6
rustc=rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo=cargo 1.99.1 (5f94df478 2026-08-27)
firefox=Mozilla Firefox 153.8.0esr
chromium=Chromium 156.0.8078.108 built on Debian GNU/Linux 13 (trixie)
host_kernel=7.3.4+deb13-amd64
host_nproc=16
host_governors=powersave,
loadavg_start=5.65 7.33 6.07 3/2548 3352115
pressure_memory_start=some avg10=0.00 avg60=0.08 avg300=0.40 total=651065848
date_end=2026-12-19T21:57:06+03:00
loadavg_end=2.78 4.29 5.32 2/2557 3378849
pressure_memory_end=some avg10=0.00 avg60=0.00 avg300=0.20 total=655281230
status_build=0
status_browser=1
status_tests=1
status_session=0
status_private_shell=0
result_dir=<repo>/docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results/attempt-20261219-214627-3352043
```

## Status

```text
browser_firefox_rc=1
browser_chromium_rc=1
browser_firefox_rd_rc=0
browser_chromium_rd_rc=0
private_shell_rc=0
private_session_rc=0
canary_log_files_with_hits=0
canary_in_shell_journal=0
```

## Metric rows

| Suite | Row | Status | Detail | Log |
|---|---|---|---|---|
| S10 | CH5_HELPER | PASS | 10k_get trials=40 p50_us=1491 p99_us=2755 max_us=2755 \| 4mib_get trials=20 p50_us=58677 p99_us=67883 max_us=67883 \| over_4mib=clean_TooLarge clipboard_intact | private-shell-metrics.log |
| S10 | SM3_SINK | PASS | trials=200 equal=200/200 exact_roundtrip | private-shell-metrics.log |
| S10 | SM6_COPIES | PASS | copies=100 helper=real_shell_v4 | private-shell-metrics.log |
| S10 | W6_SINK | PASS | chars=10000 trials=40 p50_us=1443 p99_us=21828 max_us=21828 ceiling_ms=50 (sink boundary; S-9b measured) | private-shell-metrics.log |
| S10 | CH5_HELPER | PASS | 10k_get trials=40 p50_us=1491 p99_us=2755 max_us=2755 \| 4mib_get trials=20 p50_us=58677 p99_us=67883 max_us=67883 \| over_4mib=clean_TooLarge clipboard_intact | private-shell-metrics.log |
| S10 | SM3_SINK | PASS | trials=200 equal=200/200 exact_roundtrip | private-shell-metrics.log |
| S10 | SM6_COPIES | PASS | copies=100 helper=real_shell_v4 | private-shell-metrics.log |
| S10 | SM6_SHELL_WATCH | PASS | polls=19 baseline_nodes=1383 max_nodes=1383 added_showing=39 indicator_or_prompt=0 errors=0 | private-shell-metrics.log |
| S10 | CH5_HELPER | PASS | 10k_get trials=40 p50_us=1491 p99_us=2755 max_us=2755 \| 4mib_get trials=20 p50_us=58677 p99_us=67883 max_us=67883 \| over_4mib=clean_TooLarge clipboard_intact | private-shell-run.log |
| S10 | SM3_SINK | PASS | trials=200 equal=200/200 exact_roundtrip | private-shell-run.log |
| S10 | SM6_COPIES | PASS | copies=100 helper=real_shell_v4 | private-shell-run.log |
| S10 | W6_SINK | PASS | chars=10000 trials=40 p50_us=1443 p99_us=21828 max_us=21828 ceiling_ms=50 (sink boundary; S-9b measured) | private-shell-run.log |
| S10 | CH5_HELPER | PASS | 10k_get trials=40 p50_us=1491 p99_us=2755 max_us=2755 \| 4mib_get trials=20 p50_us=58677 p99_us=67883 max_us=67883 \| over_4mib=clean_TooLarge clipboard_intact | private-shell-run.log |
| S10 | SM3_SINK | PASS | trials=200 equal=200/200 exact_roundtrip | private-shell-run.log |
| S10 | SM6_COPIES | PASS | copies=100 helper=real_shell_v4 | private-shell-run.log |
| S10 | SM6_SHELL_WATCH | PASS | polls=19 baseline_nodes=1383 max_nodes=1383 added_showing=39 indicator_or_prompt=0 errors=0 | private-shell-run.log |
| S6 | CH3_idle_release_Chooser | PASS | delay_ms=0 cutoff_ms=300000 alert_at_ms=300100 | s6-chooser-prompt.log |
| S6 | CH3_stall_release_Prompt | PASS | delay_ms=0 cutoff_ms=1000 alert_at_ms=1100 | s6-chooser-prompt.log |
| S6 | CH3_idle_release_Prompt | PASS | delay_ms=0 cutoff_ms=300000 alert_at_ms=300100 | s6-chooser-prompt.log |
| S6 | K2_chooser_close | PASS | p50_us=19 p99_us=22 p99.9_us=25 min_us=18 max_us=25 ceiling_us=5000 target_us=2000 samples=200 ok | s6-chooser-prompt.log |
| S6 | K2_chooser_abort | PASS | p50_us=19 p99_us=33 p99.9_us=65 min_us=18 max_us=65 ceiling_us=5000 target_us=2000 samples=200 ok | s6-chooser-prompt.log |
| S6 | K2_prompt_cancel | PASS | p50_us=3 p99_us=7 p99.9_us=7 min_us=2 max_us=7 ceiling_us=5000 target_us=2000 samples=100 | s6-chooser-prompt.log |
| S6 | K2_prompt_submit | PASS | p50_us=7 p99_us=34 p99.9_us=34 min_us=6 max_us=34 ceiling_us=5000 target_us=2000 samples=100 | s6-chooser-prompt.log |
| S6 | CH4_SPEECH_HISTORY_EXCLUSION | PASS | sensitive placeholder and typing echo absent from chooser; placeholder only in history review | s6-chooser-prompt.log |

## W5 release output (find 100k)

```text
W5 warm find next: p50 915.212µs p99 1.055939ms; prev: p50 902.388µs p99 1.039657ms
```

## Private Shell clipboard run

```text
S10|CH5_HELPER|PASS|10k_get trials=40 p50_us=1491 p99_us=2755 max_us=2755 | 4mib_get trials=20 p50_us=58677 p99_us=67883 max_us=67883 | over_4mib=clean_TooLarge clipboard_intact
S10|SM3_SINK|PASS|trials=200 equal=200/200 exact_roundtrip
S10|SM6_COPIES|PASS|copies=100 helper=real_shell_v4
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 6.24s
S10|W6_SINK|PASS|chars=10000 trials=40 p50_us=1443 p99_us=21828 max_us=21828 ceiling_ms=50 (sink boundary; S-9b measured)
S10|CH5_HELPER|PASS|10k_get trials=40 p50_us=1491 p99_us=2755 max_us=2755 | 4mib_get trials=20 p50_us=58677 p99_us=67883 max_us=67883 | over_4mib=clean_TooLarge clipboard_intact
S10|SM3_SINK|PASS|trials=200 equal=200/200 exact_roundtrip
S10|SM6_COPIES|PASS|copies=100 helper=real_shell_v4
S10|SM6_SHELL_WATCH|PASS|polls=19 baseline_nodes=1383 max_nodes=1383 added_showing=39 indicator_or_prompt=0 errors=0
SM6_ADDED_SHOWING: ['panel||', 'panel||', 'panel||', 'panel||', 'panel||', 'panel||', 'button|Terminal|', 'panel||', 'panel||', 'panel||', 'panel||', 'label|Terminal|', 'label||', 'text||', 'text||', 'panel||', 'panel||', 'panel||', 'button|Files|', 'panel||']
S10|CH4_HELPER_JOURNAL|CANARY_IN_SHELL_LOG=0 PAYLOAD_IN_SHELL_LOG=0 CANARY_IN_TEST_OUTPUT=0
private-shell rc=0 (workdir /tmp/gorca-s10-shell-3373903, output <repo>/docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results/attempt-20261219-214627-3352043/private-shell)
```

## e2e chromium

Source: `e2e-chromium/20261219T185217Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| EL.open | P0 | PASS | 0.8 | gorca+F7: the elements list opens on the first heading | elements list + headings + Screen readers learn |  |
| EL.move | P1 | PASS | 0.9 | Enter moves the browse cursor to the chosen heading | Screen readers learn + heading level 1 |  |
| EL.activate | P1 | PASS | 1.0 | Shift+Enter activates the search field: focus mode | focus mode + Search |  |
| EL.find | P1 | PASS | 0.5 | gorca+Ctrl+F: find in page opens the prompt | find |  |
| EL.find.go | P1 | FAIL | - | Enter runs the find: the unique line and match count are spoken | consistency + match 1 of 1 | (silent)  |
| EL.find2 | P1 | PASS | 0.5 | gorca+Ctrl+F: the find prompt opens again | find |  |
| EL.h | P1 | PASS | 0.6 | H still works after the dialogs | heading |  |

## e2e chromium-rd

Source: `e2e-chromium-rd/20261219T185313Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| RD.line | P0 | PASS | 0.9 | Down: next line | Alpha bravo charlie |  |
| RD.line.up | P0 | PASS | 0.4 | Up: previous line, with its role | heading level 1 + Selection and say-all |  |
| RD.char | P0 | PASS | 0.7 | Right: next character |  |  |
| RD.char.left | P0 | PASS | 0.4 | Left: previous character |  |  |
| RD.word | P0 | PASS | 0.5 | Ctrl+Right: next word |  |  |
| RD.word.left | P0 | PASS | 0.6 | Ctrl+Left: previous word |  |  |
| RD.end | P1 | PASS | 0.9 | End: the last character of the line |  |  |
| RD.home | P1 | PASS | 0.9 | Home: the first character of the line |  |  |
| RD.bottom | P0 | PASS | 1.1 | Ctrl+End: the last line | Final paragraph of the say-all page |  |
| RD.bottom.edge | P0 | PASS | 0.9 | Down at the last line: bottom | bottom |  |
| RD.topkey | P0 | PASS | 0.8 | Ctrl+Home: the first line | Selection and say-all |  |
| RD.top.edge | P0 | PASS | 0.6 | Up at the first line: top | top |  |
| RD.pgdn | P1 | PASS | 1.0 | Page Down on a short page lands on the last line | Final paragraph |  |
| RD.pgup | P1 | PASS | 0.8 | Page Up back to the first line | Selection and say-all |  |
| RD.para | P1 | PASS | 0.8 | Ctrl+Down: next paragraph | Kilo lima |  |
| RD.sent | P1 | PASS | 1.0 | Alt+Down: next sentence (only the sentence is spoken) |  |  |
| RD.sel.right | P1 | PASS | 0.6 | Shift+Right: the character is spoken as selected | selected |  |
| RD.sel.left | P1 | PASS | 0.5 | Shift+Left: unselected | unselected |  |
| RD.sel.word | P1 | PASS | 0.8 | Ctrl+Shift+Right: the word, selected | selected |  |
| RD.sel.down | P1 | PASS | 0.8 | Shift+Down: the lines, selected | selected |  |
| RD.sel.all | P1 | PASS | 0.5 | Ctrl+A: select all | selected |  |
| RD.copy.say | P1 | PASS | 2.6 | Ctrl+C then gorca+C reads the clipboard: the selected text | Alpha |  |
| RD.sa.start | P0 | PASS | 128.5 | gorca+Down: say-all reads on through paragraphs, list and heading | Alpha bravo + Kilo lima + Uniform victor + List item one + Second part |  |
| RD.sa.inline | P1 | PASS | 127.6 | Say-all reads links and tables inline | link inside the sentence + Say-all table + Final paragraph |  |
| RD.sa.start2 | P0 | PASS | 125.9 | Say-all again | Alpha bravo |  |
| RD.sa.stop | P0 | PASS | 0.8 | Any key stops it at once: the next line only, nothing from later paragraphs | Kilo lima |  |

## e2e firefox

Source: `e2e-firefox/20261219T185122Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| EL.open | P0 | PASS | 0.8 | gorca+F7: the elements list opens on the first heading | elements list + headings + Screen readers learn |  |
| EL.move | P1 | PASS | 1.0 | Enter moves the browse cursor to the chosen heading | Screen readers learn + heading level 1 |  |
| EL.activate | P1 | PASS | 1.0 | Shift+Enter activates the search field: focus mode | focus mode + Search |  |
| EL.find | P1 | PASS | 0.5 | gorca+Ctrl+F: find in page opens the prompt | find |  |
| EL.find.go | P1 | FAIL | - | Enter runs the find: the unique line and match count are spoken | consistency + match 1 of 1 | (silent)  |
| EL.find2 | P1 | PASS | 0.5 | gorca+Ctrl+F: the find prompt opens again | find |  |
| EL.h | P1 | PASS | 0.9 | H still works after the dialogs | heading |  |

## e2e firefox-rd

Source: `e2e-firefox-rd/20261219T185246Z-steps.md`

| step | P | status | ms | what | wanted | heard / reason |
|---|---|---|---|---|---|---|
| RD.line | P0 | PASS | 0.9 | Down: next line | Alpha bravo charlie |  |
| RD.line.up | P0 | PASS | 0.8 | Up: previous line, with its role | heading level 1 + Selection and say-all |  |
| RD.char | P0 | PASS | 1.1 | Right: next character |  |  |
| RD.char.left | P0 | PASS | 1.0 | Left: previous character |  |  |
| RD.word | P0 | PASS | 1.0 | Ctrl+Right: next word |  |  |
| RD.word.left | P0 | PASS | 1.0 | Ctrl+Left: previous word |  |  |
| RD.end | P1 | PASS | 1.1 | End: the last character of the line |  |  |
| RD.home | P1 | PASS | 0.9 | Home: the first character of the line |  |  |
| RD.bottom | P0 | PASS | 0.7 | Ctrl+End: the last line | Final paragraph of the say-all page |  |
| RD.bottom.edge | P0 | PASS | 0.5 | Down at the last line: bottom | bottom |  |
| RD.topkey | P0 | PASS | 0.9 | Ctrl+Home: the first line | Selection and say-all |  |
| RD.top.edge | P0 | PASS | 0.7 | Up at the first line: top | top |  |
| RD.pgdn | P1 | PASS | 0.6 | Page Down on a short page lands on the last line | Final paragraph |  |
| RD.pgup | P1 | PASS | 0.6 | Page Up back to the first line | Selection and say-all |  |
| RD.para | P1 | PASS | 1.0 | Ctrl+Down: next paragraph | Kilo lima |  |
| RD.sent | P1 | PASS | 0.9 | Alt+Down: next sentence (only the sentence is spoken) |  |  |
| RD.sel.right | P1 | PASS | 0.8 | Shift+Right: the character is spoken as selected | selected |  |
| RD.sel.left | P1 | PASS | 1.0 | Shift+Left: unselected | unselected |  |
| RD.sel.word | P1 | PASS | 0.8 | Ctrl+Shift+Right: the word, selected | selected |  |
| RD.sel.down | P1 | PASS | 1.0 | Shift+Down: the lines, selected | selected |  |
| RD.sel.all | P1 | PASS | 0.8 | Ctrl+A: select all | selected |  |
| RD.copy.say | P1 | PASS | 2.7 | Ctrl+C then gorca+C reads the clipboard: the selected text | Alpha |  |
| RD.sa.start | P0 | PASS | 129.6 | gorca+Down: say-all reads on through paragraphs, list and heading | Alpha bravo + Kilo lima + Uniform victor + List item one + Second part |  |
| RD.sa.inline | P1 | PASS | 128.2 | Say-all reads links and tables inline | link inside the sentence + Say-all table + Final paragraph |  |
| RD.sa.start2 | P0 | PASS | 130.9 | Say-all again | Alpha bravo |  |
| RD.sa.stop | P0 | PASS | 1.0 | Any key stops it at once: the next line only, nothing from later paragraphs | Kilo lima |  |

