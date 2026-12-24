# Draft blind-user study protocol (1.0a pre-registration input)

Date: 2026-12-24. Author role: rust-engineer (0.9c draft; owner/architect/test-engineer must
approve before 1.0a execution). This protocol is English; participant materials will be
localized to English and Russian. ADR-0039 §4.6/§8 and ADR-0036 §3.10 are the design source.

## 1. Questions and hypotheses

Primary: among blind and low-vision screen-reader users on GNOME, do explicit preview surfaces
(coverage/related, semantic alternative, experience suggestions, content/experience maps,
learned weights) improve task effectiveness and efficiency over a linear/navigation baseline
without increasing workload or reducing trust?

- H1 (effectiveness): preview surfaces increase fragment-access success rate (FASR) and
  structural-comprehension index (SCI) on content tasks.
- H2 (efficiency): preview surfaces reduce interface learning time (ILT) and item retrieval
  speed (IRS).
- H3 (workload/trust): NASA-TLX is non-inferior (pre-defined margin) and privacy/trust ratings do
  not decrease; equivalence is claimed only with TOST.
- H4 (retention): 7-day material-retention estimate (MRE) is non-inferior to baseline.

Thesis Table 4 effect sizes are not targets or equivalence margins; raw thesis data are absent
(DISS §1.7). No claim is made for default-on behavior, and maps/SOM remain preview-only.

## 2. Design

- Within-subject crossover, randomized order with balanced Latin-square/blocked randomization by
  language (en/ru) and app familiarity; washout/counterbalancing for 7-day MRE.
- Conditions (only those approved for the release under study): (A) linear/navigation baseline
  (no preview flags); (B) explicit preview surfaces available by command, flags off by default;
  optional separate map/experience-map arms only if owner approves their preview status.
- Apps: GNOME Shell/desktop, GNOME Terminal, Firefox, Chrome/Chromium; tasks use synthetic or
  public content, never participants' private data. Sessions are on the participant's own
  machine or a study-provided machine with the same release build.
- Each session: informed consent, device/screen-reader experience questionnaire, training block,
  counterbalanced task blocks, NASA-TLX after each block, privacy/trust questionnaire, and
  7-day retention check. Think-aloud and screen/audio capture are optional and off by default.

## 3. Tasks and measures

Tasks cover content/related discovery, semantic alternative selection, experience suggestions,
content map and experience map navigation, and learned-weight ranking; each task has an
observable success criterion, time cap and assistance rule.

- **ILT**: minutes to reach independent task completion (lower better).
- **IRS**: seconds from task start to retrieving the target item (lower better).
- **FASR**: successful fragment accesses / attempted (higher better).
- **SCI**: structural-comprehension index (higher better; pre-registered scoring rubric).
- **MRE**: 7-day retention estimate (higher better; pre-registered recall check).
- **NASA-TLX**: 0–100 workload (lower better), reported separately and never inside `D(A)`.
- Secondary: error count, assistance count, command-discovery success, privacy/trust ratings,
  preference and open comments. No speech/braille values are changed by the study protocol.

## 4. `D(A)` analysis

`D(A)` uses the ADR-0036 §3.10 formula with per-metric boundaries supplied **before** data
collection in the study analysis plan; equal weights (0.2 each) unless a justified alternative
is pre-registered. Best and acceptability boundaries are explicit per metric (e.g. ILT lower
better, FASR/SCI/MRE higher better); `D=0` at best, `D=1` at boundary, values worse than the
boundary yield `D>1` with `out_of_range=true` and are never clipped. `D(A)` is a reporting metric
only. NASA-TLX is reported separately.

## 5. Statistical analysis and pre-registration

- Pre-register hypotheses, task order, app/task list, boundaries, equivalence margins, exclusion
  rules and analysis code before the first participant. Deviations are logged with timestamps
  and reported.
- Report per-language and pooled results; paired bootstrap 95% CIs (>=2,000 resamples) for
  differences and normal CIs where appropriate; TOST only for pre-registered equivalence claims
  and only with the pre-registered margin.
- Small/unbalanced language strata are reported descriptively without overclaiming; missing
  data/attrition are reported with reasons.
- No adaptive stopping, no unregistered primary outcomes, and no thesis numbers as targets.

## 6. Privacy, ethics and materials

- Explicit informed consent; participants may stop at any time and request deletion of their
  recordings/data. No personal data, passwords or private content are collected; canary/secret
  fixtures are used for privacy/trust probes. Local-only storage with access controls, data
  retention limit and deletion procedure stated in the consent form.
- Any learned pack used in the study must be a verified shipped pack with recorded provenance and
  no user training data; study data never train or modify weights. Experience checkpoints remain
  local, reset is available, and privacy/trust probes check no text/trace leakage.
- Materials (task scripts, questionnaires, consent, analysis notebook) are versioned and linked
  from the pre-registration record; en/ru translations are checked by a bilingual reviewer.

## 7. Drafting status

This is a 0.9c draft for 1.0a. Owner approval, sample size/power decision, explicit boundaries,
recruitment/cohort plan and ethics review are still required before execution.
