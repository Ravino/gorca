# Phase 3 plan: from a daily driver for the developer to a releasable product for blind users

Status: **Active** (was Proposed 2026-10-16; made Active 2026-12-19). Owner: architect. Decisions taken
from this plan are recorded by the orchestrator in `docs/decisions.md`; the user questions in §9 block the
milestones named there. The working version ladder (0.1 alpha to 1.0 GA) and the progress ledger are in
§1.1; it supersedes the wave order in §5 where they differ.

Inputs: `CLAUDE.md`; `docs/plan/phase-2.md`; `docs/decisions.md` (through 2026-10-16); ADR-0001 (§5.5
identity, §6.5 failure isolation, §8 speech, §10 extensions, §16.3 open questions, §17.2 sign-offs);
ADR-0002 (§13 phased rollout); ADR-0003 (web mirror, §11 browse mode, §21); ADR-0005 (commands, keymap,
settings); ADR-0006 (review); ADR-0007 (text); ADR-0008 (web engine placement + Amendment 1);
`docs/plan/m8-spec.md`; reports `m4b-followups.md`, `m5-review.md`, `m6-impl.md`, `m6-review.md`,
`m8-baseline.md`, `b5-pilot.md`, `2026-10-14-b1-judgement.md`,
`2026-10-16-perf-engineer-k2-loss-under-load.md`, `speech-lane-priority.md`, `ext-gnome-shell-wasm.md`,
`2026-10-12-voicego-audit.md`; `contrib/systemd/gorca.service`; `docs/platform/org.gorca.ShellHelper.md`.

## 0. Goal

Phase 2 made gorca a daily driver **for its developer**: Shell, Terminal, Firefox and (soon) Chromium
read well, the WASM extension host isolates per-app policy, and every user path has an e2e latency
gate. Phase 3 turns that into **a product a blind user who did not build it can install, start, learn,
configure, trust and recover from**, in English and Russian, with speech and braille, on Debian 13 /
GNOME 48. The exit is a closed alpha (§9 Q1), not a public 1.0.

"Releasable" is defined by six properties, each owned by one milestone and gated in §2.1:

| Property | Means for the user | Milestone |
|---|---|---|
| Survives itself | a crash or hang of gorca costs ≤ 2 s of silence, never a lost session; a crash loop hands over to Orca | M11 |
| Speaks their language | every message, role, state and symbol in Russian (and English); mixed-language text in the right voice | M12 |
| Configurable without a text editor | settings app that is itself accessible; pronunciation dictionaries | M13, M14 |
| Reads by touch | braille display with routing keys | M10 |
| Complete where it matters | elements list, find, copy in browse mode; zsh/fish/wide characters in the terminal | M15, M16 |
| Installs, starts, teaches | Debian package, GNOME screen-reader switch, Orca fallback, first-run tutorial, user guide | M17 |

## 1. Starting point (2026-10-16)

Merged on `main`: M1 commands/keymap/settings v0, B-1 hybrid native mirror (focus-window prefetch),
M3/M3b text and caret (native + Gecko), M4a review, M4b Shell/desktop polish with per-process speech
fairness, M5 WASM extension host (`ext-gnome-shell` runs as a WASM component by default), M6 GNOME
Terminal (`ext-vte`, native build), M7a/M7b Firefox browse mode, say-all and auto-read, M8 prep
(318-step NVDA parity harness), speech lane priority-aware slot.

In flight at the time of writing (Phase 2 tail, closed by C0 below): M8 implementation (final fixes),
M9 Chromium (worktree, W2b/W3 and typing probes), B-5 runtime-topology judgement (pilot only,
non-authoritative), `ext-vte` WASM port.

Explicitly deferred out of Phase 2 and therefore candidates here:

| Item | Source | Phase 3 milestone |
|---|---|---|
| Braille (M10) | decisions 2026-10-13, 2026-10-14; ADR-0008 "next free number" | **M10** (ADR-0009) |
| Settings GUI, speech dictionaries UI | phase-2 Q7, §3 "Out of Phase 2" | M13, M14 |
| Elements list, find, clipboard/copy in browse mode | m8-spec §3.11–3.12, D-3, §8 Q3 | M15 |
| zsh/fish/wide chars, 8 h terminal soak | decisions 2026-10-15/16 (M6 follow-ups) | M16 |
| Extension settings persistence (`ProtectSystem=strict`) | decision 2026-10-16 (ext-gnome-shell WASM) | M11 (StateDirectory), M18 (API) |
| `disabled_quirks` switch (ADR-0008) | decision 2026-10-15/16 | C0 |
| Crash reporting, telemetry-free diagnostics, config migration | user brief | M11 |
| Localisation (Russian UI/messages) | user brief; all strings are English literals today (`gorca-core/src/commands/info.rs` etc.) | M12 |
| Packaging, autostart, onboarding, Orca coexistence, tutorial | user brief; dev unit hard-codes `<repo>/target` | M17 |
| Third-party extension SDK and docs | user brief; WIT 0.1 (ADR-0008 Amendment 1) | M18 |
| Newton connector | R5, ADR-0001 §5.7, N-1…N-4 | M19 (readiness only) |
| voicego deep improvement | decision 2026-10-14 ("separate effort after Phase 2") | track **V** |
| Upstreaming (Mutter 48.7 stuck modifier, at-spi2-core, Chromium `IsEnabled`) | decisions 2026-10-14, ADR-0001 §5.5 | track **U** |
| ADR-0002 perception beyond scaffolding | phase-2 Q6 | stretch **MP** (phases 1–2 only) |
| Unified editing navigation (user request 2026-10-17): one caret/word/character/line model and speech, as in the terminal, for GTK entries/textviews, gedit, GNOME Text Editor, web editables and the terminal | shared presenter + per-toolkit quirk data; e2e matrix per toolkit | M11 (wave 1); **done 2026-10-17**: `docs/reports/unified-editing.md`, checklist `docs/plan/checklists/editors.md` |
| Verbosity levels and profiles: NVDA-style detail toggles per role/state, per-app profiles | settings + command toggles | **M14a** (design: `docs/plan/phase-3-features.md` §3) |
| NVDA-derived features (user request 2026-10-17): lock key announcements (Caps/Num/Scroll Lock), input help (gorca+1), speech history and copy last utterance, formatting info (gorca+F), indentation reporting by speech/tone, sleep mode per app, per-app configuration profiles, spell phonetically (double press), date/time and battery/status commands, review-cursor follow toggles | commands + settings; e2e per command | F0 / M12a / M13 / M14a / M15a (ranked and placed in `docs/plan/phase-3-features.md` §8, §12) |
| Flat review, object navigation and mouse routing everywhere at NVDA parity (user request 2026-10-17), with seams for later graph/vector navigation | review line sources, ShellHelper virtual pointer, parity matrix R4 | **M21** (`docs/plan/phase-3-features.md` §9, §10) |
| Text editors: gedit and GNOME Text Editor (baseline app scope, user request 2026-10-16) | e2e scenarios for editing, word/line/paragraph navigation, selection, find/replace, tabs; user checklist | M11 (wave 1); **baseline done 2026-10-17** (gaps: Text Editor find bar, tab names; see the report) |
| LibreOffice and other apps | CLAUDE.md "later" | Phase 4 (§10) |

### 1.1 Progress ledger and version ladder (2026-12-25)

The roadmap report `docs/reports/2026-12-18-architect-anamnesis-roadmap.md` was accepted as the working
version ladder: 0.1 alpha (Phase 2 close-out + M11 + packaging slice), 0.2, 0.3, 0.4, 0.5, 0.6 (may slip),
0.9 release candidate, 1.0 GA. Every version maps to existing milestones; the wave order in §5 is
historical where it disagrees. Owner decisions of 2026-12-18/19 are in `docs/decisions.md`.
References to `bench/`, `refs/` and `research/` elsewhere in this plan are historical: the offload
was dropped on 2026-12-19 and those directories are no longer kept in the repository tree.

Milestone status after the 2026-12-19/22 work (Block 4, Block 6/7 fixes, Block 8 and R3..R8 review
fixes, M11, M13 arms A–C, M14 S-0..S-7, M15a S-1..S-6, M15 S-7..S-10, M21 S-11..S-17, parity
harness move to `tests/parity`, M23-0 fact runtime, X-5/X-6 secrets, M16 corpus, M17 install slice,
ADR-0029 implementation, Block 0.3.0–0.3.2 plugin SDK preview and application scopes, M10 braille
0.4.0–0.4.2, M19 AccessKit connector 0.5.0–0.5.1, Block 0.6 representation preview 0.6a–0.6d
released in 0.6.0 with ADR-0036 Accepted (r1.2), Block 0.7 content backend 0.7a–0.7c/0.7e
released in 0.7.0 (ADR-0037 Accepted r2, reviewer re-check all must-fix fixed, CB-7 partial),
Block 0.8.0 adaptive layers/compute layer/experience/SOM map/own weights pack 0.8a–0.8f
implemented and released in 0.8.0 with 0.8g docs synced after the must-fix round and final gate
run `gates-20261223T184002Z-TAZPkX` (PARTIAL; LC-G7 held-out quality gate failed, bundled pack
non-qualified, portable CB-6 100k disclosed; ADR-0038 and ADR-0039 Accepted r1 with as-built
notes; reviewer re-check completed, M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging,
R2-1 fixed, R2-2 disclosed); Block 0.9.0 RC slices 0.9a–0.9c (GRU model/experience map/full
Map/learned v2/grouped Related/gist/plugin hints), 0.9d0 fixes, 0.9d1 Debian packaging + apt
staging, 0.9d2 takeover + Orca import, 0.9d3 onboarding/docs and 0.9d5 study protocol are
released as `v0.9.0` (2026-12-24) with ADR-0012/0020 Accepted r2 and as-built notes; patch
`v0.9.1` (2026-12-24) fixes the 0.9.0 CI source-package/timing-test failures and splits CI/CD
without runtime/schema/default/CLI changes (`v0.9.0` assets immutable; see
`docs/release/0.9.1-rc-notes.md`); patch `v0.9.2` (2026-12-24) fixes the Cargo 1.99 offline
boolean that was the only failure on the `v0.9.1` tag source-package job (`v0.9.0`/`v0.9.1`
assets immutable; see `docs/release/0.9.2-rc-notes.md`); patch `v0.9.3` (2026-12-24) fixes the
`v0.9.2` tag testkit wait and apt-repo container shell issues plus the `gorca-fact-api` slice
flake (`v0.9.0`–`v0.9.2` assets immutable; see `docs/release/0.9.3-rc-notes.md`); release `v0.10.0`
(2026-12-25) is the quick-win batch "works out of the box everywhere": universal representation
coverage/cache for native apps/terminal/desktop with stale-while-rebuild, schema 13 defaults-on
for the implemented preview layers/plugins/vactions/synthetic structures with kill-switches and
safe mode, all 38 planned NVDA M7 quick-nav/info commands plus `gorca.quit` (356 commands, 355
implemented / 1 planned `debug.explain_last` release-only), Telegram Web selection/checkbox/menu/
link fixes and pin `7f5de7e5…`, W-1 plugin Check/selection/ActionClass items with W-0
measurements, and ADR-0040 Proposed (generic web activation; W-2/W-3 roadmap). Reviewer re-check
accepted the batch (all 6 must-fix fixed, no blocker); schema 13; see
`docs/release/0.10.0-rc-notes.md`; patch `v0.10.1` (2026-12-25) is a test-only fix-forward
over immutable 0.10.0 (X-6 privacy-epoch assertion tolerates multi-step publication under the
200 µs fuse budget; secret-only `whereami` golden re-verified; no runtime changes; see
`docs/release/0.10.1-rc-notes.md`); **RC evidence run `rc-gates-20261224T152230Z-reUT6s` is
PARTIAL (13 PASS / 5 PARTIAL / 0 FAIL)**; `0.11.0` (released 2026-12-25) wires W-2 Web Bridge through the source-neutral `Activate` ladder (first-party
`gorca-web` extension assets, `gorca-webbridge` native host and daemon actor, `gorca webbridge
install|uninstall|status`, required first-party T2 `web-events` grant for `activate` steps/
effects and bridge dispatch, up to eight concurrent bridge connections, native/non-web
activation privacy fixed, `state`/`children`/`focus-or-window`/`any` verify kinds, schema 14
`[webbridge] enabled = false` with stamp-only 13→14 migration), WIT 0.12 / manifest 4
with `activate` and the third `Checkable` synthetic leaf (`show = checkbox`, Telegram Web
selection checkbox, ADR-0028 r5 / ADR-0029 r2 / ADR-0040 r2; Telegram pin `d746a1b5…`), terminal/desktop representation
fixes (`browse.map` in focus, native/desktop/terminal fallback, X-7 terminal privacy wording),
and the optional `gorca-webbridge` Debian package (six binary packages in 0.11.0; 0.10.1
remains five) and portable host/extension assets (W-2a emulator E2E not rerun after the
must-fix round; reviewer re-check fixed all four must-fix findings);
by the owner decision of 2026-12-24 **0.9d4 (72 h soak + security/licence audit incl. legal
`LICENSE-EXCEPTION` review) is moved to the backlog and excluded from 0.9.0 acceptance** (see
`docs/plan/checklists/0.9.0.md`);
commits
`a17ab7b4`, `dc8b628d`, `b075f934`, `07312045`, `5f8ceb23`, `d013332b`, `9247eec6`, `962d411a`,
`c510dc9f`, `464852a3`, `06584128`, `42404f17`, `d9f348e8`, `8a3303cd`, `73109d73`, `4cbd3c96`,
`c90a5cee`, `98c6b270`, `0024a7ad`):

| Milestone | Status | Evidence / notes |
|---|---|---|
| M1 commands/keymap/settings | Done | `gorca-core/src/commands`, ADR-0005; acceptance m1 PASS |
| M2 mirror / B-1 | Done | `gorca-mirror`; B-1 judged, hybrid arm adopted |
| M3 text/caret/echo | Done | ADR-0007; unified editing report 2026-10-17 |
| M4a/M4b review + Shell | Done | ADR-0006; `ext-gnome-shell`; acceptance m4 PASS |
| M5 extension host | Done | ADR-0008; `gorca-ext-host`; `gorca:ext` 0.5.0 adds the `chooser` export (0.4.0 superseded by the pre-1.0 clean bump, ADR-0026) |
| M6 GNOME Terminal | Done, follow-ups open | `ext-vte`; acceptance m6 PASS; 8 h soak deferred (2026-12-19) |
| M7/M8 Firefox browse + parity | Done | B-6/B-7 web mirror; m7/m8 PASS |
| M9 Chromium | Done | m9 m7 PASS; M8-FL/FLS fixed on `main` (`eb6edfbf`) and verified 2026-12-19 |
| C0 Phase 2 close-out | Closed 2026-12-19 without the 8 h soak | 10/12 acceptance steps passed 2026-10-18; Chromium flat review, b1 harness L4/fidelity, release clippy and C1hs diagnostics landed in the close-out round; 8 h/72 h soaks deferred |
| F0 quick wins | Done | lock keys, capital pitch, speech history, battery, sleep (`docs/reports/f0-quick-wins.md`) |
| M12a catalogue | Done | `gorca-i18n`, 664 messages en+ru, `xtask strings` |
| M14a profiles | Mostly done (P1–P8) | `gorca-config::profiles`; P7–P8 added site triggers, extension schemas and `browse.mode_default`; open: exe/desktop_id and window-title inputs, `settings.explain_current`, PC-4 |
| M22 semantic model | Closed on `main` | ADR-0022; epoch closed 2026-10-25, legacy removed, `xtask legacy` rule 12 |
| M18a plugin model | Partial (M18a-0..5; 12a–12g + 2026-12-21 review and r2/r3 fixes; 12h deferred) | Plugin host, SPS, placement, idle lease, telegram-web, third-party site and application plugins install/trust, SDK (`gorca plugin sdk/new/build`), system-scopes package and MV-9, app scopes with evidence, opaque Document/DocumentWeb/Iframe boundaries, fail-closed pre-upsert opacity and parent-absent ancestry, AccessibleId across fetch paths/cache dumps with bounded dump enrichment, independent graces, partial LIGHT row-attr preservation and stale row-attr/`dom_id` invalidation, document/peer boundaries and watch role/accessible-id, terminal fail-closed; WIT 0.11 live at `wit/gorca-ext-0.11/` (0.11.0: WIT 0.12 at `wit/gorca-ext-0.12/`, manifest 4); pre-terminal T3 window, helper desktop wire, G-25 keypress latency, startup adoption open; plugins on by default from schema 13; SPS not default |
| ADR-0025 mouse | Done | mouse guide; QM-1 open |
| ADR-0027 CPU dispatch | Partial | CD-0, CD-1, CD-2 first 3 kernels, daemon/plugin wiring; CD-P, cache key CD-W, CD-B1 open |
| ADR-0030 list positions | Done (LP-a..LP-c) | `gorca-doc` setrank, `gorca-present::position`; LP-c adds WIT `extent`, plugin `setpos` refusal, verdict memo, RL-3/RL-4; browse-mode `always` deferred |
| ADR-0031 third-party plugins | Partial (12a–12g + r1–r3 review fixes; 12h deferred) | site and application plugins + `gorca plugin` CLI + SDK/new/build; system-scopes K0 data package and MV-9; QL-10/11 applied, application document/peer boundaries, pre-upsert opacity, parent-absent fail-closed ancestry, AccessibleId fetch/cache wiring with bounded dump lookups, independent graces, partial LIGHT preservation and stale row-attr/`dom_id` invalidation, terminal fail-closed fixed 2026-12-21; 12h deferred by owner (pre-terminal T3 residual documented); startup residency adoption and helper desktop wire still open |
| ADR-0032 input policy | Partial (IP-1..IP-3, WIT 0.11 live) | manifest v3, `NodePolicy`, `PassIndex`, active pass; IP-3 persistent `[[input.profile]]` + `gorca input` CLI (unit/storage; G-P3..G-P5 e2e, G-P8 open); WIT 0.11 live at `wit/gorca-ext-0.11/` (0.11.0: WIT 0.12 adds `activate`); hover, keys, R-1 open |
| ADR-0033 audio cues | Done on speech-dispatcher | `SpeechCmd::Cue`/`CueSink`; S-1..S-3 fixed and measured (cue queue delay 1801.6 ms median → 2.9 ms); voicego `SOUND_THEME` proposal unimplemented |
| M10 braille | Done, real-display hardware check open (0.4a–0.4d; ADR-0009 Accepted) | `gorca-braille` pure crate (cells, regions, routes, layout, cursor/selection/status cells, liblouis table registry, protocol codec, state machines); `gorca-braille-brlapi` supervising client (`BrailleOut`, latest-wins) and host-glibc `gorca-braille-helper` sidecar (dlopen libbrlapi 0.8 / liblouis 3.33, client-side `lou_translate`, watchdog, `ignoreAllKeys` + explicit `acceptKeys`, reconnect 50→500 ms); Reader renders focus/window/change, caret line, review/browse, chooser/prompt, where-am-I and notices from `PresIr`/line models, `Redacted` only (secret fields/private windows → hidden marker, no routes), never blocks speech; ADR-0009 §6.6 latest-wins immediate braille focus/caret with 2 ms trailing coalescer; seven `braille.*` commands and `brl+` chords with per-driver keymap layers; schema 8 `[braille]` + `report.braille`; en/ru catalogs; virtual `vr` harness 14/14; final run #3 B1 focus p99 3.83 ms / caret 4.08 ms ≤5 ms target, B2 gorca-side 0.733 ms, B3 L1 Δp99 −0.280 ms, reconnect max 1.025 s (run #1 pre-§6.6 6.49/7.28 ms kept); residual visual-only R-1 cross-kind same-node Show race; real-display checklist `docs/plan/checklists/braille.md` is the M20 hardware gate; Q-B1..Q-B10 follow proposed defaults. Reports: `docs/reports/2026-12-21-architect-block040-braille.md`, `-reviewer-block040.md`, `-perf-engineer-block040-b3.md` (+ `-results/`) |
| M11 hardening | Done (ADR-0013 Proposed) | S-1..S-8: `gorca-diag` redacted bundle, schema v2 migration, state layout/safe mode, sd_notify watchdog/crash reports, systemd units + `gorca-fallback`, harness; final release harness 11 PASS/0 FAIL/0 SKIP (H3 real plugin trap, H6 `reset-failed`); M2 load-sensitive residual documented; review must-fixes fixed |
| M12 localisation proper | Mostly done | M12a catalogue + per-segment voice switching by `lang`/script (`gorca-speech/src/lang.rs`); settings diagnostics remain with M14 |
| M13 speech completeness | Done except S-8 (ADR-0017 Proposed) | arms A/B/C landed: S-1..S-7 dictionary engine, symbol tables, pipeline/Reader/CLI, `gorca dict`, 69 cue ids/WAVs plus `actions`/`confirm`; Block 4/6 review must-fixes and should-fixes landed (D2 order, S2 scoping, U+FFFC object-only text for every `How`, read cap); S-8 benches/e2e and the SSIP cue CU-2 exception/owner decision remain |
| M14 settings app | Done except S-8 (ADR-0011 Proposed) | S-0 activation spike + ShellHelper v3 `ActivateApp`; S-6 `gorca-settings` GTK4/libadwaita Python app (19 pages); S-1..S-5/S-7 landed: config schema 4 (`extensions.disabled`), `org.gorca.Control1` server (8 interfaces, peer credentials, limits, safe mode), Reader control path and silent reloads, content edits (keymap/dict/symbols), speech viewer and voices, `gorca ctl`, `gorca settings`/`settings.open`; e2e protocol 181 PASS, GUI render/ru/keyboard/safe-mode/activation pass; Q1 Python/PyGObject, Q2 `gorca+ctrl+comma` provisional; open: real ShellHelper/activation allow-list on the live session, file-dialog GUI selection BLOCKED headless, `Dirty` omits created profiles, BUG-5..8 fixed; S-8 (review/acceptance) pending |
| M15a chooser/prompt | Done (S-1..S-6; ADR-0034 Proposed) | S-1 mode/lane/keymap contract, S-2 chooser/prompt engine with command/history sources, S-3 schema 5 (`report.*`, `review.*`, `browse.selection_model`, `[keymap.chooser]`/`[keymap.prompt]`), S-4 extension chooser sources + notification history (`ext-gnome-shell`), S-5 ShellHelper v4 clipboard, S-6 acceptance (35/35 rows on final tree; closed with the M15 S-10 final acceptance, see below); WIT `gorca:ext@0.5.0` `chooser` export; remaining minor: notification `MoveTo` app-name mismatch no-op, extension own-copy detector, prompt-specific abort wording, `Commands.Bind` unknown-command validation, some review nits |
| M15 browse completeness | Done (S-7..S-10; ADR-0034 Proposed) | S-7 folded find index/find flow (NFC + case fold, `ё`→`е`, wrap once, F3, X-11 line filter, history), S-8 elements list (lazy filter, W4), S-9 virtual selection with `CopyProjection`, one clipboard sink queue and `info.clipboard` (sensitive, bounded; ShellHelper v4 `clipboard` cap wired), S-10 final acceptance on `962d411a`: M8-EL 7/7 in Firefox and Chromium (`EL.find.go` 1.4 ms), M8-RD 26/26 each, W4 p99 43.2 µs, W5 warm p99 1.016 ms next / 1.011 ms prev (100k), W6 private-Shell sink p99 24.8 ms, CH4 full canary sweep PASS incl. X-5 and X-6, CH5 10k read p99 2.6 ms / 4 MiB 64.7 ms, SM-3 200/200, SM-7 PASS, 0 SKIP rows. Remaining gaps: `RD.sa.stop` Firefox P0 flake (1/5 under load, kept); full e2e-m8 corpus and baseline xfails not rerun; live allow-list `clipboard` cap and a combined real-Shell + browser run owner-side; SM-6 uses a Shell AT-SPI node walk (not pixels); S-6 CH1 sync 10k p99 2.653 ms above the 2 ms target under the 5 ms ceiling. Reports: `docs/reports/2026-12-21-test-engineer-m15-s10-final.md`, `-rust-engineer-m15-s7.md`, `-s9a.md`, `-web-engineer-m15-s8.md`, `-lpe-m15-s9b.md` |
| M21 review everywhere | In progress (S-11..S-17 landed, S-17 acceptance fixes in `8a3303cd`, final S-17 acceptance on clean `8a3303cd` and R9 fixes in `73109d73`; S-18 acceptance pending; ADR-0035 Proposed) | S-11 core types and model interface (`ReviewNode`, `ReviewKind::Document`, `ZoneTarget`, `ReviewLines`, `ReviewModel`, lazy `DocRead`, three-kind mode cycle); S-12 lazy document review and document object nav across `WebJoin`; S-13 `Text` line source over a 64-line `AtOffset` window; S-14 M4b completion, desktop root, copy marks; S-15 pointer integration per kind/source (no new helper method/cap); S-16 GV-1..GV-5 `gorca-graph` crate, `StablePath`, `NodeFeatures`, CSR `GraphSnapshot`, `ReviewMsg::JumpTo`, `gorca debug graph-export`; S-17 parity matrix + acceptance fixes, parity harness now in `tests/parity`. Final S-17 acceptance on clean `8a3303cd` (private sessions, powersave): R1 p99 2.143 µs, R2 Document p99 199.725 µs / Text 373 ns, R3 `mouse.left_click` 6.03 ms wall (`review.activate` 295.01 ms wall including the harness chord), G1 10k median 2.404 / p99 3.115 ms and 100k median 22.465 / p99 23.511 ms (synthetic bench), G2 recall 96.7% (385/398), G3 two CLI exports byte-equal 2601 B with X-5 desktop all redacted, G4 p99 0.0007/0.0033 ms, CH4 clean, helper world 17/17, GTK3 64/64, GTK4 64/64, Firefox 44/44, Chromium 44/44, S-17 baseline Shell 20/22 (`hide overview` harness step, `caret_where`) and VTE 18/21 (`cur_line`, `caret_where`, `copy_mark`) — closed by the 0.2.0 follow-up at Shell 22/22 and VTE 21/21 — Qt5 blocked by the Qt 5.15.15 a11y-bus registration race (V-Q1 unmeasured), Electron absent; workspace lib dev 4030 passed; the release-only `chooser_prompt` test failure is fixed (143 commands plus the debug-only one). R9 review (`8a3303cd`) fixes in `73109d73`: R9-M1 cached plaintext fail-closed on `Miss`/`Gone`, R9-M2 exact `i32::MAX` wire offsets, R9-S1 10 s identity retry budget, R9-S4 pointer surface merge; R9-S3 `r4_run.py` writes `say_all_on_load = false` for Chromium only (Firefox 44/44 and helper 17/17 rerun without it). R10 review (`980d3d15`): R10-M1 Gecko phantom-expanded `Text` line widths count characters of the wire string, R10-S2 wire offsets clamp to `WIRE_MAX = i32::MAX - 2` (`SetCaret`, `target_rect`, `GetAttributeRun`, core `MAX_LINE_OFFSET`), R10-S3 forward/leading zero-width blanks and say-all over interior GTK4 blanks, R10-S4 `pointer_surfaces` merge regression test. R10-S5 recheck on clean `980d3d15` (`docs/reports/2026-12-21-test-engineer-r10-recheck.md`, results in `...-r10-recheck-results/`): GTK4 64/64, Firefox 44/44, Chromium 44/44 (Chromium-only `say_all_on_load = false`), helper 17/17 (`mouse.left_click` 4.62 ms, secret clean), release R10 regressions 14/14 core + 2/2 connector, live Gecko astral probe PASS (terminator-free `LINE` range width 4); first-speech p50 43 ms / p95 85 ms (`powersave`). Open: S-18 acceptance; live GTK4 interior blank replies unprobed (R10-S3); R10-S4 runtime test not rerun in the recheck (unit-covered); desktop pointer surface caps (64 surfaces / 256 scanned children per app root); `graph_export` existing-output mode-600 tightening minor open; Block 0.2.0 follow-up closes Shell 22/22 and VTE 21/21 (private sessions, committed in `f76d9637`/`18184b4d`); Qt5 blocked by the Qt 5.15.15 a11y-bus registration race, Electron absent; live graph-export source still a fixture seam; owner confirmation of persistent vs per-run StablePath key; cross-node X-11 stream semantics pending architect confirmation; terminal copy/lookback fail-closed (R8-S2/S4) landed in 0.2.0, owner/ADR acceptance still open; AT-SPI connector never sets `pid_is_proxy`; terminal row/column mapping uses the visible-line grid; R4-4, R4-7, R5-9 (`DocCtl::SensitiveChanged` `try_send` drop), R5-10 (Text `search_surface` local indices) and R8-S6 carried items open. Reports: `docs/reports/2026-12-21-rust-engineer-m21-s11.md`, `-s13.md`, `-s14.md`, `-s16.md`, `-s17-fixes.md`, `-r9-fixes.md`, `-r10-fixes.md`, `-release-chooser-test.md`, `2026-12-21-web-engineer-m21-s12.md`, `2026-12-21-lpe-m21-s15.md`, `-s17-helper-fixes.md`, `2026-12-21-test-engineer-m21-s17.md`, `-s17-final.md`, `-r10-recheck.md`, `-parity-harness-move.md`, `2026-12-21-reviewer-r5.md`..`-r10.md` |
| M16 terminal completeness | Partial (corpus + fixes) | zsh/fish/bash/wide-char corpus: 15/15 scenarios, 94/94 VTE checks; 6 product gaps fixed in `ext-vte`, 8 gap tests un-ignored; system packages zsh 5.9, fish 4.0.2, zsh-autosuggestions 0.7.1; V4 daemon e2e and TUI items open; 8 h soak deferred (owner) |
| M17 distribution | Partial (0.9.0 released as `v0.9.0`, 2026-12-24) | 0.9d1 Debian packages (five packages), offline source package, two-clean-build `.deb` equality, `verify-debs.sh`, apt staging with throwaway key/wrong-key failure, CI tag-gated `debian-source`/`debian-binary`/`lint`/`apt-repo` jobs; Lintian 2.122 passed locally (`--fail-on error`, warnings only), **piuparts not run** and owner key ceremony/signed `apt-repo` publication pending; `.deb`s/source package/unsigned apt staging attached to the 0.9.0 release. 0.9d2 P-15 verification, dpkg-divert takeover dispatcher + per-user marker, reversible Orca restore on uninstall, read-only Orca 48.1 JSON import (18 checks). 0.9d3 onboarding runtime (`onboarding.toml` state/choices, trigger matrix, chooser/practice/import/what's-new, Escape skip/resume) and docs landed; CLI `gorca tutorial`/`onboarding start|reset|status`/`help`/`doctor` and commands `onboarding.start|reset|status` (table 356: 317 implemented/39 planned) are in `gorca --help` and gated. Portable install from earlier releases unchanged; no GNOME Shell 49 verification; live takeover remains owner-only. |
| M18 SDK preview | Partial (plugin SDK preview landed) | Extension WIT `gorca:ext@0.5.0` (chooser export); plugin WIT 0.11 live at `wit/gorca-ext-0.11/` (0.11.0: WIT 0.12 / manifest 4 at `wit/gorca-ext-0.12/`); `gorca plugin sdk` emits WIT, schema, licenses, codes and guide; `new`/`build` scaffold and package; `docs/guide/writing-a-plugin.md`; ADR-0028 vactions and ADR-0029 synthetic nodes slices |
| M19 Newton | Done in 0.5.0 (0.5a–0.5d and review fixes released 2026-12-22; M19-1..M19-12 gates pass; ADR-0014 Accepted 2026-12-22) | AccessKit-tree connector beside AT-SPI: pure `gorca-sem-accesskit` (contract v1, validation/diff, mapping, `accesskit` profile), `gorca-connector-accesskit` (in-process channel + same-uid AF_UNIX GAK1 JSON transport, sessions, local queries, actions), shared `gorca-identity`; ADR-0024 primary source (`ACCESSKIT_SOURCE` slot 1, explain label `accesskit`); core registrar dedupe on verified `(pid, start)` with `sources.prefer` (`"atspi"` default, preemption, unverified preferred-only); schema 9 `[sources]` Base privacy restart keys; fail-closed X-1/X-5/X-6/X-10 (web-engine claims refused); testkit producer, acceptance tests and private-session N2 tests (`tests/harness/accesskit/run_n2.sh`); docs `docs/user-guide/sources.md` and regenerated `docs/config-reference.md`. Live Newton (Wayland/D-Bus) remains out of scope; no upstream `accesskit` dependency; node-level fusion deferred. Report: `docs/reports/2026-12-21-architect-block050.md` |
| M20 RC / closed alpha | Partial (0.9.0 released as `v0.9.0`, 2026-12-24) | portable release pipeline and GitHub Releases through `v0.9.0`; 0.9.0 adds 0.9a–0.9c/0.9d0–0.9d3/0.9d5, Debian packaging/source package/unsigned apt staging, takeover/Orca import, docs and study protocol; final RC evidence `rc-gates-20261224T152230Z-reUT6s` PARTIAL (13 PASS / 5 PARTIAL / 0 FAIL); piuparts unrun, owner apt key ceremony pending, GNOME Shell 49 unverified; owner decision 2026-12-24 moved 0.9d4 (72 h soak + security/licence audit incl. legal `LICENSE-EXCEPTION` review) to the backlog and out of 0.9.0; real-display braille checklist and cohort onboarding remain open |
| ADR-0028 virtual actions | Partial (implementation landed; Block 6 and Block 0.2.0 fixes; r5 virtual checkable in 0.11.0) | WIT 0.11 `vactions` live (0.11.0: WIT 0.12 adds `activate` and `show-as.checkbox`, manifest 4); manifest v3 rows, model side table, actions menu, executor, report fields, telegram-web actions; grants/consent, secret-target and confirmation-expiry fixes; 2026-12-21 committed in `f76d9637`/`18184b4d`: virtual buttons as browse/elements/object-nav stops under the gate (review activation and elements-list confirmation fixed), L3 `ActionOrigin`/popup follow/return and hidden-popup closure, pointer `Aim::At`/`Aim::Outside` geometry (visible-rect clipping, strip/hit tests) incl. Telegram `reply` `aim=outside` manifest resolution, whole-token class await matching; open: keys injection (`UnavailableInjector`, helper v3 cap), connector L1 merging, `aria-actions`/AccessKit custom actions, `actions.perform`, L4 menu on chooser engine, live Telegram scenario. Reports: `docs/reports/2026-12-21-rust-engineer-block020-vactions-remaining.md`, `docs/reports/2026-12-21-reviewer-block020.md`, `docs/reports/2026-12-21-rust-engineer-block020-review-fixes.md` |
| ADR-0029 synthetic nodes | Implementation landed, gaps open (ADR-0029 Proposed; r2 third kind `Checkable` in 0.11.0) | WebDoc-first: `gorca-model::synth` containers/buttons with bounds, manifest `[[vgroup]]` v3 and WIT 0.11 `structure::Host` offer/withdraw (0.11.0: WIT 0.12 / manifest 4 `show = checkbox` `Checkable` leaf, read-only host state mirror, 300 ms verified activation), bridge resolution (T2/T3 taint, contiguity, nesting, secret/opaque, per-owner cross-parent 64 bound, ancestry depth), translator pass, `[plugins] synthetic` and `report.synthetic_structure` (default OFF, live toggle + dissolve), `report.synthetic_structure_toggle`, Telegram manifest SN-TG1; virtual buttons as browse/elements/object-nav stops with hidden-line/count filtering (2026-12-21); gaps: `explain` attribution, rebuilt guest-WASM group fixture, SN-TG1 live fixture, SM metrics, L3 popup follow/return for actions (generic core `ActionOrigin` landed 2026-12-21) |
| ADR-0002 X-5/X-6/X-10 secrets | Implemented (schema 6; schema 7 adds plugin notices) | X-5 `[security] sensitive_apps` denylist (base privacy key, editable in safe mode; matched on app name, toolkit and verified executable) marks snapshots, fetch replies, fused and document records secret; X-6 modal prompt subtree (incl. verified-Shell `Dialog`/nested-`Window` shapes) marked secret at fetch and fusion; R4..R8 reviews closed residual leaks (placeholder `Appeared` provisional release, pre-`Appeared` modal snapshots, deep ancestry scans, cross-node X-11 graph paths); CH4 X-5/X-6 canary gates PASS in S-10 final and S-17 overlay. X-10 private/incognito browser windows implemented 2026-12-21 in the web document source layer (Firefox non-localized chrome markers/title suffix; Chromium title shape/localized chrome labels; bounded 80 ms probe / 100 ms first-content wait / 3 retries fail-open; document and app window-frame subtrees marked secret sticky; direct-fetch guards; X-6 gap-fallback exclusion; no config key), no browser product fix needed for R4 `caret_where` (`no location` accepted per ADR-0035 §2.7) or R10 (fixed in `980d3d15`). Reports: `docs/reports/2026-12-21-web-engineer-x10-private-and-browser-fixes.md`, `docs/reports/2026-12-21-rust-engineer-x5-sensitive-apps.md`, `-test-engineer-m15-s10-final.md`, `-r4-fixes.md`..`-r7-fixes.md`, `-wasm-engineer-r8-graph-fixes.md` |
| ADR-0024 fact runtime (M23-0) | Implementation landed; wired into core/daemon in `52ab413d`/`f76d9637` (ADR-0024 Proposed) | `gorca-fact-api` runtime: per-writer `FactPort` coalescing/token bucket/caps, scope router, `SourceRuntime` with epoch join, admission slices ≤ 50 µs, priority pump, parked anchors, TTL wheel, grant policy, redacted metrics, `ScriptedSource` fixture and plugin-host grant bridge; unit/integration/fault tests and M-14..M-16 `m23_bench`; R2/R3 fixes wide quarantine per stable identity, fail-closed `process_fact`, bounded tombstones. Core wiring (`gorca-core/src/fact_runtime.rs`): shared `FactEngine`/per-writer `FactRuntime`, app/doc writer pumps and `RuntimeEvent` apply (TTL/epoch/revoke/quarantine/detach/release), writer rebuild restore, reset/close/shutdown cleanup, plugin S4 facts via `FactPort` (S1 computed direct), daemon effective `fact_grant` mapping/safe mode and diagnostics counters; core/fact-api tests and fault injection. Combined runtime B-FUSE and release K2 A/B are in `docs/reports/2026-12-21-wasm-engineer-m23-0-core-wiring.md`. Open: combined M-14 p99 budget under loaded host (offer+slice/admitted 3.22 µs p99; slice wall p99 6.09 µs), quiet-host B-FUSE/M-14 rerun, M-16 100k equivalence, sustained-flood quiet-window behaviour, M23 browser-bus registration. Reports: `docs/reports/2026-12-21-wasm-engineer-m23-0-fact-runtime.md`, `-r2-fixes.md`, `-r3-tombstone.md`, `2026-12-21-wasm-engineer-m23-0-core-wiring.md` |
| ADR-0034 / ADR-0035 | Proposed (design complete; M15a + M15 + M21 S-11..S-17 implemented) | ADR-0034 r1.1 (chooser WIT export shipped; M15 S-7..S-10 landed and M15 closure stands; owner QS-1..QS-3/QF-5 pending); ADR-0035 r1 (S-11..S-17 landed, S-17 fixes and graph privacy in `d9f348e8`/`8a3303cd`; S-18 acceptance and owner StablePath key split pending; cross-node X-11 semantics pending architect confirmation); Block 7 plan `docs/reports/2026-12-20-architect-m15-m21-plan.md` |
| Block 0.6 representation preview (ADR-0036) | Implemented and released in 0.6.0 (0.6a–0.6d); ADR-0036 Accepted (r1.2) with as-built notes | 0.6a `gorca-represent` pure fixed-point field math (fixed-denominator φ, per-mille/Frac16, `req.v1`/`wt.v1`/`field.v1`, A1 enumeration + A2 oracle, alternative precompute, `D(A)`, deterministic `gorca.field.v1` JSONL) with Python reference and goldens; 0.6b core representation worker/cache (absolute deadlines, supervised restart, 32 MiB LRU), `info.coverage`/`browse.coverage_list`/`browse.coverage_alternative`, `ChooserEffect::JumpTo` + `TAG_REPRESENT`, `RuntimeGate::{Preview,Related,Summaries}`, schema 10 `[experimental]` (`representation`/`related`/`summaries`/`map_surface`, Base privacy restart, safe mode off, stamp-only 9→10 migration), no default bindings, `gorca debug field-export --fixture`; 0.6c `gorca-vector` (`ExactF32`) + `gorca-features` (keyed HMAC-SHA-256 fallback for Q-3 because `blake3` is absent from the lock/cache, RAM session key, `HashNgramV1` text D=256/structure D=64, 96 MiB logical LRU store, eligibility before key) and `browse.related`; 0.6d docs and evidence. R-1..R-5, R-6, R-7, R-9, R-10 and config/xtask gates PASS; R-8 PARTIAL (logical 96 MiB cap PASS, measured RSS/VmHWM ~124.5 MiB with glibc retention, 50 000-node snapshot cap means a live related index cannot fill the store; full cap verified directly on `FeatureStore`). Related quality on the 60-query ru+en corpus: MRR@10 0.9477 / P@5 0.6267 vs lexical 0.8684 / 0.5533; ru P@5 0.5733 under the accepted 0.55 floor and below 0.60 target. Related builds exceed 800 ms at 30k–50k (935–944 / 1,556 ms with extended deadline) and fail closed for oversized scopes; R-9 100k scan is load-sensitive (6.07 ms p99 normal, 14.948 ms p99 under heavier load). Open: live-scope field export, Uncovered structural fallback (Partial-only per r1.1), R4b gist stretch, blind-user study/default-on. Preview off by default; docs `docs/user-guide/representation.md`, `docs/plan/checklists/representation.md` |
| Block 0.7 content backend (ADR-0037) | Implemented and released in 0.7.0 (0.7a–0.7c, 0.7e; 0.7d docs); must-fix round landed and reviewer re-check cleared (all seven fixed, no residual blocker); ADR-0037 Accepted (r2) with §13 as-built; CB-7 partial | 0.7a pure `gorca-content` (5-view masks, explicit-mask `fusion.v1` D=512, `similarity.v2` per-space calibration with R-1 mask-ceiling fused threshold, `enrich.v1` one-step enrichment with `inferred_mask`, `related.v2` weighted-RRF ranker, `semantic_alt.v1` helper, `eval`, `explain`, `gorca.content.v1` export) + `gorca-features` text-free Layout (D=64) and symbol-preserving Code (D=64) views, Ocr reserved, multi-view pipeline, existing text/struct keys/goldens unchanged; Python reference `tools/research/representation/backend_reference.py` and `content_vectors.json`; 0.7b core content worker/index (`node_views` prebuilt once, lazy fused kNN, no scope-wide fused index/graph; `repr_graph_edges = 0` runtime by design), Related v2 in `browse.related` with inferred-view disclosure, `info.coverage` ×2 warm content-view counts, schema 11 `[experimental]` `semantic_graph` + `semantic_alternative` (Base privacy restart, safe mode off, stamp-only 10→11 migration, config-check parent warnings), `gorca debug content-export --fixture` deterministic text-free JSONL, content counters; 0.7c `Uncovered` semantic alternative (`ContentSimilar` one-hop mask-scaled fused scan + `StructuralRelated` ≤2-hop undirected UI BFS ignoring `psi`, distinct "similar/nearby covered content" wording, `Partial` and field goldens unchanged); 0.7e `gorca ctl commands bind` `validate_bind_target` command/context refusal and guide example fixed to `focus`; 0.7d docs (`docs/user-guide/content-backend.md`, `representation.md`, `config-reference.md` schema 11 defaults, `docs/plan/checklists/content-backend.md`, status/phase ledger). Off by default, no new commands/modes/default bindings, no model/network/sidecar/persistence. As-built after must-fix: eval losses/label-leak/cross-modal/recovery + `channels.v1` + full `explain`; semantic-alt cold path independent of Related readiness; worker abort/revocation cancellation; `SemanticAltCache` all-state eviction/expiry + public `semantic_alt_cache_bytes`/`semantic_alt_cache_entries` gauges; Code view only non-empty eligible non-editable `Code`/`Math` code text; `thiserror` removed; Rust/Python calibration tie matched; export symlink refusal + 0600 on existing files; two-scope build reservation. Latest complete gate run `gates-20261223T100330Z-u3BRYc` PARTIAL (CB-1..CB-6, CB-8..CB-10 pass on fixtures; CB-7 partial: semantic-alt overlay direct 168 B/1 entry and RSS/VmHWM 48,504 KiB pass, allocation profiler/repeated-rebuild soak unmeasured; CB-6 key→speech A/B uses 0.6 v1-background test, Δp99 0.027 ms; CB-8 full GTK daemon partial). Released in 0.7.0; open: archived calibration report; grouped Related categories, 2-hop content semantic alt and learned sidecar deferred to 0.8.0 |
| Block 0.11.0 W-2 Web Bridge, virtual checkable control, schema 14 (ADR-0028 r5, ADR-0029 r2, ADR-0040 r2) | Released as `v0.11.0` (2026-12-25; must-fix round landed, reviewer re-check no blocker) | W-2 Web Bridge wired through source-neutral `Activate`: first-party `gorca-web` extension assets (`/usr/share/gorca/webbridge/{firefox,chromium}`), static-musl `gorca-webbridge` native host (`/usr/libexec/gorca/gorca-webbridge`), daemon bridge actor/socket, closed proto-1 native messaging with structural descriptors, opaque handles, fixed audited recipes (`click`/`double_click`/`context_menu`/`toggle`/`select`/`expand`), engine → bridge → pointer ladder for all activation surfaces (browse/elements Enter, review, mouse item clicks/context menu, plugin `activate`, virtual checkables), first-party T2 `web-events` grant required (manifest 4) for `activate` steps/effects and bridge dispatch, up to eight concurrent bridge connections (Firefox/Chromium coexist), native/non-web activation not privacy-gated while unknown-privacy web documents fail closed, `state`/`children`/`focus-or-window`/`any` verify kinds ("No effect" once, no retry), per-origin browser permission (shipped manifests currently only `https://web.telegram.org/*`) + `[webbridge] enabled` two-key consent, explicit mode-0600 `gorca webbridge install|uninstall|status` manifests, content-free counters; schema 14 `[webbridge] enabled = false` (restart, safe/shadow mode off, stamp-only 13→14 migration, defaults block byte-equal); WIT 0.12 / manifest 4 `activate` + `show-as.checkbox` and the third `Checkable` synthetic leaf (model-only role Checkbox mirroring host `Check`/`Select`, withheld/dissolved on absent/conflict/secret/native checkable, stable label + 80-char host context, verified activation 300 ms, T3 degrades to Attached, `report.virtual_buttons` gate; Telegram Web selection "Select message"/«Выделить сообщение»); terminal/desktop fixes (`browse.map` allowed/bound in focus, native/desktop/terminal map fallback wording, X-7 terminal privacy boundary wording); packaging: optional `gorca-webbridge` Debian package (six binary packages; 0.10.1 stays five), portable `libexec/gorca/gorca-webbridge` + `share/gorca/webbridge/{chromium,firefox}` and installer `gorca webbridge install` guidance; Telegram Web manifest pin `d746a1b56fb780d8e588379d516871c34cd585d0ec95ed4c12c0c3db14fad690`. Docs `docs/user-guide/webbridge.md`, `adaptive-layers.md` virtual checkable section, config-reference schema 14, README EN/RU, release debian/portable notes. Reviewer re-check (2026-12-25): all four must-fix fixed, no blocker; residuals: W-2a emulator E2E not rerun after the must-fix round, live browser/signed distribution/doctor webbridge/Q-7 open, explicit verify-kind timeout speech vs ADR wording, piuparts/apt key ceremony pending |
| Block 0.8.0 adaptive layers, compute layer, experience, map, own weights (ADR-0038, ADR-0039) | Implemented and released in 0.8.0 (2026-12-23): slices 0.8a–0.8f, 0.8g docs synced, must-fix round done; final gate run `gates-20261223T184002Z-TAZPkX` is PARTIAL (release, `powersave`, load ~4.8–6.1, 0 failed steps); reviewer re-check completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed); ADR-0038 and ADR-0039 Accepted (r1) with §7/§15 as-built | 0.8a `gorca-layer` (L0–L7 typed Fact/Intent/Feedback/Output envelopes, contract versions, layer state machine and 14 `DegradeCode`s, truth separation, no hot-path calls); 0.8b `gorca-cpu` compute layer (kernel classes Exact/ExactOrder/Bounded, deterministic elementary functions, x86 SSE4.1/AVX/AVX2/AVX2+FMA tiers, NEON code present but unverified, `GORCA_CPU_DISABLE`/`--cpu-disable`, exact-preserving screening); 0.8c `gorca-exp` experience heuristics (`exp.heur.v1` integer scoring, privacy gate, integer-only events, drop-oldest ring, GEXP checkpoints 0600/0700 atomic text-free SHA-256 with `install.key` HMAC, global scope only) and `experience_model`/`experience_map` degraded as `Unsupported`; 0.8d `gorca-map` SOM (`map.v1`, PCA fixed sign, bounded grid, anchored update, 500 ms debounce, `browse.map` chooser with `browse.experience_map` reserved/unavailable, fallback reasons); 0.8e schema 12 (`experience`, `experience_heuristics`, `experience_model`, `experience_map`, `learned_weights`, active `map_surface`; base-privacy restart, safe mode off, effective rules, stamp-only 11→12 migration, config-check warnings/non-zero exit); 0.8f own weights pack (`gorca.weights.v1` GWGT format 1, `learned.v1`, `similarity.v3` values text 42598/struct-layout 58982/code 62258/fusion 45875 kmax 16, fixture pack 944,864 bytes sha256 `d3ef28f4…af64a`, `gorca weights verify --weights-pack=PATH`, Python training/eval in `tools/research/weights/`, Degtyar external adapter optional, fallback). Commands `info.suggestions`, `browse.map`, `experience.reset`; report toggles default on under their feature gates; counters `exp_layer_experience_heuristics`/`exp_layer_content_map`. Docs `docs/user-guide/adaptive-layers.md`, `docs/plan/checklists/adaptive-layers.md`, config-reference schema 12. Final evidence: PASS LC-G1/G2/G3/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH; PARTIAL LC-G4 (key→speech Δ0.014 ms; full suggestion-query and checkpoint reader-stall timings unmeasured), LC-G5 (no offline replay), LC-G6 (no 2026-10-12 SOM baseline), LC-G7, LC-G8 (SIGSTOP/SIGKILL/disk-full not injected), LC-G9 (no single learned semantic-alt explain record), CD-B1/bench, nested CB-7; CD-P open. **LC-G7 held-out quality gate NOT met:** `in_sample_met = true`, `held_out_structural_met = true`, `held_out_met = false`, `no_enrich_gate_met = false`, `pack_gate_qualified = false`; held-out degraded MRR@10 delta mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12. The bundled pack is a fixture/provenance example and must not ship/enable in production; own corpus/validation required. D=512 SOM build 2k p95 58.75 ms / 10k 363.13 ms, update 8.20/43.64 ms, `trust@10` 0.9700, predict p99 0.109 µs, checkpoint 168 B `0600`/`0700`, canary 0, training repro hash `d3ef28f4…`; CPU caller bench host vs disable-all fused 10k 0.670/1.261 ms (earlier 0.640/1.226 and 0.913/1.769; 0.8b2 0.954/1.628), 100k 9.375/12.762 ms, semantic alt 10k 0.700/1.269 ms; portable CB-6 fused 100k p99 21.06 ms > 20 ms limit disclosed (host 10.35 ms pass; portable 10k 2.48 ms pass; isolated rerun 13.49 ms pass). Released in 0.8.0; reviewer re-check completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1 fixed, R2-2 disclosed). Deferred to 0.9: GRU model (`experience_model`), `Mode::Map`/`browse.experience_map` chooser, plugin hints, grouped Related, checkpoint encryption, blind-user study/default-on |

Known gaps after the 2026-12-21/22 work: M15 closure stands (S-6 CH1 sync 10k p99 2.653 ms is
above the 2 ms target under the 5 ms ceiling on a loaded host; W6 passed at the private-Shell sink
boundary p99 24.8 ms, not as a full browser virtual-copy e2e; `RD.sa.stop` Firefox flake 1/5
under load kept as P0; full e2e-m8 corpus and baseline xfails not rerun). M21 S-17 final
acceptance on clean `8a3303cd` (`docs/reports/2026-12-21-test-engineer-m21-s17-final.md`,
results in `...-s17-final-results/`): GTK3 64/64, GTK4 64/64, Firefox 44/44, Chromium 44/44,
helper 17/17; the S-17 baseline had VTE 18/21 (`cur_line` at the prompt, `caret_where`,
`copy_mark` at the empty prompt) and Shell 20/22 (`hide overview` harness step and `caret_where`),
now closed by the Block 0.2.0 follow-up at Shell 22/22 and VTE 21/21; Qt5 is blocked (V-Q1
unmeasured) by the Qt 5.15.15 a11y-bus connection race and Electron is absent. G1
10k median 2.404 / p99 3.115 ms and 100k median
22.465 / p99 23.511 ms (synthetic bench, `powersave`; real adapter/cpu-pool run unmeasured);
G2 recall 96.7%; G3 CLI exports byte-equal 2601 B; G4 p99 0.0007/0.0033 ms; CH4 clean. R9-M1/M2
and S1/S4 are fixed in `73109d73`; R9-S3 `r4_run.py` sets `say_all_on_load = false` for
Chromium only. R10 fixes in `980d3d15` (reports `2026-12-21-reviewer-r10.md`,
`2026-12-21-rust-engineer-r10-fixes.md`): R10-M1 Gecko phantom-expanded `Text` line widths in
characters of the wire string, R10-S2 wire offsets clamped to `WIRE_MAX = i32::MAX - 2`, R10-S3
forward/leading zero-width blanks and say-all across interior GTK4 blanks, R10-S4
`pointer_surfaces` merge regression test. The release-only `chooser_prompt` test failure is
fixed (143 commands plus the debug-only one; `2026-12-21-rust-engineer-release-chooser-test.md`);
the dev workspace lib run passes 4030/4030. R10-S5 recheck on clean `980d3d15`
(`docs/reports/2026-12-21-test-engineer-r10-recheck.md`, results in `...-r10-recheck-results/`)
passed all targeted checks: GTK4 64/64, Firefox 44/44, Chromium 44/44 (Chromium-only
`say_all_on_load = false`), helper 17/17 (`mouse.left_click` 4.62 ms, secret clean), release R10
regressions 14/14 core + 2/2 connector, live Gecko astral probe PASS (terminator-free `LINE`
range width 4); first-speech p50 43 ms / p95 85 ms (`powersave`). Remaining items: live GTK4
interior blank replies unprobed (R10-S3); R10-S4 runtime test not rerun in the recheck
(unit-covered); desktop pointer surface caps (64 surfaces / 256 scanned children per app root);
`graph_export` existing-output mode-600 tightening minor open; Shell 20/22, VTE 18/21, Qt5
blocked, Electron absent in the S-17 baseline. Block 0.2.0 follow-up (committed in `f76d9637`, review fixes in `18184b4d`;
`docs/reports/2026-12-21-lpe-block020-shell-vte-terminal-fixes.md`): private-session R4
Shell 22/22 and VTE 21/21 pass; terminal X-11 lookback carries across screen updates and
terminal copy/find fail closed; terminal and Shell `caret_where`, terminal `copy_mark`, and
the harness setup/focus warm-up are fixed without weakening expectations. Qt5 remains blocked
by the Qt 5.15.15 a11y-bus registration race (bridge present, registry `Embed` gets
`org.freedesktop.DBus.Error.Disconnected` before connect completes; V-Q1 unmeasured); Electron
is absent. X-10 follow-up (committed in `f76d9637`, review fixes in `18184b4d`;
`docs/reports/2026-12-21-web-engineer-x10-private-and-browser-fixes.md`): private/incognito
window detection and sticky document/window subtree marking are implemented and reviewed
(B20-M1/M2/M3 and S1 fixed); workspace clippy and fmt pass, and full `gorca-core` lib tests
pass. S-18 acceptance is still pending (the final S-17 report replaces the pre-fix baseline at
`42404f17`). G3 CLI export is deterministic via a key derived from the persistent state-dir
key, while the daemon keeps a random per-run key; the live graph export source is missing
(`gorca debug graph-export` uses a fixture seam). The owner must confirm the persistent
resolution key / per-run export key split in ADR-0035 §6, ADR-0021 QS-1..QS-3/QF-5 and the live
helper allow-list (`clipboard`, `activate`); architect confirmation is pending for cross-node
X-11 pre-order stream semantics (R8-S3); terminal copy and terminal-screen lookback fail closed
in the committed 0.2.0 tree (Block 0.2.0 follow-up, R8-S2/S4); ADR-0017 CU-2 (SSIP cue
distinct-icon rule) awaits an owner exception; Telegram `reply` `aim=outside` is implemented in
the Block 0.2.0 vactions slice; an installed `ext-vte` 0.4.0 component must be rebuilt for
0.5.0 (`cargo xtask build-ext`, see `docs/user-guide/install.md`); M23-0 is wired into
core/daemon as of `52ab413d` (combined M-14 p99 budget under a loaded host remains open; see
B20-S7); GPU execution for perception (ADR-0002) remains deferred. The daemon suite needs `ulimit -r 0` on
this host (R8-S5); committed S-17 test graph keys (R8-S4) remain in the results directory as
evidence: they are random 128-bit test keys, not user or release keys (see the hygiene note in
`docs/reports/README.md`); the final S-17 run did not commit its key.

Block 0.6 representation preview (ADR-0036 Accepted r1.2): 0.6a–0.6d are implemented and
released in 0.6.0, and the preview is off by default (`[experimental] representation = false`,
safe mode off, restart required, no default key bindings). Accepted conditions and open items:
live-scope `field-export` source not wired (fixture-only CLI); nearest covered alternative is
Partial-only per r1.1, so Uncovered nodes answer "no covered alternative" and a structural
fallback is deferred to 0.6.x; requirement/weight tables heuristic and uncalibrated; related
vectors lexical hashed n-grams (aggregate quality gate passes at MRR@10 0.9477 / P@5 0.6267 vs
lexical 0.8684 / 0.5533; ru P@5 0.5733 under the accepted 0.55 floor and below 0.60 target);
R-8 logical 96 MiB cap vs measured ~124.5 MiB RSS/retention and 50 000-node snapshot cap; related
builds exceed 800 ms at 30k–50k (fail closed); R-9 load sensitivity; R-7 process-level faults and
R-10 real-GTK daemon remain manual/not-externally-measured; exact block scan with no section
grouping or ANN; `browse.gist`/`summaries` and `map_surface` reserved; ONNX/sidecar, SOM, HNSW,
persistence and the blind-user study deferred. Tests/checklist:
`docs/plan/checklists/representation.md`; user guide `docs/user-guide/representation.md`.

Block 0.7 content backend (ADR-0037 Accepted r2, schema 11): 0.7a (pure `gorca-content` math,
Layout/Code/Ocr views, Python reference/goldens), 0.7b (content worker/index, Related v2,
schema 11 keys/migration, content-view counts, fixture-only `gorca debug content-export`,
counters), 0.7c (`Uncovered` semantic alternative: `ContentSimilar`/`StructuralRelated`) and
0.7e (`gorca ctl commands bind` command/context validation) are implemented and released in 0.7.0;
0.7d docs update the config reference, user guides and acceptance checklist
(`docs/plan/checklists/content-backend.md`, CB-1..CB-10). The preview stays off by default
(`semantic_graph = false`, `semantic_alternative = false`, safe mode off, restart required, no
default key bindings, no new commands/modes, no model/network/sidecar/persistence); the 0.6
presentation-field math, `phi`/`psi`, `gorca.field.v1`, GV fixtures and text/structure
encoders are unchanged. Frozen `similarity.v2` values: text `19661` (0.30),
struct/layout/code/fusion `58982` (0.90) with the mask-ceiling scaled fused predicate,
`kmax = 16`; `related.v2` RRF weights fused 1.0/text 0.5/struct 0.3/layout 0.3/code 0.3/graph
0.25 (K = 60); `enrich.v1` beta `[250,250,250,250,0]`; `semantic_alt.v1` base `58982` with the
same scaling. Deadline/budget targets: content query ≤30 ms p99 (50 ms deadline), build 800 ms
unchanged, semantic alternative ≤50 ms p99 warm (250 ms deadline), 96 MiB logical store + 16 MiB
content overlay, lazy per-query kNN with no runtime content graph or fused index
(`repr_graph_edges = 0` by design). Must-fix round landed (eval losses/label-leak/cross-modal/
recovery + `channels.v1` + full `explain`; semantic-alt cold path independent of Related;
worker supervisor cancellation; all-state semantic-alt cache eviction/expiry and public byte/
entry gauges; Code view only non-empty eligible non-editable `Code`/`Math` code text;
`thiserror` removed; calibration tie parity; export symlink/0600 safety; two-scope build
reservation). Latest complete gate run `gates-20261223T100330Z-u3BRYc` is PARTIAL: CB-1..CB-6 and
CB-8..CB-10 pass on fixtures (multimodal `related_quality_multiview.json` ablations present),
CB-7 partial (store cap/partial, flag-off zero, runtime index bytes and direct semantic-alt
overlay 168 B/1 entry pass; allocation profiler and repeated-rebuild soak unmeasured; RSS/VmHWM
48,504 KiB), CB-6 key→speech A/B uses 0.6 v1-background builds (Δp99 0.027 ms), CB-8 full GTK
daemon partial; no archived calibration report under `docs/reports/` (values in code and
`content_vectors.json`). Reviewer re-check cleared all seven must-fix findings; released in
0.7.0. Deferred: grouped
Related categories, 2-hop content similarity, Louvain/SOM, learned encoders/sidecar (0.8.0
conditional roadmap), live-scope content export, blind-user study/default-on.

Block 0.8.0 adaptive layers, compute layer, experience, map and own weights (ADR-0038
Accepted r1, ADR-0039 Accepted r1, schema 12): slices 0.8a–0.8f are implemented, the must-fix round is done and 0.8g docs are synced with the
final evidence run; released in 0.8.0 (2026-12-23) with ADR-0038 and ADR-0039 Accepted r1 and
reviewer re-check completed (M1/M3/M4/M5/M6 fixed, M2/M7 resolved in release staging; R2-1
fixed, R2-2 disclosed). Landed:
`gorca-layer` contracts and truth separation; `gorca-cpu` kernel classes, deterministic
elementary functions and x86 dispatch tiers (`GORCA_CPU_DISABLE`/`--cpu-disable`, screen
`gorca --version --verbose`); `gorca-exp` heuristics (`exp.heur.v1`, privacy gate, text-free
GEXP checkpoints in `~/.local/state/gorca/exp`, `experience.reset`); `gorca-map` SOM and
`browse.map` chooser; schema 12 experimental keys with safe mode and stamp-only 11→12 migration;
`gorca.weights.v1` pack, `learned.v1`, `similarity.v3`, `gorca weights verify
--weights-pack=PATH` and the Python training/eval pipeline. As built, the full layer registry is
a Rust API (counters expose `exp_layer_experience_heuristics`/`exp_layer_content_map`);
`experience_model` and `experience_map` register as `Degraded{Unsupported}`,
`browse.experience_map` answers unavailable, and `report.map_partial`/`report.map_cell` have no
emitting path yet; learned weights are runtime-wired ahead of the planned 0.8.1a patch. Final
evidence `gates-20261223T184002Z-TAZPkX` (release, `powersave`, load ~4.8–6.1, 0 failed steps) is
PARTIAL: PASS LC-G1/G2/G3/G10, CD-T1/T2/T8, SCHEMA-12, N2, X5-X6-X10, COUNTERS-HEALTH; PARTIAL
LC-G4 (key→speech Δ0.014 ms; suggestion query/checkpoint reader-stall unmeasured), LC-G5, LC-G6,
LC-G7, LC-G8, LC-G9, CD-B1/bench, nested CB-7; CD-P open. **LC-G7 held-out quality gate not met**
(`pack_gate_qualified = false`, `held_out_met = false`, `no_enrich_gate_met = false`; held-out
degraded MRR@10 delta mean −0.01111, 95% CI [−0.03196, +0.00974], n = 12): the bundled pack is a
fixture/provenance example and must not ship/enable in production; own corpus training and
held-out validation required. D=512 SOM: build 2k p95 58.75 ms / 10k 363.13 ms, update
8.20/43.64 ms, `trust@10` 0.9700, predict p99 0.109 µs, checkpoint 168 B `0600`/`0700`, canary 0,
training repro hash `d3ef28f4…`. CPU host vs disable-all caller bench: fused 10k 0.670/1.261 ms
(earlier 0.913/1.769; 0.8b2 0.954/1.628), 100k 9.375/12.762 ms, semantic alt 10k 0.700/1.269 ms.
Released in 0.8.0 (2026-12-23); reviewer re-check completed; `docs/design/layers.md` remains unwritten. Deferred to 0.9: GRU (`Mode::Map`
included), plugin hints, grouped Related, checkpoint encryption, NEON verification, CD-P/CD-B1
closure, blind-user study/default-on. Docs: `docs/user-guide/adaptive-layers.md`,
`docs/plan/checklists/adaptive-layers.md`, `docs/config-reference.md`.

Missing ADRs that Phase 3 references: 0012 (distribution),
0020 (packaging/signing/store). ADR-0009 (M10 braille) is Accepted (2026-12-21) and implemented in
0.4.0; ADR-0011 (M14), ADR-0013 (M11) and ADR-0017 (M13) are written and Proposed (2026-12-19);
ADR-0014 (M19) is Accepted (2026-12-22), implemented and released in 0.5.0 with round-2 Telegram
Web fixes in 0.5.1.

## 2. Rules that apply to every milestone

Phase 2 rules **PR-1…PR-6 stay in force** unchanged (user-testable checklist, e2e gates under L3-50k with
`lost = 0` and `stale = 0` by conservation accounting, gate targets, state machines first, reviewer on
every merge, no core special cases). Added for Phase 3:

- **PR-7 No literal user-facing text after M12a.** Every spoken, brailled or displayed string goes through
  the message catalog by id. `cargo xtask strings` fails CI on a new literal in a presenter, command,
  notice or extension `say` (allow-list for tests and log lines).
- **PR-8 Nothing leaves the machine.** No telemetry, no network calls from gorca or its tools. Crash
  reports and diagnostics are written locally, redacted (no presentation text, no typed text, no window
  titles unless the user opts in per bundle), and shared only by the user's explicit action.
- **PR-9 Every persisted format is versioned and migratable.** A change to `gorca.toml`, keymaps,
  dictionaries, extension state or label memory bumps a schema version and ships a pure migration
  function plus a fixture of the previous version. Loading never fails startup (ADR-0005 rule extended to
  every file).
- **PR-10 Release gates run authoritatively.** Every gate in §2.1 that is cited by the release checklist
  (M20) is measured on the quiet-host procedure (B-5 SPEC §7: interleaved arms, load and governor
  recorded). A gate that passes only on a quiet host is reported as such, not waived; failing results are
  kept and labelled (CLAUDE.md).
- **PR-11 Two languages from day one.** Every user-testable increment is checked in English and Russian
  (UI language and content language). Checklists carry both columns.
- **PR-12 The user's safety net is part of every feature.** A feature that can leave the user without
  speech (settings, dictionaries, extensions, braille, takeover of the GNOME switch) ships with its
  recovery path: a reset command, a safe mode, or the Orca fallback.

### 2.1 New e2e scenarios (p99 gorca-side, median over interleaved repeats unless stated)

| ID | Stimulus → measured end | Gate (ceiling / target) | Milestone |
|---|---|---|---|
| H1 | injected core panic / `SIGSEGV` to the gorca PID the harness started → first SPEAK of the re-read focus | 2 s / 1 s wall; "gorca restarted" spoken once | M11 |
| H2 | 3 crashes in 60 s → fallback reader (Orca, or a stub in the private session) owns the KeyboardMonitor name | 5 s wall; announced once; no fight over the name afterwards | M11, M17 |
| H3 | Reader actor livelock (test hook) → watchdog restarts the process | detection ≤ 1 s, speech ≤ 2 s wall | M11 |
| H4 | every historical `gorca.toml`/keymap/dictionary fixture → load | 0 startup failures; round-trip keeps comments and unknown keys | M11 |
| H5 | 72 h soak, scripted desktop + terminal + Firefox walk at 1 action/s, L3 storms every 10 min | 0 core restarts, RSS flat (M-8 guard rail 600 MB, slope < 1 MB/h), no gate drift > 1 ms | M11, M20 |
| I1 | K2 and L1h with the Russian catalog and Russian verbalizer | Δp99 ≤ 0.2 ms vs English | M12 |
| I2 | mixed-script corpus (ru/en prose, code, URLs, `lang` attributes) → speech segments | 0 wrong-language segments on the corpus; switch cost ≤ 0.1 ms per segment | M12 |
| D1 | utterance through dictionaries (1k literal + 100 regex rules) | ≤ 50 µs per utterance p99; K2 Δp99 ≤ 0.2 ms | M13 |
| G1 | settings change in the GUI → applied in the daemon + spoken confirmation | 50 ms wall; daemon L1 unchanged while the GUI is frozen (SIGSTOP of the PID we started) | M14 |
| B1 | focus / caret move → BrlAPI write | 15 ms / 5 ms | M10 |
| B2 | routing key → caret or review cursor moved and re-brailled | 15 ms / 5 ms (+ app IPC) | M10 |
| B3 | display unplug, replug, brltty restart (our private brltty) during L1 runs | L1 Δp99 ≤ 0.5 ms; reconnect ≤ 2 s | M10 |
| W4 | elements list open (10k-node page) → first item spoken | 50 ms / 15 ms | M15 |
| W5 | find in page, next match at 100k nodes | 5 ms / 2 ms | M15 |
| W6 | virtual copy of a 10k-character range → clipboard owned | 50 ms wall | M15 |
| V4 | zsh, fish and bash with a wide-character (CJK, emoji, combining) corpus | 0 wrong characters in review; caret echo matches the shell's cursor | M16 |
| V5 | 8 h real gnome-terminal soak (`make -j`, `journalctl -f`, `yes` bursts, tab switches) | 0 server aborts, 0 gorca restarts, V1–V3 at the end within 10 % of the start | M16 |
| N2 | same synthetic app exposed through AT-SPI and the AccessKit test connector | spoken once; L1 unchanged with both connectors loaded | M19 |

All Phase 2 gates (K2–K4, L1h, S1, C1/C2, E1/E2, R1, A1, N1, X1, V1–V3, W1–W3, FC*, `e2e-m8`) stay
mandatory on every merge. Phase 3 adds no new latency path to the keypress → speech budget; anything new
on the hot path (catalog lookup, verbalizer language tables, dictionaries, braille) is gated by
I1/D1/B1 deltas against the existing gates.

## 3. Milestones

### C0 — Phase 2 close-out (not a new feature; starts now)

**Scope.**
1. Merge M8 (NVDA parity P0 rows of `docs/plan/m8-spec.md`) and M9 (Chromium; W-6 answered; Chromium
   `text_insert_slack` row), each through the reviewer.
2. **B-5 judgement** on the full SPEC (interleaved arms, load recorded, repeated rounds) and adopt the
   winning `--topology` as the default; record the decision. Every Phase 3 gate is measured on it.
3. `ext-vte` WASM port (same pattern as `ext-gnome-shell`), with native fallback.
4. ADR-0008 `disabled_quirks` switch (connector quirk rows can be disabled from config).
5. Authoritative low-load reruns of every gate labelled "load-induced" in Phase 2 (M3b/M7b Firefox set,
   M6 final pass, K2s, W2b 3 s warm-up trial), kept beside the loaded results.
6. User checklists not yet run: M6 (30 items), M8, M9.
7. ADR-0001 §17.2 sign-offs still open, and P-7/P-8/P-10 closure or explicit deferral.

**Acceptance.** `docs/decisions.md` records "Phase 2 done" with links; all Phase 2 gates green on the
adopted topology on one authoritative run; the user has run M6/M8/M9 checklists.
**Agents:** orchestrator (merges), perf-engineer (B-5, reruns), wasm-engineer (`ext-vte`),
web-a11y-engineer (M8/M9), reviewer.
**Risk.** C0 drags. Rule: C0 items 5–7 may run in parallel with Wave 1; items 1–2 must merge before
M12a's string sweep (they touch the same presenters).

### M11 — Hardening: supervision, crash recovery, diagnostics, config migration

**User-testable increment.** The user (or the checklist's fault hook) kills gorca: speech resumes within
two seconds with "gorca restarted" and the current focus. After three crashes in a minute gorca says it is
handing over and Orca starts. "gorca, save diagnostics" (gorca+Ctrl+D, provisional) writes a redacted
bundle to `~/gorca-diagnostics-<date>.tar.zst` and says where. Editing `gorca.toml` with an old schema
upgrades it on the next explicit save, with a backup. Extension settings survive a restart.

**Scope.**
- **Supervisor state machine** (ADR-0013, new): `Starting → Running → Degraded{reason} → Restarting →
  CrashLoop → HandedOver`, driven by systemd (`Restart=on-failure`, `RestartSec` lowered to 200 ms,
  `StartLimitBurst=3`/`StartLimitIntervalSec=60`, `OnFailure=gorca-fallback.service`), never by gorca
  killing anything it did not start (CLAUDE.md hard rules). State restore on start: no persisted
  "session"; the first focus re-read is the restore (cheap after B-1).
- **Watchdog**: `Type=notify` + `WatchdogSec=2`; the notify ping is sent from a task that requires a
  round-trip through the Reader, input and speech lanes (a livelocked Reader stops the ping; ADR-0001
  §6.6 becomes real).
- **Panic and crash reports**: panic hook writes a local report (version, build id, backtrace, actor
  counters, last 256 event *kinds* — never text) into `$STATE_DIRECTORY/crash/`, rotated (10 files);
  `systemd-coredump` stays the source of truth for native crashes. Spoken once after restart: "gorca
  restarted after an error; report saved".
- **Diagnostics bundle**: `gorca diag` (CLI) and a command: config (secrets none by construction), keymap,
  versions of GNOME/Mutter/at-spi/Firefox/Chromium/speech server, last N crash reports, journal of the gorca
  unit, counters snapshot (including extension fault/reset/disabled/degraded counts), extension list.
  Redaction rules in one module with tests (PR-8); the CLI and the daemon command never include the
  presentation log (say-all text, window titles); only a library caller may opt in through the bundle
  API, with secret-tainted samples always redacted to `<secret>`.
- **Safe mode**: on the second restart in 60 s gorca starts with extensions disabled and default
  verbosity, and says so; `--safe-mode` and a keyboard command to leave it.
- **Config migration**: `gorca-config` gets `schema_version`, a migration chain of pure functions,
  `toml_edit` round-trip (comments and unknown keys kept), backup `gorca.toml.bak-vN` before any write,
  downgrade tolerance (newer unknown keys preserved and ignored).
- **State directory**: `StateDirectory=gorca` (fixes extension settings persistence under
  `ProtectSystem=strict`), `XDG_STATE_HOME/gorca` outside systemd; layout documented.
- Phase 1 follow-ups R4-2 (group apps by systemd scope cgroup) and R4-3 (async `/proc` reads) if still open.

**Agents:** architect (ADR-0013 supervision, crash and diagnostics), rust-engineer (supervisor, watchdog,
panic hook, migration), linux-platform-engineer (systemd units, coredump, fallback unit), test-engineer
(fault-injection hooks behind a test feature, H1–H4), perf-engineer (H5 soak rig), reviewer.
**Depends on:** C0 item 2 (topology). Independent of M12.
**Bake-off:** none.
**Acceptance.** H1–H4 green; H5 72 h soak run once before M20 (24 h acceptable for the milestone merge);
a fault-injection test per actor (Reader, input lane, speech lane, drain, extension host) shows the
expected supervisor transition; diagnostics redaction test proves no typed text, password or document
text in a bundle produced after a scripted password entry and a say-all.
**Risks.** Restart storms during Shell restarts (Shell restart is not a gorca crash: `Lost` →
`Authorizing` stays in-process); `OnFailure` starting Orca while the user has deliberately stopped gorca
(only failures trigger it, an explicit stop does not — verified in the private session).

### M12 — Localisation and language (ADR-0010)

**User-testable increment.** With GNOME in Russian, gorca speaks every message, role, state, command
confirmation, help text and learn-mode description in Russian; punctuation and symbol names are Russian;
switching GNOME to English and reloading switches gorca. Reading a Firefox page with English and Russian
paragraphs switches voices per paragraph (by `lang` and by script); Russian UI with English code in the
terminal reads the code in the English voice (setting).

**Scope.**
- **M12a seams (first, 2–3 days, like Phase 2 P0):** new pure crate `gorca-i18n`: message ids as a
  generated `enum MsgId` (exhaustive, no stringly-typed lookups on the hot path), catalog loaded at
  startup into an immutable table swapped with `ArcSwap` on reload, `msg!(Id, args)` returning a
  pre-resolved pattern. Mechanical sweep of all literals in `gorca-core`, `gorca-daemon`, extensions'
  `say` calls (WIT gets message ids + arguments, extensions ship their own catalogs). CI check (PR-7).
- Catalog format: **Fluent** (`fluent-bundle`) recommended in ADR-0010 for Russian plural and case
  agreement ("3 из 12", "1 элемент / 2 элемента / 5 элементов"); gettext `.po` export for translators.
  Hot-path formatting is pre-compiled per id at load (I1 gate).
- Role and state names, position phrases, verbalizer tables (punctuation levels, symbols, capitals,
  spelling alphabets) per language; sourced from CLDR annotations like NVDA (`refs/nvda/source/locale/*/symbols.dic`
  pattern) and Orca's Russian translations (`refs/orca/po/ru.po`) as reference, written fresh.
- **Language and voice switching**: utterance segments carry a language tag (`lang` from the web mirror,
  document language, script detection for untagged text: Cyrillic vs Latin runs with a minimum run
  length to avoid flapping on single letters); speech client maps language → voice through the backend
  (SSIP `SET LANGUAGE`/`SET VOICE`; voicego equivalent). Setting: auto-switch on/off, per-language voice.
- UI language from the GNOME locale (`LANG`/`LC_MESSAGES` of the session), overridable in config.
- Keymap descriptions and the user guide's command reference generated from keymap data + catalog.

**Agents:** architect (ADR-0010), rust-engineer (`gorca-i18n`, sweep, verbalizer), web-a11y-engineer
(`lang` propagation in the doc mirror), wasm-engineer (WIT message ids), tech-writer (Russian and English
catalogs; the user reviews Russian), test-engineer (I2 corpus), perf-engineer (I1).
**Depends on:** C0 items 1–3 merged before M12a's sweep (CF-6).
**Bake-off:** none (format choice is an ADR decision; the risk is cost, gated by I1).
**Acceptance.** I1, I2; 0 literal user-facing strings (PR-7 check); 100 % of message ids translated to
Russian in CI; the Russian checklist (≥ 40 items across Shell, Terminal, Firefox) passes with the user.
**Risks.** Russian TTS quality differs by engine (espeak-ng vs RHVoice); voice switching latency in the
speech server is outside gorca's budget — measured and reported (V track).

### M13 — Speech completeness: dictionaries, sound icons, voices

**User-testable increment.** The user adds a pronunciation ("gorca" → "горка") with a command or in the
settings app, it applies at once and survives restart; browse/focus mode switches and errors play short
sounds instead of words (setting); voice, variant, rate per language are selectable; numbers, dates,
emoji and URLs are read sensibly in both languages.

**Scope.**
- Dictionaries (in `gorca-speech` verbalizer): default (shipped), user, per-voice, temporary (session);
  literal rules compiled to an Aho-Corasick automaton, regex rules to a `RegexSet`; applied per language
  segment after the verbalizer; versioned files (PR-9); "add pronunciation for the current word" command.
- Sound icons (earcons) through the speech service (SSIP `SOUND_ICON`; voicego equivalent from track V),
  never played in-process (CLAUDE.md speech rule); fallback to words when the server lacks them.
- Voice inventory and selection API in `SpeechClient` (list voices per language, select, preview).
- Emoji names from CLDR per language; URL and path reading modes.

**Agents:** rust-engineer, go-engineer (voicego side, coordinated with V), tech-writer (default
dictionaries), perf-engineer (D1).
**Depends on:** M12 (segments carry language). **Bake-off:** none.
**Acceptance.** D1; dictionary edits apply ≤ 100 ms wall and persist; sound icons on speech-dispatcher
and voicego, word fallback tested with a server that has none.

### M10 — Braille (ADR-0009; carried over from Phase 2)

**Status (2026-12-21):** implemented in slices 0.4a–0.4d and released in 0.4.0 (ADR-0009
Accepted); gates B1–B3 and the virtual harness pass (evidence in `docs/reports/2026-12-21-perf-engineer-block040-b3.md`
and `2026-12-21-reviewer-block040.md`). Open: real-display checklist (hardware gate at M20),
chooser/prompt routing, B2 routing matrices in real applications, additional §14.5 measurements,
residual visual-only R-1, owner answers Q-B1..Q-B10.

**User-testable increment.** With a BrlAPI display (or `brltty -b xw` / a virtual display): focus,
caret, review and browse lines are shown; panning, routing keys and display keys move the caret or review
cursor; braille follows the UI language (Russian and English tables, computer braille in terminals and
fields, contracted English optional); flash messages for notices.

**Scope.** ADR-0009: cell model and region list (pure `gorca-braille` crate: regions per presentation,
cursor shapes, routing map from cell to `(node, offset)`), translation through liblouis (FFI, tables per
language; translation off the Reader lane with a deadline, result applied by epoch), BrlAPI client
(`gorca-braille-brlapi`, today a 35-line stub) with deadlines and reconnect state machine
(`Disconnected → Connecting → Ready{cols,rows} → Lost`), output scheduling that shares epochs with speech
but never waits on it, braille key commands merged into the ADR-0005 keymap (per-display-driver bindings
as data), braille-only verbosity (abbreviated roles from the catalog, M12).
**Agents:** architect (ADR-0009), c-cpp-engineer (liblouis and libbrlapi FFI or a pure-Rust BrlAPI
protocol client, decided in the ADR by a short spike, not a bake-off), rust-engineer, test-engineer
(virtual display via brltty's `xw`/`ba` driver in the private session; key injection), perf-engineer (B1–B3).
**Depends on:** M12a (abbreviations from the catalog); the backend and cell model have no dependency and
start in Wave 1. **Bake-off:** none.
**Acceptance.** B1–B3; review and browse cursor routing work in Text Editor, Terminal and Firefox; a
braille checklist passes with a real display (§9 Q4) or, failing hardware, with a tester who has one in M20.
**Risks.** No display on the dev host → virtual-only validation until the alpha; liblouis table names and
quality for Russian (`ru-litbrl`, `ru-compbrl`) to be verified; brltty owning the keyboard for some
drivers.

### M14a — Configuration profiles, core (ADR-0016 r3.1, **Accepted** 2026-10-19)

**User-testable increment.** Changing the rate in Firefox creates a Firefox profile and leaves Signal unchanged
("rate 60, for Firefox"); gorca+Ctrl+Shift+C moves the change to the global settings; gorca+Ctrl+P cycles the
profiles for the current app, gorca+Ctrl+Shift+P switches one off, gorca+Ctrl+Alt+P chooses app/site/global as
the edit target, gorca+Shift+P says which profile is active and where edits go; VS Code has no browse mode by
default through a compiled-in first-party row (replaces the CHR-0 interim table, also in safe mode);
gorca+Ctrl+Shift+Space saves the current browse/focus mode as the default for the app or site, so a web
messenger opens in sticky focus mode; gorca+Ctrl+C saves.

**Scope.** ADR-0016: layers L0 defaults, L1 preset, L2 extension defaults, L3 third-party rows (off until
enabled), L4 first-party rows (on, winning), L5 user base (beats rows for values that differ from the default and
for privacy keys), L6 user profiles with per-app session pins; per-layer session deltas; one published
`ProfileSnapshot` read by the Reader, the doc registry and the terminal arm; App, Window, Context and Site
triggers; key scopes Base/App/Doc/Focus; profiles may only override keys of the global schema (PK-1, owner to
confirm wording); edits go to the focused app's profile (auto-created), person-level keys (backend, keyboard,
language, privacy) to global, global otherwise only by explicit target or save-to-global; precomputed effective
settings with prewarm of both browse and focus contexts (gate P1b); `browse.enabled/mode_default/
auto_focus_mode/toggle_scope` latched per document; migration of `gorca-config::app_modes`. No GUI (M14), no
`[report]` consumers (M22d), no Orca-preset ×2/×3 sticky chords (with M15a key work).

| Slice | Content | Days | Depends on | Slot |
|---|---|---|---|---|
| P1 | `KeyId`, `SettingDef` scope/vendor/privacy, `SettingType::Map`, `SettingsPatch` | 2 | — | free M22a wave A slot (ADR-0016 accepted) |
| P2 | shared glob (escapes, ASCII case-insensitive), profile/row parsers, PK-1, matrix, confinement, `ProfileSet::compile` | 2 | P1 | same |
| P3 | `ProfileSnapshot` (pins, targets, disabled) + three resolvers, origin tracking, per-app edit planning with auto-creation and save-to-global, safe file naming, delta save, property tests vs oracle | 2 | P2 | same |
| P4 | config task load/watch/last-good/prewarm; Reader `ProfileState`, snapshot publication, switch, explain, suspend; profile commands and preset chords (§2.5a); voice fallback | 2 | P3 | when `commands/state.rs` is free |
| P5 | gates P1, P1b, P2–P4, P8 (Firefox/Signal isolation), P9 (chords), e2e | 1.5 | P4 | any |
| P6 | browse keys incl. `toggle_scope`, `WebPolicy::initial`, lineage, latches, save-mode chord, CHR-0 migration + parity, terminal arm via snapshot, additive secret patterns in ext-vte | 2 | P4, CHR-0 merged | before M22a wave C or rebased on it |
| P7 | `AppInfo.exe`, `DocMeta.url`, window title generations | 2 | P4 | after M22a wave C |
| P8 | review + fix round | 2 | P5, P6 | — |

**Agents:** rust-engineer (P1–P4, P6), math-researcher (P3 oracle), perf-engineer + test-engineer (P5),
linux-platform-engineer (P7), web-a11y-engineer (P6 review), reviewer (P8).
**Acceptance.** ADR-0016 §5 metrics P1, P1b, P2–P9. **Owner:** Q-P1..Q-P6 answered, PK-1 and chords confirmed
2026-10-19. Save to global copies only keys touched this session that global can hold (ADR-0016 §2.5b). Per-slice
tests: ADR-0016 §6.1.

### M14 — Control API and settings app (ADR-0011)

**User-testable increment.** "gorca, open settings" (and the GNOME app grid entry "gorca Settings") opens
an accessible GTK4/libadwaita window: speech (backend, voice per language, rate, pitch, volume,
punctuation, capitals, echo), verbosity, keyboard (modifier, preset NVDA/Orca, laptop layout), braille,
dictionaries, extensions (enable, settings), language, diagnostics and reset. Changes apply live and are
spoken; "Save" writes the file; "Revert" restores. The window reads perfectly with gorca itself.

**Scope.**
- **Control API** `org.gorca.Control1` on the session bus, owned by the daemon: typed settings get/set with
  validation, schema introspection (the GUI is generated from the schema, not hand-wired per setting),
  dictionary CRUD, extension list/enable/settings, voice inventory, diagnostics trigger, `Reload`,
  `Save`, `Revert`. The daemon is the only writer of config files (keeps ADR-0005 explicit-save and
  hand-edit rules; no two writers). Every method handled off the hot lanes with deadlines; a slow or
  frozen client cannot affect reading (G1). Access: same-user only (bus policy) and peer credentials
  checked like `org.gorca.ShellHelper` (pidfd, exe) for mutating calls.
- **Settings app** `gorca-settings` (gtk4-rs + libadwaita, separate process and package), opened via
  `xdg-activation` token passed from the command so Wayland focus works (spike P-13 first).
- Extension settings declared in the extension manifest as a schema (feeds M18).
**Agents:** architect (ADR-0011), rust-engineer (Control API in the daemon), a GTK-capable engineer
(rust-engineer or python-engineer for a prototype; production is Rust), linux-platform-engineer (P-13
activation, bus policy), test-engineer (GUI driven over AT-SPI in the private session — gorca reading
its own settings is the e2e test), perf-engineer (G1), tech-writer (labels in both languages).
**Depends on:** M11 (migration, state dir), M12a (catalog for labels). **Bake-off:** none: GTK4 is the
platform toolkit with the best AT-SPI exposure on GNOME; a web UI or a TUI would be a regression in
accessibility, not a contested choice.
**Acceptance.** G1; every setting in the schema is reachable and labelled (CI test walks the GUI's AT-SPI
tree: no unnamed control, no control without a mnemonic or keyboard path); a settings checklist in both
languages passes with the user.
**Risks.** Wayland focus-stealing prevention when the window is opened from a background daemon (P-13);
GTK4 a11y gaps found by our own reader become upstream bugs (track U).

### M15 — Browse-mode completeness: chooser, elements list, find, copy

**User-testable increment.** In Firefox and Chrome: gorca+F7 opens an elements list (headings, links,
landmarks, form fields, buttons, tables; type to filter, Enter to move or activate), gorca+Ctrl+F finds in
the page (next/previous with gorca+F3), Shift+arrows select in browse mode and Ctrl+C copies the selected
text, "read clipboard" speaks the clipboard, the M8 parity P1/P2 rows that remain.

**Scope.**
- **`Mode::Chooser`**: a spoken (and brailled) in-reader list with type-ahead filter, owned by the core,
  zero IPC, used by the elements list, find history, extension menus, the tutorial and "choose voice". It
  avoids opening a window from a background process on Wayland and is instant; the settings app (M14) is
  the only GUI. Defined as an amendment to ADR-0005 (modes) and `docs/design/modes.md`; the decision
  record lists the alternative (GTK dialog as in NVDA/Orca) and why it loses on Wayland.
- Elements list and find over the existing doc-mirror indexes (`Cat::*`, flat text); find is a flat-text
  search with incremental results (W5).
- Copy (D-3 virtual selection) and clipboard read: clipboard access from the daemon. GNOME 48 Mutter has no
  data-control protocol for a background client; options are (a) the existing `org.gorca.ShellHelper`
  Shell extension (St.Clipboard) with the same pidfd allow-list, (b) native selection mode only. Spike
  P-14 picks; (a) recommended.
- Remaining `e2e-m8` P1/P2 rows; the `m8_baseline.rs` expected-fail table must shrink to the rows tied to
  documented browser bugs.

**Agents:** web-a11y-engineer (lead), rust-engineer (chooser mode), linux-platform-engineer (P-14),
test-engineer, perf-engineer (W4–W6), reviewer.
**Depends on:** C0 (M8, M9 merged), M12a. **Bake-off:** none.
**Acceptance.** W4–W6; `e2e-m8` 0 GAP at P0/P1; chooser checklist in both languages.

### M16 — Terminal completeness

**User-testable increment.** zsh (with oh-my-zsh-style prompts and right prompts), fish (autosuggestions
are not read as typed text), bash; CJK, emoji and combining characters are reviewed and echoed correctly;
`tmux` and `screen` panes, `vim`/`htop`/`mc` usable with review and with the "read changes" heuristic
tuned; an 8 h session is stable.

**Scope.** `ext-vte` rules for zsh/fish prompt and suggestion classification (OSC 133 prompt marks
documented as the exact path; heuristics as fallback), wide-character cell/scalar mapping in terminal
review (`LineSource::Terminal`), V4/V5 gates, `tmux` status-line suppression rules as data.
**Agents:** rust-engineer, wasm-engineer (`ext-vte`), linux-platform-engineer (real VTE probes),
test-engineer (V4 corpus), perf-engineer (V5).
**Depends on:** C0 item 3 (`ext-vte` in WASM). **Bake-off:** none.
**Acceptance.** V4, V5; the remaining items of the M6 30-item checklist plus 15 shell/TUI items pass with
the user.

### M17 — Distribution, system integration and onboarding (ADR-0012)

**User-testable increment.** On a fresh Debian 13 GNOME VM: `apt install gorca` installs everything;
the GNOME screen-reader switch (Super+Alt+S and Settings → Accessibility → Screen Reader) starts gorca
instead of Orca; the first start runs a spoken tutorial (choose language, keyboard preset, modifier
key, speech rate; learn the five essential commands with practice); "gorca, help" opens the user guide;
uninstalling restores Orca as the GNOME screen reader. When gorca crash-loops, Orca starts.

**Scope.**
- **Packaging**: Debian source package (debhelper; `cargo-deb` only for dev snapshots), binary packages
  `gorca` (daemon, extensions in `/usr/lib/gorca/extensions`, user unit in `/usr/lib/systemd/user`),
  `gorca-settings`, `gorca-doc`; dependencies at-spi2-core, rtkit (Recommends), speech-dispatcher or
  voicego (one of, §9 Q6), brltty and liblouis (Recommends); reproducible build; lintian and piuparts
  clean; signed apt repository for the alpha (§9 Q1). Paths come from build-time config, never `<repo>`.
- **Takeover of the GNOME switch** (P-15 verifies on GNOME 48): gorca's autostart entry uses the same
  `AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled` as Orca's;
  Orca's entry is masked per user (`~/.config/autostart/orca-autostart.desktop` with `Hidden=true`),
  reversible by a command and by uninstall. gorca still never *writes* `screen-reader-enabled` (decision
  2026-10-14). Identity (R1, `comm=orca`, `org.gnome.Orca.KeyboardMonitor`) is unchanged.
- **Orca fallback**: `gorca-fallback.service` (`OnFailure=` of M11) starts Orca after a crash loop and
  unmasks nothing permanently; gorca announces the handover; the user returns with Super+Alt+G or the
  switch.
- **Migration from Orca**: import of rate, pitch, voice, punctuation, echo and keyboard layout from
  `~/.local/share/orca/user-settings.conf` (read-only, one-shot, reported in speech).
- **Onboarding**: first-run state machine (`NotStarted → Language → Keyboard → Speech → Practice → Done`,
  resumable, skippable with one key), built on `Mode::Chooser` (M15) and the catalog (M12); a practice
  mode that confirms each essential command; "what's new" after an upgrade.
- **User guide** in English and Russian (accessible HTML in `gorca-doc`, opened in the default browser;
  command reference generated from keymap data), plus a quick-reference card.
**Agents:** architect (ADR-0012), linux-platform-engineer (packaging, autostart, P-15, fallback),
tech-writer (guide, tutorial script), rust-engineer (first-run SM, Orca import), test-engineer
(fresh-VM install test, piuparts), reviewer.
**Status (2026-12-24):** released as `v0.9.0` (release candidate). 0.9d1 Debian packaging/apt
staging, 0.9d2 P-15 + takeover + read-only Orca import, 0.9d3 onboarding runtime/CLI and docs
(getting-started/commands/install), 0.9d5 study protocol and 0.9a–0.9c previews are in the
release; ADR-0012/0020 Accepted r2; RC evidence `rc-gates-20261224T152230Z-reUT6s` PARTIAL
(13 PASS / 5 PARTIAL / 0 FAIL). Open after release: piuparts run (CI `lintian` prepared), owner
OpenPGP key ceremony/signed apt publication, GNOME Shell 49 decision. Lintian 2.122 passed
locally (`--fail-on error`, warnings only). 0.9d4 soak/audit is backlog (owner decision
2026-12-24). The takeover
mechanism as built is the dpkg-divert dispatcher (P-15 verified) rather than the draft per-user
mask for deb installs; portable uses the per-user mask.
**Depends on:** M11 (supervisor, fallback), M12 (catalogs), M14 (settings app is packaged), M15
(chooser for the tutorial). Packaging skeleton and P-15 start in Wave 1.
**Bake-off:** none (system integration is fixed by GNOME's mechanisms; P-15 is a verification, not a
competition).
**Acceptance.** Install → speech in ≤ 10 s on a fresh VM with no manual step; switch on/off 20 times
without Orca and gorca fighting (0 double speech, 0 orphan processes); uninstall leaves Orca working;
tutorial completed by the user in Russian and in English; piuparts and lintian clean.
**Risks.** GNOME 48 Shell may start Orca by a path other than the autostart condition (P-15 must read
`refs/gnome-shell` and gnome-session); per-user masking does not cover other users (fine for alpha).

### M18 — Extension SDK preview

**User-testable increment.** A developer follows the guide, generates an extension from a template
(`cargo xtask new-ext`), builds a WASM component, drops it in `~/.local/share/gorca/extensions`, and gorca
loads it with its manifest, permissions and settings (visible in the settings app); a faulty extension is
disabled with one announcement and listed in diagnostics.

**Scope.** WIT 0.2 → **0.9 "preview"** with a written compatibility policy (additive within a minor,
deprecation window), the 0.2 hooks deferred by ADR-0008 Amendment 1 that M15 needs, extension manifest
with declared capabilities (keys, settings schema, message catalogs, app matchers), user extension
directory and precedence over system ones, per-extension state in the state dir (M11), SDK crate
(`gorca-ext-sdk`, MIT/Apache per §9 Q2), template, guide, examples (ext-gnome-shell as the reference).
No signing or store in Phase 3 (Phase 4).
**Agents:** wasm-engineer (lead), architect (ADR-0015 extension API stability), tech-writer, reviewer
(security review of the manifest/capability model).
**Depends on:** M11 (state dir), M12 (catalogs in extensions), M14 (settings schema); the M18a platform
core (WIT 0.9, selectors, patches) depends on **M22a** (ADR-0022 §2.10, owner decision 2026-10-18).
**Bake-off:** none. **Acceptance.** X1 unchanged; a third-party example built outside the repo loads;
fuzzed manifests never crash the host; capability denial tested.

### M19 — Second connector and Newton readiness (ADR-0014)

**Status.** Done in 0.5.0: slices 0.5a–0.5d and the Block 0.5.0 review fixes are implemented and
released (2026-12-22), with the Block 0.5.1 Telegram Web round-2 fixes in 0.5.1; ADR-0014 Accepted
(2026-12-22); M19-1..M19-12 gates pass (evidence in
`docs/reports/2026-12-21-test-engineer-block050-results/` and
`docs/reports/2026-12-22-perf-engineer-block050-m19-gates.md`). Browser applications remain on
AT-SPI in 0.5 (no private-window detection on this source); there is no upstream `accesskit`
dependency; live Newton remains out of scope. See `docs/user-guide/sources.md`.

**User-testable increment.** None for the user (a developer feature): a test app exposed through both
AT-SPI and an AccessKit-tree connector is read once; the connector can be loaded beside AT-SPI from config.

**Scope.** `gorca-connector-accesskit`: consumes AccessKit `TreeUpdate`s (current AccessKit, not Newton's
pinned 0.16 JSON) from an in-process test source and from a socket fed by a test producer; identity
mapping per ADR-0001 N-3 (cursors anchored to container + offset); deduplication policy for an app
exposed by two connectors (N-4: verified process identity `(pid, start)` with `sources.prefer`,
default AT-SPI); `cargo xtask deps` proves the core imports no connector types. Live Newton against
`refs/newton` Mutter branch is **not** in scope (stale since mid-2024, no security, N-1…N-2).
**Agents:** architect (ADR-0014), rust-engineer, test-engineer (N2).
**Depends on:** C0 only. Lowest priority of Phase 3; may slip to Phase 4 without blocking the release.
**Bake-off:** none.

### M22 — Semantic model, one fusion stage and one presentation pipeline (ADR-0022, Accepted)

**User-testable increment.** The same control sounds the same on focus, browse line, quick nav and
review (role, states, position, name once); native GTK4 lists, trees and fields report position,
level, placeholder and shortcuts; state changes of focus ancestors and of browse-activated nodes are
announced; a diagnostics command explains why gorca said a word.

**Slices and dependencies** (ADR-0022 §2.10–§2.11):

| Slice | Content | Depends on | Must land before |
|---|---|---|---|
| **P2-ARIA-0** (Phase 2 polish) | icon-only button tests (after the BT1 repro), MI-1 anchor collapse + inline runs, PR-1 across focus + browse tail, mixed state, cross-surface test | C0 | M22a |
| **M22a** model + fusion + source contract | `gorca-model::sem` (x32 layout: 32 group slots, 18 registered, 128 B `SemEntry`) and `::fact`, `gorca-fuse` (all strata incl. S4 inferred, evidence, taint, hedge, binding generations, `explain`), `gorca-fact-api` (ADR-0024 contract types, pure admission and source state machine), `gorca-sem-atspi` (one normaliser, run inside the AT-SPI crates), ADR-0008 quirk table, registers + `FUSE` in the node writers, `MsgId`/origin on `Segment`, dual-carry with legacy agreement assertions; fake source + pure conformance kit; replaces `web_overlay`/`subtree_label` and the second normaliser; F1–F19, B-FUSE. Critical path ≈ 18–20 days. Spec: `docs/plan/m22a-spec.md` | waves A/B: none; wave C: P2-ARIA-0, CHR-0 | **M18a**, M22b1 |
| **M22b1** focus + changes | `gorca-present` compose/render, rule table, shadow diff; switch `present_focus`/`present_change`/`apply_web_extra` | M22a | M22b2 |
| **M22b2** browse | switch browse line, quick nav, say-all, leads; doc actor `translate.rs`/`live.rs` read `Semantics` | M22b1 | M15 elements list, M10 integration |
| **M22b3** review | switch review/object nav, `review/cluster.rs` | M22b1 | M21 |
| **M22b4** remaining surfaces + extensions | window, notification, where-am-I/info; every extension text path through IR/dedupe/render (WIT 0.9 `present` IR form) | M22b1, M18a | M18b SDK examples |
| **M22c** changes + context | ST-1..6, `ContextTracker`, busy suppression, rate limits | M22b2 | — |
| **M22d** verbosity + native parity | `ReportFlags` gating, presets, GTK4 rows; Qt/LibreOffice rows later | M22b1, M14a | — |

**Order with M18a** (owner decision 2026-10-18, ADR-0022 §2.10): **M22a → M18a**. M18a designs WIT 0.9
on the final model: it freezes the M22a code registries, exposes semantics through accessors (recommended)
or whatever ADR-0019 C-1 picks, ships `present` in the IR-edit form, and plugs the selector engine into
`FUSE` layer S1. M18b (SDK) follows M18a and M22b4.
**Agents:** architect (ADR-0022), rust-engineer (M22a/b), web-a11y-engineer (rule table, NVDA
parity, fixtures), test-engineer (tier-1 array, shadow diff), perf-engineer (B-FUSE, B-SEM-1/2,
M-6b), wasm-engineer (registries, accessors in M18a), reviewer.
**Bake-off:** none; A-vs-C representation micro-bench (2 days) before M22a.
**Acceptance.** ADR-0022 M-1..M-13: P0–P10 and F1–F10 in `cargo test`, zero shadow diff outside
`deviations.toml` per switched surface, M-6/M-6b latency gates, B-FUSE ≤ 2 µs/event p99.

### M23–M25 — Future fact sources (ADR-0024; after M22a, lowest priority after M19)

Each later source implements `FactSource`, passes the M22a conformance kit, gets a core-computed
grant, is off until the user opts in (ADR-0024 TP-2), and needs no core change.

| Milestone | Source | Scope | Depends on | Gate |
|---|---|---|---|---|
| **M23-0** source runtime | — | `FactPort` (per source × writer, capped, token bucket in `offer`), router by pinned scope, source registry runtime, TTL wheel, admission in ≤ 50 µs slices; M-14..M-16 benches (moved out of M22a, review M-3) | M22a | M-14, M-15 (K2 Δp99 ≤ 0.2 ms under flood), M-16 |
| **M23** browser add-on bus | Secondary, T3 | first tasks: TBD-S3 join keys per browser (ADR-0001 §9.3) and native-host pid → browser `AppId` scope pinning incl. Flatpak/Snap (ADR-0024 FS-11); Firefox + Chrome WebExtension (own add-on, no remote code), native-messaging host relaying to a private `AF_UNIX` socket, `gorca-source-webext`; `DomId` and `Structural` anchors; evidence facts (`hint.*`, `layout.*`) and fills of groups AT-SPI cannot express; S3 rule rows; per-site deny list; the add-on itself never reads input values, password/credit-card/OTP fields, private windows or browser-internal pages (TP-3) | M23-0, M18a (`facts` registries) | M-18 binding precision; M-14/M-15 under a real page flood; no K2 regression |
| **M24** local inference facts | Inferred, T2 | ADR-0002 phases 2–3: naming cascade as S4 data (label memory, OCR, image/icon model) via the `gorca-perceive` sidecar; captures from the gorca-helper `CaptureWindowArea` with X-4 masking; `Region`/`Content` anchors; `vis_rev` basis; synthetic nodes for canvas text; full-window OCR as a review surface; calibration sets | M23-0, M22b1 (hedge wording), ADR-0002 §10 capture decision | M-19 precision; M-20 refine; NC-1 never delays step 0 |
| **M25** annotations | Annotation | on-demand summaries and long image descriptions as labelled content utterances (never fused); local model only; prompt-injection rule TP-6 | M24 | latency budget per command; 0 content off-host |

### M20 — Release candidate and closed alpha

**Status (2026-12-25):** `v0.9.0` is released (release candidate) with 0.9a–0.9c, 0.9d0, 0.9d1
Debian packaging/apt staging, 0.9d2 takeover/Orca import, 0.9d3 docs and 0.9d5 study protocol;
patch `v0.9.1` is the fix-forward CI/packaging patch over immutable 0.9.0 (no runtime changes);
patch `v0.9.2` fixes the Cargo 1.99 offline boolean in the source-package job, the only red job
on the `v0.9.1` tag (no runtime changes; `v0.9.0`/`v0.9.1` assets immutable); patch `v0.9.3`
fixes the `v0.9.2` tag testkit/apt-shell failures and a `gorca-fact-api` slice-time test flake
(no runtime changes; `v0.9.0`–`v0.9.2` assets immutable); release `v0.10.0` (2026-12-25) is the
quick-win batch (schema 13 defaults-on with kill-switches and safe mode, universal representation
coverage/cache, NVDA M7 quick-nav/info commands, Telegram Web fixes pin `7f5de7e5…`, W-1/W-0,
ADR-0040 Proposed; see `docs/release/0.10.0-rc-notes.md`);
patch `v0.10.1` (2026-12-25) is a test-only fix-forward over immutable 0.10.0 (X-6 privacy-epoch
assertion and secret-only `whereami` golden; no runtime changes; see
`docs/release/0.10.1-rc-notes.md`);
final RC evidence `rc-gates-20261224T152230Z-reUT6s` is PARTIAL (13 PASS / 5 PARTIAL / 0 FAIL).
By the owner decision of 2026-12-24, 0.9d4 (72 h H5 soak + security/licence audit incl. legal
`LICENSE-EXCEPTION` review) is moved to the backlog and excluded from 0.9.0 acceptance;
RG-2/RG-6 soak and licence-audit verification remain backlog/GA items, and no 0.9.0 claim is
made for them. piuparts has not been run and the owner apt key ceremony/signed apt publication
are open packaging items. See `docs/plan/checklists/0.9.0.md`. 0.11.0 (released 2026-12-25; W-2 Web Bridge, virtual checkable control, schema 14,
terminal/desktop fixes, optional `gorca-webbridge` package; see `docs/release/0.11.0-rc-notes.md`)
is the latest public release; reviewer re-check fixed all four must-fix findings, no blocker;
residuals (W-2a emulator E2E not rerun after must-fix, live browser/signed distribution/doctor
webbridge/Q-7 open, explicit verify-kind timeout speech vs ADR wording, piuparts/apt key
ceremony pending) are recorded in the release report.

**Scope.** Release checklist (all §2.1 gates and Phase 2 gates on one authoritative run on the RC build,
PR-10), H5 72 h soak, versioning and changelog, alpha cohort onboarding (§9 Q1), a feedback channel that is
accessible (plain e-mail or a Git forge issue template; diagnostics bundle attached by the user), weekly
RC builds during the alpha, triage rules (crash and silence bugs block, polish bugs queue).
**Agents:** orchestrator, perf-engineer, test-engineer, tech-writer, reviewer (release review).
**Depends on:** M10, M11, M12, M13, M14, M15, M16, M17 (M18, M19, MP do not block).
**Acceptance (Phase 3 exit).**
- RG-1 every gate green on the RC, authoritative run, results kept.
- RG-2 H5 72 h soak: 0 core restarts; the developer's own 14-day daily use on the RC with 0 unrecovered
  silences (crash reports reviewed). **Backlog for 0.9.0 RC** (0.9d4 owner decision 2026-12-24;
  required before GA/1.0, not claimed for the RC).
- RG-3 fresh-VM install, switch, tutorial, uninstall pass (M17).
- RG-4 Russian and English: 0 untranslated ids; both checklists pass.
- RG-5 at least three blind alpha testers other than the developer complete the onboarding and a
  one-week use without a blocking bug open longer than one RC cycle.
- RG-6 licence chosen and applied to every crate and file header (§9 Q2); third-party licence audit
  (`cargo deny`) clean. **Backlog for 0.9.0 RC** (0.9d4 owner decision 2026-12-24; `LICENSE-EXCEPTION`
  remains DRAFT and external distribution requires owner legal review).

### Track V — voicego (separate repository, parallel)

voicego is the user's AGPL-3.0 Go server (`refs/voicego`); gorca drives it over a process boundary only.
V0 (measure first): end-to-end stop → silence and speak → first audio for SSIP-framed voicego vs
speech-dispatcher on the real PipeWire path, under the L3 storm. V1: merge the P0 stability fixes
(`fix/p0-stability`), panic containment per session, PipeWire sink, sound icons, index marks, voice
inventory per language (needed by M12/M13). V2: the native protocol only if bake-off B-7 (§4) says so.
**Agents:** go-engineer (lead), rust-engineer (`gorca-speech-voicego`), perf-engineer.
**Acceptance for "voicego is the release default"** (§9 Q6): V0 numbers no worse than speech-dispatcher
on every metric, a 72 h soak with 0 server crashes, Russian voices available, sound icons supported.

### Track U — Upstreaming (continuous, never blocking)

Mutter 48.7 stuck grabbed modifier (reproduction from `docs/reports/live-keys-swallowed.md`, patch
offered); at-spi2-core `RegisterEvent` per-app argument (P-11 source finding) and any registry issue
found in M11 soaks; Chromium AT detection without `comm=orca` (path to dropping impersonation, R1);
GTK4 a11y bugs found by M14. Owner linux-platform-engineer; the measure is "filed with a minimal
reproduction and tracked in `docs/upstream.md`", not "merged".

### Stretch MP — Perception layer phases 1–2 (ADR-0002 §13), behind a flag

Semantic find and label memory without pixels ("label this control", encrypted persistence, forget
commands), only if Wave 3 has free capacity. Never blocks M20. Pixels/OCR and MapSurface stay Phase 4.

## 4. Bake-off schedule

Phase 3 is mostly product integration whose choices are fixed by the platform (GTK4 for GNOME settings,
liblouis/BrlAPI for braille, GNOME autostart for takeover) or are cheap to reverse (catalog format behind
`gorca-i18n`). Those are settled by ADRs with short spikes. One decision is genuinely contested and
measurable:

| Bake-off | Starts when | Decision | Judge on |
|---|---|---|---|
| **B-7 speech transport (conditional)** | after V0, **only if** V0 shows SSIP-framed transport costing > 2 ms p99 on stop → silence or speak → first audio vs the server's internal floor | (a) SSIP over a unix socket, tuned (pipelining, no round trip per `SPEAK`, `STOP` on a priority path) vs (b) a voicego native binary protocol (cancel tokens, index marks, per-utterance ids) | end-to-end stop → silence p99 and speak → first audio p99 (PipeWire, real server) idle and under L3-50k; gorca-side K2/L2 Δ; robustness under server kill (H-series); code size and maintenance in both repos |

Decision rule for B-7: (b) wins only with ≥ 30 % lower p99 on both end-to-end metrics and no regression
on robustness; otherwise (a) stays, and the SSIP compatibility path remains the only protocol to
maintain. Rejected bake-off candidates: Fluent vs gettext (reversible behind `gorca-i18n`; I1 gates the
cost), GTK vs other GUI (not contested on GNOME), liblouis vs own translator (no credible alternative),
virtual chooser vs GTK dialog (decided by Wayland focus rules; P-13 spike result attached to the ADR).

## 5. Order and the recommendation

```
C0 (M8, M9, B-5, ext-vte) ──┬─► M12a seams ──┬─► M12 ──► M13 ─────────────┐
                            │                ├─► M15 (chooser, list, find) ┤
                            │                ├─► M10 integration ──────────┤
                            ├─► M11 ─────────┼─► M14 ──► M18              ├─► M17 ──► M20 (RC, alpha)
                            ├─► M16 ─────────┘                            │
                            ├─► M10 backend + ADR-0009 (no deps) ─────────┘
                            ├─► M19 (any time, lowest priority)
                            └─► P2-ARIA-0 ──► M22a ──┬─► M18a ──────────────┬─► M18b
                                                     └─► M22b1 ─┬─► M22b2 ──► M15, M10 integration, M22c
                                                                ├─► M22b3 ──► M21
                                                                ├─► M22b4 (after M18a) ─┘
                                                                └─► M22d (after M14a)
Track V (V0 → V1 → B-7?)  and Track U run alongside everything.
M17 packaging skeleton + P-15 start in Wave 1; MP only if Wave 3 has capacity.
```

**Start first (Wave 1, as soon as C0 items 1–2 merge): M11 and M12a together, plus the M10 backend,
the ADR-0009…0013 drafts, P-13/P-14/P-15 spikes, the M17 packaging skeleton and V0.**
Rationale: M12a is a mechanical sweep across every presenter, so it must land before anyone adds new
strings (same reason as Phase 2's P0 seams); M11 makes every later milestone's failures recoverable and
gives the alpha its diagnostics; both touch disjoint files (CF-7). The braille backend and V0 have no
dependency on anything.

Wave 2: M12 (rest), M15, M16, M14, M10 integration, M13. Wave 3: M17, M18, M19, then M20.

**Product features (amendment 2026-10-17, `docs/plan/phase-3-features.md` §12):** F0 quick wins (lock keys,
capital pitch, speech history review, battery, sleep toggle) join Wave 1; **M15a** (`Mode::Chooser`/`Mode::Prompt`,
command list, history and notification lists) moves ahead of M15 into late Wave 1; **M14a** (profiles and
verbosity, ADR-0016) precedes the M14 GUI; **M21** (review everywhere and pointer, ADR-0006 amendment 2) is
Wave 2; M13 gains `CueSink`/`gorca-cues` and dictionary import (ADR-0017).

**Semantics (amendment 2026-10-18, owner decision; ADR-0022 Accepted 2026-10-26):** Phase 3 starts with
P2-ARIA-0 → **M22a**, then **M18a** on the final model (supersedes "Phase 3 starts with M18a" of
2026-10-17 for that slot). M22b1 runs in parallel with M18a; M22b2 precedes M15 and M10 integration;
M22b3 precedes M21; M22b4 follows M18a and precedes M18b; M22d follows M14a. **Amendment 2026-10-19 (proposed, owner question D-6 in `docs/reports/m22a-kickoff.md` §5):** per-app/site mode defaults (owner, DP-3) live in profiles (ADR-0024 §2.13). M14a-core (ADR-0016 layer stack, triggers, origin-layer edits, vendor profiles, `browse.*` mode keys, migration of the CHR-0 interim per-app mode table; no GUI) may take the free cargo slot of M22a wave A **only once ADR-0016 is written and accepted** (write it during wave A); otherwise it keeps its Wave 2 slot after M22a wave B. **Update 2026-10-19:** ADR-0016 is Accepted (r3.1, `docs/adr/0016-profiles.md`); its slices P1–P3 (pure `gorca-config`) may take the free slot now, P4–P5 follow, P6 (browse keys + CHR-0 table migration) waits for CHR-0 to merge, P7 (exe/URL/title inputs) for M22a wave C; see the M14a block below. Future sources: M23-0 runtime, then M23–M25 (ADR-0024). M22a/b own
`gorca-core/present/`, `browse/present.rs` and `doc_actor/` while they run: schedule them after the M12a
sweep (or fold M12a's catalog ids into M22b), and serialise with M15 on `browse/`.

## 6. Parallelism and file ownership

| Area (crate / path) | C0 | M10 | M11 | M12 | M13 | M14 | M15 | M16 | M17 | M18 | M19 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| `gorca-i18n` (new), catalogs `i18n/` | | r | | **W** | w | w | w | w | w | w | |
| `gorca-core/present/`, `commands/` | W (M8/M9) | w | w (notices) | **W** (sweep, M12a) | | w | w | w | w | | |
| `gorca-core/browse/`, `doc_actor/` | **W** | w | | w (lang) | | | **W** | | | | |
| `gorca-core` chooser mode (`chooser/`, new) | | | | | | | **W** | | w (tutorial) | w | |
| `gorca-core/terminal.rs`, `extensions/ext-vte` | **W** (port) | | | w | | | | **W** | | | |
| `gorca-speech` (verbalizer, dictionaries, segments) | | | | **W** (lang tables) | **W** (dict, icons) | | | | | | |
| `gorca-speech-voicego`, `-ssip` | | | | w (voice switch) | w | | | | | | |
| `gorca-braille` (new), `gorca-braille-brlapi`, `gorca-output-api` | | **W** | | r | | | | | | | |
| `gorca-config` | | w (schema) | **W** (migration) | w | w | w | | | w (Orca import) | w | |
| `gorca-daemon` (supervisor, watchdog, Control API) | w | w | **W** | w | w | **W** (control) | w | w | w | w | w |
| `gorca-settings` (new app) | | | | | | **W** | | | | | |
| `gorca-ext-api`, `gorca-ext-host`, WIT | W (ext-vte) | | w (state dir) | w (msg ids) | | w (schema) | w (0.2 hooks) | | | **W** | |
| `gorca-connector-accesskit` (new) | | | | | | | | | | | **W** |
| `contrib/systemd`, `debian/`, autostart | | | **W** (units) | | | | | | **W** | | |
| `contrib/gnome-shell-extension` (ShellHelper) | | | | | | | w (clipboard) | | | | |
| `bench/e2e`, `crates/gorca-bench` | w | w | w | w | w | w | w | w | w | w | w |

W = owns, w = small additive edits. Conflict rules (Phase 2 CF-1…CF-5 retired with Phase 2):

- **CF-6** C0 items 1–3 (M8, M9, `ext-vte`) merge before M12a's sweep starts; the sweep is one PR merged
  quickly, and every open branch rebases on it immediately.
- **CF-7** M11 owns `gorca-daemon` supervision/watchdog and `contrib/systemd`; M14 owns the Control API
  module in the daemon; both add one `wire_*` function each (Phase 2 convention).
- **CF-8** `gorca-config` schema changes are serialised: one schema version bump per merge, migration and
  fixture in the same PR (PR-9); the orchestrator merges in arrival order.
- **CF-9** Catalog files are append-mostly; ids are never renamed in Phase 3 (deprecated ids stay until
  Phase 4) so translations never conflict.
- Safe parallel sets: {M11, M12a, M10 backend, V0, P-13/14/15, M17 skeleton}; {M12, M15, M16, M10
  integration, M14}; {M13, M14, M18, M19}; {M17, M18, M19, MP}.

## 7. New documents this plan creates

| Document | Owner | Needed by |
|---|---|---|
| ADR-0009 braille | architect | M10 |
| ADR-0010 localisation, message catalog and language switching | architect | M12a |
| ADR-0011 control API and settings app | architect | M14 |
| ADR-0012 distribution, GNOME integration, Orca coexistence and onboarding | architect | M17 |
| ADR-0013 supervision, crash recovery, diagnostics and config migration | architect | M11 |
| ADR-0014 second connector and Newton readiness | architect | M19 |
| ADR-0015 extension API stability (WIT preview policy) | architect + wasm-engineer | M18 |
| ADR-0005 amendment: `Mode::Chooser`; `docs/design/modes.md` update | architect | M15 |
| `docs/bakeoff/b7-speech-transport/SPEC.md` (only if triggered) | architect | Track V |
| `docs/upstream.md` (filed upstream issues) | linux-platform-engineer | Track U |
| `docs/user-guide/{en,ru}/` | tech-writer | M17 |
| `docs/plan/checklists/M10.md` … `M20.md` (two language columns) | tech-writer | each milestone |
| `docs/plan/phase-3-features.md` (product features: profiles, help, lists, dictionaries, cues, review everywhere) | architect | F0, M12–M15a, M21 |
| ADR-0022 semantic model, fusion and presentation pipeline (Accepted 2026-10-26) | architect | M22a, then M18a |
| ADR-0016 configuration profiles and verbosity; ADR-0017 speech text processing and audio cues; ADR-0006 amendment 2 (review everywhere, pointer); ADR-0002 amendment (graph seams) | architect | M14a, M13, M21 |

ADR numbers are the next free ones on 2026-10-16; the orchestrator renumbers if any is taken first.

## 8. Cross-cutting risks

- **Scope.** Phase 3 has more breadth than depth. Mitigation: M19 and MP are explicitly droppable; M18 is
  a preview; the release (M20) depends only on M10–M17.
- **Single dev host and load noise.** Unchanged from Phase 2; PR-10 and labelled results. The 72 h soak
  needs a host window without agent benches (orchestrator schedules it).
- **No braille hardware and no alpha testers yet.** Braille is validated virtually until §9 Q1/Q4 are
  answered; RG-5 depends on recruiting testers early (start in Wave 1, not at M20).
- **GNOME integration assumptions** (autostart condition, activation tokens, clipboard) are unverified;
  P-13/P-14/P-15 are the first tasks of their milestones and can change M14/M15/M17 scope.
- **voicego is cross-repo and AGPL.** gorca only talks to it over a socket; release default follows §9 Q6.
- **Hot-path regressions from breadth.** Catalog, language segments, dictionaries and braille all touch
  the presentation path; I1/D1/B1 deltas are gated on every merge, not only at M20.
- **Takeover safety.** A broken gorca with Orca masked would leave a blind user without speech; the
  fallback (H2) and the unmask command are acceptance items of M11/M17, not polish.

## 9. Questions for the user

| # | Question | Options | Recommendation (default if unanswered) |
|---|---|---|---|
| Q1 | Who is the Phase 3 release for, and how is it distributed? | (a) closed alpha: 3–10 blind testers you know, Debian 13 GNOME, signed apt repo; (b) public beta; (c) only you | **(a)**, recruited in Wave 1 so they are ready at M20. Public beta and Debian upstream inclusion are Phase 4. |
| Q2 | Licence (still `TBD` since 2026-10-12; required before anyone else gets a build) | GPL-3.0-or-later / LGPL-2.1-or-later (like Orca) / MPL-2.0 / MIT OR Apache-2.0 | **GPL-3.0-or-later for gorca, MIT OR Apache-2.0 for the WIT files and `gorca-ext-sdk`** so third-party extensions may use any licence. voicego stays AGPL-3.0; it is a separate process, so no conflict. Medium confidence: a legal preference of yours overrides. |
| Q3 | How should gorca become "the" screen reader? | (a) keep its own toggle (Super+Alt+G), Orca stays GNOME's reader; (b) take over GNOME's screen-reader switch, Orca masked per user and started automatically if gorca crash-loops; (c) replace the `orca` binary system-wide | **(b)**. Reversible, per user, no root, and the switch blind users already know works. The GDM login screen keeps Orca in Phase 3. |
| Q4 | Braille: do you or your testers use a display, which model, and which tables (Russian literary, computer braille, English grade 2)? | in Phase 3 / Phase 4 | **In Phase 3** (M10), Russian and English computer braille plus literary tables via liblouis; validated on a virtual display until a real one is available. |
| Q5 | Languages and voice switching | (a) English + Russian, automatic voice switching by `lang` and by script, on; (b) same, switching off by default; (c) more languages | **(a)**. Catalogs for other languages are accepted later from translators; nothing in the design is two-language specific. |
| Q6 | Speech for the release | (a) voicego track in Phase 3; release default = voicego only after it passes the Track V gates, otherwise speech-dispatcher; (b) voicego required for the release; (c) voicego after Phase 3 | **(a)**. `--speech=auto` already prefers voicego when healthy; the package depends on one of the two. |

Owner answers recorded 2026-12-19 (`docs/decisions.md`):

- **Q1:** the alpha cohort starts at 0.1; 0.1 is distributed as a plain binary in `/usr/local/bin/gorca`
  (no apt repository yet). Q3–Q6 remain open unless noted below.
- **Q2 (licence):** formalization deferred; not blocking.
- **Audio cues (0.2):** use the speech-dispatcher compatibility backend with fixes S-1..S-3 now; voicego
  cues later over the protocol-compatible `SOUND_THEME` extension.
- **M18/M19 timing:** deferred; both remain non-blocking and may move to 1.x.
- **Soaks:** the 8 h terminal and 72 h run soaks are deferred; 0.1 is not blocked on them.
- **Backward compatibility:** not a goal; gorca may break or drop old formats and interfaces freely.

## 10. Phase 4+ horizon

- **More applications**: LibreOffice (Writer, Calc), Thunderbird (`ext-thunderbird`, ADR-0008 W2), Electron
  apps (VS Code, Element), GTK/libadwaita app-specific polish driven by alpha feedback.
- **Login and system**: GDM greeter and first boot, Debian installer handoff, multi-user Orca masking.
- **Perception**: ADR-0002 phases 3–4 (pixels via `org.gorca.ShellHelper`, OCR eng+rus, MapSurface),
  local image descriptions.
- **Newton live**: a real Wayland-native connector once Newton/Mutter upstream has an access-controlled
  channel and a current AccessKit wire format (N-1, N-2); dual exposure in production.
- **Public release**: public beta, Debian/Ubuntu archive inclusion, extension signing and a catalog,
  more UI languages, braille input (contracted typing), dropping Orca impersonation as upstream fixes land.
- **Beyond GNOME**: only if the core-as-API holds (no core change needed for another compositor's input
  and identity seams); no KDE-specific design until then.
- **Immersive representation (research preview and deferred stack)**: the 0.6.0 research preview is
  specified by ADR-0036 (`docs/adr/0036-math-representation-preview.md`), with the math vision in
  `docs/reports/2026-12-19-math-researcher-immersive-representation-vision.md` and the dissertation
  analysis in `docs/reports/2026-12-22-math-researcher-dissertation-060.md`; the Block 0.7.0
  model-free content backend is specified by ADR-0037
  (`docs/adr/0037-content-backend-070.md`) with the Degtyar analysis in
  `docs/reports/2026-12-23-math-researcher-degtyar-070.md`, and its conditional 0.8.0 learned
  sidecar/weight-pack roadmap is not yet approved. The deferred stack
  (ONNX/`gorca-perceive` sidecar and e5 semantic find, OCR/SigLIP/pixels, MapSurface/SOM,
  HNSW/ANN, label memory/persistence, RDF/OWL/SHACL, FLF/DLF output switching, abstractive
  summaries, personalization, blind-user study/default-on) remains for later phases; the preview
  is opt-in and not default-on.
