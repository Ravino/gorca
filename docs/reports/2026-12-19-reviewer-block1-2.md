# Reviewer: Block 1+2 uncommitted changes (2026-12-19)

Date: 2026-12-19
Base: `main` `8259c9d4` + working tree (uncommitted)
Scope: terminal Alt+Tab fix, C1hs diagnostics/coalescing, B-1 harness L4/fidelity,
gate cleanup/cutover fixtures, docs/decisions, tests.
No code was modified; no commit was made; no live session, bus, grab or speech server was touched.

**Verdict: PASS WITH FIXES** — 3 must-fix, 6 should-fix, 4 nits.
The direction is sound and the new tests pass (below), but the deferred-key path breaks
three policies the fix itself claims, the `Reconfirm::Pending` path is another protection
wedge, and rule 12 currently passes on untracked working-tree fixtures.

---

## Must-fix

### MF-1 — Rule 12 accepts untracked baseline reports; the fixtures are not in git
`xtask/src/cutover.rs:1334-1338` makes `tracked` return `true` for every path under
`xtask/fixtures/cutover/` without asking git. The fixtures are currently untracked
(`git status --short xtask/fixtures` → `?? xtask/fixtures/`), and
`cargo run -p xtask -- cutover --check` / `legacy` pass only because of that bypass.

**Failure scenario.** A developer drops a hand-edited or stale `focus.md` into
`xtask/fixtures/cutover/` and runs the gate locally: rule 12 passes although the report is
not committed and may never reach a clean checkout/CI. Conversely, if the fixtures are not
added in the commit, CI fails rule 12 for all ten surfaces while the author's tree says ok.
The test at `xtask/src/cutover.rs:1513-1536` passes `|_| true` for both `tracked` and
`ancestor`, so it cannot catch either case; `judge_reports`'s unit test at
`xtask/src/cutover.rs:1850-1853` only exercises an explicit false closure.

**Evidence.** The ten fixtures are honest: each is byte-identical to the historical
`bench/results/cutover/<surface>-*.md` blob in HEAD (verified for browse, change, docflags,
explain, focus, notification, quicknav, review, whereami, window), and all seven distinct
`rev:` values are ancestors of HEAD. The defect is the bypass and untracked status, not the
evidence content.

**Fix.** Use `git ls-files --error-unmatch` for both directories (the baseline is a
"checked-in" collection, `xtask/src/cutover.rs:1285-1288,1298-1303`), add
`xtask/fixtures/cutover/*.md` in the commit, and add a test that an untracked baseline file
is rejected and that `check_reports` rejects a non-ancestor `rev` (no `yes` closures).

### MF-2 — Deferred raw keys bypass the echo, secret and fail-closed rules
`crates/gorca-core/src/terminal.rs:952-957` returns immediately for a deferred key, before
`term_hold_secret` (`:958, 1015-1065`) and before `is_typed`/`silent_typed` (`:919, 964, 984`).
The retry is a `TermInput::Tick` (`:902-913`), so the core never sees the original key again;
`HostTermSession::step` processes the queued key inside the extension and returns only the
extension's actions (`crates/gorca-ext-host/src/term.rs:143-173`).

**Failure scenarios (all reachable when the slot is briefly busy):**
1. `echo.typed_characters = false`: type `x` while busy. On retry `is_typed` is false, so the
   extension's `Say { unit: Char, urgency: Key }` is spoken (`:984`) despite the setting.
2. Password prompt ending: Enter, Ctrl+C or Ctrl+D typed while busy. On retry `term_hold_secret`
   gets `key = None`, so `secret_hold = false` (`:1060-1064`) never runs; after the prompt the
   core keeps marking speech sensitive until another key or untrack (also Enter/Ctrl+C/D no longer
   clear a core `secret_hold` set by the screen check or the stand-in).
3. Non-typed key: F1, Ctrl+Shift+J, Alt combos (`extensions/ext-vte/src/session.rs:804-806`,
   `TermKey::Other` emits no `ClaimKey`). `:956` returns `true` ("claimed") for every `Raw` key;
   on retry the extension produces nothing, so the key is silently swallowed and the generic
   handler/echo never sees it (`echo.command_keys` is bypassed).
4. Busy then `Outcome::Unavailable` (fault/disabled while waiting): `HostTermSession` drops the
   batch (`crates/gorca-ext-host/src/term.rs:202-208`), returns `Done`; the original key was
   already claimed and the retry has `key = None`, so the core's fail-closed fallback
   (`terminal.rs:1034-1055`) never emits the typed character. Contrast the direct path, where
   `down = !alive` still echoes it marked sensitive.

**Fix.** Remember the pending `RawKey` (and its key epoch/intent) in `Tracked` when a call is
deferred; when the retry finally resolves (`Done` or `Unavailable`), run the same post-policy
path with that key: `term_hold_secret(Some(&key))`, `is_typed`/`silent_typed`, and if the policy
did not claim it (or is dead), fall back to the generic key path/fail-closed echo instead of
earlier returning `true`. Add tests for deferred echo-off, deferred secret-hold End/Enter,
`TermKey::Other`, and busy→Unavailable.

### MF-3 — `Reconfirm::Pending` is never closed and wedges protection after a withdrawal
`reconfirm_focus` sets `Pending` when a repeated focus arrives before the first presentation
finishes (`crates/gorca-core/src/present/flow.rs:390-400`). After presentation,
`speak_focus` publishes protection when the snapshot shows `FOCUSED` (`:753-756`), then tests
`self.protection_unearned(...)` before asking (`:768-772`). Since protection is now earned,
`ask_state` is skipped and `Pending` stays for the rest of the focus. Only a later
`reconfirm_failed` reply for this node can clear it (`:432-447`), and none is in flight.

**Failure scenario.** Focus a terminal; while its `Focus` fetch is in flight, a repeated
`FocusChanged` arrives within the 150 ms duplicate window (`reader.rs:52`, `flow.rs:317-323`) →
`Pending`. The fetch fails `Busy` and falls back to a cached snapshot showing `FOCUSED`
(`flow.rs:864-866`), which publishes protection and schedules RV-1; `Pending` stays. RV-1
returns without `FOCUSED` and `on_revalidated` demotes (`:1128-1131`). Now the terminal app is
unprotected: `term_protection_watch`'s `may_ask` rejects `Pending`
(`crates/gorca-core/src/terminal.rs:844`), `reconfirm_focus` returns early because
`reconfirm.node() == Some(node)` (`flow.rs:392`), and `reconfirm_on_key` rejects `Pending`
(`flow.rs:416`). Text events are dropped until the next focus change; the same "watch can
never ask again" class the block is fixing.

**Fix.** In `speak_focus`, when the presentation closes a `Pending(node)` for this node, either
ask the state if protection is still unearned, or reset to `Idle` once protection is earned
(the presentation answered the reason for `Pending`). Add a regression test where a repeated
focus sets `Pending`, a cached/fallback presentation publishes `FOCUSED`, and an RV-1 without
`FOCUSED` is followed by the watch asking again.

---

## Should-fix

### SF-1 — L4 producer matches English only; a Russian locale makes the gate fail
`crates/gorca-testkit/src/b1/walk.rs:1033-1042` searches the speech log for the literal
`"not responding"`. The daemon speaks the localized catalog entry
`gorca_i18n::t(MsgId::AppNotResponding)` (`crates/gorca-core/src/present/flow.rs:503-510`):
English `application not responding`, Russian `приложение не отвечает`
(`crates/gorca-i18n/catalog/ru/system.msg:45`). `run-isolated.sh` deliberately passes `LANG`
and `LC_ALL` (`tests/harness/run-isolated.sh:67`), and `b1-walk` passes its environment to the
daemon (`crates/gorca-testkit/src/bin/b1_walk.rs:209-225`); the daemon derives
`speech.language` from those variables when the fresh isolated config has none.

**Failure scenario.** On a host whose `LANG` is `ru_RU.UTF-8` (the owner's UI config is `ru`;
the current shell is `en_US.UTF-8`), the announcement is Russian, `l4_announce_ms` is always
`None`, and `B1-L4.announce` fails as "no value produced by any valid run" even though the
reader behaved correctly. The simulated path (`sim.rs:766-770`) and the unit tests
(`walk.rs:1464-1488`) hardcode English and cannot catch this.

**Fix.** Match the localized message (e.g. use `gorca_i18n::t(MsgId::AppNotResponding)` for the
run's language, or match all catalog translations / a stable marker emitted by the mock), and
add a Russian-locale unit test.

### SF-2 — L4 missing value in one repeat is silently dropped; walk hold ends before the 500 ms gate
`crates/gorca-bench-b1/src/runner.rs:146-164` builds `vals` with `filter_map`, takes the median
of whatever remains, and only adds a note when `vals.len() < runs.len()`. For a failure metric
like `B1-L4.announce`, absence means "the reader never announced", not "not measured": if one
of three repeats has no announcement, the median of the other two passes and remains rankable.
`a_missing_bold_gate_fails_instead_of_passing_silently` (`runner.rs:317-326`) covers only zero
values.

Compounding this, the walk holds focus on the hung app for only 440 ms after `hung-start`
(3 probes at 0/140/140 ms + 160 ms settle, `walk.rs:393-402, 741-751`), while the gate is 500 ms
(`limits.rs:231-236`). An announcement at 440–500 ms is suppressed when the walk moves focus,
turning a passing gate value into a missing sample (which SF-2's median rule may then hide).

**Fix.** For `B1-L4.announce`, treat an absent value in a hung walk as a failing sample (or
mark the run invalid), and extend `HUNG_PROBE_SETTLE_MS` so the walk holds focus through at
least the gate budget; add a runner test with two values plus one missing for L4.

### SF-3 — Strict fidelity gate effectively relaxed from ±20 % to ±30 % without a decisions row
`tests/harness/b1/fakeapp/tests/fidelity.rs:108,172` sets `tol50 = max(0.5*0.20, 0.15) = 0.15`
(allowed 0.35–0.65 ms for the 0.5 ms probe). The previous strict check was
`abs(d50 - 0.5) <= 0.10`; decisions `docs/decisions.md:86,91` record strict ±20 % (quiet host)
and were not amended in this block. The report acknowledges the 0.15 ms floor
(`docs/reports/2026-12-19-test-engineer-b1-acceptance-fixes.md:71-75`), but a model 30 % slow
or fast now passes the authoritative `B1_STRICT=1` gate; quiet-host strict was not measured in
this pass (report `:162-163`). Our default run passed in 11.41 s, so no number here shows the
new floor is needed.

**Fix.** Either keep the strict tolerance at ±20 % (0.10 ms) and rely on the three-round median
to reject noise, or record an owner/decisions row changing H-10(a)/H-12 to the new floor and
label the result accordingly; add a deliberate-scale test under `B1_STRICT=1`.

### SF-4 — Deferred focus followed by `Unavailable` loses the core fallback baseline read
`term_start` issues the core fallback screen read only if the session is already degraded or
not alive right after `Focus` (`crates/gorca-core/src/terminal.rs:452-461`). A busy slot defers
`Focus` (`alive()` stays true), and if the retry later gets `Outcome::Unavailable`
(`crates/gorca-ext-host/src/term.rs:202-208`), the session becomes `stale`/not alive but no
`FetchScreen` is ever emitted. `term_retrack_on_key`'s `cold` condition requires `read_failed`
(`terminal.rs:484-493`), and `degraded` is false for a real-policy session, so even the next
key does not retrack it. Typed keys still get the fail-closed echo because `down` is true, but
the terminal stays without a baseline or core secret-prompt screen check until focus changes.

**Fix.** When a deferred input resolves to `Done` with `fetch.is_none()` and
`!sess.alive()`/`degraded()`, issue the fallback `term_fetch`; alternatively treat `!alive` as
cold in `term_retrack_on_key`. Add a busy→Unavailable test.

### SF-5 — CHANGELOG contradictions and claims not supported by the repo
- `CHANGELOG.md:98-101` still lists as known issues the expired-deviation test and rule 12
  missing cutover reports, while the same entry's Added section (`:47-69`) and the tree fix both
  (`xtask legacy` and `xtask cutover --check` pass; `gorca-present` tests pass).
- `CHANGELOG.md:87-88` says "`install-dev.sh` and the development units warn and point at the
  installed binary". Neither repo file was changed: `tools/install-dev.sh:53-54` warns about
  `target/release/gorca` being unbuilt, and `contrib/systemd/gorca.service:16` /
  `gorca-identity.service:15` still point at `%h/.local/bin/gorca`. Only the live user units
  were edited externally (`docs/reports/2026-12-19-linux-platform-engineer-install-cleanup.md:24,48-61`).
- `CHANGELOG.md:51` calls `coalesced` "caret events"; `AppRoute.coalesced`
  (`crates/gorca-core/src/app_actor.rs:134-138, 624-627`) is all ingress records folded/
  superseded for the focused app (props, text, focus, selection, removed, etc.), matching the
  report (`docs/reports/2026-12-19-rust-engineer-clippy-c1hs.md:101-103`) rather than caret only.

**Fix.** Update Known issues, word the install entry as live-user-unit changes (or change the
repository install-dev/units if intended), and describe `coalesced` accurately.

### SF-6 — Phase 3 ledger contradicts ADR-0031/catalog and the concurrently added ADR-0013
`docs/plan/phase-3.md`:
- `:96` says 664 messages; the catalog now has 803 entries in each of `catalog/en/*.msg` and
  `catalog/ru/*.msg` (and the generated `MsgId` table has 803). The source of 664 is the
  2026-10-17 M12a report.
- `:99` says "app scopes 12d–12h" and `:103` "app scopes 12f–12h types only". ADR-0031's slice
  table (`docs/adr/0031-local-third-party-plugins.md:474-481`) is 12a/12b/12c done; 12d SDK;
  12e notices/cache; 12f system scopes/`world = "data"`; 12g app scopes; 12h deferred SS-5;
  both scope-kind types landed in 12b (`:475`).
- `:107,120-121` say ADR-0013 is not written and list it as missing, while
  `docs/adr/0013-supervision-and-diagnostics.md` exists (untracked, created 01:30) and
  `docs/decisions.md:500` records it as Proposed with `docs/reports/2026-12-19-architect-m11-plan.md`.
  These two files appeared during this review and are outside the six listed reports; either
  include them with matching ledger updates or leave them out of this change.

**Fix.** Update the ledger counts/slice names/ADR-0013 row to match the current tree (and
track/commit the M11 files if they are part of this block).

---

## Nits

- **N-1** `docs/reports/README.md:51-54` omits the two new reports
  `2026-12-19-linux-platform-engineer-terminal-alttab.md` and
  `2026-12-19-rust-engineer-gate-cleanup.md` (and will need the M11/reviewer files if kept).
- **N-2** `crates/gorca-testkit/src/b1/world.rs:1833-1856` tests distinct probe leaves but not
  that they are spread apart (different parents/depths), although the comment/report claim
  spread apart; a weak assertion for the prefetch-window property.
- **N-3** `HostTermSession::snapshot` (`crates/gorca-ext-host/src/term.rs:218-233`) caches `None`
  and clears `dirty` when `slot.call` fails during a busy period, so say-current-line/review
  during that window sees no screen until the next step; minor.
- **N-4** `README.md:11` says "closed alpha 0.1 in progress" while the phase-3 ledger has M11
  and M17 (packaging) not started; editorial overclaim.

---

## Tests: gaps and flaky patterns

- Missing regression tests for MF-2: deferred typed key with `echo.typed_characters = false`;
  deferred Enter/Ctrl+C/D ending `secret_hold`; deferred `TermKey::Other`; busy→Unavailable.
  The existing deferred test (`crates/gorca-core/src/terminal/tests.rs:546-574`) uses default
  echo and only checks the happy path.
- Missing test for MF-3 (`Pending` wedge); the added test covers only the `Asked` path
  (`terminal/tests.rs:1142-1184`).
- Missing cutover test for untracked baseline/ancestor; existing test supplies `yes` closures
  (`xtask/src/cutover.rs:1513-1536`).
- Missing L4 Russian-locale test and partial-missing-repeat test; existing tests hardcode
  English (`walk.rs:1464-1488`, `sim.rs:766-770`, `runner.rs:317-326`).
- Real `SpeechTap` wiring is exercised only by a manual b1-walk run; `b1_ic` and `real_sut`
  pass `speech: None` (`crates/gorca-daemon/tests/b1_ic.rs:289-301`,
  `tests/harness/b1/fakeapp/tests/real_sut.rs:27-38`), and the report states b1_ic was not
  rerun (`docs/reports/2026-12-19-test-engineer-b1-acceptance-fixes.md:142-144`).
- Fidelity: default `make check` ran 3 rounds and passed in 11.41 s; strict quiet-host mode was
  not run here or in the report; the report's 0.15 ms relaxation is unverified by a failing
  strict run.
- Disk: the gate-cleanup report documents the workspace test aborting on `No space left on
  device` and restoring `/tmp` targets (`gate-cleanup.md:3-9,75-101`); our verification used
  `/tmp/review-target` with 11 GB free on `/`, 13 GB free on `/tmp` at start, and left the
  preserved failure/history intact. No test result or report was overwritten.

---

## Verification run by the reviewer

Environment: `. ./env.sh`; `CARGO_TARGET_DIR=/tmp/review-target`; `--offline`;
`CARGO_BUILD_JOBS=8`; `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`;
host load 3–7; `/` 11 GB available at start/end; no live session touched.

| Command | Result |
|---|---|
| `cargo test --offline -p gorca-present -p gorca-ext-host -p gorca-testkit -p gorca-bench-b1 -p xtask -p gorca-mirror` | 531 passed, 0 failed, 11 ignored |
| `cargo test --offline -p gorca-core --lib` | 1195 passed, 0 failed, 6 ignored |
| `cargo test --offline -p gorca-bench --lib` | 66 passed, 0 failed |
| `cargo test --offline -p gorca-core --lib app_actor::tests` / `present::` | 46 passed / 130 passed |
| `cargo test --offline -p b1-fakeapp` | exit 0; fidelity 1 passed in 11.41 s; real_sut 2 passed in 10.52 s; cli 3 passed |
| `cargo run --offline -p xtask -- legacy` | ok: no legacy API; host feature rule ok |
| `cargo run --offline -p xtask -- cutover --check` | ok (using the untracked fixtures; see MF-1) |
| `cargo run --offline -p xtask -- strings` | ok (336 literals, 141 allowed) |
| `cargo run --offline -p xtask -- deps` | ok: 46 crates, 318 packages; all rules ok |
| `git status --short xtask/fixtures` | `?? xtask/fixtures/` |
| Fixture blob/history check | ten fixtures byte-identical to HEAD historical cutover reports; all `rev:` ancestors of HEAD |

Not run: full `cargo test --workspace` (report documents two concurrent-load flakes and disk
limits; targeted packages, core and bench pass clean), `cargo clippy --release` (static
inspection confirms `debug_check` and all five call sites are `#[cfg(debug_assertions)]`),
full real-VTE VV rerun (setup-only ownership lives in the terminal report), strict fidelity on
a quiet host, and the daemon `b1_ic` runtime suite (report did not rerun it either).

## Report-to-code cross-check

- Terminal report (`2026-12-19-linux-platform-engineer-terminal-alttab.md`): root cause and
  implementation match the diff and tests; its claim that deferred keys echo once and never
  unscreened is true only for the default echo/secret state (MF-2). Its risk list is honest
  about the unrerun VV scenario, workspace test disk failure, and `ext-vte` baseline race.
- C1hs report (`2026-12-19-rust-engineer-clippy-c1hs.md`): the `late`/`absent` classifier and
  coalesced counter match the diff; raw result JSON matches the stated 8/1200 loss pattern;
  only diagnostics changed, no gate relaxed. The CHANGELOG wording is narrower than the
  counter (SF-5).
- B-1 report (`2026-12-19-test-engineer-b1-acceptance-fixes.md`): L4 producer real run
  (264.7 ms quick, 400.1 ms sim) and default fidelity pass are supported; the 0.15 ms strict
  floor and quiet-host gap are stated honestly (SF-1..SF-3).
- Gate cleanup report (`2026-12-19-rust-engineer-gate-cleanup.md`): deviations empty,
  classifier tests synthetic and passing, fixtures verbatim/ancestor verified; the
  "source-tree files do not need git ls-files" rationale is the MF-1 hole.
- Install cleanup report (`2026-12-19-linux-platform-engineer-install-cleanup.md`): live unit
  edits external and documented; `install-dev.sh` left untouched, contradicting CHANGELOG:87.
- Chromium flat-review report (`2026-12-19-web-chromium-flat-review-fix.md`): only the
  Firefox test setup `FLS.end` step is in the diff; no product change, consistent with the
  report's "already fixed on main" claim; the 11/11 and 3/3 re-acceptance numbers were not
  rerun here.

---

## Summary for the orchestrator

Fix MF-1 (tracked baseline + commit fixtures), MF-2 (carry the deferred key through the
post-policy path/fallback), and MF-3 (close `Reconfirm::Pending` when the presentation earns
protection) before merge. SF-1/SF-2/SF-3 are harness-gate correctness issues that will bite
the next acceptance run; SF-4..SF-6 are edge correctness and documentation truth fixes.
