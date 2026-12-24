# Blind-user study protocol and cohort plan (v1.0 pre-registration)

Status: **owner approval pending** (2026-12-24). This document expands the 0.9c draft
(`docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`) into the pre-registered v1.0
protocol and cohort plan for the 1.0a blind-user study. It collects no participant data; the
0.9.0 RC does not run the study. Before any participant is recruited the owner approves this
document and it is frozen with a commit hash and date; deviations after that are logged with
timestamps and reported (see §10). Design sources: [ADR-0039](../adr/0039-layered-contracts-adaptive-experience-and-map.md)
§4.6/§8 and [ADR-0036](../adr/0036-math-representation-preview.md) §3.10; delivery context:
[ADR-0012](../adr/0012-distribution.md) §2.9 and the 0.9d plan
(`docs/reports/2026-12-24-architect-block09d-plan.md`).

## 1. Questions and hypotheses

**Primary question.** Among blind and low-vision screen-reader users on GNOME 48/Debian 13, do
explicit preview surfaces (coverage and Related, semantic alternative, experience suggestions,
content and experience maps, learned weights) improve task effectiveness and efficiency over a
linear/navigation baseline without increasing workload or reducing trust?

**Hypotheses (pre-registered before data collection):**

| Id | Hypothesis | Primary metrics | Direction |
|---|---|---|---|
| H1 | Preview surfaces improve task effectiveness and structural comprehension on content tasks | FASR, SCI | Preview > baseline |
| H2 | Preview surfaces reduce interface learning time and item retrieval time | ILT, IRS | Preview < baseline |
| H3 | Preview surfaces are non-inferior on workload and do not reduce privacy/trust | NASA-TLX; privacy/trust ratings | NASA-TLX non-inferior within margin; trust not lower |
| H4 | Seven-day material retention is non-inferior to baseline | MRE | Non-inferior within margin |

Thesis Table 4 effect sizes are **not** targets or equivalence margins; raw thesis data are
absent (DISS §1.7). The Degtyar offline metrics (MRR@10, P@5, recovery cosine) are offline
quality evidence only and are not human-study targets. No claim is made for default-on
behaviour; maps, model and learned weights remain preview-only (ADR-0039 OQ-3/OQ-4). Equivalence
or non-inferiority is claimed only with TOST using the margins in §5, and only for the
pre-registered primary metrics.

## 2. Design

- **Within-subject crossover**, randomized order with balanced Latin-square/blocked
  randomisation by language (`en`/`ru`) and application familiarity; each participant sees both
  conditions in opposite order.
- **Conditions:**
  - **(A) Linear/navigation baseline:** the shipped 0.9.0 RC defaults, with every preview flag
    off and no preview command bound.
  - **(B) Explicit preview surfaces:** the same build with the approved preview flags on, and
    the preview commands available by explicit command/chord (no automatic announcements,
    no default-on change to reading order). The manipulation check is the task block, not a
    different build.
  - **Optional separate arms** (only if the owner approves their preview status before freezing):
    map-only (`representation + semantic_graph + map_surface`, optional `experience_map`) and
    learned-weights-only (`semantic_graph + learned_weights` with a verified, qualified pack).
    These arms are reported separately and never pooled with B without a pre-registered rule.
- **Apps (real applications, same release build on both conditions):** GNOME Shell and desktop,
  GNOME Terminal, Firefox (ESR), Chromium. Each task uses synthetic or public content; never
  participants' private documents, bookmarks, passwords, messages or history.
- **Session structure:** informed consent → background/screen-reader experience questionnaire →
  training block (identical for both conditions) → counterbalanced task blocks → NASA-TLX after
  each block → privacy/trust questionnaire → optional debrief. A 7-day retention check (MRE) is
  scheduled after the session; washout and counterbalancing are pre-registered. Think-aloud and
  screen/audio capture are **optional and off by default**; if used, separate consent is
  recorded and the recording is stored and deleted under §6.
- **Environment:** the participant's own machine with the study build installed (with the
  privacy and data-handling rules below), or a study-provided machine in a private session. The
  0.9.0 RC build is identified by its release/commit hash in the record; all sessions record
  build, OS, GNOME, speech server/backend, braille yes/no, keyboard layout and host load
  (where measurable) as covariates.

## 3. Tasks and materials (English and Russian)

Materials are prepared in both languages, screen-reader-readable (plain HTML/text plus spoken
scripts), and checked by a bilingual reviewer. English and Russian use the same task structure
with parallel content; language-specific content is not translated machine-by-machine.

| Task family | What the participant does | Example observable success criterion | Time cap | Assistance rule |
|---|---|---|---|---|
| Content/Related discovery | Find a block related to a given content block using `browse.related` | Target block reached and identified by its accessible name | 4 min | Neutral hint once; counted |
| Semantic alternative selection | For an `Uncovered` node, choose the nearest covered alternative via `browse.coverage_alternative` | Correct alternative opened and reported | 3 min | Neutral hint once; counted |
| Experience suggestion | Open `info.suggestions` and run a context-appropriate command after a short scripted history | Correct command chosen and executed | 3 min | Neutral hint once; counted |
| Content map navigation | Open `map.open`/`browse.map`, move cells, zoom/members, activate the requested item | Requested item activated from the map | 4 min | Neutral hint once; counted |
| Experience map navigation | Open `map.source`/`browse.experience_map`, move to the familiar cell and activate a member | Requested command/member activated | 3 min | Neutral hint once; counted |
| Learned-weight ranking | With a verified qualified v2 pack and `learned_weights` on, rank/find a related item | Correct item ranked in the top 3 and reported | 3 min | Neutral hint once; counted |
| Structural comprehension | Answer pre-registered structure questions about a public document (headings, lists, tables, links) | Score on the SCI rubric (0–1) | 5 min | No hints for SCI scoring |
| 7-day retention | After 7 days, answer the pre-registered recall questions for the material | MRE ratio (0–1) | 10 min | No hints |

Each task has an observable success criterion, time cap, assistance rule and a neutral script.
Tasks never ask for private content; secret/canary fixtures are used only for privacy/trust
probes (§6). A task ends on success, time cap or participant stop; the reason is recorded.

## 4. Metrics and pre-registered boundaries

**Primary task metrics** (same definitions as ADR-0036 §3.10):

| Metric | Definition | Direction | Best `ã_max` | Acceptability boundary `ã_min` | `D(A)` weight |
|---|---|---|---:|---:|---:|
| **ILT** (interface learning time) | Minutes to reach independent task completion (no assistance) | lower better | 8.0 min | 14.0 min | 0.2 |
| **IRS** (item retrieval speed) | Seconds from task start to retrieving the target item | lower better | 2.0 s | 4.0 s | 0.2 |
| **FASR** (fragment access success rate) | Successful fragment accesses / attempted | higher better | 0.84 | 0.62 | 0.2 |
| **SCI** (structural comprehension index) | Pre-registered rubric score for document structure questions | higher better | 0.90 | 0.65 | 0.2 |
| **MRE** (7-day retention estimate) | Pre-registered recall score after 7 days | higher better | 0.80 | 0.55 | 0.2 |

Note on naming: earlier planning notes use **ILI** for the same interface-learning construct;
this protocol uses **ILT** as in ADR-0036 §3.10 and the 0.9c draft.

**NASA-TLX** (0–100 workload, lower better) is collected after each condition block and reported
separately; it is **never inside `D(A)`**. For H3 the pre-registered non-inferiority margin is
**+10 points** on the 0–100 scale (preview minus baseline 95% CI upper bound below +10).

**`D(A)` analysis** uses ADR-0036 §3.10 and the 0.9c helper:

```text
A = (ILT, IRS, FASR, SCI, MRE)
delta_i = (a_i − best_i) / (boundary_i − best_i)
D(A) = sqrt( Σ_i w_i · delta_i² ),   w_i = 0.2 (equal weights)
```

`D = 0` at best, `D = 1` at the acceptability boundary; a value worse than the boundary yields
`D > 1` with `out_of_range = true` and is never clipped. `D(A)` is a reporting metric only and
never a runtime target or a default-on gate. Boundaries are frozen before data collection and
any change is a logged deviation.

**Secondary metrics:** error count, assistance count, command-discovery success (`input.command_list`
and learn mode), privacy/trust ratings (5-point scales plus open comments), preference, and
qualitative comments. Speech/braille settings are not changed by the protocol. Counters and
diagnostics are read only where the participant consents; secret/redacted contexts produce zero
events and zero canary matches.

## 5. Statistical analysis and pre-registration

- **Pre-registration record:** hypotheses, conditions, task order, app/task list, metric
  boundaries, TOST margins, exclusion rules, analysis code and synthetic sample data are frozen
  before the first participant; the frozen commit hash and date are recorded in this document's
  header and in `docs/decisions.md`.
- **Descriptive analysis:** per-condition and paired-difference medians/means with paired
  bootstrap 95% confidence intervals (≥ 2,000 resamples) for continuous metrics; proportions for
  FASR/SCI/MRE with appropriate paired intervals; per-language (`en`, `ru`) and pooled results
  reported separately. Normal-theory CIs only where pre-registered and checked.
- **Hypothesis tests:** paired differences for H1/H2 with pre-registered direction; **TOST only**
  for pre-registered equivalence/non-inferiority claims (H3 workload/trust, H4 MRE) using the
  margins below. Equivalence is never claimed from a non-significant difference alone.
- **Pre-registered TOST/non-inferiority margins (preview minus baseline):** ILT +2.0 min
  (non-inferiority), IRS +0.5 s, FASR −0.05, SCI −0.05, MRE −0.10, NASA-TLX +10 points. These
  margins are conservative, set before data collection and not derived from thesis numbers.
- **Exclusions and attrition:** pre-registered rules only (e.g. incomplete consent, protocol
  violation affecting both conditions, technical failure of the study build); every exclusion is
  listed with its reason. Missing data and attrition are reported with reasons and a sensitivity
  summary; no imputation is used for primary outcomes without a pre-registered rule. Small or
  unbalanced language strata are reported descriptively without overclaiming.
- **No adaptive stopping**, no unregistered primary outcomes, no p-hacking and no using thesis
  Table 4 or Degtyar metrics as targets. Inconclusive results leave layers opt-in. Per-layer
  default-on decisions remain independent (ADR-0039 1.0b) and require the study plus
  latency/privacy/gates.

## 6. Privacy, trust and data management

- **Informed consent:** explicit, written/recorded consent in English or Russian before any
  data collection; participants may stop at any time, skip any task and request deletion of
  their data. The information sheet states purpose, procedures, risks, benefits, voluntary
  participation, data handling, retention and contacts.
- **No personal/private content:** no personal data beyond a pseudonymous participant ID,
  language, background answers and session observations; no passwords, private documents,
  messages or bookmarks. Canary/secret fixtures are used for privacy/trust probes; the session
  checks that no canary text appears in logs, diagnostics, speech history or exports.
- **Local-only storage:** pseudonymous IDs, separate keyed mapping kept by the owner outside the
  repository, encrypted-at-rest study directory with access controls, no cloud or third-party
  processors. No participant identifiers or raw data are committed to the repository; only
  aggregate/de-identified study results and the analysis code are published.
- **Retention and deletion:** recordings off by default; if a participant consents to optional
  capture, it is stored encrypted, used only for analysis and deleted by the pre-registered
  date (default: within 12 months of collection, or immediately on request). The deletion
  procedure and who performs it are documented in the consent form.
- **Experience/weights data:** any learned pack used in the study must be a verified shipped or
  study-approved pack with recorded provenance and no participant training data; study data
  never trains or modifies weights or experience checkpoints. Experience checkpoints remain
  local, reset (`experience.reset`) is available, and privacy probes check no text/trace
  leakage. No network path exists in the product for plugins, weights, updates or telemetry.
- **Trust instruments:** privacy/trust questionnaire after each block; the score is an outcome,
  not an acceptance criterion for default-on without TOST.

## 7. Cohort criteria, recruitment and consent

- **Size and composition:** target **3–10 blind or low-vision screen-reader users** (owner
  recruitment; the lower bound is 3 for a pilot, the upper bound 10 for the 1.0a study). Aim for
  representation of both English and Russian speaking users and a mix of GNOME/Orca/NVDA
  experience; report the realised composition honestly and do not claim population
  representativeness.
- **Eligibility:** 18 years or older; blind or low-vision and uses a screen reader as primary
  access; access to a Debian 13 / GNOME 48 x86_64 machine (own or study-provided) with a working
  speech server; comfortable with English or Russian; able to give informed consent.
- **Exclusion:** the developer/owner and anyone working on gorca; inability to give informed
  consent; participation in another overlapping study during the same period; not using a
  screen reader; inability to complete the training block (recorded as exclusion, not failure).
- **Recruitment:** owner-led through accessible channels (personal network, blind-user
  communities, accessible mailing lists/forums); no agent contacts, recruits or schedules
  participants and no personal data is committed. A plain accessible email/forge issue template
  and support contact are provided for questions and the feedback channel; users may attach a
  diagnostics bundle they generated themselves (`gorca diag`), never one collected by an agent.
- **Consent materials:** information sheet, consent form, background/screen-reader questionnaire,
  task scripts, NASA-TLX, privacy/trust questionnaire and 7-day retention check in both
  English and Russian, in accessible formats (screen-reader-readable HTML/text, no visual-only
  information).
- **Ethics basis:** the owner confirms the ethics/consent basis and any institutional review
  required before recruitment; this document records that decision but does not assert ethics
  approval that has not been granted.
- **Compensation:** if offered, the amount/format and tax handling are decided by the owner and
  stated in the consent/information sheet before recruitment.

## 8. Schedule, resources and responsibilities

| Phase | Content | Owner / agents | Output |
|---|---|---|---|
| P0 — protocol freeze | Approve this v1.0, confirm cohort, consent/ethics, storage/retention, optional arms, margins; record commit hash/date in `docs/decisions.md` | owner; architect/tech-writer | Frozen protocol and decision record |
| P1 — materials and dry-run | Finalise en/ru materials and accessible formatting; build task fixtures; run analysis skeleton on synthetic sample data; owner pilot (no external participants) | tech-writer, test-engineer, architect, owner | `docs/study/**` materials, fixtures, dry-run report |
| P2 — recruitment | Owner recruits 3–10 eligible participants, schedules sessions, obtains consent | owner | Cohort list kept privately; no data in repo |
| P3 — sessions | Run counterbalanced sessions (A/B), NASA-TLX and privacy/trust; optional capture only with consent | owner/test-engineer per session | Pseudonymous session records, encrypted |
| P4 — 7-day retention | Follow-up MRE check | owner | Pseudonymous MRE records |
| P5 — analysis and report | Run frozen analysis code, report per-language and pooled, TOST where claimed, exclusions/attrition, limitations; per-layer default-on recommendations | architect, math-researcher, test-engineer, reviewer | Public aggregate report and `docs/reports/` record |
| P6 — 1.0b decisions | Independent default-on decision per layer; inconclusive stays opt-in | owner, architect, orchestrator | `docs/decisions.md`, ADR updates |

**Resources:** one or two study machines (or the participant's own Debian 13 GNOME 48 machine),
the 0.9.0 RC/1.0 build with the documented install path, speech server, optional braille display,
an encrypted local storage directory, the analysis environment (Python venv; numpy/scipy) and a
screen-reader-readable distribution of the materials. The study is independent of the 0.9.0 RC
gate work and does not block the RC; 1.0a execution remains the gate for default-on decisions.

## 9. Owner decision points (before recruitment)

| Id | Decision | Proposed default |
|---|---|---|
| OQ-S1 | Approve and freeze this protocol v1.0 (commit hash and date) | Yes, before P2 |
| OQ-S2 | Cohort size and composition (3–10; en/ru; GNOME/Orca/NVDA mix) and recruitment channel | 5–8 testers, balanced en/ru where possible |
| OQ-S3 | Ethics/consent basis and any review; recording policy | Written consent, no recordings by default; local encrypted storage |
| OQ-S4 | Storage location, retention period and deletion owner | Local encrypted store, 12 months or on request |
| OQ-S5 | Compensation (if any) and accessibility of materials | Decide before recruitment; materials en/ru accessible |
| OQ-S6 | Optional map-only and learned-weights-only arms (or single B arm only) | Single B arm first; add map/weights arms only if sample size permits |
| OQ-S7 | Pre-registered boundaries and TOST margins in §4–§5 | Accept the values in §4–§5 |
| OQ-S8 | Whether a qualified weights pack is used in the weights task | Use a verified, qualified pack only; otherwise mark the weights task optional |
| OQ-S9 | Feedback channel and support contact wording | Accessible email + forge issue template; diagnostics attached by the participant |
| OQ-S10 | Publication and data-sharing plan for aggregate results | Publish aggregate report and code; no raw or personal data |

## 10. Risks, deviations and no-overclaiming

- **Risks:** small sample size and language imbalance (report descriptively, no pooling
  overclaim); recruitment difficulty (0.9e can close without the cohort, 1.0a requires it);
  learning/order effects (counterbalancing, washout, training block); platform variance
  (record OS, GNOME, speech backend, braille, load); consent/data loss (local encrypted store,
  keyed mapping, deletion procedure); accidental private content (synthetic/public tasks,
  canary/secret fixtures, no private data).
- **Deviations log:** every change after freeze (date, who, what, why, impact on analysis) is
  appended to the study record and summarised in the report; deviations never silently change a
  primary outcome or margin.
- **No overclaiming:** thesis Table 4 numbers and Degtyar offline metrics are not targets or
  evidence of user benefit; a non-significant result is not equivalence; small/unbalanced
  strata are descriptive; no default-on claim is made from the 0.9.0 RC. Maps, model, gist and
  learned weights remain preview-only until the study and the per-layer 1.0b decision.
- **Limits of the 0.9.0 RC:** the 0.9d4 72-hour soak and security/licence audit were moved to
  the backlog by the owner decision of 2026-12-24; the RC is not a GA study build and the
  `LICENSE-EXCEPTION` draft/legal review remains a pre-distribution owner item.

## 11. Materials and analysis code (to be produced in P1)

Planned study materials (none contains participant data; all are versioned with the frozen
protocol):

- `docs/study/consent-en.md`, `docs/study/consent-ru.md` — information sheet and consent;
- `docs/study/tasks.md` and localized task scripts — app/task list with success criteria, caps
  and assistance rules;
- `docs/study/questionnaires.md` — background/screen-reader experience, NASA-TLX,
  privacy/trust, 7-day retention check;
- `docs/study/analysis-plan.md` — boundaries, TOST margins, exclusions, analysis code and
  synthetic sample-data check;
- `tests/harness/study/**` — task fixtures and scripted session helpers (synthetic/public
  content only).

The analysis code extends the ADR-0036 `D(A)` helper and
`tools/research/weights/train_weights_v3.py` boundary self-check; it is run on synthetic data
before recruitment, and the dry-run report is attached to the frozen record. The 0.9c draft
(`docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md`) remains as historical input.
