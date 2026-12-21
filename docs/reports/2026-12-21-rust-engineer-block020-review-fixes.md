# Block 0.2.0 review fixes — rust-engineer

Scope: should-fix items from `docs/reports/2026-12-21-reviewer-block020.md` (B20-S2..S7, P4..P7, plus the S8 stale-doc audit for the tech-writer). No commit, no live-session access.

## Fixes

- **B20-S2 / P5 — terminal lookback (X-11).** `crates/gorca-core/src/terminal.rs`: `TermSecretTracker::observe` no longer calls `force_secret_prefix()` when the new screen reuses an aligned prefix; it re-classifies the new prefix with a fresh `SecretLines`, carries the old aligned window forward, and classifies only the new tail. Scrolling up now marks only secret rows instead of the visible screen and ~200 rows. Regression: `review::tests::terminal_scroll_up_then_plain_rows_do_not_become_secret`.
- **B20-S3 / P6 — `SecretLines` window renewal.** `crates/gorca-core/src/find/mod.rs`: `SecretLines::is_secret` consumes an active prompt/PEM window, still runs every detector, and renews windows with `.max(PROMPT_FOLLOWING)` / `.max(PEM_FOLLOWING)` when a prompt or credential line appears inside a pending window. Regressions: `find::tests::a_prompt_inside_a_pending_secret_window_renews_the_window`, `a_credential_line_inside_a_pending_secret_window_renews_the_window`.
- **B20-S4 / P4 — hidden popup close.** `crates/gorca-core/src/browse/commands.rs`: added `hidden_in_tree` (`NodeFlags::HIDDEN` on the node or ancestors, bounded walk). `web_origin_changed`, `web_refresh_popup` and meaningful-focus detection now treat a hidden/disconnected popup root as closed and return to origin, clearing `popup_open`. Regression: `browse::tests::vaction_tests::action_popup_closed_by_hiding_returns_to_origin`.
- **B20-S5 / P7 — review activate/focus on virtual buttons.** `crates/gorca-core/src/review/docwalk.rs` rejects synthetic nodes for host focus/activate; `crates/gorca-core/src/review/commands.rs` routes `DocAction::Activate` on a synthetic node through `vact_activate_button(..., ConfirmGesture::ReviewActivate, ...)` and refuses Focus/Select with `ReviewCannotMoveFocus`; no synthetic node/action is sent to a connector. Regressions: `review::commands::tests::review_activate_on_a_virtual_button_runs_the_offered_action`, `browse::tests::vaction_tests::review_activate_and_move_focus_on_a_virtual_button_use_the_core_action`.
- **B20-S6 — elements-list destructive confirmation completion.** `crates/gorca-core/src/vact.rs`: replaced `from_activate` with `ConfirmGesture` (`BrowseActivate`, `ReviewActivate`, `ElementsList`, `Primary`); confirmation requires the same gesture. Added `vact_button_arms_confirmation`. `crates/gorca-core/src/chooser/engine.rs` exposes `activate_preview` (does not close the chooser) and `chooser/reader.rs` keeps the chooser open on the first secondary activation of a destructive virtual button, so a second `AcceptSecondary` confirms and closes it. Regression: `browse::tests::vaction_tests::elements_list_confirms_a_destructive_virtual_button_with_a_second_activation`.
- **B20-S7 — M-14 runtime admission optimization.** `crates/gorca-fact-api/src/port.rs`: lock-free atomic mirrors for pending and signals (`pending_any`, `signal_scopes`/`queued_scopes` counters), signal extraction folded into the same borrow as `offer_locked` (one scope lookup per offer instead of two), early `has_pending`/`peek` checks. `crates/gorca-fact-api/src/runtime.rs`: `Attachment` carries its `FactPort` (offer avoids a ports-map lookup plus Arc clone), `next_pending` uses lock-free pending checks, references instead of port clones, and skips cursor writes for single-port writers; `parked_count` skips the map lookup when empty; `sync_port_signals_for` returns allocation-free when no port has signals. Tests added: `port::tests::pending_mirror_tracks_offer_drain_close_and_multiple_scopes`, `signal_mirror_stays_set_while_another_scope_still_has_a_signal` (plus existing `has_signals` assertions).
- **B20-S8 — stale docs (reported for tech-writer, not edited).** `docs/status.md:116` still says the fact-source runtime is "not yet wired into the daemon"; `docs/plan/phase-3.md:166` says X-10 follow-up "(uncommitted working tree" and `:181` says "M23-0 is not wired into core/daemon" (contradicts `:127` and commit `f76d9637`); `docs/decisions.md:521` describes the Block 0.2.0 Shell/VTE follow-up as "uncommitted working tree" (closed in `f76d9637`; older `:510` is also stale in current-state wording). Line numbers are as observed at 2026-12-21 08:10 MSK.

## Verification

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — passed (log `/tmp/gorca-rust-block020-clippy2.log`).
- `cargo test -p gorca-core --lib` — **1694 passed, 0 failed, 10 ignored** (68.59 s). Includes all P4/P5/P6/P7/S6 regressions above.
- `cargo test -p gorca-fact-api` — **56 unit + 4 + 26 integration passed**, 0 failed.
- `cargo run -p xtask -- deps|strings|legacy` — all ok (48 crates / 330 packages; 1228 literals, 253 allowed; no legacy API).
- All commands with `. ./env.sh`, `CARGO_TARGET_DIR=/tmp/gorca-rust-block020-target`, debuginfo off.

### M-14 / M-11 combined runtime-lane bench

Results preserved under `bench/m22a/results/`:

| Run | Host | M-14 offer p99 + slice/admitted p99 | M-14 slice wall p99 | M-11b busy | Outcome |
|---|---|---|---|---|---|
| `2026-12-21-wasm-core-wiring-runtime-fuse.json` (baseline) | load 6.42, powersave | 0.423 + 2.801 = **3.224 µs** | 6.095 µs | PASS | M-14 FAIL |
| `2026-12-21-rust-block020-review-fixes-fuse.json` | load 8.80, powersave | 0.480 + 3.167 = **3.647 µs** | 6.56 µs | 20.8 % PASS | M-14 FAIL |
| `2026-12-21-rust-block020-review-fixes-flags-fuse.json` | load 2.92, powersave | 0.353 + 2.692 = **3.045 µs** | 5.88 µs | 19.8 % PASS | M-14 FAIL, quietest unpinned |
| `2026-12-21-rust-block020-review-fixes-offer-fuse.json` (CPU pin 6) | load 2.42, powersave | 0.490 + 2.958 = **3.448 µs** | 6.25 µs | 27.3 % FAIL | degraded by pinning; not a comparable baseline |

In the quietest unpinned run, per-fact medians improved over baseline (offer p50 0.128–0.153 µs vs 0.156–0.179; slice/admitted p50 0.741–0.875 µs vs 0.826–1.015), and all wall-p99 / capacity gates pass. The M-14 gate still fails on the 10k/s per-event slice p99 outlier (2.692 µs vs p50 0.875 / p95 1.206), while the other rates are 0.949–1.274 µs. This is a loaded-host p99 result, not a quiet-host result; a quiet-host B-FUSE/M-14 rerun is still required before claiming the 1 µs budget. No result was deleted or overwritten.

## Remaining / risks

- M-14 combined p99 budget remains open; the conservative sum of independent p99s is sensitive to scheduler outliers at 10k/s per-event. Further gains would need removing `Box<Admitted>` allocation from the timed slice (public `RuntimeEvent` change) or deeper runtime state layout work.
- The full workspace test suite was not run; `gorca-core --lib` and all `gorca-fact-api` targets were run, plus workspace clippy.
- S8 doc edits are left to the tech-writer to avoid touching their active files; citations above may shift.
