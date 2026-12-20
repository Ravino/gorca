# Reviewer Block 8 re-review — commit `962d411a`

Date: 2026-12-21 (review run 2026-12-19)

Scope: focused adversarial re-review of `962d411a` against the remaining must-fix items in
`docs/reports/2026-12-21-reviewer-block8-r2.md` (MF-R2-1, MF-R2-2, MF-R2-3, MF-R2-4, SF-R2-1),
and a review of the new X-5 sensitive-app / X-6 modal-prompt code, Reader fetch secret marking,
and tombstone accounting. No repository code was modified, no commit was made, and no live
desktop, live bus or live session was touched. The only repository file written by this review
is this report. Temporary snapshots, probes and build artifacts lived under `/tmp` and were
removed after the review; the decisive outputs are copied below.

## Verdict

**FAIL** — five must-fix findings remain. Three are high-severity privacy defects in the new
X-5/X-6 secret marking: X-6 is bypassed by direct Focus fetch replies, X-5 is bypassed before
`Appeared(info)` delivers the real identity, and X-6's `Dialog|AlertDialog + MODAL` detector
does not match the actual GNOME Shell polkit/unlock prompt shapes. One medium defect remains in
the new tombstone heap (unbounded on revive-only cycles), and the MF-R2-4 acceptance/gating
residual is still open.

The fact-runtime quarantine fix (MF-R2-1), partial-line copy protection (MF-R2-2), CH5 message
(MF-R2-3), and the main functional X-5 path are verified fixed on the commit.

---

## Prior must-fix verification

| Item | Status | Evidence |
|---|---|---|
| MF-R2-1 quarantine identity / fail-closed | **Closed** | Clean commit: `gorca-fact-api` 53 lib + 4 `fuse_runtime` + 26 `runtime` pass (threads=1, 0.36 s), including `wide_quarantine_updates_every_source_sharing_peer_and_scope`, `process_fact_fails_closed_for_a_quarantined_identity`, `wide_quarantine_event_order_is_deterministic_across_insertion_orders`, `mass_expired_tombstones_keep_live_counts_at_the_t2_ceiling`. No latent probe failure reproduced. |
| MF-R2-2 partial-line copy leak | **Closed** (low residual below) | Clean commit: 19/19 `browse::copy::tests` pass (0.23 s), including `partial_line_selection_of_a_prompt_answer_is_dropped`, PEM, inline, cross-line prompt, 70/512-deep secrets and X-5 deep-selection tests. |
| MF-R2-3 CH5 expectation | **Closed** | Exact HEAD S-10 overlay: `S10|CH5|PASS|core_first_speech trials=40 10k_p50_us=120 10k_p99_us=164 4mib_p50_us=57700 4mib_p99_us=60283 over_4mib=TooLarge->clipboard_read_failed no_history_viewer_last_spoken logs=0`; test expects `"clipboard read failed"`. |
| MF-R2-4 X-5 gate / acceptance | **Partially closed; residual R3-5** | Exact HEAD X-5 behavioral S-10 gate passes (`S10|CH4_X5|PASS`); schema 6 / migration / safe-mode / deep tests pass. But S-10 overlay tests remain outside the normal cargo gate, HEAD has no X-6 S-10 gate, the HEAD X-5 test still has an early SKIP guard, and no official full S-10/browser/private-Shell attempt on `962d411a` exists. |
| SF-R2-1 tombstone performance / accounting | **Partially closed; defect R3-4** | Incremental live counter and O(1)/O(log n) trim work, and fact-api tests pass. Revive-only churn still grows the tombstone heap without bound. |
| New X-5/X-6 code review | **Defects R3-1..R3-3** | Confirmed by probes and recorded Shell prompt data; details below. |

---

## Must-fix (ranked)

### R3-1 — [High, privacy leak] X-6 modal-dialog marking is bypassed by direct Focus fetch replies

Files: `crates/gorca-core/src/runtime.rs:1097-1189` (`do_fetch`; only X-5 is marked at
`:1163-1181`), `crates/gorca-core/src/present/flow.rs:676-680` (`mark_secret_utt`),
`crates/gorca-core/src/present/node.rs:95-103` (`fused_entry` consults only snapshot entry, web
entry, or provisional entry), `crates/gorca-core/src/present/flow.rs:853` and
`crates/gorca-core/src/present/log.rs:292` (secret decision is `snap.is_sensitive()`);
`crates/gorca-core/src/app_actor/fuse.rs:770-828` (`enforce_x6` only runs in app fusion) and
`crates/gorca-core/src/app_actor.rs:704-797` (pump routes ingress before `fuse.step`).

Failure scenario: a modal dialog (role `Dialog`, state `MODAL`) contains a password node, so X-6
marks the dialog subtree in the app fusion writer. Focus then lands on a descendant that is not
yet in the mirror cache; the Reader issues a direct Focus fetch (`BackendOp::Fetch`), and
`do_fetch` returns the connector's node reply to the Reader before any app fusion. The reply
contains the secret descendant's name/text, but `do_fetch` only applies the X-5 latch, and the
Reader's secret question checks the reply snapshot/provisional entry, never the app mirror's
X-6-marked ancestor. The presentation sink records `secret=false`; `mark_secret_utt` uses the
same false predicate, so history/viewer/repeat are not marked; in production `PresentLog` writes
the name/value in plaintext because `present/log.rs:292` also checks only `n.is_sensitive()`.
The same ordering risk exists within one app pump: `AppActor::pump` applies a snapshot push
unmarked to the mirror, drains/routes `FocusChanged`, and only calls `fuse.step` at the end, so a
same-pump focus can observe the pre-X-6 snapshot.

Measured probe (temporary test in `/tmp/gorca-b8-r3-snap` copy of `browse/tests.rs`, not in the
commit; clean commit code plus the reviewer probe):

```
$ cargo test -p gorca-core --lib --offline \
    browse::tests::probe_r3_x6_modal_focus_fetch_reply_must_be_marked_secret -- --nocapture
PROBE_R3_X6_FETCH|fetches=1|present=[("x6-fetch-canary-91ab2f, label", false)]|speech=["x6-fetch-canary-91ab2f label"]
thread '...' panicked at crates/gorca-core/src/browse/tests.rs:8335:5:
X-6 leak: focus fetch reply inside the modal dialog was presented unmarked: [("x6-fetch-canary-91ab2f, label", false)]
test result: FAILED. 0 passed; 1 failed
```

(The probe's node 4 reply carries `parent = 1`, where node 1 is the modal dialog already marked
SECRET in the mirror; node 4 is absent from the cache before focus.) Speech itself speaking the
exposed text is the documented PR-0 behaviour; the defect is that the secret mark for the
presentation log/history/viewer/copy is false.

Fix: apply X-6 secrecy to the direct fetch reply before `reply()`/presentation. For example, in
`do_fetch` resolve X-6 from the cached mirror (the node and its ancestors) or have the app actor
fuse/mark the modal subtree before the Reader presents the reply; do not let the presentation
path rely only on the reply snapshot's own flags. Also move X-6 marking before focus routing in
the app pump (apply snapshot pushes and run the modal-subtree mark before routing drained
events), or move the focus event's X-6 mark into the same pre-route path. Add a regression test
for a focus-miss inside a modal dialog with a canary and assert the presentation sink/log and
history mark it secret.

### R3-2 — [High, privacy leak] X-5 fetch replies leak before `Appeared(info)`; live denylist reload is also not wired

Files: `crates/gorca-core/src/runtime.rs:190-201` (`AppHandle.info` is an immutable
`gorca_model::AppInfo`), `:840-856` (`spawn_app_actor` stores the initial info and computes the
latch from it), `:1167-1174` (`do_fetch` matches the frozen `handle.info`);
`crates/gorca-connector-atspi/src/events/router.rs:605-620` (initial announcement is
`app_name = sender bus name`, `toolkit = "unknown"`, `exe = None`, with the comment that it is
replaced by `Appeared`); `crates/gorca-connector-atspi/src/fetch/mod.rs:261-272, 439-471`
(identity lookup is asynchronous and requests are served meanwhile; `Appeared(info)` is sent
later); `crates/gorca-core/src/app_actor.rs:355-403, 953-956` (`publish_sensitive` only updates
the local flag/latch; `sensitive_now` never re-reads settings; `Appeared` does not update the
shared `AppHandle.info`).

Failure scenario: the AT-SPI connector initially announces a bus-name placeholder (`:1.42`,
toolkit `unknown`, no exe) and serves the first focus fetch before its asynchronous
application-identity query completes. For a default-denylist app such as `pinentry-*` or
`gcr-prompter`, the placeholder does not match the denylist, the shared latch is false, and the
Reader receives the raw Focus fetch reply; as in R3-1, the presentation sink/log and history see
`secret=false` and can contain the prompt/vault canary. The same problem means a live denylist
addition while an app is already running cannot mark that app's fetch replies or snapshots:
`AppHandle.info` is never updated after `Appeared`, and the app actor's `sensitive_now` checks
only its local flag and latch. This contradicts the rust-engineer report's claim that runtime
denylist changes are observed by the fetch dispatcher and new snapshots through the shared latch.
`publish_sensitive(false)` on `Appeared` can also clear a latch that the dispatcher set earlier
on the placeholder.

Measured probe (temporary test in the same `/tmp` snapshot; initial info `:1.42`/`unknown`/no
exe, focus before `Appeared(real)`):

```
$ cargo test -p gorca-core --lib --offline \
    browse::tests::probe_r3_x5_pre_appeared_fetch_reply_must_be_marked_secret -- --nocapture
PROBE_R3_X5_PREAPPEARED|present=[("x5-preauth-canary-62df7a, label", false)]|speech=["x5-preauth-canary-62df7a label"]
thread '...' panicked at crates/gorca-core/src/browse/tests.rs:8551:5:
X-5 leak: fetch reply before Appeared(info) presented unmarked: [("x5-preauth-canary-62df7a, label", false)]
test result: FAILED. 0 passed; 1 failed
```

Fix: make the announced identity available to the fetch dispatcher and app actor through a shared
mutable cell (`ArcSwap<AppInfo>` / lock-free update in `AppHandle`, updated on `Appeared`), or
have the dispatcher query the app actor's announced identity. Re-evaluate the current settings
denylist before marking each fetch reply and each app snapshot, and make the latch monotonic
(once true, never clear it while the app is alive). For the pre-`Appeared` window, decide and
implement a fail-closed policy for a pending/placeholder identity (for example, hold or mark the
first focus reply secret until the identity is resolved, or update the shared identity before
focus routing). Add regression tests for pre-`Appeared` fetch replies and for adding a pattern to
settings after `Appeared` while the app remains running.

### R3-3 — [High, coverage] X-6 does not match real GNOME Shell polkit/unlock prompts

Files: `crates/gorca-core/src/app_actor/fuse.rs:703-708` (`is_dialog` requires `SemRole::Dialog |
SemRole::AlertDialog` and `SemFlags::MODAL`), `crates/gorca-core/src/doc_actor/fuse.rs:612-624`
(same `x6_role` rule), `crates/gorca-config/src/sensitive.rs:15-22` (default X-5 list does not
include `gnome-shell`).

Failure scenario: the key X-6 target is GNOME Shell's authentication/unlock prompts. In the
recorded private-session GNOME Shell 48 probe data, the Shell polkit dialog node (path `2414`)
has role `dialog` and states `enabled, focusable, sensitive, showing, visible` — **no `modal`**.
The lock-screen prompt node (path `2543`) has role `window` and states `enabled, focusable,
sensitive, showing, visible` — neither `dialog` nor `modal`; its password node is `password-text`
(path `2683`). The probe's state list includes `modal` (`tests/shell/probe_shell.py:48-54`), so
its absence is meaningful. Consequently X-6's modal root detection never fires for these real
Shell UI shapes; only the password node itself is censored by the X-1 password rule, while the
prompt title, user name, error/announcement text, labels and buttons remain non-secret. Because
GNOME Shell is not in the X-5 denylist (and marking the whole Shell app sensitive would hide all
Shell UI), the intended X-6 subtree protection is absent for the primary target.

Evidence paths: `docs/reports/m4b-shell-probe.md:28-29` (scenarios 12-14), and
`docs/reports/m4b-shell-probe-logs/run6/D3_polkit_dialog.json.gz` (`peaks.polkit_dialog_open`),
`docs/reports/m4b-shell-probe-logs/run6/L1_lock_screen.json.gz` (`peaks.lock_shield` /
`peaks.lock_prompt`). Caveat from that probe report: the polkit dialog was synthetic (PAM prompt
injected; no real pkexec) and the lock screen was built by hand from the real ScreenShield
classes (no real gdm lock); no real-credential flow was run. The roles/states are nevertheless
the real Shell widget shapes and must be verified and covered by a private-Shell test.

Fix: replace the role/`MODAL`-only root predicate with a shell-aware modal-prompt recognition
that covers the observed shapes (for example, a `Dialog`/`AlertDialog` containing a password
node while showing/focused, and the verified Shell unlock `window` shape, scoped to a verified
Shell/prompt owner), or obtain an explicit prompt-root signal from the Shell/AT-SPI layer.
Document the decision in the relevant ADR (X-6 contract), add a regression fixture using the
recorded D3/L1 roles/states (including an error/label canary), and run a private-Shell check.
Do not simply mark every password-containing window as a modal dialog across all applications.

### R3-4 — [Medium, memory/DoS] Tombstone heap grows without bound on revive-only expire/revive cycles

Files: `crates/gorca-fact-api/src/runtime.rs:406-424` (`ScopeRegs::expire` pushes one
`TombEntry` every time), `:429-438` (`store` early-returns for an existing/revived key without
trimming), `:459-460` (`trim_tombstones` is called only on a brand-new key insert),
`:480-505` (`trim_tombstones` budget/compaction).

Failure scenario: a dynamic scope repeatedly expires and revives the same register
(`expire` then `store` with a greater sequence). Each `expire` pushes a `TombEntry`; `store`
revives the existing map entry and returns at `:438` without calling `trim_tombstones`. The map
stays at one entry and the heap retains every stale tombstone indefinitely (each stale entry is
only discarded when `next_valid_tombstone` pops it during a trim or purge). An application/plugin
emitting TTL churn for one key grows the heap linearly without bound, and later trim operations
pay for the accumulated stale entries.

Measured probe (temporary test in `/tmp/gorca-b8-r3-snap` copy of `gorca-fact-api/src/runtime.rs`):

```
$ cargo test -p gorca-fact-api --lib --offline \
    runtime::tests::probe_r3_revive_only_tombstone_heap_stays_bounded -- --nocapture
PROBE_R3_TOMBSTONES|cycles=5000|map_len=1|live=1|heap_len=4999
thread '...' panicked at crates/gorca-fact-api/src/runtime.rs:2475:9:
tombstone heap grows without bound on revive-only cycles: heap_len=4999 map_len=1
test result: FAILED. 0 passed; 1 failed
```

Fix: enforce the heap budget after revive/update as well as after new-key insert (call
`trim_tombstones` on the revived branch, or explicitly reject/remove the old tombstone for the
key on revive), and consider trimming after `expire` so a churn-only workload cannot accumulate
unchecked. Add a regression test that runs thousands of expire/revive cycles on one key and
asserts the heap stays within a fixed bound while the live count remains correct.

### R3-5 — [Medium, acceptance; MF-R2-4 residual] S-10 gates remain overlay-only; HEAD lacks an X-6 gate and an official rerun on `962d411a`

Files: `tests/chooser/run_s10.sh:107-114` (copies working-tree overlay files into a clean
snapshot and appends `s10_find_ch4.rs` + `s10_m15_gates.rs` to `browse/tests.rs`),
`tests/chooser/s10_inside.sh:47` (overlay runs only inside the manual S-10 runner),
`tests/chooser/s10_m15_gates.rs:349-356` (HEAD X-5 test still has an early `SKIP` branch if
`security.sensitive_apps` is absent; `:560` has the 50 ms startup sleep), and the working-tree
diff to `run_s10.sh`/`s10_inside.sh`/`s10_m15_gates.rs` (uncommitted):
`tests/chooser/s10_m15_gates.rs:693-1195` adds an X-6 S-10 test, and the runner gains a
`skip_metric_rows` failure check.

Failure scenario / evidence: the commit's X-5 behavioral gate is real and passes when appended
exactly from HEAD (our exact-HEAD overlay run: 11 passed, 0 failed; `S10|CH4_X5|PASS`), and the
functional MF-R2-4 checks we could run pass. But normal `cargo test` never compiles the S-10
overlay files; `run_s10.sh` copies overlay files from the working tree rather than from the
commit, so an official run can silently include uncommitted test edits (as the working tree now
does); HEAD contains no X-6 S-10 gate; and no preserved official S-10/browser/private-Shell
attempt on `962d411a` exists (`docs/reports/2026-12-21-test-engineer-m15-s10-r2-results/` has
only the earlier `9247eec6`/working-tree logs). The reviewer ran the core S-10 overlay gates, not
the full release/private-browser/private-Shell runner.

Fix: commit the S-10/X-5/X-6 tests into a normal test target or CI gate (or have the runner
extract overlay tests from the commit snapshot, not the working tree); make the X-5 test
mandatory without a silent SKIP path and add the X-6 focus-fetch/Shell-shape gates; commit the
working-tree no-SKIP runner checks; run the full official `run_s10.sh` on the final commit and
preserve the real statuses.

---

## Low / follow-up

### L-R3-1 — [Low, bounded-work] `line_classification_text` builds an oversized string before the cap check

File: `crates/gorca-core/src/browse/copy.rs:459-470`. The `out.len() > MAX_CLIP_BYTES` check runs
only after appending every character of a node, so one node larger than the clipboard cap is
copied into `out` before the function returns `None`. The fail-closed classification is correct,
but checking the length inside the character loop (or before extending) avoids unnecessary work
on a pathological huge line.

### Test/environment notes (not commit regressions)

- Clean-commit core lib run under 8 parallel test threads: 1517 passed, 2 failed on timing-policy
  tests (`doc_actor::fuse::tests::a_big_first_block_fuses_in_bounded_time` reported 624.27 ms;
  `doc_actor::fuse::tests::storm::a_streaming_leaf_costs_a_bounded_number_of_fusions` reported
  nested 2.180 ms/rename). Re-running `doc_actor::fuse::tests::` alone: 24/24 passed in 0.74 s.
  The exact-HEAD plus HEAD S-10 overlay run: 1530 passed, 0 failed, 10 ignored in 71.65 s.
- Fact-api under parallel load earlier failed `slice_budget_bounds_work_and_round_stops_on_interactive_lane`
  once (`left: 1 right: 3`); isolated 5/5 and threads=1 26/26 pass. The clean-commit measured run
  with threads=1 above is green.
- `gorca-daemon --lib`: 197 passed, 1 failed (`topology::tests::a_missing_rtkit_does_not_stop_the_arm`,
  expected `none`, got `fifo:15`); the test file was last changed before this commit (`3c414c4d`),
  and this host has `RLIMIT_RTPRIO=95`, so FIFO placement succeeds without rtkit. The safe-mode
  global-file test passed (`config_task::tests::safe_mode_loads_the_global_file_ignores_profiles_and_saves_global_settings`,
  1 passed, 198 filtered).
- `cargo fmt --all -- --check` on a clean `962d411a` archive: exit 0. Scoped clippy on
  `gorca-config`, `gorca-model`, `gorca-fact-api`, `gorca-core` with `--all-targets -D warnings`:
  clean (25.83 s). `xtask` dependency/environment/entry/strings/host-feature/secret rules pass;
  `xtask legacy` reports only the 10 rule-12 cut-over violations caused by absent
  `bench/results/cutover` / `xtask/fixtures/cutover` artifacts in this checkout (pre-existing,
  not introduced by this commit).
- No new production `unwrap`/`expect`/`block_on`/`std::fs` call was found in the reviewed
  production diff outside test modules. Plugin row masking and schema-6 migration tests pass;
  safe mode loads the global file and ignores profiles (config code and daemon test).

---

## Verification performed (commands and measurements)

All builds used `. ./env.sh`, a dedicated `/tmp/gorca-review-b8-r3-target` with
`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=8`; tests used
`RUST_TEST_THREADS=8` except where a single-thread/mass-expiry run is noted. Clean snapshots:
`/tmp/gorca-b8-r3-clean` = `git archive 962d411a`; `/tmp/gorca-b8-r3-head` = commit + exact HEAD
`tests/chooser/s10_find_ch4.rs` and `tests/chooser/s10_m15_gates.rs` appended to
`browse/tests.rs`; `/tmp/gorca-b8-r3-snap` = commit + working-tree overlay + reviewer probes
(only for the three failing probes; probe results are not from unmodified commit).

- `cargo fmt --all -- --check` on `/tmp/gorca-b8-r3-clean`: exit 0.
- `cargo clippy -p gorca-config -p gorca-model -p gorca-fact-api -p gorca-core --all-targets --offline -- -D warnings`
  on clean commit: exit 0, 25.83 s.
- `cargo test -p gorca-config --offline`: 181 lib + 11 `control_plans` + 10 `migration` passed.
- `cargo test -p gorca-fact-api --offline --lib --test runtime --test fuse_runtime -- --test-threads=1`
  on clean commit: 53 lib + 4 `fuse_runtime` + 26 `runtime` passed (0.36 s).
- `cargo test -p gorca-core --lib --offline browse::copy::tests::`: 19 passed, 0 failed.
- `cargo test -p gorca-core --lib --offline -- --test-threads=8` on clean commit: 1517 passed,
  2 timing-policy failures under parallel load, 10 ignored; `doc_actor::fuse::tests::` isolated:
  24 passed, 0 failed (0.74 s).
- `cargo test -p gorca-core --lib --offline -- --test-threads=8` on exact HEAD + HEAD S-10
  overlay: 1530 passed, 0 failed, 10 ignored (71.65 s).
- Exact HEAD S-10 in-crate gates: 11 passed, 0 failed (2.82 s); CH4_X5 PASS, CH5 PASS (numbers
  above); CH5 over-4mib path reports `TooLarge->clipboard_read_failed`.
- `cargo test -p gorca-daemon --lib --offline -- --test-threads=8`: 197 passed, 1 failed
  (`topology::tests::a_missing_rtkit_does_not_stop_the_arm`, host privilege-dependent); targeted
  safe-mode test passed 1/1.
- Probe commands (failing assertions intentionally preserved as evidence):
  - `cargo test -p gorca-core --lib --offline browse::tests::probe_r3_x6_modal_focus_fetch_reply_must_be_marked_secret -- --nocapture`
    → 0 passed, 1 failed; `("x6-fetch-canary-91ab2f, label", false)`.
  - `cargo test -p gorca-core --lib --offline browse::tests::probe_r3_x5_pre_appeared_fetch_reply_must_be_marked_secret -- --nocapture`
    → 0 passed, 1 failed; `("x5-preauth-canary-62df7a, label", false)`.
  - `cargo test -p gorca-fact-api --lib --offline runtime::tests::probe_r3_revive_only_tombstone_heap_stays_bounded -- --nocapture`
    → 0 passed, 1 failed; `cycles=5000|map_len=1|live=1|heap_len=4999`.
- `cargo run -p xtask -- deps` / `strings` / `legacy`: dependency, environment, entry, strings
  (1135 literals, 242 allowed), host-feature and secret rules pass; legacy reports the 10
  pre-existing missing cutover-report violations only.
- Shell prompt evidence was read from the existing M4b artifacts only
  (`docs/reports/m4b-shell-probe-logs/run6/D3_polkit_dialog.json.gz`,
  `L1_lock_screen.json.gz`, `docs/reports/m4b-shell-probe.md`); no live Shell or live session
  was touched by this review.

## Open risks / not verified

- No full official S-10 release/browser/private-Shell runner was executed by this review; R3-5
  therefore leaves the official e2e acceptance status on `962d411a` unproven. The test-engineer's
  earlier results remain on `9247eec6`/working tree and must not be attributed to this commit.
- The GNOME Shell polkit dialog in the recorded evidence is synthetic and the lock screen was
  constructed by hand; the roles/states are real Shell widget shapes, but a private-Shell rerun
  with the final X-6 detection fix is still needed.
- The clean-commit full core run had two host-load timing-policy failures and the daemon run had
  one host-privilege topology failure; none is in code changed by this commit, but the full
  workspace gate has not been proven green on a quiet host.
- The M23 fact runtime is still not production-wired; R3-4 must be fixed before wiring TTL churn
  into long-lived plugin/app workloads.
