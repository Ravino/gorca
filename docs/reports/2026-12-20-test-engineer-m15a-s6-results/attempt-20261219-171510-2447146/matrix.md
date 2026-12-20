# S-6 acceptance results — attempt-20261219-171510-2447146

Attempt directory: `<repo>/docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-171510-2447146`

## Environment

```text
attempt=attempt-20261219-171510-2447146
date_start=2026-12-19T17:15:11+03:00
repo=<repo>
git_commit=dc8b628d3252b6a5985cde4ca75af544ec0bab76
git_branch=main
git_worktree_dirty_lines=74
snapshot=git archive HEAD + crates/gorca-core/src/chooser/s6.rs + crates/gorca-ext-host/tests/chooser_port.rs + #[cfg(test)] mod s6;
runner=tools/private-session.sh --no-display --quiet (S6_REQUIRE_PRIVATE=1)
cargo_profile=test (debug assertions on, opt-level 0, debuginfo off)
cargo_target_dir=/tmp/gorca-te-s6-target.KuwGnx (dedicated /tmp temporary, removed after run)
cargo_build_jobs=6
rustc=rustc 1.99.1 (58cf8f9c3 2026-10-13)
cargo=cargo 1.99.1 (5f94df478 2026-08-27)
host_kernel=7.3.4+deb13-amd64
host_nproc=16
host_mem=Mem:              30          19           8           3           7          11
host_governors=powersave,
loadavg_start=3.44 5.88 6.45 2/2555 2447208
uptime_start= 17:15:11 up 3 days,  2:44,  1 user,  load average: 3.44, 5.88, 6.45
pressure_memory_start=some avg10=0.00 avg60=0.00 avg300=0.78 total=550326588
date_end=2026-12-19T17:18:08+03:00
loadavg_end=5.46 5.78 6.32 9/2583 2462368
uptime_end= 17:18:08 up 3 days,  2:47,  1 user,  load average: 5.46, 5.78, 6.32
pressure_memory_end=some avg10=0.63 avg60=1.42 avg300=1.33 total=554318119
private_session_rc=0
build_rc=0
test_rc=1
result_dir=<repo>/docs/reports/2026-12-20-test-engineer-m15a-s6-results/attempt-20261219-171510-2447146
```

## S6 metrics

| Row | Status | Detail | Log |
|---|---|---|---|
| ABORT_REASONS | PASS | Stall/Idle/SourceGone/SurfaceGone close and restore; epoch+grab set; prompt draft discarded; chooser_timeout gates idle; stale ids dropped | s6-core |
| ABORT_RESUME_REVALIDATION | FAIL | mode_after_surface_gone=Browse { doc: DocId(1), sticky: false } expected=Focus (ADR-0034 §2.1) | s6-core |
| ASYNC_PAGE_FAILURES | PASS | timeout keeps previous page/item; >64 page rejected whole; valid deferred page applies once | s6-core |
| BRAILLE_VIRTUAL_EQUALITY | PASS | ListEntry PresIr (en/ru, all fields) renders identical tokens for speech and virtual braille; only existing FieldKinds; PresIr v1 | s6-core |
| CH1_provisional_10k | PASS | p50_us=151 p99_us=194 p99.9_us=223 min_us=142 max_us=223 ceiling_us=5000 target_us=2000 samples=200 bad_effects=0 | s6-core |
| CH1_refined_10k | PASS | p50_us=10 p99_us=36 p99.9_us=792 min_us=10 max_us=792 ceiling_us=5000 target_us=2000 samples=200 refined_spoken=200 | s6-core |
| CH1_sync_10k | FAIL | p50_us=33862 p99_us=36308 p99.9_us=36308 min_us=33466 max_us=36308 ceiling_us=5000 target_us=2000 samples=40 source=ListSource (no background key build) | s6-core |
| CH2_prompt_echo | PASS | p50_us=11 p99_us=22 p99.9_us=137 min_us=10 max_us=137 ceiling_us=5000 target_us=2000 samples=1000 bad_effects=0 | s6-core |
| CH3_stall_release_Chooser | FAIL | delay_ms=900 cutoff_ms=1000 alert_at_ms=2000 | s6-core |
| CH3_idle_release_Chooser | FAIL | delay_ms=900 cutoff_ms=300000 alert_at_ms=301000 | s6-core |
| CH3_stall_release_Prompt | FAIL | delay_ms=900 cutoff_ms=1000 alert_at_ms=2000 | s6-core |
| CH3_idle_release_Prompt | FAIL | delay_ms=900 cutoff_ms=300000 alert_at_ms=301000 | s6-core |
| CH3_MODAL_KEY_ISOLATION | PASS | no modal key reaches the app; safe Focus grab set is non-grab_all with modifiers only | s6-core |
| CH4_SECRET_CANARY | PASS | 0 canary in sensitive speech-history/chooser, echo, filter and logs; captured_events=0 | s6-core |
| K2_chooser_open | PASS | p50_us=178 p99_us=316 p99.9_us=371 min_us=160 max_us=371 ceiling_us=5000 target_us=2000 samples=200 ok | s6-core |
| K2_chooser_close | PASS | p50_us=20 p99_us=32 p99.9_us=40 min_us=17 max_us=40 ceiling_us=5000 target_us=2000 samples=200 ok | s6-core |
| K2_chooser_abort | PASS | p50_us=18 p99_us=22 p99.9_us=31 min_us=17 max_us=31 ceiling_us=5000 target_us=2000 samples=200 ok | s6-core |
| COLD_THRESHOLD_AND_GEN_CANCEL | PASS | match_keys cancels stale generation every 256 items; 2000 warm vs 2001 cold provisional | s6-core |
| CHECKLIST_COMMAND_LIST_EN_RU | PASS | focus=121 browse=230 review=121 helps_en_ru_all_localized | s6-core |
| COALESCED_MOVES | PASS | 10 held ChooserNext messages in one drain -> one Speak for the final position | s6-core |
| INVALID_ITEM_AND_ACTIONS | PASS | invalid item stays open with failure speech (default/secondary); valid RunCommand closes then runs; secondary speaks help | s6-core |
| PRESET_KEYMAP_MATRIX | PASS | 4 presets x layouts compile clean; chooser/prompt tables identical; reserved/bypass/Entry/swallow classified | s6-core |
| CHECKLIST_NOTIFICATIONS_EN_RU | PASS | registry absent/present paths localized; S-4 native source content PENDING | s6-core |
| K2_prompt_open | PASS | p50_us=2 p99_us=14 p99.9_us=14 min_us=2 max_us=14 ceiling_us=5000 target_us=2000 samples=100 | s6-core |
| K2_prompt_cancel | PASS | p50_us=2 p99_us=10 p99.9_us=10 min_us=2 max_us=10 ceiling_us=5000 target_us=2000 samples=100 | s6-core |
| K2_prompt_submit | PASS | p50_us=3 p99_us=34 p99.9_us=34 min_us=3 max_us=34 ceiling_us=5000 target_us=2000 samples=100 | s6-core |
| STALE_PAGE_DROP_LATEST_APPLIED | PASS | g1=1 g2=2 stale page dropped (stale_dropped=1); latest page spoken | s6-core |
| REPORT_FLAGS | PASS | defaults true; toggles confirm; chooser_status gates total/match count while where_am_i stays; chooser_timeout gates idle en/ru; position flag respected | s6-core |
| RESERVED_CHORD_DIAG | PASS | escape/return/shift+return/kp_enter bindings diagnosed as reserved-chord and dropped | s6-core |
| RU_MATCH_PLURALS | FAIL | 1="1 совпадени" 2="2 совпадений" 5="5 совпадений"; n=1: got "1 совпадени", want "1 совпадение"; n=2: got "2 совпадений", want "2 совпадения"; template crates/gorca-i18n/catalog/ru/system.msg chooser-status-matches | s6-core |
| PRIVATE_SESSION | PASS | private bus/a11y/runtime paths under /tmp/gorca-h.* | s6-core |
| CHECKLIST_SPEECH_HISTORY_EN_RU | PASS | titles/status localized; newest last; items listed in both languages | s6-core |
| CH4_SPEECH_HISTORY_EXCLUSION | PASS | sensitive placeholder and typing echo absent from chooser; placeholder only in history review | s6-core |
| HISTORY_SELF_RECORD | FAIL | second_open="speech history first words 1 of 3 history, 3 items" | s6-core |
| STALE_AND_LATE_PAGES | PASS | wrong id/generation/request dropped; pending kept; late page after abort silent | s6-core |

S6 row totals: FAIL=8, PASS=27

## Test functions

| Test | Status | Log | Panic / failure line |
|---|---|---|---|
| `exact_page_limits_pass_and_over_limit_pages_are_malformed` | ok | ext-host-chooser-port |  |
| `page_request_contract_and_sanitized_reply_with_actions` | ok | ext-host-chooser-port |  |
| `reader_applies_a_valid_ext_page_and_uses_the_adapter_actions` | ok | ext-host-chooser-port |  |
| `reader_broken_and_malformed_hosts_speak_unavailable_and_stay_open` | ok | ext-host-chooser-port |  |
| `reader_slow_host_times_out_without_blocking_and_keeps_chooser_open` | ok | ext-host-chooser-port |  |
| `slow_host_times_out_and_late_reply_is_dropped` | ok | ext-host-chooser-port |  |
| `stale_generation_reply_and_stale_timeout_are_dropped` | ok | ext-host-chooser-port |  |
| `unavailable_reply_maps_to_page_error_unavailable` | ok | ext-host-chooser-port |  |
| `chooser::s6::abort_reasons_close_restore_epoch_and_gate_speech` | ok | s6-core |  |
| `chooser::s6::abort_surface_gone_revalidates_a_gone_resume` | FAILED | s6-core | BUG: abort with SurfaceGone restored the gone Browse document instead of revalidating to Focus (mode.rs ModeMsg::Abort ignores reason and resumes blindly) |
| `chooser::s6::async_page_error_and_malformed_keep_previous_page_then_valid_page_applies` | ok | s6-core |  |
| `chooser::s6::braille_virtual_presenter_matches_speech_for_chooser_items` | ok | s6-core |  |
| `chooser::s6::ch1_provisional_filter_on_ten_thousand_items_is_within_budget` | ok | s6-core |  |
| `chooser::s6::ch1_refined_page_after_cold_filter_is_within_budget` | ok | s6-core |  |
| `chooser::s6::ch1_synchronous_large_source_needs_the_background_key_build` | FAILED | s6-core | CH1 FAIL: a synchronous 10k source filters on the Reader (p50 33862 us, p99 36308 us); the background key build of ADR-0034 §2.3 is not wired for built-in sources |
| `chooser::s6::ch2_prompt_echo_is_within_k2_budget_with_zero_ipc` | ok | s6-core |  |
| `chooser::s6::ch3_lane_stall_and_idle_release_within_fifty_ms_of_cutoff` | FAILED | s6-core | CH3 FAIL: |
| `chooser::s6::ch3_no_modal_key_reaches_the_app_and_focus_grab_is_safe` | ok | s6-core |  |
| `chooser::s6::ch4_secret_canary_is_never_spoken_or_logged` | ok | s6-core |  |
| `chooser::s6::chooser_open_close_and_abort_are_within_k2_budget` | ok | s6-core |  |
| `chooser::s6::cold_threshold_is_two_thousand_items_and_generation_cancels_stale_work` | ok | s6-core |  |
| `chooser::s6::command_list_context_availability_and_actions_en_ru` | ok | s6-core |  |
| `chooser::s6::held_moves_coalesce_and_speak_only_the_final_position` | ok | s6-core |  |
| `chooser::s6::invalid_item_stays_open_and_valid_command_actions_run_after_close` | ok | s6-core |  |
| `chooser::s6::modal_classification_over_four_presets_and_both_layouts` | ok | s6-core |  |
| `chooser::s6::notification_list_checklist_en_ru_and_absent_source` | ok | s6-core |  |
| `chooser::s6::prompt_open_submit_cancel_are_within_k2_budget` | ok | s6-core |  |
| `chooser::s6::rapid_filter_queries_drop_stale_generations_and_apply_only_latest` | ok | s6-core |  |
| `chooser::s6::report_chooser_status_and_timeout_flags_defaults_toggles_and_gating` | ok | s6-core |  |
| `chooser::s6::reserved_chord_bindings_are_diagnosed_and_dropped` | ok | s6-core |  |
| `chooser::s6::ru_match_count_plural_is_grammatical` | FAILED | s6-core | chooser-status-matches ru: n=1: got "1 совпадени", want "1 совпадение"; n=2: got "2 совпадений", want "2 совпадения" |
| `chooser::s6::s6_private_session_isolation_holds_when_required` | ok | s6-core |  |
| `chooser::s6::speech_history_checklist_en_ru_and_privacy_exclusions` | ok | s6-core |  |
| `chooser::s6::speech_history_list_does_not_record_its_own_output` | FAILED | s6-core | BUG: opening speech.history_list records its own announcement in the ring, so the next open lists 3 items: "speech history first words 1 of 3 history, 3 items" |
| `chooser::s6::stale_id_late_page_after_abort_and_generation_are_dropped` | ok | s6-core |  |
| `commands::tests::chooser_prompt::a_registered_named_source_opens_through_the_notifications_command` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::an_invalid_item_keeps_the_chooser_open_and_says_unavailable` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::async_page_answers_deliver_through_the_channel_listener_and_stale_pages_drop` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::ch2_prompt_echo_path_stays_within_the_k2_budget` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::command_list_opens_from_focus_filters_and_runs_a_command` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::command_list_reports_matches_and_chooser_status_follows_the_report_flag` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::find_history_lists_and_selection_sets_the_query_seam` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::idle_and_surface_gone_aborts_close_and_are_gated_by_chooser_timeout` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::prompt_editing_history_echo_and_empty_submit` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::speech_history_source_excludes_sensitive_and_echo_entries` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::speech_history_source_lists_entries_and_activation_speaks_the_whole_entry` | ok | support-core-chooser-prompt |  |
| `commands::tests::chooser_prompt::where_am_i_in_a_chooser_reports_the_chooser_summary` | ok | support-core-chooser-prompt |  |
| `input::tests::a_prompt_idle_alert_comes_from_the_lane_after_five_minutes` | ok | support-daemon-input |  |
| `input::tests::idle_and_prompt_alerts_carry_their_id_and_reason` | ok | support-daemon-input |  |
| `input::tests::modal_alerts_commit_the_safe_focus_grab_and_deliver_the_abort` | ok | support-daemon-input |  |
| `chooser::tests::a_page_over_64_items_or_32_kib_is_malformed` | ok | support-ext-host-chooser-unit |  |
| `chooser::tests::a_stale_generation_reply_is_dropped` | ok | support-ext-host-chooser-unit |  |
| `chooser::tests::crash_reports_unavailable` | ok | support-ext-host-chooser-unit |  |
| `chooser::tests::late_page_is_dropped_and_timeout_is_reported` | ok | support-ext-host-chooser-unit |  |
| `chooser::tests::request_carries_the_contract_fields_and_a_page_reply_is_converted` | ok | support-ext-host-chooser-unit |  |

## Suites

| Log | Exit | Result | Passed | Failed | Ignored |
|---|---|---|---|---|---|
| build-daemon | 0 | no test result line | 0 | 0 | 0 |
| build-ext-host-lib | 0 | no test result line | 0 | 0 | 0 |
| build-ext-host-port | 0 | no test result line | 0 | 0 | 0 |
| build | 0 | no test result line | 0 | 0 | 0 |
| ext-host-chooser-port | 0 | ok | 8 | 0 | 0 |
| runner | ? | no test result line | 0 | 0 | 0 |
| s6-core | 101 | FAILED | 22 | 5 | 0 |
| support-core-chooser-prompt | 0 | ok | 12 | 0 | 0 |
| support-daemon-input | 0 | ok | 3 | 0 | 0 |
| support-ext-host-chooser-unit | 0 | ok | 5 | 0 | 0 |

Totals across logs: passed=50, failed=5, ignored=0

## Failures

- S6 row `ABORT_RESUME_REVALIDATION` FAIL (s6-core): mode_after_surface_gone=Browse { doc: DocId(1), sticky: false } expected=Focus (ADR-0034 §2.1)
- S6 row `CH1_sync_10k` FAIL (s6-core): p50_us=33862 p99_us=36308 p99.9_us=36308 min_us=33466 max_us=36308 ceiling_us=5000 target_us=2000 samples=40 source=ListSource (no background key build)
- S6 row `CH3_stall_release_Chooser` FAIL (s6-core): delay_ms=900 cutoff_ms=1000 alert_at_ms=2000
- S6 row `CH3_idle_release_Chooser` FAIL (s6-core): delay_ms=900 cutoff_ms=300000 alert_at_ms=301000
- S6 row `CH3_stall_release_Prompt` FAIL (s6-core): delay_ms=900 cutoff_ms=1000 alert_at_ms=2000
- S6 row `CH3_idle_release_Prompt` FAIL (s6-core): delay_ms=900 cutoff_ms=300000 alert_at_ms=301000
- S6 row `RU_MATCH_PLURALS` FAIL (s6-core): 1="1 совпадени" 2="2 совпадений" 5="5 совпадений"; n=1: got "1 совпадени", want "1 совпадение"; n=2: got "2 совпадений", want "2 совпадения"; template crates/gorca-i18n/catalog/ru/system.msg chooser-status-matches
- S6 row `HISTORY_SELF_RECORD` FAIL (s6-core): second_open="speech history first words 1 of 3 history, 3 items"
- Test `chooser::s6::abort_surface_gone_revalidates_a_gone_resume` FAILED (s6-core): BUG: abort with SurfaceGone restored the gone Browse document instead of revalidating to Focus (mode.rs ModeMsg::Abort ignores reason and resumes blindly)
- Test `chooser::s6::ch1_synchronous_large_source_needs_the_background_key_build` FAILED (s6-core): CH1 FAIL: a synchronous 10k source filters on the Reader (p50 33862 us, p99 36308 us); the background key build of ADR-0034 §2.3 is not wired for built-in sources
- Test `chooser::s6::ch3_lane_stall_and_idle_release_within_fifty_ms_of_cutoff` FAILED (s6-core): CH3 FAIL:
- Test `chooser::s6::ru_match_count_plural_is_grammatical` FAILED (s6-core): chooser-status-matches ru: n=1: got "1 совпадени", want "1 совпадение"; n=2: got "2 совпадений", want "2 совпадения"
- Test `chooser::s6::speech_history_list_does_not_record_its_own_output` FAILED (s6-core): BUG: opening speech.history_list records its own announcement in the ring, so the next open lists 3 items: "speech history first words 1 of 3 history, 3 items"

