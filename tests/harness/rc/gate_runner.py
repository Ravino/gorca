#!/usr/bin/env python3
"""Block 0.9.0 RC evidence gate runner (ADR-0039 §8/§9, block 080 plan §5.3).

Runs the 0.9a GRU experience model/replay eval, 0.9b experience map + Mode::Map, 0.9c
learned v2/hierarchy/gist/hints/2-hop, 0.9d0 weights verify/hint freshness/map.source,
0.9d2 takeover/import/onboarding, schema 12/flags/truth/X-5/X-6/X-10 canaries, and the
private-session content N2 wrapper. Every run directory is unique; results are never
overwritten and failures are kept. Tests and commands are release-mode unless requested;
private sessions use tools/private-session.sh --no-display and never touch the live session.
"""
import argparse
import datetime
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "tests" / "harness" / "content"))
import write_result  # noqa: E402

FIXTURE_V1 = ROOT / "crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt"
FIXTURE_V2 = ROOT / "crates/gorca-testkit/fixtures/gorca_weights_v2.gwgt"
REF_EVAL = ROOT / "tools/research/experience/reference_eval.json"
REPLAY_CORPUS = ROOT / "tools/research/experience/replay_corpus.json"
TRAIN_V3 = ROOT / "tools/research/weights/train_weights_v3.py"
STUDY_PROTOCOL = ROOT / "docs/reports/2026-12-24-rust-engineer-0.9c-study-protocol.md"
EVAL_09C = ROOT / "docs/reports/2026-12-24-rust-engineer-0.9c-evaluation.md"
LOCAL_DIR = Path.home() / ".local/share/gorca-training"
LOCAL_CORPUS = LOCAL_DIR / "corpus-v1" / "corpus.json"
LOCAL_BASE_PACK = LOCAL_DIR / "artifacts" / "gorca-weights-real-v1c.gwgt"
LOCAL_V2_PACK = LOCAL_DIR / "artifacts" / "gorca-weights-real-v2.gwgt"
LOCAL_V2_REPORT = LOCAL_DIR / "artifacts" / "eval-report-real-v2.json"
LOCAL_V1_REPORT = LOCAL_DIR / "artifacts" / "eval-report-real-v1c-final.json"
EXPECTED_V2_SHA = "a5e972456911c4ec26549465fc3e08c0091059e050593c9cc4fe6c7eafa305c6"
EXPECTED_V2_BYTES = 5148448

# Canary sweep tokens (extension of the 0.8 layer_gates sweep with 0.7/0.9 content/gist
# fixtures). Broad tokens are scanned in packs/reports/privacy evidence; distinctive tokens
# are also scanned in run logs.
CANARY_TOKENS = [
    "REPR-CANARY-PASSWORD-7c1f",
    "REPR-CANARY-PASSWORD-LABEL-3d92",
    "LAYOUT-CANARY-NAME-1",
    "FIGURE-CANARY-NAME-4",
    "CODE-CANARY-NAME-5",
    "PASSWORD-CANARY-NAME-9",
    "SECRET-CANARY-NAME-11",
    "EDITABLE-CANARY-TEXT-13",
    "TERMINAL-CANARY-NAME-17",
    "X11-CANARY-NAME-19",
    "SENSITIVE-CANARY-NAME-16",
    "CANARY_SECRET_WEIGHT_PACK",
    "SENSITIVE-CANARY-SCOPE-URL",
    "SECRET-CANARY-42",
    "REDACTED-CANARY-7",
    "PASSWORD-CANARY",
    "Garden watering schedule",
    "Alice",
    "https://",
]
DISTINCTIVE_TOKENS = [
    "REPR-CANARY-PASSWORD-7c1f",
    "REPR-CANARY-PASSWORD-LABEL-3d92",
    "LAYOUT-CANARY-NAME-1",
    "FIGURE-CANARY-NAME-4",
    "CODE-CANARY-NAME-5",
    "PASSWORD-CANARY-NAME-9",
    "SECRET-CANARY-NAME-11",
    "EDITABLE-CANARY-TEXT-13",
    "TERMINAL-CANARY-NAME-17",
    "X11-CANARY-NAME-19",
    "SENSITIVE-CANARY-NAME-16",
    "CANARY_SECRET_WEIGHT_PACK",
    "SENSITIVE-CANARY-SCOPE-URL",
    "SECRET-CANARY-42",
    "REDACTED-CANARY-7",
]

# --------------------------------------------------------------------------- test sets
EXP_UNIT = [
    "v1_round_trip_is_deterministic_and_text_free",
    "corrupt_and_malicious_checkpoints_fail_closed",
    "trailing_bytes_and_schema_mismatch_are_rejected",
    "scope_hmac_is_keyed_deterministic_and_never_contains_raw_scope",
    "private_file_writer_uses_0600_and_keeps_previous_generation",
    "key_file_rejects_broad_permissions_zero_and_symlink",
    "checkpoint_rotation_is_crash_safe_and_keeps_previous_generation",
    "purge_continues_past_errors_and_reports_partial_failure",
    "v2_map_section_round_trips_and_old_v2_bytes_stay_identical",
    "corrupt_map_sections_fail_closed",
    "checkpoint_metadata_matches_layer_validation_and_keeps_bounds",
    "explain_is_ranked_and_never_contains_text_fields",
    "cold_start_preserves_baseline_order_and_is_deterministic",
]
EXP_MODEL = [
    "primitives_match_reference_bits",
    "init_layout_and_hashes_match_reference",
    "feature_extraction_matches_reference_vectors",
    "forward_matches_reference_bits",
    "backward_clip_and_adam_match_reference_bits",
    "explain_shrinkage_and_guard_match_reference_vectors",
    "checkpoint_bytes_match_reference_hashes",
    "predict_latency_stays_within_budget_in_debug",
]
EXP_BEHAVIOR = [
    "replay_records_are_32_bytes_and_bounded_with_drop_oldest",
    "outcome_weights_match_frozen_table",
    "training_is_deterministic_and_learns_under_the_mask",
    "masked_head_ignores_unmasked_slots_and_invalid_targets",
    "guard_rolls_back_after_three_bad_checks_and_good_resets_counter",
    "non_finite_fault_restores_last_good_and_disables_without_commit",
    "cold_start_policy_is_baseline_until_ready",
    "v1_migration_preserves_aggregates_and_starts_model_cold",
    "checkpoint_corruption_nan_and_bounds_fail_closed",
    "checkpoint_rotation_disk_failure_and_reset_are_safe",
    "validation_with_only_invalid_entries_is_skipped_not_diverged",
    "invalid_replay_entries_are_rejected_and_do_not_poison_validation",
]
EXP_REF = ["reference_corpus_training_metrics_and_final_checkpoint_match_exactly"]
CONTENT_09C = [
    "v2_pack_parses_exposes_v4_and_operators_validate",
    "v2_encoder_is_deterministic_and_roundtrips",
    "v2_requires_attention_and_rejects_version_mismatch",
    "degtyar_adapter_v2_validation_path_uses_same_loader",
    "v2_ranking_matches_v1_for_full_view_queries",
    "similarity_v4_fails_closed_when_uncalibrated",
    "offline_two_hop_alternative_is_not_the_runtime_one_hop_path",
    "v2_attention_uses_w_and_a_during_enrichment",
    "louvain_empty_and_no_edges_are_deterministic",
    "louvain_two_cliques_ignores_edge_order_and_duplicates",
    "louvain_tie_breaks_to_lowest_community_and_current",
    "louvain_bounds_and_invalid_inputs_fail_closed",
    "structural_communities_groups_by_key_with_fallback_tail",
    "gist_is_deterministic_and_discloses_scope_and_length",
    "gist_never_reads_secret_or_redacted_content",
    "gist_mmr_prefers_non_duplicate_sentences",
    "gist_respects_char_budget_and_clips_long_sentences",
    "gist_rejects_invalid_params_and_too_many_candidates",
]
CONTENT_TRUTH = [
    "truth_separation_proposition_a_helper",
    "content_export_is_deterministic_and_text_free",
    "fixed_matrix_goldens_match_python_reference",
    "fixture_pack_is_valid_golden_and_contains_no_user_data_canary",
    "pack_roundtrip_deterministic_layout_and_checksum",
    "learned_rank_and_semantic_alt_are_deterministic_and_fail_closed",
]
MAP_CORE = [
    "ready_map_chooser_uses_live_labels_skips_secrets_filters_and_jumps",
    "map_chooser_closes_and_cache_clears_on_privacy_revocation",
    "disabled_map_is_stable_and_missing_map_falls_back_explicitly",
    "content_map_mode_navigates_members_lens_where_focus_and_activate",
    "map_state_machine_matches_adr_0002_for_arrows_enter_escape_members_lens_where_focus",
    "content_map_refresh_with_no_visible_cell_exits_with_unavailable",
    "content_map_mode_refreshes_last_ready_generation_and_exits_on_revocation",
    "experience_map_mode_labels_members_where_and_activate",
    "experience_map_refreshes_and_exits_when_the_snapshot_is_cleared",
    "browse_experience_map_chooser_lists_labels_and_runs_top_command",
    "map_source_selects_both_ready_sources_while_map_open_stays_content_first",
    "map_source_opens_a_single_ready_source_and_falls_back_when_unavailable",
    "map_commands_outside_map_mode_are_unavailable_and_flag_off_is_unchanged",
    "content_map_mode_exits_when_its_scope_is_dropped",
    "map_mode_labels_follow_the_ui_language_in_russian",
    "map_move_at_the_edge_cues_or_speaks_the_fallback",
    "content_map_with_only_secret_members_falls_back_to_elements",
]
MAP_WORKER = [
    "worker_builds_within_budget_tracks_layer_drops_and_recovers_from_panic_and_timeout",
    "debounced_updates_coalesce_latest_wins_and_keep_serving_snapshot",
    "anchored_update_reports_moved_kept_inserted_removed",
    "update_deadline_timeout_keeps_serving_snapshot_at_d512",
    "small_data_returns_explicit_fallback_with_zero_map_bytes",
]
MAP_MODE = [
    "map_mode_enters_from_base_modes_keeps_resume_and_blocks_nesting",
    "map_mode_context_grabs_default_navigation_without_global_or_other_mode_conflicts",
    "every_transition_from_every_mode_is_epoch_and_grab_set_or_a_noop",
]
EXPERIENCE_RUNTIME = [
    "experience_collects_nothing_when_off_and_gates_private_or_secret_nodes",
    "suggestions_are_baseline_when_off_or_cold_and_adaptive_with_explain_when_data_exists",
    "experience_reset_chooser_resets_scope_and_announces_with_report_flag",
    "reset_done_is_announced_only_after_confirmed_outcome_and_failure_is_spoken",
    "suggestions_enter_runs_command_through_chooser_effect_and_records_chooser_event",
    "suggestion_source_validates_command_table_and_context",
    "flag_off_and_enabled_cold_start_navigation_outputs_are_identical",
    "model_suggestions_are_learned_when_warm_and_baseline_when_cold_or_off",
    "frozen_model_vocabulary_derives_from_core_command_discriminants",
]
EXPERIENCE_WORKER = [
    "bounded_ring_drops_oldest_and_counts_drops",
    "checkpoint_round_trips_and_reset_all_removes_scopes",
    "corrupt_checkpoint_fails_closed_to_baseline_without_overwriting",
    "worker_drains_events_updates_policy_and_restarts_after_fault",
    "map_worker_builds_persists_reloads_and_resets_map_section",
    "model_worker_trains_saves_v2_reloads_and_resets",
    "model_fault_rolls_back_disables_and_never_serves_poisoned_weights",
    "corrupt_v2_checkpoint_fails_closed_untouched_and_reset_recovers",
    "worker_loads_v1_and_migrates_to_v2_preserving_heuristic_aggregates",
    "model_worker_cancels_during_training_without_leaving_temp_files",
]
CORE_09C = [
    "grouped_related_categories_use_document_sections_and_filter_members",
    "learned_v2_pack_activates_related_v4_and_falls_back_closed_form",
    "learned_weights_pack_activates_related_v3_and_falls_back_closed_form",
    "gist_command_discloses_scope_and_length_expands_and_never_speaks_secret_content",
    "gist_command_fails_closed_off_scope_and_without_content",
    "suggestion_hints_carry_provenance_and_never_annotate_secret_nodes",
    "element_detail_appends_attributed_hints_without_changing_label_or_order",
    "secret_nodes_never_expose_hint_or_annotation_details",
]
HINT_FRESH = [
    "plugin_nav_hint_is_advisory_with_provenance_and_hedging_by_tier",
    "invalid_plugin_hints_fail_closed_to_unsupported_without_facts",
    "plugin_hints_retract_when_the_token_drops_and_clear_on_mask",
    "plugin_hints_are_fresh_across_node_removal_reset_and_close",
    "nav_payload_parses_strictly_and_validates_milli_bounds",
    "store_replaces_per_source_and_prefers_unhedged_then_confidence",
]
SCHEMA_CONFIG = [
    "schema10_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns",
    "schema11_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns",
    "schema12_flags_default_off_and_effective_rules_hold",
    "schema12_warnings_cover_experience_children_map_and_learned_weights",
    "semantic_flags_daemon_notice_at_startup_succeed_and_warn_dependencies",
    "report_keys_round_trip_through_overlay",
]
SCHEMA_CORE = [
    "experimental_flags_respect_dependencies_and_safe_mode",
]
X5_X6 = [
    "x5_unresolved_placeholder_fetch_reply_is_fail_closed_before_appeared",
    "x5_live_denylist_reload_marks_running_app_tree_and_fetches",
    "x5_provisional_marks_are_released_after_ordinary_appeared",
    "x5_provisional_marks_survive_empty_and_placeholder_appeared",
    "x5_provisional_marks_stay_sticky_for_a_sensitive_appeared",
    "x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret",
    "x6_verified_shell_lock_prompt_shape_is_secret_at_core_pipeline",
    "x6_fetch_with_missing_intermediate_parent_fails_closed",
    "x6_fetch_with_an_ordinary_app_gap_stays_visible",
    "x6_fetch_with_an_ordinary_password_in_app_gap_stays_visible",
]
X10_CORE = [
    "x10_private_window_hint_marks_the_document_secret_before_first_content",
    "x10_a_late_private_window_hint_marks_existing_content_and_future_nodes",
    "document_x5_meta_redacts_unmarked_nodes_and_blocks_keys_vectors",
    "secret_nodes_are_absent_from_snapshots",
]
WEIGHTS_DAEMON = [
    "verify_prints_metadata_only",
    "verify_json_and_default_path_are_metadata_only",
    "verify_v2_prints_the_actual_pack_format_in_text_and_json",
    "verify_fails_closed_on_missing_invalid_and_no_path",
]
TAKEOVER_DAEMON = [
    "portable_enable_writes_marker_mask_and_entry_atomically",
    "system_mode_touches_only_marker_and_cleans_own_portable_files",
    "disable_leaves_foreign_autostart_files_alone",
    "enable_without_dispatcher_fails_closed",
    "diversion_parser_reads_dpkg_triples",
    "dry_run_reports_mapping_and_never_writes",
    "yes_applies_with_backup_onboarding_and_clamps",
    "preview_without_yes_reports_note_and_writes_nothing",
    "missing_malformed_and_oversized_fail_closed",
    "conflicting_flags_and_bad_config_fail_closed",
    "existing_onboarding_state_is_preserved_on_import",
    "takeover_and_import_orca_parse",
]
ONBOARDING_CORE = [
    "fresh_state_and_roundtrip",
    "all_states_roundtrip",
    "corrupt_or_unknown_restarts_with_diagnostic",
    "import_marker_is_recorded_and_preserves_other_lines",
    "import_into_missing_or_corrupt_file_starts_clean",
]


def utc():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def git_tracked(path):
    try:
        r = subprocess.run(
            ["git", "ls-files", "--error-unmatch", str(path)],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        return r.returncode == 0
    except OSError:
        return None


def parse_gwgt_header(path):
    raw = Path(path).read_bytes()
    if raw[:4] != b"GWGT":
        return {"error": "not GWGT", "bytes": len(raw)}
    version = struct.unpack_from("<H", raw, 4)[0]
    hlen = struct.unpack_from("<I", raw, 8)[0]
    out = {"bytes": len(raw), "sha256": sha256_bytes(raw), "version": version}
    try:
        h = json.loads(raw[12 : 12 + hlen].decode("utf-8"))
        out.update(
            {
                "format": h.get("format"),
                "kind": h.get("kind"),
                "pack_id": h.get("pack_id"),
                "operator_version": h.get("operator_version"),
                "similarity_version": h.get("similarity_version")
                or (h.get("similarity") or {}).get("version"),
                "licence": h.get("licence"),
                "provenance_note": h.get("provenance_note"),
                "tensors": len(h.get("tensors", [])),
            }
        )
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        out["error"] = str(exc)
    return out


def main():
    global RUN_DIR
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--profile", choices=["debug", "release"], default="release")
    ap.add_argument("--skip-training", action="store_true")
    ap.add_argument("--skip-perf", action="store_true")
    ap.add_argument("--skip-takeover", action="store_true")
    ap.add_argument("--skip-n2", action="store_true")
    ap.add_argument("--skip-xtask", action="store_true")
    args = ap.parse_args()
    RUN_DIR = Path(args.run_dir).resolve()
    RUN_DIR.mkdir(parents=True, exist_ok=True)
    profile = args.profile
    prof = ["--release"] if profile == "release" else []
    GORCA_BIN = ROOT / "target" / profile / "gorca"
    started_utc = utc()
    steps = {}
    gates = {}
    host_start = write_result.host_info()

    def run_step(name, cmd, timeout, env_extra=None, cwd=None):
        log_path = RUN_DIR / f"{name}.log"
        started = time.monotonic()
        env = os.environ.copy()
        if env_extra:
            env.update({k: str(v) for k, v in env_extra.items() if v is not None})
        timed_out = False
        try:
            with open(log_path, "w", encoding="utf-8") as out:
                proc = subprocess.run(
                    cmd,
                    cwd=str(cwd or ROOT),
                    env=env,
                    stdout=out,
                    stderr=subprocess.STDOUT,
                    timeout=timeout,
                    check=False,
                )
            exit_code = proc.returncode
        except subprocess.TimeoutExpired:
            timed_out = True
            exit_code = 124
        except OSError as exc:
            with open(log_path, "a", encoding="utf-8") as out:
                out.write(f"failed to start: {exc}\n")
            exit_code = 127
        elapsed = time.monotonic() - started
        print(f"[rc-gates] {name}: exit={exit_code} elapsed={elapsed:.2f}s log={log_path}", flush=True)
        return {
            "name": name,
            "cmd": cmd,
            "exit_code": exit_code,
            "timeout": timed_out,
            "elapsed_s": round(elapsed, 3),
            "log": str(log_path),
        }

    def log_info(step):
        return write_result.parse_log(step["log"])

    def text_of(step):
        try:
            return Path(step["log"]).read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def find_markers(step, prefix):
        out = []
        for line in text_of(step).splitlines():
            idx = line.find(prefix)
            if idx < 0:
                continue
            rest = line[idx + len(prefix) :].strip()
            end = rest.rfind("}")
            if end >= 0:
                rest = rest[: end + 1]
            try:
                out.append(json.loads(rest))
            except json.JSONDecodeError:
                pass
        return out

    def suite_ok(step, summary, min_passed=1):
        return (
            step is not None
            and step["exit_code"] == 0
            and summary is not None
            and summary.get("failed") == 0
            and summary.get("passed", 0) >= min_passed
        )

    def tests_require(tests, needles):
        out = {}
        ok = True
        for needle in needles:
            keys = [k for k in tests if k == needle or k.endswith("::" + needle)]
            if not keys:
                out[needle] = {"status": "MISSING"}
                ok = False
                continue
            statuses = {k: tests[k].get("status") for k in keys}
            good = all(s == "PASS" for s in statuses.values())
            if not good:
                ok = False
            out[needle] = {"status": "PASS" if good else "FAIL", "matched": keys}
            for k in keys:
                if tests[k].get("reason"):
                    out[needle]["reason"] = tests[k]["reason"]
        return ok, out

    def gate(status, reason=None, measurements=None):
        out = {"status": status}
        if reason:
            out["reason"] = reason
        if measurements is not None:
            out["measurements"] = measurements
        return out

    # ------------------------------------------------------------------ build and steps
    # Always run the build: cargo is incremental when fresh, and this avoids trusting a stale
    # binary left in target/<profile>/gorca from an earlier tree.
    steps["build_gorca"] = run_step(
        "build_gorca", ["cargo", "build"] + prof + ["-p", "gorca-daemon", "--bin", "gorca"], 1800
    )
    steps["version"] = run_step("version", [str(GORCA_BIN), "--version"], 60)
    bin_ok = GORCA_BIN.exists() and steps["build_gorca"]["exit_code"] == 0

    if args.skip_xtask:
        steps["xtask_deps"] = {"name": "xtask_deps", "exit_code": 0, "skipped": True, "elapsed_s": 0.0}
    else:
        steps["xtask_deps"] = run_step("xtask_deps", ["cargo", "run", "-q", "-p", "xtask", "--", "deps"], 600)

    package_steps = [
        ("layer_crate", ["cargo", "test"] + prof + ["-p", "gorca-layer"], 600),
        ("map_crate", ["cargo", "test"] + prof + ["-p", "gorca-map"], 600),
        ("exp_tests", ["cargo", "test"] + prof + ["-p", "gorca-exp", "--", "--nocapture"], 900),
        ("content_lib", ["cargo", "test"] + prof + ["-p", "gorca-content", "--lib"], 900),
        ("core_lib", ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib"], 1800),
        ("core_secret", ["cargo", "test"] + prof + ["-p", "gorca-core", "--test", "secret_x5_x6"], 900),
        ("daemon_lib", ["cargo", "test"] + prof + ["-p", "gorca-daemon", "--lib"], 1200),
        ("config_migration", ["cargo", "test"] + prof + ["-p", "gorca-config", "--test", "migration"], 600),
        (
            "layer_gates",
            ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "layer_gates", "--", "--nocapture", "--test-threads=1"],
            900,
        ),
    ]
    for name, cmd, timeout in package_steps:
        steps[name] = run_step(name, cmd, timeout)

    if args.skip_perf:
        steps["perf_hot_path"] = {"name": "perf_hot_path", "exit_code": 0, "skipped": True, "elapsed_s": 0.0}
    else:
        steps["perf_hot_path"] = run_step(
            "perf_hot_path",
            [
                "cargo", "test", *prof, "-p", "gorca-testkit", "--test", "representation_perf", "--",
                "--ignored", "--exact", "--nocapture", "--test-threads=1",
                "r6_hot_path_non_interference",
            ],
            900,
        )

    # Parse cargo logs.
    parsed = {}
    for key in ["layer_crate", "map_crate", "exp_tests", "content_lib", "core_lib", "core_secret",
                "daemon_lib", "config_migration", "layer_gates", "perf_hot_path"]:
        st = steps.get(key, {})
        if st.get("log") and Path(st["log"]).exists():
            t, s, _ = log_info(st)
            parsed[key] = (t, s, st)
        else:
            parsed[key] = ({}, None, st)

    layer_tests, layer_summary, _ = parsed["layer_crate"]
    map_tests, map_summary, _ = parsed["map_crate"]
    exp_tests, exp_summary, _ = parsed["exp_tests"]
    content_tests, content_summary, _ = parsed["content_lib"]
    core_tests, core_summary, _ = parsed["core_lib"]
    secret_tests, secret_summary, _ = parsed["core_secret"]
    daemon_tests, daemon_summary, _ = parsed["daemon_lib"]
    config_tests, config_summary, _ = parsed["config_migration"]
    layer_gate_tests, layer_gate_summary, _ = parsed["layer_gates"]

    # Markers from layer_gates and perf.
    map_markers = find_markers(steps["layer_gates"], "GATE_LAYER_MAP ")
    privacy_markers = find_markers(steps["layer_gates"], "GATE_LAYER_PRIVACY ")
    map_marker = map_markers[-1] if map_markers else None
    privacy_marker = privacy_markers[-1] if privacy_markers else None
    hot_markers = find_markers(steps["perf_hot_path"], "PERF_R6_HOT_PATH ") if not args.skip_perf else []
    hot_marker = hot_markers[-1] if hot_markers else None

    # Reference eval JSON and predict p99.
    ref_eval = None
    try:
        ref_eval = json.loads(REF_EVAL.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        ref_eval = {"error": str(exc)}
    predict_matches = re.findall(r"predict h32 p99 = ([0-9.]+) us", text_of(steps["exp_tests"]))
    predict_p99_us = float(predict_matches[-1]) if predict_matches else None

    # Weights fixtures and CLI verify.
    fixture_v1 = parse_gwgt_header(FIXTURE_V1) if FIXTURE_V1.exists() else {"error": "<missing>"}
    fixture_v2 = parse_gwgt_header(FIXTURE_V2) if FIXTURE_V2.exists() else {"error": "<missing>"}
    steps["weights_verify_v1_text"] = run_step(
        "weights_verify_v1_text", [str(GORCA_BIN), "weights", "verify", str(FIXTURE_V1)], 60
    ) if bin_ok else {"name": "weights_verify_v1_text", "exit_code": 127, "log": "", "elapsed_s": 0.0}
    steps["weights_verify_v1_json"] = run_step(
        "weights_verify_v1_json", [str(GORCA_BIN), "weights", "verify", "--json", str(FIXTURE_V1)], 60
    ) if bin_ok else {"name": "weights_verify_v1_json", "exit_code": 127, "log": "", "elapsed_s": 0.0}
    steps["weights_verify_v2_text"] = run_step(
        "weights_verify_v2_text", [str(GORCA_BIN), "weights", "verify", str(FIXTURE_V2)], 60
    ) if bin_ok else {"name": "weights_verify_v2_text", "exit_code": 127, "log": "", "elapsed_s": 0.0}
    steps["weights_verify_v2_json"] = run_step(
        "weights_verify_v2_json", [str(GORCA_BIN), "weights", "verify", "--json", str(FIXTURE_V2)], 60
    ) if bin_ok else {"name": "weights_verify_v2_json", "exit_code": 127, "log": "", "elapsed_s": 0.0}
    corrupt_path = RUN_DIR / "weights-corrupt.gwgt"
    if FIXTURE_V2.exists():
        blob = FIXTURE_V2.read_bytes()
        corrupt_path.write_bytes(blob[: max(1, len(blob) // 2)])
    steps["weights_verify_corrupt"] = run_step(
        "weights_verify_corrupt", [str(GORCA_BIN), "weights", "verify", str(corrupt_path)], 60
    ) if bin_ok else {"name": "weights_verify_corrupt", "exit_code": 127, "log": "", "elapsed_s": 0.0}
    steps["weights_verify_missing"] = run_step(
        "weights_verify_missing", [str(GORCA_BIN), "weights", "verify", str(RUN_DIR / "missing.gwgt")], 60
    ) if bin_ok else {"name": "weights_verify_missing", "exit_code": 127, "log": "", "elapsed_s": 0.0}

    def cli_json(step):
        try:
            return json.loads(text_of(step).strip().splitlines()[-1])
        except (IndexError, json.JSONDecodeError):
            return None

    v1_json = cli_json(steps["weights_verify_v1_json"])
    v2_json = cli_json(steps["weights_verify_v2_json"])

    # N2 private session.
    n2_dir = RUN_DIR / "content-n2"
    n2_result_path = n2_dir / "n2-result.json"
    if args.skip_n2:
        steps["content_n2"] = {"name": "content_n2", "exit_code": 0, "skipped": True, "elapsed_s": 0.0}
    else:
        n2_env = {
            "GORCA_CONTENT_N2_DIR": str(n2_dir),
            "GORCA_CONTENT_N2_RESULT_JSON": str(n2_result_path),
            "GORCA_CONTENT_EVIDENCE_DIR": str(n2_dir / "evidence"),
            "GORCA_CONTENT_PROFILE": profile,
        }
        steps["content_n2"] = run_step(
            "content_n2", ["bash", str(ROOT / "tests/harness/content/run_n2.sh")], 900, env_extra=n2_env
        )
    n2_result = None
    if n2_result_path.exists():
        try:
            n2_result = json.loads(n2_result_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            n2_result = None

    # Takeover/import harness (private session).
    takeover_dir = RUN_DIR / "takeover"
    if args.skip_takeover:
        steps["takeover_harness"] = {"name": "takeover_harness", "exit_code": 0, "skipped": True, "elapsed_s": 0.0}
    else:
        steps["takeover_harness"] = run_step(
            "takeover_harness",
            ["bash", str(ROOT / "tests/harness/takeover/run.sh"), str(takeover_dir)],
            900,
            env_extra={"GORCA_BIN": str(GORCA_BIN)},
        )
    takeover_results = {}
    for name in ("p15", "takeover", "import"):
        p = takeover_dir / f"{name}.json"
        try:
            takeover_results[name] = json.loads(p.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            takeover_results[name] = None

    # Local real-corpus evidence and optional training reproduction.
    evals_dir = RUN_DIR / "evals"
    evals_dir.mkdir(exist_ok=True)
    local_v2 = None
    local_v1 = None
    for src, label in ((LOCAL_V2_REPORT, "real-v2"), (LOCAL_V1_REPORT, "real-v1c")):
        if src.exists():
            dst = evals_dir / f"eval-report-{label}.json"
            if not dst.exists():
                shutil.copyfile(src, dst)
            try:
                data = json.loads(src.read_text(encoding="utf-8"))
            except json.JSONDecodeError:
                data = {"error": "parse failed"}
            if label == "real-v2":
                local_v2 = data
            else:
                local_v1 = data
    local_v2_pack = None
    if LOCAL_V2_PACK.exists():
        local_v2_pack = {"path": str(LOCAL_V2_PACK), "bytes": LOCAL_V2_PACK.stat().st_size,
                         "sha256": sha256_file(LOCAL_V2_PACK)}
    train_report = None
    train_step = None
    if args.skip_training:
        steps["training_repro"] = {"name": "training_repro", "exit_code": 0, "skipped": True, "elapsed_s": 0.0}
    elif LOCAL_CORPUS.exists() and LOCAL_BASE_PACK.exists() and TRAIN_V3.exists():
        out_dir = RUN_DIR / "weights-repro"
        out_dir.mkdir(exist_ok=True)
        out_pack = out_dir / "gorca-weights-real-v2.gwgt"
        out_report = out_dir / "eval-report-real-v2.json"
        train_step = run_step(
            "training_repro",
            [
                "python3", str(TRAIN_V3),
                "--corpus", str(LOCAL_CORPUS),
                "--base-pack", str(LOCAL_BASE_PACK),
                "--out-pack", str(out_pack),
                "--out-report", str(out_report),
            ],
            900,
        )
        steps["training_repro"] = train_step
        if out_report.exists():
            try:
                train_report = json.loads(out_report.read_text(encoding="utf-8"))
            except json.JSONDecodeError:
                train_report = None
    else:
        steps["training_repro"] = {
            "name": "training_repro",
            "exit_code": None,
            "skipped": True,
            "reason": "local corpus/base pack or train_weights_v3.py missing",
            "elapsed_s": 0.0,
        }

    # ---------------------------------------------------------------- canary sweep
    canary_scan = {}
    broad_bytes = [(t, t.encode()) for t in CANARY_TOKENS]
    dist_bytes = [(t, t.encode()) for t in DISTINCTIVE_TOKENS]

    def scan_path(label, path, bytes_tokens):
        try:
            data = Path(path).read_bytes()
        except OSError:
            canary_scan[label] = {"path": str(path), "hits": ["<missing>"]}
            return
        hits = [t for t, b in bytes_tokens if b in data]
        canary_scan[label] = {"path": str(path), "bytes": len(data), "hits": hits}

    for label, path in [
        ("weights_fixture_v1", FIXTURE_V1),
        ("weights_fixture_v2", FIXTURE_V2),
        ("reference_eval", REF_EVAL),
    ]:
        scan_path(label, path, broad_bytes)
    if local_v2_pack:
        scan_path("local_real_v2_pack", LOCAL_V2_PACK, broad_bytes)
    for src, label in ((LOCAL_V2_REPORT, "local_eval_v2"), (LOCAL_V1_REPORT, "local_eval_v1")):
        if src.exists():
            scan_path(label, src, broad_bytes)
    if train_step and (RUN_DIR / "weights-repro" / "gorca-weights-real-v2.gwgt").exists():
        scan_path("weights_repro_pack", RUN_DIR / "weights-repro" / "gorca-weights-real-v2.gwgt", broad_bytes)
    if train_step and (RUN_DIR / "weights-repro" / "eval-report-real-v2.json").exists():
        scan_path("weights_repro_report", RUN_DIR / "weights-repro" / "eval-report-real-v2.json", broad_bytes)
    n2_evidence = n2_dir / "evidence"
    if n2_evidence.is_dir():
        # N2 evidence contains legitimate fixture content (e.g. garden paragraphs) and its own
        # password-canary assertion; scan only distinctive canary tokens here, not broad
        # content words such as "Garden watering schedule".
        for p in sorted(n2_evidence.rglob("*")):
            if p.is_file():
                scan_path("n2_evidence/" + str(p.relative_to(n2_evidence)), p, dist_bytes)
    log_hits = {}
    for p in sorted(RUN_DIR.glob("*.log")):
        text = p.read_text(encoding="utf-8", errors="replace")
        hits = [t for t, _ in dist_bytes if t in text]
        if hits:
            log_hits[p.name] = hits
    canary_scan["step_log_leaks"] = log_hits
    canary_ok = all(not v.get("hits") for v in canary_scan.values())
    # Explicitly treat a missing scanned evidence file as a canary failure only for required
    # fixture/reference paths; optional local files are skipped rather than recorded missing.
    required_missing = [
        k for k, v in canary_scan.items()
        if k in ("weights_fixture_v1", "weights_fixture_v2", "reference_eval")
        and v.get("hits") == ["<missing>"]
    ]
    canary_ok = canary_ok and not required_missing

    # ---------------------------------------------------------------- reference checks
    lc5_checks = {}
    if isinstance(ref_eval, dict) and "final_metrics" in ref_eval:
        fm = ref_eval["final_metrics"]
        ci = ref_eval.get("bootstrap_ci", {})
        cold = ref_eval.get("cold_start", [])
        priv = ref_eval.get("privacy", {})
        fc = ref_eval.get("final_checkpoint", {})
        gc = ref_eval.get("guard_counts", {})
        grt = ref_eval.get("guard_rule_tests", {})
        lc5_checks = {
            "n_432": fm.get("n") == 432,
            "model_ready": fm.get("model_ready") is True,
            "model_vs_heur_ci_excludes_zero_and_improved": all(
                ci.get("model_vs_heur", {}).get(m, {}).get("excludes_zero") is True
                and ci.get("model_vs_heur", {}).get(m, {}).get("improved") is True
                and ci.get("model_vs_heur", {}).get(m, {}).get("ci95", [0, 0])[0] > 0
                for m in ("top1", "top3", "mrr")
            ),
            "model_vs_static_ci_excludes_zero_and_improved": all(
                ci.get("model_vs_static", {}).get(m, {}).get("excludes_zero") is True
                and ci.get("model_vs_static", {}).get(m, {}).get("improved") is True
                for m in ("top1", "top3", "mrr")
            ),
            "blend_vs_heur_ci_excludes_zero_and_improved": all(
                ci.get("blend_vs_heur", {}).get(m, {}).get("excludes_zero") is True
                and ci.get("blend_vs_heur", {}).get(m, {}).get("improved") is True
                for m in ("top1", "top3", "mrr")
            ),
            "cold_start_fallback": bool(cold)
            and all(
                (not e.get("ready")) and e.get("effective_w") == 0 and e.get("blend") == e.get("heur")
                for e in cold
                if not e.get("ready")
            )
            and any(e.get("n") == 0 and e.get("blend") == e.get("heur") for e in cold),
            "guard_counts_clean": gc
            == {"total_checks": 10, "good_checks": 10, "bad_checks": 0, "rollbacks": 0},
            "guard_consecutive_bad_rolls_back": grt.get("consecutive_bad", {}).get("rolled_back") is True
            and grt.get("consecutive_bad", {}).get("enabled") is False,
            "guard_reset_on_good": grt.get("reset_on_good", {}).get("rolled_back") is False,
            "guard_non_finite_fault": grt.get("non_finite_fault", {}).get("rolled_back") is True
            and grt.get("non_finite_fault", {}).get("theta_restored_to_snapshot") is True,
            "cold_start_order_equals_heuristic": grt.get("cold_start_order_equals_heuristic", {}).get("equal") is True,
            "checkpoint_bytes_canonical": fc.get("bytes") == 132852 and priv.get("checkpoint_bytes") == 132852,
            "checkpoint_sha_canonical": fc.get("sha256")
            == "ff40c4b59fffe60939628b53201740d730b65f6329dc571d19287c912ff395fc"
            and priv.get("checkpoint_sha256") == fc.get("sha256"),
            "adam_step_160": fc.get("adam_step") == 160,
            "replay_ram_only": priv.get("replay_persisted") is False
            and priv.get("replay_max_bytes") == 4194304,
            "reference_canary_zero": priv.get("canary_hits") == 0,
            "checkpoint_under_cap": ref_eval.get("budgets", {}).get("checkpoint_cap_bytes")
            == 4194304
            and fc.get("bytes", 999999999) <= ref_eval.get("budgets", {}).get("checkpoint_cap_bytes", 0),
            "predict_target_100us": ref_eval.get("budgets", {}).get("predict_target_p99_us") == 100,
        }
    else:
        lc5_checks = {"reference_eval_loaded": False}

    # ---------------------------------------------------------------- individual gates
    # LC-G1 layer contracts / DAG conformance
    lc1_tests_ok, lc1_tests = tests_require(
        layer_tests,
        [
            "contract_table_is_complete_unique_and_sorted",
            "frozen_versions_match_the_adr",
            "defaults_are_off_and_json_rejects_unknown_keys",
            "effective_rules_follow_the_adr_table",
            "registry_order_state_counters_and_swap",
            "health_validation_catches_unsorted_and_duplicate",
        ],
    )
    deps_ok = steps["xtask_deps"]["exit_code"] == 0
    lc1_ok = suite_ok(steps["layer_crate"], layer_summary) and lc1_tests_ok and deps_ok
    gates["LC-G1"] = {
        "title": "Layer contract/DAG conformance, swap/disable, truth separation helpers",
        **gate(
            "pass" if lc1_ok else "fail",
            None if lc1_ok else "gorca-layer suite, required contract tests, or xtask deps failed",
            {
                "layer_suite": {"passed": (layer_summary or {}).get("passed"), "failed": (layer_summary or {}).get("failed")},
                "xtask_deps_exit": steps["xtask_deps"]["exit_code"],
                "tests": lc1_tests,
            },
        ),
    }

    # LC-G2 truth separation + goldens/flag-off
    truth_ok, truth_map = tests_require(
        content_tests,
        [
            "truth_separation_proposition_a_helper",
            "content_export_is_deterministic_and_text_free",
            "fixed_matrix_goldens_match_python_reference",
        ],
    )
    flag_off_ok, flag_off_map = tests_require(
        core_tests,
        [
            "flag_off_and_enabled_cold_start_navigation_outputs_are_identical",
            "experimental_flags_respect_dependencies_and_safe_mode",
        ],
    )
    layer_truth_ok, layer_truth_map = tests_require(
        layer_tests,
        ["no_advisory_output_feeds_truth", "only_owning_truth_layers_write_truth_surfaces"],
    )
    lc2_ok = (
        suite_ok(steps["content_lib"], content_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and truth_ok
        and flag_off_ok
        and layer_truth_ok
    )
    gates["LC-G2"] = {
        "title": "Truth separation, content/representation goldens, flag-off identity",
        **gate(
            "pass" if lc2_ok else "fail",
            None if lc2_ok else "truth/golden/flag-off test or content/core suite failed",
            {
                "content_truth": truth_map,
                "layer_truth": layer_truth_map,
                "core_flags_off": flag_off_map,
                "content_suite": {"passed": (content_summary or {}).get("passed"), "failed": (content_summary or {}).get("failed")},
                "core_suite": {"passed": (core_summary or {}).get("passed"), "failed": (core_summary or {}).get("failed")},
            },
        ),
    }

    # LC-G3 privacy canaries
    lc3_priv_ok, lc3_priv_map = tests_require(
        exp_tests,
        [
            "v1_round_trip_is_deterministic_and_text_free",
            "scope_hmac_is_keyed_deterministic_and_never_contains_raw_scope",
            "v2_map_section_round_trips_and_old_v2_bytes_stay_identical",
            "corrupt_map_sections_fail_closed",
            "checkpoint_rotation_disk_failure_and_reset_are_safe",
        ],
    )
    lc3_core_ok, lc3_core_map = tests_require(
        core_tests,
        [
            "experience_collects_nothing_when_off_and_gates_private_or_secret_nodes",
            "ready_map_chooser_uses_live_labels_skips_secrets_filters_and_jumps",
            "map_chooser_closes_and_cache_clears_on_privacy_revocation",
            "content_map_with_only_secret_members_falls_back_to_elements",
            "suggestion_hints_carry_provenance_and_never_annotate_secret_nodes",
            "secret_nodes_never_expose_hint_or_annotation_details",
            "gist_command_discloses_scope_and_length_expands_and_never_speaks_secret_content",
        ],
    )
    lc3_content_ok, lc3_content_map = tests_require(
        content_tests,
        ["gist_never_reads_secret_or_redacted_content", "fixture_pack_is_valid_golden_and_contains_no_user_data_canary"],
    )
    priv_marker_ok = (
        privacy_marker is not None
        and privacy_marker.get("checkpoint_canary_hits") == 0
        and privacy_marker.get("weights_canary_hits") == 0
        and privacy_marker.get("checkpoint_file_mode") == "600"
        and privacy_marker.get("checkpoint_dir_mode") == "700"
        and privacy_marker.get("reset_removed_checkpoint") is True
        and privacy_marker.get("explain_text_free") is True
    )
    lc3_ok = (
        suite_ok(steps["exp_tests"], exp_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and suite_ok(steps["content_lib"], content_summary)
        and lc3_priv_ok
        and lc3_core_ok
        and lc3_content_ok
        and priv_marker_ok
        and canary_ok
    )
    gates["LC-G3"] = {
        "title": "Privacy canaries: checkpoint/replay/logs/weights/maps/N2, hashed scope, reset purge",
        **gate(
            "pass" if lc3_ok else "fail",
            None if lc3_ok else "privacy canary test, marker contract, or external canary sweep failed",
            {
                "exp_privacy_tests": lc3_priv_map,
                "core_privacy_tests": lc3_core_map,
                "content_privacy_tests": lc3_content_map,
                "layer_privacy_marker": privacy_marker,
                "canary_sweep": canary_scan,
            },
        ),
    }

    # LC-G4 latency/budgets
    predict_test_ok, predict_test_map = tests_require(exp_tests, ["predict_latency_stays_within_budget_in_debug"])
    predict_ok = predict_test_ok and predict_p99_us is not None and predict_p99_us <= 100.0
    som_marker_ok = (
        map_marker is not None
        and map_marker.get("dim") == 512
        and map_marker.get("build_2k_ok") is True
        and map_marker.get("build_10k_ok") is True
        and map_marker.get("update_2k_ok") is True
        and map_marker.get("update_10k_ok") is True
        and map_marker.get("debug_canary_hits") == 0
    )
    layer_gate_suite_ok = suite_ok(steps["layer_gates"], layer_gate_summary)
    hot_checks = {}
    if hot_marker:
        alerts = hot_marker.get("alerts_and_stop") or {}
        stop = hot_marker.get("stop") or {}
        base = hot_marker.get("baseline_key_to_speech_p99_ms")
        loaded = hot_marker.get("loaded_key_to_speech_p99_ms")
        delta = hot_marker.get("abs_delta_p99_ms")
        hot_checks = {
            "baseline_p99_under_15ms": isinstance(base, (int, float)) and base < 15.0,
            "loaded_p99_under_15ms": isinstance(loaded, (int, float)) and loaded < 15.0,
            "abs_delta_p99_under_ceiling_0.5ms": isinstance(delta, (int, float)) and delta <= 0.5,
            "abs_delta_p99_target_0.2ms": isinstance(delta, (int, float)) and delta <= 0.2,
            "background_build_active": hot_marker.get("background_build_active") is True,
            "announcement_alert_speaks": isinstance(alerts.get("text"), str)
            and "PERF ALERT" in alerts.get("text", ""),
            "input_alert_speaks": isinstance(alerts.get("input_alert_text"), str)
            and len(alerts.get("input_alert_text", "")) > 0,
            "stop_has_no_speech": stop.get("no_speech_after_stop") is True,
            "stop_notifies_epoch": stop.get("epoch_notify_present") is True,
            "post_stop_key_speaks": stop.get("post_stop_key_speaks") is True,
        }
    hot_ok = bool(hot_marker) and all(hot_checks.values()) and steps["perf_hot_path"]["exit_code"] == 0
    hot_target_ok = bool(hot_checks.get("abs_delta_p99_target_0.2ms"))
    lc4_unmeasured = [
        "full chooser suggestion query path p99 warm <=10 ms (50 ms deadline) is not separately measured",
        "checkpoint save reader-stall latency is not separately measured (atomic/rotation tests only)",
    ]
    lc4_core_ok = predict_ok and som_marker_ok and layer_gate_suite_ok and (args.skip_perf or hot_ok)
    if not lc4_core_ok:
        lc4_status = "fail"
        lc4_reason = "model predict p99, SOM budget marker, layer_gates suite, or key->speech hot-path test failed"
    elif lc4_unmeasured or not hot_target_ok:
        lc4_status = "partial"
        lc4_reason = "; ".join(lc4_unmeasured)
        if not hot_target_ok and not args.skip_perf:
            lc4_reason = "key->speech delta missed 0.2 ms target; " + lc4_reason
    else:
        lc4_status = "pass"
        lc4_reason = None
    gates["LC-G4"] = {
        "title": "Latency/budgets: key->speech, suggestion query, model predict, SOM build/update, checkpoint save",
        **gate(
            lc4_status,
            lc4_reason,
            {
                "predict_h32_p99_us": predict_p99_us,
                "predict_target_us": 100.0,
                "profile": profile,
                "predict_test": predict_test_map,
                "som": map_marker,
                "key_to_speech_AB": hot_marker,
                "key_to_speech_checks": hot_checks,
                "heuristic_privacy_predict": privacy_marker,
                "unmeasured": lc4_unmeasured,
            },
        ),
    }

    # LC-G5 experience quality/replay
    lc5_exp_ok, lc5_exp_map = tests_require(exp_tests, EXP_BEHAVIOR + EXP_MODEL + EXP_REF)
    lc5_core_ok, lc5_core_map = tests_require(
        core_tests,
        [
            "model_suggestions_are_learned_when_warm_and_baseline_when_cold_or_off",
            "flag_off_and_enabled_cold_start_navigation_outputs_are_identical",
            "model_worker_trains_saves_v2_reloads_and_resets",
            "model_fault_rolls_back_disables_and_never_serves_poisoned_weights",
            "worker_loads_v1_and_migrates_to_v2_preserving_heuristic_aggregates",
            "corrupt_v2_checkpoint_fails_closed_untouched_and_reset_recovers",
        ],
    )
    lc5_all_checks = all(bool(v) for v in lc5_checks.values()) if lc5_checks else False
    lc5_ok = (
        suite_ok(steps["exp_tests"], exp_summary)
        and lc5_exp_ok
        and lc5_core_ok
        and lc5_all_checks
    )
    gates["LC-G5"] = {
        "title": "Offline replay quality: top-1/top-3/MRR vs static/heuristic with 95% bootstrap CI, cold start, guard/rollback, checkpoint v2",
        **gate(
            "pass" if lc5_ok else "fail",
            None if lc5_ok else "reference replay assertions, required tests, or metric/CI/checkpoint checks failed",
            {
                "final_metrics": (ref_eval or {}).get("final_metrics"),
                "bootstrap_ci_model_vs_heur": (ref_eval or {}).get("bootstrap_ci", {}).get("model_vs_heur"),
                "bootstrap_ci_model_vs_static": (ref_eval or {}).get("bootstrap_ci", {}).get("model_vs_static"),
                "bootstrap_ci_blend_vs_heur": (ref_eval or {}).get("bootstrap_ci", {}).get("blend_vs_heur"),
                "guard_counts": (ref_eval or {}).get("guard_counts"),
                "guard_rule_tests": (ref_eval or {}).get("guard_rule_tests"),
                "cold_start": (ref_eval or {}).get("cold_start"),
                "privacy": (ref_eval or {}).get("privacy"),
                "final_checkpoint": (ref_eval or {}).get("final_checkpoint"),
                "budgets": (ref_eval or {}).get("budgets"),
                "checks": lc5_checks,
                "tests": {**lc5_exp_map, **lc5_core_map},
            },
        ),
    }

    # LC-G6 map quality + Mode::Map
    lc6_core_ok, lc6_core_map = tests_require(core_tests, MAP_CORE + MAP_WORKER + MAP_MODE + ["map_worker_builds_persists_reloads_and_resets_map_section"])
    lc6_map_crate_tests_ok, lc6_map_crate_map = tests_require(
        map_tests,
        [
            "grid_side_rule_is_exact_and_bounded",
            "build_is_deterministic_and_golden_on_small_fixture",
            "cold_start_empty_small_and_degenerate_fall_back",
            "bounds_nonfinite_and_cancellation_fail_closed",
            "metrics_trust_and_convergence_properties",
            "anchored_update_keeps_cells_within_hysteresis_and_counts_mutations",
            "grid_navigation_skips_empty_cells_and_stops_at_edges",
        ],
    )
    lc6_exp_ok, lc6_exp_map = tests_require(
        exp_tests,
        [
            "v2_map_section_round_trips_and_old_v2_bytes_stay_identical",
            "corrupt_map_sections_fail_closed",
        ],
    )
    lc6_marker_ok = (
        map_marker is not None
        and map_marker.get("dim") == 512
        and map_marker.get("build_ok") is True
        and map_marker.get("update_ok") is True
        and map_marker.get("debug_canary_hits") == 0
        and map_marker.get("trust_at_10", 0) > 0.0
    )
    lc6_ok = (
        suite_ok(steps["map_crate"], map_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and suite_ok(steps["exp_tests"], exp_summary)
        and lc6_core_ok
        and lc6_map_crate_tests_ok
        and lc6_exp_ok
        and lc6_marker_ok
    )
    gates["LC-G6"] = {
        "title": "Map quality (SOM golden/determinism/QE/TE/trust/empty/fallback) and Mode::Map (state table, nav, zoom, last-ready, experience map, map section)",
        **gate(
            "pass" if lc6_ok else "fail",
            None if lc6_ok else "map crate/core/exp test or SOM marker failed",
            {
                "som_marker": map_marker,
                "tests": {**lc6_core_map, **lc6_map_crate_map, **lc6_exp_map},
                "map_suite": {"passed": (map_summary or {}).get("passed"), "failed": (map_summary or {}).get("failed")},
            },
        ),
    }

    # LC-G7 weights quality / learned v2
    lc7_content_ok, lc7_content_map = tests_require(content_tests, CONTENT_09C + [
        "fixture_pack_is_valid_golden_and_contains_no_user_data_canary",
        "pack_roundtrip_deterministic_layout_and_checksum",
        "learned_rank_and_semantic_alt_are_deterministic_and_fail_closed",
        "v2_ranking_matches_v1_for_full_view_queries",
    ])
    lc7_core_ok, lc7_core_map = tests_require(
        core_tests,
        ["learned_v2_pack_activates_related_v4_and_falls_back_closed_form", "learned_weights_pack_activates_related_v3_and_falls_back_closed_form"],
    )
    lc7_report_checks = {}
    if local_v2:
        try:
            m = local_v2["metrics"]["heldout"]
            d = local_v2["metrics"]["deltas"]
            lc7_report_checks = {
                "report_schema_v3": local_v2.get("schema") == "gorca.weights.eval.v3",
                "heldout_n_928": m["learned_v2"]["all"]["all_languages"].get("n") == 928,
                "v1_vs_hash_mrr_ci_excludes_zero": d["v1_vs_hash"]["mrr10_bootstrap"].get("low_gt_zero") is True
                and d["v1_vs_hash"]["mrr10_bootstrap"].get("ci95_low", 0) > 0,
                "v2_vs_hash_mrr_ci_excludes_zero": d["v2_vs_hash"]["mrr10_bootstrap"].get("low_gt_zero") is True
                and d["v2_vs_hash"]["mrr10_bootstrap"].get("ci95_low", 0) > 0,
                "v1_vs_hash_p5_ci_excludes_zero": d["v1_vs_hash"]["p5_bootstrap"].get("low_gt_zero") is True,
                "v2_matches_v1_mrr": d["v2_vs_v1"]["mrr10_bootstrap"].get("mean") == 0.0,
                "en_p5_floor": m["learned_v2"]["all"]["en"]["p5"] >= 0.60,
                "ru_p5_floor": m["learned_v2"]["all"]["ru"]["p5"] >= 0.55,
                "degraded_present": "degraded" in m["learned_v2"] and m["learned_v2"]["degraded"]["all_languages"].get("n", 0) > 0,
                "deterministic_reencode_equal": local_v2.get("reproducibility", {}).get("deterministic_reencode_equal") is True,
                "pack_sha_matches_local": local_v2.get("pack_sha256") == EXPECTED_V2_SHA
                and local_v2.get("pack_bytes") == EXPECTED_V2_BYTES,
            }
        except (KeyError, TypeError):
            lc7_report_checks = {"local_v2_report_parse": False}
    else:
        lc7_report_checks = {"local_v2_report_available": False}
    train_checks = {}
    if train_report:
        repro_pack = RUN_DIR / "weights-repro" / "gorca-weights-real-v2.gwgt"
        train_checks = {
            "step_exit_zero": train_step is not None and train_step.get("exit_code") == 0,
            "repro_report_sha_matches_local_report": train_report.get("pack_sha256") == (local_v2 or {}).get("pack_sha256"),
            "repro_report_bytes_match": train_report.get("pack_bytes") == EXPECTED_V2_BYTES,
            "repro_file_sha_matches": repro_pack.exists() and sha256_file(repro_pack) == EXPECTED_V2_SHA,
            "repro_report_deterministic": train_report.get("reproducibility", {}).get("deterministic_reencode_equal") is True,
        }
    elif steps["training_repro"].get("skipped"):
        train_checks = {"skipped": steps["training_repro"].get("reason", "skipped")}
    else:
        train_checks = {"training_repro_available": False}
    lc7_runtime_tests_ok = suite_ok(steps["content_lib"], content_summary) and suite_ok(steps["core_lib"], core_summary) and lc7_content_ok and lc7_core_ok
    lc7_report_ok = all(bool(v) for v in lc7_report_checks.values()) if lc7_report_checks else False
    if "skipped" in train_checks:
        lc7_train_ok = False
    else:
        lc7_train_ok = bool(train_checks) and all(bool(v) for v in train_checks.values())
    lc7_caveats = []
    if local_v2:
        lc7_caveats += [
            "real-app corpus and v2 candidate pack are local-only (~/.local/share/gorca-training); no qualified pack is bundled in 0.9",
            "v2 attention tensors are identity W / zero a (attention training not run in 0.9c); v2 ranking equals v1",
            "v3 report does not include the 1-NN metric required by ADR LC-G7 (v1c report has 1-NN 0.8222)",
            "the local real-app corpus is not committed, so clean-checkout/CI training reproduction is skipped",
        ]
    untracked_inputs = [
        label for label, path in (
            ("gorca_weights_v2.gwgt fixture", FIXTURE_V2),
            ("train_weights_v3.py", TRAIN_V3),
            ("experience reference_eval/replay/test_vectors", REF_EVAL),
        )
        if not git_tracked(path)
    ]
    if untracked_inputs:
        lc7_caveats.append(
            "not yet git-tracked in the working tree/index (git ls-files false; .gitignore is now anchored): "
            + ", ".join(untracked_inputs)
            + "; a clean checkout/CI fails until the release commit includes them"
        )
    if not lc7_train_ok:
        lc7_caveats.append("training reproduction from local corpus/base pack failed or was not run")
    if not lc7_report_ok and local_v2:
        lc7_caveats.append("local real-corpus report checks failed or were incomplete")
    if not local_v2:
        lc7_caveats.append("local real-corpus v2 evaluation report is unavailable")
    if not lc7_runtime_tests_ok or (local_v2 and not lc7_report_ok):
        lc7_status = "fail"
        lc7_reason = "learned v2 runtime/content tests or local-corpus held-out report checks failed"
    elif (not local_v2) or not lc7_train_ok or lc7_caveats:
        lc7_status = "partial"
        lc7_reason = "; ".join(lc7_caveats) if lc7_caveats else "local real-corpus report or training reproduction unavailable"
    else:
        lc7_status = "pass"
        lc7_reason = None
    gates["LC-G7"] = {
        "title": "Weights quality / learned v2 / similarity.v4: held-out IR metrics, CIs, determinism, fail-closed",
        **gate(
            lc7_status,
            lc7_reason,
            {
                "content_tests": lc7_content_map,
                "core_tests": lc7_core_map,
                "state_report_checks": lc7_report_checks,
                "local_eval_v2_summary": {
                    "pack_sha256": (local_v2 or {}).get("pack_sha256"),
                    "pack_bytes": (local_v2 or {}).get("pack_bytes"),
                    "heldout": (local_v2 or {}).get("metrics", {}).get("heldout"),
                    "deltas": (local_v2 or {}).get("metrics", {}).get("deltas"),
                    "recovery": (local_v2 or {}).get("recovery"),
                    "limits": (local_v2 or {}).get("limits"),
                    "da_study_data": (local_v2 or {}).get("da", {}).get("study_data"),
                },
                "local_eval_v1c_summary": {
                    "pack_gate_qualified": (local_v1 or {}).get("pack_gate_qualified"),
                    "pack_sha256": (local_v1 or {}).get("pack_sha256"),
                    "failed_checks": (local_v1 or {}).get("gate", {}).get("failed_checks"),
                },
                "training_repro": train_checks,
                "caveats": lc7_caveats,
            },
        ),
    }

    # LC-G8 fault/backpressure/cancellation
    lc8_exp_ok, lc8_exp_map = tests_require(
        exp_tests,
        [
            "guard_rolls_back_after_three_bad_checks_and_good_resets_counter",
            "non_finite_fault_restores_last_good_and_disables_without_commit",
            "checkpoint_corruption_nan_and_bounds_fail_closed",
            "checkpoint_rotation_disk_failure_and_reset_are_safe",
            "corrupt_and_malicious_checkpoints_fail_closed",
            "trailing_bytes_and_schema_mismatch_are_rejected",
            "checkpoint_rotation_is_crash_safe_and_keeps_previous_generation",
            "purge_continues_past_errors_and_reports_partial_failure",
            "corrupt_map_sections_fail_closed",
        ],
    )
    lc8_core_ok, lc8_core_map = tests_require(
        core_tests,
        [
            "model_fault_rolls_back_disables_and_never_serves_poisoned_weights",
            "corrupt_checkpoint_fails_closed_to_baseline_without_overwriting",
            "corrupt_v2_checkpoint_fails_closed_untouched_and_reset_recovers",
            "model_worker_cancels_during_training_without_leaving_temp_files",
            "worker_builds_within_budget_tracks_layer_drops_and_recovers_from_panic_and_timeout",
            "update_deadline_timeout_keeps_serving_snapshot_at_d512",
            "small_data_returns_explicit_fallback_with_zero_map_bytes",
            "plugin_hints_retract_when_the_token_drops_and_clear_on_mask",
        ],
    )
    lc8_unmeasured = [
        "SIGSTOP/SIGKILL of a worker subprocess is not injected by this evidence run; worker panic/timeout/cancel, disk-full, corrupt/NaN checkpoints and revocation are covered",
    ]
    lc8_core_ok_all = (
        suite_ok(steps["exp_tests"], exp_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and lc8_exp_ok
        and lc8_core_ok
    )
    gates["LC-G8"] = {
        "title": "Fault injection, backpressure, cancellation, disk-full/NaN/corrupt fallback",
        **gate(
            "partial" if lc8_core_ok_all else "fail",
            "; ".join(lc8_unmeasured) if lc8_core_ok_all else "fault/backpressure/cancel/fallback test failed",
            {"tests": {**lc8_exp_map, **lc8_core_map}, "unmeasured": lc8_unmeasured},
        ),
    }

    # LC-G9 explainability
    lc9_exp_ok, lc9_exp_map = tests_require(
        exp_tests,
        ["explain_is_ranked_and_never_contains_text_fields", "explain_shrinkage_and_guard_match_reference_vectors"],
    )
    lc9_core_ok, lc9_core_map = tests_require(
        core_tests,
        [
            "suggestions_are_baseline_when_off_or_cold_and_adaptive_with_explain_when_data_exists",
            "model_suggestions_are_learned_when_warm_and_baseline_when_cold_or_off",
            "map_mode_labels_follow_the_ui_language_in_russian",
            "gist_command_discloses_scope_and_length_expands_and_never_speaks_secret_content",
            "suggestion_hints_carry_provenance_and_never_annotate_secret_nodes",
        ],
    )
    lc9_content_ok, lc9_content_map = tests_require(content_tests, ["ranking_explain_matches_python_goldens"])
    lc9_caveats = [
        "no single per-result explain record for learned-v2 semantic alternatives is verified; pack id/version/sha diagnostics and ranking params_version are covered instead",
    ]
    lc9_all_ok = suite_ok(steps["exp_tests"], exp_summary) and suite_ok(steps["core_lib"], core_summary) and suite_ok(steps["content_lib"], content_summary) and lc9_exp_ok and lc9_core_ok and lc9_content_ok
    gates["LC-G9"] = {
        "title": "Explainability: suggestions/maps/gist/alternatives (no scores spoken, no raw content)",
        **gate(
            "partial" if lc9_all_ok else "fail",
            "; ".join(lc9_caveats) if lc9_all_ok else "explain test failed",
            {"tests": {**lc9_exp_map, **lc9_core_map, **lc9_content_map}, "caveats": lc9_caveats},
        ),
    }

    # LC-G10 output neutrality
    lc10_core_ok, lc10_core_map = tests_require(
        core_tests,
        [
            "flag_off_and_enabled_cold_start_navigation_outputs_are_identical",
            "map_commands_outside_map_mode_are_unavailable_and_flag_off_is_unchanged",
            "map_mode_labels_follow_the_ui_language_in_russian",
            "map_mode_context_grabs_default_navigation_without_global_or_other_mode_conflicts",
            "the_experience_report_toggles_flip_settings_and_confirm",
            "map_fallback_uses_elements_list_and_respects_report_flag",
            "report_toggles_cycle_and_announce",
        ],
    )
    lc10_content_ok, lc10_content_map = tests_require(
        content_tests,
        ["fixed_matrix_goldens_match_python_reference", "content_export_is_deterministic_and_text_free"],
    )
    n2_ok = (
        not args.skip_n2
        and steps["content_n2"]["exit_code"] == 0
        and isinstance(n2_result, dict)
        and n2_result.get("status") == "PASS"
        and n2_result.get("summary", {}).get("failed") == 0
        and n2_result.get("tests", {}).get("cb8_content_private_session_ui_en_ru_flag_off", {}).get("status") == "PASS"
    )
    lc10_unit_ok = (
        suite_ok(steps["core_lib"], core_summary)
        and suite_ok(steps["content_lib"], content_summary)
        and lc10_core_ok
        and lc10_content_ok
    )
    if lc10_unit_ok and n2_ok:
        lc10_status = "pass"
        lc10_reason = None
    elif lc10_unit_ok:
        lc10_status = "partial"
        lc10_reason = "core/golden flag-off tests pass; private-session N2 failed before its flag-off transcript section (see N2)"
    else:
        lc10_status = "fail"
        lc10_reason = "flag-off/golden test failed"
    gates["LC-G10"] = {
        "title": "Output neutrality: flag-off speech/braille identical, map navigation defaults only in [keymap.map], report toggle wording/emit paths, en/ru parity",
        **gate(
            lc10_status,
            lc10_reason,
            {
                "tests": {**lc10_core_map, **lc10_content_map},
                "n2_status": (n2_result or {}).get("status"),
                "map_default_key_test": lc10_core_map.get(
                    "map_mode_context_grabs_default_navigation_without_global_or_other_mode_conflicts"
                ),
                "map_entry_points": "map.open/map.source/map.exit remain unbound; navigation defaults live only in [keymap.map]",
                "report_map_emit_paths": "report.map_fallback active; report.map_partial/map_cell reserved with no emitting path in 0.9.0",
            },
        ),
    }

    # 0.9c content slice gate
    content09c_ok, content09c_map = tests_require(content_tests, CONTENT_09C)
    core09c_ok, core09c_map = tests_require(core_tests, CORE_09C)
    content09c_all = (
        suite_ok(steps["content_lib"], content_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and content09c_ok
        and core09c_ok
    )
    gates["CONTENT-09C"] = {
        "title": "0.9c learned v2/similarity.v4, Louvain determinism, grouped Related, gist, hints provenance, 2-hop alt",
        **gate(
            "pass" if content09c_all else "fail",
            None if content09c_all else "content 0.9c/0.9a tests missing or failed",
            {
                "content_tests": content09c_map,
                "core_tests": core09c_map,
                "two_hop_runtime_scope": "offline helper tested; runtime path still rejects max_content_hops>1",
            },
        ),
    }

    # 0.9d0 weights verify format gate
    verify_tests_ok, verify_tests_map = tests_require(daemon_tests, WEIGHTS_DAEMON)
    v2_text = text_of(steps["weights_verify_v2_text"])
    v1_text = text_of(steps["weights_verify_v1_text"])
    verify_cli_ok = (
        steps["weights_verify_v2_text"]["exit_code"] == 0
        and "weights_verified = 1" in v2_text
        and "format = gorca.weights.v2" in v2_text
        and "format = gorca.weights.v1" not in v2_text
        and "operator_version = learned.v2" in v2_text
        and "similarity_version = similarity.v4" in v2_text
        and "tensors = 27" in v2_text
        and "values" not in v2_text
        and steps["weights_verify_v2_json"]["exit_code"] == 0
        and isinstance(v2_json, dict)
        and v2_json.get("format") == "gorca.weights.v2"
        and v2_json.get("operator_version") == "learned.v2"
        and v2_json.get("similarity_version") == "similarity.v4"
        and len(v2_json.get("tensors", [])) == 27
        and all("values" not in t for t in v2_json.get("tensors", []))
        and steps["weights_verify_v1_text"]["exit_code"] == 0
        and "format = gorca.weights.v1" in v1_text
        and steps["weights_verify_v1_json"]["exit_code"] == 0
        and isinstance(v1_json, dict)
        and v1_json.get("format") == "gorca.weights.v1"
        and steps["weights_verify_corrupt"]["exit_code"] != 0
        and "error:" in text_of(steps["weights_verify_corrupt"])
        and steps["weights_verify_missing"]["exit_code"] != 0
        and "error:" in text_of(steps["weights_verify_missing"])
        and fixture_v2.get("version") == 2
        and fixture_v2.get("format") == "gorca.weights.v2"
        and fixture_v2.get("operator_version") == "learned.v2"
        and fixture_v2.get("similarity_version") == "similarity.v4"
        and fixture_v2.get("tensors") == 27
    )
    verify_ok = verify_tests_ok and verify_cli_ok and suite_ok(steps["daemon_lib"], daemon_summary)
    gates["WEIGHTS-VERIFY-V2"] = {
        "title": "0.9d0 weights verify: v1/v2 text and JSON metadata-only, corrupt/missing fail closed",
        **gate(
            "pass" if verify_ok else "fail",
            None if verify_ok else "weights verify daemon test, CLI output, fixture header, or fail-closed check failed",
            {
                "tests": verify_tests_map,
                "fixture_v1": fixture_v1,
                "fixture_v2": fixture_v2,
                "cli_v1_text": v1_text.strip(),
                "cli_v1_json": v1_json,
                "cli_v2_text": v2_text.strip(),
                "cli_v2_json": v2_json,
                "corrupt_exit": steps["weights_verify_corrupt"]["exit_code"],
                "missing_exit": steps["weights_verify_missing"]["exit_code"],
            },
        ),
    }

    # 0.9d0 hint freshness + map.source
    hints_ok, hints_map = tests_require(core_tests, HINT_FRESH)
    mapsource_ok, mapsource_map = tests_require(
        core_tests,
        [
            "map_source_selects_both_ready_sources_while_map_open_stays_content_first",
            "map_source_opens_a_single_ready_source_and_falls_back_when_unavailable",
        ],
    )
    hints_all_ok = suite_ok(steps["core_lib"], core_summary) and hints_ok and mapsource_ok
    gates["HINTS-MAPSOURCE"] = {
        "title": "0.9d0 plugin hints provenance/hedging/freshness/retraction + live map.source selection",
        **gate(
            "pass" if hints_all_ok else "fail",
            None if hints_all_ok else "hint freshness/provenance or map.source test failed",
            {"hint_tests": hints_map, "map_source_tests": mapsource_map},
        ),
    }

    # schema 12 / flags
    schema_cfg_ok, schema_cfg_map = tests_require(config_tests, SCHEMA_CONFIG)
    schema_core_ok, schema_core_map = tests_require(core_tests, SCHEMA_CORE)
    schema_daemon_ok, schema_daemon_map = tests_require(daemon_tests, ["startup_experimental_reads_defaults_and_safe_mode_forces_off"])
    schema_all_ok = (
        suite_ok(steps["config_migration"], config_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and suite_ok(steps["daemon_lib"], daemon_summary)
        and schema_cfg_ok
        and schema_core_ok
        and schema_daemon_ok
    )
    gates["SCHEMA12-FLAGS"] = {
        "title": "Schema 12 validation/migration, experimental flags default off/dependencies/safe mode",
        **gate(
            "pass" if schema_all_ok else "fail",
            None if schema_all_ok else "schema migration/warning or flag dependency/safe-mode test failed",
            {"config_tests": schema_cfg_map, "core_tests": schema_core_map, "daemon_tests": schema_daemon_map},
        ),
    }

    # truth separation + X-5/X-6/X-10 secret canary sweep
    x5_ok, x5_map = tests_require(secret_tests, X5_X6)
    x10_ok, x10_map = tests_require(core_tests, X10_CORE)
    content_truth_ok, content_truth_map = tests_require(content_tests, CONTENT_TRUTH)
    truth_x_ok = (
        suite_ok(steps["core_secret"], secret_summary)
        and suite_ok(steps["content_lib"], content_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and x5_ok
        and x10_ok
        and content_truth_ok
        and canary_ok
    )
    gates["TRUTH-X5-X6-X10"] = {
        "title": "Truth separation and secret-privacy X-5/X-6/X-10 canary sweep",
        **gate(
            "pass" if truth_x_ok else "fail",
            None if truth_x_ok else "X-5/X-6/X-10 secret test, truth/golden test, or canary sweep failed",
            {
                "x5_x6": x5_map,
                "x10": x10_map,
                "content_truth": content_truth_map,
                "secret_suite": {"passed": (secret_summary or {}).get("passed"), "failed": (secret_summary or {}).get("failed")},
                "canary_sweep": canary_scan,
            },
        ),
    }

    # private-session N2
    n2_log_text = text_of(steps["content_n2"]) if steps["content_n2"].get("log") else ""
    n2_failure_lines = [
        line.strip()
        for line in n2_log_text.splitlines()
        if "panicked at" in line or "Related v2 chooser" in line or "FAILED" in line
    ][:8]
    gates["N2"] = {
        "title": "Private-session content N2 (CB-8/CB-9 en/ru, flag-off transcript, canaries absent)",
        **gate(
            "pass" if n2_ok else ("fail" if not args.skip_n2 else "partial"),
            None
            if n2_ok
            else ("content N2 private-session test failed or result missing" if not args.skip_n2 else "N2 skipped"),
            {
                "step_exit": steps["content_n2"]["exit_code"],
                "result_path": str(n2_result_path),
                "result": n2_result,
                "failure_lines": n2_failure_lines,
                "canary_n2_hits": {k: v.get("hits") for k, v in canary_scan.items() if k.startswith("n2_evidence/")},
            },
        ),
    }

    # takeover / import / onboarding
    p15 = takeover_results.get("p15")
    take = takeover_results.get("takeover")
    imp = takeover_results.get("import")
    harness_ok = (
        not args.skip_takeover
        and steps["takeover_harness"]["exit_code"] == 0
        and all(isinstance(r, dict) and r.get("all_pass") is True for r in (p15, take, imp))
    )
    take_daemon_ok, take_daemon_map = tests_require(daemon_tests, TAKEOVER_DAEMON)
    onboarding_ok, onboarding_map = tests_require(core_tests, ONBOARDING_CORE)
    takeover_ok = (
        harness_ok
        and suite_ok(steps["daemon_lib"], daemon_summary)
        and suite_ok(steps["core_lib"], core_summary)
        and take_daemon_ok
        and onboarding_ok
    )
    gates["TAKEOVER-IMPORT"] = {
        "title": "0.9d2 GNOME switch takeover, reversible handover, Orca import, onboarding state",
        **gate(
            "pass" if takeover_ok else ("fail" if not args.skip_takeover else "partial"),
            None
            if takeover_ok
            else ("takeover/import harness or daemon/onboarding tests failed" if not args.skip_takeover else "takeover harness skipped"),
            {
                "harness_step": steps["takeover_harness"],
                "p15": None
                if not p15
                else {"passed": p15.get("passed"), "failed": p15.get("failed"), "all_pass": p15.get("all_pass")},
                "takeover": None
                if not take
                else {"passed": take.get("passed"), "failed": take.get("failed"), "all_pass": take.get("all_pass")},
                "import": None
                if not imp
                else {"passed": imp.get("passed"), "failed": imp.get("failed"), "all_pass": imp.get("all_pass")},
                "daemon_tests": take_daemon_map,
                "onboarding_tests": onboarding_map,
                "shell_49_note": "GNOME Shell 49 compatibility is unverified per LPE P-15 report; metadata stays [48]",
            },
        ),
    }

    # Study protocol / human-data status (0.9c protocol; 1.0a execution is later)
    protocol_exists = STUDY_PROTOCOL.exists()
    eval_report_exists = EVAL_09C.exists()
    da_study = (local_v2 or {}).get("da", {}).get("study_data") if local_v2 else None
    gates["STUDY-PROTOCOL"] = {
        "title": "0.9c evaluation report + blind-user study protocol status",
        **gate(
            "partial",
            "study protocol is a draft awaiting owner/architect approval; human-study metrics are not available (D(A) reported only if --task-metrics supplied); study execution is 1.0a",
            {
                "study_protocol_path": str(STUDY_PROTOCOL),
                "study_protocol_exists": protocol_exists,
                "evaluation_report_path": str(EVAL_09C),
                "evaluation_report_exists": eval_report_exists,
                "da_study_data": da_study,
                "da_self_check": (local_v2 or {}).get("da", {}).get("self_check"),
            },
        ),
    }

    # ------------------------------------------------------------------ overall status
    statuses = [g["status"] for g in gates.values()]
    if any(s == "fail" for s in statuses):
        status = "FAIL"
    elif any(s == "partial" for s in statuses):
        status = "PARTIAL"
    else:
        status = "PASS"
    host_end = write_result.host_info()
    try:
        dirty = subprocess.run(
            ["git", "status", "--short"], cwd=str(ROOT), capture_output=True, text=True, check=False
        ).stdout.splitlines()
    except OSError:
        dirty = []
    head = ""
    try:
        head = subprocess.run(
            ["git", "rev-parse", "--short", "HEAD"], cwd=str(ROOT), capture_output=True, text=True, check=False
        ).stdout.strip()
    except OSError:
        pass

    result = {
        "adr": ["ADR-0039", "ADR-0038"],
        "kind": "gorca-block090-rc-gates",
        "schema": 1,
        "started_utc": started_utc,
        "generated_utc": utc(),
        "profile": profile,
        "status": status,
        "gates": gates,
        "conditions": {
            "host_start": host_start,
            "host_end": host_end,
            "git_head": head,
            "git_dirty_lines": len(dirty),
            "gorca_binary": str(GORCA_BIN),
            "gorca_binary_exists": GORCA_BIN.exists(),
            "gorca_version": text_of(steps["version"]).strip(),
            "git_tracking": {
                "weights_v2_fixture": git_tracked(FIXTURE_V2),
                "train_weights_v3": git_tracked(TRAIN_V3),
                "reference_eval": git_tracked(REF_EVAL),
                "study_protocol": git_tracked(STUDY_PROTOCOL),
                "evaluation_report": git_tracked(EVAL_09C),
            },
            "local_corpus": str(LOCAL_CORPUS) if LOCAL_CORPUS.exists() else None,
            "local_base_pack": str(LOCAL_BASE_PACK) if LOCAL_BASE_PACK.exists() else None,
            "local_v2_pack": local_v2_pack,
            "local_v2_report": str(LOCAL_V2_REPORT) if LOCAL_V2_REPORT.exists() else None,
        },
        "steps": steps,
        "artifacts": {
            "run_dir": str(RUN_DIR),
            "result_json": str(RUN_DIR / "gates-result.json"),
            "logs": {k: (v.get("log") if isinstance(v, dict) else v) for k, v in steps.items()},
            "n2_dir": str(n2_dir),
            "takeover_dir": str(takeover_dir),
            "evals_dir": str(evals_dir),
            "weights_repro_dir": str(RUN_DIR / "weights-repro"),
            "reference_eval": str(REF_EVAL),
            "replay_corpus": str(REPLAY_CORPUS),
            "weights_fixture_v2": str(FIXTURE_V2),
        },
        "manual_checks": {
            "checkpoint_reader_stall": {
                "status": "unmeasured",
                "reason": "no dedicated reader-stall timing; atomic/rotation/disk-full behavior tested",
            },
            "suggestion_query_p99": {
                "status": "unmeasured",
                "reason": "full warm chooser suggestion query path p99 <=10 ms not separately measured in this run",
            },
            "sigstop_sigkill_worker": {
                "status": "unmeasured",
                "reason": "subprocess SIGSTOP/SIGKILL not injected; panic/timeout/cancel/disk-full/corrupt/NaN covered",
            },
            "learned_v2_per_result_explain": {
                "status": "partial",
                "reason": "pack id/version/sha and params_version covered; no single per-result explain record for learned-v2 semantic alt",
            },
            "shell_49_compatibility": {
                "status": "unverified",
                "reason": "tested on GNOME Shell 48.7 only; metadata stays [48]",
            },
            "packaging_0_9d1": {
                "status": "not_rerun",
                "reason": "release-engineer finished Debian/apt tooling; this evidence run does not execute packaging",
            },
            "soak_security_audit_0_9d4": {
                "status": "backlog",
                "reason": "owner moved 0.9d4 (72 h soak + security/licence audit) to backlog; excluded from 0.9.0 RC",
            },
            "real_v2_pack_distribution": {
                "status": "local_only",
                "reason": "real-app corpus and v2 candidate pack remain local-only; no qualified pack bundled or enabled",
            },
        },
    }
    out_path = write_result.unique_path(str(RUN_DIR / "gates-result.json"))
    Path(out_path).write_text(json.dumps(result, indent=2, sort_keys=True), encoding="utf-8")
    print(f"[rc-gates] wrote {out_path} status={status}")
    print("[rc-gates] gates: " + ", ".join(f"{k}={v['status']}" for k, v in gates.items()))
    if status == "PASS":
        return 0
    if status == "PARTIAL":
        return 2
    return 1


if __name__ == "__main__":
    sys.exit(main())
