# Block 0.9.0 slice 0.9d plan: release candidate product work

Date: 2026-12-24. Author role: architect. Status: design + plan for orchestrator/owner; no code
implemented, nothing committed, no live-session action taken. Companion ADRs:
[ADR-0012](../adr/0012-distribution.md) (distribution: Debian packages, apt repository, GNOME
switch takeover, Orca import, onboarding, compliance) and
[ADR-0020](../adr/0020-packaging-signing-store.md) (plugin/extension/weight-pack packaging,
signing and local catalog). Both ADR numbers were free (0012 and 0020 were the two gaps Phase 3
referenced at `docs/plan/phase-3.md:281-282`; the highest existing is 0039).

## 1. Answer in one page

- **Prerequisites done:** ADR-0012 and ADR-0020 are written as **Proposed r1** and are
  implementable; no further architectural blocker remains for 0.9d. Owner confirmations (keys,
  host/URL, takeover mechanism, legal review, cohort, weights pack) are §9.
- **0.9d0 quick fixes:** weights `verify` format-label bug (`gorca.weights.v1` printed for v2
  packs, `crates/gorca-daemon/src/weights.rs:72,142`), plugin-hints runtime residual closure,
  explicit content/experience map source selector in `Mode::Map`.
- **0.9d1 Debian packages + apt repo:** `debian/` source and five binary packages (`gorca`,
  `gorca-braille-helper`, `gorca-settings`, `gorca-doc`, `gorca-archive-keyring`), unpacked
  static-musl daemon in the `.deb`, vendored offline source package, reproducible two-clean-build
  gate, apt `trixie` `main`/`preview` metadata, owner-local OpenPGP signing, GitHub Pages
  `apt-repo` branch (recommended), CI source/binary/lint/piuparts/apt staging jobs.
- **0.9d2 GNOME switch takeover + Orca handover + Orca import:** P-15 verified first; deb uses a
  dpkg-divert replacement of `orca-autostart.desktop` that dispatches to Orca when the per-user
  marker is absent and to a lifecycle-bound `gorca.service` when enabled (automatic Orca restore
  on uninstall); portable uses per-user mask + explicit disable; Orca settings imported
  read-only with confirmation and spoken summary.
- **0.9d3 first-run tutorial + guide:** resumable chooser-based onboarding state machine
  (`onboarding.toml`, no schema 13), "what's new" on upgrade, accessible en/ru user guide with
  generated command reference, quick-reference card and man page; `gorca-doc` package.
- **0.9d4 72 h private-session soak + security/licence audit:** H5 procedure in a private
  headless session, audit reports, SPDX/cargo-deny/cargo-about/DEP-5 copyright, legal review of
  `LICENSE-EXCEPTION` as a hard RC-distribution gate.
- **0.9d5 study protocol/cohort prep:** finalize the draft pre-registration protocol, en/ru
  consent/task/TLX materials, analysis plan with pre-set boundaries, data handling, owner
  cohort confirmation; no participant data collected in 0.9d.
- **Safety:** every takeover, switch, package, unit, gsettings and soak experiment runs in a
  private headless session with private runtime/buses/HOME; nothing in 0.9d changes the live
  desktop, switch, units, autostart or Orca. Live verification is an explicit owner action.

## 2. Starting point (verified)

- **Release 0.8.1** (2026-12-24): portable tarball only; no `debian/`, no apt repo; binaries
  static-musl (46.0 MB unpacked / 10.8 MB UPX; startup 2.7 vs 825 ms), host-glibc
  `gorca-braille-helper` requiring glibc ≥ 2.39; default paths `/usr/local/bin/gorca`,
  `/usr/local/lib/gorca/extensions`, `/usr/lib/gorca/addons`, `/usr/share/gorca/sounds/default`;
  units hard-code `/usr/local/bin/gorca` (`contrib/systemd/*`).
- **0.9a–0.9c surfaces present in the tree** (as reported by the 0.9c evaluation report
  `docs/reports/2026-12-24-rust-engineer-0.9c-evaluation.md`): GRU model/checkpoint, experience
  map + full `Mode::Map` (`map.open` etc.), learned v2 pack, hierarchy/grouped Related, `browse.gist`,
  advisory `PluginHints` store wired into elements/suggestions, 2-hop offline evaluation; the
  protocol draft is `docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`.
- **Missing for 0.9d:** `debian/**`; apt repo tooling/docs; rendered unit templates; takeover
  dispatcher, marker and `dpkg-divert` scripts; `gorca takeover` / `gorca import-orca` /
  `gorca tutorial` / `gorca help`; onboarding state machine and `onboarding.toml`; system-wide
  Shell extension packaging; en/ru HTML guide, generated command reference, quick-reference card,
  man page; `tests/harness/soak/**`; audit tooling/reports; provider materials.
- **Known quick defects:** `crates/gorca-daemon/src/weights.rs:72,142` print the constant
  `WEIGHTS_VERSION` (`gorca.weights.v1`) as `format` for v2 packs; plugin-hints runtime residual
  closure; no explicit map-source selector when both content and experience maps are ready
  (`cmd_map_open` is content-first with experience fallback, `crates/gorca-core/src/map/commands.rs:33-35`).
- **Licence state:** GPL-3.0-or-later core, `gorca-ext-api`/`gorca-i18n` MIT OR Apache-2.0,
  `LICENSE-EXCEPTION` still **DRAFT** (legal review pending), `THIRD-PARTY.md` and
  `about.toml` exist, `THIRD-PARTY-LICENSES.html` generated at release time and not committed.

## 3. Slices

### 3.1 0.9d0 — Quick fixes (immediate, disjoint from product work)

| Id | Item | Files/crates | Agents | Exit / evidence |
|---|---|---|---|---|
| **QF-1** | Weights `verify` format label: print the actual pack header format (`gorca.weights.v1` or v2) in text and `--json` instead of `WEIGHTS_VERSION`; add a v2 fixture test and keep v1 metadata-only assertions; include header format in `PackSummary`/`PackHeader` accessor | `crates/gorca-daemon/src/weights.rs`, `crates/gorca-content/src/weights.rs`, fixtures/tests | rust-engineer | v1 and v2 `verify` tests pass; JSON `format` equals file format; no tensor values printed |
| **QF-2** | Plugin-hints runtime residual: close the 0.9c residual end-to-end with a fixture plugin — `nav.quicknav_hint`/`landmark_hint`/annotation hints appear as attributed hedged details in elements/suggestions, never override observed labels/order, never add or auto-enable behaviour, are retracted on revocation/mask/scope close, no auto speech, explain shows provenance; canary with secret/private contexts | `crates/gorca-core/src/chooser/**`, `crates/gorca-core/src/commands/**`, `crates/gorca-plugin-host/**`, tests, `docs/guide/writing-a-plugin.md` | web-a11y-engineer/wasm-engineer, rust-engineer, test-engineer | private-session fixture + canary; 0.8.1b/0.9c residual marked closed in status/evidence |
| **QF-3** | Map source selector command: when both content and experience maps are ready, an explicit chooser/command selects which source `Mode::Map` opens (provisional name `map.source` or equivalent confirmed against 0.9b command table; no default binding; no auto speech; per-field `report.*` only if any extra notice is added) | `crates/gorca-core/src/map/**`, `crates/gorca-core/src/commands/table.rs`, `crates/gorca-i18n`, tests | rust-engineer, test-engineer | state tests for both sources and unavailable fallback; no default bindings added; en/ru catalogs |

`0.9d0` has no dependency on ADR-0012/0020 implementation; it can land with 0.9e or before 0.9d1.

### 3.2 0.9d1 — Debian packages and apt repository build

| Field | Detail |
|---|---|
| **Scope** | `debian/` (control, rules, changelog, DEP-5 copyright, install/docs maps, source format, README.source, conffiles, keyring package); unit templates (`contrib/systemd/*.service.in`, `@BINDIR@`) and install-dev migration; `tools/release/{build-deb.sh,build-source-package.sh,build-apt-repo.sh,sign-apt-repo.sh}`; Debian `main`/`preview` metadata; CI jobs (`debian-source`, `debian-binary` twice for reproducibility, `lint`, `piuparts`, `apt-repo` staging); `docs/release/apt-repo.md`, process/portable/install guide updates; first build measures deb size and startup |
| **Files** | `debian/**` (new), `tools/release/*`, `contrib/systemd/*`, `tools/install-dev.sh` (template reuse only), `.github/workflows/ci.yml`, `docs/release/**`, `docs/user-guide/install.md` |
| **Agents** | release-engineer (lead), linux-platform-engineer (unit templates/udev/shell extension install, helper packaging), rust-engineer (version injection, `--no-upx` build hooks), test-engineer (chroot/piuparts/fresh-VM acceptance), tech-writer (README.source, apt-repo guide), reviewer (packaging review) |
| **Depends** | ADR-0012; P-15 not required for base .deb, required for the autostart diversion file; runs in parallel with 0.9a–c and 0.9d2/3; uses current `main` and is rebuilt on the RC tag |
| **Exit criteria** | Source package builds offline from `orig` (vendored Cargo + libxkbcommon) in the pinned Debian 13 image; two clean `.deb` builds byte-identical (or residual explained and fixed before RC); `.buildinfo` emitted; lintian clean with documented overrides (unstripped static binary, `/usr/libexec`); piuparts install/purge/upgrade clean; `apt` repo staging verifies from a clean chroot with a test key and fails closed with a wrong key; `apt install gorca` in a clean container starts and speaks (install→speech ≤ 10 s protocol on a fresh VM, owner/test-engineer); no live session touched |
| **Safety** | All build/install/chroot/VM tests use a scratch root/chroot or private VM, never the host's `/usr`, units, session or home; never run `apt` or `systemctl` on the live system; `ci-env.sh` unsets bus/display variables; no signing key in CI |

### 3.3 0.9d2 — GNOME screen-reader switch takeover, reversible Orca handover, Orca settings import

| Field | Detail |
|---|---|
| **Scope** | First P-15 verification report (Orca 48.1 autostart path/Exec/AutostartCondition, gnome-session live toggle behaviour, systemd 257 `start --wait` or poll fallback, XDG mask precedence, dpkg-divert restore in a chroot) in a private headless session; `contrib/autostart/orca-autostart.desktop` replacement + `/usr/libexec/gorca/screen-reader-autostart` dispatcher (marker off → exec Orca; marker on → stop fallback unit, reset-failed, start gorca, foreground lifecycle wait, trap stops our units); `gorca takeover enable|disable|status` (marker `~/.config/gorca/takeover-enabled`); deb `preinst`/`postrm` diversion add/remove; Shell extension system-wide install path metadata `shell-version` updates; `gorca import-orca [--dry-run] [--yes]` read-only GKeyFile mapping with backup and spoken report; fallback/toggle interplay; i18n en/ru; harness fake gnome-session/gsettings/dconf/systemd in a private session |
| **Files** | `contrib/autostart/**`, `tools/gorca-autostart` (or dispatcher in `crates/gorca-daemon`), `debian/{preinst,postrm}`, `crates/gorca-daemon/src/{orca_import*,takeover*,cli.rs}`, `crates/gorca-core/src/onboarding/**` (import hook), `crates/gorca-i18n`, `contrib/gnome-shell-extension/gorca-helper@gorca/metadata.json`, `tests/harness/takeover/**`, docs |
| **Agents** | linux-platform-engineer (P-15, dispatcher, packaging scripts, private-session harness), rust-engineer (`gorca takeover`, Orca import CLI/parser), test-engineer (private-session state-table + 20-cycle/uninstall tests), tech-writer (import/takeover guide), reviewer |
| **Depends** | P-15 first; 0.9d1 `debian/` skeleton for diversion scripts; shares no files with 0.9d0 |
| **Exit criteria** | P-15 report recorded with pass/fail per assumption; private-session state-table tests cover every row of ADR-0012 §2.7; 20 switch on/off cycles: 0 double speech, 0 orphan processes, 0 reader fights; remove/purge in chroot restores the original `orca-autostart.desktop` byte-identically; Orca import reads fixtures (including malformed/missing/oversized) without modifying any Orca file (mtime/bytes asserted), applies only on confirmation, writes the import backup, speaks the imported/skipped summary en/ru; package install with marker absent executes Orca as before |
| **Safety (hard)** | All P-15/takeover testing uses a private headless GNOME session with private `XDG_RUNTIME_DIR`, buses, dconf/GSettings keyfile backend and its own systemd user manager/fake; tests never call `gsettings set`, `systemctl --user` or `dpkg-divert` against the live system, never write the live `~/.config/autostart` or `~/.config/gorca`, never touch the live Shell or Orca, never kill by name; live switch toggling, takeover enable and package install on the owner's session are explicit owner actions with the documented disable/restore commands |

### 3.4 0.9d3 — First-run tutorial and command reference/user guide

| Field | Detail |
|---|---|
| **Scope** | Onboarding state machine `NotStarted → Language → Keyboard → Speech → Practice{step} → Done | Skipped` persisted in `~/.config/gorca/onboarding.toml` (versioned, atomic, corrupt-safe; `last_version` for "what's new"); trigger rules (fresh install only; existing 0.8 user gets what's new; `GORCA_ONBOARDING=0` for tests; no safe mode); chooser-based steps using M15/existing catalogs, one-key skip, resume after crash/restart, optional Orca import offer, five-command practice with feedback; `gorca tutorial` / `onboarding.start|reset|status`, `gorca help [topic]`; en/ru catalogs; user guide content in en/ru under `docs/user-guide/**` (install, switch/takeover, Orca import, tutorial, commands, braille, plugins, weights, privacy, troubleshooting, upgrade/uninstall); `tools/build-docs.sh` building accessible offline HTML with no external assets, command reference generated from the command table/keymap data, quick-reference card, `gorca(1)` man page generated from CLI usage; `gorca-doc` package content wiring with 0.9d1 |
| **Files** | `crates/gorca-core/src/onboarding/**` (new), `crates/gorca-daemon/src/{onboarding*,cli.rs}`, `crates/gorca-core/src/commands/**` + `table.rs` + `spec.rs`, `crates/gorca-i18n/messages/{en,ru}.msg`, `docs/user-guide/**`, `docs/guide/**` as needed, `tools/build-docs.sh` (or `cargo xtask docs`), `contrib/man/gorca.1.in`, `debian/gorca-doc.*` (with 0.9d1), `tests/**` |
| **Agents** | rust-engineer (state machine, commands, persistence), tech-writer (guide en/ru, quick-reference, man page), test-engineer (en/ru transcript, kill/resume/skip, drift test reference↔command table), reviewer |
| **Depends** | 0.9d0 QF-3 for command table final names; 0.9d1 packaging to ship `gorca-doc`; 0.9d2 import hook/CLI |
| **Exit criteria** | Tutorial completed end-to-end in English and Russian in a private session; kill mid-step and daemon restart resumes at the persisted step; Escape skips with one spoken notice; safe-mode and test runs never start it; existing-profile upgrade shows "what's new" only; no new default bindings; guide builds offline, all relative links resolve, every command in the generated reference matches the command table (automated drift test), quick-reference card and man page built; no external URLs/assets required to read the guide; `gorca help` opens the local guide |
| **Safety** | Transcripts and tutorial runs are private-session only; development never edits the owner's `~/.config/gorca` or live keybindings; the owner runs the first live onboarding test explicitly |

### 3.5 0.9d4 — 72 h soak, security audit and licence audit

| Field | Detail |
|---|---|
| **Scope** | H5 soak harness (`tests/harness/soak/**`): private headless session, scripted desktop + terminal + Firefox walk at 1 action/s, L3 storm every 10 min, 72 h wall clock on the RC build, tracking restarts, RSS slope (guard 600 MB, slope < 1 MB/h), key→speech gate drift (≤ 1 ms), lost/stale conservation, plugin faults, crash reports; results/artifacts kept (failing or loaded runs preserved and labelled with load/governor/conditions); security audit (threat model, systemd sandbox `systemd-analyze security --user`, helper allow-list, plugin/weights tamper/fuzz, secret/network canaries, key handling, dependency advisories, CI supply chain); licence audit (SPDX headers across crates/apps/extensions/plugins/scripts/WIT, `cargo deny` licenses/advisories/bans/sources, regenerated `THIRD-PARTY-LICENSES.html`, `THIRD-PARTY.md`, DEP-5 `debian/copyright`, NVDA attribution, libxkbcommon/musl/wasmtime/zstd/UPX notices, first-party plugin/Shell extension licence confirmation, source availability, SBOM optional); `LICENSE-EXCEPTION` legal review owner blocker; CI audit jobs |
| **Files** | `tests/harness/soak/**` (new), `.github/workflows/ci.yml`, `about.toml`, `THIRD-PARTY.md`, `LICENSE-EXCEPTION` (owner/legal), `debian/copyright`, SPDX headers across `crates/**`, `apps/**`, `extensions/**`, `plugins/**`, `tools/**`, `wit/**`, `docs/reports/2026-12-xx-security-audit.md`, `docs/reports/2026-12-xx-licence-audit.md`, `docs/plan/checklists/**` |
| **Agents** | test-engineer (soak harness/run), perf-engineer (memory/latency analysis), architect (security/licence audit, threat model), reviewer (audit review), linux-platform-engineer (sandbox/helpers/network canaries), tech-writer (report cleanup, copyright/notices), owner (legal review, cohort-independent) |
| **Depends** | RC build from 0.9d1+0.9d2+0.9d3 and landed 0.9a–c; 72 h wall-clock; starts only after RC candidate is installable |
| **Exit criteria** | H5: 0 core restarts, RSS flat within guard/slope, no gate drift > 1 ms, lost = 0/stale = 0; security audit report with no open blocking finding (crash, silence, secret leak, trust bypass); licence audit report complete and clean, `cargo deny` and notice generation green, `LICENSE-EXCEPTION` reviewed/resolved or owner written acceptance recorded; source package matches binaries; all failed/loaded runs retained |
| **Safety** | Soak runs in a private headless session with unique display/runtime/HOME/process group; check free RAM (≥ 4 GB free before starting; otherwise single cargo job/ stagger) and load; bounded logs/disk; teardown by recorded PIDs/process group only; never touch the live desktop, a11y bus, Shell, Orca or systemd user manager; audit probes read-only |

### 3.6 0.9d5 — Blind-user study protocol and cohort preparation

| Field | Detail |
|---|---|
| **Scope** | Finalize the 2026-12-24 draft protocol into a pre-registered v1.0 document (hypotheses H1–H4, within-subject crossover, counterbalancing, apps/tasks using synthetic/public fixtures only, ILT/IRS/FASR/SCI/MRE/NASA-TLX and `D(A)` boundaries supplied before data collection, bootstrap/TOST rules, exclusion/attrition, deviations log); participant materials in English and Russian (information sheet, informed consent, background/screen-reader questionnaire, task scripts, NASA-TLX, privacy/trust questionnaire, 7-day retention check, accessible formats); analysis plan and skeleton code; data management (pseudonymous IDs, local encrypted storage, retention/deletion, no recordings by default, consent withdrawal); accessibility check of materials; cohort plan for 3–10 blind testers (owner recruitment, eligibility, scheduling, compensation if any, feedback channel via accessible email/forge template with user-attached diagnostics bundle); RC delivery instructions (signed apt source, key fingerprint, onboarding/tutorial, support contact); pilot dry-run with owner (no external participants) |
| **Files** | `docs/study/**` (new: `protocol.md`, `consent-en.md`, `consent-ru.md`, `tasks.md`, `analysis-plan.md`, `data-management.md`), `tests/harness/study/**` (fixture/task scripts only), `docs/reports/2026-12-xx-architect-study-protocol.md` or update pointer to the finalized doc; owner cohort note (no personal data committed) |
| **Agents** | architect (protocol/analysis pre-registration), rust-engineer (draft author/technical accuracy), tech-writer (en/ru materials, accessible formatting), test-engineer (task fixtures/dry-run script), owner (cohort, consent/ethics basis, pilot, approval) |
| **Depends** | Draft protocol 2026-12-24; 0.9d1 delivery plan; independent of 0.9a–d implementation; owner availability for cohort |
| **Exit criteria** | Protocol v1.0 approved by owner and frozen with a commit hash/date before any participant is recruited; consent/forms/tasks complete in en/ru and readable with a screen reader; analysis code skeleton runs on synthetic sample data; dry-run report; cohort list confirmed available by owner; data-handling and deletion procedure documented; zero real participant data collected in 0.9d |
| **Safety/privacy** | Agents never contact, recruit or schedule participants and never handle participant data; no personal data or identifiers in the repository; test fixtures only synthetic/public content; no live-session probes |

## 4. Sequencing, parallel lanes and ownership

- **Lane A (release/packaging):** 0.9d1 first, then packaging integration for 0.9d2/0.9d3 and RC
  build; owner of `debian/**`, `tools/release/**`, unit templates, CI packaging jobs.
- **Lane B (takeover/onboarding runtime):** P-15 → 0.9d2 → 0.9d3 runtime; owns
  `contrib/autostart/**`, dispatcher, daemon/core onboarding and import, i18n.
- **Lane C (docs/audit/study):** 0.9d3 guide + docs pipeline, 0.9d5 protocol/materials, audit
  checklists can start immediately; 0.9d4 audit run after lane A/B produce the RC.
- **Immediate start:** P-15 verification (lane B, private session) and 0.9d0 quick fixes are
  independent; no more than 3 workers in flight; 0.9d4 soak starts when RC is installable and
  runs 72 h wall-clock.
- **File ownership to avoid collisions:** `debian/**` and `contrib/systemd/**` only lane A;
  `contrib/gnome-shell-extension/gorca-helper@gorca/metadata.json` only lane B (shell-version
  update); `crates/gorca-daemon/src/weights.rs` only 0.9d0 QF-1; `docs/user-guide/**` lane C;
  `crates/gorca-core/src/map/**` only QF-3; no two workers edit the same `Cargo.toml` or
  `plugins/pins.txt`.

## 5. Live-session safety requirements for 0.9d (hard rules)

1. **No live changes by agents.** No agent installs a package, runs `dpkg-divert`, enables/disables
   a unit, edits autostart/udev/Shell extensions, toggles `screen-reader-enabled`, enables the
   Shell extension, imports Orca settings or runs the tutorial on the owner's session. Those are
   explicit owner actions, documented with reversible commands.
2. **Private sessions only for tests.** Takeover, switch, fallback, tutorial, Orca-import and soak
   tests use `tools/private-session.sh` (private display/runtime/HOME/buses/process group),
   fake gnome-session/GSettings keyfile backend, and a private or fake systemd user manager.
   Never call `gsettings`, `systemctl --user`, `loginctl` or `dconf` against the live session.
3. **Never signal by name.** No `pkill`/`killall`/`pgrep | xargs kill`; stop only PIDs/process
   groups/units started by the run (`gorca.service`, `gorca-fallback.service` in a private
   session or explicitly by the owner).
4. **One reader owner.** Tests never start Orca and gorca together in one session; the takeover
   harness emulates the switch and asserts no double start/orphan.
5. **No secrets in repo/CI.** Signing keys stay offline with the owner; CI builds unsigned
   staging artifacts; test keys are generated in scratch dirs for repository tests only.
6. **Build/load discipline.** One cargo build per agent; free RAM ≥ 4 GB before soak/load runs
   (or `CARGO_BUILD_JOBS=6`); keep failing runs and label conditions; do not raise priority.
7. **Fresh VM/chroot for install tests**, not the host; the host's `/usr/local` install is left
   untouched; migration testing uses a scratch root.
8. **Owner live verification** (optional, explicit): install the RC in a separate VM/session or
   on the owner's machine only when the owner chooses, with `gorca takeover disable`, original
   autostart restore and uninstall instructions at hand.

## 6. Gates and evidence

| Gate | Criteria | Evidence owner |
|---|---|---|
| **0.9d-G1** packaging | lintian clean (documented overrides), piuparts clean, source offline build, two-build byte-identical `.deb`, `.buildinfo`, signed repo verified with test key, wrong key fails | release-engineer/test-engineer; CI logs + report |
| **0.9d-G2** install→speech | fresh Debian 13 VM: `apt install gorca`, enable/takeover, first speech ≤ 10 s p95, no manual step | test-engineer/owner; measured protocol in report |
| **0.9d-G3** takeover | P-15 recorded; 20 switch cycles 0 double speech/0 orphans; uninstall restores Orca byte-identical; P-15 private-session transcript | linux-platform-engineer/test-engineer |
| **0.9d-G4** Orca import | read-only, no Orca file changed; mapping/clamp/report; malformed fails closed; en/ru | rust-engineer/test-engineer |
| **0.9d-G5** tutorial/guide | tutorial en/ru complete, kill-resume, skip; what's new; command-reference drift test; guide links/offline; man page | rust-engineer/tech-writer/test-engineer |
| **0.9d-G6** H5 soak | 72 h: 0 restarts, RSS slope < 1 MB/h (600 MB guard), key→speech drift ≤ 1 ms, lost/stale 0 | test-engineer/perf-engineer; soak artifacts |
| **0.9d-G7** audits | security audit no blocking finding; licence audit clean, `cargo deny`/notices/DEP-5/source; `LICENSE-EXCEPTION` reviewed/owner acceptance | architect/reviewer/owner |
| **0.9d-G8** study | protocol pre-registered and owner-approved; en/ru materials; analysis skeleton; dry-run; cohort confirmed | architect/tech-writer/owner |
| **0.9d-G9** quick fixes | QF-1/2/3 tests and transcripts; no default binding/schema changes | rust-engineer/test-engineer |

Gate runs follow PR-10 (quiet-host conditions recorded, failing/loaded results kept). CI evidence
is not claimed where a job cannot run (e.g. piuparts on hosted runners); the manual procedure and
result are recorded instead.

## 7. Risks and mitigations

1. **P-15 assumptions fail** (autostart path/Exec, live toggle semantics, `systemctl --wait`,
   dpkg-divert restore, XDG precedence). Mitigation: P-15 runs first in a private session; fallback
   is the per-user-mask design with an explicit disable-before-uninstall step (needs owner
   acceptance against T-4).
2. **dpkg-divert + conffile corner cases** on upgrade/orca upgrade/purge. Mitigation: chroot and
   piuparts matrix (gorca install before/after orca, orca upgrade, gorca remove/purge), test in
   0.9d1/0.9d2; documented restore command.
3. **Reproducibility drift** from Rust/musl/libxkbcommon/zstd/upx/dpkg. Mitigation: pinned build
   image digest, vendored tree, remap paths, no UPX in deb, two-build comparison; any residual
   diff recorded and fixed before RC; no claim without evidence.
4. **Lintian/piuparts objections** to static binary, vendored source, unstripped binary or
   `/usr/libexec`. Mitigation: documented overrides with rationale, DEP-5 copyright, lintian
   review; no Debian archive upload claimed.
5. **Source package size** (vendored Cargo + libxkbcommon). Mitigation: xz compression, measure,
   split vendor tarball if needed; record size; source published once per release.
6. **Signing key custody/loss or signing fatigue.** Mitigation: offline backups, rotation
   procedure and keyring package, owner-local signing script, fingerprints in release notes;
   optional encrypted CI subkey only by owner decision later.
7. **Hosting/limits or URL change** (GitHub Pages soft limits, custom domain). Mitigation: static
   layout and single `GORCA_APT_URL` variable; moving to S3/R2/own server changes docs only.
8. **CI runner cannot run piuparts/debootstrap** or aarch64/Ubuntu containers. Mitigation: run on
   a Debian runner/GitLab or document manual local procedure; never report unrun gate as pass.
9. **Soak wall clock/resources** (72 h, shared 30 GB host). Mitigation: schedule after RC;
   private headless session; memory/load checks; keep conditions; 24 h preliminary run optional
   but 72 h required for H5.
10. **Live-session accident** (test invoking live gsettings/systemctl/apt). Mitigation: private
    runtime/HOME/buses; `ci-env.sh` unsets session vars; banned commands in review; explicit
    owner action for any live run.
11. **Orca import key drift** (Orca 48.1 GKeyFile keys differ from assumptions). Mitigation: P-15
    reads installed Orca source/actual file; golden fixtures; fail closed on unknown keys with
    spoken skipped list.
12. **Cohort unavailability or consent/ethics gaps.** Mitigation: owner starts recruitment now;
    protocol/materials ready independently; 0.9e can close without cohort, 1.0a requires it.
13. **`LICENSE-EXCEPTION` legal review delayed.** Mitigation: hard gate before RC distribution
    to testers; owner action; do not distribute RC to external testers while DRAFT stands.
14. **Weights pack gate.** Mitigation: no pack bundled in 0.9 unless LC-G7 rerun passes and the
    owner signs; fallback closed-form unaffected.

## 8. Owner confirmations needed

1. **Signing keys:** generate/custody OpenPGP archive key and minisign `gorca-addons-1` /
   `gorca-weights-1` (or one key) offline; owner-local signing in 0.9 (no CI secret); public UID
   and fingerprint publication.
2. **Repository host/URL:** GitHub Pages `apt-repo` branch at `https://ravino.github.io/gorca/apt`
   (recommended) vs S3/R2/own server/custom domain; confirm source line wording.
3. **Takeover mechanism:** approve dpkg-divert replacement of `orca-autostart.desktop` (T-4
   automatic restore) after P-15; or choose per-user mask with explicit disable-before-uninstall.
4. **Legal/licence:** commission review of `LICENSE-EXCEPTION` before RC distribution; confirm
   first-party plugin and Shell extension licence headers; approve audit scope.
5. **Weights pack:** confirm no non-qualified pack ships in 0.9; optional signed `gorca-weights`
   package only if LC-G7 passes.
6. **Study cohort:** 3–10 testers, recruitment channel, consent/ethics basis, data
   storage/retention, pilot before 1.0a; approve finalized protocol.
7. **Channels:** release candidates on apt `preview` component vs GitHub prerelease assets only.
8. **Distro scope:** confirm Debian 13 gated; Ubuntu 26.04 LTS/Arch best effort; Flatpak/Snap/
   aarch64 out of 0.9.
9. **Third-party plugin signatures** (ADR-0020): optional with warning in 0.9 (recommended) vs
   required; trust-file version 2 accepted.

## 9. Evidence index

- Primary inputs read: `<repo>/local-project-instructions.md`; `docs/status.md`; `docs/plan/phase-3.md` (M17,
  M20, §9 Q1–Q6, missing ADR note lines 281-282); `docs/adr/0039` §5.3/§6/§7/§8;
  `docs/adr/0026` §2.7; `docs/adr/0031` §2.2/§2.3/§2.11.4; `docs/adr/0013` §2.6/§2.9;
  `docs/release/process.md`, `portable.md`, `gitlab-ci.md`, `pre-publish.md`;
  `docs/reports/2026-12-23-architect-block080-plan.md`; `docs/reports/2026-12-24-rust-engineer-0.9c-evaluation.md`;
  `docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`; `docs/platform/org.a11y.Bus-and-Status.md`;
  `docs/reports/2026-10-12-linux-platform-foundation.md`.
- Verified in tree: `debian/` absent; `packaging/` (sounds, udev); `contrib/systemd/*.service`;
  `contrib/gnome-shell-extension/gorca-helper@gorca/*`; `tools/release/*`; `tools/install-dev.sh`;
  `tools/gorca-toggle.sh`; `tools/gorca-fallback.sh`; `crates/gorca-daemon/src/{cli.rs,wire.rs,weights.rs}`;
  `crates/gorca-content/src/weights.rs`; `crates/gorca-core/src/map/commands.rs:33-35`;
  `crates/gorca-core/src/chooser/sources/map.rs`; `plugins/pins.txt`, `plugins/*`; `apps/gorca-settings`;
  `Cargo.toml`, `.cargo/config.toml`, `about.toml`, `LICENSE*`, `THIRD-PARTY.md`,
  `.github/workflows/ci.yml`; `docs/decisions.md` tail.
- Deliverables of this task: `docs/adr/0012-distribution.md`,
  `docs/adr/0020-packaging-signing-store.md`, `docs/decisions.md` rows (2026-12-24),
  this report.
- No implementation code written; no command run against the live session; no key material
  created; nothing committed.
