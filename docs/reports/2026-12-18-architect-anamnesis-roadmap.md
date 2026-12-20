# gorca anamnesis and version-layer roadmap proposal

Date: 2026-12-18 (verification pass 2026-12-19). Author: architect. Status: advisory report for
the owner; no code or desktop state was touched. Sources: `main` at `8259c9d4`, git history,
`docs/decisions.md`, `docs/adr/`, `docs/plan/`, `docs/reports/`, README, CHANGELOG and direct
grep of crates. Every number below is either measured in this pass or cites the file it came
from; estimates are marked "estimate".

## 0. One-paragraph answer

In 20 calendar days (2026-10-12 to 2026-10-31, 15 active days, 1438 commits) the team built a
complete, well-tested reader engine for GNOME/Wayland: AT-SPI ingress and mirror, raw-socket
drain, keyboard monitoring and injection, one fused semantic model with one presentation
pipeline (`PresIr`), speech over SSIP and voicego, en/ru message catalogue, Shell/Terminal/
Firefox/Chromium support, profiles, mouse emulation, and a WASM extension and plugin host.
`main` holds 41 crates under `crates/` (including 5 bench crates), 3 extensions and `xtask`,
with 3665 test attributes (3547 + 118 + 67; grep count) and 90 integration test files. There
has been no commit since 2026-10-31 (7-week gap), the version is `0.0.0`, there are no release
tags other than the 8 `legacy/*` cut-over tags, Phase 2 was never formally closed ("Phase 2
done" is absent from `docs/decisions.md`; 10 of 12 acceptance steps passed on 2026-10-18 and
the 8 h terminal soak was deferred), and Phase 3 is marked "Proposed" with the first wave
(M11 hardening, M12/M13/M14/M15/M17/M18/M19) mostly unstarted. The base is strong enough to
ship an installable closed alpha after a short hardening and packaging layer; the roadmap below
turns Phase 3 milestones into versions 0.1 to 1.0 without inventing parallel tracks.

## 1. Anamnesis: what was built, layer by layer

### 1.1 Repo and history shape

- History: 1438 commits from 2026-10-12 to 2026-10-31 02:55 (`8259c9d4`); active days:
  12–20, 23–27, 31 October. Nothing in November or December 2026.
- Branches: 187 total, 170 merged into `main`; 17 unmerged/leftover. Tags: 8
  `legacy/<surface>-last` markers, no release tags. `Cargo.toml` version `0.0.0`.
- Workspace: 41 directories under `crates/` (36 product/support crates + 5 bench crates:
  `gorca-bench`, `-bench-b1`, `-bench-b2`, `-bench-mirror`, `-bench-web`), `extensions/`
  (`ext-gnome-shell`, `ext-vte`, `ext-test`) and `xtask`.
- Tests: 3547 `#[test]`/`#[tokio::test]` attributes in `crates/`, 118 in `extensions/`, 67 in
  `xtask/`; 90 integration files under `crates/*/tests/`. Two TODO/FIXME markers (scout).
- Docs: 24 ADRs in `docs/adr/` (0001–0033 with gaps: 0009, 0011–0015, 0017, 0020, 0023 never
  written; 0009 reserved for braille), 245 files in `docs/reports/`, `docs/decisions.md`
  (490 lines, last entry 2026-10-31), plans in `docs/plan/` (`phase-2.md`, `phase-3.md`,
  `phase-3-features.md`, `m8-spec.md`, `m9-spec.md`, `m22a-spec.md`, 8 checklists),
  `docs/design/{browse-mode,extensions,modes}.md`, user guides `docs/user-guide/{mouse,profiles}.md`,
  `README.md`, `README.ru.md`, `CHANGELOG.md` (`[Unreleased]`, no released section).

### 1.2 Layers as implemented on `main`

| Layer | What exists on `main` | Evidence (paths) |
|---|---|---|
| **Platform / ingress** | AT-SPI2 connector; raw-socket drain with per-app lock-free coalescer; hybrid native mirror (focus-window prefetch, B-1); keyboard monitoring via Mutter a11y interface under Orca identity; pointer/keys through `gorca-helper` Shell extension and libei/xkb; application identity helper unit reading `/proc` outside user namespaces; systemd user units with sandbox | `crates/gorca-connector-atspi`, `gorca-ingress`, `gorca-mirror`, `gorca-dbus`, `gorca-input-*`, `gorca-shell-helper`, `gorca-rt`; ADR-0001, ADR-0004; `contrib/systemd/`; `docs/reports/2026-10-26-linux-platform-identity-helper.md` |
| **Model / fusion** | One fused semantic model: `SemEntry` x32 layout (128 B, 32 group slots, provenance tag, taint/hedge), single FUSE stage per node writer, one presentation record `PresIr` v1; legacy presenters and attribute maps deleted, lint `cargo xtask legacy` rule 12 bans them; secret mark sticky and shared across speak/log paths (rule 14) | `crates/gorca-model`, `gorca-fuse`, `gorca-sem-atspi`, `gorca-present`, `gorca-present-ir`, `gorca-fact-api`; ADR-0022 (Accepted, epoch closed 2026-10-25, `b099e424`), ADR-0024 (Proposed); README Status; `xtask` |
| **Native surfaces** | Commands, keymap (NVDA/Orca presets, desktop/laptop layouts), "where am I", settings v0 TOML with hot reload; text/caret/word/line echo and unified editing across GTK3/GTK4, gedit, GNOME Text Editor, terminals and web editables; review cursor, object nav, flat review; GNOME Shell/desktop (windows, dialogs, notifications, Alt+Tab, OSD, lock keys, battery); GNOME Terminal (VTE) with streaming screen review re-anchored by content; Firefox browse mode at NVDA parity; Chromium browse mode; browse Enter pointer fallback; list/set positions on web treap | `crates/gorca-core`, `gorca-text`, `gorca-doc`; `extensions/ext-gnome-shell`, `ext-vte`; ADR-0003, 0005, 0006, 0007, 0008, 0016, 0018, 0025, 0030; `docs/user-guide/{mouse,profiles}.md`; reports `2026-10-27-adr-0030-lp-a-b.md`, `2026-10-31-telegram-tab-flapping-esc-enter.md` |
| **Output** | Speech client abstraction: speech-dispatcher over SSIP and voicego; priority-aware lane, failover, cancellable utterances; punctuation levels, per-language symbol tables (en, ru), capitals via word/pitch/sound (sound cue path partial); speech history (100 entries, secret-safe); en/ru message catalogue (664 messages, generated `MsgId`, plural rules, extension namespaced catalogues, `xtask strings` rule); audio-cue seam `CueSink`/`SpeechCmd::Cue` wired to speech-dispatcher `SOUND_ICON`, silent on voicego until a proposed `SET self SOUND_THEME`; braille crate is a stub only | `crates/gorca-output-api`, `gorca-speech`, `gorca-speech-ssip`, `gorca-speech-voicego`, `gorca-i18n`, `gorca-braille-brlapi` (36 lines stub); ADR-0007, ADR-0010 (accepted, M12a), ADR-0033 (accepted); `docs/reports/f0-quick-wins.md`, `m12a-catalogue.md`, `2026-10-27-audio-cues-review.md` |
| **Input policy / configuration** | Typed profile layer stack L0–L6 with app/window/context/site triggers, origin-layer edits, save-to-global, per-app sleep mode, `profile*` chords; `[report]` verbosity field plumbing; mouse emulation through helper virtual pointer; add-on input policy (item focus, pass-key sets, `gorca+Shift+F2` toggle) as manifest/data; runtime CPU dispatch (`gorca-cpu`: detection, capability proof, 3 AVX2 kernels, env disable, wired into daemon/core/text/connector) | `crates/gorca-config` (`profiles/`), `gorca-cpu`, `gorca-core/src/browse/passkeys.rs`; ADR-0016 r3.1 (Accepted; slices P1–P6 done, P7–P8 open per decisions 2026-10-19), ADR-0025 (Accepted), ADR-0027 (Accepted, implemented in part §15), ADR-0032 IP-1/IP-2 (Accepted r3, IP-3 open) |
| **Extensions / plugins** | WASM extension host (wasmtime) with frozen interface `gorca:ext` 0.4.0; Shell and Terminal run as extensions; WASM Component Model plugin runtime (experimental, `[plugins] enabled = false` by default): trust tiers, default-deny capabilities, system scopes, fuel/wall budgets, strikes, MAC-verified `.cwasm` cache, one actor per plugin with bounded key-path wait; statistical scheduler SPS (`scheduler = "labels"` remains default), hybrid-CPU placement and `/dev/cpu_dma_latency` idle lease; first-party `telegram-web` plugin; third-party site plugins with `gorca plugin install/info/trust`, package digest and trust file, live directory/config watch | `crates/gorca-ext-api`, `gorca-ext-host`, `gorca-plugin-host`, `gorca-plugin-sched`, `extensions/`, `plugins/telegram-web/`; ADR-0019 (Proposed, partly superseded), ADR-0026 (r2 Proposed on paper, implemented through M18a-5), ADR-0031 (Accepted r2, slices 12a–12c done, 12d–12h open), ADR-0032; reports `2026-10-25-wasm-engineer-m18a-1-plugin-host.md`, `2026-10-27-m18a-12a.md`, `2026-10-27-m18a-12bc.md` |
| **Quality / process** | Every user path has an e2e gorca-side latency gate; private-session harness (`tests/{harness,web,term,shell,edit}`, `gorca-testkit`); `xtask` dependency/layer/legacy/strings/secret lint rules; per-milestone checklists `docs/plan/checklists/`; replay-gate cut-over corpora; fault-injection hooks (M5); benchmarks in `gorca-bench*`; Phase 2 acceptance run with raw results (2026-10-18) | `xtask/`, `crates/gorca-testkit`, `crates/gorca-bench*`, `tests/`, `docs/plan/checklists/`, `docs/reports/phase2-acceptance.md` |

### 1.3 Milestone ledger (Phase 2, Phase 3 work done, Phase 3 remaining)

Status is read from code, ADRs and `docs/decisions.md`; "planned" means the design or plan
exists but no implementation is on `main`.

| Milestone | Status | Evidence / notes |
|---|---|---|
| M1 commands/keymap/settings | Done | `gorca-core/src/commands`, ADR-0005; acceptance m1 PASS |
| M2 mirror / B-1 | Done | `gorca-mirror`; B-1 judged, hybrid arm adopted |
| M3 text/caret/echo | Done | ADR-0007; unified editing report 2026-10-17 |
| M4a/M4b review + Shell | Done | ADR-0006; `ext-gnome-shell`; acceptance m4 PASS |
| M5 extension host | Done | ADR-0008; `gorca-ext-host`; `gorca:ext` 0.4.0 |
| M6 GNOME Terminal | Done, follow-ups open | `ext-vte`; acceptance m6 PASS with intermittent Alt+Tab silence (1/3 repeats); 1.2 h soak 0 aborts, 8 h soak deferred |
| M7/M8 Firefox browse + parity | Done | B-6/B-7 web mirror; m7/m8 PASS (77 and 46 gated rows) |
| M9 Chromium | Done, 4 parity steps fail | m9 m7 PASS; `M8-FL`/`M8-FLS` deterministic fail (flat review on Chromium pages; Firefox passes) |
| C0 Phase 2 close-out | Partial | M8/M9 merged; topology resolves `lanes-rt`; `ext-vte` present; ADR-0008 `disabled_quirks` status not verified in this pass; low-load reruns, M6/M8/M9 user checklists, ADR-0001 §17.2 sign-offs open; "Phase 2 done" not recorded |
| F0 quick wins | Done | lock keys, capital pitch, speech history, battery, sleep; `docs/reports/f0-quick-wins.md`; caps sound not working (README) |
| M12a catalogue | Done | `gorca-i18n`, 664 messages en+ru (ru marked for native review), `xtask strings` |
| M14a profiles | Partial (P1–P6 of P1–P8) | `gorca-config::profiles`; Site triggers (P7), extension schemas, `browse.mode_default` application open (decisions 2026-10-19) |
| M22 semantic model | Closed on `main` | ADR-0022; epoch closed 2026-10-25, legacy removed, `xtask legacy` rule 12; M22d report-flag adoption not confirmed done |
| M18a plugin model | Partial (M18a-0..5; 12a–12c) | Plugin host, SPS, placement, idle lease, telegram-web, third-party site plugins install/trust; application-scope plugins 12d–12h, WIT 0.11 slice WIT-11, warm hook, third-party profiles open; plugins experimental/off by default; SPS not default (missed some gate) |
| M14a-adjacent F0 / ADR-0025 mouse | Done | mouse guide; QM-1 (Orca laptop click chord) open |
| ADR-0027 CPU dispatch | Partial | CD-0, CD-1 (bench + env/order; CI matrix and SDE jobs not run), CD-2 first 3 kernels, daemon/plugin wiring; CD-P, cache key CD-W, CD-B1 open |
| ADR-0030 list positions | Partial (LP-a, LP-b) | `gorca-doc` setrank, `gorca-present::position`; LP-c (WIT `extent`) open; follow-ups: verdict cache, Chromium pointer fallback refusal |
| ADR-0031 third-party plugins | Partial (12a–12c) | site plugins + `gorca plugin` CLI; app scopes 12f/12g/12h types only; QL-10..14 open |
| ADR-0032 input policy | Partial (IP-1, IP-2) | manifest v3, `NodePolicy`, `PassIndex`, active pass; IP-3 persistent `[[input.profile]]` + CLI not in code (grep found only settings types) |
| ADR-0033 audio cues | Partial | `SpeechCmd::Cue`/`CueSink` wired; speech-dispatcher path has queued long-icon defect under review (S-1..S-3); voicego proposal unimplemented; default theme shipped in `packaging/sounds` |
| M10 braille | Not started (stub) | `gorca-braille-brlapi/src/lib.rs`; ADR-0009 not written |
| M11 hardening | Not started | no supervisor/watchdog/panic bundle/safe-mode/config `schema_version` migration on `main`; ADR-0013 not written |
| M12 localisation proper | Mostly done via M12a | remaining: per-segment voice switching by `lang` (`docs/reports/m12a-catalogue.md:29`), settings diagnostics English until M14 |
| M13 speech completeness | Partial | capital pitch done (F0); cue seam/ADR-0033 done; dictionaries, symbol layering, capital earcon, indentation/progress tones, ADR-0017 not written |
| M14 / M15 / M15a / M21 | Not started | no `Mode::Chooser`/`Prompt` in `gorca-core`; no elements list/find; ADR-0011/0021/0029 proposed; M21 review-everywhere open |
| M16 terminal completeness | Not started | zsh/fish/wide-character corpus and 8 h soak open (see M6/m6-impl report) |
| M17 distribution | Not started (pieces only) | `contrib/systemd/`, `install-dev.sh`, `packaging/udev`, `packaging/sounds`, `tools/build-plugins.sh`; no `.deb`, no autostart takeover, no Orca fallback unit, no tutorial/guide |
| M18 SDK preview | Partial | WIT 0.11 draft in `wit/drafts/`; no SDK docs/samples; extension ABI 0.4.0 frozen |
| M19 Newton | Not started | only AT-SPI connector exists |
| M20 RC / closed alpha | Not started | no release process, no version tag |
| ADR-0028 virtual actions | Accepted, not implemented | WIT draft `wit/drafts/gorca-ext-0.11-vactions/`; no `vactions` code on `main` |
| ADR-0029 synthetic nodes | Proposed, not implemented | dependency on fused-value category feed fix noted |
| ADR-0024 fact runtime (M23-0) | Proposed, not started | contract types exist in `gorca-fact-api` (pure admission/state machine); FactPort/registry/TTL runtime is M23-0 |

## 2. Current status

### 2.1 What is on `main`, and in what state

- **Enabled by default:** the reader as a daily driver for the developer (owner's services:
  `gorca.service`, `gorca-identity.service`, Shell helper extension; preview env only sets
  `RUST_LOG`). Commands, keymaps, speech over voicego/SSIP, text and terminal, Shell, Firefox
  and Chromium browse mode, profiles (P1–P6), mouse emulation (opt-in), catalogue en/ru.
- **Experimental / off by default:** plugin runtime (`[plugins] enabled = false`;
  scheduler default `"labels"`, not SPS; third-party plugins require explicit `gorca plugin
  trust`). Telegram Web plugin is first-party, validated mostly in private sessions, breaks
  with Telegram markup churn.
- **Partial / degraded:** speech-dispatcher cues (long default icons can queue before
  speech; review asks fixes or off); voicego cues silent; caps "sound" not working; runtime
  CPU dispatch partly landed; Chromium flat review 4 parity steps fail; terminal intermittent
  silence after Alt+Tab; C1hs lost-5-of-1200 flake unexplained; release-profile clippy fails
  (`gorca-mirror/src/store/mod.rs:1305`); b1 acceptance harness has no `l4_announce_ms`
  producer and fidelity flaps.
- **Stub / absent:** braille, Newton connector, settings GUI, packages, onboarding,
  supervision/recovery, dictionaries, elements list/find, virtual actions, synthetic nodes,
  app-scope plugins, plugin store.

### 2.2 Phase 2 acceptance state (not closed)

`docs/reports/phase2-acceptance.md` (run 2026-10-18, main `1308ae05`): 10/12 steps PASS;
m9 Chromium m8 FAIL (4 steps); b1 judge FAIL (timeout a1, fidelity flap a2, missing
`l4_announce_ms`). The 1.2 h soak had 0 aborts, 0 reader deaths, 27 floods, worst flood key
p99 0.79 ms, reader ~1% CPU; RSS series polluted by swapping; 8 h soak (plan gate "zero
aborts in an 8 h soak") not run. Fix list items 1–9 mostly remain: only runner `--quick` is
marked done in the report. The C0 acceptance ("`docs/decisions.md` records Phase 2 done ...
user has run M6/M8/M9 checklists") is not met: no such decision line; checklists in
`docs/plan/checklists/phase2-acceptance.md` are unticked.

### 2.3 Doc-versus-main discrepancies

| Document statement | Reality on `main` | Action |
|---|---|---|
| `docs/plan/phase-3.md`: "Status: Proposed (2026-10-16)"; "Starting point: M8/M9 in flight; all strings English literals" | M8/M9 merged; M12a, F0, M22, M14a P1–P6, M18a partial, ADR-0027/30/31/32/33 landed | Update status to Active; add progress ledger (this report §1.3) |
| `docs/plan/phase-2.md`: Status "Proposed (2026-10-13)"; C0 acceptance demands "Phase 2 done" | Phases 2 almost complete, no closure record, 8 h soak and checklists missing | Either close C0 via 0.1 or record explicit deferral for the 8 h soak/checklist |
| `docs/decisions.md` last entry 2026-10-31 | 7-week gap; no record of Phase 2 non-closure, roadmap, cleanup | Add entries for this report and cleanup; keep decisions authoritative |
| `README.md` "Planned, not done": "Runtime CPU feature dispatch (ADR-0027, proposed; not part of main)" | `gorca-cpu` is a workspace dependency of daemon, core, text, connector and on `main`; ADR-0027 Accepted, implemented in part | Mark as implemented in part; list open slices |
| `README.md`: "third-party plugins are not loaded in the product yet" | Site plugins load after `gorca plugin install/trust` (12b/12c) with `[plugins] enabled`; app plugins and store absent | Reword to "site plugins only; trusted; app scopes pending" |
| `README.md`: extension interface "frozen until extensions and plugins share one ABI" | WIT 0.11 draft exists in `wit/drafts/` (warmup + vactions + synth structure); not adopted | Keep frozen statement; mention draft in progress |
| `README.md` missing: ADR-0030 positions, ADR-0032 input policy, ADR-0033 cues | Implemented/partial as above | Add to Status and Planned |
| `CHANGELOG.md` "[Unreleased]" newest entry "2026-10-24 to 2026-10-26" | 10-27..10-31 work (LP-a/b, IP-1/2, cues, enter pointer fallback, telegram fixes) absent from header range (some listed below) | Bring up to date; promote to 0.1.0-alpha when tagged |
| ADR-0018 "Proposed (draft)" | Terminal live review shipped (README + decisions 2026-10-17) | Mark Accepted / implemented |
| ADR-0026 "Proposed" | Plugin runtime implemented (M18a-0..5, 12a–12c) behind experimental flag | Mark Accepted with implementation note and open QP defaults |
| ADR-0031 status (Accepted r2) but slices unstated | 12a–12c done; 12d–12h open | Add slice status table |
| ADR-0019 Proposed, §2.2/I-1/C-1 superseded by ADR-0026 | Partially delivered via 0026/0031; remaining value is ecosystem/store/ABI stability | Narrow to remaining scope (ADR-0020 packaging/signing/store) or supersede |
| ADR-0024 Proposed | Contract types (`gorca-fact-api`) and S4 stratum exist in M22a; runtime M23-0 not started | Keep Proposed; note which parts are implemented |
| Missing ADRs referenced by Phase 3: 0009 braille, 0011 control/settings, 0012 distribution, 0013 supervision, 0014 connector, 0017 speech text/cues | Not in `docs/adr/` | Write before their milestones (0013 first, for 0.1) |
| Phase 3 plan open questions Q1–Q6 (`phase-3.md` §9), QF-1..6, QL-10..14, QS-1..3 | Some answered later in decisions (e.g. profile chords, ADR-0032 QW), but Q1 audience, Q2 licence remain visibly open (RG-6, C0) | Collect answers in one owner block before 0.1/1.0 |

### 2.4 Repo hygiene state (not a blocker, but noisy)

- `bench/`, `refs/`, `research/` are tracked/partially tracked with links to the missing
  offload directory `/www/templehouse/data/offload`; `git status` shows deleted `bench/...`
  entries plus untracked `bench/`, and truncated lists of deleted `refs/`/`research/` — these
  are not real deletions, do not commit them as deletions.
- 16 modified files under `.claude/` (agent definitions, settings) — local orchestration
  config; `.claude/CLAUDE.md` is local-only, never commit.
- Untracked docs: several review reports and `.patch` probes under `docs/reports/`
  (2026-10-26/27) plus `.claude/agent-memory/{c-cpp-engineer,python-engineer}/`,
  `.claude/agents/orchestrator.md`, `.claude/hooks/`, `.claude/skills/{adr,gate,live-test}/`.
- 17 unmerged branches out of 187; 170 merged branches still present.

## 3. Gap analysis against the product goals (`CLAUDE.md`)

| Goal / principle | Evidence today | Gap | Severity for alpha/1.0 |
|---|---|---|---|
| **Keypress → speech p99 < 15 ms gorca-side** | Phase 2 acceptance: m1 K2 0.198 ms, R1 0.275 ms, m3 C1 0.66 ms, m8 keys <0.5 ms, storm p99 5.3 ms; most gates 10x inside | Chromium FC1 7.2 ms (12x Firefox, still inside gate); C1hs 5/1200 loss flake unexplained; no CI regression run on release profile; release clippy fails | Alpha blocker: freeze one authoritative run + repeatable CI |
| **Stale speech cancelled immediately** | Speech lane + epoch cancellation, acceptance C2/E1/stop gates pass | None known on core; cue queue on speech-dispatcher can delay next utterance (S-1..S-3) | Fix before shipping cues enabled |
| **Never block: deadlines on every IPC** | Actors + per-call deadlines in connector/mirror; storm 10k/50k p99 5.3 ms lost 0 | Third-party plugin budgets exist but no adversarial audit; fact-source quarantine/revocation runtime (M23-0) absent; hung-app coverage beyond tested suites unverified | Harden in M11/0.1; audit in 0.5 |
| **Event storms 10k+/s** | Storm suite passes in private session; 1.2 h soak clean | 8 h soak (M6 gate) and 72 h (M11 gate) not run; Telegram SPA churn showed Gecko focus/repair edge cases | 0.1 requires 8 h soak; 0.9 requires 72 h |
| **Crash isolation** | Plugin actors orphan wedged instances (`ActorLost`), wasmtime budgets; extension host traps | No daemon supervisor/watchdog/panic report/safe mode/orca handover; no state directory service wiring | Blocking for "survives itself" (M11, 0.1) |
| **Core is an API; pluggable connectors** | `connector-api`/`-atspi`, `doc-source-api`/`-atspi`, `fact-api`, `output-api`, `input-api`; no connector types imported (xtask rules); ADR-0001 layered | Only AT-SPI connector; Newton not started (M19, 0.6); browser bus/add-on fact sources designed only (ADR-0024, M23) | Not blocking 0.1–0.4; required for platform claim at 1.0 or explicitly deferred to 1.x |
| **App-specific behavior in extensions** | Shell and Terminal policies as extensions/plugins; web product rows in `gorca-config/product/web-apps.toml`; Telegram plugin | Some Firefox/Chromium behaviour lives in core web engine + connector quirk tables (ADR-0008 deliberate tiering); third-party app plugins not supported yet | Acceptable per ADR-0008; document |
| **GNOME only, no hard-coded GNOME in core** | Shell helper + systemd integration isolated; core traits connector-neutral | None visible; `shell-helper` is allowed platform surface | OK |
| **Polish order: Shell/desktop, Terminal, Firefox, Chromium** | Shell/desktop complete incl. mouse; Terminal strong; Firefox strong (NVDA parity harness); Chromium works | Terminal zsh/fish/wide chars, Alt+Tab silence; Chromium flat review 4 steps, address bar/tabs not tuned; LibreOffice later | Fix Firefox/Chromium regressions and terminal gaps in 0.3 |
| **Speech is a separate service** | SSIP + voicego clients, failover, lane, voice/prosody; no in-process synthesis | voicego SOUND_THEME proposal pending; default backend choice Q6 unanswered; speech-dispatcher cue icon problem | Resolve Q6 and voicego cue extension in 0.2/0.3 |
| **Foundation first / extensible** | Strong model/pipeline, lint rules, replay gates, 3665 tests | No settings UI, packaging, tutorial, crash recovery, braille, dictionaries, elements list/find, store/signing | Covered by 0.1–0.9 |
| **Safety / secrets** | Sticky secret mark, shared secret test, rule 14 lint, history redaction, diagnostics redaction not built yet | M11 diagnostics redaction must be designed/tested; third-party plugin consent UI basic CLI only; flatpak identity unverified | M11/0.5 |

## 4. Proposed version ladder (first closed alpha to 1.0)

Rules for this ladder: every version is a user-visible layer with measurable exit gates; every
version maps to existing Phase 3 milestones (no parallel tracks invented). `main` as of
2026-10-31 is treated as the **0.1 baseline** (unreleased `0.0.0`). Versions 0.1–0.6 are
closed-alpha builds delivered only to the owner's cohort; 0.9 is the release candidate; 1.0 is
general availability. Phase 3's "closed alpha" (M20) is re-anchored: its cohort mechanics and
RG gates move to 0.9/1.0, while alpha testers start receiving builds from 0.1. M18/M19 remain
non-blocking for 1.0, as in Phase 3 (`M20 depends on M10–M17; M18, M19 do not block`).

Effort figures are rough estimates assuming the same agent+orchestrator pipeline (Phase 2
M1–M9 and M22a closed in days per milestone); external waits (owner answers, native-speaker
review, blind testers, VM packaging tests) will dominate later versions.

### 0.1 — Alpha 1: "Survives itself and installs"
- **Target user:** owner plus 2–3 technically comfortable blind testers on Debian 13 /
  GNOME 48 (cohort agreed with owner; Phase 3 Q1).
- **Layer/goal:** close out Phase 2 and make the reader recoverable and installable. No new
  reading features.
- **Scope / milestones:**
  - C0 close-out: fix Chromium `M8-FL`/`M8-FLS` (owner call: extend the Firefox fix or
    XFAIL the 4 steps for m9); root-cause terminal Alt+Tab silence and C1hs loss; fix b1
    harness (`l4_announce_ms` or drop gate; fidelity retry); release-profile clippy fix;
    VD tab-switch rig; authoritative full acceptance run; 8 h terminal soak (VK); owner
    M6/M8/M9 checklist; ADR-0001 §17.2 sign-offs.
  - M11 (ADR-0013 written by architect first): systemd supervisor state machine
    (`Restart=on-failure`, 200 ms, burst 3/60 s, `OnFailure=gorca-fallback.service`),
    `Type=notify` watchdog with round-trip ping, panic hook local crash report, redacted
    `gorca diag` bundle, safe mode, config `schema_version` migration chain with backups,
    `StateDirectory=gorca`, fault-injection tests H1–H4, 24 h H5 soak.
  - M17 slice 1: packaging skeleton (build-time paths, user units, data/extension dirs,
    `.deb` dev snapshot), Orca fallback unit, undoable `comm=orca`/identity unchanged;
    P-15 spike verifying GNOME 48 screen-reader switch path.
  - Docs/reset: version bump to `0.1.0-alpha.1` (or `0.1.0` with prerelease tag), CHANGELOG
    section, README/phase-3/decisions sync, ADR statuses.
- **Exit criteria (measurable):**
  - One authoritative acceptance run on the release build: all suites PASS (m1, m3, m4, m6
    fake+real, m7, m8, m9 incl. Chromium FL/FLS resolved, storm 10k/50k, x1, b1 rankable);
    every latency p99 inside its gate, cap 15 ms; release clippy clean.
  - VK 8 h soak: 0 `gnome-terminal-server` aborts, 0 reader deaths, 0 flood prompts lost;
    RSS/swap logged.
  - H1–H4 fault injection each actor transition as specified; kill -9 → speech resumes
    within 2 s with "gorca restarted"; 3 crashes/min → Orca handover, no gorca-killed
    foreign processes; diagnostics bundle contains no typed text, password or document text.
  - Fresh Debian 13 GNOME 48 VM: install `.deb` → speech in ≤ 10 s; config from pre-M11
    `gorca.toml` migrates with backup.
- **Dependencies:** owner decision on Chromium FL/FLS (fix vs XFAIL); offload mount
  restored for bench runs; ADR-0013.
- **Effort:** 2–3 active weeks + 1 night soak (estimate).

### 0.2 — Alpha 2: "Configurable without a text editor"
- **Target user:** non-technical blind testers who will not edit TOML; Russian and English.
- **Layer/goal:** complete speech and configuration layers.
- **Scope / milestones:** M12 remainder (per-segment language voice switching; settings
  diagnostics localisation), M13 (ADR-0017: dictionaries + NVDA/Orca import, symbol layering,
  capital earcon, indentation/progress tones; ADR-0033 cue fixes S-1..S-3 and voicego
  SOUND_THEME follow-up or ship SD cues off), M14a tail P7–P8 (site triggers, extension
  schemas, apply `browse.mode_default` at first focus), M14 (ADR-0011 Control API
  `org.gorca.Control1` + accessible GTK4 settings app; profiles/dictionaries/voices/cues/
  commands; speech viewer in Phase 4 but settings viewer basics here).
- **Exit criteria:**
  - `cargo xtask strings`: 0 untranslated ids en/ru; native-speaker review sign-off of
    Russian catalogue and both user checklists pass (Q5).
  - Settings app is keyboard/screen-reader usable end-to-end: every setting reachable,
    changes apply live, profiles/dictionary/voice editable; no TOML required for common tasks.
  - Gates: K2 unchanged, D2 dictionary p99, AC1 cue dispatch ≤ 20 µs, AC2 key→cue first
    audio gate if audio cues ship (revisit sidecar gate vs speech-server cue), P1/P2 profiles
    gate; menu/mode latency unchanged.
  - Mixed-language text switches voice per `lang` segment in en/ru tests; secret redaction
    unaffected.
- **Dependencies:** owner Q5/Q6 (languages, default speech server), ADR-0011/0017.
- **Effort:** 3–4 weeks (estimate).

### 0.3 — Beta 1: "Complete browser, terminal and review"
- **Target user:** blind testers using browser and terminal as primary daily tools.
- **Layer/goal:** close the NVDA/Orca daily-command gap.
- **Scope / milestones:**
  - M15a (`Mode::Chooser`, `Mode::Prompt`, command list, speech-history list, notification
    list) and M15 (elements list, find, copy/clipboard via ADR-0021 S2/S3, virtual page
    selection).
  - M21 (review everywhere, ADR-0006 amendment 2: text line source, mode cycle with
    Document, ShellHelper pointer, mouse commands, `review.where`, copy marks, R2–R4 parity
    incl. Qt/Electron, GV-1..5 seams).
  - ADR-0028 virtual actions (VA-1.. slices, WIT-11 with warm hook) and ADR-0029 synthetic
    nodes; ADR-0032 IP-3 persistent input profile; ADR-0030 LP-c extent fact.
  - M16 terminal completeness: zsh/fish/wide-character corpus V4, terminal find/flood
    summaries from ADR-0018 if not already covered, 8 h soak regression.
  - Chromium focus-latency watch (FC1 7.2 ms) and address-bar/tab tuning if in scope.
- **Exit criteria:**
  - Firefox and Chromium M8 parity 100% (Chromium FL/FLS green); elements list/find/chooser
    gates CH1 (10k items: 5 ms / 2 ms); copy works on both engines (Chromium `DocTextSelections`
    and Firefox paths) without regressing Ctrl+C pass-through rules (QS answers).
  - R2–R4 review/object matrix passes incl. Qt/Electron; pointer commands respect helper
    consent; V4 terminal corpus 0 wrong characters on bash/zsh/fish; VK 8 h 0 aborts.
  - Virtual actions/synthetic nodes: T3 restrictions enforced (no pointer/keys/Enter/virtual
    buttons for third-party), verbosity `report.*` fields wired, latency gates untouched
    (K2 path bounded wait met).
- **Dependencies:** ADR-0021/0029 accepted; QS-1..3, QL-10..14; Mode::Chooser blocks M17
  tutorial and M21 results.
- **Effort:** 4–6 weeks (estimate).

### 0.4 — Beta 2: "Reads by touch"
- **Target user:** blind braille display users (or considered optional if owner Q4 defers).
- **Layer/goal:** M10 braille, ADR-0009.
- **Scope / milestones:** `gorca-braille-brlapi` real backend (brlapi/BrlAPI, liblouis
  tables), display state machine, routing keys, braille output of focus/change, review,
  browse, line navigation, secret handling; config in profiles; braille gate matrix; packaging
  recommends brltty/liblouis.
- **Exit criteria:** focus/caret → braille write p99 ≤ 15 ms gorca-side; routing-key matrix
  tests; liblouis table corpus en/ru; 0-display path no overhead/regression; braille checklist
  with a tester who owns a display.
- **Dependencies:** M14 settings app (braille settings), ADR-0009, braille hardware tester.
- **Effort:** 2–3 weeks + hardware test (estimate).

### 0.5 — Beta 3: "Ecosystem preview"
- **Target user:** plugin authors and testers; owner's add-on ambitions (ADR-0019, ADR-0031).
- **Layer/goal:** M18 SDK preview and third-party plugin platform.
- **Scope / milestones:** M18 (WIT 0.11 adoption after WIT-11 slice, SDK docs, samples,
  vendor profiles/dictionaries/symbol catalogues/menu-items), ADR-0031 slices 12d–12h
  (application-scope plugins, identity evidence Exe/Snap/Flatpak/Desktop, system scopes
  package `gorca.system-scopes`, terminal policy scope), ADR-0024 M23-0 runtime (FactPort,
  registry, TTL/flood benches, O(1) revocation), ADR-0019/0026 acceptance and QP defaults,
  signing/reproducible-build/store design (new ADR-0020), plugin consent UX beyond CLI.
- **Exit criteria:** third-party isolation audit passes (no pointer/keys/invoke on T3,
  budget/strike/revocation tests, memory caps, no secret exfiltration via facts/logs); two
  external developers build a working site plugin from the SDK docs alone; reproducible
  `.wasm` digest and trust flow documented; `[plugins] enabled` default decision recorded
  (stays off until audit).
- **Dependencies:** M14a/M13 (profiles, dictionaries), ADR-0020, QL-10..14.
- **Effort:** 3–4 weeks (estimate).

### 0.6 — Beta 4: "Second connector and new fact sources" (non-blocking for 1.0)
- **Target user:** Wayland-native future users; platform completeness.
- **Layer/goal:** M19 ACCESSKit/Newton readiness or connector; M23 browser bus.
- **Scope / milestones:** M19 (Newton connector via `connector-api`/`doc-source-api`,
  identity and transport gaps from Newton prototype: no security in prototype, version drift;
  side-by-side with AT-SPI on same model; ADR-0014), M23 browser add-on bus (ADR-0024
  secondary source with taint/hedge, opt-in, local-only privacy), M24/M25 optional behind
  flag; GV seams only if 0.3 left them.
- **Exit criteria:** two connectors active simultaneously on one fused model with no core
  connector imports (`cargo xtask deps` rules); contract conformance kit green; no latency
  regression on AT-SPI paths; M23 security review (private windows, secret fields skipped,
  grants revocable O(1)).
- **Dependencies:** M18/ADR-0024 runtime; Newton/Mutter branch state (last activity
  mid-2024, refs/newton).
- **Effort:** 2–4 weeks (estimate; research risk high).
- **Note:** may ship as 1.1/1.2 if 0.9 is ready earlier, consistent with Phase 3 "M19 does
  not block M20".

### 0.9 — Release candidate
- **Target user:** expanded closed-alpha cohort; release engineering.
- **Layer/goal:** complete distribution, onboarding and release gates (M17 full + M20).
- **Scope / milestones:**
  - M17: Debian source/binary packages (`gorca`, `gorca-settings`, `gorca-doc`), reproducible
    build, lintian/piuparts clean, signed apt repository; GNOME screen-reader switch
    takeover via same autostart condition + reversible Orca masking; Orca fallback; Orca
    settings import; first-run tutorial state machine (language, keyboard, speech, practice)
    on M15a chooser; "what's new"; user guide en/ru generated command reference; quick card.
  - M20: release checklist, authoritative full gate run on RC build, 72 h H5 soak, versioning
    and changelog, weekly RC builds, accessible feedback channel, triage rules.
  - Security audit: sandbox units, identity helper, plugin trust, secrets, diagnostics
    redaction; licence audit (`cargo deny`, RG-6) after Q2 answered.
- **Exit criteria:** RG-1 all gates green on RC authoritative run; RG-2 72 h soak 0 core
  restarts + developer's 14-day daily use with 0 unrecovered silences; RG-3 fresh-VM
  install/switch/tutorial/uninstall pass; RG-4 0 untranslated en/ru ids, both checklists;
  RG-6 licence chosen and applied, `cargo deny` clean; switch on/off 20x with 0 double
  speech, 0 orphans; piuparts/lintian clean.
- **Dependencies:** M10–M17 complete (or explicit waivers), Q1–Q6 answers, signed repo keys.
- **Effort:** 2–3 weeks work + 2–4 weeks cohort/soak calendar (estimate).

### 1.0 — General availability
- **Target user:** any blind Debian 13 / GNOME 48 user.
- **Layer/goal:** trustworthy public product; Phase 3 exit RG-5.
- **Scope:** stabilise what 0.9 shipped; no new feature layer except fixes and docs; decide
  whether M18/M19 included (if not, 1.1).
- **Exit criteria:** all 0.9 gates re-run on 1.0 build; RG-5 at least three blind alpha
  testers other than the developer complete onboarding and one week of use with no blocking
  bug open longer than one RC cycle; no open P1 (crash/silence/security) bug; upgrade path
  0.9 → 1.0 and uninstall verified; stable WIT/extension ABI documented (frozen); release
  notes, README/guides updated; support channel and licence files complete.
- **Dependencies:** alpha feedback cycle.
- **Effort:** 4–6 weeks alpha/beta feedback (estimate).

### 4.1 Mapping table (version -> Phase 3 milestones)

| Version | Milestones newly completed | Already in `main` baseline | Plan amendments needed |
|---|---|---|---|
| 0.1 | C0 tail, M11, M17 slice 1, release housekeeping | Phase 1/2 M1–M9, F0, M12a, M22, M14a P1–P6, M18a-0..5/12a–c, ADR-0025/27/30/31/32/33 partial | Split M17 into slice 1 (0.1) and full (0.9); move closed-alpha cohort start to 0.1; write ADR-0013 |
| 0.2 | M12 rest, M13, M14a P7–P8, M14 | — | Write ADR-0011, ADR-0017; ADR-0033 supersedes cue sidecar part of M13 |
| 0.3 | M15a, M15, M21, M16, ADR-0028, ADR-0029, ADR-0032 IP-3, ADR-0030 LP-c | ADR-0030 LP-a/b, ADR-0032 IP-1/2 | Accept ADR-0021/0029; keep M18/M19 out of blocking path |
| 0.4 | M10 | — | Write ADR-0009 |
| 0.5 | M18, ADR-0031 12d–12h, ADR-0024 M23-0 | ADR-0031 12a–12c | Accept ADR-0019 (narrowed) and ADR-0026; write ADR-0020 |
| 0.6 | M19, M23 (optional M24/25) | — | Write ADR-0014; explicitly non-blocking for 1.0 |
| 0.9 | M17 full, M20 RC | — | Update phase-3 M20 exit wording from "closed alpha" to "RC"; keep RG-1..RG-6 as 0.9/1.0 |
| 1.0 | RG-5, GA | — | Record licence Q2 |

Phase 3 plan needs a status/roadmap revision: mark it Active, move completed items to a
"Done" ledger (this report §1.3 is the seed), replace "Wave 1/2/3" start order with this
version ladder, state which ADRs are missing (0009, 0011, 0012, 0013, 0014, 0017, 0020), and
resolve the contradiction that M18/M19 "do not block M20" while the ladder places 0.5/0.6
before 0.9 (mark them as "may slip to 1.x").

## 5. Recommended immediate next step (after the 7-week gap)

**Recommendation: resume with 0.1 — Phase 2 close-out and M11 hardening, plus packaging
skeleton — not with new features.** Rationale: every later milestone inherits supervision,
diagnostics and config migration; Phase 2's only open gates are a short fix list plus one
overnight soak; an installable, recoverable alpha creates the feedback loop the roadmap needs.
This matches Phase 3's own Wave 1 recommendation (M11 first), with M12a already done.

Order of work:
1. **Day 0 (orchestrator/tech-writer/architect):** repo and docs cleanup (see below); record
   the roadmap decision in `docs/decisions.md`; ask owner the blocking questions: Q1 alpha
   cohort size and privacy expectations, Q2 licence, Q3/Q4/Q5/Q6 (takeover, braille,
   languages, default speech server), Chromium FL/FLS fix-vs-XFAIL call, whether audio cues
   ship in 0.2 with speech-dispatcher fixes or wait for voicego, whether M18/M19 may slip to
   1.x.
2. **Parallel track A (perf/test/web/linux engineers):** Phase 2 acceptance fix round —
   Chromium flat review, terminal Alt+Tab silence with focus trace, C1hs stress loop, b1
   harness, release clippy, VD rig; then full authoritative run and 8 h VK soak in a night
   window (quiet-host reverted afterwards; no live-session writes).
3. **Parallel track B (architect -> rust-engineer/linux-platform-engineer):** architect
   writes ADR-0013 supervision/crash/diagnostics and ADR-0012 distribution skeleton notes;
   implement M11 (units, watchdog, panic hook, diagnostics, safe mode, migration,
   `StateDirectory`) and M17 slice 1 (packaging skeleton, fallback unit, P-15 spike reading
   `refs/gnome-shell` and gnome-session; verify GNOME 48 switch path in a private session).
4. **Free-slot track C (once M11 files are claimed, disjoint crates):** I write ADR-0011 and
   ADR-0017; start M14a P7–P8 (`gorca-config`) and M12 per-segment voice (speech crates) or
   M13 dictionaries design; do not add new spoken strings before M12a conventions are
   respected (`xtask strings`).

Cleanup items (state, not blockers; none require live-desktop changes):
- Restore the offload mount or replace tracked broken links `bench/`, `refs/`, `research/`
  with a clean ignored/untracked layout so `git status` stops reporting fake deletions; do not
  commit deletions. Keep existing benchmark/test results (never delete failing results).
- Triage the 17 unmerged branches (archive or delete after checking; 170 merged branches
  can be pruned locally), keep the 8 `legacy/*` tags.
- Commit the untracked review reports/probes under `docs/reports/` (or explicitly ignore
  `.patch` probes if that is the convention); keep `.claude/` local config changes out of
  commits (`.claude/CLAUDE.md` is local-only).
- Docs sync: mark ADR-0018 Accepted/implemented; ADR-0026 Accepted with implementation
  status and open QP defaults; ADR-0019 narrowed/superseded in part; ADR-0027 implementation
  note current; add slice status to ADR-0031 and ADR-0032; update README "Planned, not done"
  (CPU dispatch, third-party site plugins, cues, positions, input policy); update
  `docs/plan/phase-3.md` status and progress ledger; add 10-27..31 items to CHANGELOG and
  create the 0.1 release section; record in `docs/decisions.md` that Phase 2 is formally
  closed only when the 8 h soak and owner checklists complete, or that closure is deferred
  to 0.1.
- Fix `~/.config/gorca/preview.env` note only (owner-side, not repo): debug logging for
  plugin diagnostics can stay until telegram-web stabilises; no agent edits it.

## 6. Open questions for the owner (via orchestrator)

1. Q1 audience/cohort: who are the 2–3 first alpha testers, and is a signed local apt repo
   acceptable for 0.1 or is a local `.deb`/tarball enough?
2. Q2 licence: still TBD; blocks 0.9/1.0 (RG-6) and third-party plugin distribution (0.5).
3. Chromium M8-FL/FLS: extend the Firefox flat-review fix (preferred for parity) or XFAIL
   the 4 steps for the m9 suite so C0 can close?
4. Audio cues: ship speech-dispatcher cues with review fixes S-1..S-3 in 0.2, or disable
   cues until voicego `SOUND_THEME` exists (voicego is a separate track)?
5. M18/M19 timing: accept 0.5/0.6 as non-blocking layers that may move to 1.1/1.2 if 0.9
   is ready, or keep them mandatory before 1.0?
6. Q3–Q6 from `phase-3.md` §9 (switch takeover, braille support, languages, default speech
   server) and open ADR questions QS-1..3, QL-10..14, QP defaults: answer in one block before
   0.2/0.3.

## 7. Key evidence paths

- History/state: `git log` (HEAD `8259c9d4`, 1438 commits), `Cargo.toml:13` (`0.0.0`),
  `docs/decisions.md` (last line 2026-10-31), `CHANGELOG.md`, `README.md` Status and
  "Planned, not done".
- Plans: `docs/plan/phase-2.md` (§3 milestones, §5 order), `docs/plan/phase-3.md` (§0 goal
  table, §1 starting point, §3 milestones incl. C0/M11/M17/M20, §5 order, §9 questions),
  `docs/plan/phase-3-features.md` (§12 roadmap, §13 gates, §14 questions),
  `docs/plan/checklists/phase2-acceptance.md`.
- Acceptance: `docs/reports/phase2-acceptance.md` (10/12 steps, fix list 1–9, 1.2 h soak).
- ADRs: `docs/adr/0001`–`0033`; statuses quoted in §2.3. Implemented evidence:
  `crates/gorca-cpu`, `crates/gorca-config/src/profiles/`, `crates/gorca-doc/src/web/doc/setrank.rs`,
  `crates/gorca-present/src/position.rs`, `crates/gorca-speech/src/cue.rs`,
  `crates/gorca-output-api/src/cue.rs`, `crates/gorca-i18n/catalog/`,
  `crates/gorca-braille-brlapi/src/lib.rs`, `contrib/systemd/`, `packaging/`,
  `plugins/telegram-web/`, `extensions/ext-vte`.
- Reports cited: `docs/reports/f0-quick-wins.md`, `m12a-catalogue.md`,
  `2026-10-25-wasm-engineer-m18a-1-plugin-host.md`, `2026-10-26-linux-platform-identity-helper.md`,
  `2026-10-27-adr-0030-lp-a-b.md`, `2026-10-27-adr-0032-ip1-ip2.md`,
  `2026-10-27-audio-cues-review.md`, `2026-10-27-m18a-12a.md`, `2026-10-27-m18a-12bc.md`,
  `2026-10-31-telegram-tab-flapping-esc-enter.md`.
