# Terminal silent after Alt+Tab / "blank" only: root cause and fix

Date: 2026-12-19
Agent: linux-platform-engineer
Scope: M6 follow-up "terminal silent after Alt+Tab until the first key" (phase2-acceptance triage
item 2, m6-impl follow-up, decisions 2026-10-16). No commit made.

## What the evidence said

- `docs/reports/phase2-acceptance.md:42-46, 155-175`: one repeat of VV heard "Terminal,
  Terminal, terminal" and "blank" instead of the screen on "Alt+Tab back: output before any
  key"; load-independent; rerun clean.
- `docs/reports/terminal-timer-rearm-verify.md`: later VV x40 had 1 failure "a new tab: its
  output before any key" (heard only "blank"); Alt+Tab step 40/40 clean.
- `docs/reports/m6-impl.md` risk: text events of a terminal whose focus presentation lacked
  FOCUSED are dropped by the app actor until a key publishes the protection.
- Kept traces from this session (not in the repo; `bench/` is unavailable):
  - `/tmp/lp-vv-keep/210835152073483-FAILED-vv-reader.stderr` and
    `/tmp/lp-vv/20261218T220439Z.txt`: VV run1, load 17.45, ALL focus/screen steps failed
    (heard []). The reader task's logs stop at 22:03:46.141 right after a terminal tick and never
    resume; no panic/restart/error log, while the daemon's zbus reconcile loop kept logging every
    5 s. This is a separate reader-task stall (not the "heard blank" failure) and is preserved
    labelled FAILED; root cause not established here.
  - `/tmp/lp-vv2/20261218T220815Z.txt` and `/tmp/gorca-h.UZTgU3/`: VV run2, all focus checks
    passed. Normal trace: new-tab focus 22:07:28.551, baseline Say (blank) 28.558, reconfirm
    state reply FOCUSED 28.558, edit "focusb" 37.525, screen fetch, Say "Output" 37.560.

## Root causes found in code

### 1. A busy extension slot silently dropped terminal inputs (`gorca-ext-host/src/term.rs`)

`HostTermSession::step` called `slot.call(HookKind::Terminal, false, ...)`. The call is a
non-blocking `try_lock`; when an extension command, `on_event` hook of the app actor, or a rebuild
held the slot, it returned `None` and the old code only set `stale = true`: **the input was
dropped**.

- A dropped `TermInput::Edit` is fatal for a quiet terminal: ext-vte is event-driven and sits in
  `Phase::Idle` with no deadline (`extensions/ext-vte/src/session.rs:339-351`). Nothing re-reads
  the screen or arms a timer, so the terminal stays silent until the next key or focus change —
  exactly "silent until the first key".
- A dropped `TermInput::Screen` reply leaves the instance in `Baselining`; the next call sends a
  synthetic `Focus` (because `stale`) and re-baselines. On the fresh baseline `on_screen` speaks
  only `say_line` (the cursor row, often "blank" through `ext-vte`'s `blank` reference) and makes
  the screen the new `base`, so output shown on it is swallowed — the "heard only blank" failure.
- A dropped `TermInput::Focus` at tracking made `term_start` issue a core fallback `FetchScreen`
  (`tracked.fetch.is_none()`), whose reply arrived in the same state and only said the cursor line.

### 2. The protection watch wedged after a FOCUSED reconfirm reply was later withdrawn
(`crates/gorca-core/src/present/flow.rs`, `crates/gorca-core/src/terminal.rs`)

`reconfirm_failed` left `Reconfirm::Asked(node)` after a `StateChange` reply that showed
`FOCUSED` (`flow.rs`, old lines 430-433). Protection was published by `on_state_reply`. If the
protection was then withdrawn — `on_revalidated` demotes when an RV-1 reply (issued at focus,
before the widget reported FOCUSED) arrives without FOCUSED while `f.protects(app)` —
`term_protection_watch` saw `reconfirm == Asked` and never asked again (`may_ask` only allows
`Idle | Failed`). The app actor then dropped every text event of the terminal as
`text_unprotected` until a new focus change or key. Even re-earning the protection did not rescue
text events already dropped, because ext-vte is event-driven and had no reason to read the screen
again.

### 3. Output lost while unprotected was not rescued

When protection was earned late (watch/revalidation), no `term_events_lost` was sent. Output that
had arrived while the app actor dropped its text events stayed unspoken until a key caused a
screen read.

## Fix (clean, no compatibility shims)

1. `TermSession::step` returns `TermStep::{Done, Deferred}` (`crates/gorca-core/src/ext.rs:221,
   239`). `Done` = the policy ran the input; `Deferred` = the slot was busy, the session kept the
   input and the Reader must wake it.
2. `HostTermSession` (`crates/gorca-ext-host/src/term.rs:84, 112-203`):
   - keeps a bounded in-order queue (`VecDeque<TermInput>`, cap 64) while the slot is busy;
     repeated `Tick` and `Edit::Replaced` coalesce; `Blur` clears earlier edits; past the cap the
     queue collapses to one `Edit::Replaced` screen re-read;
   - on `Outcome::Busy` keeps the batch and returns `TermStep::Deferred`, **without** setting
     `stale` (the instance still holds its state); on `Outcome::Unavailable` (fault/disabled) it
     sets `stale` as before and drops the batch;
   - delivers the kept inputs in order before the next input (including the retry `Tick`); a
     new or doubtful instance still configures and re-baselines first (unchanged fault contract).
3. Reader (`crates/gorca-core/src/terminal.rs:73, 902-950`):
   - `Tracked.retry: Option<(Ms, u32)>`; on `Deferred` it arms a 5 ms retry timer with a
     doubling backoff to 100 ms and logs "terminal policy busy: input deferred"; `term_timer`
     calls `term_step(Tick)` when the retry is due;
   - a deferred key returns "claimed" to the text layer so the generic key echo does not speak it
     early or a second time; a deferred screen reply/edit stays queued and is delivered on the
     retry;
   - `term_start` issues the core fallback screen read only when the policy did not ask **and**
     is degraded or not alive (`t.sess.degraded() || !t.sess.alive()`), so a busy but live policy
     gets its read from its own retry instead of a second baseline.
4. Protection (`crates/gorca-core/src/present/flow.rs:381, 436-448, 1120-1129, 1290-1300`,
   `crates/gorca-core/src/terminal.rs:695`):
   - a FOCUSED reply in `reconfirm_failed` returns `Reconfirm::Idle` (closing the read) instead
     of leaving `Asked` for the rest of the focus;
   - when `on_state_reply` or `on_revalidated` publishes protection and the app was not protected
     before (`!f.protects(app)`), `term_protection_earned` calls `term_events_lost` if the
     tracked terminal already has an answered baseline (`term_baseline_ready`). The policy then
     reads the screen again and diffs it against its baseline, speaking output that arrived while
     its text events were dropped.
   - `Reconfirm` docs updated (`crates/gorca-core/src/reader.rs:94-100`).

## Regression tests added

- `crates/gorca-core/src/terminal/tests.rs`:
  - `a_busy_terminal_policy_defers_the_focus_and_a_key_to_a_retry_timer` — a busy policy gets no
    core fallback baseline read; the focus and a typed key are delivered on the retry timer, the
    key is echoed once and never by the generic path;
  - `a_protection_withdrawn_after_a_focused_state_reply_is_earned_again_and_rescues_events` —
    FOCUSED reply -> stale revalidation demote -> watch re-asks (no `Asked` wedge) -> re-earns ->
    screen re-read for dropped events;
  - `output_missed_while_unprotected_is_spoken_when_the_watch_earns_protection` — output printed
    while unprotected is spoken from the rescue screen read **before any key**;
  - updated `an_unprotected_tracked_terminal_rereads_its_focus_state_until_it_earns_the_protection`
    to expect the single rescue screen read after the terminal earns protection.
- `crates/gorca-ext-host/tests/term.rs`:
  - `a_busy_slot_defers_an_input_and_delivers_it_before_the_retry_tick`;
  - `a_busy_slot_at_focus_defers_it_and_runs_it_on_the_retry`;
  - `a_blur_while_busy_clears_the_queue_and_wipes_when_it_can`.
  All run for the WASM and native backends.

The VV scenario (`crates/gorca-bench/src/e2e/m6.rs:2714-2790`, `vv_focus`) remains the real-VTE
scenario for "Alt+Tab back: output before any key"; it was not rerun here because the root disk
filled during the workspace gate and rebuilding the release binaries needs a full release build
(see below).

## Verification

Run from `<repo>` after `. ./env.sh`; no live session touched; no commit made.

- `cargo fmt --all --check` — OK.
- `cargo clippy --workspace --all-targets -- -D warnings` — OK (whole workspace).
- `cargo run -p xtask -- deps` / `strings` / `legacy` — OK (deps: 46 crates, 318 packages;
  strings: 336 literals, 141 allowed; legacy: no use of a legacy API).
- `cargo test -p gorca-core --lib` — 1195 passed, 0 failed, 6 ignored.
- `cargo test -p gorca-ext-host` — all pass, including the 7 tests of `tests/term.rs` on both
  backends.
- `cargo test -p gorca-daemon --test term_parity` — 5 passed.
- `cargo test --workspace` — NOT completed: linking failed with `No space left on device` /
  `clang: error: unable to execute command: Bus error` because `/` reached 100% (97G used, 236K
  free) during parallel test-binary links. `target/debug/incremental` (7.2G, regenerable) was
  removed, leaving ~3.3G free; the workspace run was not repeated to avoid refilling the shared
  disk. This was an environment/disk failure, not a compile or test assertion failure.

## Files changed

- `crates/gorca-core/src/ext.rs` — `TermStep`, `TermSession::step` return.
- `crates/gorca-core/src/lib.rs` — re-export `TermStep`.
- `crates/gorca-core/src/terminal.rs` — deferred retry timer, fallback read condition,
  `term_baseline_ready`.
- `crates/gorca-core/src/present/flow.rs` — `Reconfirm::Idle` on FOCUSED, rescue on late
  protection, `term_protection_earned`.
- `crates/gorca-core/src/reader.rs` — `Reconfirm` docs.
- `crates/gorca-core/src/terminal/tests.rs` — `Deferring`/`DeferTerm` test session and the tests
  above.
- `crates/gorca-ext-host/src/term.rs` — busy input queue, `TermStep` outcome, snapshot/alive
  semantics unchanged for faults.
- `crates/gorca-ext-host/tests/term.rs` — busy/focus/blur tests.
- `crates/gorca-daemon/src/terminal_policy.rs`, `crates/gorca-ext-host/examples/x1_term.rs` —
  `TermSession::step` return `TermStep::Done`.
- `.claude/agent-memory/linux-platform-engineer/terminal-silence-facts.md` (+ `MEMORY.md`).

## Risks / open questions

- `ext-vte` still swallows output that arrives during a baseline read (`dirty_baseline` sets
  `base = new` and speaks only the cursor line). Not changed here; the new-tab/"blank" flake is
  covered by the busy-slot fix and the rescue read, but a true baseline race remains possible.
- The `timeout_charged` bar of `term_protection_watch` is unchanged (review F-3 / RR-1): a focus
  read that times out still blocks the watch until the next key.
- The VV run1 reader-task stall (no reader logs for 25+ s, no panic) is preserved but
  unexplained; it is a separate reliability concern from the silent-after-Alt+Tab family.
- Full `cargo test --workspace` and a real-VTE VV rerun remain to be done when disk space allows.
