# Reviewer Block 8 re-review — commit `9247eec6`

Date: 2026-12-21 (review run 2026-12-19)
Scope: focused adversarial re-review of `9247eec6` against the ten must-fix findings in
`docs/reports/2026-12-21-reviewer-block8.md`, the M15/M23 fix reports, and the S-10 rerun report.
No repository code was modified, no commit was made, and no live desktop, live bus or live session
was touched. The only repository file written by this review is this report. Temporary probes and
build artifacts lived under `/tmp` and were removed afterwards.

## Verdict

**PASS WITH FIXES** — seven of the ten original must-fix items are closed (MF-1, MF-2, MF-4,
MF-5, MF-6, MF-8, MF-9); MF-3 and MF-7 are only partially closed, and MF-10 remains open. Four
remaining must-fix findings are listed below. One is a new high-severity fact-runtime regression
introduced by the MF-7/SF-3 optimization, one is a remaining X-11 copy leak on partial-line
selections, and two are acceptance failures: the committed S-10 CH5 test is red on `9247eec6`,
and the X-5 probe/gate integration still cannot certify MF-10.

M23-0 is still not ready to wire into core/daemon; MF-R2-1 is a quarantine bypass in the runtime
contract itself and the performance scaling in SF-R2-1 needs attention before enabling the T2
register ceiling.

---

## Must-fix (remaining)

### MF-R2-1 — [High, regression] Wide quarantine misses peer scopes when two sources share peer and scope; quarantined source can still have facts admitted
Files: `crates/gorca-fact-api/src/runtime.rs:1322-1344` (`effect_target`), `:1365-1375`
(`apply_book_event`), `:1645` (`process_fact` live check); `crates/gorca-fact-api/src/state.rs:512-624`
(`apply_tracked`).

Failure scenario: two named sources (`ext.a`, `ext.b`) share peer `pkg` and are both attached to
scope `s1`; `ext.a` is also attached to `s2` and `s3` and commits enough violations to trigger wide
quarantine. `SourceBook::apply_tracked` correctly emits a `BookChange` for `ext.b @ s1` with
`after = Quarantined`. `apply_book_event` then maps every `BookChange` through
`effect_target(source, &peer, change.scope)` ignoring `change.identity`. Because the triggering
source `ext.a` itself has an attachment at `s1`, `effect_target` returns `(ext.a, s1)` for both the
`ext.a` and `ext.b` changes. `ext.b @ s1` is skipped, its runtime `last_coarse` and port stay
`Active`/open, and no `Mask`/`ClosePort`/epoch/notice is applied to it. `process_fact` trusts
`att.last_coarse` at `runtime.rs:1645`, so a later valid offer from the quarantined `ext.b` is
admitted while the book state says `Quarantined`.

Measured probe (`/tmp/gorca-review-b8-r2/debug/probe-b8`, public fact-api API, clean `9247eec6`):

```
after A 12 violations: state_A=Some(Quarantined) open_A=false state_B=Some(Quarantined) open_B=true
B s1 events after wide quarantine: []
B s1 post-wide VALID offer outcome = Accepted report=SliceReport { processed: 1, admitted: 1, parked: 0, rejected: 0, superseded: 0, duplicates: 0, collisions: 0, dropped: 0, elapsed_micros: 7, more: false }; events=["Admitted"]; state=Some(Quarantined) open=Some(true)
```

The parent of `9247eec6` refreshed every peer attachment before applying effects (the old
`apply_book_event` `before` loop), so this is a regression introduced by the MF-7/SF-3 refactor.
The existing broad-quarantine tests use distinct peers or single-source scopes and do not cover
multiple named sources sharing one peer and scope.

Fix: in `apply_book_event`, consume each `BookChange` using `change.identity` and `change.scope`
directly, locating every attachment whose source identity equals `change.identity` and whose scope
equals `change.scope` (plus the triggering source's own attachment when identities alias). Sort
the resulting attachment targets by `(SourceId, Scope)` before accumulating effects and notices.
Update `last_coarse`, port state and queued/parked cleanup for every affected attachment. Do not
make `process_fact` depend only on cached `last_coarse`: derive live state from
`book.state(identity, scope)` or otherwise fail closed. Add a regression test with two named
sources sharing a peer and scope, one also having additional scopes to trigger wide quarantine;
assert both attachments transition, both ports close, the second source's offer is rejected, and
event order is deterministic.

### MF-R2-2 — [High, security; MF-3 residual] Partial-line copy selection leaks a secret prompt's answer
Files: `crates/gorca-core/src/browse/copy.rs:234-244` (filter over `p.out.split('\n')`),
`:362-391` (`seed_secret_lines`).

Failure scenario: a document line is `Password: hunter2`. The user selects only `hunter2` (or a
suffix after the prompt), so `project(lo, hi)` is called with `lo` inside that line.
`seed_secret_lines` replays only full document lines before `line_of(lo)` (`:362-375`), and the
line filter at `:238-244` sees only the projected selection text `"hunter2"`, not the line prefix
`"Password: "`. `SecretLines::is_secret("hunter2")` is false (no assignment, no token prefix, below
the 32-byte high-entropy threshold), so the answer is copied and `dropped_sensitive` is false.

Measured probe in a temporary test added only to the `/tmp` clean-HEAD snapshot
(`git archive 9247eec6`, snapshot copy of `copy.rs`):

```
REVIEWER flat="\nPassword: hunter2" len=18
REVIEWER partial="hunter2" dropped_sensitive=false empty_kind=None
```

The existing whole-line test `a_selection_after_a_prompt_keeps_the_prompt_state_from_preceding_lines`
passes because selecting the entire answer line still matches the seeded prompt state; it does not
exercise a selection that starts mid-line. The same gap applies to selecting a suffix inside a PEM
header or an interior PEM line when the prefix that establishes the PEM/prompt state is omitted.

Fix: classify full document lines, not projected fragments. For each document line intersecting
`[lo, hi)`, feed the complete line text (line prefix, selected part and suffix as needed for the
stateful `SecretLines` heuristics) through the filter and map the result back to projected line
segments; at minimum seed with `[line_start(lo), lo)` and include the current line prefix when
testing `is_secret`. Add CH4 tests for selecting exactly `hunter2` from `Password: hunter2`,
selecting a suffix of a prompt line, and starting inside a PEM header/interior line.

### MF-R2-3 — [High, acceptance] Committed S-10 CH5 test fails on `9247eec6` after SF-11
Files: `tests/chooser/s10_m15_gates.rs:425-437, 459`; `crates/gorca-core/src/clipboard.rs:129-134,
633-638`.

The committed S-10 test drives a `ClipError::TooLarge` read answer and expects
`["clipboard not available"]` (`s10_m15_gates.rs:437`). SF-11 changed read-error mapping so
`TooLarge` is not `is_unavailable()` (`clipboard.rs:129-133`) and `say_clipboard_read_error` speaks
`ClipboardReadFailed` / `"clipboard read failed"` (`clipboard.rs:633-638`). Running the clean-HEAD
snapshot with the committed S-10 overlay tests produced **10 passed, 1 failed**:

```
test browse::tests::s10_ch5_info_clipboard_10k_and_4mib_first_speech_latency_and_privacy ...
thread ... panicked at crates/gorca-core/src/browse/tests.rs:6965:9:
assertion `left == right` failed
  left: ["clipboard read failed"]
 right: ["clipboard not available"]
```

The earlier S-10 report line 55 and
`docs/reports/2026-12-21-test-engineer-m15-s10-rerun-results/diagnostics/s10-core-gates-with-working-tree-fix.log:18`
record `over_4mib=TooLarge->clipboard_not_available` as PASS; that run predates the SF-11 mapping
now committed, so the committed acceptance evidence is inconsistent with `9247eec6`.

Fix: reconcile the product decision. If SF-11 is intended (oversized read is a read failure, not an
unreachable clipboard), update `s10_m15_gates.rs:425-437,459` to expect `"clipboard read failed"`
and update the report/result text; add S-10 or unit coverage for `Timeout`, `Busy`, `Failed` and
`RateLimited` mappings. If `TooLarge` should remain `"clipboard not available"`, add it to
`ClipError::is_unavailable` (and adjust the unit test at `clipboard.rs:761`). Rerun the official
S-10 attempt on the final commit and preserve the new results; do not reuse the pre-SF-11 log.

### MF-R2-4 — [Medium/High, acceptance; MF-10 residual] X-5 probe always reports SKIP, overlay tests are outside the normal gate, and no post-fix official S-10 attempt exists
Files: `tests/chooser/s10_m15_gates.rs:349-368` (X-5 probe); `tests/chooser/run_s10.sh:107-114`
and `tests/chooser/s10_inside.sh:47` (overlay); `docs/reports/2026-12-21-test-engineer-m15-s10-rerun.md`.

- X-5 at `9247eec6`: `git grep` finds no sensitive-app denylist in `gorca-config` at HEAD, so X-5
  is genuinely absent from this commit. The committed probe is also ineffective: it reads only
  `gorca-config/src/lib.rs` and searches for lowercase strings
  `sensitive_apps|sensitive-app|app_denylist|password_manager`. The current working tree (edited
  concurrently by another agent, not part of `9247eec6`) already exposes
  `lib.rs:23,36` (`pub mod sensitive; pub use sensitive::{DEFAULT_SENSITIVE_APPS, SensitiveMatcher};`),
  yet that file still contains none of the four searched strings, so the probe would still print
  `S10|CH4_X5|SKIP|...` and never run an X-5 canary sweep. It probes a filename/string shape, not
  config behavior or core/daemon enforcement.
- The CH4/CH5/SM gate files and `s10_find_ch4.rs` are appended to a copied `browse/tests.rs` only by
  `run_s10.sh:111-112`; normal `cargo test`/the gate never compiles them. The new latency tests are
  `#[ignore]` debug/release diagnostics (`elements.rs:1893,1960`, `find/latency_tests.rs:166`).
- No official S-10 attempt on `9247eec6` was recorded: the official attempt in the S-10 results ran
  `git archive d013332b` plus a working-tree overlay and ended `status_browser=1`, `status_tests=1`,
  with `EL.find.go` failing 3/3; candidate-fix diagnostics are not an official rerun on the commit.
  The committed S-10 report also still says harness changes are uncommitted although
  `tests/chooser/*` is now committed. Browser e2e (Firefox/Chromium) was not rerun by this review.

Fix: replace the X-5 text probe with a behavioral test (or a compile-time/API presence check that
actually exercises `SensitiveMatcher` once the config lands, plus a canary sweep through
elements/find/copy/speech); keep the explicit SKIP only while the API truly does not exist. Make
the S-10 core canary/gate tests part of a normal test target or CI gate (feature-gated if compile
cost matters). Run the full S-10 browser and private-shell attempt on the final commit and record
the real statuses, including failures.

---

## Should-fix

### SF-R2-1 — [Medium, performance] M23 tombstone accounting is O(n) on every admission and health call
Files: `crates/gorca-fact-api/src/runtime.rs:281-283` (`ScopeRegs::live_len`), `:292-323`
(`remove`, `trim_tombstones`), call sites `:1255` (`health`), `:1618` (`admit_with`), `:1732`.

`live_len` scans every map value on each admission and each health report; `trim_tombstones` scans
keys to select a victim and `remove` does another linear `keys.iter().position`, so once a scope
has mass-expired tombstones above `2 * max_registers`, every insertion pays full scans/removes.
Measured on the temporary probe (debug build, one run; `perf` binary):

```
max_registers=32:   32 admissions in 233.764µs   (7.305µs/fact);  100 health() in 209.686µs  (2.096µs/call)
max_registers=256: 256 admissions in 1.931415ms  (7.544µs/fact);  100 health() in 503.884µs  (5.038µs/call)
max_registers=1024: 1024 admissions in 13.417483ms (13.103µs/fact); 100 health() in 1.671638ms (16.716µs/call)
```

At the T2 ceiling (`max_registers=16384`) with tombstones at the cap, a scan of 32K entries per
admission risks exceeding the 50µs M-14 slice budget and the M-16 health contract. Fix: maintain
an incremental live counter, an index for O(1) key removal, and a deadline-ordered structure
(heap or FIFO ring) for tombstones; add a benchmark/test at the T2 cap plus mass expiry. Also
note `ScopeRegs::len` at `:275-277` still counts tombstones and is used by metrics/purges; check
each caller's intended semantics.

### SF-R2-2 — [Medium, performance] `speakable::secret` root walk is O(depth) per node
File: `crates/gorca-core/src/speakable.rs:28-42`; called by `text_in` (`:56-62`) and by find/copy/
elements paths. MF-2 correctly removed the 64-level cap, but each call now walks up to the live
node count (up to depth 512) via `d.node`/`d.parent`; a deep hostile document with many text nodes
makes speech/copy/elements O(nodes × depth) on the Reader. Cache the secret flag per traversal or
precompute/memoize `secret` per document revision/node; add a deep-width latency test (not
benchmarked in this review).

### SF-R2-3 — [Medium, behavior] Filtered elements `count()` returns `None` for unknown, and `next_nonempty` treats `None` as nonempty
Files: `crates/gorca-core/src/chooser/sources/elements.rs:793-805, 838-849`;
`crates/gorca-core/src/chooser/engine.rs:529-546`.

With an active filter, `ElementsSource::count` returns `Some(len)` only for a ready cached order
and `None` while cold. `next_nonempty` checks `count != Some(0)`, so `None` is treated as
nonempty: Tab category cycling can land on a category with zero filtered matches (previously the
synchronous exact count skipped it). For small categories the listener path now also always
dispatches to the worker instead of computing the provisional inline page, so the first filtered
page waits for the worker rather than appearing immediately. Distinguish `Unknown` from `Some(0)`
and either prefetch counts on the worker or treat an empty filtered page as a signal to continue
cycling; keep a provisional cache path where safe without scanning on the Reader.

### SF-R2-4 — [Low, race] Clipboard owner renewal can drop a ready old-watch signal when renewal completes in the same poll
File: `crates/gorca-daemon/src/clipboard.rs:140-151`.

`renew_owner` uses `tokio::select! { biased; pending; watch.next() }`. If the pending
subscription and the old watch both become ready in the same poll, the biased select commits the
new watch and drops the old one without observing the old watch's pending event, so the
owner-change notification can be lost (the duplicate delivery window is only harmless if
observed). After `pending` resolves, drain any immediately-ready old-watch notifications before
replacing/dropping it (or poll the old watch once after the biased branch), and add a test for the
same-poll overlap case.

### SF-R2-5 — [Low, coverage] Native-copy keymap/physical-keycode branch is not tested
File: `crates/gorca-core/src/clipboard.rs:461-495`.

SF-10 added matching through the `browse.copy` keymap chord and `static_keycode("c")`, but the
existing tests use `chord: None` and only Latin/Cyrillic keysyms, so the new branch is not
exercised. Add tests with a keymap-bound BrowseCopy chord (and a non-Latin keysym) and a physical
keycode-only event; verify a plain Ctrl+C release or an unconsumed event does not arm the native
copy window incorrectly.

### SF-R2-6 — [Medium, memory] Filtered elements cache bounds order indices but not key/label storage
Files: `crates/gorca-core/src/chooser/sources/elements.rs:415-416, 433-466, 488-544`.

`FilterCache` caps `order.len()` (`MAX_CACHED_FILTER_INDICES = 2_000_000`) but each entry also
holds `Arc<CatKeys>` containing all nodes and folded key strings for the category, and the
per-category `Shared::keys` array keeps one `CatKeys` per category until revision change. A page
with very many elements or very long accessible names can retain large label data indefinitely
for the open chooser, even though the filter cache evicts old entries. Bound `CatKeys` by node and
byte/char limits (fail closed or stop caching oversized categories) and release keys when the
chooser closes or the document changes; add a large-category memory/latency test.

### SF-R2-7 — [Low, integration] MF-9 manifest-to-grant bridge still has no production caller
Files: `crates/gorca-plugin-host/src/fact_grant.rs:51-100`, `package.rs:178-210`; repository grep
for `extension_fact_grant` finds only its definition/tests and the trust-permission table.

The parser (`[permissions.contribute-facts]`) and policy validation are present and tested, but
nothing in production constructs the grant for an installed add-on (M23 is still not wired into
core/daemon). Before wiring, add the loader/package production call and assert `GrantPolicy`
validation at attach; otherwise a future wiring can bypass the bridge by calling the API directly.

---

## Nits / remaining small items

- `element_label` double computation (original nit 2) is fixed via `element_detail_with_label` and
  reuse in `element_detail`; `element_detail` is test-only (`browse/present.rs:284-290`).
- Elements worker panic path (original nit 3) now replies `PageError::Unavailable` and drains the
  queued job (`elements.rs:622-673`), with no new non-test `unwrap`.
- Original nit 1 (gated grabs merged across Focus/Browse) is untouched and remains a custom-keymap
  over-grab risk.
- Original nit 4 (empty review zone offset clamp `zlen.saturating_sub(1)` at
  `crates/gorca-core/src/find/review.rs:109,125`) remains. Fine for current models; validate empty
  zones if models can create them.
- Original nit 5: ADR-0034 still says S-7 in progress and S-8..S-10 not started (`docs/adr/0034-*:7-8`);
  update when this work is accepted.
- `ChannelFindListener` now waits up to `DONE_SEND_TIMEOUT = 100 ms` with `park_timeout` when the
  channel is full (`crates/gorca-core/src/find/sources.rs`); a full channel can stall the single
  find worker for 100 ms per result. Acceptable as a bound, but consider an explicit overload
  reply/counter and keep it out of the Reader thread.
- The S-10 report still says the harness changes are uncommitted; they are committed in `9247eec6`.
  Update the report wording when rerunning.

---

## Verification matrix for original MF-1..MF-10

| Item | Status | Evidence |
|---|---|---|
| MF-1 key release cancels find | **Fixed** | `commands/keys.rs:22` gates `find_cancel_pending` on `pressed && kind != Release`; clean snapshot S-10 `s10_find_prompt_key_release_must_not_cancel_pending_find` passes (`S10|FIND_RELEASE_REGRESSION|PASS`); full core suite passes. |
| MF-2 secret ancestry depth 512/600 | **Fixed** | `speakable.rs:28-42` walks to root bounded by live doc size; new tests for depth 70/512/600 speech masking pass in full core run; find/copy/elements use the helper. |
| MF-3 X-11 prompt context at secret nodes/selection start | **Partially fixed** | `find/doc.rs` visible-prefix/flush fix and whole-line copy seeding pass (`an_inline_secret_field...`, `a_selection_after_a_prompt...`), but mid-line selection still leaks (MF-R2-2). |
| MF-4 elements filtered work off Reader | **Fixed functionally** | `elements.rs:793-859` serves filtered count from ready cache and dispatches uncached filtered pages to worker; full core suite passes; ignored debug W4 filtered test reports p50 185.187 µs / p99 198.693 µs and dispatch p50 629 ns / p99 1.71 µs (release gate not run by this review). Behavior/perf follow-ups SF-R2-3/SF-R2-6. |
| MF-5 review cold index off Reader | **Fixed** | `find/flow.rs` worker `FindJobSource::Review`, guarded pending/apply and flat prefix table (`find/review.rs:98-130`); review tests pass (55 passed, 1 ignored), cold submit debug latency 97.171 µs (ignored test). |
| MF-6 M23 attach in Detach grace | **Fixed** | `runtime.rs` reattach path revalidates and drives Hello; `reattach_inside_detach_grace_resumes_and_keeps_registers` passes; fact-api tests pass. |
| MF-7 deterministic M23 order/attribution | **Regressed in multi-source case** | `state.rs:606-610` sorts wide peers and `runtime.rs:1377` sorts targets; determinism test passes for insertion orders, but `effect_target` loses `change.identity` (MF-R2-1). |
| MF-8 M23 hash collision detection | **Fixed** | `RegMeta` stores value/basis/conf/ttl and `same_fact` replaces FNV; `admission_collision_compares_canonical_fields_not_a_hash` passes. |
| MF-9 GrantPolicy caps / manifest bridge / attach validation | **Fixed with caveat** | Tier ceilings, primary-only rejection, `attach` tier/policy checks, manifest parser; fact-api + plugin-host tests pass (51 fact-api lib, 4 fuse_runtime, 24 runtime, 103 plugin-host lib + integration). Production manifest-to-grant caller still missing (SF-R2-7). |
| MF-10 e2e acceptance honesty | **Not closed** | Typing fix and stale XFAIL removal are committed; `EL.find.go` code is committed; however committed S-10 CH5 is red (MF-R2-3), X-5 probe is invalid/always-SKIP, overlay tests are outside normal gate, and no official S-10 rerun on `9247eec6` exists (MF-R2-4). |

---

## Verification performed (commands and measurements)

- `cargo test -p gorca-fact-api -p gorca-plugin-host --offline --lib --tests -- --test-threads=6`
  (dedicated `/tmp/gorca-review-b8-r2` target, debug info off): exit 0. Passed 51 fact-api lib,
  4 fuse_runtime, 24 runtime, 103 plugin-host lib, plus integration suites.
- Full core test binary `/tmp/gorca-review-b8-r2/debug/deps/gorca_core-82319b18b2039a8d` on the
  working tree: **1500 passed, 0 failed, 10 ignored** in 71.52 s. (Working-tree `gorca-config` had
  concurrent uncommitted edits from another agent; the core source under review matches the commit
  and the clean-HEAD snapshot below was used for S-10.)
- Clean-HEAD snapshot `git archive 9247eec6` under `/tmp/gorca-b8-snap` with `s10_find_ch4.rs` and
  `s10_m15_gates.rs` appended to `browse/tests.rs` (same overlay as `run_s10.sh`), compiled and
  run: `... gorca_core-82319b18b2039a8d s10_ --test-threads=1 --nocapture` →
  **10 passed, 1 failed**; failure is MF-R2-3 CH5 `clipboard read failed` vs
  `clipboard not available`. The other S-10 gates (CH4 copy/elements/find/clipboard, SM3, SM5,
  key-release, private session skip) pass.
- Ignored debug tests: `elements` W4 filtered p50 185.187 µs / p99 198.693 µs, new-query dispatch
  p50 629 ns / p99 1.71 µs; `find` review cold submit 97.171 µs.
- `cargo check -p gorca-fact-api --examples --offline` ok; `cargo check -p gorca-bench --bins
  --offline` ok; `cargo clippy -p gorca-bench --bins --offline -- -D warnings` clean.
- Fact-runtime public-API probe (temporary crate `/tmp/gorca-probe-b8`, clean `9247eec6`):
  wide-quarantine multi-source output above; perf output above.
- X-11 partial-line probe: temporary test in `/tmp` snapshot copy only; output above.
- No full workspace gate (`cargo fmt`, workspace clippy, `xtask deps/strings/legacy`) was run:
  another agent was concurrently editing `crates/gorca-config` and i18n catalogs, and the brief
  required no code changes and preservation of concurrent work. I did not touch those files.
- All temporary directories and logs under `/tmp` used by this review were removed after the run.

## Contract / scope checks

- No WIT changes, no PresIr field-kind changes, no model semantic changes and no `unsafe` found in
  the scoped diff.
- No new non-test `unwrap`/`expect`/`panic` in the changed production paths; mutex poisoning is
  handled via helpers, and new D-Bus/helper calls carry deadlines.
- FUSE/fact-api compatibility tests pass; M23 remains unwired from core/daemon and `m23_bench` was
  not rerun, so the M-14/M-15/M-16 numbers are still the pre-change evidence and must be rerun
  after MF-R2-1/SF-R2-1 fixes.
- X-5 denylist is absent at `9247eec6`; the current working-tree `gorca-config/src/sensitive.rs`
  edits are uncommitted, belong to another agent, and are explicitly not counted as part of this
  commit or verified here. The X-5 sweep remains open.

## Risks / open questions

1. M23-0 is not production-wired; fixing MF-R2-1 and then wiring without an integration test for
   multiple sources sharing a peer/scope could reintroduce the quarantine bypass.
2. The S-10 browser/private-shell results in the committed report are candidate diagnostics, not
   an official clean rerun on `9247eec6`; this review did not launch a private shell or browser.
3. X-5 enforcement in core/daemon is not present at the reviewed commit and cannot be asserted green
   by the committed probe; a real canary sweep is needed once the config and consumers land.
4. The partial-line X-11 leak is security-relevant for any copy selection made inside a password
   prompt/PEM line; treat MF-R2-2 as a release blocker for clipboard privacy, not only a test gap.
5. Perf results for M23 are debug-build probe numbers; release numbers at the T2 register ceiling
   were not measured.
