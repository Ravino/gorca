# Reports

Working reports behind the decisions in `../decisions.md`: designs, reviews, measurements and
verification runs. They are a record of how the project got here, not user documentation. A report is
a snapshot of the day it was written (dates are in the file name or the first lines); the code and the
ADRs in `../adr/` are authoritative when they differ.

Measurements name their conditions (host load, CPU governor, repeat count) in the report. Latency
numbers taken on a loaded host are labelled as such and are not gate results; see
`../decisions.md` (2026-10-16, latency gates under load).

Host paths and user names in logs were replaced with `<repo>` and `user` before publication.

Raw benchmark output previously lived in the offload (`bench/results/`); the offload was dropped on
2026-12-19 and is no longer kept in the repository tree.

Test-key hygiene: `docs/reports/2026-12-21-test-engineer-m21-s17-results/graph/state-{doc,x5}/graph-key`
are random 128-bit keys generated for private test sessions and kept as evidence (R8-S4/R9-S5).
They are not release, daemon or user keys and protect no user data; do not reuse them outside
tests. The final S-17 run did not commit its key.

## Index

| File | Title |
|---|---|
| [2026-10-12-architect-prior-art.md](2026-10-12-architect-prior-art.md) | Prior art for gorca: Orca failure catalog, Odilia lessons, Newton analysis |
| [2026-10-12-b2-bakeoff-judgement.md](2026-10-12-b2-bakeoff-judgement.md) | B-2 bake-off judgement: AT-SPI ingress drain + coalescer |
| [2026-10-12-b2-fixes-review.md](2026-10-12-b2-fixes-review.md) | B-2 blocking fixes review (branch `worktree-agent-a3d5ba691ea04e152`, head 9d4f641) |
| [2026-10-12-linux-platform-foundation.md](2026-10-12-linux-platform-foundation.md) | Linux platform foundation research (2026-10-12) |
| [2026-10-12-math-web-graph-model.md](2026-10-12-math-web-graph-model.md) | Web document as a typed graph, and where N-dimensional embeddings help |
| [2026-10-12-multimodal-vectors-som.md](2026-10-12-multimodal-vectors-som.md) | Multimodal node vectors, vector search and Kohonen maps for gorca |
| [2026-10-12-rust-engineer-speech-stack.md](2026-10-12-rust-engineer-speech-stack.md) | Speech stack (Phase 1): notes and measurements |
| [2026-10-12-screen-capture-options.md](2026-10-12-screen-capture-options.md) | Screen-pixel acquisition for gorca: options (2026-10-12, linux-platform-engineer) |
| [2026-10-12-spa-behavior.md](2026-10-12-spa-behavior.md) | SPA behaviour over AT-SPI: Chromium 153 and Firefox 153 ESR |
| [2026-10-12-voicego-audit.md](2026-10-12-voicego-audit.md) | voicego audit for gorca (v2.0.4, commit 3a0f1f2, AGPL-3.0) |
| [2026-10-12-voicego-p0-fixes.md](2026-10-12-voicego-p0-fixes.md) | voicego P0 fixes (branch fix/p0-stability) |
| [2026-10-12-web-a11y-browsers.md](2026-10-12-web-a11y-browsers.md) | Web accessibility in Firefox and Chromium on Linux, and requirements for gorca's virtual document model |
| [2026-10-12-web-source-layer.md](2026-10-12-web-source-layer.md) | Web document source layer: AT-SPI (tuned) vs own protocol (AGP) for Firefox and Chromium |
| [2026-10-13-b1-prework-review.md](2026-10-13-b1-prework-review.md) | B-1 shared prework review (PW-1…PW-12 without PW-6) |
| [2026-10-13-e2e-lost-main.md](2026-10-13-e2e-lost-main.md) | e2e `lost` gate failures on main (a8686d0): noise plus an accounting bug in the harness |
| [2026-10-13-m1-platform-measurements.md](2026-10-13-m1-platform-measurements.md) | M1 platform measurements: P-7, P-8, P-10, P-13, P-14, P-15, XKB CapsLock |
| [2026-10-13-m1-review.md](2026-10-13-m1-review.md) | M1 review: command layer (branch `worktree-agent-a4851ad62a46d65fe`, head 522bdf7) |
| [2026-10-13-mb1-mirror-store.md](2026-10-13-mb1-mirror-store.md) | MB-1: mirror store microbenchmark (input to MS-3) |
| [2026-10-13-p12-realtime-scheduling.md](2026-10-13-p12-realtime-scheduling.md) | P-12: real-time scheduling for gorca hot threads (host: Debian 13, 7.1.8+deb13-rt-amd64) |
| [2026-10-13-p9-cache-p2p.md](2026-10-13-p9-cache-p2p.md) | P-9 (Cache AddAccessible/RemoveAccessible/GetItems consistency) and P2P reachability (ADR-0001 D-7) |
| [2026-10-13-phase1-slice-review.md](2026-10-13-phase1-slice-review.md) | Phase 1 vertical slice: adversarial review (review-r1) |
| [2026-10-13-rust-engineer-phase1-slice.md](2026-10-13-rust-engineer-phase1-slice.md) | Phase 1 vertical slice: notes |
| [2026-10-14-adr0006-platform-checks.md](2026-10-14-adr0006-platform-checks.md) | ADR-0006 platform checks V-1 .. V-5 (2026-10-14, linux-platform-engineer) |
| [2026-10-14-b1-harness-gaps.md](2026-10-14-b1-harness-gaps.md) | B-1 harness gaps: what was wrong, what is fixed, what needs a decision |
| [2026-10-14-b1-judgement.md](2026-10-14-b1-judgement.md) | B-1 judgement: native mirror fill strategy (arm A lazy vs arm C hybrid) |
| [2026-10-14-gorca-doc-core.md](2026-10-14-gorca-doc-core.md) | gorca-doc web-prep core: arena, treap index, flat text, left-right publication |
| [2026-10-14-m4a-review.md](2026-10-14-m4a-review.md) | M4a review (review mode: object navigation and flat review) |
| [2026-10-14-web-prep.md](2026-10-14-web-prep.md) | Web prep: AtspiDocSource, the B-6 harness skeleton, TBD-WEB-1/2/3 |
| [2026-10-16-perf-engineer-k2-loss-under-load.md](2026-10-16-perf-engineer-k2-loss-under-load.md) | K2/K2s/R1 "lost" under host load: attribution |
| [2026-12-18-architect-anamnesis-roadmap.md](2026-12-18-architect-anamnesis-roadmap.md) | gorca anamnesis and version-layer roadmap proposal (0.1 alpha to 1.0 GA) |
| [2026-12-19-architect-m11-plan.md](2026-12-19-architect-m11-plan.md) | M11 implementation plan — supervision, crash recovery, diagnostics, safe mode |
| [2026-12-19-architect-m13-plan.md](2026-12-19-architect-m13-plan.md) | M13 implementation plan — speech completeness: dictionaries, symbol tables, cues |
| [2026-12-19-architect-m14-plan.md](2026-12-19-architect-m14-plan.md) | M14 implementation plan — `org.gorca.Control1` and `gorca-settings` |
| [2026-12-19-linux-platform-engineer-install-cleanup.md](2026-12-19-linux-platform-engineer-install-cleanup.md) | gorca install move to `/usr/local/bin` and disk cleanup |
| [2026-12-19-linux-platform-engineer-terminal-alttab.md](2026-12-19-linux-platform-engineer-terminal-alttab.md) | Terminal silent after Alt+Tab / "blank" only: root cause and fix |
| [2026-12-19-lpe-block4-mf1-redactor-utf8.md](2026-12-19-lpe-block4-mf1-redactor-utf8.md) | Block 4 MF-1: UTF-8-safe diagnostics redactor (non-ASCII panic) |
| [2026-12-19-lpe-m11-review-fixes.md](2026-12-19-lpe-m11-review-fixes.md) | M11 reviewer must-fix follow-up (S-7 harness and diagnostics; final harness 11 PASS/0 FAIL/0 SKIP) |
| [2026-12-19-lpe-m11-s1.md](2026-12-19-lpe-m11-s1.md) | M11 S-1 + S-5 implementation report (linux-platform-engineer) |
| [2026-12-19-lpe-m11-s7-install.md](2026-12-19-lpe-m11-s7-install.md) | M11 S-7 harness, test-session hardening and 0.1 install slice |
| [2026-12-19-lpe-m14-s0-activation-spike.md](2026-12-19-lpe-m14-s0-activation-spike.md) | M14 S-0 / P-13: settings app activation and focus spike (results in `2026-12-19-lpe-m14-s0-results/`) |
| [2026-12-19-lpe-m16-gaps-fix.md](2026-12-19-lpe-m16-gaps-fix.md) | M16 terminal corpus: product gap fixes (ext-vte) |
| [2026-12-19-math-researcher-immersive-representation-vision.md](2026-12-19-math-researcher-immersive-representation-vision.md) | Immersive representation vision: math inventory, architecture, algorithms, roadmap |
| [2026-12-19-python-engineer-m14-s6-gui.md](2026-12-19-python-engineer-m14-s6-gui.md) | M14 S-6 — `gorca-settings` GTK4/libadwaita client (fake Control1) |
| [2026-12-19-reviewer-block1-2.md](2026-12-19-reviewer-block1-2.md) | Reviewer: Block 1+2 uncommitted changes (2026-12-19) |
| [2026-12-19-reviewer-block4.md](2026-12-19-reviewer-block4.md) | Reviewer: Block 4 (`bc797760`) — cues on SD, M14a P7–P8, ADR-0032 IP-3, ADR-0030 LP-c / WIT 0.11, M12, M11 re-check (probes in `2026-12-19-reviewer-block4-probes/`) |
| [2026-12-19-reviewer-m11.md](2026-12-19-reviewer-m11.md) | Reviewer: Block 3 / M11 (supervision and diagnostics; probes in `2026-12-19-reviewer-m11-probes/`) |
| [2026-12-19-reviewer-m13.md](2026-12-19-reviewer-m13.md) | Reviewer: M13 dictionaries, symbols, cues, Block 4 fixes, ShellHelper activation v3 (probes in `2026-12-19-reviewer-m13-probes/`) |
| [2026-12-19-rust-engineer-block4-review-fixes.md](2026-12-19-rust-engineer-block4-review-fixes.md) | Rust engineer: Block 4 review fixes (MF-2, MF-3, SF-1..SF-5) |
| [2026-12-19-rust-engineer-clippy-c1hs.md](2026-12-19-rust-engineer-clippy-c1hs.md) | Release clippy and C1hs flake: root cause and diagnostics (raw data in `2026-12-19-rust-engineer-c1hs-results/`) |
| [2026-12-19-rust-engineer-cues-sd.md](2026-12-19-rust-engineer-cues-sd.md) | Audio cues on the speech-dispatcher backend (ADR-0033 S-1..S-3; measurements in `2026-12-19-rust-engineer-cues-sd-measurements.txt`) |
| [2026-12-19-rust-engineer-gate-cleanup.md](2026-12-19-rust-engineer-gate-cleanup.md) | Gate cleanup on `main` (2026-12-19) |
| [2026-12-19-rust-engineer-ip3.md](2026-12-19-rust-engineer-ip3.md) | ADR-0032 IP-3: persistent user input profiles |
| [2026-12-19-rust-engineer-m11-s234.md](2026-12-19-rust-engineer-m11-s234.md) | M11 hardening S-2, S-3, S-4, S-6 — rust-engineer report |
| [2026-12-19-rust-engineer-m12-lang.md](2026-12-19-rust-engineer-m12-lang.md) | M12: per-segment voice switching by `lang` (2026-12-19, rust-engineer) |
| [2026-12-19-rust-engineer-m13-arm-a.md](2026-12-19-rust-engineer-m13-arm-a.md) | M13 arm A (S-1 / S-2 / S-3) — implementation report |
| [2026-12-19-rust-engineer-m13-arm-b.md](2026-12-19-rust-engineer-m13-arm-b.md) | M13 arm B: S-4 (schema/catalog) and S-5 (loader/Reader/CLI) |
| [2026-12-19-rust-engineer-m13-arm-c.md](2026-12-19-rust-engineer-m13-arm-c.md) | M13 arm C — cues, cue producers and reporting (S-6, S-7) |
| [2026-12-19-rust-engineer-m14a-p78.md](2026-12-19-rust-engineer-m14a-p78.md) | M14a profiles P7–P8: site triggers, extension schemas, `browse.mode_default` |
| [2026-12-19-rust-engineer-review-fixes.md](2026-12-19-rust-engineer-review-fixes.md) | Rust engineer: fixes for the Block 1+2 review (2026-12-19) |
| [2026-12-19-test-engineer-b1-acceptance-fixes.md](2026-12-19-test-engineer-b1-acceptance-fixes.md) | B-1 acceptance harness fixes: L4 announcement producer and fidelity robustness |
| [2026-12-19-test-engineer-isolated-env.md](2026-12-19-test-engineer-isolated-env.md) | Isolated headless test environment (owner requirement, 2026-12-19) |
| [2026-12-19-test-engineer-m16-terminal-corpus.md](2026-12-19-test-engineer-m16-terminal-corpus.md) | M16 terminal corpus: zsh, fish, wide characters and terminal edge cases |
| [2026-12-19-wasm-engineer-adr0028-vactions.md](2026-12-19-wasm-engineer-adr0028-vactions.md) | ADR-0028 virtual actions — implementation report (2026-12-19) |
| [2026-12-19-wasm-engineer-lp-c.md](2026-12-19-wasm-engineer-lp-c.md) | ADR-0030 LP-c — WIT `extent`, plugin `setpos` refusal, verdict cache, RL-3/RL-4, Chromium fallback |
| [2026-12-19-web-chromium-flat-review-fix.md](2026-12-19-web-chromium-flat-review-fix.md) | Chromium flat review: Phase 2 close-out check and Firefox M8-FLS setup fix |
| [2026-12-20-architect-m15-m21-plan.md](2026-12-20-architect-m15-m21-plan.md) | Block 7 plan: M15a / M15 / M21 implementation slices (ADR-0034, ADR-0035) |
| [2026-12-20-lpe-m14-e2e-bugfixes.md](2026-12-20-lpe-m14-e2e-bugfixes.md) | M14 e2e follow-up: BUG-5, BUG-6, BUG-7, BUG-8 fixes (results in `2026-12-20-lpe-m14-e2e-bugfixes-results/`) |
| [2026-12-20-lpe-m14-s3457.md](2026-12-20-lpe-m14-s3457.md) | M14 S-3/S-4/S-5/S-7: Reader control, content edits, speech viewer, `gorca ctl` (results in `2026-12-20-lpe-m14-s3457-results/`) |
| [2026-12-20-lpe-m15a-s5-clipboard.md](2026-12-20-lpe-m15a-s5-clipboard.md) | M15a S-5: ShellHelper v4 clipboard (results in `2026-12-20-lpe-m15a-s5-results/`) |
| [2026-12-20-lpe-m15a-s6-fixes.md](2026-12-20-lpe-m15a-s6-fixes.md) | M15a S-6 product-bug fixes (lane deadlines, cold list filter, plural, abort, history) |
| [2026-12-20-lpe-m17-install-slice.md](2026-12-20-lpe-m17-install-slice.md) | M17 slice 1: 0.1 plain-binary install/uninstall |
| [2026-12-20-python-engineer-s6-e2e-bugfixes.md](2026-12-20-python-engineer-s6-e2e-bugfixes.md) | S-6 GUI e2e bugfixes (BUG-3, BUG-4) (results in `2026-12-20-python-engineer-s6-e2e-results/`) |
| [2026-12-20-python-engineer-s6-review-fixes.md](2026-12-20-python-engineer-s6-review-fixes.md) | M14 S-6: review fixes for `apps/gorca-settings` |
| [2026-12-20-reviewer-block6.md](2026-12-20-reviewer-block6.md) | Reviewer: Block 6 review (`45e56be0` + uncommitted M13/M16/ADR-0028/M14 work) |
| [2026-12-20-rust-engineer-block6-fixes.md](2026-12-20-rust-engineer-block6-fixes.md) | Block 6 review fixes: M13 SF-2/SF-10, M16 and related should-fix items |
| [2026-12-20-rust-engineer-gate-cleanup.md](2026-12-20-rust-engineer-gate-cleanup.md) | Gate cleanup note (M15a S-4/S-6, ADR-0029, M14 tree) |
| [2026-12-20-rust-engineer-m14-s12.md](2026-12-20-rust-engineer-m14-s12.md) | M14 S-1/S-2: config schema 4, Control1 metadata and `org.gorca.Control1` server |
| [2026-12-20-rust-engineer-m15a-s13.md](2026-12-20-rust-engineer-m15a-s13.md) | M15a S-1/S-3: chooser/prompt contract, schema 5, report/review keys, presets, catalogs |
| [2026-12-20-rust-engineer-m15a-s2.md](2026-12-20-rust-engineer-m15a-s2.md) | M15a S-2: chooser and prompt engine with core sources |
| [2026-12-20-rust-engineer-m15a-s4.md](2026-12-20-rust-engineer-m15a-s4.md) | M15a S-4: notification history source and extension chooser sources (WIT 0.5.0) |
| [2026-12-20-test-engineer-m14-e2e.md](2026-12-20-test-engineer-m14-e2e.md) | M14 S-8 partial: real Control1 + real `gorca-settings` e2e baseline (results in `2026-12-20-test-engineer-m14-e2e-results/`) |
| [2026-12-20-test-engineer-m14-e2e-rerun.md](2026-12-20-test-engineer-m14-e2e-rerun.md) | M14 S-3/S-4/S-5/S-7 rerun: real Control1 + real `gorca-settings` e2e (results in `2026-12-20-test-engineer-m14-e2e-rerun-results/`) |
| [2026-12-20-test-engineer-m15a-s6.md](2026-12-20-test-engineer-m15a-s6.md) | M15a S-6 acceptance: chooser/prompt performance, safety and tests (results in `2026-12-20-test-engineer-m15a-s6-results/`) |
| [2026-12-20-wasm-engineer-adr0029-synthetic-nodes.md](2026-12-20-wasm-engineer-adr0029-synthetic-nodes.md) | ADR-0029 synthetic nodes: implementation report |
| [2026-12-20-wasm-engineer-vactions-review-fixes.md](2026-12-20-wasm-engineer-vactions-review-fixes.md) | Block 6 virtual-actions review fixes (ADR-0028) |
| [2026-12-21-architect-block040-braille.md](2026-12-21-architect-block040-braille.md) | Block 0.4.0 Braille (M10): design notes, platform verification log and slice hand-off |
| [2026-12-21-lpe-block020-shell-vte-terminal-fixes.md](2026-12-21-lpe-block020-shell-vte-terminal-fixes.md) | Block 0.2.0 Shell/VTE R4 rows and terminal fail-closed/caret/copy fixes, Qt5/Electron triage (results in `2026-12-21-lpe-block020-results/`) |
| [2026-12-21-lpe-m15-s9b.md](2026-12-21-lpe-m15-s9b.md) | M15 S-9b: daemon clipboard sink and helper v4 wiring (results in `2026-12-21-lpe-m15-s9b-results/`) |
| [2026-12-21-lpe-m21-s15.md](2026-12-21-lpe-m21-s15.md) | M21 S-15: pointer integration per review kind and source (results in `2026-12-21-lpe-m21-s15-results/`) |
| [2026-12-21-lpe-m21-s17-helper-fixes.md](2026-12-21-lpe-m21-s17-helper-fixes.md) | M21 S-17 helper-path fixes (AT-SPI identity retry, pointer surface discovery, browser R4 triage, extension upgrade note; results in `2026-12-21-lpe-m21-s17-results/`) |
| [2026-12-21-perf-engineer-block040-b3.md](2026-12-21-perf-engineer-block040-b3.md) | Block 0.4.0 Braille B1–B3 measurements (runs #1–#3 retained; final run #3 B1 focus p99 3.83 ms, caret 4.08 ms, B2 0.733 ms, B3 Δp99 −0.280 ms, reconnect ≤1.025 s, harness 14/14; raw JSONs in `2026-12-21-perf-engineer-block040-b3-results/`) |
| [2026-12-21-perf-engineer-block040-b3-results/](2026-12-21-perf-engineer-block040-b3-results/) | Raw data and logs for the Braille B1–B3 measurements (official run #1, §6.6 rerun #2, final run #3, failing/baseline smoke captures, B1 decomposition traces, functional harness JSONs). |
| [2026-12-21-release-engineer-publish-v0.3.2.md](2026-12-21-release-engineer-publish-v0.3.2.md) | Publish gorca v0.3.2 (public history, assets, checksums, CI) |
| [2026-12-21-reviewer-block040.md](2026-12-21-reviewer-block040.md) | Reviewer: Block 0.4.0 Braille and B1 §6.6 amendment (must-fix rounds, re-checks, residual R-1) |
| [2026-12-21-reviewer-block7.md](2026-12-21-reviewer-block7.md) | Reviewer: Block 7 adversarial review (`b075f934`) |
| [2026-12-21-reviewer-block8.md](2026-12-21-reviewer-block8.md) | Reviewer: Block 8 (`d013332b` M15 find/elements/clipboard, `5f8ceb23` M23-0 fact runtime) |
| [2026-12-21-reviewer-block8-r2.md](2026-12-21-reviewer-block8-r2.md) | Reviewer: Block 8 round 2 re-review |
| [2026-12-21-reviewer-block8-r3.md](2026-12-21-reviewer-block8-r3.md) | Reviewer: Block 8 round 3 re-review |
| [2026-12-21-reviewer-r4.md](2026-12-21-reviewer-r4.md) | Reviewer: R4 focused re-review (`c510dc9f`: X-5/X-6 fetch secrets, M21 S-11/S-12) |
| [2026-12-21-reviewer-r5.md](2026-12-21-reviewer-r5.md) | Reviewer: R5 focused re-review (`464852a3`: R4 secret fixes, M21 S-13 Text source) |
| [2026-12-21-reviewer-r6.md](2026-12-21-reviewer-r6.md) | Reviewer: R6 focused re-review (`06584128`: R5 fixes, M21 S-14 review commands/marks) |
| [2026-12-21-reviewer-r7.md](2026-12-21-reviewer-r7.md) | Reviewer: R7 focused re-review (`42404f17`: M21 S-15 pointer, S-16 graph seams, R6 fixes) |
| [2026-12-21-reviewer-r8.md](2026-12-21-reviewer-r8.md) | Reviewer: R8 focused re-review (`d9f348e8`: R7 fixes, graph X-11 stable paths, G1) |
| [2026-12-21-reviewer-r9.md](2026-12-21-reviewer-r9.md) | Reviewer: R9 focused re-review (`8a3303cd`: M21 S-17 fixes, helper fixes, graph X-11 privacy, parity move; 2 must-fix, 5 should-fix) |
| [2026-12-21-reviewer-r10.md](2026-12-21-reviewer-r10.md) | Reviewer: R10 focused re-review (`73109d73`, `4cbd3c96`: R9 fixes verification, R9-S3 parity override, final S-17 honesty; 1 must-fix R10-M1, 5 should-fix) |
| [2026-12-21-rust-engineer-block7-fixes.md](2026-12-21-rust-engineer-block7-fixes.md) | Block 7 review fixes (results in `2026-12-21-rust-engineer-block7-fixes-results/`) |
| [2026-12-21-rust-engineer-block020-vactions-remaining.md](2026-12-21-rust-engineer-block020-vactions-remaining.md) | Block 0.2.0 remaining ADR-0028 items: virtual-button stops, L3 origin/popup follow, pointer `at`/`outside` geometry, class-token await |
| [2026-12-21-rust-engineer-block8-fixes.md](2026-12-21-rust-engineer-block8-fixes.md) | Block 8 M15 review fixes (find key release, deep secret ancestry, elements rescan, review find index) |
| [2026-12-21-rust-engineer-m15-s7.md](2026-12-21-rust-engineer-m15-s7.md) | M15 S-7: folded find index and find flow |
| [2026-12-21-rust-engineer-m15-s9a.md](2026-12-21-rust-engineer-m15-s9a.md) | M15 S-9a: virtual selection, `CopyProjection` and clipboard queue |
| [2026-12-21-rust-engineer-m21-s11.md](2026-12-21-rust-engineer-m21-s11.md) | M21 S-11: review core types and model interface |
| [2026-12-21-rust-engineer-m21-s13.md](2026-12-21-rust-engineer-m21-s13.md) | M21 S-13: Text line source for object review |
| [2026-12-21-rust-engineer-m21-s14.md](2026-12-21-rust-engineer-m21-s14.md) | M21 S-14: M4b completion, desktop root and copy marks |
| [2026-12-21-rust-engineer-m21-s16.md](2026-12-21-rust-engineer-m21-s16.md) | M21 S-16: graph seams GV-1..GV-5 and export |
| [2026-12-21-rust-engineer-m21-s17-fixes.md](2026-12-21-rust-engineer-m21-s17-fixes.md) | M21 S-17 acceptance fixes (GTK4 text/identity, activate, screen say-all, desktop root, G3 CLI determinism, preset; results in `2026-12-21-rust-engineer-m21-s17-results/`) |
| [2026-12-21-rust-engineer-r3-secret-fixes.md](2026-12-21-rust-engineer-r3-secret-fixes.md) | Block 8 round-3 secret fixes (X-6 direct fetch, same-pump ordering) |
| [2026-12-21-rust-engineer-r4-fixes.md](2026-12-21-rust-engineer-r4-fixes.md) | R4 fixes (X-6 fetch ancestry gap, secret sinks) |
| [2026-12-21-rust-engineer-r5-fixes.md](2026-12-21-rust-engineer-r5-fixes.md) | R5 fixes (X-5 placeholder `Appeared`, secret sinks) |
| [2026-12-21-rust-engineer-r6-fixes.md](2026-12-21-rust-engineer-r6-fixes.md) | R6 review fixes for S-14 review files (Text copy secrets, reverse document ranges, page moves, resume cycle) |
| [2026-12-21-rust-engineer-r7-fixes.md](2026-12-21-rust-engineer-r7-fixes.md) | R7 review fixes (Screen pointer model, mode-switch state, X-11 graph stream, WM-3 inverse matching, G1 hash) |
| [2026-12-21-rust-engineer-r9-fixes.md](2026-12-21-rust-engineer-r9-fixes.md) | R9 review fixes (R9-M1 cached plaintext fail-closed on `Miss`/`Gone`, R9-M2 exact `i32::MAX` offsets, S1/S2/S4; commit `73109d73`) |
| [2026-12-21-rust-engineer-r10-fixes.md](2026-12-21-rust-engineer-r10-fixes.md) | R10 review fixes (Gecko phantom-expanded widths, `WIRE_MAX = i32::MAX - 2`, zero-width blanks, `pointer_surfaces` merge test; commit `980d3d15`) |
| [2026-12-21-rust-engineer-release-chooser-test.md](2026-12-21-rust-engineer-release-chooser-test.md) | Release-profile `chooser_prompt` test fix (143 commands plus the debug-only one; commit `980d3d15`) |
| [2026-12-21-rust-engineer-x5-sensitive-apps.md](2026-12-21-rust-engineer-x5-sensitive-apps.md) | X-5 sensitive apps, X-6 modal dialogs, MF-R2-2 partial-line copy |
| [2026-12-21-test-engineer-m15-s10-final.md](2026-12-21-test-engineer-m15-s10-final.md) | M15 S-10 final acceptance rerun (X-5/X-6, e2e typing; results in `2026-12-21-test-engineer-m15-s10-final-results/`) |
| [2026-12-21-test-engineer-m15-s10.md](2026-12-21-test-engineer-m15-s10.md) | M15 S-10 acceptance attempt (results in `2026-12-21-test-engineer-m15-s10-results/`) |
| [2026-12-21-test-engineer-m15-s10-rerun.md](2026-12-21-test-engineer-m15-s10-rerun.md) | M15 S-10 rerun after S-9b/clipboard (results in `2026-12-21-test-engineer-m15-s10-rerun-results/`, earlier attempt in `2026-12-21-test-engineer-m15-s10-r2-results/`) |
| [2026-12-21-test-engineer-m21-s17-final.md](2026-12-21-test-engineer-m21-s17-final.md) | M21 S-17 final acceptance on clean `8a3303cd` (R1/R2/R3/G1/G2/G3/G4, CH4, R4 matrix, helper world, `/gate`; results in `2026-12-21-test-engineer-m21-s17-final-results/`) |
| [2026-12-21-test-engineer-m21-s17-final-results/](2026-12-21-test-engineer-m21-s17-final-results/) | Raw data and logs for the final S-17 report (build/gate logs, R4 targets, helper world, graph JSONL, R9-S3 reruns). |
| [2026-12-21-test-engineer-m21-s17.md](2026-12-21-test-engineer-m21-s17.md) | M21 S-17 parity matrix R4 and R2/R3/R4 measurement (pre-fix baseline `42404f17`; results in `2026-12-21-test-engineer-m21-s17-results/`; final acceptance in `-s17-final.md`) |
| [2026-12-21-test-engineer-r10-recheck.md](2026-12-21-test-engineer-r10-recheck.md) | R10 re-verification on clean `980d3d15`: GTK4 64/64, Firefox/Chromium 44/44, helper 17/17, release R10 regressions, live Gecko astral probe (results in `2026-12-21-test-engineer-r10-recheck-results/`) |
| [2026-12-21-test-engineer-r10-recheck-results/](2026-12-21-test-engineer-r10-recheck-results/) | Raw data and logs for the R10 recheck (R4 gtk4/firefox/chromium, helper world, Gecko probe, release test/build logs). |
| [2026-12-21-test-engineer-parity-harness-move.md](2026-12-21-test-engineer-parity-harness-move.md) | M21 parity harness move (`bench/parity` → `tests/parity`) |
| [2026-12-21-wasm-engineer-m23-0-fact-runtime.md](2026-12-21-wasm-engineer-m23-0-fact-runtime.md) | M23-0 fact runtime (ADR-0024) implementation report |
| [2026-12-21-wasm-engineer-telegram-web-diagnosis.md](2026-12-21-wasm-engineer-telegram-web-diagnosis.md) | Telegram Web plugin not loading after a clean install: `[plugins] enabled` fresh-profile gate diagnosis |
| [2026-12-21-wasm-engineer-m23-0-review-fixes.md](2026-12-21-wasm-engineer-m23-0-review-fixes.md) | M23-0 fact runtime: Block 8 review fixes (reattach grace, ordering, keyed hash, grant validation) |
| [2026-12-21-wasm-engineer-m23-0-r2-fixes.md](2026-12-21-wasm-engineer-m23-0-r2-fixes.md) | M23-0 fact runtime: Block 8 re-review fixes (wide quarantine per identity, bounded tombstones) |
| [2026-12-21-wasm-engineer-m23-0-r3-tombstone.md](2026-12-21-wasm-engineer-m23-0-r3-tombstone.md) | M23-0 fact runtime: R3-4 tombstone heap on revive-only cycles |
| [2026-12-21-wasm-engineer-r8-graph-fixes.md](2026-12-21-wasm-engineer-r8-graph-fixes.md) | R8 graph fixes (`StablePath` X-11 pre-order stream coverage, nameless `name_hash`) |
| [2026-12-21-web-engineer-m15-s8.md](2026-12-21-web-engineer-m15-s8.md) | M15 S-8: elements list |
| [2026-12-21-web-engineer-m21-s12.md](2026-12-21-web-engineer-m21-s12.md) | M21 S-12: document review and document object navigation |
| [2026-12-21-web-engineer-x10-private-and-browser-fixes.md](2026-12-21-web-engineer-x10-private-and-browser-fixes.md) | X-10 private/incognito browser window detection and browser R4/S-17/R10 residual closure |
| [2026-12-21-architect-block050.md](2026-12-21-architect-block050.md) | Block 0.5.0 slicing report — More sources (Newton), M19 / ADR-0014 |
| [2026-12-21-reviewer-block050.md](2026-12-21-reviewer-block050.md) | Reviewer: Block 0.5.0 M19 AccessKit connector and Telegram Web fixes (5 must-fix; re-check all fixed, S-8/S-9 residuals) |
| [2026-12-21-test-engineer-block050-results/](2026-12-21-test-engineer-block050-results/) | Raw data and logs for the Block 0.5.0 M19 gates and private-session N2 runs (final and earlier runs retained; M19-10 A/B samples). |
| [2026-12-21-web-engineer-telegram-web-rnd.md](2026-12-21-web-engineer-telegram-web-rnd.md) | Telegram Web A plugin R&D: sanitized DOM/ARIA/AT-SPI findings and fix plan |
| [2026-12-22-architect-block060.md](2026-12-22-architect-block060.md) | Block 0.6.0 design notes: math and immersive representation preview |
| [2026-12-22-math-researcher-dissertation-060.md](2026-12-22-math-researcher-dissertation-060.md) | Dissertation analysis for Block 0.6: typed weighted-graph accessibility model, corrected coverage, evaluation |
| [2026-12-22-perf-engineer-block050-m19-gates.md](2026-12-22-perf-engineer-block050-m19-gates.md) | Block 0.5.0 M19 AccessKit gate evidence on the final tree (M19-1..M19-12, M19-10 A/B and conditions) |
| [2026-12-22-perf-engineer-block060-gates.md](2026-12-22-perf-engineer-block060-gates.md) | Block 0.6.0 performance evidence: R-6 PASS, R-8 PARTIAL (logical 96 MiB cap; measured RSS/VmHWM and retention; 50k node cap); raw runs in `2026-12-22-perf-engineer-block060-gates/` (earlier failing/loaded runs retained) |
| [2026-12-22-reviewer-block051.md](2026-12-22-reviewer-block051.md) | Reviewer: Block 0.5.1 Telegram Web round-2 fixes (3 must-fix fixed and re-checked; href-less anchor limitation; no blockers) |
| [2026-12-22-reviewer-block060.md](2026-12-22-reviewer-block060.md) | Reviewer: Block 0.6.0 representation preview (initial must-fix round and re-check: no code must-fix blockers; R-8/related-deadline/R-9/ru-P@5 conditions for acceptance) |
| [2026-12-22-test-engineer-block060-results/](2026-12-22-test-engineer-block060-results/) | Raw data and logs for the Block 0.6.0 representation gates and N2 private-session runs (three runs retained; gates result PARTIAL with R-8 only) |
| [2026-12-23-math-researcher-degtyar-070.md](2026-12-23-math-researcher-degtyar-070.md) | Degtyar backend dissertation analysis, synthesis with the Nekrasov presentation model and gorca 0.7/0.8 integration plan (DEGTYAR-070) |
| [2026-12-23-reviewer-block070.md](2026-12-23-reviewer-block070.md) | Reviewer: Block 0.7.0 content backend (seven must-fix findings; second-pass re-check: all fixed, no residual blocker; CB-7 conditions disclosed) |
| [2026-12-23-test-engineer-block070-results/](2026-12-23-test-engineer-block070-results/) | Raw data and logs for the Block 0.7.0 content-backend gates and private-session runs (final run `gates-20261223T100330Z-u3BRYc`: CB-1..CB-6, CB-8..CB-10 PASS; CB-7 PARTIAL; earlier failing/loaded runs retained) |
| [2026-12-23-architect-block080-plan.md](2026-12-23-architect-block080-plan.md) | Block 0.8.0 design plan: layered contracts, compute layer completion, adaptive experience heuristics, content map and own weights |
| [2026-12-23-asm-simd-engineer-block08b.md](2026-12-23-asm-simd-engineer-block08b.md) | Block 0.8b1 compute kernels: f32 vector/matrix/elementary/top-k kernels, classes, x86 tiers and dispatch |
| [2026-12-23-asm-simd-engineer-block08b2.md](2026-12-23-asm-simd-engineer-block08b2.md) | Block 0.8b2 exact-preserving screening in `gorca-vector`/`gorca-content` and CPU A/B measurements |
| [2026-12-23-reviewer-block080.md](2026-12-23-reviewer-block080.md) | Reviewer: Block 0.8.0 layers/compute/experience/map/weights (must-fix findings, re-check r2: M1/M3/M4/M5/M6 fixed; M2/M7 release staging; R2-1/R2-2 residual findings) |
| [2026-12-23-test-engineer-block080-results/](2026-12-23-test-engineer-block080-results/) | Raw data and logs for the Block 0.8.0 gates (final run `gates-20261223T184002Z-TAZPkX`: LC-G1/G2/G3/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH PASS; LC-G4..G9, CD-B1/bench, nested CB-7 PARTIAL; LC-G7 pack not qualified; earlier failing/loaded runs retained) |
| [2026-12-24-python-engineer-real-corpus-weights.md](2026-12-24-python-engineer-real-corpus-weights.md) | Real-app multilingual corpus collection and `gorca.weights.v1` training pipeline (`train_weights_v2.py`): held-out candidate pack (14/14 strict checks; opt-in, not bundled), limitations and iteration history |
| [addon-platform-architecture.md](addon-platform-architecture.md) | Add-on platform architecture: gap analysis and design |
| [addon-platform-math.md](addon-platform-math.md) | Add-on platform math: composition, latency budgets, versioning, store |
| [addon-platform-security.md](addon-platform-security.md) | Add-on platform: security and stability review |
| [alt-tab-unknown.md](alt-tab-unknown.md) | Alt+Tab and Ctrl+Alt+Tab speak "unknown" (2026-10-16) |
| [b1-adopt-rereview.md](b1-adopt-rereview.md) | Re-review (round 2): B-1 adoption |
| [b1-adopt-review.md](b1-adopt-review.md) | Review: B-1 adoption (focus-window prefetch as default fill policy) |
| [b1-adopt.md](b1-adopt.md) | B-1 adoption: the focus-window prefetch becomes the default fill policy |
| [b5-judgement.md](b5-judgement.md) | B-5 runtime topology: judgement |
| [b5-pilot.md](b5-pilot.md) | B-5 runtime topology: pilot (NON-AUTHORITATIVE) |
| [b5-verdict.md](b5-verdict.md) | B-5 runtime topology: reviewer verdict |
| [capital-indication-verify.md](capital-indication-verify.md) | Capital indication: adversarial review |
| [capital-indication.md](capital-indication.md) | Capital indication: why the pitch was silent, and the independent options |
| [ext-gnome-shell-wasm-data/](ext-gnome-shell-wasm-data/) | Raw data and logs for the report of the same name. |
| [ext-gnome-shell-wasm.md](ext-gnome-shell-wasm.md) | ext-gnome-shell as a WASM component (M5 follow-up) |
| [ext-vte-wasm-data/](ext-vte-wasm-data/) | Raw data and logs for the report of the same name. |
| [ext-vte-wasm.md](ext-vte-wasm.md) | ext-vte as a WASM component (M6 follow-up) |
| [f0-quick-wins.md](f0-quick-wins.md) | F0 quick wins |
| [ff-tabs-urlbar-verify.md](ff-tabs-urlbar-verify.md) | Review: Firefox tab-switch title and address bar (760e460e), 2026-10-17 |
| [ff-tabs-urlbar.md](ff-tabs-urlbar.md) | Firefox tab switch and address bar (2026-10-17) |
| [licence-provenance.md](licence-provenance.md) | Licence provenance audit (pre-publication) |
| [live-keys-swallowed.md](live-keys-swallowed.md) | Live bug: ordinary keys swallowed, gorca speaks the key names (2026-10-14) |
| [m12a-catalogue.md](m12a-catalogue.md) | M12a: message catalogue and localisation sweep |
| [m12a-review.md](m12a-review.md) | M12a review: localisation sweep (message catalogue) |
| [m12a-verify.md](m12a-verify.md) | M12a fix round: verification review |
| [m3-e2-flake.md](m3-e2-flake.md) | M3 E2 flake (`e2_missing`), investigation 2026-10-14 |
| [m3-review.md](m3-review.md) | M3 review: native caret, typing echo, selection, say-all |
| [m3b-m7b-impl.md](m3b-m7b-impl.md) | M3b and M7b implementation report: Firefox fields, browse say-all, layout-aware quick navigation |
| [m3b-m7b-rereview.md](m3b-m7b-rereview.md) | M3b + M7b re-review (round 2) |
| [m3b-m7b-review.md](m3b-m7b-review.md) | M3b + M7b review (Firefox caret/typing echo, browse say-all, layout-aware quick nav) |
| [m4b-followups.md](m4b-followups.md) | M4b follow-ups (N-1 to N-6) |
| [m4b-impl.md](m4b-impl.md) | M4b implementation report: GNOME Shell and desktop polish |
| [m4b-rereview-probes/](m4b-rereview-probes/) | Raw data and logs for the report of the same name. |
| [m4b-rereview.md](m4b-rereview.md) | M4b review, round 2 (fix round) |
| [m4b-review-probes/](m4b-review-probes/) | Raw data and logs for the report of the same name. |
| [m4b-review.md](m4b-review.md) | M4b review, round 1 (GNOME Shell and desktop polish) |
| [m4b-shell-probe-logs/](m4b-shell-probe-logs/) | Raw data and logs for the report of the same name. |
| [m4b-shell-probe.md](m4b-shell-probe.md) | M4b ground truth: what GNOME Shell 48.7 emits over AT-SPI (private headless session) |
| [m5-impl.md](m5-impl.md) | M5 extension host: implementation report |
| [m5-rereview.md](m5-rereview.md) | M5 extension host: adversarial review, round 2 |
| [m5-review.md](m5-review.md) | M5 extension host: adversarial review (r1) |
| [m6-focus-fix-review.md](m6-focus-fix-review.md) | M6 focus fix review (78fa165 / docs 5c99628) |
| [m6-focus-fix.md](m6-focus-fix.md) | M6 focus fix: terminal output after a focus change, before any key |
| [m6-impl.md](m6-impl.md) | M6 implementation report: GNOME Terminal (VTE) |
| [m6-review.md](m6-review.md) | M6 review (GNOME Terminal / VTE), round 1 |
| [m7a-impl.md](m7a-impl.md) | M7a implementation report: browse mode for static pages in Firefox |
| [m7a-rereview.md](m7a-rereview.md) | M7a re-review: Firefox browse mode, round 2 |
| [m7a-review.md](m7a-review.md) | M7a review: Firefox browse mode for static pages |
| [m8-baseline.md](m8-baseline.md) | M8 baseline: NVDA browse-mode parity scenarios against `main` |
| [m8-gaps.md](m8-gaps.md) | M8 gap table: where each baseline root cause stands |
| [m8-impl.md](m8-impl.md) | M8 implementation report: Firefox browse mode at NVDA parity |
| [m8-rereview-probes.patch](m8-rereview-probes.patch) | Probe patch used by the review of the same name. |
| [m8-rereview.md](m8-rereview.md) | M8 review, round 2 (head 14a82da) |
| [m8-review-probes.patch](m8-review-probes.patch) | Probe patch used by the review of the same name. |
| [m8-review.md](m8-review.md) | M8 review, round 1 (Firefox browse mode at NVDA parity) |
| [m8b-impl.md](m8b-impl.md) | M8b: ARIA names, roles, states and descriptions at NVDA parity |
| [m8b-review.md](m8b-review.md) | M8b review: ARIA names, roles, states, descriptions (NVDA parity) |
| [m9-baseline.md](m9-baseline.md) | M9 baseline: Chromium / Chrome against `main` (M8 prep, before any M9 code) |
| [m9-fixround-verify.md](m9-fixround-verify.md) | M9 fix round verification (18df6725..e5becadb) |
| [m9-gate-triage.md](m9-gate-triage.md) | M9 review-fix e2e gate triage (m9r .. m9r4) |
| [m9-impl.md](m9-impl.md) | M9 implementation report: Chromium and Chrome browse mode |
| [m9-review.md](m9-review.md) | M9 review (Chromium/Chrome), round 1 |
| [public-push-prep.md](public-push-prep.md) | Public push preparation (2026-10-17) |
| [punctuation-symbols.md](punctuation-symbols.md) | Punctuation and symbol speech |
| [reader-state-proptest.md](reader-state-proptest.md) | Model-based tests of the Reader's mode and state transitions (2026-10-17) |
| [resource-usage.md](resource-usage.md) | gorca whole-daemon CPU and memory under event storms |
| [review-breaks-echo.md](review-breaks-echo.md) | Review mode left the typing echo broken (the "degraded state") |
| [selection-mapping-math.md](selection-mapping-math.md) | Browse-mode selection mapping: formal model, algorithms, copy spec (2026-10-17) |
| [selection-modes-architecture.md](selection-modes-architecture.md) | Browse-mode selection and copy: two models, one Ctrl+C (2026-10-17) |
| [selection-modes-risks.md](selection-modes-risks.md) | Selection modes (gorca+Shift+F10): adversarial risk review |
| [speech-lane-priority.md](speech-lane-priority.md) | Speech lane: priority-aware slot overwrite |
| [terminal-degraded-state.md](terminal-degraded-state.md) | Degraded terminal / page state: key names spoken, output silent (2026-10-17) |
| [terminal-history-recall.md](terminal-history-recall.md) | Terminal history recall (Up/Down) sometimes silent |
| [terminal-live-review-math.md](terminal-live-review-math.md) | Terminal live review: the math (anchoring, incremental diff, flood speech) |
| [terminal-live-review.md](terminal-live-review.md) | Reviewing a live terminal (flat review while output streams) |
| [terminal-review-anchor-fix.md](terminal-review-anchor-fix.md) | Terminal review anchor fix (ADR-0018 Option A) |
| [terminal-review-anchor-verify.md](terminal-review-anchor-verify.md) | Terminal review anchor fix: adversarial review |
| [terminal-review-stale.md](terminal-review-stale.md) | Terminal flat review reads a stale screen |
| [terminal-stuck-states.md](terminal-stuck-states.md) | Terminal stuck states (found by the state model) |
| [test-hang-fix.md](test-hang-fix.md) | Why `tabbing_through_a_form_is_heard` hung the test binary, and the fail-fast pattern |
| [test-load-robustness.md](test-load-robustness.md) | Load-robust unit and integration tests |
| [wasm-hook-overhead.md](wasm-hook-overhead.md) | wasmtime component-model hook overhead for web quirks (ADR-0008 evidence) |
| [word-nav-fix.md](word-nav-fix.md) | Word navigation fix (Ctrl+Right at word ends) |
