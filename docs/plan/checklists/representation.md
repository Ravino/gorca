# Representation preview acceptance checklist (Block 0.6.0)

Acceptance checklist for the math and immersive representation research preview (ADR-0036 §8–§9,
gates R-1..R-11; slices 0.6a–0.6d). The user guide is
[`docs/user-guide/representation.md`](../../user-guide/representation.md) and the settings
reference is [`docs/config-reference.md`](../../config-reference.md#experimental-representation-preview).
The preview is off by default; this checklist records that it stays off, opt-in and safe in every
candidate before any default-on discussion.

Status: 0.6a (pure field math and Python reference), 0.6b (field worker, coverage commands,
schema 10, field export) and 0.6c (RAM-only related index and Related chooser) are implemented
and released in 0.6.0; ADR-0036 is Accepted (r1.2) with as-built notes in its §12. Evidence
(2026-12-22, `docs/reports/2026-12-22-test-engineer-block060-results/`,
`docs/reports/2026-12-22-perf-engineer-block060-gates.md`) gates R-1..R-5, R-6, R-7, R-9, R-10
and config/xtask PASS, and R-8 PARTIAL (logical 96 MiB store cap PASS; physical RSS/VmHWM
~124.5 MiB with retention and the 50,000-node snapshot cap documented as accepted conditions).
Tick a row only with a recorded result in a report under `docs/reports/`; never overwrite a
failing result.

## Safety, privacy and test rules

- Run live checks only in a private session (`/live-test` rules: unique Wayland display, runtime
  dir and D-Bus addresses per run; no grabs, no `org.gnome.Orca.KeyboardMonitor` ownership, no
  live-session writes, never kill by name or pattern). Record PIDs you start yourself.
- Never touch the live desktop, a11y bus, Orca, gnome-shell, mutter or the session buses.
- Keep the preview flags off in any shared environment except the private test configuration.
- Plant canary strings in every excluded input class and search all outputs (chooser text, logs,
  diagnostics, counters, field export, memory dumps of the RAM store); zero hits are required.
- Record host load, CPU governor, repeat count and commit for every timed or memory number.
  Keep failing runs labelled; rerun alongside them, never delete them.

## Setup record

Fill in before testing:

| Field | Value |
|---|---|
| Date, tester | |
| gorca version / commit | |
| Host, kernel, CPU governor, load (1 m / 5 m / 15 m) | |
| Config schema (expected 10), `experimental.representation`, `experimental.related` | |
| UI language (`en` or `ru`), speech backend, channels active (speech on/off, braille ready/not) | |
| Private-session harness path and fixture corpus (GTK3/GTK4 app, web document, synthetic graph) | |
| Related quality corpus (`crates/gorca-testkit/fixtures/related_quality.json`) commit/hash | |
| Result report path | |

## 1. Configuration, off-by-default and safe mode

| # | Step | Expected | Result |
|---|---|---|---|
| 1.1 | Load a schema 9 `gorca.toml` with comments and unknown keys | Migrates to schema 10 stamp-only (`schema = 10`); comments, unknown keys and values preserved; defaults `experimental.* = false` | |
| 1.2 | Run with default settings (`schema = 10`, no `[experimental]`) | No preview worker, cache, key grab or channel; `info.coverage` / `browse.coverage_list` / `browse.coverage_alternative` / `browse.related` answer "preview disabled"; `repr_*` counters stay zero; transcripts match pre-0.6 | |
| 1.3 | Set `representation = true` only (`related = false`), restart | Coverage commands work; `browse.related` answers "preview disabled"; no related worker/store or session key | |
| 1.4 | Set `related = true` without `representation = true` | `gorca config check` warns "experimental.related has no effect without experimental.representation"; startup succeeds; effective related off; commands answer "preview disabled" | |
| 1.5 | Set `summaries = true` without `related`; set `map_surface = true` | Warning diagnostic for summaries; `map_surface` accepted with no effect; startup survives | |
| 1.6 | Try to change `experimental.*` with a live reload / `gorca ctl set` without restart | Effective runtime unchanged until restart; the control response says restart required; file remains editable in safe mode | |
| 1.7 | Start in safe mode with `representation = true, related = true` | All effective values forced off; one info log line; no worker/cache; commands answer "preview disabled"; config file unchanged | |
| 1.8 | Check default keymaps and `gorca ctl commands list` | No default bindings for `info.coverage`, `browse.coverage_list`, `browse.coverage_alternative`, `browse.related`, `browse.gist`; all discoverable in the command list and learn mode with their required settings in help | |
| 1.9 | Bind a non-gorca chord to `info.coverage` while the flag is off, then on (restart) | While off the key reaches the application (no grab); while on the chord is grabbed and runs the command | |
| 1.10 | Run in English and Russian UI | Help, summary, category, status, relation and boundary strings are localised; no literal user-facing strings (`cargo xtask strings` clean) | |

## 2. Coverage field, summary and math (R-1, R-2)

| # | Step | Expected | Result |
|---|---|---|---|
| 2.1 | `cargo test -p gorca-represent` | All golden vectors, property tests and frozen negative tests pass; printed Eq. (4) counterexample values rejected; no floating point in field math; no `unwrap` in non-test code | |
| 2.2 | `cargo test -p gorca-represent` vectors vs `tools/research/representation/` output | Python reference reproduces every golden (coverage fixed-point, edge accessibility, tables, A1/A2, `D(A)`); no drift | |
| 2.3 | Inspect table snapshots for `req.v1` / `wt.v1` | Text, code, table, math, described figure, name-only figure, undescribed figure, fallback, structural, redacted and unknown classifications match the versioned tables | |
| 2.4 | `info.coverage` in a document / window surface / desktop scope | Summary names scope and counts (total, covered, partial, uncovered, unknown); cold cache says "coverage not ready yet" and warms; no later automatic speech; failed build says "coverage unavailable" | |
| 2.5 | Press `info.coverage` twice | Adds role-class counts and, for a partial current node, nearest alternative (relation, label, role) or "no covered alternative"; no numeric scores spoken | |
| 2.6 | Fetched node with empty description vs unfetched node | Fetched empty description is scored (e.g. an undescribed figure is uncovered); unfetched node is counted as unknown and not called uncovered | |
| 2.7 | Turn speech off and disconnect/disable braille | Summary says "no active output channel"; statuses are uncovered; no panic/division by zero; no channel setting is changed | |
| 2.8 | Scope larger than 50 000 nodes (`--max-nodes` / fixture) | Summary includes "truncated scope"; export sets `truncated: true`; counts cover the built prefix | |
| 2.9 | Any redacted/sensitive fixture | Redacted nodes excluded from coverage lists/summary gap wording; edges incident to them have `psi = 0`; no secret text in summary or chooser | |
| 2.10 | Empty scope | Answers "no coverage available"/"no coverage items" without a mode change | |

## 3. Coverage chooser and JumpTo (R-10)

| # | Step | Expected | Result |
|---|---|---|---|
| 3.1 | `browse.coverage_list` on a warm scope with all four statuses | Chooser title "Scope coverage"; categories in order Uncovered, Partial, Unknown, Covered; empty categories omitted | |
| 3.2 | Open on a cold scope | Chooser opens pending (or waits within the 250 ms deadline +5 ms); first page resolves through the listener or shows "coverage unavailable" on failure | |
| 3.3 | Type-to-filter and page through a long category | Filter matches label/detail; paging uses precomputed lists (no scan); counts/status announced normally | |
| 3.4 | Press Enter on an item | Chooser closes; cursor moves to that node through the normal review/browse destination and destination is spoken with normal wording, not ad-hoc text | |
| 3.5 | Fixture where a target disappears or becomes secret before Enter | Activation refused ("item no longer available" or safe no-op); no jump to a secret/removed target | |
| 3.6 | Inspect categories for redacted/structural nodes | They never appear in any category; only Uncovered/Partial/Unknown/Covered content nodes are listed | |

## 4. Nearest covered alternative (R-2)

| # | Step | Expected | Result |
|---|---|---|---|
| 4.1 | `browse.coverage_alternative` on a Partial node with a described-by/labelled-by/controls neighbour within one hop | Jumps to that Covered target and speaks it through normal review presentation; no numeric score in the alternative line | |
| 4.2 | Partial node whose nearest Covered target is two hops away through a structural container | Alternative found with relation word of the first edge; target is never the structural container | |
| 4.3 | Current node Covered, Redacted, Unknown or structural | Answers "no covered alternative" (or unavailable), no jump | |
| 4.4 | Current node Uncovered (ADR-0036 r1.1 Partial-only rule) | Answers "no covered alternative"; recorded as a known limitation with the Uncovered structural fallback deferred to 0.6.x, not a crash or silent no-op | |
| 4.5 | Cold cache / failed build | "coverage not ready yet" (warms) / "coverage unavailable"; no jump | |
| 4.6 | Try `browse.coverage_alternative` in Focus, Browse and Review scopes | Scope selection matches the guide (document, focused window surface, review node surface, desktop) | |

## 5. Related chooser (R-9; requires `related = true`)

| # | Step | Expected | Result |
|---|---|---|---|
| 5.1 | `browse.related` on an eligible content block in a document | Cold build/query may wait within deadlines; warm list opens "Related here"; Enter jumps to selected block and speaks it normally; no scores/cosines spoken | |
| 5.2 | Determinism of ranking and text/structure encoding | Same fixture, scope and session key gives identical ranking/vectors; text and structure encoders match goldens; ru and en fixtures covered | |
| 5.3 | Current block ineligible, Desktop, or no text vector | "no related content"; no list opened | |
| 5.4 | Force a partial index (lower store cap or truncated scope) | Disclosure "related index partial" before the list; no entry exceeds the 96 MiB cap; no crash | |
| 5.5 | Worker failure / timeouts | "related unavailable"; other preview commands and normal reading unaffected | |
| 5.6 | Quality gate: `cargo test -p gorca-core --test related_quality -- --nocapture` | Overall hashed MRR@10 >= lexical baseline and P@5 >= 0.60. Record exact numbers; last measured: hashed MRR@10 0.9477, P@5 0.6267 vs lexical 0.8684/0.5533 (n = 60); per-language regression floors en 0.60 / ru 0.55 (accepted for the preview); ru P@5 0.5733 is below the 0.60 target (accepted risk), en P@5 0.6800 | |

## 6. Speech, braille and no automatic toggles (R-10)

| # | Step | Expected | Result |
|---|---|---|---|
| 6.1 | Record speech/braille settings before and after every preview command | No change to `braille.enabled`, speech on/off, punctuation, verbosity, mode cycle or keymaps; preview never toggles a channel | |
| 6.2 | Run coverage commands with braille ready | Summary, chooser and boundary messages reach braille through the existing PresIr/braille renderer; braille layout/table/cursor unchanged | |
| 6.3 | Run normal focus/browse/review/find/alerts with flags on and with a background build running | Output is unchanged; no preview announcement appears without an explicit command; alerts not delayed; no late speech from a cold build | |
| 6.4 | Compare transcripts/counters with flags off vs a pre-0.6 build on the same script | Byte-identical normal output; zero `repr_*` activity when off; no key grab added | |
| 6.5 | `browse.gist` | Reports "not available yet" (planned); no partial gist output | |

## 7. Privacy canary (R-3, mandatory)

| # | Step | Expected | Result |
|---|---|---|---|
| 7.1 | Plant canary strings in password fields, editable content, a sensitive application (`[security] sensitive_apps`), a private/incognito browser window, terminal content, and X-11 patterns (password prompt, PEM key, JWT, token) | Zero canary bytes in field export, chooser text, logs, diagnostics/counters, counters.toml and memory dumps of the RAM store | |
| 7.2 | Count keys derived for canary inputs | Zero keys created before eligibility; `repr_keys_blocked` accounts for blocked candidates; no vector entry for canary content | |
| 7.3 | Monitor files and sockets during a preview run | Zero files written by preview/related (except an explicit `field-export --out`), zero sockets, no network/model files; RAM-only session key not logged | |
| 7.4 | Trigger scope close, app gone, private-window/sensitive change, revocation or masking while entries are cached | Field cache and related store entries dropped immediately; next build/query contains no stale entry | |
| 7.5 | Check export of a redacted/sensitive fixture | Redacted nodes keep only role/structure, `req = 0`, `phi = 0`, `status: "redacted"`; no text, names or hashes appear anywhere | |

## 8. Determinism and regression (R-2, R-11)

| # | Step | Expected | Result |
|---|---|---|---|
| 8.1 | Run `gorca debug field-export --fixture FIXTURE` twice, compare bytes | Byte-equal `gorca.field.v1` JSONL; no timestamps, text or keys; node/edge ordering deterministic | |
| 8.2 | Run field export without `--fixture` | Fails closed with a message naming `--fixture`; never guesses a live scope | |
| 8.3 | Run `gorca debug graph-export` on its fixture | GV G3 output unchanged (2601 B golden); GV JSONL schema untouched | |
| 8.4 | Run workspace gates: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test`, `cargo run -p xtask -- deps`, `cargo run -p xtask -- strings`, `cargo run -p xtask -- legacy` | All pass; `gorca-represent`/`gorca-vector`/`gorca-features` are `NEUTRAL`/`TOKIO_FREE`; rule 15 holds; no connector/HTTP/TLS/model crate reachable | |
| 8.5 | Re-run GV G1–G4, find, review, where-am-i and existing config migration tests | Existing numbers/fixtures unchanged; no new default bindings; schema 9→10 fixture migrates cleanly | |

## 9. Latency, memory and fault gates (R-4..R-8)

Measure on a labelled host with the PR-10 procedure; record report paths, load and governor.
Warm numbers are targets; the G1 baseline numbers below are the last recorded synthetic snapshot
bench baseline, not a live application.

| Id | Gate | Target / ceiling | Recorded value | Result |
|---|---|---|---|---|
| R-4 | Field overlay build | p99 <= 1 ms at 10k nodes and <= 10 ms at 100k (overlay on cpu pool); G1 baseline unchanged (10k 2.404 / 3.115 ms, 100k 22.465 / 23.511 ms); cold 10k <= 50 ms / 100k <= 200 ms p95 | | |
| R-5 | Chooser/command latency | warm `browse.coverage_list` open -> first page <= 15 ms p99; warm `info.coverage` / `browse.coverage_alternative` <= 5 ms p99; cold page resolved/failed by 250 ms deadline +5 ms | | |
| R-6 | Hot-path non-interference | key -> speech p99 < 15 ms unchanged; delta p99 <= 0.5 ms (target <= 0.2 ms) with builds/vectors on cpu pool; alerts/stop unaffected | | |
| R-7 | Fault/deadline | 100 % preview requests resolve or fail by deadline +5 ms with worker SIGSTOPped, 10x slowed or killed; no core stall, missed focus or alert; worker restarts | | |
| R-8 | Memory | field snapshot ~28 B/node + 17 B/edge (about 0.5 MB at 10k, 4.8 MB at 100k); field cache <= 32 MiB; related store <= 96 MiB; no growth over soak; flag off zero | | |
| R-9 | Related scan/query/build | exact scan 10k/100k <= 1/10 ms p99; warm query <= 30 ms p99; cold 2k <= 400 ms p95; encode target <= 50 us per short block | | |

## 10. Private-session integration (R-10)

| # | Step | Expected | Result |
|---|---|---|---|
| 10.1 | Private headless session with GTK3/GTK4 fixture app, web document fixture and planted canaries; enable `representation` | Run `info.coverage`, `browse.coverage_list` (page/filter/Enter JumpTo), `browse.coverage_alternative`; transcripts and braille output match expectations; no live-session grab/ownership changes | |
| 10.2 | Same session with `related = true` | `browse.related` list, filter, Enter JumpTo and boundary messages work on the fixture corpus; secret/removed targets skipped | |
| 10.3 | Run the same script with the flags off and compare transcripts/counters | Identical to pre-0.6 behaviour; zero preview counters; no key grabs | |
| 10.4 | Run in English and Russian UI | All preview messages, category titles, status and relation words localised; no missing catalogue entries | |

## 11. Deferred (not part of the 0.6.0 exit gate)

- **R4b extractive gist/outline** (`browse.gist`, `experimental.summaries`): reserved; stretch for
  0.6.x. Design criteria (extractive MMR, scope/length disclosure, expand, no redacted nodes) are
  in ADR-0036 §3.9 and do not gate 0.6.0.
- **Blind-user study and default-on gate:** the preview stays opt-in. Default-on needs a separate
  study with blind and partially sighted participants on real apps/tasks using the dissertation
  metrics (ILT, IRS, FASR, SCI, MRE, NASA-TLX) with a pre-registered protocol, explicit `D(A)`
  boundaries and a privacy/performance audit. No 0.6.0 slice depends on the study. Record the
  study protocol, cohort and result path here when it runs.
- **Deferred stack:** ONNX/`gorca-perceive` sidecar and e5 semantic find, OCR/SigLIP/pixels,
  MapSurface/SOM, HNSW/ANN, label memory/persistence, RDF/OWL/SHACL, FLF/DLF switching,
  live-scope field export, provenance-aware edge weights, personalization.

## Sign-off

| Role | Name / date | Verdict / notes |
|---|---|---|
| Implementer (rust/python) | | |
| Test engineer | | |
| Perf engineer | | |
| Reviewer | | |
| Orchestrator / owner | | |

Acceptance requires: all R-1..R-11 rows pass or have an explicit recorded deferral with owner
agreement; preview remains off by default; ADR-0036 status is updated only after review and
acceptance (currently Accepted, r1.2, with accepted conditions in §12: R-8 logical cap vs RSS,
related 50,000-node cap and 800 ms build deadline scope limit, R-9 load sensitivity, ru P@5
0.5733 under the 0.55 floor, process-level R-7 and live-GTK R-10 evidence scope).
